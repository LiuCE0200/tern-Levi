use std::f64::consts::PI;

use mlua::{Error, Result};
use rustfft::num_complex::Complex64;
use smallvec::SmallVec;

use super::RATE;

pub(super) type Section = [f64; 6];
type Cascade = SmallVec<[Section; 4]>;

#[derive(Clone, Copy)]
pub(super) enum Kind {
	Low,
	High,
	Band(f64),
}

fn warp(hz: f64) -> Result<f64> {
	if !(hz > 0.0 && hz < f64::from(RATE) / 2.0) {
		return Err(Error::runtime("cutoff must be between zero and Nyquist"));
	}
	Ok((PI * hz / f64::from(RATE)).tan())
}

fn digital(p: Complex64) -> Complex64 {
	(1.0 + p) / (1.0 - p)
}

/// Start with the left half of the unit circle. Prewarp the analog critical
/// frequencies so the bilinear transform lands on the requested Hz exactly.
pub(super) fn butter(kind: Kind, hz: f64, order: u16) -> Result<Cascade> {
	let low = warp(hz)?;
	let band = if let Kind::Band(upper) = kind {
		let high = warp(upper)?;
		if high <= low {
			return Err(Error::runtime("bandpass edges must be increasing"));
		}
		Some((high - low, high * low))
	} else {
		None
	};
	let mut sections = Cascade::new();
	for k in 0..order.div_ceil(2) {
		let real = k * 2 + 1 == order;
		let angle = PI * f64::from(2 * k + 1) / (2.0 * f64::from(order));
		let p = Complex64::new(-angle.sin(), if real { 0.0 } else { angle.cos() });
		if let Some((width, product)) = band {
			// s² - width*p*s + product = 0. Recover the smaller root by
			// division to avoid cancellation for widely spaced edges.
			let mid = p * (0.5 * width);
			let big = mid - (mid * mid - product).sqrt();
			let a = digital(big);
			let b = digital(product / big);
			let gain = width / (1.0 + product - width * p).norm();
			if real {
				sections.push([gain, 0.0, -gain, 1.0, -(a + b).re, (a * b).re]);
			} else {
				for pole in [a, b] {
					sections.push([gain, 0.0, -gain, 1.0, -2.0 * pole.re, pole.norm_sqr()]);
				}
			}
		} else {
			// Reciprocal prototype poles for high-pass are just conjugates.
			let pole = digital(p * low);
			let (scale, sign) = if matches!(kind, Kind::High) {
				(1.0, -1.0)
			} else {
				(low, 1.0)
			};
			let gain = scale / (1.0 - p * low).norm();
			if real {
				sections.push([gain, sign * gain, 0.0, 1.0, -pole.re, 0.0]);
			} else {
				let g = gain * gain;
				sections.push([g, 2.0 * sign * g, g, 1.0, -2.0 * pole.re, pole.norm_sqr()]);
			}
		}
	}
	// Put the least resonant sections first and pair the bandpass poles
	// closest to the unit circle with the nearest remaining zeros at ±1.
	sections.sort_unstable_by(|a, b| a[5].total_cmp(&b[5]));
	if band.is_some() {
		let (mut positive, mut negative) = (order, order);
		for s in sections.iter_mut().rev() {
			let plus = if s[4] < 0.0 {
				positive.min(2)
			} else {
				2u16.saturating_sub(negative)
			};
			positive -= plus;
			negative -= 2 - plus;
			s[1] = (2.0 - 2.0 * f64::from(plus)) * s[0];
			s[2] = if plus == 1 { -s[0] } else { s[0] };
		}
	}
	Ok(sections)
}

/// Transposed direct form II with zero initial conditions.
#[derive(Default)]
struct State {
	z1: f64,
	z2: f64,
}

impl State {
	#[inline]
	fn step(&mut self, x: f64, &[b0, b1, b2, _, a1, a2]: &Section) -> f64 {
		let y = b0 * x + self.z1;
		self.z1 = b1 * x - a1 * y + self.z2;
		self.z2 = b2 * x - a2 * y;
		y
	}
}

pub(crate) fn sos(data: &mut [f64], sections: &[Section]) {
	for section in sections {
		let mut state = State::default();
		for x in &mut *data {
			*x = state.step(*x, section);
		}
	}
}

pub(super) fn sweep(out: &mut [f64], input: &[f64], cutoff: &[f64], octaves: f64) -> Result<()> {
	if cutoff.len() != input.len() || !octaves.is_finite() || octaves < 0.0 {
		return Err(Error::runtime("sweep requires one cutoff per sample and a nonnegative width"));
	}
	// Slot 0 = 40 Hz, slot 35 is just above 16 kHz. A section needs all
	// preceding samples for its IIR state, but nothing after its last use.
	let mut ends = [0; 36];
	let mut slots = Vec::with_capacity(input.len());
	for (i, &hz) in cutoff.iter().enumerate() {
		let slot = (hz.clamp(40.0, 16000.0) / 40.0).log2() * 4.0;
		let index = slot as usize;
		ends[index] = i + 1;
		ends[index + 1] = i + 1;
		slots.push(slot);
	}
	let ratio = (0.5 * octaves).exp2();
	out.fill(0.0);
	for (index, end) in ends.into_iter().enumerate() {
		if end == 0 {
			continue;
		}
		let centre = 40.0 * (index as f64 / 4.0).exp2();
		let sections = if octaves == 0.0 {
			butter(Kind::Low, centre, 2)?
		} else {
			butter(Kind::Band((centre * ratio).min(22000.0)), centre / ratio, 2)?
		};
		let mut first = State::default();
		let mut second = State::default();
		for i in 0..end {
			let mut x = first.step(input[i], &sections[0]);
			if let Some(s) = sections.get(1) {
				x = second.step(x, s);
			}
			let weight = (1.0 - (slots[i] - index as f64).abs()).max(0.0);
			out[i] += x * weight;
		}
	}
	Ok(())
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn first_order_complementary_impulses() {
		// At a quarter of the sample rate the transformed pole is at zero.
		for (kind, expected) in [(Kind::Low, 0.5), (Kind::High, -0.5)] {
			let mut response = [1.0, 0.0, 0.0];
			sos(&mut response, &butter(kind, 12000.0, 1).unwrap());
			for (x, y) in response.into_iter().zip([0.5, expected, 0.0]) {
				assert!((x - y).abs() < 1e-14);
			}
		}
	}

	#[test]
	fn bandpass_half_power_edges() {
		for order in [1, 2, 5] {
			let filter = butter(Kind::Band(7100.0), 350.0, order).unwrap();
			for hz in [350.0, 7100.0] {
				let z = Complex64::from_polar(1.0, -2.0 * PI * hz / f64::from(RATE));
				let power: f64 = filter
					.iter()
					.map(|&[b, c, d, _, e, f]| {
						((b + z * (c + z * d)) / (1.0 + z * (e + z * f))).norm_sqr()
					})
					.product();
				assert!((power - 0.5).abs() < 1e-11);
			}
		}
	}
}
