//! Clawdi, the desktop pet ([`Settings::clawdi`]; off by default).
//!
//! One per process, in a borderless click-through window of its own over
//! every Space while Tern runs ([`tern_clawdi`]); the palette's Desktop
//! pet turns it on and off. It reacts to typing anywhere, and to the omp
//! sessions in Tern's panes: every window tells it what its agent panes do
//! ([`watch`]), from what Tern already knows of them through the surface
//! protocol, so nothing is installed into the agents.
//!
//! The process keeps the pet ([`PET`]) and every window follows it as it
//! syncs ([`sync`]): the window whose setting changed (the palette, a
//! reloaded `settings.json`) decides, and the others take that on, so a
//! later save of theirs keeps it. Hide Clawdi in the pet's own menu turns
//! the setting off; quitting Tern closes the pet ([`quit`]). Its settings,
//! coat and presets live in `clawdi/` in Tern's configuration directory.
//!
//! Built on macOS, Linux and Windows, the hosts that open its window;
//! elsewhere the palette command is hidden.
//!
//! [`Settings::clawdi`]: crate::settings::Settings::clawdi

mod control;
mod watch;

use std::{
	cell::{Cell, RefCell},
	collections::BTreeMap,
	rc::Rc,
	time::Instant,
};

use flume::Sender;
use stencil_i18n::tr;
use stencil_kit::ToastLevel;
use stencil_platform::{Host, Window};
use stencil_ui::gfx::RenderOptions;
use stencil_window::Mode;
use tern_clawdi::{
	agents::AgentNews,
	pet::{Pet, world::Request},
};

pub(super) use self::control::Commands;
use self::watch::Watch;
use super::Tern;

/// The control protocol's `target` name of the pet's window.
const TARGET: &str = "clawdi";

/// The process's pet.
#[derive(Default)]
struct Process {
	/// The pet while it is out.
	out:      Option<Out>,
	/// Rendering settings shared with both Clawdi windows.
	options:  Rc<Cell<RenderOptions>>,
	/// Whether it should be out, as the window that last changed the
	/// setting decided; `None` until a window syncs.
	wanted:   Option<bool>,
	/// Set by the pet's Hide Clawdi until a window turns the setting off.
	hidden:   Rc<Cell<bool>>,
	/// Tern is quitting: the pet stays away.
	quitting: bool,
	/// The last window number given ([`Seen::id`]).
	windows:  u64,
}

/// The pet out on the desktop.
struct Out {
	/// Its window.
	window:   Window,
	/// Where its news goes ([`Pet::feed`]).
	feed:     Sender<AgentNews>,
	/// Control actions the pet runs on its own window.
	controls: Sender<Request>,
	/// Latest interaction or screen/session update in any Tern window.
	activity: Rc<Cell<Instant>>,
	/// The models of each window's working sessions, by window number.
	working:  BTreeMap<u64, Vec<String>>,
}

impl Out {
	/// Sends `news` and wakes the pet to hear it.
	fn tell(&self, news: impl IntoIterator<Item = AgentNews>) {
		let mut sent = false;
		for item in news {
			// The pet hears it while its window is open; a closed one drops it.
			sent |= self.feed.send(item).is_ok();
		}
		if sent {
			self.window.request_frame();
		}
	}

	/// Window `id`'s working sessions are now `models`: the pet hears every
	/// window's together.
	fn set_working(&mut self, id: u64, models: Option<Vec<String>>) {
		match models {
			Some(models) => self.working.insert(id, models),
			None => self.working.remove(&id),
		};
		let all = self.working.values().flatten().cloned().collect();
		self.tell([AgentNews::Working(all)]);
	}
}

thread_local! {
	/// The pet of this process's windows (they all run on the main thread).
	static PET: RefCell<Process> = RefCell::new(Process::default());
}

/// This window's view of the pet (a [`Tern`] field).
#[derive(Default)]
pub struct Seen {
	/// The setting as this window last saw it, `None` before its first
	/// sync.
	setting: Option<bool>,
	/// This window's number among the process's, once it watched for the
	/// pet.
	id:      Option<u64>,
	/// Its agent panes as the pet last heard of them.
	watch:   Watch,
	/// The watch looked at the agent panes since the window last rendered
	/// ([`changed`]); nothing it reads changes otherwise.
	looked:  bool,
}

impl Drop for Seen {
	/// A closed window's sessions stop counting as working.
	fn drop(&mut self) {
		let Some(id) = self.id else {
			return;
		};
		// The registry may already be gone as the process exits.
		let _ = PET.try_with(|pet| {
			if let Ok(mut pet) = pet.try_borrow_mut()
				&& let Some(out) = &mut pet.out
			{
				out.set_working(id, None);
			}
		});
	}
}

/// Brings the pet in step with window `app`'s setting and agent panes.
///
/// A change of the setting there decides for the process and wakes the
/// other windows to take it on (as a window's first sync does); the pet
/// then comes out or goes away, and hears what changed in the window's
/// agent panes.
pub fn sync(app: &mut Tern, host: &mut Host) {
	if PET.with_borrow(|p| p.quitting) {
		return;
	}
	if PET.with_borrow(|p| p.hidden.replace(false)) {
		app.session.set_clawdi(false);
	}
	let setting = app.session.settings.clawdi;
	let (wanted, decided) = PET.with_borrow_mut(|p| {
		let seen = &mut app.desktop.clawdi.setting;
		let opening = seen.is_none() && p.wanted.is_some();
		let decided = *seen != Some(setting) && !opening && p.wanted != Some(setting);
		if decided {
			p.wanted = Some(setting);
		} else if let Some(wanted) = p.wanted {
			app.session.settings.clawdi = wanted;
		}
		*seen = Some(app.session.settings.clawdi);
		(p.wanted.unwrap_or(setting), decided)
	});
	if decided {
		super::windows::wake_all();
	}
	let open = PET.with_borrow_mut(|p| {
		p.out = p.out.take().filter(|out| out.window.is_open());
		p.out.is_some()
	});
	// The pet's window opens once this window's first frame showed, not
	// ahead of it.
	if wanted && !open && !stencil_window::perf::interactive() {
		host.request_frame();
	} else if wanted && !open {
		if let Err(why) = bring_out(app, host) {
			tracing::error!(%why, "desktop pet not opened");
			stencil_kit::toast_level(
				&mut app.ui,
				ToastLevel::Error,
				&tr!("widgets.clawdi.no_desktop_pet"),
				&why,
			);
			app.session.set_clawdi(false);
		}
	} else if !wanted && open {
		close();
	}
	report(app);
}

/// Window `app` rendered (its session or its screens changed): its next
/// sync looks at its agent panes again ([`report`]).
pub const fn changed(app: &mut Tern) {
	app.desktop.clawdi.looked = false;
}

/// Tells the pet what changed in window `app`'s agent panes since its last
/// sync; while the pet is away the window watches nothing, so the next pet
/// starts from what the panes show then. It looks only after the window
/// rendered since its last look ([`changed`]).
fn report(app: &mut Tern) {
	let open = PET.with_borrow(|p| {
		let Some(out) = &p.out else { return false };
		if !app.desktop.clawdi.looked || app.ui.frame_policy().interacting {
			out.activity.set(Instant::now());
		}
		let options = app.session.settings.render_options();
		if p.options.replace(options) != options {
			out.window.request_frame();
		}
		true
	});
	if !open {
		app.desktop.clawdi.watch = Watch::default();
		app.desktop.clawdi.looked = false;
		return;
	}
	if std::mem::replace(&mut app.desktop.clawdi.looked, true) {
		return;
	}
	let id = *app.desktop.clawdi.id.get_or_insert_with(|| {
		PET.with_borrow_mut(|p| {
			p.windows += 1;
			p.windows
		})
	});
	let (news, working) = app.desktop.clawdi.watch.look(&app.session);
	if !news.is_empty() || working.is_some() {
		tracing::debug!(?news, ?working, "desktop pet news");
	}
	PET.with_borrow_mut(|p| {
		if let Some(out) = &mut p.out {
			if let Some(models) = working {
				out.set_working(id, Some(models));
			}
			out.tell(news);
		}
	});
}

/// Opens the pet's window over its data in Tern's configuration directory.
fn bring_out(app: &Tern, host: &mut Host) -> Result<(), String> {
	let dir = crate::settings::config_dir()
		.ok_or_else(|| tr!("widgets.clawdi.tern_has_no_configuration_directory").into_owned())?;
	let shared = tern_clawdi::open_data(&dir.join("clawdi")).map_err(|err| err.to_string())?;
	let (hidden, options) = PET.with_borrow(|p| {
		p.options.set(app.session.settings.render_options());
		(Rc::clone(&p.hidden), Rc::clone(&p.options))
	});
	let activity = Rc::new(Cell::new(Instant::now()));
	let (controls, inbox) = flume::unbounded();
	let pet = Pet::new(shared, Mode::Window)
		.render_options(options)
		.with_controls(inbox)
		.with_host_activity(Rc::clone(&activity))
		.with_fonts(stencil_termview::add_symbols)
		.on_hide(move || {
			hidden.set(true);
			super::windows::wake_all();
		});
	let feed = pet.feed();
	// The pet's window has no keymap: ⌥⌘I and F12 toggle its devtools.
	let extensions = stencil_window::Extensions::default()
		.with(stencil_kit::chrome::Chrome::default())
		.with(stencil_window::system::Integration::default());
	#[cfg(feature = "devtools")]
	let extensions = extensions.with(stencil_devtools::Devtools::new());
	let window = stencil_window::open(host, pet, extensions, &tern_clawdi::pet::options(), TARGET);
	if !window.is_open() {
		return Err(tr!("widgets.clawdi.clawdi_s_window_did_not_open").into_owned());
	}
	PET.with_borrow_mut(|p| {
		p.out = Some(Out { window, feed, controls, activity, working: BTreeMap::new() });
	});
	// Every window tells the new pet what its panes show now.
	super::windows::wake_all();
	Ok(())
}

/// Whether the process has a live pet window.
fn is_open() -> bool {
	PET.with_borrow(|p| p.out.as_ref().is_some_and(|out| out.window.is_open()))
}

/// Tern quits: the pet goes and stays away.
pub fn quit() {
	PET.with_borrow_mut(|p| p.quitting = true);
	close();
}

/// Closes the pet; it saves where it sat as its window closes.
fn close() {
	// Closing drops the pet at once: no borrow is held across it.
	if let Some(out) = PET.with_borrow_mut(|p| p.out.take()) {
		out.window.request_close();
	}
}
