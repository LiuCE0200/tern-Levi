//! Crash and freeze reports for the app to send.
//!
//! A process whose [`Config`](crate::Config) asked for them
//! ([`Config::with_crash_reports`](crate::Config::with_crash_reports)) leaves
//! a [`Report`] in `<log dir>/crashes/<ms>-<pid>.json` when it panics, which
//! the app's uploader reads from [`folder`].
//! Desktop apps can also report an unresponsive UI thread with the freeze
//! watchdog.
//!
//! A report is the build service's crash body as JSON
//! (`POST /api/products/{product}/crashes`): the app's [`crash_context`]
//! (`version`, `commit`, `target`, `channel` at the top, everything else
//! under `system`), when, which process and thread, the panic's message and
//! location, the executable's [`image_base`](crate::image_base) and the
//! backtrace's raw frame addresses (a shipped build is stripped: its symbols
//! resolve `frame - image_base - 1`), and the newest lines of the log
//! ([`ring`](crate::ring)). The user's home folder reads `~` in the message,
//! the location and the log.
//!
//! A report the user sends (Tern's Report issue…) carries the same
//! description of the process without a panic: [`snapshot`].
//!
//! Bounded so a crash loop can't fill the disk: [`PER_PROCESS`] panic
//! reports per process, [`KEEP`] pending in the folder (the oldest go),
//! each at most [`MAX_BYTES`] (the log's oldest lines go first).

use std::{
	cell::Cell,
	collections::BTreeMap,
	fs::{self, File},
	io::{self, Write as _},
	path::{Path, PathBuf},
	sync::{
		OnceLock,
		atomic::{AtomicU32, Ordering},
	},
	time::{Duration, SystemTime},
};

use parking_lot::Mutex;
use serde::{Deserialize, Serialize};

use crate::CrashHooks;

/// The reports' folder inside the log directory.
pub const DIR: &str = "crashes";
/// The most a report file holds.
pub const MAX_BYTES: usize = 256 << 10;
/// The most of the log a report carries, newest lines kept.
pub const MAX_LOG: usize = 192 << 10;
/// Panic reports one process writes at most.
pub const PER_PROCESS: u32 = 3;
/// Pending reports the folder keeps; a new one deletes the oldest past it.
pub const KEEP: usize = 10;
/// Frame addresses a report carries at most, innermost first.
pub const MAX_FRAMES: usize = 256;
/// `system` keys a report carries at most.
pub const MAX_SYSTEM: usize = 64;

/// The longest message kept.
const MAX_MESSAGE: usize = 4 << 10;
/// The longest location kept.
const MAX_LOCATION: usize = 512;
/// The longest thread name kept.
const MAX_THREAD: usize = 128;
/// The longest top-level context value (`version`, `commit`, `target`,
/// `channel`) and process name kept.
const MAX_SHORT: usize = 64;
/// The longest `system` key kept.
const MAX_KEY: usize = 64;
/// The longest `system` value kept.
const MAX_VALUE: usize = 512;
/// How long the panic waits for a lock another thread holds (the ring, the
/// context): a panic of a thread holding it gives up rather than deadlock.
const LOCK_WAIT: Duration = Duration::from_millis(100);
/// A temporary file older than this is a write that died: pruning deletes
/// it.
const STALE_TMP: Duration = Duration::from_mins(1);

/// The context keys that go at the top of a report rather than under
/// `system`.
const TOP: [&str; 4] = ["version", "commit", "target", "channel"];

/// One crash or freeze as sent (`snake_case` JSON; empty optional fields
/// omitted).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Report {
	/// The app's release (`0.9.10`).
	pub version:    String,
	/// The build's target (`linux-x86_64`).
	pub target:     String,
	/// The commit it was built from.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub commit:     Option<String>,
	/// Its release channel (`stable`, `canary`).
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub channel:    Option<String>,
	/// When the crash or freeze was reported, RFC 3339 UTC.
	pub crashed_at: String,
	/// The process's role (`tern`, `tern-daemon`).
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub process:    Option<String>,
	/// The affected thread's name.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub thread:     Option<String>,
	/// The panic message or freeze description.
	pub message:    String,
	/// Where it panicked (`file:line:col`; `<redacted>:0:0` in a shipped
	/// build); for a freeze, how its frames were found when the usual walk
	/// could not, or what the system said the thread was doing when it could
	/// not be stopped.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub location:   Option<String>,
	/// Where the executable is loaded, `0x` hex.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub image_base: Option<String>,
	/// The backtrace's instruction pointers, `0x` hex, innermost first.
	#[serde(default, skip_serializing_if = "Vec::is_empty")]
	pub frames:     Vec<String>,
	/// What the app said about the system (`os`, `gpu`, …).
	#[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
	pub system:     BTreeMap<String, String>,
	/// The newest log lines, oldest first.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub log:        Option<String>,
}

/// This process as a report describes it, without a panic: what a report
/// the user sends carries besides their words ([`snapshot`]). The fields
/// are a [`Report`]'s, under the same names and caps.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Snapshot {
	/// The app's release (`0.9.10`).
	pub version: String,
	/// The build's target (`linux-x86_64`).
	pub target:  String,
	/// The commit it was built from.
	#[serde(skip_serializing_if = "Option::is_none")]
	pub commit:  Option<String>,
	/// Its release channel (`stable`, `canary`).
	#[serde(skip_serializing_if = "Option::is_none")]
	pub channel: Option<String>,
	/// The process's role (`tern`).
	#[serde(skip_serializing_if = "Option::is_none")]
	pub process: Option<String>,
	/// What the app said about the system (`os`, `gpu`, …).
	#[serde(skip_serializing_if = "BTreeMap::is_empty")]
	pub system:  BTreeMap<String, String>,
	/// The newest log lines, oldest first.
	#[serde(skip_serializing_if = "Option::is_none")]
	pub log:     Option<String>,
}

/// The process now as a [`Snapshot`]: the app's [`crash_context`] and the
/// newest log lines in at most `max_log` bytes, the home folder written `~`
/// as in crash reports.
pub fn snapshot(max_log: usize) -> Snapshot {
	let context = CONTEXT.lock().clone();
	let setup = SETUP.get();
	let home = setup.and_then(|s| s.home.clone()).or_else(home);
	let top = |key: &str| context.get(key).cloned();
	Snapshot {
		version: top("version").unwrap_or_default(),
		target:  top("target").unwrap_or_default(),
		commit:  top("commit"),
		channel: top("channel"),
		process: setup
			.map(|s| s.role.clone())
			.filter(|role| !role.is_empty()),
		system:  system(&context),
		log:     crate::ring::tail(max_log, LOCK_WAIT)
			.map(|log| tilde(&log, home.as_deref()))
			.filter(|log| !log.is_empty()),
	}
}

/// What the app said for its reports ([`crash_context`]).
static CONTEXT: Mutex<BTreeMap<String, String>> = Mutex::new(BTreeMap::new());

/// Reads the end of another process's log, applying the same home-directory
/// privacy rule as [`snapshot`]. Useful for reports filed by a CLI.
pub fn log_tail(path: &Path, max: usize) -> io::Result<String> {
	use std::io::{Read as _, Seek as _, SeekFrom};
	let mut file = fs::File::open(path)?;
	let start = file.metadata()?.len().saturating_sub(max as u64);
	file.seek(SeekFrom::Start(start))?;
	let mut bytes = Vec::new();
	file.take(max as u64).read_to_end(&mut bytes)?;
	let mut tail = bytes.as_slice();
	if start > 0
		&& let Some(n) = tail.iter().position(|&b| b == b'\n')
	{
		tail = &tail[n + 1..];
	}
	Ok(tilde(&String::from_utf8_lossy(tail), home().as_deref()))
}

/// Where this process writes its reports, once [`enable`] ran.
static SETUP: OnceLock<Setup> = OnceLock::new();

/// Panic reports this process started to write.
static WRITTEN: AtomicU32 = AtomicU32::new(0);
thread_local! {
	static LOCAL_ONLY: Cell<bool> = const { Cell::new(false) };
}

/// Runs an intentional panic injection without spooling a report.
/// The panic hook still logs it, and reports on other threads are unaffected.
pub fn without_report<T>(f: impl FnOnce() -> T) -> T {
	struct Restore<'a>(&'a Cell<bool>, bool);

	impl Drop for Restore<'_> {
		fn drop(&mut self) {
			self.0.set(self.1);
		}
	}

	LOCAL_ONLY.with(|flag| {
		let _restore = Restore(flag, flag.replace(true));
		f()
	})
}

/// This process's reports.
struct Setup {
	/// The folder.
	dir:   PathBuf,
	/// The process's role.
	role:  String,
	/// The user's home folder as text, for `~`.
	home:  Option<String>,
	/// The app's hooks.
	hooks: CrashHooks,
}

/// Sets `key` of every later report of this process to `value`.
///
/// An empty value removes it. `version`, `commit`, `target` and `channel`
/// go at the report's top, anything else under `system`. Keys and values
/// past the build service's lengths are cut; past [`MAX_SYSTEM`] `system`
/// keys a new one is dropped.
pub fn crash_context(key: &str, value: &str) {
	let key = clip(key.trim(), MAX_KEY);
	if key.is_empty() {
		return;
	}
	let top = TOP.contains(&key);
	let value = clip(value.trim(), if top { MAX_SHORT } else { MAX_VALUE });
	let mut context = CONTEXT.lock();
	if value.is_empty() {
		context.remove(key);
		return;
	}
	let system = context
		.keys()
		.filter(|k| !TOP.contains(&k.as_str()))
		.count();
	if !top && system >= MAX_SYSTEM && !context.contains_key(key) {
		return;
	}
	context.insert(key.to_owned(), value.to_owned());
}

/// The folder this process's reports go to, and the one an uploader reads
/// (`None` before [`init`](crate::init) or without a log directory).
pub fn folder() -> Option<PathBuf> {
	crate::log_dir().map(|dir| dir.join(DIR))
}

/// Turns reports on for this process: into `<log_dir>/crashes`, with
/// `hooks`; runs the start hook.
pub(crate) fn enable(log_dir: &Path, role: &str, hooks: CrashHooks) {
	let setup = Setup { dir: log_dir.join(DIR), role: role.to_owned(), home: home(), hooks };
	if SETUP.set(setup).is_ok()
		&& let Some(start) = hooks.start
	{
		start();
	}
}

/// The user's home folder as text, for `~`.
fn home() -> Option<String> {
	stencil_os::user::Env::current()
		.home()
		.and_then(|home| home.into_os_string().into_string().ok())
}

/// The incident-specific fields of a crash or freeze report.
struct Incident<'a> {
	thread:   &'a str,
	message:  &'a str,
	location: Option<&'a str>,
	frames:   Vec<String>,
}

/// Spools a panic's report unless it was injected or the process hit its cap.
pub(crate) fn report_panic(thread: &str, message: &str, location: Option<&str>, trace: &str) {
	let Some(setup) = SETUP.get() else { return };
	if LOCAL_ONLY.try_with(Cell::get).unwrap_or_default()
		|| WRITTEN.fetch_add(1, Ordering::Relaxed) >= PER_PROCESS
	{
		return;
	}
	spool(setup, Incident { thread, message, location, frames: panic_frames(trace) });
}

/// Whether this process has a report spool, independent of upload consent.
#[cfg(desktop)]
pub(crate) fn enabled() -> bool {
	SETUP.get().is_some()
}

/// Spools a UI freeze using the watched thread's sampled stack, not the
/// watchdog's, and the sampler's `note` on it as the location.
#[cfg(desktop)]
pub(crate) fn report_freeze(thread: &str, stack: &[usize], note: Option<&str>) {
	let Some(setup) = SETUP.get() else { return };
	spool(setup, freeze_incident(thread, stack, note));
}

#[cfg(desktop)]
fn freeze_incident<'a>(thread: &'a str, stack: &[usize], note: Option<&'a str>) -> Incident<'a> {
	let frames = stack
		.iter()
		.take(MAX_FRAMES)
		.enumerate()
		.filter(|&(_, &address)| address != 0)
		// The symbolicator subtracts one from return addresses. The first
		// sampled frame is already an instruction pointer.
		.map(|(i, &address)| format!("{:#x}", address + usize::from(i == 0)))
		.collect();
	Incident { thread, message: "Desktop UI froze", location: note, frames }
}

/// Writes the incident with bounded context and hands its path to the app.
fn spool(setup: &Setup, incident: Incident<'_>) {
	let now = jiff::Timestamp::now();
	let context = CONTEXT
		.try_lock_for(LOCK_WAIT)
		.map_or_default(|context| context.clone());
	let log = crate::ring::tail(MAX_LOG, LOCK_WAIT);
	let report = build(&context, incident, &Facts {
		crashed_at: now,
		role: &setup.role,
		home: setup.home.as_deref(),
		image_base: crate::image_base(),
		log,
	});
	let written = encode(report)
		.ok_or_else(|| io::Error::other("the report does not fit"))
		.and_then(|json| write(&setup.dir, &json, now.as_millisecond(), std::process::id()));
	match written {
		Ok(path) => {
			if let Some(then) = setup.hooks.written {
				then(&path);
			}
			tracing::info!(path = %path.display(), "crash report written");
		},
		Err(e) => tracing::warn!(error = %e, "cannot write the crash report"),
	}
}

/// What a report knows besides the incident and the app's context.
struct Facts<'a> {
	/// When the incident was reported.
	crashed_at: jiff::Timestamp,
	/// The process's role.
	role:       &'a str,
	/// The home folder, for `~`.
	home:       Option<&'a str>,
	/// [`crate::image_base`].
	image_base: usize,
	/// The newest log lines.
	log:        Option<String>,
}

/// The report of `incident` with `context`.
fn build(context: &BTreeMap<String, String>, incident: Incident<'_>, facts: &Facts<'_>) -> Report {
	let top = |key: &str| context.get(key).cloned();
	Report {
		version:    top("version").unwrap_or_default(),
		target:     top("target").unwrap_or_default(),
		commit:     top("commit"),
		channel:    top("channel"),
		crashed_at: facts.crashed_at.to_string(),
		process:    Some(clip(facts.role, MAX_SHORT).to_owned()).filter(|role| !role.is_empty()),
		thread:     Some(clip(incident.thread, MAX_THREAD).to_owned()),
		message:    clip(&tilde(incident.message, facts.home), MAX_MESSAGE).to_owned(),
		location:   incident
			.location
			.map(|location| clip(&tilde(location, facts.home), MAX_LOCATION).to_owned()),
		image_base: (facts.image_base != 0).then(|| format!("{:#x}", facts.image_base)),
		frames:     incident.frames,
		system:     system(context),
		log:        facts
			.log
			.as_deref()
			.map(|log| tilde(log, facts.home))
			.filter(|log| !log.is_empty()),
	}
}

/// The context's keys a report carries under `system`: all but [`TOP`], at
/// most [`MAX_SYSTEM`].
fn system(context: &BTreeMap<String, String>) -> BTreeMap<String, String> {
	context
		.iter()
		.filter(|(key, _)| !TOP.contains(&key.as_str()))
		.take(MAX_SYSTEM)
		.map(|(key, value)| (key.clone(), value.clone()))
		.collect()
}

/// The instruction pointers of a backtrace `{:#}` printed, innermost first,
/// at most [`MAX_FRAMES`]: each frame's first line, `N: 0x… - name`
/// (inlined callers follow on lines without a number or address).
fn panic_frames(trace: &str) -> Vec<String> {
	trace
		.lines()
		.filter_map(|line| {
			let (index, rest) = line.trim_start().split_once(':')?;
			if index.is_empty() || !index.bytes().all(|b| b.is_ascii_digit()) {
				return None;
			}
			let hex = rest.trim_start().strip_prefix("0x")?;
			let end = hex
				.find(|c: char| !c.is_ascii_hexdigit())
				.unwrap_or(hex.len());
			let digits = hex[..end].trim_start_matches('0');
			(end > 0).then(|| format!("0x{}", if digits.is_empty() { "0" } else { digits }))
		})
		.map(|ip| ip.to_ascii_lowercase())
		.take(MAX_FRAMES)
		.collect()
}

/// `text` with the home folder `home` written `~` where it is a whole path
/// part (`/home/ann/x`, not `/home/anna`).
fn tilde(text: &str, home: Option<&str>) -> String {
	let Some(home) = home
		.map(|home| home.trim_end_matches(['/', '\\']))
		.filter(|h| h.len() > 1)
	else {
		return text.to_owned();
	};
	let mut out = String::with_capacity(text.len());
	let mut rest = text;
	while let Some(at) = rest.find(home) {
		let after = &rest[at + home.len()..];
		let whole = after
			.chars()
			.next()
			.is_none_or(|c| !(c.is_alphanumeric() || matches!(c, '_' | '-' | '.')));
		out.push_str(&rest[..at]);
		out.push_str(if whole { "~" } else { home });
		rest = after;
	}
	out.push_str(rest);
	out
}

/// `text` cut to at most `max` bytes on a character boundary.
fn clip(text: &str, max: usize) -> &str {
	&text[..text.floor_char_boundary(max)]
}

/// `report` as JSON of at most [`MAX_BYTES`], the log's oldest lines
/// dropped as needed; `None` when even without them it is larger.
fn encode(mut report: Report) -> Option<Vec<u8>> {
	loop {
		let json = serde_json::to_vec(&report).ok()?;
		let Some(excess) = json
			.len()
			.checked_sub(MAX_BYTES)
			.filter(|&excess| excess > 0)
		else {
			return Some(json);
		};
		let log = report.log.as_mut()?;
		// Every byte cut is at least one byte of JSON (escapes are longer).
		let cut = log.ceil_char_boundary(excess.min(log.len()));
		let cut = log[cut..]
			.find('\n')
			.map_or(log.len(), |newline| cut + newline + 1);
		log.drain(..cut);
		if log.is_empty() {
			report.log = None;
		}
	}
}

/// Writes `json` as `<dir>/<millis>-<pid>.json` (through a temporary file
/// renamed into place: an uploader never reads half a report), then prunes
/// the folder to [`KEEP`] reports.
fn write(dir: &Path, json: &[u8], millis: i64, pid: u32) -> io::Result<PathBuf> {
	fs::create_dir_all(dir)?;
	for ms in millis..millis + 16 {
		let name = format!("{ms}-{pid}.json");
		let path = dir.join(&name);
		if path.exists() {
			continue;
		}
		let tmp = dir.join(format!(".{name}.tmp"));
		let mut file = match File::create_new(&tmp) {
			Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
			result => result?,
		};
		// Another report may have just renamed its temporary file to this path.
		if path.exists() {
			drop(file);
			let _ = fs::remove_file(&tmp);
			continue;
		}
		let written = file.write_all(json);
		drop(file);
		if let Err(e) = written.and_then(|()| fs::rename(&tmp, &path)) {
			let _ = fs::remove_file(&tmp);
			return Err(e);
		}
		prune(dir, KEEP);
		return Ok(path);
	}
	Err(io::ErrorKind::AlreadyExists.into())
}

/// The report files in `dir`, oldest first.
pub fn pending(dir: &Path) -> Vec<PathBuf> {
	let Ok(entries) = fs::read_dir(dir) else {
		return Vec::new();
	};
	let mut reports: Vec<(u64, u32, PathBuf)> = entries
		.filter_map(Result::ok)
		.filter_map(|entry| {
			let name = entry.file_name();
			let (ms, pid) = name.to_str()?.strip_suffix(".json")?.split_once('-')?;
			Some((ms.parse().ok()?, pid.parse().ok()?, entry.path()))
		})
		.collect();
	reports.sort_unstable();
	reports.into_iter().map(|(_, _, path)| path).collect()
}

/// Deletes the oldest reports in `dir` past `keep`, and temporary files
/// of writes that died.
fn prune(dir: &Path, keep: usize) {
	let reports = pending(dir);
	for path in &reports[..reports.len().saturating_sub(keep)] {
		let _ = fs::remove_file(path);
	}
	let Ok(entries) = fs::read_dir(dir) else {
		return;
	};
	let now = SystemTime::now();
	for entry in entries.filter_map(Result::ok) {
		let tmp = entry.path().extension().is_some_and(|ext| ext == "tmp");
		let stale = entry
			.metadata()
			.and_then(|meta| meta.modified())
			.is_ok_and(|at| now.duration_since(at).is_ok_and(|age| age > STALE_TMP));
		if tmp && stale {
			let _ = fs::remove_file(entry.path());
		}
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	const TRACE: &str = "   0:     0x5581aa01 - std::backtrace::Backtrace::create\n             at \
	                     /rustc/library/std/src/backtrace.rs:331:13\n   1:     0x5581ab02 - \
	                     <unknown>\n";

	fn panic(message: &str) -> Incident<'_> {
		Incident {
			thread: "main",
			message,
			location: Some("/home/ann/src/main.rs:3:9"),
			frames: panic_frames(TRACE),
		}
	}

	fn facts(log: Option<&str>) -> Facts<'static> {
		Facts {
			crashed_at: jiff::Timestamp::from_millisecond(1_790_000_000_123).unwrap(),
			role:       "tern",
			home:       Some("/home/ann"),
			image_base: 0x5581_0000,
			log:        log.map(str::to_owned),
		}
	}

	fn context() -> BTreeMap<String, String> {
		[("version", "0.9.10"), ("target", "linux-x86_64"), ("commit", "abc"), ("os", "Linux")]
			.into_iter()
			.map(|(k, v)| (k.to_owned(), v.to_owned()))
			.collect()
	}

	#[test]
	fn a_report_round_trips_as_the_contract_json() {
		let report = build(&context(), panic("boom"), &facts(Some("a\nb")));
		let json = encode(report.clone()).unwrap();
		let value: serde_json::Value = serde_json::from_slice(&json).unwrap();
		for key in ["version", "target", "crashed_at", "message"] {
			assert!(value[key].is_string(), "{key} is a required string");
		}
		assert_eq!(value["version"], "0.9.10");
		assert_eq!(value["commit"], "abc");
		assert_eq!(value["crashed_at"], "2026-09-21T14:13:20.123Z");
		assert_eq!(value["image_base"], "0x55810000");
		assert_eq!(value["frames"], serde_json::json!(["0x5581aa01", "0x5581ab02"]));
		assert_eq!(value["system"], serde_json::json!({ "os": "Linux" }));
		assert!(value.get("channel").is_none(), "unset optional fields are left out");
		assert_eq!(serde_json::from_slice::<Report>(&json).unwrap(), report);
	}

	#[test]
	fn the_home_folder_reads_tilde_only_as_a_whole_path_part() {
		let report =
			build(&context(), panic("open /home/ann/x and /home/anna/y"), &facts(Some("/home/ann")));
		assert_eq!(report.message, "open ~/x and /home/anna/y");
		assert_eq!(report.location.as_deref(), Some("~/src/main.rs:3:9"));
		assert_eq!(report.log.as_deref(), Some("~"));
		assert_eq!(tilde("C:\\Users\\ann\\a", Some("C:\\Users\\ann\\")), "~\\a");
		assert_eq!(tilde("/x", Some("/")), "/x", "a root home is left alone");
	}

	#[test]
	fn an_oversized_report_drops_the_oldest_log_lines() {
		let line = "x".repeat(1023);
		let log = (0..400)
			.map(|i| format!("{i:03}{line}"))
			.collect::<Vec<_>>()
			.join("\n");
		let report = build(&context(), panic("boom"), &facts(Some(&log)));
		let json = encode(report).unwrap();
		assert!(json.len() <= MAX_BYTES);
		let back: Report = serde_json::from_slice(&json).unwrap();
		let kept = back.log.unwrap();
		assert!(kept.ends_with(&format!("399{line}")), "the newest line stays");
		assert!(kept.starts_with(|c: char| c.is_ascii_digit()), "whole lines only");
		assert!(!kept.contains(&format!("000{line}")), "the oldest go");
	}

	#[test]
	fn the_folder_keeps_the_newest_reports() {
		let tmp = tempfile::tempdir().unwrap();
		let dir = tmp.path().join(DIR);
		for ms in 0..KEEP as i64 + 3 {
			write(&dir, b"{}", 1_000 + ms, 7).unwrap();
		}
		let kept = pending(&dir);
		assert_eq!(kept.len(), KEEP);
		assert!(kept[0].ends_with("1003-7.json"), "the three oldest went: {kept:?}");
		let again = write(&dir, b"{}", 1_012, 7).unwrap();
		assert!(again.ends_with("1013-7.json"), "a taken millisecond takes the next");
		assert!(
			fs::read_dir(&dir)
				.unwrap()
				.all(|e| { !e.unwrap().file_name().to_string_lossy().ends_with(".tmp") })
		);
	}

	#[test]
	fn local_panics_leave_the_report_budget_for_real_failures() {
		let tmp = tempfile::tempdir().unwrap();
		enable(tmp.path(), "test", CrashHooks::default());
		let dir = tmp.path().join(DIR);
		let injected = std::panic::catch_unwind(|| {
			without_report(|| {
				without_report(|| report_panic("main", "nested injection", None, TRACE));
				report_panic("main", "injection", None, TRACE);
				panic!("injection");
			});
		});
		assert!(injected.is_err());
		assert!(pending(&dir).is_empty());
		for _ in 0..PER_PROCESS + 2 {
			report_panic("main", "boom", None, TRACE);
		}
		assert_eq!(pending(&dir).len(), PER_PROCESS as usize);
	}

	#[cfg(desktop)]
	#[test]
	fn freeze_uses_the_crash_spool_with_the_watched_threads_frames() {
		let tmp = tempfile::tempdir().unwrap();
		let setup = Setup {
			dir:   tmp.path().join(DIR),
			role:  String::from("window"),
			home:  None,
			hooks: CrashHooks::default(),
		};
		let target = crate::sample::Target::current();
		stencil_thread::Builder::new("freeze-test", stencil_thread::Qos::Utility)
			.spawn(move || {
				let mut stack = [0; crate::sample::MAX_DEPTH];
				let capture = target.capture(&mut stack);
				let len = capture.depth;
				assert!(len > 0 && stack[0] != 0, "could not capture the blocked test thread");
				spool(&setup, freeze_incident("ui", &stack[..len], capture.note.as_deref()));
				let files = pending(&setup.dir);
				let report: Report = serde_json::from_slice(&fs::read(&files[0]).unwrap()).unwrap();
				assert_eq!(report.thread.as_deref(), Some("ui"));
				assert_eq!(report.message, "Desktop UI froze");
				assert_eq!(report.frames[0], format!("{:#x}", stack[0] + 1));
				assert_eq!(report.location, capture.note, "the sampler's note is the location");
			})
			.unwrap()
			.join()
			.unwrap();
	}

	#[test]
	fn the_context_caps_system_keys_and_cuts_values() {
		for i in 0..MAX_SYSTEM + 5 {
			crash_context(&format!("cap_test_{i:03}"), "v");
		}
		crash_context("version", &"9".repeat(100));
		let context = CONTEXT.lock().clone();
		let system = context
			.keys()
			.filter(|k| !TOP.contains(&k.as_str()))
			.count();
		assert_eq!(system, MAX_SYSTEM);
		assert_eq!(context["version"].len(), MAX_SHORT);
	}
}
