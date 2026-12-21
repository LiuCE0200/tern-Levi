//! Android has no trash: apps own their files, and the system offers no
//! place to move them to and restore them from. Every trash fails.

use std::{
	ffi::CString,
	fs, io,
	os::unix::ffi::OsStrExt,
	path::{Path, PathBuf},
};

use super::{Trashed, occupied};

/// Fails for every path: there is no trash.
pub fn trash(paths: &[PathBuf]) -> Vec<io::Result<Trashed>> {
	super::traced(paths, || {
		paths
			.iter()
			.map(|_| {
				Err(io::Error::new(
					io::ErrorKind::Unsupported,
					stencil_i18n::tr!("trash.android_unsupported").into_owned(),
				))
			})
			.collect()
	})
}

/// Always `false`.
pub const fn has_trash(_path: &Path) -> bool {
	false
}

/// Renames `from` to `to` without replacing an existing `to`
/// (`RENAME_NOREPLACE`; checked first on kernels without it).
pub fn rename_new(from: &Path, to: &Path) -> io::Result<()> {
	let (source, target) = (c_path(from)?, c_path(to)?);
	// SAFETY: both are NUL-terminated paths that outlive the call.
	let done = unsafe {
		libc::syscall(
			libc::SYS_renameat2,
			libc::AT_FDCWD,
			source.as_ptr(),
			libc::AT_FDCWD,
			target.as_ptr(),
			libc::RENAME_NOREPLACE,
		)
	};
	if done == 0 {
		return Ok(());
	}
	let error = io::Error::last_os_error();
	if error.kind() == io::ErrorKind::AlreadyExists {
		return Err(occupied(to));
	}
	match error.raw_os_error() {
		Some(libc::EINVAL | libc::ENOSYS) => {
			if fs::symlink_metadata(to).is_ok() {
				return Err(occupied(to));
			}
			fs::rename(from, to)
		},
		_ => Err(error),
	}
}

/// Nothing is recorded beside a trashed item.
pub const fn forget(_trashed: &Path) {}

/// `path` as a C string.
fn c_path(path: &Path) -> io::Result<CString> {
	CString::new(path.as_os_str().as_bytes()).map_err(|_| {
		io::Error::new(io::ErrorKind::InvalidInput, stencil_i18n::tr!("trash.nul").into_owned())
	})
}
