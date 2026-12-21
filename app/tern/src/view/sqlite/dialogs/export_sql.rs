//! Export SQL (DB4S `ExportSqlDialog` → `DBBrowserDB::dump`): main's
//! tables written as a SQL script by
//! `stencil_db::sqlite::export::dump_to_file`.
//!
//! The tables are a checkable list (all checked, or only those the
//! caller names, as DB4S preselects the browsed table) beside the dump's
//! options: what to export (everything, schema only, data only), what the
//! script does with an existing schema (keep it: `CREATE TABLE IF NOT
//! EXISTS`; overwrite it: `DROP TABLE`, then `CREATE TABLE`), whether the
//! `CREATE` statements are written as SQLite stored them, column names
//! in each `INSERT INTO` and several rows per `INSERT`. Options that do
//! nothing for the chosen export are disabled (DB4S hides the old-schema
//! choice for data only). A sketch of the script follows every change.
//! The list holds main's tables, then its views (DB4S lists both;
//! internal `sqlite_*` tables, which are never dumped, left out). Any
//! checked item starts the dump; as in DB4S's `dump`, views are always
//! written whatever is checked, and indices and triggers come with their
//! table.
//!
//! World words (`sqlite dialogs …` while it is open) are `Verb`'s, the
//! table list's `Check`'s among them; `sqlite dialogs accept PATH` writes
//! PATH without asking.

use std::{
	fmt::Write as _,
	path::{Path, PathBuf},
};

use stencil_db::sqlite::{
	export::{DumpOptions, DumpWhat},
	ident::{self, ObjectId},
	ops::{Op, Reply},
	schema::Schema,
};
use stencil_i18n::tr;
use stencil_kit::{
	CheckAction, Checkbox, CheckboxHandle, Dialog, DialogHandle, DialogSize, Select, SelectAction,
	SelectOption, ToastLevel,
	form::{self, FormRow},
	toast_level,
};
use stencil_ui::{Document, NodeId, ui};
#[cfg(native)]
use stencil_window::grammar::{Grammar, OnOff};
use stencil_window::system::{DialogResult, FileFilter, SaveDialog};
use tern_icons::Icon;

use super::{
	Open,
	export_data::{Picker, Picks},
};
#[cfg(native)]
use super::{Words, export_data::Check};
use crate::{settings::sqlite::DialogMemory, view::Tern};

/// The dump's options as chosen (DB4S `exportsql/*`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct DumpChoices {
	/// Everything, schema only or data only.
	pub(super) what:            DumpWhat,
	/// Keep column names in INSERT INTO.
	pub(super) column_names:    bool,
	/// Multiple rows (VALUES) per INSERT statement.
	pub(super) multi_row:       bool,
	/// Keep original CREATE statements.
	pub(super) keep_original:   bool,
	/// Keep old schema (CREATE TABLE IF NOT EXISTS), else overwrite it.
	pub(super) keep_old_schema: bool,
}

/// `what`'s name in settings, `state` and world words.
const fn what_code(what: DumpWhat) -> &'static str {
	match what {
		DumpWhat::Everything => "everything",
		DumpWhat::SchemaOnly => "schema",
		DumpWhat::DataOnly => "data",
	}
}

/// The export named `code` (unknown names: everything).
fn what_of(code: &str) -> Option<DumpWhat> {
	match code {
		"everything" => Some(DumpWhat::Everything),
		"schema" => Some(DumpWhat::SchemaOnly),
		"data" => Some(DumpWhat::DataOnly),
		_ => None,
	}
}

impl DumpChoices {
	/// The remembered choices.
	pub(super) fn remembered(memory: &DialogMemory) -> Self {
		Self {
			what:            what_of(&memory.sql_what).unwrap_or_default(),
			column_names:    memory.sql_column_names,
			multi_row:       memory.sql_multi_row,
			keep_original:   memory.sql_keep_original,
			keep_old_schema: memory.sql_keep_old_schema,
		}
	}

	/// Writes them to the dialogs' memory.
	pub(super) fn remember(self, memory: &mut DialogMemory) {
		what_code(self.what).clone_into(&mut memory.sql_what);
		memory.sql_column_names = self.column_names;
		memory.sql_multi_row = self.multi_row;
		memory.sql_keep_original = self.keep_original;
		memory.sql_keep_old_schema = self.keep_old_schema;
	}

	/// The engine's options for dumping `tables` (main's, by name).
	pub(super) const fn options(self, tables: Vec<String>) -> DumpOptions {
		DumpOptions {
			tables,
			what: self.what,
			column_names_in_insert: self.column_names,
			multi_row_insert: self.multi_row,
			keep_original_create: self.keep_original,
			keep_old_schema: self.keep_old_schema,
		}
	}

	/// Whether the dump writes `CREATE` statements (the schema options
	/// matter).
	pub(super) const fn schema(self) -> bool {
		matches!(self.what, DumpWhat::Everything | DumpWhat::SchemaOnly)
	}

	/// Whether the dump writes `INSERT` statements (the data options
	/// matter).
	pub(super) const fn data(self) -> bool {
		matches!(self.what, DumpWhat::Everything | DumpWhat::DataOnly)
	}
}

/// A sketch of the script the dump writes for `first` (a table's name
/// and its dumped columns) and `more` other tables: the statements' shape
/// with `…` for definitions and values.
pub(super) fn sketch(c: DumpChoices, first: Option<(&str, &[String])>, more: usize) -> String {
	let mut out = String::from("BEGIN TRANSACTION;\n");
	let Some((name, columns)) = first else {
		if c.schema() {
			out.push_str("-- views: CREATE …;\n");
		}
		out.push_str("COMMIT;\n");
		return out;
	};
	let table = ident::quote(name);
	if c.schema() {
		if !c.keep_old_schema {
			writeln!(out, "DROP TABLE IF EXISTS {table};").ok();
		}
		let exists = if c.keep_old_schema {
			" IF NOT EXISTS"
		} else {
			""
		};
		writeln!(out, "CREATE TABLE{exists} {table} (…);").ok();
	}
	if c.data() {
		let names = if c.column_names {
			format!(
				" ({})",
				columns
					.iter()
					.map(|n| ident::quote(n))
					.collect::<Vec<_>>()
					.join(",")
			)
		} else {
			String::new()
		};
		if c.multi_row {
			writeln!(out, "INSERT INTO {table}{names} VALUES (…),\n (…);").ok();
		} else {
			writeln!(
				out,
				"INSERT INTO {table}{names} VALUES (…);\nINSERT INTO {table}{names} VALUES (…);"
			)
			.ok();
		}
	}
	if more > 0 {
		writeln!(out, "-- the same for {more} more table{}", if more == 1 { "" } else { "s" }).ok();
	}
	if c.schema() {
		let drops = if c.keep_old_schema { "" } else { "DROP …; " };
		writeln!(out, "-- views, indices, triggers: {drops}CREATE …;").ok();
	}
	out.push_str("COMMIT;\n");
	out
}

/// The tables Export SQL lists: main's, sorted, internal ones left out.
fn listed(schema: &Schema) -> Vec<(ObjectId, bool)> {
	schema.objects("main").map_or_default(|o| {
		o.tables
			.keys()
			.filter(|n| {
				!n.get(..7)
					.is_some_and(|p| p.eq_ignore_ascii_case("sqlite_"))
			})
			.map(|n| (ObjectId::main(n.clone()), false))
			.chain(o.views.keys().map(|n| (ObjectId::main(n.clone()), true)))
			.collect()
	})
}

/// The columns the dump writes for each of main's tables (generated ones
/// left out), for the sketch.
fn dumped_columns(schema: &Schema) -> Vec<(String, Vec<String>)> {
	schema.objects("main").map_or_default(|o| {
		o.tables
			.values()
			.map(|t| {
				(
					t.name.clone(),
					t.fields
						.iter()
						.filter(|f| f.generated.is_none())
						.map(|f| f.name.clone())
						.collect(),
				)
			})
			.collect()
	})
}

/// The options' controls.
struct Controls {
	/// Export everything / schema only / data only select node.
	what:          NodeId,
	/// Keep / overwrite the old schema select node.
	old_schema:    NodeId,
	/// Its row.
	old_row:       FormRow,
	/// Keep original CREATE statements.
	keep_original: CheckboxHandle,
	/// Keep column names in INSERT INTO.
	column_names:  CheckboxHandle,
	/// Multiple rows per INSERT.
	multi_row:     CheckboxHandle,
}

/// The open Export SQL dialog.
pub(super) struct ExportSql {
	/// The kit dialog.
	pub(super) handle: DialogHandle,
	/// The block.
	id:                u64,
	/// The table list.
	picker:            Picker,
	/// The options.
	choices:           DumpChoices,
	/// Their controls.
	controls:          Controls,
	/// The script's sketch.
	sketch:            NodeId,
	/// Each table's dumped columns, for the sketch.
	columns:           Vec<(String, Vec<String>)>,
	/// The schema version the list shows.
	seq:               u64,
}

impl Picks for ExportSql {
	fn handle(&self) -> DialogHandle {
		self.handle
	}

	fn picker(&mut self) -> Option<&mut Picker> {
		Some(&mut self.picker)
	}

	fn picked(ui: &mut Document, d: &mut Self) {
		d.show(ui);
	}
}

impl ExportSql {
	/// The checked objects' names (tables and views).
	fn picked(&self) -> Vec<String> {
		self.picker.selected().into_iter().map(|o| o.name).collect()
	}

	/// The checked tables' names (views are dumped regardless).
	fn tables(&self) -> Vec<String> {
		self
			.picked()
			.into_iter()
			.filter(|n| self.columns.iter().any(|(t, _)| t == n))
			.collect()
	}

	/// The sketch of the script for the current choices.
	fn sketch_text(&self) -> String {
		let tables = self.tables();
		let first = tables.first().map(|t| {
			let columns = self
				.columns
				.iter()
				.find(|(n, _)| n == t)
				.map_or_default(|(_, c)| c.as_slice());
			(t.as_str(), columns)
		});
		sketch(self.choices, first, tables.len().saturating_sub(1))
	}

	/// Shows the choices in their controls, disables what doesn't apply
	/// and redraws the sketch.
	fn show(&self, ui: &mut Document) {
		let c = &self.controls;
		let schema = self.choices.schema();
		let data = self.choices.data();
		let what_code = match self.choices.what {
			DumpWhat::Everything => "all",
			DumpWhat::SchemaOnly => "schema",
			DumpWhat::DataOnly => "data",
		};
		Select::set_value(ui, c.what, Some(what_code.to_owned()));
		Select::set_value(
			ui,
			c.old_schema,
			Some(
				if self.choices.keep_old_schema {
					"keep"
				} else {
					"overwrite"
				}
				.to_owned(),
			),
		);
		Select::set_disabled(ui, c.old_schema, !schema);
		c.old_row.set_disabled(ui, !schema);
		c.keep_original.set_state(ui, self.choices.keep_original);
		c.keep_original.set_disabled(ui, !schema);
		c.column_names.set_state(ui, self.choices.column_names);
		c.column_names.set_disabled(ui, !data);
		c.multi_row.set_state(ui, self.choices.multi_row);
		c.multi_row.set_disabled(ui, !data);
		ui.set_text(self.sketch, &self.sketch_text());
	}
}

/// Changes block `id`'s Export SQL choices with `f`.
fn edit(app: &mut Tern, id: u64, f: impl FnOnce(&mut DumpChoices)) {
	super::with::<ExportSql, _>(app, id, |ui, d| {
		f(&mut d.choices);
		d.show(ui);
	});
	app.render();
}

/// Opens Export SQL in block `id` with `tables` checked (empty: all).
pub(super) fn open(app: &mut Tern, id: u64, tables: Vec<String>) {
	let Some(view) = app
		.stage
		.registered::<crate::view::sqlite::SqliteView>(id)
		.filter(|v| v.is_open())
	else {
		return;
	};
	let schema = std::sync::Arc::clone(&view.schema);
	let seq = view.schema_seq;
	let choices = DumpChoices::remembered(&app.session.settings.sqlite.dialogs);
	let database = super::block(app, id).map_or_default(|b| b.name().to_owned());
	let dialog = Dialog::new(tr!("sqlite.dialogs_export_sql.export_sql"))
		.subtitle(database)
		.icon(Icon::Database)
		.size(DialogSize::Lg)
		.primary(tr!("sqlite.dialogs_export_sql.export"), move |doc: &mut Document| {
			crate::view::defer(doc, move |app| accept(app, id, None));
		});
	let Some(handle) = super::open_dialog(app, id, dialog) else {
		return;
	};
	let ui = &mut app.ui;
	let root = ui!(retain ui, handle.body => <div class="sq-ex sq-es"/>);
	let selected = |o: &ObjectId| tables.is_empty() || tables.contains(&o.name);
	let picker = Picker::mount::<ExportSql>(
		ui,
		root,
		id,
		"Tables",
		listed(&schema),
		&selected,
		tr!("sqlite.dialogs_export_sql.no_tables_or_views_to_export"),
	);
	let opts = ui!(retain ui, root => <div class="sq-ex-opts"/>);

	let rows = form::section(ui, opts, None);
	let row = form::row(ui, rows, &tr!("sqlite.dialogs_export_sql.export_2"));
	let what_val = match choices.what {
		DumpWhat::Everything => "all",
		DumpWhat::SchemaOnly => "schema",
		DumpWhat::DataOnly => "data",
	};
	let what = ui.mount_component::<Select>(
		row.control,
		Select::default()
			.label(tr!("sqlite.dialogs_export_sql.what_to_export"))
			.options(vec![
				SelectOption::new("all".into(), tr!("sqlite.dialogs_export_sql.everything"))
					.detail(tr!("sqlite.dialogs_export_sql.schema_and_data")),
				SelectOption::new("schema".into(), tr!("sqlite.dialogs_export_sql.schema_only"))
					.detail("CREATE"),
				SelectOption::new("data".into(), tr!("sqlite.dialogs_export_sql.data_only"))
					.detail("INSERT"),
			])
			.value(what_val.to_owned()),
	);
	ui.on_action(what, move |doc, act: &SelectAction| {
		let SelectAction::Change(v) = act;
		let w = match v.as_str() {
			"schema" => DumpWhat::SchemaOnly,
			"data" => DumpWhat::DataOnly,
			_ => DumpWhat::Everything,
		};
		crate::view::defer(doc, move |app| edit(app, id, |c| c.what = w));
		true
	});

	let rows = form::section(ui, opts, Some(&tr!("sqlite.dialogs_export_sql.schema")));
	let old_row = form::row(ui, rows, &tr!("sqlite.dialogs_export_sql.old_schema"));
	let old_schema = ui.mount_component::<Select>(
		old_row.control,
		Select::default()
			.label(tr!("sqlite.dialogs_export_sql.old_schema"))
			.options(vec![
				SelectOption::new("keep".into(), tr!("sqlite.dialogs_export_sql.keep_old_schema"))
					.detail("CREATE TABLE IF NOT EXISTS"),
				SelectOption::new(
					"overwrite".into(),
					tr!("sqlite.dialogs_export_sql.overwrite_old_schema"),
				)
				.detail(tr!("sqlite.dialogs_export_sql.drop_table_then_create_table")),
			])
			.value(
				if choices.keep_old_schema {
					"keep"
				} else {
					"overwrite"
				}
				.to_owned(),
			),
	);
	ui.on_action(old_schema, move |doc, act: &SelectAction| {
		let SelectAction::Change(v) = act;
		let keep = v == "keep";
		crate::view::defer(doc, move |app| edit(app, id, |c| c.keep_old_schema = keep));
		true
	});
	let row = form::bare(ui, rows);
	let keep_original = Checkbox::<()>::default()
		.label(tr!("sqlite.dialogs_export_sql.keep_original_create_statements"))
		.title(tr!("sqlite.dialogs_export_sql.write_each_create_as_sqlite_stored_it"))
		.checked(choices.keep_original)
		.render(ui, row.control);
	ui.on_action(keep_original.root, move |doc, act: &CheckAction| {
		let CheckAction::Changed(on) = *act;
		crate::view::defer(doc, move |app| edit(app, id, |c| c.keep_original = on));
		true
	});

	let rows = form::section(ui, opts, Some(&tr!("sqlite.dialogs_export_sql.data")));
	let row = form::bare(ui, rows);
	let column_names = Checkbox::<()>::default()
		.label(tr!("sqlite.dialogs_export_sql.keep_column_names_in_insert_into"))
		.checked(choices.column_names)
		.render(ui, row.control);
	ui.on_action(column_names.root, move |doc, act: &CheckAction| {
		let CheckAction::Changed(on) = *act;
		crate::view::defer(doc, move |app| edit(app, id, |c| c.column_names = on));
		true
	});
	let row = form::bare(ui, rows);
	let multi_row = Checkbox::<()>::default()
		.label(tr!("sqlite.dialogs_export_sql.multiple_rows_values_per_insert_statement"))
		.checked(choices.multi_row)
		.render(ui, row.control);
	ui.on_action(multi_row.root, move |doc, act: &CheckAction| {
		let CheckAction::Changed(on) = *act;
		crate::view::defer(doc, move |app| edit(app, id, |c| c.multi_row = on));
		true
	});
	form::help(
		ui,
		opts,
		&tr!("sqlite.dialogs_export_sql.views_are_always_included_indices_and_triggers"),
	);
	let mut sketch = NodeId::default();
	let _ = ui!(retain ui, opts =>
		<div class="sq-es-sketch">
			<span class="sq-sql-label">{tr!("sqlite.dialogs_export_sql.script")}</span>
			<pre ref={&mut sketch} class="sq-sql" aria-label={tr!("sqlite.dialogs_export_sql.what_the_script_looks_like")}/>
		</div>
	);
	let controls = Controls { what, old_schema, old_row, keep_original, column_names, multi_row };
	let columns = dumped_columns(&schema);
	let d = ExportSql { handle, id, picker, choices, controls, sketch, columns, seq };
	d.show(ui);
	handle.focus_first(ui);
	super::put(app, id, Open::Sql(Box::new(d)));
	app.render();
}

/// Re-lists the tables when the schema changed (`seq` is the view's).
pub(super) fn sync(ui: &mut Document, d: &mut ExportSql, schema: &Schema, seq: u64) {
	if d.seq == seq {
		return;
	}
	d.seq = seq;
	d.columns = dumped_columns(schema);
	let id = d.id;
	d.picker.relist::<ExportSql>(ui, id, listed(schema));
	d.show(ui);
}

/// Where a native dialog's answer goes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Asked {
	/// The script's file.
	File,
}

/// Export…: checks the selection, then asks for the file (or writes
/// `path`).
pub(super) fn accept(app: &mut Tern, id: u64, path: Option<PathBuf>) {
	let Some(d) = super::get::<ExportSql>(app, id) else {
		return;
	};
	let tables = d.picked();
	let all = tables.len() == d.picker.len();
	if tables.is_empty() {
		super::error(
			app,
			id,
			Some(&tr!("sqlite.dialogs_export_sql.please_select_at_least_one_table_or")),
		);
		return;
	}
	if let Some(path) = path {
		start(app, id, path);
		return;
	}
	// DB4S proposes the table's name for one table, the database's for all.
	let db = super::block(app, id)
		.and_then(|b| b.target.path())
		.map(Path::to_path_buf);
	let (name, directory) = match (tables.as_slice(), &db) {
		([one], _) => (Some(format!("{one}.sql")), None),
		(_, Some(db)) if all => (
			db.file_name().map(|n| format!("{}.sql", n.display())),
			db.parent().map(Path::to_path_buf),
		),
		_ => (None, None),
	};
	// A browser tab downloads the dump under that name.
	if cfg!(wasm) {
		start(app, id, PathBuf::from(name.unwrap_or_else(|| String::from("dump.sql"))));
		return;
	}
	let filter = |name: &str, ext: &str| FileFilter {
		name:       name.to_owned(),
		extensions: vec![ext.to_owned()],
	};
	let dialog = SaveDialog {
		title: Some(tr!("sqlite.dialogs_export_sql.choose_a_filename_to_export").into_owned()),
		button: Some(tr!("sqlite.dialogs_export_sql.export_2").into_owned()),
		name,
		directory,
		filters: vec![
			filter(&tr!("sqlite.dialogs_export_sql.sql_files"), "sql"),
			filter(&tr!("sqlite.dialogs_export_sql.text_files"), "txt"),
			filter(&tr!("sqlite.dialogs_export_sql.all_files"), "*"),
		],
		..SaveDialog::default()
	};
	super::ask_save(app, id, dialog, super::Asked::Dump(Asked::File));
}

/// The save dialog answered: the export starts (a cancel keeps the
/// dialog open).
pub(super) fn answer(app: &mut Tern, id: u64, asked: Asked, result: &DialogResult) {
	let (Asked::File, DialogResult::Save(Some(path))) = (asked, result) else {
		return;
	};
	if super::get::<ExportSql>(app, id).is_none() {
		return;
	}
	super::note_dir(app, path.parent().unwrap_or(path));
	start(app, id, path.clone());
}

/// Remembers the options and writes the dump to `path`.
fn start(app: &mut Tern, id: u64, path: PathBuf) {
	let Some(d) = super::get::<ExportSql>(app, id) else {
		return;
	};
	let choices = d.choices;
	let options = choices.options(d.tables());
	choices.remember(&mut app.session.settings.sqlite.dialogs);
	app.session.save_settings();
	super::error(app, id, None);
	let file = path
		.file_name()
		.map_or_default(|n| n.to_string_lossy().into_owned());
	let (dest, transfer) = super::export_dest(app, id, &path);
	let op = Op::Dump { options, dest };
	super::job(
		app,
		id,
		&tr!("sqlite.dialogs_export_sql.exporting_file", file = stencil_i18n::Arg::display(&(file))),
		op,
		move |app: &mut Tern, id, reply| {
			let result = match reply {
				Reply::Exported(results) => results.into_iter().next(),
				_ => None,
			};
			let result = result.unwrap_or_else(|| {
				Err(Some(tr!("sqlite.dialogs_export_sql.the_export_didn_t_run").into_owned()))
			});
			let result = super::deliver(app, id, transfer, &path, result);
			landed(app, id, &path, result);
		},
	);
}

/// The dump finished (`Err(None)`: stopped).
fn landed(app: &mut Tern, id: u64, path: &Path, result: Result<u64, Option<String>>) {
	match result {
		Ok(_) => {
			super::close(app, id);
			toast_level(
				&mut app.ui,
				ToastLevel::Success,
				&tr!("sqlite.dialogs_export_sql.export_completed"),
				&crate::session::display_path(path),
			);
		},
		Err(None) => {
			toast_level(
				&mut app.ui,
				ToastLevel::Info,
				&tr!("sqlite.dialogs_export_sql.export_cancelled_or_failed"),
				&tr!("sqlite.dialogs_export_sql.stopped_nothing_was_written"),
			);
		},
		Err(Some(message)) => {
			tracing::warn!(path = %path.display(), "SQL export failed");
			super::error(app, id, Some(&message));
			toast_level(
				&mut app.ui,
				ToastLevel::Error,
				&tr!("sqlite.dialogs_export_sql.export_cancelled_or_failed"),
				&message,
			);
		},
	}
	app.render();
}

/// The dialog's world words (see the module docs).
#[cfg(native)]
pub(super) fn command(app: &mut Tern, id: u64, words: &Words) -> Result<(), String> {
	let change: Box<dyn FnOnce(&mut DumpChoices)> = match words.read::<Verb>()? {
		Verb::Check(check) => {
			let done = super::with::<ExportSql, _>(app, id, |ui, d| {
				let r = d.picker.check(ui, &check);
				d.handle.set_error(ui, None);
				d.show(ui);
				r
			});
			app.render();
			return done.unwrap_or_else(|| {
				Err(tr!("sqlite.dialogs_export_sql.export_sql_isn_t_open").into_owned())
			});
		},
		Verb::Everything => Box::new(|c| c.what = DumpWhat::Everything),
		Verb::Schema => Box::new(|c| c.what = DumpWhat::SchemaOnly),
		Verb::Data => Box::new(|c| c.what = DumpWhat::DataOnly),
		Verb::ColumnNames(on) => Box::new(move |c| c.column_names = on.on()),
		Verb::MultiRow(on) => Box::new(move |c| c.multi_row = on.on()),
		Verb::KeepOriginal(on) => Box::new(move |c| c.keep_original = on.on()),
		Verb::KeepSchema(on) => Box::new(move |c| c.keep_old_schema = on.on()),
	};
	if super::get::<ExportSql>(app, id).is_none() {
		return Err(tr!("sqlite.dialogs_export_sql.export_sql_isn_t_open").into_owned());
	}
	edit(app, id, change);
	Ok(())
}

/// The dialog's world words: the words after `sqlite dialogs` while it is
/// open.
#[cfg(native)]
#[derive(Clone, Debug, PartialEq, Eq, Grammar)]
enum Verb {
	/// The table list's words.
	#[op(flatten)]
	Check(Check),
	/// Exports the schema and the data.
	#[op("what everything")]
	Everything,
	/// Exports the schema only.
	#[op("what schema")]
	Schema,
	/// Exports the data only.
	#[op("what data")]
	Data,
	/// Turns column names in each `INSERT INTO` on or off.
	#[op("column-names {on}")]
	ColumnNames(OnOff),
	/// Turns several rows per `INSERT` on or off.
	#[op("multi-row {on}")]
	MultiRow(OnOff),
	/// Turns keeping the original `CREATE` statements on or off.
	#[op("keep-original {on}")]
	KeepOriginal(OnOff),
	/// Turns keeping the old schema (`CREATE TABLE IF NOT EXISTS`) on or off.
	#[op("keep-schema {on}")]
	KeepSchema(OnOff),
}

/// What `state` shows of the open dialog.
pub(super) fn state(d: &ExportSql) -> serde_json::Value {
	let c = d.choices;
	serde_json::json!({
		"tables": d.picker.state(),
		"selected": d.picked(),
		"what": what_code(c.what),
		"column_names": c.column_names,
		"multi_row": c.multi_row,
		"keep_original": c.keep_original,
		"keep_old_schema": c.keep_old_schema,
		"schema_options": c.schema(),
		"data_options": c.data(),
		"sketch": d.sketch_text(),
	})
}

#[cfg(test)]
mod tests {
	use stencil_db::sqlite::{
		conn::{Conn, OpenOptions, Source, Target},
		export::{self, DumpOptions, DumpWhat},
	};

	use super::{DumpChoices, dumped_columns, listed, sketch};
	use crate::settings::sqlite::DialogMemory;

	fn db() -> Conn {
		let mut conn = Conn::new();
		conn.open(Target::Memory, &OpenOptions::default()).unwrap();
		conn
			.execute_clean(
				"CREATE TABLE b(id INTEGER PRIMARY KEY AUTOINCREMENT, v TEXT, w INTEGER GENERATED \
				 ALWAYS AS (id * 2));
			INSERT INTO b(v) VALUES('x'), ('it''s'), (NULL);
			CREATE TABLE a(k);
			INSERT INTO a VALUES(1.5), (X'00');
			CREATE VIEW vb AS SELECT v FROM b;
			CREATE INDEX b_v ON b(v);",
				Source::App,
			)
			.unwrap();
		conn.reload_schema().unwrap();
		conn
	}

	fn dumped(conn: &Conn, options: &DumpOptions) -> Vec<u8> {
		let mut out = Vec::new();
		export::dump(conn, options, &mut out, &mut |_| true).unwrap();
		out
	}

	#[test]
	fn remembered_choices_round_trip_and_map_to_dump_options() {
		let memory = DialogMemory {
			sql_what: String::from("data"),
			sql_column_names: true,
			sql_multi_row: true,
			sql_keep_original: true,
			sql_keep_old_schema: false,
			..DialogMemory::default()
		};
		let c = DumpChoices::remembered(&memory);
		assert_eq!(c.options(vec![String::from("b")]), DumpOptions {
			tables:                 vec![String::from("b")],
			what:                   DumpWhat::DataOnly,
			column_names_in_insert: true,
			multi_row_insert:       true,
			keep_original_create:   true,
			keep_old_schema:        false,
		});
		let mut back = DialogMemory::default();
		c.remember(&mut back);
		assert_eq!(DumpChoices::remembered(&back), c);
		assert_eq!(back.sql_what, "data");
		// Defaults are DB4S's: everything, keep the old schema.
		let d = DumpChoices::remembered(&DialogMemory::default());
		assert_eq!(d.options(Vec::new()), DumpOptions::default());
		assert_eq!(
			DumpChoices::remembered(&DialogMemory {
				sql_what: String::from("?"),
				..DialogMemory::default()
			})
			.what,
			DumpWhat::Everything
		);
	}

	#[test]
	fn only_relevant_options_stay_enabled() {
		let c = |what| DumpChoices { what, ..DumpChoices::remembered(&DialogMemory::default()) };
		assert_eq!((c(DumpWhat::Everything).schema(), c(DumpWhat::Everything).data()), (true, true));
		assert_eq!((c(DumpWhat::SchemaOnly).schema(), c(DumpWhat::SchemaOnly).data()), (true, false));
		assert_eq!((c(DumpWhat::DataOnly).schema(), c(DumpWhat::DataOnly).data()), (false, true));
	}

	/// What the dialog's choices dump is byte-identical to the engine's
	/// dump with the same options spelled out, for every combination.
	#[test]
	fn dumps_match_the_engine_byte_for_byte() {
		let conn = db();
		for what in [DumpWhat::Everything, DumpWhat::SchemaOnly, DumpWhat::DataOnly] {
			for bits in 0..16u8 {
				let flag = |i: u8| bits & (1 << i) != 0;
				let c = DumpChoices {
					what,
					column_names: flag(0),
					multi_row: flag(1),
					keep_original: flag(2),
					keep_old_schema: flag(3),
				};
				let tables = vec![String::from("a"), String::from("b")];
				let spelled = DumpOptions {
					tables: tables.clone(),
					what,
					column_names_in_insert: flag(0),
					multi_row_insert: flag(1),
					keep_original_create: flag(2),
					keep_old_schema: flag(3),
				};
				let dir = tempfile::tempdir().unwrap();
				let path = dir.path().join("db.sql");
				export::dump_to_file(&conn, &c.options(tables), &path, &mut |_| true).unwrap();
				assert_eq!(std::fs::read(&path).unwrap(), dumped(&conn, &spelled), "{c:?}");
			}
		}
	}

	#[test]
	fn lists_main_tables_sorted_without_internal_ones() {
		let conn = db();
		let names: Vec<String> = listed(conn.schema())
			.into_iter()
			.map(|(o, _)| o.name)
			.collect();
		assert_eq!(names, ["a", "b", "vb"]);
		assert_eq!(listed(conn.schema()).last().map(|(_, view)| *view), Some(true));
		let columns = dumped_columns(conn.schema());
		assert!(columns.contains(&(String::from("b"), vec![String::from("id"), String::from("v")])));
	}

	#[test]
	fn sketch_follows_the_options() {
		let columns = [String::from("id"), String::from("v")];
		let base = DumpChoices::remembered(&DialogMemory::default());
		assert_eq!(
			sketch(base, Some(("b", &columns)), 0),
			"BEGIN TRANSACTION;\nCREATE TABLE IF NOT EXISTS \"b\" (…);\nINSERT INTO \"b\" VALUES \
			 (…);\nINSERT INTO \"b\" VALUES (…);\n-- views, indices, triggers: CREATE …;\nCOMMIT;\n"
		);
		let c = DumpChoices { what: DumpWhat::DataOnly, column_names: true, multi_row: true, ..base };
		assert_eq!(
			sketch(c, Some(("b", &columns)), 2),
			"BEGIN TRANSACTION;\nINSERT INTO \"b\" (\"id\",\"v\") VALUES (…),\n (…);\n-- the same \
			 for 2 more tables\nCOMMIT;\n"
		);
		let c = DumpChoices { what: DumpWhat::SchemaOnly, keep_old_schema: false, ..base };
		assert_eq!(
			sketch(c, Some(("b", &columns)), 1),
			"BEGIN TRANSACTION;\nDROP TABLE IF EXISTS \"b\";\nCREATE TABLE \"b\" (…);\n-- the same \
			 for 1 more table\n-- views, indices, triggers: DROP …; CREATE …;\nCOMMIT;\n"
		);
		// Only views checked: the dump still writes every view.
		assert_eq!(sketch(base, None, 0), "BEGIN TRANSACTION;\n-- views: CREATE …;\nCOMMIT;\n");
		assert_eq!(
			sketch(DumpChoices { what: DumpWhat::DataOnly, ..base }, None, 0),
			"BEGIN TRANSACTION;\nCOMMIT;\n"
		);
	}

	/// A database holding only a view lists it and dumps it with nothing
	/// but the view checked.
	#[test]
	fn a_view_only_database_dumps_its_views() {
		let mut conn = Conn::new();
		conn.open(Target::Memory, &OpenOptions::default()).unwrap();
		conn
			.execute_clean("CREATE VIEW v AS SELECT 1;", Source::App)
			.unwrap();
		conn.reload_schema().unwrap();
		assert_eq!(listed(conn.schema()), [(stencil_db::sqlite::ident::ObjectId::main("v"), true)]);
		let c = DumpChoices::remembered(&DialogMemory::default());
		let out = String::from_utf8(dumped(&conn, &c.options(Vec::new()))).unwrap();
		assert!(out.contains("CREATE VIEW"), "{out}");
	}
}
