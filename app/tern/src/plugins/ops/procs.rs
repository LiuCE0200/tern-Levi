//! A host's process inventory and signals: Carly's `processes` tool and
//! `inspect object=processes`, read from `app.procs`'s feed for the host.

use std::time::Duration;

use serde_json::{Value, json};
use stencil_os::process::Signal;
use tern_carly::Answer;
use web_time::Instant;

use crate::{
	session::hosts::{self, HostId},
	view::{Tern, procs, read::Caps},
};

/// What an inventory request gives now.
pub enum Inventory {
	/// Its answer.
	Now(Answer),
	/// It waits for a sample with per-process rates ([`procs::Rated`]).
	Wait(ProcessWait),
}

/// A direct tool waiting for a sample with per-process rates.
pub struct ProcessWait {
	host:     HostId,
	caps:     Caps,
	rated:    procs::Rated,
	deadline: Instant,
	next:     Instant,
}

impl ProcessWait {
	/// Answers when the inventory arrives or the ten-second deadline expires.
	pub fn step(&mut self, app: &mut Tern, now: Instant) -> Option<Answer> {
		if self.rated.ready(app, self.host, now) {
			Some(Answer::ok(procs::inspect(app, self.host, &self.caps).to_string()))
		} else if now >= self.deadline {
			Some(Answer::err("The process sampler did not produce a sample within 10 seconds."))
		} else {
			self.next = (now + Duration::from_millis(50)).min(self.deadline);
			None
		}
	}

	/// Whether this inventory needs another poll now.
	pub fn due(&self, now: Instant) -> bool {
		now >= self.next
	}

	/// The next sample poll.
	#[expect(
		clippy::misnamed_getters,
		reason = "the caller's wake-up deadline is the next poll, not the inventory's expiry"
	)]
	pub const fn deadline(&self) -> Instant {
		self.next
	}
}

/// The direct `processes` and `inspect processes` inventory of host `host`
/// (`LOCAL`: this machine's sampler).
pub fn inspect(app: &mut Tern, host: HostId, args: &Value) -> Inventory {
	if let Err(why) = procs::request(app, host) {
		return Inventory::Now(Answer::err(why));
	}
	let caps = Caps::clamp(args);
	let now = Instant::now();
	let mut rated = procs::Rated::default();
	if rated.ready(app, host, now) {
		return Inventory::Now(Answer::ok(procs::inspect(app, host, &caps).to_string()));
	}
	Inventory::Wait(ProcessWait {
		host,
		caps,
		rated,
		deadline: now + Duration::from_secs(10),
		next: now + Duration::from_millis(50),
	})
}

/// Stable machine-readable functional errors shared with the direct tool.
pub fn process_error(kind: &str, message: String, pid: Option<u32>, signal: Option<&str>) -> Value {
	json!({ "kind": kind, "message": message, "pid": pid, "signal": signal })
}

/// Signals a positive PID on host `host`; errors retain the direct tool's
/// error envelope. A remote host signals through its daemon, which reports
/// how it went as a toast.
pub fn signal(app: &mut Tern, host: HostId, args: &Value) -> Result<Value, Value> {
	let Some(pid) = args
		.get("pid")
		.and_then(Value::as_u64)
		.and_then(|pid| u32::try_from(pid).ok())
		.filter(|pid| *pid > 0)
	else {
		return Err(process_error(
			"invalid_input",
			stencil_i18n::tr!("cli.plugins_ops_procs.signal_requires_a_positive_u32_process_id")
				.into_owned(),
			None,
			None,
		));
	};
	let name = args
		.get("signal")
		.and_then(Value::as_str)
		.unwrap_or_default();
	let signal = match name {
		"terminate" => Signal::Terminate,
		"kill" => Signal::Kill,
		"interrupt" => Signal::Interrupt,
		"hangup" => Signal::Hangup,
		"stop" => Signal::Stop,
		"continue" => Signal::Continue,
		_ => {
			return Err(process_error(
				"invalid_input",
				stencil_i18n::tr!(
					"cli.plugins_ops_procs.unknown_process_signal",
					name = stencil_i18n::Arg::display(&name),
				),
				Some(pid),
				Some(name),
			));
		},
	};
	if !hosts::on_this_machine(host) {
		if let Err(why) = procs::request(app, host) {
			return Err(process_error("unsupported", why, Some(pid), Some(name)));
		}
		// The process the host's latest sample shows under that id, by its
		// birth too: an id reused since names another and is left alone. One
		// the sample doesn't show can't be confirmed there.
		let Some(target) = app
			.procs
			.latest_snapshot(host)
			.and_then(|s| s.procs.iter().find(|p| p.pid == pid).map(procs::Target::of))
		else {
			return Err(process_error(
				"not_found",
				stencil_i18n::tr!(
					"cli.plugins_ops_procs.the_host_s_latest_sample_doesn_t_show_process",
					pid = stencil_i18n::Arg::display(&pid),
				),
				Some(pid),
				Some(name),
			));
		};
		procs::signal(app, host, vec![target], signal);
		return Ok(json!({ "pid": pid, "signal": name, "signaled": true }));
	}
	// A process this machine's latest sample shows is bound to the birth it
	// shows (an id reused since is left alone; one whose birth wasn't read
	// is refused); an id no sample holds is the caller's own to name, by id.
	#[cfg(desktop)]
	let result = match app.procs.latest_snapshot(host).and_then(|s| {
		s.procs
			.iter()
			.find(|p| p.pid == pid)
			.map(stencil_procs::Identity::of)
	}) {
		Some(who) => stencil_procs::signal_exact(who, signal),
		None => stencil_procs::signal(pid, signal),
	};
	#[cfg(not(desktop))]
	let result: std::io::Result<()> = {
		let _ = signal;
		Err(std::io::Error::new(
			std::io::ErrorKind::Unsupported,
			stencil_i18n::tr!(
				"cli.plugins_ops_procs.process_signaling_is_unavailable_on_this_platform"
			)
			.into_owned(),
		))
	};
	match result {
		Ok(()) => {
			crate::view::procs::Procs::request_snapshot(app);
			Ok(json!({ "pid": pid, "signal": name, "signaled": true }))
		},
		Err(error) => {
			let kind = match error.kind() {
				std::io::ErrorKind::NotFound => "not_found",
				std::io::ErrorKind::PermissionDenied => "permission_denied",
				std::io::ErrorKind::Unsupported => "unsupported",
				std::io::ErrorKind::InvalidInput => "invalid_input",
				_ => "os_error",
			};
			Err(process_error(kind, error.to_string(), Some(pid), Some(name)))
		},
	}
}

/// The direct `processes signal` handler on host `host`, sharing Lua's
/// signaling implementation.
pub fn process_signal(app: &mut Tern, host: HostId, args: &Value) -> Answer {
	match signal(app, host, args) {
		Ok(value) => Answer::ok(value.to_string()),
		Err(value) => Answer::err(value.to_string()),
	}
}
