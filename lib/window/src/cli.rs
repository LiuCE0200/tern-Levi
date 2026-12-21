//! Every app's command line ([`run`], the `main` [`#[app]`](crate::app)
//! emits for an app without `stencil-harness`):
//!
//! ```text
//! <app> [--exit-after-first-frame] [ARGS]      the window
//! <app> register | unregister                   URL schemes and file types for this user
//! <app> bundle [--out DIR] [--version V] [--exe PATH] [--helper PATH] [--icns FILE]
//!                                               a macOS `<Name>.app` of this executable
//! <app> help                                    the usage
//! ```
//!
//! `stencil-harness`'s command line is built from the same pieces
//! ([`start`], [`trace`], [`split`], [`window`] with a [`Launcher`],
//! [`associate`], [`bundle`], [`finish`]) and adds `shot`, `serve`, `ctl`,
//! `help dev` and the window's control endpoint.
//!
//! Arguments the runtime does not take (`ARGS`, flags in
//! [`App::VALUE_FLAGS`] with their value) go to [`App::boot`]. With
//! [`App::SINGLE_INSTANCE`], opening the window while another instance runs
//! hands the launch to it and exits 0.
//!
//! Before anything else the runtime sets the app's identity
//! ([`App::identity`]), associations (its [`App::BUNDLE`]'s) and web view
//! policy (`App::WEB_VIEWS`, the `webview` feature). The window takes
//! `--open-url URL` and `--open-file PATH` (how registered links and files
//! launch the app) out
//! of the arguments and delivers them as `SystemEvent::OpenUrl` /
//! `OpenFiles` once the document is attached.
//! `register` / `unregister` register the associations for the current
//! user (the app becomes its schemes' default handler) or undo it, printing
//! what they did; `bundle` writes `<DIR>/<DISPLAY_NAME>.app` (default
//! `target/bundle`) with this executable, an `Info.plist` declaring the
//! identity, associations and `Info.plist` policy at version `V` (default:
//! the workspace version), the app's launch agents (its [`App::BUNDLE`]'s),
//! the app icon and the document icons. Off macOS it packages a
//! macOS build of the app instead (`--exe PATH`, required there), whose icon
//! it reads from `--icns FILE`: only macOS builds embed the `.icns`. An app
//! with a helper app gives the helper's executable, `--helper PATH` (Tern's
//! `tern-tray`), which the bundle carries in `Contents/Helpers`
//! ([`crate::bundle::write`]).

use std::{path::PathBuf, process::ExitCode};

use stencil_platform::Associations;
#[cfg(feature = "associations")]
use stencil_platform::{AppIdentity, DesktopEntry};
use stencil_trace::{errln, outln};

use crate::{App, Mode, boot, launch};

/// An extension's standalone desktop entrypoint. It receives the owning
/// app's name (for shots) and GPU settings, not an instance of the app.
#[cfg(desktop)]
pub type Child =
	fn(&'static str, fn() -> crate::GpuOptions) -> std::io::Result<std::convert::Infallible>;

/// Whether a private argument requests an extension child, so an executable
/// with its own pre-launch work can skip that work and enter the runtime.
#[cfg(desktop)]
pub fn child_flag(arg: &str) -> bool {
	arg.starts_with("--stencil-")
}

/// The window flag that exits once the first frame is interactive.
const EXIT_AFTER_FIRST_FRAME: &str = "--exit-after-first-frame";

/// A command-line error: printed with where help is, exit code 2
/// ([`finish`]).
#[derive(Debug)]
pub struct Usage(pub String);

/// Arguments [`split`] did not take: positionals and the app's flags.
#[derive(Debug, Default)]
pub struct Split {
	/// Positional arguments.
	pub positional: Vec<String>,
	/// Flags for [`App::boot`] (with their values for [`App::VALUE_FLAGS`]).
	pub app:        Vec<String>,
}

/// What another crate adds to the window's launch ([`window`]):
/// `stencil-harness`'s control endpoint.
pub trait Launcher {
	/// Its flags, each taking a value.
	fn flags(&self) -> &'static [&'static str];

	/// Takes `value`, the value of its flag `flag`.
	fn flag(&mut self, flag: &str, value: String);

	/// Runs once the app booted, right before the window launches.
	///
	/// # Errors
	/// The launch cannot go on: the window fails with the message.
	fn launch(self) -> Result<(), String>;
}

/// No additions.
impl Launcher for () {
	fn flags(&self) -> &'static [&'static str] {
		&[]
	}

	fn flag(&mut self, _: &str, _: String) {}

	fn launch(self) -> Result<(), String> {
		Ok(())
	}
}

/// Sets app `A`'s launch marker, identity, web view policy and associations,
/// then returns its command line (without the program name) as
/// [`App::argv`] rewrites it.
pub fn start<A: App>() -> Vec<String> {
	crate::perf::launch_mark("main");
	crate::i18n::init_system_locale();
	stencil_platform::set_launch_marker(crate::perf::launch_mark);
	stencil_platform::set_app_identity(A::identity());
	#[cfg(target_os = "android")]
	let args = stencil_platform::android::args();
	#[cfg(not(target_os = "android"))]
	let args: Vec<String> = std::env::args().skip(1).collect();
	#[cfg(desktop)]
	if let Some(flag) = args.first().filter(|arg| child_flag(arg)) {
		trace::<A>(Some("extension-child"));
		let error = match A::extensions::<A>().child(flag) {
			Some(child) => match child(A::NAME, A::gpu_options) {
				Err(error) => error.to_string(),
				Ok(never) => match never {},
			},
			None => format!("unknown extension child {flag}"),
		};
		errln!("{}: {error}", A::NAME);
		std::process::exit(1);
	}
	#[cfg(feature = "webview")]
	if let Some(policy) = A::WEB_VIEWS {
		stencil_platform::set_webview_policy(policy);
	}
	launch::set_associations((A::BUNDLE.associations)());
	A::argv(args)
}

/// Starts `A`'s diagnostics ([`stencil_trace`]) as [`App::trace`] adjusts
/// them: logging to the file of `role` (`<NAME>` for the window,
/// `<NAME>-serve`, …), or to standard error only for `None` (short
/// commands).
pub fn trace<A: App>(role: Option<&str>) {
	if let Some(role) = role {
		stencil_trace::init(A::trace(stencil_trace::Config::new(A::DISPLAY_NAME, role)));
	} else {
		let config = stencil_trace::Config::new(A::DISPLAY_NAME, A::NAME);
		stencil_trace::init(A::trace(config).without_file());
	}
}

/// Splits `args` into the flags `ours` takes, positionals and app
/// arguments: `take` gets each of our flags with a reader of its value.
///
/// # Errors
/// A flag lacks its value, or `take` refuses one.
pub fn split<A: App>(
	args: Vec<String>,
	ours: impl Fn(&str) -> bool,
	mut take: impl FnMut(&str, &mut dyn FnMut() -> Result<String, Usage>) -> Result<(), Usage>,
) -> Result<Split, Usage> {
	let mut split = Split::default();
	let mut it = args.into_iter();
	while let Some(arg) = it.next() {
		let flag = arg.as_str();
		let mut value = || {
			it.next()
				.ok_or_else(|| Usage(stencil_i18n::tr!("cli.missing_flag_value", flag = flag)))
		};
		if ours(flag) {
			take(flag, &mut value)?;
		} else if A::VALUE_FLAGS.contains(&flag) {
			let v = value()?;
			split.app.extend([arg, v]);
		} else if flag.starts_with('-') {
			split.app.push(arg);
		} else {
			split.positional.push(arg);
		}
	}
	Ok(split)
}

/// Prints `err` prefixed with the app name; exit code 1.
pub fn fail<A: App>(err: impl std::fmt::Display) -> ExitCode {
	errln!("{}", stencil_i18n::tr!("cli.failure", app = A::NAME, error = err.to_string()));
	ExitCode::FAILURE
}

/// [`fail`] for a window launch: Explorer or the Start menu start the app
/// with no standard error to print to, so the message also shows in a
/// message box then ([`stencil_os::console::alert`]).
fn fail_window<A: App>(err: impl std::fmt::Display) -> ExitCode {
	let message = err.to_string();
	stencil_os::console::alert(A::DISPLAY_NAME, &message);
	fail::<A>(message)
}

/// The app booted for its window, on the heap.
///
/// Never inlined: its frame, which holds the app by value, is gone before the
/// window launches, so the frames that stay for the life of the process
/// ([`window`], [`boot::run`]) hold a pointer. An app can be large (Tern's is
/// some 90 KiB) and the main thread's stack small (1 MiB on iOS).
///
/// # Errors
/// The app does not boot ([`App::boot`]'s message).
#[inline(never)]
fn booted<A: App>(args: &[String]) -> Result<Box<A>, String> {
	A::boot(args, Mode::Window).map(Box::new)
}

/// The window, booted from `args`; `launcher` takes its flags and runs
/// right before it launches.
///
/// # Errors
/// Bad arguments, or the app does not boot.
pub fn window<A: App>(args: Vec<String>, mut launcher: impl Launcher) -> Result<ExitCode, Usage> {
	let launch = stencil_platform::split_launch(args);
	let flags = launcher.flags();
	let mut exit_after_first_frame = false;
	let split = split::<A>(
		launch.args,
		|flag| flag == EXIT_AFTER_FIRST_FRAME || flags.contains(&flag),
		|flag, value| {
			if flag == EXIT_AFTER_FIRST_FRAME {
				exit_after_first_frame = true;
			} else {
				launcher.flag(flag, value()?);
			}
			Ok(())
		},
	)?;
	if exit_after_first_frame {
		crate::perf::exit_when_interactive();
	}
	if A::SINGLE_INSTANCE
		&& !stencil_platform::single_instance(
			&stencil_platform::app_identity().id,
			std::env::args().skip(1).collect(),
		) {
		// The running instance took this launch (open requests included).
		return Ok(ExitCode::SUCCESS);
	}
	let cwd = std::env::current_dir().unwrap_or_default();
	let opens = launch::opens(launch.urls, launch.files, &cwd);
	let mut app_args = split.positional;
	app_args.extend(split.app);
	// The device the app picks opens while the app boots and the platform
	// launches.
	let gpu = match boot::open_gpu(A::DISPLAY_NAME, A::gpu_options) {
		Ok(gpu) => gpu,
		Err(err) => {
			return Ok(fail_window::<A>(stencil_i18n::tr!(
				"gpu.unavailable",
				error = err.to_string(),
			)));
		},
	};
	let booting = tracing::debug_span!("app_boot").entered();
	let app = booted::<A>(&app_args).map_err(|message| {
		stencil_os::console::alert(A::DISPLAY_NAME, &message);
		Usage(message)
	})?;
	drop(booting);
	crate::perf::launch_mark("boot");
	if let Err(err) = launcher.launch() {
		return Ok(fail_window::<A>(err));
	}
	boot::run(app, gpu, opens)
}

/// The associations as indented lines: `scheme://` rows, file types with
/// their extensions, then folders and, for an app whose desktop entry makes
/// it one (`desktop`), the terminal emulator role.
#[cfg(feature = "associations")]
fn describe(associations: &Associations, desktop: &DesktopEntry) -> String {
	let mut lines = Vec::new();
	for scheme in &associations.schemes {
		lines.push(format!("  {}:// ({})", scheme.scheme, scheme.name));
	}
	for kind in &associations.file_types {
		let extensions: Vec<String> = kind
			.extensions
			.iter()
			.map(|ext| format!(".{ext}"))
			.collect();
		lines.push(format!("  {} ({})", extensions.join(" "), kind.name));
	}
	if associations.folders {
		lines.push(stencil_i18n::tr!("cli.associate_folders").into_owned());
	}
	if desktop.command_flag.is_some() {
		lines.push(stencil_i18n::tr!("cli.associate_terminal").into_owned());
	}
	lines.join("\n")
}

/// `register` / `unregister`: the app's URL schemes, file types, folder
/// action and terminal role for the current user. Without the
/// `associations` feature an app with any fails.
///
/// # Errors
/// Arguments were given.
pub fn associate<A: App>(register: bool, args: &[String]) -> Result<ExitCode, Usage> {
	let verb = if register { "register" } else { "unregister" };
	if !args.is_empty() {
		return Err(Usage(stencil_i18n::tr!("cli.associate_arguments", verb = verb)));
	}
	let app = stencil_platform::app_identity();
	let associations = launch::associations();
	if associations == &Associations::default() {
		outln!("{}", stencil_i18n::tr!("cli.associate_nothing", app = A::NAME, verb = verb));
		return Ok(ExitCode::SUCCESS);
	}
	Ok(apply::<A>(register, verb, app, associations))
}

/// Registers (`register`) or unregisters `associations` for `app`, then
/// prints what it did and which schemes the app is the default handler of.
#[cfg(feature = "associations")]
fn apply<A: App>(
	register: bool,
	verb: &str,
	app: &AppIdentity,
	associations: &Associations,
) -> ExitCode {
	let result = if register {
		stencil_platform::register_associations(app, associations)
	} else {
		stencil_platform::unregister_associations(app, associations)
	};
	if let Err(err) = result {
		return fail::<A>(stencil_i18n::tr!(
			"cli.associate_failure",
			verb = verb,
			error = err.to_string(),
		));
	}
	let done = if register {
		stencil_i18n::tr!("cli.registered")
	} else {
		stencil_i18n::tr!("cli.unregistered")
	};
	outln!(
		"{}",
		stencil_i18n::tr!(
			"cli.associate_done",
			app = A::NAME,
			done = done,
			name = &app.name,
			id = &app.id,
			associations = describe(associations, &app.bundle.desktop),
		),
	);
	for scheme in &associations.schemes {
		let default = stencil_platform::is_default_for_scheme(app, &scheme.scheme);
		let answer = if default {
			stencil_i18n::tr!("cli.current_handler")
		} else {
			stencil_i18n::tr!("cli.other_handler")
		};
		outln!(
			"{}",
			stencil_i18n::tr!("cli.associate_handler", scheme = &scheme.scheme, answer = answer),
		);
	}
	ExitCode::SUCCESS
}

/// Fails: this build cannot register (no `associations` feature).
#[cfg(not(feature = "associations"))]
fn apply<A: App>(
	_register: bool,
	verb: &str,
	_app: &stencil_platform::AppIdentity,
	_associations: &Associations,
) -> ExitCode {
	fail::<A>(stencil_i18n::tr!("cli.associate_unavailable", verb = verb))
}

/// `bundle`: a macOS app bundle around this executable, or around the
/// macOS build of the app `--exe` names.
///
/// # Errors
/// Bad arguments, or the icon or executable is missing.
pub fn bundle<A: App>(args: Vec<String>) -> Result<ExitCode, Usage> {
	let mut out = PathBuf::from("target/bundle");
	let mut version = env!("CARGO_PKG_VERSION").to_owned();
	let (mut exe, mut helper, mut icns) = (None, None, None);
	let mut it = args.into_iter();
	while let Some(arg) = it.next() {
		let mut value = |flag: &str| {
			it.next()
				.ok_or_else(|| Usage(stencil_i18n::tr!("cli.missing_flag_value", flag = flag)))
		};
		match arg.as_str() {
			"--out" => out = PathBuf::from(value("--out")?),
			"--version" => version = value("--version")?,
			"--exe" => exe = Some(PathBuf::from(value("--exe")?)),
			"--helper" => helper = Some(PathBuf::from(value("--helper")?)),
			"--icns" => icns = Some(PathBuf::from(value("--icns")?)),
			other => {
				return Err(Usage(stencil_i18n::tr!(
					"cli.bundle_argument",
					other = format!("{other:?}"),
				)));
			},
		}
	}
	let exe = match exe {
		Some(exe) => exe,
		None if cfg!(target_os = "macos") => match std::env::current_exe() {
			Ok(exe) => exe,
			Err(err) => {
				return Ok(fail::<A>(stencil_i18n::tr!(
					"cli.bundle_executable",
					error = err.to_string(),
				)));
			},
		},
		None => {
			return Err(Usage(stencil_i18n::tr!("cli.bundle_macos_only").into_owned()));
		},
	};
	let app = stencil_platform::app_identity();
	let read = match icns
		.map(|file| std::fs::read(&file).map_err(|err| (file, err)))
		.transpose()
	{
		Ok(read) => read,
		Err((file, err)) => {
			return Ok(fail::<A>(stencil_i18n::tr!(
				"cli.bundle_file",
				file = file.to_string_lossy(),
				error = err.to_string(),
			)));
		},
	};
	let icns = match (read.as_deref(), app.icon) {
		(Some(bytes), _) => Some(bytes),
		(None, Some(icon)) if !icon.icns.is_empty() => Some(icon.icns),
		(None, Some(_)) => {
			return Err(Usage(stencil_i18n::tr!("cli.bundle_icon").into_owned()));
		},
		(None, None) => None,
	};
	let written = crate::bundle::write(
		app,
		launch::associations(),
		&exe,
		helper.as_deref(),
		icns,
		&out,
		&version,
	);
	match written {
		Ok(path) => {
			outln!(
				"{}",
				stencil_i18n::tr!(
					"cli.bundle_written",
					app = A::NAME,
					path = path.to_string_lossy(),
					id = &app.id,
					version = version,
				),
			);
			Ok(ExitCode::SUCCESS)
		},
		Err(err) => Ok(fail::<A>(stencil_i18n::tr!("cli.bundle_error", error = err.to_string()))),
	}
}

/// `help`: the usage.
fn help<A: App>(args: &[String]) -> Result<ExitCode, Usage> {
	if !args.is_empty() {
		return Err(Usage(stencil_i18n::tr!(
			"cli.help_arguments",
			arguments = format!("{:?}", args.join(" ")),
		)));
	}
	let name = A::NAME;
	outln!("{}", stencil_i18n::tr!("cli.usage", name = name, exit_flag = EXIT_AFTER_FIRST_FRAME));
	Ok(ExitCode::SUCCESS)
}

/// The exit code of a command's `result`: a usage error is printed with
/// where help is (``see `<NAME> <topic>` ``), exit code 2.
pub fn finish<A: App>(result: Result<ExitCode, Usage>, topic: &str) -> ExitCode {
	result.unwrap_or_else(|Usage(msg)| {
		errln!(
			"{}",
			stencil_i18n::tr!("cli.usage_failure", name = A::NAME, msg = msg, topic = topic),
		);
		ExitCode::from(2)
	})
}

/// Runs app `A`'s command line from `std::env::args`: its window,
/// `register`, `unregister`, `bundle` and `help`.
pub fn run<A: App>() -> ExitCode {
	let mut args = start::<A>().into_iter();
	let first = args.next();
	let short = matches!(
		first.as_deref(),
		Some("register" | "unregister" | "bundle" | "help" | "-h" | "--help")
	);
	trace::<A>((!short).then_some(A::NAME));
	let rest: Vec<String> = args.collect();
	let result = match first.as_deref() {
		Some("register") => associate::<A>(true, &rest),
		Some("unregister") => associate::<A>(false, &rest),
		Some("bundle") => bundle::<A>(rest),
		Some("help" | "-h" | "--help") => help::<A>(&rest),
		Some(_) => window::<A>(first.into_iter().chain(rest).collect(), ()),
		None => window::<A>(Vec::new(), ()),
	};
	finish::<A>(result, "help")
}
