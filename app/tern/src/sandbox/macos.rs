//! The macOS sandbox: the tab's programs run on the Mac as any other's, and a
//! governor process per tab holds them to its ceilings from outside, macOS
//! having no cgroups or job objects.
//!
//! A launcher notes its pane in the sandbox's state directory (`panes/<pid>`:
//! when the process started and the tab's ceilings), starts the tab's
//! governor when none runs ([`spawn_governor`]) and becomes the program,
//! marked with [`MARK`] so that a process leaving the pane's tree (a daemon,
//! `nohup`, a job its shell left behind) stays the tab's. Launchers, and the
//! governor deciding to exit, take turns ([`super::lock`]).
//!
//! The governor ([`govern`]) looks at the tab every [`PERIOD`]. The tab's
//! processes are those below each live pane's program and below each process
//! launchd adopted that bears the mark; `proc_pid_rusage` gives their CPU
//! time (reaped children's included) and memory footprint.
//!
//! When Tern's root helper answers (`super::helper`, allowed by the user in
//! Login Items), the kernel holds each process from the governor's first
//! look at it on ([`Governor::cap`]):
//! - to a CPU cap all the tab's processes share ([`level`]): the tab's whole
//!   vCPUs while they use less together, else the max-min fair level at which
//!   they use its vCPUs, worked out again every [`WINDOW`]. The kernel lets a
//!   process use its cap's worth of each second at full speed, then blocks it
//!   for the rest of that second. A cap can be neither lifted nor raised past
//!   255% (2.55 CPUs): while the level is over that, a process not capped yet
//!   is left uncapped, to the stops below.
//! - to the tab's memory, past which the kernel kills it at once.
//!
//! The level leaves room for what the caps miss (a process too new to be
//! capped yet, a short-lived one, or one left uncapped). Without the helper,
//! and for that missed use past the tab's vCPUs on its own, the governor
//! holds the tab itself:
//! - Over its vCPUs, the tab is stopped (`SIGSTOP`) for as long as pays the
//!   excess back, then continued ([`Throttle`]). A parent stops before its
//!   children and continues after them, so a shell never sees its job stop and
//!   job control goes on as usual; a process stopped already (Ctrl+Z) is left
//!   so, and one traced (a debugger's) left running with what is below it.
//! - Over its memory together, the tab's largest process is killed (`SIGKILL`),
//!   as a Linux cgroup's OOM killer would.
//!
//! The governor exits once the tab has no processes left, or when a signal
//! ends it, never leaving one stopped.

use std::{
	collections::{HashMap, hash_map::Entry},
	fs::{self, File},
	io::{self, BufRead as _, BufReader, Write as _},
	num::{NonZeroU16, NonZeroU32},
	os::unix::{net::UnixStream, process::CommandExt as _},
	path::{Path, PathBuf},
	process::{Command, ExitCode, Stdio},
	time::{Duration, Instant},
};

use stencil_os::{
	process::{self, Signal, bsd_info},
	signal,
};

use super::{Args, helper::Request};
use crate::limits::Limits;

/// The variable marking a tab's programs, the sandbox's name its value.
const MARK: &str = "TERN_SANDBOX";
/// The governor's option, after `tern sandbox` and before the sandbox's name.
pub(super) const GOVERN: &str = "--govern";
/// The state directory's subdirectory the launchers note their panes in.
const PANES: &str = "panes";
/// The state directory's file the governor holds locked while it runs.
const GOVERNOR: &str = "governor";
/// What the governor tells the launcher that started it once it governs.
const READY: &str = "ready";
/// How often the governor looks at the tab: the longest it lets the tab run
/// between looks.
const PERIOD: Duration = Duration::from_millis(100);
/// The shortest it lets a tab over its vCPUs run.
const MIN_RUN: Duration = Duration::from_millis(10);
/// The longest it keeps the tab stopped at once.
const MAX_STOP: Duration = Duration::from_secs(1);
/// The kernel's CPU cap interval: a capped process uses its cap's worth of
/// each such stretch, then waits for the next. The governor works the cap
/// level out again at this pace and judges what got past the caps over such
/// stretches ([`Governor::cap`]).
const WINDOW: Duration = Duration::from_secs(1);
/// How often the governor tries to reach the root helper while none answers.
const REACH: Duration = Duration::from_secs(5);
/// The highest CPU cap the kernel takes, in percent of one CPU.
const MOST: f64 = 255.0;
/// The share of its cap a process uses at which it is taken to want more.
const SATURATED: f64 = 0.9;
/// launchd's process id: the parent of every orphan.
const LAUNCHD: u32 = 1;
/// `PROC_FLAG_TRACED` (`sys/proc_info.h`), which libc doesn't name.
const TRACED: u32 = 2;
/// How many children of one process the governor lists (launchd has
/// hundreds).
const ROOM: usize = 8192;
/// The signals that end the governor.
const STOPPING: [libc::c_int; 3] = [libc::SIGHUP, libc::SIGTERM, libc::SIGINT];

/// Why the sandbox couldn't be made or the program run in it.
#[derive(Debug, thiserror::Error)]
pub(super) enum Error {
	/// No cache directory for the sandbox's state.
	#[error("{}", stencil_i18n::tr!("cli.sandbox_macos.error_no_cache"))]
	NoCache,
	/// A system call or file operation failed.
	#[error("{what}: {source}")]
	Io {
		/// What was being done.
		what:   &'static str,
		/// Why it failed.
		#[source]
		source: io::Error,
	},
	/// The governor didn't start; what it said.
	#[error("{}", stencil_i18n::tr!("cli.sandbox_macos.error_governor", detail = _0.as_str()))]
	Governor(String),
	/// The program couldn't be run.
	#[error("{}", stencil_i18n::tr!("cli.sandbox_macos.error_program", program = stencil_i18n::Arg::display(program), source = stencil_i18n::Arg::display(source)))]
	Program {
		/// The program.
		program: String,
		/// Why `exec` failed.
		#[source]
		source:  io::Error,
	},
}

impl Error {
	/// The launcher's exit code: 127 for a program that isn't there, as a
	/// shell's, else 1.
	pub(super) fn code(&self) -> u8 {
		match self {
			Self::Program { source, .. } if source.kind() == io::ErrorKind::NotFound => 127,
			_ => 1,
		}
	}
}

/// `what` failed with `source`.
const fn io(what: &'static str) -> impl FnOnce(io::Error) -> Error {
	move |source| Error::Io { what, source }
}

/// Notes this pane with its tab's governor (started first when none runs)
/// and becomes the program, marked as the tab's; returns only why it
/// couldn't.
pub(super) fn run(args: Args) -> Result<ExitCode, Error> {
	let state = super::state_dir(&args.name).ok_or(Error::NoCache)?;
	{
		let _turn = super::lock(&state).map_err(io("can't lock the sandbox's state"))?;
		register(&state, args.limits)?;
		// Taken, no governor runs; let go of as its file closes, for the
		// governor to take.
		let free = take(&governor_lock(&state)?)?;
		if free {
			spawn_governor(&args.name)?;
		}
	}
	let source = Command::new(&args.program)
		.args(&args.arguments)
		.env(MARK, &args.name)
		.exec();
	Err(Error::Program { program: args.program.to_string_lossy().into_owned(), source })
}

/// A pane as its launcher notes it (`panes/<pid>`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Pane {
	/// When its process started ([`started`]), which tells it from a later
	/// process given the same id.
	started: u64,
	/// The tab's ceilings when it started.
	limits:  Limits,
}

impl Pane {
	/// Its note: `<started> <cpus> <MiB>`, 0 for a ceiling unset.
	fn note(&self) -> String {
		format!(
			"{} {} {}",
			self.started,
			self.limits.cpus.map_or(0, NonZeroU16::get),
			self.limits.memory_mib.map_or(0, NonZeroU32::get)
		)
	}

	/// Reads a [`Pane::note`]; `None` for one being written.
	fn read(note: &str) -> Option<Self> {
		let mut fields = note.split_ascii_whitespace();
		let started = fields.next()?.parse().ok()?;
		let cpus = NonZeroU16::new(fields.next()?.parse().ok()?);
		let memory_mib = NonZeroU32::new(fields.next()?.parse().ok()?);
		fields
			.next()
			.is_none()
			.then_some(Self { started, limits: Limits { cpus, memory_mib } })
	}
}

/// When process `pid` started ([`start`]); `None` when it is gone.
fn started(pid: u32) -> Option<u64> {
	bsd_info(pid).map(|info| start(&info))
}

/// When the process `info` describes started, in microseconds since the
/// epoch.
pub(super) const fn start(info: &libc::proc_bsdinfo) -> u64 {
	info.pbi_start_tvsec * 1_000_000 + info.pbi_start_tvusec
}

/// Notes this process (the pane's program once it `exec`s) as a pane of the
/// sandbox at `state`, held to `limits`.
fn register(state: &Path, limits: Limits) -> Result<(), Error> {
	let pid = std::process::id();
	let started = started(pid)
		.ok_or_else(|| io("can't read when this pane started")(io::Error::last_os_error()))?;
	let panes = state.join(PANES);
	fs::create_dir_all(&panes).map_err(io("can't make the sandbox's state"))?;
	fs::write(panes.join(pid.to_string()), Pane { started, limits }.note())
		.map_err(io("can't note the pane in the sandbox's state"))
}

/// Opens (made when missing) the governor lock of the sandbox at `state`.
fn governor_lock(state: &Path) -> Result<File, Error> {
	fs::OpenOptions::new()
		.create(true)
		.truncate(false)
		.write(true)
		.open(state.join(GOVERNOR))
		.map_err(io("can't open the sandbox's governor lock"))
}

/// Takes `lock` without waiting; `false` when a governor holds it.
fn take(lock: &File) -> Result<bool, Error> {
	match lock.try_lock() {
		Ok(()) => Ok(true),
		Err(fs::TryLockError::WouldBlock) => Ok(false),
		Err(fs::TryLockError::Error(source)) => {
			Err(Error::Io { what: "can't lock the sandbox's governor", source })
		},
	}
}

/// Starts sandbox `name`'s governor (`tern sandbox --govern NAME`) apart
/// from the pane: without its terminal, in `/`, unmarked, and orphaned at
/// once ([`orphan`]) so that launchd, not the program this process becomes,
/// is its parent. Returns once it governs.
fn spawn_governor(name: &str) -> Result<(), Error> {
	let exe = std::env::current_exe().map_err(io("can't find this tern executable"))?;
	let mut command = Command::new(exe);
	command
		.args(["sandbox", GOVERN, name])
		.env_remove(MARK)
		.current_dir("/")
		.stdin(Stdio::null())
		.stdout(Stdio::piped())
		.stderr(Stdio::null());
	// SAFETY: `orphan` makes only async-signal-safe calls.
	unsafe { command.pre_exec(orphan) };
	let mut child = command
		.spawn()
		.map_err(io("can't start the sandbox's governor"))?;
	// Its first line: ready, or why not; nothing when it died.
	let mut said = String::new();
	if let Some(out) = child.stdout.take() {
		let _ = io::BufReader::new(out).read_line(&mut said);
	}
	// The first child, gone already.
	let _ = child.wait();
	match said.trim() {
		READY => Ok(()),
		"" => {
			Err(Error::Governor(stencil_i18n::tr!("cli.sandbox_macos.it_exited_at_once").into_owned()))
		},
		why => Err(Error::Governor(why.to_owned())),
	}
}

/// Between fork and exec: leaves the pane's session and forks again, the
/// first child exiting at once so that its own, the one going on to exec, is
/// launchd's.
fn orphan() -> io::Result<()> {
	process::new_session()?;
	// SAFETY: `fork` is async-signal-safe.
	match unsafe { libc::fork() } {
		-1 => Err(io::Error::last_os_error()),
		0 => Ok(()),
		// SAFETY: ends the first child without running any more of this
		// process's code.
		_ => unsafe { libc::_exit(0) },
	}
}

/// Runs sandbox `name`'s governor until the tab has no processes left or a
/// signal ends it. Its first line on standard output tells the launcher that
/// started it [`READY`], or why not.
pub(super) fn govern(name: &str) -> ExitCode {
	let governor = Governor::new(name);
	let said = match &governor {
		Ok(_) => String::from(READY),
		Err(error) => error.to_string(),
	};
	let _ = writeln!(io::stdout(), "{said}");
	match governor {
		Ok(Some(governor)) => governor.run(),
		// Another governor has the tab.
		Ok(None) => ExitCode::SUCCESS,
		Err(_) => ExitCode::FAILURE,
	}
}

/// One of the tab's processes, as the governor last listed them.
struct Member {
	/// Its id.
	pid:    u32,
	/// Its parent's place in the list; `None` for a root.
	parent: Option<usize>,
}

/// What the tab's processes use together at a look.
struct Usage {
	/// CPU time, reaped children's included, in Mach ticks.
	cpu:     u64,
	/// Memory footprint, in bytes.
	memory:  u64,
	/// The process with the largest footprint.
	largest: Option<u32>,
}

/// What the root helper was asked to hold one of the tab's processes to.
struct Capped {
	/// When the process started ([`start`]).
	start:   u64,
	/// Its own CPU time when the level was last worked out, in Mach ticks.
	cpu:     u64,
	/// The CPU cap asked for, in percent of one CPU; `None`: none.
	percent: Option<u8>,
	/// The memory limit asked for, in MiB (0: none); `None`: not asked.
	memory:  Option<u32>,
	/// The look that last listed it.
	seen:    u64,
}

/// The root helper's socket, connected (`super::helper`).
struct Helper {
	/// The socket, read a line at a time.
	stream: BufReader<UnixStream>,
	/// Room for an answer.
	answer: String,
}

impl Helper {
	/// The helper, when one answers on [`crate::limits::helper_socket`].
	fn reach() -> Option<Self> {
		let stream = UnixStream::connect(crate::limits::helper_socket()).ok()?;
		// launchd starts it on the first request; one that hangs is gone.
		stream.set_read_timeout(Some(Duration::from_secs(2))).ok()?;
		Some(Self { stream: BufReader::new(stream), answer: String::new() })
	}

	/// Asks it for `request`: whether it did it.
	///
	/// # Errors
	/// When the helper is gone.
	fn ask(&mut self, request: Request) -> io::Result<bool> {
		writeln!(self.stream.get_mut(), "{request}")?;
		self.answer.clear();
		if self.stream.read_line(&mut self.answer)? == 0 {
			return Err(io::ErrorKind::UnexpectedEof.into());
		}
		Ok(self.answer == "ok\n")
	}
}

/// A tab's governor ([`govern`]).
struct Governor {
	/// The sandbox's name, the mark's value.
	name:     String,
	/// Its state directory.
	state:    PathBuf,
	/// Its governor lock, held while the governor runs.
	_lock:    File,
	/// The tab's ceilings: the newest pane's.
	limits:   Limits,
	/// When the tab's first pane started ([`started`]): a process launchd
	/// adopted that started before can't be the tab's.
	since:    u64,
	/// launchd's children looked at, by id: whether each bears the tab's
	/// mark, and the look it was last seen at.
	adopted:  HashMap<u32, (bool, u64)>,
	/// The looks so far.
	looks:    u64,
	/// The tab's processes, each after its parent ([`Governor::list`]).
	tree:     Vec<Member>,
	/// Those of [`Governor::tree`] stopped or left stopped by the last
	/// [`Governor::stop`].
	held:     Vec<bool>,
	/// Those the governor stopped, in the order it did.
	stopped:  Vec<u32>,
	/// Room for a process's children.
	room:     Vec<libc::pid_t>,
	/// Paces the stops.
	throttle: Throttle,
	/// A Mach tick's length, `proc_pid_rusage`'s unit of CPU time:
	/// nanoseconds = ticks × `.0` / `.1`.
	timebase: (u64, u64),
	/// This Mac's logical CPUs: the most CPU time the tab can use per second.
	cpus:     f64,
	/// This user's id.
	uid:      libc::uid_t,
	/// The root helper, while one answers.
	helper:   Option<Helper>,
	/// When to try reaching the helper next while none answers.
	reach:    Instant,
	/// The tab's processes the helper was asked about, by id.
	capped:   HashMap<u32, Capped>,
	/// Each listed process's own CPU time at this look, in Mach ticks, in
	/// [`Governor::tree`]'s order.
	own:      Vec<u64>,
	/// Room for the processes' CPU use, in percent of one CPU.
	demand:   Vec<f64>,
	/// The CPU cap the tab's processes share, in percent of one CPU, as
	/// [`level`] last worked it out ([`Governor::level_in_force`]).
	level:    f64,
	/// When the level was last worked out, and the tab's CPU time then (in
	/// Mach ticks); `None` before the helper's first look.
	leveled:  Option<(Instant, u64)>,
	/// The CPU time the caps didn't hold over the window last leveled, and
	/// that window's length, until the throttle judges it.
	missed:   Option<(Duration, Duration)>,
}

impl Governor {
	/// The governor of sandbox `name`, its lock taken; `None` when another
	/// holds it.
	fn new(name: &str) -> Result<Option<Self>, Error> {
		signal::catch(&STOPPING).map_err(io("can't watch for signals"))?;
		let state = super::state_dir(name).ok_or(Error::NoCache)?;
		let lock = governor_lock(&state)?;
		if !take(&lock)? {
			return Ok(None);
		}
		let cpus = std::thread::available_parallelism()
			.map_or(1, |cpus| u32::try_from(cpus.get()).unwrap_or(u32::MAX));
		Ok(Some(Self {
			name: name.to_owned(),
			state,
			_lock: lock,
			limits: Limits::NONE,
			since: u64::MAX,
			adopted: HashMap::new(),
			looks: 0,
			tree: Vec::new(),
			held: Vec::new(),
			stopped: Vec::new(),
			room: vec![0; ROOM],
			throttle: Throttle::default(),
			timebase: timebase(),
			cpus: f64::from(cpus),
			uid: stencil_os::user::uid(),
			helper: None,
			reach: Instant::now(),
			capped: HashMap::new(),
			own: Vec::new(),
			demand: Vec::new(),
			level: f64::INFINITY,
			leveled: None,
			missed: None,
		}))
	}

	/// Governs the tab until it has no processes left or a signal ends the
	/// governor.
	fn run(mut self) -> ExitCode {
		let mut run = PERIOD;
		// The tab's CPU time at the last look, and when that was.
		let mut last: Option<(Instant, u64)> = None;
		loop {
			if let Some(signal) = signal::wait(Some(run)).first(&STOPPING) {
				return ended(signal);
			}
			let roots = self.roots();
			if roots.is_empty() && self.leave() {
				return ExitCode::SUCCESS;
			}
			self.list(&roots);
			let usage = self.usage();
			if let Some(memory) = self.limits.memory_mib
				&& usage.memory > u64::from(memory.get()) << 20
				&& let Some(largest) = usage.largest
			{
				let _ = process::signal(largest, Signal::Kill);
			}
			let now = Instant::now();
			self.cap(now, usage.cpu);
			run = PERIOD;
			let capping = self.helper.is_some() && self.level_in_force() < MOST;
			let missed = self.missed.take();
			if let Some(cpus) = self.limits.cpus {
				// Under kernel caps the tab is judged a window at a time on
				// what they didn't hold (processes too new or too short-lived
				// to be capped), which the level leaves room for: a capped
				// process uses its cap's worth of each window whatever, so
				// stopping it for its own use only delays it. Otherwise each
				// look, on all the tab used.
				let judged = if capping {
					missed
				} else {
					last.map(|(then, before)| {
						let wall = now - then;
						let used = duration(usage.cpu.saturating_sub(before), self.timebase);
						(used.min(wall.mul_f64(self.cpus)), wall)
					})
				};
				let plan = judged.map(|(used, wall)| {
					let credit = if capping { WINDOW } else { PERIOD };
					self
						.throttle
						.next(used, wall, f64::from(cpus.get()), credit)
				});
				let stop = plan.as_ref().map_or(Duration::ZERO, |plan| plan.stop);
				if !capping && let Some(plan) = plan {
					run = plan.run;
				}
				if !stop.is_zero() {
					self.stop();
					let caught = signal::wait(Some(stop));
					self.resume();
					if let Some(signal) = caught.first(&STOPPING) {
						return ended(signal);
					}
				}
			}
			last = Some((now, usage.cpu));
		}
	}

	/// The tab's roots: each live pane's program, then each process launchd
	/// adopted that bears the tab's mark. Takes the newest pane's ceilings
	/// and forgets the panes gone.
	fn roots(&mut self) -> Vec<u32> {
		let mut roots = Vec::new();
		let mut gone = Vec::new();
		let mut newest = 0;
		for (pid, pane) in self.panes() {
			// A pane gone before the first look still started the tab and set
			// its ceilings: what it left behind may be launchd's already.
			self.since = self.since.min(pane.started);
			if pane.started >= newest {
				newest = pane.started;
				self.limits = pane.limits;
			}
			if started(pid) == Some(pane.started) {
				roots.push(pid);
			} else {
				gone.push(pid);
			}
		}
		if !gone.is_empty()
			&& let Ok(_turn) = super::lock(&self.state)
		{
			// A launcher may have noted a new pane of the same id meanwhile.
			for (pid, pane) in self.panes() {
				if gone.contains(&pid) && started(pid) != Some(pane.started) {
					let _ = fs::remove_file(self.note(pid));
				}
			}
		}
		self.looks += 1;
		let look = self.looks;
		let mut room = std::mem::take(&mut self.room);
		for pid in process::children(LAUNCHD, &mut room) {
			let marked = match self.adopted.get(&pid) {
				Some(&(marked, _)) => marked,
				None => self.bears_mark(pid),
			};
			self.adopted.insert(pid, (marked, look));
			if marked {
				roots.push(pid);
			}
		}
		self.room = room;
		self.adopted.retain(|_, &mut (_, seen)| seen == look);
		roots
	}

	/// The panes noted, by process id.
	fn panes(&self) -> Vec<(u32, Pane)> {
		let Ok(entries) = fs::read_dir(self.state.join(PANES)) else {
			return Vec::new();
		};
		entries
			.filter_map(|entry| {
				let entry = entry.ok()?;
				let pid = entry.file_name().to_str()?.parse().ok()?;
				let pane = Pane::read(&fs::read_to_string(entry.path()).ok()?)?;
				Some((pid, pane))
			})
			.collect()
	}

	/// Pane `pid`'s note.
	fn note(&self, pid: u32) -> PathBuf {
		self.state.join(PANES).join(pid.to_string())
	}

	/// Whether process `pid`, one launchd adopted, is the tab's: this user's,
	/// started since the tab's first pane, and bearing its mark.
	fn bears_mark(&self, pid: u32) -> bool {
		let Some(info) = bsd_info(pid) else {
			return false;
		};
		if info.pbi_uid != self.uid || start(&info) < self.since {
			return false;
		}
		let mark = format!("{MARK}={}", self.name);
		crate::daemon::process::environ(pid).contains(&mark)
	}

	/// Whether the governor may exit, the tab having no processes left: so
	/// when no pane is live either while launchers wait their turn (none can
	/// note one meanwhile); the notes are forgotten then.
	fn leave(&self) -> bool {
		let Ok(_turn) = super::lock(&self.state) else {
			return false;
		};
		let panes = self.panes();
		if panes
			.iter()
			.any(|&(pid, pane)| started(pid) == Some(pane.started))
		{
			return false;
		}
		for (pid, _) in panes {
			let _ = fs::remove_file(self.note(pid));
		}
		true
	}

	/// Lists the tab's processes into [`Governor::tree`], each after its
	/// parent: `roots`, then what is below them (never the governor).
	fn list(&mut self, roots: &[u32]) {
		let me = std::process::id();
		let (tree, room) = (&mut self.tree, &mut self.room);
		tree.clear();
		tree.extend(roots.iter().map(|&pid| Member { pid, parent: None }));
		let mut next = 0;
		while let Some(&Member { pid, .. }) = tree.get(next) {
			for child in process::children(pid, room) {
				// A reused id could make a cycle.
				if child != me && !tree.iter().any(|member| member.pid == child) {
					tree.push(Member { pid: child, parent: Some(next) });
				}
			}
			next += 1;
		}
	}

	/// What the listed processes use together; notes each one's own CPU
	/// time in [`Governor::own`].
	fn usage(&mut self) -> Usage {
		let mut usage = Usage { cpu: 0, memory: 0, largest: None };
		let mut most = 0;
		self.own.clear();
		for member in &self.tree {
			let Some(info) = rusage(member.pid) else {
				self.own.push(0);
				continue;
			};
			let own = info.ri_user_time + info.ri_system_time;
			self.own.push(own);
			usage.cpu += own + info.ri_child_user_time + info.ri_child_system_time;
			usage.memory += info.ri_phys_footprint;
			if info.ri_phys_footprint > most {
				most = info.ri_phys_footprint;
				usage.largest = Some(member.pid);
			}
		}
		usage
	}

	/// Has the root helper hold each listed process to the tab's ceilings
	/// (its CPU cap at the shared [`level`] and the tab's memory), asking
	/// about a process only when what it is held to changes; reaches for the
	/// helper every [`REACH`] while none answers.
	///
	/// Every [`WINDOW`] it works the level out again from what each process
	/// used, leaving [`room`] for what the caps didn't hold of the tab's CPU
	/// time `total` (in Mach ticks), which it notes for the throttle
	/// ([`Governor::missed`]).
	fn cap(&mut self, now: Instant, total: u64) {
		if self.helper.is_none() && now >= self.reach {
			self.reach = now + REACH;
			self.helper = Helper::reach();
		}
		// Put back once all is asked; dropped when it fails.
		let Some(mut helper) = self.helper.take() else {
			return;
		};
		let look = self.looks;
		let (leveled, before) = *self.leveled.get_or_insert((now, total));
		let elapsed = now - leveled;
		let level_again = elapsed >= WINDOW;
		let mut held = Duration::ZERO;
		self.demand.clear();
		for (member, &own) in self.tree.iter().zip(&self.own) {
			let capped = match self.capped.entry(member.pid) {
				Entry::Occupied(capped) => capped.into_mut(),
				Entry::Vacant(fresh) => {
					let Some(start) = started(member.pid) else {
						continue;
					};
					fresh.insert(Capped { start, cpu: own, percent: None, memory: None, seen: look })
				},
			};
			capped.seen = look;
			if level_again {
				let used = duration(own.saturating_sub(capped.cpu), self.timebase);
				held += used;
				self.demand.push(percent(used, elapsed));
				capped.cpu = own;
			}
		}
		self.capped.retain(|_, capped| capped.seen == look);
		if level_again {
			// A process that joined the tab brings its past CPU time: never
			// more than the Mac could have given meanwhile.
			let used =
				duration(total.saturating_sub(before), self.timebase).min(elapsed.mul_f64(self.cpus));
			let missed = used.saturating_sub(held);
			self.leveled = Some((now, total));
			self.missed = Some((missed, elapsed));
			self.level = match self.limits.cpus {
				Some(cpus) => {
					let room = room(f64::from(cpus.get()) * 100.0, percent(missed, elapsed));
					level(self.level_in_force(), &mut self.demand, room)
				},
				None => f64::INFINITY,
			};
		}
		let (level, memory) =
			(self.level_in_force(), self.limits.memory_mib.map_or(0, NonZeroU32::get));
		for member in &self.tree {
			let Some(capped) = self.capped.get_mut(&member.pid) else {
				continue;
			};
			let (pid, start) = (member.pid, capped.start);
			let percent = cap_for(level, capped.percent);
			let asks = [
				percent.map(|percent| Request::Cpu { pid, start, percent }),
				// Never asked reads as no limit: lifting none asks nothing.
				(capped.memory.unwrap_or(0) != memory).then_some(Request::Memory {
					pid,
					start,
					mib: memory,
				}),
			];
			for request in asks.into_iter().flatten() {
				// Noted whatever the answer: a process the helper refuses (a
				// setuid one) isn't asked about again.
				match request {
					Request::Cpu { percent, .. } => capped.percent = Some(percent),
					Request::Memory { mib, .. } => capped.memory = Some(mib),
				}
				if helper.ask(request).is_err() {
					return;
				}
			}
		}
		self.helper = Some(helper);
	}

	/// The CPU cap the tab's processes share now, in percent of one CPU:
	/// the level last worked out, never past the tab's vCPUs (the whole
	/// ceiling until the first is); unbounded without a CPU ceiling.
	fn level_in_force(&self) -> f64 {
		self
			.limits
			.cpus
			.map_or(f64::INFINITY, |cpus| self.level.min(f64::from(cpus.get()) * 100.0))
	}

	/// Stops the listed processes, each only once its parent has stopped (a
	/// root's parent isn't the tab's), so no parent waiting on a child sees it
	/// stop. One stopped already (Ctrl+Z) is left so; one traced (a
	/// debugger's) is left running, and so is what is below it.
	fn stop(&mut self) {
		self.held.clear();
		for member in &self.tree {
			let hold = member.parent.is_none_or(|parent| self.held[parent])
				&& match bsd_info(member.pid) {
					Some(info) if info.pbi_status == libc::SSTOP => true,
					Some(info) if info.pbi_flags & TRACED != 0 => false,
					Some(_) => {
						let stopped = process::signal(member.pid, Signal::Stop).is_ok();
						if stopped {
							self.stopped.push(member.pid);
						}
						stopped
					},
					None => false,
				};
			self.held.push(hold);
		}
	}

	/// Continues what [`Governor::stop`] stopped, children before their
	/// parents.
	fn resume(&mut self) {
		for pid in self.stopped.drain(..).rev() {
			let _ = process::signal(pid, Signal::Continue);
		}
	}
}

/// `ticks` of `proc_pid_rusage` CPU time as a duration, Mach ticks being
/// `timebase.0 / timebase.1` nanoseconds long ([`timebase`]).
fn duration(ticks: u64, timebase: (u64, u64)) -> Duration {
	let (numer, denom) = timebase;
	let nanos = u128::from(ticks) * u128::from(numer) / u128::from(denom);
	Duration::from_nanos(u64::try_from(nanos).unwrap_or(u64::MAX))
}

/// `used` CPU time over `over` wall time, in percent of one CPU.
fn percent(used: Duration, over: Duration) -> f64 {
	used.as_secs_f64() / over.as_secs_f64().max(f64::MIN_POSITIVE) * 100.0
}

/// The governor's exit code when `signal` ended it.
fn ended(signal: libc::c_int) -> ExitCode {
	ExitCode::from(u8::try_from(128 + signal).unwrap_or(1))
}

/// Process `pid`'s resource use (`proc_pid_rusage`); `None` when it is gone
/// (a zombie still answers).
fn rusage(pid: u32) -> Option<libc::rusage_info_v4> {
	let pid = libc::c_int::try_from(pid).ok()?;
	// SAFETY: plain data, valid all zeroes.
	let mut info: libc::rusage_info_v4 = unsafe { std::mem::zeroed() };
	// SAFETY: `info` is the `RUSAGE_INFO_V4` record the call fills.
	let read = unsafe { libc::proc_pid_rusage(pid, libc::RUSAGE_INFO_V4, (&raw mut info).cast()) };
	(read == 0).then_some(info)
}

/// The Mach tick's length as nanoseconds = ticks × `.0` / `.1`.
#[expect(deprecated, reason = "libc points at the mach2 crate for this one call")]
fn timebase() -> (u64, u64) {
	let mut info = libc::mach_timebase_info { numer: 0, denom: 0 };
	// SAFETY: fills the record it is given.
	let read = unsafe { libc::mach_timebase_info(&raw mut info) };
	if read == 0 && info.denom != 0 {
		(u64::from(info.numer), u64::from(info.denom))
	} else {
		(1, 1)
	}
}

/// The CPU cap all of a tab's processes share next, in percent of one CPU,
/// under a ceiling of `cpus` (percent too): from `current`, the cap they
/// shared, and `demand`, what each used over the last [`WINDOW`] (sorted
/// here).
///
/// Using more than the ceiling together, the max-min fair level: those
/// using least keep what they use, the rest share what is left alike. Under
/// it, those using nearly all their cap ([`SATURATED`]) want more and share
/// what is left on top of `current`, half of it at a time; with none wanting
/// more, `current` holds, or the whole ceiling, for any one of them to use,
/// once they use under half of it.
fn level(current: f64, demand: &mut [f64], cpus: f64) -> f64 {
	let total: f64 = demand.iter().sum();
	if total > cpus {
		demand.sort_unstable_by(f64::total_cmp);
		let mut left = cpus;
		for (index, &used) in demand.iter().enumerate() {
			let share = left / count(demand.len() - index);
			if used > share {
				return share;
			}
			left -= used;
		}
	}
	let wanting = demand
		.iter()
		.filter(|&&used| used >= current * SATURATED)
		.count();
	if wanting == 0 {
		// A quiet tab may use its whole ceiling in any one process again;
		// one merely measured a little under its caps keeps them.
		if total < cpus / 2.0 {
			cpus
		} else {
			current.min(cpus)
		}
	} else {
		// Half the slack at a time: what a window measures wobbles (a process
		// whose cap just fell waits for its next second), and handing all of
		// a dip back at once overshoots the ceiling the window after.
		(current + (cpus - total).max(0.0) / count(wanting) / 2.0).min(cpus)
	}
}

/// What the tab's capped processes may share of its `ceiling` (percent of
/// one CPU) next window: what the caps didn't hold last window (`missed`,
/// percent: processes too new or too short-lived to be capped) taken off,
/// never under one percent.
fn room(ceiling: f64, missed: f64) -> f64 {
	(ceiling - missed).max(1.0)
}

/// `n` processes as a number to divide by.
fn count(n: usize) -> f64 {
	f64::from(u32::try_from(n).unwrap_or(u32::MAX))
}

/// The CPU cap to ask the helper for, for a process held to `asked`
/// (`None`: no cap), the tab's processes sharing `level`; `None` to ask
/// nothing.
///
/// Nothing when the cap would change by less than a tenth: lowered, a
/// process past its new cap waits for the next second. Nothing for a
/// process without a cap while the level is past what the kernel takes
/// ([`MOST`]): capped, it could never use more than that again, so it stays
/// to the stops.
fn cap_for(level: f64, asked: Option<u8>) -> Option<u8> {
	if level >= MOST && asked.is_none() {
		return None;
	}
	#[expect(
		clippy::cast_possible_truncation,
		clippy::cast_sign_loss,
		reason = "clamped into a u8's range"
	)]
	let cap = level.round().clamp(1.0, MOST) as u8;
	match asked {
		Some(asked) if u16::from(cap.abs_diff(asked)) * 10 < u16::from(asked) => None,
		_ => Some(cap),
	}
}

/// Holds a group of processes to `cpus` CPUs on average by stopping it: fed
/// the CPU time the group used since the last look, says how long to stop it
/// now and how long to let it run after.
#[derive(Default)]
struct Throttle {
	/// CPU seconds used beyond the allowance; below zero, allowance unused
	/// (a credit's worth at most, so a long idle doesn't buy a long burst).
	debt:    f64,
	/// How long the last plan stopped the group.
	stopped: Duration,
}

/// What [`Throttle::next`] says to do.
#[derive(Debug, PartialEq)]
struct Plan {
	/// How long to stop the group now; zero: not at all.
	stop: Duration,
	/// How long to let it run after, before the next look.
	run:  Duration,
}

impl Throttle {
	/// The plan after the group used `used` CPU time over `wall` (its last
	/// stop and run) under a ceiling of `cpus`, banking at most `credit`'s
	/// worth of allowance it left unused: a stop that pays back what it used
	/// beyond the ceiling ([`MAX_STOP`] at most), then a run short enough
	/// that, at the rate it ran at, it uses about a [`PERIOD`]'s allowance
	/// ([`MIN_RUN`] at least).
	fn next(&mut self, used: Duration, wall: Duration, cpus: f64, credit: Duration) -> Plan {
		let period = PERIOD.as_secs_f64();
		self.debt = (self.debt + used.as_secs_f64() - cpus * wall.as_secs_f64())
			.max(-cpus * credit.as_secs_f64());
		let ran = wall.saturating_sub(self.stopped).as_secs_f64();
		let rate = if ran > 0.0 {
			used.as_secs_f64() / ran
		} else {
			0.0
		};
		let run = if rate > cpus {
			Duration::from_secs_f64(period * cpus / rate).max(MIN_RUN)
		} else {
			PERIOD
		};
		let stop = if self.debt > 0.0 {
			Duration::from_secs_f64(self.debt / cpus).min(MAX_STOP)
		} else {
			Duration::ZERO
		};
		self.stopped = stop;
		Plan { stop, run }
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	/// Plays a group that uses `busy` CPUs while it runs against a throttle
	/// of `cpus` for 30 s of wall time; the CPUs it used on average.
	fn average(busy: f64, cpus: f64) -> f64 {
		let mut throttle = Throttle::default();
		let (mut used, mut wall) = (Duration::ZERO, Duration::ZERO);
		let mut plan = Plan { stop: Duration::ZERO, run: PERIOD };
		while wall < Duration::from_secs(30) {
			let spent = plan.run.mul_f64(busy);
			let elapsed = plan.stop + plan.run;
			used += spent;
			wall += elapsed;
			plan = throttle.next(spent, elapsed, cpus, PERIOD);
		}
		used.as_secs_f64() / wall.as_secs_f64()
	}

	/// A group under its ceiling is never stopped; one over it is held to it
	/// on average, however far over.
	#[test]
	fn a_group_is_held_to_its_ceiling() {
		let mut throttle = Throttle::default();
		for _ in 0..20 {
			let plan = throttle.next(Duration::from_millis(150), PERIOD, 2.0, PERIOD);
			assert_eq!(plan, Plan { stop: Duration::ZERO, run: PERIOD });
		}
		for (busy, cpus) in [(4.0, 1.0), (16.0, 2.0), (1.0, 1.0), (3.0, 2.0)] {
			let average = average(busy, cpus);
			assert!((average - cpus).abs() < 0.03 * cpus, "{busy} on {cpus}: {average}");
		}
	}

	/// A long idle banks a period's allowance at most: the burst after it is
	/// stopped soon, and never for longer than [`MAX_STOP`].
	#[test]
	fn idle_time_buys_one_period() {
		let mut throttle = Throttle::default();
		let idle = throttle.next(Duration::ZERO, Duration::from_secs(60), 1.0, PERIOD);
		assert_eq!(idle.stop, Duration::ZERO);
		let burst = throttle.next(Duration::from_millis(300), PERIOD, 1.0, PERIOD);
		assert!(burst.stop >= Duration::from_millis(99), "{burst:?}");
		let flood = throttle.next(Duration::from_secs(60), PERIOD, 1.0, PERIOD);
		assert_eq!(flood.stop, MAX_STOP);
	}

	/// Under kernel caps the level leaves room for what they don't hold: a
	/// capped process sharing one CPU with steady uncapped work (short-lived
	/// processes) settles where the two use it together, and the throttle,
	/// judging the uncapped part, never stops the tab for it; uncapped work
	/// past the ceiling on its own it stops.
	#[test]
	fn caps_leave_room_for_what_they_dont_hold() {
		let (mut current, mut throttle) = (MOST, Throttle::default());
		for _ in 0..20 {
			let mut demand = [400.0_f64.min(current)];
			current = level(current, &mut demand, room(100.0, 30.0));
			let plan = throttle.next(Duration::from_millis(300), WINDOW, 1.0, WINDOW);
			assert_eq!(plan.stop, Duration::ZERO);
		}
		assert!((current - 70.0).abs() < 0.5, "{current}");
		let swarm = throttle.next(Duration::from_millis(2500), WINDOW, 1.0, WINDOW);
		assert!(!swarm.stop.is_zero());
	}

	/// The shared cap settles where the processes use the ceiling together,
	/// the lightest keeping what they use, and stays there; it rises again
	/// once some want less.
	#[test]
	fn the_cap_level_settles_at_a_fair_share() {
		// Each window every process uses what it wants, up to the cap.
		let settle = |wants: &[f64], mut current: f64| {
			let mut levels = Vec::new();
			for _ in 0..20 {
				let mut demand: Vec<f64> = wants.iter().map(|&want| want.min(current)).collect();
				current = level(current, &mut demand, 100.0);
				levels.push(current);
			}
			assert!(
				levels[10..]
					.iter()
					.all(|&later| (later - current).abs() < 0.5),
				"{levels:?}"
			);
			current
		};
		assert!((settle(&[400.0, 400.0, 0.0], MOST) - 50.0).abs() < 0.5);
		assert!((settle(&[10.0, 400.0], MOST) - 90.0).abs() < 0.5);
		assert!((settle(&[30.0, 30.0], MOST) - 100.0).abs() < 0.5);
		// Held to 50 each, one quits: the other may take the whole ceiling.
		assert!((settle(&[400.0, 0.0], 50.0) - 100.0).abs() < 0.5);
	}

	/// What a window measures of each capped process wobbles around what it
	/// used; the tab still uses its ceiling on average, not more.
	#[test]
	fn a_wobbling_measure_keeps_the_tab_at_its_ceiling() {
		let wobble = [1.0, 0.7, 1.3, 1.0, 0.8, 1.2];
		let mut current = MOST;
		let mut used = 0.0;
		for window in 0..300 {
			let caps = [200.0_f64.min(current), 200.0_f64.min(current)];
			used += caps.iter().sum::<f64>();
			let mut demand = [caps[0] * wobble[window % 6], caps[1] * wobble[(window + 3) % 6]];
			current = level(current, &mut demand, 100.0);
		}
		let average = used / 300.0;
		assert!((95.0..105.0).contains(&average), "{average}");
	}

	/// A cap is asked for only when it moves by a tenth or more, and a
	/// process without one gets none while the level is past what the
	/// kernel takes.
	#[test]
	fn caps_are_asked_for_sparingly() {
		assert_eq!(cap_for(50.0, None), Some(50));
		assert_eq!(cap_for(52.0, Some(50)), None);
		assert_eq!(cap_for(60.0, Some(50)), Some(60));
		assert_eq!(cap_for(0.2, None), Some(1));
		assert_eq!(cap_for(800.0, None), None);
		assert_eq!(cap_for(800.0, Some(100)), Some(255));
	}
}
