//! Offline measurements of the audio host's 48 kHz stereo signals. Keep a
//! snapshot across queries so short windows don't keep copying both tracks.

use std::f64::consts::TAU;

use mlua::{Buffer, Error, Lua, Result, Table, UserData, UserDataMethods};
use rustfft::{FftPlanner, num_complex::Complex64};

use crate::dsp::{buffer, samples};

mod plot;

const RATE: usize = 48_000;

fn read_pcm24(lua: &Lua, data: mlua::LuaString) -> Result<(Buffer, Buffer)> {
	let bytes = data.as_bytes();
	if !bytes.len().is_multiple_of(6) {
		return Err(Error::runtime("incomplete stereo PCM_24 frame"));
	}
	let mut channel = vec![0.; bytes.len() / 6];
	let mut decode = |offset: usize| {
		for (sample, frame) in channel.iter_mut().zip(bytes.chunks_exact(6)) {
			let [a, b, c] = [frame[offset], frame[offset + 1], frame[offset + 2]];
			*sample = f64::from(i32::from_le_bytes([0, a, b, c])) / 2_147_483_648.;
		}
		buffer(lua, &channel)
	};
	Ok((decode(0)?, decode(3)?))
}

/// The clock being checked runs in binary floating point. Compute a separate
/// reference from the shortest decimal representations, rounding ties to even.
fn beat_sample(_: &Lua, (beat, bpm): (f64, f64)) -> Result<f64> {
	fn decimal(v: f64) -> (u128, i32) {
		let s = format!("{v:e}");
		let (digits, exp) = s.split_once('e').unwrap();
		let mantissa = digits
			.bytes()
			.filter(u8::is_ascii_digit)
			.fold(0u128, |n, b| n * 10 + u128::from(b - b'0'));
		(mantissa, exp.parse::<i32>().unwrap() - digits.len().saturating_sub(2) as i32)
	}
	if !beat.is_finite() || !bpm.is_finite() || bpm <= 0. {
		return Err(Error::runtime("expected a finite beat and positive tempo"));
	}
	if beat == 0. {
		return Ok(0.);
	}
	let (a, e) = decimal(beat.abs());
	let (b, f) = decimal(bpm);
	let mut num = a * (60 * RATE) as u128;
	let mut den = b;
	let scale = |v: u128, power: i32| 10u128.checked_pow(power as u32)?.checked_mul(v);
	if e > f {
		num = scale(num, e - f).ok_or_else(|| Error::runtime("beat outside sample range"))?;
	} else if let Some(value) = scale(den, f - e) {
		den = value;
	} else {
		return Ok(0.);
	}
	let (q, r) = (num / den, num % den);
	let up = r > den - r || (r == den - r && q % 2 == 1);
	Ok(beat.signum() * (q + u128::from(up)) as f64)
}

struct Signal {
	left:  Vec<f64>,
	right: Vec<f64>,
}

impl Signal {
	fn span(&self, start: usize, end: usize) -> Result<(&[f64], &[f64])> {
		if start >= end || end > self.left.len() {
			return Err(Error::runtime("invalid audio span"));
		}
		Ok((&self.left[start..end], &self.right[start..end]))
	}

	fn measure(&self, lua: &Lua, start: usize, end: usize) -> Result<Table> {
		let (left, right) = self.span(start, end)?;
		let n = left.len() as f64;
		let (mut l, mut r, mut ll, mut rr, mut lr) = (0., 0., 0., 0., 0.);
		let (mut peak, mut jump, mut at) = (0_f64, 0_f64, start);
		let (mut prev_l, mut prev_r) = (left[0], right[0]);
		for (i, (&x, &y)) in left.iter().zip(right).enumerate() {
			l += x;
			r += y;
			ll += x * x;
			rr += y * y;
			lr += x * y;
			peak = peak.max(x.abs()).max(y.abs());
			let step = (x - prev_l).abs().max((y - prev_r).abs());
			if step > jump {
				jump = step;
				at = start + i - 1;
			}
			(prev_l, prev_r) = (x, y);
		}
		let t = lua.create_table_with_capacity(0, 7)?;
		t.set("left", l / n)?;
		t.set("right", r / n)?;
		t.set("peak", peak)?;
		t.set("jump", jump)?;
		t.set("at", at)?;
		t.set("ms", (ll + rr) / (2. * n))?;
		t.set("corr", (lr - l * r / n) / ((ll - l * l / n) * (rr - r * r / n)).sqrt())?;
		Ok(t)
	}

	/// Pack the two real channels into one complex transform. The sum of a
	/// bin and its reflection cancels the cross terms between the channels.
	fn bands(&self, start: usize, end: usize, edges: Vec<f64>) -> Result<Vec<f64>> {
		let (left, right) = self.span(start, end)?;
		let n = left.len();
		let mut bins: Vec<_> = left
			.iter()
			.zip(right)
			.map(|(&l, &r)| Complex64::new(l, r))
			.collect();
		FftPlanner::new().plan_fft_forward(n).process(&mut bins);
		let index = |hz: f64| ((hz * n as f64 / RATE as f64).ceil() as usize).min(n / 2 + 1);
		Ok(edges
			.windows(2)
			.map(|pair| {
				let mut power = 0.;
				for k in index(pair[0])..index(pair[1]) {
					let mirror = if k == 0 { 0 } else { n - k };
					power += bins[k].norm_sqr() + bins[mirror].norm_sqr();
				}
				power / (2. * (n as f64).powi(2))
			})
			.collect())
	}

	/// One-sided mid-channel PSD. Remove the mean before the periodic Tukey
	/// window; taper 1 gives the Hann window used by Welch's estimator.
	fn periodograms(
		&self,
		size: usize,
		hop: usize,
		taper: f64,
		mut visit: impl FnMut(usize, &[f64]),
	) {
		let window: Vec<_> = (0..size)
			.map(|i| {
				let phase = (i.min(size - i) as f64 / (taper * size as f64)).min(0.5);
				0.5 - 0.5 * (TAU * phase).cos()
			})
			.collect();
		let scale = 1. / (RATE as f64 * window.iter().map(|x| x * x).sum::<f64>());
		let fft = FftPlanner::new().plan_fft_forward(size);
		let mut scratch = vec![Complex64::default(); fft.get_inplace_scratch_len()];
		let mut bins = vec![Complex64::default(); size];
		let mut psd = vec![0.; size / 2 + 1];
		for (frame, i) in (0..=self.left.len() - size).step_by(hop).enumerate() {
			let mut sum = 0.;
			for (j, bin) in bins.iter_mut().enumerate() {
				*bin = Complex64::new((self.left[i + j] + self.right[i + j]) * 0.5, 0.);
				sum += bin.re;
			}
			let mean = sum / size as f64;
			for (bin, w) in bins.iter_mut().zip(&window) {
				bin.re = (bin.re - mean) * w;
			}
			fft.process_with_scratch(&mut bins, &mut scratch);
			for (k, power) in psd.iter_mut().enumerate() {
				let sides = if k == 0 || 2 * k == size { 1. } else { 2. };
				*power = bins[k].norm_sqr() * scale * sides;
			}
			visit(frame, &psd);
		}
	}

	/// Matched filter on first differences, searching near each expected
	/// sample. Only complete windows contribute to the measurement.
	fn offsets(&self, template: Buffer, positions: Vec<usize>, reach: usize) -> Result<Vec<isize>> {
		let template = samples(&template)?;
		if template.len() < 2 || reach > self.left.len() {
			return Err(Error::runtime("invalid correlation window"));
		}
		let diff: Vec<_> = template.windows(2).map(|w| w[1] - w[0]).collect();
		let mut offsets = Vec::with_capacity(positions.len());
		let mut window = vec![0.; diff.len() + 2 * reach];
		for pos in positions {
			if pos < reach || pos > self.left.len() || template.len() + reach > self.left.len() - pos {
				continue;
			}
			let mid = |i: usize| (self.left[i] + self.right[i]) * 0.5;
			let start = pos - reach;
			for (i, value) in window.iter_mut().enumerate() {
				*value = mid(start + i + 1) - mid(start + i);
			}
			let (mut best, mut offset) = (f64::NEG_INFINITY, 0);
			for (i, part) in window.windows(diff.len()).enumerate() {
				let score = part.iter().zip(&diff).map(|(x, y)| x * y).sum::<f64>();
				if score > best {
					best = score;
					offset = i as isize - reach as isize;
				}
			}
			offsets.push(offset);
		}
		Ok(offsets)
	}
}

impl UserData for Signal {
	fn add_methods<M: UserDataMethods<Self>>(methods: &mut M) {
		methods.add_method("measure", |lua, s, (start, end)| s.measure(lua, start, end));
		methods.add_method("bands", |_, s, (start, end, edges)| s.bands(start, end, edges));
		methods.add_method("energy", |_, s, (start, end)| {
			let (l, r) = s.span(start, end)?;
			Ok(l.iter().zip(r).map(|(x, y)| x * x + y * y).sum::<f64>())
		});
		methods.add_method("side_ratio", |_, s, ()| {
			let (mut side, mut mid) = (0., 0.);
			for (l, r) in s.left.iter().zip(&s.right) {
				side += (l - r).powi(2);
				mid += (l + r).powi(2);
			}
			Ok(side / mid)
		});
		methods.add_method("welch", |_, s, size: usize| {
			let size = size.min(s.left.len());
			if size < 2 {
				return Err(Error::runtime("a spectrum needs at least two samples"));
			}
			let mut density = vec![0.; size / 2 + 1];
			let mut count = 0.;
			s.periodograms(size, size.div_ceil(2), 1., |_, psd| {
				for (d, p) in density.iter_mut().zip(psd) {
					*d += p;
				}
				count += 1.;
			});
			for d in &mut density {
				*d /= count;
			}
			Ok((density, size))
		});
		methods.add_method("offsets", |_, s, (template, positions, reach)| {
			s.offsets(template, positions, reach)
		});
		methods.add_method("spectrogram", plot::save);
	}
}

pub(super) fn install(lua: &Lua, a: &Table) -> Result<()> {
	a.set("read_pcm24", lua.create_function(read_pcm24)?)?;
	a.set("beat_sample", lua.create_function(beat_sample)?)?;
	a.set(
		"analysis",
		lua.create_function(|_, (l, r): (Buffer, Buffer)| {
			if l.len() != r.len() || l.is_empty() {
				return Err(Error::runtime("expected a nonempty stereo pair"));
			}
			Ok(Signal { left: samples(&l)?, right: samples(&r)? })
		})?,
	)
}
