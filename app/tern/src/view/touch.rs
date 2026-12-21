//! Touch: what a finger needs on the phone shell ([`super::phone`]).
//!
//! - [`haptic`] pairs a moment the user caused with a feel ([`Haptic`]): a
//!   selection tick, an impact at a snap, threshold or detent, a notification
//!   for an outcome. One per meaningful moment, always with the visual change
//!   it accompanies, never on scrolling or typing. It plays on the phone only:
//!   a desktop window, an iPad's and a wide web client feel nothing.
//! - [`row`] is a virtualized list's stride: a finger's row on the phone, the
//!   desktop's elsewhere.
//! - `styles/touch.css` holds the phone's touch tokens under `html.tn-phone`
//!   (`--tp-row` 44px and `--tp-row-lg` 56px rows, `--tp-ctl` 44px controls,
//!   `--tp-text` 15px and `--tp-meta` 13px type, `--tp-gap` between targets)
//!   and the press feel: `.tp-press` tints its element the frame a finger lands
//!   and fades the tint out over .3s on release; `.tp-press.tp-btn` (compact
//!   buttons, never rows or anything wider than ~240px) also dips to .97.

use stencil_window::system::HapticFeedback;

use super::{Tern, phone};

/// A touch row's height on the phone (px): `--tp-row` in `touch.css`,
/// Apple's 44pt least target.
pub const ROW: f32 = 44.0;

/// What a [`haptic`] feels like, by what happened.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Haptic {
	/// A discrete value changed: a segment, picker or chip stepped to the next
	/// choice.
	Selection,
	/// A light snap: a drawer or sheet settled, a card landed in a corner.
	Light,
	/// A threshold crossed or an element lifted: a long press's lift, a swipe
	/// past its commit point.
	Medium,
	/// A crisp detent: a sheet reaching a detent, a card tucking into an edge.
	Rigid,
	/// An action succeeded where its effect isn't in sight.
	Success,
	/// An action needs attention: it partly succeeded or was refused softly.
	Warning,
	/// An action failed.
	Error,
}

impl Haptic {
	/// The platform's semantic feedback it plays as.
	const fn feedback(self) -> HapticFeedback {
		match self {
			Self::Selection => HapticFeedback::Selection,
			Self::Light => HapticFeedback::ImpactLight,
			Self::Medium => HapticFeedback::ImpactMedium,
			Self::Rigid => HapticFeedback::ImpactRigid,
			Self::Success => HapticFeedback::Success,
			Self::Warning => HapticFeedback::Warning,
			Self::Error => HapticFeedback::Error,
		}
	}
}

/// Plays `h` after the handler returns, on the phone shell only.
///
/// `UIKit`'s feedback generators play it on iOS, `performHapticFeedback` on
/// Android; headless, `ctl system` logs the request and `haptic-reply`
/// answers it. Devices without an actuator and the user's system setting may
/// still mute it.
pub fn haptic(app: &mut Tern, h: Haptic) {
	if phone::on(app) {
		app.system.haptic(h.feedback());
	}
}

/// A virtualized list's row stride (px) for rows `desktop` px tall on the
/// desktop.
///
/// On the phone it is at least [`ROW`] (rows already taller keep their
/// height), elsewhere the desktop's. The list's phone CSS sizes its rows to
/// match (`max(<desktop>px, var(--tp-row))`).
pub const fn row(app: &Tern, desktop: f32) -> f32 {
	stride(phone::on(app), desktop)
}

/// [`row`] on the phone (`phone`) or off it.
const fn stride(phone: bool, desktop: f32) -> f32 {
	if phone { desktop.max(ROW) } else { desktop }
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn phone_rows_grow_to_a_finger_and_desktop_rows_stay() {
		assert_eq!(stride(true, 22.0), ROW);
		assert_eq!(stride(true, ROW), ROW);
		assert_eq!(stride(true, 56.0), 56.0);
		assert_eq!(stride(false, 22.0), 22.0);
		assert_eq!(stride(false, 56.0), 56.0);
	}
}
