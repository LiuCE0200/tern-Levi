//! Film captures are side renders of a single settled paint order. They do
//! not hide elements in the document or publish a window recording.

use std::sync::Arc;

use stencil_color::{PremulRgba8, Rgba, Rgba8};

use super::{emit, geometry, replay_capture, subtree_scene, with_capture_plan};
use crate::{Document, NodeId, gfx};

impl Document {
	/// After [`Self::scene`], reads the viewport without `nodes` and a
	/// transparent image of each requested subtree, in request order. The
	/// rectangles locate the images in viewport CSS pixels, including ink
	/// overflow. Ancestor transforms, clipping and opacity are baked in.
	///
	/// Glass and vibrant ink sample the painted base at capture time, not
	/// a moving backdrop. The base includes every unselected sibling, even
	/// those stacked above a subject. Each subject is independent: selecting
	/// both a parent and a child includes the child in both images.
	///
	/// `inlays` paints in viewport CSS pixels above the base, before any
	/// subject samples it. It never becomes part of the window's scene.
	pub fn film_layers(
		&mut self,
		gpu: &gfx::Gpu,
		renderer: &mut gfx::Renderer,
		clear: Rgba,
		nodes: &[NodeId],
		inlays: Option<&Arc<gfx::Scene>>,
	) -> Result<(gfx::Image, Vec<(gfx::Rect, gfx::Image)>), String> {
		let scale = self.scale;
		let viewport = gfx::Rect::from_origin_size(gfx::Vec2::ZERO, self.viewport);
		let size = [viewport.w, viewport.h].map(|v| (v * scale).round() as u32);
		let mut frame = Frame { gpu, renderer, viewport, scale, clear };
		if nodes.is_empty() {
			let (scene, fonts) = self.last_frame();
			let mut base;
			let scene = if let Some(inlays) = inlays {
				base = scene.clone();
				base.append_cached(inlays);
				&base
			} else {
				scene
			};
			let pixels = frame.read(scene, fonts, size, clear)?;
			return Ok((image(size, pixels), Vec::new()));
		}

		// A recording has its own raster grid. Replaying its children directly
		// in viewport space must not publish that grid to the live document.
		let raster = std::mem::take(&mut self.paint.caches.raster);
		let revision = self.paint.caches.raster_revision;
		let result = with_capture_plan(self, |doc, plan| {
			let mut base = gfx::Scene::new(Rgba8::TRANSPARENT);
			replay_capture(
				doc,
				plan,
				gpu,
				frame.renderer,
				&mut base,
				emit::Capture::Except(nodes),
				None,
			);
			if let Some(inlays) = inlays {
				base.append_cached(inlays);
			}
			let pixels = frame.read(&base, &mut doc.fonts, size, clear)?;
			let base = Arc::new(base);
			let mut layers = Vec::with_capacity(nodes.len());
			for &node in nodes {
				let subject = emit::Subject { node, field_overlays: true };
				let (scene, info, bounds) =
					subtree_scene(doc, plan, subject, None, gpu, frame.renderer)
						.map_err(|err| format!("film: cannot capture {node:?}: {err:?}"))?;
				let pixels = frame.subject(scene, &mut doc.fonts, &base, bounds, info.pixel_size)?;
				layers.push((bounds, image(info.pixel_size, pixels)));
			}
			Ok((image(size, pixels), layers))
		});
		self.paint.caches.raster = raster;
		self.paint.caches.raster_revision = revision;
		result
	}
}

/// All side renders for one settled window frame.
struct Frame<'a> {
	gpu:      &'a gfx::Gpu,
	renderer: &'a mut gfx::Renderer,
	viewport: gfx::Rect,
	scale:    f32,
	clear:    Rgba,
}

impl Frame<'_> {
	fn read(
		&mut self,
		scene: &gfx::Scene,
		fonts: &mut crate::text::FontSystem,
		size: [u32; 2],
		clear: Rgba,
	) -> Result<Vec<PremulRgba8>, String> {
		self
			.renderer
			.render_to_premul_rgba(self.gpu, scene, fonts, size, self.scale, clear)
			.ok_or_else(|| format!("film: could not read {}×{} image", size[0], size[1]))
	}

	fn subject(
		&mut self,
		scene: gfx::Scene,
		fonts: &mut crate::text::FontSystem,
		base: &Arc<gfx::Scene>,
		bounds: gfx::Rect,
		size: [u32; 2],
	) -> Result<Vec<PremulRgba8>, String> {
		let samples_base = scene
			.layers()
			.any(|(_, layer)| !layer.backdrop.is_empty() || layer.vibrancy.is_some());
		if !samples_base {
			return self.read(&scene, fonts, size, Rgba::TRANSPARENT);
		}

		// Two composites of the same group S over B, both with real
		// backdrop access: normal gives S + B(1−Sa), destination-out
		// gives B(1−Sa). Subtract in premultiplied RGBA to recover S,
		// including its coverage, without copying a rectangular patch.
		let subject = Arc::new(scene);
		let mut composite = |blend| {
			let mut scene = gfx::Scene::new(Rgba8::TRANSPARENT);
			// Crop *after* filtering: the lens may sample outside the subject.
			let mut crop = gfx::Layer::new(self.viewport.union(&bounds));
			crop.transform = geometry::translate(-bounds.x, -bounds.y);
			crop.set_raster_grid(self.scale, gfx::Vec2::ZERO);
			scene.push_layer(crop);
			scene.fill(self.viewport, gfx::Radii::ZERO, &gfx::Paint::Solid(self.clear));
			scene.append_cached(base);
			let mut layer =
				gfx::Layer::new(gfx::Rect::from_origin_size(gfx::Vec2::ZERO, bounds.size()));
			layer.transform = geometry::translate(bounds.x, bounds.y);
			layer.set_raster_grid(self.scale, gfx::Vec2::ZERO);
			layer.backdrop_scope = gfx::BackdropScope::Inherit;
			layer.blend = blend;
			scene.push_layer(layer);
			scene.append_cached(&subject);
			scene.pop_layer();
			scene.pop_layer();
			self.read(&scene, fonts, size, Rgba::TRANSPARENT)
		};
		let mut over = composite(gfx::BlendMode::Normal)?;
		let outside = composite(gfx::BlendMode::DestinationOut)?;
		for (pixel, behind) in over.iter_mut().zip(outside) {
			for (c, b) in pixel.0.iter_mut().zip(behind.0) {
				*c = c.saturating_sub(b);
			}
		}
		Ok(over)
	}
}

/// The renderer reads premultiplied RGBA; `gfx::Image` holds straight RGBA.
fn image([width, height]: [u32; 2], pixels: Vec<PremulRgba8>) -> gfx::Image {
	let pixels = pixels.into_iter().map(PremulRgba8::unpremultiply).collect();
	gfx::Image { width, height, pixels }
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::{Retention, Tag, css::Property};

	#[test]
	fn film_keeps_the_focused_fields_caret_on_its_own_layer() {
		let Ok(gpu) = gfx::Gpu::new() else { return };
		let mut renderer = gfx::Renderer::new(&gpu);
		let mut doc = Document::new();
		doc.set_viewport(240., 96., 1.);
		let errors = doc.add_sheet(
			"field.css",
			"body{margin:0} .bar{position:absolute;left:40px;top:24px;
			width:160px;height:40px;box-shadow:0 6px 16px #0005;backdrop-filter:brightness(.7)}
			input{width:140px;height:32px;font:16px/20px sans-serif;caret-color:#f00}",
		);
		assert!(errors.is_empty(), "{errors:?}");
		let bar = doc.create(Tag::Div);
		doc.add_class(bar, "bar");
		doc.append(doc.body(), bar);
		let field = doc.create(Tag::Input);
		doc.append(bar, field);
		doc.set_input_value(field, "hello");
		doc.focus(field);
		for (time, shown) in [(0., true), (500., false), (1000., true)] {
			doc.update(time);
			doc.scene(&gpu, &mut renderer);
			let (base, layers) = doc
				.film_layers(&gpu, &mut renderer, Rgba::WHITE, &[bar], None)
				.unwrap();
			let has_caret = |image: &gfx::Image| {
				image.pixels.iter().any(|pixel| {
					let [r, g, b, a] = pixel.0;
					a > 128 && r > 160 && g < 80 && b < 80
				})
			};
			assert_eq!(has_caret(&layers[0].1), shown, "caret at {time} ms");
			assert!(!has_caret(&base));
		}
	}

	#[test]
	fn film_reveals_pattern_under_scrolled_subject_without_changing_recording() {
		let Ok(gpu) = gfx::Gpu::new() else { return };
		let mut renderer = gfx::Renderer::new(&gpu);
		let mut doc = Document::new();
		doc.set_viewport(100.0, 80.0, 2.0);
		let errors = doc.add_sheet(
			"film.css",
			"body{margin:0}
			.pane{position:absolute;left:8px;top:10px;width:60px;height:40px;
				overflow:hidden;transform:translateX(4px)}
			.row{position:relative;width:60px;height:80px;background:#00f}
			.stripe{position:absolute;left:20px;top:0;width:10px;height:80px;background:#0f0}
			.subject{position:absolute;left:10px;top:10px;width:40px;height:32px;
				background:#f00;border-radius:12px}",
		);
		assert!(errors.is_empty(), "{errors:?}");
		let body = doc.body();
		let mut add = |parent, class: &str| {
			let node = doc.create(Tag::Div);
			doc.add_class(node, class);
			doc.append(parent, node);
			node
		};
		let pane = add(body, "pane");
		let row = add(pane, "row");
		let stripe = add(row, "stripe");
		let subject = add(row, "subject");
		doc.set_retention(pane, Retention::FRAGMENT);
		doc.update(0.0);
		doc.set_scroll(pane, 0.0, 16.0);
		doc.update(16.0);
		doc.scene(&gpu, &mut renderer);
		let recording = doc.fragment(pane).unwrap();
		let capture = |doc: &mut Document, renderer: &mut gfx::Renderer, nodes: &[NodeId]| {
			doc.film_layers(&gpu, renderer, Rgba::WHITE, nodes, None)
				.unwrap()
		};
		let (base, layers) = capture(&mut doc, &mut renderer, &[subject]);
		let (bounds, subject_image) = &layers[0];
		assert_eq!(*bounds, gfx::Rect::new(22.0, 4.0, 40.0, 32.0));
		assert_eq!(base.pixel(54, 40).0, [0, 0, 255, 255]);
		assert_eq!(base.pixel(74, 40).0, [0, 255, 0, 255]);
		assert_eq!(subject_image.pixel(30, 32).0, [255, 0, 0, 255]);
		assert_eq!(subject_image.pixel(30, 4).a(), 0, "ancestor clips the top");
		assert_eq!(subject_image.pixel(1, 62).a(), 0, "no underlay in the rounded corner");
		doc.scene(&gpu, &mut renderer);
		assert!(Arc::ptr_eq(&recording, &doc.fragment(pane).unwrap()));
		let (full, _) = capture(&mut doc, &mut renderer, &[]);
		assert_eq!(full.pixel(74, 40).0, [255, 0, 0, 255]);
		doc.style(stripe).text(Property::BackgroundColor, "#ff0");
		doc.style(subject)
			.text(Property::BackgroundColor, "transparent");
		doc.style(subject)
			.text(Property::BackdropFilter, "brightness(.5)");
		doc.update(32.0);
		doc.scene(&gpu, &mut renderer);
		let (changed, layers) = capture(&mut doc, &mut renderer, &[subject]);
		assert_eq!(changed.pixel(74, 40).0, [255, 255, 0, 255]);
		let [r, g, b, a] = layers[0].1.pixel(30, 32).0;
		assert!((126..=129).contains(&r) && g == r && b == 0 && a == 255, "filtered stripe");
		assert_eq!(layers[0].1.pixel(1, 62).a(), 0, "backdrop stays inside the lens");
	}
}
