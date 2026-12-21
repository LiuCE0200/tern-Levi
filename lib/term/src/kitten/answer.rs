//! Answering [`super::Request`]s: reading the kitten's shared memory objects,
//! the ssh data lines, the askpass question asked on the screen, the echo.

use stencil_encoding::base64::{Engine as _, STANDARD};

/// Why a request went unanswered.
#[derive(Debug, thiserror::Error)]
pub(crate) enum KittenError {
	/// The request is not `id=…:pwfile=…:pw=…` in base64 (kitty's wording,
	/// which the bootstrap prints).
	#[error("{}", stencil_i18n::tr!("kitten_answer.invalid_ssh_data_request_message"))]
	Malformed,
	/// The object is not one a kitten names.
	#[cfg(unix)]
	#[error("{}", stencil_i18n::tr!("kitten_answer.not_a_kitten_object_0", detail = .0.as_str()))]
	Name(String),
	/// The object cannot be opened or mapped.
	#[error("{}", stencil_i18n::tr!("kitten_answer.cannot_open_name_source", name = name.as_str(), source = source.to_string()))]
	Open {
		/// The object.
		name:   String,
		/// What the system said.
		source: std::io::Error,
	},
	/// Someone else owns the object.
	#[cfg(unix)]
	#[error("{}", stencil_i18n::tr!("kitten_answer.incorrect_owner_on_the_data"))]
	Owner,
	/// The object is open to others.
	#[cfg(unix)]
	#[error("{}", stencil_i18n::tr!("kitten_answer.incorrect_permissions_on_the_data_0_o", detail = format!("{:o}", .0)))]
	Mode(u32),
	/// The object is smaller than the size it gives, or the answer does not
	/// fit in it.
	#[cfg(unix)]
	#[error("{}", stencil_i18n::tr!("kitten_answer.the_data_does_not_fit_its_object"))]
	Size,
	/// The data is not the JSON the kitten writes.
	#[error("{}", stencil_i18n::tr!("kitten_answer.unreadable_data_0", detail = .0.to_string()))]
	Json(#[from] serde_json::Error),
	/// The JSON lacks a field the kitten writes.
	#[cfg(unix)]
	#[error("{}", stencil_i18n::tr!("kitten_answer.the_data_has_no_0", detail = *.0))]
	Field(&'static str),
	/// The password is not the object's.
	#[cfg(unix)]
	#[error("{}", stencil_i18n::tr!("kitten_answer.incorrect_password"))]
	Password,
}

/// What to type back for an `@kitty-ssh` request carrying `payload`:
/// `KITTY_DATA_START`, then `OK` and the base64 tarball in lines of 254 bytes
/// up to `KITTY_DATA_END`, or one line saying what was wrong, which the
/// bootstrap script prints as it gives up.
pub(crate) fn ssh_data(payload: &[u8]) -> Vec<u8> {
	/// Bytes per line: macOS queues at most 255 bytes of canonical input.
	const LINE: usize = 254;

	// The leading newline ends whatever the script has read so far.
	let mut out = b"\nKITTY_DATA_START\n".to_vec();
	match tarball(payload) {
		Ok(data) => {
			out.reserve(data.len() + data.len() / LINE + 32);
			out.extend_from_slice(b"OK\n");
			for line in data.as_bytes().chunks(LINE) {
				out.extend_from_slice(line);
				out.push(b'\n');
			}
			out.extend_from_slice(b"KITTY_DATA_END\n");
		},
		Err(error) => {
			tracing::warn!(%error, "kitten ssh data request refused");
			// As kitty sends it: letters, digits and spaces, each run of
			// anything else one `_`.
			let mut line = String::new();
			for ch in error.to_string().chars() {
				if ch.is_ascii_alphanumeric() || ch == ' ' {
					line.push(ch);
				} else if !line.ends_with('_') {
					line.push('_');
				}
			}
			out.extend_from_slice(line.as_bytes());
			out.push(b'\n');
		},
	}
	out
}

/// The base64 tarball the `@kitty-ssh` request `payload` names, once its
/// password matched; its object is gone afterwards.
fn tarball(payload: &[u8]) -> Result<String, KittenError> {
	let text = STANDARD
		.decode(payload)
		.ok()
		.and_then(|bytes| String::from_utf8(bytes).ok())
		.ok_or(KittenError::Malformed)?;
	let (mut file, mut password) = (None, None);
	for field in text.split(':') {
		match field.split_once('=') {
			Some(("pwfile", value)) => file = Some(value),
			Some(("pw", value)) => password = Some(value),
			// The request id: see the module docs.
			Some(("id", _)) => {},
			_ => return Err(KittenError::Malformed),
		}
	}
	let (Some(file), Some(password)) = (file, password) else {
		return Err(KittenError::Malformed);
	};
	read_tarball(file, password)
}

/// The tarball in data object `file`, if `password` is its password; the
/// object is unlinked then.
#[cfg(unix)]
fn read_tarball(file: &str, password: &str) -> Result<String, KittenError> {
	let object = Object::open(file, "kssh-", false)?;
	let data: serde_json::Value = serde_json::from_slice(object.read_with_size(0)?)?;
	if data["pw"].as_str() != Some(password) {
		return Err(KittenError::Password);
	}
	let tarball = data["tarfile"]
		.as_str()
		.ok_or(KittenError::Field("tarfile"))?
		.to_owned();
	object.unlink();
	Ok(tarball)
}

/// There are no POSIX shared memory objects to read here.
#[cfg(not(unix))]
fn read_tarball(file: &str, _password: &str) -> Result<String, KittenError> {
	Err(KittenError::Open {
		name:   file.to_owned(),
		source: std::io::ErrorKind::Unsupported.into(),
	})
}

/// The digits an `@kitty-echo` request carrying `payload` asks to have typed
/// back; `None` for anything but digits, as in kitty.
pub(crate) fn echo(payload: &[u8]) -> Option<Vec<u8>> {
	let digits = STANDARD.decode(payload).ok()?;
	(!digits.is_empty() && digits.iter().all(u8::is_ascii_digit)).then_some(digits)
}

#[cfg(unix)]
pub(crate) use self::ask::{Ask, Outcome};

/// The askpass question, asked on the screen.
#[cfg(unix)]
mod ask {
	use std::fmt;

	use super::{KittenError, Object};

	/// How a question asked on the screen ended.
	#[derive(Clone, Copy, Debug, PartialEq, Eq)]
	pub(crate) enum Outcome {
		/// Return was pressed.
		Answered,
		/// ^C was pressed: the question is answered empty (or no), and the
		/// program gets the ^C.
		Interrupted,
	}

	/// Where typed input is in an escape sequence, which a question ignores
	/// (arrows, mouse and focus reports, bracketed paste marks).
	#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
	enum Escape {
		/// Not in one.
		#[default]
		None,
		/// After `ESC`.
		Esc,
		/// In a CSI sequence, until its final byte.
		Csi,
		/// After `ESC O`: one more byte.
		Ss3,
	}

	/// A question from the kitten's askpass, asked on the screen: the
	/// terminal shows [`Ask::open`]'s text, hands what is typed to
	/// [`Ask::input`] instead of the program, and writes the answer to the
	/// question's object with [`Ask::finish`], which the askpass polls.
	pub(crate) struct Ask {
		/// The question's object, which the answer goes back into.
		object:  Object,
		/// A yes or no question (ssh's `SSH_ASKPASS_PROMPT=confirm`).
		confirm: bool,
		/// What is typed stays off the screen (passwords, passphrases).
		hidden:  bool,
		/// What was typed.
		typed:   Vec<u8>,
		/// Escape sequence state across calls.
		escape:  Escape,
	}

	impl fmt::Debug for Ask {
		fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
			f.debug_struct("Ask")
				.field("confirm", &self.confirm)
				.field("hidden", &self.hidden)
				.finish_non_exhaustive()
		}
	}

	impl Ask {
		/// Opens the question in object `name` (an `@kitty-ask` payload),
		/// with the text that shows it: on a line of its own unless
		/// `line_start`, the message as ssh wrote it without control
		/// characters, ` [y/N]` for a yes or no question.
		///
		/// # Errors
		/// When the object is not a kitten's question ([`Object::open`]) or
		/// does not hold one.
		pub(crate) fn open(name: &[u8], line_start: bool) -> Result<(Self, Vec<u8>), KittenError> {
			let name = std::str::from_utf8(name).map_err(|_| KittenError::Malformed)?;
			let object = Object::open(name, "askpass-", true)?;
			// Byte 0 is the answered flag; the question follows it.
			let question: serde_json::Value = serde_json::from_slice(object.read_with_size(1)?)?;
			let message = question["message"]
				.as_str()
				.ok_or(KittenError::Field("message"))?;
			let confirm = question["type"] == "confirm";
			let mut text = Vec::new();
			if !line_start {
				text.extend_from_slice(b"\r\n");
			}
			for ch in message.trim_end_matches('\n').chars() {
				match ch {
					'\n' => text.extend_from_slice(b"\r\n"),
					ch if ch.is_control() => {},
					ch => text.extend_from_slice(ch.encode_utf8(&mut [0; 4]).as_bytes()),
				}
			}
			if confirm {
				text.extend_from_slice(b" [y/N]");
			}
			if text.last() != Some(&b' ') {
				text.push(b' ');
			}
			let ask = Self {
				object,
				confirm,
				hidden: question["is_password"] == true && !confirm,
				typed: Vec::new(),
				escape: Escape::None,
			};
			Ok((ask, text))
		}

		/// Whether what is typed stays off the screen (a password or
		/// passphrase).
		pub(crate) const fn hidden(&self) -> bool {
			self.hidden
		}

		/// Whether the askpass still waits: it removes the object as it
		/// ends, so a question whose object is gone has nobody to answer.
		pub(crate) fn waiting(&self) -> bool {
			self.object.exists()
		}

		/// Takes typed input, adding what it shows to `show` (nothing for a
		/// hidden answer); the outcome once Return or ^C ends the question,
		/// anything typed after them dropped.
		pub(crate) fn input(&mut self, bytes: &[u8], show: &mut Vec<u8>) -> Option<Outcome> {
			for &byte in bytes {
				match self.escape {
					Escape::Esc => {
						self.escape = match byte {
							b'[' => Escape::Csi,
							b'O' => Escape::Ss3,
							_ => Escape::None,
						};
						continue;
					},
					Escape::Csi => {
						if (0x40..=0x7e).contains(&byte) {
							self.escape = Escape::None;
						}
						continue;
					},
					Escape::Ss3 => {
						self.escape = Escape::None;
						continue;
					},
					Escape::None => {},
				}
				match byte {
					0x1b => self.escape = Escape::Esc,
					b'\r' | b'\n' => return Some(Outcome::Answered),
					0x03 => return Some(Outcome::Interrupted),
					// Backspace takes back one character, ^U all of them.
					0x7f | 0x08 => self.erase(1, show),
					0x15 => self.erase(usize::MAX, show),
					0..=0x1f => {},
					_ => {
						self.typed.push(byte);
						if !self.hidden {
							show.push(byte);
						}
					},
				}
			}
			None
		}

		/// Takes back up to `count` typed characters.
		fn erase(&mut self, count: usize, show: &mut Vec<u8>) {
			for _ in 0..count {
				// A character's continuation bytes, then its first.
				while self.typed.pop_if(|b| *b & 0xc0 == 0x80).is_some() {}
				if self.typed.pop().is_none() {
					return;
				}
				if !self.hidden {
					show.extend_from_slice(b"\x08 \x08");
				}
			}
		}

		/// Answers the question: what was typed, `y` or `yes` being a yes,
		/// when [`Outcome::Answered`]; empty (or no) when interrupted. A
		/// failure leaves the askpass waiting and is logged.
		pub(crate) fn finish(mut self, outcome: Outcome) {
			let answered = outcome == Outcome::Answered;
			let json = if self.confirm {
				let text = String::from_utf8_lossy(&self.typed)
					.trim()
					.to_ascii_lowercase();
				serde_json::to_vec(&(answered && matches!(text.as_str(), "y" | "yes")))
			} else if answered {
				serde_json::to_vec(&String::from_utf8_lossy(&self.typed))
			} else {
				serde_json::to_vec("")
			};
			let result = json
				.map_err(KittenError::from)
				.and_then(|json| self.object.answer(&json));
			if let Err(error) = result {
				tracing::warn!(%error, "cannot answer the kitten askpass");
			}
		}
	}

	impl Drop for Ask {
		fn drop(&mut self) {
			// A password should not linger in freed memory.
			self.typed.fill(0);
		}
	}
}

/// A POSIX shared memory object a kitten made, mapped into this process.
#[cfg(unix)]
struct Object {
	/// Its name, as the kitten gave it.
	name: std::ffi::CString,
	/// The mapping.
	map:  std::ptr::NonNull<u8>,
	/// Its length.
	len:  usize,
}

#[cfg(unix)]
impl Object {
	/// Maps object `name`, read-only unless `writable`. The name is used as
	/// given: macOS keeps a leading `/` as part of a name, and kittens write
	/// it with or without one.
	///
	/// # Errors
	/// [`KittenError::Name`] when the name (after one optional `/`) does not
	/// start with `prefix` or holds more than letters, digits, `-` and `_`;
	/// [`KittenError::Open`] when it cannot be opened or mapped;
	/// [`KittenError::Owner`] or [`KittenError::Mode`] when it is someone
	/// else's or open to others (kitten objects are `0600`);
	/// [`KittenError::Size`] when it is empty.
	fn open(name: &str, prefix: &str, writable: bool) -> Result<Self, KittenError> {
		use std::os::{fd::FromRawFd as _, unix::fs::MetadataExt as _};

		let bare = name.strip_prefix('/').unwrap_or(name);
		if !bare.starts_with(prefix)
			|| bare.len() > 250
			|| !bare
				.bytes()
				.all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
		{
			return Err(KittenError::Name(name.to_owned()));
		}
		let cname = std::ffi::CString::new(name).map_err(|_| KittenError::Name(name.to_owned()))?;
		let failed = |source| KittenError::Open { name: bare.to_owned(), source };
		let access = if writable {
			libc::O_RDWR
		} else {
			libc::O_RDONLY
		};
		// SAFETY: shm_open reads the NUL-terminated name and returns a
		// descriptor this function owns. It sets close-on-exec itself, as
		// POSIX has it; macOS refuses `O_CLOEXEC` with EINVAL.
		let fd = unsafe { crate::shm::open(cname.as_ptr(), access, 0) };
		if fd == -1 {
			return Err(failed(std::io::Error::last_os_error()));
		}
		// SAFETY: `fd` is a fresh descriptor nothing else owns.
		let file = unsafe { std::fs::File::from_raw_fd(fd) };
		let meta = file.metadata().map_err(failed)?;
		let (uid, gid) = (stencil_os::user::uid(), stencil_os::user::gid());
		if meta.uid() != uid || meta.gid() != gid {
			return Err(KittenError::Owner);
		}
		if meta.mode() & 0o777 != 0o600 {
			return Err(KittenError::Mode(meta.mode() & 0o777));
		}
		let len = usize::try_from(meta.len()).map_err(|_| KittenError::Size)?;
		if len == 0 {
			return Err(KittenError::Size);
		}
		let protection = libc::PROT_READ | if writable { libc::PROT_WRITE } else { 0 };
		// SAFETY: maps `len` bytes of the open object; the mapping outlives
		// the descriptor and is unmapped once, on drop. (macOS cannot read(2)
		// a shared memory object: it has to be mapped.)
		let map =
			unsafe { libc::mmap(std::ptr::null_mut(), len, protection, libc::MAP_SHARED, fd, 0) };
		if map == libc::MAP_FAILED {
			return Err(failed(std::io::Error::last_os_error()));
		}
		let map = std::ptr::NonNull::new(map.cast::<u8>())
			.ok_or_else(|| failed(std::io::Error::other("null mapping")))?;
		Ok(Self { name: cname, map, len })
	}

	/// The mapped bytes.
	const fn bytes(&self) -> &[u8] {
		// SAFETY: `map` points at `len` mapped, readable bytes for as long as
		// `self` lives.
		unsafe { std::slice::from_raw_parts(self.map.as_ptr(), self.len) }
	}

	/// The data at `at`: a big-endian `u32` size, then that many bytes.
	fn read_with_size(&self, at: usize) -> Result<&[u8], KittenError> {
		let bytes = self.bytes().get(at..).ok_or(KittenError::Size)?;
		let (size, rest) = bytes.split_first_chunk::<4>().ok_or(KittenError::Size)?;
		let size = usize::try_from(u32::from_be_bytes(*size)).map_err(|_| KittenError::Size)?;
		rest.get(..size).ok_or(KittenError::Size)
	}

	/// Writes `json` after the answered flag the way the question sits there,
	/// then raises the flag, which the askpass polls.
	fn answer(&mut self, json: &[u8]) -> Result<(), KittenError> {
		let size = u32::try_from(json.len()).map_err(|_| KittenError::Size)?;
		if 1 + 4 + json.len() > self.len {
			return Err(KittenError::Size);
		}
		// SAFETY: `map` points at `len` mapped bytes, writable since only a
		// question is answered and questions are opened writable; the range
		// was checked.
		let bytes = unsafe { std::slice::from_raw_parts_mut(self.map.as_ptr(), self.len) };
		bytes[1..5].copy_from_slice(&size.to_be_bytes());
		bytes[5..5 + json.len()].copy_from_slice(json);
		std::sync::atomic::fence(std::sync::atomic::Ordering::Release);
		// SAFETY: byte 0 is in the mapping; volatile so the store is neither
		// dropped nor moved before the answer.
		unsafe { self.map.as_ptr().write_volatile(1) };
		Ok(())
	}

	/// Whether the object still exists under its name.
	fn exists(&self) -> bool {
		// SAFETY: shm_open reads the NUL-terminated name; the descriptor is
		// closed at once.
		unsafe {
			let fd = crate::shm::open(self.name.as_ptr(), libc::O_RDONLY, 0);
			if fd == -1 {
				return false;
			}
			libc::close(fd);
		}
		true
	}

	/// Removes the object's name; the mapping stays valid.
	fn unlink(&self) {
		// SAFETY: shm_unlink reads the NUL-terminated name.
		unsafe { crate::shm::unlink(self.name.as_ptr()) };
	}
}

#[cfg(unix)]
impl Drop for Object {
	fn drop(&mut self) {
		// SAFETY: `map` and `len` are the mapping `open` made, unmapped once.
		unsafe { libc::munmap(self.map.as_ptr().cast(), self.len) };
	}
}

// SAFETY: the mapping belongs to the object and is only reached through it.
#[cfg(unix)]
unsafe impl Send for Object {}

/// Shared memory objects as kittens leave them, for tests.
#[cfg(all(test, unix))]
pub(crate) mod fixtures {
	use std::ffi::CString;

	/// Creates object `name` with `mode`, as go-shm does for a kitten:
	/// `json` behind its big-endian size at `at` (1 for a question, after
	/// the answered flag) and `room` spare bytes for an answer.
	pub(crate) fn create(name: &str, at: usize, json: &[u8], room: usize, mode: libc::mode_t) {
		remove(name);
		let cname = CString::new(name).expect("name");
		let len = at + 4 + json.len() + room;
		// macOS declares `shm_open` variadic: its 16-bit `mode_t` must widen.
		#[cfg(target_os = "macos")]
		let mode = libc::c_uint::from(mode);
		// SAFETY: shm_open reads the name; the descriptor, the mapping and
		// the writes stay in this function and its `len` bytes.
		unsafe {
			let fd =
				crate::shm::open(cname.as_ptr(), libc::O_CREAT | libc::O_EXCL | libc::O_RDWR, mode);
			assert!(fd >= 0, "shm_open {name}: {}", std::io::Error::last_os_error());
			assert_eq!(libc::ftruncate(fd, libc::off_t::try_from(len).expect("len")), 0);
			let map = libc::mmap(
				std::ptr::null_mut(),
				len,
				libc::PROT_READ | libc::PROT_WRITE,
				libc::MAP_SHARED,
				fd,
				0,
			);
			assert_ne!(map, libc::MAP_FAILED);
			let bytes = std::slice::from_raw_parts_mut(map.cast::<u8>(), len);
			bytes[..at].fill(0);
			let size = u32::try_from(json.len()).expect("size").to_be_bytes();
			bytes[at..at + 4].copy_from_slice(&size);
			bytes[at + 4..at + 4 + json.len()].copy_from_slice(json);
			libc::munmap(map, len);
			libc::close(fd);
		}
	}

	/// The answered flag of question `name` and the answer's JSON.
	pub(crate) fn answer(name: &str) -> (u8, String) {
		let object = super::Object::open(name, "askpass-", false).expect("question");
		let json = object.read_with_size(1).expect("answer");
		(object.bytes()[0], String::from_utf8_lossy(json).into_owned())
	}

	/// Removes object `name`, as a kitten does when it ends.
	pub(crate) fn remove(name: &str) {
		let cname = CString::new(name).expect("name");
		// SAFETY: shm_unlink reads the name.
		unsafe { crate::shm::unlink(cname.as_ptr()) };
	}
}

#[cfg(all(test, unix))]
mod tests {
	use super::{fixtures, *};

	/// An object name unique to this process, within macOS's 31 bytes.
	fn unique(prefix: &str, tag: &str) -> String {
		format!("{prefix}{tag}{}", std::process::id())
	}

	/// An `@kitty-ssh` payload naming `file` with `password`.
	fn request(file: &str, password: &str) -> Vec<u8> {
		let text = format!("id=1-1:pwfile={file}:pw={password}");
		STANDARD.encode(text).into_bytes()
	}

	/// The lines of an answer to an `@kitty-ssh` request.
	fn lines(answer: &[u8]) -> Vec<String> {
		String::from_utf8_lossy(answer)
			.split('\n')
			.map(str::to_owned)
			.collect()
	}

	#[test]
	fn ssh_data_goes_back_in_short_lines_once_the_password_matches() {
		let file = unique("kssh-", "ok");
		let tarball = "A".repeat(600);
		let json = serde_json::json!({ "pw": "sesame", "tarfile": tarball, "hostname": "box" });
		fixtures::create(&file, 0, json.to_string().as_bytes(), 0, 0o600);

		// A wrong password is refused, and the object stays for the right one.
		let refused = lines(&ssh_data(&request(&file, "guess")));
		assert_eq!(refused[..2], ["", "KITTY_DATA_START"]);
		assert_ne!(refused[2], "OK");

		let answer = lines(&ssh_data(&request(&file, "sesame")));
		let want =
			["", "KITTY_DATA_START", "OK", &tarball[..254], &tarball[254..508], &tarball[508..]]
				.into_iter()
				.chain(["KITTY_DATA_END", ""]);
		assert!(answer.iter().map(String::as_str).eq(want), "{answer:?}");

		// Read once: nothing is left to read again.
		assert_ne!(lines(&ssh_data(&request(&file, "sesame")))[2], "OK");
	}

	#[test]
	fn ssh_data_is_refused_from_objects_no_kitten_made() {
		let open = unique("kssh-", "open");
		let json = br#"{"pw":"pw","tarfile":"VGFy"}"#;
		fixtures::create(&open, 0, json, 0, 0o644);
		let other = unique("askpass-", "x");
		fixtures::create(&other, 0, json, 0, 0o600);
		let garbage = b"not base64!".to_vec();
		for payload in [request(&open, "pw"), request(&other, "pw"), garbage] {
			let answer = lines(&ssh_data(&payload));
			assert_eq!(answer[..2], ["", "KITTY_DATA_START"]);
			assert_ne!(answer[2], "OK", "{answer:?}");
			assert_eq!(answer.len(), 4, "one line says why: {answer:?}");
		}
		fixtures::remove(&open);
		fixtures::remove(&other);
	}

	#[test]
	fn a_password_is_taken_unseen_and_written_back() {
		let file = unique("askpass-", "pw");
		let question = br#"{"message":"can@box's password: ","type":"get_line","is_password":true}"#;
		fixtures::create(&file, 1, question, 32, 0o600);
		let (mut ask, text) = Ask::open(file.as_bytes(), false).expect("question");
		assert_eq!(text, b"\r\ncan@box's password: ");

		let mut show = Vec::new();
		// Backspace takes back whole characters; arrows and paste marks are
		// not typed; the line ends at Return.
		assert_eq!(ask.input("pw\x7fdé\x7f!".as_bytes(), &mut show), None);
		let rest = b"\x1b[A\x1bOB\x1b[200~x\x1b[201~\rdropped";
		assert_eq!(ask.input(rest, &mut show), Some(Outcome::Answered));
		assert!(show.is_empty(), "a password shows nothing: {show:?}");
		ask.finish(Outcome::Answered);
		assert_eq!(fixtures::answer(&file), (1, r#""pd!x""#.to_owned()));
		fixtures::remove(&file);
	}

	#[test]
	fn a_yes_or_no_shows_what_is_typed_and_answers_true_or_false() {
		let file = unique("askpass-", "yn");
		let question = br#"{"message":"Allow use of key?","type":"confirm","is_password":true}"#;
		fixtures::create(&file, 1, question, 32, 0o600);
		let (mut ask, text) = Ask::open(file.as_bytes(), true).expect("question");
		assert_eq!(text, b"Allow use of key? [y/N] ");
		let mut show = Vec::new();
		assert_eq!(ask.input(b"x\x7fYes\r", &mut show), Some(Outcome::Answered));
		assert_eq!(show, b"x\x08 \x08Yes");
		ask.finish(Outcome::Answered);
		assert_eq!(fixtures::answer(&file), (1, "true".to_owned()));

		// ^C answers no, whatever was typed.
		fixtures::create(&file, 1, question, 32, 0o600);
		let (mut ask, _) = Ask::open(file.as_bytes(), true).expect("question");
		assert_eq!(ask.input(b"y\x03", &mut Vec::new()), Some(Outcome::Interrupted));
		ask.finish(Outcome::Interrupted);
		assert_eq!(fixtures::answer(&file), (1, "false".to_owned()));
		fixtures::remove(&file);
	}

	#[test]
	fn only_digits_are_echoed() {
		let encode = |text: &str| STANDARD.encode(text).into_bytes();
		assert_eq!(echo(&encode("1234567")), Some(b"1234567".to_vec()));
		assert_eq!(echo(&encode("12\r")), None);
		assert_eq!(echo(&encode("")), None);
		assert_eq!(echo(b"%%"), None);
	}
}
