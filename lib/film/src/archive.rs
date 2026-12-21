//! A take is one immutable file: independently compressed tiles followed by a
//! checksummed index. Every image has a complete tile map, not a delta chain.
//! Publishing a replacement leaves the file under an open reader intact.

use std::{
	collections::BTreeMap,
	fmt::Display,
	fs::{self, File, OpenOptions},
	io::{self, BufWriter, Read as _, Seek as _, SeekFrom, Write as _},
	path::Path,
};

use serde::{Deserialize, Serialize};
use stencil_color::Rgba8;
use stencil_gfx as gfx;
use stencil_hash::{HashMap, StableHasher, stable_hash};
use stencil_os::fs::{open_no_follow, private_dirs};
use tempfile::NamedTempFile;

const FILE: &str = "take.bin";
const MAGIC: &[u8; 8] = b"STNTAKE2";
const FOOTER: usize = MAGIC.len() + 8 + 8;
const MAX_INDEX: u64 = 256 << 20;
const SIDE: u32 = 128;
const TILE_BYTES: usize = (SIDE * SIDE * 4) as usize;

type Digest = [u8; 16];

/// A resolution-specific identity for the straight-alpha pixels of an image.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, Serialize, Deserialize)]
pub struct ImageKey(Digest);

/// One capture, with geometry in the take's CSS coordinate system.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Frame {
	/// Capture time in beats.
	pub time:    f64,
	/// Viewport width and height in CSS pixels.
	pub size:    [f32; 2],
	/// The viewport without the separately captured layers.
	pub base:    ImageKey,
	/// Named target rectangles, as left, top, width, height.
	pub anchors: BTreeMap<String, [f32; 4]>,
	/// Isolated subtrees and their original placement rectangles.
	pub layers:  BTreeMap<String, (ImageKey, [f32; 4])>,
	/// RGBA below raster selections. Their pixels stay in the base until a
	/// shot actually lifts them; unlike a DOM subtree they have no underlay.
	pub grounds: BTreeMap<String, [u8; 4]>,
}

#[derive(Serialize, Deserialize)]
struct Tile {
	digest: Digest,
	end:    u64,
}

#[derive(Serialize, Deserialize)]
struct Raster {
	size:  [u32; 2],
	tiles: Vec<u32>,
}

#[derive(Default, Serialize, Deserialize)]
struct Index {
	frames: Vec<Frame>,
	images: HashMap<ImageKey, Raster>,
	tiles:  Vec<Tile>,
}

fn error(e: impl Display) -> String {
	format!("film take: {e}")
}

fn regions([width, height]: [u32; 2]) -> impl Iterator<Item = gfx::ImageRegion> {
	(0..height).step_by(SIDE as usize).flat_map(move |y| {
		(0..width)
			.step_by(SIDE as usize)
			.map(move |x| gfx::ImageRegion {
				x,
				y,
				width: SIDE.min(width - x),
				height: SIDE.min(height - y),
			})
	})
}

fn tile_count([w, h]: [u32; 2]) -> usize {
	w.div_ceil(SIDE) as usize * h.div_ceil(SIDE) as usize
}

impl Index {
	fn end(&self, count: usize) -> u64 {
		if count == 0 {
			0
		} else {
			self.tiles[count - 1].end
		}
	}

	fn validate(&self, data_len: u64) -> Result<(), String> {
		let mut start = 0;
		let limit = zstd::zstd_safe::compress_bound(TILE_BYTES) as u64;
		for tile in &self.tiles {
			if tile.end <= start || tile.end - start > limit {
				return Err(error("invalid tile extent"));
			}
			start = tile.end;
		}
		if start != data_len {
			return Err(error("truncated tile data"));
		}
		for raster in self.images.values() {
			if raster.size.contains(&0)
				|| raster.tiles.len() != tile_count(raster.size)
				|| raster
					.tiles
					.iter()
					.any(|&id| id as usize >= self.tiles.len())
			{
				return Err(error("invalid tile map"));
			}
		}
		if self.frames.is_empty() {
			return Err(error("no recorded frames"));
		}
		let mut previous = f64::NEG_INFINITY;
		for frame in &self.frames {
			if !frame.time.is_finite() || frame.time < previous {
				return Err(error("invalid capture time or frame order"));
			}
			previous = frame.time;
			if !frame.size.iter().all(|n| n.is_finite() && *n > 0.0)
				|| !frame
					.anchors
					.values()
					.chain(frame.layers.values().map(|(_, rect)| rect))
					.flatten()
					.all(|n| n.is_finite())
			{
				return Err(error("invalid frame geometry"));
			}
			if !self.images.contains_key(&frame.base)
				|| frame
					.layers
					.values()
					.any(|(key, _)| !self.images.contains_key(key))
			{
				return Err(error("missing frame image"));
			}
		}
		Ok(())
	}
}

// The caller chooses the cache root. Neither script names nor any strings in
// the archive are ever interpreted as paths. Reject a redirected take folder.
fn directory(path: &Path) -> Result<bool, String> {
	match fs::symlink_metadata(path) {
		Ok(meta) if meta.is_dir() => Ok(true),
		Ok(_) => Err(format!("not a take directory: {}", path.display())),
		Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
		Err(e) => Err(error(e)),
	}
}

/// Writes a private, unpublished take. Dropping it abandons the new version.
pub struct Writer {
	out:        BufWriter<NamedTempFile>,
	index:      Index,
	known:      HashMap<Digest, u32>,
	encoder:    zstd::bulk::Compressor<'static>,
	raw:        Vec<u8>,
	compressed: Vec<u8>,
}

impl Writer {
	/// Start a fresh capture in this take's cache directory.
	pub fn new(path: &Path) -> Result<Self, String> {
		if !directory(path)? {
			private_dirs().recursive(true).create(path).map_err(error)?;
		}
		Ok(Self {
			out:        BufWriter::new(NamedTempFile::new_in(path).map_err(error)?),
			index:      Index::default(),
			known:      HashMap::default(),
			encoder:    zstd::bulk::Compressor::new(1).map_err(error)?,
			raw:        Vec::with_capacity(TILE_BYTES),
			compressed: Vec::with_capacity(zstd::zstd_safe::compress_bound(TILE_BYTES)),
		})
	}

	/// Store a straight-alpha readback. A repeated frame costs one contiguous
	/// hash; a changed frame packs and compresses only previously unseen tiles.
	pub fn image(&mut self, image: &gfx::Image) -> Result<ImageKey, String> {
		let size = [image.width, image.height];
		if size.contains(&0)
			|| u64::from(image.width) * u64::from(image.height) != image.pixels.len() as u64
		{
			return Err(error("invalid readback dimensions"));
		}
		let mut hash = StableHasher::new();
		hash.update(&image.width.to_le_bytes());
		hash.update(&image.height.to_le_bytes());
		hash.update(bytemuck::cast_slice(&image.pixels));
		let key = ImageKey(hash.digest128().to_le_bytes());
		if self.index.images.contains_key(&key) {
			return Ok(key);
		}
		let mut tiles = Vec::with_capacity(tile_count(size));
		for region in regions(size) {
			let rows = (region.y..region.y + region.height).map(|y| {
				let start = y as usize * image.width as usize + region.x as usize;
				bytemuck::cast_slice::<_, u8>(&image.pixels[start..start + region.width as usize])
			});
			let mut hash = StableHasher::new();
			for row in rows.clone() {
				hash.update(row);
			}
			let digest = hash.digest128().to_le_bytes();
			if let Some(&id) = self.known.get(&digest) {
				tiles.push(id);
				continue;
			}
			let id = u32::try_from(self.index.tiles.len()).map_err(error)?;
			self.raw.clear();
			for row in rows {
				self.raw.extend_from_slice(row);
			}
			self.compressed.clear();
			let written = self
				.encoder
				.compress_to_buffer(&self.raw, &mut self.compressed)
				.map_err(error)?;
			self
				.out
				.write_all(&self.compressed[..written])
				.map_err(error)?;
			let end = self.index.end(id as usize) + written as u64;
			self.index.tiles.push(Tile { digest, end });
			self.known.insert(digest, id);
			tiles.push(id);
		}
		self.index.images.insert(key, Raster { size, tiles });
		Ok(key)
	}

	/// Append a sample in capture order. Equal times hold the last sample.
	pub fn push(&mut self, frame: Frame) {
		self.index.frames.push(frame);
	}

	/// Validate and atomically publish this capture, replacing any prior take.
	pub fn finish(mut self) -> Result<Take, String> {
		self
			.index
			.validate(self.out.stream_position().map_err(error)?)?;
		let index = postcard::to_allocvec(&self.index).map_err(error)?;
		let len = index.len() as u64;
		if len > MAX_INDEX {
			return Err(error("take index exceeds 256 MiB"));
		}
		self.out.write_all(&index).map_err(error)?;
		self.out.write_all(MAGIC).map_err(error)?;
		self.out.write_all(&len.to_le_bytes()).map_err(error)?;
		self
			.out
			.write_all(&stable_hash(&index).to_le_bytes())
			.map_err(error)?;
		let temp = self.out.into_inner().map_err(error)?;
		let name = temp.path().with_file_name(FILE);
		let file = temp.persist(name).map_err(error)?;
		Ok(Take { file, index: self.index })
	}
}

/// A seekable recording. Only the index is resident; tile data is checked on
/// demand, so a seek does not read any of the intervening frames.
pub struct Take {
	file:  File,
	index: Index,
}

impl Take {
	/// Open the last published version, or return `None` if none exists.
	pub fn open(path: &Path) -> Result<Option<Self>, String> {
		if !directory(path)? {
			return Ok(None);
		}
		let mut file = match open_no_follow(&path.join(FILE), OpenOptions::new().read(true)) {
			Ok(file) => file,
			Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
			Err(e) => return Err(error(e)),
		};
		let meta = file.metadata().map_err(error)?;
		if !meta.is_file() || meta.len() < FOOTER as u64 {
			return Err(error("not a complete take file"));
		}
		let end = meta.len() - FOOTER as u64;
		file.seek(SeekFrom::Start(end)).map_err(error)?;
		let mut footer = [0; FOOTER];
		file.read_exact(&mut footer).map_err(error)?;
		let [magic, len, checksum] = footer.as_chunks::<8>().0 else {
			unreachable!()
		};
		let len = u64::from_le_bytes(*len);
		// Cache generations are disposable. A new capture contract must
		// invalidate old samples even for an explicit recut.
		if magic.starts_with(b"STNTAKE") && magic != MAGIC {
			return Ok(None);
		}
		if magic != MAGIC || len > MAX_INDEX || len > end {
			return Err(error("invalid take footer"));
		}
		let data_len = end - len;
		file.seek(SeekFrom::Start(data_len)).map_err(error)?;
		let mut bytes = vec![0; len as usize];
		file.read_exact(&mut bytes).map_err(error)?;
		if stable_hash(&bytes) != u64::from_le_bytes(*checksum) {
			return Err(error("damaged take index"));
		}
		let (index, extra) = postcard::take_from_bytes::<Index>(&bytes).map_err(error)?;
		if !extra.is_empty() {
			return Err(error("unexpected data after take index"));
		}
		index.validate(data_len)?;
		Ok(Some(Self { file, index }))
	}

	/// Hold the preceding frame, clamping outside the captured interval.
	pub fn at(&self, time: f64) -> &Frame {
		let frames = self.frames();
		&frames[frames
			.partition_point(|frame| frame.time <= time + 1e-9)
			.saturating_sub(1)]
	}

	/// All samples in nondecreasing beat order.
	pub fn frames(&self) -> &[Frame] {
		&self.index.frames
	}
}

#[cfg(unix)]
fn read_at(file: &File, offset: u64, buf: &mut [u8]) -> io::Result<()> {
	std::os::unix::fs::FileExt::read_exact_at(file, buf, offset)
}

#[cfg(windows)]
fn read_at(file: &File, mut offset: u64, mut buf: &mut [u8]) -> io::Result<()> {
	use std::os::windows::fs::FileExt as _;
	while !buf.is_empty() {
		let n = file.seek_read(buf, offset)?;
		if n == 0 {
			return Err(io::ErrorKind::UnexpectedEof.into());
		}
		offset += n as u64;
		buf = &mut buf[n..];
	}
	Ok(())
}

#[derive(Default)]
struct Decoder {
	codec:      Option<zstd::bulk::Decompressor<'static>>,
	compressed: Vec<u8>,
	raw:        Vec<u8>,
}

impl Decoder {
	fn read(&mut self, take: &Take, id: u32, bytes: usize) -> Result<(), String> {
		let tile = &take.index.tiles[id as usize];
		let offset = take.index.end(id as usize);
		self.compressed.resize((tile.end - offset) as usize, 0);
		read_at(&take.file, offset, &mut self.compressed).map_err(error)?;
		self.raw.resize(bytes, 0);
		let codec = match &mut self.codec {
			Some(codec) => codec,
			None => self
				.codec
				.insert(zstd::bulk::Decompressor::new().map_err(error)?),
		};
		let n = codec
			.decompress_to_buffer(&self.compressed, &mut self.raw[..])
			.map_err(error)?;
		let mut hash = StableHasher::new();
		hash.update(&self.raw);
		if n != bytes || hash.digest128().to_le_bytes() != tile.digest {
			return Err(error("damaged image tile"));
		}
		Ok(())
	}

	/// Visit just the changed regions. Convert straight to premultiplied only
	/// at upload, keeping the on-disk readback lossless even at alpha zero.
	fn visit(
		&mut self,
		take: &Take,
		raster: &Raster,
		old: Option<&Raster>,
		mut upload: impl FnMut(gfx::ImageRegion, &[u8]),
	) -> Result<(), String> {
		let mut last = None;
		for (i, (region, &id)) in regions(raster.size).zip(&raster.tiles).enumerate() {
			if old.is_some_and(|prior| prior.tiles[i] == id) {
				continue;
			}
			let bytes = (region.width * region.height * 4) as usize;
			if last != Some(id) || self.raw.len() != bytes {
				self.read(take, id, bytes)?;
				for pixel in self.raw.as_chunks_mut::<4>().0 {
					*pixel = Rgba8(*pixel).premultiply().0;
				}
				last = Some(id);
			}
			upload(region, &self.raw);
		}
		Ok(())
	}
}

struct Resident {
	key:  ImageKey,
	id:   gfx::ImageId,
	used: bool,
}

/// Renderer-local textures retained at most from the last frame to the next.
/// A texture already handed out this frame is never modified or removed.
#[derive(Default)]
pub struct Images {
	live:    Vec<Resident>,
	decoder: Decoder,
	pixels:  Vec<u8>,
}

impl Images {
	/// Resolve an image for this frame, reusing an unchanged texture or
	/// patching the most similar available one from this take in place.
	pub fn get(
		&mut self,
		gpu: &gfx::Gpu,
		renderer: &mut gfx::Renderer,
		take: &Take,
		key: ImageKey,
	) -> Result<gfx::ImageId, String> {
		let rasters = &take.index.images;
		let raster = rasters
			.get(&key)
			.ok_or_else(|| error("image not in take"))?;
		if let Some(entry) = self.live.iter_mut().find(|entry| entry.key == key) {
			entry.used = true;
			return Ok(entry.id);
		}
		let [width, height] = raster.size;
		if width.max(height) > gpu.device.caps().max_texture_size {
			return Err(error("image exceeds GPU texture size"));
		}
		let reuse = self
			.live
			.iter()
			.enumerate()
			.filter(|(_, entry)| !entry.used)
			.filter_map(|(i, entry)| {
				let old = rasters.get(&entry.key)?;
				if old.size != raster.size {
					return None;
				}
				let shared = raster
					.tiles
					.iter()
					.zip(&old.tiles)
					.filter(|(a, b)| a == b)
					.count();
				(shared != 0).then_some((i, old, shared))
			})
			.max_by_key(|&(_, _, shared)| shared);
		let id = if let Some((i, old, _)) = reuse {
			let id = self.live.swap_remove(i).id;
			if let Err(e) = self
				.decoder
				.visit(take, raster, Some(old), |region, pixels| {
					renderer.update_image(gpu, id, region, pixels, region.width as usize * 4);
				}) {
				// A failed read can leave a partly updated texture.
				renderer.remove_image(id);
				return Err(e);
			}
			id
		} else {
			let stride = width as usize * 4;
			self.pixels.resize(stride * height as usize, 0);
			self.decoder.visit(take, raster, None, |region, pixels| {
				let mut start = region.y as usize * stride + region.x as usize * 4;
				for row in pixels.chunks_exact(region.width as usize * 4) {
					self.pixels[start..start + row.len()].copy_from_slice(row);
					start += stride;
				}
			})?;
			let image = gfx::ImageData {
				width,
				height,
				format: gfx::ImageFormat::Rgba8Premul,
				bytes: std::mem::take(&mut self.pixels),
			};
			let id = renderer.upload_image(gpu, &image);
			self.pixels = image.bytes;
			id
		};
		self.live.push(Resident { key, id, used: true });
		Ok(id)
	}

	/// Retire textures absent from the just-submitted frame.
	pub fn end_frame(&mut self, renderer: &mut gfx::Renderer) {
		self.live.retain_mut(|entry| {
			if !entry.used {
				renderer.remove_image(entry.id);
			}
			std::mem::take(&mut entry.used)
		});
	}

	/// Release all textures and scratch space before switching renderers.
	pub fn clear(&mut self, renderer: &mut gfx::Renderer) {
		for entry in self.live.drain(..) {
			renderer.remove_image(entry.id);
		}
		*self = Self::default();
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	fn image() -> gfx::Image {
		gfx::Image {
			width:  SIDE + 1,
			height: 2,
			pixels: vec![Rgba8::new(10, 20, 30, 0); (SIDE as usize + 1) * 2],
		}
	}

	fn frame(time: f64, base: ImageKey) -> Frame {
		Frame {
			time,
			size: [129.0, 2.0],
			base,
			anchors: BTreeMap::new(),
			layers: BTreeMap::new(),
			grounds: BTreeMap::new(),
		}
	}

	#[test]
	fn seeking_backwards_reuses_tiles_and_preserves_layer_placement() {
		let root = tempfile::tempdir().unwrap();
		let mut writer = Writer::new(root.path()).unwrap();
		let mut pixels = image();
		let first = writer.image(&pixels).unwrap();
		writer.push(frame(1.0, first));
		pixels.pixels.last_mut().unwrap().0 = [255, 0, 0, 128];
		let changed = writer.image(&pixels).unwrap();
		let mut second = frame(3.0, changed);
		let rect = [20.0, 30.0, 4.0, 5.0];
		second.anchors.insert("button".into(), rect);
		second.layers.insert("button".into(), (first, rect));
		writer.push(second);
		let repeat = writer.image(&pixels).unwrap();
		writer.push(frame(7.0, repeat));
		writer.finish().unwrap();
		let take = Take::open(root.path()).unwrap().unwrap();
		assert_eq!(take.at(8.0).base, changed);
		assert_eq!(take.at(3.0).layers["button"], (first, rect));
		assert_eq!(take.at(6.9).anchors["button"], rect);
		assert_eq!(take.at(2.9).base, first);
		assert_eq!(take.at(-10.0).base, first);
		assert_eq!(take.index.tiles.len(), 3);
		let a = &take.index.images[&first];
		let b = &take.index.images[&changed];
		let mut decoder = Decoder::default();
		let mut changes = Vec::new();
		decoder
			.visit(&take, b, Some(a), |region, bytes| changes.push((region.x, bytes.to_vec())))
			.unwrap();
		assert_eq!(changes, [(SIDE, vec![0, 0, 0, 0, 128, 0, 0, 128])]);
		decoder
			.visit(&take, b, Some(b), |_, _| panic!("redundant upload"))
			.unwrap();
		decoder.read(&take, a.tiles[1], 8).unwrap();
		assert_eq!(decoder.raw, [10, 20, 30, 0, 10, 20, 30, 0]);
	}

	#[test]
	fn replacement_is_atomic_and_open_takes_keep_their_own_pixels() {
		let root = tempfile::tempdir().unwrap();
		let path = root.path().join("capture");
		let mut old = Writer::new(&path).unwrap();
		let first = old.image(&image()).unwrap();
		old.push(frame(0.0, first));
		assert!(Take::open(&path).unwrap().is_none());
		let reader = old.finish().unwrap();
		let mut fresh = Writer::new(&path).unwrap();
		let mut pixels = image();
		std::mem::swap(&mut pixels.width, &mut pixels.height);
		let rotated = fresh.image(&pixels).unwrap();
		assert_ne!(first, rotated);
		pixels.pixels.fill(Rgba8::new(40, 50, 60, 255));
		let next = fresh.image(&pixels).unwrap();
		fresh.push(frame(0.0, next));
		assert_eq!(Take::open(&path).unwrap().unwrap().at(0.0).base, first);
		fresh.finish().unwrap();
		assert_eq!(Take::open(&path).unwrap().unwrap().at(0.0).base, next);
		let mut decoder = Decoder::default();
		decoder
			.read(&reader, reader.index.images[&first].tiles[1], 8)
			.unwrap();
		assert_eq!(decoder.raw, [10, 20, 30, 0, 10, 20, 30, 0]);
	}

	#[test]
	fn corrupt_tile_index_and_truncated_footer_are_errors() {
		let root = tempfile::tempdir().unwrap();
		let mut writer = Writer::new(root.path()).unwrap();
		let base = writer.image(&image()).unwrap();
		writer.push(frame(0.0, base));
		writer.finish().unwrap();
		let path = root.path().join(FILE);
		let mut bytes = fs::read(&path).unwrap();
		bytes[0] ^= 1;
		fs::write(&path, &bytes).unwrap();
		let take = Take::open(root.path()).unwrap().unwrap();
		assert!(
			Decoder::default()
				.visit(&take, &take.index.images[&base], None, |_, _| {})
				.is_err()
		);
		let end = bytes.len() - FOOTER;
		bytes[end - 1] ^= 1;
		fs::write(&path, &bytes).unwrap();
		assert!(Take::open(root.path()).is_err());
		fs::write(&path, &bytes[..end]).unwrap();
		assert!(Take::open(root.path()).is_err());
	}

	#[cfg(unix)]
	#[test]
	fn refuses_redirected_cache_paths() {
		use std::os::unix::fs::symlink;
		let root = tempfile::tempdir().unwrap();
		let path = root.path().join("capture");
		symlink(root.path(), &path).unwrap();
		assert!(Writer::new(&path).is_err());
		assert!(Take::open(&path).is_err());
		symlink(root.path().join("outside"), root.path().join(FILE)).unwrap();
		assert!(Take::open(root.path()).is_err());
	}
}
