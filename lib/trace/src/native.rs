//! The subscriber on native systems: log file, standard error, profile
//! recorder, `log` bridge, panic hook and exit flush.

use std::{any::TypeId, io::IsTerminal, path::PathBuf, sync::OnceLock};

use stencil_os::user::Env;
use tracing::{
	Event, Metadata, Subscriber,
	level_filters::LevelFilter,
	span::{Attributes, Id, Record},
	subscriber::Interest,
};
use tracing_log::AsLog;
use tracing_subscriber::{
	Layer,
	filter::Targets,
	fmt,
	layer::{Context, SubscriberExt},
};

use crate::{
	Config, STDERR_DEFAULT, custom, dependency_level, directives, file, log_default, ours, profile,
	ring,
};

/// Where this process writes its log and profiles, the name its files take
/// ([`Config`]'s role) and what the app counts as its own; set once
/// [`install`] ran.
pub struct Home {
	/// The log directory (`None` without one: no home, no `<prefix>_LOG_DIR`).
	pub dir:      Option<PathBuf>,
	/// The role.
	pub role:     String,
	/// The target prefixes logged from `info` (`stencil` and the app's).
	pub ours:     Vec<String>,
	/// The directives a profile records without any of its own.
	pub profile:  String,
	/// The variable that moves the log directory (`STENCIL_LOG_DIR`).
	pub dir_var:  String,
	/// The most verbose level the log file and standard error let through
	/// for dependencies; a recording profile may raise `log`'s past it.
	dependencies: LevelFilter,
}

#[cfg(test)]
impl Home {
	/// A home in `dir` for tests, role `test`, the framework's identity.
	pub fn scratch(dir: &std::path::Path) -> Self {
		let ours = ours(&Config::new("Test", "test"));
		Self {
			dir: Some(dir.to_owned()),
			role: "test".to_owned(),
			profile: directives(&ours, "trace", None),
			ours,
			dir_var: "STENCIL_LOG_DIR".to_owned(),
			dependencies: LevelFilter::OFF,
		}
	}
}

/// Set by [`install`].
pub static HOME: OnceLock<Home> = OnceLock::new();

// `Filtered` looks up span IDs even for callbacks its inner layer ignores.
// The loggers don't emit lifecycle events; fmt only needs fields for event
// context.
struct LogCallbacks<L, const SPAN_FIELDS: bool = true>(L);

impl<S: Subscriber, L: Layer<S>, const SPAN_FIELDS: bool> Layer<S>
	for LogCallbacks<L, SPAN_FIELDS>
{
	fn on_layer(&mut self, subscriber: &mut S) {
		self.0.on_layer(subscriber);
	}

	fn register_callsite(&self, meta: &'static Metadata<'static>) -> Interest {
		self.0.register_callsite(meta)
	}

	fn enabled(&self, meta: &Metadata<'_>, cx: Context<'_, S>) -> bool {
		self.0.enabled(meta, cx)
	}

	fn max_level_hint(&self) -> Option<LevelFilter> {
		self.0.max_level_hint()
	}

	fn on_new_span(&self, attrs: &Attributes<'_>, id: &Id, cx: Context<'_, S>) {
		// Even the ring must consume its per-layer filter decision for this span.
		self.0.on_new_span(attrs, id, cx);
	}

	fn on_record(&self, id: &Id, values: &Record<'_>, cx: Context<'_, S>) {
		if SPAN_FIELDS {
			self.0.on_record(id, values, cx);
		}
	}

	fn event_enabled(&self, event: &Event<'_>, cx: Context<'_, S>) -> bool {
		self.0.event_enabled(event, cx)
	}

	fn on_event(&self, event: &Event<'_>, cx: Context<'_, S>) {
		self.0.on_event(event, cx);
	}

	unsafe fn downcast_raw(&self, id: TypeId) -> Option<*const ()> {
		// SAFETY: the inner layer implements the downcast for its own types,
		// including the marker tracing-subscriber uses to detect its filter.
		unsafe { self.0.downcast_raw(id) }
	}
}

/// Builds and installs the subscriber for `config`.
pub fn install(config: Config<'_>) {
	let ours = ours(&config);
	let var = |name: &str| format!("{}_{name}", config.env);
	let log_var = var("LOG");
	let custom = custom(&log_var, std::env::var(&log_var).ok().as_deref());
	let (directives_set, bad) = match custom {
		Some(Ok(directives)) => (Some(directives), None),
		Some(Err(why)) => (None, Some(why)),
		None => (None, None),
	};
	let log_filter = directives_set.clone().unwrap_or_else(|| log_default(&ours));
	let stderr_filter =
		directives_set.unwrap_or_else(|| Targets::new().with_default(STDERR_DEFAULT));
	let ring_filter = log_filter.clone();
	let dir_var = var("LOG_DIR");
	let dir = std::env::var_os(&dir_var)
		.filter(|dir| !dir.is_empty())
		.map(PathBuf::from)
		.or_else(|| config.log_dir.map(std::path::Path::to_path_buf))
		.or_else(|| Env::current().log_dir(config.app));
	let opened = match (&dir, config.file) {
		(Some(dir), true) => Some(file::LogFile::open(dir, config.role)),
		_ => None,
	};
	let (log, unopened) = match opened {
		Some(Ok(log)) => (Some(log), None),
		Some(Err(e)) => (None, Some(e)),
		None => (None, None),
	};
	let stderr_level = if config.stderr {
		dependency_level(&stderr_filter, &ours)
	} else {
		LevelFilter::OFF
	};
	let dependencies = stderr_level.max(if log.is_some() {
		dependency_level(&log_filter, &ours)
	} else {
		LevelFilter::OFF
	});
	let crash_dir = dir
		.clone()
		.filter(|_| log.is_some() && config.crash.is_some());
	let log_layer = log.map(|log| {
		LogCallbacks::<_, true>(
			fmt::layer()
				.with_writer(log)
				.with_ansi(false)
				.with_timer(file::Stamp::new())
				.with_thread_names(true)
				.with_filter(log_filter),
		)
	});
	let stderr_layer = config.stderr.then(|| {
		LogCallbacks::<_, true>(
			fmt::layer()
				.with_writer(std::io::stderr)
				.with_ansi(std::io::stderr().is_terminal())
				.without_time()
				.with_filter(stderr_filter),
		)
	});
	let subscriber = tracing_subscriber::registry()
		.with(log_layer)
		.with(stderr_layer)
		.with(profile::layer())
		.with(LogCallbacks::<_, false>(ring::layer().with_filter(ring_filter)));
	if tracing::subscriber::set_global_default(subscriber).is_err() {
		return;
	}
	let profile_default = directives(&ours, "trace", config.profile);
	let _ = HOME.set(Home {
		dir,
		role: config.role.to_owned(),
		ours,
		profile: profile_default,
		dir_var,
		dependencies,
	});
	// Another `log` logger (none in this workspace) keeps its records.
	let _ = tracing_log::LogTracer::builder()
		.with_max_level(dependencies.as_log())
		.init();
	hook_panics();
	if let (Some(dir), Some(hooks)) = (&crash_dir, config.crash) {
		crate::crash::enable(dir, config.role, hooks);
	}
	// SAFETY: `at_exit` is an `extern "C" fn()` that never unwinds (it only
	// writes buffered bytes).
	unsafe { libc::atexit(at_exit) };
	tracing::info!(
		app = config.app,
		role = config.role,
		pid = std::process::id(),
		os = std::env::consts::OS,
		arch = std::env::consts::ARCH,
		"started"
	);
	if let Some(why) = bad {
		tracing::warn!("{why}; using the default filter");
	}
	if let Some(e) = unopened {
		tracing::warn!(error = %e, "no log file");
	}
	let trace_var = var("TRACE");
	let trace = std::env::var(&trace_var)
		.ok()
		.filter(|v| !v.trim().is_empty());
	if let Some(trace) = trace {
		let directives = (trace.trim() != "1").then_some(trace.trim());
		// Also in the log: a Windows window has no standard error to print to.
		match profile::start(directives) {
			Ok(path) => {
				crate::errln!("{}: recording a profile to {}", config.role, path.display());
				tracing::info!(path = %path.display(), "recording a profile");
			},
			Err(why) => {
				crate::errln!("{}: {trace_var}: {why}", config.role);
				tracing::info!("{trace_var}: {why}");
			},
		}
	}
}

/// Lets dependencies' `log` records through from `level` while a profile
/// records (back to the log's own with `None`).
pub fn set_profile_dependencies(level: Option<LevelFilter>) {
	let Some(home) = HOME.get() else { return };
	let base = home.dependencies;
	log::set_max_level(level.map_or(base, |level| level.max(base)).as_log());
}

/// Logs every panic as an error with its backtrace, writes the crash report
/// when reports are on ([`crate::crash`]) and writes the log out before the
/// previous hook runs (which may abort).
///
/// The backtrace is the full one, every frame with its address, beside the
/// [`image_base`]: a shipped build is stripped, so its frames have no names
/// until resolved against that build's symbols (an app's packaging keeps
/// them).
fn hook_panics() {
	let previous = std::panic::take_hook();
	std::panic::set_hook(Box::new(move |info| {
		let message = info.payload_as_str().unwrap_or("(not a string)");
		let thread = std::thread::current();
		let thread = thread.name().unwrap_or("(unnamed)");
		let location = info.location().map(ToString::to_string);
		let trace = format!("{:#}", std::backtrace::Backtrace::force_capture());
		tracing::error!(
			thread,
			location = location.as_deref().unwrap_or("(unknown)"),
			image_base = format_args!("{:#x}", image_base()),
			"panicked: {message}\n{trace}"
		);
		crate::crash::report_panic(thread, message, location.as_deref(), &trace);
		crate::flush();
		previous(info);
	}));
}

/// Where this process's executable is loaded: a backtrace's addresses minus
/// it are offsets into the executable, which its symbols resolve. 0 when the
/// system does not say.
pub fn image_base() -> usize {
	#[cfg(unix)]
	{
		let mut info = std::mem::MaybeUninit::<libc::Dl_info>::zeroed();
		let here: fn() -> usize = image_base;
		// SAFETY: `here` is code of the executable (this crate links into it
		// statically) and `info` is writable; `dladdr` only fills it.
		let found = unsafe { libc::dladdr(here as *const libc::c_void, info.as_mut_ptr()) };
		if found == 0 {
			return 0;
		}
		// SAFETY: `dladdr` succeeded, so it filled `info`.
		unsafe { info.assume_init() }.dli_fbase.addr()
	}
	#[cfg(windows)]
	{
		use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;

		// SAFETY: a null name is the executable's own module.
		unsafe { GetModuleHandleW(std::ptr::null()) }.addr()
	}
}

/// Writes the buffered log out and finishes a recording profile as the
/// process exits.
extern "C" fn at_exit() {
	profile::close();
	file::flush();
}
