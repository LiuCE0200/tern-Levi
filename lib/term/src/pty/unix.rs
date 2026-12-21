//! A local terminal's program on Unix: started on a pseudoterminal of its
//! own ([`spawn`]) or adopted from the image before an `exec` or another
//! process that handed it over, its output and input crossing a [`Port`],
//! reaped by pid and hung up on when the terminal drops.

use std::{
	fs::File,
	os::fd::{OwnedFd, RawFd},
	sync::Arc,
};

use stencil_thread::{Builder, Qos, Wake};

use super::{Spawn, TermError, port::Port, reader::Shared, spawn};

/// A program on a local pseudoterminal.
pub(super) struct Local {
	/// The pseudoterminal's master and what crosses it.
	port:   Arc<Port>,
	/// The previous pump's allocation, exchanged for the next output.
	output: Vec<u8>,
	/// The program: this process's child, or one another process handed
	/// over.
	pid:    libc::pid_t,
	/// Its exit code once reaped.
	status: Option<i32>,
}

impl Local {
	/// Starts `spawn` on a fresh pseudoterminal, running `wake` for output and
	/// at the end.
	///
	/// # Errors
	/// When the pseudoterminal or the program cannot start, or nothing can
	/// read its output.
	pub(super) fn spawn(spawn: &Spawn<'_>, wake: Wake) -> Result<Self, TermError> {
		let started = spawn::start(spawn).inspect_err(
			|e| tracing::warn!(program = spawn.program, error = %e, "cannot spawn pty program"),
		)?;
		tracing::debug!(
			program = spawn.program,
			pid = started.pid,
			cols = spawn.cols,
			rows = spawn.rows,
			"pty program spawned"
		);
		Self::on(started.master, started.pid, None, wake)
	}

	/// The program `pid` (reaped already when its exit `status` is known)
	/// on the pseudoterminal whose master is `master`: this process's child
	/// with the master left open across the `exec` that started this image,
	/// or another process's, which passed the master over. Closed on `exec`
	/// again.
	///
	/// # Errors
	/// When `master` is not an open descriptor, `pid` is out of range, or
	/// nothing can read the output.
	pub(super) fn adopt(
		master: OwnedFd,
		pid: u32,
		status: Option<i32>,
		wake: Wake,
	) -> Result<Self, TermError> {
		let io = |e: std::io::Error| TermError::Io(e.to_string());
		let pid = libc::pid_t::try_from(pid).map_err(|e| TermError::Io(e.to_string()))?;
		// waitpid(0) and kill(0) target a process group, not an adopted child.
		if pid == 0 {
			return Err(TermError::Io(
				stencil_i18n::tr!("pty_unix.the_adopted_process_id_must_be_positive").into_owned(),
			));
		}
		stencil_os::fd::set_on_exec(&master, stencil_os::fd::OnExec::Close).map_err(io)?;
		let local = Self::on(File::from(master), pid, status, wake)?;
		tracing::debug!(pid, "pty program adopted");
		Ok(local)
	}

	/// Reads `master` (made non-blocking) for program `pid`.
	fn on(
		master: File,
		pid: libc::pid_t,
		status: Option<i32>,
		wake: Wake,
	) -> Result<Self, TermError> {
		stencil_os::fd::set_nonblocking(&master).map_err(|e| TermError::Io(e.to_string()))?;
		let port = Port::new(master, Shared::new(wake), status.is_none().then_some(pid));
		let local = Self { port, output: Vec::new(), pid, status };
		local.port.read()?;
		Ok(local)
	}

	/// The master's descriptor.
	pub(super) fn fd(&self) -> RawFd {
		self.port.fd()
	}

	/// The output queue.
	pub(super) fn out(&self) -> &Shared {
		self.port.out()
	}

	/// Takes the output for this pump; the caller empties it after parsing.
	pub(super) fn take_output(&mut self) -> &mut Vec<u8> {
		self.port.out().take(&mut self.output);
		&mut self.output
	}

	/// Stops reading, with everything read queued (see [`Port::stop`]).
	pub(super) fn stop_reading(&self) {
		self.port.stop();
	}

	/// Reads again after [`Local::stop_reading`].
	///
	/// # Errors
	/// When the poller cannot start.
	pub(super) fn resume_reading(&self) -> std::io::Result<()> {
		self.port.read()
	}

	/// Writes `bytes` to the program (see [`Port::send`]).
	pub(super) fn send(&self, bytes: &[u8]) {
		self.port.send(bytes);
	}

	/// Writes whole clipboard read answer packets, in order (see
	/// [`Port::send_bulk`]).
	pub(super) fn send_bulk(&self, packets: Vec<Vec<u8>>) {
		self.port.send_bulk(packets);
	}

	/// Resizes the pseudoterminal to `cols`×`rows` cells covering
	/// `width`×`height` pixels.
	pub(super) fn resize(&self, cols: u16, rows: u16, width: u16, height: u16) {
		let size =
			libc::winsize { ws_row: rows, ws_col: cols, ws_xpixel: width, ws_ypixel: height };
		// SAFETY: TIOCSWINSZ reads the `winsize` the pointer names, which
		// outlives the call; the master is open while the port is.
		if unsafe { libc::ioctl(self.fd(), libc::TIOCSWINSZ, &raw const size) } != 0 {
			let error = std::io::Error::last_os_error();
			tracing::warn!(error = %error, cols, rows, "cannot resize the pty");
		}
	}

	/// The program's exit code once it exited (a signal counts as 1) and the
	/// output it wrote before was taken ([`Port::output_ahead`]), reaping it
	/// then: its last words reach the screen before its exit is told, and
	/// until then it waits unreaped (for the build after, across a handover).
	pub(super) fn try_wait(&mut self) -> Option<i32> {
		if self.status.is_none()
			&& self.port.exit_pending() != Some(true)
			&& !self.port.output_ahead()
		{
			self.status = self.port.reap();
		}
		self.status
	}

	/// The program's process id.
	pub(super) fn pid(&self) -> Option<u32> {
		u32::try_from(self.pid).ok()
	}

	/// The pseudoterminal's foreground process group (`tcgetpgrp`); `None`
	/// once it closed.
	pub(super) fn foreground(&self) -> Option<i32> {
		// SAFETY: the master is open while the port is; `tcgetpgrp` only
		// reads its foreground group.
		let group = unsafe { libc::tcgetpgrp(self.fd()) };
		(group > 0).then_some(group)
	}

	/// The pseudoterminal's line discipline settings; `None` when they
	/// cannot be read.
	pub(super) fn termios(&self) -> Option<libc::termios> {
		let mut attrs = std::mem::MaybeUninit::<libc::termios>::uninit();
		// SAFETY: the master is open while the port is; `attrs` is a valid
		// pointer to a `termios` the call fills in.
		if unsafe { libc::tcgetattr(self.fd(), attrs.as_mut_ptr()) } != 0 {
			return None;
		}
		// SAFETY: `tcgetattr` returned 0, so it initialized `attrs`.
		Some(unsafe { attrs.assume_init() })
	}
}

impl Drop for Local {
	/// Stops reading and hangs up on a program still running.
	fn drop(&mut self) {
		self.port.close();
		if let Some(pid) = self.port.take_child() {
			hang_up(pid);
		}
	}
}

/// Hangs up on a dropped terminal's program `pid` (SIGHUP, SIGKILL when it
/// still runs 200 ms later), reaping it, with the wait on a detached thread
/// so the caller (the UI's thread) does not sleep through the grace period.
fn hang_up(pid: libc::pid_t) {
	/// Whether `pid` ended and is reaped now (or is gone already): a
	/// program another process handed over, no child to reap, once the
	/// system no longer has it.
	fn reaped(pid: libc::pid_t) -> bool {
		let mut status = 0;
		loop {
			// SAFETY: waits on this process's own child without blocking.
			match unsafe { libc::waitpid(pid, &raw mut status, libc::WNOHANG) } {
				0 => return false,
				-1 => {
					let error = std::io::Error::last_os_error();
					if error.kind() == std::io::ErrorKind::Interrupted {
						continue;
					}
					return error.raw_os_error() != Some(libc::ECHILD)
						|| !stencil_os::process::alive(pid as u32);
				},
				_ => return true,
			}
		}
	}
	if reaped(pid) {
		return;
	}
	// SAFETY: signals the program: this process's own child, unreaped so its
	// pid is its, or one handed over that `reaped` just found running.
	unsafe { libc::kill(pid, libc::SIGHUP) };
	let reaper = Builder::new("stencil-term-reap", Qos::Background).spawn(move || {
		for _ in 0..4 {
			if reaped(pid) {
				return;
			}
			std::thread::sleep(std::time::Duration::from_millis(50));
		}
		if !reaped(pid) {
			let mut status = 0;
			// SAFETY: as above; the blocking wait reaps it once killed.
			unsafe {
				libc::kill(pid, libc::SIGKILL);
				while libc::waitpid(pid, &raw mut status, 0) == -1
					&& std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted
				{
				}
			}
		}
	});
	if let Err(e) = reaper {
		tracing::warn!(error = %e, pid, "cannot start pty reaper");
		// SAFETY: as above.
		unsafe { libc::kill(pid, libc::SIGKILL) };
	}
}
