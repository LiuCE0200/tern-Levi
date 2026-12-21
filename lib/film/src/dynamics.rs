//! Stereo dynamics and metering for 48 kHz f64 audio buffers.

use std::{
	collections::VecDeque,
	f64::consts::{PI, TAU},
};

use mlua::{Buffer, Error, Lua, Result, Table};

use super::dsp::{buffer, samples, sos, write_samples};

const RATE: f64 = 48_000.0;

fn stereo(left: &Buffer, right: &Buffer) -> Result<(Vec<f64>, Vec<f64>)> {
	if left.len() != right.len() {
		return Err(Error::runtime("stereo channels differ in length"));
	}
	Ok((samples(left)?, samples(right)?))
}

/// RBJ low or high shelf with unit slope.
fn shelf(low: bool, frequency: f64, gain_db: f64) -> [f64; 6] {
	let amp = 10_f64.powf(gain_db / 40.0);
	let sign = if low { 1.0 } else { -1.0 };
	let (sine, cosine) = (TAU * frequency / RATE).sin_cos();
	let edge = (2.0 * amp).sqrt() * sine;
	let sum = amp + 1.0;
	let diff = amp - 1.0;
	let a0 = sum + sign * diff * cosine + edge;
	[
		amp * (sum - sign * diff * cosine + edge) / a0,
		2.0 * sign * amp * (diff - sign * sum * cosine) / a0,
		amp * (sum - sign * diff * cosine - edge) / a0,
		1.0,
		-2.0 * sign * (diff + sign * sum * cosine) / a0,
		(sum + sign * diff * cosine - edge) / a0,
	]
}

/// BS.1770 integrated LUFS with the RBJ K-weighting stages, 400 ms windows
/// and both the absolute (-70 LUFS) and relative (-10 LU) gates.
fn loudness(left: &mut [f64], right: &mut [f64]) -> f64 {
	const HOP: usize = 4800;
	const BLOCK: usize = 4 * HOP;
	let (sine, cosine) = (TAU * 38.0 / RATE).sin_cos();
	let b0 = (1.0 + cosine) / (2.0 * (1.0 + sine));
	let highpass =
		[b0, -2.0 * b0, b0, 1.0, -2.0 * cosine / (1.0 + sine), (1.0 - sine) / (1.0 + sine)];
	let weighting = [shelf(false, 1500.0, 4.0), highpass];
	sos(left, &weighting);
	sos(right, &weighting);

	// Round to the nearest hop. A partial last window is zero-padded.
	let last = ((left.len() as f64 / RATE - 0.4) / 0.1).round_ties_even() as usize;
	let mut energy = vec![0.0; last + 4];
	for channel in [left, right] {
		for (sum, chunk) in energy.iter_mut().zip(channel.chunks(HOP)) {
			*sum += chunk.iter().map(|x| x * x).sum::<f64>();
		}
	}
	for index in 0..=last {
		energy[index] = energy[index..index + 4].iter().sum::<f64>() / BLOCK as f64;
	}
	energy.truncate(last + 1);
	let absolute = 10_f64.powf((-70.0 + 0.691) / 10.0);
	energy.retain(|&power| power >= absolute);
	if energy.is_empty() {
		return f64::NEG_INFINITY;
	}
	let relative = energy.iter().sum::<f64>() / energy.len() as f64 / 10.0;
	energy.retain(|&power| power > relative.max(absolute));
	if energy.is_empty() {
		return f64::NEG_INFINITY;
	}
	-0.691 + 10.0 * (energy.iter().sum::<f64>() / energy.len() as f64).log10()
}

/// 4x polyphase interpolation: an 81-tap sinc with a Kaiser (beta=5)
/// window. Its integral phase has just one nonzero coefficient.
fn interpolator() -> (f64, [[f64; 3]; 10]) {
	let mut kernel = [0.0; 41];
	for (i, tap) in kernel.iter_mut().enumerate() {
		let x = i as f64 * PI / 4.0;
		let sinc = if i == 0 { 1.0 } else { x.sin() / x };
		// The I0(beta) denominator cancels in the DC normalization.
		let z = 6.25 * (1.0 - (i as f64 / 40.0).powi(2));
		let mut term = 1.0;
		let mut window = 1.0;
		for k in 1..=20 {
			term *= z / f64::from(k * k);
			window += term;
		}
		*tap = sinc * window;
	}
	let scale = 4.0 / (kernel[0] + 2.0 * kernel[1..].iter().sum::<f64>());
	let phases =
		std::array::from_fn(|i| std::array::from_fn(|j| scale * kernel[4 * (9 - i) + 1 + j]));
	(scale * kernel[0], phases)
}

fn true_peaks<'a>(left: &'a [f64], right: &'a [f64]) -> impl Iterator<Item = f64> + 'a {
	let (center, phases) = interpolator();
	(0..left.len()).map(move |i| {
		let mut peak = center * left[i].abs().max(right[i].abs());
		for channel in [left, right] {
			let mut padded;
			let frame = if i >= 9 && i + 10 < channel.len() {
				&channel[i - 9..i + 11]
			} else {
				padded = [0.0; 20];
				let begin = i.saturating_sub(9);
				let end = (i + 11).min(channel.len());
				let offset = 9_usize.saturating_sub(i);
				padded[offset..offset + end - begin].copy_from_slice(&channel[begin..end]);
				&padded[..]
			};
			let (mut early, mut middle, mut late) = (0.0, 0.0, 0.0);
			for (k, &[a, b, c]) in phases.iter().enumerate() {
				let (x, y) = (frame[k], frame[19 - k]);
				early += a * x + c * y;
				middle += b * (x + y);
				late += c * x + a * y;
			}
			peak = peak.max(early.abs()).max(middle.abs()).max(late.abs());
		}
		peak
	})
}

/// Sliding maximum over [i - held, i + ahead], followed by a symmetric
/// moving average and a one-pole release. Both windows reflect at edges.
fn limiter_gain(peaks: &mut [f64], ceiling: f64, look: f64, hold: f64, release: f64) {
	if peaks.iter().all(|&x| x <= ceiling) {
		peaks.fill(1.0);
		return;
	}
	let n = peaks.len();
	let ahead = ((look * RATE).round() as usize).min(n);
	let held = ((hold * RATE).round() as usize).min(n);
	let width = held + ahead + 1;
	let mut window = VecDeque::<(usize, f64)>::with_capacity(width);
	let mut fast = Vec::with_capacity(n);
	for j in 0..n + held + ahead {
		let k = if j < held {
			held - j - 1
		} else if j - held >= n {
			2 * n - 1 - (j - held)
		} else {
			j - held
		};
		let peak = peaks[k];
		if window.front().is_some_and(|&(i, _)| i + width <= j) {
			window.pop_front();
		}
		while window.back().is_some_and(|&(_, x)| x <= peak) {
			window.pop_back();
		}
		window.push_back((j, peak));
		if j + 1 >= width {
			fast.push((ceiling / window[0].1.max(1e-9)).min(1.0));
		}
	}
	let pole = (-1.0 / (release * RATE)).exp();
	let mut slow = 0.0;
	let mut sum = 2.0 * fast[..ahead].iter().sum::<f64>();
	for (i, gain) in peaks.iter_mut().enumerate() {
		let end = i + ahead;
		sum += fast[if end < n { end } else { 2 * n - 1 - end }];
		let average = sum / (2 * ahead + 1) as f64;
		slow = (1.0 - pole) * (average - 1.0) + pole * slow;
		*gain = average.min(slow + 1.0);
		sum -= fast[if i < ahead { ahead - 1 - i } else { i - ahead }];
	}
}

fn linked_gain(left: &mut [f64], right: &mut [f64], gains: &[f64]) {
	for channel in [left, right] {
		for (sample, gain) in channel.iter_mut().zip(gains) {
			*sample *= gain;
		}
	}
}

/// Stereo peak follower, interpolating gain reduction in dB between frame
/// centers.
fn compress(
	left: &mut [f64],
	right: &mut [f64],
	threshold: f64,
	ratio: f64,
	attack: f64,
	release: f64,
	hop: usize,
) {
	let rise = 1.0 - (-(hop as f64) / (attack * RATE)).exp();
	let fall = 1.0 - (-(hop as f64) / (release * RATE)).exp();
	let mut state = 0.0;
	let mut begin = 0;
	for offset in (0..left.len() / hop).map(|i| i * hop) {
		let peak = left[offset..offset + hop]
			.iter()
			.chain(&right[offset..offset + hop])
			.fold(0.0_f64, |peak, sample| peak.max(sample.abs()));
		let target = (20.0 * (peak + 1e-9).log10() - threshold).max(0.0) * (1.0 - 1.0 / ratio);
		let previous = state;
		state += (target - state) * if target > state { rise } else { fall };
		let center = offset + hop / 2;
		for i in begin..center {
			let reduction = if offset == 0 {
				state
			} else {
				previous + (state - previous) * (i - begin) as f64 / hop as f64
			};
			let gain = 10_f64.powf(-reduction / 20.0);
			left[i] *= gain;
			right[i] *= gain;
		}
		begin = center;
	}
	let gain = 10_f64.powf(-state / 20.0);
	for sample in left[begin..].iter_mut().chain(&mut right[begin..]) {
		*sample *= gain;
	}
}

/// Split into driven low and high bands and measure each sample step.
fn band_steps(high: &mut f64, low: &mut f64, drive: f64, last: &mut (f64, f64)) -> (f64, f64) {
	*low *= drive;
	*high = *high * drive - *low;
	let steps = ((*low - last.0).abs(), (*high - last.1).abs());
	*last = (*low, *high);
	steps
}

pub(super) fn install(lua: &Lua, a: &Table) -> Result<()> {
	a.set(
		"shelf",
		lua.create_function(|lua, (low, hz, db): (bool, f64, f64)| {
			lua.create_sequence_from(shelf(low, hz, db))
		})?,
	)?;
	a.set(
		"loudness",
		lua.create_function(|_, (l, r): (Buffer, Buffer)| {
			let (mut left, mut right) = stereo(&l, &r)?;
			Ok(loudness(&mut left, &mut right))
		})?,
	)?;
	a.set(
		"true_peak",
		lua.create_function(|_, (l, r): (Buffer, Buffer)| {
			let (left, right) = stereo(&l, &r)?;
			Ok(true_peaks(&left, &right).fold(0.0_f64, f64::max))
		})?,
	)?;
	a.set(
		"compress",
		lua.create_function(
			|_,
			 (l, r, threshold, ratio, attack, release, hop): (
				Buffer,
				Buffer,
				f64,
				f64,
				f64,
				f64,
				usize,
			)| {
				if hop == 0 {
					return Err(Error::runtime("compressor hop must be positive"));
				}
				let (mut left, mut right) = stereo(&l, &r)?;
				compress(&mut left, &mut right, threshold, ratio, attack, release, hop);
				write_samples(&l, &left)?;
				write_samples(&r, &right)
			},
		)?,
	)?;
	a.set(
		"soft_clip",
		lua.create_function(|lua, (input, ceiling, knee): (Buffer, f64, f64)| {
			let mut audio = samples(&input)?;
			let start = knee * ceiling;
			let width = ceiling - start;
			for sample in &mut audio {
				let over = sample.abs() - start;
				if over > 0.0 {
					*sample = (start + width * (over / width).tanh()).copysign(*sample);
				}
			}
			buffer(lua, &audio)
		})?,
	)?;
	a.set(
		"deess",
		lua.create_function(
			|lua,
			 (l, r, ll, lr, drive, jump, look, hold, release): (
				Buffer,
				Buffer,
				Buffer,
				Buffer,
				f64,
				f64,
				f64,
				f64,
				f64,
			)| {
				if l.len() != ll.len() {
					return Err(Error::runtime("low band and input differ in length"));
				}
				let (mut left, mut right) = stereo(&l, &r)?;
				let (mut low_left, mut low_right) = stereo(&ll, &lr)?;
				let mut last_left = (0.0, 0.0);
				let mut last_right = (0.0, 0.0);
				let mut ratios = Vec::with_capacity(left.len());
				for i in 0..left.len() {
					let (ll, hl) = band_steps(&mut left[i], &mut low_left[i], drive, &mut last_left);
					let (lr, hr) = band_steps(&mut right[i], &mut low_right[i], drive, &mut last_right);
					ratios.push(hl.max(hr) / (jump - ll.max(lr)).max(1e-3));
				}
				limiter_gain(&mut ratios, 1.0, look, hold, release);
				for (high, low) in [(&mut left, low_left), (&mut right, low_right)] {
					for ((h, l), gain) in high.iter_mut().zip(low).zip(&ratios) {
						*h = l + *h * gain;
					}
				}
				Ok((buffer(lua, &left)?, buffer(lua, &right)?))
			},
		)?,
	)?;
	a.set(
		"limit",
		lua.create_function(
			|_, (l, r, ceiling, look, hold, release): (Buffer, Buffer, f64, f64, f64, f64)| {
				let (mut left, mut right) = stereo(&l, &r)?;
				let mut peaks = true_peaks(&left, &right).collect::<Vec<_>>();
				if peaks.iter().any(|&peak| peak > ceiling) {
					limiter_gain(&mut peaks, ceiling, look, hold, release);
					linked_gain(&mut left, &mut right, &peaks);
					write_samples(&l, &left)?;
					write_samples(&r, &right)?;
				}
				Ok(())
			},
		)?,
	)
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn meter_rejects_silence_and_matches_stereo_reference_tone() {
		let mut left = vec![0.0; 48_000];
		let mut right = left.clone();
		assert_eq!(loudness(&mut left, &mut right), f64::NEG_INFINITY);
		for (i, x) in left.iter_mut().enumerate() {
			*x = 0.1 * (TAU * i as f64 / 48.0).sin();
		}
		right.copy_from_slice(&left);
		assert!((loudness(&mut left, &mut right) + 20.04).abs() < 0.05);
	}

	#[test]
	fn limiter_catches_between_sample_peaks_on_either_channel() {
		let mut left = vec![0.0; 2048];
		let mut right = (0..2048)
			.map(|i| if i % 4 < 2 { 0.7 } else { -0.7 })
			.collect::<Vec<_>>();
		let mut peaks = true_peaks(&left, &right).collect::<Vec<_>>();
		assert!((peaks[1024] - 0.7 * 2_f64.sqrt()).abs() < 0.005);
		limiter_gain(&mut peaks, 0.8, 0.003, 0.010, 0.06);
		linked_gain(&mut left, &mut right, &peaks);
		assert!(true_peaks(&right, &left).all(|peak| peak < 0.801));
	}
}
