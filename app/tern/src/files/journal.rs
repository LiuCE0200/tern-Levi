//! Hot-exit journals: the unsaved text of dirty buffers, kept on disk so a
//! quit or a crash loses nothing.
//!
//! One file per buffer, `<dir>/<sha256(path)>.journal` (the hub's `dir` is
//! `buffers/` in the daemon's state directory): the magic `TFJ2`, a
//! length-prefixed header (the file's [`Meta`]: path, encoding, BOM, line
//! endings and the disk state the buffer was based on, as the protobuf
//! `tern.files.Meta` of the wire), then the text as one raw deflate stream.
//! A `TFJ1` journal, whose header is in the wire's former hand-rolled
//! encoding, is still read ([`crate::daemon::legacy`]). The hub writes it on
//! a worker a second after the last edit (streamed from a snapshot of the
//! rope, never the whole text at once), to a temporary file synced and
//! renamed into place, and deletes it when the buffer is saved, reverted or
//! closed clean. A starting hub [`load`]s every journal left as a dirty
//! buffer.

use std::{
	fs::{self, File},
	io::{self, Read as _, Write as _},
	path::{Path, PathBuf},
};

use miniz_oxide::{
	DataFormat, MZError, MZFlush, MZStatus,
	deflate::{CompressionLevel, core::CompressorOxide, stream::deflate},
	inflate::stream::{InflateState, inflate},
};
use prost::Message as _;
use sha2::{Digest as _, Sha256};
use stencil_encoding::hex;
use stencil_textbuf::{Builder, Rope};

use super::wire::Meta;
use crate::{
	daemon::{legacy, wire::DecodeError},
	pb,
};

/// The first bytes of a journal, with its format version.
const MAGIC: &[u8; 4] = b"TFJ2";

/// The magic of journals written before the wire moved to protobuf.
const MAGIC_V1: &[u8; 4] = b"TFJ1";

/// Scratch space for one round through the (de)compressor.
const SCRATCH: usize = 256 << 10;

/// A journal as [`load`] found it.
pub struct Journal {
	/// The file it belongs to and how to save it (`restored`, not `clean`).
	pub meta: Meta,
	/// The unsaved text.
	pub rope: Rope,
}

/// The journal file of the buffer of `path` in `dir`.
pub fn file(dir: &Path, path: &Path) -> PathBuf {
	let digest = Sha256::digest(path.as_os_str().as_encoded_bytes());
	let mut name = String::with_capacity(72);
	hex::encode_into(&digest, &mut name);
	name.push_str(".journal");
	dir.join(name)
}

/// Writes the journal of `rope`, the text of the file `meta` describes,
/// into `dir` (created `0700` when missing), replacing the one before.
pub fn write(dir: &Path, meta: &Meta, rope: &Rope) -> io::Result<()> {
	let _span =
		tracing::debug_span!("journal_write", path = %meta.path, bytes = rope.len()).entered();
	create_dir(dir).inspect_err(|error| {
		tracing::error!(path = %dir.display(), error = %error, "cannot create journal directory");
	})?;
	let path = file(dir, Path::new(&meta.path));
	let temp = path.with_extension("journal.tmp");
	let result = (|| {
		let mut out = File::create(&temp)?;
		let header = pb::files::Meta::from(meta).encode_to_vec();
		out.write_all(MAGIC)?;
		out.write_all(
			&u32::try_from(header.len())
				.unwrap_or(u32::MAX)
				.to_le_bytes(),
		)?;
		out.write_all(&header)?;
		let mut compressor = Box::new(CompressorOxide::with_format_and_level(
			DataFormat::Raw,
			CompressionLevel::BestSpeed,
		));
		let mut scratch = vec![0; SCRATCH];
		for chunk in rope.chunks() {
			compress(&mut compressor, chunk.as_bytes(), MZFlush::None, &mut scratch, &mut out)?;
		}
		compress(&mut compressor, &[], MZFlush::Finish, &mut scratch, &mut out)?;
		out.sync_all()?;
		fs::rename(&temp, &path)
	})();
	if let Err(error) = &result {
		tracing::error!(path = %meta.path, error = %error, "cannot write hot-exit journal");
		if let Err(error) = fs::remove_file(&temp)
			&& error.kind() != io::ErrorKind::NotFound
		{
			tracing::warn!(path = %temp.display(), error = %error, "cannot remove partial journal");
		}
	} else {
		tracing::debug!(path = %meta.path, bytes = rope.len(), "hot-exit journal written");
	}
	result
}

/// Feeds `input` through the compressor into `out`.
fn compress(
	compressor: &mut CompressorOxide,
	mut input: &[u8],
	flush: MZFlush,
	scratch: &mut [u8],
	out: &mut File,
) -> io::Result<()> {
	loop {
		let result = deflate(compressor, input, scratch, flush);
		let status = match result.status {
			Ok(status) => status,
			// No progress possible: the input is used up.
			Err(MZError::Buf) => MZStatus::Ok,
			Err(error) => {
				return Err(io::Error::other(stencil_i18n::tr!(
					"cli.files_journal.deflate_failed",
					error_formatted = format!("{:?}", error),
				)));
			},
		};
		input = &input[result.bytes_consumed..];
		out.write_all(&scratch[..result.bytes_written])?;
		let drained = result.bytes_written < scratch.len();
		match flush {
			MZFlush::Finish if status == MZStatus::StreamEnd => return Ok(()),
			MZFlush::Finish => {},
			_ if input.is_empty() && drained => return Ok(()),
			_ => {},
		}
		if result.bytes_consumed == 0 && result.bytes_written == 0 {
			return Err(io::Error::other(
				stencil_i18n::tr!("cli.files_journal.deflate_made_no_progress").into_owned(),
			));
		}
	}
}

/// Deletes the journal of `path` in `dir`, if there is one.
pub fn remove(dir: &Path, path: &Path) {
	if let Err(error) = fs::remove_file(file(dir, path))
		&& error.kind() != io::ErrorKind::NotFound
	{
		tracing::warn!(path = %path.display(), error = %error, "cannot remove hot-exit journal");
	}
}

/// Every readable journal in `dir`; unreadable ones stay where they are.
pub fn load(dir: &Path) -> Vec<Journal> {
	let _span = tracing::debug_span!("journal_recovery", path = %dir.display()).entered();
	let entries = match fs::read_dir(dir) {
		Ok(entries) => entries,
		Err(error) => {
			if error.kind() != io::ErrorKind::NotFound {
				tracing::warn!(path = %dir.display(), error = %error, "cannot list hot-exit journals");
			}
			return Vec::new();
		},
	};
	let journals: Vec<Journal> = entries
		.filter_map(|entry| {
			entry
				.inspect_err(|error| {
					tracing::warn!(path = %dir.display(), error = %error, "cannot list journal entry");
				})
				.ok()
		})
		.map(|entry| entry.path())
		.filter(|path| path.extension().is_some_and(|e| e == "journal"))
		.filter_map(|path| {
			read(&path)
				.inspect_err(|error| {
					tracing::warn!(path = %path.display(), error = %error, "cannot recover hot-exit journal");
				})
				.ok()
		})
		.collect();
	tracing::debug!(count = journals.len(), "hot-exit journals recovered");
	journals
}

/// The journal in `path`.
pub fn read(path: &Path) -> io::Result<Journal> {
	let _span = tracing::debug_span!("journal_read", path = %path.display()).entered();
	let invalid = |what: &str| io::Error::new(io::ErrorKind::InvalidData, what.to_owned());
	let mut file = File::open(path)?;
	let mut head = [0; 8];
	file.read_exact(&mut head)?;
	let legacy = match &head[..4] {
		magic if magic == MAGIC => false,
		magic if magic == MAGIC_V1 => true,
		_ => return Err(invalid("not a journal")),
	};
	let len = u32::from_le_bytes([head[4], head[5], head[6], head[7]]) as usize;
	let mut header = vec![0; len];
	file.read_exact(&mut header)?;
	let meta = if legacy {
		legacy::journal_meta_v1(&header)
	} else {
		pb::files::Meta::decode(header.as_slice())
			.map_err(|_| DecodeError::Malformed)
			.and_then(Meta::try_from)
	};
	let mut meta = meta.map_err(|_| invalid("bad header"))?;
	meta.restored = true;
	meta.clean = false;
	let mut state = InflateState::new_boxed(DataFormat::Raw);
	let mut input = vec![0; SCRATCH];
	let mut output = vec![0; SCRATCH];
	let mut text = Utf8Sink { builder: Builder::new(), carry: Vec::new() };
	let mut eof = false;
	loop {
		let read = if eof { 0 } else { file.read(&mut input)? };
		eof = read == 0;
		let mut pending = &input[..read];
		loop {
			// Never a finishing flush: miniz takes one only when all the
			// output fits in one buffer.
			let result = inflate(&mut state, pending, &mut output, MZFlush::None);
			pending = &pending[result.bytes_consumed..];
			text.push(&output[..result.bytes_written])?;
			match result.status {
				Ok(MZStatus::StreamEnd) => return Ok(Journal { meta, rope: text.finish()? }),
				Ok(_) | Err(MZError::Buf) => {},
				Err(error) => {
					return Err(invalid(&stencil_i18n::tr!(
						"cli.files_journal.inflate_failed",
						error_formatted = format!("{:?}", error),
					)));
				},
			}
			let stalled = result.bytes_consumed == 0 && result.bytes_written == 0;
			if stalled && eof {
				return Err(invalid("truncated journal"));
			}
			if stalled || (pending.is_empty() && result.bytes_written < output.len()) {
				break;
			}
		}
	}
}

/// Builds a rope from UTF-8 bytes arriving in pieces that may split a
/// character.
struct Utf8Sink {
	/// The rope so far.
	builder: Builder,
	/// The start of a character the last piece cut off.
	carry:   Vec<u8>,
}

impl Utf8Sink {
	/// Adds `bytes`.
	fn push(&mut self, mut bytes: &[u8]) -> io::Result<()> {
		let not_utf8 = || {
			io::Error::new(
				io::ErrorKind::InvalidData,
				stencil_i18n::tr!("cli.files_journal.journal_is_not_utf").into_owned(),
			)
		};
		if let Some(&lead) = self.carry.first() {
			// The carried character's length, from its lead byte.
			let len = match lead {
				0xc0..=0xdf => 2,
				0xe0..=0xef => 3,
				_ => 4,
			};
			let take = (len - self.carry.len()).min(bytes.len());
			self.carry.extend_from_slice(&bytes[..take]);
			bytes = &bytes[take..];
			if self.carry.len() < len {
				return Ok(());
			}
			self
				.builder
				.push(std::str::from_utf8(&self.carry).map_err(|_| not_utf8())?);
			self.carry.clear();
		}
		match std::str::from_utf8(bytes) {
			Ok(text) => self.builder.push(text),
			// Only the last character is cut off: keep it for the next piece.
			Err(e) if e.error_len().is_none() => {
				let (whole, rest) = bytes.split_at(e.valid_up_to());
				self
					.builder
					.push(std::str::from_utf8(whole).map_err(|_| not_utf8())?);
				self.carry.extend_from_slice(rest);
			},
			Err(_) => return Err(not_utf8()),
		}
		Ok(())
	}

	/// The rope; a character cut off at the end is an error.
	fn finish(self) -> io::Result<Rope> {
		if !self.carry.is_empty() {
			return Err(io::Error::new(
				io::ErrorKind::InvalidData,
				stencil_i18n::tr!("cli.files_journal.journal_ends_mid_character").into_owned(),
			));
		}
		Ok(self.builder.finish())
	}
}

/// Creates `dir` (only this user may enter it) when missing.
fn create_dir(dir: &Path) -> io::Result<()> {
	stencil_os::fs::private_dirs().recursive(true).create(dir)
}

#[cfg(test)]
mod tests {
	use stencil_textbuf::encoding::{Eol, Meta as TextMeta, WINDOWS_1252};

	use super::*;
	use crate::files::wire::Disk;

	#[test]
	fn a_journal_gives_back_the_text_and_how_to_save_it() {
		let dir = tempfile::tempdir().unwrap();
		// Multi-byte characters across the compressor's pieces.
		let text = "héllo, wörld ✓ 🚀\r\n".repeat(40_000);
		let meta = Meta {
			path:      String::from("/tmp/some file.txt"),
			text:      TextMeta {
				encoding:      WINDOWS_1252,
				bom:           false,
				eol:           Eol::CrLf,
				newline:       Eol::CrLf,
				final_newline: true,
			},
			lossy:     false,
			read_only: false,
			clean:     false,
			restored:  false,
			disk:      Some(Disk { mtime: 7, size: 9, inode: 11, hash: 13 }),
		};
		write(dir.path(), &meta, &Rope::from(text.as_str())).unwrap();
		let journals = load(dir.path());
		assert_eq!(journals.len(), 1);
		let journal = &journals[0];
		assert_eq!(journal.rope, text.as_str());
		assert_eq!(journal.meta.path, meta.path);
		assert_eq!(journal.meta.text, meta.text);
		assert_eq!(journal.meta.disk, meta.disk);
		assert!(journal.meta.restored && !journal.meta.clean);
		// Removing it leaves nothing to restore.
		remove(dir.path(), Path::new(&meta.path));
		assert!(load(dir.path()).is_empty());
	}

	#[test]
	fn a_journal_of_the_former_encoding_is_still_read() {
		let dir = tempfile::tempdir().unwrap();
		let text = "old journal ✓\n";
		// The `TFJ1` header, as the former wire's `put_meta` laid it out:
		// length-prefixed strings, bytes for BOM, line endings, final newline,
		// a flag byte (lossy, read-only, clean, restored) and a presence byte
		// before the disk's four little-endian words.
		let mut header = Vec::new();
		let put_str = |header: &mut Vec<u8>, s: &str| {
			header.extend_from_slice(&(s.len() as u32).to_le_bytes());
			header.extend_from_slice(s.as_bytes());
		};
		put_str(&mut header, "/old/file.txt");
		put_str(&mut header, "windows-1252");
		header.extend_from_slice(&[0, 1, 1, 1, 0b0100, 1]);
		for word in [7u64, 9, 11, 13] {
			header.extend_from_slice(&word.to_le_bytes());
		}
		let mut compressor = Box::new(CompressorOxide::with_format_and_level(
			DataFormat::Raw,
			CompressionLevel::BestSpeed,
		));
		let mut scratch = vec![0; SCRATCH];
		let path = file(dir.path(), Path::new("/old/file.txt"));
		create_dir(dir.path()).unwrap();
		let mut out = File::create(&path).unwrap();
		out.write_all(MAGIC_V1).unwrap();
		out.write_all(&(header.len() as u32).to_le_bytes()).unwrap();
		out.write_all(&header).unwrap();
		compress(&mut compressor, text.as_bytes(), MZFlush::Finish, &mut scratch, &mut out).unwrap();
		drop(out);
		let journal = read(&path).unwrap();
		assert_eq!(journal.rope, text);
		assert_eq!(journal.meta.path, "/old/file.txt");
		assert_eq!(journal.meta.text, TextMeta {
			encoding:      WINDOWS_1252,
			bom:           false,
			eol:           Eol::CrLf,
			newline:       Eol::CrLf,
			final_newline: true,
		});
		assert_eq!(journal.meta.disk, Some(Disk { mtime: 7, size: 9, inode: 11, hash: 13 }));
		assert!(journal.meta.restored && !journal.meta.clean);
	}

	#[test]
	fn a_torn_journal_is_not_restored() {
		let dir = tempfile::tempdir().unwrap();
		let meta = Meta {
			path:      String::from("/x"),
			text:      TextMeta::default(),
			lossy:     false,
			read_only: false,
			clean:     false,
			restored:  false,
			disk:      None,
		};
		write(dir.path(), &meta, &Rope::from("text ".repeat(10_000).as_str())).unwrap();
		let path = file(dir.path(), Path::new("/x"));
		let bytes = fs::read(&path).unwrap();
		fs::write(&path, &bytes[..bytes.len() / 2]).unwrap();
		assert!(load(dir.path()).is_empty());
	}
}
