use rustfft::{FftPlanner, num_complex::Complex64};

use super::{mix, overlap};

/// Linear convolution cropped to `offset..offset + out.len()`. Use the
/// shorter input as the kernel, even when the signal is shorter than its IR.
pub(super) fn convolve(out: &mut [f64], a: &[f64], b: &[f64], offset: isize) {
	let (input, kernel) = if a.len() >= b.len() { (a, b) } else { (b, a) };
	out.fill(0.0);
	if kernel.is_empty()
		|| offset >= (input.len() + kernel.len() - 1) as isize
		|| offset <= -(out.len() as isize)
	{
		return;
	}
	if kernel.len() <= 32 {
		for (i, &gain) in kernel.iter().enumerate() {
			mix(out, input, i as isize - offset, gain);
		}
		return;
	}

	// Zero padding by taps-1 prevents wraparound. Reuse plans and scratch
	// across blocks; a long reverb never requires a film-length FFT.
	let tail = kernel.len() - 1;
	let size = (kernel.len() * 4)
		.min(input.len() + tail)
		.next_power_of_two();
	let stride = size - tail;
	let mut planner = FftPlanner::new();
	let forward = planner.plan_fft_forward(size);
	let inverse = planner.plan_fft_inverse(size);
	let scratch_len = forward
		.get_inplace_scratch_len()
		.max(inverse.get_inplace_scratch_len());
	let mut scratch = vec![Complex64::default(); scratch_len];
	let mut response = vec![Complex64::default(); size];
	for (z, &tap) in response.iter_mut().zip(kernel) {
		z.re = tap / size as f64;
	}
	forward.process_with_scratch(&mut response, &mut scratch);
	let mut block = vec![Complex64::default(); size];
	for (i, chunk) in input.chunks(stride).enumerate() {
		let start = (i * stride) as isize - offset;
		let (dest, source) = overlap(out.len(), chunk.len() + tail, start);
		if dest.is_empty() {
			continue;
		}
		for (z, &sample) in block.iter_mut().zip(chunk) {
			*z = Complex64::new(sample, 0.0);
		}
		block[chunk.len()..].fill(Complex64::default());
		forward.process_with_scratch(&mut block, &mut scratch);
		for (z, h) in block.iter_mut().zip(&response) {
			*z *= *h;
		}
		inverse.process_with_scratch(&mut block, &mut scratch);
		for (target, z) in out[dest].iter_mut().zip(&block[source]) {
			*target += z.re;
		}
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn short_signal_with_longer_kernel() {
		let mut out = [0.0; 2];
		convolve(&mut out, &[2.0, 3.0], &[1.0, 2.0, 4.0], 1);
		assert_eq!(out, [7.0, 14.0]);
	}

	#[test]
	fn centred_impulses_across_fft_blocks() {
		let mut x = [0.0; 230];
		x[223] = 2.0;
		x[224] = -1.0;
		let mut out = [0.0; 230];
		convolve(&mut out, &x, &[1.0; 33], 16);
		for (i, y) in out.into_iter().enumerate() {
			let expected = match i {
				0..207 => 0.0,
				207 => 2.0,
				_ => 1.0,
			};
			assert!((y - expected).abs() < 1e-12);
		}
	}
}
