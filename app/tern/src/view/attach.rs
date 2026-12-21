//! Attaching to a chat's prompt: the + of a touch client's composer
//! ([`tern_surface::Output::Attach`]).
//!
//! Its menu ([`menu`]) offers the photo library, the camera and the file
//! picker ([`PickSource`]; elsewhere than iOS and Android each is the file
//! picker). A picture goes to the pane's program as a pasted image
//! ([`Tern::paste_into`] with the picture alone as a flavor): a program
//! that reads pastes itself (mode 5522, as omp does) attaches it to the
//! prompt, wherever it runs, as it would a screenshot pasted on its own
//! machine. Any other file goes as a dropped one does: copied to the
//! pane's host first when that is another machine ([`super::upload`]), then
//! pasted by its path, which omp attaches. Once a picker is gone the prompt
//! has the keys again, to type on or to send. The composer offers the +
//! only to a program that reads pastes ([`super::surface::attaches`]).
//!
//! A browser's own chooser already offers the three: on the web client
//! the + opens it at once, for pictures.

#[cfg(native)]
use std::{fs::File, io::Read as _, path::Path};
use std::{io, path::PathBuf};

#[cfg(native)]
use stencil_filetype::clipboard::PICTURE_HEAD;
use stencil_filetype::clipboard::{CHAT_PICTURES, sniff_picture};
use stencil_i18n::tr;
use stencil_kit::ToastLevel;
#[cfg(native)]
use stencil_kit::{Menu, MenuItem};
use stencil_ui::{Blob, NodeId};
use stencil_window::system::{DialogResult, FileFilter, OpenDialog, PickSource};
#[cfg(native)]
use tern_icons::Icon;

use super::{Tern, menus, touch::Haptic};
#[cfg(native)]
use crate::session::hosts;

/// Opens the + menu of pane `pane`'s composer over its button `anchor`
/// (which toggles it): Photo Library, Take Photo and Choose Files, each
/// asking its picker for what to attach ([`pick`]).
#[cfg(native)]
pub fn menu(app: &mut Tern, pane: u64, anchor: NodeId) {
	let item = |label: &str, icon: Icon, source: PickSource| {
		MenuItem::new(label)
			.lead(icon)
			.on_click(move |doc| super::defer(doc, move |app| pick(app, pane, source)))
	};
	// Its rows are a thumb's (`.tn-attach-menu`, phone.css).
	let menu = Menu::default().class("tn-attach-menu").items([
		item(&tr!("stage.attach.photo_library"), Icon::Image, PickSource::Photos),
		item(&tr!("stage.attach.take_photo"), Icon::Camera, PickSource::Camera),
		item(&tr!("stage.attach.choose_files"), Icon::Folder, PickSource::Files),
	]);
	if menus::toggle_above(app, anchor, menu).is_some() {
		super::touch::haptic(app, Haptic::Light);
	}
}

/// Asks the browser's chooser for a picture to attach to pane `pane`'s
/// prompt: it offers the photo library, the camera and files itself.
#[cfg(wasm)]
pub fn menu(app: &mut Tern, pane: u64, _anchor: NodeId) {
	pick(app, pane, PickSource::Photos);
}

/// Asks for photos, a camera shot or files for pane `pane`'s prompt.
fn pick(app: &mut Tern, pane: u64, source: PickSource) {
	let pictures = || FileFilter {
		name:       tr!("stage.attach.images").into_owned(),
		extensions: CHAT_PICTURES
			.iter()
			.flat_map(|picture| picture.kind.extensions().iter().map(|&e| String::from(e)))
			.collect(),
	};
	let dialog = match source {
		PickSource::Files => OpenDialog {
			title: Some(tr!("stage.attach.attach_files").into_owned()),
			button: Some(tr!("stage.attach.attach").into_owned()),
			multiple: true,
			source,
			..OpenDialog::default()
		},
		PickSource::Photos | PickSource::Camera => OpenDialog {
			title: Some(tr!("stage.attach.attach_image").into_owned()),
			button: Some(tr!("stage.attach.attach").into_owned()),
			filters: vec![pictures()],
			multiple: source == PickSource::Photos,
			source,
			..OpenDialog::default()
		},
	};
	app.system
		.open_dialog_then(dialog, move |app: &mut Tern, result| {
			picked(app, pane, source, &result);
			// The + is the prompt's: whatever the picker answered, the prompt
			// has the keys once it is gone (the tap that opened it let go of
			// them, and the picker took the keyboard), to type on or to send.
			menus::retype(app);
		});
}

/// Reading one picked item: its type and bytes when it is a picture.
type PictureRead<'a> = io::Result<Option<(&'a str, Vec<u8>)>>;

/// The picker's answer, attached to pane `pane`'s prompt ([`attach`]).
fn picked(app: &mut Tern, pane: u64, source: PickSource, result: &DialogResult) {
	if let DialogResult::Open { files: paths, blobs } = result {
		attach(app, pane, source, paths, blobs);
	}
}

/// Attaches files another app shared with Tern ([`super::received`]) to
/// pane `pane`'s prompt, as the file picker's would be.
#[cfg(native)]
pub fn shared(app: &mut Tern, pane: u64, paths: &[PathBuf]) {
	attach(app, pane, PickSource::Files, paths, &[]);
}

/// A photo selection is an ordered series of pastes, not alternative
/// clipboard flavors of one image. A file selection stays a single drop.
fn attach(app: &mut Tern, pane: u64, source: PickSource, paths: &[PathBuf], blobs: &[Blob]) {
	if paths.is_empty() && blobs.is_empty() {
		return;
	}
	if source == PickSource::Files && paths.len() + blobs.len() > 1 {
		return files(app, pane, paths, blobs);
	}
	let mut attached = false;
	let mut paste = |name: &str, picture: PictureRead<'_>| match picture {
		Ok(Some((mime, bytes))) => {
			tracing::debug!(pane, mime, bytes = bytes.len(), "picture attached");
			app.paste_into(pane, "", vec![(String::from(mime), bytes)]);
			attached = true;
		},
		Err(why) => failed(app, name, &why.to_string()),
		Ok(None) if source != PickSource::Files => {
			failed(app, name, &tr!("stage.attach.unsupported_picture"));
		},
		Ok(None) => files(app, pane, paths, blobs),
	};
	for blob in blobs {
		let picture = sniff_picture(&blob.bytes).map(|kind| (kind.mime(), blob.bytes.to_vec()));
		paste(&blob.name, Ok(picture));
	}
	#[cfg(native)]
	for path in paths {
		paste(&super::upload::name_of(path), picture_at(path));
	}
	if attached {
		super::touch::haptic(app, Haptic::Success);
	}
}

/// Hands the chosen files to pane `pane` as a drop does: those with a path
/// here through the pane's paste ([`super::window::paste_files`], which
/// copies them to another machine's pane first), those a picker handed
/// over whole (Android's documents) copied to the pane's host and pasted
/// by their paths there.
#[cfg(native)]
fn files(app: &mut Tern, pane: u64, paths: &[PathBuf], blobs: &[Blob]) {
	if !paths.is_empty() {
		super::window::paste_files(app, pane, paths.to_vec());
	}
	let Some(first) = blobs.first() else {
		return;
	};
	let host = hosts::host_of(pane);
	if hosts::on_this_machine(host) {
		failed(app, &first.name, &tr!("stage.attach.it_has_no_path_on_this_machine"));
		return;
	}
	let target = super::upload::Target::Pane { pane, paste: true };
	super::upload::start_blobs(app, host, blobs.to_vec(), target);
}

/// The web client attaches pictures alone: a browser's files have no path,
/// and its host takes none of them.
#[cfg(wasm)]
fn files(app: &mut Tern, _pane: u64, _: &[PathBuf], blobs: &[Blob]) {
	if let Some(first) = blobs.first() {
		failed(app, &first.name, &tr!("stage.attach.unsupported_picture"));
	}
}

/// Says `name` couldn't be attached, and `why`.
fn failed(app: &mut Tern, name: &str, why: &str) {
	stencil_kit::toast_level(
		&mut app.ui,
		ToastLevel::Error,
		&tr!("stage.attach.couldn_t_attach", name = AsRef::<str>::as_ref(&name)),
		why,
	);
	super::touch::haptic(app, Haptic::Error);
}

/// The picture in the file at `path`, as [`mime_of`] its first bytes tell
/// (its type and bytes); `None` for any other file, which is not read
/// further.
///
/// # Errors
/// The file can't be opened or read.
#[cfg(native)]
fn picture_at(path: &Path) -> io::Result<Option<(&'static str, Vec<u8>)>> {
	let mut file = File::open(path)?;
	let mut bytes = Vec::new();
	// Enough for every type's signature.
	file
		.by_ref()
		.take(PICTURE_HEAD as u64)
		.read_to_end(&mut bytes)?;
	let Some(kind) = sniff_picture(&bytes) else {
		return Ok(None);
	};
	file.read_to_end(&mut bytes)?;
	Ok(Some((kind.mime(), bytes)))
}

#[cfg(test)]
mod tests {
	use super::picture_at;

	/// A chosen file is a picture by its first bytes, whatever it is named,
	/// and read whole only then.
	#[test]
	fn a_chosen_file_is_a_picture_by_its_first_bytes() {
		let dir = tempfile::tempdir().expect("a temporary directory");
		let mut png = Vec::new();
		stencil_image::encode_png(2, 2, &[stencil_color::Rgba8::new(9, 8, 7, 255); 4], &mut png)
			.expect("a PNG");
		let (shot, notes) = (dir.path().join("shot.bin"), dir.path().join("notes.png"));
		std::fs::write(&shot, &png).unwrap();
		std::fs::write(&notes, b"plain notes, long enough to pass any signature").unwrap();
		assert_eq!(picture_at(&shot).unwrap(), Some(("image/png", png)));
		assert_eq!(picture_at(&notes).unwrap(), None, "a text named .png is a file");
		assert!(picture_at(&dir.path().join("gone")).is_err());
	}
}
