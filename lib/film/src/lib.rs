//! Direct the native renderer with a Lua edit, an application scenario or a
//! recorded session. The host resolves app commands, then [`Movie::direct`]
//! binds the shots to subjects. [`Movie::render`] seeks the associated takes;
//! it never drives the application or executes Lua while sampling the shutter.
#![cfg(any(target_os = "macos", target_os = "linux", windows))]

use std::{collections::BTreeMap, io::Write, path::Path};

use stencil_gfx as gfx;

pub mod archive;
mod card;
mod clock;
mod contour;
mod direct;
mod dsp;
mod dynamics;
mod host;
mod model;
mod noise;
mod output;
mod partials;
mod player;
mod render;
mod script;
mod spectrum;

pub use model::{Direction, Event, Inlay, Instruction, Movie, Pick, Shot, Source, Track};
use output::{Audio, Video};
pub use script::run;

/// The requested picture or range. Empty `stills` means a movie.
#[derive(Default)]
pub struct Export {
	/// Absolute beat at which the video begins.
	pub from:   Option<f64>,
	/// Exclusive end beat of a video.
	pub to:     Option<f64>,
	/// Sample these absolute beats instead of encoding video.
	pub stills: Vec<f64>,
	/// Half frame size and rate, cheaper lens and shutter.
	pub draft:  bool,
	/// Suppress both music and location sound.
	pub mute:   bool,
}

impl Movie {
	/// Persist the resolved edit. The private file can contain recorded inputs.
	pub fn publish(&self, path: &Path) -> Result<(), String> {
		let mut value = serde_json::to_value(self).map_err(|e| e.to_string())?;
		value["cues"] = serde_json::to_value(self.sound()).map_err(|e| e.to_string())?;
		value["mixed"] = true.into();
		let dir = path
			.parent()
			.filter(|d| !d.as_os_str().is_empty())
			.unwrap_or(Path::new("."));
		let mut file = tempfile::NamedTempFile::new_in(dir).map_err(|e| e.to_string())?;
		serde_json::to_writer_pretty(&mut file, &value).map_err(|e| e.to_string())?;
		file.flush().map_err(|e| e.to_string())?;
		file.persist(path).map_err(|e| e.to_string())?;
		Ok(())
	}

	/// Validate trimming and return just the intervals that need a source.
	pub fn ranges(&self, export: &Export) -> Result<Vec<(f64, f64)>, String> {
		if !export.stills.is_empty() {
			return export
				.stills
				.iter()
				.map(|&beat| {
					if !beat.is_finite() || beat < 0. {
						return Err("invalid still beat".to_owned());
					}
					let at = beat.min(self.to.next_down());
					Ok((at, at.next_up()))
				})
				.collect();
		}
		let (from, to) = (export.from.unwrap_or(0.), export.to.unwrap_or(self.to));
		if !(0.0..to).contains(&from) || to > self.to {
			return Err(format!("expected 0 <= from < to <= {} beats", self.to));
		}
		Ok(vec![(from, to)])
	}

	/// Render a video or contact sheet. No intermediate video is encoded or
	/// decoded.
	pub fn render(
		&self,
		gpu: &gfx::Gpu,
		takes: &BTreeMap<String, archive::Take>,
		export: &Export,
		path: &Path,
	) -> Result<(), String> {
		let ranges = self.ranges(export)?;
		let div = if export.draft { 2 } else { 1 };
		let size = [self.width / div, self.height / div];
		let fps = self.fps.div_ceil(div);
		let mut player = player::Player::new(self, gpu, takes, size, export.draft);
		let step = self.bpm / (60. * f64::from(fps));
		if !export.stills.is_empty() {
			let mut frames = Vec::with_capacity(ranges.len());
			for (at, _) in ranges {
				frames.push(player.frame(at, step, (at / step).round() as u64)?);
			}
			return if frames.len() == 1 {
				output::still(path, &frames[0])
			} else {
				output::sheet(path, &frames, frames.len().min(4))
			};
		}
		let (from, to) = ranges[0];
		let cues = if self.silent || export.mute {
			vec![]
		} else {
			self.sound()
		};
		let audio = (!export.mute && (self.music.is_some() || !cues.is_empty())).then_some(Audio {
			music: self.music.as_deref(),
			cues: &cues,
			bpm: self.bpm,
			from,
			to,
		});
		let mut video = Video::new(path, size, fps, audio)?;
		let frames = (((to - from) / step) - 1e-9).ceil().max(1.) as u64;
		for frame in 0..frames {
			let at = from + frame as f64 * step;
			video.push(&player.frame(at, step, (from / step).round() as u64 + frame)?)?;
		}
		video.finish()
	}
}
