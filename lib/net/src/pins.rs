//! Pinned host keys, trust on first use: a `known_hosts` file, one
//! `host:port SHA256:…` line per authority. Every authority
//! pinned to the same key is a way to that one host ([`KnownHosts::ways`]).
//!
//! A host is pinned only when the user says so ([`KnownHosts::trust`],
//! after the embedding application reports an unknown host); a pinned host
//! presenting another key is refused outright.
//!
//! A pin is only as good as the file: its directory and the file itself
//! must be this user's and writable by nobody else, and the file must not
//! be a symlink — otherwise it pins nothing (anyone who could write it could
//! have planted a key). On Windows "this user's" is the owner SID (the
//! administrators and the system, who could write anything of the user's
//! anyway, count too); the ACL a profile directory hands down keeps others
//! out. Changes are serialized by a lock file beside it and land
//! atomically: a private temporary file, then a rename.

#[cfg(unix)]
use std::os::unix::fs::MetadataExt as _;
#[cfg(windows)]
use std::os::windows::fs::OpenOptionsExt as _;
use std::{
	fmt::Write as _,
	fs::{File, OpenOptions},
	io::{self, Read as _, Write as _},
	path::{Path, PathBuf},
};

use stencil_i18n::tr;
use stencil_os::fs::{open_no_follow, private_dirs, private_files};

/// Why the open `file` cannot be trusted as this user's own, if it cannot:
/// another user owns it, or (Unix) others may write it.
///
/// # Errors
/// When its owner cannot be read.
#[cfg(unix)]
fn untrusted(file: &File) -> io::Result<Option<String>> {
	let meta = file.metadata()?;
	let me = stencil_os::user::uid();
	if meta.uid() != me {
		return Ok(Some(tr!("pins.owned_by_uid", uid = meta.uid())));
	}
	// A group whose one member is this user (`umask 002`) counts as nobody.
	#[cfg(hosts)]
	if stencil_os::strict::foreign_writers(&meta, me).is_none() {
		return Ok(None);
	}
	Ok((meta.mode() & 0o022 != 0)
		.then(|| tr!("pins.writable_by_others", mode = format!("{:o}", meta.mode() & 0o7777))))
}

/// Why the open `file` cannot be trusted as this user's own, if it cannot:
/// another user owns it.
///
/// # Errors
/// When its owner cannot be read.
#[cfg(windows)]
fn untrusted(file: &File) -> io::Result<Option<String>> {
	Ok((!stencil_os::fs::owned_by_me(file)?).then(|| tr!("pins.owned_by_other").into_owned()))
}

/// Checks that `dir` exists, is a directory of this user's, writable by
/// nobody else.
fn check_dir(dir: &Path) -> io::Result<()> {
	let mut options = OpenOptions::new();
	options.read(true);
	// A directory handle needs backup semantics on Windows.
	#[cfg(windows)]
	options.custom_flags(windows_sys::Win32::Storage::FileSystem::FILE_FLAG_BACKUP_SEMANTICS);
	let handle = options.open(dir)?;
	if !handle.metadata()?.is_dir() {
		return Err(io::Error::other(tr!("pins.not_directory", path = dir.display().to_string())));
	}
	match untrusted(&handle)? {
		Some(why) => Err(io::Error::new(
			io::ErrorKind::PermissionDenied,
			tr!("paths.error", path = dir.display().to_string(), error = why),
		)),
		None => Ok(()),
	}
}

/// What `known_hosts` says about a host presenting a fingerprint.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Check {
	/// Pinned, and this is its key.
	Trusted,
	/// Never seen.
	Unknown,
	/// Pinned to another key.
	Mismatch {
		/// The pinned fingerprint.
		expected: String,
	},
}

/// A `known_hosts` file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KnownHosts {
	/// Where it lives.
	path: PathBuf,
}

impl KnownHosts {
	/// The file at `path` (it need not exist yet).
	pub fn at(path: impl Into<PathBuf>) -> Self {
		Self { path: path.into() }
	}

	/// Its path.
	pub fn path(&self) -> &Path {
		&self.path
	}

	/// The file's text if it is safe to trust: `Ok("")` when it does not
	/// exist.
	///
	/// # Errors
	/// When it or its directory is someone else's, writable by others, a
	/// symlink or not a regular file, or cannot be read.
	fn read(&self) -> io::Result<String> {
		let dir = self
			.path
			.parent()
			.filter(|d| !d.is_empty())
			.unwrap_or_else(|| Path::new("."));
		let file = match open_no_follow(&self.path, OpenOptions::new().read(true)) {
			Ok(file) => file,
			Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(String::new()),
			Err(error) => return Err(error),
		};
		check_dir(dir)?;
		let meta = file.metadata()?;
		if !meta.is_file() {
			return Err(io::Error::other(tr!(
				"pins.not_regular",
				path = self.path.display().to_string()
			)));
		}
		if let Some(why) = untrusted(&file)? {
			return Err(io::Error::new(
				io::ErrorKind::PermissionDenied,
				tr!("paths.error", path = self.path.display().to_string(), error = why),
			));
		}
		let mut text = String::new();
		(&file).read_to_string(&mut text)?;
		Ok(text)
	}

	/// [`read`](Self::read), logging (and pinning nothing from) a file that
	/// cannot be trusted.
	fn trusted_text(&self) -> String {
		self.read().unwrap_or_else(|error| {
			tracing::warn!(error = %error, "ignoring unreadable known hosts");
			String::new()
		})
	}

	/// The fingerprint pinned for `authority` (`host:port`).
	pub fn pinned(&self, authority: &str) -> Option<String> {
		let text = self.trusted_text();
		text.lines().find_map(|line| {
			let (host, fingerprint) = line.trim().split_once(char::is_whitespace)?;
			(host == authority).then(|| fingerprint.trim().to_owned())
		})
	}

	/// Whether `authority` presenting `fingerprint` is trusted.
	pub fn check(&self, authority: &str, fingerprint: &str) -> Check {
		match self.pinned(authority) {
			None => Check::Unknown,
			Some(pinned) if pinned == fingerprint => Check::Trusted,
			Some(expected) => Check::Mismatch { expected },
		}
	}

	/// Every pin as `(authority, fingerprint)`, in file order (Preferences ›
	/// Hosts lists them); none when the file is missing.
	pub fn entries(&self) -> Vec<(String, String)> {
		let text = self.trusted_text();
		text
			.lines()
			.filter_map(|line| {
				let (host, fingerprint) = line.trim().split_once(char::is_whitespace)?;
				Some((host.to_owned(), fingerprint.trim().to_owned()))
			})
			.collect()
	}

	/// Every authority pinned to `fingerprint`, in file order: the ways to
	/// the host whose key it is (none from a file that pins nothing).
	pub fn ways(&self, fingerprint: &str) -> Vec<String> {
		self
			.entries()
			.into_iter()
			.filter(|(_, pinned)| pinned == fingerprint)
			.map(|(authority, _)| authority)
			.collect()
	}

	/// Pins `fingerprint` for `authority`, replacing an earlier pin.
	///
	/// # Errors
	/// When the fingerprint is not `SHA256:…` or the file cannot be written.
	pub fn trust(&self, authority: &str, fingerprint: &str) -> io::Result<()> {
		check_fingerprint(fingerprint)?;
		self.rewrite(authority, Some(fingerprint)).map(|_| ())
	}

	/// Moves every pin of fingerprint `old` to `new` in one atomic rewrite
	/// (the host changed its key and proved it, as an upgraded node proves
	/// its hybrid key with its legacy one): each authority pinned to `old`
	/// is pinned to `new`. With `rename` `(from, to)`, authority `from`
	/// (such as the host's old endpoint id) becomes `to`, pinned to `new`
	/// when it was pinned to `old`, and an earlier line for `to` is dropped
	/// (only when `from` was there to take its place). Other lines are kept
	/// as they are, in order. Returns how many lines changed (dropped ones
	/// included).
	///
	/// # Errors
	/// As [`KnownHosts::trust`]: when `new` is not `SHA256:…` or the file
	/// cannot be written.
	pub fn rekey(&self, old: &str, new: &str, rename: Option<(&str, &str)>) -> io::Result<usize> {
		check_fingerprint(new)?;
		self.update(|text| {
			/// A pin line's authority and fingerprint.
			fn parsed(line: &str) -> Option<(&str, &str)> {
				let (host, fingerprint) = line.trim().split_once(char::is_whitespace)?;
				Some((host, fingerprint.trim()))
			}
			let renaming = rename.filter(|(from, _)| {
				text
					.lines()
					.any(|line| parsed(line).is_some_and(|(host, _)| host == *from))
			});
			let mut out = String::with_capacity(text.len());
			let mut changed = 0;
			for line in text.lines() {
				let Some((host, fingerprint)) = parsed(line) else {
					out.push_str(line);
					out.push('\n');
					continue;
				};
				if renaming.is_some_and(|(_, to)| host == to) {
					changed += 1;
					continue;
				}
				let host = renaming
					.filter(|(from, _)| host == *from)
					.map_or(host, |(_, to)| to);
				let fingerprint = if fingerprint == old { new } else { fingerprint };
				if parsed(line) == Some((host, fingerprint)) {
					out.push_str(line);
				} else {
					changed += 1;
					let _ = write!(out, "{host} {fingerprint}");
				}
				out.push('\n');
			}
			(out, changed)
		})
	}

	/// Un-pins `authority`: its next connection asks to verify its key
	/// again. Returns whether it was pinned.
	///
	/// # Errors
	/// When the file cannot be written.
	pub fn forget(&self, authority: &str) -> io::Result<bool> {
		self.rewrite(authority, None)
	}

	/// Rewrites the file atomically without `authority`'s line, then with
	/// `authority fingerprint` appended when given; returns whether a line
	/// for `authority` was there ([`KnownHosts::update`]).
	///
	/// # Errors
	/// As [`KnownHosts::update`].
	fn rewrite(&self, authority: &str, fingerprint: Option<&str>) -> io::Result<bool> {
		self.update(|old| {
			let is_it = |line: &str| line.split_whitespace().next() == Some(authority);
			let had = old.lines().any(is_it);
			let mut text: String = old
				.lines()
				.filter(|line| !is_it(line))
				.flat_map(|line| [line, "\n"])
				.collect();
			if let Some(fingerprint) = fingerprint {
				let _ = writeln!(text, "{authority} {fingerprint}");
			}
			(text, had)
		})
	}

	/// Rewrites the file atomically to what `edit` makes of its trusted
	/// text, returning what `edit` says. Holds the lock throughout, so
	/// concurrent changes (other windows, other processes) each see the
	/// last one's result.
	///
	/// # Errors
	/// When the directory is unsafe ([`check_dir`]), or the file cannot be
	/// written. An existing file that cannot be trusted is replaced (its
	/// pins were never honored).
	fn update<R>(&self, edit: impl FnOnce(&str) -> (String, R)) -> io::Result<R> {
		let _span = tracing::debug_span!("known_hosts_save", path = %self.path.display()).entered();
		let dir = self
			.path
			.parent()
			.filter(|d| !d.is_empty())
			.unwrap_or_else(|| Path::new("."));
		private_dirs().recursive(true).create(dir)?;
		check_dir(dir)?;
		let name = self
			.path
			.file_name()
			.ok_or_else(|| io::Error::other(tr!("pins.no_file_name").into_owned()))?
			.to_string_lossy();
		let lock = open_no_follow(
			&dir.join(format!(".{name}.lock")),
			private_files()
				.read(true)
				.write(true)
				.create(true)
				.truncate(false),
		)?;
		lock.lock()?;
		let (text, result) = edit(&self.trusted_text());
		let mut nonce = [0; 8];
		getrandom::fill(&mut nonce).map_err(io::Error::other)?;
		let tmp = dir.join(format!(".{name}.{:016x}.tmp", u64::from_ne_bytes(nonce)));
		let written = (|| {
			let mut file = open_no_follow(&tmp, private_files().write(true).create_new(true))?;
			file.write_all(text.as_bytes())?;
			file.sync_all()?;
			std::fs::rename(&tmp, &self.path)
		})();
		if written.is_err() {
			let _ = std::fs::remove_file(&tmp);
		}
		drop(lock);
		written.map(|()| result)
	}
}

/// Checks that `fingerprint` is one a pin may hold: `SHA256:…`, no
/// whitespace.
///
/// # Errors
/// [`io::ErrorKind::InvalidInput`] when it is not.
fn check_fingerprint(fingerprint: &str) -> io::Result<()> {
	if !fingerprint.starts_with("SHA256:") || fingerprint.contains(char::is_whitespace) {
		return Err(io::Error::new(
			io::ErrorKind::InvalidInput,
			tr!("pins.bad_fingerprint", fingerprint = format!("{fingerprint:?}"), prefix = "SHA256:"),
		));
	}
	Ok(())
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn first_use_pins_and_a_changed_key_mismatches() {
		let dir = tempfile::tempdir().expect("tmp");
		let known = KnownHosts::at(dir.path().join("sub/known_hosts"));
		assert_eq!(known.check("a:1", "SHA256:x"), Check::Unknown);
		known.trust("a:1", "SHA256:x").expect("pin");
		known.trust("b:1", "SHA256:y").expect("pin");
		assert_eq!(known.check("a:1", "SHA256:x"), Check::Trusted);
		assert_eq!(known.check("a:2", "SHA256:x"), Check::Unknown, "ports are separate hosts");
		assert_eq!(known.check("a:1", "SHA256:z"), Check::Mismatch {
			expected: String::from("SHA256:x"),
		});
		// Re-pinning replaces the old line and leaves the others.
		known.trust("a:1", "SHA256:z").expect("re-pin");
		assert_eq!(known.check("a:1", "SHA256:z"), Check::Trusted);
		assert_eq!(known.check("b:1", "SHA256:y"), Check::Trusted);
		let text = std::fs::read_to_string(known.path()).expect("read");
		assert_eq!(text.lines().count(), 2);
		assert!(known.trust("c:1", "MD5:x").is_err());
		assert!(known.trust("c:1", "SHA256:x y").is_err());
	}

	/// A re-key moves every pin of the old key to the new one, renames the
	/// old endpoint id's authority (replacing an earlier line for the new
	/// name), and leaves the rest in place; a bad fingerprint changes
	/// nothing.
	#[test]
	fn a_rekey_moves_every_pin_of_the_old_key_at_once() {
		let dir = tempfile::tempdir().expect("tmp");
		let known = KnownHosts::at(dir.path().join("known_hosts"));
		known.trust("a:1", "SHA256:old").expect("pin");
		known.trust("other:1", "SHA256:y").expect("pin");
		known.trust("new-id", "SHA256:stale").expect("pin");
		known.trust("old-id", "SHA256:old").expect("pin");
		known.trust("b:2", "SHA256:old").expect("pin");
		assert!(known.rekey("SHA256:old", "bad", None).is_err());
		assert_eq!(known.ways("SHA256:old"), ["a:1", "old-id", "b:2"], "nothing changed");

		let changed = known
			.rekey("SHA256:old", "SHA256:new", Some(("old-id", "new-id")))
			.expect("rekey");
		assert_eq!(changed, 4, "three re-pinned (one renamed too), one dropped");
		assert_eq!(known.entries(), [
			(String::from("a:1"), String::from("SHA256:new")),
			(String::from("other:1"), String::from("SHA256:y")),
			(String::from("new-id"), String::from("SHA256:new")),
			(String::from("b:2"), String::from("SHA256:new")),
		]);
		assert_eq!(
			known
				.rekey("SHA256:old", "SHA256:new", Some(("gone", "a:1")))
				.expect("again"),
			0
		);
		assert_eq!(known.check("a:1", "SHA256:new"), Check::Trusted, "no rename without its source");
	}

	#[test]
	fn forgetting_unpins_one_host_and_keeps_the_rest() {
		let dir = tempfile::tempdir().expect("tmp");
		let known = KnownHosts::at(dir.path().join("known_hosts"));
		assert!(known.entries().is_empty(), "a missing file pins nothing");
		known.trust("a:1", "SHA256:x").expect("pin");
		known.trust("b:1", "SHA256:y").expect("pin");
		assert!(known.forget("a:1").expect("forget"));
		assert!(!known.forget("a:1").expect("forget again"), "already gone");
		assert_eq!(known.entries(), [(String::from("b:1"), String::from("SHA256:y"))]);
		assert_eq!(known.check("a:1", "SHA256:x"), Check::Unknown);
	}

	#[test]
	fn the_ways_to_a_key_are_the_authorities_pinned_to_it() {
		let dir = tempfile::tempdir().expect("tmp");
		let known = KnownHosts::at(dir.path().join("known_hosts"));
		assert!(known.ways("SHA256:x").is_empty(), "a missing file pins nothing");
		known.trust("a:1", "SHA256:x").expect("pin");
		known.trust("b:1", "SHA256:y").expect("pin");
		known.trust("c:1", "SHA256:x").expect("pin");
		assert_eq!(known.ways("SHA256:x"), ["a:1", "c:1"], "in file order");
		assert_eq!(known.ways("SHA256:y"), ["b:1"]);
		assert!(known.ways("SHA256:z").is_empty());
		#[cfg(unix)]
		{
			use std::os::unix::fs::PermissionsExt as _;
			let writable = std::fs::Permissions::from_mode(0o666);
			std::fs::set_permissions(known.path(), writable).expect("chmod");
			assert!(known.ways("SHA256:x").is_empty(), "a file others can write pins nothing");
		}
	}

	#[test]
	#[cfg(unix)]
	fn pins_others_could_have_written_pin_nothing() {
		use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
		let chmod = |p: &Path, mode: u32| {
			std::fs::set_permissions(p, std::fs::Permissions::from_mode(mode)).expect("chmod");
		};
		let dir = tempfile::tempdir().expect("tmp");
		let store = dir.path().join("tern");
		let known = KnownHosts::at(store.join("known_hosts"));
		known.trust("a:1", "SHA256:x").expect("pin");
		let mode = |p: &Path| std::fs::metadata(p).expect("stat").mode() & 0o777;
		assert_eq!(mode(&store), 0o700, "a new directory is private");
		assert_eq!(mode(known.path()), 0o600, "the file is private whatever the umask");
		assert_eq!(known.check("a:1", "SHA256:x"), Check::Trusted);
		chmod(known.path(), 0o666);
		assert_eq!(known.check("a:1", "SHA256:x"), Check::Unknown, "a world-writable file");
		chmod(known.path(), 0o620);
		// The group may write: no pin, unless that group's only member is
		// this user (a private group under `umask 002`, or root's own `root`
		// group when the tests run as root), which sshd's StrictModes as
		// Debian ships it lets in too (`stencil_os::strict`). Which one the
		// file's group is depends on who runs the test.
		let meta = std::fs::metadata(known.path()).expect("stat");
		#[cfg(hosts)]
		let shared = stencil_os::strict::foreign_writers(&meta, meta.uid()).is_some();
		#[cfg(not(hosts))]
		let shared = true;
		let want = if shared {
			Check::Unknown
		} else {
			Check::Trusted
		};
		assert_eq!(
			known.check("a:1", "SHA256:x"),
			want,
			"a group-writable file, group {} (members besides this user: {shared})",
			meta.gid()
		);
		chmod(known.path(), 0o600);
		chmod(&store, 0o777);
		assert_eq!(known.check("a:1", "SHA256:x"), Check::Unknown, "a directory others can write");
		assert!(known.trust("b:1", "SHA256:y").is_err(), "nor is anything written there");
		chmod(&store, 0o700);
		assert_eq!(known.check("a:1", "SHA256:x"), Check::Trusted);
		// A symlink to a planted file pins nothing, and trusting replaces
		// the link with a real file rather than writing through it.
		let planted = dir.path().join("planted");
		std::fs::write(&planted, "a:1 SHA256:evil\n").expect("write");
		chmod(&planted, 0o600);
		std::fs::remove_file(known.path()).expect("rm");
		std::os::unix::fs::symlink(&planted, known.path()).expect("symlink");
		assert_eq!(known.check("a:1", "SHA256:evil"), Check::Unknown);
		known.trust("c:1", "SHA256:z").expect("pin");
		assert_eq!(
			std::fs::read_to_string(&planted).expect("read"),
			"a:1 SHA256:evil\n",
			"the target is untouched"
		);
		assert_eq!(known.entries(), [(String::from("c:1"), String::from("SHA256:z"))]);
	}

	#[test]
	fn concurrent_changes_all_land() {
		let dir = tempfile::tempdir().expect("tmp");
		let known = KnownHosts::at(dir.path().join("known_hosts"));
		known.trust("keep:1", "SHA256:keep").expect("pin");
		known.trust("gone:1", "SHA256:gone").expect("pin");
		let barrier = std::sync::Barrier::new(9);
		std::thread::scope(|scope| {
			for i in 0..8 {
				let (known, barrier) = (&known, &barrier);
				stencil_thread::Builder::new(format!("known-trust-{i}"), stencil_thread::Qos::User)
					.spawn_scoped(scope, move || {
						barrier.wait();
						known
							.trust(&format!("h{i}:1"), &format!("SHA256:{i}"))
							.expect("pin");
					})
					.expect("spawn");
			}
			let (known, barrier) = (&known, &barrier);
			stencil_thread::Builder::new("known-forget", stencil_thread::Qos::User)
				.spawn_scoped(scope, move || {
					barrier.wait();
					assert!(known.forget("gone:1").expect("forget"));
				})
				.expect("spawn");
		});
		let entries = known.entries();
		assert_eq!(entries.len(), 9, "{entries:?}");
		assert_eq!(known.check("keep:1", "SHA256:keep"), Check::Trusted, "unrelated pins survive");
		assert_eq!(known.check("gone:1", "SHA256:gone"), Check::Unknown);
		for i in 0..8 {
			assert_eq!(known.check(&format!("h{i}:1"), &format!("SHA256:{i}")), Check::Trusted);
		}
		let leftovers = std::fs::read_dir(dir.path())
			.expect("ls")
			.filter_map(Result::ok)
			.filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
			.count();
		assert_eq!(leftovers, 0, "no temporary files are left");
	}
}
