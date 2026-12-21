//! Named synthesis streams compatible with NumPy's default_rng([seed,
//! crc32(name)]).

use std::sync::LazyLock;

use mlua::{Lua, Table, UserData, UserDataMethods};

pub(super) fn install(lua: &Lua, audio: &Table) -> mlua::Result<()> {
	audio.set(
		"rng",
		lua.create_function(|_, (name, seed): (mlua::LuaString, Option<u64>)| {
			Ok(Stream::new(seed.unwrap_or(1207), &name.as_bytes()))
		})?,
	)
}

struct Stream {
	state:     u128,
	increment: u128,
}

impl UserData for Stream {
	fn add_methods<M: UserDataMethods<Self>>(methods: &mut M) {
		methods.add_method_mut("normal", |_, stream, ()| Ok(stream.normal()));
		methods.add_method_mut("uniform", |_, stream, (low, high): (Option<f64>, Option<f64>)| {
			let low = low.unwrap_or(0.0);
			let width = high.unwrap_or(1.0) - low;
			if width < 0.0 || !width.is_finite() {
				return Err(mlua::Error::runtime("invalid uniform range"));
			}
			Ok(low + width * stream.unit())
		});
		methods.add_method_mut("noise", |lua, stream, count: usize| {
			let bytes = count
				.checked_mul(8)
				.ok_or_else(|| mlua::Error::runtime("noise buffer too large"))?;
			let out = lua.create_buffer_with_capacity(bytes)?;
			// Write in blocks rather than allocating a second full-length track.
			let mut block = [[0_u8; 8]; 512];
			for start in (0..count).step_by(block.len()) {
				let n = (count - start).min(block.len());
				for sample in &mut block[..n] {
					*sample = stream.normal().to_le_bytes();
				}
				out.write_bytes(start * 8, block[..n].as_flattened());
			}
			Ok(out)
		});
	}
}

// SeedSequence mixes a zero-padded pool of 32-bit words, then cycles through
// the pool twice with a distinct multiplier to expand it to 256 bits.
fn seed_sequence(seed: u64, name: &[u8]) -> [u128; 2] {
	fn hash(value: u32, key: &mut u32, multiplier: u32) -> u32 {
		let value = value ^ *key;
		*key = key.wrapping_mul(multiplier);
		let value = value.wrapping_mul(*key);
		value ^ (value >> 16)
	}

	let checksum = crc32fast::hash(name);
	let entropy = if seed <= u32::MAX as u64 {
		[seed as u32, checksum, 0, 0]
	} else {
		[seed as u32, (seed >> 32) as u32, checksum, 0]
	};
	let mut key = 0x43b0_d7e5;
	let mut mix = |x| hash(x, &mut key, 0x931e_8875);
	let mut pool = entropy.map(&mut mix);
	for src in 0..pool.len() {
		let word = pool[src];
		for (dst, slot) in pool.iter_mut().enumerate() {
			if src != dst {
				let value = slot
					.wrapping_mul(0xca01_f9dd)
					.wrapping_sub(mix(word).wrapping_mul(0x4973_f715));
				*slot = value ^ (value >> 16);
			}
		}
	}

	// PCG takes the high u64 first, each u64 assembled low u32 first.
	let mut key = 0x8b51_f9dd;
	std::array::from_fn(|_| {
		let [a, b, c, d] = pool.map(|word| u128::from(hash(word, &mut key, 0x58f3_8ded)));
		(b << 96) | (a << 64) | (d << 32) | c
	})
}

impl Stream {
	fn new(seed: u64, name: &[u8]) -> Self {
		let [initial, sequence] = seed_sequence(seed, name);
		let increment = (sequence << 1) | 1;
		let mut stream = Self { state: initial.wrapping_add(increment), increment };
		stream.advance();
		stream
	}

	fn advance(&mut self) {
		const MULTIPLIER: u128 = 0x2360_ed05_1fc6_5da4_4385_df64_9fcc_f645;
		self.state = self
			.state
			.wrapping_mul(MULTIPLIER)
			.wrapping_add(self.increment);
	}

	fn next(&mut self) -> u64 {
		self.advance();
		let folded = (self.state >> 64) as u64 ^ self.state as u64;
		folded.rotate_right((self.state >> 122) as u32)
	}

	fn unit(&mut self) -> f64 {
		(self.next() >> 11) as f64 * (1.0 / (1_u64 << 53) as f64)
	}

	fn normal(&mut self) -> f64 {
		let layers = &*LAYERS;
		loop {
			let bits = self.next();
			let index = (bits & 255) as usize;
			let layer = layers[index];
			let magnitude = (bits >> 9) & ((1 << 52) - 1);
			let x = magnitude as f64 * layer.scale;
			let x = if bits & 256 == 0 { x } else { -x };
			if magnitude < layer.fast {
				return x;
			}
			if index == 0 {
				// The base rectangle's overhang represents the entire normal tail.
				loop {
					let excess = -(1.0 / RADIUS) * (-self.unit()).ln_1p();
					let y = -(-self.unit()).ln_1p();
					if y + y > excess * excess {
						let tail = RADIUS + excess;
						return if magnitude & 256 == 0 { tail } else { -tail };
					}
				}
			}
			let y = layer.height + (layers[index - 1].height - layer.height) * self.unit();
			if y < (-0.5 * x * x).exp() {
				return x;
			}
		}
	}
}

#[derive(Clone, Copy, Default)]
struct Layer {
	scale:  f64,
	height: f64,
	fast:   u64,
}

const RADIUS: f64 = 3.654_152_885_361_009;

// Equal-area Ziggurat rectangles under exp(-x²/2). AREA includes the tail
// beyond RADIUS in the base layer. Each inner edge is the next layer's width.
static LAYERS: LazyLock<[Layer; 256]> = LazyLock::new(|| {
	const AREA: f64 = 0.004_928_673_233_974_655;
	const STEPS: f64 = (1_u64 << 52) as f64;
	let mut layers = [Layer::default(); 256];
	let mut width = RADIUS;
	let mut height = (-0.5 * width * width).exp();
	let base = AREA / height;
	layers[0] = Layer { scale: base / STEPS, height: 1.0, fast: (STEPS * width / base) as u64 };
	for index in (1..256).rev() {
		let inner = if index == 1 {
			0.0
		} else {
			(-2.0 * (height + AREA / width).ln()).sqrt()
		};
		layers[index] = Layer { scale: width / STEPS, height, fast: (STEPS * inner / width) as u64 };
		width = inner;
		height = (-0.5 * width * width).exp();
	}
	layers
});

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn named_phases_then_gaussian_draws() -> mlua::Result<()> {
		let lua = Lua::new();
		let audio = lua.create_table()?;
		install(&lua, &audio)?;
		let draw = lua
			.load(
				r#"
			local audio, name, seed = ...
			local stream = audio.rng(name, seed)
			local phase = 0
			for i = 1, 4 do phase = stream:uniform(0, 2 * math.pi) end
			return phase, stream:normal()
		"#,
			)
			.into_function()?;
		for (name, seed, phase, normal) in [
			("keys60", None, 2.3462190918758736, -2.513641517875072),
			("clap", Some(737), 1.636371067203369, -0.10652683668734082),
		] {
			let (angle, sample): (f64, f64) = draw.call((&audio, name, seed))?;
			assert_eq!(angle, phase);
			assert!((sample - normal).abs() < 1e-12);
		}
		Ok(())
	}

	#[test]
	fn noise_tail_draws_and_scalar_continuation() -> mlua::Result<()> {
		let lua = Lua::new();
		let audio = lua.create_table()?;
		install(&lua, &audio)?;
		let (noise, next): (mlua::Buffer, f64) = lua
			.load(
				r#"
			local stream = (...).rng('kick')
			local noise = stream:noise(8191)
			return noise, stream:normal()
		"#,
			)
			.call(audio)?;
		assert_eq!(noise.len(), 8191 * 8);
		for (index, expected) in
			[(0, -0.08344437106563016), (428, -3.963447841616979), (5950, 3.740382388940325)]
		{
			let sample = f64::from_le_bytes(noise.read_bytes(index * 8));
			assert!((sample - expected).abs() < 1e-12, "sample {index}: {sample}");
		}
		assert!((next - 0.9044731585189975).abs() < 1e-12);
		Ok(())
	}
}
