//! A SQLite session's staging directory on the host: the window's files
//! uploaded for imports ([`Source::Staged`]) and the files exports to the
//! window ([`Dest::Window`]) write, streamed back in chunks against the
//! window's credit and deleted once sent. The directory goes with its
//! session.

use std::{
	collections::HashMap,
	fs::{self, File},
	io::{self, Read as _, Write as _},
	path::{Path, PathBuf},
};

use stencil_db::sqlite::{
	import::Source,
	ops::{Dest, Op},
};
use stencil_encoding::base64::{Engine as _, STANDARD};

use crate::daemon::sqlite::{FIRST_CREDIT, SqliteReply, TRANSFER_CHUNK};

/// Bytes one upload may stage at most.
pub(in crate::daemon::server) const UPLOAD_MAX: u64 = 2 << 30;
/// Bytes one session may stage at most.
pub(in crate::daemon::server) const SESSION_MAX: u64 = 4 << 30;

/// How much a session may stage.
#[derive(Clone, Copy, Debug)]
pub(in crate::daemon::server) struct Caps {
	/// Bytes per upload.
	pub upload:  u64,
	/// Bytes per session, uploads together.
	pub session: u64,
}

impl Default for Caps {
	fn default() -> Self {
		Self { upload: UPLOAD_MAX, session: SESSION_MAX }
	}
}

/// Why an upload past its cap failed.
const TOO_LARGE: &str = "The file is too large to upload to the host";
/// Why an op naming an unfinished upload failed.
const UNFINISHED: &str = "The file didn't finish uploading to the host";

/// An upload being staged.
struct Upload {
	/// The file, while bytes still come.
	file: Option<File>,
	/// Bytes staged.
	size: u64,
}

/// An exported file streaming to the window.
struct Outgoing {
	/// The file.
	file:   File,
	/// Where it is.
	path:   PathBuf,
	/// Bytes sent.
	offset: u64,
	/// Its length.
	len:    u64,
	/// Chunks the window takes before its next credit.
	credit: u32,
}

/// One session's staged files.
pub(super) struct Staging {
	/// Its directory (made on first use).
	dir:     PathBuf,
	/// Whether the directory was made.
	made:    bool,
	/// Uploads by the window's id.
	uploads: HashMap<u64, Upload>,
	/// Bytes the uploads staged.
	bytes:   u64,
	/// Exports an op writes, by transfer, until they start streaming.
	exports: HashMap<u64, PathBuf>,
	/// Exports streaming, by transfer.
	sends:   HashMap<u64, Outgoing>,
}

impl Staging {
	/// Staging in `dir`, made when first needed.
	pub(super) fn new(dir: PathBuf) -> Self {
		Self {
			dir,
			made: false,
			uploads: HashMap::new(),
			bytes: 0,
			exports: HashMap::new(),
			sends: HashMap::new(),
		}
	}

	/// Its directory.
	#[cfg(test)]
	pub(super) fn dir(&self) -> &Path {
		&self.dir
	}

	/// Makes the directory (owner only).
	fn make(&mut self) -> io::Result<()> {
		if !self.made {
			stencil_os::fs::private_dirs()
				.recursive(true)
				.create(&self.dir)?;
			self.made = true;
		}
		Ok(())
	}

	/// Stages bytes `data` (base64) of upload `upload` at `offset`, the
	/// last when `done`, within `caps`: the bytes staged so far, or why it
	/// failed (the upload is gone then).
	pub(super) fn upload(
		&mut self,
		caps: Caps,
		upload: u64,
		offset: u64,
		data: &str,
		done: bool,
	) -> Result<u64, String> {
		let result = self.write(caps, upload, offset, data, done);
		if result.is_err()
			&& let Some(gone) = self.uploads.remove(&upload)
		{
			self.bytes = self.bytes.saturating_sub(gone.size);
			let _ = fs::remove_file(self.dir.join(upload_name(upload)));
		}
		result
	}

	/// [`Self::upload`] without the cleanup.
	fn write(
		&mut self,
		caps: Caps,
		upload: u64,
		offset: u64,
		data: &str,
		done: bool,
	) -> Result<u64, String> {
		let bytes = STANDARD.decode(data).map_err(|error| {
			stencil_i18n::tr!(
				"daemon.server_sqlite_stage.host_read_upload",
				error = stencil_i18n::Arg::display(&error),
			)
		})?;
		let len = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
		let size = self.uploads.get(&upload).map_or_default(|u| u.size);
		if offset != size || self.uploads.get(&upload).is_some_and(|u| u.file.is_none()) {
			return Err(String::from("The upload reached the host out of order"));
		}
		if size.saturating_add(len) > caps.upload || self.bytes.saturating_add(len) > caps.session {
			return Err(String::from(TOO_LARGE));
		}
		if !self.uploads.contains_key(&upload) {
			self.make().map_err(staging_error)?;
			let file = create(&self.dir.join(upload_name(upload))).map_err(staging_error)?;
			self
				.uploads
				.insert(upload, Upload { file: Some(file), size: 0 });
		}
		let Some(staged) = self.uploads.get_mut(&upload) else {
			return Err(String::from(UNFINISHED));
		};
		if let Some(file) = &mut staged.file {
			file.write_all(&bytes).map_err(staging_error)?;
		}
		staged.size += len;
		self.bytes += len;
		if done {
			staged.file = None;
		}
		Ok(staged.size)
	}

	/// Points `op`'s window files at their staged files: uploads it reads,
	/// files it exports (the transfers to stream once it's done), or why
	/// it can't run.
	pub(super) fn resolve(&mut self, op: &mut Op) -> Result<Vec<u64>, String> {
		let mut transfers = Vec::new();
		match op {
			Op::CsvPreview { source, .. }
			| Op::CsvDecide { source, .. }
			| Op::CsvImport { source, .. }
			| Op::SqlImport { source, .. } => self.read(source)?,
			Op::CsvSimilar { sources, .. } => {
				for source in sources {
					self.read(source)?;
				}
			},
			Op::Export { dest, .. } | Op::Dump { dest, .. } => self.dest(dest, &mut transfers)?,
			Op::ExportTables { files, .. } => {
				for (_, dest) in files {
					self.dest(dest, &mut transfers)?;
				}
			},
			_ => {},
		}
		Ok(transfers)
	}

	/// An upload `source` names as its staged file.
	fn read(&self, source: &mut Source) -> Result<(), String> {
		if let Source::Staged(upload) = *source {
			if self.uploads.get(&upload).is_none_or(|u| u.file.is_some()) {
				return Err(String::from(UNFINISHED));
			}
			*source = Source::File(self.dir.join(upload_name(upload)));
		}
		Ok(())
	}

	/// The window `dest` names as a staged file, its transfer added to
	/// `transfers`.
	fn dest(&mut self, dest: &mut Dest, transfers: &mut Vec<u64>) -> Result<(), String> {
		if let Dest::Window(transfer) = *dest {
			if self.exports.contains_key(&transfer) || self.sends.contains_key(&transfer) {
				return Err(String::from("The host is already sending this file"));
			}
			self.make().map_err(staging_error)?;
			let path = self.dir.join(format!("export-{transfer}"));
			self.exports.insert(transfer, path.clone());
			*dest = Dest::File(path);
			transfers.push(transfer);
		}
		Ok(())
	}

	/// The op writing `transfer` finished: its file starts streaming (none
	/// written: it ends at once, unsent).
	pub(super) fn start(&mut self, transfer: u64) {
		let Some(path) = self.exports.remove(&transfer) else {
			return;
		};
		let opened = File::open(&path).and_then(|file| Ok((file.metadata()?.len(), file)));
		match opened {
			Ok((len, file)) => {
				self.sends.insert(transfer, Outgoing {
					file,
					path,
					offset: 0,
					len,
					credit: FIRST_CREDIT,
				});
			},
			Err(error) => {
				if error.kind() != io::ErrorKind::NotFound {
					tracing::warn!(transfer, %error, "can't send a SQLite export");
				}
				let _ = fs::remove_file(&path);
			},
		}
	}

	/// The window takes `chunks` more of `transfer`.
	pub(super) fn credit(&mut self, transfer: u64, chunks: u32) {
		if let Some(send) = self.sends.get_mut(&transfer) {
			send.credit = send.credit.saturating_add(chunks);
		}
	}

	/// Whether `transfer` is still being written or sent.
	pub(super) fn busy(&self, transfer: u64) -> bool {
		self.exports.contains_key(&transfer) || self.sends.contains_key(&transfer)
	}

	/// The chunks the window's credit allows now; sent files are deleted.
	pub(super) fn chunks(&mut self) -> Vec<SqliteReply> {
		let mut out = Vec::new();
		let mut finished = Vec::new();
		if self.sends.is_empty() {
			return out;
		}
		let mut buf = vec![0; TRANSFER_CHUNK];
		for (&transfer, send) in &mut self.sends {
			while send.credit > 0 {
				let mut n = 0;
				let read = loop {
					match send.file.read(&mut buf[n..]) {
						Ok(0) => break Ok(()),
						Ok(k) => {
							n += k;
							if n == buf.len() {
								break Ok(());
							}
						},
						Err(e) if e.kind() == io::ErrorKind::Interrupted => {},
						Err(e) => break Err(e),
					}
				};
				if let Err(error) = read {
					tracing::warn!(transfer, %error, "can't read a SQLite export");
					finished.push(transfer);
					break;
				}
				let offset = send.offset;
				send.offset += u64::try_from(n).unwrap_or(u64::MAX);
				send.credit -= 1;
				let done = n < TRANSFER_CHUNK || send.offset >= send.len;
				out.push(SqliteReply::Chunk {
					transfer,
					offset,
					data: STANDARD.encode(&buf[..n]),
					done,
				});
				if done {
					finished.push(transfer);
					break;
				}
			}
		}
		for transfer in finished {
			if let Some(send) = self.sends.remove(&transfer) {
				let _ = fs::remove_file(&send.path);
			}
		}
		out
	}

	/// Drops every export written or streaming (their window is gone).
	pub(super) fn abort_sends(&mut self) {
		for (_, path) in self.exports.drain() {
			let _ = fs::remove_file(path);
		}
		for (_, send) in self.sends.drain() {
			let _ = fs::remove_file(send.path);
		}
	}
}

impl Drop for Staging {
	fn drop(&mut self) {
		if self.made
			&& let Err(error) = fs::remove_dir_all(&self.dir)
			&& error.kind() != io::ErrorKind::NotFound
		{
			tracing::warn!(dir = %self.dir.display(), %error, "can't remove a SQLite staging folder");
		}
	}
}

/// Upload `upload`'s file name.
fn upload_name(upload: u64) -> String {
	format!("upload-{upload}")
}

/// A new staged file at `path` (owner only).
fn create(path: &Path) -> io::Result<File> {
	stencil_os::fs::private_files()
		.write(true)
		.create(true)
		.truncate(true)
		.open(path)
}

/// Why staging failed, for the window.
fn staging_error(error: io::Error) -> String {
	tracing::warn!(%error, "SQLite staging failed");
	format!("The host can't stage the file: {error}")
}

/// Empties `root`, the staging folders an earlier daemon left.
pub(in crate::daemon::server) fn sweep(root: &Path) {
	let Ok(entries) = fs::read_dir(root) else {
		return;
	};
	for entry in entries.flatten() {
		let path = entry.path();
		let removed = if path.is_dir() {
			fs::remove_dir_all(&path)
		} else {
			fs::remove_file(&path)
		};
		if let Err(error) = removed {
			tracing::warn!(path = %path.display(), %error, "can't sweep SQLite staging");
		}
	}
}
