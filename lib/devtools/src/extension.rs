//! [`Devtools`] is a `stencil-window` extension.
//!
//! Every app registers it (`#[app(extensions = [stencil_kit::chrome::Chrome,
//! stencil_devtools::Devtools])]`), and the devtools window ([`Front`]) as a
//! document of the runtime.
//!
//! The extension holds the agent ([`Inspector`]) of the devtools open on its
//! document and lends it the document's driver ([`Driver`]): it serves the
//! agent after every update of the document and on every wake, lets it see
//! input before the document does, and feeds it every drawn frame's timing.
//! A window opens its devtools with ⌥⌘I (Ctrl+Shift+I off macOS) or F12,
//! unless its app binds the toggle itself (`Devtools::new().shortcut(false)`
//! and [`toggle`]: the app's keymap, so it can be rebound or unbound), and with
//! the `devtools [open|close]` command, as a second window named [`NAME`]
//! (so `target devtools` drives it). The devtools close with the same keys,
//! their own close button, or the inspected window: the agent first undoes
//! what it changed in the document, then the devtools window closes.
//!
//! The extension also runs the [FPS meter](crate::fps) in its document
//! (`fps [on|off]`), with or without the devtools open.
//!
//! The devtools open on macOS, Linux and Windows. The iOS host cannot open
//! a second window, so there they do not open (the shortcut logs why,
//! `devtools` fails with it). Headless sessions open them as the companion
//! document [`NAME`] everywhere.

use std::cell::Cell;

use serde_json::Value as Json;
use stencil_i18n::tr;
use stencil_kit::chrome::Chrome;
use stencil_platform::{Event, Host, Key, Size, WindowOptions};
use stencil_thread::Wake;
use stencil_ui::{Document, InputEvent, Preferences};
#[cfg(target_os = "macos")]
use stencil_window::Synced;
use stencil_window::{
	Doc, Driver, Extension, Extensions, FrameTiming, Opening,
	grammar::{CommandSet, Form, Token},
};

use crate::{Effect, FrameStats, Front, Inspector, fps};

/// The `target` name of a devtools document.
pub const NAME: &str = "devtools";

/// The command words the devtools own.
const COMMANDS: CommandSet = CommandSet::new(NAME, &[
	Form::localized("devtools", "[open [quiet]|close]", "command.devtools_help", crate::i18n::t),
	Form::localized("fps", "[on|off]", "command.fps_help", crate::i18n::t),
]);

/// The devtools of one document (see the [module docs](self)), registered
/// by every app (`#[app(extensions = [..., stencil_devtools::Devtools])]`).
pub struct Devtools {
	/// ⌥⌘I / F12 toggle them ([`Devtools::shortcut`]).
	shortcut:  bool,
	/// The agent of the devtools open on the document.
	inspector: Option<Inspector>,
}

impl Default for Devtools {
	fn default() -> Self {
		Self::new()
	}
}

impl Devtools {
	/// The devtools, toggled by ⌥⌘I (Ctrl+Shift+I off macOS) and F12.
	pub const fn new() -> Self {
		Self { shortcut: true, inspector: None }
	}

	/// Whether ⌥⌘I and F12 toggle them: `false` for an app whose own keymap
	/// binds the toggle ([`toggle`]; the app's), so people can rebind or unbind
	/// it and F12 reaches the app.
	#[must_use]
	pub const fn shortcut(mut self, on: bool) -> Self {
		self.shortcut = on;
		self
	}

	/// Opens the devtools on `driver`'s document as the window or companion
	/// [`NAME`], or brings them to the front.
	fn open(&mut self, driver: &mut dyn Driver, quiet: bool) -> Result<(), String> {
		#[cfg(any(target_os = "macos", target_os = "linux", windows))]
		if let Some(remote) = self
			.inspector
			.as_ref()
			.and_then(|inspector| inspector.remote.as_ref())
		{
			remote.raise();
			return Ok(());
		}
		if self.inspector.is_some() {
			driver.raise(NAME);
			return Ok(());
		}
		let title = driver.title();
		let mut inspector = {
			#[cfg(any(target_os = "macos", target_os = "linux", windows))]
			if driver.synced().host.is_some() {
				Inspector::desktop(&title, driver.waker())
					.map_err(|why| tr!("command.open_failed", why = why.to_string()))?
			} else {
				Self::companion(driver, &title)?
			}
			#[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
			Self::companion(driver, &title)?
		};
		if quiet {
			inspector.quiet_process_log();
		}
		self.inspector = Some(inspector);
		Ok(())
	}

	fn companion(driver: &mut dyn Driver, title: &str) -> Result<Inspector, String> {
		let (mut inspector, front) = Inspector::open(title);
		inspector.set_waker(driver.waker());
		driver
			.open(Opening::new(NAME, options(front.title()), front, extensions()))
			.map_err(|why| tr!("command.open_failed", why = why.as_str()))?;
		Ok(inspector)
	}

	/// Closes the devtools, the agent first undoing what it changed in the
	/// document.
	fn close(&mut self, driver: &mut dyn Driver) {
		if let Some(mut inspector) = self.inspector.take() {
			inspector.detach(driver);
			inspector.close();
			driver.close(NAME);
		}
	}

	/// Opens the devtools, or closes them.
	fn toggle(&mut self, driver: &mut dyn Driver) {
		if self.inspector.is_some() {
			self.close(driver);
		} else if let Err(error) = self.open(driver, false) {
			tracing::warn!(%error, "devtools");
		}
	}
}

impl Drop for Devtools {
	/// The inspected document went away: the devtools window closes too.
	fn drop(&mut self) {
		if let Some(inspector) = &mut self.inspector {
			inspector.close();
		}
	}
}

thread_local! {
	/// The document whose devtools [`toggle`] asked to open or close (its
	/// address; 0: none).
	static TOGGLE: Cell<usize> = const { Cell::new(0) };
}

/// Opens or closes the devtools on `doc`'s window.
///
/// This is what ⌥⌘I / F12 do for an app whose own keymap binds the toggle
/// ([`Devtools::shortcut`]). They toggle as the document is next served
/// (its next frame). Headless, they open as the companion [`NAME`]; windows
/// that open no other (iOS) log why.
pub fn toggle(doc: &Document) {
	TOGGLE.with(|t| t.set(std::ptr::from_ref(doc).addr()));
}

/// Whether [`toggle`] asked for `doc`'s devtools (then the request is
/// taken).
fn take_toggle(doc: &Document) -> bool {
	TOGGLE.with(|t| {
		let asked = t.get() == std::ptr::from_ref(doc).addr();
		if asked {
			t.set(0);
		}
		asked
	})
}

impl<D: Doc> Extension<D> for Devtools {
	#[cfg(any(target_os = "macos", target_os = "linux", windows))]
	fn child(&self, flag: &str) -> Option<stencil_window::cli::Child> {
		(flag == crate::remote::FLAG).then_some(crate::desktop::run)
	}

	fn commands(&self) -> Option<CommandSet> {
		Some(COMMANDS)
	}

	fn command(
		&mut self,
		driver: &mut dyn Driver,
		_line: &str,
		line: &[Token],
	) -> Result<Option<Json>, String> {
		if line.first().is_some_and(|head| head.text == "fps") {
			let on = match line {
				[_] => None,
				[_, on] if on.text == "on" => Some(true),
				[_, off] if off.text == "off" => Some(false),
				[_, other] => {
					let actual = format!("{:?}", other.text);
					return Err(tr!("command.fps_bad_argument", actual = actual.as_str()));
				},
				_ => {
					let n = line.len() - 1;
					return Err(tr!("command.fps_arity", n = n));
				},
			};
			fps::set(driver.document(), on);
			return Ok(None);
		}
		match line {
			[_] => self.open(driver, false).map(|()| None),
			[_, open] if open.text == "open" => self.open(driver, false).map(|()| None),
			[_, open, quiet] if open.text == "open" && quiet.text == "quiet" => {
				self.open(driver, true).map(|()| None)
			},
			[_, close] if close.text == "close" => {
				self.close(driver);
				Ok(None)
			},
			[_, other] => {
				let actual = format!("{:?}", other.text);
				Err(tr!("command.bad_argument", actual = actual.as_str()))
			},
			_ => Err(tr!("command.usage").into_owned()),
		}
	}

	fn key(&mut self, driver: &mut dyn Driver, event: &Event) -> bool {
		if !self.shortcut {
			return false;
		}
		let Some(toggle) = toggle_key(event) else {
			return false;
		};
		if toggle {
			self.toggle(driver);
		}
		true
	}

	fn serve(&mut self, driver: &mut dyn Driver) -> bool {
		let metered = fps::tick(driver.document());
		if take_toggle(driver.document()) {
			self.toggle(driver);
			return true;
		}
		let Some(inspector) = &mut self.inspector else {
			return metered;
		};
		#[cfg(any(target_os = "macos", target_os = "linux", windows))]
		inspector.receive();
		if inspector.closed() {
			self.close(driver);
			return true;
		}
		let generation = driver.document().generation();
		if let Some(ms) = inspector.serve(driver) {
			driver.request_frame_after(ms);
		}
		metered || driver.document().generation() != generation
	}

	#[cfg(target_os = "macos")]
	fn synced(&mut self, cx: &mut Synced<'_>) -> bool {
		if let Some(host) = cx.host.as_deref_mut() {
			let picking = self.inspector.as_ref().is_some_and(Inspector::picking);
			host.set_click_activates_window(!picking);
		}
		false
	}

	fn intercept(&mut self, driver: &mut dyn Driver, event: &InputEvent) -> bool {
		self
			.inspector
			.as_mut()
			.is_some_and(|inspector| inspector.intercept(driver, event))
	}

	fn intercept_chrome(&mut self, driver: &mut dyn Driver, event: &InputEvent) -> bool {
		self
			.inspector
			.as_mut()
			.is_some_and(|inspector| inspector.picking() && inspector.intercept(driver, event))
	}

	fn frame(&mut self, timing: &FrameTiming<'_>) {
		if let Some(inspector) = &mut self.inspector {
			inspector.frame(&FrameStats::from(timing));
		}
	}
}

/// The integrations used by both the companion document and the desktop child.
pub(crate) fn extensions() -> Extensions<Front> {
	let extensions = Extensions::default().with(Chrome::default());
	#[cfg(any(desktop, feature = "sources"))]
	let extensions = extensions.with(stencil_window::system::Integration::default());
	extensions
}

/// The devtools window: `title`, beside the inspected window, its traffic
/// lights in the toolbar.
pub(crate) fn options(title: String) -> WindowOptions {
	WindowOptions {
		title,
		size: Size::new(1180.0, 780.0),
		min_size: Size::new(640.0, 360.0),
		titlebar_height: 32.0,
		traffic_lights_x: 10.0,
		chrome: stencil_platform::Chrome::Integrated,
		..WindowOptions::default()
	}
}

/// The root attribute remembering the title last pushed to the devtools
/// window (the host has no getter, and setting an unchanged title still
/// costs a window server round trip).
const TITLE_ATTR: &str = "data-window-title";

impl Doc for Front {
	#[cfg(any(desktop, feature = "sources"))]
	const SERVICES: &'static [stencil_window::Service] =
		&[stencil_window::system::service::<Self>()];

	fn ui(&mut self) -> &mut Document {
		&mut self.ui
	}

	fn waker(&mut self, wake: Wake) {
		self.set_waker(wake);
	}

	fn refresh(&mut self) {
		Self::refresh(self);
	}

	fn locale_changed(&mut self) {
		Self::refresh(self);
	}

	fn tick(&mut self, now_ms: f64) -> bool {
		Self::tick(self, now_ms)
	}

	fn preferences(&mut self, system: Preferences) -> Preferences {
		Self::appearance(self, system.dark);
		system
	}

	/// The close button closes the devtools through the link: the
	/// inspected window detaches the agent, and [`Doc::sync`] closes this
	/// window.
	fn host_event(&mut self, _host: &mut Host, event: &Event) -> bool {
		if matches!(event, Event::CloseRequested) {
			self.close();
			return true;
		}
		false
	}

	fn sync(&mut self, host: &mut Host) {
		#[cfg(any(target_os = "macos", target_os = "linux", windows))]
		if self
			.link
			.borrow()
			.peer
			.as_ref()
			.is_some_and(crate::remote::Peer::take_raise)
		{
			host.window().show(true);
		}
		for effect in self.take_effects() {
			#[cfg(any(target_os = "macos", windows))]
			{
				let system = stencil_window::system::HasSystem::system(self);
				match effect {
					Effect::Reveal(path) => system.reveal_path(path),
					Effect::Open(url) => system.open_url(url),
				}
			}
			#[cfg(not(any(target_os = "macos", windows)))]
			match effect {
				Effect::Reveal(path) => {
					if let Err(err) = host.reveal_path(&path) {
						tracing::warn!(?path, %err, "devtools request failed");
					}
				},
				Effect::Open(url) => {
					if let Err(err) = host.open_url(&url) {
						tracing::warn!(%url, %err, "devtools request failed");
					}
				},
			}
		}
		if self.closed() {
			host.close();
			return;
		}
		let title = self.title();
		let ui = &mut self.ui;
		let root = ui.root();
		let pushed = ui
			.attr(root, TITLE_ATTR)
			.and_then(|v| v.text())
			.is_some_and(|v| v == title);
		if !pushed {
			host.set_title(&title);
			ui.set_attr(root, TITLE_ATTR, title);
		}
	}
}

/// Whether `event` is the devtools shortcut, ⌥⌘I (Ctrl+Shift+I off
/// macOS) or F12: `Some(true)` for a press that toggles them, `Some(false)`
/// for its repeats and its release (swallowed too), `None` for anything
/// else.
fn toggle_key(event: &Event) -> Option<bool> {
	let Event::Key { key, code, unshifted, mods, repeat, down, .. } = event else {
		return None;
	};
	// The I key by what the layout types, or by position where it types no
	// Latin letter.
	let letter_i = match unshifted {
		Some(c) if c.is_ascii() => c.eq_ignore_ascii_case(&'i'),
		_ => *code == stencil_platform::Code::KeyI,
	};
	#[cfg(target_os = "macos")]
	let chord = mods.primary && mods.alt && !mods.shift && !mods.secondary;
	// `meta` is Ctrl off macOS.
	#[cfg(not(target_os = "macos"))]
	let chord = mods.primary && mods.shift && !mods.alt && !mods.secondary;
	let bare = !(mods.primary || mods.alt || mods.shift || mods.secondary);
	let f12 = bare && (*key == Key::F(12) || *code == stencil_platform::Code::F12);
	((chord && letter_i) || f12).then_some(*down && !*repeat)
}

#[cfg(test)]
mod tests {
	use stencil_platform::{Code, Event, Key, Modifiers};
	use stencil_window::Extension;

	use super::{Devtools, NAME, toggle_key};
	use crate::testing::{App, Fake};

	/// A key event: `key` with `mods`, down or up, maybe repeating.
	fn press(key: Key, unshifted: Option<char>, mods: Modifiers, down: bool, repeat: bool) -> Event {
		let code = if matches!(key, Key::F(_)) {
			Code::F12
		} else {
			Code::Unidentified
		};
		Event::Key { key, code, unshifted, chars: String::new(), mods, repeat, down }
	}

	#[test]
	fn f12_and_the_chord_toggle_once_per_press_and_nothing_else_does() {
		let none = Modifiers::default();
		let f12 = Key::F(12);
		assert_eq!(toggle_key(&press(f12, None, none, true, false)), Some(true));
		assert_eq!(toggle_key(&press(f12, None, none, true, true)), Some(false), "a repeat");
		assert_eq!(toggle_key(&press(f12, None, none, false, false)), Some(false), "the release");
		let shift = Modifiers { shift: true, ..none };
		assert_eq!(toggle_key(&press(f12, None, shift, true, false)), None, "⇧F12 is the app's");
		#[cfg(target_os = "macos")]
		let chord = Modifiers { primary: true, alt: true, ..none };
		#[cfg(not(target_os = "macos"))]
		let chord = Modifiers { primary: true, shift: true, ..none };
		let i = Key::Char('i');
		assert_eq!(toggle_key(&press(i, Some('i'), chord, true, false)), Some(true));
		let cmd = Modifiers { primary: true, ..none };
		assert_eq!(toggle_key(&press(i, Some('i'), cmd, true, false)), None, "⌘I is the app's");
	}

	#[test]
	fn the_shortcut_opens_and_closes_them_unless_the_app_binds_it() {
		let f12 = |down| press(Key::F(12), None, Modifiers::default(), down, false);
		let mut driver = Fake::default();
		let mut devtools = Devtools::new();
		assert!(Extension::<App>::key(&mut devtools, &mut driver, &f12(true)));
		assert_eq!(driver.opened, [NAME]);
		assert!(Extension::<App>::key(&mut devtools, &mut driver, &f12(false)), "the release");
		assert!(Extension::<App>::key(&mut devtools, &mut driver, &f12(true)));
		assert!(driver.opened.is_empty());

		let mut bound = Devtools::new().shortcut(false);
		assert!(!Extension::<App>::key(&mut bound, &mut driver, &f12(true)), "F12 is the app's");
		super::toggle(&driver.app.ui);
		assert!(Extension::<App>::serve(&mut bound, &mut driver));
		assert_eq!(driver.opened, [NAME], "the app's binding opened them");
		Extension::<App>::serve(&mut bound, &mut driver);
		assert_eq!(driver.opened, [NAME], "one toggle toggles once");
	}
}
