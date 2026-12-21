//! The session daemon in the window: replacing a stale one, restarting an
//! outdated one or, on macOS, one under a stale code identity.
//!
//! Only a daemon from before protocol 12 hangs up on the window's hello
//! ([`Session::stale_daemon`]): [`ask`] opens a native dialog and
//! [`dialog`] answers it. Replace stops the old daemon and starts this
//! build's, which restores its sessions ([`Session::replace_daemon`]); Keep
//! runs the window's panes in the window ([`Session::keep_stale_daemon`]).
//! A Tern that Restart to Update started replaces it without asking: its
//! user already chose to update.
//!
//! A daemon of another build, or of an older protocol level, serves the
//! window and keeps its programs running ([`Session::daemon_outdated`]), but
//! starts new panes with its own build's code: its shell integration, its
//! `TERM_PROGRAM_VERSION`. [`offer`] has a packaged window upgrade it as
//! soon as it attaches when nothing is lost by it
//! ([`Session::restart_probe`]: from protocol 13 on Unix the
//! daemon becomes this build in place, and from protocol 67 on macOS it
//! hands everything to a new daemon process of this build; either way every
//! program keeps running), the way an update finishes. Otherwise an older
//! daemon stops and this build's
//! restores what it saved, as does on Windows any daemon, and on macOS one a
//! Tern spawned itself, which Tern's launch agent replaces (else the app
//! stays "Running in Background" in the Dock after it quits): a Tern that
//! Restart to Update started restarts it all the same when no program would
//! end, else a dialog asks at
//! every launch until it is restarted (a development build offers it once
//! per window in a toast instead). The
//! palette's Restart session daemon (listed whenever the daemon can become
//! this build, [`restartable`], outdated or not) runs [`restart`]
//! ([`Session::restart_daemon`]), which asks first when programs would end
//! and something would be lost. New Window stays shut beside an outdated
//! daemon ([`refuse_window`] offers the restart instead).
//!
//! A restart ends programs only with its user's word or when nothing is
//! lost ([`Programs`]): one that promised, or did not say, that everything
//! keeps running only ever upgrades in place. A daemon that can't (its
//! handoff failed, it timed out) runs on unchanged with the window
//! attached; a toast says why, and a dialog offers the restart that ends
//! its programs.
//!
//! On macOS a daemon process keeps the code identity it started with, even
//! once it became this build in place, and macOS privacy (TCC) holds it
//! against every program it starts: after an update replaced Tern, they are
//! refused Documents and other folders. `renew` shows a card at the foot
//! of the banner stack while the attached daemon runs under another
//! identity than this window (`Session::daemon_other_identity`): its
//! Restart stops it and starts this build's, asking first when programs
//! would end; Later puts it away in this window. Handing the programs to a
//! new process would not do: a program answers to macOS privacy as the
//! process that started it, so the old one would stay behind for them
//! under the identity refused.
//!
//! [`Session::stale_daemon`]: crate::session::Session::stale_daemon
//! [`Session::replace_daemon`]: crate::session::Session::replace_daemon
//! [`Session::keep_stale_daemon`]: crate::session::Session::keep_stale_daemon
//! [`Session::daemon_outdated`]: crate::session::Session::daemon_outdated
//! [`Session::restart_probe`]: crate::session::Session::restart_probe
//! [`Session::restart_daemon`]: crate::session::Session::restart_daemon

use std::sync::atomic::{AtomicBool, Ordering};

use stencil_i18n::tr;
use stencil_kit::ToastLevel;
#[cfg(target_os = "macos")]
use stencil_ui::{NodeId, ui};
use stencil_window::system::{DialogResult, MessageBox, MessageKind};
#[cfg(target_os = "macos")]
use tern_icons::Icon;

use super::Tern;
use crate::daemon::client::Programs;

/// Asks once whether to replace the older daemon
/// [`Session::stale_daemon`](crate::session::Session::stale_daemon) names;
/// after Restart to Update, replaces it at once.
pub fn ask(app: &mut Tern) {
	super::file::open_held(app);
	#[cfg(desktop)]
	super::session_link::open_held(app);
	if let Some(why) = app.session.take_kept()
		&& restartable(app)
	{
		ask_ending(app, Some(&why));
	}
	poll_probe(app);
	if app.daemon_ux.asking {
		return;
	}
	if app.session.daemon.stale.is_none() {
		return;
	}
	#[cfg(hosts)]
	if crate::update::restarted() {
		app.session.replace_daemon();
		app.render();
		return;
	}
	let detail = String::from(
		"It is from an older Tern that cannot read this window's hello, so they cannot talk. \
		 Replacing it restarts every program it runs: omp sessions resume, agents and editors start \
		 again, other panes come back as shells with their scrollback. Keeping it runs this \
		 window's programs in the window, and they end when it closes.",
	);
	app.daemon_ux.asking = true;
	let question = MessageBox {
		kind:     MessageKind::Warning,
		title:    Some(tr!("stage.daemon.session_daemon").into_owned()),
		message:  tr!("stage.daemon.replace_the_session_daemon_from_an_older").into_owned(),
		detail:   Some(detail),
		buttons:  vec![
			tr!("stage.daemon.replace").into_owned(),
			tr!("stage.daemon.keep").into_owned(),
		],
		default:  0,
		cancel:   Some(1),
		checkbox: None,
	};
	crate::view::ask::message_box_then(app, question, |app: &mut Tern, result| {
		app.daemon_ux.asking = false;
		match result {
			DialogResult::Message { button: 0, .. } => app.session.replace_daemon(),
			_ => app.session.keep_stale_daemon(),
		}
		app.render();
	});
}

/// Whether to offer restarting this machine's daemon: it is another build
/// than this window's, and this window is the build installed (a window an
/// update left behind would downgrade it).
pub fn outdated(app: &Tern) -> bool {
	#[cfg(hosts)]
	if super::update::behind(app) {
		return false;
	}
	app.session.daemon_outdated()
}

/// Whether the palette offers [`restart`].
///
/// It does when this machine's daemon can become
/// this build ([`Session::daemon_restartable`]), and this window is the build
/// installed. Unlike [`outdated`], also when it already runs this build.
///
/// [`Session::daemon_restartable`]: crate::session::Session::daemon_restartable
pub fn restartable(app: &Tern) -> bool {
	#[cfg(hosts)]
	if super::update::behind(app) {
		return false;
	}
	app.daemon_ux.probe.is_none() && app.session.daemon_restartable()
}

/// The process asked [`offer`]'s question already: its windows ask once per
/// launch.
static ASKED: AtomicBool = AtomicBool::new(false);

/// What a window does about an outdated daemon ([`upgrade`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Upgrade {
	/// Restarts it at once, doing to its programs only this.
	Now(Programs),
	/// Asks whether to restart it, in a dialog at every launch.
	Ask,
	/// Offers to restart it, in a toast.
	Offer,
}

/// What a window does about an outdated daemon.
///
/// A packaged window (`packaged`) restarts it at once when every program
/// keeps running (`keeps_programs`), the way an update finishes, keeping
/// them ([`Programs::Keep`]), or after Restart to Update (`restarted`: its
/// user chose to update) when the restart loses nothing it runs
/// (`loses_nothing`, which asks the daemon: called only then), which may
/// end them ([`Programs::MayEnd`]). Otherwise it asks. A development build
/// only offers it in a toast: its executable is a checkout's, which the
/// daemon should not come to run unasked, and one attaching to an installed
/// Tern's daemon is routine.
fn upgrade(
	packaged: bool,
	keeps_programs: bool,
	restarted: bool,
	loses_nothing: impl FnOnce() -> bool,
) -> Upgrade {
	if !packaged {
		Upgrade::Offer
	} else if keeps_programs {
		Upgrade::Now(Programs::Keep)
	} else if restarted && loses_nothing() {
		Upgrade::Now(Programs::MayEnd)
	} else {
		Upgrade::Ask
	}
}

/// What a restart whose user was told whether programs keep running
/// (`keeps_programs`, what the toast or dialog said) may do to them.
const fn told(keeps_programs: bool) -> Programs {
	if keeps_programs {
		Programs::Keep
	} else {
		Programs::MayEnd
	}
}

/// What a restart whose user was told nothing about its programs may do
/// to them ([`restart`]): keep them where the daemon becomes this build in
/// place (`keeps_programs`), else end them when that loses nothing
/// (`loses_nothing`, which asks the daemon: called only then). `None`: its
/// user is asked first.
fn untold(keeps_programs: bool, loses_nothing: impl FnOnce() -> bool) -> Option<Programs> {
	if keeps_programs {
		Some(Programs::Keep)
	} else if loses_nothing() {
		Some(Programs::MayEnd)
	} else {
		None
	}
}

/// Upgrades or offers to restart an outdated daemon, once it is outdated
/// (`upgrade` decides which).
///
/// A packaged build's question is a dialog, asked
/// by the first window to get here at every launch until the daemon runs
/// this build; Later leaves the palette's Restart session daemon. A
/// development build's windows offer [`restart`] in a toast instead.
pub fn offer(app: &mut Tern) {
	// A temporary disconnect must not re-arm an automatic upgrade that
	// failed and left the old daemon running.
	if app.session.restarting_daemon() || app.daemon_ux.probe.is_some() {
		return;
	}
	let outdated = outdated(app);
	if std::mem::replace(&mut app.daemon_ux.offered, outdated) || !outdated {
		return;
	}
	#[cfg(hosts)]
	let restarted = crate::update::restarted();
	#[cfg(not(hosts))]
	let restarted = false;
	probe(app, Intent::Upgrade { restarted });
}

/// The question to answer after inspecting the running daemon.
#[derive(Clone, Copy)]
enum Intent {
	Upgrade {
		restarted: bool,
	},
	Restart,
	#[cfg(target_os = "macos")]
	Renew,
}

/// A question about one connection only: never apply permission to stop
/// programs to a different daemon than the one the worker inspected.
pub struct Probe {
	incarnation: u64,
	intent:      Intent,
	rx:          flume::Receiver<(bool, bool)>,
	/// The local panes' [`activity`] as the worker began.
	activity:    Vec<(u64, u64, bool)>,
}

/// What this window knows of its local panes' programs: each pane, its
/// shell's latest command start and whether it works. The worker asks the
/// daemon about one pane after another, so its answer that a restart loses
/// nothing holds only while this stays as it was when it began.
fn activity(session: &crate::session::Session) -> Vec<(u64, u64, bool)> {
	use crate::session::hosts;
	session
		.panes
		.iter()
		.filter(|pane| hosts::host_of(pane.id) == hosts::LOCAL)
		.map(|pane| (pane.id, pane.commands.generation, pane.busy() || pane.agent.pending))
		.collect()
}

fn probe(app: &mut Tern, intent: Intent) {
	if !restartable(app) {
		return;
	}
	let Some(local) = app.session.host(crate::session::hosts::LOCAL) else {
		return;
	};
	let incarnation = local.link.incarnation;
	let inspect = app.session.restart_probe();
	let wake = app.session.waker();
	let (tx, rx) = flume::bounded(1);
	let (idle, end) = match intent {
		Intent::Upgrade { restarted } => (restarted && crate::commit().is_some(), false),
		Intent::Restart => (true, false),
		#[cfg(target_os = "macos")]
		Intent::Renew => (true, true),
	};
	let idle = idle && !super::windows::restoring(app);
	let activity = activity(&app.session);
	let started = stencil_thread::Builder::new("tern-daemon-probe", stencil_thread::Qos::User)
		.spawn(move || {
			if tx.send(inspect(idle, end)).is_ok() {
				wake.wake();
			}
		});
	match started {
		Ok(_) => app.daemon_ux.probe = Some(Probe { incarnation, intent, rx, activity }),
		Err(error) => {
			tracing::warn!(%error, "cannot inspect the session daemon");
			// Unknown means ask, never an unattended stop.
			decide(app, intent, false, false);
		},
	}
}

fn poll_probe(app: &mut Tern) {
	let Some(probe) = &app.daemon_ux.probe else {
		return;
	};
	let same = app
		.session
		.host(crate::session::hosts::LOCAL)
		.is_some_and(|local| local.link.incarnation == probe.incarnation);
	if !same {
		app.daemon_ux.probe = None;
		offer(app);
		return;
	}
	let Ok((keeps, idle)) = probe.rx.try_recv() else {
		return;
	};
	// A pane that changed since is unknown, and unknown means ask.
	let idle = idle && probe.activity == activity(&app.session);
	let intent = probe.intent;
	app.daemon_ux.probe = None;
	if restartable(app) {
		decide(app, intent, keeps, idle);
	}
}

fn decide(app: &mut Tern, intent: Intent, keeps: bool, idle: bool) {
	match intent {
		Intent::Upgrade { restarted } => {
			match upgrade(crate::commit().is_some(), keeps, restarted, || idle) {
				Upgrade::Now(programs) => {
					tracing::info!(?programs, restarted, "restarting the outdated session daemon");
					restart_with(app, programs);
				},
				Upgrade::Ask if !ASKED.swap(true, Ordering::Relaxed) => ask_restart(app, keeps),
				Upgrade::Ask => {},
				Upgrade::Offer => offer_restart(app, keeps),
			}
		},
		Intent::Restart => match untold(keeps, || idle) {
			Some(programs) => restart_with(app, programs),
			None => ask_ending(app, None),
		},
		#[cfg(target_os = "macos")]
		Intent::Renew if idle => renew_now(app),
		#[cfg(target_os = "macos")]
		Intent::Renew => ask_renew(app),
	}
}

/// Offers to restart the outdated daemon in a toast (`keeps_programs`: the
/// daemon's programs keep running, as it says).
fn offer_restart(app: &mut Tern, keeps_programs: bool) {
	let sub = if keeps_programs {
		tr!("stage.daemon.update_keeps_programs")
	} else {
		tr!("stage.daemon.update_restarts_programs")
	};
	stencil_kit::toast_action(
		&mut app.ui,
		ToastLevel::Info,
		&tr!("stage.daemon.the_session_daemon_runs_an_older_tern"),
		&sub,
		&tr!("stage.daemon.restart"),
		"",
		move |doc| super::defer(doc, move |app| restart_with(app, told(keeps_programs))),
	);
}

/// Asks whether to restart the outdated daemon (`keeps_programs`: its
/// programs keep running, as it says).
fn ask_restart(app: &mut Tern, keeps_programs: bool) {
	let ends = if keeps_programs {
		tr!("stage.daemon.keeps_everything")
	} else {
		tr!("stage.daemon.restarts_shells")
	};
	let detail = tr!("stage.daemon.restart_detail", ends = &ends);
	let question = MessageBox {
		kind:     MessageKind::Info,
		title:    Some(tr!("stage.daemon.session_daemon").into_owned()),
		message:  tr!("stage.daemon.restart_the_session_daemon_to_finish_updating").into_owned(),
		detail:   Some(detail),
		buttons:  vec![
			tr!("stage.daemon.restart").into_owned(),
			tr!("stage.daemon.later").into_owned(),
		],
		default:  0,
		cancel:   Some(1),
		checkbox: None,
	};
	crate::view::ask::message_box_then(app, question, move |app: &mut Tern, result| {
		if matches!(result, DialogResult::Message { button: 0, .. }) {
			restart_with(app, told(keeps_programs));
		}
	});
}

/// Asks whether to restart the daemon and end its programs, which it
/// can't become this build without (`kept`: why keeping them just failed);
/// Restart does it ([`Programs::MayEnd`]).
fn ask_ending(app: &mut Tern, kept: Option<&str>) {
	let ends = tr!("stage.daemon.restarts_shells");
	let detail = if let Some(why) = kept {
		format!(
			"It couldn't switch to this build and keep them ({why}), so it kept running as it was. \
			 {ends}"
		)
	} else {
		tr!("stage.daemon.it_can_t_switch_to_this_build", ENDS = ends,)
	};
	let question = MessageBox {
		kind:     MessageKind::Warning,
		title:    Some(tr!("stage.daemon.session_daemon").into_owned()),
		message:  tr!("stage.daemon.restart_the_session_daemon_and_end_its").into_owned(),
		detail:   Some(detail),
		buttons:  vec![
			tr!("stage.daemon.restart").into_owned(),
			tr!("stage.daemon.cancel").into_owned(),
		],
		// Cancel: the Return that chose the restart can't also end them.
		default:  1,
		cancel:   Some(1),
		checkbox: None,
	};
	crate::view::ask::message_box_then(app, question, |app: &mut Tern, result| {
		if matches!(result, DialogResult::Message { button: 0, .. }) {
			restart_with(app, Programs::MayEnd);
		}
	});
}

/// Says New Window can't open beside the outdated daemon (it would not keep
/// the window's sessions apart) and offers [`restart`] in a toast, standing
/// in for [`offer`]'s question.
pub fn refuse_window(app: &mut Tern) {
	app.daemon_ux.offered = true;
	stencil_kit::toast_action(
		&mut app.ui,
		ToastLevel::Info,
		&tr!("stage.daemon.couldn_t_open_a_new_window"),
		&tr!("stage.daemon.the_session_daemon_runs_an_older_tern_2"),
		&tr!("stage.daemon.restart"),
		"",
		|doc| super::defer(doc, restart),
	);
}

/// Restarts the daemon as this build's, its user told nothing about its
/// programs.
///
/// The palette's Restart session daemon, [`refuse_window`]'s and other
/// toasts: in place keeping them, else ending them only when that loses
/// nothing ([`untold`]), else asking first ([`ask_ending`]).
pub fn restart(app: &mut Tern) {
	probe(app, Intent::Restart);
}

/// Restarts the daemon as this build's, doing to its programs only what
/// `programs` allows; when it could only keep them and the daemon could
/// not become this build in place, offers the restart that ends them
/// ([`ask_ending`]).
fn restart_with(app: &mut Tern, programs: Programs) {
	if restartable(app) {
		app.session.restart_daemon(programs);
		app.render();
	}
}

/// The card offering to restart a daemon whose code identity macOS privacy
/// holds against its programs ([`renew`]).
#[cfg(target_os = "macos")]
#[derive(Debug, Default)]
pub struct Renew {
	/// The card's slot at the foot of the banner stack, while it shows.
	slot:   Option<NodeId>,
	/// Later: it stays away in this window.
	later:  bool,
	/// The question whether to end the programs is open.
	asking: bool,
}

/// Shows or takes down the card saying this machine's daemon runs under
/// another code identity than this window, so macOS privacy refuses its
/// programs Documents and other folders.
///
/// A packaged window of the build installed shows it while
/// [`Session::daemon_other_identity`] holds and Later was not chosen; a
/// restart that stops the daemon takes it down. Post-layout placement keeps
/// it under Carly with the banners ([`super::banners::place`]).
///
/// [`Session::daemon_other_identity`]: crate::session::Session::daemon_other_identity
#[cfg(target_os = "macos")]
pub fn renew(app: &mut Tern) {
	let shows = !app.daemon_ux.renew.later
		&& crate::commit().is_some()
		&& !super::update::behind(app)
		&& app.session.daemon_other_identity();
	match app.daemon_ux.renew.slot {
		None if shows => {
			app.daemon_ux.renew.slot = Some(mount_renew(app));
		},
		Some(slot) if !shows => {
			app.daemon_ux.renew.slot = None;
			if app.ui.contains(slot) {
				app.ui.remove(slot);
			}
		},
		Some(_) | None => {},
	}
}

/// Mounts the card at the foot of the banner stack (the banners arrive
/// above it): what is wrong, what a restart does to the daemon's programs
/// (they start again), Later and Restart. Its slot.
#[cfg(target_os = "macos")]
fn mount_renew(app: &mut Tern) -> NodeId {
	let stack = super::banners::root(app);
	let programs = tr!("stage.daemon.renew_restarts_shells");
	let body = tr!("stage.daemon.renew_detail", programs = &programs);
	let ui = &mut app.ui;
	let mut card = NodeId::default();
	let root = ui!(retain ui, stack =>
		<div class="tn-bn tn-renew">
			<div class="tn-bn-in">
				<div ref={&mut card} class="tn-bn-card" role="alert" aria-label={tr!("stage.daemon.restart_the_session_daemon")}>
					<span class="tn-bn-ic tn-renew-ic" aria-hidden="true"><i:warn/></span>
					<div class="tn-bn-tx">
						<div class="tn-bn-hd">
							<span class="tn-bn-t">{tr!("stage.daemon.restart_the_session_daemon")}</span>
						</div>
						<div class="tn-renew-b">{body}</div>
						<div class="tn-renew-do">
							<button class="btn sm quiet" on:click={|doc, _| super::defer(doc, later)}>{tr!("stage.daemon.later")}</button>
							<button class="btn sm accent" on:click={|doc, _| super::defer(doc, renew_daemon)}>{tr!("stage.daemon.restart")}</button>
						</div>
					</div>
				</div>
			</div>
		</div>
	);
	ui.set_native_hole(card, true);
	root
}

/// Later: the card goes for the rest of this window's life.
#[cfg(target_os = "macos")]
fn later(app: &mut Tern) {
	app.daemon_ux.renew.later = true;
	app.render();
}

/// The card's Restart: stops the daemon and starts this build's
/// ([`renew_now`]), asking first unless nothing would be lost.
#[cfg(target_os = "macos")]
fn renew_daemon(app: &mut Tern) {
	if app.daemon_ux.renew.asking {
		return;
	}
	probe(app, Intent::Renew);
}

#[cfg(target_os = "macos")]
fn ask_renew(app: &mut Tern) {
	const ENDS: &str = "Programs are running in it, in this window or others. Restarting it ends \
	                    them: omp sessions resume, agents and editors start again, other panes \
	                    come back as shells with their scrollback.";
	app.daemon_ux.renew.asking = true;
	let question = MessageBox {
		kind:     MessageKind::Warning,
		title:    Some(tr!("stage.daemon.session_daemon").into_owned()),
		message:  tr!("stage.daemon.restart_the_session_daemon_and_end_its").into_owned(),
		detail:   Some(String::from(ENDS)),
		buttons:  vec![
			tr!("stage.daemon.restart").into_owned(),
			tr!("stage.daemon.cancel").into_owned(),
		],
		default:  0,
		cancel:   Some(1),
		checkbox: None,
	};
	crate::view::ask::message_box_then(app, question, |app: &mut Tern, result| {
		app.daemon_ux.renew.asking = false;
		if matches!(result, DialogResult::Message { button: 0, .. }) {
			renew_now(app);
		}
	});
}

/// Stops the daemon and starts this build's, which takes the identity of
/// this window's executable (never in place: that keeps the old one).
#[cfg(target_os = "macos")]
fn renew_now(app: &mut Tern) {
	tracing::info!("restarting the session daemon under this build's code identity");
	restart_with(app, Programs::End);
}

#[cfg(test)]
mod tests {
	use std::cell::Cell;

	use super::*;

	#[test]
	fn an_update_restarts_the_daemon_only_when_nothing_ends() {
		let asked = Cell::new(0);
		let loses = |answer: bool| {
			let asked = &asked;
			move || {
				asked.update(|n| n + 1);
				answer
			}
		};
		// An upgrade in place keeps everything: no need to ask the daemon,
		// and it may only keep them, even after Restart to Update.
		assert_eq!(upgrade(true, true, false, loses(false)), Upgrade::Now(Programs::Keep));
		assert_eq!(upgrade(true, true, true, loses(true)), Upgrade::Now(Programs::Keep));
		assert_eq!(asked.get(), 0);
		// After Restart to Update, a restart that ends nothing goes ahead
		// and may end what rests.
		assert_eq!(upgrade(true, false, true, loses(true)), Upgrade::Now(Programs::MayEnd));
		assert_eq!(upgrade(true, false, true, loses(false)), Upgrade::Ask);
		assert_eq!(asked.get(), 2);
		// Without an update the user decides, whatever runs.
		assert_eq!(upgrade(true, false, false, loses(true)), Upgrade::Ask);
		// A development build never restarts the daemon into its checkout,
		// and only offers it in a toast.
		assert_eq!(upgrade(false, true, true, loses(true)), Upgrade::Offer);
		assert_eq!(upgrade(false, false, false, loses(true)), Upgrade::Offer);
		assert_eq!(asked.get(), 2);
	}

	#[test]
	fn a_restart_ends_programs_only_when_its_user_was_told_or_nothing_is_lost() {
		// The toast and the dialog: what their text said.
		assert_eq!(told(true), Programs::Keep);
		assert_eq!(told(false), Programs::MayEnd);
		// The palette says nothing about programs.
		let asked = Cell::new(false);
		let loses = |answer: bool| {
			let asked = &asked;
			move || {
				asked.set(true);
				answer
			}
		};
		assert_eq!(untold(true, loses(false)), Some(Programs::Keep));
		assert!(!asked.get(), "keeping them needs no question to the daemon");
		assert_eq!(untold(false, loses(true)), Some(Programs::MayEnd));
		assert_eq!(untold(false, loses(false)), None, "its user is asked first");
	}

	/// The worker's answer that a restart loses nothing goes stale once a
	/// local pane starts a command, starts working or appears meanwhile.
	#[test]
	fn a_pane_that_changed_during_the_inspection_makes_its_answer_unknown() {
		let mut session = crate::session::Session::new(
			crate::settings::Settings::default(),
			std::env::temp_dir(),
			true,
		);
		let id = session.focus_id().expect("a pane");
		let began = activity(&session);
		assert_eq!(activity(&session), began, "nothing happened meanwhile");
		session.pane_mut(id).expect("pane").commands.generation += 1;
		assert_ne!(activity(&session), began, "a command started in an inspected shell");
		let began = activity(&session);
		session.pane_mut(id).expect("pane").agent.pending = true;
		assert_ne!(activity(&session), began, "an agent took a prompt");
		let began = activity(&session);
		session.new_tab();
		assert_ne!(activity(&session), began, "a pane the worker never saw");
	}
}
