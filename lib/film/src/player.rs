//! Sample a cut without replaying the source. The UI and its tracks stay at
//! the frame's timestamp while camera and layer motion traverse the shutter.

use std::{
	collections::BTreeMap,
	fs,
	path::{Path, PathBuf},
};

use stencil_color::Rgba8;
use stencil_gfx::{self as gfx, Rect};

use crate::{
	archive::{Frame, Images, Take},
	card::Titles,
	contour::Contour,
	model::*,
	render::{self, Camera, Exposure, Finish, Plane, Stage},
};

impl Ease {
	pub(crate) fn at(self, x: f32) -> f32 {
		let x = x.clamp(0., 1.);
		match self {
			Self::Linear => x,
			Self::In => x.powi(3),
			Self::Out => 1. - (1. - x).powi(3),
			Self::Whip => x.powi(5),
			Self::Land => 1. - (1. - x).powi(5),
			Self::Spring => 1. + 2.3 * (x - 1.).powi(3) + 1.3 * (x - 1.).powi(2),
			Self::Inout if x < 0.5 => 4. * x.powi(3),
			Self::Inout => 1. - (-2. * x + 2.).powi(3) / 2.,
			Self::Step => {
				if x >= 1. {
					1.
				} else {
					0.
				}
			},
		}
	}
}

/// Sparse channels interpolate only between keys which set that channel.
fn sample<const N: usize>(
	at: f64,
	keys: impl Iterator<Item = (f64, [f32; N], Ease)>,
) -> Option<[f32; N]> {
	let mut prev = None;
	for (beat, values, ease) in keys {
		if at < beat {
			let Some((time, from)): Option<(f64, [f32; N])> = prev else {
				return Some(values);
			};
			let t = ease.at(((at - time) / (beat - time)) as f32);
			return Some(std::array::from_fn(|i| from[i] + (values[i] - from[i]) * t));
		}
		prev = Some((beat, values));
	}
	prev.map(|(_, v)| v)
}
fn curve(keys: &[ValueKey], at: f64, ease: Ease, default: f32) -> f32 {
	if keys.first().is_none_or(|k| at < k.parts(ease).0) {
		return default;
	}
	sample(
		at,
		keys.iter().map(|k| {
			let (t, v, e) = k.parts(ease);
			(t, [v], e)
		}),
	)
	.unwrap()[0]
}
fn rect([x, y, w, h]: [f32; 4]) -> Rect {
	Rect::new(x, y, w, h)
}
fn full([w, h]: [f32; 2]) -> Rect {
	Rect::new(0., 0., w, h)
}
fn mix(a: f32, b: f32, t: f32) -> f32 {
	a + (b - a) * t
}
fn region(a: Rect, b: Rect, t: f32) -> Rect {
	Rect::new(mix(a.x, b.x, t), mix(a.y, b.y, t), mix(a.w, b.w, t), mix(a.h, b.h, t))
}

fn camera(movie: &Movie, shot: &Shot, take: &Take, at: f64, size: [u32; 2]) -> Camera {
	let flat = movie.style == "flat";
	let fit = |bounds: Rect| (size[0] as f32 / bounds.w).min(size[1] as f32 / bounds.h);
	let time = |t: f64| shot.source_time(t);
	let window = full(take.at(time(at)).size);
	let scale = size[1] as f32 / 1080.;
	let pose = |key: &Key| {
		let target = key.target.as_deref()?;
		let frame = take.at(time(if key.follow { at } else { key.beat }));
		let bounds = frame
			.anchors
			.get(target)
			.copied()
			.map_or_else(|| full(frame.size), rect);
		let padding = key.padding.unwrap_or(if target == "window" {
			if flat { 0. } else { 0.10 }
		} else {
			0.22
		});
		let zoom = (fit(bounds) / (1. + padding.max(0.) * 2.))
			.min(scale * if movie.style == "close" { 6. } else { 4. });
		Some(([bounds.center().x, bounds.center().y, 0.], zoom))
	};
	let point = |k: &Key| {
		let mut value = k.look.map(Point::xyz).or_else(|| pose(k).map(|p| p.0))?;
		value[2] = k.z.unwrap_or(value[2]);
		Some(value)
	};
	// Focus is local to each key: an unmarked arrival refocuses on the
	// subject, not on the previous shot's pull or a future key's depth.
	let focus = shot
		.camera
		.iter()
		.any(|k| k.focus.is_some())
		.then(|| {
			sample(
				at,
				shot.camera.iter().filter_map(|k| {
					let position = match k.focus.as_ref() {
						None => point(k)?,
						Some(Focus::Point(p)) => p.xyz(),
						Some(Focus::Target(name)) => {
							let frame = take.at(time(if k.follow { at } else { k.beat }));
							let bounds = frame
								.anchors
								.get(name)
								.copied()
								.map_or_else(|| full(frame.size), rect);
							[bounds.center().x, bounds.center().y, k.z.unwrap_or(0.)]
						},
					};
					Some((k.beat, position, k.ease))
				}),
			)
		})
		.flatten();
	let axis = |value: fn(&Key) -> Option<f32>, fallback: f32| {
		sample(
			at,
			shot
				.camera
				.iter()
				.filter_map(|k| Some((k.beat, [value(k)?], k.ease))),
		)
		.map_or(fallback, |v| v[0])
	};
	let look = sample(
		at,
		shot
			.camera
			.iter()
			.filter_map(|k| Some((k.beat, point(k)?, k.ease))),
	)
	.unwrap_or([window.w / 2., window.h / 2., axis(|k| k.z, 0.)]);
	let zoom = sample(
		at,
		shot.camera.iter().filter_map(|k| {
			Some((k.beat, [k.zoom.map(|v| v * scale).or_else(|| pose(k).map(|p| p.1))?], k.ease))
		}),
	)
	.map_or(fit(window) * if flat { 1. } else { 0.86 }, |z| z[0]);
	Camera {
		look,
		focus: focus.unwrap_or(look),
		zoom,
		pitch: axis(|k| k.pitch, if flat { 0. } else { 32. }),
		yaw: axis(|k| k.yaw, if flat { 0. } else { -12. }),
		roll: axis(|k| k.roll, 0.),
		aperture: axis(|k| k.aperture, if flat { 0. } else { 14. }),
		ambient: axis(|k| k.ambient, if flat { 1. } else { 0.12 }),
		dim: axis(|k| k.dim, 1.),
	}
}

struct Window<'a> {
	frame:  &'a Frame,
	base:   Plane,
	layers: BTreeMap<&'a str, Plane>,
}
impl Window<'_> {
	fn subject(
		&mut self,
		track: Option<&str>,
		area: Option<[f32; 4]>,
		radius: f32,
		z: f32,
	) -> Option<Plane> {
		if let Some(name) = track
			&& let Some(mut p) = self.layers.remove(name)
		{
			if let Some(&bounds) = self.frame.anchors.get(name) {
				p.place_subject(rect(bounds));
			}
			return Some(p);
		}
		let bounds =
			rect(area.or_else(|| self.frame.anchors.get(track?).copied())?).intersect(&self.base.rect);
		if let Some(&field) = track.and_then(|name| self.frame.grounds.get(name)) {
			let color = stencil_color::Rgba::from(Rgba8(field));
			self
				.base
				.cutouts
				.push((bounds, radius, color.fade((z / 12.).clamp(0., 1.))));
		}
		Some(crop(self.base.image, self.frame.size, bounds))
	}

	// A strip cut from the current picture includes subjects isolated for
	// other shots. Crop those too; never swipe a hole from the bare underlay.
	fn strip(&self, bounds: Rect) -> Plane {
		let mut face = crop(self.base.image, self.frame.size, bounds);
		for p in self.layers.values() {
			let mut part = bounds.intersect(&p.rect);
			if part.is_empty() {
				continue;
			}
			let uv = Rect::new(
				(part.x - p.rect.x) / p.rect.w,
				(part.y - p.rect.y) / p.rect.h,
				part.w / p.rect.w,
				part.h / p.rect.h,
			);
			part.x -= bounds.x;
			part.y -= bounds.y;
			face.patches.push((part, p.image, uv));
		}
		face
	}

	fn put(mut self, planes: &mut Vec<Plane>, opacity: f32) {
		if opacity <= 0. {
			return;
		}
		self.base.opacity = opacity;
		self
			.base
			.patches
			.extend(self.layers.into_values().map(|p| (p.rect, p.image, p.uv)));
		planes.push(self.base);
	}
}
fn crop(image: gfx::ImageId, [w, h]: [f32; 2], bounds: Rect) -> Plane {
	let mut p = Plane::new(image, bounds);
	p.uv = Rect::new(bounds.x / w, bounds.y / h, bounds.w / w, bounds.h / h);
	p
}

pub(crate) struct Player<'a> {
	movie:    &'a Movie,
	gpu:      &'a gfx::Gpu,
	renderer: gfx::Renderer,
	takes:    &'a BTreeMap<String, Take>,
	images:   Images,
	pictures: BTreeMap<PathBuf, gfx::ImageId>,
	titles:   BTreeMap<String, Titles>,
	contour:  Option<Contour>,
	size:     [u32; 2],
	draft:    bool,
}
impl<'a> Player<'a> {
	pub fn new(
		movie: &'a Movie,
		gpu: &'a gfx::Gpu,
		takes: &'a BTreeMap<String, Take>,
		size: [u32; 2],
		draft: bool,
	) -> Self {
		Self {
			movie,
			gpu,
			renderer: gfx::Renderer::new(gpu),
			takes,
			images: Images::default(),
			pictures: BTreeMap::new(),
			titles: BTreeMap::new(),
			contour: None,
			size,
			draft,
		}
	}

	fn window(&mut self, name: &str, time: f64) -> Result<Window<'a>, String> {
		let take = self
			.takes
			.get(name)
			.ok_or_else(|| format!("no sampled take {name}"))?;
		let frame = take.at(time);
		let mut load = |key| self.images.get(self.gpu, &mut self.renderer, take, key);
		let mut base = Plane::new(load(frame.base)?, full(frame.size));
		base.radius = self.movie.takes[name]
			.radius
			.unwrap_or(if self.movie.style == "flat" { 0. } else { 10. });
		let mut layers = BTreeMap::new();
		for (name, &(key, bounds)) in &frame.layers {
			layers.insert(name.as_str(), Plane::new(load(key)?, rect(bounds)));
		}
		Ok(Window { frame, base, layers })
	}

	fn picture(&mut self, path: &Path) -> Result<gfx::ImageId, String> {
		if let Some(&id) = self.pictures.get(path) {
			return Ok(id);
		}
		let bytes = fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
		let image = stencil_image::Limits::EMBEDDED
			.decode_premul(&bytes)
			.ok_or_else(|| format!("invalid film inlay {}", path.display()))?;
		let id = self.renderer.upload_image(self.gpu, &gfx::ImageData {
			width:  image.width,
			height: image.height,
			format: gfx::ImageFormat::Rgba8Premul,
			bytes:  bytemuck::cast_vec(image.pixels),
		});
		self.pictures.insert(path.into(), id);
		Ok(id)
	}

	fn title(&mut self, name: &str, at: f64, card: Option<&Card>) -> Result<Stage, String> {
		if !self.titles.contains_key(name) {
			let (title, subtitle) = if let Some(c) = card {
				(c.title.as_str(), Some(c.hinge.as_str()))
			} else {
				let src = &self.movie.takes[name];
				(src.title.as_deref().unwrap(), src.subtitle.as_deref())
			};
			let titles = Titles::new(
				self.gpu,
				&mut self.renderer,
				title,
				subtitle,
				card,
				(self.size[1] as f32 / 720.).clamp(1., 4.),
			)?;
			self.titles.insert(name.to_string(), titles);
		}
		Ok(self.titles[name].stage(self.size, card, at))
	}

	fn stage(&mut self, shot: &Shot, at: f64, held: f64) -> Result<Stage, String> {
		let name = &shot.take;
		if self.movie.takes[name].title.is_some() {
			return self.title(name, at, None);
		}
		let local = (held - shot.from) * shot.rate;
		let mut source = self.window(name, shot.source_time(held))?;
		let camera = camera(self.movie, shot, &self.takes[name], at, self.size);
		let mut parts = Vec::new();
		let mix_window = shot
			.over
			.as_ref()
			.map_or(0., |o| curve(&o.mix, at, Ease::Inout, 0.).clamp(0., 1.));
		let mut over = shot
			.over
			.as_ref()
			.map(|o| self.window(&o.take, o.start + local))
			.transpose()?;
		for lift in &shot.lifts {
			let z = curve(&lift.height, at, Ease::Spring, 0.);
			let shown = curve(&lift.shown, at, Ease::Out, if lift.shown.is_empty() { 1. } else { 0. });
			if z <= 0. && lift.picture.is_none() {
				continue;
			}
			if shown <= 0. {
				continue;
			}
			let radius = lift.radius.unwrap_or(8.);
			let Some(mut p) = source.subject(lift.track.as_deref(), lift.region, radius, z) else {
				continue;
			};
			p.z = z;
			p.opacity = shown;
			p.radius = radius;
			p.tint = lift.tint * (z / 40.).clamp(0., 1.);
			if let Some(path) = &lift.picture {
				p.image = self.picture(path)?;
				p.ink = None;
				p.uv = Rect::new(0., 0., 1., 1.);
			}
			if let Some(reel) = &lift.reel {
				let turn =
					curve(&reel.turn, at, Ease::Inout, 0.).clamp(0., (reel.takes.len() - 1) as f32);
				let first = (turn.floor() as usize).min(reel.takes.len() - 2);
				let t = turn - first as f32;
				let slide = reel.slide.unwrap_or(90.);
				let u = ((t - 0.2) / 0.6).clamp(0., 1.);
				let blend = u * u * (3. - 2. * u);
				for (index, offset, opacity) in [(first, -t, 1. - blend), (first + 1, 1. - t, blend)] {
					if opacity <= 0. {
						continue;
					}
					let other = &reel.takes[index];
					let mut face = if other == name {
						if lift.track.is_some() {
							p.clone()
						} else {
							source.strip(p.rect)
						}
					} else {
						self.window(other, 0.)?.strip(p.rect)
					};
					face.clip = Some(p.rect);
					face.rect.x += offset * slide;
					face.radius = p.radius;
					face.z = z;
					face.opacity = shown * opacity;
					parts.push(face);
				}
				continue;
			}
			let mut landing = None;
			if let (Some(to), Some(dest)) = (&lift.to, &mut over)
				&& let Some(other) =
					dest.subject(to.track.as_deref(), to.region, to.radius.unwrap_or(radius), z)
			{
				let t = curve(&to.at, at, Ease::Inout, 0.).clamp(0., 1.);
				p.rect = region(p.rect, other.rect, t);
				p.radius = mix(p.radius, to.radius.unwrap_or(p.radius), t);
				landing = Some((other, Ease::Inout.at((t - 0.35) / 0.30)));
			}
			if let [first, .., last] = lift.fly.as_slice()
				&& (first.beat()..=last.beat()).contains(&at)
				&& let Some([x, y]) = sample(
					at,
					lift.fly.iter().map(|key| match *key {
						Position::Plain(t, x, y) => (t, [x, y], Ease::Inout),
						Position::Eased(t, x, y, e) => (t, [x, y], e),
					}),
				) {
				p.rect.x = x;
				p.rect.y = y;
			}
			if let Some((other, t)) = landing {
				let mut arrival = p.clone();
				arrival.image = other.image;
				arrival.ink = other.ink;
				arrival.uv = other.uv;
				arrival.opacity *= t;
				if t < 1. {
					p.opacity *= 1. - t;
					parts.push(p);
				}
				if t > 0. {
					parts.push(arrival);
				}
			} else {
				parts.push(p);
			}
		}
		let mut planes = Vec::new();
		source.put(&mut planes, if mix_window >= 1. { 0. } else { 1. });
		if let Some(dest) = over {
			dest.put(&mut planes, mix_window);
		}
		parts.sort_by(|a, b| a.z.total_cmp(&b.z));
		planes.extend(parts);
		Ok(Stage { camera, planes, opacity: 1. })
	}

	fn exposure(&mut self, at: f64, held: f64) -> Result<Exposure, String> {
		let movie = self.movie;
		let mut exposure = Exposure::default();
		if let Some(card) = &movie.card
			&& held >= card.from
		{
			exposure.stages.push(self.title("", at, Some(card))?);
		} else {
			let i = movie.shots.partition_point(|s| s.to <= held);
			let Some(shot) = movie.shots.get(i).filter(|s| s.from <= held) else {
				return Ok(exposure);
			};
			let mut stage = self.stage(shot, at, held)?;
			let duration = (shot.to - shot.from).min(1.) / 2.;
			let enter = ((at - shot.from) / duration) as f32;
			let leave = ((shot.to - at) / duration) as f32;
			let width = self.size[0] as f32 / stage.camera.zoom;
			if movie
				.shots
				.get(i + 1)
				.is_some_and(|s| s.transition == Transition::Whip)
				&& leave < 1.
			{
				stage.camera.look[0] += width * Ease::Whip.at(1. - leave);
			}
			if i > 0 && enter < 1. {
				match shot.transition {
					Transition::Whip => stage.camera.look[0] -= width * (1. - Ease::Land.at(enter)),
					Transition::Match | Transition::Dissolve => {
						let prev = &movie.shots[i - 1];
						let time = prev.to.next_down();
						let mut old = self.stage(prev, time, time)?;
						let t = Ease::Inout.at(enter);
						if shot.transition == Transition::Match {
							let a = old.camera;
							let b = stage.camera;
							let zoom = mix(a.zoom, b.zoom, t);
							for cam in [&mut old.camera, &mut stage.camera] {
								cam.pitch = mix(a.pitch, b.pitch, t);
								cam.yaw = mix(a.yaw, b.yaw, t);
								cam.roll = mix(a.roll, b.roll, t);
								cam.zoom = zoom;
							}
						}
						old.opacity = 1. - t;
						stage.opacity = t;
						exposure.stages.push(old);
					},
					Transition::Cut => {},
				}
			}
			exposure.stages.push(stage);
		}
		Ok(exposure)
	}

	/// Build from a fixed source instant, even for an isolated still requested
	/// in the middle of the morph. No previous playback frame is required.
	fn matte(&mut self, at: f64, step: f64) -> Result<Option<gfx::Filter>, String> {
		let Some(card) = self.movie.card.as_ref() else {
			return Ok(None);
		};
		let Some(morph) = &card.morph else {
			return Ok(None);
		};
		if !(morph.isolate..morph.settle).contains(&at) {
			return Ok(None);
		}
		if self.contour.is_none() {
			let hold = (card.from - 0.1).max(morph.isolate);
			let locked = self.exposure(hold, hold)?;
			let print = (self.movie.style != "flat").then_some((hold / step).round() as u64);
			let source = render::render(
				self.gpu,
				&mut self.renderer,
				self.size,
				&[locked],
				Finish { print, ..Finish::default() },
				self.draft,
			)?;
			self.title("", card.from, Some(card))?;
			let (icon, bottom) = self.titles[""].icon_stage(self.size, card, morph);
			let target = render::render(
				self.gpu,
				&mut self.renderer,
				self.size,
				&[Exposure { stages: vec![icon] }],
				Finish::default(),
				self.draft,
			)?;
			self.contour =
				Some(Contour::new(self.gpu, &mut self.renderer, &source, &target, bottom, morph)?);
		}
		Ok(self
			.contour
			.as_ref()
			.map(|c| c.pass(morph, card.from, at, self.movie.shutter * step)))
	}

	pub fn frame(&mut self, at: f64, step: f64, number: u64) -> Result<gfx::Image, String> {
		let first = self.exposure(at, at)?;
		// A title is front-on and unlit, but still on the same film stock.
		let movie = self.movie;
		let print = (movie.style != "flat" && !first.stages.is_empty()).then_some(number);
		let mut fade = 1.;
		if movie.fade_in > 0. {
			fade *= Ease::Out.at((at / movie.fade_in) as f32);
		}
		if movie.fade_out > 0. {
			fade *= Ease::Inout.at(((movie.to - at) / movie.fade_out) as f32);
		}
		let mut samples = Vec::new();
		let end = self
			.movie
			.shots
			.iter()
			.find(|s| s.to > at)
			.map_or(self.movie.to, |s| s.to);
		let span = (step * self.movie.shutter)
			.min(end.next_down() - at)
			.max(0.);
		let count = if span > 0. && self.movie.samples > 1 {
			let last = self.exposure(at + span, at)?;
			let mut moved = 0f32;
			for (a, b) in first.stages.iter().zip(&last.stages) {
				let (x, y) = (a.camera, b.camera);
				let edge = self.size[0] as f32 * 0.4;
				moved = moved.max((x.zoom / y.zoom - 1.).abs() * edge);
				for k in 0..3 {
					moved = moved.max((x.look[k] - y.look[k]).abs() * x.zoom);
				}
				for angle in [x.pitch - y.pitch, x.yaw - y.yaw, x.roll - y.roll] {
					moved = moved.max(angle.to_radians().abs() * edge);
				}
				for (p, q) in a.planes.iter().zip(&b.planes) {
					moved = moved
						.max(((p.rect.center() - q.rect.center()).length() + (p.z - q.z).abs()) * x.zoom);
				}
			}
			((moved / 2.5).ceil() as usize)
				.clamp(1, self.movie.samples.min(if self.draft { 4 } else { 64 }))
		} else {
			1
		};
		if count == 1 {
			samples.push(first);
		} else {
			for i in 0..count {
				samples.push(self.exposure(at + span * (i as f64 + 0.5) / count as f64, at)?);
			}
		}
		let matte = self.matte(at, step)?;
		let result = render::render(
			self.gpu,
			&mut self.renderer,
			self.size,
			&samples,
			Finish { print, fade, matte },
			self.draft,
		);
		self.images.end_frame(&mut self.renderer);
		result
	}
}

#[cfg(test)]
mod tests {
	use stencil_color::Rgb8;

	use super::*;

	#[test]
	fn title_stock_matches_the_film_and_fades_to_clean_black() {
		let Ok(gpu) = gfx::Gpu::new() else { return };
		let mut movie: Movie = serde_json::from_str(
			r#"{
			"fadeOut": 1,
			"takes": {"title": {"title": "After hours", "duration": 4}}
		}"#,
		)
		.unwrap();
		movie.direct().unwrap();
		let takes = BTreeMap::new();
		let frames = |movie: &Movie| {
			let mut player = Player::new(movie, &gpu, &takes, [320, 180], false);
			[60, 61, 119].map(|n| player.frame(n as f64 / 30., 1. / 30., n).unwrap())
		};
		let [a, b, end] = frames(&movie);
		let black = Rgb8::BLACK.opaque();
		assert!(end.pixels.iter().all(|p| *p == black));
		// The top row is clear of the type and its halo.
		assert_ne!(&a.pixels[..320], &b.pixels[..320]);
		movie.style = "flat".into();
		let [a, b, end] = frames(&movie);
		assert!(a == b);
		assert!(a.pixels.iter().any(|p| *p != black));
		assert!(end.pixels.iter().all(|p| *p == black));
	}
}
