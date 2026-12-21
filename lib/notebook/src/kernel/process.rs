//! The kernel process on process targets: spawn, pipes, tasks, SIGINT
//! and a graceful stop, plus [`Kernel`], the process with its [`Driver`].

use std::{
	ffi::OsString,
	path::Path,
	process::{Command, ExitStatus, Stdio},
	sync::{
		Arc,
		atomic::{AtomicBool, Ordering},
	},
	time::Duration,
};

use parking_lot::Mutex;
#[cfg(unix)]
use stencil_os::process::{Signal, signal_group};
use stencil_thread::{Qos, Wake};
use tokio::{
	io::{AsyncBufReadExt, AsyncReadExt, BufReader},
	process::{ChildStderr, ChildStdout},
};

use super::{
	Driver, Engine, Error, Event, Execute, Info, Request, RequestId, Spec, Status, package, wire,
};

/// Bytes of the kernel's stderr kept for [`Event::Died`].
const STDERR_TAIL: usize = 16 * 1024;
/// How long [`Process::shutdown`] waits before killing.
const GRACE: Duration = Duration::from_secs(1);
/// The inline matplotlib backend inside the package.
const MPL_BACKEND: &str = "module://tern_kernel.mpl_backend";
/// Plotly's renderer: one self-contained HTML document per figure (plotly.js
/// from its CDN), no notebook-wide activation output.
const PLOTLY_RENDERER: &str = "colab";

/// State the pipe tasks share with the [`Process`].
struct Shared {
	events:  Mutex<Vec<Event>>,
	stderr:  Mutex<Vec<u8>>,
	/// The kernel installed its SIGINT handler (it sends `ready` after).
	ready:   AtomicBool,
	/// Shutting down on purpose: no [`Event::Died`].
	closing: AtomicBool,
	wake:    Wake,
}

/// A running kernel process: sends requests as they are and yields raw
/// events (never [`Event::Status`]).
pub struct Process {
	shared:   Arc<Shared>,
	requests: Option<flume::Sender<Vec<u8>>>,
	pid:      u32,
	kill:     flume::Sender<()>,
	exited:   flume::Receiver<()>,
}

impl Process {
	/// Installs the kernel package and spawns the interpreter; [`Event::Ready`]
	/// follows once it answers. Requests sent before then queue.
	pub fn start(spec: Spec, wake: Wake) -> Result<Self, Error> {
		let root = package::install(&spec.runtime)
			.and_then(std::path::absolute)
			.map_err(|source| Error::Install { path: spec.runtime.clone(), source })?;
		if !spec.cwd.is_dir() {
			return Err(Error::Spawn {
				python: spec.python,
				source: std::io::Error::new(
					std::io::ErrorKind::NotFound,
					stencil_i18n::tr!("kernel.missing_directory", path = spec.cwd.display().to_string()),
				),
			});
		}
		let runtime = stencil_os::io(Qos::User);
		let mut child = {
			let _guard = runtime.enter();
			tokio::process::Command::from(command(&spec, &root))
				.spawn()
				.map_err(|source| Error::Spawn { python: spec.python.clone(), source })?
		};
		let (Some(stdin), Some(stdout), Some(stderr)) =
			(child.stdin.take(), child.stdout.take(), child.stderr.take())
		else {
			let _ = child.start_kill();
			runtime.spawn(async move {
				let _ = child.wait().await;
			});
			return Err(Error::Spawn {
				python: spec.python,
				source: std::io::Error::other(stencil_i18n::tr!("kernel.missing_pipes").into_owned()),
			});
		};
		let pid = child
			.id()
			.expect("the newly spawned kernel has a process id");
		let shared = Arc::new(Shared {
			events: Mutex::new(Vec::new()),
			stderr: Mutex::new(Vec::new()),
			ready: AtomicBool::new(false),
			closing: AtomicBool::new(false),
			wake,
		});
		let (requests, outbox) = flume::unbounded::<Vec<u8>>();
		let (stderr_done, stderr_closed) = flume::bounded::<()>(1);
		let (kill, killed) = flume::bounded::<()>(1);
		let (exit, status) = flume::bounded(1);
		let (done, exited) = flume::bounded(1);
		runtime.spawn(async move {
			let status = tokio::select! {
				status = child.wait() => status,
				_ = killed.recv_async() => {
					let _ = child.start_kill();
					child.wait().await
				},
			};
			let _ = exit.send(status.ok());
			let _ = done.send(());
		});
		runtime.spawn(async move {
			let _ =
				stencil_os::process::write_queued(stdin, outbox, |bytes| Some(bytes.as_slice())).await;
		});
		{
			let shared = Arc::clone(&shared);
			runtime.spawn(async move {
				keep_tail(stderr, &shared).await;
				let _ = stderr_done.send(());
			});
		}
		{
			let shared = Arc::clone(&shared);
			runtime.spawn(async move {
				read_events(stdout, &shared, &stderr_closed, &status).await;
			});
		}
		Ok(Self { shared, requests: Some(requests), pid, kill, exited })
	}

	/// Sends a request.
	pub fn send(&self, request: &Request) {
		self.send_bytes(wire::encode(request));
	}

	/// Interrupts the running cell (`KeyboardInterrupt`): SIGINT to the
	/// kernel's process group on Unix (subprocesses stop too), a protocol
	/// message elsewhere. Does nothing until the kernel is ready.
	pub fn interrupt(&self) {
		if !self.shared.ready.load(Ordering::Acquire) {
			return;
		}
		// The kernel was spawned with `process_group(0)`: its pid is the id
		// of a group holding just it and the processes it started.
		#[cfg(unix)]
		let _ = signal_group(self.pid, Signal::Interrupt);
		#[cfg(not(unix))]
		self.send_bytes(wire::interrupt());
	}

	/// The raw events since the last call, in order.
	pub fn take(&self) -> Vec<Event> {
		std::mem::take(&mut *self.shared.events.lock())
	}

	/// The process id.
	pub const fn pid(&self) -> u32 {
		self.pid
	}

	/// Calls the [`Wake`] callback.
	fn wake(&self) {
		self.shared.wake.wake();
	}

	/// Asks the kernel to exit, waits up to a second, then kills its process
	/// group.
	pub fn shutdown(mut self) {
		self.shared.closing.store(true, Ordering::Release);
		if let Some(requests) = self.requests.take() {
			let _ = requests.send(wire::shutdown());
		}
		let _ = self.exited.recv_timeout(GRACE);
		// Drop kills whatever is left of the process group.
	}

	fn send_bytes(&self, bytes: Vec<u8>) {
		if let Some(requests) = &self.requests {
			let _ = requests.send(bytes);
		}
	}
}

impl Drop for Process {
	fn drop(&mut self) {
		self.shared.closing.store(true, Ordering::Release);
		self.requests = None;
		#[cfg(unix)]
		let _ = signal_group(self.pid, Signal::Kill);
		let _ = self.kill.try_send(());
	}
}

/// A kernel process on this machine with its request bookkeeping.
pub struct Kernel {
	driver:  Driver,
	process: Process,
}

impl Kernel {
	/// Installs the kernel package and spawns the interpreter; [`Event::Ready`]
	/// follows once it answers. Requests made before then queue.
	pub fn start(spec: Spec, wake: Wake) -> Result<Self, Error> {
		Ok(Self { driver: Driver::new(), process: Process::start(spec, wake)? })
	}

	/// Runs code; its events carry the returned id.
	pub fn execute(&mut self, code: &str, options: Execute) -> RequestId {
		let (id, request) = self.driver.execute(code, options);
		self.send(request.as_ref());
		id
	}

	/// Asks for completions at `cursor` (in chars).
	pub fn complete(&mut self, code: &str, cursor: usize) -> RequestId {
		let (id, request) = self.driver.complete(code, cursor);
		self.send(request.as_ref());
		id
	}

	/// Asks for help on the object at `cursor` (in chars); `detail` 0 is
	/// `obj?`, 1 is `obj??` (with source).
	pub fn inspect(&mut self, code: &str, cursor: usize, detail: u8) -> RequestId {
		let (id, request) = self.driver.inspect(code, cursor, detail);
		self.send(request.as_ref());
		id
	}

	/// Asks for the user's variables.
	pub fn variables(&mut self) -> RequestId {
		let (id, request) = self.driver.variables();
		self.send(request.as_ref());
		id
	}

	/// Answers the pending [`Event::Input`].
	pub fn reply_input(&mut self, value: &str) {
		self
			.process
			.send(&Request::InputReply { value: value.to_owned() });
	}

	/// Interrupts the running cell (see [`Process::interrupt`]).
	pub fn interrupt(&mut self) {
		if self.driver.status() != Status::Dead {
			self.process.interrupt();
		}
	}

	/// The events since the last call, in order, with [`Event::Status`]
	/// changes in between.
	pub fn events(&mut self) -> Vec<Event> {
		self.driver.take(self.process.take())
	}

	/// The current status (as of the last [`Self::events`] or request).
	pub const fn status(&self) -> Status {
		self.driver.status()
	}

	/// What the kernel reported when ready.
	pub const fn info(&self) -> Option<&Info> {
		self.driver.info()
	}

	/// The kernel's process id while it runs.
	pub fn pid(&self) -> Option<u32> {
		(self.driver.status() != Status::Dead).then_some(self.process.pid())
	}

	/// Asks the kernel to exit, waits up to a second, then kills its process
	/// group.
	pub fn shutdown(self) {
		self.process.shutdown();
	}

	/// Sends `request`, or wakes the front end for the driver's own answer
	/// when there is none (the kernel is dead).
	fn send(&self, request: Option<&Request>) {
		match request {
			Some(request) => self.process.send(request),
			None => self.process.wake(),
		}
	}
}

impl From<Process> for Kernel {
	/// Drives a started process (requests numbered from 1).
	fn from(process: Process) -> Self {
		Self { driver: Driver::new(), process }
	}
}

impl Engine for Kernel {
	fn execute(&mut self, code: &str, options: Execute) -> RequestId {
		Self::execute(self, code, options)
	}

	fn complete(&mut self, code: &str, cursor: usize) -> RequestId {
		Self::complete(self, code, cursor)
	}

	fn inspect(&mut self, code: &str, cursor: usize, detail: u8) -> RequestId {
		Self::inspect(self, code, cursor, detail)
	}

	fn variables(&mut self) -> RequestId {
		Self::variables(self)
	}

	fn reply_input(&mut self, value: &str) {
		Self::reply_input(self, value);
	}

	fn interrupt(&mut self) {
		Self::interrupt(self);
	}

	fn events(&mut self) -> Vec<Event> {
		Self::events(self)
	}

	fn status(&self) -> Status {
		Self::status(self)
	}

	fn info(&self) -> Option<&Info> {
		Self::info(self)
	}

	fn pid(&self) -> Option<u32> {
		Self::pid(self)
	}

	fn shutdown(self: Box<Self>) {
		Self::shutdown(*self);
	}
}

/// A variable from the kernel's environment (`spec.env` or inherited).
fn lookup(env: Option<&[(String, String)]>, key: &str) -> Option<OsString> {
	match env {
		Some(env) => env
			.iter()
			.rev()
			.find(|(name, _)| {
				if cfg!(windows) {
					name.eq_ignore_ascii_case(key)
				} else {
					name == key
				}
			})
			.map(|(_, value)| OsString::from(value)),
		None => std::env::var_os(key),
	}
}

fn command(spec: &Spec, root: &Path) -> Command {
	let mut command = Command::new(&spec.python);
	command
		.args(["-u", "-m", package::PACKAGE, "--figure-format", spec.figure_format.as_str()])
		.current_dir(&spec.cwd)
		.stdin(Stdio::piped())
		.stdout(Stdio::piped())
		.stderr(Stdio::piped());
	let env = spec.env.as_deref();
	if let Some(env) = env {
		command.env_clear();
		command.envs(env.iter().map(|(key, value)| (key, value)));
	}
	let mut paths = vec![root.to_path_buf()];
	if let Some(existing) = lookup(env, "PYTHONPATH") {
		paths.extend(std::env::split_paths(&existing).filter(|path| !path.is_empty()));
	}
	if let Ok(joined) = std::env::join_paths(paths) {
		command.env("PYTHONPATH", joined);
	}
	for (key, value) in [
		("PYTHONUNBUFFERED", "1"),
		("PYTHONIOENCODING", "utf-8"),
		("TERM", "xterm-color"),
		("CLICOLOR", "1"),
		("FORCE_COLOR", "1"),
		("PAGER", "cat"),
		("GIT_PAGER", "cat"),
	] {
		command.env(key, value);
	}
	for (key, value) in [("MPLBACKEND", MPL_BACKEND), ("PLOTLY_RENDERER", PLOTLY_RENDERER)] {
		if lookup(env, key).is_none() {
			command.env(key, value);
		}
	}
	#[cfg(unix)]
	{
		use std::os::unix::process::CommandExt;
		command.process_group(0);
	}
	stencil_os::console::windowless(&mut command);
	command
}

/// Keeps the last [`STDERR_TAIL`] bytes of the kernel's own stderr.
async fn keep_tail(mut stderr: ChildStderr, shared: &Shared) {
	let mut buffer = [0_u8; 8192];
	loop {
		match stderr.read(&mut buffer).await {
			Ok(0) => return,
			Ok(read) => {
				let mut tail = shared.stderr.lock();
				tail.extend_from_slice(&buffer[..read]);
				if tail.len() > STDERR_TAIL {
					let cut = tail.len() - STDERR_TAIL;
					tail.drain(..cut);
				}
			},
			Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {},
			Err(_) => return,
		}
	}
}

/// Turns the kernel's stdout into events until it closes, then reports the
/// exit unless it was asked for.
async fn read_events(
	stdout: ChildStdout,
	shared: &Shared,
	stderr_closed: &flume::Receiver<()>,
	exited: &flume::Receiver<Option<ExitStatus>>,
) {
	let mut reader = BufReader::new(stdout);
	let mut line = Vec::new();
	loop {
		line.clear();
		match reader.read_until(b'\n', &mut line).await {
			Ok(0) | Err(_) => break,
			Ok(_) => {},
		}
		let trimmed = line.trim_ascii();
		if trimmed.is_empty() {
			continue;
		}
		if let Some(event) = wire::parse(trimmed) {
			if matches!(event, Event::Ready(_)) {
				shared.ready.store(true, Ordering::Release);
			}
			shared.events.lock().push(event);
			shared.wake.wake();
		}
	}
	let _ = tokio::time::timeout(Duration::from_secs(1), stderr_closed.recv_async()).await;
	let status = tokio::time::timeout(Duration::from_secs(2), exited.recv_async())
		.await
		.ok()
		.and_then(Result::ok)
		.flatten();
	if shared.closing.load(Ordering::Acquire) {
		return;
	}
	let message = died_message(&shared.stderr.lock(), status);
	shared
		.events
		.lock()
		.push(Event::Died { code: status.and_then(|status| status.code()), message });
	shared.wake.wake();
}

fn died_message(tail: &[u8], status: Option<ExitStatus>) -> String {
	let text = String::from_utf8_lossy(tail).trim().to_owned();
	if !text.is_empty() {
		return text;
	}
	let Some(status) = status else {
		return stencil_i18n::tr!("kernel.closed_output").into_owned();
	};
	if let Some(code) = status.code() {
		return stencil_i18n::tr!("kernel.exit_status", code = code);
	}
	#[cfg(unix)]
	{
		use std::os::unix::process::ExitStatusExt;
		if let Some(signal) = status.signal() {
			return stencil_i18n::tr!("kernel.exit_signal", signal = signal);
		}
	}
	stencil_i18n::tr!("kernel.exited").into_owned()
}
