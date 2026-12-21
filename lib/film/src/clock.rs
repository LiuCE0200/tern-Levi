//! A shot can speed up the footage between two interactions without changing
//! the camera's clock. Picture, tracked geometry and the source's sounds must
//! all use the same segments, including when seeking into a transition.

use crate::Shot;

/// One linear interval, half open in presentation order.
#[derive(Clone, Copy)]
pub(crate) struct Span {
	from:  f64,
	to:    f64,
	start: f64,
	end:   f64,
}

impl Span {
	fn between([from, start]: [f64; 2], [to, end]: [f64; 2]) -> Self {
		Self { from, to, start, end }
	}

	fn source(self, beat: f64) -> f64 {
		let mix = ((beat - self.from) / (self.to - self.from)).clamp(0., 1.);
		self.start + mix * (self.end - self.start)
	}

	/// A held frame does not replay a sound. At a join only the incoming
	/// moving interval can emit the cue on the boundary.
	pub fn film_time(self, at: f64) -> Option<f64> {
		if self.end == self.start {
			return None;
		}
		let progress = (at - self.start) / (self.end - self.start);
		(0.0..1.0)
			.contains(&progress)
			.then(|| self.from + progress * (self.to - self.from))
	}
}

impl Shot {
	pub(crate) fn validate_media(&self) -> Result<(), String> {
		if self.media.is_empty() {
			return Ok(());
		}
		if self.rate != 1.
			|| self.media.len() < 2
			|| self.media[0][0] != self.from
			|| self.media.last().unwrap()[0] != self.to
			|| !self.media.iter().flatten().all(|n| n.is_finite())
			|| self.media.array_windows().any(|[a, b]| a[0] >= b[0])
		{
			return Err(format!(
				"{}: media keys must run from {} to {} in increasing film beats, without a separate \
				 rate",
				self.take, self.from, self.to
			));
		}
		Ok(())
	}

	/// Resolve an arbitrary film beat without relying on the previous frame.
	pub(crate) fn source_time(&self, beat: f64) -> f64 {
		if self.media.is_empty() {
			return self.start + (beat - self.from) * self.rate;
		}
		let i = self
			.media
			.partition_point(|p| p[0] <= beat)
			.clamp(1, self.media.len() - 1);
		Span::between(self.media[i - 1], self.media[i]).source(beat)
	}

	pub(crate) fn spans(&self) -> impl Iterator<Item = (&str, Span)> {
		let linear = |start| Span {
			from: self.from,
			to: self.to,
			start,
			end: start + (self.to - self.from) * self.rate,
		};
		let primary = self.take.as_str();
		self
			.media
			.is_empty()
			.then(|| (primary, linear(self.start)))
			.into_iter()
			.chain(
				self
					.media
					.array_windows()
					.map(move |&[a, b]| (primary, Span::between(a, b))),
			)
			.chain(
				self
					.over
					.iter()
					.map(move |o| (o.take.as_str(), linear(o.start))),
			)
	}
}

#[cfg(test)]
mod tests {
	use crate::Movie;

	#[test]
	fn a_ramp_holds_its_frame_without_repeating_the_downbeat() {
		let mut movie: Movie = serde_json::from_str(
			r#"{
			"takes":{
				"a":{"duration":8,"cues":[{"beat":2,"kind":"tap"},{"beat":3,"kind":"enter"}]},
				"b":{"duration":4,"cues":[{"beat":0.5,"kind":"hit"}]}
			},
			"shots":[{"take":"a","from":4,"to":9,"media":[[4,0],[5,2],[6,2],[7,4],[9,0]],
				"over":{"take":"b","start":-2,"mix":[[6,0],[7,1]]}}]
		}"#,
		)
		.unwrap();
		movie.direct().unwrap();
		let shot = &movie.shots[0];
		assert_eq!(shot.source_time(7.5), 3.);
		assert_eq!(shot.source_time(5.5), 2.);
		assert_eq!(shot.source_time(4.5), 1.);
		let sound = movie.sound();
		assert_eq!(
			sound
				.iter()
				.map(|cue| (cue.beat, cue.kind.as_str()))
				.collect::<Vec<_>>(),
			[(6., "tap"), (6.5, "enter"), (6.5, "hit"), (7.5, "enter"), (8., "tap")]
		);
	}

	#[test]
	fn reversed_or_incomplete_film_intervals_are_rejected() {
		for times in [vec![[1., 0.], [2., 4.]], vec![[0., 0.], [1., 2.], [1., 3.], [2., 4.]], vec![
			[0., 0.],
			[3., 3.],
			[2., 4.],
		]] {
			let shot = super::Shot { to: 2., media: times, ..super::Shot::default() };
			assert!(shot.validate_media().is_err());
		}
	}
}
