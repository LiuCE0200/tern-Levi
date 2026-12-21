//! The offscreen capture every driver's `shot` uses ([`capture`]).

use stencil_ui::{
	Document, gfx,
	headless::{Phase, settle},
};
use stencil_window::{Pane, clear_color};

/// Whether [`capture`] draws the focused field's text caret.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Caret {
	/// Hidden, like Playwright's `caret: "hide"`: a shot does not depend on
	/// the blink's phase.
	Hidden,
	/// As the window shows it (a video's frames).
	Shown,
}

/// Renders `pane` offscreen at its viewport's device size as a window
/// showing it idle would: waits for what worker threads are producing by
/// running the registered settlers ([`stencil_ui::headless`]) phase by phase
/// (ticking the app at `now_ms`, app time, while [`Phase::Tick`] settlers
/// have work to pull), paints again while layers settle, renders again when
/// the glyph atlas ran out of room.
pub fn capture(
	pane: &mut dyn Pane,
	gpu: &gfx::Gpu,
	renderer: &mut gfx::Renderer,
	transparent: bool,
	now_ms: f64,
	caret: Caret,
) -> gfx::Image {
	let clear = clear_color(pane.background(), transparent);
	prepare(pane, gpu, renderer, now_ms, caret);
	let hide = caret == Caret::Hidden;
	let doc = pane.doc();
	let (scale, gfx::Size { w, h }) = (doc.scale, doc.viewport);
	let px = |v: f32| (v * scale).round() as u32;
	let (scene, glyphs) = doc.frame(gpu, renderer);
	let mut first = renderer.render_to_image(gpu, scene, &mut *glyphs, px(w), px(h), scale, clear);
	// What the GPU read back from that render (backdrop senses) restyles the
	// document: update, paint and render again until a render brings nothing
	// new.
	for _ in 0..RENDER_ROUNDS {
		if !settle(Phase::Render) {
			break;
		}
		let now = pane.doc().now;
		pane.update(now);
		let (scene, glyphs) = pane.doc().frame(gpu, renderer);
		first = renderer.render_to_image(gpu, scene, &mut *glyphs, px(w), px(h), scale, clear);
	}
	let doc = pane.doc();
	let (scene, glyphs) = doc.frame(gpu, renderer);
	// Glyphs the atlas had no room for draw in the next frame, which makes
	// room, and fragment canvases held at a coarse raster scale draw at the
	// exact one; the window renders that frame at once.
	let image = if renderer.missing_glyphs() || renderer.settling() {
		renderer.render_to_image(gpu, scene, glyphs, px(w), px(h), scale, clear)
	} else {
		first
	};
	if hide {
		doc.set_caret_hidden(false);
	}
	image
}

/// Settle the same app update and paint phases before a still or a layered
/// take.
pub(crate) fn prepare(
	pane: &mut dyn Pane,
	gpu: &gfx::Gpu,
	renderer: &mut gfx::Renderer,
	now_ms: f64,
	caret: Caret,
) {
	renderer.set_options(gpu, &pane.render_options());
	for _ in 0..TRACKER_ROUNDS {
		if !settle(Phase::Tick) {
			break;
		}
		pane.tick(now_ms);
		let now = pane.doc().now;
		pane.update(now);
	}
	if settle(Phase::Update) {
		let now = pane.doc().now;
		pane.update(now);
	}
	while settle(Phase::Updates) {
		let now = pane.doc().now;
		pane.update(now);
	}
	let doc = pane.doc();
	if caret == Caret::Hidden {
		doc.set_caret_hidden(true);
	}
	doc.scene(gpu, renderer);
	while settle(Phase::Scene) {
		doc.scene(gpu, renderer);
	}
	if doc.paint().animating {
		doc.scene(gpu, renderer);
	}
}

/// Most renders [`capture`] adds for [`Phase::Render`] settlers (a backdrop
/// sense restyling what it senses: one normally does).
const RENDER_ROUNDS: usize = 3;

/// Most tick rounds [`capture`] spends on [`Phase::Tick`] settlers (tracked
/// highlighting: one normally does; a viewport lexed while it moved takes a
/// second).
const TRACKER_ROUNDS: usize = 4;

/// Frees `renderer`'s copies of `doc`'s images (before the document goes
/// away while the renderer stays).
pub fn release_images(doc: &mut Document, renderer: &mut gfx::Renderer) {
	for entry in doc.images.values_mut() {
		if let Some(id) = entry.uploaded.take() {
			renderer.remove_image(id);
		}
	}
}
