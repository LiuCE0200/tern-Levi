//! Capture a take at frame boundaries, including frames inside long commands.

use std::collections::{BTreeMap, BTreeSet};

use stencil_color::{Rgb8, Rgba8};
use stencil_film::{
	Pick, Track,
	archive::{Frame, Writer},
};
use stencil_hash::HashMap;
use stencil_ui::headless::{Phase, settle};
use stencil_window::clear_color;

use super::*;

pub(in crate::session) struct Recorder {
	writer: Writer,
	tracks: BTreeMap<String, Track>,
	inlays: Inlays,
	found:  BTreeSet<String>,
	field:  HashMap<Rgba8, usize>,
	ms:     f64,
	step:   f64,
	next:   u64,
	end:    f64,
	origin: f64,
	beat:   f64,
	rate:   f64,
	failed: Option<String>,
}

impl Recorder {
	fn time(&self) -> f64 {
		self.next as f64 * self.step
	}

	fn clock(&self, beat: f64) -> f64 {
		self.origin + (beat - self.beat) * self.ms * self.rate
	}

	pub(in crate::session) fn due(&self) -> f64 {
		if self.failed.is_some() || self.rate == 0. || self.time() >= self.end {
			f64::INFINITY
		} else {
			// A beat owns the inputs on that beat. Sample inside the frame,
			// not at the preceding wait's inclusive endpoint.
			self.clock((self.time() + self.step * 0.5).min(self.end))
		}
	}

	fn capture(
		&mut self,
		pane: &mut dyn Pane,
		gpu: &Gpu,
		renderer: &mut Renderer,
		transparent: bool,
		now: f64,
	) -> Result<(), String> {
		let mut anchors = BTreeMap::new();
		let mut subjects = Vec::new();
		let mut masks = Vec::new();
		let mut regions = Vec::new();
		let clear = clear_color(pane.background(), transparent);
		crate::capture::prepare(pane, gpu, renderer, now, Caret::Shown);
		let doc = pane.doc();
		let size = [doc.viewport.w, doc.viewport.h];
		let view = gfx::Rect::new(0., 0., size[0], size[1]);
		for (key, track) in &self.tracks {
			let mut node = None;
			let bounds = if let Some([x, y, w, h]) = track.region {
				gfx::Rect::new(x, y, w, h)
			} else {
				let selector = track.selector.as_deref().unwrap();
				let nodes = if selector == "@focus" {
					doc.focused().into_iter().collect()
				} else {
					dump::query(doc, selector)?
				};
				let mut visible = nodes.into_iter().filter_map(|n| {
					let r = doc.rect(n).raw();
					(r.w > 0. && r.h > 0.).then_some((n, r))
				});
				let selection = match &track.pick {
					None if track.redact => visible.reduce(|(n, a), (_, b)| (n, a.union(&b))),
					Some(Pick::Index(index)) => visible.nth(*index),
					Some(Pick::Name(value)) if value == "last" => visible.next_back(),
					Some(Pick::Name(value)) if value == "all" => {
						visible.reduce(|(n, a), (_, b)| (n, a.union(&b)))
					},
					_ => visible.next(),
				};
				let Some((n, r)) = selection else { continue };
				if !matches!(&track.pick,Some(Pick::Name(value)) if value=="all") {
					node = Some(n);
				}
				r
			};
			let r = bounds.intersect(&view);
			if r.w <= 0. || r.h <= 0. {
				continue;
			}
			anchors.insert(key.clone(), coords(bounds));
			if track.redact {
				masks.push(r);
				self.found.insert(key.clone());
			} else if track.isolate {
				if let Some(n) = node {
					subjects.push((key, n));
				} else {
					regions.push((key, r));
				}
				self.found.insert(key.clone());
			}
		}
		let nodes: Vec<_> = subjects.iter().map(|(_, n)| *n).collect();
		let inlays = self
			.inlays
			.scene(self.time(), &anchors, doc, gpu, renderer)?;
		let (mut base, mut isolated) = doc.film_layers(gpu, renderer, clear, &nodes, inlays)?;
		for _ in 0..3 {
			if !settle(Phase::Render) && !renderer.missing_glyphs() && !renderer.settling() {
				break;
			}
			let now = pane.doc().now;
			pane.update(now);
			let doc = pane.doc();
			doc.scene(gpu, renderer);
			(base, isolated) = doc.film_layers(gpu, renderer, clear, &nodes, inlays)?;
		}
		let mut layers = BTreeMap::new();
		for mask in &masks {
			redact(&mut base, view, *mask);
		}
		for ((name, _), (bounds, mut image)) in subjects.into_iter().zip(isolated) {
			for mask in &masks {
				redact(&mut image, bounds, *mask);
			}
			layers.insert(name.clone(), (self.writer.image(&image)?, coords(bounds)));
		}
		// Leave the raster intact. Cutting and resampling the patch even
		// when flush can draw a seam across a subsequent scene in this take.
		let grounds = regions
			.into_iter()
			.map(|(name, r)| (name.clone(), ground(&base, view, r, &mut self.field).0))
			.collect();
		let base = self.writer.image(&base)?;
		self
			.writer
			.push(Frame { time: self.time(), size, base, anchors, layers, grounds });
		self.next += 1;
		Ok(())
	}
}

/// The dominant field *outside* a raster selection. Ignore its own fill,
/// outlines and the first few pixels of shadow. An entire floating window
/// with no surrounding pixels exposes the stage itself.
fn ground(
	image: &gfx::Image,
	view: gfx::Rect,
	rect: gfx::Rect,
	counts: &mut HashMap<Rgba8, usize>,
) -> Rgba8 {
	counts.clear();
	let mut best = Rgb8::BLACK.opaque();
	let mut most = 0;
	let sx = image.width as f32 / view.w;
	let sy = image.height as f32 / view.h;
	let mut sample = |x: f32, y: f32| {
		if x >= 0. && y >= 0. && x < view.w && y < view.h {
			let color = image
				.pixel(((x * sx) as u32).min(image.width - 1), ((y * sy) as u32).min(image.height - 1));
			let n = counts.entry(color).or_default();
			*n += 1;
			if *n > most {
				most = *n;
				best = color;
			}
		}
	};
	for margin in [4., 6., 8., 10.] {
		let ring = rect.outset(margin);
		for n in 0..=128 {
			let t = n as f32 / 128.;
			let x = ring.x + t * ring.w;
			let y = ring.y + t * ring.h;
			sample(x, ring.y);
			sample(x, ring.y + ring.h);
			sample(ring.x, y);
			sample(ring.x + ring.w, y);
		}
	}
	best
}

fn coords(rect: gfx::Rect) -> [f32; 4] {
	[rect.x, rect.y, rect.w, rect.h]
}
fn pixels(image: &gfx::Image, bounds: gfx::Rect, rect: gfx::Rect) -> [u32; 4] {
	let sx = image.width as f32 / bounds.w;
	let sy = image.height as f32 / bounds.h;
	let x = (rect.x - bounds.x) * sx;
	let y = (rect.y - bounds.y) * sy;
	[
		x.floor() as u32,
		y.floor() as u32,
		((x + rect.w * sx).ceil() as u32).min(image.width),
		((y + rect.h * sy).ceil() as u32).min(image.height),
	]
}
fn redact(image: &mut gfx::Image, bounds: gfx::Rect, mask: gfx::Rect) {
	let rect = bounds.intersect(&mask);
	if rect.w <= 0. || rect.h <= 0. {
		return;
	}
	let [left, top, right, bottom] = pixels(image, bounds, rect);
	for row in image
		.pixels
		.chunks_exact_mut(image.width as usize)
		.take(bottom as usize)
		.skip(top as usize)
	{
		row[left as usize..right as usize].fill(Rgb8::BLACK.opaque());
	}
}

impl<A: Harness> Session<A> {
	pub(in crate::session) fn sample_take(&mut self) {
		let now = self.clock.now;
		if self
			.profile
			.take
			.as_ref()
			.is_none_or(|t| t.due() > now + 1e-7)
		{
			return;
		}
		let mut take = self.profile.take.take().unwrap();
		let (pane, slot, gpu) = self.parts(self.target);
		if let Err(err) = take.capture(pane, gpu, &mut slot.renderer, slot.transparent, now) {
			take.failed = Some(err);
		}
		self.profile.take = Some(take);
	}

	fn travel(&mut self, to: f64) -> Result<(), String> {
		let rec = self.profile.take.as_mut().unwrap();
		if rec.rate == 0. {
			// The previous sample is held by its timestamp. Rebase without
			// advancing the document clock through a freeze.
			rec.next = rec.next.max((to / rec.step).ceil() as u64);
			rec.beat = to;
			rec.origin = self.clock.now;
		} else {
			let delta = rec.clock(to) - self.clock.now;
			if delta > 1e-7 {
				self.advance(delta);
			}
		}
		if let Some(error) = self.profile.take.as_mut().unwrap().failed.take() {
			return Err(error);
		}
		Ok(())
	}

	fn perform(&mut self, line: &str) -> Result<(), String> {
		let steps =
			scenario::parse::<A::World>(&self.commands, line, "film").map_err(|e| e.to_string())?;
		for step in steps {
			if matches!(step.cmd, Command::Op(Op::Record(_))) {
				return Err("record commands belong in a take's scenario".into());
			}
			self.exec(&step.cmd).map_err(|e| e.to_string())?;
		}
		Ok(())
	}

	pub(super) fn record_take(
		&mut self,
		name: &str,
		src: &Source,
		inlays: Inlays,
		path: &Path,
		fps: u32,
		bpm: f64,
		draft: bool,
	) -> Result<Take, String> {
		let viewport = Viewport {
			width:  src.width.unwrap(),
			height: src.height.unwrap(),
			scale:  src.scale.unwrap() / if draft { 2. } else { 1. },
		};
		let writer = Writer::new(path)?;
		self.open(name, path.into(), viewport, src.dark.unwrap_or(true), "")?;
		for step in &src.setup {
			self.perform(step)?;
		}
		self.frame();
		let ms = 60_000. / bpm;
		let end = src.duration.unwrap();
		self.profile.take = Some(Box::new(Recorder {
			writer,
			tracks: src.tracks.clone(),
			inlays,
			found: BTreeSet::new(),
			field: HashMap::default(),
			ms,
			step: 1000. / (ms * f64::from(fps)),
			next: 0,
			end,
			origin: self.clock.now,
			beat: 0.,
			rate: 1.,
			failed: None,
		}));
		for event in &src.events {
			if event.at >= end {
				break;
			}
			self.travel(event.at)?;
			if let Some(speed) = event.speed {
				if speed == 0. && self.profile.take.as_ref().unwrap().next == 0 {
					let mut take = self.profile.take.take().unwrap();
					let now = self.clock.now;
					let (pane, slot, gpu) = self.parts(self.target);
					take.capture(pane, gpu, &mut slot.renderer, slot.transparent, now)?;
					self.profile.take = Some(take);
				}
				let take = self.profile.take.as_mut().unwrap();
				take.origin = self.clock.now;
				take.beat = event.at;
				take.rate = speed;
			}
			if event.cmd.is_empty() {
				continue;
			}
			let paused = event.sync || self.profile.take.as_ref().unwrap().rate == 0.;
			let before = self.clock.now;
			let rec = if paused {
				self.profile.take.take()
			} else {
				None
			};
			self
				.perform(&event.cmd)
				.map_err(|e| format!("beat {}: {e}", event.at))?;
			if let Some(mut rec) = rec {
				rec.origin += self.clock.now - before;
				self.profile.take = Some(rec);
			}
		}
		self.travel(end)?;
		let take = self.profile.take.take().unwrap();
		for (key, track) in &take.tracks {
			if (track.redact || track.isolate) && !take.found.contains(key) {
				return Err(format!("subject {key:?} was never visible"));
			}
		}
		take.writer.finish()
	}
}
