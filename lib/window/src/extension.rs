//! [`Extension`]: runtime behaviour an app adds around every document a
//! driver ([`DocWindow`](crate::DocWindow), `stencil-harness`'s `Session`)
//! shows, such as a tooltip overlay and context menus drawn in the document
//! (`stencil-kit`'s `chrome::Chrome`).
//!
//! The app declares its extensions once (`#[app(extensions = [...])]`, which
//! implements [`App::extensions`](crate::App::extensions)), and every driver
//! builds a fresh [`Extensions`] for each document it shows: the main window,
//! the windows [`open`](crate::open) and [`open_app`](crate::open_app) open
//! and every headless document (a document an extension opens itself,
//! [`Opening`](crate::Opening), brings its own). An app that registers none
//! gets no tooltip overlay, no drawn context menus and no devtools.
//!
//! Extensions are generic over the document's app type `A` so drivers can
//! pass `A`-typed driver handles; [`Extension<A>`] is object-safe for each `A`.
//!
//! Off the web, an extension may also drive the document through its
//! [`Driver`] (`stencil-devtools`' `Inspect`): it serves after each update
//! and wake, sees keys and input first, gets each drawn frame's timing and
//! owns command words of its own ([`Extension::commands`]). The driver lends
//! itself to one extension's hook at a time, the extension sitting out of
//! the driver's other calls meanwhile. Without such an extension, none of
//! this costs anything.
//!
//! A service extension (`system`'s `Integration`) reaches the parts of
//! the document the app implements for it through the document's
//! [`Doc::SERVICES`](crate::Doc::SERVICES): each driver lends it the
//! document as a [`Lent`] with the host after every event, wake and frame
//! ([`Extension::synced`]), when the window attaches
//! ([`Extension::attached`]) and with every host event
//! ([`Extension::host_event`]). A document that lists no service of the
//! extension's is left alone.

use std::{any::Any, rc::Rc};

use stencil_platform::{
	ClipboardData, Event, Host, Vec2,
	menu::{Command, Entry},
};
use stencil_ui::{Document, NodeId};
#[cfg(native)]
use {
	crate::{
		Driver, FrameTiming,
		grammar::{CommandSet, Token},
	},
	serde_json::Value as Json,
	stencil_ui::InputEvent,
};

/// What a driver does with a raw host event while an extension's drawn
/// popup holds the input ([`Extension::route`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Route {
	/// To the document as usual.
	Pass,
	/// Nowhere.
	Swallow,
	/// Ends the popup without a choice, then goes to the document when
	/// `deliver`.
	Dismiss {
		/// The event still reaches the document.
		deliver: bool,
	},
}

/// A service a document implements for the app's extensions.
///
/// It is listed in [`Doc::SERVICES`](crate::Doc::SERVICES): a value of the
/// extension crate's own type (a caster to its `Has…` trait,
/// `system::service`) that the extension finds by type
/// ([`Lent::service`]).
pub type Service = &'static (dyn Any + Sync);

/// A document as a driver lends it to an extension's hook: the app's value,
/// its [`Document`] and the services it implements.
pub struct Lent<'a> {
	/// The document.
	doc: &'a mut dyn Served,
}

/// A document behind [`Lent`] (every [`Doc`](crate::Doc)).
trait Served {
	/// It as `Any`.
	fn any(&mut self) -> &mut dyn Any;
	/// Its document.
	fn ui(&mut self) -> &mut Document;
	/// [`Doc::SERVICES`](crate::Doc::SERVICES).
	fn services(&self) -> &'static [Service];
	/// [`Document::native_event`].
	fn native_event(&mut self, node: NodeId, payload: Rc<dyn Any>) -> bool;
}

impl<D: crate::Doc> Served for D {
	fn any(&mut self) -> &mut dyn Any {
		self
	}

	fn ui(&mut self) -> &mut Document {
		crate::Doc::ui(self)
	}

	fn services(&self) -> &'static [Service] {
		D::SERVICES
	}

	fn native_event(&mut self, node: NodeId, payload: Rc<dyn Any>) -> bool {
		self.ui().native_event(node, payload)
	}
}

impl<'a> Lent<'a> {
	/// Lends `doc`.
	pub fn new<D: crate::Doc>(doc: &'a mut D) -> Self {
		Self { doc }
	}

	/// The app's document value, to downcast to its type.
	pub fn any(&mut self) -> &mut dyn Any {
		self.doc.any()
	}

	/// Its [`Document`].
	pub fn ui(&mut self) -> &mut Document {
		self.doc.ui()
	}

	/// The service of type `T` it lists in
	/// [`Doc::SERVICES`](crate::Doc::SERVICES), if any.
	pub fn service<T: 'static>(&self) -> Option<&'static T> {
		self.doc.services().iter().find_map(|&service| {
			let service: &'static dyn Any = service;
			service.downcast_ref::<T>()
		})
	}

	/// Delivers `payload` to element `node`'s native-view handlers
	/// ([`Document::native_event`]): whether a handler ran.
	pub fn native_event(&mut self, node: NodeId, payload: impl Any + 'static) -> bool {
		self.doc.native_event(node, Rc::new(payload))
	}

	/// A shorter loan of the same document.
	pub fn reborrow(&mut self) -> Lent<'_> {
		Lent { doc: &mut *self.doc }
	}
}

/// What [`Extension::synced`] reaches after every event, wake and frame:
/// the document, its window's host and the driver state a service keeps in
/// step with the document.
pub struct Synced<'a> {
	/// The window's host; `None` in a headless session.
	pub host:      Option<&'a mut Host>,
	/// The document.
	pub doc:       Lent<'a>,
	/// The window title the driver names the accessibility tree's root
	/// after.
	pub title:     &'a mut String,
	/// The headless session's clipboard; `None` in a window (the host's).
	pub clipboard: Option<&'a mut ClipboardData>,
}

impl Synced<'_> {
	/// A shorter loan of the same parts.
	pub fn reborrow(&mut self) -> Synced<'_> {
		Synced {
			host:      self.host.as_deref_mut(),
			doc:       self.doc.reborrow(),
			title:     &mut *self.title,
			clipboard: self.clipboard.as_deref_mut(),
		}
	}
}

/// How a drawn context menu ended ([`Extension::popup_ended`]).
#[derive(Debug, PartialEq, Eq)]
pub struct PopupEnded {
	/// The row chosen; `None` when dismissed.
	pub chosen: Option<Command>,
}

/// Runtime behaviour a driver runs around a document of app type `A`
/// (implemented by `stencil-kit`'s `chrome::Chrome`).
///
/// Every hook defaults to
/// doing nothing; a driver calls each hook of each extension at most once
/// per frame and per input event.
pub trait Extension<A: 'static>: 'static {
	/// The standalone window this extension runs when the executable is
	/// relaunched with its private `--stencil-…` flag.
	#[cfg(desktop)]
	fn child(&self, _flag: &str) -> Option<crate::cli::Child> {
		None
	}

	/// Runs after each update of the document (every driver): returns
	/// whether it changed the document, so another frame is needed.
	fn updated(&mut self, _doc: &mut Document) -> bool {
		false
	}

	/// Shows context menu `rows` (resolved for the host) with its top-left
	/// corner at viewport `at`, in the document of a window whose host has
	/// no native context menus (Linux, Android); the driver ends a shown one
	/// first. Gives `rows` back when it does not show them.
	///
	/// # Errors
	/// The extension draws no context menus: `rows` come back.
	fn popup(&mut self, _doc: &mut Document, rows: Vec<Entry>, _at: Vec2) -> Result<(), Vec<Entry>> {
		Err(rows)
	}

	/// Removes the shown context menu without ending it (the driver does);
	/// returns whether one was shown.
	fn close_popup(&mut self, _doc: &mut Document) -> bool {
		false
	}

	/// How the shown context menu ended, once it closed itself or left the
	/// document; `None` while it shows (or none does).
	fn popup_ended(&mut self, _doc: &mut Document) -> Option<PopupEnded> {
		None
	}

	/// Where raw host `event` goes while the extension's popup holds the
	/// input, before the document sees it.
	fn route(&mut self, _doc: &Document, _event: &Event) -> Route {
		Route::Pass
	}

	/// The window attached (its host's services are available): called
	/// once, right before [`Doc::attached`](crate::Doc::attached).
	fn attached(&mut self, _host: &mut Host, _doc: Lent<'_>) {}

	/// Runs after every event, wake and frame of a window, once its own
	/// state went to the host, and after every frame of a headless session,
	/// for each document: returns whether it changed the document, so
	/// another frame is needed.
	fn synced(&mut self, _cx: &mut Synced<'_>) -> bool {
		false
	}

	/// A host event, before the window handles it (dialog answers,
	/// notification clicks, files to open, …), or a launch's open request a
	/// headless session plays when a scenario opens (`host` is `None`):
	/// `Ok` with whether a handler took it consumes it, `Err` gives it back
	/// to the driver.
	///
	/// # Errors
	/// The extension leaves `event` to the driver.
	fn host_event(
		&mut self,
		_host: Option<&mut Host>,
		_doc: Lent<'_>,
		event: Event,
	) -> Result<bool, Event> {
		Err(event)
	}

	/// Works out how the native views it owns show in the frame just
	/// painted (windows only; `now`: document ms): whether their geometry
	/// changed, so [`Extension::present`] hands it to `host` with the frame.
	fn stage(&mut self, _host: &Host, _doc: &mut Document, _now: f64) -> bool {
		false
	}

	/// Hands `host` the geometry [`Extension::stage`] found changed, inside
	/// the transaction the frame presents in (windows only; `now`: the
	/// frame's document ms).
	fn present(&mut self, _host: &mut Host, _now: f64) {}

	/// The frame whose geometry [`Extension::present`] handed over went out:
	/// `shown` when it presented on screen (windows only).
	fn presented(&mut self, _host: &Host, _shown: bool) {}

	/// A context menu of its own it asks the window to show (a page's whose
	/// engine shows none: Linux's engines, ABKit's), with its top-left
	/// corner at viewport `[x, y]`; taken once. Linux draws it, macOS and
	/// Windows show it as the host's own.
	#[cfg(any(target_os = "linux", target_os = "macos", windows))]
	fn menu(&mut self) -> Option<(stencil_platform::Menu, Vec2)> {
		None
	}

	/// Its context menu ([`Extension::menu`]) ended with row `chosen`, or
	/// none when dismissed.
	#[cfg(any(target_os = "linux", target_os = "macos", windows))]
	fn menu_ended(&mut self, _host: &mut Host, _doc: Lent<'_>, _chosen: Option<&Command>) {}

	/// The command words it runs ([`Extension::command`]; the devtools'
	/// `devtools`), which no other set may claim
	/// (`stencil-harness`'s `Commands`); `None` for none.
	#[cfg(native)]
	fn commands(&self) -> Option<CommandSet> {
		None
	}

	/// Runs `line` (as written, and as its `words`), which starts with one
	/// of its words ([`Extension::commands`]), on the app's main document,
	/// whichever one is targeted: the reply's result.
	///
	/// # Errors
	/// The line does not read or fails.
	#[cfg(native)]
	fn command(
		&mut self,
		_driver: &mut dyn Driver,
		_line: &str,
		words: &[Token],
	) -> Result<Option<Json>, String> {
		let head = words.first().map_or("", |t| t.text.as_str());
		Err(stencil_i18n::tr!("control.unknown_extension_command", head = head))
	}

	/// Whether the reply to the command it just ran ([`Extension::command`],
	/// which returned `Ok(None)`) comes later, from [`Extension::reply`].
	#[cfg(native)]
	fn awaits(&self) -> bool {
		false
	}

	/// The reply to its command that [`Extension::awaits`], once it is
	/// ready; `None` while it waits. Windows ask after every event, wake and
	/// frame until it comes or the control channel's timeout passes; a
	/// headless session asks once, right after the command's frame.
	#[cfg(native)]
	fn reply(&mut self, _driver: &mut dyn Driver) -> Option<Result<Option<Json>, String>> {
		None
	}

	/// Adds its entries to the reply of the `stats` control command on
	/// `doc` (the web views' `webviews`).
	#[cfg(native)]
	fn stats(&mut self, _doc: &mut Document, _stats: &mut serde_json::Map<String, Json>) {}

	/// A raw host key event, before the document sees it (windows only):
	/// whether the extension took it, so the document never sees it (the
	/// devtools' ⌥⌘I / F12).
	#[cfg(native)]
	fn key(&mut self, _driver: &mut dyn Driver, _event: &Event) -> bool {
		false
	}

	/// Runs after each frame's update of the document and on every wake of
	/// its driver: returns whether it changed the document, so the frame
	/// updates it again before painting.
	#[cfg(native)]
	fn serve(&mut self, _driver: &mut dyn Driver) -> bool {
		false
	}

	/// A press claimed by a native window drag region, before the window
	/// acts on it. Returns whether the extension took it instead.
	#[cfg(native)]
	fn intercept_chrome(&mut self, _driver: &mut dyn Driver, _event: &InputEvent) -> bool {
		false
	}

	/// Input about to reach the document: whether the extension took it, so
	/// the document never sees it (the devtools' element picker).
	#[cfg(native)]
	fn intercept(&mut self, _driver: &mut dyn Driver, _event: &InputEvent) -> bool {
		false
	}

	/// A frame of the document was drawn (the devtools' Performance panel).
	#[cfg(native)]
	fn frame(&mut self, _timing: &FrameTiming<'_>) {}
}

/// What stands in for an extension while it is lent its driver
/// ([`Extensions::take`]): nothing.
#[cfg(native)]
struct Vacant;

#[cfg(native)]
impl<A: 'static> Extension<A> for Vacant {}

/// The extensions a driver runs around one document of app type `A`, in
/// registration order (built by [`App::extensions`](crate::App::extensions)
/// or, App-less, by hand).
pub struct Extensions<A: 'static> {
	/// The extensions.
	list: Vec<Box<dyn Extension<A>>>,
}

impl<A: 'static> Default for Extensions<A> {
	fn default() -> Self {
		Self { list: Vec::new() }
	}
}

impl<A: 'static> std::fmt::Debug for Extensions<A> {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		f.debug_struct("Extensions")
			.field("len", &self.list.len())
			.finish()
	}
}

impl<A: 'static> Extensions<A> {
	/// Adds `extension` after the ones already registered.
	#[must_use]
	pub fn with(mut self, extension: impl Extension<A>) -> Self {
		self.list.push(Box::new(extension));
		self
	}

	/// The extension handling a standalone child launch.
	#[cfg(desktop)]
	pub(crate) fn child(&self, flag: &str) -> Option<crate::cli::Child> {
		self.list.iter().find_map(|extension| extension.child(flag))
	}

	/// How many there are.
	#[cfg(native)]
	pub fn len(&self) -> usize {
		self.list.len()
	}

	/// Whether there are none.
	#[cfg(native)]
	pub fn is_empty(&self) -> bool {
		self.list.is_empty()
	}

	/// Takes extension `i` out to lend it its driver, leaving a stand-in
	/// that does nothing until [`Extensions::put`] puts it back (a
	/// zero-sized box: no allocation).
	#[cfg(native)]
	pub fn take(&mut self, i: usize) -> Box<dyn Extension<A>> {
		std::mem::replace(&mut self.list[i], Box::new(Vacant))
	}

	/// Puts extension `i` back after [`Extensions::take`].
	#[cfg(native)]
	pub fn put(&mut self, i: usize, extension: Box<dyn Extension<A>>) {
		self.list[i] = extension;
	}

	/// Their command sets ([`Extension::commands`]), in registration order.
	#[cfg(native)]
	pub fn commands(&self) -> Vec<CommandSet> {
		self.list.iter().filter_map(|e| e.commands()).collect()
	}

	/// The extension whose command set is named `set`.
	#[cfg(native)]
	pub fn find(&self, set: &str) -> Option<usize> {
		self
			.list
			.iter()
			.position(|e| e.commands().is_some_and(|c| c.name == set))
	}

	/// [`Extension::frame`] of every extension.
	#[cfg(native)]
	pub fn frame(&mut self, timing: &FrameTiming<'_>) {
		for extension in &mut self.list {
			extension.frame(timing);
		}
	}

	/// [`Extension::updated`] of every extension: whether any changed the
	/// document.
	pub fn updated(&mut self, doc: &mut Document) -> bool {
		// Commit late writes (including document_frame_done) together before
		// paint and hover, even when the window cannot draw this frame.
		doc.begin_layout_batch();
		let mut changed = false;
		for extension in &mut self.list {
			changed |= extension.updated(doc);
		}
		if doc.frame_layout_pending() {
			changed |= doc.end_layout_batch();
		} else {
			doc.end_idle_layout_batch();
		}
		changed
	}

	/// [`Extension::attached`] of every extension.
	pub(crate) fn attached(&mut self, host: &mut Host, mut doc: Lent<'_>) {
		for extension in &mut self.list {
			extension.attached(host, doc.reborrow());
		}
	}

	/// [`Extension::synced`] of every extension: whether any changed the
	/// document.
	pub fn synced(&mut self, cx: &mut Synced<'_>) -> bool {
		let mut changed = false;
		for extension in &mut self.list {
			changed |= extension.synced(&mut cx.reborrow());
		}
		changed
	}

	/// Offers host `event` to each extension in turn
	/// ([`Extension::host_event`]): `Ok` once one consumed it.
	///
	/// # Errors
	/// No extension consumed `event`.
	pub fn host_event(
		&mut self,
		mut host: Option<&mut Host>,
		mut doc: Lent<'_>,
		mut event: Event,
	) -> Result<bool, Event> {
		for extension in &mut self.list {
			match extension.host_event(host.as_deref_mut(), doc.reborrow(), event) {
				Ok(handled) => return Ok(handled),
				Err(back) => event = back,
			}
		}
		Err(event)
	}

	/// [`Extension::stage`] of every extension: whether any native view
	/// geometry changed.
	pub(crate) fn stage(&mut self, host: &Host, doc: &mut Document, now: f64) -> bool {
		let mut changed = false;
		for extension in &mut self.list {
			changed |= extension.stage(host, doc, now);
		}
		changed
	}

	/// [`Extension::present`] of every extension.
	pub(crate) fn present(&mut self, host: &mut Host, now: f64) {
		for extension in &mut self.list {
			extension.present(host, now);
		}
	}

	/// [`Extension::presented`] of every extension.
	pub(crate) fn presented(&mut self, host: &Host, shown: bool) {
		for extension in &mut self.list {
			extension.presented(host, shown);
		}
	}

	/// The first context menu an extension asks to show
	/// ([`Extension::menu`]): the extension's index, the menu and where.
	#[cfg(any(target_os = "linux", target_os = "macos", windows))]
	pub(crate) fn menu(&mut self) -> Option<(usize, stencil_platform::Menu, Vec2)> {
		self
			.list
			.iter_mut()
			.enumerate()
			.find_map(|(i, extension)| extension.menu().map(|(menu, at)| (i, menu, at)))
	}

	/// [`Extension::menu_ended`] of extension `i`.
	#[cfg(any(target_os = "linux", target_os = "macos", windows))]
	pub(crate) fn menu_ended(
		&mut self,
		i: usize,
		host: &mut Host,
		doc: Lent<'_>,
		chosen: Option<&Command>,
	) {
		if let Some(extension) = self.list.get_mut(i) {
			extension.menu_ended(host, doc, chosen);
		}
	}

	/// Whether extension `i`'s last command replies later
	/// ([`Extension::awaits`]).
	#[cfg(native)]
	pub fn awaits(&self, i: usize) -> bool {
		self.list[i].awaits()
	}

	/// [`Extension::stats`] of every extension.
	#[cfg(native)]
	pub fn stats(&mut self, doc: &mut Document, stats: &mut serde_json::Map<String, Json>) {
		for extension in &mut self.list {
			extension.stats(doc, stats);
		}
	}

	/// Offers `rows` to each extension in turn ([`Extension::popup`]):
	/// whether one shows them.
	#[cfg(any(target_os = "linux", target_os = "android"))]
	pub(crate) fn popup(&mut self, doc: &mut Document, mut rows: Vec<Entry>, at: Vec2) -> bool {
		for extension in &mut self.list {
			match extension.popup(doc, rows, at) {
				Ok(()) => return true,
				Err(back) => rows = back,
			}
		}
		false
	}

	/// [`Extension::close_popup`] of every extension: whether one showed a
	/// context menu.
	#[cfg(any(target_os = "linux", target_os = "android"))]
	pub(crate) fn close_popup(&mut self, doc: &mut Document) -> bool {
		let mut closed = false;
		for extension in &mut self.list {
			closed |= extension.close_popup(doc);
		}
		closed
	}

	/// The first context menu that ended ([`Extension::popup_ended`]).
	#[cfg(any(target_os = "linux", target_os = "android"))]
	pub(crate) fn popup_ended(&mut self, doc: &mut Document) -> Option<PopupEnded> {
		let mut ended = None;
		for extension in &mut self.list {
			if let Some(end) = extension.popup_ended(doc) {
				ended.get_or_insert(end);
			}
		}
		ended
	}

	/// Where `event` goes: the first extension's that does not pass it
	/// ([`Extension::route`]).
	#[cfg(any(target_os = "linux", target_os = "android"))]
	pub(crate) fn route(&mut self, doc: &Document, event: &Event) -> Route {
		let mut route = Route::Pass;
		for extension in &mut self.list {
			let this = extension.route(doc, event);
			if route == Route::Pass {
				route = this;
			}
		}
		route
	}
}
