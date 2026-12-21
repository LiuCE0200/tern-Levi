//! SQLite on the phone (`styles/sqlite-phone.css`): a stack of full-width
//! pages over the database page, browsing and editing the data.
//!
//! ```text
//! database page   (the Structure area)  tables with row counts, views, …
//!   table page    (the Browse area)     the grid, its chips and index chip
//!     row page    (over the grid)       the record, field by field
//!       row page  (a foreign key's)     the record it points at, and so on
//! ```
//!
//! The phone shell draws Back (`‹ sample.db`) from [`phone_crumbs`] and
//! goes up through [`phone_pop`]; the SQL, plot, schema and pragmas pages
//! are [`super::phone_query`]'s and answer first. Each page draws its own
//! header (title, a line under it, at most two trailing icons) and its action
//! pill ([`crate::view::block_pill`]): ⋯ · New · **Run SQL** on the
//! database page, Find · Plot · **+ Record** on the table page, Duplicate ·
//! Filter like this · Delete on the row page (Insert on a new record's).
//!
//! Edits stay pending as on the desktop: an edited cell keeps the warn tint
//! wherever it shows ([`Tint`]), and the change capsule over the pill names
//! the last change with Undo (Revert… after 4 s) and Write ([`Edits`]).
//!
//! The desktop never shows any of it: the pages are mounted in every block
//! and hidden outside `html.tn-phone`; [`PhoneView::on`] gates the Rust side.

mod db;
mod row;
mod sheets;
mod table;

use stencil_db::sqlite::{Class, ObjectId, Value, project::BrowseSettings, query::Query};
#[cfg(native)]
use stencil_harness::{CommandError, Settle};
use stencil_i18n::tr;
use stencil_kit::grid::{CellStyle, GridEvent};
use stencil_ui::{Document, NodeId};
use stencil_window::grammar::Grammar;
pub(super) use table::follow_idx;

use super::{SqliteView, browse, structure::StructureView};
use crate::{
	session::{
		Pane,
		sqlite::{Area, MEMORY_TITLE, SqliteBlock},
	},
	settings::sqlite::SqliteSettings,
	view::{
		Tern,
		block_pill::{self, Capsule},
		phone_nav::Crumb,
		touch::{self, Haptic},
	},
};

/// A grid row's height on the phone (px).
pub const ROW_PX: f32 = 46.0;
/// How long the change capsule offers Undo before it settles on Revert…
/// (ms).
const UNDO_MS: f64 = 4000.0;
/// The pinned column's widest (px), so the rest of a row shows beside it.
const PIN_MAX: f32 = 170.0;

/// A row page pushed over the table page.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RowLevel {
	/// The grid row it shows (in the current tab's order); a new record's
	/// page shows none.
	pub row:   usize,
	/// Its title as Back names it (the first text value).
	pub title: String,
	/// It opened through a foreign key: the jump to take back on pop.
	pub jump:  Option<Jump>,
	/// A new record's page (+ Record): values wait in [`PhoneView::draft`].
	pub new:   bool,
}

/// A foreign key followed from a row page: a new Data Browser tab on the
/// referenced table, filtered to the referenced row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Jump {
	/// The tab the jump came from.
	pub from:   usize,
	/// The referenced table.
	pub table:  ObjectId,
	/// The referenced column (the filter it set).
	pub column: String,
	/// That column's filter before the jump.
	pub before: Option<String>,
}

/// One pending (unwritten) change the capsule names.
#[derive(Clone, Debug, PartialEq)]
pub struct Edit {
	/// The table it changed.
	pub table:  ObjectId,
	/// The column (empty for a whole-record change).
	pub column: String,
	/// The record's rowid (`Null` for a whole-record change).
	pub key:    Value,
	/// What the capsule says: the new value, or the change.
	pub label:  String,
}

/// The pending changes since the last write or revert, oldest first.
#[derive(Default)]
pub struct Edits {
	/// Every change (each Undo takes the last back).
	pub list: Vec<Edit>,
	/// The toasts of noted jobs, which the capsule replaces.
	quiet:    Vec<String>,
	/// Bumped by every change, so the Undo → Revert… timer of an older one
	/// leaves a newer alone.
	seq:      u32,
	/// Undo gave way to Revert… (4 s after the last change).
	revert:   bool,
	/// Write's failure: SQLite's message, the capsule red until the next
	/// change or write.
	error:    Option<String>,
	/// What the capsule last showed.
	shown:    Option<(String, String, bool, bool, Option<String>)>,
}

/// The look of cells with unwritten edits, and which they are.
#[derive(Clone, Debug, Default)]
pub struct Tint {
	/// The warn tone's tint and ink.
	pub style: CellStyle,
	/// The edited cells: table, column, rowid.
	cells:     Vec<(ObjectId, String, Value)>,
}

impl Tint {
	/// Whether `table`'s `column` of record `key` waits to be written.
	pub fn has(&self, table: &ObjectId, column: &str, key: &Value) -> bool {
		self
			.cells
			.iter()
			.any(|(t, c, k)| t == table && c == column && k == key)
	}
}

/// A new record's values (+ Record), by column; `None` takes the default.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Draft {
	/// The table it goes into.
	pub table:  ObjectId,
	/// Each column's value.
	pub values: Vec<Option<Value>>,
	/// SQLite's refusal of the last Insert, under the page's fields.
	pub error:  Option<String>,
}

/// A grid row ([`RowLevel::row`]) standing for a new record's cell in Edit
/// Cell's [`super::cell::CellRef`].
pub const DRAFT_ROW: usize = usize::MAX;

/// Block `id`'s phone pages.
pub struct PhoneView {
	/// The phone shell is on (`super::super::phone::on`), as of the last
	/// sync: the areas read it.
	pub on:         bool,
	/// The database page.
	db:             db::DbPage,
	/// The table page's header, chips, index chip and pill.
	table:          table::TablePage,
	/// The row page.
	row:            row::RowPage,
	/// Row pages over the table page, bottom first.
	pub rows:       Vec<RowLevel>,
	/// Pending changes.
	pub edits:      Edits,
	/// Edits changed since the grid last painted their tint (kept in the
	/// browse area's [`super::grid::Presentation`]).
	tint_dirty:     bool,
	/// The new record's values while its page shows.
	pub draft:      Option<Draft>,
	/// Tables whose columns before the first text one show (Columns): by
	/// default the phone pins the first text column first.
	pub lead_shown: Vec<ObjectId>,
	/// The phone sheets' state.
	sheets:         sheets::Sheets,
}

impl PhoneView {
	/// Whether the cell editor sheet holds the Edit Cell pane.
	pub const fn cell_open(&self) -> bool {
		self.sheets.cell.is_some()
	}

	/// Lands the pages' own lookups from `inbox`; whether any did.
	pub fn poll(&mut self, inbox: &mut super::Inbox) -> bool {
		self.row.poll(inbox)
	}
}

/// Mounts block `id`'s phone pages: the database page into the Structure
/// area, the table and row pages into the Browse area.
pub fn mount(
	ui: &mut Document,
	structure: &StructureView,
	browse: &browse::BrowseView,
	id: u64,
) -> PhoneView {
	let db = db::mount(ui, structure.root, id);
	ui.on_action(db.pill.root, move |doc, act: &PhoneAct| {
		let PhoneAct::RevertTimeout(seq) = *act;
		crate::view::defer(doc, move |app| {
			if let Some(view) = app
				.stage
				.registered_mut::<crate::view::sqlite::SqliteView>(id)
				&& view.phone.edits.seq == seq
			{
				view.phone.edits.revert = true;
				app.render();
			}
		});
		true
	});
	let body = browse.body(ui);
	PhoneView {
		on: false,
		db,
		table: table::mount(ui, browse.root, body, id),
		row: row::mount(ui, browse.root, id),
		rows: Vec::new(),
		edits: Edits::default(),
		tint_dirty: false,
		draft: None,
		lead_shown: Vec::new(),
		sheets: sheets::Sheets::default(),
	}
}

/// Brings the phone pages of `view` up to date (the phone shell is on).
pub fn sync(
	ui: &mut Document,
	view: &mut SqliteView,
	block: &SqliteBlock,
	settings: &SqliteSettings,
) {
	let _ = settings;
	if !view.is_open() {
		return;
	}
	match block.area {
		Area::Structure => db::sync(ui, view),
		Area::Browse => {
			table::sync(ui, view, block);
			row::sync(ui, view);
		},
		_ => {},
	}
	sync_capsule(ui, view, block);
}

/// The edited cells' look (the warn tone's tint and ink) and which they
/// are.
pub(super) fn sync_tint(ui: &Document, view: &mut SqliteView) -> bool {
	let dirty = std::mem::take(&mut view.phone.tint_dirty);
	let warn = (view.phone.on && !view.phone.edits.list.is_empty())
		.then(|| ui.node(view.root).style().computed.var_color("--warn"))
		.flatten();
	let mut look = view.browse.look.borrow_mut();
	let Some(warn) = warn else {
		return look.tint.take().is_some();
	};
	if !dirty && look.tint.as_ref().is_some_and(|t| t.style.fg == Some(warn)) {
		return false;
	}
	look.tint = Some(Tint {
		style: CellStyle { fg: Some(warn), bg: Some(warn.with_alpha(0.14)), ..CellStyle::default() },
		cells: view
			.phone
			.edits
			.list
			.iter()
			.filter(|e| !e.column.is_empty())
			.map(|e| (e.table.clone(), e.column.clone(), e.key.clone()))
			.collect(),
	});
	true
}

/// What block `id`'s database is called in Back: its file's name.
pub fn db_label(app: &Tern, id: u64) -> String {
	app.session
		.pane(id)
		.and_then(Pane::sqlite)
		.and_then(|b| b.target.path())
		.and_then(|p| p.file_name())
		.map_or_else(|| String::from(MEMORY_TITLE), |n| n.to_string_lossy().into_owned())
}

/// Whether block `id` has a database page (a data file opens on its table).
fn has_db_page(app: &Tern, id: u64) -> bool {
	app.stage
		.registered::<crate::view::sqlite::SqliteView>(id)
		.is_some_and(|v| !v.status.data_file)
}

/// The phone's levels above where SQLite block `id` is
/// ([`super::super::phone_nav`]), root first: the database page, the table
/// page, then each row page under the top one.
pub fn phone_crumbs(app: &Tern, id: u64) -> Vec<Crumb> {
	if let Some(crumbs) = super::phone_query::crumbs(app, id) {
		return crumbs;
	}
	let Some(block) = app.session.pane(id).and_then(Pane::sqlite) else {
		return Vec::new();
	};
	if block.area != Area::Browse {
		return Vec::new();
	}
	let Some(view) = app.stage.registered::<crate::view::sqlite::SqliteView>(id) else {
		return Vec::new();
	};
	let mut labels = Vec::new();
	if has_db_page(app, id) {
		labels.push(db_label(app, id));
	}
	let rows = &view.phone.rows;
	if let Some((_, under)) = rows.split_last() {
		// The table the bottom row page belongs to (before any jump).
		let base = rows
			.iter()
			.find_map(|r| r.jump.as_ref())
			.and_then(|j| view.browse.tabs.get(j.from).map(|t| t.borrow()))
			.or_else(|| view.browse.tab())
			.map_or_default(|t| t.table.name.clone());
		labels.push(base);
		labels.extend(under.iter().map(|r| r.title.clone()));
	}
	labels.into_iter().map(|label| Crumb { label }).collect()
}

/// Goes up `levels` of SQLite block `id`'s [`phone_crumbs`]: row pages
/// first (a foreign key's closes its tab), then the table page.
pub fn phone_pop(app: &mut Tern, id: u64, levels: usize) {
	if super::phone_query::pop(app, id, levels) {
		return;
	}
	let mut left = levels;
	while left > 0 {
		let Some(level) = app
			.stage
			.registered_mut::<crate::view::sqlite::SqliteView>(id)
			.and_then(|v| v.phone.rows.pop())
		else {
			break;
		};
		left -= 1;
		leave_row(app, id, &level);
	}
	if left > 0 && has_db_page(app, id) {
		super::show_area(app, id, Area::Structure);
	}
	row::restore(app, id);
	app.render();
}

/// Takes back what row page `level` opened: its new record's draft, or
/// its foreign key's tab and filter.
fn leave_row(app: &mut Tern, id: u64, level: &RowLevel) {
	if level.new
		&& let Some(view) = app
			.stage
			.registered_mut::<crate::view::sqlite::SqliteView>(id)
	{
		view.phone.draft = None;
	}
	let Some(jump) = &level.jump else {
		return;
	};
	let at = app
		.stage
		.registered::<crate::view::sqlite::SqliteView>(id)
		.map_or(0, |v| v.browse.current);
	browse::close_tab(app, id, at);
	let (table, column, before) = (jump.table.clone(), jump.column.clone(), jump.before.clone());
	app.session.update_sqlite_project(id, |p| {
		let filters = &mut p.settings_mut(&table).filters;
		match before {
			Some(text) => filters.insert(column, text),
			None => filters.remove(&column),
		};
	});
	browse::set_current(app, id, jump.from);
}

/// Pushes the table page of `table` over the database page.
pub fn open_table(app: &mut Tern, id: u64, table: &ObjectId) {
	if let Some(view) = app
		.stage
		.registered_mut::<crate::view::sqlite::SqliteView>(id)
	{
		view.phone.rows.clear();
		view.phone.draft = None;
	}
	browse::show_table(app, id, table);
	table::arrive(app, id);
}

/// Pushes the row page of grid row `row` of the current table.
pub fn open_row(app: &mut Tern, id: u64, row: usize) {
	row::push(app, id, row, None);
}

/// The filter sheet on grid column `col` (the first data column when
/// `None`).
pub fn open_filter(app: &mut Tern, id: u64, col: Option<usize>) {
	sheets::open_filter(app, id, col, None);
}

/// Scoped action emitted when the capsule's undo window expires.
#[derive(Clone, Copy)]
enum PhoneAct {
	RevertTimeout(u32),
}

/// `page` arrives as a pushed page: it slides in from the right on a
/// smooth spring (`.sqp-in`).
fn push_in(ui: &mut Document, page: NodeId) {
	ui.add_class(page, "sqp-in");
	ui.after_for(page, 600.0, move |doc| doc.remove_class(page, "sqp-in"));
}

/// A secondary press on a page's object: the long-press menu's impact.
fn lifted(app: &mut Tern) {
	touch::haptic(app, Haptic::Medium);
}

/// The grid's own events on the phone: a tap or ⏎ on a row pushes its row
/// page, a header tap steps the sort (↑ ↓ off), a long press lifts its
/// menu. Whether the event was the phone's alone.
pub fn grid_event(app: &mut Tern, id: u64, event: &GridEvent) -> bool {
	if !app
		.stage
		.registered::<crate::view::sqlite::SqliteView>(id)
		.is_some_and(|v| v.phone.on)
	{
		return false;
	}
	match *event {
		GridEvent::Activated { row, .. } | GridEvent::EditRequested { row, .. } => {
			open_row(app, id, row);
			true
		},
		GridEvent::HeaderClick { col, .. } => {
			table::header_tap(app, id, col);
			true
		},
		GridEvent::Menu { .. } => {
			lifted(app);
			false
		},
		_ => false,
	}
}

/// The phone's grid.
///
/// No row numbers or filter row, a double tap reports rather than edits
/// inline, and the first text column pinned at the
/// left (the columns before it hidden unless the table is in
/// [`PhoneView::lead_shown`]).
pub fn shape_grid(
	ui: &mut Document,
	grid: stencil_kit::GridHandle,
	query: &Query,
	meta: &browse::Meta,
	settings: &BrowseSettings,
	phone: &PhoneView,
) {
	let Some(grid) = grid.get_mut(ui) else {
		return;
	};
	grid.set_row_numbers(false);
	grid.set_extra_row(false);
	grid.set_activate(true);
	let cols = query.columns.len() + 1;
	let mut hidden = Vec::new();
	if !(settings.show_rowid && browse::columns::rowid_allowed(query)) {
		hidden.push(0);
	}
	hidden.extend(
		settings
			.hidden_columns
			.iter()
			.filter(|&(&c, &h)| h && c > 0)
			.filter_map(|(&c, _)| usize::try_from(c).ok())
			.filter(|&c| c < cols),
	);
	let pin = pinned(meta).filter(|_| !phone.lead_shown.contains(&query.table));
	match pin {
		Some(col) => {
			hidden.extend(1..col);
			grid.set_frozen(col + 1);
			if grid.width(col) > PIN_MAX {
				grid.set_width(col, PIN_MAX);
			}
		},
		None => grid.set_frozen(settings.frozen_columns.min(cols)),
	}
	hidden.sort_unstable();
	hidden.dedup();
	grid.set_hidden(&hidden);
}

/// The grid column the phone pins: the first text column (by the class an
/// edit types it as, which knows TEXT where [`browse::ColumnMeta::affinity`]
/// only tells numbers apart).
fn pinned(meta: &browse::Meta) -> Option<usize> {
	meta
		.columns
		.iter()
		.position(|c| c.edit.map_or(c.affinity, |e| Some(e.class)) == Some(Class::Text))
		.map(|i| i + 1)
}

/// Edit Cell's Apply on a new record's cell: the value waits in the draft.
/// Whether `cell` was one.
pub fn take_draft(app: &mut Tern, id: u64, cell: &super::cell::CellRef, value: &Value) -> bool {
	if cell.row != DRAFT_ROW {
		return false;
	}
	if let Some(draft) = app
		.stage
		.registered_mut::<crate::view::sqlite::SqliteView>(id)
		.and_then(|v| v.phone.draft.as_mut())
		&& let Some(slot) = draft.values.get_mut(cell.column)
	{
		*slot = Some(value.clone());
		draft.error = None;
	}
	app.render();
	true
}

/// Cells were written in `table` (pending until Write) by a job toasting
/// `done`: the capsule names the last, and each keeps the warn tint.
/// `writes` are (column, rowid, value).
pub fn noted_writes(
	view: &mut SqliteView,
	table: &ObjectId,
	writes: &[(String, Value, Value)],
	done: &str,
) {
	if !view.phone.on {
		return;
	}
	for (column, key, value) in writes {
		let label = match value {
			Value::Null => String::from("NULL"),
			Value::Blob(b) => format!("{} bytes", b.len()),
			v => v.text().chars().take(80).collect(),
		};
		view.phone.edits.list.push(Edit {
			table: table.clone(),
			column: column.clone(),
			key: key.clone(),
			label,
		});
	}
	view.phone.edits.quiet.push(done.to_owned());
	changed(view);
}

/// A whole-record change in `table` (a delete, a duplicate, an insert),
/// named `label` in the capsule.
pub fn noted_change(view: &mut SqliteView, table: &ObjectId, label: impl Into<String>) {
	if !view.phone.on {
		return;
	}
	view.phone.edits.list.push(Edit {
		table:  table.clone(),
		column: String::new(),
		key:    Value::Null,
		label:  label.into(),
	});
	changed(view);
}

/// A change was noted: Undo shows again (for 4 s), the error clears.
fn changed(view: &mut SqliteView) {
	let e = &mut view.phone.edits;
	e.seq = e.seq.wrapping_add(1);
	e.revert = false;
	e.error = None;
	view.phone.tint_dirty = true;
}

/// Block `id`'s job announced `done` landed (`failure`: SQLite's message).
///
/// Write's outcome plays its haptic and settles the capsule;
/// Undo takes the last change back. Whether its toast is the phone's to
/// leave out (the capsule shows the outcome).
pub fn landed(app: &mut Tern, id: u64, done: &str, failure: Option<&str>) -> bool {
	let Some(view) = app
		.stage
		.registered_mut::<crate::view::sqlite::SqliteView>(id)
		.filter(|v| v.phone.on)
	else {
		return false;
	};
	let edits = &mut view.phone.edits;
	let quiet = match edits.quiet.iter().position(|q| q == done) {
		Some(at) => {
			edits.quiet.remove(at);
			failure.is_none()
		},
		None => false,
	};
	let (haptic, quiet) = match (done, failure) {
		(super::WROTE, None) => {
			edits.list.clear();
			edits.error = None;
			(Some(Haptic::Success), true)
		},
		(super::WROTE, Some(message)) => {
			edits.error = Some(message.to_owned());
			edits.shown = None;
			(Some(Haptic::Error), true)
		},
		(super::REVERTED, None) => {
			edits.list.clear();
			edits.error = None;
			(Some(Haptic::Success), false)
		},
		(super::UNDID, None) => {
			edits.list.pop();
			edits.error = None;
			(None, true)
		},
		_ => (None, quiet),
	};
	view.phone.tint_dirty = true;
	if let Some(h) = haptic {
		touch::haptic(app, h);
	}
	app.render();
	quiet
}

/// The change capsule over the visible page's pill: the last change and
/// where it is, Undo (Revert… after 4 s) and Write.
fn sync_capsule(ui: &mut Document, view: &mut SqliteView, block: &SqliteBlock) {
	let id = view.id;
	let dirty = view.status.dirty && !view.status.read_only;
	// Nothing pending once the database says so; a change just noted waits
	// for its job, which marks the database dirty when it lands.
	if !dirty && view.phone.edits.error.is_none() && view.jobs.is_empty() {
		view.phone.edits.list.clear();
	}
	let writing = view.jobs.iter().any(|j| j.done == super::WROTE);
	let e = &view.phone.edits;
	let shown = (dirty || e.error.is_some()).then(|| {
		let n = e.list.len().max(1);
		let (text, sub) = match e.list.last() {
			Some(last) => {
				let place = if last.column.is_empty() {
					last.table.name.clone()
				} else {
					format!("{} · {}", last.column, last.table.name)
				};
				(format!("“{}”", last.label), format!("{place} · {n} unsaved"))
			},
			None => (tr!("sqlite.phone.unsaved_changes").into_owned(), block.name().to_owned()),
		};
		(text, sub, e.revert, writing, e.error.clone())
	});
	if shown == e.shown {
		return;
	}
	let seq = e.seq;
	let pills = [view.phone.db.pill, view.phone.table.pill, view.phone.row.pill];
	view.phone.edits.shown.clone_from(&shown);
	let Some((text, sub, revert, writing, error)) = shown else {
		for pill in pills {
			block_pill::capsule(ui, pill, None);
		}
		return;
	};
	// The quiet button says Undo for 4 s after a change, then Revert….
	if !revert {
		let owner = pills[0].root;
		ui.after_for(owner, UNDO_MS, move |doc| {
			doc.emit(owner, PhoneAct::RevertTimeout(seq));
		});
	}
	for pill in pills {
		let mut cap = Capsule::new(text.clone())
			.sub(sub.clone())
			.commit("Write", move |doc| crate::view::defer(doc, move |app| super::write(app, id)))
			.busy(writing);
		cap = if revert {
			cap.undo(tr!("sqlite.phone.revert"), move |doc| {
				crate::view::defer(doc, move |app| ask_revert(app, id));
			})
		} else {
			cap.undo(tr!("sqlite.phone.undo"), move |doc| {
				crate::view::defer(doc, move |app| super::undo(app, id));
			})
		};
		if let Some(message) = &error {
			cap = cap.error(message.clone());
		}
		block_pill::capsule(ui, pill, Some(cap));
	}
}

/// Revert… in the capsule: confirms with the exact scope, then drops every
/// unwritten change.
fn ask_revert(app: &mut Tern, id: u64) {
	let Some(view) = app.stage.registered::<crate::view::sqlite::SqliteView>(id) else {
		return;
	};
	let list = &view.phone.edits.list;
	let n = list.len().max(1);
	let mut tables: Vec<&str> = list.iter().map(|e| e.table.name.as_str()).collect();
	tables.sort_unstable();
	tables.dedup();
	let scope = match tables.as_slice() {
		[] => db_label(app, id),
		[one] => (*one).to_owned(),
		many => format!("{} tables", many.len()),
	};
	let changes = tr!("sqlite.phone.n_unsaved_changes", count = n);
	let question = tr!(
		"sqlite.phone.revert_changes_in_scope",
		changes = stencil_i18n::Arg::display(&(changes)),
		scope = stencil_i18n::Arg::display(&(scope))
	);
	let message = stencil_window::system::MessageBox {
		kind:     stencil_window::system::MessageKind::Warning,
		title:    Some(question.clone()),
		message:  question,
		detail:   Some(tr!("sqlite.phone.nothing_was_written_yet_the_database_stays").into_owned()),
		buttons:  vec![
			tr!("sqlite.phone.revert_2").into_owned(),
			tr!("sqlite.phone.cancel").into_owned(),
		],
		default:  1,
		cancel:   Some(1),
		checkbox: None,
	};
	super::message_box_then(app, message, move |app, result| {
		if matches!(result, stencil_window::system::DialogResult::Message { button: 0, .. }) {
			super::revert(app, id);
		}
	});
}

/// A `sqlite phone …` world command: the phone pages' gestures, spelled.
#[derive(Clone, Debug, PartialEq, Eq, Grammar)]
pub enum Script {
	/// Pushes a table's page, as a tap on its row does.
	#[op("sqlite phone table {name}")]
	Table(String),
	/// Pushes the row page of a grid row (from 1), as a tap on it does.
	#[op("sqlite phone row {row}")]
	Row(usize),
	/// Reveals a table row's swipe actions (Export, Drop), as a finger does.
	#[op("sqlite phone swipe {name}")]
	Swipe(String),
	/// Opens an object's long-press menu on the database page.
	#[op("sqlite phone menu {name}")]
	Menu(String),
	/// Opens a column header's long-press menu on the table page.
	#[op("sqlite phone column {name}")]
	Column(String),
	/// Opens the cell editor sheet on a field of the row page.
	#[op("sqlite phone cell {name}")]
	Cell(String),
	/// Writes a value into a field of the row page (pending until Write),
	/// as the cell editor's Apply does.
	#[op("sqlite phone set {name} {value}")]
	Set {
		/// The column.
		name:  String,
		/// Its new text.
		value: String,
	},
	/// Opens the filter sheet on a column.
	#[op("sqlite phone filter {name}")]
	Filter(String),
	/// Goes up one page, as Back does.
	#[op("sqlite phone back")]
	Back,
}

impl Script {
	/// Runs it on block `id`.
	#[cfg(native)]
	pub fn run(&self, app: &mut Tern, id: u64) -> Result<Settle<Tern>, CommandError> {
		let fail = |m: String| Err(CommandError::Failed(m));
		match self {
			Self::Table(name) => {
				let table = app
					.stage
					.registered::<crate::view::sqlite::SqliteView>(id)
					.and_then(|v| v.schema.browsables().into_iter().find(|t| t.name == *name));
				let Some(table) = table else {
					return fail(tr!(
						"sqlite.phone.no_table_or_view_name",
						name = stencil_i18n::Arg::display(&(name))
					));
				};
				open_table(app, id, &table);
			},
			Self::Row(n) => open_row(app, id, n.saturating_sub(1)),
			Self::Swipe(name) => {
				if !db::reveal(app, id, name) {
					return fail(tr!(
						"sqlite.phone.no_table_row_name",
						name = stencil_i18n::Arg::display(&(name))
					));
				}
			},
			Self::Menu(name) => {
				if !db::menu_of(app, id, name) {
					return fail(tr!(
						"sqlite.phone.no_object_name",
						name = stencil_i18n::Arg::display(&(name))
					));
				}
			},
			Self::Column(name) => {
				if !table::column_menu(app, id, name) {
					return fail(tr!(
						"sqlite.phone.no_column_name",
						name = stencil_i18n::Arg::display(&(name))
					));
				}
			},
			Self::Cell(name) => {
				if !row::edit_field(app, id, name) {
					return fail(tr!(
						"sqlite.phone.no_field_name",
						name = stencil_i18n::Arg::display(&(name))
					));
				}
			},
			Self::Set { name, value } => {
				if !row::set_field(app, id, name, value) {
					return fail(tr!(
						"sqlite.phone.no_field_name",
						name = stencil_i18n::Arg::display(&(name))
					));
				}
			},
			Self::Filter(name) => {
				let col = app
					.stage
					.registered::<crate::view::sqlite::SqliteView>(id)
					.and_then(|v| v.browse.tab())
					.and_then(|t| t.meta.columns.iter().position(|c| c.name == *name))
					.map(|i| i + 1);
				if col.is_none() {
					return fail(tr!(
						"sqlite.phone.no_column_name",
						name = stencil_i18n::Arg::display(&(name))
					));
				}
				open_filter(app, id, col);
			},
			Self::Back => phone_pop(app, id, 1),
		}
		app.render();
		Ok(Settle::Until { done: super::settled, then: super::world::SETTLE_MS })
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	fn meta(affinities: &[Option<Class>]) -> browse::Meta {
		browse::Meta {
			columns: affinities
				.iter()
				.map(|&affinity| browse::ColumnMeta { affinity, ..Default::default() })
				.collect(),
			..Default::default()
		}
	}

	#[test]
	fn the_first_text_column_is_pinned() {
		let m = meta(&[Some(Class::Integer), Some(Class::Integer), Some(Class::Text)]);
		assert_eq!(pinned(&m), Some(3), "grid columns count the rowid first");
		assert_eq!(pinned(&meta(&[Some(Class::Integer)])), None);
	}

	#[test]
	fn phone_commands_print_back_as_they_parse() {
		for line in [
			"sqlite phone table tracks",
			"sqlite phone row 3",
			"sqlite phone swipe invoices",
			"sqlite phone column milliseconds",
			"sqlite phone set name \"Salt Drift (Live)\"",
			"sqlite phone filter album_id",
			"sqlite phone back",
		] {
			let script: Script = line.parse().unwrap_or_else(|e| panic!("{line}: {e}"));
			assert_eq!(script.to_string(), line, "{line}");
		}
	}
}
