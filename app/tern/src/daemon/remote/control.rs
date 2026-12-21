//! The Windows user service's control pipe (`\\.\pipe\tern-<user>-remote`).
//!
//! Windows has no service manager for a user's `tern remote serve --user`
//! (launchd and systemd keep it on macOS and Linux), so the service holds
//! this pipe while it runs: its first instance makes one service per user
//! ([`claim`]), a client finds the service and its process through it
//! ([`find`]) and asks it to stop ([`stop`]), which closes every connection
//! saying `restarting`, as `SIGTERM` does on Unix, so clients reconnect at
//! once. The pipe is the daemon's transport ([`transport`]): only the
//! user's own processes may open it (an elevated service's, only elevated
//! ones), and a client says nothing before it checked that the pipe's
//! server runs as the same user.

use std::{
	io::{self, Write as _},
	path::PathBuf,
	time::Duration,
};

use tokio::io::AsyncReadExt as _;

use crate::daemon::transport::{self, AsyncListener, Claim};

/// What a client writes to have the service stop.
const STOP: &[u8] = b"stop\n";
/// How long the service waits for a connected client to say something.
const LISTEN: Duration = Duration::from_secs(1);
/// How long the service waits before accepting again after accepting
/// failed.
const RETRY: Duration = Duration::from_secs(1);

/// The pipe of this user's service: the daemon's ([`crate::daemon::
/// socket_path_in`], never `-admin`: an elevated service and an unelevated
/// one would take the same UDP port) with `-remote` added.
fn path() -> Option<PathBuf> {
	let socket = crate::daemon::socket_path_in(stencil_os::user::Env::current())?;
	let mut name = socket.into_os_string();
	name.push("-remote");
	Some(PathBuf::from(name))
}

/// The service's hold on its pipe; dropping it gives the pipe up.
pub(super) struct Held {
	/// The pipe's claim.
	_claim:   Claim,
	/// Its connections.
	listener: AsyncListener,
}

/// Claims this user's pipe for the service; `None` when another service
/// holds it.
///
/// # Errors
/// The user has no name, or the pipe cannot be made.
pub(super) fn claim() -> io::Result<Option<Held>> {
	let path = path().ok_or_else(|| {
		io::Error::other(
			stencil_i18n::tr!("daemon.remote_control.no_user_name_service_s_pipe",).into_owned(),
		)
	})?;
	let Some((claim, listener)) = transport::bind(&path)? else {
		return Ok(None);
	};
	Ok(Some(Held { _claim: claim, listener: listener.into_async()? }))
}

impl Held {
	/// Serves the pipe until a client asks the service to stop; a client
	/// that connects and says nothing (one looking whether it runs) is let
	/// go.
	pub(super) async fn stop_asked(&mut self) {
		loop {
			let mut stream = match self.listener.accept().await {
				Ok(Some(stream)) => stream,
				Ok(None) => return std::future::pending().await,
				Err(error) => {
					tracing::warn!(%error, "the remote service's pipe failed to accept");
					tokio::time::sleep(RETRY).await;
					continue;
				},
			};
			let mut said = [0; STOP.len()];
			let read = tokio::time::timeout(LISTEN, stream.read_exact(&mut said)).await;
			if matches!(read, Ok(Ok(_))) && said == STOP {
				tracing::info!("the remote service was asked to stop");
				return;
			}
		}
	}
}

/// This user's service, as its pipe answers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Found {
	/// None runs.
	Nothing,
	/// Process `pid` serves.
	Serving(u32),
	/// One runs out of this process's reach: elevated (Run as
	/// administrator, or started over `ssh` by an administrator) while
	/// this process is not.
	Elevated,
}

/// This user's service. Blocks for a moment while the pipe is busy.
pub(super) fn find() -> Found {
	let Some(path) = path() else {
		return Found::Nothing;
	};
	match transport::connect(&path) {
		Ok(stream) => transport::peer_pid(&stream).map_or(Found::Nothing, Found::Serving),
		Err(error) if error.kind() == io::ErrorKind::PermissionDenied => Found::Elevated,
		Err(_) => Found::Nothing,
	}
}

/// Asks this user's service to stop and waits up to `wait` for its process
/// to exit; `false` when none ran. Blocks.
///
/// # Errors
/// The service runs out of reach ([`Found::Elevated`]), could not be
/// asked, or did not stop in time.
pub(super) fn stop(wait: Duration) -> Result<bool, String> {
	let Some(path) = path() else {
		return Ok(false);
	};
	let mut stream = match transport::connect(&path) {
		Ok(stream) => stream,
		Err(error) if error.kind() == io::ErrorKind::PermissionDenied => {
			return Err(String::from(
				"Tern's remote service runs as administrator: stop it from an administrator's terminal",
			));
		},
		Err(_) => return Ok(false),
	};
	let pid = transport::peer_pid(&stream).map_err(|e| {
		stencil_i18n::tr!("daemon.remote_control.s_service", e = stencil_i18n::Arg::display(&e),)
	})?;
	stream.write_all(STOP).map_err(|e| {
		stencil_i18n::tr!(
			"daemon.remote_control.ask_s_service_stop",
			e = stencil_i18n::Arg::display(&e),
		)
	})?;
	drop(stream);
	if stencil_os::process::exited_within(pid, wait) {
		Ok(true)
	} else {
		Err(stencil_i18n::tr!(
			"daemon.remote_control.s_service_pid_didn_stop",
			pid = stencil_i18n::Arg::display(&pid),
		))
	}
}
