//! Android's fonts folder in Settings › Appearance › Text: a row under the
//! font fields saying where font files go ([`fonts_folder`]) with an Add
//! font… button that copies the TrueType and OpenType files picked in the
//! system's document picker there and registers them, so the font fields
//! list and draw them at once.

use std::path::Path;

#[cfg(target_os = "android")]
use stencil_i18n::tr;
#[cfg(target_os = "android")]
use stencil_kit::{ToastLevel, prefs::actions};
#[cfg(target_os = "android")]
use stencil_ui::{Blob, Document, NodeId, Tag, ui};
#[cfg(target_os = "android")]
use stencil_window::system::{DialogResult, OpenDialog, PickSource};
#[cfg(target_os = "android")]
use tern_icons::Icon;

#[cfg(target_os = "android")]
use super::{
	super::touch::{self, Haptic},
	kit,
};
#[cfg(target_os = "android")]
use crate::view::{Tern, world::fonts_folder};

/// The extensions the font index reads.
const EXTENSIONS: [&str; 3] = ["ttf", "otf", "ttc"];

/// Appends the fonts folder's row to `sec`.
#[cfg(target_os = "android")]
pub(super) fn row(doc: &mut Document, prefs: kit::Prefs, sec: NodeId) {
	let Some(folder) = fonts_folder() else {
		return;
	};
	let ctl = actions(
		doc,
		prefs,
		sec,
		&tr!("prefs.appearance.your_fonts"),
		&tr!("prefs.appearance.your_fonts_hint", folder = shown(&folder)),
	);
	let btns = doc.create(Tag::Div);
	doc.append(ctl, btns);
	ui!(patch doc, btns =>
		<div class="pf-btns">
			<button class="btn sm" on:click={|doc: &mut Document, _| {
				crate::view::defer(doc, pick);
			}}><i:plus/>{tr!("prefs.appearance.add_font")}</button>
		</div>
	);
}

/// `folder` as a file manager or a computer over USB shows it: from
/// `Android/` on, without the shared storage's mount point.
#[cfg(target_os = "android")]
fn shown(folder: &Path) -> String {
	let text = folder.to_string_lossy();
	match text.find("/Android/") {
		Some(at) => text[at + 1..].to_owned(),
		None => text.into_owned(),
	}
}

/// Opens the document picker for any files: font files' types vary by
/// provider (`font/ttf`, `application/x-font-ttf`, `application/octet-stream`),
/// so the header decides ([`file_name`]).
#[cfg(target_os = "android")]
fn pick(app: &mut Tern) {
	let dialog = OpenDialog { multiple: true, source: PickSource::Files, ..OpenDialog::default() };
	app.system
		.open_dialog_then(dialog, |app: &mut Tern, result| picked(app, &result));
}

/// Copies the picked fonts into the fonts folder and registers it again;
/// says which were added, and why any could not be.
#[cfg(target_os = "android")]
fn picked(app: &mut Tern, result: &DialogResult) {
	let DialogResult::Open { blobs, .. } = result else {
		return;
	};
	let Some(folder) = fonts_folder().filter(|_| !blobs.is_empty()) else {
		return;
	};
	let mut added = Vec::new();
	for blob in blobs {
		match add(&folder, blob) {
			Ok(name) => added.push(name),
			Err(why) => {
				stencil_kit::toast_level(
					&mut app.ui,
					ToastLevel::Error,
					&tr!("prefs.appearance.couldn_t_add_font", name = blob.name.as_str()),
					&why,
				);
				touch::haptic(app, Haptic::Error);
			},
		}
	}
	if added.is_empty() {
		return;
	}
	stencil_ui::text::register_font_folder(&folder);
	stencil_kit::toast_level(
		&mut app.ui,
		ToastLevel::Success,
		&tr!("prefs.appearance.fonts_added"),
		&added.join(", "),
	);
	touch::haptic(app, Haptic::Success);
	super::refresh(app);
}

/// Writes `blob` into `folder` under [`file_name`]; returns that name.
///
/// # Errors
/// What the user reads: the file is no font, or it could not be written.
#[cfg(target_os = "android")]
fn add(folder: &Path, blob: &Blob) -> Result<String, String> {
	let name = file_name(&blob.name, &blob.bytes)
		.ok_or_else(|| tr!("prefs.appearance.not_a_font").into_owned())?;
	std::fs::create_dir_all(folder)
		.and_then(|()| std::fs::write(folder.join(&name), &*blob.bytes))
		.map_err(|error| error.to_string())?;
	Ok(name)
}

/// The name a picked file is kept under in the fonts folder: its own name
/// without directories (`font` when it has none), given the extension its
/// header calls for when it has none of [`EXTENSIONS`], which the font index
/// reads alone; `None` when `bytes` are no TrueType or OpenType font or
/// collection.
fn file_name(picked: &str, bytes: &[u8]) -> Option<String> {
	let extension = match bytes.get(..4)? {
		[0, 1, 0, 0] | b"true" => "ttf",
		b"OTTO" => "otf",
		b"ttcf" => "ttc",
		_ => return None,
	};
	let name = Path::new(picked)
		.file_name()
		.and_then(|name| name.to_str())
		.unwrap_or("font");
	let known = Path::new(name)
		.extension()
		.and_then(|ext| ext.to_str())
		.is_some_and(|ext| {
			EXTENSIONS
				.iter()
				.any(|known| ext.eq_ignore_ascii_case(known))
		});
	Some(if known {
		name.to_owned()
	} else {
		format!("{name}.{extension}")
	})
}

#[cfg(test)]
mod tests {
	use super::file_name;

	#[test]
	fn picked_fonts_are_kept_under_a_name_the_font_index_reads() {
		let truetype = b"\0\x01\0\0\0\x10";
		assert_eq!(file_name("Argon.OTF", b"OTTO\0\x0b").as_deref(), Some("Argon.OTF"));
		assert_eq!(file_name("Sans Code", truetype).as_deref(), Some("Sans Code.ttf"));
		assert_eq!(file_name("Mono.ttc.part", b"ttcf").as_deref(), Some("Mono.ttc.part.ttc"));
		assert_eq!(file_name("../../shared_prefs/x.ttf", b"true").as_deref(), Some("x.ttf"));
		assert_eq!(file_name("..", truetype).as_deref(), Some("font.ttf"));
		assert_eq!(file_name("notes.ttf", b"PK\x03\x04"), None);
		assert_eq!(file_name("tiny.ttf", b"OT"), None);
	}
}
