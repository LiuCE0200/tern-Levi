//! The Cloud environment… sheet: what a project's cloud machines start
//! ready from, for the focused pane's checkout.
//!
//! A glass dialog over the panel names the project (its [`ProjectKey`]), who
//! runs its machines (Stencil Cloud or self-hosted) and where its build
//! stands, and edits its [`Definition`]: the machine directory and size, the
//! setup / maintenance / start scripts, non-secret variables and notes.
//! Save stores a new version and starts a build; Rebuild builds the saved
//! one again; View log shows the last build's output. Set up with agent (no
//! build yet) or Fix with agent (the last build failed) closes it and has
//! omp draft the definition on a fresh machine ([`super::cloud::discover`]);
//! the draft comes back here ([`open_with_draft`]), and saving it lets the
//! window ask whether the discovery machine goes.
//!
//! Every [`Environments`] call blocks (HTTP for Stencil Cloud, the local
//! store and E2B for self-hosted), so one worker thread per open sheet owns
//! the backend and answers requests over a channel, waking the window;
//! [`poll`] applies its replies. While a build runs the sheet asks again
//! every [`POLL_MS`].

use std::{
	collections::BTreeMap,
	path::{Path, PathBuf},
};

use flume::{Receiver, Sender, TryRecvError};
use jiff::Timestamp;
use stencil_i18n::tr;
use stencil_kit::{
	Chip, Dialog, DialogHandle, DialogSize, Empty, EmptyKind, FieldAction, FieldHandle, Segmented,
	SegmentedAction, SubmitPolicy, TextArea, TextAreaAction, TextAreaHandle, TextField, ToastLevel,
	form,
};
use stencil_thread::Wake;
use stencil_ui::{Document, NodeId, TimerId, sheet, ui};
use tern_icons::Icon;

use super::{Tern, account, git::fmt, services::Capability};
use crate::{
	account::Access,
	cloud::{
		environment::{Definition, DefinitionError, ProjectKey, Size},
		environments::{Env, EnvSource, EnvStatus, Environments},
		provider::Provider,
	},
	gitinfo,
	session::hosts,
	settings::cloud::{CloudSettings, Provider as Choice},
};

const CLOUD_ENV: stencil_ui::Sheet = sheet!("../../styles/cloud-env.css");

pub(in crate::view) fn install(app: &mut Tern) {
	app.subscribe(app.stage.root(), &[Capability::CloudEnv], poll);
}

/// How often the sheet asks how a running build is doing (ms).
const POLL_MS: f64 = 5_000.0;

/// The most UTF-8 bytes of notes a definition holds
/// ([`Definition::validate`]).
const NOTES_MAX: usize = 16 * 1024;

/// The window's Cloud environment sheet, while one is open.
#[derive(Default)]
pub struct Sheet {
	open: Option<Open>,
}

/// An open sheet: its dialog, its worker and what it knows.
struct Open {
	handle:   DialogHandle,
	/// The checkout a self-hosted build bundles.
	root:     PathBuf,
	/// Who runs the machines, as the sheet opened.
	choice:   Choice,
	/// The project, once the worker identified it.
	project:  Option<ProjectKey>,
	/// The environment as last read; `None` until the first read lands.
	found:    Option<Found>,
	/// What the editor holds.
	draft:    Draft,
	/// A definition to open the editor with instead of the saved one
	/// ([`open_with_draft`]).
	seed:     Option<Definition>,
	/// The editor holds a discovery's draft not saved yet.
	drafted:  bool,
	/// Setup was edited or a save was refused: an empty setup says so.
	tried:    bool,
	/// The save, rebuild or log read under way.
	busy:     Option<Busy>,
	requests: Sender<Req>,
	/// The worker's replies; `None` once it ended.
	replies:  Option<Receiver<Reply>>,
	/// The next status read while a build runs.
	timer:    Option<TimerId>,
	/// The editor, once the environment was read.
	editor:   Option<Editor>,
	/// The build log's dialog, while it shows.
	log:      Option<DialogHandle>,
}

/// Controls whose native editing state stays live across worker replies.
struct Editor {
	dir:       FieldHandle,
	size_row:  form::FormRow,
	setup:     TextAreaHandle,
	notes:     TextAreaHandle,
	variables: form::FormRow,
}

#[derive(Clone, Copy)]
enum Action {
	Rebuild,
	Log,
	Agent,
	Add,
	Remove(usize),
	Poll,
}

/// What the worker is doing for the user (status reads are not counted).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Busy {
	Saving,
	Rebuilding,
	Reading,
}

/// A request to the worker.
enum Req {
	Lookup,
	Save(Definition),
	Rebuild,
	Log,
}

/// The project's environment as read, and whether its snapshot is stale.
struct Found {
	env:   Option<Env>,
	stale: bool,
}

/// A worker's answer; errors are the user-facing message.
enum Reply {
	Opened(Result<(ProjectKey, Found), String>),
	Found(Result<Found, String>),
	Saved(Result<Found, String>),
	Rebuilt(Result<Found, String>),
	Log(Result<Option<String>, String>),
}

/// What the worker needs to reach the backend.
struct Init {
	cloud:   CloudSettings,
	access:  Option<Access>,
	root:    PathBuf,
	project: Option<ProjectKey>,
}

/// Creation order is also the row's identity. Names can change and need not
/// be unique while editing; removing a row never rebinds its neighbors.
type Variables = BTreeMap<usize, (String, String)>;

/// The editor's text: a [`Definition`] whose variables are still rows.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Draft {
	dir:         String,
	size:        Size,
	setup:       String,
	maintenance: String,
	start:       String,
	rows:        Variables,
	notes:       String,
}

impl Draft {
	fn of(definition: &Definition) -> Self {
		Self {
			dir:         definition.dir.clone(),
			size:        definition.size,
			setup:       definition.setup.clone(),
			maintenance: definition.maintenance.clone(),
			start:       definition.start.clone(),
			rows:        map_to_rows(&definition.env),
			notes:       definition.notes.clone(),
		}
	}

	/// The definition it describes, if it is one a machine can use.
	fn check(&self) -> Result<Definition, Problem> {
		let env = rows_to_map(&self.rows).map_err(Problem::Rows)?;
		let definition = Definition {
			dir: self.dir.trim().to_owned(),
			size: self.size,
			setup: self.setup.clone(),
			maintenance: self.maintenance.clone(),
			start: self.start.clone(),
			env,
			notes: self.notes.clone(),
		};
		definition.validate().map_err(Problem::Definition)?;
		Ok(definition)
	}
}

/// Which multi-line text a text area edits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Text {
	Setup,
	Maintenance,
	Start,
	Notes,
}

impl Text {
	const fn of(self, draft: &mut Draft) -> &mut String {
		match self {
			Self::Setup => &mut draft.setup,
			Self::Maintenance => &mut draft.maintenance,
			Self::Start => &mut draft.start,
			Self::Notes => &mut draft.notes,
		}
	}
}

/// Why variable rows do not make a map.
#[derive(Debug, PartialEq, Eq)]
enum RowsError {
	/// Row `0` has a value but no name.
	Unnamed(usize),
	/// Row `index` names a variable an earlier row set.
	Duplicate { index: usize, key: String },
}

/// Why the editor's definition cannot be saved.
#[derive(Debug, PartialEq, Eq)]
enum Problem {
	Rows(RowsError),
	Definition(DefinitionError),
}

impl Problem {
	/// What the inline error line says.
	fn message(&self) -> String {
		match self {
			Self::Rows(RowsError::Unnamed(_)) => {
				tr!("stage.cloud_env.name_every_variable_that_has_a_value").into_owned()
			},
			Self::Rows(RowsError::Duplicate { key, .. }) => {
				tr!("stage.cloud_env.is_set_twice", key = AsRef::<str>::as_ref(&key),)
			},
			Self::Definition(DefinitionError::EmptySetup) => {
				tr!("stage.cloud_env.setup_needs_at_least_one_command").into_owned()
			},
			Self::Definition(DefinitionError::NotesTooLong(_)) => {
				tr!("stage.cloud_env.notes_are_longer_than_16_kib").into_owned()
			},
			Self::Definition(DefinitionError::InvalidDir) => {
				tr!("stage.cloud_env.the_directory_must_be_absolute_or_start").into_owned()
			},
			Self::Definition(DefinitionError::InvalidEnvKey(key)) => format!(
				"{key:?} can't name a variable: letters, digits and _, not starting with a digit"
			),
		}
	}
}

/// The variable rows of `env`, sorted by name.
fn map_to_rows(env: &BTreeMap<String, String>) -> Variables {
	env.iter()
		.map(|(k, v)| (k.clone(), v.clone()))
		.enumerate()
		.collect()
}

/// The variables `rows` set: names trimmed, rows without a name or a value
/// skipped; a value without a name or a name set twice is refused. Names
/// are checked by [`Definition::validate`].
fn rows_to_map(rows: &Variables) -> Result<BTreeMap<String, String>, RowsError> {
	let mut env = BTreeMap::new();
	for (index, (key, value)) in rows.values().enumerate() {
		let key = key.trim();
		if key.is_empty() {
			if value.is_empty() {
				continue;
			}
			return Err(RowsError::Unnamed(index));
		}
		if env.insert(key.to_owned(), value.clone()).is_some() {
			return Err(RowsError::Duplicate { index, key: key.to_owned() });
		}
	}
	Ok(env)
}

/// The notes counter (`1,204 / 16,384 bytes`) and whether `notes` are over
/// the limit: UTF-8 bytes, as [`Definition::validate`] counts them.
fn notes_count(notes: &str) -> (String, bool) {
	let n = notes.len();
	(
		tr!("stage.cloud_env.bytes", grouped_n = grouped(n), grouped_notes_max = grouped(NOTES_MAX),),
		n > NOTES_MAX,
	)
}

/// `n` with thousands separators.
fn grouped(n: usize) -> String {
	let digits = n.to_string();
	let mut out = String::with_capacity(digits.len() + digits.len() / 3);
	for (i, c) in digits.chars().enumerate() {
		if i > 0 && (digits.len() - i).is_multiple_of(3) {
			out.push(',');
		}
		out.push(c);
	}
	out
}

/// The status chip's text: `Not built`, `Building…`,
/// `Ready · 1a2b3c4 · 3h ago` (no commit part without one) or `Failed`.
fn chip_text(status: &EnvStatus, commit: Option<&str>, now: Timestamp) -> String {
	match status {
		EnvStatus::NotBuilt => tr!("stage.cloud_env.not_built").into_owned(),
		EnvStatus::Building => tr!("stage.cloud_env.building").into_owned(),
		EnvStatus::Failed { .. } => tr!("stage.cloud_env.failed").into_owned(),
		EnvStatus::Ready { built_at } => {
			let age = match stencil_time::ago(
				now.as_second(),
				built_at.as_second(),
				stencil_time::Format::COMPACT,
			)
			.as_str()
			{
				"now" => tr!("stage.cloud_env.just_now").into_owned(),
				age => tr!("stage.cloud_env.ago", age = AsRef::<str>::as_ref(&age)),
			};
			if let Some(short) = commit.map(|c| c.get(..7).unwrap_or(c)) {
				tr!(
					"stage.cloud_env.ready",
					short = AsRef::<str>::as_ref(&short),
					age = AsRef::<str>::as_ref(&age),
				)
			} else {
				tr!("stage.cloud_env.ready_2", age = AsRef::<str>::as_ref(&age))
			}
		},
	}
}

/// The chip's tone class.
const fn tone(status: &EnvStatus) -> &'static str {
	match status {
		EnvStatus::NotBuilt => "none",
		EnvStatus::Building => "building",
		EnvStatus::Ready { .. } => "ready",
		EnvStatus::Failed { .. } => "failed",
	}
}

/// The focused pane's checkout on this machine.
pub(super) fn root(app: &Tern) -> Option<PathBuf> {
	app.session
		.focused()
		.filter(|p| hosts::host_of(p.id) == hosts::LOCAL)
		.and_then(|p| gitinfo::root_of(&p.dir.path))
}

/// Whether the sheet can open: the focused pane is a local checkout, and
/// Stencil Cloud has an account signed in.
pub fn available(app: &Tern) -> bool {
	(app.session.settings.cloud.provider == Choice::SelfHosted || account::signed_in(app))
		&& root(app).is_some()
}

/// Whether the sheet shows.
pub const fn is_open(app: &Tern) -> bool {
	app.desktop.cloud_env.open.is_some()
}

/// Opens the sheet for the focused pane's checkout (or brings an open one
/// for it forward), saying why when there is none.
pub fn open(app: &mut Tern) {
	let Some(root) = root(app) else {
		stencil_kit::toast_level(
			&mut app.ui,
			ToastLevel::Info,
			&tr!("stage.cloud_env.cloud_environments_need_a_local_pane_in"),
			"",
		);
		return;
	};
	start(app, root, None, None);
}

/// Opens the sheet for `project` at checkout `root` with `draft` in the
/// editor instead of the saved definition (discovery's suggestion); Save
/// stores it.
pub fn open_with_draft(app: &mut Tern, project: ProjectKey, root: PathBuf, draft: Definition) {
	start(app, root, Some(project), Some(draft));
}

/// Mounts the dialog and starts its worker.
fn start(app: &mut Tern, root: PathBuf, project: Option<ProjectKey>, seed: Option<Definition>) {
	if let Some(open) = &app.desktop.cloud_env.open {
		if open.root == root && seed.is_none() {
			open.log.unwrap_or(open.handle).focus_first(&mut app.ui);
			return;
		}
		close(app);
	}
	let (requests, work_rx) = flume::unbounded();
	let (work_tx, replies) = flume::unbounded();
	let init = Init {
		cloud:   app.session.settings.cloud.clone(),
		access:  account::access(app).filter(|_| account::signed_in(app)),
		root:    root.clone(),
		project: project.clone(),
	};
	let wake = app.service_wake(Capability::CloudEnv);
	let spawned = stencil_thread::Builder::new("tern-cloud-env", stencil_thread::Qos::User)
		.spawn(move || work(init, &work_rx, &work_tx, &wake));
	if let Err(error) = spawned {
		tracing::warn!(%error, "cannot start the cloud environment worker");
		stencil_kit::toast_level(
			&mut app.ui,
			ToastLevel::Error,
			&tr!("stage.cloud_env.couldn_t_open_the_cloud_environment"),
			&error.to_string(),
		);
		return;
	}
	let choice = app.session.settings.cloud.provider;
	let subtitle = project
		.as_ref()
		.map_or_else(|| crate::session::display_path(&root), ToString::to_string);
	let panel = app.regions.panel;
	let handle = Dialog::new(tr!("stage.cloud_env.cloud_environment"))
		.subtitle(subtitle)
		.icon(Icon::Box)
		.size(DialogSize::Lg)
		.cancel(tr!("stage.cloud_env.close"))
		.primary(tr!("stage.cloud_env.save"), |doc| crate::view::defer(doc, save))
		.on_close(|doc| crate::view::defer(doc, closed))
		.open(&mut app.ui, panel);
	app.ui
		.attach_component_sheets(handle.layer, stencil_kit::DIALOG_HOST, &[CLOUD_ENV]);
	app.ui.add_class(handle.card, "ce");
	app.ui
		.on_action::<Action>(handle.card, move |doc, &action| {
			crate::view::defer(doc, move |app| {
				let Some(open) = &mut app.desktop.cloud_env.open else {
					return;
				};
				if open.handle != handle {
					return;
				}
				match action {
					Action::Rebuild => rebuild(app),
					Action::Log => read_log(app),
					Action::Agent => agent(app),
					Action::Add => add_row(app),
					Action::Remove(id) => remove_row(app, id),
					Action::Poll => {
						open.timer = None;
						let _ = open.requests.send(Req::Lookup);
					},
				}
			});
			true
		});
	app.desktop.cloud_env.open = Some(Open {
		handle,
		root,
		choice,
		project,
		found: None,
		draft: Draft::default(),
		drafted: seed.is_some(),
		seed,
		tried: false,
		busy: None,
		requests,
		replies: Some(replies),
		timer: None,
		editor: None,
		log: None,
	});
	sync(app);
}

/// Runs the backend for one sheet: identifies the project, reads its
/// environment, then answers requests until the sheet closes (its sender
/// drops).
fn work(init: Init, requests: &Receiver<Req>, replies: &Sender<Reply>, wake: &Wake) {
	let send = |reply: Reply| {
		let _ = replies.send(reply);
		wake.wake();
	};
	let find = |envs: &Environments, project: &ProjectKey| -> Result<Found, String> {
		let env = envs.lookup(project).map_err(|e| e.to_string())?;
		let stale = env
			.as_ref()
			.is_some_and(|env| envs.stale(env, stencil_time::clock::now()));
		Ok(Found { env, stale })
	};
	let opened = (|| -> Result<_, String> {
		let provider = Provider::new(&init.cloud, init.access).map_err(|e| e.to_string())?;
		let envs = Environments::new(&provider).map_err(|e| e.to_string())?;
		let project = match init.project {
			Some(project) => project,
			None => ProjectKey::of(&init.root).map_err(|e| e.to_string())?,
		};
		let found = find(&envs, &project)?;
		Ok((envs, project, found))
	})();
	let (envs, project) = match opened {
		Ok((envs, project, found)) => {
			send(Reply::Opened(Ok((project.clone(), found))));
			(envs, project)
		},
		Err(error) => {
			send(Reply::Opened(Err(error)));
			return;
		},
	};
	for req in requests {
		let reply = match req {
			Req::Lookup => Reply::Found(find(&envs, &project)),
			Req::Save(definition) => Reply::Saved(
				envs
					.save(&project, &init.root, &definition)
					.map_err(|e| e.to_string())
					.map(|env| {
						let stale = envs.stale(&env, stencil_time::clock::now());
						Found { env: Some(env), stale }
					}),
			),
			Req::Rebuild => Reply::Rebuilt(
				envs
					.rebuild(&project, &init.root)
					.map_err(|e| e.to_string())
					.and_then(|()| find(&envs, &project)),
			),
			Req::Log => Reply::Log(envs.log(&project).map_err(|e| e.to_string())),
		};
		send(reply);
	}
}

/// Applies the worker's replies.
pub fn poll(app: &mut Tern) {
	loop {
		let Some(open) = &mut app.desktop.cloud_env.open else {
			return;
		};
		let Some(replies) = &open.replies else {
			return;
		};
		let reply = match replies.try_recv() {
			Ok(reply) => reply,
			Err(TryRecvError::Empty) => return,
			Err(TryRecvError::Disconnected) => {
				// It answered the open with an error and ended, or died.
				open.replies = None;
				if open.found.is_some() || open.busy.is_some() {
					open.busy = None;
					let handle = open.handle;
					handle.set_busy(&mut app.ui, false);
					handle.set_error(
						&mut app.ui,
						Some(&tr!("stage.cloud_env.the_cloud_environment_worker_stopped")),
					);
					sync(app);
				}
				return;
			},
		};
		apply(app, reply);
	}
}

/// Applies one reply.
fn apply(app: &mut Tern, reply: Reply) {
	let Some(open) = &mut app.desktop.cloud_env.open else {
		return;
	};
	let handle = open.handle;
	// The status read, and what the user asked for that it answers.
	let (found, action) = match reply {
		Reply::Opened(Ok((project, found))) => {
			handle.set_subtitle(&mut app.ui, Some(&project.to_string()));
			let definition = open
				.seed
				.take()
				.or_else(|| found.env.as_ref().map(|e| e.definition.clone()))
				.unwrap_or_else(|| fresh(&app.session.settings.cloud, &open.root));
			open.draft = Draft::of(&definition);
			open.project = Some(project);
			open.found = Some(found);
			sync(app);
			schedule(app);
			return;
		},
		Reply::Opened(Err(error)) => {
			tracing::warn!(%error, "cloud environment: cannot read the project's environment");
			open.replies = None;
			handle.set_error(&mut app.ui, Some(&error));
			sync(app);
			return;
		},
		Reply::Found(result) => (result, None),
		Reply::Saved(result) => (result, Some("save")),
		Reply::Rebuilt(result) => (result, Some("rebuild")),
		Reply::Log(result) => {
			open.busy = None;
			match result {
				Ok(Some(text)) => show_log(app, text),
				Ok(None) => stencil_kit::toast_level(
					&mut app.ui,
					ToastLevel::Info,
					&tr!("stage.cloud_env.no_build_log_yet"),
					&tr!("stage.cloud_env.a_build_leaves_its_output_here_once"),
				),
				Err(error) => {
					tracing::warn!(%error, "cloud environment: cannot read the build log");
					handle.set_error(&mut app.ui, Some(&error));
				},
			}
			sync(app);
			return;
		},
	};
	if let Some(action) = action {
		open.busy = None;
		handle.set_busy(&mut app.ui, false);
		if let Err(error) = &found {
			tracing::warn!(%error, action, "cloud environment");
		}
	}
	// A discovery's draft saved: its machine's fate is the window's call.
	let drafted = (action == Some("save") && found.is_ok() && std::mem::take(&mut open.drafted))
		.then(|| open.project.clone())
		.flatten();
	match found {
		Ok(found) => {
			if action.is_some() {
				handle.set_error(&mut app.ui, None);
			}
			open.found = Some(found);
		},
		// A failed status read keeps what the sheet knew (and keeps polling).
		Err(error) => handle.set_error(&mut app.ui, Some(&error)),
	}
	sync(app);
	schedule(app);
	if let Some(project) = drafted {
		super::cloud::draft_saved(app, &project);
	}
}

/// A definition for a project without an environment: the checkout's
/// directory on the machine as Send to cloud lands it, the preferred size,
/// no scripts.
fn fresh(cloud: &CloudSettings, root: &Path) -> Definition {
	let home = stencil_os::user::home();
	Definition {
		dir:         crate::cloud::destination(root, home.as_deref()),
		size:        cloud.size,
		setup:       String::new(),
		maintenance: String::new(),
		start:       String::new(),
		env:         BTreeMap::new(),
		notes:       String::new(),
	}
}

/// Asks again in [`POLL_MS`] while a build runs.
fn schedule(app: &mut Tern) {
	let Tern { ui, desktop: super::Desktop { cloud_env, .. }, .. } = app;
	let Some(open) = &mut cloud_env.open else {
		return;
	};
	let building = open
		.found
		.as_ref()
		.and_then(|f| f.env.as_ref())
		.is_some_and(|e| e.status == EnvStatus::Building);
	if !building || open.timer.is_some() {
		return;
	}
	let owner = open.handle.card;
	open.timer = Some(ui.after_for(owner, POLL_MS, move |doc| {
		doc.emit(owner, Action::Poll);
	}));
}

/// Mounts the native controls once when the first reply supplies the draft.
fn build_editor(ui: &mut Document, form_node: NodeId, draft: &Draft) -> Editor {
	let rows = form::section(ui, form_node, None);
	let mut row = form::row(ui, rows, &tr!("stage.cloud_env.directory"));
	row.set_help(ui, Some(&tr!("stage.cloud_env.where_the_checkout_lands_on_the_machine")));
	let dir_root = ui.mount_component::<TextField>(
		row.control,
		TextField::default()
			.label(tr!("stage.cloud_env.directory_on_the_machine"))
			.placeholder(tr!("stage.cloud_env.project"))
			.value(draft.dir.as_str()),
	);
	let dir = ui
		.component_state::<TextField>(dir_root)
		.expect("mounted directory field")
		.field();
	ui.on_action::<FieldAction>(dir.root, |doc, act| {
		if let FieldAction::Input(v) = act {
			let v = v.clone();
			crate::view::defer(doc, move |app| edit(app, |d| d.dir = v));
		}
		true
	});
	let mut size_row = form::row(ui, rows, &tr!("stage.cloud_env.machine_size"));
	let size_root = ui.mount_component::<Segmented>(
		size_row.control,
		Segmented::default()
			.options(
				Size::ALL
					.iter()
					.map(|s| (s.wire().to_owned(), size_name(*s).into_owned()))
					.collect(),
			)
			.value(draft.size.wire()),
	);
	ui.on_action::<SegmentedAction>(size_root, |doc, act| {
		let SegmentedAction::Select(v) = act;
		if let Some(size) = Size::ALL.into_iter().find(|s| s.wire() == v) {
			crate::view::defer(doc, move |app| {
				edit(app, |d| d.size = size);
				if let Some(editor) = app
					.desktop
					.cloud_env
					.open
					.as_mut()
					.and_then(|o| o.editor.as_mut())
				{
					editor.size_row.set_help(&mut app.ui, Some(size.label()));
				}
			});
		}
		true
	});
	ui.set_attr(size_root, "aria-label", tr!("stage.cloud_env.machine_size"));
	let segments: Vec<NodeId> = ui
		.children(size_root)
		.iter()
		.copied()
		.filter(|&n| !ui.has_class(n, "mthumb"))
		.collect();
	for (button, s) in segments.into_iter().zip(Size::ALL) {
		ui.set_attr(button, "title", format!("{}: {}", size_name(s), s.label()));
	}
	size_row.set_help(ui, Some(draft.size.label()));

	let rows = form::section(ui, form_node, Some(&tr!("stage.cloud_env.scripts")));
	let setup = area(
		ui,
		rows,
		(&tr!("stage.cloud_env.setup"), &tr!("stage.cloud_env.setup_script")),
		&tr!("stage.cloud_env.setup_hint"),
		"npm ci",
		(draft.setup.as_str(), Text::Setup),
	);
	ui.add_class(setup.root, "ce-setup");
	ui.add_class(setup.input, "ce-setup");
	area(
		ui,
		rows,
		(&tr!("stage.cloud_env.maintenance"), &tr!("stage.cloud_env.maintenance_script")),
		&tr!("stage.cloud_env.a_quick_incremental_step_after_every_send"),
		"npm install",
		(draft.maintenance.as_str(), Text::Maintenance),
	);
	area(
		ui,
		rows,
		(&tr!("stage.cloud_env.start"), &tr!("stage.cloud_env.start_script")),
		&tr!("stage.cloud_env.starts_the_project_s_services_once_the"),
		"npm run dev",
		(draft.start.as_str(), Text::Start),
	);

	let rows = form::section(ui, form_node, Some(&tr!("stage.cloud_env.environment")));
	let mut variables = form::stack(ui, rows, &tr!("stage.cloud_env.variables"));
	variables.set_help(ui, Some(&tr!("stage.cloud_env.not_secret_saved_with_the_environment_and")));

	let rows = form::section(ui, form_node, Some(&tr!("stage.cloud_env.notes")));
	let notes = area(
		ui,
		rows,
		(&tr!("stage.cloud_env.notes"), &tr!("stage.cloud_env.notes")),
		&tr!("stage.cloud_env.notes_hint"),
		"",
		(draft.notes.as_str(), Text::Notes),
	);
	Editor { dir, size_row, setup, notes, variables }
}

/// A size's name on its segment.
fn size_name(size: Size) -> std::borrow::Cow<'static, str> {
	match size {
		Size::Small => tr!("stage.cloud_env.small"),
		Size::Default => tr!("stage.cloud_env.default"),
		Size::Large => tr!("stage.cloud_env.large"),
	}
}

/// A labeled multi-line text input editing `text` (`(label, accessible
/// name)`): mono for scripts, spell-checked prose for notes.
fn area(
	ui: &mut Document,
	rows: NodeId,
	(label, name): (&str, &str),
	help: &str,
	placeholder: &str,
	(value, text): (&str, Text),
) -> TextAreaHandle {
	let mut row = form::stack(ui, rows, label);
	row.set_help(ui, Some(help));
	let prose = text == Text::Notes;
	let area_root = ui.mount_component::<TextArea>(
		row.control,
		TextArea::default()
			.label(name)
			.placeholder(placeholder)
			.value(value)
			.spellcheck(prose)
			.submit_policy(SubmitPolicy::Never),
	);
	let area = ui
		.component_state::<TextArea>(area_root)
		.expect("mounted text area")
		.area();
	ui.on_action::<TextAreaAction>(area.root, move |doc, act| {
		let TextAreaAction::Input(value) = act;
		let value = value.clone();
		crate::view::defer(doc, move |app| {
			if text == Text::Setup
				&& let Some(open) = &mut app.desktop.cloud_env.open
			{
				open.tried = true;
			}
			edit(app, |d| *text.of(d) = value);
		});
		true
	});
	ui.add_class(area.root, "ce-area-frame");
	ui.toggle_class(area.root, "ce-script", !prose);
	let node = area.input;
	ui.add_class(node, "pf-area");
	ui.add_class(node, "ce-area");
	ui.toggle_class(node, "mono", !prose);
	area
}

/// The editor owns keyed fields; a change in ordinal only changes the
/// accessible labels, not the identity or current edit of a surviving row.
fn render_rows(ui: &mut Document, editor: &Editor, rows: &Variables, bad: Option<usize>) {
	let slot = editor.variables.control;
	ui!(patch ui, slot =>
		<div class="fm-ctl">
			<div class="ce-env" role="group" aria-label={tr!("stage.cloud_env.environment_variables")}>
				for (i, (&id, (name, value))) in rows.iter().enumerate(), key = id {
					<div class="ce-env-row">
						<TextField class="ce-key" sm invalid={bad == Some(i)}
							label={tr!("stage.cloud_env.variable_name", n = i + 1)}
							placeholder={tr!("stage.cloud_env.name")} value={name.as_str()}
							on:action={move |doc, _, action: &FieldAction| {
								if let FieldAction::Input(v) = action {
									let v = v.clone();
									crate::view::defer(doc, move |app| edit(app, |draft| {
										if let Some(row) = draft.rows.get_mut(&id) {
											row.0 = v;
										}
									}));
								}
								true
							}}/>
						<TextField class="ce-val" sm
							label={tr!("stage.cloud_env.variable_value", n = i + 1)}
							placeholder={tr!("stage.cloud_env.value")} value={value.as_str()}
							on:action={move |doc, _, action: &FieldAction| {
								if let FieldAction::Input(v) = action {
									let v = v.clone();
									crate::view::defer(doc, move |app| edit(app, |draft| {
										if let Some(row) = draft.rows.get_mut(&id) {
											row.1 = v;
										}
									}));
								}
								true
							}}/>
						<button class="icon-btn ce-rm" aria-label={tr!("stage.cloud_env.remove_variable", n = i + 1)}
							title={tr!("stage.cloud_env.remove_variable_2")} on:click={Action::Remove(id)}><i:x/></button>
					</div>
				}
			</div>
			<button class="btn sm quiet ce-add" aria-label={tr!("stage.cloud_env.add_variable")}
				title={tr!("stage.cloud_env.add_a_variable")} on:click={Action::Add}>
				<i:plus/>{tr!("stage.cloud_env.add_variable")}
			</button>
		</div>
	);
}

/// Adds an empty variable row and focuses its name.
fn add_row(app: &mut Tern) {
	let Some(open) = &mut app.desktop.cloud_env.open else {
		return;
	};
	let id = open
		.draft
		.rows
		.last_key_value()
		.map_or(0, |(&id, _)| id + 1);
	open.draft.rows.insert(id, (String::new(), String::new()));
	validate(app);
	let ui = &mut app.ui;
	if let Some(editor) = app
		.desktop
		.cloud_env
		.open
		.as_ref()
		.and_then(|o| o.editor.as_ref())
		&& let Some(&env) = ui.children(editor.variables.control).first()
		&& let Some(&row) = ui.children(env).last()
		&& let Some(&name) = ui.children(row).first()
		&& let Some(field) = ui.component_state::<TextField>(name).map(|s| s.field())
	{
		field.focus(ui);
	}
}

fn remove_row(app: &mut Tern, id: usize) {
	edit(app, |draft| {
		draft.rows.remove(&id);
	});
}

/// Edits the draft and revalidates.
fn edit(app: &mut Tern, f: impl FnOnce(&mut Draft)) {
	let Some(open) = &mut app.desktop.cloud_env.open else {
		return;
	};
	f(&mut open.draft);
	validate(app);
}

/// Marks what the draft gets wrong, shows why, updates the notes counter
/// and enables what can run.
fn validate(app: &mut Tern) {
	let Tern { ui, desktop: super::Desktop { cloud_env, .. }, .. } = app;
	let Some(open) = &mut cloud_env.open else {
		return;
	};
	let Some(editor) = &mut open.editor else {
		return;
	};
	let checked = open.draft.check();
	// An empty setup is how a new environment starts: say so once it was
	// typed in or a save was refused.
	let shown = checked
		.as_ref()
		.err()
		.filter(|p| open.tried || **p != Problem::Definition(DefinitionError::EmptySetup));
	editor
		.dir
		.set_invalid(ui, shown == Some(&Problem::Definition(DefinitionError::InvalidDir)));
	let bad_area = |ui: &mut Document, area: TextAreaHandle, bad: bool| {
		let node = area.input;
		ui.toggle_class(area.root, "ce-invalid", bad);
		ui.toggle_class(node, "bad", bad);
		if bad {
			ui.set_attr(node, "aria-invalid", "true");
		} else {
			ui.remove_attr(node, "aria-invalid");
		}
	};
	bad_area(ui, editor.setup, shown == Some(&Problem::Definition(DefinitionError::EmptySetup)));
	bad_area(
		ui,
		editor.notes,
		matches!(shown, Some(Problem::Definition(DefinitionError::NotesTooLong(_)))),
	);
	let bad_row = match shown {
		Some(Problem::Rows(RowsError::Unnamed(i) | RowsError::Duplicate { index: i, .. })) => {
			Some(*i)
		},
		Some(Problem::Definition(DefinitionError::InvalidEnvKey(key))) => open
			.draft
			.rows
			.values()
			.position(|(k, _)| k.trim() == key.as_str()),
		_ => None,
	};
	render_rows(ui, editor, &open.draft.rows, bad_row);
	let error = shown.map(Problem::message);
	ui!(retain ui, open.handle.body =>
		<p class="fm-error" role="alert" hidden={error.is_none()}>{error.as_deref().unwrap_or_default()}</p>
	);
	let (count, over) = notes_count(&open.draft.notes);
	let control = ui.parent(editor.notes.root).expect("notes form control");
	ui!(retain ui, control =>
		<span class="ce-count" class:over={over} aria-live="polite">{count}</span>
	);
	sync_buttons(ui, open, checked.as_ref().ok());
}

/// Enables Save (`valid`, the draft's definition when it is one, differs
/// from the saved one), Rebuild (a saved environment not building) and View
/// log (a saved environment) while nothing runs.
fn sync_buttons(ui: &mut Document, open: &Open, valid: Option<&Definition>) {
	let env = open.found.as_ref().and_then(|f| f.env.as_ref());
	let idle = open.busy.is_none();
	let changed =
		open.editor.is_some() && valid.is_some_and(|d| env.is_none_or(|e| e.definition != *d));
	if open.busy != Some(Busy::Saving) {
		open.handle.set_primary_enabled(ui, idle && changed);
	}
	let status = env.map_or(&EnvStatus::NotBuilt, |e| &e.status);
	let can_log = idle && env.is_some();
	let can_rebuild = can_log && *status != EnvStatus::Building;
	let agent = match status {
		EnvStatus::NotBuilt if open.found.is_some() => {
			Some((tr!("stage.cloud_env.agent_start"), tr!("stage.cloud_env.agent_start_hint")))
		},
		EnvStatus::Failed { .. } => {
			Some((tr!("stage.cloud_env.agent_fix"), tr!("stage.cloud_env.agent_fix_hint")))
		},
		_ => None,
	};
	let &lead = ui
		.children(open.handle.foot)
		.first()
		.expect("dialog lead slot");
	ui!(retain ui, lead =>
		<div class="ce-acts">
			<button class="btn sm quiet" class:dis={!can_rebuild} disabled={!can_rebuild}
				class:busy={open.busy == Some(Busy::Rebuilding)} aria-label={tr!("stage.cloud_env.rebuild")}
				title={tr!("stage.cloud_env.build_the_saved_environment_again_from_the")}
				on:click={Action::Rebuild}><i:refresh/>{tr!("stage.cloud_env.rebuild")}</button>
			<button class="btn sm quiet" class:dis={!can_log} disabled={!can_log}
				class:busy={open.busy == Some(Busy::Reading)} aria-label={tr!("stage.cloud_env.view_log")}
				title={tr!("stage.cloud_env.the_last_build_s_output")}
				on:click={Action::Log}><i:list/>{tr!("stage.cloud_env.view_log")}</button>
			if let Some((label, title)) = agent {
				<button class="btn sm quiet" class:dis={!idle} disabled={!idle} aria-label={label.as_ref()}
					title={title} on:click={Action::Agent}><i:sparkle/><span>{label}</span></button>
			}
		</div>
	);
}

/// The worker owns the saved environment. A status read patches only its
/// presentation; the editor is mounted once, from the first successful read.
fn sync(app: &mut Tern) {
	let Tern { ui, desktop: super::Desktop { cloud_env, .. }, .. } = app;
	let Some(open) = &mut cloud_env.open else {
		return;
	};
	let loaded = open.found.is_some();
	let env = open.found.as_ref().and_then(|f| f.env.as_ref());
	let status = env.map_or(&EnvStatus::NotBuilt, |e| &e.status);
	let text = if loaded {
		chip_text(status, env.and_then(|e| e.commit.as_deref()), stencil_time::clock::now())
	} else {
		tr!("stage.cloud_env.reading").into_owned()
	};
	let title = match (status, env.map(|e| e.version)) {
		(EnvStatus::Ready { built_at }, Some(version)) => {
			tr!(
				"stage.cloud_env.version_built",
				version = version,
				date = fmt::date(built_at.as_second())
			)
		},
		(_, Some(version)) => tr!("stage.cloud_env.version", version = version, text = text.as_str()),
		(_, None) => text.clone(),
	};
	let github = open.choice == Choice::Stencil && env.is_some_and(|e| e.source == EnvSource::None);
	let stale =
		open.found.as_ref().is_some_and(|f| f.stale) && matches!(status, EnvStatus::Ready { .. });
	let body = open.handle.body;
	let mut chip = NodeId::default();
	ui!(retain ui, body =>
		<div class="ce-head">
			<div class="ce-line">
				<span class="ce-provider">{open.choice.label()}</span>
				<span>
					<Chip ref={&mut chip} props={Chip::default().class("ce-chip").label(text).title(title)}
						role="status" aria-live="polite"/>
				</span>
			</div>
			if let EnvStatus::Failed { error } = status {
				<p class="ce-fail">{error.as_str()}</p>
			}
			if github {
				<p class="ce-hint warn"><i:warn/><span>{tr!("stage.cloud_env.install_the_stencil_github_app_so_the")}</span></p>
			}
			if stale {
				<p class="ce-hint"><i:info/><span>{tr!("stage.cloud_env.this_snapshot_is_out_of_date_it")}</span></p>
			}
			if loaded && env.is_none() {
				<Empty props={Empty::default()
					.skin(stencil_kit::EmptySkin { root: "ce-hint", ..Default::default() })
					.icon(Icon::Info)
					.body("No environment yet. Describe how to set this project up; Save builds a snapshot its machines start from")}/>
			}
		</div>
	);
	for class in ["none", "building", "ready", "failed"] {
		ui.toggle_class(chip, class, class == tone(status));
	}
	let mut fields = NodeId::default();
	ui!(retain ui, body =>
		<div class="ce-main">
			if loaded {
				<div ref={&mut fields} class="ce-form"/>
			} else if open.replies.is_some() {
				<Empty props={Empty::default()
					.skin(stencil_kit::EmptySkin { root: "ce-loading", ..Default::default() })
					.kind(EmptyKind::Loading)
					.body(tr!("stage.cloud_env.reading_this_project_s_environment"))}/>
			} else {
				<p class="ce-loading">{tr!("stage.cloud_env.couldn_t_read_this_project_s_environment")}</p>
			}
		</div>
	);
	if loaded && open.editor.is_none() {
		open.editor = Some(build_editor(ui, fields, &open.draft));
		validate(app);
	} else {
		let valid = open.editor.as_ref().and_then(|_| open.draft.check().ok());
		sync_buttons(ui, open, valid.as_ref());
	}
}

/// Save (the primary action): stores the draft as a new version and starts
/// its build. A draft that cannot be saved shakes the card and says why.
fn save(app: &mut Tern) {
	let Some(open) = &mut app.desktop.cloud_env.open else {
		return;
	};
	if open.busy.is_some() || open.editor.is_none() {
		return;
	}
	let Ok(definition) = open.draft.check() else {
		open.tried = true;
		open.handle.shake(&mut app.ui);
		validate(app);
		return;
	};
	let env = open.found.as_ref().and_then(|f| f.env.as_ref());
	if env.is_some_and(|e| e.definition == definition) {
		return;
	}
	if open.requests.send(Req::Save(definition)).is_err() {
		return;
	}
	open.busy = Some(Busy::Saving);
	let handle = open.handle;
	handle.set_error(&mut app.ui, None);
	handle.set_busy(&mut app.ui, true);
	sync(app);
}

/// Set up / Fix with agent: closes the sheet and has omp draft its
/// checkout's environment on a fresh machine (fixing the failed build's
/// setup when the last build failed).
fn agent(app: &mut Tern) {
	let Some(open) = &app.desktop.cloud_env.open else {
		return;
	};
	if open.busy.is_some() {
		return;
	}
	let fix = open
		.found
		.as_ref()
		.and_then(|f| f.env.as_ref())
		.is_some_and(|e| matches!(e.status, EnvStatus::Failed { .. }));
	let root = open.root.clone();
	close(app);
	super::cloud::discover(app, root, fix);
}

/// Rebuild: builds the saved version again.
fn rebuild(app: &mut Tern) {
	request(app, Req::Rebuild, Busy::Rebuilding);
}

/// View log: reads the last build's log, shown once it lands.
fn read_log(app: &mut Tern) {
	request(app, Req::Log, Busy::Reading);
}

/// Sends `req` unless something already runs or nothing is saved.
fn request(app: &mut Tern, req: Req, busy: Busy) {
	let Some(open) = &mut app.desktop.cloud_env.open else {
		return;
	};
	let saved = open.found.as_ref().is_some_and(|f| f.env.is_some());
	if open.busy.is_some() || !saved || open.requests.send(req).is_err() {
		return;
	}
	open.busy = Some(busy);
	open.handle.set_error(&mut app.ui, None);
	sync(app);
}

/// Shows the build log, read-only, in a dialog over the sheet.
fn show_log(app: &mut Tern, text: String) {
	let Some(open) = &mut app.desktop.cloud_env.open else {
		return;
	};
	if let Some(log) = open.log.take() {
		log.close(&mut app.ui);
	}
	let subtitle = open.project.as_ref().map_or_default(ToString::to_string);
	let panel = app.regions.panel;
	let handle = Dialog::new(tr!("stage.cloud_env.build_log"))
		.subtitle(subtitle)
		.icon(Icon::List)
		.size(DialogSize::Lg)
		.cancel(tr!("stage.cloud_env.close"))
		.on_close(|doc| {
			crate::view::defer(doc, |app| {
				if let Some(open) = &mut app.desktop.cloud_env.open {
					open.log = None;
				}
			});
		})
		.open(&mut app.ui, panel);
	let ui = &mut app.ui;
	ui.attach_component_sheets(handle.layer, stencil_kit::DIALOG_HOST, &[CLOUD_ENV]);
	ui.add_class(handle.card, "ce-logd");
	let pre = ui!(retain ui, handle.body =>
		<pre class="ce-log mono" role="log" tabindex="0" aria-label={tr!("stage.cloud_env.build_log")}>{text}</pre>
	);
	ui.focus(pre);
	if let Some(open) = &mut app.desktop.cloud_env.open {
		open.log = Some(handle);
	}
}

/// The sheet was dismissed (Esc, Close, ×): its worker ends once it
/// finishes what it runs; a running build carries on.
fn closed(app: &mut Tern) {
	if let Some(open) = app.desktop.cloud_env.open.take() {
		forget(app, open);
	}
}

/// Closes the sheet.
fn close(app: &mut Tern) {
	if let Some(open) = app.desktop.cloud_env.open.take() {
		open.handle.close(&mut app.ui);
		forget(app, open);
	}
}

/// Stops an open sheet's timer and closes its log.
fn forget(app: &mut Tern, open: Open) {
	if let Some(timer) = open.timer {
		app.ui.cancel_timer_for(open.handle.card, timer);
	}
	if let Some(log) = open.log {
		log.close(&mut app.ui);
	}
}

#[cfg(test)]
mod tests {
	use std::collections::BTreeMap;

	use jiff::{SignedDuration, Timestamp};

	use super::{
		Draft, NOTES_MAX, Problem, RowsError, chip_text, map_to_rows, notes_count, rows_to_map,
	};
	use crate::cloud::{
		environment::{Definition, DefinitionError, Size},
		environments::EnvStatus,
	};

	fn rows(pairs: &[(&str, &str)]) -> super::Variables {
		pairs
			.iter()
			.map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
			.enumerate()
			.collect()
	}

	#[test]
	fn the_chip_says_where_the_build_stands() {
		let now = Timestamp::from_second(1_800_000_000).unwrap();
		let ago = |secs: i64| now - SignedDuration::from_secs(secs);
		let commit = Some("1a2b3c4d5e6f7a8b9c0d");
		assert_eq!(chip_text(&EnvStatus::NotBuilt, None, now), "Not built");
		assert_eq!(chip_text(&EnvStatus::Building, commit, now), "Building…");
		assert_eq!(
			chip_text(&EnvStatus::Failed { error: String::from("exit 1") }, commit, now),
			"Failed"
		);
		let ready = |secs| EnvStatus::Ready { built_at: ago(secs) };
		assert_eq!(chip_text(&ready(3 * 3600 + 5), commit, now), "Ready · 1a2b3c4 · 3h ago");
		assert_eq!(chip_text(&ready(20), commit, now), "Ready · 1a2b3c4 · just now");
		assert_eq!(chip_text(&ready(2 * 86_400), None, now), "Ready · 2d ago");
		// A short commit stays whole; a build stamped after now is just now.
		assert_eq!(chip_text(&ready(-30), Some("abc"), now), "Ready · abc · just now");
	}

	#[test]
	fn rows_and_maps_round_trip_sorted() {
		let env: BTreeMap<String, String> =
			[("PORT", "3000"), ("NODE_ENV", "development"), ("EMPTY", "")]
				.into_iter()
				.map(|(k, v)| (k.to_owned(), v.to_owned()))
				.collect();
		let back = map_to_rows(&env);
		assert_eq!(back, rows(&[("EMPTY", ""), ("NODE_ENV", "development"), ("PORT", "3000")]));
		assert_eq!(rows_to_map(&back), Ok(env));
	}

	#[test]
	fn rows_skip_blanks_trim_names_and_refuse_ambiguity() {
		assert_eq!(
			rows_to_map(&rows(&[(" PORT ", "1"), ("", ""), ("FLAG", "")])),
			Ok([("FLAG", ""), ("PORT", "1")]
				.into_iter()
				.map(|(k, v)| (k.to_owned(), v.to_owned()))
				.collect())
		);
		assert_eq!(rows_to_map(&rows(&[("A", "1"), (" ", "x")])), Err(RowsError::Unnamed(1)));
		assert_eq!(
			rows_to_map(&rows(&[("A", "1"), ("B", "2"), ("A ", "3")])),
			Err(RowsError::Duplicate { index: 2, key: String::from("A") })
		);
	}

	#[test]
	fn the_notes_counter_counts_utf8_bytes_to_16_kib() {
		assert_eq!(notes_count(""), (String::from("0 / 16,384 bytes"), false));
		let full = "a".repeat(NOTES_MAX);
		assert_eq!(notes_count(&full), (String::from("16,384 / 16,384 bytes"), false));
		// 8,192 two-byte characters fill it exactly; one more byte is over.
		let accents = "é".repeat(NOTES_MAX / 2);
		assert_eq!(accents.chars().count(), 8_192);
		assert_eq!(notes_count(&accents), (String::from("16,384 / 16,384 bytes"), false));
		let over = format!("{}é", "a".repeat(NOTES_MAX - 1));
		assert_eq!(notes_count(&over), (String::from("16,385 / 16,384 bytes"), true));
		// The counter and validation agree at the boundary.
		let draft = |notes: &str| Draft {
			dir: String::from("~/app"),
			size: Size::Default,
			setup: String::from("true"),
			notes: notes.to_owned(),
			..Draft::default()
		};
		assert!(draft(&accents).check().is_ok());
		assert_eq!(
			draft(&over).check(),
			Err(Problem::Definition(DefinitionError::NotesTooLong(NOTES_MAX + 1)))
		);
	}

	#[test]
	fn drafts_round_trip_definitions() {
		let definition = Definition {
			dir:         String::from("/srv/app"),
			size:        Size::Large,
			setup:       String::from("npm ci"),
			maintenance: String::from("npm install"),
			start:       String::from("npm run dev"),
			env:         [(String::from("PORT"), String::from("3000"))].into(),
			notes:       String::from("Use pnpm."),
		};
		assert_eq!(Draft::of(&definition).check(), Ok(definition));
		let draft =
			Draft { dir: String::from("relative"), setup: String::from("make"), ..Draft::default() };
		assert_eq!(draft.check(), Err(Problem::Definition(DefinitionError::InvalidDir)));
		// Variables are rows until they make a map.
		let draft = Draft { rows: rows(&[("", "orphan")]), ..draft };
		assert_eq!(draft.check(), Err(Problem::Rows(RowsError::Unnamed(0))));
	}
}
