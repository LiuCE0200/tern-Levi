//! An engine's build: a whole archive (`.tar.gz`, `.zip` on Windows) with
//! the engine in `abkit/` at its top, downloaded and checked like any build
//! (size, SHA-256), then unpacked into `versions/<version>` with `VERSION`.
//!
//! Unpacking writes every file itself: an entry's name must lie in `abkit/`
//! (no absolute names, drive prefixes or `..`), only files, folders and (on
//! Unix) links that stay inside the engine are made, at most
//! [`MAX_ENTRIES`] entries and [`MAX_UNPACKED`] bytes counted as written,
//! and the engine's host must be there. Any of that wrong refuses the
//! whole archive: the folder appears in `versions` by one rename once it is
//! complete, and the engine's link is untouched until then. macOS's tar adds
//! AppleDouble files (`._*`), which hold no engine file: they are skipped.
//!
//! `.tar.gz` streams through flate2 into the `tar` crate's reader (its
//! entries only; it unpacks nothing itself); `.zip` is read with
//! `stencil_archive::zip`, which reads an archive in memory ([`MAX_ARCHIVE`]
//! bounds it).

use std::{
	fs::{self, File},
	io::{self, Read},
	path::{Component, Path, PathBuf},
};

use super::{Offer, Root, Via};
use crate::update;

/// The largest archive Tern downloads.
const MAX_ARCHIVE: u64 = 1 << 30;

/// The most bytes an archive may unpack to.
const MAX_UNPACKED: u64 = 2 << 30;

/// The most entries an archive may hold.
const MAX_ENTRIES: usize = 20_000;

/// The folder at the archive's top that holds the engine.
const TOP: &str = "abkit";

/// How this target's builds are packed.
const FORMAT: Format = if cfg!(windows) {
	Format::Zip
} else {
	Format::TarGz
};

/// How a build is packed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Format {
	/// A gzipped tar archive (macOS, Linux).
	TarGz,
	/// A ZIP archive (Windows).
	Zip,
}

/// Why an archive wasn't unpacked.
#[derive(Debug, thiserror::Error)]
pub(super) enum UnpackError {
	/// Reading the archive or writing the engine failed.
	#[error("{0}")]
	Io(#[from] io::Error),
	/// The archive is corrupt or not of its format.
	#[error("{}", stencil_i18n::tr!("cli.managed_unpack.error_corrupt", detail = _0.as_str()))]
	Corrupt(String),
	/// An entry Tern won't write.
	#[error("{}", stencil_i18n::tr!("cli.managed_unpack.error_unsafe", detail = _0.as_str()))]
	Unsafe(String),
	/// It unpacks past [`MAX_UNPACKED`] or holds more than [`MAX_ENTRIES`].
	#[error("{}", stencil_i18n::tr!("cli.managed_unpack.error_too_big"))]
	TooBig,
	/// The engine's host isn't there.
	#[error("{}", stencil_i18n::tr!("cli.managed_unpack.error_no_host", detail = *_0))]
	NoHost(&'static str),
}

/// Puts `offer`, an engine's build, in `root`'s `versions` as
/// `super::fetch` does: downloaded whole and checked, unpacked, `VERSION`
/// written, then renamed into place; `None` when that version's folder is
/// there already.
///
/// # Errors
/// The download failed or didn't match its size and SHA-256, the archive
/// couldn't be unpacked ([`unpack`]), or a file couldn't be written.
pub(super) fn fetch(
	root: &Root,
	offer: &Offer,
	progress: &mut dyn FnMut(u64, u64),
) -> Result<Option<Via>, String> {
	let title = root.tool.title;
	let entry = root.entry(&offer.version);
	if root.has(&offer.version) && super::engine::version(&entry).as_ref() == Some(&offer.version) {
		return Ok(None);
	}
	if offer.size > MAX_ARCHIVE {
		return Err(stencil_i18n::tr!(
			"cli.managed_unpack.the_build_is_larger_than_tern_installs",
			title = stencil_i18n::Arg::display(&title),
		));
	}
	let versions = root.versions();
	let pid = std::process::id();
	let archive = versions.join(format!(".{}.part-{pid}", offer.version));
	let staged = versions.join(format!(".{}.unpack-{pid}", offer.version));
	let _ = fs::remove_file(&archive);
	let _ = fs::remove_dir_all(&staged);
	let fail = |what: &Path, e: io::Error| format!("{}: {e}", what.display());
	let made = (|| {
		update::download(&offer.download, offer.size, &offer.sha256, &archive, progress)?;
		unpack(&archive, FORMAT, &staged, root.tool.exe).map_err(|e| {
			stencil_i18n::tr!(
				"cli.managed_unpack.the_build_can_t_be_installed",
				title = stencil_i18n::Arg::display(&title),
				e = stencil_i18n::Arg::display(&e),
			)
		})?;
		let version = staged.join("VERSION");
		match fs::remove_file(&version) {
			Err(error) if error.kind() != io::ErrorKind::NotFound => {
				return Err(fail(&version, error));
			},
			_ => {},
		}
		fs::write(&version, format!("{}\n", offer.version)).map_err(|e| fail(&version, e))?;
		// An incomplete folder of that version (it never is: one rename
		// makes it) can't stand in the way.
		if fs::symlink_metadata(&entry).is_ok() {
			super::remove_entry(&entry).map_err(|e| fail(&entry, e))?;
		}
		fs::rename(&staged, &entry).map_err(|e| fail(&entry, e))
	})();
	let _ = fs::remove_file(&archive);
	if made.is_err() {
		let _ = fs::remove_dir_all(&staged);
	}
	made.map(|()| Some(Via::Download))
}

/// Unpacks the engine in `archive` (packed as `format`, its folder
/// [`TOP`]) into `into`, a new folder, which must then hold `host`.
///
/// # Errors
/// The archive is corrupt or holds what Tern won't write ([`UnpackError`]);
/// what was unpacked stays for the caller to remove.
pub(super) fn unpack(
	archive: &Path,
	format: Format,
	into: &Path,
	host: &'static str,
) -> Result<(), UnpackError> {
	let _span = tracing::debug_span!("engine_unpack", ?format).entered();
	fs::create_dir(into)?;
	let mut out = Out { into, written: 0, entries: 0, links: Vec::new() };
	match format {
		Format::TarGz => tar_gz(archive, &mut out)?,
		Format::Zip => zip(archive, &mut out)?,
	}
	out.finish()?;
	if !fs::symlink_metadata(into.join(host)).is_ok_and(|meta| meta.is_file()) {
		return Err(UnpackError::NoHost(host));
	}
	tracing::info!(bytes = out.written, entries = out.entries, "engine unpacked");
	Ok(())
}

/// Reads a `.tar.gz` into `out`.
fn tar_gz(archive: &Path, out: &mut Out<'_>) -> Result<(), UnpackError> {
	let gz = flate2::read::MultiGzDecoder::new(io::BufReader::new(File::open(archive)?));
	let mut tar = tar::Archive::new(gz);
	for entry in tar.entries()? {
		let mut entry = entry?;
		let kind = entry.header().entry_type();
		out.count()?;
		// Archive-wide pax records (`git archive`'s): no file.
		if kind.is_pax_global_extensions() {
			continue;
		}
		let name = entry.path()?.into_owned();
		let Some(at) = relative(&name)? else {
			continue;
		};
		if kind.is_file() || kind.is_contiguous() {
			let executable = entry.header().mode().is_ok_and(|mode| mode & 0o111 != 0);
			out.file(&at, &mut entry, executable)?;
		} else if kind.is_dir() {
			fs::create_dir_all(out.into.join(&at))?;
		} else if kind.is_symlink() {
			let to = entry
				.link_name()?
				.ok_or_else(|| UnpackError::Unsafe(name.display().to_string()))?
				.into_owned();
			out.link(at, to, &name)?;
		} else {
			return Err(UnpackError::Unsafe(name.display().to_string()));
		}
	}
	Ok(())
}

/// Reads a `.zip` into `out`.
fn zip(archive: &Path, out: &mut Out<'_>) -> Result<(), UnpackError> {
	if fs::metadata(archive)?.len() > MAX_ARCHIVE {
		return Err(UnpackError::TooBig);
	}
	let bytes = fs::read(archive)?;
	let limits = stencil_archive::Limits {
		max_entries: MAX_ENTRIES,
		max_entry_size: MAX_UNPACKED,
		max_total_size: MAX_UNPACKED,
		..stencil_archive::Limits::DEFAULT
	};
	let map_err = |err: stencil_archive::Error| match err {
		stencil_archive::Error::TooLarge(_) => UnpackError::TooBig,
		other => UnpackError::Corrupt(other.to_string()),
	};
	let zip = stencil_archive::zip::Archive::open_with_limits(&bytes, limits).map_err(map_err)?;
	for entry in zip.entries() {
		out.count()?;
		let Some(at) = relative(Path::new(&entry.name))? else {
			continue;
		};
		if entry.size() > MAX_UNPACKED - out.written {
			return Err(UnpackError::TooBig);
		}
		let data = zip.read_with_limits(entry, limits).map_err(map_err)?;
		out.file(&at, &mut &*data, false)?;
	}
	Ok(())
}

/// Where entry `name` goes in the engine's folder; `None` for the top
/// folder itself and AppleDouble files.
///
/// # Errors
/// [`UnpackError::Unsafe`] for a name that is absolute, has a drive prefix
/// or `..`, or lies outside [`TOP`].
fn relative(name: &Path) -> Result<Option<PathBuf>, UnpackError> {
	let mut parts = Vec::new();
	for part in name.components() {
		match part {
			Component::CurDir => {},
			Component::Normal(part) => parts.push(part),
			_ => return Err(UnpackError::Unsafe(name.display().to_string())),
		}
	}
	if parts
		.iter()
		.any(|part| part.as_encoded_bytes().starts_with(b"._"))
	{
		return Ok(None);
	}
	match parts.split_first() {
		None => Ok(None),
		Some((top, rest)) if *top == TOP => Ok((!rest.is_empty()).then(|| rest.iter().collect())),
		Some(_) => Err(UnpackError::Unsafe(name.display().to_string())),
	}
}

/// What an unpacking has written so far.
struct Out<'a> {
	/// The engine's folder.
	into:    &'a Path,
	/// Bytes written.
	written: u64,
	/// Entries read.
	entries: usize,
	/// Links to make once every file is written (where, to what), so no
	/// file is written through one.
	links:   Vec<(PathBuf, PathBuf)>,
}

impl Out<'_> {
	/// Counts an entry against [`MAX_ENTRIES`].
	const fn count(&mut self) -> Result<(), UnpackError> {
		self.entries += 1;
		if self.entries > MAX_ENTRIES {
			return Err(UnpackError::TooBig);
		}
		Ok(())
	}

	/// Writes file `at` from `data`, never over anything, within
	/// [`MAX_UNPACKED`]; executable by everyone when `executable` (Unix).
	fn file(&mut self, at: &Path, data: &mut dyn Read, executable: bool) -> Result<(), UnpackError> {
		let path = self.into.join(at);
		if let Some(dir) = path.parent() {
			fs::create_dir_all(dir)?;
		}
		let mut file = File::options().write(true).create_new(true).open(&path)?;
		let left = MAX_UNPACKED - self.written;
		let wrote = io::copy(&mut data.take(left + 1), &mut file)?;
		if wrote > left {
			return Err(UnpackError::TooBig);
		}
		self.written += wrote;
		#[cfg(unix)]
		{
			use std::os::unix::fs::PermissionsExt as _;
			let mode = if executable { 0o755 } else { 0o644 };
			fs::set_permissions(&path, fs::Permissions::from_mode(mode))?;
		}
		#[cfg(not(unix))]
		let _ = executable;
		Ok(())
	}

	/// Records link `at` to `to` (entry `name`), made by [`Self::finish`]:
	/// only a relative target that stays inside the engine, and only on
	/// Unix.
	fn link(&mut self, at: PathBuf, to: PathBuf, name: &Path) -> Result<(), UnpackError> {
		let mut depth = at.parent().map_or(0, |dir| dir.components().count());
		let stays = cfg!(unix)
			&& to.components().all(|part| match part {
				Component::CurDir => true,
				Component::ParentDir => match depth.checked_sub(1) {
					Some(up) => {
						depth = up;
						true
					},
					None => false,
				},
				Component::Normal(_) => {
					depth += 1;
					true
				},
				_ => false,
			});
		if !stays {
			return Err(UnpackError::Unsafe(name.display().to_string()));
		}
		self.links.push((at, to));
		Ok(())
	}

	/// Makes the links [`Self::link`] recorded.
	fn finish(&mut self) -> Result<(), UnpackError> {
		for (at, to) in self.links.drain(..) {
			let path = self.into.join(at);
			if let Some(dir) = path.parent() {
				fs::create_dir_all(dir)?;
			}
			stencil_os::fs::symlink(to, path, stencil_os::fs::LinkTo::File)?;
		}
		Ok(())
	}
}
