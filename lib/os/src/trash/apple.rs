//! The Trash through `NSFileManager` (macOS and iOS).

use std::{
	ffi::CString,
	io,
	os::unix::ffi::OsStrExt,
	path::{Path, PathBuf},
};

use objc2::rc::{Retained, autoreleasepool};
use objc2_foundation::{
	NSError, NSFileManager, NSFileNoSuchFileError, NSFileWriteFileExistsError,
	NSFileWriteNoPermissionError, NSSearchPathDirectory, NSSearchPathDomainMask, NSURL,
};

use super::{Trashed, existing, occupied};

/// Moves each path to the Trash with `trashItemAtURL:resultingItemURL:`.
pub fn trash(paths: &[PathBuf]) -> Vec<io::Result<Trashed>> {
	super::traced(paths, || trash_all(paths))
}

/// [`trash`]'s operation.
fn trash_all(paths: &[PathBuf]) -> Vec<io::Result<Trashed>> {
	let manager = NSFileManager::defaultManager();
	paths
		.iter()
		.map(|path| {
			let from = existing(path)?;
			let url = file_url(&from)?;
			// A pool per item: this runs on worker threads without one.
			let to = autoreleasepool(|_| {
				let mut out = None;
				manager
					.trashItemAtURL_resultingItemURL_error(&url, Some(&mut out))
					.map_err(|error| ns_error(&error))?;
				out.and_then(|url| url.to_file_path()).ok_or_else(|| {
					io::Error::other(stencil_i18n::tr!(
						"trash.unknown_location",
						path = from.display().to_string(),
					))
				})
			})?;
			Ok(Trashed { from, to })
		})
		.collect()
}

/// Whether the file manager finds a trash for `path`'s volume.
pub fn has_trash(path: &Path) -> bool {
	let Ok(url) = file_url(path) else {
		return false;
	};
	autoreleasepool(|_| {
		NSFileManager::defaultManager()
			.URLForDirectory_inDomain_appropriateForURL_create_error(
				NSSearchPathDirectory::TrashDirectory,
				NSSearchPathDomainMask::UserDomainMask,
				Some(&url),
				false,
			)
			.is_ok()
	})
}

/// Renames `from` to `to`, failing when `to` exists (`RENAME_EXCL`).
pub fn rename_new(from: &Path, to: &Path) -> io::Result<()> {
	let (source, target) = (c_path(from)?, c_path(to)?);
	// SAFETY: both are NUL-terminated paths that outlive the call.
	if unsafe { libc::renamex_np(source.as_ptr(), target.as_ptr(), libc::RENAME_EXCL) } == 0 {
		return Ok(());
	}
	let error = io::Error::last_os_error();
	Err(if error.kind() == io::ErrorKind::AlreadyExists {
		occupied(to)
	} else {
		error
	})
}

/// The Trash keeps no record beside the item itself.
pub const fn forget(_trashed: &Path) {}

/// `path` as a NUL-terminated C string.
fn c_path(path: &Path) -> io::Result<CString> {
	CString::new(path.as_os_str().as_bytes()).map_err(|_| {
		io::Error::new(io::ErrorKind::InvalidInput, stencil_i18n::tr!("trash.nul").into_owned())
	})
}

/// The file URL of `path`.
fn file_url(path: &Path) -> io::Result<Retained<NSURL>> {
	NSURL::from_file_path(path).ok_or_else(|| {
		io::Error::new(
			io::ErrorKind::InvalidInput,
			stencil_i18n::tr!("trash.not_file_path", path = path.display().to_string()),
		)
	})
}

/// A Foundation error as an [`io::Error`] of the matching kind.
fn ns_error(error: &NSError) -> io::Error {
	let message = error.localizedDescription().to_string();
	let code = error.code();
	if error.domain().to_string() == "NSPOSIXErrorDomain" {
		let kind = i32::try_from(code)
			.map_or(io::ErrorKind::Other, |errno| io::Error::from_raw_os_error(errno).kind());
		return io::Error::new(kind, message);
	}
	let kind = match code {
		code if code == NSFileNoSuchFileError => io::ErrorKind::NotFound,
		code if code == NSFileWriteNoPermissionError => io::ErrorKind::PermissionDenied,
		code if code == NSFileWriteFileExistsError => io::ErrorKind::AlreadyExists,
		_ => io::ErrorKind::Other,
	};
	io::Error::new(kind, message)
}
