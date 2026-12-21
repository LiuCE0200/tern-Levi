//! The macOS sandbox's root helper: puts the kernel's per-process CPU and
//! memory caps, which only root may set on another process, on the tabs'
//! processes for their governors (`super::macos`).
//!
//! launchd runs it as root (`tern sandbox --helper`, Tern's launch daemon
//! [`crate::limits::HELPER`]) when a governor connects to its socket, which
//! launchd made for every local user, and it exits once a minute passes with no
//! governor connected. Run by hand as root (`sudo tern sandbox --helper`, as
//! a development build has no launch daemon), it makes the socket itself and
//! runs until stopped.
//!
//! A governor writes one [`Request`] per line and reads one answer per line:
//! `ok`, or `no <why>`. The helper acts only on a process of the governor's
//! user (the socket's peer): one whose real, effective and saved user ids are
//! the peer's, that changed no credentials since its last `exec` (setuid),
//! and that started when the request says, so an id the system has given
//! another process since is left alone ([`owned`]).

use std::{
	ffi::{c_char, c_int, c_void},
	fmt, fs,
	io::{self, BufRead as _, BufReader, Read as _, Write as _},
	os::{
		fd::{AsRawFd as _, FromRawFd as _},
		unix::{
			fs::PermissionsExt as _,
			net::{UnixListener, UnixStream},
		},
	},
	process::ExitCode,
	sync::{
		Arc,
		atomic::{AtomicUsize, Ordering},
	},
	time::Duration,
};

use stencil_os::process::bsd_info;
use stencil_trace::errln;

/// The helper's option, after `tern sandbox` ([`crate::limits::HELPER`]'s
/// arguments).
pub(super) const HELPER_FLAG: &str = "--helper";
/// How long the helper launchd started waits for a governor before it
/// exits, none being connected.
const IDLE: Duration = Duration::from_mins(1);
/// The longest request line, newline included.
const LINE: u64 = 128;
/// `PROC_FLAG_SYSTEM` (`sys/proc_info.h`): a system process.
const SYSTEM: u32 = 1;
/// `PROC_FLAG_PSUGID` (`sys/proc_info.h`): changed credentials since its
/// last `exec`.
const SUGID: u32 = 0x2000;

/// `proc_policy_cpuusage_attr_t` (`sys/process_policy.h`).
#[repr(C)]
struct CpuUsage {
	/// What the kernel does past the limit: `PROC_POLICY_RSRCACT_THROTTLE`.
	action:     u32,
	/// The limit, in percent of one CPU over each interval.
	percentage: u32,
	/// The interval, in seconds.
	interval:   u64,
	/// Unused for a throttle.
	deadline:   u64,
}

/// `memorystatus_memlimit_properties_t` (`sys/kern_memorystatus.h`).
#[repr(C)]
struct MemoryLimits {
	/// The footprint limit while the process is active, in MiB; -1: none.
	active:        i32,
	/// `MEMORYSTATUS_MEMLIMIT_ATTR_FATAL` or 0.
	active_attr:   u32,
	/// The limit while it is inactive.
	inactive:      i32,
	/// As `active_attr`.
	inactive_attr: u32,
}

/// `PROC_POLICY_SCOPE_PROCESS` (`sys/process_policy.h`).
const SCOPE_PROCESS: c_int = 1;
/// `PROC_POLICY_ACTION_SET`: the one action root may take on another
/// process's CPU limit (`APPLY` and `RESTORE` are for the process itself).
const ACTION_SET: c_int = 10;
/// `PROC_POLICY_RESOURCE_USAGE`.
const RESOURCE_USAGE: c_int = 4;
/// `PROC_POLICY_RUSAGE_CPU`.
const RUSAGE_CPU: c_int = 3;
/// `PROC_POLICY_RSRCACT_THROTTLE`.
const THROTTLE: u32 = 1;
/// `MEMORYSTATUS_CMD_SET_MEMLIMIT_PROPERTIES` (`sys/kern_memorystatus.h`).
const SET_MEMLIMIT_PROPERTIES: u32 = 7;
/// `MEMORYSTATUS_MEMLIMIT_ATTR_FATAL`: the kernel kills the process past
/// its limit.
const FATAL: u32 = 1;

unsafe extern "C" {
	/// `process_policy(2)`, which `proc_setcpu_percentage` calls for the
	/// calling process alone.
	fn __process_policy(
		scope: c_int,
		action: c_int,
		policy: c_int,
		policy_subtype: c_int,
		attrp: *mut c_void,
		target_pid: libc::pid_t,
		target_threadid: u64,
	) -> c_int;
	/// `memorystatus_control(2)`.
	fn memorystatus_control(
		command: u32,
		pid: i32,
		flags: u32,
		buffer: *mut c_void,
		buffersize: usize,
	) -> c_int;
	/// Hands over the sockets launchd made for this job as `name`
	/// (`launch.h`): 0, or `ESRCH` when launchd didn't start this process.
	fn launch_activate_socket(name: *const c_char, fds: *mut *mut c_int, count: *mut usize)
	-> c_int;
}

/// A governor's request to the helper, one line on its socket.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Request {
	/// `cpu <pid> <start> <percent>`: hold the process to `percent` (1–255)
	/// of one CPU per second, by blocking it once it used that much. The
	/// kernel can't lift this or raise it past 255 later.
	Cpu {
		/// The process.
		pid:     u32,
		/// When it started, in microseconds since the epoch.
		start:   u64,
		/// Of one CPU.
		percent: u8,
	},
	/// `memory <pid> <start> <mib>`: kill the process once its footprint
	/// passes `mib` MiB (its jetsam limit); 0 lifts it.
	Memory {
		/// The process.
		pid:   u32,
		/// When it started, in microseconds since the epoch.
		start: u64,
		/// The limit; 0: none.
		mib:   u32,
	},
}

/// Its line, without the newline.
impl fmt::Display for Request {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		match *self {
			Self::Cpu { pid, start, percent } => write!(f, "cpu {pid} {start} {percent}"),
			Self::Memory { pid, start, mib } => write!(f, "memory {pid} {start} {mib}"),
		}
	}
}

impl Request {
	/// Reads a request's line (without the newline); `None` when it is none.
	fn read(line: &str) -> Option<Self> {
		let mut words = line.split(' ');
		let (verb, pid, start) =
			(words.next()?, words.next()?.parse().ok()?, words.next()?.parse().ok()?);
		let value = words.next()?;
		if words.next().is_some() {
			return None;
		}
		match verb {
			"cpu" => {
				let percent = value.parse().ok().filter(|&percent| percent > 0)?;
				Some(Self::Cpu { pid, start, percent })
			},
			"memory" => Some(Self::Memory { pid, start, mib: value.parse().ok()? }),
			_ => None,
		}
	}

	/// The process it is about and when that started.
	const fn process(self) -> (u32, u64) {
		match self {
			Self::Cpu { pid, start, .. } | Self::Memory { pid, start, .. } => (pid, start),
		}
	}
}

/// Runs the helper: until a minute passes with no governor connected when
/// launchd started it, else until stopped.
pub(super) fn serve() -> ExitCode {
	match listen() {
		Ok(()) => ExitCode::SUCCESS,
		Err(error) => {
			errln!(
				"{}",
				stencil_i18n::tr!(
					"cli.sandbox_helper.tern_sandbox_helper",
					error = stencil_i18n::Arg::display(&error),
				)
			);
			ExitCode::FAILURE
		},
	}
}

/// Serves governors on the helper's socket, each on a thread of its own.
fn listen() -> io::Result<()> {
	let (listener, launched) = listener()?;
	let connected = Arc::new(AtomicUsize::new(0));
	loop {
		if launched && !ready(&listener, IDLE)? {
			if connected.load(Ordering::SeqCst) == 0 {
				return Ok(());
			}
			continue;
		}
		let stream = match listener.accept() {
			Ok((stream, _)) => stream,
			Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
			Err(error) => return Err(error),
		};
		connected.fetch_add(1, Ordering::SeqCst);
		let connected = Arc::clone(&connected);
		let served = stencil_thread::Builder::new("sandbox-helper", stencil_thread::Qos::User).spawn(
			move || {
				serve_governor(&stream);
				connected.fetch_sub(1, Ordering::SeqCst);
			},
		);
		if let Err(error) = served {
			errln!(
				"{}",
				stencil_i18n::tr!(
					"cli.sandbox_helper.tern_sandbox_helper_can_t_serve_a",
					error = stencil_i18n::Arg::display(&error),
				)
			);
		}
	}
}

/// The helper's socket and whether launchd made it: launchd's when it
/// started the helper, else one made here at [`crate::limits::HELPER`]'s
/// path, open to every local user.
fn listener() -> io::Result<(UnixListener, bool)> {
	if let Some(listener) = launchd_listener()? {
		return Ok((listener, true));
	}
	let path = crate::limits::helper_socket();
	match fs::remove_file(&path) {
		Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
		_ => {},
	}
	let listener = UnixListener::bind(&path)?;
	fs::set_permissions(&path, fs::Permissions::from_mode(0o666))?;
	Ok((listener, false))
}

/// The socket launchd made for this job (`Listener` in its plist,
/// [`stencil_platform::daemon_plist`]); `None` when launchd didn't start
/// this process.
fn launchd_listener() -> io::Result<Option<UnixListener>> {
	let mut fds: *mut c_int = std::ptr::null_mut();
	let mut count = 0;
	// SAFETY: a NUL-terminated name and writable out-parameters; launchd
	// allocates the array (`malloc`), freed below.
	let handed =
		unsafe { launch_activate_socket(c"Listener".as_ptr(), &raw mut fds, &raw mut count) };
	if handed == libc::ESRCH {
		return Ok(None);
	}
	if handed != 0 {
		return Err(io::Error::from_raw_os_error(handed));
	}
	let fds_given = if fds.is_null() {
		&[][..]
	} else {
		// SAFETY: launchd wrote `count` descriptors at `fds`.
		unsafe { std::slice::from_raw_parts(fds, count) }
	};
	let first = fds_given.first().copied();
	for &extra in fds_given.iter().skip(1) {
		// SAFETY: a descriptor launchd handed this process, unused.
		unsafe { libc::close(extra) };
	}
	// SAFETY: the array launchd allocated, read for the last time above.
	unsafe { libc::free(fds.cast()) };
	// SAFETY: a listening socket launchd handed this process alone.
	Ok(first.map(|fd| unsafe { UnixListener::from_raw_fd(fd) }))
}

/// Whether `listener` has a governor waiting within `wait`.
fn ready(listener: &UnixListener, wait: Duration) -> io::Result<bool> {
	let mut poll = libc::pollfd { fd: listener.as_raw_fd(), events: libc::POLLIN, revents: 0 };
	let millis = c_int::try_from(wait.as_millis()).unwrap_or(c_int::MAX);
	// SAFETY: one valid pollfd, alive for the call.
	match unsafe { libc::poll(&raw mut poll, 1, millis) } {
		-1 => {
			let error = io::Error::last_os_error();
			if error.kind() == io::ErrorKind::Interrupted {
				Ok(true)
			} else {
				Err(error)
			}
		},
		ready => Ok(ready > 0),
	}
}

/// Answers a governor's requests until it hangs up.
fn serve_governor(stream: &UnixStream) {
	let Some(uid) = peer_uid(stream) else {
		return;
	};
	let mut lines = BufReader::new(stream);
	let mut answers = stream;
	let (mut line, mut answer) = (String::new(), String::new());
	loop {
		line.clear();
		match (&mut lines).take(LINE).read_line(&mut line) {
			Ok(0) | Err(_) => return,
			Ok(_) => {},
		}
		let Some(request) = line.strip_suffix('\n') else {
			let _ = writeln!(answers, "no request too long");
			return;
		};
		let done = Request::read(request)
			.ok_or_else(|| stencil_i18n::tr!("cli.sandbox_helper.unknown_request").into_owned())
			.and_then(|request| apply(request, uid));
		// One write, so the governor reads the line at once.
		answer.clear();
		match done {
			Ok(()) => answer.push_str("ok\n"),
			Err(why) => {
				answer.push_str("no ");
				answer.push_str(&why);
				answer.push('\n');
			},
		}
		if answers.write_all(answer.as_bytes()).is_err() {
			return;
		}
	}
}

/// The user on the other end of `stream` (`LOCAL_PEERCRED`).
fn peer_uid(stream: &UnixStream) -> Option<libc::uid_t> {
	// SAFETY: plain data, valid all zeroes.
	let mut credentials: libc::xucred = unsafe { std::mem::zeroed() };
	let mut size = libc::socklen_t::try_from(size_of::<libc::xucred>()).ok()?;
	// SAFETY: `credentials` is writable for `size` bytes, what
	// `LOCAL_PEERCRED` fills.
	let read = unsafe {
		libc::getsockopt(
			stream.as_raw_fd(),
			libc::SOL_LOCAL,
			libc::LOCAL_PEERCRED,
			(&raw mut credentials).cast(),
			&raw mut size,
		)
	};
	(read == 0 && credentials.cr_version == libc::XUCRED_VERSION).then_some(credentials.cr_uid)
}

/// Carries out `request` for user `uid`, its process being theirs
/// ([`owned`]); why not otherwise.
fn apply(request: Request, uid: libc::uid_t) -> Result<(), String> {
	let (pid, start) = request.process();
	owned(pid, start, uid)?;
	let pid = libc::pid_t::try_from(pid)
		.map_err(|_| stencil_i18n::tr!("cli.sandbox_helper.no_such_process").into_owned())?;
	let done = match request {
		Request::Cpu { percent, .. } => {
			let mut usage = CpuUsage {
				action:     THROTTLE,
				percentage: percent.into(),
				interval:   1,
				deadline:   0,
			};
			// SAFETY: `usage` is the record this policy reads, alive for the
			// call.
			unsafe {
				__process_policy(
					SCOPE_PROCESS,
					ACTION_SET,
					RESOURCE_USAGE,
					RUSAGE_CPU,
					(&raw mut usage).cast(),
					pid,
					0,
				)
			}
		},
		Request::Memory { mib, .. } => {
			let limit = if mib == 0 {
				-1
			} else {
				i32::try_from(mib).unwrap_or(i32::MAX)
			};
			let mut limits = MemoryLimits {
				active:        limit,
				active_attr:   FATAL,
				inactive:      limit,
				inactive_attr: FATAL,
			};
			// SAFETY: `limits` is the record this command reads, of the size
			// given, alive for the call.
			unsafe {
				memorystatus_control(
					SET_MEMLIMIT_PROPERTIES,
					pid,
					0,
					(&raw mut limits).cast(),
					size_of::<MemoryLimits>(),
				)
			}
		},
	};
	if done == 0 {
		Ok(())
	} else {
		Err(io::Error::last_os_error().to_string())
	}
}

/// Checks that process `pid` is user `uid`'s own and started at `start`
/// ([`super::macos::start`]); why not otherwise.
fn owned(pid: u32, start: u64, uid: libc::uid_t) -> Result<(), String> {
	let info = bsd_info(pid)
		.ok_or_else(|| stencil_i18n::tr!("cli.sandbox_helper.no_such_process").into_owned())?;
	if info.pbi_uid != uid || info.pbi_ruid != uid || info.pbi_svuid != uid {
		return Err(stencil_i18n::tr!("cli.sandbox_helper.not_your_process").into_owned());
	}
	if info.pbi_flags & (SYSTEM | SUGID) != 0 {
		return Err(
			stencil_i18n::tr!("cli.sandbox_helper.a_system_process_or_one_that_changed").into_owned(),
		);
	}
	if super::macos::start(&info) != start {
		return Err(
			stencil_i18n::tr!("cli.sandbox_helper.another_process_has_that_id_now").into_owned(),
		);
	}
	Ok(())
}

#[cfg(test)]
mod tests {
	use super::*;

	/// What a governor writes reads back as the same request; anything else
	/// is refused, a CPU limit of 0 (which the kernel ignores) included.
	#[test]
	fn requests_read_back_and_nothing_else_does() {
		for request in
			[Request::Cpu { pid: 42, start: 1_790_000_000_123_456, percent: 255 }, Request::Memory {
				pid:   7,
				start: 1,
				mib:   0,
			}] {
			assert_eq!(Request::read(&request.to_string()), Some(request));
		}
		for line in [
			"cpu 42 1 0",
			"cpu 42 1 256",
			"cpu 42 1",
			"cpu 42 1 5 6",
			"memory -1 1 5",
			"memory 7 1 5 ",
			"kill 42 1 9",
			"",
		] {
			assert_eq!(Request::read(line), None, "{line:?}");
		}
	}

	/// Only a live process of the asking user, started when it says, is
	/// acted on.
	#[test]
	fn only_the_users_own_process_is_capped() {
		let me = std::process::id();
		let uid = stencil_os::user::uid();
		let start = super::super::macos::start(&bsd_info(me).expect("this process"));
		assert_eq!(owned(me, start, uid), Ok(()));
		assert!(owned(me, start + 1, uid).is_err(), "a reused id");
		assert!(owned(me, start, uid + 1).is_err(), "another user's process");
		assert!(owned(1, 0, uid).is_err(), "launchd: root's, and a system process");
		assert!(owned(u32::MAX, 0, uid).is_err(), "no such process");
	}
}
