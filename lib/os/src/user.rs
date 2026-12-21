//! Who the process runs as and where a user's files go.
//!
//! The user's ids and a local connection's peer's ([`peer_uid`]), password
//! database entry ([`Account`]), name and home, the
//! machine's host name, and an app's
//! configuration, cache, state and runtime directories under each system's
//! conventions (`~/Library` on Apple systems, `%APPDATA%` and
//! `%LOCALAPPDATA%` on Windows, the XDG base directories elsewhere).
//!
//! Directories resolve from an [`Env`]: this process's environment, or
//! another user's login environment (a service finding that user's files).
//!
//! # Example
//! ```ignore
//! let settings = user::Env::current().config_dir("Example");
//! // macOS: ~/Library/Application Support/Example, Linux: ~/.config/example
//! ```

use std::{ffi::OsString, path::PathBuf};
#[cfg(unix)]
use std::{
	io,
	os::fd::{AsFd, AsRawFd as _},
};

/// Environment variables directories are resolved from.
#[derive(Clone, Copy)]
pub struct Env<'a> {
	/// Reads one variable.
	var: &'a dyn Fn(&str) -> Option<OsString>,
}

/// Where one kind of directory lives on each system.
struct Base {
	/// Folder in `~/Library` (Apple systems).
	library:     &'static str,
	/// Variable naming the base folder on Windows.
	windows:     &'static str,
	/// XDG variable naming the base folder elsewhere.
	xdg:         &'static str,
	/// The XDG base folder, relative to the home directory, when unset.
	xdg_default: &'static str,
}

/// Settings: roam with the user on Windows.
const CONFIG: Base = Base {
	library:     "Application Support",
	windows:     "APPDATA",
	xdg:         "XDG_CONFIG_HOME",
	xdg_default: ".config",
};
/// Caches: disposable, never roam.
const CACHE: Base = Base {
	library:     "Caches",
	windows:     "LOCALAPPDATA",
	xdg:         "XDG_CACHE_HOME",
	xdg_default: ".cache",
};
/// State that outlives a run but stays on this machine (journals, session
/// snapshots).
const STATE: Base = Base {
	library:     "Application Support",
	windows:     "LOCALAPPDATA",
	xdg:         "XDG_STATE_HOME",
	xdg_default: ".local/state",
};

impl<'a> Env<'a> {
	/// The environment `var` reads (another user's login environment, a
	/// test's).
	pub const fn new(var: &'a dyn Fn(&str) -> Option<OsString>) -> Self {
		Self { var }
	}

	/// This process's environment.
	pub fn current() -> Env<'static> {
		static VAR: fn(&str) -> Option<OsString> = |key| std::env::var_os(key);
		Env { var: &VAR }
	}

	/// Variable `key`, when set and non-empty.
	pub fn var(self, key: &str) -> Option<OsString> {
		(self.var)(key).filter(|value| !value.is_empty())
	}

	/// Variable `key` as a path, when set and non-empty.
	pub fn path(self, key: &str) -> Option<PathBuf> {
		self.var(key).map(PathBuf::from)
	}

	/// The user's home directory: `%USERPROFILE%` on Windows, else `$HOME`.
	pub fn home(self) -> Option<PathBuf> {
		self.path(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
	}

	/// Where `app` (its display name, `Example`) keeps settings:
	/// `~/Library/Application Support/<app>` on Apple systems,
	/// `%APPDATA%\<app>` (roaming) on Windows, else
	/// `$XDG_CONFIG_HOME/<app lowercased>` (`~/.config/example`).
	pub fn config_dir(self, app: &str) -> Option<PathBuf> {
		self.app_dir(&CONFIG, app)
	}

	/// Where `app` keeps caches: `~/Library/Caches/<app>` on Apple systems,
	/// `%LOCALAPPDATA%\<app>` on Windows, else
	/// `$XDG_CACHE_HOME/<app lowercased>` (`~/.cache/example`).
	pub fn cache_dir(self, app: &str) -> Option<PathBuf> {
		self.app_dir(&CACHE, app)
	}

	/// Where `app` keeps state that stays on this machine:
	/// `~/Library/Application Support/<app>` on Apple systems,
	/// `%LOCALAPPDATA%\<app>` on Windows, else
	/// `$XDG_STATE_HOME/<app lowercased>` (`~/.local/state/example`).
	pub fn state_dir(self, app: &str) -> Option<PathBuf> {
		self.app_dir(&STATE, app)
	}

	/// Where `app` writes its logs: `~/Library/Logs/<app>` on Apple systems
	/// (where Console.app looks), `%LOCALAPPDATA%\<app>\Logs` on Windows, else
	/// `$XDG_STATE_HOME/<app lowercased>/logs` (`~/.local/state/example/logs`).
	pub fn log_dir(self, app: &str) -> Option<PathBuf> {
		if cfg!(any(target_os = "macos", target_os = "ios")) {
			return self
				.home()
				.map(|home| home.join("Library").join("Logs").join(app));
		}
		self
			.state_dir(app)
			.map(|dir| dir.join(if cfg!(windows) { "Logs" } else { "logs" }))
	}

	/// Where `app` keeps sockets and other files that last one login:
	/// `$XDG_RUNTIME_DIR/<app lowercased>`, `None` when unset (always on
	/// Apple systems and Windows).
	pub fn runtime_dir(self, app: &str) -> Option<PathBuf> {
		self
			.xdg("XDG_RUNTIME_DIR")
			.map(|dir| dir.join(app.to_lowercase()))
	}

	/// `$XDG_CONFIG_HOME`, else `~/.config`.
	#[cfg(target_os = "linux")]
	pub fn config_home(self) -> Option<PathBuf> {
		self
			.xdg("XDG_CONFIG_HOME")
			.or_else(|| self.home().map(|home| home.join(".config")))
	}

	/// `$XDG_DATA_HOME`, else `~/.local/share`.
	#[cfg(target_os = "linux")]
	pub fn data_home(self) -> Option<PathBuf> {
		self
			.xdg("XDG_DATA_HOME")
			.or_else(|| self.home().map(|home| home.join(".local/share")))
	}

	/// `app`'s folder in `base`.
	fn app_dir(self, base: &Base, app: &str) -> Option<PathBuf> {
		if cfg!(windows) {
			return self.path(base.windows).map(|dir| dir.join(app));
		}
		if cfg!(any(target_os = "macos", target_os = "ios")) {
			return self
				.home()
				.map(|home| home.join("Library").join(base.library).join(app));
		}
		self
			.xdg(base.xdg)
			.or_else(|| self.home().map(|home| home.join(base.xdg_default)))
			.map(|dir| dir.join(app.to_lowercase()))
	}

	/// XDG base directory variable `key`; the specification ignores
	/// relative paths.
	fn xdg(self, key: &str) -> Option<PathBuf> {
		self.path(key).filter(|dir| dir.is_absolute())
	}
}

/// This process's user's home directory ([`Env::home`]).
pub fn home() -> Option<PathBuf> {
	Env::current().home()
}

/// This process's user's runtime directory (the user manager's bus, the
/// Wayland and `PipeWire` sockets): `$XDG_RUNTIME_DIR`, else
/// `/run/user/<uid>`, where `systemd-logind` makes it.
///
/// Unlike [`Env::runtime_dir`], which places an app's own files and has no
/// fallback, this names the directory other services listen in.
#[cfg(target_os = "linux")]
pub fn runtime_dir() -> PathBuf {
	Env::current()
		.xdg("XDG_RUNTIME_DIR")
		.unwrap_or_else(|| PathBuf::from(format!("/run/user/{}", uid())))
}

/// The effective user id this process runs as: who owns the files it
/// creates and whose permissions the kernel checks.
#[cfg(unix)]
pub fn uid() -> libc::uid_t {
	// SAFETY: geteuid has no preconditions and cannot fail.
	unsafe { libc::geteuid() }
}

/// The effective group id this process runs as: the group of the files it
/// creates.
#[cfg(unix)]
pub fn gid() -> libc::gid_t {
	// SAFETY: getegid has no preconditions and cannot fail.
	unsafe { libc::getegid() }
}

/// Whether this process runs as root (effective user id 0).
#[cfg(unix)]
pub fn is_root() -> bool {
	uid() == 0
}

/// Whether this process runs with elevated privileges: real or effective root
/// on Unix, an elevated token on Windows.
#[must_use]
#[cfg_attr(
	not(any(unix, windows)),
	expect(clippy::missing_const_for_fn, reason = "only the browser build is constant")
)]
pub fn is_elevated() -> bool {
	#[cfg(unix)]
	{
		// SAFETY: getuid and geteuid have no preconditions and cannot fail.
		unsafe { libc::geteuid() == 0 || libc::getuid() == 0 }
	}
	#[cfg(windows)]
	{
		windows_elevated()
	}
	#[cfg(not(any(unix, windows)))]
	{
		false
	}
}

/// Whether the current Windows process token is elevated; fails closed when
/// the token cannot be queried.
#[cfg(windows)]
fn windows_elevated() -> bool {
	use std::{
		os::windows::io::{AsRawHandle as _, FromRawHandle as _, OwnedHandle},
		ptr,
	};

	use windows_sys::Win32::{
		Foundation::HANDLE,
		Security::{GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation},
		System::Threading::{GetCurrentProcess, OpenProcessToken},
	};

	let mut token: HANDLE = ptr::null_mut();
	// SAFETY: pseudo handle needs no closing; `token` is an out-parameter.
	if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &raw mut token) } == 0 {
		return true;
	}
	// SAFETY: a fresh handle nothing else owns.
	let token = unsafe { OwnedHandle::from_raw_handle(token) };
	let mut elevation = TOKEN_ELEVATION { TokenIsElevated: 0 };
	let mut len = 0u32;
	let size = u32::try_from(size_of::<TOKEN_ELEVATION>()).unwrap_or(0);
	// SAFETY: `elevation` is writable for `size` bytes, matching
	// `TokenElevation`.
	let ok = unsafe {
		GetTokenInformation(
			token.as_raw_handle(),
			TokenElevation,
			(&raw mut elevation).cast(),
			size,
			&raw mut len,
		)
	};
	ok == 0 || elevation.TokenIsElevated != 0
}

/// A stable string naming the OS user this process runs as (`uid:<euid>` on
/// Unix, `sid:<SID>` on Windows), to ensure persisted records are only
/// restored as the same user that accepted them.
#[must_use]
#[cfg_attr(
	not(any(unix, windows)),
	expect(clippy::missing_const_for_fn, reason = "only the browser build is constant")
)]
pub fn current_id() -> Option<String> {
	#[cfg(unix)]
	{
		Some(format!("uid:{}", uid()))
	}
	#[cfg(windows)]
	{
		crate::sid::User::current()
			.ok()?
			.sid_string()
			.ok()
			.map(|sid| format!("sid:{sid}"))
	}
	#[cfg(not(any(unix, windows)))]
	{
		None
	}
}

/// The effective user id of the process at the other end of `socket`: who
/// a local service is talking to.
///
/// `socket` is a connected Unix-domain socket; the kernel recorded the id
/// when the connection was made (`SO_PEERCRED` on Linux and Android,
/// `getpeereid` elsewhere).
///
/// # Errors
/// When `socket` is no connected Unix-domain socket, or the system call
/// fails.
#[cfg(unix)]
pub fn peer_uid(socket: impl AsFd) -> io::Result<libc::uid_t> {
	let fd = socket.as_fd().as_raw_fd();
	#[cfg(any(target_os = "linux", target_os = "android"))]
	{
		// SAFETY: `ucred` is plain integers, for which all zeroes is valid.
		let mut cred: libc::ucred = unsafe { std::mem::zeroed() };
		let mut len =
			libc::socklen_t::try_from(size_of::<libc::ucred>()).map_err(io::Error::other)?;
		// SAFETY: `fd` is borrowed, so open for the call; the out-buffer holds
		// `len` bytes.
		let rc = unsafe {
			libc::getsockopt(
				fd,
				libc::SOL_SOCKET,
				libc::SO_PEERCRED,
				(&raw mut cred).cast(),
				&raw mut len,
			)
		};
		if rc != 0 {
			return Err(io::Error::last_os_error());
		}
		Ok(cred.uid)
	}
	#[cfg(not(any(target_os = "linux", target_os = "android")))]
	{
		let (mut uid, mut gid) = (0, 0);
		// SAFETY: `fd` is borrowed, so open for the call; two out-parameters.
		if unsafe { libc::getpeereid(fd, &raw mut uid, &raw mut gid) } != 0 {
			return Err(io::Error::last_os_error());
		}
		Ok(uid)
	}
}

/// A local user, from the password database.
#[cfg(unix)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Account {
	/// Login name.
	pub name:  String,
	/// User id.
	pub uid:   libc::uid_t,
	/// Primary group id.
	pub gid:   libc::gid_t,
	/// Home directory.
	pub home:  PathBuf,
	/// Login shell; `None` when the entry names none (`login` then runs
	/// `/bin/sh`).
	pub shell: Option<PathBuf>,
}

#[cfg(unix)]
impl Account {
	/// The user named `name`.
	pub fn lookup(name: &str) -> Option<Self> {
		let name = std::ffi::CString::new(name).ok()?;
		// SAFETY: getpwnam_r fills `pw` from `buf`, both valid for the
		// call; `result` says whether it found an entry.
		Self::read(|pw, buf, len, result| unsafe {
			libc::getpwnam_r(name.as_ptr(), pw, buf, len, result)
		})
	}

	/// The user with id `uid`.
	pub fn of(uid: libc::uid_t) -> Option<Self> {
		// SAFETY: as in `lookup`.
		Self::read(|pw, buf, len, result| unsafe { libc::getpwuid_r(uid, pw, buf, len, result) })
	}

	/// The user this process runs as ([`uid`]).
	pub fn current() -> Option<Self> {
		Self::of(uid())
	}

	/// Runs a `getpw*_r` call, growing its buffer as it asks.
	fn read(
		call: impl Fn(
			*mut libc::passwd,
			*mut libc::c_char,
			libc::size_t,
			*mut *mut libc::passwd,
		) -> libc::c_int,
	) -> Option<Self> {
		use std::{ffi::CStr, os::unix::ffi::OsStringExt as _};

		let mut len = 1024;
		loop {
			let mut buf = vec![libc::c_char::default(); len];
			// SAFETY: passwd is plain data; zeroes are a valid empty entry.
			let mut pw: libc::passwd = unsafe { std::mem::zeroed() };
			let mut result = std::ptr::null_mut();
			let rc = call(&raw mut pw, buf.as_mut_ptr(), len, &raw mut result);
			if rc == libc::ERANGE && len < 1 << 20 {
				len *= 4;
				continue;
			}
			if rc != 0 || result.is_null() || pw.pw_name.is_null() {
				return None;
			}
			let copy = |p: *const libc::c_char| {
				if p.is_null() {
					return Vec::new();
				}
				// SAFETY: on success every non-null string field points to a
				// NUL-terminated string in `buf`, alive here.
				unsafe { CStr::from_ptr(p) }.to_bytes().to_vec()
			};
			let name = String::from_utf8_lossy_owned(copy(pw.pw_name));
			let shell = copy(pw.pw_shell);
			return Some(Self {
				name,
				uid: pw.pw_uid,
				gid: pw.pw_gid,
				home: PathBuf::from(OsString::from_vec(copy(pw.pw_dir))),
				shell: (!shell.is_empty()).then(|| PathBuf::from(OsString::from_vec(shell))),
			});
		}
	}
}

/// The user this process runs as, on Windows: what a service serving them
/// alone needs (`example remote serve --user`).
#[cfg(windows)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Account {
	/// Logon name (`%USERNAME%`).
	pub name: String,
	/// Profile folder (`%USERPROFILE%`).
	pub home: PathBuf,
}

#[cfg(windows)]
impl Account {
	/// The user this process runs as; `None` when the environment names no
	/// user or profile.
	pub fn current() -> Option<Self> {
		Some(Self { name: name()?, home: home()? })
	}
}

/// The name of the user this process runs as: its [`Account`]'s, else
/// `$USER`.
#[cfg(unix)]
pub fn name() -> Option<String> {
	Account::current()
		.map(|account| account.name)
		.or_else(|| std::env::var("USER").ok().filter(|name| !name.is_empty()))
}

/// The name of the user this process runs as (`%USERNAME%`; `None` in a
/// browser).
#[cfg(not(unix))]
pub fn name() -> Option<String> {
	std::env::var("USERNAME")
		.ok()
		.filter(|name| !name.is_empty())
}

/// This machine's host name as the system reports it (possibly fully
/// qualified: `box.lan`).
///
/// Shells see it as `$HOST`/`$HOSTNAME` and put it in OSC 7, so match those
/// against it; to show people, prefer [`display_host_name`].
#[cfg(unix)]
pub fn host_name() -> Option<String> {
	let mut buf = [0u8; 256];
	// SAFETY: `buf` is writable for its whole length, which is passed.
	if unsafe { libc::gethostname(buf.as_mut_ptr().cast(), buf.len()) } != 0 {
		tracing::warn!(error = %std::io::Error::last_os_error(), "cannot read the host name");
		return None;
	}
	let len = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
	Some(String::from_utf8_lossy(&buf[..len]).into_owned()).filter(|name| !name.is_empty())
}

/// This machine's host name (`%COMPUTERNAME%`; `None` in a browser, which
/// has no machine of its own).
#[cfg(not(unix))]
pub fn host_name() -> Option<String> {
	std::env::var("COMPUTERNAME")
		.ok()
		.filter(|name| !name.is_empty())
}

/// This machine's DNS host name (`GetComputerNameExW`), which shells on
/// Windows may report in OSC 7 instead of [`host_name`]: the NetBIOS
/// `%COMPUTERNAME%` stops at 15 characters, the DNS name does not.
#[cfg(windows)]
pub fn dns_host_name() -> Option<String> {
	use windows_sys::Win32::System::SystemInformation::{
		ComputerNameDnsHostname, GetComputerNameExW,
	};
	let mut buf = [0u16; 256];
	let mut len = buf.len() as u32;
	// SAFETY: `buf` is writable for `len` UTF-16 units, which is passed.
	if unsafe { GetComputerNameExW(ComputerNameDnsHostname, buf.as_mut_ptr(), &raw mut len) } == 0 {
		tracing::warn!(error = %std::io::Error::last_os_error(), "cannot read the DNS host name");
		return None;
	}
	Some(String::from_utf16_lossy(&buf[..len as usize])).filter(|name| !name.is_empty())
}

/// No other name than [`host_name`] off Windows.
#[cfg(not(windows))]
pub const fn dns_host_name() -> Option<String> {
	None
}

/// This machine's name for people and identity records: [`host_name`] when
/// it is a DNS name, else on macOS the Bonjour local host name (Sharing
/// settings, `scutil --get LocalHostName`).
///
/// A Unix kernel host name can be any bytes: macOS takes it from DHCP or
/// reverse DNS unless one is set, and a router has handed out `Oï¿½ï¿½qU`.
pub fn display_host_name() -> Option<String> {
	let name = host_name();
	if cfg!(not(unix)) {
		return name;
	}
	name.filter(|name| dns_name(name)).or_else(local_host_name)
}

/// Whether `name` reads as a DNS host name: ASCII letters, digits, `-`, `_`
/// and dots, nothing else.
fn dns_name(name: &str) -> bool {
	!name.is_empty()
		&& name
			.bytes()
			.all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

/// The Bonjour local host name (`box` of `box.local`), always a DNS label.
#[cfg(target_os = "macos")]
fn local_host_name() -> Option<String> {
	objc2_system_configuration::SCDynamicStore::local_host_name(None)
		.map(|name| name.to_string())
		.filter(|name| !name.is_empty())
}

/// No system name stands in for a host name that is not a DNS name.
#[cfg(not(target_os = "macos"))]
const fn local_host_name() -> Option<String> {
	None
}

#[cfg(test)]
mod tests {
	use super::*;

	/// An environment holding `pairs`.
	fn env(pairs: &'static [(&'static str, &'static str)]) -> impl Fn(&str) -> Option<OsString> {
		|key| {
			pairs
				.iter()
				.find(|(k, _)| *k == key)
				.map(|(_, v)| OsString::from(v))
		}
	}

	#[test]
	fn dns_names_exclude_mojibake() {
		for name in ["box", "box.lan", "build_box-2"] {
			assert!(dns_name(name), "{name}");
		}
		for name in ["", "Oï¿½ï¿½qU", "O\u{fffd}qU", "my box", "box\n"] {
			assert!(!dns_name(name), "{name:?}");
		}
	}

	#[test]
	fn app_dirs_follow_the_system() {
		let var = env(&[("HOME", "/home/u"), ("USERPROFILE", r"C:\Users\u")]);
		let env = Env::new(&var);
		let dirs = [
			env.config_dir("Example"),
			env.cache_dir("Example"),
			env.state_dir("Example"),
			env.log_dir("Example"),
		];
		let expected: [&str; 4] = if cfg!(windows) {
			// No %APPDATA% or %LOCALAPPDATA% set: nothing to resolve.
			assert_eq!(dirs, [None, None, None, None]);
			return;
		} else if cfg!(any(target_os = "macos", target_os = "ios")) {
			[
				"/home/u/Library/Application Support/Example",
				"/home/u/Library/Caches/Example",
				"/home/u/Library/Application Support/Example",
				"/home/u/Library/Logs/Example",
			]
		} else {
			[
				"/home/u/.config/example",
				"/home/u/.cache/example",
				"/home/u/.local/state/example",
				"/home/u/.local/state/example/logs",
			]
		};
		assert_eq!(dirs, expected.map(|dir| Some(PathBuf::from(dir))));
	}

	#[test]
	fn xdg_variables_win_unless_relative() {
		if cfg!(any(windows, target_os = "macos", target_os = "ios")) {
			return;
		}
		let var = env(&[
			("HOME", "/home/u"),
			("XDG_CONFIG_HOME", "/cfg"),
			("XDG_CACHE_HOME", "relative"),
			("XDG_STATE_HOME", ""),
			("XDG_RUNTIME_DIR", "/run/user/501"),
		]);
		let env = Env::new(&var);
		assert_eq!(env.config_dir("Example"), Some(PathBuf::from("/cfg/example")));
		assert_eq!(env.cache_dir("Example"), Some(PathBuf::from("/home/u/.cache/example")));
		assert_eq!(env.state_dir("Example"), Some(PathBuf::from("/home/u/.local/state/example")));
		assert_eq!(env.runtime_dir("Example"), Some(PathBuf::from("/run/user/501/example")));
	}

	#[cfg(unix)]
	#[test]
	fn the_current_account_resolves_by_name_and_id() {
		let me = Account::current().expect("this process has a passwd entry");
		assert_eq!(me.uid, uid());
		assert_eq!(Account::lookup(&me.name).as_ref(), Some(&me));
		assert!(Account::lookup("no-such-user-example-test").is_none());
	}

	/// Both ends of a connection within this process run as this user.
	#[cfg(unix)]
	#[test]
	fn a_peer_in_this_process_is_this_user() {
		let (a, b) = std::os::unix::net::UnixStream::pair().expect("pair");
		assert_eq!(peer_uid(&a).expect("peer"), uid());
		assert_eq!(peer_uid(&b).expect("peer"), uid());
	}

	#[test]
	fn no_home_means_no_directories() {
		let var = env(&[("HOME", "")]);
		let env = Env::new(&var);
		assert_eq!(
			(env.home(), env.config_dir("Example"), env.runtime_dir("Example")),
			(None, None, None)
		);
	}
}
