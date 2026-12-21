//! Tree patches: a build's unpacked package made from the files of the
//! build installed, so an update downloads only what changed.
//!
//! The build service makes one per pair of builds of a target (`patch`
//! with format `tree` in its answer). Its bytes:
//!
//! - `TREEPAT1`, then the manifest's length (`u32`, little-endian), the
//!   manifest (JSON), and the blob area;
//! - the manifest lists every entry unpacking the new archive yields, in
//!   archive order, each folder before what it holds: folders and symlinks as
//!   they are, files from a file of the old package (`from`, checked against
//!   its SHA-256), a blob, or both;
//! - a blob is an `HDiffPatch` single-stream patch (`hdiffz -m-6 -SD
//!   -c-zstd-21-24`) from the `from` file, or from nothing without one; a file
//!   with a `from` and no blob is a copy of it.
//!
//! [`reconstruct`] builds the package in a folder, checking every file it
//! writes against the manifest's size and SHA-256, and reports the bytes it
//! has written of the package's. A file the caller leaves out is neither
//! written nor looked for among the installed files.

use std::{
	collections::HashSet,
	fs::{self, File},
	io::{self, BufWriter, Cursor, Read, Seek, SeekFrom, Write},
	path::{Path, PathBuf},
	time::Instant,
};

use serde::Deserialize;
use sha2::{Digest, Sha256};
use stencil_encoding::hex;
use stencil_os::fs::LinkTo;

use super::{PROGRESS_EVERY, is_sha256};

/// The container's first bytes.
const MAGIC: &[u8; 8] = b"TREEPAT1";

/// The largest manifest read (a package lists a few hundred entries); the
/// build service makes none larger (`treeManifestMaxLen`, the platform repo's
/// apps/build).
const MANIFEST_MAX: u32 = 16 << 20;

/// The manifest.
#[derive(Deserialize)]
struct Manifest {
	entries: Vec<Entry>,
}

/// An entry of the new package.
#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
enum Entry {
	/// A folder.
	Dir {
		path: String,
		/// Unix permission bits.
		mode: u32,
	},
	/// A symlink.
	Symlink { path: String, target: String },
	/// A file.
	File {
		path:   String,
		/// Unix permission bits.
		mode:   u32,
		size:   u64,
		/// Lowercase hex.
		sha256: String,
		#[serde(default)]
		from:   Option<Origin>,
		#[serde(default)]
		patch:  Option<Blob>,
	},
}

impl Entry {
	/// Its archive path.
	fn path(&self) -> &str {
		match self {
			Self::Dir { path, .. } | Self::Symlink { path, .. } | Self::File { path, .. } => path,
		}
	}
}

/// The tree digest of the package `entries` make: what a build's signed
/// manifest says of its archive's tree (`tree <digest> <target>`,
/// `tools/build/upload.sh`), defined once for both sides by
/// `tools/build/tree-digest.ts`, which computes it from the archive as the
/// build service's tree patcher reads it.
///
/// SHA-256 of `stencil.tree.v1\n`, then every entry in byte order of its
/// path, each a sequence of NUL-terminated fields: `dir`, path, mode;
/// `file`, path, mode, size, SHA-256; or `symlink`, path, target. Modes are
/// octal and sizes decimal, without leading zeros. [`check`] refuses NULs in
/// paths and targets, so the fields can't run into each other.
fn digest(entries: &[Entry]) -> String {
	let mut sorted: Vec<&Entry> = entries.iter().collect();
	sorted.sort_unstable_by(|a, b| a.path().as_bytes().cmp(b.path().as_bytes()));
	let mut hasher = Sha256::new();
	hasher.update(b"stencil.tree.v1\n");
	let mut field = |bytes: &[u8]| {
		hasher.update(bytes);
		hasher.update([0]);
	};
	for entry in sorted {
		match entry {
			Entry::Dir { path, mode } => {
				field(b"dir");
				field(path.as_bytes());
				field(format!("{mode:o}").as_bytes());
			},
			Entry::File { path, mode, size, sha256, .. } => {
				field(b"file");
				field(path.as_bytes());
				field(format!("{mode:o}").as_bytes());
				field(size.to_string().as_bytes());
				field(sha256.as_bytes());
			},
			Entry::Symlink { path, target } => {
				field(b"symlink");
				field(path.as_bytes());
				field(target.as_bytes());
			},
		}
	}
	hex::encode(&hasher.finalize())
}

/// The old package's file a new one starts from.
#[derive(Deserialize)]
struct Origin {
	/// Its path in the old archive.
	path:   String,
	sha256: String,
}

/// A blob in the blob area.
#[derive(Deserialize)]
struct Blob {
	/// From the blob area's start.
	offset: u64,
	length: u64,
}

/// Builds the package the tree patch in file `patch` describes in `root`,
/// an empty folder, once its entries are exactly the signed tree `tree`
/// ([`digest`]): `source` names where the old package's file at an
/// archive path is installed (`None`: nowhere), and only the files whose
/// archive path `keep` takes are written, resolved and counted (folders and
/// symlinks always are).
///
/// The whole manifest is checked before anything is written: paths that
/// are relative, `/`-separated and stay inside `root`, every folder listed
/// before what it holds, each file with a `from` or a blob in the blob
/// area. Then each `from` file is checked against its SHA-256 before use
/// and each file written against its size and SHA-256.
///
/// `progress` hears the bytes written so far and the package's files' in
/// all: at the start, at most every [`PROGRESS_EVERY`] while it writes, and
/// once done.
///
/// # Errors
/// What is wrong; `root` then holds a part of the package.
pub fn reconstruct(
	patch: &Path,
	tree: &str,
	source: &dyn Fn(&str) -> Option<PathBuf>,
	keep: &dyn Fn(&str) -> bool,
	root: &Path,
	progress: &mut dyn FnMut(u64, u64),
) -> Result<(), String> {
	let _span = tracing::debug_span!("update_tree_patch").entered();
	let mut file = File::open(patch).map_err(|e| format!("{}: {e}", patch.display()))?;
	let (entries, blobs) = read(&mut file).map_err(|e| {
		stencil_i18n::tr!("cli.update_tree.the_update_s_patch", e = stencil_i18n::Arg::display(&e),)
	})?;
	if digest(&entries) != tree {
		return Err(
			stencil_i18n::tr!("cli.update_tree.it_doesn_t_make_the_package_stencil_signed")
				.into_owned(),
		);
	}
	let total = entries
		.iter()
		.filter_map(|entry| match entry {
			Entry::File { path, size, .. } => keep(path).then_some(*size),
			Entry::Dir { .. } | Entry::Symlink { .. } => None,
		})
		.fold(0u64, u64::saturating_add);
	tracing::info!(bytes = total, "update rebuild from patch started");
	progress(0, total);
	let mut meter = Meter { done: 0, total, reported: Instant::now(), report: progress };
	let mut dirs = Vec::new();
	for entry in &entries {
		match entry {
			Entry::Dir { path, mode } => {
				let dest = root.join(path);
				fs::create_dir(&dest).map_err(|e| format!("{}: {e}", dest.display()))?;
				dirs.push((dest, *mode));
			},
			Entry::Symlink { path, target } => {
				let dest = root.join(path);
				let to = if cfg!(windows) && names_folder(&entries, path, target) {
					LinkTo::Dir
				} else {
					LinkTo::File
				};
				// Windows keeps a symlink's target as written and resolves it
				// only by `\`; archives separate with `/`.
				#[cfg(windows)]
				let target = &target.replace('/', "\\");
				stencil_os::fs::symlink(target, &dest, to)
					.map_err(|e| format!("{}: {e}", dest.display()))?;
			},
			Entry::File { path, .. } if !keep(path) => {},
			Entry::File { path, mode, size, sha256, from, patch: blob } => {
				let dest = root.join(path);
				let blob = blob
					.as_ref()
					.map(|b| (&mut file, blobs + b.offset, b.length));
				write_file(&dest, from.as_ref(), blob, source, &mut meter)
					.and_then(|(len, digest)| {
						if len == *size && digest == *sha256 {
							Ok(())
						} else {
							Err(
								stencil_i18n::tr!("cli.update_tree.it_doesn_t_match_its_checksum")
									.into_owned(),
							)
						}
					})
					.map_err(|e| {
						stencil_i18n::tr!(
							"cli.update_tree.couldn_t_make_from_the_patch",
							path = stencil_i18n::Arg::display(&path),
							e = stencil_i18n::Arg::display(&e),
						)
					})?;
				set_mode(&dest, *mode).map_err(|e| format!("{}: {e}", dest.display()))?;
			},
		}
	}
	// Folder modes last: a read-only one would refuse its entries.
	for (dest, mode) in dirs.iter().rev() {
		set_mode(dest, *mode).map_err(|e| format!("{}: {e}", dest.display()))?;
	}
	(meter.report)(total, total);
	tracing::debug!(entries = entries.len(), "update tree patch applied");
	Ok(())
}

/// Reads and checks the container's manifest: its entries and where the
/// blob area starts.
fn read(file: &mut (impl Read + Seek)) -> Result<(Vec<Entry>, u64), String> {
	let len = file.seek(SeekFrom::End(0)).map_err(|e| e.to_string())?;
	file.rewind().map_err(|e| e.to_string())?;
	let mut head = [0; 12];
	file
		.read_exact(&mut head)
		.map_err(|_| stencil_i18n::tr!("cli.update_tree.too_short").into_owned())?;
	if &head[..8] != MAGIC {
		return Err(stencil_i18n::tr!("cli.update_tree.not_a_tree_patch").into_owned());
	}
	let size = u32::from_le_bytes([head[8], head[9], head[10], head[11]]);
	if size > MANIFEST_MAX || 12 + u64::from(size) > len {
		return Err(stencil_i18n::tr!("cli.update_tree.its_manifest_overruns_it").into_owned());
	}
	let mut json = vec![0; size as usize];
	file.read_exact(&mut json).map_err(|e| e.to_string())?;
	let manifest: Manifest = serde_json::from_slice(&json).map_err(|e| {
		stencil_i18n::tr!(
			"cli.update_tree.its_manifest_is_invalid",
			e = stencil_i18n::Arg::display(&e),
		)
	})?;
	let blobs = 12 + u64::from(size);
	check(&manifest.entries, len - blobs)?;
	Ok((manifest.entries, blobs))
}

/// Checks the entries describe a package inside its folder whose blobs lie
/// in a blob area of `blob_area` bytes.
fn check(entries: &[Entry], blob_area: u64) -> Result<(), String> {
	let mut dirs = HashSet::new();
	let mut seen = HashSet::new();
	for entry in entries {
		let path = entry.path();
		if !safe(path) {
			return Err(stencil_i18n::tr!(
				"cli.update_tree.it_names_a_path_tern_won_t",
				path_formatted = format!("{:?}", path),
			));
		}
		if let Some((parent, _)) = path.rsplit_once('/')
			&& !dirs.contains(parent)
		{
			return Err(stencil_i18n::tr!(
				"cli.update_tree.comes_before_its_folder",
				path = stencil_i18n::Arg::display(&path),
			));
		}
		if !seen.insert(path) {
			return Err(stencil_i18n::tr!(
				"cli.update_tree.it_lists_twice",
				path = stencil_i18n::Arg::display(&path),
			));
		}
		match entry {
			Entry::Dir { .. } => {
				dirs.insert(path);
			},
			Entry::Symlink { target, .. } => {
				if target.is_empty() || target.contains('\0') {
					return Err(stencil_i18n::tr!(
						"cli.update_tree.links_to_nothing",
						path = stencil_i18n::Arg::display(&path),
					));
				}
			},
			Entry::File { sha256, from, patch, .. } => {
				if !is_sha256(sha256) || from.as_ref().is_some_and(|f| !is_sha256(&f.sha256)) {
					return Err(stencil_i18n::tr!(
						"cli.update_tree.has_no_sha",
						path = stencil_i18n::Arg::display(&path),
					));
				}
				if let Some(from) = from
					&& !safe(&from.path)
				{
					return Err(stencil_i18n::tr!(
						"cli.update_tree.starts_from_a_path_tern_won_t",
						path = stencil_i18n::Arg::display(&path),
						value_2_formatted = format!("{:?}", from.path),
					));
				}
				match patch {
					Some(blob)
						if blob
							.offset
							.checked_add(blob.length)
							.is_none_or(|end| end > blob_area) =>
					{
						return Err(stencil_i18n::tr!(
							"cli.update_tree.s_blob_overruns_the_patch",
							path = stencil_i18n::Arg::display(&path),
						));
					},
					None if from.is_none() => {
						return Err(stencil_i18n::tr!(
							"cli.update_tree.has_no_contents",
							path = stencil_i18n::Arg::display(&path),
						));
					},
					_ => {},
				}
			},
		}
	}
	Ok(())
}

/// Whether archive path `path` is relative, `/`-separated and stays inside
/// its folder: no empty, `.` or `..` component, no backslash, colon (a
/// Windows drive) or NUL.
fn safe(path: &str) -> bool {
	!path.is_empty()
		&& !path.contains(['\\', ':', '\0'])
		&& path
			.split('/')
			.all(|c| !c.is_empty() && c != "." && c != "..")
}

/// Writes the new file `dest`: `from` (the old package's file, found with
/// `source`) patched with `blob` (the patch file, the blob's start and
/// length) or copied, or `blob` applied to nothing, counting what it writes
/// on `meter`. Its size and SHA-256.
fn write_file(
	dest: &Path,
	from: Option<&Origin>,
	blob: Option<(&mut File, u64, u64)>,
	source: &dyn Fn(&str) -> Option<PathBuf>,
	meter: &mut Meter<'_>,
) -> Result<(u64, String), String> {
	let old = match from {
		Some(from) => {
			let path = source(&from.path).ok_or_else(|| {
				stencil_i18n::tr!(
					"cli.update_tree.isn_t_installed_here",
					value_1 = stencil_i18n::Arg::display(&from.path),
				)
			})?;
			let mut old = File::open(&path).map_err(|e| format!("{}: {e}", path.display()))?;
			let digest = sha256_of(&mut old).map_err(|e| format!("{}: {e}", path.display()))?;
			if digest != from.sha256 {
				return Err(stencil_i18n::tr!(
					"cli.update_tree.isn_t_the_file_the_patch_starts",
					value_1 = stencil_i18n::Arg::display(&(path.display())),
				));
			}
			old.rewind()
				.map_err(|e| format!("{}: {e}", path.display()))?;
			Some(old)
		},
		None => None,
	};
	let out = File::create_new(dest).map_err(|e| format!("{}: {e}", dest.display()))?;
	let mut out = Digesting {
		inner: BufWriter::with_capacity(256 * 1024, out),
		hasher: Sha256::new(),
		len: 0,
		meter,
	};
	match (old, blob) {
		(Some(mut old), Some((file, start, len))) => {
			stencil_hpatch::apply(&mut old, &mut Section::new(file, start, len), &mut out)
				.map_err(|e| e.to_string())?;
		},
		(None, Some((file, start, len))) => {
			stencil_hpatch::apply(&mut Cursor::new([]), &mut Section::new(file, start, len), &mut out)
				.map_err(|e| e.to_string())?;
		},
		(Some(mut old), None) => {
			io::copy(&mut old, &mut out).map_err(|e| e.to_string())?;
		},
		(None, None) => {
			return Err(stencil_i18n::tr!("cli.update_tree.it_has_no_contents").into_owned());
		},
	}
	out.flush().map_err(|e| e.to_string())?;
	Ok((out.len, hex::encode(&out.hasher.finalize())))
}

/// `file`'s SHA-256, lowercase hex, read from where it stands.
fn sha256_of(file: &mut File) -> io::Result<String> {
	let mut hasher = Sha256::new();
	let mut buf = vec![0; 256 * 1024];
	loop {
		let n = file.read(&mut buf)?;
		if n == 0 {
			return Ok(hex::encode(&hasher.finalize()));
		}
		hasher.update(&buf[..n]);
	}
}

/// The bytes of the package written so far, reported at most every
/// [`PROGRESS_EVERY`].
struct Meter<'a> {
	/// Bytes written.
	done:     u64,
	/// The package's files' bytes in all.
	total:    u64,
	/// When `report` last heard.
	reported: Instant,
	/// Hears the bytes written and in all.
	report:   &'a mut dyn FnMut(u64, u64),
}

impl Meter<'_> {
	/// Counts `n` more bytes written, reporting them when it is time.
	fn add(&mut self, n: usize) {
		self.done = self.done.saturating_add(n as u64);
		if self.reported.elapsed() >= PROGRESS_EVERY {
			self.reported = Instant::now();
			(self.report)(self.done.min(self.total), self.total);
		}
	}
}

/// A writer that hashes and counts what passes through it, telling `meter`.
struct Digesting<'a, 'b, W> {
	inner:  W,
	hasher: Sha256,
	len:    u64,
	meter:  &'a mut Meter<'b>,
}

impl<W: Write> Write for Digesting<'_, '_, W> {
	fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
		let n = self.inner.write(buf)?;
		self.hasher.update(&buf[..n]);
		self.len += n as u64;
		self.meter.add(n);
		Ok(n)
	}

	fn flush(&mut self) -> io::Result<()> {
		self.inner.flush()
	}
}

/// `len` bytes of `file` from `start`, as a reader of their own.
struct Section<'a> {
	file:  &'a mut File,
	start: u64,
	len:   u64,
	/// The position in the section.
	pos:   u64,
	/// Whether `file` stands at `start + pos`.
	there: bool,
}

impl<'a> Section<'a> {
	const fn new(file: &'a mut File, start: u64, len: u64) -> Self {
		Self { file, start, len, pos: 0, there: false }
	}
}

impl Read for Section<'_> {
	fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
		let left = self.len.saturating_sub(self.pos);
		let want = buf.len().min(usize::try_from(left).unwrap_or(usize::MAX));
		if want == 0 {
			return Ok(0);
		}
		if !self.there {
			self.file.seek(SeekFrom::Start(self.start + self.pos))?;
			self.there = true;
		}
		let n = self.file.read(&mut buf[..want])?;
		self.pos += n as u64;
		Ok(n)
	}
}

impl Seek for Section<'_> {
	fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
		let pos = match to {
			SeekFrom::Start(p) => Some(p),
			SeekFrom::End(d) => self.len.checked_add_signed(d),
			SeekFrom::Current(d) => self.pos.checked_add_signed(d),
		}
		.ok_or_else(|| {
			io::Error::new(
				io::ErrorKind::InvalidInput,
				stencil_i18n::tr!("cli.update_tree.seek_before_the_start").into_owned(),
			)
		})?;
		if pos != self.pos {
			self.pos = pos;
			self.there = false;
		}
		Ok(pos)
	}
}

/// Whether symlink `path`'s `target`, resolved from the link's folder, is one
/// of the package's folders in `entries`; an absolute target, or one that
/// leaves the package, is none of them.
fn names_folder(entries: &[Entry], path: &str, target: &str) -> bool {
	if target.starts_with(['/', '\\']) || target.contains(':') {
		return false;
	}
	let mut parts: Vec<&str> = path.split('/').collect();
	parts.pop();
	for part in target.split(['/', '\\']) {
		match part {
			"" | "." => {},
			".." => {
				if parts.pop().is_none() {
					return false;
				}
			},
			part => parts.push(part),
		}
	}
	let resolved = parts.join("/");
	entries
		.iter()
		.any(|entry| matches!(entry, Entry::Dir { path, .. } if *path == resolved))
}

/// Gives `path` the permission bits of `mode` (Unix; elsewhere nothing).
#[cfg_attr(
	not(unix),
	expect(
		clippy::missing_const_for_fn,
		clippy::unnecessary_wraps,
		reason = "only Unix sets permission bits and can fail"
	)
)]
fn set_mode(path: &Path, mode: u32) -> io::Result<()> {
	#[cfg(unix)]
	{
		use std::os::unix::fs::PermissionsExt as _;
		fs::set_permissions(path, fs::Permissions::from_mode(mode & 0o777))
	}
	#[cfg(not(unix))]
	{
		let _ = (path, mode);
		Ok(())
	}
}

#[cfg(test)]
pub mod tests {
	use serde_json::{Value, json};

	use super::*;

	/// The fixtures (`tests/fixtures/update`): `a.bin` → `b.bin` and the
	/// empty file → `c.bin`, each by `hdiffz -m-6 -SD -c-zstd-21-24`
	/// (`HDiffPatch` v5.1.3).
	pub const A: &[u8] = include_bytes!("../../tests/fixtures/update/a.bin");
	pub const B: &[u8] = include_bytes!("../../tests/fixtures/update/b.bin");
	pub const C: &[u8] = include_bytes!("../../tests/fixtures/update/c.bin");
	pub const A_B: &[u8] = include_bytes!("../../tests/fixtures/update/a-b.hdiff");
	pub const TO_C: &[u8] = include_bytes!("../../tests/fixtures/update/c.hdiff");

	/// A tree patch of `entries` over `blobs`, laid out as the build service
	/// writes one.
	pub fn container(entries: &Value, blobs: &[&[u8]]) -> Vec<u8> {
		let manifest = serde_json::to_vec(&json!({ "entries": entries })).expect("json");
		let mut out = MAGIC.to_vec();
		out.extend_from_slice(&u32::try_from(manifest.len()).expect("len").to_le_bytes());
		out.extend_from_slice(&manifest);
		for blob in blobs {
			out.extend_from_slice(blob);
		}
		out
	}

	/// The tree digest of the patch at `patch`'s entries; empty when it
	/// has none to take (an invalid patch, which [`reconstruct`] refuses
	/// anyway).
	pub fn digest_at(patch: &Path) -> String {
		let container = fs::read(patch).expect("patch");
		read(&mut Cursor::new(container)).map_or_default(|(entries, _)| digest(&entries))
	}

	/// The tree digest of the tree patch `container`'s entries.
	pub fn digest_of(container: &[u8]) -> String {
		digest(&read(&mut Cursor::new(container)).expect("a tree patch").0)
	}

	/// The build service's tree patches of the cross-implementation vector
	/// (`tree-vector.tar.gz` and `.zip`, patched from themselves by the
	/// platform repo's apps/build treepatch.go), and the digests
	/// `tools/build/tree-digest.ts` makes of the archives
	/// (`tree-digest.test.ts`).
	const VECTOR: [(&[u8], &str); 2] = [
		(
			include_bytes!("../../tests/fixtures/update/tree-vector.tar.gz.treepatch"),
			"ab1d0b3e6dc0006090d00ee1711a824e47fa6e9ec93aea0eb6cc8a4645d8ef68",
		),
		(
			include_bytes!("../../tests/fixtures/update/tree-vector.zip.treepatch"),
			"2f156bd6f63df4cddefb09e9e744e6e08d124fb61b4a4c189e3a223baa672de8",
		),
	];

	#[test]
	fn the_build_services_patches_digest_to_what_ci_signs() {
		for (patch, expected) in VECTOR {
			assert_eq!(digest_of(patch), expected);
		}
	}

	#[test]
	fn the_digest_ignores_order_and_covers_every_field() {
		let entries = |list: Value| -> Vec<Entry> { serde_json::from_value(list).expect("entries") };
		let tree = json!([
			{ "path": "tern", "type": "dir", "mode": 0o755 },
			file("tern/tern", b"new", None, Some((0, 1))),
			{ "path": "tern/link", "type": "symlink", "target": "tern" },
		]);
		let signed = digest(&entries(tree.clone()));
		let mut reversed = tree.as_array().expect("array").clone();
		reversed.reverse();
		assert_eq!(digest(&entries(Value::Array(reversed))), signed);
		// How a file came to be isn't the tree.
		let mut copied = tree.clone();
		copied[1] = file("tern/tern", b"new", Some(("tern/old", b"new")), None);
		assert_eq!(digest(&entries(copied)), signed);
		for (at, field, value) in [
			(0, "mode", json!(0o700)),
			(0, "path", json!("tern2")),
			(1, "mode", json!(0o644)),
			(1, "size", json!(4)),
			(1, "sha256", json!(sha(b"old"))),
			(1, "path", json!("tern/tern2")),
			(2, "target", json!("tern2")),
			(2, "type", json!("file")),
		] {
			let mut changed = tree.clone();
			changed[at][field] = value;
			if field == "type" {
				changed[at] = file("tern/link", b"tern", None, Some((0, 1)));
			}
			assert_ne!(digest(&entries(changed)), signed, "{at} {field}");
		}
		let mut fewer = tree;
		fewer.as_array_mut().expect("array").pop();
		assert_ne!(digest(&entries(fewer)), signed);
	}

	/// `bytes`' SHA-256, lowercase hex.
	pub fn sha(bytes: &[u8]) -> String {
		hex::encode(&Sha256::digest(bytes))
	}

	/// A file entry from `from` (its contents `old`) patched by the blob at
	/// `blob`, making `new`.
	pub fn file(
		path: &str,
		new: &[u8],
		from: Option<(&str, &[u8])>,
		blob: Option<(usize, usize)>,
	) -> Value {
		let mut entry = json!({
			"path": path, "type": "file", "mode": 0o755, "size": new.len(), "sha256": sha(new),
		});
		if let Some((path, old)) = from {
			entry["from"] = json!({ "path": path, "sha256": sha(old) });
		}
		if let Some((offset, length)) = blob {
			entry["patch"] = json!({ "offset": offset, "length": length });
		}
		entry
	}

	/// The old package unpacked in `<tmp>/old`, the new one's folder
	/// `<tmp>/new` (empty), the patch written to `<tmp>/patch`.
	struct Case {
		_tmp: tempfile::TempDir,
		old:  PathBuf,
		new:  PathBuf,
	}

	impl Case {
		fn new() -> Self {
			let tmp = tempfile::tempdir().expect("tmp");
			let (old, new) = (tmp.path().join("old"), tmp.path().join("new"));
			fs::create_dir_all(old.join("pkg")).expect("mkdir");
			fs::create_dir(&new).expect("mkdir");
			fs::write(old.join("pkg/tern"), A).expect("write");
			fs::write(old.join("pkg/keep.txt"), "kept").expect("write");
			fs::write(old.join("pkg/gone.txt"), "removed").expect("write");
			Self { _tmp: tmp, old, new }
		}

		fn apply(&self, entries: &Value, blobs: &[&[u8]]) -> Result<(), String> {
			let patch = self.old.with_file_name("patch");
			fs::write(&patch, container(entries, blobs)).expect("write");
			let old = self.old.clone();
			reconstruct(
				&patch,
				&digest_at(&patch),
				&|p| Some(old.join(p)),
				&|_| true,
				&self.new,
				&mut |_, _| {},
			)
		}
	}

	fn entries() -> Value {
		json!([
			{ "path": "pkg", "type": "dir", "mode": 0o755 },
			file("pkg/tern", B, Some(("pkg/tern", A)), Some((0, A_B.len()))),
			file("pkg/keep.txt", b"kept", Some(("pkg/keep.txt", b"kept")), None),
			{ "path": "pkg/sub", "type": "dir", "mode": 0o700 },
			file("pkg/sub/new.bin", C, None, Some((A_B.len(), TO_C.len()))),
			{ "path": "pkg/link", "type": "symlink", "target": "sub/new.bin" },
		])
	}

	#[test]
	fn rebuilds_changed_unchanged_new_and_removed_files() {
		let case = Case::new();
		case.apply(&entries(), &[A_B, TO_C]).expect("apply");
		let new = &case.new;
		assert_eq!(fs::read(new.join("pkg/tern")).expect("tern"), B);
		assert_eq!(fs::read(new.join("pkg/keep.txt")).expect("keep"), b"kept");
		assert_eq!(fs::read(new.join("pkg/sub/new.bin")).expect("new"), C);
		assert!(!new.join("pkg/gone.txt").exists());
		assert_eq!(fs::read_link(new.join("pkg/link")).expect("link"), Path::new("sub/new.bin"));
		assert_eq!(fs::read(new.join("pkg/link")).expect("through link"), C);
		#[cfg(unix)]
		{
			use std::os::unix::fs::PermissionsExt as _;
			let mode = |p: &str| {
				fs::metadata(new.join(p))
					.expect("meta")
					.permissions()
					.mode()
					& 0o777
			};
			assert_eq!(mode("pkg/tern"), 0o755);
			assert_eq!(mode("pkg/sub"), 0o700);
		}
		// The old package is untouched.
		assert_eq!(fs::read(case.old.join("pkg/tern")).expect("old"), A);
	}

	#[test]
	fn reports_the_bytes_written_up_to_the_whole_package() {
		let case = Case::new();
		let patch = case.old.with_file_name("patch");
		fs::write(&patch, container(&entries(), &[A_B, TO_C])).expect("write");
		let mut seen = Vec::new();
		reconstruct(
			&patch,
			&digest_at(&patch),
			&|p| Some(case.old.join(p)),
			&|_| true,
			&case.new,
			&mut |done, total| {
				seen.push((done, total));
			},
		)
		.expect("apply");
		let total = (B.len() + b"kept".len() + C.len()) as u64;
		assert_eq!(seen.first(), Some(&(0, total)));
		assert_eq!(seen.last(), Some(&(total, total)));
		assert!(seen.array_windows().all(|[a, b]| a.0 <= b.0 && a.1 == b.1));
	}

	#[test]
	fn files_left_out_are_neither_resolved_written_nor_counted() {
		let case = Case::new();
		let mut entries = entries();
		let missing = file("pkg/LICENSE", b"new", Some(("pkg/LICENSE", b"old")), None);
		entries.as_array_mut().expect("array").push(missing);
		assert!(case.apply(&entries, &[A_B, TO_C]).is_err(), "the installed file is missing");

		let case = Case::new();
		let patch = case.old.with_file_name("patch");
		fs::write(&patch, container(&entries, &[A_B, TO_C])).expect("write");
		let mut seen = Vec::new();
		let keep = |path: &str| path != "pkg/LICENSE";
		reconstruct(
			&patch,
			&digest_at(&patch),
			&|p| Some(case.old.join(p)),
			&keep,
			&case.new,
			&mut |done, total| {
				seen.push((done, total));
			},
		)
		.expect("apply");
		assert!(!case.new.join("pkg/LICENSE").exists());
		assert_eq!(fs::read(case.new.join("pkg/tern")).expect("tern"), B);
		assert_eq!(fs::read(case.new.join("pkg/sub/new.bin")).expect("new"), C);
		let total = (B.len() + b"kept".len() + C.len()) as u64;
		assert_eq!(seen.last(), Some(&(total, total)));
	}

	#[test]
	fn a_link_names_a_folder_only_when_its_target_resolves_to_one() {
		let entries: Vec<Entry> = serde_json::from_value(json!([
			{ "path": "pkg", "type": "dir", "mode": 0o755 },
			{ "path": "pkg/lib", "type": "dir", "mode": 0o755 },
			file("pkg/lib/x.dll", b"x", None, Some((0, 1))),
		]))
		.expect("entries");
		let folder = |path, target| names_folder(&entries, path, target);
		assert!(folder("pkg/link", "lib"));
		assert!(folder("pkg/sub/link", "../lib"));
		assert!(folder("pkg/sub/link", "..\\.\\lib\\"));
		assert!(folder("top", "pkg"));
		assert!(!folder("pkg/link", "lib/x.dll"), "a file");
		assert!(!folder("pkg/link", "../../pkg/lib"), "leaves the package");
		assert!(!folder("pkg/link", "/pkg/lib"), "absolute");
		assert!(!folder("pkg/link", "C:\\pkg\\lib"), "a drive");
		assert!(!folder("pkg/link", "missing"));
	}

	#[test]
	fn refuses_paths_that_leave_the_folder() {
		for path in ["../evil", "/evil", "pkg//evil", "pkg/./evil", "pkg\\evil", "C:evil", ""] {
			let case = Case::new();
			let entries = json!([file(path, C, None, Some((0, TO_C.len())))]);
			assert!(case.apply(&entries, &[TO_C]).is_err(), "{path:?}");
			assert_eq!(fs::read_dir(&case.new).expect("dir").count(), 0, "{path:?}");
			assert!(!case.old.with_file_name("evil").exists());
		}
		let case = Case::new();
		let entries = json!([
			{ "path": "pkg", "type": "dir", "mode": 0o755 },
			file("pkg/stolen", b"x", Some(("../../etc/passwd", b"x")), None),
		]);
		assert!(case.apply(&entries, &[]).is_err());
	}

	#[test]
	fn refuses_manifests_that_break_the_contract() {
		let case = Case::new();
		// A file before its folder.
		let early = json!([file("pkg/sub/new.bin", C, None, Some((0, TO_C.len())))]);
		assert!(case.apply(&early, &[TO_C]).is_err());
		// A file with neither a source nor a blob.
		let empty =
			json!([{ "path": "x", "type": "file", "mode": 0o644, "size": 0, "sha256": sha(b"") }]);
		assert!(case.apply(&empty, &[]).is_err());
		// A blob past the end.
		let past = json!([file("x", C, None, Some((1, TO_C.len())))]);
		assert!(case.apply(&past, &[TO_C]).is_err());
		// Nothing was written for any of them.
		assert_eq!(fs::read_dir(&case.new).expect("dir").count(), 0);
		// Not a tree patch at all.
		let patch = case.old.with_file_name("patch");
		fs::write(&patch, b"TREEPAT2\0\0\0\0").expect("write");
		assert!(
			reconstruct(&patch, &digest_at(&patch), &|_| None, &|_| true, &case.new, &mut |_, _| {})
				.is_err()
		);
	}

	#[test]
	fn refuses_installed_files_other_than_the_patch_starts_from() {
		let case = Case::new();
		fs::write(case.old.join("pkg/tern"), B).expect("write");
		assert!(case.apply(&entries(), &[A_B, TO_C]).is_err());
		assert!(!case.new.join("pkg/sub").exists());
	}

	#[test]
	fn refuses_results_that_miss_their_checksum() {
		let case = Case::new();
		let mut entries = entries();
		entries[1]["sha256"] = json!(sha(b"something else"));
		assert!(case.apply(&entries, &[A_B, TO_C]).is_err());
	}

	/// Cross-checks a tree patch from the build service on the command line:
	/// `TREEPAT_FROM` (the old archive unpacked), `TREEPAT_PATCH` (the
	/// patch) and `TREEPAT_OUT` (a folder to create) set, it builds the new
	/// package in `TREEPAT_OUT`; unset, it does nothing.
	#[test]
	fn cross_check_from_the_environment() {
		let var = |name: &str| std::env::var_os(name).map(PathBuf::from);
		let (Some(from), Some(patch), Some(out)) =
			(var("TREEPAT_FROM"), var("TREEPAT_PATCH"), var("TREEPAT_OUT"))
		else {
			return;
		};
		fs::create_dir(&out).expect("TREEPAT_OUT must be a new folder");
		reconstruct(
			&patch,
			&digest_at(&patch),
			&|p| Some(from.join(p)),
			&|_| true,
			&out,
			&mut |_, _| {},
		)
		.expect("apply");
	}
}
