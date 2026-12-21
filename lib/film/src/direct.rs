//! Turn named moments into an edit once; preview, stills and export then sample
//! it identically.

use std::collections::BTreeSet;

use crate::{model::*, output::Cue};

fn cue(beat: f64, kind: &str) -> Cue {
	Cue { beat, kind: kind.into(), ..Cue::default() }
}

impl Key {
	// A zoom-only key is a rest for pan and tilt, not permission to drift
	// toward the next named point. A new subject requests its own framing.
	fn hold(&mut self, previous: &Self) {
		if self.target.is_none() {
			self.zoom = self.zoom.or(previous.zoom);
			if self.look.is_none() {
				self.look = previous.look;
				self.target.clone_from(&previous.target);
				self.follow = previous.follow;
				self.padding = self.padding.or(previous.padding);
			}
		}
		self.pitch = self.pitch.or(previous.pitch);
		self.yaw = self.yaw.or(previous.yaw);
		self.roll = self.roll.or(previous.roll);
		self.aperture = self.aperture.or(previous.aperture);
		self.dim = self.dim.or(previous.dim);
		self.ambient = self.ambient.or(previous.ambient);
		self.z = self.z.or(previous.z);
	}
}

impl Source {
	fn subject(&mut self, name: &str) -> &mut Track {
		self
			.tracks
			.entry(name.to_string())
			.or_insert_with(|| Track { selector: Some(name.to_string()), ..Track::default() })
	}

	// A terminal or a canvas can name a region without exposing DOM children.
	// Give each distinct patch the same cache identity across recuts.
	fn patch(&mut self, name: &mut Option<String>, region: &mut Option<[f32; 4]>) {
		if let Some(bounds) = region.take() {
			let key = format!("@patch:{bounds:?}");
			self.tracks.entry(key.clone()).or_insert_with(|| Track {
				region: Some(bounds),
				isolate: true,
				..Track::default()
			});
			*name = Some(key);
		}
	}

	fn mark(&mut self, name: Option<&str>, direction: Direction) {
		if let Some(name) = name.filter(|s| *s != "window") {
			let track = self.subject(name);
			match direction {
				Direction::Lift => track.isolate = true,
				Direction::Redact => track.redact = true,
				_ => {},
			}
		}
	}

	fn auto_shot(&self, shot: &mut Shot, style: &str) {
		let mut last = f64::NEG_INFINITY;
		let mut target = None;
		let mut switch = false;
		let flat = style == "flat" || self.title.is_some();
		let mut open = Key {
			beat: shot.from,
			target: Some("window".into()),
			z: Some(0.),
			dim: Some(1.),
			..Key::default()
		};
		if flat {
			open.ambient = Some(1.);
			open.aperture = Some(0.);
		}
		shot.camera.push(open);
		for event in &self.events {
			let at = shot.from + (event.at - shot.start) / shot.rate;
			if at < shot.from || at >= shot.to || event.direction == Direction::Redact {
				continue;
			}
			let automatic = event.direction == Direction::Auto;
			if automatic
				&& (flat
					|| event.target.is_none()
					|| at - last < 1.
					|| target == event.target.as_deref())
			{
				continue;
			}
			let name = event.target.as_deref().unwrap_or("window");
			let lift = event.direction == Direction::Lift;
			let cut = event.direction == Direction::Cut;
			let height = event.height.unwrap_or(64.);
			let dim = event.dim.unwrap_or(0.65);
			let duration = (shot.to - at).min(event.duration.unwrap_or(2.4) / shot.rate);
			let travel = if cut {
				0.
			} else if !lift && event.duration.is_some() {
				duration
			} else {
				(duration * 0.3).min(0.65)
			};
			if let Some(prev) = shot.camera.last()
				&& prev.beat < at
				&& !cut
			{
				shot.camera.push(Key { beat: at, ..prev.clone() });
			}
			let key = Key {
				beat: at + travel,
				target: Some(name.to_string()),
				follow: event.direction == Direction::Follow || automatic,
				ease: if cut { Ease::Step } else { Ease::Out },
				z: Some(if lift { height } else { 0. }),
				dim: Some(if lift { dim } else { 1. }),
				yaw: (!flat).then_some(if switch { 13. } else { -15. }),
				..Key::default()
			};
			if cut {
				switch = !switch;
			}
			shot.camera.push(key);
			if lift {
				let stop = at + duration;
				shot.lifts.push(Lift {
					track: Some(name.into()),
					height: vec![
						ValueKey::Plain(at, 0.),
						ValueKey::Plain(at + travel, height),
						ValueKey::Plain(stop - travel, height),
						ValueKey::Eased(stop, 0., Ease::In),
					],
					..Lift::default()
				});
				shot.camera.push(Key {
					beat: stop - travel,
					z: Some(height),
					dim: Some(dim),
					..Key::default()
				});
				shot
					.camera
					.push(Key { beat: stop, z: Some(0.), dim: Some(1.), ..Key::default() });
			}
			last = at;
			target = Some(name);
		}
		shot.camera.sort_by(|a, b| a.beat.total_cmp(&b.beat));
	}
}

impl Movie {
	pub(crate) fn validate_clock(&self) -> Result<(), String> {
		if !(1..=240).contains(&self.fps)
			|| !(1.0..=1000.).contains(&self.bpm)
			|| !(1..=64).contains(&self.samples)
			|| !(0.0..=1.0).contains(&self.shutter)
		{
			return Err("expected fps 1–240, bpm 1–1000, shutter 0–1 and samples 1–64".into());
		}
		if [self.width, self.height]
			.iter()
			.any(|side| !(2..=16384).contains(side))
			|| u64::from(self.width) * u64::from(self.height) > 67_108_864
		{
			return Err("invalid output size (maximum 64 megapixels)".into());
		}
		if !matches!(self.style.as_str(), "flat" | "studio" | "close") {
			return Err(format!("unknown film style {:?}", self.style));
		}
		if self.duration.is_some_and(|d| d <= 0. || !d.is_finite()) {
			return Err("duration must be positive".into());
		}
		Ok(())
	}

	/// Resolves an automatic compilation and binds selectors required by the
	/// edit. The caller has already expanded application scenarios into timed
	/// `events`.
	pub fn direct(&mut self) -> Result<(), String> {
		self.validate_clock()?;
		for (name, src) in &mut self.takes {
			if src
				.duration
				.is_none_or(|d| !(0.0..=1e7).contains(&d) || d == 0.)
			{
				return Err(format!("{name}: expected a positive take duration"));
			}
			for e in &src.events {
				if !(0.0..=1e7).contains(&e.at) || e.speed.is_some_and(|r| !(0.0..=1e6).contains(&r)) {
					return Err(format!("{name}: invalid event beat or speed"));
				}
				if e.duration.is_some_and(|d| d <= 0. || !d.is_finite())
					|| e.height.is_some_and(|h| h < 0. || !h.is_finite())
					|| e.dim.is_some_and(|d| !(0.0..=1.0).contains(&d))
				{
					return Err(format!("{name}: invalid direction at beat {}", e.at));
				}
				if matches!(e.direction, Direction::Redact | Direction::Lift)
					&& e
						.target
						.as_deref()
						.is_none_or(|t| t.is_empty() || t == "window")
				{
					return Err(format!("{name}: {:?} needs a subject", e.direction));
				}
			}
			let events = std::mem::take(&mut src.events);
			for e in &events {
				src.mark(e.target.as_deref(), e.direction);
			}
			src.events = events;
			for feed in &src.inlays {
				if !src.tracks.contains_key(&feed.track)
					|| !(0.0..src.duration.unwrap()).contains(&feed.from)
					|| feed.aspect.is_some_and(|v| !v.is_finite() || v <= 0.)
					|| feed.position.iter().any(|v| !(0.0..=1.).contains(v))
				{
					return Err(format!("{name}: invalid inlay for track {:?}", feed.track));
				}
			}
		}
		if self.shots.is_empty() {
			if self.order.is_empty() {
				self.order.extend(self.takes.keys().cloned());
			}
			let total = self.order.iter().try_fold(0., |sum, name| {
				self
					.takes
					.get(name)
					.map(|t| sum + t.duration.unwrap())
					.ok_or_else(|| format!("unknown take {name}"))
			})?;
			let rate = self.duration.map_or(1., |d| total / d);
			let mut beat = 0.;
			for name in &self.order {
				let source = &self.takes[name];
				let to = beat + source.duration.unwrap() / rate;
				let transition = if beat == 0. || self.style == "flat" {
					Transition::Cut
				} else if source.title.is_some() {
					Transition::Dissolve
				} else {
					Transition::Whip
				};
				let mut shot =
					Shot { take: name.clone(), from: beat, to, rate, transition, ..Shot::default() };
				source.auto_shot(&mut shot, &self.style);
				self.shots.push(shot);
				beat = to;
			}
		}
		let mut end = 0.;
		for shot in &mut self.shots {
			let Shot { from, to, rate, .. } = *shot;
			if from < end
				|| !from.is_finite()
				|| !(from..=1e7).contains(&to)
				|| to == from
				|| !shot.start.is_finite()
				|| !rate.is_finite()
			{
				return Err(format!("{}: invalid or overlapping shot [{from}, {to})", shot.take));
			}
			shot.validate_media()?;
			end = to;
			let take = self
				.takes
				.get_mut(&shot.take)
				.ok_or_else(|| format!("unknown take {}", shot.take))?;
			shot.camera.sort_by(|a, b| a.beat.total_cmp(&b.beat));
			let mut previous = None;
			for key in &mut shot.camera {
				if let Some(prev) = previous {
					key.hold(prev);
				}
				previous = Some(&*key);
				if !key.beat.is_finite() || key.zoom.is_some_and(|z| z <= 0. || !z.is_finite()) {
					return Err(format!("{}: invalid camera at {}", shot.take, key.beat));
				}
				take.mark(key.target.as_deref(), Direction::Frame);
				if let Some(Focus::Target(name)) = &key.focus {
					take.mark(Some(name), Direction::Frame);
				}
			}
			for lift in &mut shot.lifts {
				if lift.track.is_some() == lift.region.is_some()
					|| (lift.to.is_some() && shot.over.is_none())
				{
					return Err(format!(
						"{}: lift requires exactly one track or box; landing requires over",
						shot.take
					));
				}
				if lift.reel.is_none() && lift.picture.is_none() {
					take.patch(&mut lift.track, &mut lift.region);
				}
				take.mark(
					lift.track.as_deref(),
					if lift.picture.is_some() {
						Direction::Frame
					} else {
						Direction::Lift
					},
				);
				if let Some(reel) = &lift.reel
					&& reel.takes.len() < 2
				{
					return Err("a reel needs at least two takes".into());
				}
			}
			if let Some(over) = &shot.over {
				let next = self
					.takes
					.get_mut(&over.take)
					.ok_or_else(|| format!("unknown take {}", over.take))?;
				for to in shot.lifts.iter_mut().filter_map(|lift| lift.to.as_mut()) {
					if to.track.is_some() == to.region.is_some() {
						return Err("landing requires exactly one track or box".into());
					}
					next.patch(&mut to.track, &mut to.region);
					next.mark(to.track.as_deref(), Direction::Lift);
				}
			}
			for reel in shot.lifts.iter().filter_map(|l| l.reel.as_ref()) {
				for name in &reel.takes {
					if !self.takes.contains_key(name) {
						return Err(format!("unknown reel take {name}"));
					}
				}
			}
		}
		if let Some(card) = &self.card {
			if card.from < end
				|| card.to <= card.from
				|| !card.to.is_finite()
				|| card.claims.is_empty()
			{
				return Err("end card needs an interval after the edit and at least one claim".into());
			}
			if let Some(morph) = &card.morph {
				let last = self
					.shots
					.last()
					.ok_or("an icon morph needs a preceding shot")?;
				if last.to != card.from
					|| !(last.from..card.from).contains(&morph.isolate)
					|| !(card.from..=card.to).contains(&morph.settle)
					|| morph.settle == card.from
					|| card.icon.is_none()
					|| morph
						.icon_height
						.is_some_and(|h| !(0.0..=112.).contains(&h) || h == 0.)
					|| !morph.threshold.is_finite()
				{
					return Err(
						"icon morph requires a title icon, a contiguous shot and isolate < cut < settle"
							.into(),
					);
				}
			}
			end = card.to;
		}
		if end <= 0. {
			return Err("no shots to render".into());
		}
		self.to = end;
		for (name, src) in &self.takes {
			for (key, track) in &src.tracks {
				if track.region.is_some() == track.selector.is_some()
					|| track.region.is_some_and(|[x, y, w, h]| {
						![x, y, w, h].iter().all(|v| v.is_finite()) || w <= 0. || h <= 0.
					}) {
					return Err(format!("{name}.{key}: expected one selector or positive box"));
				}
				if let Some(Pick::Name(value)) = &track.pick
					&& !matches!(value.as_str(), "first" | "last" | "all")
				{
					return Err(format!("{name}.{key}: invalid pick {value}"));
				}
			}
		}
		Ok(())
	}

	pub(crate) fn sound(&self) -> Vec<Cue> {
		let mut cues = self.cues.clone();
		if self.mixed {
			return cues;
		}
		for shot in &self.shots {
			for (name, span) in shot.spans() {
				let src = &self.takes[name];
				for c in &src.cues {
					if let Some(beat) = span.film_time(c.beat) {
						cues.push(Cue { beat, ..c.clone() });
					}
				}
				if src.cues.is_empty() && !self.silent {
					let mut last = f64::NEG_INFINITY;
					for event in &src.events {
						let Some(beat) = span.film_time(event.at) else {
							continue;
						};
						if (beat - last).abs() < 0.125 {
							continue;
						}
						let kind = match event.cmd.split_whitespace().next() {
							Some("type" | "commit" | "key") => {
								if event.cmd == "key Enter" {
									"enter"
								} else {
									"tap"
								}
							},
							Some("click" | "down") => "tick",
							_ => continue,
						};
						cues.push(cue(beat, kind));
						last = beat;
					}
				}
			}
			cues.extend_from_slice(&shot.cues);
			if shot.transition == Transition::Whip {
				cues.push(cue(shot.from, "whip"));
			}
			for lift in &shot.lifts {
				if !lift.quiet
					&& let Some(h) = lift.height.first()
				{
					cues.push(cue(h.parts(Ease::Spring).0, "lift"));
				}
			}
		}
		if let Some(card) = &self.card {
			cues.extend(card.claims.iter().map(|c| cue(c.beat, "tick")));
		}
		cues.sort_by(|a, b| a.beat.total_cmp(&b.beat));
		cues
	}

	/// The distinct sources used by an output range, including transition
	/// handles.
	pub fn needed(&self, ranges: &[(f64, f64)]) -> BTreeSet<&str> {
		let mut names = BTreeSet::new();
		for (i, shot) in self.shots.iter().enumerate() {
			// A seek into a morph still needs the locked frame from before the
			// cut.
			let end = self
				.card
				.as_ref()
				.filter(|card| card.from == shot.to)
				.and_then(|card| card.morph.as_ref())
				.map_or(shot.to, |m| m.settle);
			if !ranges
				.iter()
				.any(|&(from, to)| end > from && shot.from < to)
			{
				continue;
			}
			names.insert(shot.take.as_str());
			if let Some(over) = &shot.over {
				names.insert(&over.take);
			}
			for reel in shot.lifts.iter().filter_map(|l| l.reel.as_ref()) {
				names.extend(reel.takes.iter().map(String::as_str));
			}
			if i > 0 && matches!(shot.transition, Transition::Dissolve | Transition::Match) {
				let prior = &self.shots[i - 1];
				names.insert(&prior.take);
				if let Some(over) = &prior.over {
					names.insert(&over.take);
				}
				for reel in prior.lifts.iter().filter_map(|l| l.reel.as_ref()) {
					names.extend(reel.takes.iter().map(String::as_str));
				}
			}
		}
		names
	}
}
