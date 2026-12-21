use std::fs;

use stencil_textbuf::{ChangeSet, EditKind};
use stencil_window::Driver as _;

use super::{Group, Request, disk, view};
use crate::{
	console,
	link::{DrawerTab, Request as LinkRequest, Tab},
	testing::Pair,
};

/// The app sheet the tests edit.
const APP: &str = ".card {\n\tcolor: red;\n\tpadding: 4px;\n}\n";

/// A pair whose inspected document has a kit sheet, an app sheet and the
/// devtools' own, with the Sources panel shown.
fn pair() -> Pair {
	let mut p = Pair::default();
	let doc = p.target.document();
	doc.add_compiled(&stencil_kit::SHEETS[0]);
	doc.ext::<stencil_kit::Installed>()
		.sheets
		.push(stencil_kit::SHEETS[0].name);
	doc.add_sheet("app.css", APP);
	doc.add_sheet("inspector.css", ".x { color: blue; }");
	p.front.show(Tab::Sources);
	p.settle();
	p
}

/// The text of every element matching `selector` in the devtools document.
fn texts(p: &Pair, selector: &str) -> Vec<String> {
	let ui = &p.front.ui;
	ui.query_all(selector)
		.unwrap()
		.into_iter()
		.map(|n| ui.text_content(n))
		.collect()
}

#[test]
fn navigator_groups_sheets_by_origin() {
	let p = pair();
	let kit = stencil_kit::SHEETS[0].name;
	let model = p.front.model();
	let group = |name: &str| model.sources.sheet(name).map(|s| s.group);
	assert_eq!(group(kit), Some(Group::Kit));
	assert_eq!(group("app.css"), Some(Group::App));
	assert_eq!(group("inspector.css"), Some(Group::Front));
	assert!(
		model
			.sources
			.sheets
			.iter()
			.any(|s| s.group == Group::UserAgent && s.read_only())
	);
	drop(model);
	let under = |group: &str, sheet: &str| {
		format!(".tree-node[data-id=\"group:{group}\"] .tree-node[data-id=\"sheet:{sheet}\"]")
	};
	assert_eq!(p.front.ui.query_all(&under("kit", kit)).unwrap().len(), 1);
	assert_eq!(
		p.front
			.ui
			.query_all(&under("app", "app.css"))
			.unwrap()
			.len(),
		1
	);
	assert_eq!(
		p.front
			.ui
			.query_all(&under("devtools", "inspector.css"))
			.unwrap()
			.len(),
		1
	);
	assert!(p.front.ui.query_all(&under("app", kit)).unwrap().is_empty());
}

#[test]
fn an_edit_typed_in_the_editor_applies_and_shows_in_changes() {
	let mut p = pair();
	p.front.show_drawer(Some(DrawerTab::Changes));
	{
		let mut state = p.front.state.borrow_mut();
		view::reveal(&mut p.front.ui, &mut state, "app.css", 2, 2);
	}
	let at = APP.find("red").unwrap();
	let changes = ChangeSet::replace(APP.len(), at..at + 3, "green");
	let code = p.front.state.borrow().panels.sources.files[0].code;
	code.apply_changes(&mut p.front.ui, changes, EditKind::Replace);
	assert!(p.front.state.borrow().panels.sources.files[0].dirty(), "the tab shows unsaved changes");
	{
		let mut state = p.front.state.borrow_mut();
		view::apply_pending(&mut p.front.ui, &mut state);
	}
	p.settle();

	let model = p.front.model();
	let sheet = model.sources.sheet("app.css").unwrap();
	assert_eq!(sheet.original.as_deref(), Some(APP));
	assert!(sheet.source.contains("color: green"));
	drop(model);
	let html = p.target.document();
	assert!(
		html
			.sheets()
			.iter()
			.any(|s| s.name == "app.css" && s.source.contains("green"))
	);
	assert_eq!(texts(&p, ".dt-chg-line.add .dt-chg-text"), ["\tcolor: green;"]);
	assert_eq!(texts(&p, ".dt-chg-line.del .dt-chg-text"), ["\tcolor: red;"]);
	assert!(texts(&p, ".dt-chg-count")[0].starts_with("1 stylesheet changed"));
}

#[test]
fn saving_the_changes_patch_can_cancel_write_and_report_failure() {
	use stencil_harness::{Harness, Session, Viewport, scenario::NoWorld};
	use stencil_platform::WindowOptions;
	use stencil_ui::{Document, Sheet};
	use stencil_window::{App, Doc, Extensions, Mode};

	const CSS: Sheet = Sheet {
		include: Some(("crates/example/src/view.rs", "../styles/patch.css")),
		..stencil_ui::css!("patch.css", ".card { color: red; }")
	};

	struct Lab(Document);

	impl Doc for Lab {
		fn ui(&mut self) -> &mut Document {
			&mut self.0
		}
	}

	impl Harness for Lab {
		type World = NoWorld<Self>;
	}

	impl App for Lab {
		const ID: &'static str = "com.example.devtools-save";
		const NAME: &'static str = "devtools-save";

		fn window() -> WindowOptions {
			WindowOptions::default()
		}

		fn boot(_: &[String], _: Mode) -> Result<Self, String> {
			let mut ui = Document::new();
			ui.add_compiled(&CSS);
			Ok(Self(ui))
		}

		fn extensions<D: Doc>() -> Extensions<D> {
			Extensions::default()
				.with(crate::Devtools::default())
				.with(stencil_window::system::Integration::default())
		}
	}

	let out = tempfile::tempdir().unwrap();
	let mut session = Session::<Lab>::new(Vec::new()).unwrap();
	let viewport = Viewport { width: 1024.0, height: 768.0, scale: 1.0 };
	session
		.open("devtools-save", out.path().into(), viewport, false, "")
		.unwrap();
	let mut run = |line: &str| session.control(line).0.expect(line).unwrap_or_default();
	const SAVE: &str = "click .dt-chg-save";

	for line in [
		"devtools",
		"target devtools",
		"click .dt-tabs > .dt-tab:nth-child(3)",
		"wait 200",
		"click .tree-node[data-id=\"sheet:patch.css\"] > .tree-row",
		"click .dt-src-pane.on .ed-code",
		"key Meta+f",
		"type \"red\"",
		"key Enter",
		"key Escape",
		"type \"green\"",
		"wait 500",
		"key Escape",
		"click .dt-drawer .dt-subtab:nth-child(4)",
	] {
		run(line);
	}
	let save = |run: &mut dyn FnMut(&str) -> serde_json::Value, answer: &str| {
		run(SAVE);
		run("wait 20");
		run(answer);
	};
	save(&mut run, "dialog cancel");
	assert_eq!(fs::read_dir(out.path()).unwrap().count(), 0, "cancel did not write");
	let alert = "tree [data-component=kit-toast][role=alert]";
	assert_eq!(run(alert)["count"], 0, "cancel did not report an error");

	let patch = out.path().join("changes.patch");
	save(&mut run, &format!("dialog save \"{}\"", patch.display()));
	assert_eq!(
		fs::read_to_string(patch).unwrap(),
		concat!(
			"--- a/crates/example/styles/patch.css\n",
			"+++ b/crates/example/styles/patch.css\n",
			"@@ -1,1 +1,1 @@\n",
			"-.card { color: red; }\n",
			"\\ No newline at end of file\n",
			"+.card { color: green; }\n",
			"\\ No newline at end of file\n",
		),
	);

	let missing = out.path().join("missing/changes.patch");
	save(&mut run, &format!("dialog save \"{}\"", missing.display()));
	assert_eq!(run(alert)["count"], 1, "failed writes show an error");
	assert!(!missing.exists());
}

#[test]
fn revert_restores_the_original_and_empties_changes() {
	let mut p = pair();
	p.front.show_drawer(Some(DrawerTab::Changes));
	{
		let mut state = p.front.state.borrow_mut();
		view::reveal(&mut p.front.ui, &mut state, "app.css", 1, 1);
	}
	let source = APP.replace("4px", "8px");
	p.send(LinkRequest::Sources(Request::Apply { sheet: "app.css".into(), source }));
	p.settle();
	assert_eq!(texts(&p, ".dt-chg-file").len(), 1);

	p.send(LinkRequest::Sources(Request::Revert("app.css".into())));
	p.settle();
	let model = p.front.model();
	let sheet = model.sources.sheet("app.css").unwrap();
	assert_eq!(&*sheet.source, APP);
	assert!(sheet.original.is_none());
	drop(model);
	assert!(texts(&p, ".dt-chg-file").is_empty());
	let empty = p.front.ui.query_all(".dt-chg-empty.hidden").unwrap();
	assert!(empty.is_empty(), "the empty state shows");
	let state = p.front.state.borrow();
	let file = &state.panels.sources.files[0];
	assert!(file.doc.borrow().text == *APP, "the open editor follows the revert");
}

#[test]
fn parse_errors_are_published_for_the_sheet() {
	let mut p = pair();
	let source = String::from(".card { color: ; }\n");
	p.send(LinkRequest::Sources(Request::Apply { sheet: "app.css".into(), source }));
	p.settle();
	let model = p.front.model();
	assert!(
		model
			.sources
			.errors
			.iter()
			.any(|e| e.sheet == "app.css" && e.line == 1)
	);
}

#[test]
fn disk_lookup_picks_the_unique_identical_file() {
	let dir = tempfile::tempdir().unwrap();
	let root = dir.path();
	fs::create_dir(root.join(".git")).unwrap();
	for sub in ["a/styles", "b", "start/deep", "target"] {
		fs::create_dir_all(root.join(sub)).unwrap();
	}
	fs::write(root.join("a/styles/app.css"), APP).unwrap();
	fs::write(root.join("b/app.css"), ".card { color: blue; }\n").unwrap();
	fs::write(root.join("target/app.css"), APP).unwrap();
	let start = root.join("start/deep");
	assert_eq!(disk::find(&start, "app.css", APP), Some(root.join("a/styles/app.css")));

	fs::remove_dir(root.join(".git")).unwrap();
	fs::write(root.join("Cargo.lock"), "").unwrap();
	assert_eq!(disk::find(&start, "app.css", APP), Some(root.join("a/styles/app.css")));

	fs::write(root.join("start/app.css"), APP).unwrap();
	assert_eq!(disk::find(&start, "app.css", APP), None, "two identical files: ambiguous");
	assert_eq!(disk::find(&start, "other.css", APP), None);
}

#[test]
fn running_a_snippet_sends_its_code_to_the_console() {
	let mut p = pair();
	{
		let mut state = p.front.state.borrow_mut();
		view::new_snippet(&mut p.front.ui, &mut state);
		view::rename_snippet(&mut p.front.ui, &mut state, "probe");
	}
	assert_eq!(texts(&p, ".tree-node[data-id=\"snip:1\"] .lbl"), ["probe"]);
	let code = p.front.state.borrow().panels.sources.files[0]
		.doc
		.borrow()
		.text
		.to_string();
	p.front.link.borrow_mut().requests.clear();
	{
		let mut state = p.front.state.borrow_mut();
		view::run(&mut p.front.ui, &mut state);
	}
	let link = p.front.link.borrow();
	assert!(matches!(
		link.requests.as_slice(),
		[LinkRequest::Console(console::Request::Eval(sent))] if *sent == code
	));
	assert_eq!(link.view.drawer, Some(DrawerTab::Console));
	drop(link);
	{
		let mut state = p.front.state.borrow_mut();
		view::delete_snippet(&mut p.front.ui, &mut state);
	}
	let state = p.front.state.borrow();
	assert!(state.panels.sources.snippets.is_empty());
	assert!(state.panels.sources.files.is_empty());
}
