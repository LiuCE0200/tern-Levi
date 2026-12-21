//! Source artwork belongs to the captured base, so any subsequent crop,
//! redaction or lift sees the same pixels as the original frame.

use std::sync::Arc;

use stencil_color::Rgba8;
use stencil_film::Inlay;
use stencil_media::{Look, Svg, SvgFonts};

use super::*;

pub(super) struct Inlays {
	entries: Vec<Entry>,
	scene:   Option<Arc<gfx::Scene>>,
}

struct Entry {
	spec:    Inlay,
	bytes:   Vec<u8>,
	picture: Option<Picture>,
	target:  Option<gfx::Rect>,
}

enum Picture {
	Vector(Svg),
	Raster(gfx::ImageLease, gfx::Size),
}

impl Inlays {
	/// Hash exactly the bytes that will be decoded, but don't parse or upload
	/// anything on a take cache hit.
	pub(super) fn read(specs: &[Inlay]) -> Result<Self, String> {
		let mut entries = Vec::with_capacity(specs.len());
		for spec in specs {
			let bytes = fs::read(&spec.file).map_err(|e| format!("{}: {e}", spec.file.display()))?;
			entries.push(Entry { spec: spec.clone(), bytes, picture: None, target: None });
		}
		Ok(Self { entries, scene: None })
	}

	pub(super) fn write_key(&self, mut out: impl Write) -> Result<(), String> {
		for entry in &self.entries {
			let digest = stencil_hash::stable_hash(&entry.bytes);
			serde_json::to_writer(&mut out, &(&entry.spec, digest)).map_err(|e| e.to_string())?;
		}
		Ok(())
	}

	/// Keep one retained drawing in CSS space until a target moves, becomes
	/// visible or disappears. A companion document has its own renderer.
	pub(super) fn scene(
		&mut self,
		beat: f64,
		anchors: &BTreeMap<String, [f32; 4]>,
		doc: &mut Document,
		gpu: &Gpu,
		renderer: &mut Renderer,
	) -> Result<Option<&Arc<gfx::Scene>>, String> {
		let mut changed = false;
		for entry in &mut self.entries {
			let target = anchors
				.get(&entry.spec.track)
				.filter(|_| beat + 1e-9 >= entry.spec.from)
				.map(|&[x, y, w, h]| gfx::Rect::new(x, y, w, h));
			changed |= entry.target != target;
			entry.target = target;
			if target.is_some()
				&& entry.picture.as_ref().is_none_or(
					|picture| matches!(picture, Picture::Raster(image, _) if !renderer.owns_image(image)),
				) {
				entry.picture = Some(
					Picture::load(&entry.bytes, doc, gpu, renderer)
						.map_err(|e| format!("{}: {e}", entry.spec.file.display()))?,
				);
				changed = true;
			}
		}
		if changed {
			let mut scene = gfx::Scene::new(Rgba8::TRANSPARENT);
			for entry in &self.entries {
				if let (Some(target), Some(picture)) = (entry.target, &entry.picture) {
					picture.draw(&mut scene, target, &entry.spec);
				}
			}
			self.scene = (!scene.is_empty()).then(|| Arc::new(scene));
		}
		Ok(self.scene.as_ref())
	}
}

impl Picture {
	fn load(
		bytes: &[u8],
		doc: &mut Document,
		gpu: &Gpu,
		renderer: &mut Renderer,
	) -> Result<Self, String> {
		let Some(format) = stencil_image::Format::sniff(bytes) else {
			return Svg::parse(bytes, Some(&SvgFonts::of(&mut doc.fonts)))
				.map(Self::Vector)
				.map_err(|e| e.to_string());
		};
		let limits = stencil_image::Limits { side: 16_384, pixels: 64 * 1024 * 1024 };
		let image = stencil_image::decode(format, bytes, limits)
			.map_err(|e| e.to_string())?
			.premultiply();
		let size = gfx::Size::new(image.width as f32, image.height as f32);
		let id = renderer.upload_mipmapped_image(gpu, &gfx::ImageData {
			width:  image.width,
			height: image.height,
			format: gfx::ImageFormat::Rgba8Premul,
			bytes:  bytemuck::cast_vec(image.pixels),
		});
		Ok(Self::Raster(renderer.retire_image_on_drop(id), size))
	}

	fn draw(&self, scene: &mut gfx::Scene, target: gfx::Rect, spec: &Inlay) {
		let rect = if let Some(aspect) = spec.aspect {
			let size = match self {
				Self::Vector(svg) => svg.size(),
				Self::Raster(_, size) => *size,
			};
			let frame = gfx::Rect::from_center_size(
				target.center(),
				gfx::Size::new(target.w.min(target.h * aspect), target.h.min(target.w / aspect)),
			);
			scene.push_clip(frame, gfx::Radii::ZERO);
			let scale = (frame.w / size.w).max(frame.h / size.h);
			let (w, h) = (size.w * scale, size.h * scale);
			gfx::Rect::new(
				frame.x + (frame.w - w) * spec.position[0],
				frame.y + (frame.h - h) * spec.position[1],
				w,
				h,
			)
		} else {
			target
		};
		match self {
			Self::Vector(svg) => svg.drawing().draw(scene, rect, &Look::default()),
			Self::Raster(image, _) => {
				scene.retain_image(image);
				scene.image(rect, gfx::Radii::ZERO, image.id(), 1., gfx::Sampling::HighQuality);
			},
		}
		if spec.aspect.is_some() {
			scene.pop_clip();
		}
	}
}

#[cfg(test)]
mod tests {
	use stencil_color::Rgba;

	use super::*;

	#[test]
	fn timed_cover_uses_the_selected_edge_without_changing_the_window() {
		let Ok(gpu) = Gpu::new() else { return };
		let mut renderer = Renderer::new(&gpu);
		let mut doc = Document::new();
		doc.set_viewport(40., 30., 2.);
		doc.update(0.);
		doc.scene(&gpu, &mut renderer);
		let mut png = Vec::new();
		let red = Rgba8::new(255, 0, 0, 255);
		let blue = Rgba8::new(0, 0, 255, 255);
		stencil_image::encode_png(4, 1, &[red, red, blue, blue], &mut png).unwrap();
		let dir = tempfile::tempdir().unwrap();
		let file = dir.path().join("strip.png");
		fs::write(&file, png).unwrap();
		let mut inlays = Inlays::read(&[Inlay {
			track: "screen".into(),
			file,
			from: 1.5,
			aspect: Some(2.),
			position: [1., 0.5],
		}])
		.unwrap();
		let anchors = BTreeMap::from([("screen".into(), [0., 10., 40., 10.])]);
		let mut capture = |beat| {
			let scene = inlays
				.scene(beat, &anchors, &mut doc, &gpu, &mut renderer)
				.unwrap();
			doc.film_layers(&gpu, &mut renderer, Rgba::WHITE, &[], scene)
				.unwrap()
				.0
		};
		let before = capture(1.49);
		let after = capture(1.5);
		assert_eq!(before.pixel(32, 30).0, [255; 4]);
		assert_eq!(after.pixel(32, 30), blue);
		assert_eq!(after.pixel(12, 30), before.pixel(12, 30));
		let (window, _) = doc
			.film_layers(&gpu, &mut renderer, Rgba::WHITE, &[], None)
			.unwrap();
		assert_eq!(window.pixels, before.pixels);
	}
}
