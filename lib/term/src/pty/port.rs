//! A local terminal's pseudoterminal master on Unix and what crosses it:
//! one descriptor, shared by the terminal, its reader thread while one runs
//! and the poller while it watches.
//!
//! Output is read by a thread while it flows and waited for by the poller
//! while it does not ([`Reading`]; the [reader](super::reader) module has
//! the batching). Input is written at once from the caller's thread; what
//! the program has no room for yet (a large paste into a program that is
//! not reading) waits in the [`Outbox`], oldest first, and the poller
//! writes it as room comes, so a quiet terminal holds no thread for either
//! direction. A clipboard read's answer joins it as whole packets, written
//! only between input, so a multi-megabyte paste never holds up a key.

use std::{
	collections::VecDeque,
	fs::File,
	io::{PipeWriter, Write as _},
	mem,
	os::fd::{AsRawFd as _, RawFd},
	sync::Arc,
	thread::JoinHandle,
};

use parking_lot::Mutex;
use stencil_thread::{Builder, Qos};

use super::{
	poller::{self, Poller},
	reader::{self, Shared},
};

/// The exit status a program reports that this process did not start
/// (another daemon process started it and handed it over): the system
/// tells how a process ended only to its parent, so it ends as a program
/// its user quit does.
const UNTOLD: i32 = 0;

/// Who reads a port's output.
enum Reading {
	/// Nothing: not started, or stopped ([`Port::stop`]).
	Stopped,
	/// The poller waits for output ([`Poller::watch_output`]).
	Parked,
	/// A thread reads; dropping `stop` (the stop pipe's write end) ends its
	/// wait, and joining `thread` waits until what it read is queued.
	Thread {
		/// The thread.
		thread: JoinHandle<()>,
		/// The stop pipe's write end.
		stop:   PipeWriter,
	},
	/// The pseudoterminal ended.
	Closed,
}

/// A pseudoterminal master: its output queue, who reads it, and input
/// waiting for room.
pub(super) struct Port {
	/// The master: non-blocking, closed on `exec`.
	file:    File,
	/// The output queue.
	out:     Shared,
	/// The unreaped program, locked so an exit probe cannot race reaping
	/// and observe a different child with the same PID: this process's
	/// child, or one another process handed over, whose parent it is not
	/// ([`Port::reap`]).
	child:   Mutex<Option<libc::pid_t>>,
	/// Who reads the output. Locked before the poller's watched set.
	reading: Mutex<Reading>,
	/// What the program had no room for yet. Locked before the poller's
	/// watched set.
	outbox:  Mutex<Outbox>,
}

/// What waits for room on a program's input, in the order it must go out:
/// input (typed keys, pasted text, plain replies) first, then clipboard read
/// answers as whole packets. No I/O: [`Port`] writes what [`Outbox::next`]
/// hands it and reports how much went out with [`Outbox::wrote`].
#[derive(Default)]
struct Outbox {
	/// Input waiting for room, oldest first.
	input:   VecDeque<u8>,
	/// Whole packets waiting, in order: one clipboard read's answer.
	bulk:    VecDeque<Vec<u8>>,
	/// How many bytes of the front packet are already written; zero when no
	/// packet has started.
	written: usize,
}

impl Outbox {
	/// The bytes that go out next: the rest of a packet already started (a
	/// partial escape sequence must never be split by other writes), else
	/// waiting input, else the front packet. `None` once nothing waits.
	fn next(&self) -> Option<&[u8]> {
		if self.written > 0 {
			return self.bulk.front().map(|packet| &packet[self.written..]);
		}
		if !self.input.is_empty() {
			return Some(self.input.as_slices().0);
		}
		self.bulk.front().map(Vec::as_slice)
	}

	/// Records `written` bytes of [`Outbox::next`] gone out (at most its
	/// length), dropping what is done.
	fn wrote(&mut self, written: usize) {
		if self.written == 0 && !self.input.is_empty() {
			self.input.drain(..written);
			return;
		}
		self.written += written;
		if self
			.bulk
			.front()
			.is_some_and(|packet| self.written == packet.len())
		{
			self.bulk.pop_front();
			self.written = 0;
		}
	}

	/// Whether nothing waits at all: no input, no packet, none half written.
	const fn idle(&self) -> bool {
		self.input.is_empty() && self.bulk.is_empty() && self.written == 0
	}

	/// Whether input may be written at once: no input waits its turn and no
	/// packet is half written. Whole packets waiting do not hold it back, so
	/// a key never waits for a multi-megabyte answer.
	const fn input_first(&self) -> bool {
		self.input.is_empty() && self.written == 0
	}

	/// Queues input bytes behind what already waits.
	fn push_input(&mut self, bytes: &[u8]) {
		self.input.extend(bytes);
	}

	/// Queues a whole packet behind what already waits.
	fn push_bulk(&mut self, packet: Vec<u8>) {
		self.bulk.push_back(packet);
	}

	/// Drops everything waiting.
	fn clear(&mut self) {
		self.input.clear();
		self.bulk.clear();
		self.written = 0;
	}
}

impl Port {
	/// A port on the non-blocking master `file`, its output queued to
	/// `out`; nothing reads it before [`Port::read`].
	pub(super) fn new(file: File, out: Shared, child: Option<libc::pid_t>) -> Arc<Self> {
		Arc::new(Self {
			file,
			out,
			child: Mutex::new(child),
			reading: Mutex::new(Reading::Stopped),
			outbox: Mutex::new(Outbox::default()),
		})
	}

	/// The master's descriptor.
	pub(super) fn fd(&self) -> RawFd {
		self.file.as_raw_fd()
	}

	/// The output queue.
	pub(super) const fn out(&self) -> &Shared {
		&self.out
	}

	/// Reaps the child if it has exited, without waiting.
	///
	/// A program this process did not start (another daemon process started
	/// it and handed it over) is no child to reap: once its output ended and
	/// the system no longer has it, it ended with [`UNTOLD`].
	pub(super) fn reap(&self) -> Option<i32> {
		let mut child = self.child.lock();
		let pid = (*child)?;
		let mut status = 0;
		loop {
			// SAFETY: the lock protects this process's unreaped child and
			// `status` is writable for the duration of the call.
			match unsafe { libc::waitpid(pid, &raw mut status, libc::WNOHANG) } {
				0 => return None,
				-1 => {
					let error = std::io::Error::last_os_error();
					if error.kind() == std::io::ErrorKind::Interrupted {
						continue;
					}
					if error.raw_os_error() != Some(libc::ECHILD) {
						tracing::debug!(pid, %error, "cannot query pty program exit");
						return None;
					}
					if !self.out.closed() || stencil_os::process::alive(pid as u32) {
						return None;
					}
					*child = None;
					tracing::debug!(pid, "handed-over pty program ended");
					return Some(UNTOLD);
				},
				_ => {
					*child = None;
					let code = if libc::WIFEXITED(status) {
						libc::WEXITSTATUS(status)
					} else {
						1
					};
					tracing::debug!(pid, status = code, "pty program exited");
					return Some(code);
				},
			}
		}
	}

	/// Gives the child to the drop path and disables exit probes.
	pub(super) fn take_child(&self) -> Option<libc::pid_t> {
		self.child.lock().take()
	}

	/// Whether output is still on its way to the consumer for good: the
	/// reader reached the end of the output and the consumer has yet to take
	/// what it queued, or it has not reached it though nothing holds the
	/// pseudoterminal's other side any more (`poll` reports a hang-up), so
	/// it is bound to. A pseudoterminal something still holds (a background
	/// job outliving the program) need not end: nothing is ahead then.
	///
	/// A program closes its side before its exit shows ([`Port::exit_pending`]),
	/// so once it does, everything it wrote is either read or still in the
	/// pseudoterminal, which, with nothing else holding it, is hung up.
	pub(super) fn output_ahead(&self) -> bool {
		if self.out.closed() {
			return self.out.pending();
		}
		let mut fd = reader::pollfd(self.fd());
		loop {
			// SAFETY: one pollfd that outlives the call; the master is open
			// while the port is.
			let ready = unsafe { libc::poll(&raw mut fd, 1, 0) };
			if ready >= 0 || std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted
			{
				return ready > 0 && fd.revents & libc::POLLHUP != 0;
			}
		}
	}

	/// Whether the child still runs, or `None` if it cannot be watched.
	/// Only the owner reaps it, so its status survives an `exec` handoff;
	/// a program another process handed over runs while the system has it.
	pub(super) fn exit_pending(&self) -> Option<bool> {
		let child = self.child.lock();
		let pid = libc::id_t::try_from((*child)?).ok()?;
		// SAFETY: zero is valid for `siginfo_t`. On a successful empty
		// probe `si_pid` stays zero; the child lock protects the PID.
		let mut info: libc::siginfo_t = unsafe { mem::zeroed() };
		// SAFETY: `info` is writable and the child is not reaped by this call.
		let result = unsafe {
			libc::waitid(
				libc::P_PID,
				pid,
				&raw mut info,
				libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
			)
		};
		if result == 0 {
			// SAFETY: `waitid` filled a child-status record or left it zero.
			Some(unsafe { info.si_pid() } == 0)
		} else {
			let error = std::io::Error::last_os_error();
			match error.kind() {
				std::io::ErrorKind::Interrupted => Some(true),
				_ if error.raw_os_error() == Some(libc::ECHILD) => {
					Some(stencil_os::process::alive(pid))
				},
				_ => {
					tracing::warn!(pid, %error, "cannot watch pty program exit");
					None
				},
			}
		}
	}

	/// Reads the output (again after [`Port::stop`]): the poller waits for
	/// it and starts a thread when it comes. Nothing to do while something
	/// reads or once the pseudoterminal ended.
	///
	/// # Errors
	/// When the poller cannot start: output or child exit cannot be watched.
	pub(super) fn read(self: &Arc<Self>) -> std::io::Result<()> {
		let mut reading = self.reading.lock();
		if self.out.closed() {
			poller::get()?.watch_exit(self);
			return Ok(());
		}
		if !matches!(*reading, Reading::Stopped) {
			return Ok(());
		}
		let poller = poller::get()?;
		self.out.go();
		*reading = Reading::Parked;
		poller.watch_output(self);
		Ok(())
	}

	/// Stops reading and waits for a reading thread: everything it read is
	/// queued, and what the program writes from now on stays in the
	/// pseudoterminal until [`Port::read`] (or a process that adopts it
	/// after `exec`).
	pub(super) fn stop(self: &Arc<Self>) {
		if let Some((thread, stop)) = self.halt() {
			drop(stop);
			if thread.join().is_err() {
				tracing::warn!("pty reader panicked");
			}
		}
	}

	/// The terminal is gone: stops reading without waiting for a thread
	/// and drops the input still waiting. The descriptor closes with the
	/// last holder (a thread ending its batch).
	pub(super) fn close(self: &Arc<Self>) {
		drop(self.halt());
		self.outbox.lock().clear();
		if let Ok(poller) = poller::get() {
			poller.forget(self);
		}
	}

	/// Tells whatever reads to stop: the poller forgets the port, a thread
	/// is told to stop after its batch and handed back (with its stop pipe)
	/// to wait for.
	fn halt(self: &Arc<Self>) -> Option<(JoinHandle<()>, PipeWriter)> {
		let mut reading = self.reading.lock();
		self.out.halt();
		match mem::replace(&mut *reading, Reading::Stopped) {
			Reading::Thread { thread, stop } => Some((thread, stop)),
			Reading::Parked => {
				if let Ok(poller) = poller::get() {
					poller.unwatch_output(self);
				}
				None
			},
			Reading::Closed => {
				*reading = Reading::Closed;
				None
			},
			Reading::Stopped => None,
		}
	}

	/// The poller saw output (or the end) on a parked port: starts it a
	/// reader thread.
	pub(super) fn output_ready(self: &Arc<Self>, poller: &Poller) {
		let mut reading = self.reading.lock();
		poller.unwatch_output(self);
		if !matches!(*reading, Reading::Parked) {
			return;
		}
		*reading = match self.start_thread() {
			Ok((thread, stop)) => Reading::Thread { thread, stop },
			Err(error) => {
				tracing::error!(error = %error, "cannot start pty reader; output is no longer read");
				Reading::Stopped
			},
		};
	}

	/// Starts a reader thread with a stop pipe of its own.
	fn start_thread(self: &Arc<Self>) -> std::io::Result<(JoinHandle<()>, PipeWriter)> {
		let (stopped, stop) = std::io::pipe()?;
		let port = Arc::clone(self);
		let thread = Builder::new("term-pty-reader", Qos::User).spawn(move || {
			reader::read_loop(&port.file, &stopped, &port.out, || port.park());
			if port.out.closed() {
				let mut reading = port.reading.lock();
				if matches!(*reading, Reading::Thread { .. }) {
					*reading = Reading::Closed;
					// EOF may precede exit, and there is no more PTY
					// activity to wake the owner after the child exits.
					if let Ok(poller) = poller::get() {
						poller.watch_exit(&port);
					}
				}
			}
		})?;
		Ok((thread, stop))
	}

	/// A reader thread found no output for [`reader::IDLE`]: the poller
	/// waits for the next instead, and the thread ends (true). False when
	/// the thread must stop instead, or the poller is gone.
	fn park(self: &Arc<Self>) -> bool {
		let mut reading = self.reading.lock();
		if self.out.stopping() || !matches!(*reading, Reading::Thread { .. }) {
			return false;
		}
		let Ok(poller) = poller::get() else {
			return false;
		};
		// The thread's own handle detaches, its stop pipe closes.
		*reading = Reading::Parked;
		poller.watch_output(self);
		true
	}

	/// Writes `bytes` to the program: at once as far as it has room (a key
	/// goes before whole packets already waiting, though a packet half
	/// written finishes first), the rest after the input already waiting, as
	/// room comes. Failure means it has gone away, which the terminal
	/// reports, so the bytes are dropped.
	pub(super) fn send(self: &Arc<Self>, bytes: &[u8]) {
		let mut outbox = self.outbox.lock();
		if !outbox.input_first() {
			outbox.push_input(bytes);
			return;
		}
		match write_some(&self.file, bytes) {
			Ok(written) if written == bytes.len() => {},
			Ok(written) => match poller::get() {
				Ok(poller) => {
					outbox.push_input(&bytes[written..]);
					poller.watch_room(self);
				},
				Err(error) => tracing::warn!(error = %error, "cannot queue pty input; dropped"),
			},
			Err(error) => input_closed(&error),
		}
	}

	/// Writes clipboard read answer `packets` to the program, in order, each
	/// one escape code. They go out at once as far as room allows; the rest
	/// waits in order, since a packet started has to finish first (a key
	/// typed later still goes before a packet not yet started). Failure
	/// means the program has gone away, which the terminal reports, so the
	/// packets are dropped.
	pub(super) fn send_bulk(self: &Arc<Self>, packets: Vec<Vec<u8>>) {
		if packets.is_empty() {
			return;
		}
		let mut outbox = self.outbox.lock();
		// Something already waits for room: the poller writes it, these
		// packets included, as room comes. Otherwise they go out at once.
		let idle = outbox.idle();
		for packet in packets {
			outbox.push_bulk(packet);
		}
		if !idle {
			return;
		}
		if self.drain(&mut outbox) {
			return;
		}
		match poller::get() {
			Ok(poller) => poller.watch_room(self),
			Err(error) => tracing::warn!(error = %error, "cannot queue pty input; dropped"),
		}
	}

	/// The poller saw room (or the end) for what waits: writes it in the
	/// [`Outbox`]'s order, and stops watching once nothing waits.
	pub(super) fn flush(self: &Arc<Self>, poller: &Poller) {
		let mut outbox = self.outbox.lock();
		if self.drain(&mut outbox) {
			poller.unwatch_room(self);
		}
	}

	/// Writes from the locked `outbox` until the program has no room; true
	/// once nothing waits (everything went out, or the write failed and the
	/// outbox is dropped).
	fn drain(&self, outbox: &mut Outbox) -> bool {
		loop {
			let Some(next) = outbox.next() else {
				return true;
			};
			let len = next.len();
			let written = match write_some(&self.file, next) {
				Ok(written) => written,
				Err(error) => {
					input_closed(&error);
					outbox.clear();
					return true;
				},
			};
			outbox.wrote(written);
			if written < len {
				return false;
			}
		}
	}
}

/// Writes as much of `bytes` to the non-blocking `file` as it takes now;
/// how much it took.
///
/// # Errors
/// When a write fails other than for want of room.
fn write_some(mut file: &File, bytes: &[u8]) -> std::io::Result<usize> {
	let mut written = 0;
	while written < bytes.len() {
		match file.write(&bytes[written..]) {
			Ok(0) => break,
			Ok(n) => written += n,
			Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {},
			Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
			Err(e) => return Err(e),
		}
	}
	Ok(written)
}

/// Logs a failed input write: the program's side closed (it exited), or
/// something unexpected.
fn input_closed(error: &std::io::Error) {
	if matches!(error.kind(), std::io::ErrorKind::BrokenPipe | std::io::ErrorKind::ConnectionReset)
		|| error.raw_os_error() == Some(libc::EIO)
	{
		tracing::debug!(error = %error, "pty input closed");
	} else {
		tracing::warn!(error = %error, "pty input dropped after a write failure");
	}
}

#[cfg(test)]
mod tests {
	use super::Outbox;

	/// Everything `outbox` hands out, taking at most `chunk` bytes per write
	/// as a program with that much room would.
	fn take_all(outbox: &mut Outbox, chunk: usize) -> Vec<u8> {
		let mut out = Vec::new();
		while let Some(next) = outbox.next() {
			let take = next.len().min(chunk);
			out.extend_from_slice(&next[..take]);
			outbox.wrote(take);
		}
		out
	}

	#[test]
	fn input_overtakes_packets_that_have_not_started() {
		let mut outbox = Outbox::default();
		outbox.push_bulk(b"PONE".to_vec());
		outbox.push_bulk(b"PTWO".to_vec());
		// Whole packets waiting do not hold a key back: it goes first.
		assert!(outbox.input_first());
		outbox.push_input(b"k");
		assert_eq!(take_all(&mut outbox, 64), b"kPONEPTWO");
	}

	#[test]
	fn input_waits_for_a_packet_already_started() {
		let mut outbox = Outbox::default();
		outbox.push_bulk(b"PONE".to_vec());
		outbox.push_bulk(b"PTWO".to_vec());
		assert_eq!(outbox.next(), Some(&b"PONE"[..]));
		outbox.wrote(2);
		// The started packet finishes before the key, which still goes
		// before the next packet.
		assert!(!outbox.input_first());
		outbox.push_input(b"k");
		assert_eq!(take_all(&mut outbox, 64), b"NEkPTWO");
	}

	#[test]
	fn later_input_queues_behind_input_already_waiting() {
		let mut outbox = Outbox::default();
		outbox.push_bulk(b"P".to_vec());
		outbox.push_input(b"a");
		outbox.push_input(b"b");
		assert_eq!(take_all(&mut outbox, 64), b"abP");
	}

	#[test]
	fn partial_writes_advance_in_order() {
		let mut outbox = Outbox::default();
		outbox.push_bulk(b"AAAA".to_vec());
		outbox.push_bulk(b"BBBB".to_vec());
		outbox.push_input(b"xy");
		// One byte of room at a time: input first, then each packet in order,
		// each finished before anything else.
		assert_eq!(take_all(&mut outbox, 1), b"xyAAAABBBB");
	}

	#[test]
	fn clear_drops_both_lanes() {
		let mut outbox = Outbox::default();
		outbox.push_bulk(b"PONE".to_vec());
		assert_eq!(outbox.next(), Some(&b"PONE"[..]));
		outbox.wrote(1);
		outbox.push_input(b"k");
		outbox.clear();
		assert!(outbox.idle());
		assert_eq!(outbox.next(), None);
	}
}
