//! Rescuing this machine's socket from a daemon stuck in its upgrade.
//!
//! A daemon upgrading in place (`server::handoff`) writes its handoff file
//! and `exec`s the new build, whose image reads and removes the file before
//! anything else. That `exec` has hung in the kernel (macOS): the process
//! kept the socket and its lock, took every window's connection and
//! answered none, and no signal ended it until its programs had ended. A
//! handoff file still there [`STUCK`] after it was written, and written
//! after the socket was bound, tells such a daemon from a busy one, which
//! answers later.
//!
//! The first client to see one ([`rescue`]) takes the file away, which only
//! one can. It removes the socket's lock file, so that a new daemon can
//! claim the socket while the stuck process keeps its lock on the old file,
//! hangs up the stuck daemon's programs as their terminals closing would
//! (nothing reaches them any more), and spawns a daemon, which restores
//! what the stuck one saved before its `exec`. The other clients go on
//! waiting, and reach that one.

use std::{
	io,
	path::Path,
	time::{Duration, SystemTime},
};

use stencil_os::process::{Signal, signal};

use super::{
	client::{outlive_pane, spawn_daemon},
	process, state, transport,
};

/// How long a handoff file waits for the image it was written for before
/// that image counts as stuck: one that runs takes it within a second.
const STUCK: Duration = Duration::from_secs(20);

/// Rescues `socket` from a daemon stuck in its upgrade, which left a hello
/// unanswered ([module docs](self)), and spawns this executable's daemon in
/// its place: whether it did. `false` when the daemon there is only busy,
/// or another client is rescuing it.
pub(super) fn rescue(socket: &Path) -> bool {
	let Some(handoff) = state::handoff(socket) else {
		return false;
	};
	let written = |path: &Path| {
		std::fs::symlink_metadata(path)
			.and_then(|meta| meta.modified())
			.ok()
	};
	let (Some(handed), Some(bound)) = (written(&handoff), written(socket)) else {
		return false;
	};
	if !stuck(handed, bound, SystemTime::now()) {
		return false;
	}
	let Ok(exe) = std::env::current_exe() else {
		return false;
	};
	// Asked before anything changes: the process every connection reaches.
	let daemon = transport::connect(socket).and_then(|stream| transport::peer_pid(&stream));
	// Taking the file is the claim: one client does.
	if std::fs::remove_file(&handoff).is_err() {
		return false;
	}
	tracing::error!(
		path = %socket.display(),
		pid = ?daemon.as_ref().ok(),
		"session daemon stuck in its upgrade; starting another"
	);
	match std::fs::remove_file(transport::lock_path(socket)) {
		Ok(()) => {},
		Err(error) if error.kind() == io::ErrorKind::NotFound => {},
		Err(error) => {
			tracing::error!(%error, "cannot free the stuck session daemon's socket");
			return false;
		},
	}
	match daemon {
		Ok(pid) => hang_up(pid, socket),
		Err(error) => tracing::warn!(%error, "cannot tell the stuck session daemon's process"),
	}
	spawn_daemon(&exe, socket).is_ok()
}

/// Whether the handoff written at `handed` to the daemon whose socket was
/// bound at `bound` is stuck at `now`: no image took it within [`STUCK`].
/// One older than the socket is an image's that died, outlived by the
/// daemon bound since (which removes it as it starts; builds before that
/// left it).
fn stuck(handed: SystemTime, bound: SystemTime, now: SystemTime) -> bool {
	handed > bound && now.duration_since(handed).is_ok_and(|age| age >= STUCK)
}

/// Hangs up every program the stuck daemon `pid` on `socket` runs, as their
/// terminals closing would: SIGCONT for the stopped, then SIGHUP, each
/// child before its parent so that a shell passing the hang-up on to its
/// jobs finds them signaled already. This process, when one of them (a
/// window started in a pane), stays.
fn hang_up(pid: u32, socket: &Path) {
	let own = std::process::id();
	if pid <= 1 || pid == own {
		return;
	}
	outlive_pane(socket);
	let programs = process::descendants(pid);
	tracing::info!(pid, count = programs.len(), "hanging up the stuck session daemon's programs");
	for sent in [Signal::Continue, Signal::Hangup] {
		for &program in programs.iter().rev().filter(|&&p| p != own) {
			let _ = signal(program, sent);
		}
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	/// Only a handoff no image took within [`STUCK`], written while the
	/// socket's daemon ran, makes that daemon stuck: one still being taken,
	/// or left by an image that died before the daemon now serving was
	/// bound, does not.
	#[test]
	fn only_a_handoff_left_untaken_past_its_wait_is_stuck() {
		let bound = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
		let handed = bound + Duration::from_secs(3600);
		assert!(stuck(handed, bound, handed + STUCK), "untaken past its wait");
		let taking = handed + STUCK - Duration::from_millis(1);
		assert!(!stuck(handed, bound, taking), "being taken");
		let rebound = handed + Duration::from_secs(1);
		assert!(
			!stuck(handed, rebound, handed + STUCK * 10),
			"a dead image's, older than the socket"
		);
		assert!(!stuck(handed, bound, bound), "the clock went back");
	}
}
