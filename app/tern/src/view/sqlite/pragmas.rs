//! The Edit Pragmas area (DB4S's fourth tab).
//!
//! The main database's 18
//! pragmas DB4S edits, as a form in four groups, each with a line on what
//! it does. Edits wait in the form (changed rows marked, a count in the
//! foot) until Save (⌘⏎), which sets each changed pragma in DB4S's order
//! (`PRAGMA name = 'value'`, committing pending changes first: it asks
//! while there are any; `page_size` and `auto_vacuum` rebuild the file
//! with `VACUUM`) and reads them all back; Reset (⎋) drops the edits.
//! Read-only databases show the values with the controls off.
//!
//! The values are read when the area first shows, whenever the schema or
//! data changed (a `PRAGMA` in Execute SQL), after Save, and on Refresh
//! (F5 / ⌘R); `case_sensitive_like` can't be read, so the engine probes
//! it.

mod phone;

use std::{borrow::Cow, collections::HashMap, hash::BuildHasher};

use stencil_db::sqlite::{
	Value,
	conn::{JOURNAL_MODES, LOCKING_MODES},
	ops::{Op, Reply, Ticket},
};
#[cfg(native)]
use stencil_harness::{CommandError, Settle};
use stencil_i18n::tr;
use stencil_kit::{
	CheckAction, CheckState, Checkbox, NumberAction, NumberField, NumberRange, Select, SelectAction,
	SelectOption,
};
use stencil_ui::{Document, NodeId, RetainedComponent, Tag, ui};
use stencil_window::{
	grammar::Grammar,
	system::{MessageBox, MessageKind},
};
use tern_icons::Icon;

use super::{Inbox, Reload, SqliteView, tools};
use crate::{
	session::sqlite::{Area, SqliteBlock},
	settings::sqlite::SqliteSettings,
	view::{
		Tern,
		keymap::{self, SqliteChord, sqlite::pragmas::Key as Chord},
	},
};

type CopyText = fn() -> Cow<'static, str>;

/// How a pragma is edited.
#[derive(Clone, Copy)]
enum Control {
	/// On (`1`) or off (`0`).
	Check,
	/// One of these values (value, label).
	Choice(&'static [(&'static str, &'static str)]),
	/// A whole number in a range.
	Number {
		/// Smallest.
		min:  i64,
		/// Largest.
		max:  i64,
		/// Its unit.
		unit: CopyText,
	},
}

/// One pragma of the form.
struct Pragma {
	/// Its name in `PRAGMA name`.
	name:    &'static str,
	/// Its label.
	label:   CopyText,
	/// What it does, in a line.
	help:    CopyText,
	/// Its control.
	control: Control,
}

/// The largest 32-bit integer, where SQLite stores these pragmas.
const I32_MAX: i64 = 2_147_483_647;

/// `auto_vacuum`'s choices.
const AUTO_VACUUM: &[(&str, &str)] = &[("0", "None"), ("1", "Full"), ("2", "Incremental")];
/// `journal_mode`'s choices, in [`JOURNAL_MODES`] order.
const JOURNAL: &[(&str, &str)] = &[
	(JOURNAL_MODES[0], "Delete"),
	(JOURNAL_MODES[1], "Truncate"),
	(JOURNAL_MODES[2], "Persist"),
	(JOURNAL_MODES[3], "Memory"),
	(JOURNAL_MODES[4], "WAL"),
	(JOURNAL_MODES[5], "Off"),
];
/// `locking_mode`'s choices, in [`LOCKING_MODES`] order.
const LOCKING: &[(&str, &str)] = &[(LOCKING_MODES[0], "Normal"), (LOCKING_MODES[1], "Exclusive")];
/// `page_size`'s choices.
const PAGE_SIZES: &[(&str, &str)] = &[
	("512", "512 bytes"),
	("1024", "1 KiB"),
	("2048", "2 KiB"),
	("4096", "4 KiB"),
	("8192", "8 KiB"),
	("16384", "16 KiB"),
	("32768", "32 KiB"),
	("65536", "64 KiB"),
];
/// `synchronous`'s choices.
const SYNCHRONOUS: &[(&str, &str)] =
	&[("0", "Off"), ("1", "Normal"), ("2", "Full"), ("3", "Extra")];
/// `temp_store`'s choices.
const TEMP_STORE: &[(&str, &str)] = &[("0", "Default"), ("1", "File"), ("2", "Memory")];

fn choice_label(label: &str) -> Cow<'_, str> {
	match label {
		"1 KiB" => tr!("sqlite.pragmas.1_kib"),
		"16 KiB" => tr!("sqlite.pragmas.16_kib"),
		"2 KiB" => tr!("sqlite.pragmas.2_kib"),
		"32 KiB" => tr!("sqlite.pragmas.32_kib"),
		"4 KiB" => tr!("sqlite.pragmas.4_kib"),
		"512 bytes" => tr!("sqlite.pragmas.512_bytes"),
		"64 KiB" => tr!("sqlite.pragmas.64_kib"),
		"8 KiB" => tr!("sqlite.pragmas.8_kib"),
		"Default" => tr!("sqlite.pragmas.default"),
		"Delete" => tr!("sqlite.pragmas.delete"),
		"Exclusive" => tr!("sqlite.pragmas.exclusive"),
		"Extra" => tr!("sqlite.pragmas.extra"),
		"File" => tr!("sqlite.pragmas.file"),
		"Full" => tr!("sqlite.pragmas.full"),
		"Incremental" => tr!("sqlite.pragmas.incremental"),
		"Memory" => tr!("sqlite.pragmas.memory"),
		"None" => tr!("sqlite.pragmas.none"),
		"Normal" => tr!("sqlite.pragmas.normal"),
		"Off" => tr!("sqlite.pragmas.off"),
		"Persist" => tr!("sqlite.pragmas.persist"),
		"Truncate" => tr!("sqlite.pragmas.truncate"),
		"WAL" => tr!("sqlite.pragmas.wal"),
		_ => Cow::Borrowed(label),
	}
}

/// The form's groups: a title and its pragmas, in the order they show.
const GROUPS: [(CopyText, &[Pragma]); 4] = [
	(|| tr!("sqlite.pragmas.storage"), &[
		Pragma {
			name:    "page_size",
			label:   || tr!("sqlite.pragmas.page_size"),
			help:    || tr!("sqlite.pragmas.the_size_of_each_database_page_changing"),
			control: Control::Choice(PAGE_SIZES),
		},
		Pragma {
			name:    "auto_vacuum",
			label:   || tr!("sqlite.pragmas.auto_vacuum"),
			help:    || tr!("sqlite.pragmas.whether_freed_pages_go_back_to_the"),
			control: Control::Choice(AUTO_VACUUM),
		},
		Pragma {
			name:    "max_page_count",
			label:   || tr!("sqlite.pragmas.max_page_count"),
			help:    || tr!("sqlite.pragmas.the_most_pages_the_database_file_may"),
			control: Control::Number {
				min:  0,
				max:  4_294_967_294,
				unit: || tr!("sqlite.pragmas.pages"),
			},
		},
		Pragma {
			name:    "temp_store",
			label:   || tr!("sqlite.pragmas.temp_store"),
			help:    || tr!("sqlite.pragmas.where_temporary_tables_and_indices_live_as"),
			control: Control::Choice(TEMP_STORE),
		},
		Pragma {
			name:    "secure_delete",
			label:   || tr!("sqlite.pragmas.secure_delete"),
			help:    || tr!("sqlite.pragmas.overwrite_deleted_content_with_zeros"),
			control: Control::Check,
		},
	]),
	(|| tr!("sqlite.pragmas.journal_and_durability"), &[
		Pragma {
			name:    "journal_mode",
			label:   || tr!("sqlite.pragmas.journal_mode"),
			help:    || tr!("sqlite.pragmas.how_transactions_stay_atomic_a_rollback_journal"),
			control: Control::Choice(JOURNAL),
		},
		Pragma {
			name:    "journal_size_limit",
			label:   || tr!("sqlite.pragmas.journal_size_limit"),
			help:    || tr!("sqlite.pragmas.the_most_a_journal_or_wal_file"),
			control: Control::Number { min: -1, max: I32_MAX, unit: || tr!("sqlite.pragmas.bytes") },
		},
		Pragma {
			name:    "wal_autocheckpoint",
			label:   || tr!("sqlite.pragmas.wal_auto_checkpoint"),
			help:    || tr!("sqlite.pragmas.checkpoint_the_write_ahead_log_once_it"),
			control: Control::Number { min: 0, max: I32_MAX, unit: || tr!("sqlite.pragmas.pages") },
		},
		Pragma {
			name:    "synchronous",
			label:   || tr!("sqlite.pragmas.synchronous"),
			help:    || tr!("sqlite.pragmas.how_often_sqlite_waits_for_data_to"),
			control: Control::Choice(SYNCHRONOUS),
		},
		Pragma {
			name:    "locking_mode",
			label:   || tr!("sqlite.pragmas.locking_mode"),
			help:    || tr!("sqlite.pragmas.exclusive_keeps_the_file_locked_from_the"),
			control: Control::Choice(LOCKING),
		},
		Pragma {
			name:    "fullfsync",
			label:   || tr!("sqlite.pragmas.full_fsync"),
			help:    || tr!("sqlite.pragmas.use_f_fullfsync_for_every_sync_on"),
			control: Control::Check,
		},
		Pragma {
			name:    "checkpoint_fullfsync",
			label:   || tr!("sqlite.pragmas.checkpoint_full_fsync"),
			help:    || tr!("sqlite.pragmas.use_f_fullfsync_while_checkpointing_on_macos"),
			control: Control::Check,
		},
	]),
	(|| tr!("sqlite.pragmas.behavior"), &[
		Pragma {
			name:    "foreign_keys",
			label:   || tr!("sqlite.pragmas.foreign_keys"),
			help:    || tr!("sqlite.pragmas.enforce_foreign_key_constraints"),
			control: Control::Check,
		},
		Pragma {
			name:    "recursive_triggers",
			label:   || tr!("sqlite.pragmas.recursive_triggers"),
			help:    || tr!("sqlite.pragmas.let_triggers_fire_other_triggers_themselves_included"),
			control: Control::Check,
		},
		Pragma {
			name:    "ignore_check_constraints",
			label:   || tr!("sqlite.pragmas.ignore_check_constraints"),
			help:    || tr!("sqlite.pragmas.skip_check_constraints_when_writing"),
			control: Control::Check,
		},
		Pragma {
			name:    "case_sensitive_like",
			label:   || tr!("sqlite.pragmas.case_sensitive_like"),
			help:    || tr!("sqlite.pragmas.make_like_match_letter_case_exactly"),
			control: Control::Check,
		},
		Pragma {
			name:    "automatic_index",
			label:   || tr!("sqlite.pragmas.automatic_index"),
			help:    || tr!("sqlite.pragmas.let_sqlite_build_temporary_indices_for_queries"),
			control: Control::Check,
		},
	]),
	(|| tr!("sqlite.pragmas.application"), &[Pragma {
		name:    "user_version",
		label:   || tr!("sqlite.pragmas.user_version"),
		help:    || tr!("sqlite.pragmas.a_number_for_the_application_s_own"),
		control: Control::Number { min: -I32_MAX - 1, max: I32_MAX, unit: || Cow::Borrowed("") },
	}]),
];

/// The order Save sets changed pragmas in (DB4S `savePragmas`).
pub const SAVE_ORDER: [&str; 18] = [
	"auto_vacuum",
	"automatic_index",
	"checkpoint_fullfsync",
	"foreign_keys",
	"fullfsync",
	"ignore_check_constraints",
	"journal_mode",
	"journal_size_limit",
	"locking_mode",
	"max_page_count",
	"page_size",
	"recursive_triggers",
	"secure_delete",
	"synchronous",
	"temp_store",
	"user_version",
	"wal_autocheckpoint",
	"case_sensitive_like",
];

/// Every pragma, in form order.
fn every() -> impl Iterator<Item = &'static Pragma> {
	GROUPS.iter().flat_map(|(_, p)| p.iter())
}

/// The pragma called `name`.
fn pragma(name: &str) -> Option<&'static Pragma> {
	every().find(|p| p.name == name)
}

/// A pragma's value as the form compares it: integers as digits,
/// journal and locking modes upper case, `NULL` empty.
fn normalize(name: &str, value: &Value) -> String {
	match value {
		Value::Integer(i) => i.to_string(),
		Value::Real(f) => f.to_string(),
		Value::Text(t) if name == "journal_mode" || name == "locking_mode" => t.to_uppercase(),
		Value::Text(t) => t.clone(),
		Value::Null | Value::Blob(_) => String::new(),
	}
}

/// The changed pragmas in Save's order: `(name, value)`.
pub fn ordered<S: BuildHasher>(
	edits: &HashMap<&'static str, String, S>,
) -> Vec<(&'static str, String)> {
	SAVE_ORDER
		.iter()
		.filter_map(|n| edits.get(n).map(|v| (*n, v.clone())))
		.collect()
}

/// Values read from the database.
type Read = Result<Vec<(&'static str, String)>, String>;

/// Actions emitted by [`PragmasPane`] and [`PragmaRow`].
#[derive(Clone)]
enum PragmasAct {
	Refresh,
	Reset,
	Save,
	Edit(&'static str, String),
}

/// Snapshot of state passed into [`PragmasPane`].
#[derive(Clone, PartialEq)]
struct PragmasProps {
	writable:    bool,
	read:        bool,
	failed:      Option<String>,
	values:      Vec<(&'static str, String, bool)>,
	edits_count: usize,
	control_seq: u64,
	save_caps:   String,
	reset_title: String,
	save_title:  String,
}

impl PragmasProps {
	fn row_for(&self, name: &'static str) -> (String, bool) {
		self
			.values
			.iter()
			.find(|(n, ..)| *n == name)
			.map(|(_, v, c)| (v.clone(), *c))
			.unwrap_or_default()
	}
}

/// Persistent state inside [`PragmasPane`].
struct PragmasPaneState {
	props:      PragmasProps,
	phone_root: NodeId,
}

/// Retained root component for `.sq-area.sq-pragmas`.
struct PragmasPane;

impl RetainedComponent for PragmasPane {
	type Action = PragmasAct;
	type Props<'a> = PragmasProps;
	type State = PragmasPaneState;

	fn mount(doc: &mut Document, parent: NodeId, props: Self::Props<'_>) -> (NodeId, Self::State) {
		let root = doc.create(Tag::Section);
		doc.add_class(root, "sq-area");
		doc.add_class(root, "sq-pragmas");
		doc.set_attr(root, "aria-label", tr!("sqlite.pragmas.edit_pragmas"));
		doc.append(parent, root);
		(root, PragmasPaneState { props, phone_root: NodeId::default() })
	}

	fn patch(_doc: &mut Document, _root: NodeId, state: &mut Self::State, props: Self::Props<'_>) {
		state.props = props;
	}

	fn render(doc: &mut Document, root: NodeId, state: &mut Self::State) {
		let p = &state.props;
		let n = p.edits_count;
		let count_text = match n {
			0 if p.writable => tr!("sqlite.pragmas.no_changes").into_owned(),
			0 => String::new(),
			n => tr!("sqlite.pragmas.n_changes", count = n),
		};
		let disabled = (!(n > 0 && p.writable)).then_some("");
		ui!(patch doc, root =>
			<section class="sq-area sq-pragmas" aria-label={tr!("sqlite.pragmas.edit_pragmas")}>
				<div class="sq-pr-scroll">
					<div class="sq-pr-page">
						<div class="sq-pr-top">
							<div class="sq-pr-title">{tr!("sqlite.pragmas.pragmas")}</div>
							<div class="sq-pr-sub">{tr!("sqlite.pragmas.settings_of_the_main_database_changes_apply")}</div>
						</div>
						<div class="sq-note" class:on={!p.writable}>
							<i:lock/><span>{tr!("sqlite.pragmas.opened_read_only_pragmas_can_t_be")}</span>
						</div>
						<div class="sq-pr-skel" class:off={p.read || p.failed.is_some()} aria-hidden="true">
							for idx in 0..8usize, key = idx {
								<div class="sq-pr-skrow"><span class="sk a"/><span class="sk b"/></div>
							}
						</div>
						<div class="sq-pr-err" class:on={p.failed.is_some() && !p.read}>
							<span class="sq-ring bad"><i:warn/></span>
							<div class="sq-empty-t">{tr!("sqlite.pragmas.couldn_t_read_the_pragmas")}</div>
							<div class="sq-err-msg">{p.failed.clone().unwrap_or_default()}</div>
							<button class="btn sm" on:click={PragmasAct::Refresh}>{tr!("sqlite.pragmas.try_again")}</button>
						</div>
						<div class="sq-pr-form" class:off={!p.read}>
							for (gi, (title, pragmas)) in GROUPS.iter().enumerate(), key = gi {
								<div class="sq-pr-group">
									<div class="sq-pr-gt">{title()}</div>
									<div class="sq-pr-list">
										for pr in *pragmas, key = pr.name {
											<PragmaRow props={PragmaRowProps::new(pr, p.row_for(pr.name), p.writable, p.control_seq)}/>
										}
									</div>
								</div>
							}
						</div>
					</div>
				</div>
				<div class="sq-pr-foot">
					<span class="sq-pr-count" class:on={n > 0}>{count_text}</span>
					<span class="sq-sp"/>
					<button class="btn sm quiet" class:off={!p.writable} disabled={disabled}
						title={p.reset_title.clone()} on:click={PragmasAct::Reset}>{tr!("sqlite.pragmas.reset")}</button>
					<button class="btn sm" class:off={!p.writable} disabled={disabled}
						title={p.save_title.clone()} on:click={PragmasAct::Save}>
						{tr!("sqlite.pragmas.save")}<span class="kbd" class:off={p.save_caps.is_empty()}>{p.save_caps.clone()}</span>
					</button>
				</div>
				<div ref={&mut state.phone_root} class="sqq-pr"/>
			</section>
		);
	}
}

/// Props for one pragma row (`PragmaRow`).
#[derive(Clone)]
struct PragmaRowProps {
	pragma:      &'static Pragma,
	value:       String,
	changed:     bool,
	writable:    bool,
	control_seq: u64,
}

impl PragmaRowProps {
	fn new(
		pragma: &'static Pragma,
		(value, changed): (String, bool),
		writable: bool,
		control_seq: u64,
	) -> Self {
		Self { pragma, value, changed, writable, control_seq }
	}

	fn choice(&self, choices: &[(&str, &str)]) -> Select {
		let sel = Select::default()
			.sm(true)
			.label((self.pragma.label)())
			.placeholder("—")
			.options(options(choices, Some(&self.value)))
			.disabled(!self.writable);
		if self.value.is_empty() {
			sel
		} else {
			sel.value(self.value.clone())
		}
	}

	fn number(&self, min: i64, max: i64, unit: CopyText) -> NumberField {
		let num = NumberField::default()
			.sm(true)
			.label((self.pragma.label)())
			.unit(unit())
			.range(NumberRange { min, max, step: 1 })
			.key(self.control_seq)
			.disabled(!self.writable);
		match self.value.parse::<i64>() {
			Ok(v) => num.number(v),
			Err(_) => num.empty(),
		}
	}
}

impl PartialEq for PragmaRowProps {
	fn eq(&self, other: &Self) -> bool {
		self.pragma.name == other.pragma.name
			&& self.value == other.value
			&& self.changed == other.changed
			&& self.writable == other.writable
			&& self.control_seq == other.control_seq
	}
}

/// Retained row component for `.sq-pr-row`.
struct PragmaRow;

impl RetainedComponent for PragmaRow {
	type Action = std::convert::Infallible;
	type Props<'a> = PragmaRowProps;
	type State = PragmaRowProps;

	fn mount(doc: &mut Document, parent: NodeId, props: Self::Props<'_>) -> (NodeId, Self::State) {
		let root = doc.create(Tag::Div);
		doc.add_class(root, "sq-pr-row");
		doc.append(parent, root);
		(root, props)
	}

	fn patch(_doc: &mut Document, _root: NodeId, state: &mut Self::State, props: Self::Props<'_>) {
		*state = props;
	}

	fn render(doc: &mut Document, root: NodeId, state: &mut Self::State) {
		let p = state.pragma;
		let name = p.name;
		let writable = state.writable;
		let value = &state.value;
		ui!(patch doc, root =>
			<div class="sq-pr-row" class:changed={state.changed}>
				<div class="sq-pr-l">
					<div class="sq-pr-lt"><span class="sq-pr-dot"/><span class="sq-pr-label">{(p.label)()}</span><span class="sq-pr-n">{name}</span></div>
					<div class="sq-pr-help">{(p.help)()}</div>
				</div>
				<div class="sq-pr-c">
					match p.control {
						Control::Check => {
							<Checkbox props={Checkbox::<()>::default()
								.aria_label((p.label)())
								.state(if value == "1" { CheckState::On } else { CheckState::Off })
								.disabled(!writable)} on:action={move |doc, node, act: &CheckAction| {
								let CheckAction::Changed(on) = act;
								doc.emit(node, PragmasAct::Edit(name, String::from(if *on { "1" } else { "0" })));
								true
							}}/>
						},
						Control::Choice(choices) => {
							<Select props={state.choice(choices)} on:action={move |doc, node, act: &SelectAction| {
								let SelectAction::Change(v) = act;
								doc.emit(node, PragmasAct::Edit(name, v.clone()));
								true
							}}/>
						},
						Control::Number { min, max, unit } => {
							<NumberField props={state.number(min, max, unit)} on:action={move |doc, node, act: &NumberAction| {
								if let NumberAction::Int(n) = act {
									doc.emit(node, PragmasAct::Edit(name, n.to_string()));
								}
								true
							}}/>
						},
					}
				</div>
			</div>
		);
	}
}

/// The Edit Pragmas area.
pub struct PragmasView {
	/// `.sq-area.sq-pragmas` (`PragmasPane`).
	pub root:    NodeId,
	/// The values last read.
	loaded:      HashMap<&'static str, String>,
	/// Whether anything was read.
	read:        bool,
	/// Edits not saved yet.
	edits:       HashMap<&'static str, String>,
	/// The read's error.
	failed:      Option<String>,
	/// The schema and data sequences last read at.
	at:          Option<(u64, u64)>,
	/// Read again at the next sync.
	stale:       bool,
	/// The read in flight.
	pending:     Option<Ticket>,
	/// Bumped when values or edits change (the phone page repaints).
	version:     u64,
	/// Bumped when database reads, Reset, or `Script::Set` should sync controls.
	control_seq: u64,
	/// The phone's page.
	phone:       phone::Phone,
}

impl PragmasView {
	/// Whether it waits for a job of its own.
	pub const fn busy(&self) -> bool {
		self.pending.is_some()
	}

	/// Takes its read from `inbox`; whether it landed.
	pub fn poll(&mut self, inbox: &mut Inbox) -> bool {
		let Some(reply) = inbox.take(&mut self.pending) else {
			return false;
		};
		let read: Read = match reply {
			Reply::Values(Ok(values)) => Ok(SAVE_ORDER
				.iter()
				.zip(&values)
				.map(|(&name, value)| (name, normalize(name, value)))
				.collect()),
			Reply::Values(Err(e)) => Err(e),
			other => Err(tr!("sqlite.pragmas.unexpected_reply_other", other = format!("{:?}", other))),
		};
		match read {
			Ok(values) => {
				self.loaded = values.into_iter().collect();
				self.read = true;
				self.failed = None;
				let loaded = &self.loaded;
				self.edits.retain(|n, v| loaded.get(n) != Some(v));
			},
			Err(e) => self.failed = Some(e),
		}
		self.version += 1;
		self.control_seq += 1;
		true
	}
}

fn build_props(
	loaded: &HashMap<&'static str, String>,
	edits: &HashMap<&'static str, String>,
	read: bool,
	failed: &Option<String>,
	writable: bool,
	control_seq: u64,
) -> PragmasProps {
	let values = SAVE_ORDER
		.iter()
		.map(|&name| {
			let value = edits
				.get(name)
				.or_else(|| loaded.get(name))
				.cloned()
				.unwrap_or_default();
			(name, value, edits.contains_key(name))
		})
		.collect();
	let save_caps = keymap::label(&keymap::shown_caps(&keymap::Action::Sqlite(
		SqliteChord::Pragmas(Chord::Save),
	)));
	PragmasProps {
		writable,
		read,
		failed: failed.clone(),
		values,
		edits_count: edits.len(),
		control_seq,
		save_caps,
		reset_title: chord_title(Chord::Reset),
		save_title: chord_title(Chord::Save),
	}
}

/// Mounts block `id`'s Edit Pragmas area into `parent`.
pub fn mount(ui: &mut Document, parent: NodeId, id: u64) -> PragmasView {
	let loaded = HashMap::new();
	let edits = HashMap::new();
	let props = build_props(&loaded, &edits, false, &None, true, 0);
	let root = ui.mount_component::<PragmasPane>(parent, props);
	ui.on_action(root, move |doc, act: &PragmasAct| {
		let act = act.clone();
		crate::view::defer(doc, move |app| match act {
			PragmasAct::Refresh => refresh(app, id),
			PragmasAct::Reset => reset(app, id),
			PragmasAct::Save => save(app, id),
			PragmasAct::Edit(name, value) => edit(app, id, name, value),
		});
		true
	});
	let phone_root = ui
		.component_state::<PragmasPane>(root)
		.expect("mounted pragmas pane")
		.phone_root;
	let phone = phone::mount_into(ui, root, phone_root, id);
	PragmasView {
		root,
		loaded,
		read: false,
		edits,
		failed: None,
		at: None,
		stale: false,
		pending: None,
		version: 0,
		control_seq: 0,
		phone,
	}
}

/// Whether block `id`'s Pragmas page shows a choice's picker page (the
/// phone).
pub fn phone_picking(app: &Tern, id: u64) -> bool {
	app.stage
		.registered::<crate::view::sqlite::SqliteView>(id)
		.is_some_and(phone::picking)
}

/// Back from block `id`'s picker page (the phone); whether one showed.
pub fn phone_pop(app: &mut Tern, id: u64) -> bool {
	phone::pop(app, id)
}

/// How many pragma changes wait in `view` (the database sheet's count).
pub fn phone_pending(view: &SqliteView) -> usize {
	view.pragmas.edits.len()
}

/// A chord's tooltip.
fn chord_title(chord: Chord) -> String {
	let caps =
		keymap::label(&keymap::shown_caps(&keymap::Action::Sqlite(SqliteChord::Pragmas(chord))));
	if caps.is_empty() {
		chord.label().into_owned()
	} else {
		format!("{}  {caps}", chord.label())
	}
}

/// `choices` as options, plus `extra` when the database reports a value
/// they don't list.
fn options(choices: &[(&str, &str)], extra: Option<&str>) -> Vec<SelectOption<String>> {
	let mut out: Vec<SelectOption<String>> = choices
		.iter()
		.map(|(v, l)| SelectOption::new((*v).to_owned(), choice_label(l)))
		.collect();
	if let Some(extra) = extra.filter(|e| !e.is_empty() && !choices.iter().any(|(v, _)| v == e)) {
		out.push(SelectOption::new(extra.to_owned(), extra.to_owned()));
	}
	out
}

/// Brings the area up to date: reads the pragmas when needed, then shows
/// the values, the edits and the foot.
pub fn sync(
	ui: &mut Document,
	view: &mut SqliteView,
	_block: &SqliteBlock,
	_settings: &SqliteSettings,
) {
	let at = (view.schema_seq, view.data_seq);
	let p = &mut view.pragmas;
	if (p.stale || p.at != Some(at))
		&& p.pending.is_none()
		&& let Some(db) = &view.db
	{
		p.stale = false;
		p.at = Some(at);
		let names = SAVE_ORDER.iter().map(|&name| name.to_owned()).collect();
		p.pending = Some(db.submit(Op::Pragmas { names }));
	}
	if super::phone_query::on(ui) {
		phone::sync(ui, view);
	}
	let writable = view.writable();
	let p = &view.pragmas;
	let props = build_props(&p.loaded, &p.edits, p.read, &p.failed, writable, p.control_seq);
	ui.patch_component::<PragmasPane>(p.root, props);
}

/// The form changed pragma `name` to `value`.
fn edit(app: &mut Tern, id: u64, name: &'static str, value: String) {
	let Some(view) = app
		.stage
		.registered_mut::<crate::view::sqlite::SqliteView>(id)
		.filter(|v| v.writable())
	else {
		return;
	};
	let p = &mut view.pragmas;
	if p.loaded.get(name) == Some(&value) {
		p.edits.remove(name);
	} else {
		p.edits.insert(name, value);
	}
	p.version += 1;
	app.render();
}

/// Reset (DB4S Cancel): drops the edits, back to the values read.
pub fn reset(app: &mut Tern, id: u64) {
	if let Some(view) = app
		.stage
		.registered_mut::<crate::view::sqlite::SqliteView>(id)
	{
		view.pragmas.edits.clear();
		view.pragmas.version += 1;
		view.pragmas.control_seq += 1;
	}
	app.render();
}

/// Refresh: reads every pragma again (edits stay where they still
/// differ).
pub fn refresh(app: &mut Tern, id: u64) {
	if let Some(view) = app
		.stage
		.registered_mut::<crate::view::sqlite::SqliteView>(id)
	{
		view.pragmas.stale = true;
		view.pragmas.failed = None;
	}
	app.render();
}

/// Save: asks first while changes are pending (setting a pragma commits
/// them), then saves.
pub fn save(app: &mut Tern, id: u64) {
	let Some(view) = app
		.stage
		.registered::<crate::view::sqlite::SqliteView>(id)
		.filter(|v| v.writable() && !v.pragmas.edits.is_empty())
	else {
		return;
	};
	if !view.status.dirty {
		save_now(app, id);
		return;
	}
	let message = MessageBox {
		kind:     MessageKind::Warning,
		title:    Some(tr!("sqlite.pragmas.commit_your_changes").into_owned()),
		message:  tr!("sqlite.pragmas.setting_pragma_values_will_commit_your_current").into_owned(),
		detail:   Some(tr!("sqlite.pragmas.every_change_since_the_last_write_is").into_owned()),
		buttons:  vec![
			tr!("sqlite.pragmas.commit_and_save").into_owned(),
			tr!("sqlite.pragmas.cancel").into_owned(),
		],
		default:  1,
		cancel:   Some(1),
		checkbox: None,
	};
	tools::confirm(app, message, move |app| save_now(app, id));
}

/// Sets each edited pragma in DB4S's order, then reads them all back.
pub fn save_now(app: &mut Tern, id: u64) {
	let Some(view) = app
		.stage
		.registered_mut::<crate::view::sqlite::SqliteView>(id)
		.filter(|v| v.writable())
	else {
		return;
	};
	let changes = ordered(&view.pragmas.edits);
	if changes.is_empty() {
		return;
	}
	tracing::debug!(id, count = changes.len(), "saving pragmas");
	view.pragmas.stale = true;
	tools::run(
		view,
		tr!("sqlite.pragmas.saved_pragmas").into_owned(),
		tr!("sqlite.pragmas.couldn_t_save_the_pragmas").into_owned(),
		Reload::Schema,
		Op::SetPragmas {
			changes: changes
				.into_iter()
				.map(|(name, value)| (name.to_owned(), value))
				.collect(),
		},
		tools::Then::Nothing,
	);
	app.render();
}

/// Whether the area shows in block `view` and keys are its: focus isn't
/// in the right sheet (Edit Cell's ⌘⏎ and ⎋ are its own).
fn shown(app: &Tern, view: &SqliteView) -> bool {
	let in_sheet = view.in_sheet(&app.ui)
		|| app
			.ui
			.focused()
			.is_some_and(|f| app.ui.closest(f, ".mdl-layer").is_some());
	super::block_of(&app.session, view.id).is_some_and(|b| b.area == Area::Pragmas)
		&& view.is_open()
		&& !in_sheet
}

fn any_select_open(doc: &Document, node: NodeId) -> bool {
	if doc.has_class(node, "sel-btn") && Select::is_open(doc, node) {
		return true;
	}
	doc.children(node).iter().any(|&c| any_select_open(doc, c))
}

/// Whether `chord` can run.
pub fn applies(app: &Tern, view: &SqliteView, chord: Chord) -> bool {
	let p = &view.pragmas;
	let menu_open = any_select_open(&app.ui, p.root);
	match chord {
		Chord::Save => shown(app, view) && view.writable() && !p.edits.is_empty(),
		Chord::Reset => shown(app, view) && !p.edits.is_empty() && !menu_open,
		Chord::Refresh => shown(app, view),
	}
}

/// Runs `chord` in block `id`.
pub fn chord(app: &mut Tern, id: u64, chord: Chord) {
	match chord {
		Chord::Save => save(app, id),
		Chord::Reset => reset(app, id),
		Chord::Refresh => refresh(app, id),
	}
}

/// The area's `state`: the values read, the edits, whether it reads.
pub fn state(view: &SqliteView) -> serde_json::Value {
	let p = &view.pragmas;
	let mut values: Vec<(&&str, &String)> = p.loaded.iter().collect();
	values.sort();
	let mut edits: Vec<(&&str, &String)> = p.edits.iter().collect();
	edits.sort();
	serde_json::json!({
		"read": p.read,
		"reading": p.pending.is_some(),
		"error": p.failed,
		"values": values.into_iter().map(|(k, v)| ((*k).to_owned(), serde_json::json!(v))).collect::<serde_json::Map<_, _>>(),
		"edits": edits.into_iter().map(|(k, v)| ((*k).to_owned(), serde_json::json!(v))).collect::<serde_json::Map<_, _>>(),
	})
}

/// A `sqlite pragmas …` world command.
#[derive(Clone, Debug, PartialEq, Eq, Grammar)]
pub enum Script {
	/// Edits a pragma as its control would.
	#[op("sqlite pragmas set {name} {value}")]
	Set(String, String),
	/// Saves the edits.
	#[op("sqlite pragmas save")]
	Save,
	/// Drops the edits.
	#[op("sqlite pragmas reset")]
	Reset,
	/// Reads the values again.
	#[op("sqlite pragmas refresh")]
	Refresh,
}

impl Script {
	/// Runs it on block `id`.
	#[cfg(native)]
	pub fn run(&self, app: &mut Tern, id: u64) -> Result<Settle<Tern>, CommandError> {
		match self {
			Self::Set(name, value) => {
				let p = pragma(name).ok_or_else(|| {
					CommandError::Failed(tr!(
						"sqlite.pragmas.no_pragma_name_in_the_form",
						name = stencil_i18n::Arg::display(&(name))
					))
				})?;
				if !app
					.stage
					.registered::<crate::view::sqlite::SqliteView>(id)
					.is_some_and(SqliteView::writable)
				{
					return Err(CommandError::Failed(
						tr!("sqlite.pragmas.the_database_is_read_only").into_owned(),
					));
				}
				let value = match p.control {
					Control::Choice(choices) => choices
						.iter()
						.find(|(v, l)| v.eq_ignore_ascii_case(value) || l.eq_ignore_ascii_case(value))
						.map(|(v, _)| (*v).to_owned())
						.ok_or_else(|| {
							CommandError::Failed(tr!(
								"sqlite.pragmas.name_takes_one_of_its_choices",
								name = stencil_i18n::Arg::display(&(name))
							))
						})?,
					Control::Check => String::from(if matches!(value.as_str(), "1" | "on" | "true") {
						"1"
					} else {
						"0"
					}),
					Control::Number { .. } => value.clone(),
				};
				// Show the value in the control as a person setting it would.
				edit(app, id, p.name, value);
				if let Some(view) = app
					.stage
					.registered_mut::<crate::view::sqlite::SqliteView>(id)
				{
					view.pragmas.control_seq += 1;
				}
			},
			Self::Save => save(app, id),
			Self::Reset => reset(app, id),
			Self::Refresh => refresh(app, id),
		}
		Ok(Settle::Until { done: super::settled, then: super::world::SETTLE_MS })
	}
}

#[cfg(test)]
mod tests {
	use std::collections::HashMap;

	use stencil_db::sqlite::conn::{Conn, OpenOptions, Target};

	use super::{GROUPS, SAVE_ORDER, Script, normalize, ordered};

	#[test]
	fn the_form_holds_each_of_db4s_pragmas_once() {
		let mut names: Vec<&str> = GROUPS
			.iter()
			.flat_map(|(_, p)| p.iter().map(|p| p.name))
			.collect();
		names.sort_unstable();
		let mut order = SAVE_ORDER.to_vec();
		order.sort_unstable();
		assert_eq!(names, order);
	}

	#[test]
	fn edits_save_in_db4s_order_with_case_sensitive_like_last() {
		let edits: HashMap<&'static str, String> =
			[("case_sensitive_like", "1"), ("user_version", "7"), ("auto_vacuum", "1")]
				.into_iter()
				.map(|(k, v)| (k, v.to_owned()))
				.collect();
		let names: Vec<&str> = ordered(&edits).into_iter().map(|(n, _)| n).collect();
		assert_eq!(names, ["auto_vacuum", "user_version", "case_sensitive_like"]);
	}

	#[test]
	fn values_read_back_match_the_choices_after_saving() {
		let dir = tempfile::tempdir().unwrap();
		let mut c = Conn::new();
		c.open(Target::Create(dir.path().join("p.db")), &OpenOptions::default())
			.unwrap();
		c.set_pragma("main", "page_size", "8192").unwrap();
		c.set_pragma("main", "journal_mode", "WAL").unwrap();
		c.set_pragma("main", "user_version", "42").unwrap();
		let read = |name: &str| normalize(name, &c.pragma("main", name).unwrap());
		assert_eq!(read("journal_mode"), "WAL");
		assert_eq!(read("page_size"), "8192");
		assert_eq!(read("user_version"), "42");
		assert_eq!(read("locking_mode"), "NORMAL");
		assert_eq!(read("case_sensitive_like"), "0");
	}

	#[test]
	fn scripts_round_trip() {
		for text in [
			"sqlite pragmas set journal_mode WAL",
			"sqlite pragmas set foreign_keys off",
			"sqlite pragmas save",
			"sqlite pragmas reset",
			"sqlite pragmas refresh",
		] {
			assert_eq!(text.parse::<Script>().unwrap().to_string(), text);
		}
	}
}
