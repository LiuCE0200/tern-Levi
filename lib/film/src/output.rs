//! Film deliverables. The compositor owns the pixels; the encoder sees one
//! borrowed frame at a time. Only publish an export once it is complete.

use std::{
	fs::{self, File},
	io::{self, Read, Seek, SeekFrom, Write},
	path::{Path, PathBuf},
	process::{Child, Command, Stdio},
};

use stencil_gfx as gfx;
use tempfile::{NamedTempFile, TempPath};

mod score;
pub use score::{Audio, Cue};

fn destination(path: &Path) -> Result<NamedTempFile, String> {
	let dir = path
		.parent()
		.filter(|dir| !dir.as_os_str().is_empty())
		.unwrap_or(Path::new("."));
	fs::create_dir_all(dir)
		.and_then(|()| NamedTempFile::new_in(dir))
		.map_err(|e| format!("creating {}: {e}", path.display()))
}

fn publish(file: TempPath, path: &Path) -> Result<(), String> {
	file
		.persist(path)
		.map_err(|e| format!("saving {}: {e}", path.display()))
}

fn check(frame: &gfx::Image, size: [u32; 2]) -> Result<(), String> {
	let [w, h] = size;
	if [frame.width, frame.height] != size {
		return Err(format!("expected a {w}×{h} frame, got {}×{}", frame.width, frame.height));
	}
	if w == 0 || h == 0 || (w as usize).checked_mul(h as usize) != Some(frame.pixels.len()) {
		return Err(format!("invalid {w}×{h} frame ({} pixels)", frame.pixels.len()));
	}
	Ok(())
}

/// Save a full-resolution sRGB PNG.
pub fn still(path: &Path, frame: &gfx::Image) -> Result<(), String> {
	check(frame, [frame.width, frame.height])?;
	let mut file = destination(path)?;
	stencil_image::encode_png(frame.width, frame.height, &frame.pixels, &mut file)
		.map_err(|e| format!("encoding {}: {e}", path.display()))?;
	publish(file.into_temp_path(), path)
}

/// Tile equal-sized frames in reading order. Cells left over in the last
/// row are transparent. Stream scanlines rather than allocating a canvas.
pub fn sheet(path: &Path, frames: &[gfx::Image], cols: usize) -> Result<(), String> {
	let Some(first) = frames.first() else {
		return Err("a sheet needs at least one frame".into());
	};
	if cols == 0 {
		return Err("a sheet needs at least one column".into());
	}
	let cols = cols.min(frames.len());
	let [w, h] = [first.width, first.height];
	for frame in frames {
		check(frame, [w, h])?;
	}
	let side = |cell: u32, count| {
		u32::try_from(count)
			.ok()
			.and_then(|n| cell.checked_mul(n))
			.ok_or("sheet exceeds PNG dimensions")
	};
	let width = side(w, cols)?;
	let height = side(h, frames.len().div_ceil(cols))?;
	let mut file = destination(path)?;
	write_rows(file.as_file_mut(), frames, cols, width, height)
		.map_err(|e| format!("encoding {}: {e}", path.display()))?;
	publish(file.into_temp_path(), path)
}

fn write_rows(
	file: &mut File,
	frames: &[gfx::Image],
	cols: usize,
	width: u32,
	height: u32,
) -> io::Result<()> {
	let mut encoder = png::Encoder::new(file, width, height);
	encoder.set_color(png::ColorType::Rgba);
	encoder.set_depth(png::BitDepth::Eight);
	encoder.set_source_srgb(png::SrgbRenderingIntent::Perceptual);
	let mut png = encoder.write_header()?;
	let mut stream = png.stream_writer()?;
	let stride = frames[0].width as usize;
	for row in frames.chunks(cols) {
		let padding = 4 * (cols - row.len()) * stride;
		for y in 0..frames[0].height as usize {
			for frame in row {
				stream.write_all(bytemuck::cast_slice(&frame.pixels[y * stride..(y + 1) * stride]))?;
			}
			if padding != 0 {
				io::copy(&mut io::repeat(0).take(padding as u64), &mut stream)?;
			}
		}
	}
	stream.finish()?;
	png.finish()?;
	Ok(())
}

/// An in-progress H.264 MP4. Dropping it aborts the export, including the
/// child process and its scratch files, without replacing an earlier movie.
pub struct Video {
	encoder:    Encoder,
	output:     TempPath,
	path:       PathBuf,
	size:       [u32; 2],
	has_frames: bool,
	// The child opens the score by name and may read it until the final frame.
	_score:     Option<TempPath>,
}

impl Video {
	/// Start a constant-frame-rate export, with an optional beat-aligned mix.
	pub fn new(
		path: &Path,
		size: [u32; 2],
		fps: u32,
		audio: Option<Audio<'_>>,
	) -> Result<Self, String> {
		let [w, h] = size;
		if w == 0 || h == 0 || fps == 0 {
			return Err("video dimensions and frame rate must be positive".into());
		}
		let output = destination(path)?.into_temp_path();
		let mut cmd = Command::new("ffmpeg");
		cmd.args([
			"-nostdin",
			"-y",
			"-loglevel",
			"error",
			"-xerror",
			"-f",
			"rawvideo",
			"-pixel_format",
			"rgba",
			"-video_size",
		])
		.arg(format!("{w}x{h}"))
		.arg("-framerate")
		.arg(fps.to_string())
		.args(["-i", "pipe:0"]);
		let score = match audio {
			Some(audio) => audio.configure(&mut cmd)?,
			None => None,
		};
		// 4:2:0 needs even sides. Keep an odd-sized canvas pixel-exact in 4:4:4.
		let format = if (w | h) & 1 == 0 {
			"yuv420p"
		} else {
			"yuv444p"
		};
		cmd.args([
			"-c:v",
			"libx264",
			"-preset",
			"fast",
			"-crf",
			"16",
			"-pix_fmt",
			format,
			"-movflags",
			"+faststart",
			"-f",
			"mp4",
		])
		.arg(&output);
		let encoder = Encoder::spawn(&mut cmd).map_err(|e| format!("starting ffmpeg: {e}"))?;
		Ok(Self { encoder, output, path: path.into(), size, has_frames: false, _score: score })
	}

	/// Write one frame. A full input pipe applies backpressure to the renderer.
	pub fn push(&mut self, frame: &gfx::Image) -> Result<(), String> {
		check(frame, self.size)?;
		let stdin = self
			.encoder
			.child
			.stdin
			.as_mut()
			.ok_or("ffmpeg input is closed")?;
		if let Err(e) = stdin.write_all(bytemuck::cast_slice(&frame.pixels)) {
			self.encoder.wait()?;
			return Err(format!("writing a frame to ffmpeg: {e}"));
		}
		self.has_frames = true;
		Ok(())
	}

	/// Flush delayed frames, finish muxing, and publish the resulting movie.
	pub fn finish(mut self) -> Result<(), String> {
		if !self.has_frames {
			return Err("cannot export a video without frames".into());
		}
		if self.encoder.child.stdin.is_none() {
			return Err("ffmpeg input is closed".into());
		}
		self.encoder.wait()?;
		publish(self.output, &self.path)
	}
}

struct Encoder {
	child: Child,
	log:   File,
}

impl Encoder {
	fn spawn(cmd: &mut Command) -> io::Result<Self> {
		// stderr must drain even while a frame write blocks; a second pipe
		// could fill and deadlock. Only read the diagnostic tail on failure.
		let log = tempfile::tempfile()?;
		let child = cmd
			.stdin(Stdio::piped())
			.stdout(Stdio::null())
			.stderr(log.try_clone()?)
			.spawn()?;
		Ok(Self { child, log })
	}

	fn wait(&mut self) -> Result<(), String> {
		// Child::wait closes stdin before waiting for the encoder.
		let status = self
			.child
			.wait()
			.map_err(|e| format!("waiting for ffmpeg: {e}"))?;
		if status.success() {
			return Ok(());
		}
		let mut message = Vec::new();
		self
			.log
			.stream_position()
			.and_then(|n| self.log.seek(SeekFrom::Start(n.saturating_sub(16 * 1024))))
			.and_then(|_| self.log.read_to_end(&mut message))
			.map_err(|e| format!("ffmpeg failed ({status}); reading diagnostics: {e}"))?;
		Err(format!("ffmpeg failed ({status}): {}", String::from_utf8_lossy(&message).trim()))
	}
}

impl Drop for Encoder {
	fn drop(&mut self) {
		if !matches!(self.child.try_wait(), Ok(Some(_))) {
			let _ = self.child.kill();
			let _ = self.child.wait();
		}
	}
}
