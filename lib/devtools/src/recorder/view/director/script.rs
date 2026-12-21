//! Film annotations are independent of replay status. Generate a standalone
//! script from the visible fields, including edits still crossing the link.

use std::{borrow::Cow, fmt::Write};

use stencil_i18n::tr;
use stencil_icons::Icon;
use stencil_ui::{Document, EventKind, Key, NodeId, Tag, ui};

use super::super::{Panel, Row, choices};
use crate::{
	link::Request,
	recorder::{Direction, Request as R, Step},
	view::{FrontState, with_front},
};

impl Direction {
	fn label(self) -> Cow<'static, str> {
		match self {
			Self::Auto => tr!("film.auto"),
			Self::Frame => tr!("film.frame"),
			Self::Follow => tr!("film.follow"),
			Self::Lift => tr!("film.lift"),
			Self::Cut => tr!("film.cut"),
			Self::Redact => tr!("film.redact"),
		}
	}

	fn key(self) -> &'static str {
		match self {
			Self::Auto => "auto",
			Self::Frame => "frame",
			Self::Follow => "follow",
			Self::Lift => "lift",
			Self::Cut => "cut",
			Self::Redact => "redact",
		}
	}
}

pub(in super::super) struct Mark {
	root:      NodeId,
	button:    NodeId,
	label:     NodeId,
	target:    NodeId,
	direction: Direction,
}

impl Mark {
	pub(in super::super) fn mount(ui: &mut Document, row: NodeId, before: NodeId, i: usize) -> Self {
		let root = ui.create(Tag::Span);
		ui.insert_before(row, root, Some(before));
		let [mut button, mut label, mut target] = [NodeId::default(); 3];
		ui!(patch ui, root =>
			<span class="dt-film-mark">
				<button ref={&mut button} class="dt-rec-btn dt-film-direction" aria-haspopup="menu"
					on:click={move |ui, _| with_front(ui, |ui, dt| direction_menu(ui, dt, i))}>
					<span ref={&mut label}>{tr!("film.auto")}</span><i:chev/>
				</button>
				<input ref={&mut target} class="dt-rec-in dt-film-target" aria-label={tr!("film.target")}
					placeholder={tr!("film.target")} spellcheck="false" autocomplete="off"/>
			</span>
		);
		ui.on(target, EventKind::Blur, move |ui, _| {
			with_front(ui, |ui, dt| commit(ui, dt, i));
		});
		ui.on(target, EventKind::KeyDown, move |ui, event| {
			if event.key == Some(Key::Enter) && !event.mods.primary {
				event.prevent();
				event.stop();
				with_front(ui, |ui, dt| commit(ui, dt, i));
			}
		});
		Self { root, button, label, target, direction: Direction::Auto }
	}

	fn set(&mut self, ui: &mut Document, direction: Direction) {
		if self.direction != direction {
			self.direction = direction;
			ui.set_text(self.label, &direction.label());
			ui.toggle_class(self.root, "directed", direction != Direction::Auto);
			ui.toggle_class(self.root, "redact", direction == Direction::Redact);
		}
	}

	pub(in super::super) fn sync(&mut self, ui: &mut Document, step: &Step) {
		self.set(ui, step.direction);
		ui.sync_input_value(self.target, None, &step.target);
	}
}

fn direction_menu(ui: &mut Document, dt: &mut FrontState, i: usize) {
	use Direction::{Auto, Cut, Follow, Frame, Lift, Redact};
	let mark = &dt.panels.recorder.rows[i].mark;
	let (anchor, current) = (mark.button, mark.direction);
	choices(
		ui,
		dt,
		anchor,
		tr!("film.direction").into_owned(),
		[Auto, Frame, Follow, Lift, Cut, Redact].map(|d| (d, d.label())),
		current,
		move |ui, dt, direction| {
			let Some(row) = dt.panels.recorder.rows.get_mut(i) else {
				return;
			};
			row.mark.set(ui, direction);
			if direction == Auto {
				ui.set_input_value(row.mark.target, "");
			}
			dt.panels.recorder.film.close_preview(ui);
			commit(ui, dt, i);
		},
	);
}

fn commit(ui: &Document, dt: &mut FrontState, index: usize) {
	let Some(row) = dt.panels.recorder.rows.get(index) else {
		return;
	};
	let direction = row.mark.direction;
	let target = ui.input_value(row.mark.target).trim();
	if dt
		.model()
		.recorder
		.steps
		.get(index)
		.is_some_and(|s| s.direction != direction || s.target != target)
	{
		dt.send(Request::Recorder(R::Direct { index, direction, target: target.to_owned() }));
	}
}

impl Panel {
	pub(super) fn generated(&self, ui: &Document) -> Result<String, String> {
		let bpm = ui
			.input_value(self.film.bpm)
			.trim()
			.parse::<f64>()
			.ok()
			.filter(|n| n.is_finite() && *n > 0.0)
			.ok_or_else(|| tr!("film.invalid_bpm").into_owned())?;
		let mut script = format!(
			"return {{\n  style = \"{}\", bpm = {bpm},\n  takes = {{\n    main = {{\n      steps = \
			 {{\n",
			self.film.style
		);
		for row in &self.rows {
			script.push_str("        ");
			quote(&mut script, ui.input_value(row.line).trim());
			script.push_str(",\n");
		}
		script.push_str("      },\n      direct = {\n");
		for (i, Row { mark, .. }) in self.rows.iter().enumerate() {
			if mark.direction == Direction::Auto {
				continue;
			}
			let target = ui.input_value(mark.target).trim();
			if mark.direction == Direction::Redact && target.is_empty() {
				return Err(tr!("film.redact_target", index = i + 1));
			}
			let _ =
				write!(script, "        {{ step = {}, direction = \"{}\"", i + 1, mark.direction.key());
			if !target.is_empty() {
				script.push_str(", target = ");
				quote(&mut script, target);
			}
			script.push_str(" },\n");
		}
		script.push_str("      },\n    },\n  },\n}\n");
		Ok(script)
	}
}

/// Quoted Luau literals preserve UTF-8. Three decimal places keep a control
/// escape separate from any following digit (unlike JSON's `\uNNNN`).
fn quote(script: &mut String, text: &str) {
	script.push('"');
	for c in text.chars() {
		match c {
			'"' | '\\' => {
				script.push('\\');
				script.push(c);
			},
			'\n' => script.push_str("\\n"),
			'\r' => script.push_str("\\r"),
			'\t' => script.push_str("\\t"),
			c if c.is_ascii_control() => {
				let _ = write!(script, "\\{:03}", c as u32);
			},
			_ => script.push(c),
		}
	}
	script.push('"');
}

#[cfg(all(test, feature = "console-luau"))]
mod tests {
	use mlua::{Lua, Table};

	use super::*;
	use crate::{Tab, testing::Pair};

	#[test]
	fn redaction_follows_duplicate_steps_and_quoted_text_round_trips() {
		let mut p = Pair::default();
		p.front.show(Tab::Recorder);
		let line = r#"type "a \"quoted\" \\ path café""#;
		let target = r#"input[data-name="a\\b"]"#;
		for index in 0..2 {
			p.send(Request::Recorder(R::Insert { index, line: line.to_owned() }));
		}
		p.send(Request::Recorder(R::Direct {
			index:     1,
			direction: Direction::Redact,
			target:    target.to_owned(),
		}));
		p.send(Request::Recorder(R::Insert { index: 0, line: "size 1024 768".to_owned() }));
		p.settle();
		let lua = Lua::new();
		let take = |p: &Pair| {
			let script = p
				.front
				.state
				.borrow()
				.panels
				.recorder
				.generated(&p.front.ui)
				.unwrap();
			let project = lua.load(script).eval::<Table>().unwrap();
			project
				.get::<Table>("takes")
				.unwrap()
				.get::<Table>("main")
				.unwrap()
		};
		let main = take(&p);
		let direct = main
			.get::<Table>("direct")
			.unwrap()
			.get::<Table>(1)
			.unwrap();
		assert_eq!(
			main
				.get::<Table>("steps")
				.unwrap()
				.get::<String>(3)
				.unwrap(),
			line
		);
		assert_eq!(direct.get::<usize>("step").unwrap(), 3);
		assert_eq!(direct.get::<String>("direction").unwrap(), "redact");
		assert_eq!(direct.get::<String>("target").unwrap(), target);
		p.send(Request::Recorder(R::Delete(1)));
		p.settle();
		let mark = take(&p)
			.get::<Table>("direct")
			.unwrap()
			.get::<Table>(1)
			.unwrap();
		assert_eq!(mark.get::<usize>("step").unwrap(), 2);
	}
}
