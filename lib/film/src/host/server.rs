//! A loopback fixture server. The worker handles I/O, including pacing an
//! event stream while the script drives its app. Dynamic handlers run only
//! when Lua pumps them; a static page needs no Lua callbacks.

use std::{
	io::{self, BufRead, BufReader, Read, Write},
	net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream},
	sync::{
		Arc,
		atomic::{AtomicBool, Ordering},
	},
	thread::JoinHandle,
	time::Duration,
};

use flume::{Receiver, Sender};
use mlua::{
	Error, Function, Lua, LuaString, Table, UserData, UserDataFields, UserDataMethods, Value,
};
use stencil_thread::{Builder, Qos};

const MAX_HEADER: usize = 32 * 1024;
const MAX_BODY: usize = 16 * 1024 * 1024;
const TIMEOUT: Duration = Duration::from_secs(5);

struct Request {
	method: String,
	url:    String,
	body:   Vec<u8>,
}
struct Reply {
	status: u16,
	kind:   String,
	chunks: Vec<Vec<u8>>,
	pace:   Duration,
}
struct Pending {
	request: Request,
	reply:   Sender<Reply>,
}

fn invalid() -> io::Error {
	io::Error::other("invalid loopback HTTP request")
}

fn read(stream: &mut TcpStream) -> io::Result<Request> {
	let mut input = BufReader::new(stream);
	let mut head = Vec::new();
	loop {
		let left = MAX_HEADER - head.len();
		if input
			.by_ref()
			.take(left as u64)
			.read_until(b'\n', &mut head)?
			== 0
		{
			return Err(invalid());
		}
		if head.ends_with(b"\r\n\r\n") {
			break;
		}
	}
	let mut headers = [httparse::EMPTY_HEADER; 80];
	let mut req = httparse::Request::new(&mut headers);
	if req.parse(&head).map_err(|_| invalid())?.is_partial() {
		return Err(invalid());
	}
	let mut length = 0;
	let mut chunked = false;
	for h in req.headers {
		if h.name.eq_ignore_ascii_case("content-length") {
			length = str::from_utf8(h.value)
				.ok()
				.and_then(|v| v.parse::<usize>().ok())
				.filter(|n| *n <= MAX_BODY)
				.ok_or_else(invalid)?;
		} else if h.name.eq_ignore_ascii_case("transfer-encoding") {
			if !h.value.eq_ignore_ascii_case(b"chunked") {
				return Err(invalid());
			}
			chunked = true;
		}
	}
	let mut body = Vec::new();
	if chunked {
		let mut line = Vec::new();
		loop {
			line.clear();
			input.by_ref().take(1024).read_until(b'\n', &mut line)?;
			let httparse::Status::Complete((_, n)) =
				httparse::parse_chunk_size(&line).map_err(|_| invalid())?
			else {
				return Err(invalid());
			};
			if n == 0 {
				break;
			}
			if n > (MAX_BODY - body.len()) as u64 {
				return Err(invalid());
			}
			let start = body.len();
			body.resize(start + n as usize, 0);
			input.read_exact(&mut body[start..])?;
			let mut crlf = [0; 2];
			input.read_exact(&mut crlf)?;
			if crlf != *b"\r\n" {
				return Err(invalid());
			}
		}
	} else {
		body.resize(length, 0);
		input.read_exact(&mut body)?;
	}
	Ok(Request {
		method: req.method.ok_or_else(invalid)?.into(),
		url: req.path.ok_or_else(invalid)?.into(),
		body,
	})
}

impl Reply {
	fn write(&self, stream: &mut TcpStream, done: &AtomicBool) -> io::Result<()> {
		let length = self.chunks.iter().map(Vec::len).sum::<usize>();
		write!(
			stream,
			"HTTP/1.1 {} {}\r\nContent-Type: {}\r\nContent-Length: {length}\r\nCache-Control: \
			 no-store\r\nConnection: close\r\n\r\n",
			self.status,
			if self.status == 200 { "OK" } else { "Error" },
			self.kind
		)?;
		for (i, chunk) in self.chunks.iter().enumerate() {
			if done.load(Ordering::Relaxed) {
				break;
			}
			if i > 0 && !self.pace.is_zero() {
				std::thread::sleep(self.pace);
			}
			stream.write_all(chunk)?;
		}
		Ok(())
	}
}

struct Server {
	addr:    SocketAddr,
	done:    Arc<AtomicBool>,
	worker:  Option<JoinHandle<()>>,
	dynamic: Option<(Function, Receiver<Pending>)>,
}

impl Server {
	fn start(_: &Lua, (port, handler): (u16, Value)) -> mlua::Result<Self> {
		let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, port)).map_err(Error::external)?;
		let addr = listener.local_addr().map_err(Error::external)?;
		let (tx, rx) = flume::bounded(0);
		let (page, dynamic) = match handler {
			Value::String(s) => (
				Some(Reply {
					status: 200,
					kind:   "text/html; charset=utf-8".into(),
					chunks: vec![s.as_bytes().to_vec()],
					pace:   Duration::ZERO,
				}),
				None,
			),
			Value::Function(f) => (None, Some((f, rx))),
			_ => return Err(Error::runtime("serve expects an HTML page or request function")),
		};
		let done = Arc::new(AtomicBool::new(false));
		let quit = done.clone();
		let worker = Builder::new("film-fixture", Qos::User)
			.spawn(move || {
				while let Ok((mut stream, _)) = listener.accept() {
					if quit.load(Ordering::Relaxed) {
						break;
					}
					let _ = stream.set_read_timeout(Some(TIMEOUT));
					let _ = stream.set_write_timeout(Some(TIMEOUT));
					let _ = stream.set_nodelay(true);
					let Ok(request) = read(&mut stream) else {
						continue;
					};
					if let Some(page) = &page {
						let _ = page.write(&mut stream, &quit);
					} else {
						let (reply, answers) = flume::bounded(1);
						if tx.send(Pending { request, reply }).is_err() {
							break;
						}
						if let Ok(answer) = answers.recv() {
							let _ = answer.write(&mut stream, &quit);
						}
					}
				}
			})
			.map_err(Error::external)?;
		Ok(Self { addr, done, worker: Some(worker), dynamic })
	}

	fn close(&mut self) {
		if let Some(worker) = self.worker.take() {
			self.done.store(true, Ordering::Relaxed);
			self.dynamic = None;
			// Wake a blocked accept, or let a finite read/write finish.
			let _ = TcpStream::connect_timeout(&self.addr, Duration::from_millis(100));
			let _ = worker.join();
		}
	}

	fn pump(&self, lua: &Lua, millis: Option<u64>) -> mlua::Result<bool> {
		let (handler, rx) = self
			.dynamic
			.as_ref()
			.ok_or_else(|| Error::runtime("no dynamic fixture server"))?;
		let pending = match rx.recv_timeout(Duration::from_millis(millis.unwrap_or(0))) {
			Ok(req) => req,
			Err(flume::RecvTimeoutError::Timeout) => return Ok(false),
			Err(flume::RecvTimeoutError::Disconnected) => {
				return Err(Error::runtime("fixture server stopped"));
			},
		};
		let input = lua.create_table()?;
		input.set("method", pending.request.method)?;
		input.set("url", pending.request.url)?;
		input.set("body", lua.create_string(pending.request.body)?)?;
		let response = handler.call::<Table>(input)?;
		let kind = response
			.get::<Option<String>>("type")?
			.unwrap_or_else(|| "application/json".into());
		if kind.contains(['\n', '\r']) {
			return Err(Error::runtime("invalid response content type"));
		}
		let chunks = if let Some(parts) = response.get::<Option<Vec<LuaString>>>("chunks")? {
			parts.iter().map(|s| s.as_bytes().to_vec()).collect()
		} else {
			vec![response.get::<LuaString>("body")?.as_bytes().to_vec()]
		};
		let pace = response.get::<Option<u64>>("pace")?.unwrap_or(0);
		if pace > 5000 {
			return Err(Error::runtime("fixture pace exceeds five seconds"));
		}
		let answer = Reply {
			status: response.get::<Option<u16>>("status")?.unwrap_or(200),
			kind,
			chunks,
			pace: Duration::from_millis(pace),
		};
		pending
			.reply
			.send(answer)
			.map_err(|_| Error::runtime("fixture request cancelled"))?;
		Ok(true)
	}
}
impl Drop for Server {
	fn drop(&mut self) {
		self.close();
	}
}
impl UserData for Server {
	fn add_fields<F: UserDataFields<Self>>(fields: &mut F) {
		fields.add_field_method_get("port", |_, s| Ok(s.addr.port()));
	}

	fn add_methods<M: UserDataMethods<Self>>(methods: &mut M) {
		methods.add_method_mut("close", |_, s, ()| {
			s.close();
			Ok(())
		});
		methods.add_method("pump", |lua, s, ms| s.pump(lua, ms));
	}
}

pub(super) fn install(lua: &Lua, host: &Table) -> mlua::Result<()> {
	host.set("serve", lua.create_function(Server::start)?)
}
