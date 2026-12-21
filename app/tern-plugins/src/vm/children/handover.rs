//! Passing running children to the image a session daemon `exec`s
//! ([`Children::hand_over`]) and watching them on there
//! ([`Children::adopt`]).
//!
//! `exec` keeps the process, so the children stay its own: the old image
//! stops watching each (its runtime would reap it, and the `exec` ends that
//! runtime) and passes on its pid, its output pipes and what is left of its
//! `timeout_ms`. No signal tells the new image's runtime about a child it
//! did not start, so an adopted child's exit is looked for every
//! [`POLL`]. A daemon handing them to a new process instead passes the
//! same: there they are no children, and each ends (with -1, its status
//! told to its parent alone) once the system no longer has it.

use std::{io, os::fd::OwnedFd, time::Duration};

use stencil_os::fd::OnExec;
use stencil_thread::Qos;
use tokio::{net::unix::pipe, sync::oneshot, time::Instant};

use super::{Capture, Children, Exit, ProcessExit, read};
use crate::api::Finished;

/// How long [`Children::hand_over`] waits for one child's watcher to let
/// go of it.
const HAND_WAIT: Duration = Duration::from_secs(2);
/// How often an adopted child's exit is looked for.
const POLL: Duration = Duration::from_millis(100);
/// How often a killed adopted child is looked for until it is reaped.
const KILL_POLL: Duration = Duration::from_millis(10);

/// A running child as a handover passes it on.
#[derive(Debug)]
pub struct Running {
	/// Its process id: still this process's child, not reaped.
	pub pid:         u32,
	/// The read end of its standard output's pipe, while open.
	pub stdout:      Option<OwnedFd>,
	/// The read end of its standard error's pipe, while open.
	pub stderr:      Option<OwnedFd>,
	/// How long until its `timeout_ms` kills it.
	pub timeout:     Option<Duration>,
	/// The last 64 KiB it wrote to standard output so far.
	pub stdout_tail: Vec<u8>,
	/// The last 64 KiB it wrote to standard error so far.
	pub stderr_tail: Vec<u8>,
}

/// Tells a child's watcher to let go of it and answer on the sender.
pub(super) type Stop = oneshot::Sender<flume::Sender<Running>>;
/// What a child's watcher hears when a handover takes its child.
pub type Stopped = oneshot::Receiver<flume::Sender<Running>>;

impl Children {
	/// Registers running child `pid`; a handover stops its watcher through
	/// the receiver.
	pub(crate) fn watch(&self, pid: u32) -> Stopped {
		let (stop, stopped) = oneshot::channel();
		self.0.lock().live.insert(pid, stop);
		stopped
	}

	/// Stops watching every running child, for the image a daemon `exec`s
	/// to adopt, and takes the ends no VM took (those of children that
	/// ended meanwhile included). Call it once the plugin's VMs are gone.
	#[must_use]
	pub fn hand_over(&self) -> (Vec<Running>, Vec<ProcessExit>) {
		let stops: Vec<Stop> = self.0.lock().live.drain().map(|(_, stop)| stop).collect();
		let mut running = Vec::with_capacity(stops.len());
		for stop in stops {
			let (reply, answer) = flume::bounded(1);
			if stop.send(reply).is_err() {
				continue;
			}
			match answer.recv_timeout(HAND_WAIT) {
				Ok(child) => running.push(child),
				// It ended first: its end is among the exits.
				Err(flume::RecvTimeoutError::Disconnected) => {},
				Err(flume::RecvTimeoutError::Timeout) => {
					tracing::warn!("a plugin child's watcher did not let go of it; not handed over");
				},
			}
		}
		let exits = self.0.lock().exits.drain(..).collect();
		(running, exits)
	}

	/// Watches `child`, which an earlier image handed over: reads its
	/// output on, reaps it and kills it at its timeout. Its end goes to the
	/// plugin's newest VM.
	pub fn adopt(&self, child: Running) {
		let stopped = self.watch(child.pid);
		stencil_os::io(Qos::User).spawn(self.clone().watch_adopted(child, stopped));
	}

	/// Keeps `exit`, the end of a child an earlier image handed over, for
	/// the plugin's newest VM.
	pub fn orphan(&self, exit: ProcessExit) {
		let wake = self.0.lock().keep(exit);
		wake.wake();
	}

	/// [`Children::adopt`]'s watcher, until the child ends or a handover
	/// takes it again.
	async fn watch_adopted(self, child: Running, stopped: Stopped) {
		let Running { pid, stdout, stderr, timeout, stdout_tail, stderr_tail } = child;
		let deadline = timeout.map(|left| Instant::now() + left);
		let (mut out_seen, mut err_seen) = (Capture::new(0), Capture::new(0));
		out_seen.push(&stdout_tail);
		err_seen.push(&stderr_tail);
		let mut out = stdout.and_then(receiver);
		let mut err = stderr.and_then(receiver);
		let drive = async {
			let ((), (), ended) = tokio::join!(
				read(out.as_mut(), &mut out_seen),
				read(err.as_mut(), &mut err_seen),
				reap(pid, deadline),
			);
			ended
		};
		let ended = tokio::select! {
			biased;
			Ok(reply) = stopped => Err(reply),
			ended = drive => Ok(ended),
		};
		match ended {
			Ok((status, timed_out)) => {
				let exit = Exit { pid, status, stdout: out_seen, stderr: err_seen, timed_out };
				self.finish(0, 0, exit, Finished::process);
			},
			Err(reply) => {
				let _ = reply.send(Running {
					pid,
					stdout: out.and_then(|pipe| pipe.into_blocking_fd().ok()),
					stderr: err.and_then(|pipe| pipe.into_blocking_fd().ok()),
					timeout: deadline.map(|at| at.saturating_duration_since(Instant::now())),
					stdout_tail: out_seen.tail(),
					stderr_tail: err_seen.tail(),
				});
			},
		}
	}
}

/// `fd`, the read end of a child's pipe an earlier image kept open across
/// `exec`, closed on `exec` again (no program this image starts inherits
/// it) and read without blocking.
fn receiver(fd: OwnedFd) -> Option<pipe::Receiver> {
	if let Err(error) = stencil_os::fd::set_on_exec(&fd, OnExec::Close) {
		tracing::warn!(%error, "cannot close a plugin child's pipe on exec");
	}
	pipe::Receiver::from_owned_fd(fd)
		.inspect_err(|error| tracing::warn!(%error, "cannot read a handed-over plugin child"))
		.ok()
}

/// Waits for adopted child `pid` to end, killing it at `deadline`: its
/// exit status (-1 when a signal ended it) and whether the deadline killed
/// it.
async fn reap(pid: u32, deadline: Option<Instant>) -> (i32, bool) {
	let Ok(pid) = libc::pid_t::try_from(pid) else {
		return (-1, false);
	};
	loop {
		if let Some(status) = reaped(pid) {
			return (status, false);
		}
		let now = Instant::now();
		if deadline.is_some_and(|at| now >= at) {
			break;
		}
		let next = now + POLL;
		tokio::time::sleep_until(deadline.map_or(next, |at| at.min(next))).await;
	}
	// SAFETY: `pid` is this process's child and not reaped yet, or one
	// another process handed over that `reaped` just found running, so no
	// other process has its id.
	unsafe { libc::kill(pid, libc::SIGKILL) };
	loop {
		if reaped(pid).is_some() {
			return (-1, true);
		}
		tokio::time::sleep(KILL_POLL).await;
	}
}

/// Child `pid`'s exit status once it ended, reaping it: its exit code, or
/// -1 when a signal ended it or nothing is left to reap. A process another
/// one handed over, no child of this one, ends (-1) once the system no
/// longer has it.
fn reaped(pid: libc::pid_t) -> Option<i32> {
	let mut status = 0;
	// SAFETY: waits on this process's own child without blocking; `status`
	// outlives the call.
	match unsafe { libc::waitpid(pid, &raw mut status, libc::WNOHANG) } {
		0 => None,
		-1 => match io::Error::last_os_error().raw_os_error() {
			Some(libc::EINTR) => None,
			Some(libc::ECHILD) if stencil_os::process::alive(pid as u32) => None,
			_ => Some(-1),
		},
		_ if libc::WIFEXITED(status) => Some(libc::WEXITSTATUS(status)),
		_ => Some(-1),
	}
}
