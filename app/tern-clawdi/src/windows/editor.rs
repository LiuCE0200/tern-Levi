//! The pattern editor window: paint the cat's coat cell by cell, pick
//! colors, and manage, import and export presets (Swift
//! `PatternEditorWindow.swift`).
//!
//! Left, the presets: a scrolling list of buttons with live thumbnails
//! (built-in or custom, the selection tinted), then Save custom / Import,
//! Rename / Delete (custom presets only), Export selected, Clear all and a
//! status line; naming a preset opens an inline field there. Right, the
//! editor: the part picker, the coat colors (odd-eye adds per-eye colors),
//! the brush (color, size, erase, clear part), the paint grid and the
//! swatches.
//!
//! The pet follows along: a stroke previews through
//! [`Data::preview_pattern`] at most every 16 ms and saves when it ends;
//! every other change saves at once ([`Data::save_pattern`]). Headless
//! sessions (an ephemeral [`Data`]) stamp new presets with a pinned clock
//! and a seeded id sequence so goldens stay deterministic.

mod grid;
mod model;
mod thumbs;

use std::{
	cell::{Cell, RefCell},
	fs,
	rc::Rc,
	sync::Arc,
};

use jiff::Timestamp;
use stencil_i18n::tr;
use stencil_kit::{
	Button, ButtonHandle, CheckAction, Checkbox, CheckboxHandle, ColorWell, ColorWellAction,
	ColorWellHandle, FieldAction, FieldHandle, Segmented, SegmentedAction, SegmentedHandle,
	TextField,
};
use stencil_ui::{
	Document, EventKind, Handle, Key, NodeId, PointerButton, ScrollBlock, Sheet, Tag,
	css::Property as P, gfx::RenderOptions, sheet,
};
use stencil_window::{
	Chrome, Doc, GpuPolicy, Shared, Size, WindowOptions,
	system::{
		DialogResult, FileFilter, HasSystem, MessageBox, MessageKind, OpenDialog, SaveDialog, System,
		SystemEvent,
	},
};

use self::{
	grid::GridLook,
	model::{BRUSH_SIZES, ColorSlot, EditorModel, SWATCHES, Status, normalize_hex, part_title},
	thumbs::{Thumb, Thumbs},
};
use crate::{
	pattern::{PatternPart, PatternPreset, PresetStore, presets::export_filename},
	shared::Data,
};

/// The editor's stylesheet.
const SHEET: Sheet = sheet!("../../styles/editor.css");
/// Longest preset name the name field accepts, in characters.
const MAX_NAME: usize = 60;
/// How long a stroke's changes wait before the pet shows them, in ms.
const PREVIEW_DELAY_MS: f64 = 16.0;
/// The pinned clock of headless sessions (2026-01-01T00:00:00Z).
const HEADLESS_EPOCH_S: i64 = 1_767_225_600;

/// Deferred editor callbacks queued from DOM / kit listeners.
type Actions<T> = Rc<RefCell<Vec<Box<dyn FnOnce(&mut T)>>>>;

/// A dialog waiting for its answer.
#[derive(Debug)]
enum Pending {
	/// The import file picker.
	Import,
	/// The export save panel for the preset called this.
	Export(Status),
	/// An OK / Cancel confirmation.
	Confirm(Confirm),
	/// An error alert (its answer changes nothing).
	Alert,
}

/// What a confirmation guards.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Confirm {
	/// Clearing every part.
	ClearAll,
	/// Clearing one part.
	ClearPart(PatternPart),
	/// Deleting custom preset `id`, called `name`.
	Delete {
		/// Its id.
		id:   String,
		/// Its name.
		name: String,
	},
}

/// What the inline name field is for.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Naming {
	/// Saving the pattern as a new custom preset.
	Save,
	/// Renaming custom preset `id`.
	Rename(String),
}

/// A paint stroke under way.
#[derive(Clone, Copy, Debug, Default)]
struct Stroke {
	/// The cell painted last.
	last:    Option<(i32, i32)>,
	/// Whether the stroke changed the pattern.
	changed: bool,
}

/// Where new presets get their time stamps and id suffixes.
enum Clock {
	/// The system clock and the OS random source.
	System,
	/// A pinned time and a seeded sequence (headless).
	Pinned {
		/// The next suffix's state.
		seed: u32,
	},
}

impl Clock {
	/// Now.
	fn now(&self) -> Timestamp {
		match self {
			Self::System => Timestamp::now(),
			Self::Pinned { .. } => {
				Timestamp::from_second(HEADLESS_EPOCH_S).unwrap_or(Timestamp::UNIX_EPOCH)
			},
		}
	}

	/// A fresh random preset id suffix.
	fn random(&mut self) -> u32 {
		match self {
			Self::System => getrandom::u32().unwrap_or_else(|error| {
				tracing::warn!(%error, "no OS randomness for a preset id; using the clock");
				Timestamp::now().subsec_nanosecond().unsigned_abs()
			}),
			Self::Pinned { seed } => {
				*seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
				*seed
			},
		}
	}
}

/// One preset button.
struct PresetRow {
	/// The preset's id.
	id:      String,
	/// The `<button>`.
	button:  NodeId,
	/// Its name and kind captions.
	name:    NodeId,
	caption: NodeId,
}

impl PresetRow {
	fn localize(&self, doc: &mut Document, preset: &PatternPreset) {
		let name = preset.display_name();
		let (kind, label) = if preset.built_in {
			(tr!("editor.preset.built-in"), tr!("editor.preset.built-in-label", name = &name))
		} else {
			(tr!("editor.preset.custom"), tr!("editor.preset.custom-label", name = &name))
		};
		doc.set_attr(self.button, "aria-label", label);
		doc.set_text(self.name, &name);
		doc.set_attr(self.button, "title", name.into_owned());
		doc.set_text(self.caption, &kind);
	}
}

/// The mounted controls the editor updates.
struct Refs {
	// Additional chrome retained for locale changes.
	title:               NodeId,
	presets_heading:     NodeId,
	brush_caption:       NodeId,
	swatch_heading:      NodeId,
	save:                ButtonHandle,
	import:              ButtonHandle,
	clear_all:           ButtonHandle,
	name_cancel:         ButtonHandle,
	clear_part:          ButtonHandle,
	brush_color_caption: NodeId,
	/// The preset buttons' scroller.
	list:                NodeId,
	/// "Rename".
	rename:              ButtonHandle,
	/// "Delete".
	delete:              ButtonHandle,
	/// "Export selected".
	export:              ButtonHandle,
	/// The status line.
	status:              NodeId,
	/// The inline name form.
	name_form:           NodeId,
	/// Its caption.
	name_title:          NodeId,
	/// Its field.
	name_field:          FieldHandle,
	/// Its confirm button.
	name_ok:             ButtonHandle,
	/// The part picker.
	part:                SegmentedHandle,
	/// The coat color wells, in [`ColorSlot::ALL`] order.
	wells:               Vec<(ColorWellHandle<()>, NodeId)>,
	/// The odd-eye toggle.
	odd_eye:             CheckboxHandle,
	/// The per-eye colors' row.
	odd_row:             NodeId,
	/// The brush color well.
	brush_color:         ColorWellHandle<()>,
	/// The brush size picker.
	brush:               SegmentedHandle,
	/// The erase toggle.
	erase:               CheckboxHandle,
	/// The paint grid.
	grid:                NodeId,
	/// The swatch buttons with their colors.
	swatches:            Vec<(NodeId, &'static str)>,
}

/// The pattern editor document.
pub struct PatternEditor {
	/// The document.
	pub ui:     Document,
	/// Pattern and presets, shared with the pet.
	shared:     Shared<Data>,
	/// Live rendering settings when opened from the pet.
	options:    Option<Rc<Cell<RenderOptions>>>,
	/// What is being edited.
	model:      EditorModel,
	/// Dialogs.
	system:     System,
	/// Preset thumbnails.
	thumbs:     Thumbs,
	/// Mounted controls.
	refs:       Refs,
	/// The preset buttons, in list order.
	rows:       Vec<PresetRow>,
	/// The [`Data::presets_revision`] the preset list shows.
	shown_list: Option<u64>,
	/// The part the grid's label names.
	shown_part: Option<PatternPart>,
	/// The selection the list last scrolled to.
	shown_pick: Option<String>,
	/// The selected row should scroll into view after the next layout.
	reveal:     bool,
	/// The inline name field's purpose while it is open.
	naming:     Option<Naming>,
	/// The stroke under way.
	stroke:     Option<Stroke>,
	/// When the pending stroke preview is due (document ms).
	preview_at: Option<f64>,
	/// New presets' time stamps and ids.
	clock:      Clock,
	/// Callbacks queued from UI/kit handlers.
	actions:    Actions<Self>,
}

impl PatternEditor {
	/// The editor window: titled, resizable, 920×720.
	pub fn options() -> WindowOptions {
		WindowOptions {
			title: tr!("editor.title").into_owned(),
			size: Size::new(920.0, 720.0),
			min_size: Size::new(860.0, 660.0),
			chrome: Chrome::Integrated,
			titlebar_height: 40.0,
			traffic_lights_x: 14.0,
			resizable: true,
			..WindowOptions::default()
		}
	}

	/// An editor over `shared`'s pattern and presets.
	pub fn new(shared: Shared<Data>) -> Self {
		let (model, persisted) = {
			let data = shared.borrow();
			(EditorModel::new(data.pattern(), data.presets()), data.paths().is_some())
		};
		let clock = if persisted {
			Clock::System
		} else {
			Clock::Pinned { seed: 0x00c1_a3d1 }
		};
		let mut ui = Document::new();
		stencil_kit::install(&mut ui, &[&stencil_theme_geist::GEIST]);
		stencil_kit::add_sheets(&mut ui, &[SHEET]);
		let actions = Actions::default();
		let refs = mount(&mut ui, &actions);
		let mut editor = Self {
			ui,
			shared,
			options: None,
			model,
			system: System::default(),
			thumbs: Thumbs::new(),
			refs,
			rows: Vec::new(),
			shown_list: None,
			shown_part: None,
			shown_pick: None,
			reveal: false,
			naming: None,
			stroke: None,
			preview_at: None,
			clock,
			actions,
		};
		editor.localize();
		editor.render();
		editor
	}

	fn drain_actions(&mut self) {
		loop {
			let pending = std::mem::take(&mut *self.actions.borrow_mut());
			if pending.is_empty() {
				break;
			}
			for action in pending {
				action(self);
			}
		}
	}

	/// Shares the host's live rendering settings with the pet.
	pub(crate) fn set_render_options(&mut self, options: Rc<Cell<RenderOptions>>) {
		self.options = Some(options);
	}

	/// Updates editor chrome without remounting controls or changing focus.
	fn localize(&mut self) {
		let ui = &mut self.ui;
		let refs = &self.refs;
		ui.set_text(refs.title, &tr!("editor.title"));
		ui.set_text(refs.presets_heading, &tr!("editor.presets.heading"));
		ui.set_text(refs.brush_caption, &tr!("editor.brush.caption"));
		ui.set_text(refs.swatch_heading, &tr!("editor.swatches"));
		refs.save.set_label(ui, &tr!("editor.button.save-custom"));
		refs.import.set_label(ui, &tr!("editor.button.import"));
		refs.rename.set_label(ui, &tr!("editor.button.rename"));
		refs.delete.set_label(ui, &tr!("editor.button.delete"));
		refs.export.set_label(ui, &tr!("editor.button.export"));
		refs
			.clear_all
			.set_label(ui, &tr!("editor.button.clear-all"));
		refs.name_cancel.set_label(ui, &tr!("editor.dialog.cancel"));
		refs
			.clear_part
			.set_label(ui, &tr!("editor.button.clear-part"));
		ui.set_attr(refs.list, "aria-label", tr!("editor.presets.heading").into_owned());
		ui.set_attr(refs.part.root, "aria-label", tr!("editor.part.label").into_owned());
		ui.set_attr(refs.brush.root, "aria-label", tr!("editor.brush.size").into_owned());
		refs.odd_eye.set_label(ui, &tr!("editor.odd-eye"));
		refs.erase.set_label(ui, &tr!("editor.erase"));
		let name = tr!("editor.name.field");
		ui.set_attr(refs.name_field.input, "aria-label", name.clone());
		ui.set_attr(refs.name_field.input, "placeholder", name);
		for (index, part) in PatternPart::ALL.into_iter().enumerate() {
			let node = ui.children(refs.part.root)[index + 1]; // the thumb comes first
			ui.set_text(node, &part_title(part));
		}
		let locale = stencil_i18n::active_locale();
		for (index, size) in BRUSH_SIZES.into_iter().enumerate() {
			let node = ui.children(refs.brush.root)[index + 1]; // the thumb comes first
			ui.set_text(node, &stencil_i18n::format_int(&locale, i64::from(size)));
		}
		for (slot, (well, caption)) in ColorSlot::ALL.into_iter().zip(&refs.wells) {
			let label = slot.label();
			ui.set_text(*caption, &label);
			ui.set_attr(well.root(), "aria-label", label.into_owned());
		}
		let brush_color = tr!("editor.brush.color");
		ui.set_text(refs.brush_color_caption, &brush_color);
		ui.set_attr(refs.brush_color.root(), "aria-label", brush_color.into_owned());
		for &(node, hex) in &refs.swatches {
			ui.set_attr(node, "aria-label", tr!("editor.brush.color-value", hex = hex));
		}
		self.localize_naming();
	}

	/// Updates the name form's wording without touching its input value.
	fn localize_naming(&mut self) {
		let (title, action) = if matches!(self.naming, Some(Naming::Rename(_))) {
			(tr!("editor.name.rename"), tr!("editor.button.rename"))
		} else {
			(tr!("editor.name.save"), tr!("editor.button.save"))
		};
		self.ui.set_text(self.refs.name_title, &title);
		self.refs.name_ok.set_label(&mut self.ui, &action);
	}

	/// Brings every control in line with the model.
	fn render(&mut self) {
		let shared = self.shared.clone();
		let data = shared.borrow();
		self.render_list(data.presets(), data.presets_revision());
		if self.shown_pick != self.model.selected_preset_id {
			self.shown_pick.clone_from(&self.model.selected_preset_id);
			self.reveal = self.shown_pick.is_some();
		}
		let selected = self.model.selected_preset_id.as_deref();
		for row in &self.rows {
			let on = Some(row.id.as_str()) == selected;
			self.ui.toggle_class(row.button, "on", on);
			self
				.ui
				.set_attr(row.button, "aria-pressed", if on { "true" } else { "false" });
		}
		let custom = self.model.custom_selected(data.presets());
		let exportable = self.model.export_target(data.presets()).is_some();
		drop(data);
		set_enabled(&mut self.ui, self.refs.rename.root, custom);
		set_enabled(&mut self.ui, self.refs.delete.root, custom);
		set_enabled(&mut self.ui, self.refs.export.root, exportable);
		self
			.ui
			.set_text(self.refs.status, &self.model.status.as_ref().map_or_default(Status::text));
		set_hidden(&mut self.ui, self.refs.status, self.model.status.is_none());
		set_hidden(&mut self.ui, self.refs.name_form, self.naming.is_none());

		let pattern = &self.model.pattern;
		self.refs.part.set_value(&mut self.ui, self.model.part.id());
		for (slot, (well, _)) in ColorSlot::ALL.iter().zip(&self.refs.wells) {
			let hex = slot.get(pattern);
			self.ui.set_attr(
				well.root(),
				"title",
				tr!("editor.color.tooltip", label = slot.label(), hex = &hex),
			);
			well.set_value(&mut self.ui, Some(hex.to_lowercase()));
		}
		self.refs.odd_eye.set_state(&mut self.ui, pattern.odd_eye);
		set_hidden(&mut self.ui, self.refs.odd_row, !pattern.odd_eye);
		let brush = &self.model.brush_color;
		self.ui.set_attr(
			self.refs.brush_color.root(),
			"title",
			tr!("editor.brush.color-value", hex = brush),
		);
		self
			.refs
			.brush_color
			.set_value(&mut self.ui, Some(brush.to_lowercase()));
		self
			.refs
			.brush
			.set_value(&mut self.ui, &self.model.brush.to_string());
		self.refs.erase.set_state(&mut self.ui, self.model.erasing);
		for &(node, hex) in &self.refs.swatches {
			let on = !self.model.erasing && self.model.brush_color == hex;
			self.ui.toggle_class(node, "on", on);
		}
		self.render_grid();
	}

	/// Rebuilds the preset buttons when the presets changed (`revision` is
	/// [`Data::presets_revision`]).
	fn render_list(&mut self, presets: &PresetStore, revision: u64) {
		if self.shown_list == Some(revision) {
			return;
		}
		for row in self.rows.drain(..) {
			self.ui.remove(row.button);
		}
		let actions = Rc::clone(&self.actions);
		for preset in presets.all() {
			let thumb = self.thumbs.get(preset);
			let button = self
				.ui
				.mount_component::<Button>(self.refs.list, Button::default());
			self.ui.add_class(button, "ed-pre");
			let image = self.ui.create(Tag::Span);
			self.ui.add_class(image, "ed-thumb");
			self.ui.set_attr(image, "aria-hidden", "true");
			self.ui.set_painted(image, Thumb(thumb));
			self.ui.append(button, image);
			let text = self.ui.create(Tag::Span);
			self.ui.add_class(text, "ed-pre-t");
			let name = self.ui.create(Tag::Span);
			self.ui.add_class(name, "nm");
			self.ui.append(text, name);
			let caption = self.ui.create(Tag::Span);
			self.ui.add_class(caption, "cap");
			self.ui.append(text, caption);
			self.ui.append(button, text);
			let id = preset.id.clone();
			let q = Rc::clone(&actions);
			self.ui.on(button, EventKind::Click, move |_, _| {
				let id = id.clone();
				q.borrow_mut()
					.push(Box::new(move |app: &mut Self| app.apply_preset(&id)));
			});
			let row = PresetRow { id: preset.id.clone(), button, name, caption };
			row.localize(&mut self.ui, preset);
			self.rows.push(row);
		}
		self.thumbs.retain(presets.all());
		self.shown_list = Some(revision);
	}

	/// Repaints the grid when its cells changed.
	fn render_grid(&mut self) {
		let part = self.model.part;
		let (columns, rows) = crate::pattern::silhouettes::dimensions(part);
		let look = GridLook {
			columns,
			rows,
			cells: (0..rows)
				.flat_map(|y| (0..columns).map(move |x| (x, y)))
				.map(|(x, y)| self.model.cell(x, y))
				.collect(),
		};
		let grid = self.refs.grid;
		if self.shown_part != Some(part) {
			// Parts can look identical (an unpainted Rear L and Rear R), so
			// the label follows the part, not the cached look.
			self.shown_part = Some(part);
			self
				.ui
				.set_attr(grid, "aria-label", tr!("editor.grid.label", part = part_title(part)));
		}
		if self
			.ui
			.painted::<GridLook>(grid)
			.is_some_and(|shown| *shown == look)
		{
			return;
		}
		let size = look.size();
		self
			.ui
			.style(grid)
			.set(P::Width, size.w)
			.set(P::Height, size.h);
		self.ui.set_painted(grid, look);
	}

	/// The pet shows and saves the pattern now.
	fn commit(&mut self) {
		self.preview_at = None;
		let pattern = self.model.published(self.shared.borrow().presets());
		if let Err(error) = self.shared.update(|data| data.save_pattern(pattern)) {
			tracing::warn!(%error, "could not save the pattern");
		}
	}

	/// The pet shows the pattern within [`PREVIEW_DELAY_MS`].
	fn schedule_preview(&mut self) {
		if self.preview_at.is_none() {
			let due = self.ui.now + PREVIEW_DELAY_MS;
			self.preview_at = Some(due);
			self.ui.wake_at(due);
		}
	}

	/// Selects and applies preset `id`.
	fn apply_preset(&mut self, id: &str) {
		let Some(preset) = self.shared.borrow().presets().get(id).cloned() else {
			return;
		};
		self.model.apply_preset(&preset);
		self.commit();
		self.render();
	}

	/// Paints at viewport (`x`, `y`) as part of the current stroke.
	fn stroke_at(&mut self, x: f32, y: f32) {
		let Some(mut stroke) = self.stroke else {
			return;
		};
		let (columns, rows) = crate::pattern::silhouettes::dimensions(self.model.part);
		let at = self.ui.rect(self.refs.grid).raw();
		let Some(cell) = grid::cell_at(x - at.x, y - at.y, columns, rows) else {
			return;
		};
		if stroke.last == Some(cell) {
			return;
		}
		stroke.last = Some(cell);
		if self.model.paint(cell.0, cell.1) {
			stroke.changed = true;
			self.schedule_preview();
			self.render();
		}
		self.stroke = Some(stroke);
	}

	/// Ends the stroke, saving what it painted.
	fn end_stroke(&mut self) {
		self.ui.release_pointer_capture();
		if self.stroke.take().is_some_and(|stroke| stroke.changed) {
			self.commit();
		}
	}

	/// Applies a coat color picked in a well.
	fn set_color(&mut self, slot: ColorSlot, color: Option<&str>) {
		if let Some(color) = color {
			self.model.set_color(slot, color);
			self.commit();
		}
		self.render();
	}

	/// Opens the inline name field for `naming`, filled with `name`.
	fn open_naming(&mut self, naming: Naming, name: &str) {
		self.refs.name_field.set_value(&mut self.ui, name);
		self.naming = Some(naming);
		self.localize_naming();
		self.render();
		self.refs.name_field.focus(&mut self.ui);
	}

	/// Closes the inline name field.
	fn close_naming(&mut self) {
		self.naming = None;
		self.ui.blur();
		self.render();
	}

	/// Saves or renames with the name field's text (trimmed, at most 60
	/// characters; blank closes the field without a change).
	fn finish_naming(&mut self) {
		let Some(naming) = self.naming.take() else {
			return;
		};
		let text = self.refs.name_field.value(&self.ui);
		let name: String = text.trim().chars().take(MAX_NAME).collect();
		self.ui.blur();
		if name.is_empty() {
			self.render();
			return;
		}
		match naming {
			Naming::Save => self.save_custom(&name),
			Naming::Rename(id) => self.rename(&id, &name),
		}
		self.render();
	}

	/// Saves the pattern as a new custom preset and selects it.
	fn save_custom(&mut self, name: &str) {
		let (now, random) = (self.clock.now(), self.clock.random());
		let pattern = self.model.pattern.clone();
		match self
			.shared
			.update(|data| data.update_presets(|presets| presets.add(name, &pattern, now, random)))
		{
			Ok(preset) => {
				self.model.apply_preset(&preset);
				self.model.status = Some(Status::Saved(preset.name));
				self.commit();
			},
			Err(error) => {
				tracing::warn!(%error, "could not save a preset");
				self.alert(&tr!("editor.error.save"));
			},
		}
	}

	/// Renames custom preset `id`.
	fn rename(&mut self, id: &str, name: &str) {
		let now = self.clock.now();
		match self
			.shared
			.update(|data| data.update_presets(|presets| presets.rename(id, name, now)))
		{
			Ok(true) => {
				self.model.selected_preset_id = Some(id.to_owned());
				self.model.status = Some(Status::Renamed);
			},
			Ok(false) => self.alert(&tr!("editor.error.rename")),
			Err(error) => {
				tracing::warn!(%error, "could not rename a preset");
				self.alert(&tr!("editor.error.rename"));
			},
		}
	}

	/// Asks to delete the selected custom preset.
	fn ask_delete(&mut self) {
		let data = self.shared.borrow();
		let Some(preset) = self
			.model
			.selected_preset(data.presets())
			.filter(|preset| !preset.built_in)
		else {
			return;
		};
		let confirm = Confirm::Delete { id: preset.id.clone(), name: preset.name.clone() };
		let message = tr!("editor.dialog.delete", name = &preset.name);
		drop(data);
		self.confirm(message, confirm);
	}

	/// Deletes custom preset `id` (called `name`).
	fn delete(&mut self, id: &str, name: &str) {
		match self
			.shared
			.update(|data| data.update_presets(|presets| presets.delete(id)))
		{
			Ok(()) => {
				self.model.deselect();
				self.model.status = Some(Status::Deleted(name.to_owned()));
				self.commit();
			},
			Err(error) => {
				tracing::warn!(%error, "could not delete a preset");
				self.alert(&tr!("editor.error.delete"));
			},
		}
	}

	/// Opens the import file picker.
	fn ask_import(&mut self) {
		let dialog = OpenDialog {
			title: Some(tr!("editor.dialog.import").into_owned()),
			filters: vec![json_filter()],
			..OpenDialog::default()
		};
		self
			.system
			.open_dialog_then(dialog, |editor: &mut Self, result| {
				editor.answered(Pending::Import, &result);
			});
	}

	/// Imports the presets in the file at `path` and applies the first.
	fn import(&mut self, path: &std::path::Path) {
		let bytes = match fs::read(path) {
			Ok(bytes) => bytes,
			Err(error) => {
				tracing::warn!(%error, path = %path.display(), "could not read a preset file");
				self.alert(&tr!("editor.error.import"));
				return;
			},
		};
		let now = self.clock.now();
		let clock = &mut self.clock;
		let imported = self.shared.update(|data| {
			data.update_presets(|presets| presets.import(&bytes, now, || clock.random()))
		});
		match imported {
			Ok(Ok(imported)) => {
				let preset = imported
					.first()
					.cloned()
					.or_else(|| self.shared.borrow().presets().custom().last().cloned());
				if let Some(preset) = preset {
					self.model.apply_preset(&preset);
				}
				self.model.status = Some(Status::Imported(imported.len()));
				self.commit();
			},
			Ok(Err(error)) => {
				tracing::warn!(%error, path = %path.display(), "no preset to import");
				self.alert(&tr!("editor.error.import"));
			},
			Err(error) => {
				tracing::warn!(%error, "could not save imported presets");
				self.alert(&tr!("editor.error.import"));
			},
		}
	}

	/// Opens the save panel for the selected (or look-alike) preset's
	/// export file; the system writes it.
	fn ask_export(&mut self) {
		let now = self.clock.now();
		let data = self.shared.borrow();
		let presets = data.presets();
		let Some(preset) = self.model.export_target(presets) else {
			return;
		};
		let Some(json) = presets.export(&preset.id, now) else {
			return;
		};
		let name = preset.name.clone();
		let built_in_id = preset.built_in.then(|| preset.id.clone());
		drop(data);
		let contents: Arc<[u8]> = Arc::from(json.into_bytes());
		let dialog = SaveDialog {
			title: Some(tr!("editor.dialog.export").into_owned()),
			name: Some(export_filename(&name)),
			filters: vec![json_filter()],
			..SaveDialog::default()
		};
		self
			.system
			.save_file_then(dialog, contents, move |editor: &mut Self, result| {
				editor.answered(Pending::Export(Status::Exported { name, built_in_id }), &result);
			});
	}

	/// Asks an OK / Cancel question; OK runs `confirm`.
	fn confirm(&mut self, message: String, confirm: Confirm) {
		let question = MessageBox {
			kind: MessageKind::None,
			title: Some(tr!("editor.title").into_owned()),
			message,
			buttons: vec![
				tr!("editor.dialog.ok").into_owned(),
				tr!("editor.dialog.cancel").into_owned(),
			],
			default: 0,
			cancel: Some(1),
			..MessageBox::default()
		};
		self
			.system
			.message_box_then(question, move |editor: &mut Self, result| {
				editor.answered(Pending::Confirm(confirm), &result);
			});
	}

	/// Shows an error alert.
	fn alert(&mut self, message: &str) {
		let alert = MessageBox {
			kind: MessageKind::Warning,
			title: Some(tr!("editor.title").into_owned()),
			message: message.to_owned(),
			..MessageBox::default()
		};
		self
			.system
			.message_box_then(alert, |editor: &mut Self, result| {
				editor.answered(Pending::Alert, &result);
			});
	}

	/// Acts on a dialog's answer.
	fn answered(&mut self, pending: Pending, result: &DialogResult) {
		match (pending, result) {
			(Pending::Import, DialogResult::Open { files, .. }) => {
				if let Some(path) = files.first() {
					self.import(&path.clone());
				}
			},
			(Pending::Export(status), DialogResult::Written(Ok(true))) => {
				self.model.status = Some(status);
			},
			(Pending::Export(_), DialogResult::Written(Err(error))) => {
				tracing::warn!(%error, "could not write a preset export");
				self.alert(&tr!("editor.error.export"));
			},
			(Pending::Confirm(confirm), DialogResult::Message { button: 0, .. }) => match confirm {
				Confirm::ClearAll => {
					self.model.clear_all();
					self.commit();
				},
				Confirm::ClearPart(part) => {
					self.model.clear_part(part);
					self.commit();
				},
				Confirm::Delete { id, name } => self.delete(&id, &name),
			},
			_ => {},
		}
		self.render();
	}
}

/// The JSON file type for import and export.
fn json_filter() -> FileFilter {
	FileFilter { name: "JSON".to_owned(), extensions: vec!["json".to_owned()] }
}

/// Sets or clears the `hidden` attribute.
fn set_hidden(doc: &mut Document, node: NodeId, hidden: bool) {
	if hidden {
		doc.set_attr(node, "hidden", true);
	} else {
		doc.remove_attr(node, "hidden");
	}
}

/// Enables or disables a button (dimmed, not focusable, clicks ignored).
fn set_enabled(doc: &mut Document, node: NodeId, enabled: bool) {
	if enabled {
		doc.remove_attr(node, "disabled");
	} else {
		doc.set_attr(node, "disabled", true);
	}
	doc.toggle_class(node, "dis", !enabled);
}

/// Appends a `<div class="…">` to `parent`.
fn div(doc: &mut Document, parent: NodeId, class: &str) -> NodeId {
	let node = doc.create(Tag::Div);
	doc.add_class(node, class);
	doc.append(parent, node);
	node
}

/// Appends a text `<span class="…">` to `parent`.
fn text(doc: &mut Document, parent: NodeId, class: &str, text: &str) -> NodeId {
	let node = doc.create(Tag::Span);
	doc.add_class(node, class);
	doc.append_text(node, text);
	doc.append(parent, node);
	node
}

/// Appends a small button `#id` running `action` on click (unless
/// disabled).
fn button(
	ui: &mut Document,
	actions: &Actions<PatternEditor>,
	parent: NodeId,
	id: &str,
	label: &str,
	action: impl Fn(&mut PatternEditor) + 'static,
) -> ButtonHandle {
	let node = ui.create(Tag::Button);
	ui.append(parent, node);
	let handle = Button::default().label(label).sm(true).mount_into(ui, node);
	ui.set_attr(node, "id", id.to_owned());
	let q = Rc::clone(actions);
	let action: Rc<dyn Fn(&mut PatternEditor)> = Rc::new(action);
	ui.on(node, EventKind::Click, move |doc, _| {
		if doc.attr(node, "disabled").is_none() {
			let action = Rc::clone(&action);
			q.borrow_mut().push(Box::new(move |app| action(app)));
		}
	});
	handle
}

/// A labeled color well for `slot`.
fn well(
	ui: &mut Document,
	actions: &Actions<PatternEditor>,
	parent: NodeId,
	on_change: impl Fn(&mut PatternEditor, &Option<String>) + 'static,
) -> (ColorWellHandle<()>, NodeId) {
	let field = div(ui, parent, "ed-color");
	let caption = text(ui, field, "ed-lbl", "");
	ui.set_attr(caption, "aria-hidden", "true");
	let root = ui.mount_component::<ColorWell<()>>(field, ColorWell::default());
	let q = Rc::clone(actions);
	let on_change = Rc::new(on_change);
	ui.on_action::<ColorWellAction>(root, move |_, action| {
		let ColorWellAction::Change(color) = action;
		let color = color.clone();
		let on_change = Rc::clone(&on_change);
		q.borrow_mut()
			.push(Box::new(move |app| on_change(app, &color)));
		true
	});
	(ColorWellHandle::from_root(root), caption)
}

/// Mounts the editor's chrome and controls.
fn mount(ui: &mut Document, actions: &Actions<PatternEditor>) -> Refs {
	let body = ui.body();
	let shell = div(ui, body, "ed");
	ui.set_attr(shell, "id", "root");
	let top = div(ui, shell, "ed-top");
	let title = text(ui, top, "ed-title", "");
	let panel = div(ui, shell, "ed-panel");

	// Presets.
	let side = div(ui, panel, "ed-side");
	let heading = ui.create(Tag::H2);
	ui.add_class(heading, "ed-h");
	let presets_heading = heading;
	ui.append(side, heading);
	let list = div(ui, side, "ed-list");
	ui.set_attr(list, "role", "group");
	let acts = div(ui, side, "ed-acts");
	let row = div(ui, acts, "ed-act-row");
	let save = button(ui, actions, row, "ed-save", "", |app| {
		let name = app.model.save_name(app.shared.borrow().presets());
		app.open_naming(Naming::Save, &name);
	});
	let import = button(ui, actions, row, "ed-import", "", PatternEditor::ask_import);
	let row = div(ui, acts, "ed-act-row");
	let rename = button(ui, actions, row, "ed-rename", "", |app| {
		let data = app.shared.borrow();
		let Some(preset) = app
			.model
			.selected_preset(data.presets())
			.filter(|preset| !preset.built_in)
		else {
			return;
		};
		let (id, name) = (preset.id.clone(), preset.name.clone());
		drop(data);
		app.open_naming(Naming::Rename(id), &name);
	});
	let delete = button(ui, actions, row, "ed-delete", "", PatternEditor::ask_delete);
	let row = div(ui, acts, "ed-act-row");
	let export = button(ui, actions, row, "ed-export", "", PatternEditor::ask_export);
	let row = div(ui, acts, "ed-act-row");
	let clear_all = button(ui, actions, row, "ed-clear-all", "", |app| {
		app.confirm(tr!("editor.dialog.clear-all").into_owned(), Confirm::ClearAll);
	});

	let name_form = div(ui, side, "ed-name");
	let name_title = text(ui, name_form, "ed-name-t", "");
	let name_field = TextField::<()>::default()
		.sm(true)
		.claim_submit(true)
		.render(ui, name_form);
	let q = Rc::clone(actions);
	ui.on_action::<FieldAction>(name_field.root, move |_, action| {
		if matches!(action, FieldAction::Submit(_)) {
			q.borrow_mut().push(Box::new(PatternEditor::finish_naming));
		}
		true
	});
	let q = Rc::clone(actions);
	ui.on(name_field.input, EventKind::KeyDown, move |_, ev| {
		if ev.key == Some(Key::Escape) {
			ev.prevent();
			ev.stop();
			q.borrow_mut().push(Box::new(PatternEditor::close_naming));
		}
	});
	let row = div(ui, name_form, "ed-act-row");
	let name_ok = button(ui, actions, row, "ed-name-ok", "", PatternEditor::finish_naming);
	ui.add_class(name_ok.root, "accent");
	let name_cancel = button(ui, actions, row, "ed-name-cancel", "", PatternEditor::close_naming);

	let status = text(ui, side, "ed-status", "");
	ui.set_attr(status, "role", "status");

	let divider = div(ui, panel, "ed-div");
	ui.set_attr(divider, "aria-hidden", "true");

	// Editor.
	let main = div(ui, panel, "ed-main");
	let mut parts = Segmented::<()>::default();
	for part in PatternPart::ALL {
		parts = parts.option(part.id(), "");
	}
	let root = ui.mount_component::<Segmented<()>>(main, parts);
	let thumb = ui.children(root)[0];
	let part = SegmentedHandle { root, thumb };
	let q = Rc::clone(actions);
	ui.on_action::<SegmentedAction>(part.root, move |_, action| {
		let SegmentedAction::Select(id) = action;
		let id = id.clone();
		q.borrow_mut()
			.push(Box::new(move |app: &mut PatternEditor| {
				if let Some(part) = PatternPart::ALL.into_iter().find(|part| part.id() == id) {
					app.model.part = part;
					app.render();
				}
			}));
		true
	});
	ui.add_class(part.root, "mode-seg");
	ui.add_class(part.root, "ed-parts");

	let colors = div(ui, main, "ed-row");
	let mut wells = Vec::new();
	for slot in [ColorSlot::Base, ColorSlot::Eyes, ColorSlot::EyeBg, ColorSlot::Outline] {
		wells.push(well(ui, actions, colors, move |app, color| {
			app.set_color(slot, color.as_deref());
		}));
	}
	let odd_eye = Checkbox::<()>::default().label("").render(ui, colors);
	let q = Rc::clone(actions);
	ui.on_action::<CheckAction>(odd_eye.root, move |_, action| {
		let CheckAction::Changed(on) = *action;
		q.borrow_mut()
			.push(Box::new(move |app: &mut PatternEditor| {
				app.model.set_odd_eye(on);
				app.commit();
				app.render();
			}));
		true
	});
	ui.set_attr(odd_eye.root, "id", "ed-odd-eye");
	let odd_row = div(ui, main, "ed-row");
	for slot in [ColorSlot::EyeLeft, ColorSlot::EyeRight] {
		wells.push(well(ui, actions, odd_row, move |app, color| {
			app.set_color(slot, color.as_deref());
		}));
	}

	let brushes = div(ui, main, "ed-row");
	let (brush_color, brush_color_caption) = well(ui, actions, brushes, |app, color| {
		if let Some(hex) = color.as_deref().and_then(normalize_hex) {
			app.model.brush_color = hex;
		}
		app.render();
	});
	let brush_field = div(ui, brushes, "ed-color");
	let brush_caption = text(ui, brush_field, "ed-lbl", "");
	ui.set_attr(brush_caption, "aria-hidden", "true");
	let mut sizes = Segmented::<()>::default();
	for size in BRUSH_SIZES {
		sizes = sizes.option(size.to_string(), size.to_string());
	}
	let root = ui.mount_component::<Segmented<()>>(brush_field, sizes);
	let thumb = ui.children(root)[0];
	let brush = SegmentedHandle { root, thumb };
	let q = Rc::clone(actions);
	ui.on_action::<SegmentedAction>(brush.root, move |_, action| {
		let SegmentedAction::Select(size) = action;
		let size = size.clone();
		q.borrow_mut()
			.push(Box::new(move |app: &mut PatternEditor| {
				if let Ok(size) = size.parse() {
					app.model.brush = size;
					app.render();
				}
			}));
		true
	});
	ui.add_class(brush.root, "mode-seg");
	ui.add_class(brush.root, "ed-sizes");
	let erase = Checkbox::<()>::default().label("").render(ui, brushes);
	let q = Rc::clone(actions);
	ui.on_action::<CheckAction>(erase.root, move |_, action| {
		let CheckAction::Changed(on) = *action;
		q.borrow_mut()
			.push(Box::new(move |app: &mut PatternEditor| {
				app.model.erasing = on;
				app.render();
			}));
		true
	});
	ui.set_attr(erase.root, "id", "ed-erase");
	let clear_part = button(ui, actions, brushes, "ed-clear-part", "", |app| {
		let part = app.model.part;
		app.confirm(
			tr!("editor.dialog.clear-part", part = part_title(part)),
			Confirm::ClearPart(part),
		);
	});

	let scroller = div(ui, main, "ed-grid-wrap");
	let grid = div(ui, scroller, "ed-grid");
	ui.set_attr(grid, "role", "img");
	let q = Rc::clone(actions);
	ui.on(grid, EventKind::PointerDown, move |doc, ev| {
		if ev.button != PointerButton::Primary {
			return;
		}
		// The press takes focus like any other (an open color picker or the
		// name field lets go of it).
		doc.set_pointer_capture(grid);
		let (x, y) = (ev.x, ev.y);
		q.borrow_mut()
			.push(Box::new(move |app: &mut PatternEditor| {
				app.stroke = Some(Stroke::default());
				app.stroke_at(x, y);
			}));
	});
	let q = Rc::clone(actions);
	ui.on(grid, EventKind::PointerMove, move |_, ev| {
		let (x, y) = (ev.x, ev.y);
		q.borrow_mut()
			.push(Box::new(move |app: &mut PatternEditor| app.stroke_at(x, y)));
	});
	let q = Rc::clone(actions);
	ui.on(grid, EventKind::PointerUp, move |_, _| {
		q.borrow_mut().push(Box::new(PatternEditor::end_stroke));
	});
	let q = Rc::clone(actions);
	ui.on(grid, EventKind::PointerCancel, move |_, _| {
		q.borrow_mut().push(Box::new(PatternEditor::end_stroke));
	});

	let palette = div(ui, main, "ed-palette");
	let swatch_heading = text(ui, palette, "ed-lbl", "");
	ui.set_attr(swatch_heading, "id", "ed-swatches");
	let swatch_grid = div(ui, palette, "ed-swatches");
	ui.set_attr(swatch_grid, "role", "group");
	ui.set_attr(swatch_grid, "aria-labelledby", "ed-swatches");
	let swatches = SWATCHES
		.iter()
		.map(|&hex| {
			let node = ui.mount_component::<Button>(swatch_grid, Button::default());
			ui.add_class(node, "ed-sw");
			ui.style(node).var("--c", hex);
			ui.set_attr(node, "title", hex);
			let q = Rc::clone(actions);
			ui.on(node, EventKind::Click, move |_, _| {
				q.borrow_mut()
					.push(Box::new(move |app: &mut PatternEditor| {
						app.model.pick_swatch(hex);
						app.render();
					}));
			});
			(node, hex)
		})
		.collect();

	Refs {
		title,
		presets_heading,
		brush_caption,
		swatch_heading,
		save,
		import,
		clear_all,
		name_cancel,
		clear_part,
		brush_color_caption,
		list,
		rename,
		delete,
		export,
		status,
		name_form,
		name_title,
		name_field,
		name_ok,
		part,
		wells,
		odd_eye,
		odd_row,
		brush_color,
		brush,
		erase,
		grid,
		swatches,
	}
}

impl Drop for PatternEditor {
	/// Closing the window (or dropping the editor any other way) mid-stroke
	/// saves what the stroke painted, as releasing the pointer would have.
	fn drop(&mut self) {
		if self.stroke.take().is_some_and(|stroke| stroke.changed) {
			self.commit();
		}
	}
}

impl GpuPolicy for PatternEditor {
	fn render_options(&mut self) -> RenderOptions {
		self
			.options
			.as_deref()
			.map_or_else(RenderOptions::default, Cell::get)
	}
}

impl Doc for PatternEditor {
	const SERVICES: &'static [stencil_window::Service] =
		&[stencil_window::system::service::<Self>()];

	fn ui(&mut self) -> &mut Document {
		&mut self.ui
	}

	fn gpu(&mut self) -> Option<&mut dyn GpuPolicy> {
		Some(self)
	}

	fn app_frame_pending(&self) -> bool {
		!self.actions.borrow().is_empty()
	}

	/// Shows a stroke's pending changes on the pet once they are due.
	fn tick(&mut self, _now_ms: f64) -> bool {
		self.drain_actions();
		if let Some(due) = self.preview_at {
			if self.ui.now >= due {
				self.preview_at = None;
				let pattern = self.model.published(self.shared.borrow().presets());
				self.shared.update(|data| data.preview_pattern(pattern));
			} else {
				self.ui.wake_at(due);
			}
		}
		false
	}

	/// Scrolls a newly selected preset into view.
	fn fit(&mut self, _now_ms: f64) -> bool {
		self.drain_actions();
		if !std::mem::take(&mut self.reveal) {
			return false;
		}
		let selected = self.model.selected_preset_id.as_deref();
		if let Some(row) = self
			.rows
			.iter()
			.find(|row| Some(row.id.as_str()) == selected)
		{
			self.ui.scroll_into_view(row.button, ScrollBlock::Nearest);
		}
		false
	}

	fn locale_changed(&mut self) {
		self.ui.sync_locale();
		self.localize();
		self.system.set_title(&tr!("editor.title"));
		{
			let data = self.shared.borrow();
			for row in &self.rows {
				if let Some(preset) = data.presets().get(&row.id) {
					row.localize(&mut self.ui, preset);
				}
			}
		}
		self.shown_part = None;
		self.render();
	}

	/// Follows the system appearance.
	fn preferences(&mut self, system: stencil_ui::Preferences) -> stencil_ui::Preferences {
		stencil_kit::Theme::follow(&mut self.ui, system)
	}
}

impl HasSystem for PatternEditor {
	fn system(&mut self) -> &mut System {
		self.drain_actions();
		&mut self.system
	}

	fn system_event(&mut self, event: &SystemEvent) {
		if let SystemEvent::Failed { call, error } = event {
			tracing::warn!(?call, %error, "a system call failed");
			self.model.status = Some(Status::SystemError(error.clone()));
			self.render();
		}
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn locale_change_updates_editor_labels_without_replacing_controls() {
		use stencil_i18n::{Locale, with_locale};

		with_locale(Locale::EN, || {
			let mut editor = PatternEditor::new(Shared::new(Data::ephemeral()));
			let row = editor.rows[0].button;
			let grid = editor.refs.grid;
			let field = editor.refs.name_field;
			editor.open_naming(Naming::Save, "My unfinished preset");
			let grid_label = editor.ui.attr(grid, "aria-label").cloned();
			let row_label = editor.ui.attr(row, "aria-label").cloned();
			with_locale(Locale::EN_XA, || editor.locale_changed());
			assert_eq!(editor.rows[0].button, row);
			assert_ne!(editor.ui.attr(row, "aria-label").cloned(), row_label);
			assert_ne!(editor.ui.attr(grid, "aria-label").cloned(), grid_label);
			assert_eq!(field.value(&editor.ui), "My unfinished preset");
		});
	}

	#[test]
	fn dropping_mid_stroke_saves_the_stroke() {
		let shared = Shared::new(Data::ephemeral());
		let before = shared.borrow().pattern().signature();
		let mut editor = PatternEditor::new(shared.clone());
		editor.model.erasing = false;
		editor.model.brush_color = "#123456".into();
		let (columns, rows) = crate::pattern::silhouettes::dimensions(editor.model.part);
		let painted = (0..rows)
			.flat_map(|y| (0..columns).map(move |x| (x, y)))
			.any(|(x, y)| editor.model.paint(x, y));
		assert!(painted);
		editor.stroke = Some(Stroke { changed: true, ..Stroke::default() });
		assert_eq!(shared.borrow().pattern().signature(), before, "nothing saved mid-stroke");
		drop(editor);
		assert_ne!(shared.borrow().pattern().signature(), before, "closing saves the stroke");
	}

	#[test]
	fn grid_label_follows_identical_looking_parts() {
		let mut editor = PatternEditor::new(Shared::new(Data::ephemeral()));
		let label = |editor: &PatternEditor| editor.ui.attr(editor.refs.grid, "aria-label").cloned();
		for part in [PatternPart::LegRl, PatternPart::LegRr] {
			editor.model.part = part;
			editor.render();
			let want = stencil_ui::AttrValue::from(format!("{} paint grid", part_title(part)));
			assert_eq!(label(&editor), Some(want));
		}
	}

	#[test]
	fn preset_list_rebuilds_only_when_presets_change() {
		let shared = Shared::new(Data::ephemeral());
		let mut editor = PatternEditor::new(shared.clone());
		let first = editor.rows.first().map(|row| row.button);
		editor.render();
		assert_eq!(editor.rows.first().map(|row| row.button), first, "unchanged presets: kept");
		shared.update(|data| data.update_presets(|_| ())).unwrap();
		editor.render();
		assert_ne!(editor.rows.first().map(|row| row.button), first, "a preset change rebuilds");
	}
}
