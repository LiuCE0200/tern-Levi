//! Secure Keyboard Entry (macOS): other apps can't read the keys typed
//! into the window.
//!
//! It is on while the focused pane waits for a password
//! ([`Settings::auto_secure_input`]) or always
//! ([`Settings::secure_keyboard_entry`], also the app menu's checkbox):
//! settings, never a command. The window asks for it
//! ([`stencil_window::system::System::set_secure_input`]), which holds only
//! while the window is focused; a lock chip with light running round its edge
//! sits in the focused pane's corner while it is on
//! ([`Settings::secure_input_indication`]), and a click on it opens
//! Settings › Keyboard. On every platform the cursor of a pane waiting for
//! a password draws as a lock.
//!
//! [`Settings::auto_secure_input`]: crate::settings::Settings::auto_secure_input
//! [`Settings::secure_keyboard_entry`]: crate::settings::Settings::secure_keyboard_entry
//! [`Settings::secure_input_indication`]: crate::settings::Settings::secure_input_indication

use stencil_term::Terminal;
use stencil_ui::{Event, NodeId};

use super::{
	Tern, prefs,
	reactive::{self, Change, Input, Phase, Reaction},
};

/// The installer the shell calls once, after the mounts and before the
/// first frame: the window's own view of Secure Keyboard Entry.
pub(in crate::view) fn install(app: &mut Tern) {
	let owner = app.ui.root();
	reactive::install::<SecureEntry>(&mut app.ui, owner, ());
}

/// The window root's render-phase view ([`sync`]): as the window's security
/// state is the window's, it is attached to the window root.
struct SecureEntry;

impl Reaction for SecureEntry {
	type Props = ();

	const INPUTS: &'static [Input] = &[Input::Session, Input::Pane, Input::Local];
	const PHASE: Phase = Phase::Details;
	/// A password prompt starts or ends without a full render; the screens
	/// pass keeps the window's wish in step.
	const SCREENS: bool = true;

	fn react(app: &mut Tern, _owner: NodeId, _props: &(), _change: Change) {
		sync(app);
	}
}

/// The badge's tooltip and accessible name.
pub fn badge() -> std::borrow::Cow<'static, str> {
	stencil_i18n::tr!("core.secure.secure_keyboard_entry_is_on_other_apps_can_t")
}

/// The lock chip's click: Settings › Keyboard, where its switches are.
pub fn open_settings(app: &mut Tern, _: &mut Event) {
	prefs::open(app, Some(prefs::Page::Keyboard));
}

/// What the window last showed of Secure Keyboard Entry.
#[derive(Default)]
pub struct Secure {
	/// The app menu's Secure Keyboard Entry item was last built checked.
	menu: bool,
}

/// Follows the settings and the visible panes' password prompts.
///
/// Sets the window's wish, the lock cursors, the badge and the menu item.
/// Runs on every render and every wake, which may bring nothing but a
/// prompt's start or end.
pub fn sync(app: &mut Tern) {
	let always = app.session.settings.secure_keyboard_entry;
	if app.secure.menu != always {
		app.secure.menu = always;
		app.bar.set_bar(super::window::menu_bar(app));
	}
	let s = &app.session.settings;
	let prompt = app
		.session
		.focused()
		.and_then(|p| p.term.as_ref())
		.is_some_and(Terminal::password_input);
	let wish = always || (s.auto_secure_input && prompt);
	app.system.set_secure_input(wish);
	let badge =
		cfg!(target_os = "macos") && s.secure_input_indication && wish && app.session.window_focused;
	let visible = app.session.tab().map_or_default(|t| t.visible());
	let focus = app.session.focus_id();
	let Tern { ui, session, stage, .. } = app;
	for (id, root, handle) in stage.grid_handles() {
		// Hidden grids draw nothing: they catch up on the render that
		// shows them.
		if visible.contains(&id) {
			let password = session
				.pane(id)
				.and_then(|p| p.term.as_ref())
				.is_some_and(Terminal::password_input);
			handle.with_grid(ui, |grid, doc| grid.set_password_input(doc, password));
		}
		ui.toggle_class(root, "secure", badge && focus == Some(id));
	}
}
