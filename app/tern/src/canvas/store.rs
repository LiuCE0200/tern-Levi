//! A canvas on disk: `<canvases dir>/<id>/canvas.json`, the records without
//! asset bytes (each asset listed with its id, type, pixel size and byte
//! size) and the hub's sync state, and `<id>/assets/<asset id>`, each
//! asset's bytes, written once (an asset id is its content's hash).
//!
//! Everything here blocks on the disk: the hub runs it on its worker.

use std::{
	borrow::Cow,
	collections::{BTreeMap, HashMap, HashSet},
	fs, io,
	path::{Path, PathBuf},
	sync::Arc,
	time::{Duration, SystemTime},
};

use serde::{Deserialize, Serialize};
use stencil_canvas::model::{Asset, AssetId, FORMAT, Kind, Meta, Shape, Snapshot};

use super::wire::Error;
use crate::files::disk;

/// The records' file in a canvas's directory.
const FILE: &str = "canvas.json";

/// The assets' directory in a canvas's directory.
const ASSETS: &str = "assets";

/// An asset as `canvas.json` lists it: everything but the bytes.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StoredAsset {
	/// Its id (and file name).
	id:     AssetId,
	/// Media type.
	mime:   String,
	/// Pixel width.
	width:  u32,
	/// Pixel height.
	height: u32,
	/// Its file's size in bytes.
	size:   u64,
}

/// `canvas.json` as read: a snapshot whose assets carry no bytes, and the
/// hub's sync state.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Stored {
	/// The snapshot format.
	format:  u32,
	/// Settings.
	#[serde(default)]
	meta:    Meta,
	/// Every shape.
	#[serde(default)]
	shapes:  Vec<Shape>,
	/// Every asset, without bytes.
	#[serde(default)]
	assets:  Vec<StoredAsset>,
	/// The sequence number of the last change.
	#[serde(default)]
	seq:     u64,
	/// The number of each client's last change applied.
	#[serde(default)]
	clients: BTreeMap<u64, u64>,
}

/// `canvas.json` as written (borrowing what [`Stored`] owns).
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct StoredRef<'a> {
	/// The snapshot format.
	format:  u32,
	/// Settings.
	meta:    &'a Meta,
	/// Every shape.
	shapes:  &'a [Shape],
	/// Every asset, without bytes.
	assets:  Vec<StoredAsset>,
	/// The sequence number of the last change.
	seq:     u64,
	/// The number of each client's last change applied.
	clients: &'a BTreeMap<u64, u64>,
}

/// A canvas as stored.
#[derive(Debug, Default)]
pub struct Canvas {
	/// Its records, asset bytes and all.
	pub snapshot: Snapshot,
	/// The sequence number of the last change.
	pub seq:      u64,
	/// The number of each client's last change applied.
	pub clients:  HashMap<u64, u64>,
}

/// A save: what to write.
pub struct Save {
	/// The canvas's directory.
	pub dir:      PathBuf,
	/// Its records (asset bytes shared, not copied).
	pub snapshot: Snapshot,
	/// The sequence number of the last change.
	pub seq:      u64,
	/// The number of each client's last change applied.
	pub clients:  BTreeMap<u64, u64>,
	/// The assets whose files may not exist yet.
	pub fresh:    Vec<(AssetId, Arc<[u8]>)>,
}

/// Creates `dir` (and its parents) private to this user.
fn create_dir(dir: &Path) -> io::Result<()> {
	stencil_os::fs::private_dirs().recursive(true).create(dir)
}

/// The asset ids `shapes` show.
fn referenced(shapes: &[Shape]) -> HashSet<AssetId> {
	shapes
		.iter()
		.filter_map(|s| match &s.kind {
			Kind::Image(image) => Some(image.asset),
			_ => None,
		})
		.collect()
}

/// Loads the canvas in `dir`, creating it (empty) when there is none.
///
/// Assets no shape shows are dropped, their files removed, as are files in
/// `assets/` the canvas does not list (a save that never finished); an
/// asset whose file is gone is dropped from the records.
pub fn load(dir: &Path) -> Result<Canvas, Error> {
	let _span = tracing::debug_span!("canvas_load", path = %dir.display()).entered();
	let file = dir.join(FILE);
	let bytes = match fs::read(&file) {
		Ok(bytes) => bytes,
		Err(error) if error.kind() == io::ErrorKind::NotFound => {
			let canvas = Canvas {
				snapshot: Snapshot { format: FORMAT, ..Snapshot::default() },
				..Canvas::default()
			};
			write(&Save {
				dir:      dir.to_path_buf(),
				snapshot: canvas.snapshot.clone(),
				seq:      0,
				clients:  BTreeMap::new(),
				fresh:    Vec::new(),
			})
			.map_err(|error| Error::Io(error.to_string()))?;
			return Ok(canvas);
		},
		Err(error) => return Err(Error::Io(error.to_string())),
	};
	let stored: Stored =
		serde_json::from_slice(&bytes).map_err(|error| Error::Unreadable(error.to_string()))?;
	if stored.format > FORMAT {
		return Err(Error::Unreadable(stencil_i18n::tr!(
			"cli.canvas_store.format_is_newer_than_this_version_reads",
			value_1 = stencil_i18n::Arg::display(&stored.format),
			FORMAT = stencil_i18n::Arg::display(&FORMAT),
		)));
	}
	let shown = referenced(&stored.shapes);
	let assets_dir = dir.join(ASSETS);
	let mut assets = Vec::with_capacity(stored.assets.len());
	for asset in stored.assets {
		if !shown.contains(&asset.id) {
			continue;
		}
		let path = assets_dir.join(asset.id.to_string());
		match fs::read(&path) {
			Ok(bytes) => assets.push(Asset {
				id:     asset.id,
				mime:   asset.mime,
				width:  asset.width,
				height: asset.height,
				bytes:  Arc::from(bytes),
			}),
			Err(error) if error.kind() == io::ErrorKind::NotFound => {
				tracing::warn!(path = %path.display(), "canvas asset missing; dropped");
			},
			Err(error) => return Err(Error::Io(format!("{}: {error}", path.display()))),
		}
	}
	let kept: HashSet<AssetId> = assets.iter().map(|a| a.id).collect();
	remove_assets_but(&assets_dir, &kept);
	Ok(Canvas {
		snapshot: Snapshot { format: FORMAT, meta: stored.meta, shapes: stored.shapes, assets },
		seq:      stored.seq,
		clients:  stored.clients.into_iter().collect(),
	})
}

/// Removes the files in `dir` that are not the assets `keep`.
fn remove_assets_but(dir: &Path, keep: &HashSet<AssetId>) {
	let entries = match fs::read_dir(dir) {
		Ok(entries) => entries,
		Err(error) => {
			if error.kind() != io::ErrorKind::NotFound {
				tracing::warn!(path = %dir.display(), error = %error, "cannot list canvas assets");
			}
			return;
		},
	};
	for entry in entries.flatten() {
		let path = entry.path();
		let named = path
			.file_name()
			.and_then(|n| n.to_str())
			.and_then(|n| u128::from_str_radix(n, 16).ok())
			.is_some_and(|id| keep.contains(&AssetId(id)));
		if !named && let Err(error) = fs::remove_file(&path) {
			tracing::warn!(path = %path.display(), error = %error, "cannot remove canvas asset");
		}
	}
}

/// Writes `save`: its fresh assets that have no file yet, then
/// `canvas.json` (each atomically).
pub fn write(save: &Save) -> io::Result<()> {
	let _span = tracing::debug_span!("canvas_save", path = %save.dir.display(),
		shapes = save.snapshot.shapes.len())
	.entered();
	let assets_dir = save.dir.join(ASSETS);
	create_dir(&assets_dir)?;
	for (id, bytes) in &save.fresh {
		let path = assets_dir.join(id.to_string());
		if !path.exists() {
			disk::save(&path, [Cow::Borrowed(&bytes[..])])?;
		}
	}
	let stored = StoredRef {
		format:  FORMAT,
		meta:    &save.snapshot.meta,
		shapes:  &save.snapshot.shapes,
		assets:  save
			.snapshot
			.assets
			.iter()
			.map(|a| StoredAsset {
				id:     a.id,
				mime:   a.mime.clone(),
				width:  a.width,
				height: a.height,
				size:   a.bytes.len() as u64,
			})
			.collect(),
		seq:     save.seq,
		clients: &save.clients,
	};
	let json = serde_json::to_vec(&stored).map_err(io::Error::other)?;
	disk::save(&save.dir.join(FILE), [Cow::Owned(json)]).map(drop)
}

/// Removes canvas directory `dir` and everything in it.
pub fn remove(dir: &Path) {
	if let Err(error) = fs::remove_dir_all(dir)
		&& error.kind() != io::ErrorKind::NotFound
	{
		tracing::warn!(path = %dir.display(), error = %error, "cannot delete canvas");
	}
}

/// The ids of the canvases in `root` whose id is not in `keep` and whose
/// records were not written for `age`.
pub fn orphans(root: &Path, keep: &[String], age: Duration) -> Vec<String> {
	let entries = match fs::read_dir(root) {
		Ok(entries) => entries,
		Err(error) => {
			if error.kind() != io::ErrorKind::NotFound {
				tracing::warn!(path = %root.display(), error = %error, "cannot list orphan canvases");
			}
			return Vec::new();
		},
	};
	let now = SystemTime::now();
	let mut orphans = Vec::new();
	for entry in entries.flatten() {
		let dir = entry.path();
		let Some(id) = dir.file_name().and_then(|n| n.to_str()) else {
			continue;
		};
		if super::canvas_id(&format!("{}{id}", super::CANVAS_PREFIX)).is_none()
			|| keep.iter().any(|k| k == id)
		{
			continue;
		}
		let written = fs::metadata(dir.join(FILE))
			.or_else(|_| fs::metadata(&dir))
			.and_then(|m| m.modified());
		let old = match written {
			Ok(at) => now.duration_since(at).is_ok_and(|d| d >= age),
			Err(error) => {
				tracing::warn!(path = %dir.display(), error = %error,
					"cannot read orphan canvas metadata");
				false
			},
		};
		if old {
			orphans.push(id.to_owned());
		}
	}
	orphans
}
