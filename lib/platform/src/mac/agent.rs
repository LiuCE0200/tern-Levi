//! macOS agents ([`crate::agent`]): launch agents in the main bundle's
//! `Contents/Library/LaunchAgents`, registered through `SMAppService` and
//! started with `launchctl kickstart` (`SMAppService` registers a job but
//! starts none that is not run at load, and launchd has no public API that
//! does); launch daemons in its `Contents/Library/LaunchDaemons`, registered
//! the same way and started by launchd on demand.

use std::{
	path::{Path, PathBuf},
	process::{Command, Stdio},
	thread,
	time::{Duration, Instant},
};

use objc2::{
	rc::{Retained, autoreleasepool},
	runtime::AnyClass,
};
use objc2_foundation::{NSBundle, NSString};
use objc2_service_management::{SMAppService, SMAppServiceStatus};

use crate::{Agent, AgentError, Daemon};

/// How long [`kickstart`] waits for launchd to get a job it spawns past
/// `xpcproxy`, which checks the program against the job's launch
/// constraint before running it.
const SPAWN: Duration = Duration::from_secs(1);

/// How long [`renew`] waits for the spawn launchd holds back while it
/// throttles a job that just failed (10 s).
const THROTTLED: Duration = Duration::from_secs(30);

/// The launchd label `label` gives for the main bundle's id, and its plist's
/// file name, when the bundle carries that plist in `Contents/Library/<dir>`.
///
/// # Errors
/// [`AgentError::Unavailable`] before macOS 13 (no `SMAppService`), when
/// the process runs from no bundle, or from one that does not carry it.
fn carried(dir: &str, label: impl FnOnce(&str) -> String) -> Result<(String, String), AgentError> {
	if !service_management() {
		return Err(AgentError::Unavailable);
	}
	let Some(bundle) = super::main_bundle() else {
		return Err(AgentError::Unavailable);
	};
	let Some(id) = bundle.bundleIdentifier() else {
		return Err(AgentError::Unavailable);
	};
	let label = label(&id.to_string());
	let plist = format!("{label}.plist");
	// `SMAppService` reads only the main bundle's jobs; one that lacks the
	// file (a development build's directory, an older bundle) has none.
	let carried = PathBuf::from(bundle.bundlePath().to_string())
		.join("Contents/Library")
		.join(dir)
		.join(&plist);
	if !carried.is_file() {
		return Err(AgentError::Unavailable);
	}
	Ok((label, plist))
}

/// `agent`'s launchd label and its `SMAppService` in the main bundle.
///
/// # Errors
/// As [`carried`].
fn service(agent: &Agent) -> Result<(String, Retained<SMAppService>), AgentError> {
	let (label, plist) = carried("LaunchAgents", |id| agent.label(id))?;
	// SAFETY: a class method taking the plist's file name in the main bundle.
	let service = unsafe { SMAppService::agentServiceWithPlistName(&NSString::from_str(&plist)) };
	Ok((label, service))
}

/// `daemon`'s launchd label and its `SMAppService` in the main bundle.
///
/// # Errors
/// As [`carried`].
fn daemon_service(daemon: &Daemon) -> Result<(String, Retained<SMAppService>), AgentError> {
	let (label, plist) = carried("LaunchDaemons", |id| daemon.label(id))?;
	// SAFETY: a class method taking the plist's file name in the main bundle.
	let service = unsafe { SMAppService::daemonServiceWithPlistName(&NSString::from_str(&plist)) };
	Ok((label, service))
}

/// See [`crate::register_daemon`].
pub fn register_daemon(daemon: &Daemon) -> Result<(), AgentError> {
	autoreleasepool(|_| {
		let (label, service) = daemon_service(daemon)?;
		enable_service("launch daemon", &label, &service)
	})
}

/// See [`crate::daemon_registered`].
pub fn daemon_registered(daemon: &Daemon) -> Result<bool, AgentError> {
	autoreleasepool(|_| allowed(&daemon_service(daemon)?.1))
}

/// See [`crate::open_login_items`]: nothing before macOS 13, which
/// registers no agents of the app's.
pub fn open_login_items() {
	autoreleasepool(|_| {
		if service_management() {
			// SAFETY: a class method that only opens System Settings.
			unsafe { SMAppService::openSystemSettingsLoginItems() };
		}
	});
}

/// Whether the system has `SMAppService` (macOS 13 and later); calling it
/// on an older one panics, as the class is missing.
fn service_management() -> bool {
	AnyClass::get(c"SMAppService").is_some()
}

/// See [`crate::agent_process`].
pub fn process(agent: &Agent) -> Result<Option<u32>, AgentError> {
	let (label, service) = service(agent)?;
	// SAFETY: a property read on a live service.
	match unsafe { service.status() } {
		SMAppServiceStatus::Enabled => Ok(running_pid(&label)),
		SMAppServiceStatus::RequiresApproval => Err(AgentError::Disabled),
		// Not registered yet: [`start`] registers it.
		_ => Ok(None),
	}
}

/// See [`crate::start_agent`].
pub fn start(agent: &Agent) -> Result<(), AgentError> {
	if let Some(label) = app_job(agent) {
		return kickstart(&label, SPAWN);
	}
	let label = enable(agent)?;
	reload_moved(agent, &label)?;
	kickstart(&label, SPAWN).inspect_err(|error| {
		tracing::warn!(label, error = %error, "launch agent did not start; renewing it");
		renew(*agent);
	})
}

/// The label of `agent`'s job when this process runs in the app's helper
/// ([`crate::helper_bundle`]) and launchd has the job the app registered.
/// `SMAppService` reads only the main bundle's agents, here the helper's,
/// so the helper can start the app's job only by its label.
fn app_job(agent: &Agent) -> Option<String> {
	let helper = crate::helper_bundle(crate::app_identity())?;
	let bundle = PathBuf::from(super::main_bundle()?.bundlePath().to_string());
	if !bundle.ends_with(&helper) {
		return None;
	}
	let app = bundle
		.ancestors()
		.nth(Path::new(&helper).components().count())?;
	let id = NSBundle::bundleWithPath(&NSString::from_str(&app.to_string_lossy()))?
		.bundleIdentifier()?
		.to_string();
	let label = agent.label(&id);
	describe(&label).is_some().then_some(label)
}

/// Registers agent `agent` again on a thread of its own once its job
/// failed to spawn, so that the next [`start`] runs it.
///
/// The system keeps the launch constraint it recorded for a job's program
/// (its signing identifier) through app updates and new registrations. A
/// program signed otherwise since (the agent's program moved between the
/// app and its helper) fails it: launchd then asks for a new one, the next
/// spawn has the system
/// replace the job's record, and only a job registered after that reads
/// the new record. Left alone, the job fails every spawn. launchd holds
/// that spawn back while it throttles the job that just failed (10 s), so
/// it waits here while the app starts the agent's program itself. A job
/// launchd lost, or whose record was replaced already, fails that spawn at
/// once and needs only the registration.
fn renew(agent: Agent) {
	let renewal = stencil_thread::Builder::new("launch-agent-renew", stencil_thread::Qos::Utility)
		.spawn(move || {
			let Ok((label, _)) = service(&agent) else {
				return;
			};
			// The spawn that has the system replace the job's record; it
			// fails too, else the job is sound after all.
			if kickstart(&label, THROTTLED).is_ok() {
				return;
			}
			match unregister(&agent).and_then(|()| enable(&agent)) {
				Ok(_) => tracing::info!(label, "launch agent registered again"),
				Err(error) => {
					tracing::warn!(label, error = %error, "cannot register launch agent again");
				},
			}
		});
	if let Err(error) = renewal {
		tracing::warn!(error = %error, "cannot start renewing a launch agent");
	}
}

/// Has launchd load agent `agent` (job `label`) again when its job runs no
/// process and runs a program outside the app's `Contents/MacOS`, where
/// every agent's program is ([`crate::agent_plist`]): launchd keeps a job
/// as it was loaded, from a bundle whose agent ran from the app's helper,
/// until the job is unloaded (at logout, or as it is unregistered). The job
/// registered again keeps the old program's launch constraint, which
/// [`renew`] then replaces.
fn reload_moved(agent: &Agent, label: &str) -> Result<(), AgentError> {
	let Some(description) = describe(label) else {
		return Ok(());
	};
	let moved =
		job_program(&description).is_some_and(|program| !program.starts_with("Contents/MacOS/"));
	if !moved || job_field(&description, "pid").is_some() {
		return Ok(());
	}
	tracing::info!(label, "launch agent ran another program; registering it again");
	unregister(agent)?;
	enable(agent).map(drop)
}

/// See [`crate::register_login_agent`]. launchd starts a `RunAtLoad` job
/// itself on registration and at each login.
pub fn register(agent: &Agent) -> Result<(), AgentError> {
	autoreleasepool(|_| enable(agent).map(drop))
}

/// See [`crate::unregister_login_agent`].
pub fn unregister(agent: &Agent) -> Result<(), AgentError> {
	autoreleasepool(|_| {
		let (label, service) = service(agent)?;
		// SAFETY: a property read on a live service.
		let status = unsafe { service.status() };
		if !matches!(status, SMAppServiceStatus::Enabled | SMAppServiceStatus::RequiresApproval) {
			return Ok(());
		}
		// SAFETY: unregistering a live service; failures come back as `NSError`.
		match unsafe { service.unregisterAndReturnError() } {
			Ok(()) => {
				tracing::info!(label, "launch agent unregistered");
				Ok(())
			},
			Err(error) => Err(AgentError::Failed(format!(
				"cannot unregister launch agent {label}: {}",
				error.localizedDescription()
			))),
		}
	})
}

/// See [`crate::login_agent_registered`].
pub fn registered(agent: &Agent) -> Result<bool, AgentError> {
	autoreleasepool(|_| allowed(&service(agent)?.1))
}

/// Whether `service` runs: registered and allowed.
fn allowed(service: &SMAppService) -> Result<bool, AgentError> {
	// SAFETY: a property read on a live service.
	match unsafe { service.status() } {
		SMAppServiceStatus::Enabled => Ok(true),
		SMAppServiceStatus::RequiresApproval => Err(AgentError::Disabled),
		_ => Ok(false),
	}
}

/// Registers `agent` unless it is, and returns its label once enabled.
fn enable(agent: &Agent) -> Result<String, AgentError> {
	let (label, service) = service(agent)?;
	enable_service("launch agent", &label, &service)?;
	Ok(label)
}

/// Registers `service`, the `what` (launch agent or daemon) of job
/// `label`, unless it is, and returns once it is enabled.
fn enable_service(what: &str, label: &str, service: &SMAppService) -> Result<(), AgentError> {
	// A job never registered reads as not found too (macOS 27), not only
	// as not registered; the bundle carries it, so either way it registers.
	// SAFETY: a property read on a live service.
	let status = unsafe { service.status() };
	let registered =
		if matches!(status, SMAppServiceStatus::NotRegistered | SMAppServiceStatus::NotFound) {
			// SAFETY: registering a live service; failures come back as `NSError`.
			let registered = unsafe { service.registerAndReturnError() };
			if registered.is_ok() {
				tracing::info!(label, "{what} registered");
			}
			registered
		} else {
			Ok(())
		};
	// SAFETY: as above.
	match (unsafe { service.status() }, registered) {
		(SMAppServiceStatus::Enabled, _) => Ok(()),
		(SMAppServiceStatus::RequiresApproval, _) => Err(AgentError::Disabled),
		(_, Err(error)) => Err(AgentError::Failed(format!(
			"cannot register {what} {label}: {}",
			error.localizedDescription()
		))),
		(other, Ok(())) => {
			Err(AgentError::Failed(format!("{what} {label} is not enabled (status {})", other.0)))
		},
	}
}

/// The process launchd runs for job `label` of this user's login session;
/// `None` when it runs none, or `launchctl` does not say.
fn running_pid(label: &str) -> Option<u32> {
	job_field(&describe(label)?, "pid")?.parse().ok()
}

/// `launchctl print`'s description of job `label` of this user's login
/// session; `None` when launchd has no such job, or `launchctl` does not
/// run.
fn describe(label: &str) -> Option<String> {
	let uid = stencil_os::user::uid();
	let output = Command::new("/bin/launchctl")
		.arg("print")
		.arg(format!("gui/{uid}/{label}"))
		.stdin(Stdio::null())
		.stderr(Stdio::null())
		.output()
		.inspect_err(|error| tracing::debug!(label, error = %error, "cannot run launchctl"))
		.ok()?;
	if !output.status.success() {
		return None;
	}
	Some(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// The value of field `key` of a `launchctl print` job description: its
/// `\tkey = value` line. Nested blocks' fields (a coalition's `state`)
/// indent further and never match.
fn job_field<'a>(description: &'a str, key: &str) -> Option<&'a str> {
	description
		.lines()
		.find_map(|line| {
			line
				.strip_prefix('\t')?
				.strip_prefix(key)?
				.strip_prefix(" = ")
		})
		.map(str::trim)
}

/// The program of a `launchctl print` job description: its path in the
/// app's bundle (`program identifier = PATH (mode: N)`, the `BundleProgram`
/// launchd resolves at each spawn).
fn job_program(description: &str) -> Option<&str> {
	let program = job_field(description, "program identifier")?;
	Some(
		program
			.rsplit_once(" (mode: ")
			.map_or(program, |(path, _)| path),
	)
}

/// What a `launchctl print` job description says of the spawn
/// `launchctl kickstart` began.
#[derive(Debug, PartialEq, Eq)]
enum Spawn<'a> {
	/// Still spawning: `xpcproxy` checks the program before running it.
	Pending,
	/// launchd ran the program (which may have exited since).
	Ran,
	/// The spawn failed, for the reason launchd gives
	/// (`OS_REASON_CODESIGNING`: a launch constraint violation), else with
	/// the exit code it gives (`78: EX_CONFIG`: a program it cannot find).
	Failed(&'a str),
}

/// [`Spawn`] of job description `description`. A job still spawning shows
/// the last spawn's `job state`, so only one past it tells this one's.
fn spawn(description: &str) -> Spawn<'_> {
	match job_field(description, "state") {
		Some("xpcproxy" | "spawn scheduled") => Spawn::Pending,
		_ if job_field(description, "job state") == Some("spawn failed") => Spawn::Failed(
			job_field(description, "last exit reason")
				.or_else(|| job_field(description, "last exit code"))
				.unwrap_or("no reason given"),
		),
		_ => Spawn::Ran,
	}
}

/// Has launchd start job `label` of this user's login session, unless it
/// runs already, and waits until launchd ran its program or failed to.
/// `launchctl kickstart` succeeds as the spawn begins, before launchd
/// checks the program; one still spawning after [`SPAWN`] counts as
/// started. It returns only once launchd begins the spawn, which it holds
/// back while it throttles the job (one that failed, or ran, moments ago):
/// it gets `within` for that.
///
/// # Errors
/// [`AgentError::Failed`] when `launchctl` cannot run, launchd has no such
/// job, holds the spawn back past `within`, or the spawn failed (launchd's
/// log says why: a launch constraint the program fails, a program it
/// cannot find).
fn kickstart(label: &str, within: Duration) -> Result<(), AgentError> {
	let uid = stencil_os::user::uid();
	let mut child = Command::new("/bin/launchctl")
		.arg("kickstart")
		.arg(format!("gui/{uid}/{label}"))
		.stdin(Stdio::null())
		.stdout(Stdio::null())
		.stderr(Stdio::piped())
		.spawn()
		.map_err(|error| AgentError::Failed(format!("cannot run launchctl: {error}")))?;
	let held = Instant::now() + within;
	let status = loop {
		match child.try_wait() {
			Ok(Some(status)) => break status,
			Ok(None) if Instant::now() < held => thread::sleep(Duration::from_millis(5)),
			Ok(None) => {
				// Killed, the client stops waiting; launchd keeps the spawn.
				let _ = child.kill();
				let _ = child.wait();
				return Err(AgentError::Failed(format!(
					"launchd held back starting {label} for {} s",
					within.as_secs()
				)));
			},
			Err(error) => {
				return Err(AgentError::Failed(format!("cannot wait for launchctl: {error}")));
			},
		}
	};
	if !status.success() {
		let mut stderr = String::new();
		if let Some(mut pipe) = child.stderr.take() {
			let _ = std::io::Read::read_to_string(&mut pipe, &mut stderr);
		}
		return Err(AgentError::Failed(format!("launchctl kickstart {label}: {}", stderr.trim())));
	}
	let deadline = Instant::now() + SPAWN;
	loop {
		let description = describe(label)
			.ok_or_else(|| AgentError::Failed(format!("launchd has no job {label}")))?;
		match spawn(&description) {
			Spawn::Pending if Instant::now() < deadline => thread::sleep(Duration::from_millis(5)),
			Spawn::Pending | Spawn::Ran => break,
			Spawn::Failed(why) => {
				return Err(AgentError::Failed(format!("launchd could not start {label}: {why}")));
			},
		}
	}
	tracing::debug!(label, "launch agent started");
	Ok(())
}

#[cfg(test)]
mod tests {
	use super::{Spawn, job_field, job_program, spawn};

	/// `launchctl print` of a job, `fields` at the top level after a
	/// coalition block whose own `state` must not count.
	fn job(fields: &str) -> String {
		format!(
			"gui/501/com.example.app.daemon = {{\n\tactive count = 0\n\tpath = (submitted by \
			 smd.110)\n\ttype = Submitted\n\tresource coalition = {{\n\t\tID = 1290\n\t\tstate = \
			 active\n\t}}\n\n\tprogram identifier = Contents/Helpers/Example \
			 Daemon.app/Contents/MacOS/example (mode: 2)\n{fields}\tproperties = partial import | \
			 resolve program | has LWCR\n}}\n"
		)
	}

	#[test]
	fn a_spawn_counts_by_the_jobs_own_state_not_a_coalitions() {
		let running = job("\tstate = running\n\tpid = 8951\n\tjob state = running\n");
		assert_eq!(spawn(&running), Spawn::Ran);
		assert_eq!(job_field(&running, "pid"), Some("8951"));
		assert_eq!(
			job_program(&running),
			Some("Contents/Helpers/Example Daemon.app/Contents/MacOS/example")
		);
		let exited = job("\tstate = not running\n\tlast exit code = 0\n\tjob state = exited\n");
		assert_eq!(spawn(&exited), Spawn::Ran);
		assert_eq!(job_field(&exited, "pid"), None);
	}

	#[test]
	fn a_failed_spawn_is_told_only_once_past_xpcproxy() {
		// A launch constraint violation: `job state` keeps the last spawn's.
		let checking = job(
			"\tstate = xpcproxy\n\tpid = 8017\n\tlast exit code = 78: EX_CONFIG\n\tjob state = spawn \
			 failed\n",
		);
		assert_eq!(spawn(&checking), Spawn::Pending);
		let lost = job(
			"\tstate = not running\n\tlast exit code = 78: EX_CONFIG\n\tjob state = spawn failed\n",
		);
		assert_eq!(spawn(&lost), Spawn::Failed("78: EX_CONFIG"));
		let refused = job(
			"\tstate = not running\n\tlast exit reason = OS_REASON_CODESIGNING\n\tjob state = spawn \
			 failed\n",
		);
		assert_eq!(spawn(&refused), Spawn::Failed("OS_REASON_CODESIGNING"));
	}
}
