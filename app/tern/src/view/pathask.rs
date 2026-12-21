//! Host path asks: a file to open, or a name to save under, on a host.
//!
//! On this machine ([`on_this_machine`]) the system's dialog asks and its
//! answer goes to the reply. On any other host (a remote one,
//! or the serving machine in a browser tab) the picker browses the host's
//! files through its daemon ([`super::picker::pick_path`]), filtering by
//! extension and asking before a Save replaces an existing name. Either way
//! the reply gets a [`FileRef`] on the asked host, or `None` when the ask
//! was dismissed.

use std::path::PathBuf;

use stencil_i18n::tr;
use stencil_window::system::{DialogResult, FileFilter, OpenDialog, SaveDialog};

use super::Tern;
use crate::session::{
	file::FileRef,
	hosts::{HostId, on_this_machine},
};

/// A path to ask for on a host.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PathAsk {
	/// The host whose files are browsed.
	pub host:    HostId,
	/// The directory it starts in (`None`: the dialog's own choice, home in
	/// the picker).
	pub dir:     Option<PathBuf>,
	/// What it asks, as the dialog's title and the picker's label.
	pub title:   String,
	/// What kind of path.
	pub kind:    PathKind,
	/// The system dialog's confirm button (`None`: its own; the picker
	/// ignores it).
	pub button:  Option<String>,
	/// The system dialog's named file types, replacing the ones derived
	/// from the extensions (empty: derived; the picker ignores them).
	pub filters: Vec<FileFilter>,
}

/// What a [`PathAsk`] picks.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PathKind {
	/// An existing file with one of these extensions (without dots; empty:
	/// any).
	Open {
		/// The extensions listed.
		exts: Vec<String>,
	},
	/// A name to save under, starting as `name`; the first of `exts` is
	/// appended to a name without one.
	Save {
		/// The proposed name.
		name: String,
		/// The extensions listed.
		exts: Vec<String>,
	},
	/// Any existing file, hidden ones listed too (an interpreter, a library).
	File,
}

/// Takes a [`PathAsk`]'s answer: the file on the asked host, `None` when it
/// was dismissed.
pub type PathReply = Box<dyn FnOnce(&mut Tern, Option<FileRef>)>;

/// Asks for a path on `ask.host`: the system's dialog on this machine, the
/// picker over the host's files elsewhere. `reply` takes the answer.
pub fn ask(app: &mut Tern, ask: PathAsk, reply: impl FnOnce(&mut Tern, Option<FileRef>) + 'static) {
	if !on_this_machine(ask.host) {
		super::picker::pick_path(app, ask, reply);
		return;
	}
	let PathAsk { host, dir, title, kind, button, filters: named } = ask;
	let or_named = |derived: Vec<FileFilter>| if named.is_empty() { derived } else { named };
	// The reply takes the chosen path on the asked host.
	let then = move |app: &mut Tern, result: DialogResult| {
		let path = match result {
			DialogResult::Open { files, .. } => files.into_iter().next(),
			DialogResult::Save(path) => path,
			DialogResult::Written(_) | DialogResult::Message { .. } | DialogResult::Unshown => None,
		};
		reply(app, path.map(|path| FileRef { host, path }));
	};
	match kind {
		PathKind::Open { exts } => app.system.open_dialog_then(
			OpenDialog {
				title: Some(title),
				directory: dir,
				button,
				filters: or_named(filters(&exts, true)),
				..OpenDialog::default()
			},
			then,
		),
		PathKind::Save { name, exts } => app.system.save_dialog_then(
			SaveDialog {
				title: Some(title),
				directory: dir,
				button,
				name: Some(name),
				filters: or_named(filters(&exts, false)),
				..SaveDialog::default()
			},
			then,
		),
		PathKind::File => app.system.open_dialog_then(
			OpenDialog {
				title: Some(title),
				directory: dir,
				button,
				show_hidden: true,
				filters: or_named(Vec::new()),
				..OpenDialog::default()
			},
			then,
		),
	};
}

/// The dialog's file types for `exts` (none for any file), with `all` an
/// All files choice after them.
fn filters(exts: &[String], all: bool) -> Vec<FileFilter> {
	if exts.is_empty() {
		return Vec::new();
	}
	let name = exts
		.iter()
		.map(|e| format!("*.{e}"))
		.collect::<Vec<_>>()
		.join(", ");
	let mut out = vec![FileFilter { name, extensions: exts.to_vec() }];
	if all {
		out.push(FileFilter {
			name:       tr!("stage.pathask.all_files").into_owned(),
			extensions: vec![String::from("*")],
		});
	}
	out
}

#[cfg(test)]
mod tests {
	use super::filters;

	#[test]
	fn filters_list_the_extensions_then_all_files() {
		let exts = vec![String::from("ipynb")];
		let open = filters(&exts, true);
		assert_eq!(open.len(), 2);
		assert_eq!(open[0].name, "*.ipynb");
		assert_eq!(open[0].extensions, exts);
		assert_eq!(open[1].extensions, vec![String::from("*")]);
		assert_eq!(filters(&exts, false).len(), 1);
		assert!(filters(&[], true).is_empty());
	}
}
