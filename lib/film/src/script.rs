//! Two distinct Lua entry points: evaluate an edit as data, or explicitly
//! run a trusted production tool. Only the latter receives host functions.

use std::{
	fs,
	path::{Path, PathBuf},
	time::{Duration, Instant},
};

use mlua::{Function, Lua, LuaSerdeExt, Table, Value, VmState};

use crate::{Movie, Source};

fn text(path: &Path) -> Result<String, String> {
	fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))
}

fn read_json(lua: &Lua, path: &Path) -> mlua::Result<Value> {
	let data = text(path).map_err(mlua::Error::runtime)?;
	let value = serde_json::from_str::<serde_json::Value>(&data).map_err(mlua::Error::external)?;
	lua.to_value(&value)
}

fn evaluate(lua: &Lua, path: &Path) -> mlua::Result<Table> {
	let source = text(path).map_err(mlua::Error::runtime)?;
	lua.load(source.as_str())
		.set_name(format!("@{}", path.display()))
		.eval()
}

fn library(lua: &Lua, root: &Path) -> mlua::Result<Table> {
	let api = lua.create_table()?;
	api.set("root", root.to_string_lossy().as_ref())?;
	let base = root.to_path_buf();
	api.set(
		"read",
		lua.create_function(move |lua, name: String| read_json(lua, &base.join(name)))?,
	)?;
	let base = root.to_path_buf();
	let modules = lua.create_table()?;
	api.set(
		"include",
		lua.create_function(move |lua, name: String| {
			if let Some(module) = modules.raw_get::<Option<Table>>(name.as_str())? {
				return Ok(module);
			}
			let module = evaluate(lua, &base.join(&name))?;
			modules.raw_set(name, module.clone())?;
			Ok(module)
		})?,
	)?;
	lua.globals().set("film", api.clone())?;
	lua.load(include_str!("film.lua"))
		.set_name("=film")
		.exec()?;
	Ok(api)
}

fn script(path: &Path, root: &Path, data: Option<&Path>) -> mlua::Result<Movie> {
	let lua = Lua::new();
	lua.set_memory_limit(128 * 1024 * 1024)?;
	let deadline = Instant::now() + Duration::from_secs(10);
	lua.set_interrupt(move |_| {
		if Instant::now() >= deadline {
			return Err(mlua::Error::runtime("film script timed out"));
		}
		Ok(VmState::Continue)
	});
	let api = library(&lua, root)?;
	if let Some(file) = data {
		api.set("data", read_json(&lua, file)?)?;
	}
	lua.sandbox(true)?;
	let project = evaluate(&lua, path)?;
	lua.from_value(Value::Table(project))
}

/// Runs a trusted production module's `main(args)` with local file, process,
/// loopback HTTP and audio access. Never called by the project loader.
///
/// # Errors
/// Returns path, evaluation or host errors, including the script's traceback.
pub fn run(path: &Path, args: &[String]) -> Result<(), String> {
	fn invoke(path: &Path, args: &[String]) -> mlua::Result<()> {
		let lua = Lua::new();
		let root = path.parent().unwrap_or(path);
		let api = library(&lua, root)?;
		let host = crate::host::install(&lua)?;
		let argv = lua.create_sequence_from(args.iter().map(String::as_str))?;
		host.set("args", argv.clone())?;
		api.set("host", host)?;
		lua.sandbox(true)?;
		let tool = evaluate(&lua, path)?;
		let main: Function = tool.get("main")?;
		main.call(argv)
	}
	let path = path
		.canonicalize()
		.map_err(|e| format!("{}: {e}", path.display()))?;
	invoke(&path, args).map_err(|e| format!("{}: {e}", path.display()))
}

impl Movie {
	/// Opens a trusted Lua project, previously published JSON plan, raw
	/// scenario, or the host's session recording directory. Asset paths are
	/// project-relative.
	pub fn load(path: &Path, data: Option<&Path>) -> Result<Self, String> {
		let path = path
			.canonicalize()
			.map_err(|e| format!("{}: {e}", path.display()))?;
		let root = path.parent().unwrap_or(&path);
		let mut movie = if path.is_dir() || path.extension().is_some_and(|ext| ext == "txt") {
			let mut source = Source::default();
			if path.is_dir() {
				source.session = Some(path.clone());
			} else {
				source.source = Some(path.clone());
			}
			Self { takes: [("main".into(), source)].into(), ..Self::default() }
		} else if path.extension().is_some_and(|ext| ext == "json") {
			serde_json::from_str(&text(&path)?).map_err(|e| format!("{}: {e}", path.display()))?
		} else {
			script(&path, root, data).map_err(|e| format!("{}: {e}", path.display()))?
		};
		let resolve = |field: &mut Option<PathBuf>| {
			if let Some(p) = field
				&& p.is_relative()
			{
				*p = root.join(&*p);
			}
		};
		resolve(&mut movie.music);
		resolve(&mut movie.out);
		for take in movie.takes.values_mut() {
			resolve(&mut take.source);
			resolve(&mut take.session);
			for inlay in &mut take.inlays {
				if inlay.file.is_relative() {
					inlay.file = root.join(&inlay.file);
				}
			}
		}
		for lift in movie.shots.iter_mut().flat_map(|s| &mut s.lifts) {
			resolve(&mut lift.picture);
		}
		if let Some(card) = &mut movie.card {
			resolve(&mut card.icon);
		}
		movie.validate_clock()?;
		Ok(movie)
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn only_the_explicit_runner_has_host_access() {
		let dir = tempfile::tempdir().unwrap();
		let path = dir.path().join("production.lua");
		fs::write(
			&path,
			r#"
			local h = film.host
			if not h then return film{bpm=99} end
			return {main=function(args)
			    local root = h.temp("capture-", film.root)
			    local file = root .. "/sample"
			    h.write(file, h.unbase64("AAH/"))
			    h.write(film.root .. "/proof.json", h.json({
			        args=args, bytes=h.base64(h.read(file,1)), root=root,
			        fields=h.decode('[null,[],{}]'),
			    }))
			end}
			"#,
		)
		.unwrap();
		let proof = dir.path().join("proof.json");
		assert_eq!(Movie::load(&path, None).unwrap().bpm, 99.);
		assert!(!proof.exists());
		run(&path, &["--help".into(), "take one".into()]).unwrap();
		let value: serde_json::Value = serde_json::from_slice(&fs::read(proof).unwrap()).unwrap();
		assert_eq!(value["args"], serde_json::json!(["--help", "take one"]));
		assert_eq!(value["fields"], serde_json::json!([null, [], {}]));
		assert_eq!(value["bytes"], "Af8=");
		assert!(!Path::new(value["root"].as_str().unwrap()).exists());
	}

	#[test]
	fn trims_a_repeated_take_without_duplicating_cues_on_reopen() {
		let dir = tempfile::tempdir().unwrap();
		let project = dir.path().join("edit.lua");
		fs::write(
			&project,
			r#"
			local m = film{bpm=90}
			m:take('a'):at(1):cue('pass'):at(3):cue('fail'):finish(4)
			m:shot('a',0,1,{start=1}):shot('a',1,3,{start=2,rate=2})
			return m
		"#,
		)
		.unwrap();
		let mut edit = Movie::load(&project, None).unwrap();
		edit.direct().unwrap();
		let plan = dir.path().join("plan.json");
		edit.publish(&plan).unwrap();
		let mut restored = Movie::load(&plan, None).unwrap();
		restored.direct().unwrap();
		let cues = restored.sound();
		assert_eq!(
			cues
				.iter()
				.map(|c| (c.kind.as_str(), c.beat))
				.collect::<Vec<_>>(),
			[("pass", 0.), ("fail", 1.5)]
		);
	}

	#[test]
	fn include_and_auto_direction_retime_the_same_subject() {
		let dir = tempfile::tempdir().unwrap();
		fs::write(
			dir.path().join("sources.lua"),
			r#"
			local m=film{duration=4}
			m:take('a'):track('subject','.row','last'):at(4):lift('subject'):finish(8)
			return m
		"#,
		)
		.unwrap();
		let path = dir.path().join("main.lua");
		fs::write(&path, "return film.include('sources.lua')").unwrap();
		let mut movie = Movie::load(&path, None).unwrap();
		movie.direct().unwrap();
		assert_eq!(movie.sound()[0].beat, 2.);
		assert!(movie.takes["a"].tracks["subject"].isolate);
	}
}
