//! The soundtrack uses one absolute 48 kHz clock. A cue is a function of its
//! age, including its noise, so cutting into a tail or a whip gives exactly
//! the same samples as rendering from beat zero and slicing the result.

use std::{
	f64::consts::{PI, TAU},
	io::{self, Seek, SeekFrom, Write},
	path::Path,
	process::Command,
};

use tempfile::{NamedTempFile, TempPath};

const RATE: u32 = 48_000;

/// One sound on the film's beat grid.
#[derive(serde::Serialize, serde::Deserialize, Clone, Debug, Default)]
pub struct Cue {
	/// Absolute beat of the attack (peak for a whip).
	#[serde(default)]
	pub beat: f64,
	/// Instrument or gesture, e.g. `tap`, `lift`, `pass`, `whip` or `hit`.
	pub kind: String,
	/// dB relative to the sound's own level.
	#[serde(default)]
	pub gain: f64,
	/// Stereo position, −1 left through 0 centre to 1 right.
	#[serde(default)]
	pub pan:  f64,
	/// Duration in beats; zero uses the natural length (half a beat for a whip).
	#[serde(default)]
	pub dur:  f64,
}

/// The audio corresponding to a half-open range of film beats.
pub struct Audio<'a> {
	/// Optional music file; its first sample corresponds to film beat zero.
	pub music: Option<&'a Path>,
	/// All cues, including those outside the cut whose tails may overlap it.
	pub cues:  &'a [Cue],
	/// Film tempo in beats per minute.
	pub bpm:   f64,
	/// First beat to include.
	pub from:  f64,
	/// Beat at which to stop.
	pub to:    f64,
}

impl Audio<'_> {
	/// The video is input zero. Only send PCM and music to the codec/mixer;
	/// no media-specific offsets or sound design depend on the video fps.
	pub(super) fn configure(self, cmd: &mut Command) -> Result<Option<TempPath>, String> {
		if !self.bpm.is_finite() || self.bpm <= 0.0 {
			return Err("audio needs a positive tempo".into());
		}
		let beat = 60.0 * f64::from(RATE) / self.bpm;
		let from = sample(self.from * beat)?;
		let to = sample(self.to * beat)?;
		if from < 0 || from >= to {
			return Err("invalid audio beat range".into());
		}
		let mut music = None;
		if let Some(path) = self.music {
			let file = path
				.canonicalize()
				.map_err(|e| format!("opening music {}: {e}", path.display()))?;
			cmd.arg("-i").arg(file);
			// Trim by sample count *after* resampling, ignoring container start
			// timestamps and seek granularity. A short score ends in silence.
			music = Some(format!(
				"aresample={RATE},aformat=channel_layouts=stereo,atrim=start_sample={from}:\
				 end_sample={to},asetpts=N/SR/TB,apad=whole_len={}",
				to - from
			));
		}
		let mut score = None;
		if !self.cues.is_empty() {
			let mut voices = Vec::with_capacity(self.cues.len());
			for cue in self.cues {
				let voice = Voice::new(cue, beat)
					.map_err(|e| format!("cue '{}' at beat {}: {e}", cue.kind, cue.beat))?;
				if voice.start < to && voice.end > from {
					voices.push(voice);
				}
			}
			voices.sort_by_key(|v| v.start);
			let track = render(&voices, from, to).map_err(|e| format!("writing film audio: {e}"))?;
			let format = if cfg!(target_endian = "little") {
				"f32le"
			} else {
				"f32be"
			};
			cmd.args(["-f", format, "-ar"])
				.arg(RATE.to_string())
				.args(["-ac", "2", "-i"])
				.arg(&track);
			score = Some(track);
		}
		cmd.args(["-map", "0:v:0"]);
		// Compensate the limiter's lookahead so a transient on beat zero
		// stays there. Never normalize by the number of active inputs.
		let limiter = "alimiter=limit=0.95:level=0:latency=1";
		match (music, score.is_some()) {
			(Some(trim), true) => {
				cmd.arg("-filter_complex")
					.arg(format!(
						"[1:a:0]{trim}[music];[music][2:a:0]amix=inputs=2:normalize=0,{limiter}[mix]"
					))
					.args(["-map", "[mix]"]);
			},
			(Some(trim), false) => {
				cmd.args(["-map", "1:a:0", "-af", &trim]);
			},
			(None, true) => {
				cmd.args(["-map", "1:a:0", "-af", limiter]);
			},
			(None, false) => return Ok(None),
		}
		cmd.args(["-c:a", "aac", "-b:a", "256k"]);
		Ok(score)
	}
}

fn sample(position: f64) -> Result<i64, &'static str> {
	if position.abs() < (1_u64 << 53) as f64 {
		Ok(position.round() as i64)
	} else {
		Err("invalid audio sample position")
	}
}

/// Sparse, seekable PCM lets ffmpeg pull audio and video in either order
/// without a second blocking pipe or a whole-movie sample allocation.
fn render(voices: &[Voice], from: i64, to: i64) -> io::Result<TempPath> {
	const BLOCK: usize = 4096;
	let offset = |n: i64| (n - from) as u64 * size_of::<[f32; 2]>() as u64;
	let mut track = NamedTempFile::new()?;
	track.as_file().set_len(offset(to))?;
	let mut remaining = voices.iter().peekable();
	let mut active: Vec<&Voice> = Vec::new();
	let mut cursor = from;
	while cursor < to {
		if active.is_empty() {
			let Some(next) = remaining.peek() else { break };
			if next.start > cursor {
				cursor = next.start;
				track.seek(SeekFrom::Start(offset(cursor)))?;
			}
		}
		let end = to.min(cursor + BLOCK as i64);
		while let Some(v) = remaining.next_if(|v| v.start < end) {
			active.push(v);
		}
		let mut mix = [[0.0_f32; 2]; BLOCK];
		for v in &active {
			for n in cursor.max(v.start)..end.min(v.end) {
				let value = v.sound(n - v.start) as f32;
				let frame = &mut mix[(n - cursor) as usize];
				frame[0] += value * v.left;
				frame[1] += value * v.right;
			}
		}
		track.write_all(bytemuck::cast_slice(&mix[..(end - cursor) as usize]))?;
		active.retain(|v| v.end > end);
		cursor = end;
	}
	Ok(track.into_temp_path())
}

// Four bars in G major: root for a gesture, Rhodes voicing for a stab.
const BARS: [(f64, [f64; 4]); 4] = [
	(261.63, [164.81, 196.00, 246.94, 293.66]),
	(293.66, [185.00, 220.00, 246.94, 329.63]),
	(329.63, [196.00, 246.94, 293.66, 369.99]),
	(392.00, [196.00, 220.00, 293.66, 369.99]),
];

#[derive(Clone, Copy)]
enum Sound {
	Stab([f64; 4]),
	Tap(f64),
	Enter,
	Send,
	Pop,
	Tick,
	Lift(f64),
	Land(f64),
	Fail,
	Pass,
	Whip,
	Hit,
	Notify,
}

struct Voice {
	kind:  Sound,
	start: i64,
	end:   i64,
	seed:  u32,
	left:  f32,
	right: f32,
}

impl Voice {
	fn new(cue: &Cue, beat: f64) -> Result<Self, &'static str> {
		if !(-1.0..=1.0).contains(&cue.pan) {
			return Err("pan must be between −1 and 1");
		}
		if cue.dur < 0.0 || !cue.dur.is_finite() {
			return Err("expected a nonnegative duration");
		}
		let at = sample(cue.beat * beat)?;
		let seed = at as u32;
		let (root, keys) = BARS[(cue.beat / 4.0).floor().rem_euclid(4.0) as usize];
		// Natural lengths in seconds, peak levels in dB. Vary the tap's
		// resonance by beat, not by the number of notes already rendered.
		let (kind, seconds, db) = match cue.kind.as_str() {
			"stab" => (Sound::Stab(keys), 0.24, -8.0),
			"tap" => (Sound::Tap(750.0 + 150.0 * random(seed)), 0.05, -16.0),
			"enter" => (Sound::Enter, 0.12, -13.0),
			"send" => (Sound::Send, 0.22, -15.0),
			"pop" => (Sound::Pop, 0.32, -16.0),
			"tick" => (Sound::Tick, 0.07, -19.0),
			"lift" => (Sound::Lift(root * 3.0), 0.25, -14.0),
			"land" => (Sound::Land(root), 0.41, -11.0),
			"fail" => (Sound::Fail, 0.34, -13.0),
			"pass" => (Sound::Pass, 1.20, -14.0),
			"whip" => (Sound::Whip, 0.5 * beat / f64::from(RATE), -9.0),
			"hit" => (Sound::Hit, 2.0, -5.0),
			"notify" => (Sound::Notify, 0.80, -14.0),
			_ => return Err("unknown sound"),
		};
		let len = sample(if cue.dur == 0.0 {
			seconds * f64::from(RATE)
		} else {
			cue.dur * beat
		})?
		.max(1);
		let start = if matches!(kind, Sound::Whip) {
			at - (len * 7 + 5) / 10
		} else {
			at
		};
		let gain = 10.0_f64.powf((db + cue.gain) / 20.0);
		if !cue.gain.is_finite() || !(gain as f32).is_finite() {
			return Err("invalid gain in dB");
		}
		Ok(Self {
			kind,
			start,
			end: start + len,
			seed,
			left: (gain * (0.5 * (1.0 - cue.pan)).sqrt()) as f32,
			right: (gain * (0.5 * (1.0 + cue.pan)).sqrt()) as f32,
		})
	}

	fn sound(&self, age: i64) -> f64 {
		let t = age as f64 / f64::from(RATE);
		let length = (self.end - self.start) as f64 / f64::from(RATE);
		let u = t / length;
		let air = |phase| noise(phase, self.seed);
		let value = match self.kind {
			Sound::Stab(chord) => {
				// Roll the attack low to high; the hammer dies before the tine.
				let mut note = 0.0;
				for (i, hz) in chord.into_iter().enumerate() {
					let time = t - i as f64 * length * 0.016;
					if time >= 0.0 {
						let phase = TAU * hz * time;
						note += (phase + 0.7 * (2.0 * phase).sin() * (-32.0 * time).exp()).sin();
					}
				}
				0.32 * note * (-3.0 * u).exp()
			},
			Sound::Tap(hz) => strike(t, hz, u, 0.18 * air(9000.0 * t)),
			Sound::Enter => {
				let press = strike(t, 1000.0, u * 2.0, 0.3 * air(11000.0 * t));
				let release =
					strike((t - 0.5 * length).max(0.0), 1350.0, (2.0 * u - 1.0).max(0.0), 0.0);
				press + 0.55 * release
			},
			Sound::Send => {
				let chirp = (TAU * 293.66 * t * (1.0 + 0.6 * u)).sin();
				(chirp + 0.18 * air(5000.0 * t)) * (PI * u).sin().powi(2)
			},
			Sound::Pop => {
				let phase = glide(t, 1045.0, 130.0, 0.05);
				(phase.sin() + 0.25 * (2.76 * phase).sin() * (-16.0 * u).exp()) * (-5.0 * u).exp()
			},
			Sound::Tick => strike(t, 987.77, u, 0.5 * (TAU * 2568.0 * t).sin()),
			Sound::Lift(hz) => {
				let sweep = air(t * (1800.0 + 6000.0 * u));
				sweep * (PI * u * u).sin().powi(2) + 0.4 * (TAU * hz * t).sin() * (-6.0 * u).exp()
			},
			Sound::Land(hz) => {
				glide(t, 70.0, 50.0, 0.03).sin() * (-6.0 * u).exp()
					+ 0.3 * (TAU * hz * t).sin() * (-12.0 * u).exp()
			},
			Sound::Fail => {
				let reed = |hz: f64, start: f64| {
					let phase = TAU * hz * (t - start * length).max(0.0);
					(phase.sin() + 0.3 * (3.0 * phase).sin() + 0.12 * (5.0 * phase).sin())
						* (-4.2 * (u - start)).exp()
				};
				reed(196.0, 0.0) + 0.85 * reed(185.0, 0.35)
			},
			Sound::Pass => bell(t, 1174.66, u) + bell(t - length * 0.075, 1567.98, u - 0.075),
			Sound::Notify => bell(t, 987.77, u) + bell(t - length * 0.16, 1318.51, u - 0.16),
			Sound::Whip => {
				// Integrate a rising then falling noise bandwidth. Join both
				// the phase and the envelope at the camera's cut, 70% in.
				if u <= 0.7 {
					let rise = u / 0.7;
					air(t * (1000.0 + 5500.0 * rise)) * rise.powi(3)
				} else {
					let fall = (u - 0.7) / 0.3;
					air(length * (4550.0 + 0.3 * fall * (12000.0 - 4500.0 * fall)))
						* (1.0 - fall).powi(2)
				}
			},
			Sound::Hit => {
				let boom = glide(t, 49.0, 70.0, 0.06).sin() * (-4.5 * u).exp();
				let burst = 0.5 * air(4900.0 * t) * (-33.0 * u).exp();
				let tail = 0.16 * (air(830.0 * t) + air(530.0 * t)) * (-3.0 * u).exp();
				boom + burst + tail
			},
		};
		// Gentle edge ramps suppress discontinuities even for a shortened cue.
		value * (t * 1000.0).min(1.0) * (10.0 * (1.0 - u)).min(1.0)
	}
}

fn strike(t: f64, hz: f64, u: f64, transient: f64) -> f64 {
	((TAU * hz * t).sin() + transient * (-8.0 * u).exp()) * (-7.0 * u).exp()
}

/// Phase of a pitch that exponentially settles from `hz + extra` onto `hz`.
fn glide(t: f64, hz: f64, extra: f64, tau: f64) -> f64 {
	TAU * (hz * t - extra * tau * (-t / tau).exp_m1())
}

fn bell(t: f64, hz: f64, u: f64) -> f64 {
	if t <= 0.0 {
		return 0.0;
	}
	let phase = TAU * hz * t;
	let body = 0.42 * (phase.sin() + (phase * 1.0052).sin());
	let chime = 0.24 * (phase * 2.0).sin() * (-12.0 * u).exp();
	(body + chime) * (-4.0 * u).exp()
}

/// Stateless, bipolar noise. Interpolate successive differences so the air
/// has a moving frequency band rather than a full-band white hiss.
fn noise(phase: f64, seed: u32) -> f64 {
	let i = (phase as u64 as u32).wrapping_add(seed);
	let a = random(i);
	let b = random(i.wrapping_add(1));
	let c = random(i.wrapping_add(2));
	0.5 * ((b - a) + phase.fract() * (c - 2.0 * b + a))
}

fn random(seed: u32) -> f64 {
	let mut x = seed.wrapping_add(0x9e37_79b9);
	x = (x ^ (x >> 16)).wrapping_mul(0x7feb_352d);
	x = (x ^ (x >> 15)).wrapping_mul(0x846c_a68b);
	f64::from(x ^ (x >> 16)) * (2.0 / f64::from(u32::MAX)) - 1.0
}
