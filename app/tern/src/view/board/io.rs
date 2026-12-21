//! A board block's file: read, written and followed through the file hub of
//! the block's host (this machine's too) as the block's own document
//! ([`file::open_document`]), and Open board….
//!
//! The hub keeps the file's encoding, byte order mark and line endings,
//! follows the disk, queues changes while its host's link is down, and
//! shares one buffer with the file blocks showing the file. The view keeps
//! the text it last parsed or wrote ([`BoardModel::base`]) and the document
//! version that matches it ([`BoardModel::seen`]). A newer version is another
//! writer's change (another window or block, an editor typing in the file,
//! the disk): it replaces the board and starts a new undo history (undoing
//! past it would silently drop that change), and one that lands during an
//! inline edit waits for it to end. Every change of the board goes
//! in as the lines that differ from that text, rebased over what another
//! writer changed since, and is saved at once; a save that finds the file
//! changed on disk merges the board's change into it once.

use std::borrow::Cow;

use stencil_board::Board;
use stencil_editor::Load;
use stencil_i18n::tr;
use stencil_kit::ToastLevel;
use stencil_textbuf::{ChangeSet, Rope, Side};
use stencil_window::system::FileFilter;

use super::model::{BoardModel, Phase};
use crate::{
	files::{diff::line_changes, wire},
	session::{Pane, Toast, file::Where, hosts},
	view::{
		Tern,
		file::{self, DocHandle, FileRef, SaveState},
		pathask::{self, PathAsk, PathKind},
	},
};

/// Why a board shows no cards for a file the hub holds as binary.///
/// Why a board takes no change to a file whose bytes didn't all decode.///
/// The board's change waiting for the hub to save it.
pub(super) struct Unsaved {
	/// The text when the buffer last matched the disk (a conflict merge's
	/// base).
	clean:   Rope,
	/// The buffer was already dirty with someone else's edits before the
	/// board's change: a conflict isn't merged.
	others:  bool,
	/// One conflict merge has run already.
	retried: bool,
	/// A conflict merge waits for the disk's text: the text it merges in.
	merging: Option<Rope>,
}

/// Block `id`'s file on its host.
fn file_of(app: &Tern, id: u64) -> Option<FileRef> {
	let path = app.session.pane(id).and_then(Pane::board)?.path.clone();
	Some(FileRef { host: hosts::host_of(id), path })
}

/// Block `id`'s document, once bound.
fn handle(app: &Tern, id: u64) -> Option<DocHandle> {
	app.boards.models.get(id)?.doc.as_ref().map(|(_, h)| *h)
}

/// Block `id`'s file's name, as toasts say it.
fn name_of(app: &Tern, id: u64) -> String {
	app.session
		.pane(id)
		.and_then(Pane::board)
		.map_or_else(|| String::from(crate::session::board::TITLE), |b| b.name().to_owned())
}

/// `text` whole.
fn whole(text: &Rope) -> Cow<'_, str> {
	text.text(0..text.len())
}

/// Binds the mounted board view to its block's file: one not bound yet, or
/// whose block now shows another file (another window moved it), opens that
/// file's document (a missing file opens empty: the template shows) and
/// loads it.
pub(super) fn bind(app: &mut Tern, id: u64) {
	let Some(block) = app.session.pane(id).and_then(Pane::board) else {
		return;
	};
	let host = hosts::host_of(id);
	let Some(view) = app.boards.models.get_mut(id) else {
		return;
	};
	if view
		.doc
		.as_ref()
		.is_some_and(|(bound, _)| bound.host == host && bound.path == block.path)
	{
		return;
	}
	let file = FileRef { host, path: block.path.clone() };
	if let Some((_, h)) = view.doc.take() {
		file::close_document(app, h);
	}
	tracing::debug!(id, "board binds its file");
	let h = file::open_document(app, id, &file, true);
	let settled = file::document_save_state(app, h);
	if let Some(view) = app.boards.models.get_mut(id) {
		view.doc = Some((file, h));
		view.settled = settled;
		view.unsaved = None;
		view.stale = false;
		view.phase = Phase::Loading;
		view.touch();
	}
}

/// Lets go of block `id`'s document (Retry after it failed): the next sync
/// binds it again and reads the file anew.
pub(super) fn unbind(app: &mut Tern, id: u64) {
	let Some(view) = app.boards.models.get_mut(id) else {
		return;
	};
	let old = view.doc.take().map(|(_, h)| h);
	view.phase = Phase::Loading;
	view.touch();
	if let Some(h) = old {
		file::close_document(app, h);
	}
}

/// What the Failed card says for the hub's reason.
fn unreadable(error: &wire::Error) -> String {
	match error {
		wire::Error::Binary(_) => tr!("blocks.board.holds_binary_content").into_owned(),
		error => error.to_string(),
	}
}

/// Shows the Failed card with `reason` in `view`; whether it changed.
fn fail(view: &mut BoardModel, reason: String) -> bool {
	if matches!(&view.phase, Phase::Failed(shown) if *shown == reason) {
		return false;
	}
	tracing::warn!(id = view.id, reason = %reason, "cannot read the board");
	view.phase = Phase::Failed(reason);
	view.rev += 1;
	true
}

/// Brings block `id`'s board up to its document: a file the hub can't open
/// as text shows the Failed card; text another writer changed, or a file
/// removed from disk (the template), replaces the board and starts a new
/// history, once an inline edit under way ends. Whether the board
/// changed.
pub(super) fn follow(app: &mut Tern, id: u64) -> bool {
	let Some(h) = handle(app, id) else {
		return false;
	};
	let Some(state) = file::document(app, h) else {
		return false;
	};
	let Some(view) = app.boards.models.get_mut(id) else {
		return false;
	};
	let failed = state
		.failed
		.as_ref()
		.map(unreadable)
		.or_else(|| match &state.load {
			Load::Failed(failure) => Some(failure.detail.clone()),
			Load::Opening | Load::Loading { .. } | Load::Ready => None,
		});
	if let Some(reason) = failed {
		return fail(view, reason);
	}
	if state.load != Load::Ready {
		return false;
	}
	let Some(text) = state.text else {
		return fail(view, tr!("blocks.board.holds_binary_content").into_owned());
	};
	let ready = view.phase == Phase::Ready;
	let deleted = ready && state.missing && !view.missing;
	if ready && state.version == view.seen && !deleted {
		if view.missing != state.missing {
			view.missing = state.missing;
			view.touch();
		}
		return false;
	}
	// A conflict merge takes the disk's text itself ([`settle`]).
	if view.unsaved.as_ref().is_some_and(|u| u.merging.is_some()) {
		return false;
	}
	if ready && view.mirror.editing.is_some() {
		view.stale = true;
		return false;
	}
	view.stale = false;
	let _span = tracing::debug_span!("board_load", id, bytes = text.len()).entered();
	let board = if state.missing && (deleted || text.is_empty()) {
		Board::template()
	} else {
		Board::parse(&whole(&text))
	};
	apply(view, board, text, state.version, state.missing);
	// A block reopened on a file closed in this session takes its view
	// state back, cards matched by identity.
	let file = view.doc.as_ref().map(|(f, _)| (f.host, f.path.clone()));
	if !ready && let Some(file) = file {
		let models = &mut app.boards.models;
		if let Some(retired) = models.take_retired(&file)
			&& let Some(model) = models.get_mut(id)
		{
			retired.restore(model);
		}
	}
	true
}

/// Replaces `view`'s board with `board`, read from `text` (version
/// `version` of the document; `missing`: no file on disk), and starts a new
/// history. The cards and lanes still there keep their ids
/// ([`Board::keep_ids`]), so their mounted nodes stay and what the user
/// reads stays in place (the scroll anchors on them), as do the selection
/// and the folded sections; a selected card that went leaves the
/// selection on the card now in its place.
fn apply(view: &mut BoardModel, mut board: Board, text: Rope, version: u64, missing: bool) {
	board.keep_ids(&view.board);
	view
		.mirror
		.folded
		.retain(|lane| board.lanes.iter().any(|l| l.id == *lane));
	let place = |id: Option<stencil_board::CardId>| Some((id?, view.board.find(id?)?));
	let cursor = place(view.mirror.cursor);
	let details = place(view.mirror.details);
	view.board = board;
	view.epoch = super::api::epoch();
	view.base = text;
	view.seen = version;
	view.missing = missing;
	view.phase = Phase::Ready;
	view.history.clear();
	view.rev += 1;
	let board = &view.board;
	let find = |place: Option<(stencil_board::CardId, (usize, usize))>| {
		let (id, (lane, at)) = place?;
		if board.card(id).is_some() {
			return Some(id);
		}
		let lane = board.lanes.get(lane)?;
		lane
			.cards
			.get(at.min(lane.cards.len().checked_sub(1)?))
			.map(|c| c.id)
	};
	view.mirror.cursor = find(cursor);
	view.mirror.details = find(details);
	view.mirror.lane = view.mirror.lane.min(board.lanes.len().saturating_sub(1));
}

/// Why block `id`'s file takes no change from the board (`None`: it does,
/// or it hasn't loaded).
pub(super) fn read_only(app: &Tern, id: u64) -> Option<String> {
	let state = file::document(app, handle(app, id)?)?;
	state.read_only.or_else(|| {
		state
			.lossy
			.then(|| tr!("blocks.board.some_of_its_bytes_aren_t_text_in_its").into_owned())
	})
}

/// Whether block `id`'s file takes changes; one that doesn't says why in a
/// toast (no permission, too large to edit, bytes its encoding can't hold,
/// a host that lets this window only view).
pub(super) fn writable(app: &mut Tern, id: u64) -> bool {
	let Some(why) = read_only(app, id) else {
		return true;
	};
	let name = name_of(app, id);
	app.session.out.toast(Toast {
		level: ToastLevel::Error,
		text:  tr!("blocks.board.can_t_change_name", name = stencil_i18n::Arg::display(&name)),
		sub:   why,
		pane:  Some(id),
	});
	false
}

/// Says that block `id`'s change couldn't be saved, and why (the board
/// keeps it, and the next change saves again).
fn save_failed(app: &mut Tern, id: u64, why: &str) {
	let name = name_of(app, id);
	app.session.out.toast(Toast {
		level: ToastLevel::Error,
		text:  tr!("blocks.board.couldn_t_save_name", name = stencil_i18n::Arg::display(&name)),
		sub:   why.to_owned(),
		pane:  Some(id),
	});
}

/// The change that puts the board's text `mine`, made from `base`, into
/// `current`, another writer's change of `base`: both survive. The lines
/// differ as wholes, so a line both changed keeps both versions (the
/// board's first), as do lines both inserted at one place.
fn rebase(base: &Rope, mine: &Rope, current: &Rope) -> ChangeSet {
	line_changes(base, mine).transform(&line_changes(base, current), Side::Left)
}

/// Writes block `id`'s board into its document as the lines that differ
/// from the text it was last read from or wrote (rebased over what another
/// writer changed since: then both show, in a new history) and saves it;
/// [`settle`] tells how the save went. Whether a save was asked (not when
/// the text already says what the board does).
///
/// # Errors
///
/// The board hasn't loaded, or the document took no change (a toast says
/// why).
pub(super) fn write(app: &mut Tern, id: u64) -> Result<bool, String> {
	let h = handle(app, id).ok_or_else(|| tr!("blocks.board.board_has_not_loaded"))?;
	let state = file::document(app, h)
		.filter(|s| s.load == Load::Ready)
		.ok_or_else(|| tr!("blocks.board.board_has_not_loaded"))?;
	let current = state
		.text
		.clone()
		.ok_or_else(|| tr!("blocks.board.board_has_not_loaded"))?;
	let view = app
		.boards
		.models
		.get(id)
		.ok_or_else(|| tr!("blocks.board.board_view_disappeared"))?;
	if view.phase != Phase::Ready {
		return Err(tr!("blocks.board.board_has_not_loaded").into());
	}
	let mine = Rope::from(view.board.to_markdown());
	let rebased = state.version != view.seen;
	let changes = if rebased {
		rebase(&view.base, &mine, &current)
	} else {
		line_changes(&view.base, &mine)
	};
	let saving = !changes.is_empty();
	let _span = tracing::debug_span!("board_save", id, bytes = mine.len(), rebased).entered();
	if saving {
		if let Err(e) = file::change_document(app, h, state.version, &changes) {
			tracing::warn!(id, error = %e, "cannot change the board's file");
			save_failed(app, id, &e);
			return Err(e);
		}
		file::save_document(app, h, None, None, false);
	}
	let after = file::document(app, h).and_then(|s| Some((s.text?, s.version)));
	let Some(view) = app.boards.models.get_mut(id) else {
		return Ok(saving);
	};
	if saving {
		if view.unsaved.is_none() {
			view.unsaved = Some(Unsaved {
				clean:   current,
				others:  !state.clean,
				retried: false,
				merging: None,
			});
		}
		// Whatever the save says next is news (a failure too).
		view.settled = SaveState::Saving;
	}
	if let Some((text, version)) = after {
		if rebased && text != mine {
			tracing::debug!(id, "board change rebased over another writer's");
			let board = Board::parse(&whole(&text));
			apply(view, board, text, version, state.missing);
		} else {
			view.base = text;
			view.seen = version;
		}
	}
	Ok(saving)
}

/// Tells how block `id`'s last save went once its hub answers: Created for
/// a new file, a failure (the board keeps its change, and the next one saves
/// again), or a file that changed on disk: the board's change is merged into
/// it once (the buffer takes the disk's text, then [`merge`] runs), else a
/// toast points at Open as Markdown. Whether the board or a toast changed.
pub(super) fn settle(app: &mut Tern, id: u64) -> bool {
	let Some(h) = handle(app, id) else {
		return false;
	};
	if merge(app, id, h) {
		return true;
	}
	let now = file::document_save_state(app, h);
	let Some(view) = app.boards.models.get_mut(id) else {
		return false;
	};
	if view.settled == now || view.unsaved.as_ref().is_some_and(|u| u.merging.is_some()) {
		return false;
	}
	view.settled = now.clone();
	match now {
		SaveState::Idle | SaveState::Saving => false,
		SaveState::Saved { created } => {
			// Saves asked before the first answer all say `created`: the
			// first tells.
			let pending = view.unsaved.take().is_some();
			let created = created && pending;
			if created {
				let name = name_of(app, id);
				let sub = file_of(app, id).map_or_default(|f| crate::session::display_path(&f.path));
				app.session.out.toast(Toast {
					level: ToastLevel::Success,
					text: tr!("blocks.board.created_name", name = stencil_i18n::Arg::display(&name)),
					sub,
					pane: None,
				});
			}
			created
		},
		SaveState::Failed(why) => {
			tracing::warn!(id, error = %why, "cannot save the board");
			save_failed(app, id, &why);
			true
		},
		SaveState::Changed(_) => {
			let merges = view
				.unsaved
				.as_ref()
				.is_some_and(|u| !u.others && !u.retried);
			let mine = merges
				.then(|| file::document(app, h).and_then(|s| s.text))
				.flatten();
			if let Some(mine) = mine {
				tracing::debug!(id, "board merges its change into the file changed on disk");
				if let Some(u) = app
					.boards
					.models
					.get_mut(id)
					.and_then(|v| v.unsaved.as_mut())
				{
					u.merging = Some(mine);
				}
				file::revert_document(app, h);
				return false;
			}
			if let Some(view) = app.boards.models.get_mut(id) {
				view.unsaved = None;
			}
			let name = name_of(app, id);
			let sub = file_of(app, id).map_or_default(|f| crate::session::display_path(&f.path));
			stencil_kit::toast_action(
				&mut app.ui,
				ToastLevel::Error,
				&tr!(
					"blocks.board.name_changed_on_disk_open_it_as_markdown_to",
					name = stencil_i18n::Arg::display(&name)
				),
				&sub,
				&tr!("blocks.board.open_as_markdown"),
				"",
				move |doc| {
					crate::view::defer(doc, move |app| {
						super::chord_in(app, id, crate::view::keymap::BoardChord::OpenMarkdown);
					});
				},
			);
			true
		},
	}
}

/// The conflict merge [`settle`] started, once the disk's text arrived (the
/// reverted buffer is clean): the board's change, rebased over it, goes in
/// and saves, and the result shows in a new history. Whether it ran.
fn merge(app: &mut Tern, id: u64, h: DocHandle) -> bool {
	let waits = app
		.boards
		.models
		.get(id)
		.and_then(|v| v.unsaved.as_ref())
		.is_some_and(|u| u.merging.is_some());
	if !waits {
		return false;
	}
	let Some(state) = file::document(app, h).filter(|s| s.load == Load::Ready && s.clean) else {
		return false;
	};
	let Some(theirs) = state.text else {
		return false;
	};
	let Some(u) = app
		.boards
		.models
		.get_mut(id)
		.and_then(|v| v.unsaved.as_mut())
	else {
		return false;
	};
	let Some(mine) = u.merging.take() else {
		return false;
	};
	let changes = rebase(&u.clean, &mine, &theirs);
	u.clean = theirs;
	u.retried = true;
	let _span = tracing::debug_span!("board_merge", id).entered();
	let saving = !changes.is_empty();
	if saving {
		if let Err(e) = file::change_document(app, h, state.version, &changes) {
			tracing::warn!(id, error = %e, "cannot merge the board's change");
			save_failed(app, id, &e);
			return true;
		}
		file::save_document(app, h, None, None, false);
	}
	let after = file::document(app, h).and_then(|s| Some((s.text?, s.version)));
	let Some(view) = app.boards.models.get_mut(id) else {
		return true;
	};
	if saving {
		view.settled = SaveState::Saving;
	} else {
		view.unsaved = None;
	}
	if let Some((text, version)) = after {
		let board = Board::parse(&whole(&text));
		apply(view, board, text, version, state.missing);
	}
	true
}

/// Whether the save block `id`'s last change asked has settled: `Ok` once
/// written (or with nothing to write), the reason it wasn't, `None` while it
/// runs (a conflict merge too).
#[cfg(desktop)]
pub(super) fn saved(app: &Tern, id: u64) -> Option<Result<(), String>> {
	let Some(view) = app.boards.models.get(id) else {
		return Some(Err(tr!("blocks.board.board_view_disappeared").into_owned()));
	};
	let Some((_, h)) = &view.doc else {
		return Some(Err(tr!("blocks.board.board_has_no_file").into_owned()));
	};
	let unsaved = view.unsaved.as_ref();
	if unsaved.is_some_and(|u| u.merging.is_some()) {
		return None;
	}
	match file::document_save_state(app, *h) {
		SaveState::Saving => None,
		SaveState::Idle | SaveState::Saved { .. } => Some(Ok(())),
		SaveState::Failed(why) => Some(Err(why)),
		// [`settle`] merges it next.
		SaveState::Changed(_) if unsaved.is_some_and(|u| !u.others && !u.retried) => None,
		SaveState::Changed(_) => {
			Some(Err(tr!("blocks.board.name_changed_on_disk", name = name_of(app, id))))
		},
	}
}

/// Open board…: asks which Markdown file on the focused pane's host (the
/// system's dialog on this machine, the host's files in the palette
/// elsewhere), starting in that pane's folder; it opens in a board block.
pub(super) fn open_dialog(app: &mut Tern) {
	let (host, dir) = app.session.focused().map_or_else(
		|| (app.session.current_host(), None),
		|p| (hosts::host_of(p.id), Some(p.dir.path.clone())),
	);
	let markdown = vec![String::from("md"), String::from("markdown")];
	pathask::ask(
		app,
		PathAsk {
			host,
			dir,
			title: tr!("blocks.board.open_board").into_owned(),
			kind: PathKind::Open { exts: markdown.clone() },
			button: Some(tr!("blocks.board.open").into_owned()),
			filters: vec![
				FileFilter {
					name:       tr!("blocks.board.markdown_md").into_owned(),
					extensions: markdown,
				},
				FileFilter {
					name:       tr!("blocks.board.all_files").into_owned(),
					extensions: vec![String::from("*")],
				},
			],
		},
		|app, file| {
			if let Some(file) = file {
				super::open_path(app, &file, Where::Default);
			}
		},
	);
}

#[cfg(test)]
mod tests {
	use stencil_textbuf::Rope;

	use super::rebase;

	/// `current` with the board's change from `base` to `mine` rebased into
	/// it.
	fn merged(base: &str, mine: &str, current: &str) -> String {
		let mut text = Rope::from(current);
		rebase(&Rope::from(base), &Rope::from(mine), &text).apply(&mut text);
		text.to_string()
	}

	#[test]
	fn disjoint_card_edits_both_land() {
		assert_eq!(
			merged(
				"## Todo\n- [ ] A\n- [ ] B\n",
				"## Todo\n- [x] A\n- [ ] B\n",
				"## Todo\n- [ ] A\n- [ ] B, renamed\n",
			),
			"## Todo\n- [x] A\n- [ ] B, renamed\n",
		);
	}

	#[test]
	fn a_line_both_sides_changed_keeps_both_versions_the_boards_first() {
		assert_eq!(
			merged(
				"## Todo\n- [ ] A\n- [ ] B\n",
				"## Todo\n- [x] A\n- [ ] B\n",
				"## Todo\n- [ ] A, edited\n- [ ] B\n",
			),
			"## Todo\n- [x] A\n- [ ] A, edited\n- [ ] B\n",
		);
	}

	#[test]
	fn inserts_at_one_spot_keep_both_the_boards_first() {
		assert_eq!(
			merged(
				"## Todo\n- [ ] A\n",
				"## Todo\n- [ ] A\n- [ ] Mine\n",
				"## Todo\n- [ ] A\n- [ ] Theirs\n",
			),
			"## Todo\n- [ ] A\n- [ ] Mine\n- [ ] Theirs\n",
		);
	}

	#[test]
	fn a_missing_file_takes_the_whole_board() {
		let board = "## Todo\n- [ ] A\n\n## Doing\n\n## Done\n";
		assert_eq!(merged("", board, ""), board);
		// Another writer created the file meanwhile: its text stays after.
		assert_eq!(merged("", board, "- [ ] Theirs\n"), format!("{board}- [ ] Theirs\n"));
	}
}
