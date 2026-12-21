//! A silhouette match cut. At the locked end of the last shot, key the
//! foreground from the actual projected image. Match the upper and lower
//! edges at equal fractions of its span with those of the rendered title
//! icon. Only this small pair of profiles is needed during the transition.

use std::sync::LazyLock;

use smallvec::smallvec;
use stencil_color::Rgba8;
use stencil_gfx as gfx;

use crate::model::{Channel, Ease, Morph};

const COLUMNS: usize = 768;
static FILTER: LazyLock<gfx::FilterKind> = LazyLock::new(|| {
	gfx::register_filter(gfx::FilterDesc {
		label:   "film contour match",
		wgsl:    include_str!("contour.wgsl").into(),
		passes:  1,
		margin:  |_| 0.,
		spatial: None,
	})
});

struct Profile {
	left:  f32,
	width: f32,
	edges: Vec<[f32; 2]>,
}

impl Profile {
	fn trace(
		image: &gfx::Image,
		rows: u32,
		mut includes: impl FnMut(Rgba8) -> bool,
	) -> Option<Self> {
		let mut span = vec![[u32::MAX, 0]; image.width as usize];
		for (y, row) in image
			.pixels
			.chunks_exact(image.width as usize)
			.take(rows as usize)
			.enumerate()
		{
			for (range, &pixel) in span.iter_mut().zip(row) {
				if includes(pixel) {
					range[0] = range[0].min(y as u32);
					range[1] = y as u32 + 1;
				}
			}
		}
		let mut points = span.iter().enumerate().filter(|(_, r)| r[0] < r[1]);
		let (left, first) = points.next()?;
		let right = points.clone().next_back()?.0;
		let width = (right - left) as f32;
		let mut a = (left, first);
		let mut b = points.next()?;
		let mut edges = Vec::with_capacity(COLUMNS);
		for i in 0..COLUMNS {
			let x = left as f32 + width * (i as f32 / (COLUMNS - 1) as f32);
			while (b.0 as f32) < x {
				a = b;
				b = points.next()?;
			}
			let f = (x - a.0 as f32) / (b.0 - a.0) as f32;
			edges.push(std::array::from_fn(|k| {
				let start = a.1[k] as f32;
				(start + (b.1[k] as f32 - start) * f) / image.height as f32
			}));
		}
		Some(Self { left: left as f32, width, edges })
	}

	// Two A8 rows per ordinate keep subpixel precision at large export sizes.
	// Linear sampling along x interpolates both bytes with the same weights.
	fn write(&self, rows: &mut [u8]) {
		for (x, edges) in self.edges.iter().enumerate() {
			for (index, y) in edges.iter().enumerate() {
				let [hi, lo] = ((y * f32::from(u16::MAX)).round() as u16).to_be_bytes();
				rows[2 * index * COLUMNS + x] = hi;
				rows[(2 * index + 1) * COLUMNS + x] = lo;
			}
		}
	}
}

pub(crate) struct Contour {
	texture: gfx::ImageId,
	spans:   [f32; 4],
}

impl Contour {
	pub fn new(
		gpu: &gfx::Gpu,
		renderer: &mut gfx::Renderer,
		source: &gfx::Image,
		target: &gfx::Image,
		icon_bottom: u32,
		morph: &Morph,
	) -> Result<Self, String> {
		let a = Profile::trace(source, source.height, |pixel| {
			let rgb = pixel.rgb();
			match morph.channel {
				Channel::BlueRed => f32::from(rgb.b()) - f32::from(rgb.r()) < morph.threshold,
				Channel::GreenRed => f32::from(rgb.g()) - f32::from(rgb.r()) < morph.threshold,
				Channel::Luma => (rgb.luma() * 255.) as f32 > morph.threshold,
			}
		})
		.ok_or("no silhouette in the last shot at the configured threshold")?;
		let b = Profile::trace(target, icon_bottom, |pixel| pixel.rgb().luma() * 255. > 152.)
			.ok_or("no light silhouette in the title icon")?;
		let mut bytes = vec![0; COLUMNS * 8];
		let (first, second) = bytes.split_at_mut(COLUMNS * 4);
		a.write(first);
		b.write(second);
		let texture = renderer.upload_image(gpu, &gfx::ImageData {
			width: COLUMNS as u32,
			height: 8,
			format: gfx::ImageFormat::A8,
			bytes,
		});
		Ok(Self { texture, spans: [a.left, a.width, b.left, b.width] })
	}

	pub fn pass(&self, morph: &Morph, cut: f64, at: f64, shutter: f64) -> gfx::Filter {
		let duration = morph.settle - cut;
		let develop = Ease::Inout.at(((at - morph.isolate) / (cut - morph.isolate)) as f32);
		let release = Ease::Inout.at(((morph.settle - at) / duration.min(0.19)) as f32);
		let phase = ((at - cut) / duration) as f32;
		let exposure = if at < cut {
			0.
		} else {
			(shutter / duration) as f32
		};
		gfx::Filter::Custom {
			kind:   *FILTER,
			aux:    Some(self.texture),
			shape:  None,
			params: smallvec![self.spans, [phase, exposure, develop, release]],
		}
	}
}

#[cfg(test)]
mod tests {
	use stencil_color::Rgb8;

	use super::*;

	#[test]
	fn a_gap_between_wings_interpolates_both_edges_and_omits_the_baseline() {
		let mut image = gfx::Image { width: 7, height: 8, pixels: vec![Rgb8::BLACK.opaque(); 56] };
		for (x, rows) in [(1, 1..3), (5, 3..6)] {
			for y in rows {
				image.pixels[y * 7 + x] = Rgb8::WHITE.opaque();
			}
		}
		image.pixels[49..].fill(Rgb8::WHITE.opaque());
		let shape = Profile::trace(&image, 7, |p| p.rgb() == Rgb8::WHITE).unwrap();
		assert_eq!((shape.left, shape.width), (1., 4.));
		let [top, bottom] = shape.edges[COLUMNS / 2];
		assert!((top - 2. / 8.).abs() < 0.001 && (bottom - 4.5 / 8.).abs() < 0.001);
	}
}
