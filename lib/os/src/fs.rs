//! Files and directories only their owner may use, opening a path without
//! following a link in its place, and symbolic links on every system.
//!
//! [`private_dirs`] and [`private_files`] create directories and files with
//! mode 0700 and 0600 on Unix; on Windows they inherit their parent's ACL,
//! which a profile directory's keeps other users out of. [`open_no_follow`]
//! refuses a symlink (on Windows any reparse point) where the file should
//! be, and on Unix does not wait on a FIFO. [`symlink`] and [`copy_link`]
//! make links as Windows needs them, file or directory links, and on
//! Windows `junction` a folder link any user may make; the browser has no
//! file system to link in. On Windows [`changed`] says when a file
//! last changed, renames included, and [`owned_by_me`] whether a file is the
//! user's to trust.

use std::{
	fs::{DirBuilder, File, OpenOptions},
	io,
	path::Path,
};

/// A builder of directories only their owner may enter: mode 0700 on Unix,
/// the parent's inherited ACL elsewhere.
pub fn private_dirs() -> DirBuilder {
	#[cfg_attr(not(unix), expect(unused_mut, reason = "only Unix sets a mode"))]
	let mut builder = DirBuilder::new();
	#[cfg(unix)]
	std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
	builder
}

/// Open options whose new files only their owner may read and write: mode
/// 0600 on Unix, the directory's inherited ACL elsewhere. A file that
/// exists keeps its permissions.
pub fn private_files() -> OpenOptions {
	#[cfg_attr(not(unix), expect(unused_mut, reason = "only Unix sets a mode"))]
	let mut options = OpenOptions::new();
	#[cfg(unix)]
	std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
	options
}

/// The time a Windows `FILETIME` of `ticks` (100 ns since 1601) names;
/// `None` when [`std::time::SystemTime`] cannot hold it.
#[cfg(windows)]
pub(crate) fn file_time(ticks: u64) -> Option<std::time::SystemTime> {
	use std::time::{Duration, UNIX_EPOCH};

	/// From 1601, where file times count from, to 1970.
	const TO_UNIX: Duration = Duration::from_hours(3_234_576);
	UNIX_EPOCH
		.checked_sub(TO_UNIX)?
		.checked_add(Duration::from_nanos(ticks.saturating_mul(100)))
}

/// When the file at `path` last changed, its data or its metadata (NTFS's
/// change time).
///
/// Renaming a file into place moves it, while its creation time may stay
/// the replaced file's (file system tunneling hands it to a name reused
/// within seconds) and its modification time the archive's it came from.
/// `None` when the file cannot be opened or the file system keeps none
/// (FAT).
#[cfg(windows)]
pub fn changed(path: &Path) -> Option<std::time::SystemTime> {
	use std::os::windows::io::AsRawHandle as _;

	use windows_sys::Win32::Storage::FileSystem::{
		FILE_BASIC_INFO, FileBasicInfo, GetFileInformationByHandleEx,
	};
	let file = File::open(path).ok()?;
	let size = u32::try_from(size_of::<FILE_BASIC_INFO>()).ok()?;
	// SAFETY: plain data, valid all zeroes.
	let mut info: FILE_BASIC_INFO = unsafe { std::mem::zeroed() };
	// SAFETY: an open file's handle; `info` is writable for `size` bytes,
	// what `FileBasicInfo` fills.
	let ok = unsafe {
		GetFileInformationByHandleEx(
			file.as_raw_handle(),
			FileBasicInfo,
			(&raw mut info).cast(),
			size,
		)
	};
	let ticks = u64::try_from(info.ChangeTime)
		.ok()
		.filter(|&ticks| ok != 0 && ticks != 0)?;
	file_time(ticks)
}

/// Whether `file` (opened for reading, a directory too) belongs to this
/// user, the administrators or the system.
///
/// The administrators and the system could write anything of the user's
/// anyway; a file another user made is not the user's to trust. Its DACL is
/// not examined: files under the user's profile inherit one that admits the
/// user, the administrators and the system only.
///
/// Unix callers compare the owner's uid instead; Windows has no uid.
///
/// # Errors
/// When its owner or this process's user cannot be read.
#[cfg(windows)]
pub fn owned_by_me(file: &File) -> io::Result<bool> {
	use std::{os::windows::io::AsRawHandle as _, ptr};

	use windows_sys::Win32::{
		Foundation::LocalFree,
		Security::{
			Authorization::{GetSecurityInfo, SE_FILE_OBJECT},
			IsWellKnownSid, OWNER_SECURITY_INFORMATION, PSID, WinBuiltinAdministratorsSid,
			WinLocalSystemSid,
		},
	};

	let me = crate::sid::User::current()?;
	let mut owner: PSID = ptr::null_mut();
	let mut descriptor = ptr::null_mut();
	// SAFETY: a live file handle with read access and out-parameters; the
	// descriptor holds `owner` and is freed below.
	let error = unsafe {
		GetSecurityInfo(
			file.as_raw_handle(),
			SE_FILE_OBJECT,
			OWNER_SECURITY_INFORMATION,
			&raw mut owner,
			ptr::null_mut(),
			ptr::null_mut(),
			ptr::null_mut(),
			&raw mut descriptor,
		)
	};
	if error != 0 {
		return Err(io::Error::from_raw_os_error(error.cast_signed()));
	}
	// SAFETY: `owner` points into the live descriptor.
	let trusted = me.is(owner)
		|| unsafe {
			IsWellKnownSid(owner, WinBuiltinAdministratorsSid) != 0
				|| IsWellKnownSid(owner, WinLocalSystemSid) != 0
		};
	// SAFETY: allocated by GetSecurityInfo, freed once.
	unsafe { LocalFree(descriptor) };
	Ok(trusted)
}

/// Opens `path` with `options` without following a link in its place.
///
/// On Unix with `O_NOFOLLOW | O_NONBLOCK` (opening a FIFO does not wait for
/// a writer; the flag stays set), on Windows the reparse point itself, which
/// is then refused. Replaces custom flags `options` had.
///
/// # Errors
/// When `path` is a symlink (on Windows any reparse point: junctions and
/// mount points too), or cannot be opened with `options`.
pub fn open_no_follow(path: &Path, options: &mut OpenOptions) -> io::Result<File> {
	#[cfg(unix)]
	{
		std::os::unix::fs::OpenOptionsExt::custom_flags(options, libc::O_NOFOLLOW | libc::O_NONBLOCK);
		options.open(path)
	}
	#[cfg(windows)]
	{
		use std::os::windows::fs::{MetadataExt as _, OpenOptionsExt as _};

		use windows_sys::Win32::Storage::FileSystem::{
			FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT,
		};
		let file = options
			.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
			.open(path)?;
		if file.metadata()?.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
			return Err(io::Error::new(
				io::ErrorKind::InvalidInput,
				stencil_i18n::tr!("fs.link_not_followed").into_owned(),
			));
		}
		Ok(file)
	}
	#[cfg(not(any(unix, windows)))]
	{
		options.open(path)
	}
}

/// What a symbolic link points at, which Windows links differently (a file
/// link to a directory does not open); Unix makes one kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LinkTo {
	/// A file, or anything on Unix.
	File,
	/// A directory.
	Dir,
}

/// Makes `link` a symbolic link to `target`, which is what `to` says.
///
/// # Errors
/// When `link` exists or cannot be made: on Windows also without the
/// privilege or Developer Mode symlinks need, in the browser always.
pub fn symlink(target: impl AsRef<Path>, link: impl AsRef<Path>, to: LinkTo) -> io::Result<()> {
	#[cfg(unix)]
	{
		let _ = to;
		std::os::unix::fs::symlink(target, link)
	}
	#[cfg(windows)]
	{
		match to {
			LinkTo::File => std::os::windows::fs::symlink_file(target, link),
			LinkTo::Dir => std::os::windows::fs::symlink_dir(target, link),
		}
	}
	#[cfg(not(any(unix, windows)))]
	{
		let _ = (target, link, to);
		Err(io::ErrorKind::Unsupported.into())
	}
}

/// Makes `link`, which must not exist, a directory junction to `target`, an
/// absolute folder path.
///
/// A junction is a link to a folder Windows makes for any user,
/// without the privilege or Developer Mode [`symlink`] needs. `fs::read_link`
/// reads it and `fs::remove_dir` removes it, never what it points at.
///
/// # Errors
/// When `target` is relative or too long for a junction, or `link` cannot be
/// made (a failed junction leaves no folder behind).
#[cfg(windows)]
pub fn junction(target: &Path, link: &Path) -> io::Result<()> {
	use std::os::windows::{ffi::OsStrExt as _, fs::OpenOptionsExt as _, io::AsRawHandle as _};

	use windows_sys::Win32::{
		Storage::FileSystem::{FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT},
		System::IO::DeviceIoControl,
	};

	/// A mount point's (junction's) reparse tag.
	const IO_REPARSE_TAG_MOUNT_POINT: u32 = 0xa000_0003;
	/// `FSCTL_SET_REPARSE_POINT`.
	const FSCTL_SET_REPARSE_POINT: u32 = 0x0009_00a4;

	if !target.is_absolute() {
		return Err(io::Error::new(
			io::ErrorKind::InvalidInput,
			stencil_i18n::tr!("fs.junction_absolute").into_owned(),
		));
	}
	// The print name is the plain path; the substitute name the NT one.
	let text = target.as_os_str().encode_wide().collect::<Vec<u16>>();
	let verbatim: Vec<u16> = r"\\?\".encode_utf16().collect();
	let print = text.strip_prefix(verbatim.as_slice()).unwrap_or(&text);
	let substitute: Vec<u16> = r"\??\"
		.encode_utf16()
		.chain(print.iter().copied())
		.collect();
	let too_long = || {
		io::Error::new(
			io::ErrorKind::InvalidInput,
			stencil_i18n::tr!("fs.junction_long").into_owned(),
		)
	};
	let substitute_len = u16::try_from(substitute.len() * 2).map_err(|_| too_long())?;
	let print_len = u16::try_from(print.len() * 2).map_err(|_| too_long())?;
	// Offsets and lengths (4 × u16), then both names, each NUL-terminated.
	let data_len =
		u16::try_from(8 + (substitute.len() + 1 + print.len() + 1) * 2).map_err(|_| too_long())?;
	let mut buffer = Vec::with_capacity(8 + usize::from(data_len));
	buffer.extend_from_slice(&IO_REPARSE_TAG_MOUNT_POINT.to_le_bytes());
	buffer.extend_from_slice(&data_len.to_le_bytes());
	buffer.extend_from_slice(&0u16.to_le_bytes());
	buffer.extend_from_slice(&0u16.to_le_bytes());
	buffer.extend_from_slice(&substitute_len.to_le_bytes());
	buffer.extend_from_slice(&(substitute_len + 2).to_le_bytes());
	buffer.extend_from_slice(&print_len.to_le_bytes());
	for unit in substitute.iter().chain(&[0]).chain(print).chain(&[0]) {
		buffer.extend_from_slice(&unit.to_le_bytes());
	}
	let len = u32::try_from(buffer.len()).map_err(|_| too_long())?;

	std::fs::create_dir(link)?;
	let made = OpenOptions::new()
		.write(true)
		.custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
		.open(link)
		.and_then(|folder| {
			let mut returned = 0u32;
			// SAFETY: `folder` is an open handle for the call's length; the
			// input buffer is `len` initialized bytes; there is no output
			// buffer and no overlapped I/O.
			let ok = unsafe {
				DeviceIoControl(
					folder.as_raw_handle(),
					FSCTL_SET_REPARSE_POINT,
					buffer.as_ptr().cast(),
					len,
					std::ptr::null_mut(),
					0,
					&raw mut returned,
					std::ptr::null_mut(),
				)
			};
			if ok == 0 {
				Err(io::Error::last_os_error())
			} else {
				Ok(())
			}
		});
	if made.is_err() {
		let _ = std::fs::remove_dir(link);
	}
	made
}

/// Makes `to` a symbolic link like `from`: the same target, and on Windows
/// the same kind of link (file or directory).
///
/// # Errors
/// When `from` is not a symlink, or `to` cannot be made ([`symlink`]).
pub fn copy_link(from: &Path, to: &Path) -> io::Result<()> {
	let target = std::fs::read_link(from)?;
	#[cfg(windows)]
	let kind = {
		use std::os::windows::fs::FileTypeExt as _;
		if std::fs::symlink_metadata(from)?
			.file_type()
			.is_symlink_dir()
		{
			LinkTo::Dir
		} else {
			LinkTo::File
		}
	};
	#[cfg(not(windows))]
	let kind = LinkTo::File;
	symlink(target, to, kind)
}

#[cfg(all(test, windows))]
mod tests {
	use super::{LinkTo, symlink};

	/// Without the privilege or Developer Mode Windows refuses with
	/// `ERROR_PRIVILEGE_NOT_HELD`; with Developer Mode the link must be made.
	#[test]
	fn symlink_made_in_temp_dir() {
		let dir = std::env::temp_dir().join(format!("stencil-os-symlink-{}", std::process::id()));
		std::fs::create_dir_all(&dir).unwrap();
		let target = dir.join("target.txt");
		std::fs::write(&target, "linked").unwrap();
		let link = dir.join("link.txt");
		let _ = std::fs::remove_file(&link);
		match symlink(&target, &link, LinkTo::File) {
			Ok(()) => {
				assert_eq!(std::fs::read_link(&link).unwrap(), target);
				assert_eq!(std::fs::read_to_string(&link).unwrap(), "linked");
			},
			Err(error) if error.raw_os_error() == Some(1314) => {},
			Err(error) => panic!("symlink failed: {error}"),
		}
		std::fs::remove_dir_all(&dir).unwrap();
	}
}
