//! Stills of the pages browser blocks showed, so a block opening or sent to
//! an address it showed before draws that page at once instead of the
//! empty "Loading…" card ([`PageStills`], `stencil_kit::browser`).
//!
//! A still is kept by address and website data store ([`key`]: scheme and
//! host lowercased, default port, fragment and an empty query dropped;
//! never a private store's page, nor an address with credentials): scaled
//! down to [`MAX_SIDE`] px by a worker thread, held in memory (least
//! recently used first out past [`MEMORY_BYTES`]) and written to Tern's
//! cache directory as a JPEG (`page-stills-v1/<hash>.jpg`), where it
//! survives restarts: the oldest go past [`DISK_BYTES`], and any older than
//! [`MAX_AGE`] is never drawn and goes at the next write. A still in memory
//! draws at once; one on disk is read and decoded as it is asked for (a few
//! ms) and stays in memory.
//!
//! Every window shares one store, opened by the first ([`install`]);
//! ephemeral (headless) sessions keep none.

use std::{
	fs,
	path::{Path, PathBuf},
	sync::{Arc, LazyLock},
	time::{Duration, Instant, SystemTime},
};

use flume::Sender;
use parking_lot::Mutex;
use stencil_color::Rgba8;
use stencil_hash::HashMap;
use stencil_kit::browser::{PageStills, use_page_stills};
use stencil_ui::gfx::{ImageData, ImageFormat};
use stencil_webview::{WebCapture, WebProfile};

/// The cache directory's subdirectory holding the stills.
const DIR: &str = "page-stills-v1";
/// The longest side a still keeps, in px: larger ones are box filtered
/// down by a whole factor.
const MAX_SIDE: usize = 1024;
/// The most bytes of pixels the stills in memory hold.
const MEMORY_BYTES: usize = 64 << 20;
/// The most bytes the stills on disk take.
const DISK_BYTES: u64 = 96 << 20;
/// How old a still may be and still draw.
const MAX_AGE: Duration = Duration::from_hours(14 * 24);
/// The JPEG quality stills are written at.
const QUALITY: u8 = 82;
/// The largest still read back from disk.
const READ_LIMITS: stencil_image::Limits =
	stencil_image::Limits { side: 4096, pixels: 4096 * 4096 };

/// Has the browser views of `ui`'s document keep and draw stills of their
/// pages in the shared store, opened now the first time.
pub fn install(ui: &mut stencil_ui::Document) {
	use_page_stills(ui, Stills);
}

/// The shared store as [`PageStills`].
struct Stills;

impl PageStills for Stills {
	fn recall(&self, url: &str, profile: &WebProfile) -> Option<ImageData> {
		let key = key(url, profile)?;
		let store = store()?;
		let hit = store
			.memory
			.lock()
			.get(&key, SystemTime::now())
			.map(|still| (still.width, still.height, still.image()));
		if let Some((width, height, image)) = hit {
			tracing::debug!(width, height, "page still from memory");
			return Some(image);
		}
		let path = store.dir.join(file_name(&key));
		let modified = fs::metadata(&path).and_then(|m| m.modified()).ok()?;
		if stale(modified, SystemTime::now()) {
			return None;
		}
		let started = Instant::now();
		let bytes = fs::read(&path).ok()?;
		let bitmap = stencil_image::decode(stencil_image::Format::Jpeg, &bytes, READ_LIMITS)
			.inspect_err(|error| tracing::debug!(%error, "page still unreadable"))
			.ok()?;
		let still = Still {
			width:  bitmap.width as usize,
			height: bitmap.height as usize,
			rgba:   bitmap.pixels.into_iter().flat_map(|p| p.0).collect(),
			taken:  modified,
		};
		tracing::debug!(
			width = still.width,
			height = still.height,
			ms = started.elapsed().as_secs_f64() * 1000.0,
			"page still from disk"
		);
		let image = still.image();
		store.memory.lock().put(key, still);
		// Recently drawn: the last to go past the disk's bound.
		let _ = store.jobs.send(Job::Touch(path));
		Some(image)
	}

	fn remember(&self, urls: &[&str], profile: &WebProfile, still: WebCapture) {
		let mut keys: Vec<String> = urls.iter().filter_map(|url| key(url, profile)).collect();
		keys.dedup();
		if keys.is_empty() {
			return;
		}
		if let Some(store) = store() {
			let _ = store.jobs.send(Job::Keep { keys, still });
		}
	}
}

/// The stills every window shares.
struct Store {
	/// The stills in memory.
	memory: Arc<Mutex<Memory>>,
	/// Where they are written.
	dir:    PathBuf,
	/// The worker's jobs.
	jobs:   Sender<Job>,
}

/// What the store's worker does.
enum Job {
	/// Scales `still` down and keeps it as each key's, in memory and on
	/// disk.
	Keep {
		/// The keys ([`key`]).
		keys:  Vec<String>,
		/// The pixels as taken.
		still: WebCapture,
	},
	/// Marks a still on disk used now.
	Touch(PathBuf),
}

/// The shared store, opened the first time; `None` without a cache
/// directory or a worker.
fn store() -> Option<&'static Store> {
	static STORE: LazyLock<Option<Store>> = LazyLock::new(open);
	STORE.as_ref()
}

/// Opens the store in Tern's cache directory and starts its worker.
fn open() -> Option<Store> {
	let dir = stencil_os::user::Env::current()
		.cache_dir("Tern")?
		.join(DIR);
	let memory = Arc::new(Mutex::new(Memory::new(MEMORY_BYTES)));
	let (jobs, rx) = flume::unbounded::<Job>();
	let (kept, at) = (Arc::clone(&memory), dir.clone());
	stencil_thread::Builder::new("tern-page-stills", stencil_thread::Qos::Utility)
		.spawn(move || {
			while let Ok(job) = rx.recv() {
				match job {
					Job::Keep { keys, still } => keep(&kept, &at, keys, still),
					Job::Touch(path) => {
						let _ = fs::File::options()
							.append(true)
							.open(&path)
							.and_then(|f| f.set_modified(SystemTime::now()));
					},
				}
			}
		})
		.inspect_err(|error| tracing::warn!(%error, "page stills worker did not start"))
		.ok()?;
	Some(Store { memory, dir, jobs })
}

/// The worker keeping `still` as each of `keys`' ([`Job::Keep`]).
fn keep(memory: &Mutex<Memory>, dir: &Path, keys: Vec<String>, still: WebCapture) {
	let started = Instant::now();
	let (width, height) = (still.width as usize, still.height as usize);
	if width == 0 || height == 0 || still.rgba.len() != width * height * 4 {
		return;
	}
	let (width, height, rgba) = downscale(width, height, still.rgba, MAX_SIDE);
	let taken = SystemTime::now();
	let still = Still { width, height, rgba: rgba.into(), taken };
	let mut jpeg = Vec::new();
	let pixels = over_white(&still.rgba);
	let (w, h) = (width as u32, height as u32);
	let encoded = stencil_image::encode_jpeg(w, h, &pixels, QUALITY, &mut jpeg);
	let written = encoded.is_ok() && fs::create_dir_all(dir).is_ok();
	for key in keys {
		if written {
			let path = dir.join(file_name(&key));
			let part = path.with_extension("part");
			if fs::write(&part, &jpeg)
				.and_then(|()| fs::rename(&part, &path))
				.is_err()
			{
				let _ = fs::remove_file(&part);
			}
		}
		memory.lock().put(key, still.clone());
	}
	if written {
		prune(dir, DISK_BYTES, SystemTime::now());
	}
	tracing::debug!(
		width,
		height,
		bytes = jpeg.len(),
		ms = started.elapsed().as_secs_f64() * 1000.0,
		"page still kept"
	);
}

/// Removes the stills in `dir` older than [`MAX_AGE`] at `now`, then the
/// least recently used past `limit` bytes (and leftovers of interrupted
/// writes).
fn prune(dir: &Path, limit: u64, now: SystemTime) {
	let Ok(entries) = fs::read_dir(dir) else {
		return;
	};
	let mut files: Vec<(SystemTime, u64, PathBuf)> = Vec::new();
	for entry in entries.flatten() {
		let path = entry.path();
		let Ok(meta) = entry.metadata() else {
			continue;
		};
		let modified = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
		let jpeg = path.extension().is_some_and(|e| e == "jpg");
		if !jpeg || stale(modified, now) {
			// A `.part` still being written is younger than a minute.
			if jpeg || now.duration_since(modified).is_ok_and(|d| d.as_secs() > 60) {
				let _ = fs::remove_file(&path);
			}
			continue;
		}
		files.push((modified, meta.len(), path));
	}
	files.sort_by_key(|file| std::cmp::Reverse(file.0));
	let mut total = 0;
	for (_, len, path) in files {
		total += len;
		if total > limit {
			let _ = fs::remove_file(&path);
		}
	}
}

/// Whether a still taken at `taken` is too old to draw at `now`.
fn stale(taken: SystemTime, now: SystemTime) -> bool {
	now.duration_since(taken).is_ok_and(|age| age > MAX_AGE)
}

/// The file a still of `key` is written to.
fn file_name(key: &str) -> String {
	format!("{:016x}.jpg", stencil_hash::stable_hash(key.as_bytes()))
}

/// The still kept for `url` in `profile`'s store: the store's name and the
/// address normalized ([`normalize`]); `None` for a private store's page
/// and for addresses that are no web page's or carry credentials.
fn key(url: &str, profile: &WebProfile) -> Option<String> {
	let store = match profile {
		WebProfile::Default => "",
		WebProfile::Named(name) => name.as_str(),
		WebProfile::Private => return None,
	};
	Some(format!("{store}\n{}", normalize(url)?))
}

/// `url` as one address of the page it loads: an `http` or `https` one
/// with its scheme and host lowercased, its default port, fragment and an
/// empty query dropped and `/` for an empty path; `None` for other schemes
/// and addresses with credentials.
fn normalize(url: &str) -> Option<String> {
	let (scheme, rest) = url.trim().split_once("://")?;
	let scheme = scheme.to_ascii_lowercase();
	let port = match scheme.as_str() {
		"http" => ":80",
		"https" => ":443",
		_ => return None,
	};
	let rest = rest.split('#').next().unwrap_or_default();
	let (authority, tail) = rest.split_at(rest.find(['/', '?']).unwrap_or(rest.len()));
	if authority.contains('@') {
		return None;
	}
	let host = authority.to_ascii_lowercase();
	let host = host.strip_suffix(port).unwrap_or(&host);
	let host = host.strip_suffix('.').unwrap_or(host);
	if host.is_empty() {
		return None;
	}
	let tail = tail.strip_suffix('?').unwrap_or(tail);
	let slash = if tail.starts_with('/') { "" } else { "/" };
	Some(format!("{scheme}://{host}{slash}{tail}"))
}

/// `width × height` premultiplied RGBA `rgba` box filtered down by the
/// least whole factor that brings its longer side to `max_side` or under.
fn downscale(
	width: usize,
	height: usize,
	rgba: Vec<u8>,
	max_side: usize,
) -> (usize, usize, Vec<u8>) {
	let n = width.max(height).div_ceil(max_side).max(1);
	if n == 1 {
		return (width, height, rgba);
	}
	let (w, h) = (width.div_ceil(n), height.div_ceil(n));
	let mut out = vec![0; w * h * 4];
	for (oy, row) in out.chunks_exact_mut(w * 4).enumerate() {
		let ys = oy * n..(oy * n + n).min(height);
		for (ox, px) in row.as_chunks_mut::<4>().0.iter_mut().enumerate() {
			let xs = ox * n..(ox * n + n).min(width);
			let mut sum = [0u32; 4];
			for y in ys.clone() {
				let line = &rgba[(y * width + xs.start) * 4..(y * width + xs.end) * 4];
				for p in line.as_chunks::<4>().0 {
					for (s, &c) in sum.iter_mut().zip(p) {
						*s += u32::from(c);
					}
				}
			}
			let count = (ys.len() * xs.len()) as u32;
			for (o, s) in px.iter_mut().zip(sum) {
				*o = ((s + count / 2) / count) as u8;
			}
		}
	}
	(w, h, out)
}

/// Premultiplied RGBA `rgba` composited over white, for a JPEG (which
/// keeps no alpha).
fn over_white(rgba: &[u8]) -> Vec<Rgba8> {
	rgba
		.as_chunks::<4>()
		.0
		.iter()
		.map(|p| {
			let under = 255 - p[3];
			Rgba8([
				p[0].saturating_add(under),
				p[1].saturating_add(under),
				p[2].saturating_add(under),
				255,
			])
		})
		.collect()
}

/// A still kept: scaled down, premultiplied RGBA.
#[derive(Clone)]
struct Still {
	/// Width in px.
	width:  usize,
	/// Height in px.
	height: usize,
	/// Tightly packed rows, top to bottom.
	rgba:   Arc<[u8]>,
	/// When it was taken.
	taken:  SystemTime,
}

impl Still {
	/// Its pixels as a document image.
	fn image(&self) -> ImageData {
		ImageData {
			width:  self.width as u32,
			height: self.height as u32,
			format: ImageFormat::Rgba8Premul,
			bytes:  self.rgba.to_vec(),
		}
	}
}

/// The stills in memory by key, least recently used first out past a
/// bound on their pixels' bytes.
struct Memory {
	/// The stills and when each was last used ([`Self::clock`]).
	entries: HashMap<String, (Still, u64)>,
	/// Their pixels' bytes.
	bytes:   usize,
	/// The bound on `bytes`.
	limit:   usize,
	/// Counts uses.
	clock:   u64,
}

impl Memory {
	/// None yet, holding at most `limit` bytes of pixels.
	fn new(limit: usize) -> Self {
		Self { entries: HashMap::default(), bytes: 0, limit, clock: 0 }
	}

	/// `key`'s still, used now; a stale one at `now` goes.
	fn get(&mut self, key: &str, now: SystemTime) -> Option<Still> {
		self.clock += 1;
		let (still, used) = self.entries.get_mut(key)?;
		if stale(still.taken, now) {
			self.remove(key);
			return None;
		}
		*used = self.clock;
		Some(still.clone())
	}

	/// Keeps `still` as `key`'s, the least recently used going past the
	/// bound.
	fn put(&mut self, key: String, still: Still) {
		self.clock += 1;
		self.remove(&key);
		self.bytes += still.rgba.len();
		self.entries.insert(key, (still, self.clock));
		while self.bytes > self.limit {
			let Some(oldest) = self
				.entries
				.iter()
				.min_by_key(|(_, (_, used))| *used)
				.map(|(key, _)| key.clone())
			else {
				break;
			};
			self.remove(&oldest);
		}
	}

	/// Drops `key`'s still.
	fn remove(&mut self, key: &str) {
		if let Some((still, _)) = self.entries.remove(key) {
			self.bytes -= still.rgba.len();
		}
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	/// A `len`-byte still taken at `taken`.
	fn still(len: usize, taken: SystemTime) -> Still {
		Still { width: len / 4, height: 1, rgba: vec![0; len].into(), taken }
	}

	#[test]
	fn addresses_of_one_page_share_a_key() {
		let page = |url| normalize(url);
		assert_eq!(page("https://Example.COM").as_deref(), Some("https://example.com/"));
		assert_eq!(
			page("https://example.com:443/a?b=1#top").as_deref(),
			Some("https://example.com/a?b=1")
		);
		assert_eq!(page("HTTP://example.com:80?").as_deref(), Some("http://example.com/"));
		assert_eq!(page("https://example.com./A").as_deref(), Some("https://example.com/A"));
		assert_eq!(page("http://localhost:3000").as_deref(), Some("http://localhost:3000/"));
		assert_eq!(page("https://example.com?q=1").as_deref(), Some("https://example.com/?q=1"));
		// Other ports and paths are other pages.
		assert_ne!(page("https://example.com:8443/"), page("https://example.com/"));
		assert_ne!(page("https://example.com/A"), page("https://example.com/a"));
		for none in [
			"about:blank",
			"data:text/html,x",
			"file:///tmp/a.html",
			"https://u:p@example.com/",
			"https://",
		] {
			assert_eq!(page(none), None, "{none}");
		}
	}

	#[test]
	fn stores_keep_stills_apart_and_private_pages_none() {
		let url = "https://example.com/";
		let shared = key(url, &WebProfile::Default);
		let work = key(url, &WebProfile::Named("Work".into()));
		assert!(shared.is_some() && work.is_some());
		assert_ne!(shared, work);
		assert_eq!(key(url, &WebProfile::Private), None);
	}

	#[test]
	fn memory_stays_in_bounds_dropping_the_least_recently_used() {
		let now = SystemTime::now();
		let mut memory = Memory::new(100);
		memory.put("a".into(), still(40, now));
		memory.put("b".into(), still(40, now));
		assert!(memory.get("a", now).is_some());
		memory.put("c".into(), still(40, now));
		assert_eq!(memory.bytes, 80);
		assert!(memory.get("b", now).is_none(), "the least recently used went");
		assert!(memory.get("a", now).is_some() && memory.get("c", now).is_some());
		// Replacing one counts its bytes once.
		memory.put("a".into(), still(60, now));
		assert_eq!(memory.bytes, 100);
		// One larger than the bound is not kept.
		memory.put("d".into(), still(120, now));
		assert_eq!((memory.bytes, memory.entries.len()), (0, 0));
	}

	#[test]
	fn stale_stills_never_draw() {
		let now = SystemTime::now();
		let mut memory = Memory::new(100);
		memory.put("old".into(), still(40, now - MAX_AGE - Duration::from_secs(1)));
		assert!(memory.get("old", now).is_none());
		assert_eq!(memory.bytes, 0);
	}

	#[test]
	fn disk_keeps_the_most_recent_within_its_bound() {
		let dir = tempfile::tempdir().expect("temp dir");
		let now = SystemTime::now();
		let write = |name: &str, age: u64| {
			let path = dir.path().join(name);
			fs::write(&path, [0u8; 10]).expect("write");
			fs::File::options()
				.append(true)
				.open(&path)
				.and_then(|f| f.set_modified(now - Duration::from_secs(age)))
				.expect("mtime");
		};
		write("new.jpg", 1);
		write("mid.jpg", 2);
		write("old.jpg", 3);
		write("stale.jpg", MAX_AGE.as_secs() + 10);
		prune(dir.path(), 25, now);
		let mut left: Vec<String> = fs::read_dir(dir.path())
			.expect("dir")
			.flatten()
			.map(|e| e.file_name().to_string_lossy().into_owned())
			.collect();
		left.sort();
		assert_eq!(left, ["mid.jpg", "new.jpg"]);
	}

	#[test]
	fn downscaling_brings_the_longer_side_under_the_bound() {
		let (w, h, px) = downscale(5, 3, vec![200; 5 * 3 * 4], 2);
		assert_eq!((w, h), (2, 1));
		assert_eq!(px, vec![200; 2 * 4], "box filtered, partial blocks too");
		let (w, h, _) = downscale(4, 2, vec![0; 4 * 2 * 4], 4);
		assert_eq!((w, h), (4, 2), "within the bound: kept");
	}
}
