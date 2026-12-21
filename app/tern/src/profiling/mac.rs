//! macOS: `/usr/bin/sample` samples every thread of the process each
//! millisecond, then names the frames and writes its report, which is the
//! profile ([`super::sample`] reads it). Stopping early interrupts it:
//! `sample` takes `SIGINT` as "stop sampling" and still writes the report,
//! once it has begun sampling (with `-mayDie` it reads the symbols first and
//! says on `stderr` when it begins); interrupted before, it writes none. An
//! interrupt soon after it begins is lost (it says `[Interrupted]` and
//! samples on; on a large process for a quarter of a second or more), so
//! one goes again until it says sampling completed.

use std::{
	io::{BufRead as _, BufReader},
	path::Path,
	process::{ChildStderr, Command, Stdio},
	sync::{
		Arc,
		atomic::{AtomicBool, Ordering},
	},
	time::{Duration, Instant},
};

use stencil_thread::{Builder, Qos};

use super::{Error, Job};

/// The tool.
const SAMPLE: &str = "/usr/bin/sample";
/// How long past the duration `sample` may still be sampling before it is
/// interrupted (it starts late by the time it takes to read symbols).
const GRACE: Duration = Duration::from_secs(3);
/// How often the child is checked on.
const STEP: Duration = Duration::from_millis(25);
/// The least it samples before a stop interrupts it, so the report has
/// something in it.
const LEAST: Duration = Duration::from_millis(250);
/// How long a stop waits for sampling to begin before interrupting anyway.
const BEGIN: Duration = Duration::from_secs(5);
/// How long after an interrupt `sample` may still be sampling before it is
/// interrupted again.
const AGAIN: Duration = Duration::from_millis(250);

/// Samples `job.pid` into `job.out` with `sample`.
pub(super) fn record(job: &Job) -> Result<(), Error> {
	sample(Path::new(SAMPLE), job)
}

/// Samples `job.pid` into `job.out` with the `sample` at `tool`.
fn sample(tool: &Path, job: &Job) -> Result<(), Error> {
	let secs = job.duration.as_secs_f64().ceil().max(1.0);
	let mut child = Command::new(tool)
		.arg(job.pid.to_string())
		.arg(format!("{secs:.0}"))
		.arg("1")
		.arg("-mayDie")
		.arg("-file")
		.arg(&job.out)
		.stdin(Stdio::null())
		.stdout(Stdio::null())
		.stderr(Stdio::piped())
		.spawn()
		.map_err(|err| match err.kind() {
			std::io::ErrorKind::NotFound => Error::Missing(stencil_i18n::tr!(
				"cli.profiling_mac.is_missing_it_comes_with_macos",
				value_1 = stencil_i18n::Arg::display(&(tool.display())),
			)),
			_ => Error::Failed(stencil_i18n::tr!(
				"cli.profiling_mac.cannot_start",
				value_1 = stencil_i18n::Arg::display(&(tool.display())),
				err = stencil_i18n::Arg::display(&err),
			)),
		})?;
	let (progress, said) = watch(child.stderr.take());
	let spawned = Instant::now();
	let mut sampling: Option<Instant> = None;
	let mut interrupted: Option<Instant> = None;
	let status = loop {
		if let Some(status) = child.try_wait()? {
			break status;
		}
		if sampling.is_none() && progress.begun.load(Ordering::Acquire) {
			sampling = Some(Instant::now());
		}
		let sampled = sampling.map_or(Duration::ZERO, |s| s.elapsed());
		if sampled >= job.duration {
			job.symbolicating();
		}
		let stop = job.stopping() && (sampled >= LEAST || spawned.elapsed() >= BEGIN);
		let late = spawned.elapsed() >= job.duration + BEGIN + GRACE;
		if stop || late || (sampling.is_some() && sampled >= job.duration + GRACE) {
			job.symbolicating();
			// Asks `sample` to stop sampling and write its report, again
			// while it samples on.
			if !progress.ended.load(Ordering::Acquire)
				&& interrupted.is_none_or(|at| at.elapsed() >= AGAIN)
			{
				let _ = stencil_os::process::signal(child.id(), stencil_os::process::Signal::Interrupt);
				interrupted = Some(Instant::now());
			}
		}
		std::thread::sleep(STEP);
	};
	let stderr = said
		.and_then(|reader| reader.join().ok())
		.unwrap_or_default();
	if !status.success() {
		return Err(failure(&stderr, status.code()));
	}
	if !job.out.exists() {
		return Err(Error::Failed(
			stencil_i18n::tr!("cli.profiling_mac.sample_wrote_no_report").into_owned(),
		));
	}
	Ok(())
}

/// How far `sample` says it is.
#[derive(Default)]
struct Progress {
	/// It began sampling.
	begun: AtomicBool,
	/// It stopped sampling (it names the frames now).
	ended: AtomicBool,
}

/// Reads `sample`'s `stderr` on a thread of its own (so it never blocks on
/// a full pipe): the [`Progress`] it says, and the thread returns
/// everything else it said (its errors).
fn watch(err: Option<ChildStderr>) -> (Arc<Progress>, Option<std::thread::JoinHandle<String>>) {
	let progress = Arc::new(Progress::default());
	let Some(err) = err else {
		progress.begun.store(true, Ordering::Release);
		return (progress, None);
	};
	let heard = Arc::clone(&progress);
	let reader = Builder::new("sample-stderr", Qos::User).spawn(move || {
		let mut said = String::new();
		for line in BufReader::new(err).lines().map_while(Result::ok) {
			if line.starts_with("Sampling process") {
				heard.begun.store(true, Ordering::Release);
			} else if line.starts_with("Sampling completed") {
				heard.ended.store(true, Ordering::Release);
			} else {
				said.push_str(&line);
				said.push('\n');
			}
		}
		said
	});
	if reader.is_err() {
		progress.begun.store(true, Ordering::Release);
	}
	(progress, reader.ok())
}

/// What `sample`'s `stderr` says went wrong.
fn failure(stderr: &str, code: Option<i32>) -> Error {
	// `sample[37889]: sample cannot examine process …`
	let message = stderr
		.lines()
		.map(|l| l.split_once("]: ").map_or(l, |(_, m)| m).trim())
		.find(|l| !l.is_empty())
		.unwrap_or_default();
	if message.contains("no longer appears to be running") {
		return Error::Gone;
	}
	if message.contains("[Interrupted]") {
		return Error::Empty;
	}
	if message.contains("appropriate privileges") {
		return Error::Denied(message.to_owned());
	}
	if message.is_empty() {
		return Error::Failed(stencil_i18n::tr!(
			"cli.profiling_mac.sample_exited_with_status",
			value_1 = stencil_i18n::Arg::display(
				&(code.map_or_else(|| String::from("unknown"), |c| c.to_string()))
			),
		));
	}
	Error::Failed(message.to_owned())
}

#[cfg(test)]
mod tests {
	use std::{
		os::unix::fs::PermissionsExt as _,
		time::{Duration, Instant},
	};

	use stencil_thread::Wake;

	use super::{Job, sample};

	/// `sample` as it samples a large process: the first interrupt after it
	/// begins is lost (it says so and samples on), the next ends sampling
	/// and it writes its report; never interrupted, it samples its seconds.
	const LOSES_ONE: &str = r#"#!/bin/sh
asked=0
trap 'asked=$((asked + 1)); echo " [Interrupted]" >&2' INT
echo "Sampling process $1 for $2 seconds with 1 millisecond of run time between samples" >&2
ticks=$(($2 * 20))
while [ "$asked" -lt 2 ] && [ "$ticks" -gt 0 ]; do sleep 0.05; ticks=$((ticks - 1)); done
echo "Sampling completed, processing symbols..." >&2
echo "Analysis of sampling $1 every 1 millisecond" > "$6"
"#;

	#[test]
	fn a_stop_interrupts_sample_again_while_it_samples_on() {
		let dir = tempfile::tempdir().expect("temp dir");
		let tool = dir.path().join("sample");
		std::fs::write(&tool, LOSES_ONE).expect("tool written");
		std::fs::set_permissions(&tool, std::fs::Permissions::from_mode(0o755)).expect("executable");
		let out = dir.path().join("report.txt");
		let job = Job::new(std::process::id(), Duration::from_secs(20), out, Wake::Noop);
		job.stop();
		let started = Instant::now();
		sample(&tool, &job).expect("a report");
		let took = started.elapsed();
		assert!(took < Duration::from_secs(10), "stopping took {took:?}");
	}
}
