//! Pointer input on the pet (port of `PetView`'s mouse handling): a drag
//! moves the window, pulling upward also stretches the cat, a secondary
//! press opens the context menu. Global key and scroll input arrives as
//! [`stencil_window::system::SystemEvent::GlobalInput`] (see [`Pet::key_down`],
//! [`Pet::scroll`]).

use std::{cell::RefCell, rc::Rc};

use stencil_math::{DRect, DVec2, Vec2};
use stencil_ui::{Document, EventKind, PointerButton};

use super::{Pet, place};
use crate::{
	motion::{StretchChain, layout::CatHitTester},
	state::PetPose,
};

/// A secondary press this soon after a drag ended opens no menu, seconds.
const MENU_AFTER_DRAG: f64 = 0.5;
/// An upward drag stretches once it rises this much more than it moves
/// sideways.
const STRETCH_SLOPE: f64 = 1.25;

/// A primary press on the cat and what it turned into.
#[derive(Clone, Copy, Debug)]
pub struct Drag {
	/// The cursor at the press (screen points).
	start_mouse: DVec2,
	/// The window frame at the press.
	start_frame: DRect,
	/// The cursor moved past the drag threshold: the window follows it.
	dragged:     bool,
	/// The drag pulls the cat up: the mochi lift follows it.
	stretching:  bool,
}

/// Pointer events queued by DOM listeners on `body` until [`Pet`] drains them.
#[derive(Clone, Copy, Debug)]
pub(super) enum QueuedPointer {
	Down { x: f32, y: f32, button: PointerButton },
	Move { x: f32, y: f32 },
	Up,
}

/// Snapshot of the cat's hit region for `PointerDown` `ev.prevent()` decisions.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct HitSnapshot {
	pub(super) rect:      DRect,
	pub(super) stretched: bool,
}

/// Queue of pointer events delivered to [`Pet`] in `menus` / `tick` / `sync`.
pub(super) type PointerQueue = Rc<RefCell<Vec<QueuedPointer>>>;

impl Pet {
	/// Subscribes the pet's pointer handlers on `body`.
	pub(super) fn install_input(
		doc: &mut Document,
		queue: &PointerQueue,
		hit: &Rc<std::cell::Cell<HitSnapshot>>,
	) {
		let body = doc.body();
		let q = Rc::clone(queue);
		let h = Rc::clone(hit);
		doc.on(body, EventKind::PointerDown, move |_, ev| {
			let snap = h.get();
			let at = Vec2::new(ev.x, ev.y).as_dvec2();
			match ev.button {
				PointerButton::Secondary => ev.prevent(),
				PointerButton::Primary if CatHitTester::is_cat_hit(at, snap.rect, snap.stretched) => {
					ev.prevent();
				},
				_ => {},
			}
			q.borrow_mut()
				.push(QueuedPointer::Down { x: ev.x, y: ev.y, button: ev.button });
		});
		let q = Rc::clone(queue);
		doc.on(body, EventKind::PointerMove, move |_, ev| {
			q.borrow_mut()
				.push(QueuedPointer::Move { x: ev.x, y: ev.y });
		});
		let q = Rc::clone(queue);
		doc.on(body, EventKind::PointerUp, move |_, _| {
			q.borrow_mut().push(QueuedPointer::Up);
		});
		let q = Rc::clone(queue);
		doc.on(body, EventKind::PointerCancel, move |_, _| {
			q.borrow_mut().push(QueuedPointer::Up);
		});
	}

	/// Runs queued pointer events from `body` against `self`.
	pub(super) fn drain_pointer(&mut self) {
		let events = std::mem::take(&mut *self.pointer_queue.borrow_mut());
		for event in events {
			match event {
				QueuedPointer::Down { x, y, button } => self.pointer_down(x, y, button),
				QueuedPointer::Move { x, y } => self.pointer_move(x, y),
				QueuedPointer::Up => self.pointer_up(),
			}
		}
	}

	/// Updates the cat hit-test snapshot read by the `PointerDown` listener.
	pub(super) fn sync_hit_snapshot(&self) {
		self.hit_snapshot.set(HitSnapshot {
			rect:      self.cat_rect(),
			stretched: self.state.pose == PetPose::StretchEnd,
		});
	}

	/// A press: the context menu (secondary), or a drag of the cat.
	fn pointer_down(&mut self, x: f32, y: f32, button: PointerButton) {
		self.stamp_now();
		let at = Vec2::new(x, y).as_dvec2();
		match button {
			PointerButton::Secondary => {
				if self.now - self.last_drag_ended_at >= MENU_AFTER_DRAG {
					self.open_context_menu(x, y);
				}
			},
			PointerButton::Primary => {
				let stretched = self.state.pose == PetPose::StretchEnd;
				if !CatHitTester::is_cat_hit(at, self.cat_rect(), stretched) {
					return;
				}
				self.drag = Some(Drag {
					start_mouse: self.to_screen(at),
					start_frame: self.frame,
					dragged:     false,
					stretching:  false,
				});
			},
			_ => {},
		}
	}

	/// An arriving pointer wakes tracking on this frame, without waiting
	/// for a timer to sample the system cursor. During a window drag use
	/// the screen cursor instead (the window under the pointer is moving).
	fn pointer_move(&mut self, x: f32, y: f32) {
		if self.windowed && self.drag.is_some() {
			return;
		}
		let at = self.to_screen(Vec2::new(x, y).as_dvec2());
		self.mouse = at;
		if !self.windowed {
			self.drag_to(at);
		}
	}

	/// The press ends: the lift springs back and a moved window's position
	/// is saved.
	fn pointer_up(&mut self) {
		self.stamp_now();
		let Some(drag) = self.drag.take() else {
			return;
		};
		if drag.stretching {
			self.stretch_drag(0.0, 0.0, true);
		}
		if drag.dragged {
			self.last_drag_ended_at = self.now;
			if self.windowed {
				let frame = self.pending_frame.unwrap_or(self.frame);
				let stored = place::stored_from_frame(frame, self.primary_height);
				self.edit_settings(|s| s.pet_position = Some(stored));
			}
		}
	}

	/// Follows a window drag to the system cursor.
	#[cfg(any(target_os = "macos", target_os = "linux", windows))]
	pub(super) fn sync_drag(&mut self) {
		if self.drag.is_some() {
			self.drag_to(self.mouse);
		}
	}

	/// The cursor is at `mouse` (screen points) during a press: past the
	/// threshold the window follows it in every direction, and pulling
	/// upward more than sideways also drives the stretch chain.
	fn drag_to(&mut self, mouse: DVec2) {
		let Some(mut drag) = self.drag else {
			return;
		};
		let d = mouse - drag.start_mouse;
		let up = -d.y;
		let threshold = StretchChain::DRAG_START_THRESHOLD;
		if !drag.dragged && d.x.abs() <= threshold && d.y.abs() <= threshold {
			return;
		}
		drag.dragged = true;
		self.request_frame(drag.start_frame + d);
		if !drag.stretching && up > threshold && up > d.x.abs() * STRETCH_SLOPE {
			drag.stretching = true;
		}
		self.drag = Some(drag);
		if drag.stretching {
			self.stretch_drag(up, d.x, false);
		}
	}

	/// Whether a press on the cat is in progress.
	pub const fn dragging(&self) -> bool {
		self.drag.is_some()
	}
}
