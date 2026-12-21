//! Running a segment's program with a deadline: the shell's environment, the
//! pane's directory, stdout (or stderr when stdout says nothing), killed
//! when it overruns.

use std::{
	ffi::OsString,
	io::Read,
	path::Path,
	process::{Child, Command, Stdio},
	thread,
	time::{Duration, Instant},
};

#[cfg(native)]
use stencil_os::console::windowless;
use stencil_thread::{Builder, Qos};

/// Bytes kept of each stream: a version or a status line is far shorter.
const OUTPUT_LIMIT: u64 = 1 << 20;

/// What a run gave.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Ran {
	/// It exited: its trimmed stdout (stderr when stdout is empty), `None`
	/// when it failed or could not start.
	Exited(Option<String>),
	/// It was killed at the deadline.
	TimedOut,
}

/// Runs `program` (a resolved path) with `args` in `cwd` and exactly the
/// environment `env`, for at most `timeout`.
pub(crate) fn run(
	program: &Path,
	args: &[&str],
	cwd: &Path,
	env: &[(OsString, OsString)],
	timeout: Duration,
) -> Ran {
	let _span = tracing::debug_span!("prompt_run", program = %program.display()).entered();
	let deadline = Instant::now() + timeout;
	let mut cmd = Command::new(program);
	cmd.args(args)
		.current_dir(cwd)
		.env_clear()
		.envs(env.iter().map(|(k, v)| (k, v)))
		.stdin(Stdio::null())
		.stdout(Stdio::piped())
		.stderr(Stdio::piped());
	#[cfg(unix)]
	{
		use std::os::unix::process::CommandExt;
		// Its own group, so a timeout kills what it started too.
		cmd.process_group(0);
	}
	#[cfg(native)]
	windowless(&mut cmd);
	let mut child = match cmd.spawn() {
		Ok(child) => child,
		Err(error) => {
			tracing::debug!(error = %error, "cannot start");
			return Ran::Exited(None);
		},
	};
	let (tx, rx) = flume::bounded::<(bool, Vec<u8>)>(2);
	let streams: [(bool, Option<Box<dyn Read + Send>>); 2] = [
		(
			true,
			child
				.stdout
				.take()
				.map(|s| Box::new(s) as Box<dyn Read + Send>),
		),
		(
			false,
			child
				.stderr
				.take()
				.map(|s| Box::new(s) as Box<dyn Read + Send>),
		),
	];
	for (is_out, stream) in streams {
		let tx = tx.clone();
		let reader = move || {
			let mut buf = Vec::new();
			if let Some(stream) = stream {
				let _ = stream.take(OUTPUT_LIMIT).read_to_end(&mut buf);
			}
			let _ = tx.send((is_out, buf));
		};
		if Builder::new("prompt-run-io", Qos::User)
			.spawn(reader)
			.is_err()
		{
			kill(&mut child);
			return Ran::Exited(None);
		}
	}
	drop(tx);
	let (mut out, mut err) = (Vec::new(), Vec::new());
	for _ in 0..2 {
		match rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
			Ok((true, buf)) => out = buf,
			Ok((false, buf)) => err = buf,
			Err(_) => {
				tracing::debug!("timed out");
				kill(&mut child);
				return Ran::TimedOut;
			},
		}
	}
	// Both pipes are closed: the program is (nearly always) done.
	let mut pause = Duration::from_millis(1);
	let status = loop {
		match child.try_wait() {
			Ok(Some(status)) => break status,
			Ok(None) if Instant::now() < deadline => {
				thread::sleep(pause);
				pause = (pause * 2).min(Duration::from_millis(20));
			},
			Ok(None) => {
				kill(&mut child);
				return Ran::TimedOut;
			},
			Err(_) => return Ran::Exited(None),
		}
	};
	if !status.success() {
		return Ran::Exited(None);
	}
	let text = |buf: &[u8]| String::from_utf8_lossy(buf).trim().to_owned();
	let out = text(&out);
	Ran::Exited(Some(if out.is_empty() { text(&err) } else { out }))
}

/// Kills the program (with its process group on Unix) and reaps it.
fn kill(child: &mut Child) {
	// The child leads its group (`process_group(0)`).
	#[cfg(unix)]
	let _ = stencil_os::process::signal_group(child.id(), stencil_os::process::Signal::Kill);
	let _ = child.kill();
	let _ = child.wait();
}
