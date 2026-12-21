//! Import ▸ Database from SQL file… (DB4S `importDatabaseFromSQL`): a
//! script run into the open database (revertible: Write Changes keeps it,
//! a failure rolls it back) or into a new database file, created as a new
//! SQLite block beside this one, that runs it once it has opened.
//!
//! The run (`stencil_db::sqlite::import::import_sql` on the block's engine)
//! reads the file (a byte-order mark decides its encoding and is dropped),
//! defers foreign keys for the script, runs it with progress and Stop,
//! puts `defer_foreign_keys` back, and the dialog says how it went: `Import
//! completed.`, a warning when `PRAGMA foreign_key_check` finds
//! violations while foreign keys are on, or `Error importing data` with
//! the statement that failed.

use std::path::PathBuf;

use stencil_db::sqlite::{
	import::ImportOutcome,
	ops::{Op, Reply},
	run::Batch,
};
use stencil_i18n::tr;
use stencil_kit::ToastLevel;
use stencil_window::system::{
	DialogResult, FileFilter, MessageBox, MessageKind, OpenDialog, Pick, SaveDialog,
};

use super::{super::Phase, ImportFile};
use crate::{
	session::{
		file::Where,
		sqlite::{Start, Target},
	},
	view::Tern,
};

/// What the native dialogs Import SQL opened ask.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Asked {
	/// Choose a file to import (the open dialog).
	File,
	/// Into a new database or this one? (the script).
	NewDatabase(PathBuf),
	/// Choose a filename to save under (the script).
	Save(PathBuf),
}

/// Scripts waiting for the new database block they go into to open (a
/// field of [`crate::view::sqlite::Sqlite`]).
#[derive(Default)]
pub struct Pending(Vec<(u64, ImportFile)>);

/// Import ▸ Database from SQL file…: asks for the script.
pub(super) fn ask_file(app: &mut Tern, id: u64) {
	let filter = |name: &str, ext: &str| FileFilter {
		name:       name.to_owned(),
		extensions: vec![ext.to_owned()],
	};
	let dialog = OpenDialog {
		title: Some(tr!("sqlite.dialogs_import_sql.choose_a_file_to_import").into_owned()),
		button: Some(tr!("sqlite.dialogs_import_sql.import").into_owned()),
		pick: Pick::Files,
		filters: vec![
			filter(&tr!("sqlite.dialogs_import_sql.sql_files"), "sql"),
			filter(&tr!("sqlite.dialogs_import_sql.text_files"), "txt"),
			filter(&tr!("sqlite.dialogs_import_sql.all_files"), "*"),
		],
		..OpenDialog::default()
	};
	super::ask_open(app, id, dialog, super::Asked::Sql(Asked::File));
}

/// A native dialog answered.
pub(super) fn answer(app: &mut Tern, id: u64, asked: Asked, result: &DialogResult) {
	match (asked, result) {
		(Asked::File, DialogResult::Open { files, blobs }) => {
			// A browser tab's file, or one for a database on another host,
			// goes into this database: a new database's path would be the
			// window's.
			let hosted = app
				.stage
				.registered::<crate::view::sqlite::SqliteView>(id)
				.is_some_and(|v| v.hosted.is_some());
			if let Some(blob) = blobs.first() {
				let script = ImportFile::Contents {
					name:  blob.name.clone(),
					bytes: std::sync::Arc::clone(&blob.bytes),
				};
				start(app, id, script, None);
				return;
			}
			// A file that isn't there cancels (DB4S).
			let Some(script) = files.first().filter(|p| p.is_file()).cloned() else {
				return;
			};
			super::note_dir(app, &script);
			if hosted {
				start(app, id, ImportFile::Window(script), None);
				return;
			}
			let message = MessageBox {
				kind:     MessageKind::Question,
				title:    Some(tr!("sqlite.dialogs_import_sql.import_sql").into_owned()),
				message:  tr!("sqlite.dialogs_import_sql.do_you_want_to_create_a_new").into_owned(),
				detail:   Some(
					tr!("sqlite.dialogs_import_sql.if_you_answer_no_we_will_attempt").into_owned(),
				),
				buttons:  ["Yes", "No", "Cancel"].map(String::from).to_vec(),
				default:  0,
				cancel:   Some(2),
				checkbox: None,
			};
			super::ask_message(app, id, message, super::Asked::Sql(Asked::NewDatabase(script)));
		},
		(Asked::NewDatabase(script), DialogResult::Message { button: 0, .. }) => {
			let name = script.file_stem().map(|s| format!("{}.db", s.display()));
			let filters = super::super::database_filters(&app.session.settings.sqlite);
			let dialog = SaveDialog {
				title: Some(
					tr!("sqlite.dialogs_import_sql.choose_a_filename_to_save_under").into_owned(),
				),
				button: Some(tr!("sqlite.dialogs_import_sql.create").into_owned()),
				name,
				filters,
				..SaveDialog::default()
			};
			super::ask_save(app, id, dialog, super::Asked::Sql(Asked::Save(script)));
		},
		(Asked::NewDatabase(script), DialogResult::Message { button: 1, .. }) => {
			start(app, id, ImportFile::Window(script), None);
		},
		(Asked::Save(script), DialogResult::Save(Some(db))) => {
			super::note_dir(app, db);
			start(app, id, ImportFile::Window(script), Some(db.clone()));
		},
		_ => {},
	}
}

/// Imports `script` into block `id`'s database, or (`new`) into a new
/// database file created as a block beside it; an existing `new` file is
/// refused (DB4S).
pub(super) fn start(app: &mut Tern, id: u64, script: ImportFile, new: Option<PathBuf>) {
	if let ImportFile::Window(path) = &script
		&& !path.is_file()
	{
		let detail = path.to_string_lossy().into_owned();
		stencil_kit::toast_level(
			&mut app.ui,
			ToastLevel::Error,
			&tr!("sqlite.dialogs_import_sql.no_such_file_to_import"),
			&detail,
		);
		return;
	}
	let Some(db) = new else {
		if app
			.stage
			.registered::<crate::view::sqlite::SqliteView>(id)
			.is_some_and(super::super::SqliteView::writable)
		{
			run_script(app, id, script, Batch::Revertible);
		} else {
			stencil_kit::toast_level(
				&mut app.ui,
				ToastLevel::Error,
				&tr!("sqlite.dialogs_import_sql.can_t_import_here"),
				&tr!("sqlite.dialogs_import_sql.the_database_isn_t_open_for_writing"),
			);
		}
		return;
	};
	if db.exists() {
		let message = tr!(
			"sqlite.dialogs_import_sql.file_value_already_exists_please_choose_a",
			value = stencil_i18n::Arg::display(&(db.display()))
		);
		stencil_kit::toast_level(
			&mut app.ui,
			ToastLevel::Error,
			&tr!("sqlite.dialogs_import_sql.can_t_create_the_database"),
			&message,
		);
		return;
	}
	let block = app.session.new_sqlite(
		Target::File { path: db, read_only: false },
		Start::Create,
		Where::Beside,
	);
	app.sqlite.pending.0.push((block, script));
	app.render();
}

/// Starts the import waiting for block `id` once it has opened (from the
/// dialogs' poll); whether one started. A block that failed to open drops
/// it (the block shows why).
pub(super) fn pending(app: &mut Tern, id: u64) -> bool {
	if !app.sqlite.pending.0.iter().any(|(b, _)| *b == id) {
		return false;
	}
	let Some(phase) = app
		.stage
		.registered::<crate::view::sqlite::SqliteView>(id)
		.map(|v| v.phase.clone())
	else {
		return false;
	};
	match phase {
		Phase::Open => {
			let p = &mut app.sqlite.pending.0;
			let script = p
				.iter()
				.position(|(b, _)| *b == id)
				.map(|at| p.remove(at).1);
			match script {
				Some(script) => run_script(app, id, script, Batch::Clean),
				None => false,
			}
		},
		Phase::Failed(_) => {
			app.sqlite.pending.0.retain(|(b, _)| *b != id);
			false
		},
		Phase::Opening | Phase::Closed | Phase::Unhosted(..) => false,
	}
}

/// Runs `script` on block `id`'s engine as a job (the engine reads the
/// file, uploaded to its host first when that's another: a byte-order
/// mark picks its encoding).
fn run_script(app: &mut Tern, id: u64, script: ImportFile, mode: Batch) -> bool {
	let name = script
		.shown()
		.file_name()
		.map_or_default(|n| n.to_string_lossy().into_owned());
	let source = match super::engine_source(app, id, &script) {
		Ok(source) => source,
		Err(why) => {
			stencil_kit::toast_level(
				&mut app.ui,
				ToastLevel::Error,
				&tr!("sqlite.dialogs_import_sql.couldn_t_read_the_file"),
				&why,
			);
			return false;
		},
	};
	let title =
		tr!("sqlite.dialogs_import_sql.importing_name", name = stencil_i18n::Arg::display(&(name)));
	let op = Op::SqlImport { source, mode };
	super::job(app, id, &title, op, move |app: &mut Tern, id: u64, reply: Reply| {
		let outcome = match reply {
			Reply::Imported(outcome) => outcome,
			_ => Err(Some(tr!("sqlite.dialogs_import_sql.the_import_didn_t_run").into_owned())),
		};
		landed(app, id, &name, outcome);
	})
}

/// The import landed (`Err(None)`: stopped): says how it went and
/// re-reads the database.
fn landed(app: &mut Tern, id: u64, name: &str, outcome: Result<ImportOutcome, Option<String>>) {
	let ui = &mut app.ui;
	match outcome {
		Ok(ImportOutcome::Sql { violations: true }) => stencil_kit::toast_level(
			ui,
			ToastLevel::Info,
			&tr!("sqlite.dialogs_import_sql.import_completed_some_foreign_key_constraints_are"),
			&tr!("sqlite.dialogs_import_sql.please_fix_them_before_saving"),
		),
		Ok(_) => stencil_kit::toast(ui, &tr!("sqlite.dialogs_import_sql.import_completed"), name),
		Err(None) => stencil_kit::toast_level(
			ui,
			ToastLevel::Info,
			&tr!("sqlite.dialogs_import_sql.import_stopped"),
			name,
		),
		Err(Some(message)) => {
			stencil_kit::toast_level(
				ui,
				ToastLevel::Error,
				&tr!("sqlite.dialogs_import_sql.error_importing_data"),
				&message,
			);
		},
	}
	super::refresh(app, id);
	app.render();
}
