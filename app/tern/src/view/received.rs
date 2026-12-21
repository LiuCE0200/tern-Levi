//! Pictures another app shared with Tern: Tern in the share sheet of
//! Photos, a screenshot or Files (iOS's share extension, Android's
//! `ACTION_SEND`).
//!
//! The system hands over copies
//! ([`SystemEvent::Received`](stencil_window::system::SystemEvent::Received)) and
//! Tern asks which chat they go to ([`received`]): every pane whose program
//! takes attachments ([`super::surface::attaches`]), by session, the chat on
//! screen first and ticked. The phone shell asks in a [`phone_sheet`] of
//! switcher rows; a wider window (an iPad) in a dialog over the same list,
//! ↑ ↓ and ↵ choosing. Choosing shows that chat and attaches the pictures to
//! its prompt as + › Photo Library would ([`super::attach::shared`]).
//!
//! Tern launched for the share lists nothing until its hosts connect: the
//! list fills in as their sessions arrive, saying meanwhile
//! which host it waits for. Cancel drops the pictures; their copies stay
//! where the system put them, which a share a day later clears. Another
//! share while the chooser shows joins the pictures waiting.
//!
//! On iOS the share extension brings Tern forward by opening
//! [`SHARE_URL`], which asks for nothing more ([`open_url`]): its pictures
//! arrive as their own event.

use std::path::PathBuf;

use stencil_i18n::tr;
use stencil_kit::{DialogHandle, Listbox, ListboxAction, ListboxHandle, ListboxQuery, ListboxRow};
use stencil_ui::{Document, EventKind, NodeId, ui};

use super::{
	Tern,
	deck::{self, Card, Deck},
	phone,
	phone_sheet::{self, Detent, Dismiss, Spec},
	phone_switch,
	reactive::{self, Change, Phase, Reaction},
};
use crate::session::{Session, hosts::host_of};

const RECEIVED: stencil_ui::Sheet = stencil_ui::sheet!("../../styles/received.css");

pub(in crate::view) fn install(app: &mut Tern) {
	reactive::install::<Received>(&mut app.ui, app.stage.root(), ());
}

impl Reaction for Received {
	type Props = ();

	const PHASE: Phase = Phase::Effects;
	const SCREENS: bool = true;

	fn react(app: &mut Tern, _: NodeId, _: &(), _: Change) {
		let Some(chooser) = &app.received.chooser else {
			return;
		};
		let chats = chats(&app.session);
		let waiting = chats.is_empty().then(|| match app.session.arriving() {
			Some(host) => tr!("stage.received.connecting_to", host = &host.name),
			None => tr!("stage.received.no_chats").into_owned(),
		});
		let headed = chats.iter().any(|c| c.space != chats[0].space);
		match chooser {
			Chooser::Sheet(page) => sheet(&mut app.ui, *page, &chats, headed, waiting.as_deref()),
			Chooser::Dialog(dialog, list) => {
				dialog_rows(&mut app.ui, dialog.body, *list, chats, headed, waiting.as_deref());
			},
		}
	}
}

/// What Tern's iOS share extension opens to bring Tern forward once it
/// saved the pictures for it.
pub const SHARE_URL: &str = "tern://share";

/// Shared pictures waiting for a chat, and the chooser asking for one (a
/// field of the app).
#[derive(Default)]
pub struct Received {
	/// The pictures, in the order they were shared.
	files:   Vec<PathBuf>,
	/// The chooser on screen.
	chooser: Option<Chooser>,
	/// Choosers opened so far: a chooser's close drops the pictures only
	/// while it is the latest (another share reopens it).
	opened:  u64,
}

/// The chooser's native surface. The listbox owns its selection and rows.
enum Chooser {
	/// The phone sheet's page.
	Sheet(NodeId),
	/// The dialog and its keyboard-navigable list.
	Dialog(DialogHandle, ListboxHandle),
}

/// A chat the pictures can go to.
struct Chat {
	/// The session's stable identity, independent of its heading.
	space:   u64,
	/// Its pane.
	pane:    u64,
	/// Its program's icon.
	card:    Card,
	/// What it is called.
	title:   String,
	/// Where it works.
	place:   String,
	/// Its session's name (and host's, while several hosts have sessions).
	session: String,
	/// It is on screen.
	on:      bool,
}

/// Another app shared `paths` with Tern: asks which chat they go to.
pub fn received(app: &mut Tern, paths: &[PathBuf]) {
	if paths.is_empty() {
		return;
	}
	tracing::info!(files = paths.len(), "pictures shared with Tern");
	app.received.files.extend_from_slice(paths);
	// A phone client takes the shell its width calls for first, which no
	// render may have applied yet (Tern launched for the share).
	if phone::client(app) {
		phone::apply(app);
	}
	app.received.opened += 1;
	let opened = app.received.opened;
	dismiss(app);
	let (title, sub) = heading(&app.received.files);
	if phone::on(app) {
		let spec = Spec::new(title)
			.sub(sub)
			.dismiss(Dismiss::Cancel)
			.at(Detent::Medium)
			.class("rc-sheet")
			.on_close(move |app| dropped(app, opened));
		phone_sheet::open(app, spec, |app, parts| {
			app.ui
				.on_action(parts.page, move |doc, &Choose(pane): &Choose| {
					super::defer(doc, move |app| choose(app, opened, pane));
					true
				});
			app.received.chooser = Some(Chooser::Sheet(parts.page));
		});
	} else {
		let body = app.ui.body();
		let dialog = stencil_kit::Dialog::new(title)
			.subtitle(sub)
			.dismiss_on_backdrop()
			.on_close(move |doc| crate::view::defer(doc, move |app| dropped(app, opened)))
			.open(&mut app.ui, body);
		app.ui.add_class(dialog.card, "rc-dialog");
		app.ui
			.attach_component_sheets(dialog.body, "tn-received", &[RECEIVED]);
		let list = Listbox::new(Vec::new())
			.class("rc-list")
			.initial_selection(true)
			.virtual_rows(false)
			.mount(&mut app.ui, dialog.body);
		app.ui
			.attach_component_sheets(list.root, "tn-received-list", &[
				stencil_kit::LISTBOX_SHEET,
				RECEIVED,
			]);
		app.ui.on(dialog.card, EventKind::KeyDown, move |doc, ev| {
			if doc.attr(list.root, "hidden").is_none() && list.key(doc, ev, ListboxQuery::Empty) {
				ev.prevent();
			}
		});
		app.ui
			.on_action(list.root, move |doc, action: &ListboxAction| {
				if let ListboxAction::Activate(i, _) = *action
					&& let Some(&pane) = doc
						.state::<Destinations>(list.root)
						.and_then(|d| d.0.get(i))
				{
					super::defer(doc, move |app| choose(app, opened, pane));
				}
				true
			});
		app.received.chooser = Some(Chooser::Dialog(dialog, list));
	}
	app.render();
}

/// Whether `url` is [`SHARE_URL`]: the pictures it stands for arrive as
/// [`received`]'s event, so it asks for nothing.
pub fn open_url(url: &str) -> bool {
	url == SHARE_URL
}

/// The chooser's title and the line under it: one picture's name, else how
/// many.
fn heading(files: &[PathBuf]) -> (String, String) {
	let sub = if let [one] = files {
		super::upload::name_of(one)
	} else {
		tr!("stage.received.pictures", count = files.len())
	};
	(tr!("stage.received.attach_to_a_chat").into_owned(), sub)
}

/// Every chat that takes attachments, by session (the one on screen first,
/// then the switcher's order), each session's in its tabs' order with the
/// chat on screen leading.
fn chats(s: &Session) -> Vec<Chat> {
	let focus = s.focus_id();
	let front = focus.and_then(|id| s.pane_tab(id)).map(|t| t.space);
	let mut spaces: Vec<_> = s.spaces.iter().collect();
	spaces.sort_by_key(|space| Some(space.id) != front);
	let hosts = spaces
		.first()
		.is_some_and(|first| spaces.iter().any(|sp| host_of(sp.id) != host_of(first.id)));
	let mut chats = Vec::new();
	for space in spaces {
		let session = match s.host(host_of(space.id)).filter(|_| hosts) {
			Some(host) => {
				tr!("stage.received.session_on_host", session = &space.name, host = &host.name)
			},
			None => space.name.clone(),
		};
		for tab in s.tabs.iter().filter(|t| t.space == space.id) {
			for id in tab.root.leaves() {
				let Some(p) = s.pane(id).filter(|p| super::surface::attaches(p)) else {
					continue;
				};
				chats.push(Chat {
					space:   space.id,
					pane:    id,
					card:    Card { mark: None, ..Card::of(s, p) },
					title:   p.label(),
					place:   s.place(p).label,
					session: session.clone(),
					on:      focus == Some(id),
				});
			}
		}
	}
	// Its session is first: leading the list, the chat on screen leads it.
	if let Some(at) = chats.iter().position(|c| c.on) {
		let on = chats.remove(at);
		chats.insert(0, on);
	}
	chats
}

struct Choose(u64);

fn sheet(ui: &mut Document, page: NodeId, chats: &[Chat], headed: bool, waiting: Option<&str>) {
	let groups = chats.chunk_by(|a, b| a.space == b.space);
	ui!(retain ui, page =>
		<div>
			if let Some(text) = waiting { <p class="pw-none">{text}</p> }
			for group in groups, key = group[0].space {
				<div>
					if headed { <h3 class="ps-section">{&group[0].session}</h3> }
					{|doc, parent| chat_group(doc, parent, group)}
				</div>
			}
		</div>
	);
}

fn chat_group(ui: &mut Document, parent: NodeId, chats: &[Chat]) -> NodeId {
	let group = ui!(retain ui, parent =>
		<div class="ps-group" role="group" aria-label={chats[0].session.as_str()}/>
	);
	ui.reconcile_children(
		group,
		chats.iter().map(|c| (group, c.pane, c)),
		|doc, parent, &pane, chat| {
			let deck = Deck { cards: vec![chat.card], ..Deck::default() };
			let row = phone_switch::item(doc, parent, &deck, &chat.title, &chat.place, chat.on, false);
			doc.on(row, EventKind::Click, move |doc, ev| {
				doc.emit(ev.current, Choose(pane));
			});
			row
		},
		|doc, row, _, chat| {
			let deck = Deck { cards: vec![chat.card], ..Deck::default() };
			phone_switch::patch_item(doc, row, &deck, &chat.title, &chat.place, chat.on, false);
		},
	);
	group
}

/// The listbox activates a source index, not a row's position on screen.
struct Destinations(Vec<u64>);

fn dialog_rows(
	ui: &mut Document,
	body: NodeId,
	list: ListboxHandle,
	chats: Vec<Chat>,
	headed: bool,
	waiting: Option<&str>,
) {
	ui!(retain ui, body => <p class="rc-none" hidden={waiting.is_none()}>{waiting}</p>);
	ui.set_attr(list.root, "hidden", chats.is_empty());
	let mut destinations = ui
		.state_mut::<Destinations>(list.root)
		.map(|d| std::mem::take(&mut d.0))
		.unwrap_or_default();
	destinations.clear();
	let mut chats = chats;
	let rows = chats
		.iter_mut()
		.map(|c| {
			destinations.push(c.pane);
			ListboxRow {
				group: if headed {
					std::mem::take(&mut c.session)
				} else {
					String::new()
				},
				label: std::mem::take(&mut c.title),
				detail: std::mem::take(&mut c.place),
				selected: c.on,
				key: Some(c.pane),
				..ListboxRow::default()
			}
		})
		.collect();
	list.set_rows(ui, rows, "");
	for (index, row) in list.shown_nodes(ui) {
		if let Some(lead) = ui.children(row).first().copied() {
			ui.remove_attr(lead, "hidden");
			let deck = Deck { cards: vec![chats[index].card], ..Deck::default() };
			ui!(patch ui, lead => <span class="ck-ic">{deck::IconStack(&deck)}</span>);
		}
	}
	ui.set_state(list.root, Destinations(destinations));
}

/// Shows the chat in pane `pane` and attaches the pictures to its prompt.
fn choose(app: &mut Tern, opened: u64, pane: u64) {
	if opened != app.received.opened
		|| app.received.chooser.is_none()
		|| !app.session.pane(pane).is_some_and(super::surface::attaches)
	{
		return;
	}
	let files = std::mem::take(&mut app.received.files);
	dismiss(app);
	tracing::debug!(pane, files = files.len(), "shared pictures go to a chat");
	app.session.focus(pane);
	app.render();
	super::attach::shared(app, pane, &files);
}

/// Closes the chooser on screen, if any.
fn dismiss(app: &mut Tern) {
	match app.received.chooser.take() {
		Some(Chooser::Sheet(_)) => phone_sheet::close(app),
		Some(Chooser::Dialog(dialog, _)) => dialog.close(&mut app.ui),
		None => {},
	}
}

/// Chooser `opened` was dismissed (Cancel, Esc, the scrim): the pictures go
/// with it, unless a later share reopened it.
fn dropped(app: &mut Tern, opened: u64) {
	if app.received.opened == opened {
		app.received.files.clear();
		app.received.chooser = None;
	}
}
