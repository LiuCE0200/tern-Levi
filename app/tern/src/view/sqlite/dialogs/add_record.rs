//! Add Record / Insert Values (DB4S `AddRecordDialog`): one row per column
//! of a table or view (name, type, value) and the `INSERT` it runs, live.
//!
//! Names carry what DB4S marks: a key for primary-key columns (a view's
//! pseudo primary key), a link for foreign keys, bold for `NOT NULL`; the
//! type and value say the rest in their tooltip (auto-increment, unique,
//! check, foreign key, default). A value is one of three things: left
//! blank, the column is left out of the `INSERT` so SQLite applies its
//! default (shown italic as the placeholder); typed text, written as a
//! number when it reads as one and the column has no TEXT affinity, else
//! as a string; or an explicit `NULL` (⌥⌫, or the row's ⋯ menu; typing
//! clears it). With every value blank it is `INSERT … DEFAULT VALUES`.
//! Generated columns can't be written and stay blank.
//!
//! Insert sets an undo point, runs the statement and closes; a failure
//! keeps the dialog open with SQLite's message. Restore Defaults (after a
//! confirmation when something was entered) blanks every value.
//!
//! World words (`sqlite dialogs …` while it is open) are `Verb`'s;
//! `restore` asks no confirmation.

#[cfg(native)]
use std::num::NonZero;

use stencil_db::sqlite::{
	ident::{self, ObjectId},
	ops::{Op, Reply},
	schema::{Affinity, Relation},
};
use stencil_i18n::tr;
use stencil_kit::{Dialog, DialogHandle, DialogSize, MenuItem, Side, ToastLevel};
use stencil_ui::{Document, Event, EventKind, NodeId, PointerButton, Tag, ui};
#[cfg(native)]
use stencil_window::grammar::Grammar;
use stencil_window::system::{DialogResult, MessageBox, MessageKind};
use tern_icons::Icon;

#[cfg(native)]
use super::Words;
use crate::view::{
	Tern,
	keymap::{self, sqlite::dialogs::Key as Chord},
	keys, menus,
};

/// What Add Record asked a native dialog.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Asked {
	/// Restore every value to its default?
	RestoreDefaults,
}

/// One column the record gets a value for.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Column {
	/// Its name.
	name:          String,
	/// Its declared type.
	ty:            String,
	/// Its affinity (TEXT ones get every value quoted).
	affinity:      Option<Affinity>,
	/// The `DEFAULT` as written.
	default:       Option<String>,
	/// Part of the primary key (a view's pseudo primary key).
	pk:            bool,
	/// The single-column `INTEGER PRIMARY KEY` of a rowid table: SQLite
	/// numbers it.
	rowid_alias:   bool,
	/// The table's `AUTOINCREMENT` key.
	autoincrement: bool,
	/// What its foreign key references (DB4S `ForeignKeyClause::toString`).
	fk:            Option<String>,
	/// `NOT NULL`.
	not_null:      bool,
	/// Its own `UNIQUE`.
	unique:        bool,
	/// Its `CHECK` expression.
	check:         Option<String>,
	/// `GENERATED ALWAYS AS …`: never written.
	generated:     bool,
}

/// A column's value.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Entry {
	/// Blank: left out, SQLite applies the default.
	Default,
	/// An explicit `NULL`.
	Null,
	/// Text as entered (empty: an empty string, set from the menu).
	Text(String),
}

/// The open Add Record dialog.
pub(super) struct AddRecord {
	/// The kit dialog.
	pub(super) handle: DialogHandle,
	/// The table or view.
	table:             ObjectId,
	/// Whether it is a view.
	view:              bool,
	/// Its columns.
	columns:           Vec<Column>,
	/// Their values.
	entries:           Vec<Entry>,
	/// The value inputs.
	inputs:            Vec<NodeId>,
	/// The SQL preview.
	sql:               NodeId,
}

// Pure logic.

/// The columns of `relation` (DB4S `populateFields`); a view's primary key
/// is `pseudo_pk`.
fn columns(relation: Relation<'_>, pseudo_pk: &[String]) -> Vec<Column> {
	let table = match relation {
		Relation::Table(t) => Some(t),
		Relation::View(_) => None,
	};
	relation
		.fields()
		.iter()
		.map(|f| {
			let pk = match table {
				Some(t) => t.is_pk(&f.name),
				None => pseudo_pk.iter().any(|p| p.eq_ignore_ascii_case(&f.name)),
			};
			let rowid_alias = table.is_some_and(|t| {
				!t.without_rowid
					&& f.ty.eq_ignore_ascii_case("INTEGER")
					&& matches!(t.primary_key_columns(), [one] if one.is_column(&f.name))
			});
			Column {
				name: f.name.clone(),
				ty: f.ty.clone(),
				affinity: Some(f.affinity()),
				default: f.default_value().map(str::to_owned),
				pk,
				rowid_alias,
				autoincrement: table.is_some_and(|t| t.is_autoincrement(&f.name)),
				fk: table
					.and_then(|t| t.foreign_key_for(&f.name))
					.map(|fk| fk.target_sql()),
				not_null: f.is_not_null(),
				unique: f.is_unique(),
				check: f.check_expr().map(str::to_owned),
				generated: f.generated.is_some(),
			}
		})
		.collect()
}

/// Whether `text` reads as a number (Qt's `QString::toDouble`, which
/// DB4S asks: optional sign, digits, a point, an exponent; spaces around
/// it are fine; no `inf` or `nan`).
fn numeric(text: &str) -> bool {
	let t = text.trim();
	!t.is_empty()
		&& t
			.bytes()
			.all(|b| b.is_ascii_digit() || matches!(b, b'+' | b'-' | b'.' | b'e' | b'E'))
		&& t.parse::<f64>().is_ok_and(f64::is_finite)
}

/// `text` as the value of `column` (DB4S `updateSqlText`): bare when it is
/// numeric and the column has no TEXT affinity, else a string literal.
fn value_sql(text: &str, column: &Column) -> String {
	if numeric(text) && column.affinity != Some(Affinity::Text) {
		text.to_owned()
	} else {
		ident::string(text)
	}
}

/// The `INSERT` statement (DB4S `updateSqlText`): blank values are left
/// out so their defaults apply; none left: `DEFAULT VALUES`.
fn insert_sql(table: &ObjectId, columns: &[Column], entries: &[Entry]) -> String {
	let mut names = Vec::new();
	let mut values = Vec::new();
	for (column, entry) in columns.iter().zip(entries) {
		let value = match entry {
			_ if column.generated => continue,
			Entry::Default => continue,
			Entry::Null => String::from("NULL"),
			Entry::Text(text) => value_sql(text, column),
		};
		names.push(ident::quote(&column.name));
		values.push(value);
	}
	if names.is_empty() {
		format!("INSERT INTO {} DEFAULT VALUES;", table.qualified())
	} else {
		format!(
			"INSERT INTO {}\n({})\nVALUES ({});",
			table.qualified(),
			names.join(", "),
			values.join(", ")
		)
	}
}

/// The tooltip of a column's type and value (DB4S's lines, then the key
/// and `NOT NULL` it also marks).
fn tooltip(column: &Column) -> String {
	let mut lines = Vec::new();
	if column.pk {
		lines.push(tr!("sqlite.dialogs_add_record.primary_key").into_owned());
	}
	if column.autoincrement {
		lines.push(tr!("sqlite.dialogs_add_record.auto_increment").into_owned());
	}
	if column.not_null {
		lines.push(tr!("sqlite.dialogs_add_record.not_null").into_owned());
	}
	if column.unique {
		lines.push(tr!("sqlite.dialogs_add_record.unique_constraint").into_owned());
	}
	if let Some(check) = &column.check {
		lines.push(tr!(
			"sqlite.dialogs_add_record.check_constraint_check",
			check = stencil_i18n::Arg::display(&(check))
		));
	}
	if let Some(fk) = &column.fk {
		lines.push(tr!(
			"sqlite.dialogs_add_record.foreign_key_fk",
			fk = stencil_i18n::Arg::display(&(fk))
		));
	}
	if let Some(default) = &column.default {
		lines.push(tr!(
			"sqlite.dialogs_add_record.default_value_default",
			default = stencil_i18n::Arg::display(&(default))
		));
	}
	if column.generated {
		lines.push(tr!("sqlite.dialogs_add_record.generated_sqlite_computes_it").into_owned());
	}
	lines.join("\n")
}

/// What a blank value shows: the default it gets.
fn placeholder(column: &Column) -> String {
	if column.generated {
		String::from("generated")
	} else if let Some(d) = &column.default {
		d.clone()
	} else if column.rowid_alias {
		String::from("auto")
	} else {
		String::from("NULL")
	}
}

// Opening.

/// Opens Add Record on table or view `table`.
pub(super) fn open(app: &mut Tern, id: u64, table: &ObjectId) {
	let Some(view) = app.stage.registered::<crate::view::sqlite::SqliteView>(id) else {
		return;
	};
	if !view.writable() {
		stencil_kit::toast_level(
			&mut app.ui,
			ToastLevel::Error,
			&tr!("sqlite.dialogs_add_record.the_database_is_read_only"),
			&tr!("sqlite.dialogs_add_record.records_can_t_be_added"),
		);
		return;
	}
	let schema = std::sync::Arc::clone(&view.schema);
	let Some(relation) = schema.relation(table) else {
		stencil_kit::toast_level(
			&mut app.ui,
			ToastLevel::Error,
			&tr!("sqlite.dialogs_add_record.no_such_table"),
			&table.to_string(),
		);
		return;
	};
	let is_view = matches!(relation, Relation::View(_));
	let pseudo_pk: Vec<String> = if is_view {
		super::block(app, id)
			.and_then(|b| b.project.settings(table))
			.map_or_default(|s| {
				s.unlock_view_pk
					.split(',')
					.filter(|c| !c.is_empty())
					.map(str::to_owned)
					.collect()
			})
	} else {
		Vec::new()
	};
	let cols = columns(relation, &pseudo_pk);
	let n = cols.len();
	let dialog = Dialog::new(tr!("sqlite.dialogs_add_record.add_record"))
		.subtitle(tr!(
			"sqlite.dialogs_add_record.into_value_1_table_n_column_value",
			kind = if is_view { "view" } else { "table" },
			table = stencil_i18n::Arg::display(&table),
			count = n
		))
		.icon(Icon::Plus)
		.size(DialogSize::Lg)
		.primary(tr!("sqlite.dialogs_add_record.insert"), move |doc: &mut Document| {
			crate::view::defer(doc, move |app| accept(app, id));
		})
		.button_titled(
			tr!("sqlite.dialogs_add_record.restore_defaults"),
			tr!("sqlite.dialogs_add_record.blank_every_value_so_each_column_gets"),
			Side::Lead,
			move |doc: &mut Document| crate::view::defer(doc, move |app| ask_restore(app, id)),
		);
	let Some(handle) = super::open_dialog(app, id, dialog) else {
		return;
	};
	let (inputs, sql) = mount(&mut app.ui, handle, id, &cols);
	let d = AddRecord {
		handle,
		table: table.clone(),
		view: is_view,
		entries: vec![Entry::Default; n],
		columns: cols,
		inputs,
		sql,
	};
	super::put(app, id, super::Open::Record(Box::new(d)));
	super::with::<AddRecord, _>(app, id, |ui, d| {
		for row in 0..d.columns.len() {
			paint_row(ui, d, row);
		}
		paint_sql(ui, d);
	});
	handle.focus_first(&mut app.ui);
	app.render();
}

/// Mounts the column rows, the legend and the SQL preview; the value
/// inputs and the preview.
fn mount(
	ui: &mut Document,
	handle: DialogHandle,
	id: u64,
	columns: &[Column],
) -> (Vec<NodeId>, NodeId) {
	ui.add_class(handle.card, "sq-ar");
	let list = ui.create(Tag::Div);
	ui.append(handle.body, list);
	ui!(patch ui, list =>
		<div class="sq-lt sq-ar-list" role="grid" aria-label={tr!("sqlite.dialogs_add_record.values")}
			style="--sq-cols:minmax(130px,.9fr) minmax(64px,.55fr) minmax(0,1.7fr) 28px">
			<div class="sq-lt-head" role="row">
				<span role="columnheader">{tr!("sqlite.dialogs_add_record.column")}</span>
				<span role="columnheader">{tr!("sqlite.dialogs_add_record.type")}</span>
				<span role="columnheader">{tr!("sqlite.dialogs_add_record.value")}</span>
				<span/>
			</div>
			if columns.is_empty() {
				<div class="sq-lt-empty"><div class="sq-lt-empty-b">{tr!("sqlite.dialogs_add_record.no_columns_the_record_gets_sqlite_s")}</div></div>
			}
		</div>
	);
	let caps = keymap::label(&keymap::shown_caps(&keymap::Action::Sqlite(
		keymap::SqliteChord::Dialogs(Chord::SetNull),
	)));
	let mut inputs = Vec::with_capacity(columns.len());
	for (i, column) in columns.iter().enumerate() {
		let tip = tooltip(column);
		let row_node = ui.create(Tag::Div);
		ui.append(list, row_node);
		let (mut name_node, mut ty_node, mut value_node, mut more_node) =
			(NodeId::default(), NodeId::default(), NodeId::default(), NodeId::default());
		let val_title = if tip.is_empty() {
			tr!("sqlite.dialogs_add_record.set_null_caps", caps = stencil_i18n::Arg::display(&caps))
		} else {
			tr!(
				"sqlite.dialogs_add_record.tip_set_null_caps",
				tip = stencil_i18n::Arg::display(&tip),
				caps = stencil_i18n::Arg::display(&caps)
			)
		};
		let tip_opt = (!tip.is_empty()).then_some(tip);
		let dis = column.generated.then_some(true);
		ui!(patch ui, row_node =>
			<div class="sq-lt-row sq-ar-row" class:gen={column.generated} role="row">
				<span ref={&mut name_node} class="sq-ar-name" class:nn={column.not_null} role="rowheader" title={tip_opt.clone()}>
					<span class="sq-ar-ic" class:pk={column.pk} class:fk={column.pk == false && column.fk.is_some()}>
						if column.pk {
							<i:key aria-hidden="true"/>
						} else if column.fk.is_some() {
							<i:link aria-hidden="true"/>
						}
					</span>
					<span class="sq-ar-n">{column.name.clone()}</span>
				</span>
				<span ref={&mut ty_node} class="sq-ar-type" title={tip_opt}>{column.ty.clone()}</span>
				<input ref={&mut value_node} class="sq-in sq-ar-v" spellcheck="false" autocomplete="off"
					disabled={dis} title={val_title}
					aria-label={tr!("sqlite.dialogs_add_record.value_of_value", value = stencil_i18n::Arg::display(&(column.name)))}/>
				<button ref={&mut more_node} class="icon-btn sq-ar-more" disabled={dis}
					aria-label={tr!("sqlite.dialogs_add_record.value_options_for_value", value = stencil_i18n::Arg::display(&(column.name)))}
					title={tr!("sqlite.dialogs_add_record.value_options")}><i:more/></button>
			</div>
		);
		let _ = (name_node, ty_node);
		ui.on(value_node, EventKind::Input, move |doc, ev| {
			let text = doc.input_value(ev.current).to_owned();
			crate::view::defer(doc, move |app| {
				let entry = if text.is_empty() {
					Entry::Default
				} else {
					Entry::Text(text)
				};
				set_entry(app, id, i, entry, false);
			});
		});
		ui.on(value_node, EventKind::KeyDown, move |doc, ev| {
			if is_set_null(ev) {
				ev.prevent();
				ev.stop();
				crate::view::defer(doc, move |app| set_entry(app, id, i, Entry::Null, true));
			}
		});
		ui.on(value_node, EventKind::PointerDown, move |doc, ev| {
			let secondary = ev.button == PointerButton::Secondary
				|| (cfg!(target_os = "macos") && ev.mods.secondary);
			if secondary {
				ev.prevent();
				ev.stop();
				let (x, y) = (ev.x, ev.y);
				crate::view::defer(doc, move |app| row_menu(app, id, i, None, x, y));
			}
		});
		ui.on(more_node, EventKind::Click, move |doc, ev| {
			let anchor = ev.current;
			let b = doc.rect(anchor).raw();
			crate::view::defer(doc, move |app| {
				row_menu(app, id, i, Some(anchor), b.x, b.y + b.h + 4.0)
			});
		});
		inputs.push(value_node);
	}
	let legend = ui.create(Tag::Div);
	ui.append(handle.body, legend);
	let mut kbd = NodeId::default();
	ui!(patch ui, legend =>
		<div class="sq-ar-legend" aria-hidden="true">
			<span class="pk"><i:key/>{tr!("sqlite.dialogs_add_record.primary_key")}</span>
			<span class="fk"><i:link/>{tr!("sqlite.dialogs_add_record.foreign_key")}</span>
			<span class="nn">{tr!("sqlite.dialogs_add_record.bold_not_null")}</span>
			<span class="df">{tr!("sqlite.dialogs_add_record.italic_blank_gets_its_default")}</span>
			<span class="sp"/>
			<span>{tr!("sqlite.dialogs_add_record.set_null")}<span ref={&mut kbd} class="kbd" hidden={caps.is_empty().then_some("")}>{caps}</span></span>
		</div>
	);
	let _ = kbd;
	let foot = ui.create(Tag::Div);
	ui.append(handle.body, foot);
	let mut sql = NodeId::default();
	ui!(patch ui, foot =>
		<div class="sq-ar-foot">
			<div class="sq-sql-label">"SQL"</div>
			<pre ref={&mut sql} class="sq-sql" aria-label={tr!("sqlite.dialogs_add_record.sql_to_run")}/>
		</div>
	);
	(inputs, sql)
}

// Painting.

/// Shows row `row`'s value: its text, or the placeholder of a blank or
/// `NULL` value.
fn paint_row(ui: &mut Document, d: &AddRecord, row: usize) {
	let (Some(column), Some(entry), Some(&input)) =
		(d.columns.get(row), d.entries.get(row), d.inputs.get(row))
	else {
		return;
	};
	let text = match entry {
		Entry::Text(t) => t.as_str(),
		Entry::Default | Entry::Null => "",
	};
	if ui.input_value(input) != text {
		ui.set_input_value(input, text);
	}
	let hint = match entry {
		Entry::Default => placeholder(column),
		Entry::Null => String::from("NULL"),
		Entry::Text(t) if t.is_empty() => {
			tr!("sqlite.dialogs_add_record.empty_string_2").into_owned()
		},
		Entry::Text(_) => String::new(),
	};
	ui.set_attr(input, "placeholder", hint);
	ui.toggle_class(input, "dflt", *entry == Entry::Default);
	ui.toggle_class(input, "null", *entry == Entry::Null);
	ui.toggle_class(input, "empty", *entry == Entry::Text(String::new()));
}

/// Shows the `INSERT`.
fn paint_sql(ui: &mut Document, d: &AddRecord) {
	ui.set_text(d.sql, &insert_sql(&d.table, &d.columns, &d.entries));
}

/// Sets row `row`'s value; `show` puts it into the field too (not while
/// typing in it).
fn set_entry(app: &mut Tern, id: u64, row: usize, entry: Entry, show: bool) {
	super::with::<AddRecord, _>(app, id, |ui, d| {
		if d.columns.get(row).is_none_or(|c| c.generated) {
			return;
		}
		d.entries[row] = entry;
		if show {
			paint_row(ui, d, row);
		} else if let (Some(column), Some(&input)) = (d.columns.get(row), d.inputs.get(row)) {
			// Typing: only the marks and the placeholder change.
			let blank = d.entries[row] == Entry::Default;
			ui.toggle_class(input, "dflt", blank);
			ui.toggle_class(input, "null", false);
			ui.toggle_class(input, "empty", false);
			ui.set_attr(
				input,
				"placeholder",
				if blank {
					placeholder(column)
				} else {
					String::new()
				},
			);
		}
		paint_sql(ui, d);
	});
	app.render();
}

/// The row's ⋯ menu (and the value's context menu): Set to NULL, an
/// empty string, back to the default, less the one the value is now. The
/// ⋯ button (`invoker`) toggles it.
fn row_menu(app: &mut Tern, id: u64, row: usize, invoker: Option<NodeId>, x: f32, y: f32) {
	let Some(d) = super::get::<AddRecord>(app, id) else {
		return;
	};
	let (Some(column), Some(entry)) = (d.columns.get(row), d.entries.get(row)) else {
		return;
	};
	if column.generated {
		return;
	}
	let caps =
		keymap::shown_caps(&keymap::Action::Sqlite(keymap::SqliteChord::Dialogs(Chord::SetNull)));
	let default = match &column.default {
		Some(v) => {
			tr!("sqlite.dialogs_add_record.use_the_default_v", v = stencil_i18n::Arg::display(&(v)))
		},
		None => tr!("sqlite.dialogs_add_record.leave_blank_default").into_owned(),
	};
	let mut items = Vec::new();
	if *entry != Entry::Null {
		let mut null = MenuItem::new(tr!("sqlite.dialogs_add_record.set_to_null")).on_click(
			move |doc: &mut Document| {
				crate::view::defer(doc, move |app| set_entry(app, id, row, Entry::Null, true));
			},
		);
		if !caps.is_empty() {
			null = null.sub(crate::view::menus::chord(&caps));
		}
		items.push(null);
	}
	if *entry != Entry::Text(String::new()) {
		items.push(MenuItem::new(tr!("sqlite.dialogs_add_record.empty_string")).on_click(
			move |doc: &mut Document| {
				crate::view::defer(doc, move |app| {
					set_entry(app, id, row, Entry::Text(String::new()), true);
				});
			},
		));
	}
	if *entry != Entry::Default {
		items.push(MenuItem::new(default).on_click(move |doc: &mut Document| {
			crate::view::defer(doc, move |app| set_entry(app, id, row, Entry::Default, true));
		}));
	}
	match invoker {
		Some(invoker) => {
			menus::toggle_at(app, invoker, x, y, items);
		},
		None => {
			menus::open_at(app, x, y, items);
		},
	}
}

// Keys, accept, restore.

/// Whether key event `ev` is bound to Set NULL (⌥⌫ by default). Text
/// fields keep keys without ⌘ or ⌃ from the app's keymap, so the value
/// inputs look the chord up themselves (rebinding it still applies).
fn is_set_null(ev: &Event) -> bool {
	let Some(press) = ev.key_press() else {
		return false;
	};
	keys::binds(&press, &keymap::Action::Sqlite(keymap::SqliteChord::Dialogs(Chord::SetNull)))
}

/// The focused value input's row, if one is focused.
fn focused_row(app: &Tern, id: u64) -> Option<usize> {
	let focused = app.ui.focused()?;
	super::get::<AddRecord>(app, id)?
		.inputs
		.iter()
		.position(|&n| n == focused)
}

/// Whether focus is in one of the value inputs (Set NULL ⌥⌫ applies).
pub(super) fn value_focused(app: &Tern, id: u64) -> bool {
	focused_row(app, id).is_some()
}

/// Set NULL ⌥⌫ on the focused value (DB4S `NullLineEdit`'s Alt+Del).
pub(super) fn set_null_focused(app: &mut Tern, id: u64) {
	if let Some(row) = focused_row(app, id) {
		set_entry(app, id, row, Entry::Null, true);
	}
}

/// Insert: sets an undo point and runs the `INSERT` (DB4S `accept`).
pub(super) fn accept(app: &mut Tern, id: u64) {
	let Some(d) = super::get::<AddRecord>(app, id) else {
		return;
	};
	let sql = insert_sql(&d.table, &d.columns, &d.entries);
	let table = d.table.to_string();
	let handle = d.handle;
	super::error(app, id, None);
	handle.set_busy(&mut app.ui, true);
	super::query(app, id, Op::Insert { sql }, move |app: &mut Tern, id: u64, reply: Reply| {
		let failed = match reply {
			Reply::Landed(landed) => landed.result.err(),
			other => Some(tr!(
				"sqlite.dialogs_add_record.unexpected_reply_other",
				other = format!("{:?}", other)
			)),
		};
		match failed {
			None => {
				stencil_kit::toast_level(
					&mut app.ui,
					ToastLevel::Success,
					&tr!(
						"sqlite.dialogs_add_record.inserted_a_record_into_table",
						table = stencil_i18n::Arg::display(&(table))
					),
					"",
				);
				super::close(app, id);
				super::refresh(app, id);
			},
			Some(e) => super::error(
				app,
				id,
				Some(&tr!(
					"sqlite.dialogs_add_record.error_adding_record_e",
					e = stencil_i18n::Arg::display(&(e))
				)),
			),
		}
	});
	app.render();
}

/// Restore Defaults: asks first when something was entered (DB4S always
/// asks; with nothing entered there is nothing to lose).
fn ask_restore(app: &mut Tern, id: u64) {
	let Some(d) = super::get::<AddRecord>(app, id) else {
		return;
	};
	if d.entries.iter().all(|e| *e == Entry::Default) {
		return;
	}
	let message = MessageBox {
		kind:     MessageKind::Warning,
		title:    Some(tr!("sqlite.dialogs_add_record.restore_defaults").into_owned()),
		message:  tr!("sqlite.dialogs_add_record.are_you_sure_you_want_to_restore").into_owned(),
		detail:   Some(
			tr!("sqlite.dialogs_add_record.every_value_goes_back_to_blank_so").into_owned(),
		),
		buttons:  vec![
			tr!("sqlite.dialogs_add_record.restore_defaults_2").into_owned(),
			tr!("sqlite.dialogs_add_record.cancel").into_owned(),
		],
		default:  1,
		cancel:   Some(1),
		checkbox: None,
	};
	super::ask_message(app, id, message, super::Asked::Record(Asked::RestoreDefaults));
}

/// Blanks every value (DB4S `populateFields` again).
fn restore(ui: &mut Document, d: &mut AddRecord) {
	d.entries.fill(Entry::Default);
	for row in 0..d.columns.len() {
		paint_row(ui, d, row);
	}
	paint_sql(ui, d);
}

/// A native dialog Add Record opened was answered.
pub(super) fn answer(app: &mut Tern, id: u64, asked: Asked, result: &DialogResult) {
	match asked {
		Asked::RestoreDefaults => {
			if matches!(result, DialogResult::Message { button: 0, .. }) {
				super::with::<AddRecord, _>(app, id, restore);
				app.render();
			}
		},
	}
}

// World commands and state.

/// A `sqlite dialogs …` verb for the open dialog (module docs).
#[cfg(native)]
pub(super) fn command(app: &mut Tern, id: u64, words: &Words) -> Result<(), String> {
	let verb: Verb = words.read()?;
	let d = super::get::<AddRecord>(app, id)
		.ok_or_else(|| tr!("sqlite.dialogs_add_record.add_record_isn_t_open").into_owned())?;
	let (row, entry) = match verb {
		Verb::Restore => {
			super::with::<AddRecord, _>(app, id, restore);
			return Ok(());
		},
		Verb::Value(row, text) if text.is_empty() => (row, Entry::Default),
		Verb::Value(row, text) => (row, Entry::Text(text)),
		Verb::Null(row) => (row, Entry::Null),
		Verb::Empty(row) => (row, Entry::Text(String::new())),
		Verb::Default(row) => (row, Entry::Default),
	};
	let row = super::row(row, d.columns.len())?;
	if d.columns[row].generated {
		return Err(tr!(
			"sqlite.dialogs_add_record.value_is_a_generated_column",
			value = stencil_i18n::Arg::display(&(d.columns[row].name))
		));
	}
	set_entry(app, id, row, entry, true);
	Ok(())
}

/// The dialog's world words: the words after `sqlite dialogs` while it is
/// open. Fields are numbered from 1.
#[cfg(native)]
#[derive(Clone, Debug, PartialEq, Eq, Grammar)]
enum Verb {
	/// Sets every field back to its default entry.
	#[op("restore")]
	Restore,
	/// Types a field's value (the rest of the line; none: its default).
	#[op("value {row} {text...}")]
	Value(NonZero<usize>, String),
	/// Sets a field to NULL.
	#[op("null {row}")]
	Null(NonZero<usize>),
	/// Sets a field to the empty text.
	#[op("empty {row}")]
	Empty(NonZero<usize>),
	/// Leaves a field to its default.
	#[op("default {row}")]
	Default(NonZero<usize>),
}

/// What `state.sqlite_blocks.blocks[].dialogs.dialog` shows of it.
pub(super) fn state(d: &AddRecord) -> serde_json::Value {
	let fields: Vec<serde_json::Value> = d
		.columns
		.iter()
		.zip(&d.entries)
		.map(|(c, e)| {
			let (entry, value) = match e {
				Entry::Default => ("default", None),
				Entry::Null => ("null", None),
				Entry::Text(t) => ("text", Some(t.as_str())),
			};
			serde_json::json!({
				"name": c.name,
				"type": c.ty,
				"entry": entry,
				"value": value,
				"null": *e == Entry::Null,
				"default": c.default,
				"pk": c.pk,
				"fk": c.fk,
				"not_null": c.not_null,
				"generated": c.generated,
			})
		})
		.collect();
	serde_json::json!({
		"table": d.table.to_string(),
		"view": d.view,
		"fields": fields,
		"sql": insert_sql(&d.table, &d.columns, &d.entries),
	})
}

#[cfg(test)]
mod tests {
	use stencil_db::sqlite::{ident::ObjectId, schema::Affinity};

	use super::{Column, Entry, insert_sql, numeric};

	/// A column `name` of type `ty`.
	fn col(name: &str, ty: &str) -> Column {
		Column {
			name: name.to_owned(),
			ty: ty.to_owned(),
			affinity: Some(Affinity::of(ty)),
			..Column::default()
		}
	}

	#[test]
	fn insert_preview_quotes_by_affinity_and_leaves_blanks_out() {
		let t = ObjectId::main("genres");
		let cols = [
			col("id", "INTEGER"),
			col("name", "TEXT"),
			col("rate", "REAL"),
			col("code", "VARCHAR(5)"),
			col("x", ""),
		];
		let entries = [
			Entry::Text(String::from("7")),
			Entry::Text(String::from("42")),
			Entry::Text(String::from("1e3")),
			Entry::Text(String::from("it's")),
			Entry::Default,
		];
		assert_eq!(
			insert_sql(&t, &cols, &entries),
			"INSERT INTO \"main\".\"genres\"\n(\"id\", \"name\", \"rate\", \"code\")\nVALUES (7, \
			 '42', 1e3, 'it''s');"
		);
		// Not numbers: inf/nan, hex, empty strings; a NULL is a literal.
		let entries = [
			Entry::Text(String::from("inf")),
			Entry::Null,
			Entry::Text(String::from("0x1F")),
			Entry::Text(String::new()),
			Entry::Text(String::from(" -2.5 ")),
		];
		assert_eq!(
			insert_sql(&t, &cols, &entries),
			"INSERT INTO \"main\".\"genres\"\n(\"id\", \"name\", \"rate\", \"code\", \"x\")\nVALUES \
			 ('inf', NULL, '0x1F', '',  -2.5 );"
		);
	}

	#[test]
	fn insert_preview_with_nothing_entered_uses_default_values() {
		let t = ObjectId::new("aux", "t");
		let mut generated = col("g", "INTEGER");
		generated.generated = true;
		let cols = [col("a", "TEXT"), generated];
		assert_eq!(
			insert_sql(&t, &cols, &[Entry::Default, Entry::Default]),
			"INSERT INTO \"aux\".\"t\" DEFAULT VALUES;"
		);
		// Generated columns are never written.
		assert_eq!(
			insert_sql(&t, &cols, &[Entry::Default, Entry::Text(String::from("1"))]),
			"INSERT INTO \"aux\".\"t\" DEFAULT VALUES;"
		);
		assert_eq!(insert_sql(&t, &[], &[]), "INSERT INTO \"aux\".\"t\" DEFAULT VALUES;");
	}

	#[test]
	fn numbers_read_like_qt_to_double() {
		for yes in ["0", "-1", "+3.5", ".5", "5.", "1E-3", " 12 "] {
			assert!(numeric(yes), "{yes}");
		}
		for no in ["", "1,5", "nan", "infinity", "1e", "--1", "12abc", "0x10"] {
			assert!(!numeric(no), "{no}");
		}
	}
}
