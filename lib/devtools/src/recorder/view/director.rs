//! Direct the recording in place, or switch to its editable Luau source.
//! Preview, scrub and export all run the app's film CLI. A scrub can only
//! revisit the exact source the user explicitly previewed.

mod render;
mod script;

use std::sync::Arc;

use render::{Output, Rendered, Worker};
pub(super) use script::Mark;
use stencil_i18n::tr;
use stencil_icons::Icon;
use stencil_kit::{ContinuousSlider, ContinuousSliderAction, ContinuousSliderHandle};
use stencil_thread::Wake;
use stencil_ui::{Document, EventKind, ImageKey, NodeId, PaintCx, Painted, Tag, gfx, ui};
use stencil_window::system::{DialogResult, FileFilter, SaveDialog, System};

use super::{Panel, Row, choices};
use crate::{
	Front,
	recorder::Model,
	view::{FrontState, with_front},
};

pub(super) struct Studio {
	root:               NodeId,
	preset:             NodeId,
	preset_label:       NodeId,
	style:              &'static str,
	bpm:                NodeId,
	source:             NodeId,
	toggle:             NodeId,
	editor:             NodeId,
	pub(super) editing: bool,
	custom:             bool,
	status:             NodeId,
	frame:              NodeId,
	clock:              NodeId,
	slider:             ContinuousSliderHandle,
	end:                f64,
	preview:            Option<Arc<str>>,
	pending_beat:       Option<(f64, Wake)>,
	export:             Option<(String, Arc<str>)>,
	worker:             Option<Worker>,
	activity:           Activity,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Activity {
	Idle,
	Dialog,
	Preview,
	Export,
}

impl Studio {
	pub(super) fn mount(
		ui: &mut Document,
		root: NodeId,
		actions: NodeId,
		work: NodeId,
		footer: NodeId,
	) -> Self {
		let [
			mut source,
			mut toggle,
			mut preset,
			mut preset_label,
			mut bpm,
			mut status,
			mut frame,
			mut bar,
			mut clock,
		] = [NodeId::default(); 9];
		ui!(retain ui, actions =>
			<span class="dt-film-buttons">
				<button ref={&mut source} class="dt-rec-btn dt-film-source" aria-pressed="false"
					on:click={|ui, _| with_front(ui, |ui, dt| dt.panels.recorder.toggle_source(ui))}>
					<i:code/><span ref={&mut toggle}>"Lua"</span>
				</button>
				<button class="dt-rec-btn dt-film-preview" aria-label={tr!("film.preview")}
					on:click={|ui, _| with_front(ui, |ui, dt| run(ui, dt, Action::Preview))}>
					<i:eye/><span>{tr!("film.preview")}</span>
				</button>
				<button class="dt-rec-btn dt-film-export" aria-label={tr!("film.export")}
					on:click={|ui, _| with_front(ui, |ui, dt| run(ui, dt, Action::Export))}>
					<i:download/><span>{tr!("film.export")}</span>
				</button>
			</span>
		);
		let editor = ui.create(Tag::Textarea);
		ui.add_class(editor, "dt-film-code");
		ui.set_attr(editor, "aria-label", tr!("film.lua"));
		ui.set_attr(editor, "spellcheck", "false");
		ui.set_attr(editor, "autocomplete", "off");
		ui.append(work, editor);
		let stage = ui.create(Tag::Div);
		ui.append(work, stage);
		ui!(patch ui, stage =>
			<div class="dt-film-stage">
				<div ref={&mut frame} class="dt-film-frame" role="img" aria-label={tr!("film.preview")}/>
				<div class="dt-film-seek">
					<span ref={&mut clock} class="dt-film-clock"/>
					<span ref={&mut bar} class="dt-film-slider"/>
					<button class="dt-tool dt-film-close" title={tr!("shell.close")} aria-label={tr!("shell.close")}
						on:click={|ui, _| with_front(ui, |ui, dt| dt.panels.recorder.film.close_preview(ui))}><i:x/></button>
				</div>
			</div>
		);
		let slider_root = ui.mount_component::<ContinuousSlider<()>>(
			bar,
			ContinuousSlider::<()>::default()
				.label(tr!("film.beat"))
				.range(0.0, 0.0),
		);
		let track = ui.children(slider_root)[0];
		let slider = ContinuousSliderHandle { root: slider_root, track, bar: ui.children(track)[0] };
		ui.on_action::<ContinuousSliderAction>(slider_root, |ui, action| {
			with_front(ui, |ui, dt| {
				let studio = &mut dt.panels.recorder.film;
				match *action {
					ContinuousSliderAction::Input(beat) => studio.show_beat(ui, beat),
					ContinuousSliderAction::Commit(beat) => {
						studio.seek(ui, beat, dt.link.borrow().wake_front.clone());
					},
				}
			});
			true
		});
		ui!(retain ui, footer =>
			<div class="dt-film-bottom">
				<span ref={&mut status} class="dt-film-status" role="status"/>
				<div class="dt-film-strip">
					<button ref={&mut preset} class="dt-rec-btn dt-film-preset" aria-haspopup="menu"
						on:click={|ui, _| with_front(ui, preset_menu)}>
						<span ref={&mut preset_label}>{tr!("film.studio")}</span><i:chev/>
					</button>
					<label class="dt-rec-fld dt-film-tempo">
						<input ref={&mut bpm} class="dt-rec-in dt-film-bpm" aria-label="BPM" autocomplete="off"/>
						"BPM"
					</label>
					<button class="dt-rec-btn dt-film-reset" on:click={|ui, _| with_front(ui, |ui, dt| {
						dt.panels.recorder.load_steps(ui);
					})}>{tr!("film.reset")}</button>
					<span class="dt-film-trust">{tr!("film.trust")}</span>
					<button class="dt-rec-btn dt-film-copy" on:click={|ui, _| with_front(ui, |ui, dt| run(ui, dt, Action::Copy))}>
						<i:copy/>{tr!("film.copy")}
					</button>
				</div>
			</div>
		);
		ui.set_input_value(bpm, "120");
		ui.on(root, EventKind::Input, move |ui, ev| {
			if ev.target == editor
				|| ev.target == bpm
				|| ui.closest(ev.target, ".dt-rec-step").is_some()
			{
				with_front(ui, |ui, dt| {
					let film = &mut dt.panels.recorder.film;
					if ev.target == editor {
						film.custom = true;
					}
					film.close_preview(ui);
				});
			}
		});
		Self {
			root,
			preset,
			preset_label,
			style: "studio",
			bpm,
			source,
			toggle,
			editor,
			editing: false,
			custom: false,
			status,
			frame,
			clock,
			slider,
			end: 0.0,
			preview: None,
			pending_beat: None,
			export: None,
			worker: None,
			activity: Activity::Idle,
		}
	}

	pub(super) fn sync(&mut self, ui: &mut Document, model: &Model, rows: &[Row]) {
		ui.toggle_class(self.root, "has-steps", !model.steps.is_empty());
		if !self.editing && (model.steps.is_empty() || model.recording) && !rows.is_empty() {
			if self.custom || !ui.input_value(self.editor).is_empty() {
				self.custom = false;
				ui.set_input_value(self.editor, "");
			}
			if self.activity == Activity::Idle {
				self.worker = None;
				self.message(ui, "", false);
			}
		}
		if !self.editing
			&& self.preview.is_some()
			&& (model.recording
				|| model.steps.len() != rows.len()
				|| model.steps.iter().zip(rows).any(|(s, r)| s.line != r.shown))
		{
			self.close_preview(ui);
		}
	}

	fn message(&self, ui: &mut Document, text: &str, error: bool) {
		ui.set_text(self.status, text);
		ui.toggle_class(self.status, "bad", error);
	}

	fn close_preview(&mut self, ui: &mut Document) {
		self.pending_beat = None;
		self.preview = None;
		ui.remove_class(self.root, "previewing");
		let key = ui.painted::<Frame>(self.frame).map(|p| p.key);
		if let Some(key) = key {
			ui.clear_painted(self.frame);
			ui.release_image_for(self.frame, key);
		}
		if self.activity == Activity::Idle {
			self.message(ui, "", false);
		}
	}

	fn show_beat(&self, ui: &mut Document, beat: f64) {
		ui.set_text(self.clock, &format!("{} {beat:.2} / {:.2}", tr!("film.beat"), self.end));
	}

	fn seek(&mut self, ui: &mut Document, beat: f64, wake: Wake) {
		let Some(script) = &self.preview else { return };
		match self.activity {
			Activity::Idle => self.launch(ui, Arc::clone(script), Output::Still(beat), wake),
			Activity::Preview => self.pending_beat = Some((beat, wake)),
			Activity::Export | Activity::Dialog => {},
		}
	}

	fn launch(&mut self, ui: &mut Document, script: Arc<str>, output: Output, wake: Wake) {
		let (activity, text) = match output {
			Output::Still(_) => (Activity::Preview, tr!("film.rendering")),
			Output::Movie(_) => (Activity::Export, tr!("film.exporting")),
		};
		let worker = match &mut self.worker {
			Some(worker) => worker,
			None => match Worker::start() {
				Ok(worker) => self.worker.insert(worker),
				Err(error) => {
					self.message(ui, &error.to_string(), true);
					return;
				},
			},
		};
		if let Err(error) = worker.submit(script, output, wake) {
			self.worker = None;
			self.message(ui, &error, true);
			return;
		}
		self.activity = activity;
		ui.add_class(self.root, "rendering");
		ui.toggle_class(self.root, "exporting", activity == Activity::Export);
		ui.set_attr(self.frame, "aria-busy", "true");
		// During scrubbing keep the pointer's target anchored while work runs.
		if activity == Activity::Preview && ui.painted::<Frame>(self.frame).is_some() {
			self.message(ui, "", false);
		} else {
			self.message(ui, &text, false);
		}
	}

	pub(super) fn refresh(&mut self, ui: &mut Document) {
		if matches!(self.activity, Activity::Idle | Activity::Dialog) {
			return;
		}
		let Some(result) = self.worker.as_ref().and_then(Worker::completed) else {
			return;
		};
		self.activity = Activity::Idle;
		ui.remove_class(self.root, "rendering");
		ui.remove_class(self.root, "exporting");
		ui.set_attr(self.frame, "aria-busy", "false");
		match result {
			Err(error) => self.message(ui, &error, true),
			Ok(Rendered::Movie(path)) => {
				self.message(ui, &tr!("film.exported", path = path.display().to_string()), false);
			},
			Ok(Rendered::Still { pixels, beat, end }) => {
				self.message(ui, "", false);
				if self.preview.is_none() {
					return;
				}
				let size = gfx::Size::new(pixels.width as f32, pixels.height as f32);
				let old = ui.painted::<Frame>(self.frame).map(|p| p.key);
				let key = match old {
					Some(old) => ui.replace_image_for(self.frame, old, pixels),
					None => ui.add_image_for(self.frame, pixels),
				};
				ui.set_painted(self.frame, Frame { key, size });
				ui.add_class(self.root, "previewing");
				self.end = end;
				self.slider.set_range(ui, 0.0, end);
				let selected = self.pending_beat.as_ref().map_or(beat, |(beat, _)| *beat);
				self.slider.set_value(ui, selected);
				self.show_beat(ui, selected);
			},
		}
		if let Some((beat, wake)) = self.pending_beat.take() {
			self.seek(ui, beat, wake);
		}
	}
}

struct Frame {
	key:  ImageKey,
	size: gfx::Size,
}

impl Painted for Frame {
	fn paint(&mut self, cx: &mut PaintCx<'_>) {
		let Some(image) = cx.image(self.key) else {
			return;
		};
		let r = cx.content.raw();
		let scale = (r.w / self.size.w).min(r.h / self.size.h);
		let (w, h) = (scale * self.size.w, scale * self.size.h);
		let dest = gfx::Rect::new(r.x + (r.w - w) * 0.5, r.y + (r.h - h) * 0.5, w, h);
		cx.scene
			.image(dest, gfx::Radii::ZERO, image, 1.0, gfx::Sampling::Linear);
	}
}

fn preset_menu(ui: &mut Document, dt: &mut FrontState) {
	let film = &dt.panels.recorder.film;
	let (anchor, current) = (film.preset, film.style);
	let options =
		[("studio", tr!("film.studio")), ("flat", tr!("film.flat")), ("close", tr!("film.close"))];
	choices(ui, dt, anchor, tr!("film.preset").into_owned(), options, current, |ui, dt, style| {
		let film = &mut dt.panels.recorder.film;
		film.style = style;
		let label = match style {
			"flat" => tr!("film.flat"),
			"close" => tr!("film.close"),
			_ => tr!("film.studio"),
		};
		ui.set_text(film.preset_label, &label);
		film.close_preview(ui);
	});
}

enum Action {
	Preview,
	Export,
	Copy,
}

fn run(ui: &mut Document, dt: &mut FrontState, action: Action) {
	let panel = &mut dt.panels.recorder;
	if panel.film.activity != Activity::Idle {
		return;
	}
	let script = if panel.film.editing {
		ui.input_value(panel.film.editor).to_owned()
	} else {
		match panel.generated(ui) {
			Ok(script) => script,
			Err(error) => {
				panel.film.message(ui, &error, true);
				return;
			},
		}
	};
	let film = &mut panel.film;
	match action {
		Action::Copy => {
			ui.copy(script);
			film.message(ui, &tr!("film.copied"), false);
		},
		Action::Preview => {
			let script: Arc<str> = script.into();
			film.preview = Some(Arc::clone(&script));
			film.launch(ui, script, Output::Still(0.0), dt.link.borrow().wake_front.clone());
		},
		Action::Export => {
			film.activity = Activity::Dialog;
			let name = ui.input_value(panel.name).trim();
			let name = if name.is_empty() { "recording" } else { name };
			film.export =
				Some((format!("{}.mp4", name.replace(['/', '\\', ':'], "-")), script.into()));
		},
	}
}

impl Panel {
	fn load_steps(&mut self, ui: &mut Document) -> bool {
		match self.generated(ui) {
			Ok(script) => {
				self.film.close_preview(ui);
				ui.set_input_value(self.film.editor, &script);
				self.film.custom = false;
				true
			},
			Err(error) => {
				self.film.message(ui, &error, true);
				false
			},
		}
	}

	pub(super) fn toggle_source(&mut self, ui: &mut Document) {
		if !self.film.editing && !self.film.custom && !self.load_steps(ui) {
			return;
		}
		let film = &mut self.film;
		film.close_preview(ui);
		film.editing = !film.editing;
		ui.toggle_class(film.root, "lua", film.editing);
		ui.set_attr(film.source, "aria-pressed", if film.editing { "true" } else { "false" });
		let label = if film.editing {
			tr!("recorder.steps")
		} else {
			"Lua".into()
		};
		ui.set_text(film.toggle, &label);
	}

	/// The save sheet owns the source snapshot taken at Export, not the
	/// potentially different recording visible when the sheet closes.
	pub(crate) fn export_dialog(&mut self, system: &mut System) {
		let Some((name, script)) = self.film.export.take() else {
			return;
		};
		system.save_dialog_then(
			SaveDialog {
				title: Some(tr!("film.export").into_owned()),
				message: Some(tr!("film.trust").into_owned()),
				name: Some(name),
				filters: vec![FileFilter {
					name:       "MP4".to_owned(),
					extensions: vec!["mp4".to_owned()],
				}],
				..SaveDialog::default()
			},
			move |front: &mut Front, result| {
				let mut state = front.state.borrow_mut();
				let film = &mut state.panels.recorder.film;
				film.activity = Activity::Idle;
				if let DialogResult::Save(Some(path)) = result {
					if !path
						.extension()
						.is_some_and(|ext| ext.eq_ignore_ascii_case("mp4"))
					{
						film.message(&mut front.ui, &tr!("film.extension"), true);
						return;
					}
					let wake = front.link.borrow().wake_front.clone();
					film.launch(&mut front.ui, script, Output::Movie(path), wake);
				}
			},
		);
	}
}
