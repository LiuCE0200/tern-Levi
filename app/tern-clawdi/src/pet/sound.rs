//! The pet's sounds (port of `Sounds.swift`): the completion meow, the alert
//! meow and the looped purr, played through the runtime's [`System`].

use stencil_window::system::{Sound, System};

use crate::assets;

/// Purring volume.
const PURR_VOLUME: f32 = 0.28;
/// The alert meow's volume relative to the task-complete volume setting.
const ALERT_GAIN: f64 = 2.4;

/// Sound keys (each replaces what plays under it).
const MEOW: &str = "meow";
const MEOW_ALERT: &str = "meow-alert";
const PURRING: &str = "purring";

/// Plays the pet's sounds and keeps the purr state.
#[derive(Debug, Default)]
pub struct SoundPlayer {
	/// The purr loop plays; repeated starts and stops are free.
	purring: bool,
}

impl SoundPlayer {
	/// The completion meow at `volume` (the task-complete setting); silent at
	/// 0.
	pub fn play_completion(system: &mut System, volume: f64) {
		play(system, MEOW, assets::MEOW, volume);
	}

	/// The alert meow at `volume × 2.4` (the task-complete setting).
	pub fn play_alert(system: &mut System, volume: f64) {
		play(system, MEOW_ALERT, assets::MEOW_ALERT, volume * ALERT_GAIN);
	}

	/// Starts the purr loop unless it plays.
	pub fn start_purring(&mut self, system: &mut System) {
		if self.purring {
			return;
		}
		self.purring = true;
		system.play_sound(PURRING, Sound {
			data:   assets::PURRING,
			volume: PURR_VOLUME,
			looped: true,
		});
	}

	/// Stops the purr loop if it plays.
	pub fn stop_purring(&mut self, system: &mut System) {
		if !self.purring {
			return;
		}
		self.purring = false;
		system.stop_sound(PURRING);
	}
}

/// Plays `data` once under `key` at `volume` (clamped); nothing when silent.
fn play(system: &mut System, key: &'static str, data: &'static [u8], volume: f64) {
	let volume = volume.clamp(0.0, 1.0);
	if volume.is_nan() || volume <= 0.0 {
		return;
	}
	system.play_sound(key, Sound { data, volume: volume as f32, looped: false });
}
