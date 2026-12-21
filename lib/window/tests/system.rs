//! The [`Integration`] extension in headless sessions: dialogs, state,
//! global input, permissions, launches, shares, registration and clipboard
//! writes, answered by the extension's words.

use std::{cell::RefCell, fs, path::PathBuf, rc::Rc};

use serde_json::{Value, json};
use stencil_harness::{Harness, Session, Viewport, scenario::NoWorld};
use stencil_platform as platform;
use stencil_ui::{Document, EventKind};
use stencil_window::{
	App, ClipboardData, Doc, Extensions, Mode, Service,
	system::{HasSystem, Integration, System, SystemEvent},
};

/// Click handlers' deferred app mutations, flushed when the extension reads
/// [`HasSystem::system`].
type Actions<T> = Rc<RefCell<Vec<Box<dyn FnOnce(&mut T)>>>>;

/// Drains `pending` and runs each queued action against `app`.
fn flush<T>(app: &mut T, pending: &Actions<T>) {
	for action in std::mem::take(&mut *pending.borrow_mut()) {
		action(app);
	}
}

/// A document whose buttons open a file dialog and a message box and
/// set Dock and window state, logging its system events.
struct Desk {
	/// The UI.
	ui:       Document,
	/// Its system integration.
	system:   System,
	/// Click actions queued for [`HasSystem::system`].
	pending:  Actions<Self>,
	/// Dialog answers its continuations took, as they arrive.
	answered: Vec<platform::DialogResult>,
	/// System events as they arrive.
	events:   Vec<SystemEvent>,
}

impl Doc for Desk {
	const SERVICES: &'static [Service] = &[stencil_window::system::service::<Self>()];

	fn ui(&mut self) -> &mut Document {
		&mut self.ui
	}
}

impl HasSystem for Desk {
	fn system(&mut self) -> &mut System {
		let pending = Rc::clone(&self.pending);
		flush(self, &pending);
		&mut self.system
	}

	fn system_event(&mut self, event: &SystemEvent) {
		self.events.push(event.clone());
	}
}

impl Harness for Desk {
	type World = NoWorld<Self>;
}

impl App for Desk {
	const ID: &'static str = "com.example.desk";
	const NAME: &'static str = "desk";

	fn window() -> platform::WindowOptions {
		platform::WindowOptions::default()
	}

	fn extensions<D: Doc>() -> Extensions<D> {
		Extensions::default().with(Integration::default())
	}

	fn boot(_: &[String], _: Mode) -> Result<Self, String> {
		let mut ui = Document::new();
		ui.add_sheet("desk.css", "div{height:50px}");
		let body = ui.body();
		let mut div = |class: &str| {
			let node = ui.create(stencil_ui::Tag::Div);
			ui.append(body, node);
			ui.add_class(node, class);
			node
		};
		let (open, ask, status) = (div("open"), div("ask"), div("status"));
		let pending: Actions<Self> = Rc::default();
		let q = Rc::clone(&pending);
		ui.on(open, EventKind::Click, move |_, _| {
			q.borrow_mut().push(Box::new(|desk: &mut Self| {
				let dialog = platform::OpenDialog { multiple: true, ..Default::default() };
				desk
					.system
					.open_dialog_then(dialog, |desk: &mut Self, result| desk.answered.push(result));
			}));
		});
		let q = Rc::clone(&pending);
		ui.on(ask, EventKind::Click, move |_, _| {
			q.borrow_mut().push(Box::new(|desk: &mut Self| {
				let message = platform::MessageBox {
					message: "Discard changes?".to_owned(),
					buttons: vec!["Keep".to_owned(), "Discard".to_owned()],
					cancel: Some(0),
					checkbox: Some(("Don't ask again".to_owned(), false)),
					..Default::default()
				};
				desk
					.system
					.message_box_then(message, |desk: &mut Self, result| desk.answered.push(result));
			}));
		});
		let q = Rc::clone(&pending);
		ui.on(status, EventKind::Click, move |_, _| {
			q.borrow_mut().push(Box::new(|desk: &mut Self| {
				desk.system.set_badge(Some("3"));
				desk.system.set_title("Desk — a.txt");
				desk.system.set_progress(platform::Progress::Normal(0.5));
				desk
					.system
					.register_global_shortcut("CmdOrCtrl+Shift+D".parse().expect("accelerator"));
			}));
		});
		Ok(Self { ui, system: System::default(), pending, answered: Vec::new(), events: Vec::new() })
	}
}

/// A booted [`Desk`] session.
fn desk(name: &str) -> Session<Desk> {
	let mut session = Session::<Desk>::new(Vec::new()).expect("a GPU");
	let viewport = Viewport { width: 400.0, height: 300.0, scale: 1.0 };
	session
		.open(name, PathBuf::new(), viewport, false, "")
		.expect("boots");
	session
}

/// The `ctl system` log's haptic entries.
fn haptic_log(session: &mut Session<Desk>) -> Vec<Value> {
	let system = session.control("system").0.expect("system").expect("json");
	system["log"]
		.as_array()
		.expect("a log")
		.iter()
		.filter(|entry| {
			entry["op"]
				.as_str()
				.is_some_and(|op| op.starts_with("haptic"))
		})
		.cloned()
		.collect()
}

#[test]
fn selection_and_notification_haptics_round_trip_by_name() {
	use platform::{HapticFeedback, HapticOutcome, HostError};

	let mut session = desk("haptics");
	let selection = session.app().system.haptic(HapticFeedback::Selection);
	let success = session.app().system.haptic(HapticFeedback::Success);
	session.control("wait 1").0.expect("flushes requests");
	assert!(session.app().events.is_empty(), "no fake outcome before a reply");
	let system = session.control("system").0.expect("system").expect("json");
	assert_eq!(system["haptics"]["capability"], json!("simulated"));
	assert_eq!(
		system["haptics"]["pending"],
		json!([
			{ "id": selection.0, "feedback": "selection" },
			{ "id": success.0, "feedback": "success" },
		])
	);

	session
		.control(&format!("haptic-reply {} submitted", success.0))
		.0
		.expect("answers the notification by id");
	session
		.control("haptic-reply unsupported")
		.0
		.expect("answers the oldest, the selection");
	assert_eq!(session.app().events, [
		SystemEvent::Haptic {
			id:       success,
			feedback: HapticFeedback::Success,
			result:   Ok(HapticOutcome::Submitted),
		},
		SystemEvent::Haptic {
			id:       selection,
			feedback: HapticFeedback::Selection,
			result:   Err(HostError::Unsupported),
		},
	]);
	assert_eq!(haptic_log(&mut session), [
		json!({ "op": "haptic", "id": selection.0, "feedback": "selection" }),
		json!({ "op": "haptic", "id": success.0, "feedback": "success" }),
		json!({
			"op": "haptic-reply", "id": success.0, "feedback": "success", "simulated": true,
			"result": { "status": "submitted" },
		}),
		json!({
			"op": "haptic-reply", "id": selection.0, "feedback": "selection", "simulated": true,
			"result": { "status": "unsupported" },
		}),
	]);
	assert_eq!(
		session.control("haptic-reply submitted").0,
		Err("haptic-reply: no pending haptic".to_owned())
	);
}

#[test]
fn disabled_haptics_fail_at_once_and_leave_nothing_to_answer() {
	use platform::{HapticFeedback, HostError};

	let mut session = desk("haptics-off");
	session.app().system.set_haptics_enabled(false);
	let id = session.app().system.haptic(HapticFeedback::Warning);
	session.control("wait 1").0.expect("flushes the request");
	assert_eq!(session.app().events, [SystemEvent::Haptic {
		id,
		feedback: HapticFeedback::Warning,
		result: Err(HostError::Failed("haptic feedback is disabled by the app".to_owned())),
	}]);
	let system = session.control("system").0.expect("system").expect("json");
	assert_eq!(system["haptics"]["enabled"], json!(false));
	assert_eq!(system["haptics"]["pending"], json!([]));
	assert_eq!(haptic_log(&mut session), [json!({
		"op": "haptic", "id": id.0, "feedback": "warning",
	})]);
	assert_eq!(
		session.control("haptic-reply submitted").0,
		Err("haptic-reply: no pending haptic".to_owned())
	);
}

#[test]
fn system_commands_answer_dialogs_and_show_state() {
	let mut session = Session::<Desk>::new(Vec::new()).expect("a GPU");
	let viewport = Viewport { width: 400.0, height: 300.0, scale: 1.0 };
	session
		.open("system", PathBuf::new(), viewport, false, "")
		.expect("boots");
	let mut run = |line: &str| session.control(line).0;

	assert_eq!(
		run("global-shortcut CmdOrCtrl+Shift+D"),
		Err("global-shortcut: `CmdOrCtrl+Shift+D` is not registered".to_owned())
	);
	run("click .open").expect("opens a dialog");
	run("click .ask").expect("opens a message box");
	let system = run("system").expect("system").expect("json");
	assert_eq!(system["dialogs"][0]["kind"], json!("open"));
	assert_eq!(system["dialogs"][0]["multiple"], json!(true));
	assert_eq!(system["dialogs"][1]["kind"], json!("message"));
	assert_eq!(system["dialogs"][1]["buttons"], json!(["Keep", "Discard"]));
	assert_eq!(
		run("dialog 2 open /x"),
		Err(
			"dialog: dialog 2 is a message dialog (answer it with `dialog button N` or `dialog \
			 cancel`)"
				.to_owned()
		)
	);

	assert_eq!(run("dialog open /a /b"), Ok(Some(json!({ "id": 1 }))));
	assert_eq!(run("dialog button 1 checked"), Ok(Some(json!({ "id": 2 }))));
	assert_eq!(run("dialog cancel"), Err("dialog: no pending dialog".to_owned()));
	assert_eq!(run("system").expect("system").expect("json")["dialogs"], json!([]));

	run("click .status").expect("sets state");
	let system = run("system").expect("system").expect("json");
	assert_eq!(system["badge"], json!("3"));
	assert_eq!(system["title"], json!("Desk — a.txt"));
	assert_eq!(system["progress"], json!({ "state": "normal", "value": 0.5 }));
	assert_eq!(system["shortcuts"], json!(["CmdOrCtrl+Shift+D"]));
	run("global-shortcut CmdOrCtrl+Shift+D").expect("registered now");
	drop(run);

	let desk = session.app();
	let shortcut = "CmdOrCtrl+Shift+D".parse().expect("accelerator");
	assert_eq!(desk.answered, [
		platform::DialogResult::Open { files: vec!["/a".into(), "/b".into()], blobs: Vec::new() },
		platform::DialogResult::Message { button: 1, checked: true },
	]);
	assert_eq!(desk.events, [SystemEvent::GlobalShortcut(shortcut)]);
}

#[test]
fn global_input_permissions_and_sounds_headless() {
	static MEOW: &[u8] = b"not really audio";
	let mut session = Session::<Desk>::new(Vec::new()).expect("a GPU");
	let viewport = Viewport { width: 400.0, height: 300.0, scale: 1.0 };
	session
		.open("monitor", PathBuf::new(), viewport, false, "")
		.expect("boots");
	assert_eq!(
		session.control("global-input key").0,
		Err("global-input: no document has the input monitor on".to_owned())
	);
	session.app().system.set_input_monitor(true);
	session.control("global-input key").0.expect("delivers");
	session
		.control("global-input scroll 0 -12.5")
		.0
		.expect("delivers");
	assert_eq!(session.app().events, [
		SystemEvent::GlobalInput(platform::GlobalInput::KeyDown),
		SystemEvent::GlobalInput(platform::GlobalInput::Scroll { dx: 0.0, dy: -12.5 }),
	]);

	let system = &mut session.app().system;
	assert_eq!(system.permission(platform::Permission::Accessibility), None);
	system.request_permission(platform::Permission::Accessibility);
	system.play_sound("meow", platform::Sound { data: MEOW, volume: 1.5, looped: false });
	system.stop_sound("purring");
	session
		.control("permission accessibility on")
		.0
		.expect("grants");
	session
		.control("permission input-monitoring off")
		.0
		.expect("revokes");
	let system = &session.app().system;
	assert_eq!(system.permission(platform::Permission::Accessibility), Some(true));
	assert_eq!(system.permission(platform::Permission::InputMonitoring), Some(false));

	let state = session.control("system").0.expect("system").expect("json");
	assert_eq!(state["inputMonitor"], json!(true));
	assert_eq!(
		state["permissions"],
		json!({
			"accessibility": true, "input-monitoring": false,
			"full-disk-access": null, "local-network": null, "developer-tools": null,
		})
	);
	assert_eq!(
		state["log"],
		json!([
			{ "op": "request-permission", "permission": "accessibility" },
			{ "op": "play-sound", "key": "meow", "bytes": MEOW.len(), "volume": 1.0, "looped": false },
			{ "op": "stop-sound", "key": "purring" },
		])
	);
}

#[test]
fn secure_input_needs_window_focus_and_a_password_field_or_the_app() {
	let mut session = Session::<Desk>::new(Vec::new()).expect("a GPU");
	let viewport = Viewport { width: 400.0, height: 300.0, scale: 1.0 };
	session
		.open("secure", PathBuf::new(), viewport, false, "")
		.expect("boots");
	let secure = |session: &mut Session<Desk>| {
		session.control("system").0.expect("system").expect("json")["secure_input"].clone()
	};
	assert_eq!(secure(&mut session), json!(false));

	let ui = &mut session.app().ui;
	let field = ui.create(stencil_ui::Tag::Input);
	ui.set_attr(field, "type", "password");
	let body = ui.body();
	ui.append(body, field);
	ui.focus(field);
	assert_eq!(secure(&mut session), json!(true), "focused password field");
	session
		.control("window-focus off")
		.0
		.expect("blurs the window");
	assert_eq!(secure(&mut session), json!(false), "window not focused");
	session
		.control("window-focus on")
		.0
		.expect("focuses the window");
	assert_eq!(secure(&mut session), json!(true));

	session.app().ui.blur();
	assert_eq!(secure(&mut session), json!(false), "no password field focused");
	session.app().system.set_secure_input(true);
	assert_eq!(secure(&mut session), json!(true), "the app asks");
	session
		.control("window-focus off")
		.0
		.expect("blurs the window");
	assert_eq!(secure(&mut session), json!(false), "the app's wish waits for focus");
}

/// A document that shares, registers its associations, registers for push
/// and shows a live activity from buttons, logging its boot arguments and
/// system events.
struct Launcher {
	/// The UI.
	ui:      Document,
	/// Its system integration.
	system:  System,
	/// Click actions queued for [`HasSystem::system`].
	pending: Actions<Self>,
	/// The arguments it booted from.
	args:    Vec<String>,
	/// System events as they arrive.
	events:  Vec<SystemEvent>,
	/// How many times it showed its live activity.
	live:    u32,
}

impl Doc for Launcher {
	const SERVICES: &'static [Service] = &[stencil_window::system::service::<Self>()];

	fn ui(&mut self) -> &mut Document {
		&mut self.ui
	}
}

impl HasSystem for Launcher {
	fn system(&mut self) -> &mut System {
		let pending = Rc::clone(&self.pending);
		flush(self, &pending);
		&mut self.system
	}

	fn system_event(&mut self, event: &SystemEvent) {
		self.events.push(event.clone());
	}
}

impl Harness for Launcher {
	type World = NoWorld<Self>;
}

impl App for Launcher {
	const ID: &'static str = "com.example.launcher";
	const NAME: &'static str = "launcher";

	fn window() -> platform::WindowOptions {
		platform::WindowOptions::default()
	}

	fn extensions<D: Doc>() -> Extensions<D> {
		Extensions::default().with(Integration::default())
	}

	fn boot(args: &[String], _: Mode) -> Result<Self, String> {
		let mut ui = Document::new();
		ui.add_sheet("launcher.css", "div{height:50px}");
		let body = ui.body();
		let mut div = |class: &str| {
			let node = ui.create(stencil_ui::Tag::Div);
			ui.append(body, node);
			ui.add_class(node, class);
			node
		};
		let (share, register, push) = (div("share"), div("register"), div("push"));
		let (live, live_end) = (div("live"), div("live-end"));
		let pending: Actions<Self> = Rc::default();
		let q = Rc::clone(&pending);
		ui.on(share, EventKind::Click, move |_, _| {
			q.borrow_mut().push(Box::new(|app: &mut Self| {
				let data = platform::ShareData {
					text: Some("hello".to_owned()),
					urls: vec!["https://stencil.so".to_owned()],
					..Default::default()
				};
				let anchor = platform::Rect::new(1.0, 2.0, 3.0, 4.0);
				app.system.share(data, anchor);
			}));
		});
		let q = Rc::clone(&pending);
		ui.on(register, EventKind::Click, move |_, _| {
			q.borrow_mut().push(Box::new(|app: &mut Self| {
				app.system.register_associations();
				app.system.is_default_for_scheme("launcher");
			}));
		});
		let q = Rc::clone(&pending);
		ui.on(push, EventKind::Click, move |_, _| {
			q.borrow_mut().push(Box::new(|app: &mut Self| {
				app.system.register_push();
				app.system.set_push_keys(&[stencil_window::system::PushKey {
					grant: "g1".to_owned(),
					key:   [7; 32],
					host:  "devbox".to_owned(),
				}]);
			}));
		});
		let q = Rc::clone(&pending);
		ui.on(live, EventKind::Click, move |_, _| {
			q.borrow_mut().push(Box::new(|app: &mut Self| {
				let waits = app.live > 0;
				app.live += 1;
				app.system
					.live_activity(stencil_window::system::LiveActivity {
						id:      "g1".to_owned(),
						state:   format!(
							r#"{{"state":"{}"}}"#,
							if waits { "waiting" } else { "working" }
						),
						alert:   waits,
						stale_s: 180,
					});
			}));
		});
		let q = Rc::clone(&pending);
		ui.on(live_end, EventKind::Click, move |_, _| {
			q.borrow_mut().push(Box::new(|app: &mut Self| {
				app.system.end_live_activity(
					"g1",
					None,
					stencil_window::system::LiveActivityEnd::After(240),
				);
			}));
		});
		Ok(Self {
			ui,
			system: System::default(),
			pending,
			args: args.to_vec(),
			events: Vec::new(),
			live: 0,
		})
	}
}

/// A [`Launcher`] session started from `args`, its first scenario open.
fn launcher(args: &[&str]) -> Session<Launcher> {
	let args = args.iter().map(|arg| (*arg).to_owned()).collect();
	let mut session = Session::<Launcher>::new(args).expect("a GPU");
	let viewport = Viewport { width: 400.0, height: 300.0, scale: 1.0 };
	session
		.open("launch", PathBuf::new(), viewport, false, "")
		.expect("boots");
	session
}

#[test]
fn launch_opens_arrive_after_boot_and_second_launches_split_theirs() {
	let mut session =
		launcher(&["--open-url", "launcher://a", "--flag", "--open-file=/tmp/x.txt", "rest"]);
	assert_eq!(session.app().args, ["--flag", "rest"]);
	assert_eq!(session.app().events, [
		SystemEvent::OpenUrl("launcher://a".to_owned()),
		SystemEvent::OpenFiles(vec!["/tmp/x.txt".into()]),
	]);

	session.app().events.clear();
	session
		.control("second-instance --open-url launcher://b tail")
		.0
		.expect("delivered");
	let cwd = std::env::current_dir().unwrap_or_default();
	assert_eq!(session.app().events, [
		SystemEvent::SecondInstance { args: vec!["tail".to_owned()], cwd },
		SystemEvent::OpenUrl("launcher://b".to_owned()),
	]);
}

#[test]
fn share_finish_answers_the_shown_share() {
	let mut session = launcher(&[]);
	let mut run = |line: &str| session.control(line).0;
	assert_eq!(run("share-finish"), Err("share-finish: no share UI is shown".to_owned()));
	run("click .share").expect("shares");
	let system = run("system").expect("system").expect("json");
	assert_eq!(system["share"]["text"], json!("hello"));
	assert_eq!(system["share"]["urls"], json!(["https://stencil.so"]));
	assert_eq!(system["share"]["anchor"], json!([1.0, 2.0, 3.0, 4.0]));
	run("share-finish com.apple.share.Mail.compose").expect("finishes");
	assert_eq!(run("system").expect("system").expect("json")["share"], Value::Null);
	assert_eq!(run("share-finish cancel"), Err("share-finish: no share UI is shown".to_owned()));
	drop(run);
	assert_eq!(session.app().events, [SystemEvent::ShareFinished(Some(
		"com.apple.share.Mail.compose".to_owned()
	))]);
}

#[test]
fn headless_registration_only_flips_the_recorded_state() {
	let _ = stencil_window::set_associations(platform::Associations {
		schemes:    vec![platform::UrlScheme {
			scheme: "launcher".to_owned(),
			name:   "Launcher link".to_owned(),
		}],
		file_types: Vec::new(),
		folders:    false,
	});
	let mut session = launcher(&[]);
	session.control("click .register").0.expect("registers");
	let system = session.control("system").0.expect("system").expect("json");
	assert_eq!(system["associations"]["registered"], json!(true));
	assert_eq!(session.app().events, [
		SystemEvent::Associations { registered: true },
		SystemEvent::DefaultForScheme { scheme: "launcher".to_owned(), default: true },
	]);
}

#[test]
fn push_token_answers_a_registration_and_the_state_names_grants_without_keys() {
	let mut session = launcher(&[]);
	let mut run = |line: &str| session.control(line).0;
	assert_eq!(
		run("push-token 00ff17"),
		Err("push-token: the document did not register for push".to_owned())
	);
	let system = run("system").expect("system").expect("json");
	assert_eq!(system["push"], json!({ "registering": false, "keys": [] }));

	run("click .push").expect("registers");
	let system = run("system").expect("system").expect("json");
	assert_eq!(
		system["push"],
		json!({
			"registering": true,
			"keys": [{ "grant": "g1", "host": "devbox" }],
		})
	);
	assert!(!system.to_string().contains("7,7,7"), "no key bytes in the state or its log");

	run("push-token 00ff17").expect("answers");
	run("push-token fail \"no network\"").expect("refuses");
	run("push-token 00ff18").expect("the system replaced the token");
	drop(run);
	let token = |hex: &str| {
		SystemEvent::PushToken(Ok(stencil_window::system::PushToken {
			service: stencil_window::system::PushService::Apns { sandbox: true },
			token:   hex.to_owned(),
		}))
	};
	assert_eq!(session.app().events, [
		token("00ff17"),
		SystemEvent::PushToken(Err("no network".to_owned())),
		token("00ff18"),
	]);
}

#[test]
fn a_live_activity_is_listed_until_it_ends_and_its_tokens_and_answers_arrive() {
	let mut session = launcher(&[]);
	let mut run = |line: &str| session.control(line).0;
	let live = |system: &Value| system["liveActivities"].clone();
	let system = run("system").expect("system").expect("json");
	assert_eq!(live(&system), json!({ "available": true, "shown": [] }));

	run("click .live").expect("shows");
	let system = run("system").expect("system").expect("json");
	assert_eq!(
		live(&system)["shown"],
		json!([{
			"id": "g1", "state": { "state": "working" }, "alert": false, "stale_s": 180,
		}])
	);
	run("click .live").expect("updates");
	let system = run("system").expect("system").expect("json");
	assert_eq!(
		live(&system)["shown"],
		json!([{ "id": "g1", "state": { "state": "waiting" }, "alert": true, "stale_s": 180 }]),
		"the same id is one activity, updated"
	);

	run("click .live-end").expect("ends");
	let system = run("system").expect("system").expect("json");
	assert_eq!(live(&system)["shown"], json!([]));
	let ended = system["log"].as_array().and_then(|log| log.last()).cloned();
	assert_eq!(ended, Some(json!({ "op": "end-live-activity", "id": "g1", "after_s": 240 })));

	// Tokens and a button press need no shown activity: the system hands
	// them to an app it launched for them too.
	run("live-activity-token 80af").expect("the token that starts one");
	run("live-activity-token g1 80b0").expect("the activity's token");
	run("live-activity-token g1 none").expect("gone");
	run("live-activity-answer g1 ask-7 deny").expect("a button");
	drop(run);
	let token = |id: Option<&str>, token: Option<&str>| SystemEvent::LiveActivityToken {
		id:    id.map(str::to_owned),
		token: token.map(str::to_owned),
	};
	assert_eq!(session.app().events, [
		token(None, Some("80af")),
		token(Some("g1"), Some("80b0")),
		token(Some("g1"), None),
		SystemEvent::LiveActivityAnswer {
			id:     "g1".to_owned(),
			ask:    "ask-7".to_owned(),
			answer: "deny".to_owned(),
		},
	]);
}

#[test]
fn the_state_shows_whether_background_grace_is_asked_for() {
	let mut session = launcher(&[]);
	let grace = |session: &mut Session<Launcher>| {
		session.control("system").0.expect("system").expect("json")["backgroundGrace"].clone()
	};
	assert_eq!(grace(&mut session), json!(false));
	session.app().system.set_background_grace(true);
	assert_eq!(grace(&mut session), json!(true));
	session.app().system.set_background_grace(false);
	assert_eq!(grace(&mut session), json!(false));
}

/// A document that copies its own clipboard flavor beside text and pastes
/// raw flavors itself, logging what each paste read.
struct Clipper {
	/// The UI.
	ui:      Document,
	/// Its system integration.
	system:  System,
	/// Click actions queued for [`HasSystem::system`].
	pending: Actions<Self>,
	/// One line per paste: the types present, then each flavor read.
	log:     Vec<String>,
}

impl HasSystem for Clipper {
	fn system(&mut self) -> &mut System {
		let pending = Rc::clone(&self.pending);
		flush(self, &pending);
		&mut self.system
	}
}

impl Doc for Clipper {
	const SERVICES: &'static [Service] = &[stencil_window::system::service::<Self>()];

	fn ui(&mut self) -> &mut Document {
		&mut self.ui
	}

	fn paste(&mut self, clipboard: &dyn stencil_window::Clipboard) -> bool {
		let read = clipboard.flavors(&["com.example.board", "com.apple.drawing"]);
		let flavors: Vec<String> = read
			.iter()
			.map(|(kind, bytes)| format!("{kind}={}", String::from_utf8_lossy(bytes)))
			.collect();
		let text = clipboard.data().text.unwrap_or_default();
		self
			.log
			.push(format!("{:?} {} text={text}", clipboard.types(), flavors.join(" ")));
		!read.is_empty()
	}
}

impl Harness for Clipper {
	type World = NoWorld<Self>;
}

impl App for Clipper {
	const ID: &'static str = "com.example.clipper";
	const NAME: &'static str = "clipper";

	fn window() -> platform::WindowOptions {
		platform::WindowOptions::default()
	}

	fn extensions<D: Doc>() -> Extensions<D> {
		Extensions::default().with(Integration::default())
	}

	fn boot(_: &[String], _: Mode) -> Result<Self, String> {
		let mut ui = Document::new();
		ui.add_sheet("clipper.css", "div{height:50px}");
		let body = ui.body();
		let copy = ui.create(stencil_ui::Tag::Div);
		ui.append(body, copy);
		ui.add_class(copy, "copy");
		let pending: Actions<Self> = Rc::default();
		let q = Rc::clone(&pending);
		ui.on(copy, EventKind::Click, move |_, _| {
			q.borrow_mut().push(Box::new(|doc: &mut Self| {
				doc.system.set_clipboard(ClipboardData {
					text: Some("2 shapes".to_owned()),
					custom: vec![("com.example.board".to_owned(), b"{\"shapes\":2}".to_vec())],
					..ClipboardData::default()
				});
			}));
		});
		Ok(Self { ui, system: System::default(), pending, log: Vec::new() })
	}
}

#[test]
fn the_headless_clipboard_keeps_raw_flavors_for_the_documents_paste() {
	let mut session = Session::<Clipper>::new(Vec::new()).expect("a GPU");
	let viewport = Viewport { width: 400.0, height: 300.0, scale: 1.0 };
	session
		.open("clipboard", PathBuf::new(), viewport, false, "")
		.expect("boots");
	let run = |session: &mut Session<Clipper>, line: &str| session.control(line).0.expect(line);
	run(&mut session, "click .copy");
	run(&mut session, "wait 1");
	run(&mut session, "key Meta+v");
	let drawing = std::env::temp_dir().join(format!("stencil-drawing-{}.bin", std::process::id()));
	fs::write(&drawing, b"pk").expect("writes the fixture");
	let line = format!("clipboard text hi flavor com.apple.drawing {}", drawing.display());
	run(&mut session, &line);
	run(&mut session, "key Meta+v");
	run(&mut session, "clipboard clear");
	run(&mut session, "key Meta+v");
	fs::remove_file(&drawing).expect("removes the fixture");
	assert_eq!(session.app().log, [
		r#"["com.example.board"] com.example.board={"shapes":2} text=2 shapes"#,
		r#"["com.apple.drawing"] com.apple.drawing=pk text=hi"#,
		"[]  text=",
	]);
}
