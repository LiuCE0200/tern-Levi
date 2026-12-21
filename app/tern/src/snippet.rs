//! One code block's shell code, run on this machine: Run on a shell code
//! block in omp's replies (`crate::view::runs`).
//!
//! `<shell> -c <code>` starts in the pane's folder from the environment a
//! local pane's command starts from ([`stencil_login::env::pane`]), in a
//! process group of its own so Stop reaches whatever the code started.
//! stdout and stderr share one pipe, so what it writes arrives in the order
//! it was written. A pipe and not a terminal on purpose: a pager or a
//! prompt sees no terminal and does not wait for keys that never come.
//!
//! A worker thread starts it and reads it, a bounded channel between it
//! and the window (a run that writes faster than the window takes it waits),
//! waking the window after every chunk and at the end. The group is
//! signaled only while its leader is unreaped ([`Group`]), so a signal never
//! reaches a reused process id.

use std::{
	io::{self, Read},
	os::unix::process::CommandExt,
	path::PathBuf,
	process::{Child, Command, Stdio},
	sync::Arc,
	thread,
	time::{Duration, Instant},
};

use flume::{Receiver, Sender};
use parking_lot::Mutex;
use stencil_os::process::{self, Signal};
use stencil_thread::Wake;
use tern_surface::Shell;

/// How long an interrupted run gets to end before its group is killed.
pub const GRACE: Duration = if cfg!(test) {
	Duration::from_millis(200)
} else {
	Duration::from_secs(2)
};

/// The most one read takes.
const CHUNK: usize = 64 * 1024;

/// How many chunks wait for the window before the reader does.
const QUEUE: usize = 32;

/// How a run ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum End {
	/// It exited after `took`.
	Exited {
		/// The exit code; `None` when a signal ended it.
		code: Option<i32>,
		/// How long it ran.
		took: Duration,
	},
	/// It could not start: why, for the user.
	Failed(String),
}

/// What a [`Snippet::drain`] found.
#[derive(Debug, Default)]
pub struct Drained {
	/// Everything written since the last drain, in order.
	pub output: Vec<u8>,
	/// How it ended, once it has (the last report).
	pub end:    Option<End>,
}

/// What the worker tells the window.
#[derive(Debug)]
enum Report {
	/// It wrote this.
	Output(Vec<u8>),
	/// It ended.
	End(End),
}

/// The run's process group, as the worker and the window both see it.
#[derive(Debug, Default)]
struct Group {
	/// The leader's pid, the group's id, once it is spawned.
	pid:         Option<u32>,
	/// The leader was reaped (or never will be spawned): never signaled
	/// again.
	done:        bool,
	/// Interrupted or dropped before the leader existed: it does not start,
	/// or is killed as it does.
	doomed:      bool,
	/// [`Snippet::interrupt`] armed its kill timer.
	interrupted: bool,
}

impl Group {
	/// Sends `signal` to the group while its leader is unreaped (so its id
	/// is not reused yet).
	fn signal(&self, signal: Signal) {
		if let (Some(pid), false) = (self.pid, self.done) {
			let _ = process::signal_group(pid, signal);
		}
	}
}

/// Where a run's environment comes from: [`stencil_login::env::pane`]'s
/// signature (`None` inherits this process's).
type Resolve = fn(&str, &[&str]) -> Option<std::borrow::Cow<'static, [(String, String)]>>;

/// One running code block: a worker thread reporting its output and end.
/// Dropping it kills the group and stops the reports.
#[derive(Debug)]
pub struct Snippet {
	/// The group, shared with the worker and the kill timer.
	group:   Arc<Mutex<Group>>,
	/// What the worker reports.
	reports: Receiver<Report>,
}

impl Snippet {
	/// Starts `code` with `shell` in `cwd` and returns at once; `wake` wakes
	/// the window whenever there is something to [`drain`](Self::drain).
	pub fn start(shell: Shell, code: String, cwd: PathBuf, wake: Wake) -> Self {
		Self::start_with(shell, code, cwd, wake, stencil_login::env::pane)
	}

	/// [`start`](Self::start) with its environment from `resolve`.
	fn start_with(shell: Shell, code: String, cwd: PathBuf, wake: Wake, resolve: Resolve) -> Self {
		let group = Arc::new(Mutex::new(Group::default()));
		let (tx, reports) = flume::bounded(QUEUE);
		let (shared, failed, woken) = (Arc::clone(&group), tx.clone(), wake.clone());
		let worker = stencil_thread::Builder::new("tern-snippet", stencil_thread::Qos::User)
			.spawn(move || run(shell, &code, cwd, &shared, &tx, &wake, resolve));
		if let Err(error) = worker {
			tracing::warn!(%error, "cannot start the snippet thread");
			group.lock().done = true;
			let _ = failed.try_send(Report::End(End::Failed(format!("couldn't start: {error}"))));
			woken.wake();
		}
		Self { group, reports }
	}

	/// Interrupts it: SIGINT to its group, SIGKILL once [`GRACE`] has passed
	/// if it still runs. Before it has started, it does not start.
	pub fn interrupt(&self) {
		let mut group = self.group.lock();
		if group.pid.is_none() {
			group.doomed = true;
			return;
		}
		group.signal(Signal::Interrupt);
		if group.done || group.interrupted {
			return;
		}
		group.interrupted = true;
		drop(group);
		let shared = Arc::clone(&self.group);
		let timer = stencil_thread::Builder::new("tern-snippet-kill", stencil_thread::Qos::User)
			.spawn(move || {
				thread::sleep(GRACE);
				shared.lock().signal(Signal::Kill);
			});
		if let Err(error) = timer {
			tracing::warn!(%error, "cannot start the snippet kill timer");
		}
	}

	/// Everything written since the last drain and the end once it came,
	/// without waiting.
	pub fn drain(&self) -> Drained {
		let mut drained = Drained::default();
		while let Ok(report) = self.reports.try_recv() {
			match report {
				Report::Output(bytes) => drained.output.extend_from_slice(&bytes),
				Report::End(end) => drained.end = Some(end),
			}
		}
		drained
	}
}

impl Drop for Snippet {
	fn drop(&mut self) {
		let mut group = self.group.lock();
		group.doomed = true;
		group.signal(Signal::Kill);
	}
}

/// The worker: resolves the environment, starts the shell, forwards what
/// it writes and reports how it ended (a closed channel stops the reports,
/// not the reaping).
fn run(
	shell: Shell,
	code: &str,
	cwd: PathBuf,
	group: &Mutex<Group>,
	tx: &Sender<Report>,
	wake: &Wake,
	resolve: Resolve,
) {
	let end = match spawn(shell, code, cwd, group, resolve) {
		Ok(Some((child, reader, started))) => {
			forward(reader, tx, wake);
			reap(child, group, started)
		},
		Ok(None) => End::Exited { code: None, took: Duration::ZERO },
		Err(why) => {
			group.lock().done = true;
			tracing::debug!(why, "snippet could not start");
			End::Failed(why)
		},
	};
	let _ = tx.send(Report::End(end));
	wake.wake();
}

/// Starts `<shell> -c <code>` in `cwd` with one pipe for stdout and stderr;
/// `None` when it was interrupted or dropped first.
///
/// # Errors
/// Why it could not start, for the user.
fn spawn(
	shell: Shell,
	code: &str,
	cwd: PathBuf,
	group: &Mutex<Group>,
	resolve: Resolve,
) -> Result<Option<(Child, io::PipeReader, Instant)>, String> {
	let program = shell.program();
	let env = resolve(program, &["-c", code]);
	if !cwd.is_dir() {
		return Err(stencil_i18n::tr!(
			"cli.snippet.the_directory_doesn_t_exist",
			value_1 = stencil_i18n::Arg::display(&(cwd.display())),
		));
	}
	let (reader, writer) = io::pipe().map_err(|e| {
		stencil_i18n::tr!(
			"cli.snippet.couldn_t_start",
			program = stencil_i18n::Arg::display(&program),
			e = stencil_i18n::Arg::display(&e),
		)
	})?;
	let stderr = writer.try_clone().map_err(|e| {
		stencil_i18n::tr!(
			"cli.snippet.couldn_t_start",
			program = stencil_i18n::Arg::display(&program),
			e = stencil_i18n::Arg::display(&e),
		)
	})?;
	let mut command = Command::new(program);
	command
		.arg("-c")
		.arg(code)
		.current_dir(&cwd)
		.stdin(Stdio::null())
		.stdout(writer)
		.stderr(stderr);
	if let Some(env) = env {
		command.env_clear();
		command.envs(env.iter().map(|(key, value)| (key, value)));
	}
	command.process_group(0);
	{
		let mut shared = group.lock();
		if shared.doomed {
			shared.done = true;
			return Ok(None);
		}
	}
	let child = command.spawn().map_err(|e| {
		stencil_i18n::tr!(
			"cli.snippet.couldn_t_start",
			program = stencil_i18n::Arg::display(&program),
			e = stencil_i18n::Arg::display(&e),
		)
	})?;
	let started = Instant::now();
	// The write ends go with the command: the read end then sees EOF once
	// the group closes its copies.
	drop(command);
	let mut shared = group.lock();
	shared.pid = Some(child.id());
	if shared.doomed {
		shared.signal(Signal::Kill);
	}
	drop(shared);
	tracing::debug!(pid = child.id(), program, cwd = %cwd.display(), "snippet started");
	Ok(Some((child, reader, started)))
}

/// Forwards what the pipe carries, a chunk at a time, until EOF or the
/// window stops listening.
fn forward(mut reader: io::PipeReader, tx: &Sender<Report>, wake: &Wake) {
	let mut buffer = vec![0_u8; CHUNK];
	loop {
		match reader.read(&mut buffer) {
			Ok(0) => return,
			Ok(read) => {
				if tx.send(Report::Output(buffer[..read].to_vec())).is_err() {
					return;
				}
				wake.wake();
			},
			Err(error) if error.kind() == io::ErrorKind::Interrupted => {},
			Err(error) => {
				tracing::debug!(%error, "snippet output read failed");
				return;
			},
		}
	}
}

/// Waits for the leader and marks the group done before anything can
/// signal its reused id.
fn reap(mut child: Child, group: &Mutex<Group>, started: Instant) -> End {
	let status = child.wait();
	group.lock().done = true;
	let took = started.elapsed();
	match status {
		Ok(status) => End::Exited { code: status.code(), took },
		Err(error) => End::Failed(stencil_i18n::tr!(
			"cli.snippet.lost_the_program",
			error = stencil_i18n::Arg::display(&error),
		)),
	}
}

#[cfg(test)]
mod tests {
	use std::path::Path;

	use super::*;

	/// The test process's own environment.
	fn inherit(_: &str, _: &[&str]) -> Option<std::borrow::Cow<'static, [(String, String)]>> {
		None
	}

	/// Starts `code` with `sh` in `cwd`.
	fn sh(code: &str, cwd: &Path) -> Snippet {
		Snippet::start_with(Shell::Sh, code.to_owned(), cwd.to_path_buf(), Wake::Noop, inherit)
	}

	/// Drains `snippet` until it ends (at most `limit`): its output and end.
	fn finish(snippet: &Snippet, limit: Duration) -> (Vec<u8>, End) {
		let deadline = Instant::now() + limit;
		let mut output = Vec::new();
		loop {
			let drained = snippet.drain();
			output.extend_from_slice(&drained.output);
			if let Some(end) = drained.end {
				return (output, end);
			}
			assert!(Instant::now() < deadline, "still running: {}", String::from_utf8_lossy(&output));
			thread::sleep(Duration::from_millis(5));
		}
	}

	/// Waits up to `limit` for `path` to hold a pid.
	fn pid_in(path: &Path, limit: Duration) -> u32 {
		let deadline = Instant::now() + limit;
		loop {
			if let Some(pid) = std::fs::read_to_string(path)
				.ok()
				.and_then(|text| text.trim().parse().ok())
			{
				return pid;
			}
			assert!(Instant::now() < deadline, "no pid written");
			thread::sleep(Duration::from_millis(5));
		}
	}

	#[test]
	fn stdout_and_stderr_arrive_in_order_with_the_exit_code() {
		let dir = tempfile::tempdir().unwrap();
		let run = sh("printf 'a\\n'; printf 'b\\n' >&2; exit 3", dir.path());
		let (output, end) = finish(&run, Duration::from_secs(10));
		assert_eq!(output, b"a\nb\n");
		assert!(matches!(end, End::Exited { code: Some(3), .. }), "{end:?}");
	}

	#[test]
	fn interrupt_ends_a_running_command() {
		let dir = tempfile::tempdir().unwrap();
		let run = sh("echo up; sleep 30", dir.path());
		let deadline = Instant::now() + Duration::from_secs(10);
		let mut output = Vec::new();
		while output.is_empty() {
			assert!(Instant::now() < deadline, "never started");
			output = run.drain().output;
			thread::sleep(Duration::from_millis(5));
		}
		run.interrupt();
		let (_, end) = finish(&run, Duration::from_secs(10));
		assert!(matches!(end, End::Exited { code: None | Some(130), .. }), "{end:?}");
	}

	#[test]
	fn interrupt_kills_a_command_ignoring_it() {
		let dir = tempfile::tempdir().unwrap();
		let run = sh("trap '' INT; echo up; sleep 30", dir.path());
		let deadline = Instant::now() + Duration::from_secs(10);
		while run.drain().output.is_empty() {
			assert!(Instant::now() < deadline, "never started");
			thread::sleep(Duration::from_millis(5));
		}
		run.interrupt();
		let (_, end) = finish(&run, GRACE + Duration::from_secs(10));
		assert!(matches!(end, End::Exited { code: None, .. }), "{end:?}");
	}

	#[test]
	fn a_missing_directory_fails() {
		let dir = tempfile::tempdir().unwrap();
		let run = sh("true", &dir.path().join("gone"));
		let (output, end) = finish(&run, Duration::from_secs(10));
		assert!(output.is_empty());
		assert!(matches!(end, End::Failed(_)), "{end:?}");
	}

	#[test]
	fn dropping_kills_the_group() {
		let dir = tempfile::tempdir().unwrap();
		let pids = dir.path().join("pid");
		// The background sleep is in the shell's group, not the shell itself.
		let run = sh("sleep 30 & echo $! > pid; wait", dir.path());
		let pid = pid_in(&pids, Duration::from_secs(10));
		assert!(process::alive(pid));
		drop(run);
		let deadline = Instant::now() + Duration::from_secs(5);
		while process::alive(pid) {
			assert!(Instant::now() < deadline, "the group outlived its snippet");
			thread::sleep(Duration::from_millis(5));
		}
	}
}
