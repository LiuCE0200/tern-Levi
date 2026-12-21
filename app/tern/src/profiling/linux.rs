//! Linux: `perf record` samples the process's threads while they run on a
//! CPU (999 times a second, call graphs from frame pointers) into a
//! `perf.data` file beside the profile; `perf script` then names the frames
//! and its listing is folded ([`fold`]) into the profile. Stopping early
//! interrupts `perf record`, which takes `SIGINT` as "stop and write what was
//! sampled".

use std::{
	ffi::OsStr,
	fs,
	io::{self, BufRead, BufReader, Read as _},
	os::unix::process::ExitStatusExt as _,
	path::{Path, PathBuf},
	process::{ChildStderr, Command, ExitStatus, Stdio},
	thread::JoinHandle,
	time::{Duration, Instant},
};

use stencil_thread::{Builder, Qos};

use super::{Error, Job, Meta, folded::Folder};

/// The tool, looked up on `PATH`.
const PERF: &str = "perf";
/// Samples per second, per thread on a CPU (999 rather than 1000 so the
/// sampling doesn't fall into step with timers that fire every millisecond).
const HZ: u64 = 999;
/// The time between samples, in microseconds.
const INTERVAL_US: u64 = (1_000_000 + HZ / 2) / HZ;
/// How often `perf record` is checked on.
const STEP: Duration = Duration::from_millis(25);
/// The most of a child's `stderr` that is kept (the rest is read and
/// dropped so the child never blocks on it).
const STDERR_CAP: u64 = 64 * 1024;
/// Where to look when `PATH` is unset.
const DEFAULT_PATH: &str = "/usr/local/bin:/usr/bin:/bin";
/// How to get `perf`.
const INSTALL: &str = "Profiling needs perf. Install it with `sudo apt install linux-tools-common \
                       linux-tools-$(uname -r)` on Ubuntu, `sudo apt install linux-perf` on \
                       Debian, `sudo dnf install perf` on Fedora or `sudo pacman -S perf` on Arch.";
/// How to let `perf` watch processes.
const ALLOW: &str = "To profile your own processes, allow it with `sudo sysctl \
                     kernel.perf_event_paranoid=1`; other users' processes need Tern (from \
                     another machine, Tern's session daemon here) to run with the CAP_PERFMON \
                     capability.";

/// Samples `job.pid` into `job.out` as folded stacks.
pub(super) fn record(job: &Job) -> Result<(), Error> {
	let perf = find_perf().ok_or_else(|| Error::Missing(String::from(INSTALL)))?;
	let proc = PathBuf::from(format!("/proc/{}", job.pid));
	let process = fs::read_to_string(proc.join("comm"))?.trim_end().to_owned();
	let path = fs::read_link(proc.join("exe"))
		.ok()
		.map(|exe| exe.to_string_lossy().into_owned());
	let data = Scratch(job.out.with_extension("perf.data"));
	// `perf record` would keep a stale file as `perf.data.old`.
	let _ = fs::remove_file(&data.0);
	let started = local_now();
	let sampled = sample(job, &perf, &data.0)?;
	job.symbolicating();
	let mut folder = Folder::new();
	script(&perf, &data.0, &mut folder)?;
	if folder.is_empty() {
		return Err(Error::Empty);
	}
	let meta = Meta {
		process,
		pid: job.pid,
		path,
		tool: String::from(PERF),
		interval_us: INTERVAL_US,
		duration_ms: u64::try_from(sampled.as_millis()).unwrap_or(u64::MAX),
		time_weighted: false,
		started,
	};
	folder
		.write(&job.out, &meta)
		.map_err(|err| Error::Failed(format!("{}: {err}", job.out.display())))
}

/// Runs `perf record` on `job.pid` into `data` until the duration passes,
/// the owner stops it or the process exits; how long it sampled.
fn sample(job: &Job, perf: &Path, data: &Path) -> Result<Duration, Error> {
	let mut child = Command::new(perf)
		.arg("record")
		.args(["-F", &HZ.to_string(), "-g", "--no-buildid-cache", "-p"])
		.arg(job.pid.to_string())
		.arg("-o")
		.arg(data)
		.stdin(Stdio::null())
		.stdout(Stdio::null())
		.stderr(Stdio::piped())
		.spawn()
		.map_err(|err| spawn_error(&err, "perf record"))?;
	let stderr = drain(child.stderr.take());
	let started = Instant::now();
	let deadline = started + job.duration;
	let (status, interrupted, sampled) = loop {
		match child.try_wait() {
			Ok(Some(status)) => break (Ok(status), false, started.elapsed()),
			Ok(None) => {},
			Err(err) => {
				let _ = child.kill();
				let _ = child.wait();
				break (Err(err), false, started.elapsed());
			},
		}
		let stopped = job.sleep_until((Instant::now() + STEP).min(deadline), STEP);
		if stopped || Instant::now() >= deadline {
			let sampled = started.elapsed();
			job.symbolicating();
			// Asks `perf record` to stop sampling and write what it has.
			let _ = stencil_os::process::signal(child.id(), stencil_os::process::Signal::Interrupt);
			break (child.wait(), true, sampled);
		}
	};
	let stderr = collect(stderr);
	let status = status.map_err(|err| {
		Error::Failed(stencil_i18n::tr!(
			"cli.profiling_linux.perf_record",
			err = stencil_i18n::Arg::display(&err),
		))
	})?;
	let finished = status.success() || (interrupted && status.signal() == Some(libc::SIGINT));
	if !finished {
		return Err(failure(&stderr, status));
	}
	if !fs::metadata(data).is_ok_and(|m| m.len() > 0) {
		tracing::debug!(%stderr, "perf record wrote no data");
		return Err(Error::Empty);
	}
	Ok(sampled)
}

/// Names the frames in `data` with `perf script` and folds its listing into
/// `folder`.
fn script(perf: &Path, data: &Path, folder: &mut Folder) -> Result<(), Error> {
	// `--no-inline` skips looking up inlined frames through addr2line,
	// which takes minutes on large binaries; perf still demangles C++ and
	// the model demangles Rust.
	let mut child = Command::new(perf)
		.args(["script", "--no-inline", "-F", "comm,tid,ip,sym,dso", "-i"])
		.arg(data)
		.stdin(Stdio::null())
		.stdout(Stdio::piped())
		.stderr(Stdio::piped())
		.spawn()
		.map_err(|err| spawn_error(&err, "perf script"))?;
	let stderr = drain(child.stderr.take());
	let read = child
		.stdout
		.take()
		.map_or(Ok(0), |out| fold(BufReader::new(out), folder));
	if read.is_err() {
		let _ = child.kill();
	}
	let status = child.wait();
	let stderr = collect(stderr);
	let samples = read.map_err(|err| {
		Error::Failed(stencil_i18n::tr!(
			"cli.profiling_linux.cannot_read_perf_script",
			err = stencil_i18n::Arg::display(&err),
		))
	})?;
	let status = status.map_err(|err| {
		Error::Failed(stencil_i18n::tr!(
			"cli.profiling_linux.perf_script",
			err = stencil_i18n::Arg::display(&err),
		))
	})?;
	if !status.success() {
		if samples == 0 {
			return Err(failure(&stderr, status));
		}
		tracing::warn!(%status, %stderr, samples, "perf script failed partway; keeping what it listed");
	}
	tracing::debug!(samples, "perf script read");
	Ok(())
}

/// Folds a `perf script -F comm,tid,ip,sym,dso` listing into `folder`: how
/// many samples it held.
///
/// Each sample is a `comm tid` line (the thread's name right-aligned), then
/// one tab-indented `ip symbol (dso)` line per frame, innermost first, then
/// a blank line. Threads with the same name merge. Symbols keep their raw
/// spelling (without a `+0x…` offset); unnamed frames in a binary are named
/// `binary + 0xADDR`.
fn fold(mut reader: impl BufRead, folder: &mut Folder) -> io::Result<u64> {
	let mut line = Vec::new();
	let mut sample = Sample::default();
	let mut samples = 0;
	loop {
		line.clear();
		if reader.read_until(b'\n', &mut line)? == 0 {
			break;
		}
		let text = String::from_utf8_lossy(&line);
		let text = text.trim_end_matches(['\n', '\r']);
		if text.trim().is_empty() {
			samples += u64::from(sample.flush(folder));
		} else if let Some(frame) = text.strip_prefix('\t') {
			if let Some((name, module)) = parse_frame(frame) {
				sample.push(&name, module);
			}
		} else {
			samples += u64::from(sample.flush(folder));
			sample.start(comm(text));
		}
	}
	samples += u64::from(sample.flush(folder));
	Ok(samples)
}

/// The sample [`fold`] is reading. Its frames are ranges of one string so a
/// sample costs no allocation once the buffers have grown.
#[derive(Default)]
struct Sample {
	/// Its thread's name.
	thread: String,
	/// Whether a header started it (frames before any are ignored).
	open:   bool,
	/// The frames' names and modules, back to back.
	names:  String,
	/// Each frame's name and module in `names`, innermost first.
	frames: Vec<(Span, Option<Span>)>,
}

/// A range of [`Sample::names`].
type Span = (usize, usize);

impl Sample {
	/// Starts a sample of `thread`.
	fn start(&mut self, thread: &str) {
		self.thread.clear();
		self.thread.push_str(thread);
		self.open = true;
	}

	/// Adds the next frame out.
	fn push(&mut self, name: &Name<'_>, module: Option<&str>) {
		if !self.open {
			return;
		}
		let at = self.names.len();
		name.push_to(&mut self.names);
		let name = (at, self.names.len());
		let module = module.map(|module| {
			let at = self.names.len();
			self.names.push_str(module);
			(at, self.names.len())
		});
		self.frames.push((name, module));
	}

	/// Adds the sample to `folder`, outermost frame first, and clears it;
	/// whether it held a stack.
	fn flush(&mut self, folder: &mut Folder) -> bool {
		let stack = self.open && !self.frames.is_empty();
		if stack {
			let names = &self.names;
			folder.add(
				&self.thread,
				self
					.frames
					.iter()
					.rev()
					.map(|&((a, b), module)| (&names[a..b], module.map(|(c, d)| &names[c..d]))),
				1,
			);
		}
		self.open = false;
		self.names.clear();
		self.frames.clear();
		stack
	}
}

/// A frame's name as `perf script` gave it.
#[derive(Debug, PartialEq, Eq)]
enum Name<'a> {
	/// A symbol, without its offset.
	Symbol(&'a str),
	/// An unnamed address in a binary.
	Address {
		/// The binary's file name.
		module: &'a str,
		/// The address, in hex without `0x`.
		ip:     &'a str,
	},
	/// Nothing is known about it.
	Unknown,
}

impl Name<'_> {
	/// Appends the frame's name to `out`.
	fn push_to(&self, out: &mut String) {
		match self {
			Self::Symbol(symbol) => out.push_str(symbol),
			Self::Address { module, ip } => {
				out.push_str(module);
				out.push_str(" + 0x");
				out.push_str(ip);
			},
			Self::Unknown => out.push_str("[unknown]"),
		}
	}
}

/// The thread name in a sample's `comm tid` line.
fn comm(header: &str) -> &str {
	let header = header.trim();
	match header.rsplit_once(char::is_whitespace) {
		Some((comm, tid))
			if !tid.is_empty() && tid.bytes().all(|b| b.is_ascii_digit() || b == b'/') =>
		{
			comm.trim()
		},
		_ => header,
	}
}

/// The name and module of a frame line (`ip symbol (dso)`, its tab
/// removed); `None` when it is not one.
fn parse_frame(frame: &str) -> Option<(Name<'_>, Option<&str>)> {
	let (ip, rest) = frame.trim().split_once(' ')?;
	let rest = rest.trim();
	let (symbol, dso) = split_dso(rest).unwrap_or((rest, ""));
	let module = module(dso);
	let symbol = strip_offset(symbol);
	let name = if !symbol.is_empty() && symbol != "[unknown]" {
		Name::Symbol(symbol)
	} else if let Some(module) = module.filter(|_| !dso.starts_with('[')) {
		Name::Address { module, ip }
	} else if let Some(kind) = dso.strip_circumfix('[', ']').filter(|d| *d != "unknown") {
		// Unnamed kernel or vDSO code: its addresses tell the user nothing.
		Name::Symbol(if dso.starts_with("[kernel.") {
			"[kernel]"
		} else {
			kind
		})
	} else {
		Name::Unknown
	};
	Some((name, module))
}

/// Splits `symbol (dso)` at the parenthesized group that ends it (a C++
/// symbol has parentheses of its own, a deleted file's dso ends in
/// `(deleted)`).
fn split_dso(rest: &str) -> Option<(&str, &str)> {
	let body = rest.strip_suffix(')')?;
	let mut depth = 0_u32;
	for (at, c) in body.char_indices().rev() {
		match c {
			')' => depth += 1,
			'(' if depth == 0 => return Some((body[..at].trim_end(), &body[at + 1..])),
			'(' => depth -= 1,
			_ => {},
		}
	}
	None
}

/// The module a dso names: a binary's file name, `kernel` for the kernel
/// image, the bracketed name of a kernel module or the vDSO; `None` when
/// unknown.
fn module(dso: &str) -> Option<&str> {
	let dso = dso.trim();
	let dso = dso.strip_suffix(" (deleted)").unwrap_or(dso);
	if dso.is_empty() || dso == "[unknown]" {
		return None;
	}
	if dso.starts_with("[kernel.") {
		return Some("kernel");
	}
	if let Some(inner) = dso.strip_circumfix('[', ']') {
		return Some(inner);
	}
	Some(dso.rsplit('/').next().unwrap_or(dso))
}

/// `symbol` without a trailing `+0x…` offset.
fn strip_offset(symbol: &str) -> &str {
	match symbol.rsplit_once("+0x") {
		Some((name, offset))
			if !name.is_empty()
				&& !offset.is_empty()
				&& offset.bytes().all(|b| b.is_ascii_hexdigit()) =>
		{
			name
		},
		_ => symbol,
	}
}

/// What a failed `perf` run's `stderr` says went wrong.
fn failure(stderr: &str, status: ExitStatus) -> Error {
	// Ubuntu's `perf` is a wrapper that names the missing kernel-specific
	// package.
	if stderr.contains("perf not found for kernel") {
		return Error::Missing(String::from(INSTALL));
	}
	// perf warns before it fails (about restricted kernel symbols, say);
	// what failed follows `Error:`.
	let error = stderr
		.find("Error:")
		.map_or(stderr, |at| &stderr[at + "Error:".len()..]);
	let message = message(error);
	if error.contains("No such process") || error.contains("ESRCH") {
		return Error::Gone;
	}
	if ["perf_event_paranoid", "Permission denied", "EACCES", "Operation not permitted", "EPERM"]
		.iter()
		.any(|needle| error.contains(needle))
	{
		let message = if message.is_empty() {
			stencil_i18n::tr!("cli.profiling_linux.perf_is_not_allowed_to_watch_this").into_owned()
		} else {
			message.to_owned()
		};
		return Error::Denied(format!("{message} {ALLOW}"));
	}
	if message.is_empty() {
		return Error::Failed(stencil_i18n::tr!(
			"cli.profiling_linux.perf_failed",
			status = stencil_i18n::Arg::display(&status),
		));
	}
	Error::Failed(message.to_owned())
}

/// The first line of `stderr` that says something.
fn message(stderr: &str) -> &str {
	stderr
		.lines()
		.map(str::trim)
		.find(|l| !l.is_empty() && !l.starts_with("[ perf"))
		.unwrap_or_default()
}

/// The error for a `perf` that would not start.
fn spawn_error(err: &io::Error, what: &str) -> Error {
	match err.kind() {
		io::ErrorKind::NotFound => Error::Missing(String::from(INSTALL)),
		io::ErrorKind::PermissionDenied => Error::Denied(stencil_i18n::tr!(
			"cli.profiling_linux.cannot_run",
			what = stencil_i18n::Arg::display(&what),
			err = stencil_i18n::Arg::display(&err),
		)),
		_ => Error::Failed(stencil_i18n::tr!(
			"cli.profiling_linux.cannot_start",
			what = stencil_i18n::Arg::display(&what),
			err = stencil_i18n::Arg::display(&err),
		)),
	}
}

/// `perf` on `PATH`, if it is an executable file.
fn find_perf() -> Option<PathBuf> {
	let path = std::env::var_os("PATH");
	let path = path.as_deref().unwrap_or_else(|| OsStr::new(DEFAULT_PATH));
	stencil_os::path::which(PERF, path, None)
}

/// Reads a child's `stderr` on a thread of its own so the child never
/// blocks writing it; [`collect`] takes the text.
fn drain(pipe: Option<ChildStderr>) -> Option<JoinHandle<String>> {
	let mut pipe = pipe?;
	Builder::new("perf-stderr", Qos::User)
		.spawn(move || {
			let mut bytes = Vec::new();
			let _ = pipe.by_ref().take(STDERR_CAP).read_to_end(&mut bytes);
			let _ = io::copy(&mut pipe, &mut io::sink());
			String::from_utf8_lossy_owned(bytes)
		})
		.ok()
}

/// The text a [`drain`] thread read, once the child closed its `stderr`.
fn collect(drain: Option<JoinHandle<String>>) -> String {
	drain
		.and_then(|thread| thread.join().ok())
		.unwrap_or_default()
}

/// The local time, as `2026-10-03 04:09:11`.
fn local_now() -> Option<String> {
	// SAFETY: a null argument asks `time` only for its result.
	let now = unsafe { libc::time(std::ptr::null_mut()) };
	let mut tm = std::mem::MaybeUninit::<libc::tm>::uninit();
	// SAFETY: `localtime_r` reads `now` and fills `tm`, both alive for the
	// call; `tm` is only read once it reported success.
	let tm = unsafe {
		if libc::localtime_r(&now, tm.as_mut_ptr()).is_null() {
			return None;
		}
		tm.assume_init()
	};
	Some(format!(
		"{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
		tm.tm_year + 1900,
		tm.tm_mon + 1,
		tm.tm_mday,
		tm.tm_hour,
		tm.tm_min,
		tm.tm_sec
	))
}

/// A file removed when the recording is over, however it ends.
struct Scratch(PathBuf);

impl Drop for Scratch {
	fn drop(&mut self) {
		let _ = fs::remove_file(&self.0);
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	/// A `perf script -F comm,tid,ip,sym,dso` excerpt: a kernel frame, a
	/// Rust v0 symbol, an unnamed frame in a library, a demangled C++
	/// signature, a deleted file, a thread name with a space and a repeat.
	const LISTING: &str = "            tern 4242 
	ffffffff9a2b3c4d native_write_msr ([kernel.kallsyms])
	ffffffff9a2b0000 __schedule+0x2f1 ([kernel.kallsyms])
	    7f3a1b2c3d4e __GI___poll+0x4e (/usr/lib/x86_64-linux-gnu/libc.so.6)
	    55d0c0ffee10 _RNvCs1234_4tern4main (/opt/tern/bin/tern)
	    7f3a1b200000 __libc_start_main (/usr/lib/x86_64-linux-gnu/libc.so.6)

 tokio-runtime-w 4250 
	    7f3a1c000123 [unknown] (/usr/lib/libfoo.so.1)
	    55d0c0ffee20 std::vector<int, std::allocator<int> >::push_back(int const&)+0x1c \
	                       (/opt/tern/bin/tern)
	    7f3a1d000000 jit_stub (/memfd:doublemapper (deleted))
	    7f3a1b201234 start_thread (/usr/lib/x86_64-linux-gnu/libc.so.6)
	               0 [unknown] ([unknown])

     Web Content 777 
	ffffffff9a000001 [unknown] ([kernel.kallsyms])
	    7f3a1b2c3d4e __GI___poll+0x4e (/usr/lib/x86_64-linux-gnu/libc.so.6)

            tern 4242 
	ffffffff9a2b3c4d native_write_msr ([kernel.kallsyms])
	ffffffff9a2b0000 __schedule+0x2f1 ([kernel.kallsyms])
	    7f3a1b2c3d4e __GI___poll+0x4e (/usr/lib/x86_64-linux-gnu/libc.so.6)
	    55d0c0ffee10 _RNvCs1234_4tern4main (/opt/tern/bin/tern)
	    7f3a1b200000 __libc_start_main (/usr/lib/x86_64-linux-gnu/libc.so.6)
";

	#[test]
	fn folds_samples() {
		let mut folder = Folder::new();
		let samples = fold(LISTING.as_bytes(), &mut folder).unwrap();
		assert_eq!(samples, 4);
		let text = folder.text(&Meta::default());
		let stacks: Vec<&str> = text.lines().filter(|l| !l.starts_with('#')).collect();
		assert_eq!(stacks, [
			"Web Content;__GI___poll (in libc.so.6);[kernel] (in kernel) 1",
			"tern;__libc_start_main (in libc.so.6);_RNvCs1234_4tern4main (in tern);__GI___poll (in \
			 libc.so.6);__schedule (in kernel);native_write_msr (in kernel) 2",
			"tokio-runtime-w;[unknown];start_thread (in libc.so.6);jit_stub (in \
			 memfd:doublemapper);std::vector<int, std::allocator<int> >::push_back(int const&) (in \
			 tern);libfoo.so.1 + 0x7f3a1c000123 (in libfoo.so.1) 1",
		]);
	}

	#[test]
	fn reads_an_empty_listing() {
		let mut folder = Folder::new();
		assert_eq!(fold(&b"\n\n"[..], &mut folder).unwrap(), 0);
		assert!(folder.is_empty());
	}

	#[test]
	fn names_failures() {
		let status = ExitStatus::from_raw(255 << 8);
		let paranoid = "Error:\nAccess to performance monitoring and observability operations is \
		                limited.\nConsider adjusting /proc/sys/kernel/perf_event_paranoid setting\n";
		assert!(matches!(failure(paranoid, status), Error::Denied(m) if m.starts_with("Access to")));
		assert_eq!(
			failure("Couldn't create thread/CPU maps: No such process\n", status),
			Error::Gone
		);
		assert!(matches!(
			failure("WARNING: perf not found for kernel 6.8.0-45\n", status),
			Error::Missing(_)
		));
		let restricted = "WARNING: Kernel address maps are restricted,\ncheck \
		                  /proc/sys/kernel/perf_event_paranoid.\n\nError:\nThe \
		                  sys_perf_event_open() syscall returned with 22 (Invalid argument)\n";
		assert_eq!(
			failure(restricted, status),
			Error::Failed(String::from(
				"The sys_perf_event_open() syscall returned with 22 (Invalid argument)"
			))
		);
		assert!(matches!(failure("", status), Error::Failed(_)));
	}
}
