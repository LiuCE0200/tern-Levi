//! Additive synthesis at the audio host's 48 kHz sample rate.

use std::f64::consts::TAU;

use mlua::{Buffer, Lua, Table};

use crate::dsp::{buffer, samples};

const RATE: f64 = 48_000.0;

type Bank = (usize, f64, Table, Option<Table>, Option<f64>, Option<Buffer>);

/// Gain and initial phase are indexed by harmonic number, starting at one.
/// Optional decay is the fundamental's time constant; harmonic k decays k times
/// faster. The cutoff curve applies a two-pole low-pass magnitude per partial.
fn partials(
	lua: &Lua,
	(count, fundamental, gains, phases, decay, cutoff): Bank,
) -> mlua::Result<Buffer> {
	let cutoff = cutoff.as_ref().map(samples).transpose()?;
	if cutoff.as_ref().is_some_and(|curve| curve.len() != count) {
		return Err(mlua::Error::runtime("cutoff length must match partials length"));
	}
	let mut out = vec![0.0; count];
	for (i, gain) in gains.sequence_values::<f64>().enumerate() {
		let gain = gain?;
		if gain == 0.0 {
			continue;
		}
		let k = (i + 1) as f64;
		let phase = match &phases {
			Some(offsets) => offsets.raw_get::<f64>(i + 1)?,
			None => 0.0,
		};
		let freq = fundamental * k;
		let angle = TAU * freq;
		let slope = decay.map_or(0.0, |tau| -k / tau);
		let fall = (slope / RATE).exp();
		let (sin, cos) = (angle / RATE).sin_cos();
		let (ds, dc) = (sin * fall, cos * fall);

		// Rotate a complex phasor, re-anchoring periodically to bound drift.
		const BLOCK: usize = 4096;
		for (block, chunk) in out.chunks_mut(BLOCK).enumerate() {
			let base = block * BLOCK;
			let time = base as f64 / RATE;
			let level = gain * (slope * time).exp();
			let (sin, cos) = (angle * time + phase).sin_cos();
			let (mut s, mut c) = (sin * level, cos * level);
			for (j, value) in chunk.iter_mut().enumerate() {
				*value += match &cutoff {
					Some(curve) => {
						let ratio = freq / curve[base + j];
						s / (1.0 + ratio.powi(4)).sqrt()
					},
					None => s,
				};
				(s, c) = (s * dc + c * ds, c * dc - s * ds);
			}
		}
	}
	buffer(lua, &out)
}

pub(super) fn install(lua: &Lua, a: &Table) -> mlua::Result<()> {
	a.set("partials", lua.create_function(partials)?)
}
