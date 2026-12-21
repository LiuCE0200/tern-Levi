//! Writing cells (DB4S `SqliteTableModel::setTypedData`, the editor
//! delegate and `ExtendedTableWidget`'s edit actions).
//!
//! Every write goes through [`write_cell`] (or [`write_many`]): the value
//! shows in the grid at once, then the connection runs
//! [`stencil_db::sqlite::conn::Conn::update_record`] (an undo point each, so
//! ⌘Z takes edits back one by one); the refetch after the job puts the
//! database's truth back (a refused edit returns to the old value, with
//! SQLite's message in a toast). Text is typed by the column's affinity
//! ([`stencil_db::sqlite::conn::coerce_edit`]): numbers in integer and real
//! columns, `0` for an emptied integer primary key; blobs and `NULL`
//! are written as they are.
//!
//! The inline editor gets a list under it: a foreign-key column's values
//! (`SELECT col FROM target [UNION SELECT NULL]`), or, below the
//! completion threshold, the column's distinct non-empty values filtered
//! by what is typed; ↑↓ pick, ⏎ commits.

use stencil_db::sqlite::{
	Value,
	conn::coerce_edit,
	filter::CellFilter,
	ident,
	ops::{Op, Reply, Ticket},
	query::rowid_value,
};
use stencil_i18n::tr;
use stencil_kit::{
	MenuItem, ToastLevel,
	grid::{EditStart, Grid, Pos},
};
use stencil_ui::{Document, DragData, EventKind, Key, NodeId, RetainedComponent, Tag, ui};

use super::{Tab, clipboard, model::RowCount, tab, with_current};
use crate::view::Tern;

/// What the open inline editor lists under it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ListKind {
	/// A foreign key's values (a dropdown: every value).
	Foreign,
	/// The column's values (a completer: those matching the text).
	Complete,
}

/// The inline editor's extras.
pub struct Editing {
	/// The cell.
	pub pos:     Pos,
	/// The editor's text field.
	input:       NodeId,
	/// The box under it.
	slot:        NodeId,
	/// Mounted `EditList` node inside `slot`.
	list:        Option<NodeId>,
	/// The list's kind.
	kind:        ListKind,
	/// The values, once loaded (`None` is `NULL`).
	values:      Vec<Option<String>>,
	/// Their query.
	pending:     Option<Ticket>,
	/// The values the list shows now (indices into `values`).
	shown:       Vec<usize>,
	/// The highlighted row of `shown`.
	highlighted: Option<usize>,
}

impl Editing {
	/// The values the list shows (`state`).
	pub fn choices(&self) -> Vec<String> {
		self
			.shown
			.iter()
			.map(|&i| {
				self.values[i]
					.clone()
					.unwrap_or_else(|| String::from("NULL"))
			})
			.collect()
	}
}

/// Reads grid cells for a copy (the rowid column is grid column 0).
pub struct CopySource<'a> {
	/// The tab.
	pub tab:     &'a Tab,
	/// How cells read.
	pub display: &'a super::Display,
	/// Settings colors: regular, NULL, binary, formatted.
	pub colors:  &'a [Option<stencil_kit::grid::CellStyle>; 4],
	/// The Data Browser font: family (empty: monospace) and size (pt).
	pub font:    (&'a str, u8),
}

impl clipboard::Source for CopySource<'_> {
	fn name(&self, col: usize) -> std::borrow::Cow<'_, str> {
		match self.tab.meta.column(col) {
			Some(c) => std::borrow::Cow::Borrowed(c.name.as_str()),
			None => std::borrow::Cow::Owned(self.tab.query.rowid_header()),
		}
	}

	fn value(&self, row: usize, col: usize) -> Option<&Value> {
		if col == 0 {
			self.tab.model.lead(row, 0)
		} else {
			self.tab.model.value(row, col - 1)
		}
	}

	fn is_binary(&self, value: &Value) -> bool {
		let encoding = self.tab.model.source().and_then(|s| s.encoding);
		stencil_db::sqlite::data::value_is_binary(value, encoding)
	}

	/// The cell's settings and format look over the browse font; numbers
	/// right-align as the grid shows them.
	fn style(&self, row: usize, col: usize) -> Option<stencil_kit::grid::CellStyle> {
		use stencil_kit::grid::{Align, CellKind};
		let (kind, style) = if col == 0 {
			(CellKind::Number, None)
		} else {
			let look = super::Look {
				model:   &self.tab.model,
				query:   &self.tab.query,
				meta:    &self.tab.meta,
				styles:  &self.tab.styles,
				display: self.display,
				colors:  self.colors,
			};
			let cell = look.cell(row, col);
			(cell.kind, cell.style)
		};
		let mut style = style.unwrap_or_default();
		if style.family.is_none() {
			let family = if self.font.0.trim().is_empty() {
				"monospace"
			} else {
				self.font.0
			};
			style.family = Some(std::sync::Arc::from(family));
		}
		if style.size.is_none() {
			style.size = Some(super::font_px(self.font.1));
		}
		if style.align.is_none() && kind == CellKind::Number {
			style.align = Some(Align::Right);
		}
		Some(style)
	}
}

/// Opens the inline editor on `p` (typing `text` into it when given);
/// binary and long cells open Edit Cell instead.
pub fn start(app: &mut Tern, id: u64, p: Pos, text: Option<&str>) {
	let started = with_current(app, id, |grid, ui, model| grid.edit(ui, model, p, text));
	match started {
		Some(EditStart::Opened { input, slot }) => opened(app, id, p.row, p.col, input, slot),
		Some(EditStart::Custom) => super::open_cell(app, id, p.row, p.col),
		Some(EditStart::Denied) => denied(app, id, p.row, p.col),
		None => {},
	}
}

/// Commits the open inline editor.
pub fn commit_open(app: &mut Tern, id: u64) {
	let committed = with_current(app, id, |grid, ui, _| grid.commit(ui)).flatten();
	closed(app, id);
	if let Some((p, text)) = committed {
		commit(app, id, p.row, p.col, &text);
	}
}

/// Why cell (`row`, `col`) can't be edited, in a toast.
pub fn denied(app: &mut Tern, id: u64, row: usize, col: usize) {
	let Some(view) = app.stage.registered::<crate::view::sqlite::SqliteView>(id) else {
		return;
	};
	let Some(tab) = view.browse.tab() else {
		return;
	};
	let reason = if !view.writable() {
		tr!("sqlite.browse_edit.the_database_is_open_read_only")
	} else if col == 0 {
		tr!("sqlite.browse_edit.the_rowid_column_identifies_the_row_it")
	} else if tab.meta.is_view && !tab.meta.editable {
		tr!("sqlite.browse_edit.views_are_read_only_until_editing_is")
	} else if !tab.meta.editable {
		tr!("sqlite.browse_edit.this_table_can_t_be_edited")
	} else if tab.model.count() == RowCount::Unknown {
		tr!("sqlite.browse_edit.the_rows_are_still_being_counted")
	} else if tab.meta.column(col).is_some_and(|c| c.generated) {
		tr!("sqlite.browse_edit.generated_columns_are_computed_by_sqlite")
	} else if tab
		.meta
		.column(col)
		.is_some_and(|c| tab.query.formats.contains_key(&c.name))
	{
		tr!("sqlite.browse_edit.the_column_shows_through_a_display_format")
	} else if tab.model.row(row).is_none() {
		tr!("sqlite.browse_edit.the_row_is_still_loading")
	} else {
		tr!("sqlite.browse_edit.this_cell_can_t_be_edited")
	};
	stencil_kit::toast_level(
		&mut app.ui,
		ToastLevel::Info,
		&tr!("sqlite.browse_edit.read_only_cell"),
		&reason,
	);
}

/// The inline editor opened on (`row`, `col`): loads its list (foreign
/// values or completions) and wires its keys once.
pub fn opened(app: &mut Tern, id: u64, row: usize, col: usize, input: NodeId, slot: NodeId) {
	let Some(view) = app
		.stage
		.registered_mut::<crate::view::sqlite::SqliteView>(id)
	else {
		return;
	};
	let threshold = view.browse.threshold;
	let Some(tab) = view.browse.tab() else {
		return;
	};
	let Some(meta) = tab.meta.column(col).cloned() else {
		return;
	};
	let table = tab.table.clone();
	let rows = tab.model.rows();
	drop(tab);
	let (kind, sql) = match &meta.fk {
		Some((target, column)) => {
			let mut sql = format!("SELECT {} FROM {}", ident::quote(column), target.qualified());
			if !meta.not_null {
				sql.push_str(" UNION SELECT NULL");
			}
			(ListKind::Foreign, Some(sql))
		},
		None if rows <= threshold => {
			let c = ident::quote(&meta.name);
			(
				ListKind::Complete,
				Some(format!(
					"SELECT DISTINCT {c} FROM {} WHERE {c} IS NOT NULL AND CAST({c} AS TEXT) <> '' \
					 ORDER BY 1",
					table.qualified()
				)),
			)
		},
		None => (ListKind::Complete, None),
	};
	let pending = match (sql, view.db.as_ref()) {
		(Some(sql), Some(db)) => Some(db.submit(Op::Rows { sql, limit: None, readonly: false })),
		_ => None,
	};
	view.browse.editing = Some(Editing {
		pos: Pos::new(row, col),
		input,
		slot,
		list: None,
		kind,
		values: Vec::new(),
		pending,
		shown: Vec::new(),
		highlighted: None,
	});
	if app.ui.state::<EditListNav>(input).is_none() {
		app.ui.set_state(input, EditListNav::default());
		app.ui.on(input, EventKind::Input, move |doc, _| {
			crate::view::defer(doc, move |app| refilter(app, id));
		});
		app.ui.on(input, EventKind::KeyDown, move |doc, ev| {
			let key = ev.key;
			if !matches!(key, Some(Key::Down | Key::Up)) {
				return;
			}
			let nav = doc.state::<EditListNav>(input).copied().unwrap_or_default();
			let consumes = match key {
				Some(Key::Down) => nav.non_empty,
				Some(Key::Up) => nav.non_empty && nav.highlighted,
				_ => false,
			};
			if !consumes {
				return;
			}
			ev.prevent();
			ev.stop();
			crate::view::defer(doc, move |app| list_key_at(app, id, key));
		});
	}
}

#[derive(Clone, Copy, Default)]
struct EditListNav {
	non_empty:   bool,
	highlighted: bool,
}

/// The inline editor closed.
pub fn closed(app: &mut Tern, id: u64) {
	if let Some(view) = app
		.stage
		.registered_mut::<crate::view::sqlite::SqliteView>(id)
	{
		if let Some(editing) = view.browse.editing.take() {
			app.ui.set_state(editing.input, EditListNav::default());
		}
	}
}

/// Takes the editor list's values when they land; whether they did.
pub fn poll(app: &mut Tern, id: u64) -> bool {
	let Some(view) = app
		.stage
		.registered_mut::<crate::view::sqlite::SqliteView>(id)
	else {
		return false;
	};
	let Some(editing) = view.browse.editing.as_mut() else {
		return false;
	};
	let Some(reply) = view.inbox.take(&mut editing.pending) else {
		return false;
	};
	editing.values = match reply {
		Reply::Rows(Ok(rows)) => rows
			.rows
			.into_iter()
			.map(|r| {
				r.into_iter()
					.next()
					.filter(|v| !v.is_null())
					.map(|v| v.text().into_owned())
			})
			.collect(),
		_ => Vec::new(),
	};
	refilter(app, id);
	true
}

/// Re-lists the editor's values for what is typed.
fn refilter(app: &mut Tern, id: u64) {
	let Tern { ui, stage, .. } = app;
	let Some(editing) = stage
		.registered_mut::<crate::view::sqlite::SqliteView>(id)
		.and_then(|v| v.browse.editing.as_mut())
	else {
		return;
	};
	let typed = ui.input_value(editing.input);
	editing.shown.clear();
	match editing.kind {
		ListKind::Foreign => editing.shown.extend(0..editing.values.len()),
		ListKind::Complete => {
			// Like a combo: an exact match offers alternatives, otherwise
			// prefer prefixes and keep the query order within both groups.
			let candidates = editing
				.values
				.iter()
				.enumerate()
				.map(|(i, v)| (i, v.as_deref().unwrap_or_default()));
			let needle = typed.trim();
			let lower = (!needle.is_ascii()).then(|| needle.to_lowercase());
			let needle = lower.as_deref().unwrap_or(needle).as_bytes();
			let mut all = needle.is_empty();
			let mut infixes = Vec::new();
			if !all {
				for (i, value) in candidates.clone() {
					let lower = (!value.is_ascii()).then(|| value.to_lowercase());
					let value = lower.as_deref().unwrap_or(value).as_bytes();
					if value.eq_ignore_ascii_case(needle) {
						all = true;
						break;
					}
					if editing.shown.len() == 50 {
						continue;
					}
					match value
						.windows(needle.len())
						.position(|s| s.eq_ignore_ascii_case(needle))
					{
						Some(0) => editing.shown.push(i),
						Some(_) if infixes.len() < 50 => infixes.push(i),
						_ => {},
					}
				}
			}
			if all {
				editing.shown.clear();
				editing.shown.extend(
					candidates
						.filter_map(|(i, value)| (value != typed).then_some(i))
						.take(50),
				);
			} else {
				editing
					.shown
					.extend(infixes.into_iter().take(50 - editing.shown.len()));
			}
		},
	}
	editing.highlighted = match editing.kind {
		ListKind::Foreign => editing
			.shown
			.iter()
			.position(|&i| editing.values[i].as_deref() == Some(typed)),
		ListKind::Complete => None,
	};
	render_list(ui, editing, id);
}

#[derive(Clone, Default)]
struct EditListProps {
	label:       String,
	highlighted: Option<usize>,
	items:       Vec<Option<String>>,
}

#[derive(Clone)]
struct EditPick(Option<String>);

struct EditList;

impl RetainedComponent for EditList {
	type Action = std::convert::Infallible;
	type Props<'a> = EditListProps;
	type State = EditListProps;

	fn mount(doc: &mut Document, parent: NodeId, props: Self::Props<'_>) -> (NodeId, Self::State) {
		let root = doc.create(Tag::Div);
		doc.add_class(root, "sq-br-list");
		doc.set_attr(root, "role", "listbox");
		doc.append(parent, root);
		(root, props)
	}

	fn patch(_doc: &mut Document, _root: NodeId, state: &mut Self::State, props: Self::Props<'_>) {
		*state = props;
	}

	fn render(doc: &mut Document, root: NodeId, p: &mut Self::State) {
		let label = p.label.clone();
		let highlighted = p.highlighted;
		ui!(patch doc, root =>
			<div class="sq-br-list" role="listbox" aria-label={label}>
				for (n, (is_null, text, chosen)) in p.items.iter().enumerate().map(|(n, value)| (n, (value.is_none(), value.clone().unwrap_or_else(|| String::from("NULL")), value.clone()))), key = n {
					<div class="sq-br-opt"
						class:null={is_null}
						class:on={highlighted == Some(n)}
						role="option"
						aria-selected={if highlighted == Some(n) { "true" } else { "false" }}
						on:pointerdown={move |doc, ev| {
							ev.prevent();
							doc.emit(ev.current, EditPick(chosen.clone()));
						}}>{text}</div>
				}
			</div>
		);
	}
}

/// Draws the editor's list into its slot.
fn render_list(ui: &mut Document, editing: &mut Editing, id: u64) {
	ui.set_state(editing.input, EditListNav {
		non_empty:   !editing.shown.is_empty(),
		highlighted: editing.highlighted.is_some(),
	});
	if editing.shown.is_empty() {
		if let Some(node) = editing.list.take() {
			ui.remove(node);
		}
		return;
	}
	let label = match editing.kind {
		ListKind::Foreign => tr!("sqlite.browse_edit.referenced_values"),
		ListKind::Complete => tr!("sqlite.browse_edit.values_in_this_column"),
	}
	.into_owned();
	let items: Vec<Option<String>> = editing
		.shown
		.iter()
		.map(|&i| editing.values[i].clone())
		.collect();
	let props = EditListProps { label, highlighted: editing.highlighted, items };
	if let Some(list) = editing.list
		&& ui.contains(list)
	{
		ui.patch_component::<EditList>(list, props);
	} else {
		let list = ui.mount_component::<EditList>(editing.slot, props);
		ui.on_action(list, move |doc, act: &EditPick| {
			let picked = act.0.clone();
			crate::view::defer(doc, move |app| choose(app, id, picked));
			true
		});
		editing.list = Some(list);
	}
}

/// ↑↓ in the editor move through its list, putting the value in the
/// field (⏎ then commits it, as the grid's editor does).
fn list_key_at(app: &mut Tern, id: u64, key: Option<Key>) {
	let Tern { ui, stage, .. } = app;
	let Some(editing) = stage
		.registered_mut::<crate::view::sqlite::SqliteView>(id)
		.and_then(|v| v.browse.editing.as_mut())
	else {
		return;
	};
	if editing.shown.is_empty() {
		return;
	}
	let last = editing.shown.len() - 1;
	let next = match key {
		Some(Key::Down) => editing.highlighted.map_or_default(|h| (h + 1).min(last)),
		Some(Key::Up) if let Some(h) = editing.highlighted => h.saturating_sub(1),
		_ => return,
	};
	editing.highlighted = Some(next);
	let text = editing.values[editing.shown[next]]
		.clone()
		.unwrap_or_default();
	ui.set_input_value(editing.input, &text);
	render_list(ui, editing, id);
}

/// A click on a listed value: it is written (a foreign key's `NULL` too).
fn choose(app: &mut Tern, id: u64, value: Option<String>) {
	let Some(pos) = app
		.stage
		.registered::<crate::view::sqlite::SqliteView>(id)
		.and_then(|v| v.browse.editing.as_ref())
		.map(|e| e.pos)
	else {
		return;
	};
	with_current(app, id, |grid, ui, _| {
		grid.cancel(ui);
	});
	closed(app, id);
	match value {
		Some(text) => commit(app, id, pos.row, pos.col, &text),
		None => {
			if let Some(rowid) = rowid_of(app, id, pos.row) {
				write_cell(app, id, pos.row, pos.col, &rowid, Value::Null);
			}
		},
	}
	app.render();
}

/// Row `row`'s identity in block `id`'s current tab, when loaded.
fn rowid_of(app: &Tern, id: u64, row: usize) -> Option<Value> {
	app.stage
		.registered::<crate::view::sqlite::SqliteView>(id)
		.and_then(tab)
		.and_then(|t| t.model.lead(row, 0).cloned())
}

/// Whether block `id`'s current tab takes writes now: the connection, the
/// relation, its rows counted. A commit or a drop asks at the moment it
/// lands, whatever the grid decided when it began.
fn can_write(app: &Tern, id: u64) -> bool {
	app.stage
		.registered::<crate::view::sqlite::SqliteView>(id)
		.is_some_and(|v| {
			v.browse
				.tab()
				.is_some_and(|t| super::editable(v.writable(), &t))
		})
}

/// An inline edit of cell (`row`, `col`) to `text` committed: typed by
/// the column's affinity and written (unchanged text writes nothing).
/// Refused, as an edit of a read-only cell is, when the tab stopped
/// taking writes since the editor opened.
pub fn commit(app: &mut Tern, id: u64, row: usize, col: usize, text: &str) {
	if !can_write(app, id) {
		denied(app, id, row, col);
		return;
	}
	let (rowid, column) = {
		let Some(tab) = app
			.stage
			.registered::<crate::view::sqlite::SqliteView>(id)
			.and_then(tab)
		else {
			return;
		};
		let Some(meta) = tab.meta.column(col) else {
			return;
		};
		let Some(rowid) = tab.model.lead(row, 0).cloned() else {
			return;
		};
		let old = tab.model.value(row, col - 1);
		if old.is_some_and(|v| !v.is_null() && v.text() == text) {
			return;
		}
		let Some(column) = meta.edit else {
			return;
		};
		(rowid, column)
	};
	write_cell(app, id, row, col, &rowid, coerce_edit(text, column));
}

/// Writes `value` into grid cell (`row`, `col`) of the record `rowid`.
pub fn write_cell(app: &mut Tern, id: u64, row: usize, col: usize, rowid: &Value, value: Value) {
	write_many(app, id, vec![(row, col, rowid.clone(), value)], None);
}

/// One cell write: grid row and column, the record, the value.
type Write = (usize, usize, Value, Value);

/// Writes `writes` into the current tab in one job (one undo point each),
/// showing them at once; the toast says `done` (or describes a single
/// edit).
pub fn write_many(app: &mut Tern, id: u64, writes: Vec<Write>, done: Option<String>) {
	let Some(at) = app
		.stage
		.registered::<crate::view::sqlite::SqliteView>(id)
		.map(|v| v.browse.current)
	else {
		return;
	};
	write_in(app, id, at, writes, done);
}

/// Edit Cell's Apply into the cell it was opened on (DB4S writes to the
/// retained model index).
///
/// `table`'s column `column` of the record `key`,
/// wherever the current tab is now. The tab browsing `table` shows the
/// value at once when its row `row` still is that record.
pub fn write_to(
	app: &mut Tern,
	id: u64,
	table: &stencil_db::sqlite::ObjectId,
	column: &str,
	row: usize,
	key: &Value,
	value: Value,
) {
	let Some(view) = app.stage.registered::<crate::view::sqlite::SqliteView>(id) else {
		return;
	};
	let browse = &view.browse;
	// Prefer the current tab when it browses the table (tabs may repeat).
	let at = browse
		.tab()
		.filter(|t| t.table == *table)
		.map(|_| browse.current)
		.or_else(|| browse.tabs.iter().position(|t| t.borrow().table == *table));
	let Some(at) = at else {
		stencil_kit::toast_level(
			&mut app.ui,
			ToastLevel::Error,
			&tr!("sqlite.browse_edit.couldn_t_apply_the_edit"),
			&tr!(
				"sqlite.browse_edit.table_is_no_longer_open_in_browse",
				table = stencil_i18n::Arg::display(&(table))
			),
		);
		return;
	};
	let Some(col) = browse.tabs[at]
		.borrow()
		.meta
		.columns
		.iter()
		.position(|c| c.name == column)
	else {
		return;
	};
	write_in(app, id, at, vec![(row, col + 1, key.clone(), value)], None);
}

/// [`write_many`] into tab `at` (not necessarily the current one). A
/// write shows in the grid at once only when its row still holds the
/// record it targets; the job writes by record either way, through the
/// table's text encoding.
fn write_in(app: &mut Tern, id: u64, at: usize, writes: Vec<Write>, done: Option<String>) {
	if writes.is_empty() {
		return;
	}
	let Some(view) = app
		.stage
		.registered_mut::<crate::view::sqlite::SqliteView>(id)
	else {
		return;
	};
	if !view.writable() {
		stencil_kit::toast_level(
			&mut app.ui,
			ToastLevel::Info,
			&tr!("sqlite.browse_edit.read_only_database"),
			&tr!("sqlite.browse_edit.reopen_it_writable_to_edit"),
		);
		return;
	}
	let Some(shared) = view.browse.tabs.get(at).cloned() else {
		return;
	};
	let mut tab = shared.borrow_mut();
	let table = tab.table.clone();
	let pseudo = tab.meta.pseudo_pk.clone();
	let encoding = tab.query.encoding;
	let mut jobs = Vec::with_capacity(writes.len());
	for (row, col, rowid, value) in writes {
		let Some(meta) = tab.meta.column(col).cloned() else {
			continue;
		};
		if tab.model.lead(row, 0) != Some(&rowid) {
			jobs.push((meta.name, rowid, value));
			continue;
		}
		tab.model.set_value(row, col - 1, value.clone());
		// An edit to the row's identity moves it (DB4S keeps its cached
		// rowid in step).
		if tab.meta.rowid_alias == Some(col - 1) && matches!(value, Value::Integer(_)) {
			tab.model.set_lead(row, 0, value.clone());
		} else if tab.query.rowid.contains(&meta.name) && tab.query.has_custom_rowid() {
			let key: Vec<Value> = tab
				.query
				.rowid
				.iter()
				.filter_map(|r| tab.meta.columns.iter().position(|c| c.name == *r))
				.filter_map(|i| tab.model.value(row, i).cloned())
				.collect();
			let new = if key.len() == 1 {
				key[0].clone()
			} else {
				Value::Text(rowid_value(&key))
			};
			tab.model.set_lead(row, 0, new);
		}
		jobs.push((meta.name, rowid, value));
	}
	drop(tab);
	let done = done.unwrap_or_else(|| match jobs.as_slice() {
		[(column, _, value)] => tr!(
			"sqlite.browse_edit.set_column_to_value",
			column = stencil_i18n::Arg::display(&(column)),
			value = stencil_i18n::Arg::display(&(short(value)))
		),
		many => tr!(
			"sqlite.browse_edit.updated_value_cells",
			value = stencil_i18n::Arg::display(&(many.len()))
		),
	});
	super::super::phone::noted_writes(view, &table, &jobs, &done);
	view.submit(done, true, Op::SetCells {
		table,
		cells: jobs,
		pseudo,
		encoding: encoding.map(|e| e.name().to_owned()),
	});
	app.render();
}

/// A value for a toast: `NULL`, a blob's size, or the text cut short.
fn short(value: &Value) -> String {
	match value {
		Value::Null => String::from("NULL"),
		Value::Blob(b) => {
			tr!("sqlite.browse_edit.a_value_byte_blob", value = stencil_i18n::Arg::display(&(b.len())))
		},
		v => {
			let text = v.text();
			let cut = super::model::truncated(text, 40);
			format!("“{cut}”")
		},
	}
}

/// The selected cells that may be written, in grid order (shown, not the
/// rowid, editable columns, loaded rows): (row, col, rowid).
fn writable_cells(grid: &Grid, tab: &Tab) -> Vec<(usize, usize, Value)> {
	let Some(picked) = clipboard::pick(grid.selection(), |c| grid.is_hidden(c)) else {
		return Vec::new();
	};
	let mut out = Vec::new();
	for &row in &picked.rows {
		let Some(rowid) = tab.model.lead(row, 0) else {
			continue;
		};
		for &col in &picked.cols {
			if col == 0 || !picked.contains(row, col) {
				continue;
			}
			if tab
				.meta
				.column(col)
				.is_some_and(|c| !c.generated && !tab.query.formats.contains_key(&c.name))
			{
				out.push((row, col, rowid.clone()));
			}
		}
	}
	out
}

/// Set to NULL (⌥⌫): every selected cell, unless a column is `NOT NULL`
/// (then nothing changes and a warning says which).
pub fn set_null(app: &mut Tern, id: u64) {
	let Some((cells, not_null)) = selected(app, id, |tab, cells| {
		cells
			.iter()
			.find_map(|&(_, c, _)| tab.meta.column(c).filter(|m| m.not_null))
			.map(|m| m.name.clone())
	}) else {
		return;
	};
	if let Some(name) = not_null {
		stencil_kit::toast_level(
			&mut app.ui,
			ToastLevel::Error,
			&tr!("sqlite.browse_edit.can_t_set_the_selection_to_null"),
			&tr!(
				"sqlite.browse_edit.column_name_has_a_not_null_constraint",
				name = stencil_i18n::Arg::display(&(name))
			),
		);
		return;
	}
	let n = cells.len();
	let writes = cells
		.into_iter()
		.map(|(r, c, k)| (r, c, k, Value::Null))
		.collect();
	write_many(
		app,
		id,
		writes,
		Some(if n == 1 {
			tr!("sqlite.browse_edit.set_to_null").into_owned()
		} else {
			tr!("sqlite.browse_edit.set_n_cells_to_null", n = stencil_i18n::Arg::display(&n))
		}),
	);
}

/// Delete (⌦/⌫): whole selected records are deleted; else the selected
/// cells become empty text (DB4S).
pub fn clear_or_delete(app: &mut Tern, id: u64) {
	let Some(rows) = app
		.stage
		.registered::<crate::view::sqlite::SqliteView>(id)
		.and_then(tab)
		.and_then(|tab| {
			let grid = tab.grid.get(&app.ui)?;
			Some(
				!grid
					.selection()
					.full_rows(tab.meta.columns.len() + 1)
					.is_empty(),
			)
		})
	else {
		return;
	};
	if rows {
		super::records::delete(app, id);
		return;
	}
	clear(app, id);
}

/// Block `id`'s current tab's selected writable cells ([`writable_cells`])
/// and what `also` reads of the tab beside them.
fn selected<R>(
	app: &Tern,
	id: u64,
	also: impl FnOnce(&Tab, &[(usize, usize, Value)]) -> R,
) -> Option<(Vec<(usize, usize, Value)>, R)> {
	let tab = app
		.stage
		.registered::<crate::view::sqlite::SqliteView>(id)
		.and_then(tab)?;
	let grid = tab.grid.get(&app.ui)?;
	let cells = writable_cells(grid, &tab);
	let also = also(&tab, &cells);
	Some((cells, also))
}

/// Empty cells (⌫): the selected cells become empty text; never deletes
/// records (DB4S's Backspace).
pub fn clear(app: &mut Tern, id: u64) {
	let Some((cells, ())) = selected(app, id, |_, _| ()) else {
		return;
	};
	let n = cells.len();
	let writes = cells
		.into_iter()
		.map(|(r, c, k)| (r, c, k, Value::Text(String::new())))
		.collect();
	write_many(
		app,
		id,
		writes,
		Some(if n == 1 {
			tr!("sqlite.browse_edit.emptied_a_cell").into_owned()
		} else {
			tr!("sqlite.browse_edit.emptied_n_cells", n = stencil_i18n::Arg::display(&n))
		}),
	);
}

/// Cut (⌘X): copies, then empties the cells (`''` in `NOT NULL`
/// columns, `NULL` elsewhere).
pub fn cut(app: &mut Tern, id: u64) {
	if !super::copy_as(app, id, clipboard::Copy::Plain) {
		return;
	}
	let Some((_, writes)) = selected(app, id, |tab, cells| {
		cells
			.iter()
			.map(|(r, c, k)| {
				let empty = if tab.meta.column(*c).is_some_and(|m| m.not_null) {
					Value::Text(String::new())
				} else {
					Value::Null
				};
				(*r, *c, k.clone(), empty)
			})
			.collect::<Vec<Write>>()
	}) else {
		return;
	};
	let n = writes.len();
	write_many(
		app,
		id,
		writes,
		Some(tr!(
			"sqlite.browse_edit.cut_n_value",
			n = stencil_i18n::Arg::display(&n),
			value = stencil_i18n::Arg::display(&(if n == 1 { "cell" } else { "cells" }))
		)),
	);
}

/// Copy cell above (⌘'): binary values are copied at once; text opens
/// the inline editor with the value above (DB4S, like a spreadsheet).
pub fn copy_above(app: &mut Tern, id: u64) {
	let (p, above, binary) = {
		let Some(tab) = app
			.stage
			.registered::<crate::view::sqlite::SqliteView>(id)
			.and_then(tab)
		else {
			return;
		};
		let Some(p) = tab
			.grid
			.get(&app.ui)
			.and_then(Grid::current)
			.filter(|p| p.row > 0 && p.col > 0)
		else {
			return;
		};
		let Some(above) = tab.model.value(p.row - 1, p.col - 1).cloned() else {
			return;
		};
		let binary = tab
			.model
			.is_binary(p.row - 1, p.col - 1)
			.then(|| tab.model.lead(p.row, 0).cloned());
		(p, above, binary)
	};
	if let Some(rowid) = binary {
		if let Some(rowid) = rowid {
			write_cell(app, id, p.row, p.col, &rowid, above);
		}
		return;
	}
	let text = above.text().into_owned();
	start(app, id, p, Some(&text));
}

/// Pastes `data` into block `id`'s selection (DB4S `paste`).
///
/// An image alone goes into the first cell as PNG; our own copy pastes its
/// exact values; other text is parsed as tab-separated; a single value fills
/// the selection; a shape mismatch asks first. Whether it took it.
pub fn paste(app: &mut Tern, id: u64, data: stencil_window::ClipboardData) -> bool {
	let Some(view) = app.stage.registered::<crate::view::sqlite::SqliteView>(id) else {
		return false;
	};
	let Some(tab) = view.browse.tab() else {
		return false;
	};
	if !super::editable(view.writable(), &tab) {
		stencil_kit::toast_level(
			&mut app.ui,
			ToastLevel::Info,
			&tr!("sqlite.browse_edit.can_t_paste_here"),
			&tr!("sqlite.browse_edit.the_grid_is_read_only"),
		);
		return true;
	}
	let Some(grid) = tab.grid.get(&app.ui) else {
		return false;
	};
	let Some(bounds) = grid.selection().bounds() else {
		return false;
	};
	if data.text.is_none()
		&& let Some(image) = &data.image
	{
		let Some(bytes) = png(image) else {
			return false;
		};
		let first = bounds.rows.start;
		let col = (bounds.cols.start..bounds.cols.end)
			.find(|&c| c > 0 && !grid.is_hidden(c))
			.unwrap_or(1);
		let rowid = tab.model.lead(first, 0).cloned();
		drop(tab);
		if let Some(rowid) = rowid {
			write_many(
				app,
				id,
				vec![(first, col, rowid, Value::Blob(bytes))],
				Some(tr!("sqlite.browse_edit.pasted_an_image").into_owned()),
			);
		}
		return true;
	}
	let Some(text) = data.text.as_deref() else {
		return false;
	};
	let ours = view.browse.clip.as_ref().filter(|c| {
		c.text == text
			|| data
				.html
				.as_deref()
				.is_some_and(|h| h.contains(clipboard::STAMP) && c.html.as_deref() == Some(h))
	});
	let rows: Vec<Vec<Option<Value>>> = match ours {
		Some(clip) => clip.buffer.clone(),
		None => clipboard::parse(text)
			.into_iter()
			.map(|r| r.into_iter().map(|f| f.map(Value::Text)).collect())
			.collect(),
	};
	let shown: Vec<usize> = (1..=tab.meta.columns.len())
		.filter(|&c| !grid.is_hidden(c))
		.collect();
	let cols = bounds.cols.start.max(1)..bounds.cols.end.max(2);
	let Some(plan) = clipboard::plan(&rows, (bounds.rows, cols), tab.model.rows(), &shown) else {
		return true;
	};
	drop(tab);
	if plan.mismatch {
		let message = stencil_window::system::MessageBox {
			kind:     stencil_window::system::MessageKind::Question,
			title:    Some(tr!("sqlite.browse_edit.paste_anyway").into_owned()),
			message:  tr!("sqlite.browse_edit.the_clipboard_holds_more_cells_than_the").into_owned(),
			detail:   Some(
				tr!("sqlite.browse_edit.pasting_writes_past_the_selection_from_its").into_owned(),
			),
			buttons:  vec![
				tr!("sqlite.browse_edit.paste").into_owned(),
				tr!("sqlite.browse_edit.cancel").into_owned(),
			],
			default:  0,
			cancel:   Some(1),
			checkbox: None,
		};
		super::ask(app, message, move |app| write_plan(app, id, plan));
		return true;
	}
	write_plan(app, id, plan);
	true
}

/// Writes a paste's planned cells (text typed by affinity, blobs and
/// `NULL` as they are; unloaded rows and read-only columns skipped).
pub fn write_plan(app: &mut Tern, id: u64, plan: clipboard::Plan) {
	let Some(tab) = app
		.stage
		.registered::<crate::view::sqlite::SqliteView>(id)
		.and_then(tab)
	else {
		return;
	};
	let mut writes = Vec::with_capacity(plan.writes.len());
	for (row, col, value) in plan.writes {
		let (Some(rowid), Some(meta)) = (tab.model.lead(row, 0), tab.meta.column(col)) else {
			continue;
		};
		if meta.generated || tab.query.formats.contains_key(&meta.name) {
			continue;
		}
		let value = match value {
			None => Value::Null,
			Some(Value::Text(t)) => meta
				.edit
				.map_or_else(|| Value::Text(t.clone()), |e| coerce_edit(&t, e)),
			Some(v) => v,
		};
		writes.push((row, col, rowid.clone(), value));
	}
	drop(tab);
	let n = writes.len();
	write_many(
		app,
		id,
		writes,
		Some(tr!(
			"sqlite.browse_edit.pasted_n_value",
			n = stencil_i18n::Arg::display(&n),
			value = stencil_i18n::Arg::display(&(if n == 1 { "cell" } else { "cells" }))
		)),
	);
}

/// A clipboard bitmap as PNG bytes.
fn png(image: &stencil_window::Image) -> Option<Vec<u8>> {
	let mut out = Vec::new();
	stencil_image::encode_png(image.width, image.height, &image.pixels, &mut out).ok()?;
	Some(out)
}

/// Image `bytes` as a clipboard bitmap (a plain copy of one image cell).
pub fn clipboard_image(bytes: &[u8]) -> Option<stencil_window::Image> {
	let format = stencil_image::Format::sniff(bytes)?;
	let bitmap = stencil_image::decode(format, bytes, stencil_image::Limits {
		side:   16384,
		pixels: 128 * 1024 * 1024,
	})
	.ok()?;
	Some(stencil_window::Image {
		width:    bitmap.width,
		height:   bitmap.height,
		scale:    1.0,
		pixels:   std::sync::Arc::from(bitmap.pixels.as_slice()),
		template: false,
	})
}

/// Something dropped on cell (`row`, `col`): a file's bytes or the text
/// go into it (DB4S `dropMimeData`; a `.csv` file offers its import).
/// Refused when the tab stopped taking writes since the drag was accepted.
pub fn dropped(app: &mut Tern, id: u64, row: usize, col: usize, data: &DragData) {
	if !can_write(app, id) {
		denied(app, id, row, col);
		return;
	}
	let Some(rowid) = rowid_of(app, id, row) else {
		return;
	};
	// A path on this machine, or (a browser tab) a file's contents.
	let file = data
		.files
		.first()
		.map(|path| (path.to_string_lossy().into_owned(), None))
		.or_else(|| data.blobs.first().map(|b| (b.name.clone(), Some(&b.bytes))));
	if let Some((shown, contents)) = file {
		let csv = std::path::Path::new(&shown)
			.extension()
			.is_some_and(|e| e.eq_ignore_ascii_case("csv"));
		if csv && data.files.len() + data.blobs.len() == 1 && col == 0 {
			let contents = data
				.blobs
				.iter()
				.map(|b| (b.name.clone(), std::sync::Arc::clone(&b.bytes)));
			let files = super::dialogs::ImportFile::window(&data.files, contents);
			super::dialogs::import_csv_window(app, id, files);
			return;
		}
		let read = match (contents, data.files.first()) {
			(Some(bytes), _) => Ok(bytes.to_vec()),
			(None, Some(path)) => std::fs::read(path).map_err(|e| e.to_string()),
			(None, None) => Err(tr!("sqlite.browse_edit.nothing_was_dropped").into_owned()),
		};
		match read {
			Ok(bytes) => {
				let value = match String::from_utf8(bytes) {
					Ok(text) if !stencil_db::sqlite::data::is_binary(text.as_bytes(), None) => {
						Value::Text(text)
					},
					Ok(text) => Value::Blob(text.into_bytes()),
					Err(e) => Value::Blob(e.into_bytes()),
				};
				let name = std::path::Path::new(&shown)
					.file_name()
					.map_or_default(|n| n.to_string_lossy().into_owned());
				write_many(
					app,
					id,
					vec![(row, col, rowid, value)],
					Some(tr!(
						"sqlite.browse_edit.put_name_in_the_cell",
						name = stencil_i18n::Arg::display(&(name))
					)),
				);
			},
			Err(e) => {
				stencil_kit::toast_level(
					&mut app.ui,
					ToastLevel::Error,
					&tr!("sqlite.browse_edit.couldn_t_read_the_file"),
					&e,
				);
			},
		}
		return;
	}
	let text = data.text.clone().or_else(|| data.urls.first().cloned());
	if let Some(text) = text {
		commit(app, id, row, col, &text);
	}
}

/// The cell menu's Filter by value ▸ submenu for cell `p` (DB4S
/// `useAsFilter`): equal to it first, then the expressions.
pub fn filter_item(id: u64, p: Pos) -> MenuItem {
	let filters = CellFilter::ALL
		.iter()
		.map(|&f| {
			let label = match f {
				CellFilter::Exact => tr!("sqlite.menus.equal_to"),
				_ => f.label(),
			};
			MenuItem::new(label).on_click(move |doc: &mut Document| {
				crate::view::defer(doc, move |app| use_as_filter(app, id, p, f));
			})
		})
		.collect();
	MenuItem::submenu(tr!("sqlite.menus.filter_by_value"), filters).lead(tern_icons::Icon::Funnel)
}

/// Sets cell `p`'s column filter from its value through `f`.
fn use_as_filter(app: &mut Tern, id: u64, p: Pos, f: CellFilter) {
	let Some(value) = app
		.stage
		.registered::<crate::view::sqlite::SqliteView>(id)
		.and_then(tab)
		.and_then(|t| t.model.value(p.row, p.col.checked_sub(1)?).cloned())
	else {
		return;
	};
	super::filters::use_as_filter(app, id, p.col, f, &value);
	app.render();
}

#[cfg(test)]
mod tests {
	use stencil_db::sqlite::Value;

	use super::short;

	#[test]
	fn toast_values_are_short() {
		assert_eq!(short(&Value::Null), "NULL");
		assert_eq!(short(&Value::Blob(vec![1, 2])), "a 2-byte blob");
		assert_eq!(short(&Value::Text("x".repeat(50))), format!("“{} ...”", "x".repeat(40)));
	}
}
