//! `tern.process`: `run(argv, opts?, cb)` runs a program off the VM's thread
//! and hands `cb({status, stdout, stderr, timed_out})` to the owner through
//! [`crate::vm::Vm::ready`] (after calling the VM's wake), each stream kept
//! to 16 MiB; `spawn(argv, opts?)` returns a `Child` handle at once and
//! hands its output to `opts.stdout` / `opts.stderr` and its end to
//! `opts.exit` the same way, as hook `process`. iOS has no processes: both
//! raise there.
//!
//! A child belongs to the plugin's [`Children`](crate::vm::Children), not
//! to the VM: when the VM is gone by the time it ends (a reload, a daemon
//! handover), its end reaches the plugin's newest VM as a `process_exit`
//! event instead. A spawned child's output waits for its VM in a backlog
//! ([`super::backlog`]): past it the child's readers stop, so its writes
//! block, until the VM takes what waits.
//!
//! On macOS and Linux a child runs with, and its program is found on, the
//! login shell's `PATH` once the app has said where that comes from
//! ([`set_login_path`]): an app started from the Dock has only the
//! system's, where the user's tools (Homebrew's, a toolchain's) are not.

use std::rc::Rc;
#[cfg(all(unix, hosts))]
use std::{ffi::OsStr, sync::OnceLock};
#[cfg(hosts)]
use std::{rc::Weak, sync::Arc, time::Instant};

use mlua::{AnyUserData, Function, Lua, Table, Value};
#[cfg(hosts)]
use mlua::{UserData, UserDataFields, UserDataMethods};
#[cfg(hosts)]
use stencil_thread::Qos;

#[cfg(hosts)]
use super::{
	Finished,
	backlog::{BACKLOG, Backlog, Held, PIECE},
};
use crate::vm::{Awaitable, Cap, Profile, State};
#[cfg(hosts)]
use crate::vm::{
	Children, Ready,
	children::{Capture, Exit},
};

/// The hook every process callback runs as.
#[cfg(hosts)]
const HOOK: &str = "process";

/// Longest line a spawned child's `stdout` or `stderr` callback gets whole;
/// a longer one comes in pieces of this size.
#[cfg(hosts)]
const LINE: usize = 16 << 20;

/// Most bytes one read of a spawned child's output takes (a `"chunks"`
/// piece).
#[cfg(hosts)]
const READ: usize = 64 << 10;

/// Where children find programs: the login shell's `PATH`
/// ([`set_login_path`]).
#[cfg(all(unix, hosts))]
static LOGIN_PATH: OnceLock<fn() -> Option<&'static str>> = OnceLock::new();

/// Has `tern.process` children run with the login shell's `PATH`.
///
/// They find programs as a terminal's prompt does, instead of on this
/// process's `PATH`. `login` returns that `PATH`, `None` while it is unknown
/// (children then keep this process's); it may wait for the login shell
/// once. Set once, as the process starts; later calls are ignored.
#[cfg(all(unix, hosts))]
pub fn set_login_path(login: fn() -> Option<&'static str>) {
	let _ = LOGIN_PATH.set(login);
}

/// The login shell's `PATH` ([`set_login_path`]), for a child whose own
/// variables set none.
#[cfg(all(unix, hosts))]
fn login_path() -> Option<&'static str> {
	LOGIN_PATH.get().and_then(|login| login())
}

/// Installs `tern.process`.
pub(super) fn install(lua: &Lua, tern: &Table, state: &Rc<State>) -> mlua::Result<()> {
	let process = lua.create_table()?;
	let runs = Rc::clone(state);
	process.set(
		"run",
		lua.create_function(move |lua, (argv, opts, cb): (Vec<String>, Value, Option<Function>)| {
			let state = &runs;
			state.check(Cap::Process)?;
			let (opts, cb) = super::opts_and_callback(opts, cb)
				.ok_or_else(|| mlua::Error::runtime(stencil_i18n::tr!("process.run_arguments")))?;
			let value = if cb.is_none() {
				Some(super::awaitable::hold(lua, state, "process")?)
			} else {
				None
			};
			let id = match &value {
				Some(value) => value.borrow::<Awaitable>()?.id,
				None => state.id(),
			};
			run(state, &argv, opts.as_ref(), id, cb)?;
			if state.profile == Profile::Carly {
				state.processes.borrow_mut().push((id, argv));
			}
			Ok(value.map_or(Value::Nil, Value::UserData))
		})?,
	)?;
	let spawns = Rc::clone(state);
	process.set(
		"spawn",
		lua.create_function(move |lua, (argv, opts): (Vec<String>, Option<Table>)| {
			let state = &spawns;
			if state.profile == Profile::Carly {
				return Err(mlua::Error::runtime(stencil_i18n::tr!("process.carly_spawn")));
			}
			state.check(Cap::Process)?;
			spawn(lua, state, &argv, opts.as_ref())
		})?,
	)?;
	tern.set("process", process)
}

/// The argument of `tern.process.run`'s callback for `exit`.
#[cfg(hosts)]
pub(super) fn table(lua: &Lua, exit: &Exit) -> mlua::Result<Table> {
	let t = lua.create_table()?;
	t.set("status", exit.status)?;
	t.set("stdout", lua.create_string(exit.stdout.head())?)?;
	t.set("stderr", lua.create_string(exit.stderr.head())?)?;
	t.set("timed_out", exit.timed_out)?;
	Ok(t)
}

/// Why `tern.process` raises on iOS.
#[cfg(not(hosts))]
fn unavailable() -> mlua::Error {
	mlua::Error::runtime(stencil_i18n::tr!("process.unavailable"))
}

#[cfg(not(hosts))]
fn run(
	_state: &Rc<State>,
	_argv: &[String],
	_opts: Option<&Table>,
	_id: u64,
	_cb: Option<Function>,
) -> mlua::Result<()> {
	Err(unavailable())
}

#[cfg(not(hosts))]
fn spawn(
	_lua: &Lua,
	_state: &Rc<State>,
	_argv: &[String],
	_opts: Option<&Table>,
) -> mlua::Result<AnyUserData> {
	Err(unavailable())
}

/// `argv` as a child of `state`'s plugin for `call`: piped stdio, the
/// plugin directory or `opts.cwd`, the owner's variables, then `opts.env`,
/// then `TERN_PLUGIN_DATA`.
///
/// # Errors
/// When `argv` is empty or `cwd` or `env` has the wrong type.
#[cfg(hosts)]
fn command(
	state: &State,
	call: &str,
	argv: &[String],
	opts: Option<&Table>,
) -> mlua::Result<std::process::Command> {
	use std::process::{Command, Stdio};

	let (program, args) = argv
		.split_first()
		.ok_or_else(|| mlua::Error::runtime(stencil_i18n::tr!("process.empty_argv", call = call)))?;
	let (cwd, vars) = match opts {
		Some(opts) => (opts.get::<Option<String>>("cwd")?, opts.get::<Option<Table>>("env")?),
		None => (None, None),
	};
	let process_env = state.process_env.borrow();
	let mut cmd = Command::new(program);
	#[cfg(unix)]
	{
		let sets_path = process_env.iter().any(|(key, _)| key == "PATH")
			|| vars
				.as_ref()
				.map(|vars| vars.contains_key("PATH"))
				.transpose()?
				.unwrap_or_default();
		if !sets_path && let Some(path) = login_path() {
			// Found here so std can `posix_spawn` it: a bare name under a
			// replaced `PATH` makes it fork the whole process instead.
			let found = (!program.contains('/'))
				.then(|| stencil_os::path::which(program, OsStr::new(path), None))
				.flatten();
			if let Some(found) = found {
				use std::os::unix::process::CommandExt as _;

				cmd = Command::new(found);
				cmd.arg0(program);
			}
			cmd.env("PATH", path);
		}
	}
	// No console window (or Windows Terminal tab) per child from GUI `tern.exe`.
	stencil_os::console::windowless(&mut cmd);
	cmd.args(args)
		.stdin(Stdio::piped())
		.stdout(Stdio::piped())
		.stderr(Stdio::piped());
	match cwd {
		Some(cwd) => cmd.current_dir(state.resolve(&cwd)),
		None => cmd.current_dir(&state.dir),
	};
	cmd.envs(process_env.iter().map(|(key, value)| (key, value)));
	drop(process_env);
	if let Some(vars) = vars {
		for pair in vars.pairs::<String, String>() {
			let (key, value) = pair?;
			cmd.env(key, value);
		}
	}
	cmd.env("TERN_PLUGIN_DATA", &state.data);
	Ok(cmd)
}

/// Starts `cmd` on the calling thread, its pipes on the shared I/O runtime.
///
/// # Errors
/// When the program cannot be started: `<call> <program>: <error>`.
#[cfg(hosts)]
fn start(cmd: std::process::Command, call: &str) -> mlua::Result<tokio::process::Child> {
	let mut cmd = tokio::process::Command::from(cmd);
	let _runtime = stencil_os::io(Qos::User).enter();
	cmd.spawn().map_err(|e| {
		let program = cmd.as_std().get_program().to_string_lossy();
		mlua::Error::runtime(stencil_i18n::tr!(
			"process.io",
			call = call,
			program = program,
			error = e.to_string()
		))
	})
}

/// Starts `argv` for `tern.process.run`; its result goes to `cb`, or to
/// awaitable `id` without one.
#[cfg(hosts)]
fn run(
	state: &Rc<State>,
	argv: &[String],
	opts: Option<&Table>,
	id: u64,
	cb: Option<Function>,
) -> mlua::Result<()> {
	use tokio::{io::AsyncWriteExt as _, time::Instant};

	#[cfg(unix)]
	use crate::vm::children::Running;
	use crate::vm::children::read;

	/// Most bytes a callback gets of each stream.
	const CAP: usize = 16 << 20;

	const CALL: &str = "tern.process.run";
	let cmd = command(state, CALL, argv, opts)?;
	let (stdin, timeout) = match opts {
		None => (None, None),
		Some(opts) => (
			opts
				.get::<Option<mlua::LuaString>>("stdin")?
				.map(|s| s.as_bytes().to_vec()),
			super::timeout(opts)?,
		),
	};
	let mut child = start(cmd, CALL)?;
	let pid = child.id().unwrap_or_default();
	let input = child.stdin.take();
	let mut out = child.stdout.take();
	let mut err = child.stderr.take();
	let deadline = timeout.map(|timeout| Instant::now() + timeout);
	let (children, origin) = state.children();
	#[cfg(unix)]
	let stopped = children.watch(pid);

	stencil_os::io(Qos::User).spawn(async move {
		let (mut out_seen, mut err_seen) = (Capture::new(CAP), Capture::new(CAP));
		let drive = async {
			let write = async move {
				if let Some(mut input) = input {
					let _ = input.write_all(&stdin.unwrap_or_default()).await;
				}
			};
			let wait = async {
				let result = match deadline {
					Some(at) => {
						if let Ok(result) = tokio::time::timeout_at(at, child.wait()).await {
							result
						} else {
							let _ = child.kill().await;
							let _ = child.wait().await;
							return (-1, true);
						}
					},
					None => child.wait().await,
				};
				(result.ok().and_then(|status| status.code()).unwrap_or(-1), false)
			};
			let complete = async {
				tokio::join!(read(out.as_mut(), &mut out_seen), read(err.as_mut(), &mut err_seen), wait)
			};
			tokio::pin!(complete);
			// Cancel pending stdin writes once the child exits and both outputs
			// are drained.
			let ((), (), ended) = tokio::select! {
				() = write => complete.await,
				result = &mut complete => result,
			};
			ended
		};
		#[cfg(unix)]
		let ended = tokio::select! {
			biased;
			Ok(reply) = stopped => Err(reply),
			ended = drive => Ok(ended),
		};
		#[cfg(unix)]
		let (status, timed_out) = match ended {
			Ok(ended) => ended,
			Err(reply) => {
				let _ = reply.send(Running {
					pid,
					stdout: out.and_then(|pipe| pipe.into_owned_fd().ok()),
					stderr: err.and_then(|pipe| pipe.into_owned_fd().ok()),
					timeout: deadline.map(|at| at.saturating_duration_since(Instant::now())),
					stdout_tail: out_seen.tail(),
					stderr_tail: err_seen.tail(),
				});
				// The image the handover `exec`s reaps it: dropped, the child
				// would be tokio's orphan, which it reaps first.
				std::mem::forget(child);
				return;
			},
		};
		#[cfg(not(unix))]
		let (status, timed_out) = drive.await;
		let exit = Exit { pid, status, stdout: out_seen, stderr: err_seen, timed_out };
		children.finish(origin, id, exit, Finished::process);
	});
	// Only the VM's thread drains `finished`, so registering after the spawn
	// cannot miss the outcome.
	if let Some(cb) = cb {
		state
			.callbacks
			.borrow_mut()
			.insert(id, (cb, state.callback_scope.get()));
	}
	Ok(())
}

/// A child of `tern.process.spawn` as its VM keeps it until its end
/// arrives ([`ended`]).
#[cfg(hosts)]
pub struct Spawned {
	/// `opts.stdout`.
	stdout: Option<Function>,
	/// `opts.stderr`.
	stderr: Option<Function>,
	/// `opts.exit`.
	exit:   Option<Function>,
	/// The owner's policy scope when it was spawned.
	scope:  u64,
	/// Queues bytes for its stdin until `close_stdin`; dropped, its writer
	/// writes what was queued and closes stdin.
	stdin:  Option<flume::Sender<Vec<u8>>>,
}

/// What `tern.process.spawn` returns.
#[cfg(hosts)]
struct Child {
	/// The child's id in its VM ([`State::spawned`]).
	id:      u64,
	/// Its process id.
	pid:     u32,
	/// The VM's state (gone once the VM is).
	state:   Weak<State>,
	/// Asks the child's watcher to signal it; fails once the child ended.
	signals: flume::Sender<Signal>,
}

#[cfg(hosts)]
impl UserData for Child {
	fn add_fields<F: UserDataFields<Self>>(fields: &mut F) {
		fields.add_field_method_get("pid", |_, child| Ok(child.pid));
	}

	fn add_methods<M: UserDataMethods<Self>>(methods: &mut M) {
		methods.add_method("write", |_, child, data: mlua::LuaString| {
			let closed = || mlua::Error::runtime(stencil_i18n::tr!("process.stdin_closed"));
			let state = child.state.upgrade().ok_or_else(closed)?;
			let spawned = state.spawned.borrow();
			let stdin = spawned
				.get(&child.id)
				.and_then(|spawned| spawned.stdin.as_ref())
				.ok_or_else(closed)?;
			// Fails once the child ended or a write to it failed: its writer is
			// gone.
			stdin.send(data.as_bytes().to_vec()).map_err(|_| closed())
		});
		methods.add_method("close_stdin", |_, child, ()| {
			if let Some(state) = child.state.upgrade() {
				state
					.spawned
					.borrow_mut()
					.entry(child.id)
					.and_modify(|spawned| spawned.stdin = None);
			}
			Ok(())
		});
		methods.add_method("kill", |_, child, signal: Option<String>| {
			let signal = match signal.as_deref() {
				None | Some("terminate") => Signal::Terminate,
				Some("interrupt") => Signal::Interrupt,
				Some("kill") => Signal::Kill,
				Some(other) => {
					return Err(mlua::Error::runtime(stencil_i18n::tr!(
						"process.kill_signal",
						signal = format!("{other:?}")
					)));
				},
			};
			// Fails once the child ended and its watcher let go: no effect then.
			let _ = child.signals.send(signal);
			Ok(())
		});
	}
}

/// What `child:kill` sends.
#[cfg(hosts)]
#[derive(Clone, Copy, Debug)]
enum Signal {
	/// SIGTERM: asks the child to end.
	Terminate,
	/// SIGINT: ⌃C.
	Interrupt,
	/// SIGKILL: cannot be refused.
	Kill,
}

#[cfg(hosts)]
impl Signal {
	/// Sends it to `child` unless tokio reaped it already.
	#[cfg(unix)]
	fn raise(self, child: &mut tokio::process::Child) {
		let number = match self {
			Self::Terminate => libc::SIGTERM,
			Self::Interrupt => libc::SIGINT,
			Self::Kill => {
				// Fails once it was reaped: nothing to end then.
				let _ = child.start_kill();
				return;
			},
		};
		let Some(pid) = child.id().and_then(|pid| libc::pid_t::try_from(pid).ok()) else {
			return;
		};
		// SAFETY: tokio keeps `id` only until it reaps the child, so `pid` is
		// still this process's child and names no other process.
		unsafe { libc::kill(pid, number) };
	}

	/// Ends `child`: Windows has no signals to ask it with.
	#[cfg(not(unix))]
	fn raise(self, child: &mut tokio::process::Child) {
		match self {
			Self::Terminate | Self::Interrupt | Self::Kill => {
				// Fails once it was reaped: nothing to end then.
				let _ = child.start_kill();
			},
		}
	}
}

/// How a spawned child's output is cut for its callbacks (`opts.split`).
#[cfg(hosts)]
#[derive(Clone, Copy, Debug)]
enum Split {
	/// Complete lines without their line ends, then the unterminated rest.
	Lines,
	/// The bytes of each read.
	Chunks,
}

/// One output stream of a spawned child.
#[cfg(hosts)]
#[derive(Clone, Copy, Debug)]
enum Stream {
	/// Standard output, for `opts.stdout`.
	Stdout,
	/// Standard error, for `opts.stderr`.
	Stderr,
}

/// Pieces of one stream of a spawned child on their way to its VM.
#[cfg(hosts)]
pub struct Output {
	/// The stream they came on.
	stream: Stream,
	/// The pieces, in order.
	pieces: Vec<Vec<u8>>,
	/// Their share of the child's backlog, until they are dropped.
	_held:  Held,
}

/// Where one stream of a spawned child goes: the callback of the VM that
/// spawned it, through the plugin's children.
#[cfg(hosts)]
struct Outlet {
	/// The plugin's children.
	children: Children,
	/// The serial of the VM that spawned the child.
	origin:   u64,
	/// The child's id in that VM.
	id:       u64,
	/// The stream.
	stream:   Stream,
	/// How it is cut.
	split:    Split,
	/// Whether a callback takes it; without one only its tail is kept.
	wanted:   bool,
	/// The child's backlog, which both its streams share.
	backlog:  Arc<Backlog>,
}

#[cfg(hosts)]
impl Outlet {
	/// Reads `pipe` to its end into `seen`, handing the callback what it
	/// read as it comes.
	async fn drain(
		&self,
		pipe: Option<&mut (impl tokio::io::AsyncRead + Unpin + Send)>,
		seen: &mut Capture,
	) {
		use tokio::io::AsyncReadExt as _;

		let Some(pipe) = pipe else {
			return;
		};
		let mut buf = vec![0; READ];
		let mut lines = Lines::new(LINE);
		while let Ok(n @ 1..) = pipe.read(&mut buf).await {
			let bytes = &buf[..n];
			seen.push(bytes);
			if !self.wanted {
				continue;
			}
			let mut pieces = Vec::new();
			match self.split {
				Split::Lines => lines.push(bytes, &mut pieces),
				Split::Chunks => pieces.push(bytes.to_vec()),
			}
			self.send(pieces).await;
		}
		if self.wanted {
			let mut pieces = Vec::new();
			lines.end(&mut pieces);
			self.send(pieces).await;
		}
	}

	/// Hands `pieces` to the VM in order, in batches that fit the backlog
	/// (a piece larger than it alone).
	async fn send(&self, pieces: Vec<Vec<u8>>) {
		let mut batch = Vec::new();
		let mut cost = 0;
		for piece in pieces {
			let more = piece.len() + PIECE;
			if !batch.is_empty() && cost + more > BACKLOG {
				self
					.post(std::mem::take(&mut batch), std::mem::take(&mut cost))
					.await;
			}
			cost += more;
			batch.push(piece);
		}
		if !batch.is_empty() {
			self.post(batch, cost).await;
		}
	}

	/// Waits for room in the backlog, then queues `pieces` (counting `cost`)
	/// for the VM; they are dropped when the VM is gone.
	async fn post(&self, pieces: Vec<Vec<u8>>, cost: usize) {
		let held = self.backlog.reserve(cost).await;
		let output = Output { stream: self.stream, pieces, _held: held };
		self
			.children
			.deliver(self.origin, Finished::output(self.id, output));
	}
}

/// Cuts a stream into lines without their `\n` or `\r\n`; a line longer
/// than `most` bytes comes in pieces of `most`, then its rest.
#[cfg(hosts)]
struct Lines {
	/// Longest piece.
	most: usize,
	/// The line read so far.
	line: Vec<u8>,
	/// Whether pieces of the current line went out already.
	cut:  bool,
}

#[cfg(hosts)]
impl Lines {
	/// Lines cut at `most` bytes.
	const fn new(most: usize) -> Self {
		Self { most, line: Vec::new(), cut: false }
	}

	/// Adds `bytes`, the next the stream gave, to `pieces`: the lines they
	/// end and the pieces of a line that grew past `most`.
	fn push(&mut self, mut bytes: &[u8], pieces: &mut Vec<Vec<u8>>) {
		while let Some(end) = bytes.iter().position(|&b| b == b'\n') {
			self.line.extend_from_slice(&bytes[..end]);
			bytes = &bytes[end + 1..];
			if self.line.last() == Some(&b'\r') {
				self.line.pop();
			}
			self.cut_long(pieces);
			// A `\r` left after the last piece ended the line with its `\n`.
			if !(self.cut && self.line.is_empty()) {
				pieces.push(std::mem::take(&mut self.line));
			}
			self.cut = false;
		}
		self.line.extend_from_slice(bytes);
		self.cut_long(pieces);
	}

	/// Adds the unterminated rest to `pieces`, at the stream's end.
	fn end(&mut self, pieces: &mut Vec<Vec<u8>>) {
		if !self.line.is_empty() {
			pieces.push(std::mem::take(&mut self.line));
		}
	}

	/// Moves the first `most` bytes of the line to `pieces` while it is
	/// longer.
	fn cut_long(&mut self, pieces: &mut Vec<Vec<u8>>) {
		while self.line.len() > self.most {
			let rest = self.line.split_off(self.most);
			pieces.push(std::mem::replace(&mut self.line, rest));
			self.cut = true;
		}
	}
}

/// Starts `argv` for `tern.process.spawn` and returns its handle.
#[cfg(hosts)]
fn spawn(
	lua: &Lua,
	state: &Rc<State>,
	argv: &[String],
	opts: Option<&Table>,
) -> mlua::Result<AnyUserData> {
	#[cfg(unix)]
	use crate::vm::children::Running;

	const CALL: &str = "tern.process.spawn";
	let mut split = Split::Lines;
	let (mut stdout, mut stderr, mut exit) = (None, None, None);
	if let Some(opts) = opts {
		split = match opts.get::<Option<String>>("split")?.as_deref() {
			None | Some("lines") => Split::Lines,
			Some("chunks") => Split::Chunks,
			Some(other) => {
				return Err(mlua::Error::runtime(stencil_i18n::tr!(
					"process.split",
					call = CALL,
					mode = format!("{other:?}")
				)));
			},
		};
		stdout = opts.get::<Option<Function>>("stdout")?;
		stderr = opts.get::<Option<Function>>("stderr")?;
		exit = opts.get::<Option<Function>>("exit")?;
	}
	let mut child = start(command(state, CALL, argv, opts)?, CALL)?;
	let pid = child.id().unwrap_or_default();
	let input = child.stdin.take();
	let mut out = child.stdout.take();
	let mut err = child.stderr.take();
	let id = state.id();
	let (children, origin) = state.children();
	#[cfg(unix)]
	let stopped = children.watch(pid);
	let (stdin, queue) = flume::unbounded::<Vec<u8>>();
	let (signals, signalled) = flume::unbounded::<Signal>();
	let backlog = Arc::new(Backlog::default());
	let outlet = |stream, wanted| Outlet {
		children: children.clone(),
		origin,
		id,
		stream,
		split,
		wanted,
		backlog: Arc::clone(&backlog),
	};
	let to_out = outlet(Stream::Stdout, stdout.is_some());
	let to_err = outlet(Stream::Stderr, stderr.is_some());

	stencil_os::io(Qos::User).spawn(async move {
		// Tails only: the callbacks took the rest.
		let (mut out_seen, mut err_seen) = (Capture::new(0), Capture::new(0));
		let drive = async {
			let write = async move {
				if let Some(input) = input {
					// Until `close_stdin` or the VM's end, or a write fails.
					let _ =
						stencil_os::process::write_queued(input, queue, |data| Some(data.as_slice()))
							.await;
				}
			};
			let wait = async {
				loop {
					tokio::select! {
						status = child.wait() => {
							break status.ok().and_then(|status| status.code()).unwrap_or(-1);
						},
						Ok(signal) = signalled.recv_async() => signal.raise(&mut child),
					}
				}
			};
			let complete = async {
				tokio::join!(
					to_out.drain(out.as_mut(), &mut out_seen),
					to_err.drain(err.as_mut(), &mut err_seen),
					wait,
				)
			};
			tokio::pin!(complete);
			// Stdin closes once the child exited and both outputs are drained.
			let ((), (), status) = tokio::select! {
				() = write => complete.await,
				result = &mut complete => result,
			};
			status
		};
		#[cfg(unix)]
		let ended = tokio::select! {
			biased;
			Ok(reply) = stopped => Err(reply),
			status = drive => Ok(status),
		};
		#[cfg(unix)]
		let status = match ended {
			Ok(status) => status,
			Err(reply) => {
				let _ = reply.send(Running {
					pid,
					stdout: out.and_then(|pipe| pipe.into_owned_fd().ok()),
					stderr: err.and_then(|pipe| pipe.into_owned_fd().ok()),
					timeout: None,
					stdout_tail: out_seen.tail(),
					stderr_tail: err_seen.tail(),
				});
				// The image the handover `exec`s reaps it.
				std::mem::forget(child);
				return;
			},
		};
		#[cfg(not(unix))]
		let status = drive.await;
		let exit = Exit { pid, status, stdout: out_seen, stderr: err_seen, timed_out: false };
		children.finish(origin, id, exit, Finished::spawned);
	});
	// Only the VM's thread drains `finished`, so registering after the spawn
	// cannot miss the output.
	let scope = state.callback_scope.get();
	state.spawned.borrow_mut().insert(id, Spawned {
		stdout,
		stderr,
		exit,
		scope,
		stdin: Some(stdin),
	});
	lua.create_userdata(Child { id, pid, state: Rc::downgrade(state), signals })
}

/// Readies the callback of spawned child `id` for `output`, one call per
/// piece, each due at `at`; none once the child's end arrived.
#[cfg(hosts)]
pub(super) fn output(
	lua: &Lua,
	state: &State,
	id: u64,
	at: Instant,
	output: &Output,
	ready: &mut Vec<(Instant, Ready)>,
) {
	let spawned = state.spawned.borrow();
	let Some(child) = spawned.get(&id) else {
		return;
	};
	let func = match output.stream {
		Stream::Stdout => &child.stdout,
		Stream::Stderr => &child.stderr,
	};
	let Some(func) = func else {
		return;
	};
	for piece in &output.pieces {
		match lua.create_string(piece) {
			Ok(data) => ready.push((at, Ready {
				hook:  HOOK,
				scope: child.scope,
				func:  func.clone(),
				args:  vec![Value::String(data)],
			})),
			Err(error) => {
				tracing::warn!(plugin = state.id, %error, "cannot hand a child's output to Lua");
				return;
			},
		}
	}
}

/// Spawned child `id` ended with `exit`: forgets its callbacks and stdin;
/// its `exit` callback, ready with `{pid, status, stderr}`.
#[cfg(hosts)]
pub(super) fn ended(lua: &Lua, state: &State, id: u64, exit: &Exit) -> Option<Ready> {
	let child = state.spawned.borrow_mut().remove(&id)?;
	let func = child.exit?;
	match exit_table(lua, exit, child.stderr.is_none()) {
		Ok(t) => Some(Ready { hook: HOOK, scope: child.scope, func, args: vec![Value::Table(t)] }),
		Err(error) => {
			tracing::warn!(plugin = state.id, %error, "cannot hand a child's end to Lua");
			None
		},
	}
}

/// The `exit` callback's argument: `{pid, status, stderr}`, `stderr` the
/// tail of the child's standard error when `tail`, else empty.
#[cfg(hosts)]
fn exit_table(lua: &Lua, exit: &Exit, tail: bool) -> mlua::Result<Table> {
	let t = lua.create_table()?;
	t.set("pid", exit.pid)?;
	t.set("status", exit.status)?;
	let stderr = if tail { exit.stderr.tail() } else { Vec::new() };
	t.set("stderr", lua.create_string(stderr)?)?;
	Ok(t)
}

#[cfg(all(test, hosts))]
mod tests {
	use super::*;

	/// The lines `reads` make, cut at `most`.
	fn lines(most: usize, reads: &[&str]) -> Vec<String> {
		let mut lines = Lines::new(most);
		let mut pieces = Vec::new();
		for read in reads {
			lines.push(read.as_bytes(), &mut pieces);
		}
		lines.end(&mut pieces);
		pieces
			.into_iter()
			.map(|piece| String::from_utf8(piece).unwrap())
			.collect()
	}

	#[test]
	fn line_ends_go_across_reads_and_the_unterminated_rest_comes_last() {
		assert_eq!(lines(16, &["a\r", "\nb\n", "\n", "c\rd\r"]), ["a", "b", "", "c\rd\r"]);
		assert!(lines(16, &["", ""]).is_empty());
	}

	#[test]
	fn a_long_line_comes_in_pieces_without_an_empty_end() {
		assert_eq!(lines(4, &["abcdefghij\n"]), ["abcd", "efgh", "ij"]);
		assert_eq!(lines(4, &["abcd\n", "abcd\r", "\n", "x"]), ["abcd", "abcd", "x"]);
		assert_eq!(lines(4, &["abcdefgh", "\r\n\n"]), ["abcd", "efgh", ""]);
	}
}
