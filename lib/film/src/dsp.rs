//! Native kernels for the trusted script host. A channel is a Luau buffer
//! of contiguous f64 samples; time and crop offsets are zero-based frames.

use std::{
	borrow::Cow,
	fs,
	io::{self, Read, Write},
	ops::Range,
	path::{Path, PathBuf},
	ptr::NonNull,
	slice,
};

use mlua::{Buffer, Error, Lua, Result, Table, Value, ffi};

mod convolve;
mod filter;

pub(super) use filter::sos;
use filter::{Kind, Section, butter, sweep};

const RATE: u32 = 48000;

fn frames(bytes: usize) -> Result<usize> {
	if !bytes.is_multiple_of(size_of::<f64>()) {
		return Err(Error::runtime("audio buffer must contain whole f64 samples"));
	}
	Ok(bytes / size_of::<f64>())
}

/// Owned work area for algorithms that need to retain or transform the input.
pub(super) fn samples(buf: &Buffer) -> Result<Vec<f64>> {
	let mut data = vec![0.0; frames(buf.len())?];
	buf.clone()
		.cursor()
		.read_exact(bytemuck::cast_slice_mut(&mut data))
		.map_err(Error::external)?;
	Ok(data)
}

pub(super) fn buffer(lua: &Lua, data: &[f64]) -> Result<Buffer> {
	lua.create_buffer(bytemuck::cast_slice::<f64, u8>(data))
}

pub(super) fn write_samples(buf: &Buffer, data: &[f64]) -> Result<()> {
	if buf.len() != size_of_val(data) {
		return Err(Error::runtime("audio buffer length mismatch"));
	}
	buf.write_bytes(0, bytemuck::cast_slice(data));
	Ok(())
}

fn overlap(dest: usize, source: usize, start: isize) -> (Range<usize>, Range<usize>) {
	let begin = (start.max(0) as usize).min(dest);
	let skip = start.min(0).unsigned_abs().min(source);
	let len = (dest - begin).min(source - skip);
	(begin..begin + len, skip..skip + len)
}

fn mix(dest: &mut [f64], source: &[f64], start: isize, gain: f64) {
	let (to, from) = overlap(dest.len(), source.len(), start);
	for (target, &x) in dest[to].iter_mut().zip(&source[from]) {
		*target += x * gain;
	}
}

fn wav(path: &Path, left: &[f64], right: &[f64]) -> io::Result<()> {
	const FRAME: u16 = 6;
	if left.len() != right.len() || left.len() > (u32::MAX - 36) as usize / usize::from(FRAME) {
		return Err(io::Error::new(io::ErrorKind::InvalidInput, "invalid stereo WAV length"));
	}
	let bytes = left.len() as u32 * u32::from(FRAME);
	let mut header = [0; 44];
	header[..4].copy_from_slice(b"RIFF");
	header[4..8].copy_from_slice(&(bytes + 36).to_le_bytes());
	header[8..16].copy_from_slice(b"WAVEfmt ");
	header[16..20].copy_from_slice(&16u32.to_le_bytes());
	header[20..22].copy_from_slice(&1u16.to_le_bytes());
	header[22..24].copy_from_slice(&2u16.to_le_bytes());
	header[24..28].copy_from_slice(&RATE.to_le_bytes());
	header[28..32].copy_from_slice(&(RATE * u32::from(FRAME)).to_le_bytes());
	header[32..34].copy_from_slice(&FRAME.to_le_bytes());
	header[34..36].copy_from_slice(&24u16.to_le_bytes());
	header[36..40].copy_from_slice(b"data");
	header[40..].copy_from_slice(&bytes.to_le_bytes());

	let parent = path
		.parent()
		.filter(|p| !p.as_os_str().is_empty())
		.unwrap_or(Path::new("."));
	fs::create_dir_all(parent)?;
	let mut file = tempfile::NamedTempFile::new_in(parent)?;
	file.write_all(&header)?;
	// Match normalized libsndfile output: saturate to signed PCM32 and
	// retain the high three bytes, little endian, interleaved left first.
	let pcm = |x: f64| ((x * 2147483648.0).round_ties_even() as i32).to_le_bytes();
	let mut block = [0; 6 * 2048];
	for (l, r) in left.chunks(2048).zip(right.chunks(2048)) {
		for ((&a, &b), frame) in l.iter().zip(r).zip(block.chunks_exact_mut(6)) {
			frame[..3].copy_from_slice(&pcm(a)[1..]);
			frame[3..].copy_from_slice(&pcm(b)[1..]);
		}
		file.write_all(&block[..l.len() * 6])?;
	}
	file.persist(path)?;
	Ok(())
}

// A closed set of operations rather than callbacks: none of these can enter
// Lua while Rust holds a view of VM-owned storage.
enum Kernel<'a> {
	Filter(&'a [Section]),
	Sweep(f64),
	Convolve(isize),
	Mix(isize, f64),
	Scale(f64),
	Multiply,
	Peak(&'a mut f64),
	Wav(&'a Path),
}

impl Kernel<'_> {
	fn process(self, out: &mut [f64], x: &[f64], y: &[f64]) -> Result<()> {
		match self {
			Self::Filter(sections) => {
				out.copy_from_slice(x);
				sos(out, sections);
			},
			Self::Sweep(width) => sweep(out, x, y, width)?,
			Self::Convolve(offset) => convolve::convolve(out, x, y, offset),
			Self::Mix(start, gain) => mix(out, x, start, gain),
			Self::Scale(gain) => {
				for sample in out {
					*sample *= gain;
				}
			},
			Self::Multiply => {
				if out.len() != x.len() {
					return Err(Error::runtime("gain buffer length mismatch"));
				}
				for (sample, &gain) in out.iter_mut().zip(x) {
					*sample *= gain;
				}
			},
			Self::Peak(peak) => *peak = x.iter().fold(0.0_f64, |a, b| a.max(b.abs())),
			Self::Wav(path) => wav(path, x, y).map_err(Error::external)?,
		}
		Ok(())
	}

	fn run(
		self,
		lua: &Lua,
		out: Option<&Buffer>,
		x: Option<&Buffer>,
		y: Option<&Buffer>,
	) -> Result<()> {
		let mut result = Ok(());
		// SAFETY: exec_raw holds the VM lock and roots all three arguments.
		// Luau buffers are fixed-size; nil denotes an empty slice. We check
		// alignment and length, snapshot any aliased input before taking the
		// mutable view, and drop all views before leaving the locked closure.
		unsafe {
			lua.exec_raw::<()>((out, x, y), |state| {
				let view = |index| {
					let mut bytes = 0;
					let raw = ffi::lua_tobuffer(state, index, &mut bytes).cast::<f64>();
					let ptr = NonNull::new(raw).unwrap_or_else(NonNull::dangling).as_ptr();
					if !ptr.is_aligned() {
						return Err(Error::runtime("misaligned audio buffer"));
					}
					Ok((ptr, frames(bytes)?))
				};
				result = (|| {
					let (target, len) = view(1)?;
					let read = |index| -> Result<Cow<'_, [f64]>> {
						let (ptr, count) = view(index)?;
						let data = slice::from_raw_parts(ptr, count);
						Ok(if ptr == target {
							Cow::Owned(data.to_vec())
						} else {
							Cow::Borrowed(data)
						})
					};
					let a = read(2)?;
					let b = read(3)?;
					self.process(slice::from_raw_parts_mut(target, len), &a, &b)
				})();
			})?;
		}
		result
	}

	fn render(self, lua: &Lua, x: &Buffer, y: Option<&Buffer>) -> Result<Buffer> {
		let out = lua.create_buffer_with_capacity(x.len())?;
		self.run(lua, Some(&out), Some(x), y)?;
		Ok(out)
	}
}

pub(super) fn install(lua: &Lua, a: &Table) -> Result<()> {
	type FilterArgs = (Buffer, String, f64, Option<u16>, Option<f64>);
	a.set(
		"filter",
		lua.create_function(|lua, (x, kind, hz, order, high): FilterArgs| {
			let kind = match kind.as_str() {
				"lowpass" => Kind::Low,
				"highpass" => Kind::High,
				"bandpass" => Kind::Band(high.ok_or_else(|| Error::runtime("missing upper cutoff"))?),
				_ => return Err(Error::runtime("expected lowpass, highpass or bandpass")),
			};
			let sections = butter(kind, hz, order.unwrap_or(2))?;
			Kernel::Filter(&sections).render(lua, &x, None)
		})?,
	)?;
	a.set(
		"sos",
		lua.create_function(|lua, (x, sections): (Buffer, Vec<Section>)| {
			if sections.iter().any(|s| s[3] != 1.0) {
				return Err(Error::runtime("SOS denominator must be normalized (a0 = 1)"));
			}
			Kernel::Filter(&sections).render(lua, &x, None)
		})?,
	)?;
	a.set(
		"sweep",
		lua.create_function(|lua, (x, cutoff, width): (Buffer, Buffer, Option<f64>)| {
			Kernel::Sweep(width.unwrap_or(0.0)).render(lua, &x, Some(&cutoff))
		})?,
	)?;
	a.set(
		"convolve",
		lua.create_function(|lua, (x, kernel, offset): (Buffer, Buffer, Option<isize>)| {
			Kernel::Convolve(offset.unwrap_or(0)).render(lua, &x, Some(&kernel))
		})?,
	)?;
	a.set(
		"mix",
		lua.create_function(|lua, (out, x, start, gain): (Buffer, Buffer, isize, Option<f64>)| {
			Kernel::Mix(start, gain.unwrap_or(1.0)).run(lua, Some(&out), Some(&x), None)?;
			Ok(out)
		})?,
	)?;
	a.set(
		"mul",
		lua.create_function(|lua, (out, gain): (Buffer, Value)| {
			match gain {
				Value::Buffer(x) => Kernel::Multiply.run(lua, Some(&out), Some(&x), None)?,
				Value::Number(x) => Kernel::Scale(x).run(lua, Some(&out), None, None)?,
				Value::Integer(x) => Kernel::Scale(x as f64).run(lua, Some(&out), None, None)?,
				_ => return Err(Error::runtime("expected a scalar or a gain buffer")),
			}
			Ok(out)
		})?,
	)?;
	a.set(
		"peak",
		lua.create_function(|lua, x: Buffer| {
			let mut peak = 0.0;
			Kernel::Peak(&mut peak).run(lua, None, Some(&x), None)?;
			Ok(peak)
		})?,
	)?;
	a.set(
		"wav",
		lua.create_function(|lua, (path, left, right): (PathBuf, Buffer, Buffer)| {
			Kernel::Wav(&path).run(lua, None, Some(&left), Some(&right))
		})?,
	)
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn shifted_self_mix_uses_original_samples() -> Result<()> {
		let lua = Lua::new();
		let a = lua.create_table()?;
		install(&lua, &a)?;
		let x = buffer(&lua, &[1.0, 2.0, 3.0])?;
		let mix: mlua::Function = a.get("mix")?;
		mix.call::<()>((&x, &x, 1))?;
		assert_eq!(samples(&x)?, [1.0, 3.0, 5.0]);
		mix.call::<()>((&x, &x, -1, 0.5))?;
		assert_eq!(samples(&x)?, [2.5, 5.5, 5.0]);
		Ok(())
	}
}
