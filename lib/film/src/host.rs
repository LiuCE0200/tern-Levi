//! Local production services for `film --run`. These are deliberately absent
//! from timeline evaluation (including preview, re-cut and capture workers).

mod process;
mod server;

use std::{
	cell::RefCell,
	env, fs,
	io::{Read, Seek, SeekFrom, Write},
	path::{Path, PathBuf},
	time::{Duration, Instant},
};

use mlua::{Error, Lua, LuaSerdeExt, LuaString, Table, Value};
use sha2::{Digest, Sha256};
use stencil_encoding::{
	base64::{Engine as _, STANDARD},
	hex,
};
use stencil_os::fs::{open_no_follow, private_dirs, private_files};
use tempfile::{NamedTempFile, TempDir};

fn at(path: &Path) -> impl FnOnce(std::io::Error) -> Error + '_ {
	|e| Error::runtime(format!("{}: {e}", path.display()))
}

fn mkdir(path: &Path) -> mlua::Result<()> {
	private_dirs()
		.recursive(true)
		.create(path)
		.map_err(at(path))
}

fn files(lua: &Lua, host: &Table) -> mlua::Result<()> {
	host.set(
		"read",
		lua.create_function(|lua, (path, offset): (PathBuf, Option<u64>)| {
			let mut f = fs::File::open(&path).map_err(at(&path))?;
			if let Some(offset) = offset {
				f.seek(SeekFrom::Start(offset)).map_err(at(&path))?;
			}
			let mut data = Vec::new();
			f.read_to_end(&mut data).map_err(at(&path))?;
			lua.create_string(data)
		})?,
	)?;
	host.set(
		"exists",
		lua.create_function(|_, path: PathBuf| path.try_exists().map_err(at(&path)))?,
	)?;
	host.set(
		"size",
		lua.create_function(|_, path: PathBuf| Ok(fs::metadata(&path).map_err(at(&path))?.len()))?,
	)?;
	host.set("mkdir", lua.create_function(|_, path: PathBuf| mkdir(&path))?)?;
	host.set(
		"move",
		lua.create_function(|_, (from, to): (PathBuf, PathBuf)| {
			fs::rename(&from, to).map_err(at(&from))
		})?,
	)?;
	host.set(
		"write",
		lua.create_function(|_, (path, data): (PathBuf, LuaString)| {
			let dir = path
				.parent()
				.filter(|d| !d.as_os_str().is_empty())
				.unwrap_or(Path::new("."));
			mkdir(dir)?;
			let mut out = NamedTempFile::new_in(dir).map_err(at(dir))?;
			out.write_all(&data.as_bytes()).map_err(at(&path))?;
			out.persist(&path).map_err(|e| at(&path)(e.error))?;
			Ok(())
		})?,
	)?;
	host.set(
		"append",
		lua.create_function(|_, (path, data): (PathBuf, LuaString)| {
			let mut out =
				open_no_follow(&path, private_files().append(true).create(true)).map_err(at(&path))?;
			out.write_all(&data.as_bytes()).map_err(at(&path))
		})?,
	)?;
	host.set(
		"executable",
		lua.create_function(|_, path: PathBuf| {
			let file = fs::File::open(&path).map_err(at(&path))?;
			#[cfg(unix)]
			{
				use std::os::unix::fs::PermissionsExt;
				file
					.set_permissions(fs::Permissions::from_mode(0o700))
					.map_err(at(&path))?;
			}
			drop(file);
			Ok(())
		})?,
	)?;
	// The VM owns its transient recording homes, even on script errors.
	let temps = RefCell::new(Vec::<TempDir>::new());
	host.set(
		"temp",
		lua.create_function(move |_, (prefix, parent): (String, Option<PathBuf>)| {
			if Path::new(&prefix).file_name() != Some(prefix.as_ref()) {
				return Err(Error::runtime("expected a temporary directory prefix, not a path"));
			}
			let mut opts = tempfile::Builder::new();
			opts.prefix(&prefix);
			#[cfg(unix)]
			{
				use std::os::unix::fs::PermissionsExt;
				opts.permissions(fs::Permissions::from_mode(0o700));
			}
			let folder = match parent {
				Some(path) => {
					mkdir(&path)?;
					opts.tempdir_in(path)
				},
				None if cfg!(target_os = "macos") => opts.tempdir_in("/tmp"),
				None => opts.tempdir(),
			}
			.map_err(Error::external)?;
			let path = folder.path().to_owned();
			temps.borrow_mut().push(folder);
			Ok(path)
		})?,
	)?;
	Ok(())
}

fn data(lua: &Lua, host: &Table) -> mlua::Result<()> {
	host.set(
		"json",
		lua.create_function(|lua, value: Value| {
			let mut json = lua.from_value::<serde_json::Value>(value)?;
			json.sort_all_objects();
			serde_json::to_string(&json).map_err(Error::external)
		})?,
	)?;
	host.set(
		"decode",
		lua.create_function(|lua, text: LuaString| {
			let v = serde_json::from_slice::<serde_json::Value>(&text.as_bytes())
				.map_err(Error::external)?;
			lua.to_value(&v)
		})?,
	)?;
	host.set("null", Value::NULL)?;
	host.set(
		"array",
		lua.create_function(|lua, t: Table| {
			t.set_metatable(Some(lua.array_metatable()))?;
			Ok(t)
		})?,
	)?;
	host.set(
		"object",
		lua.create_function(|_, t: Table| {
			t.set_metatable(None)?;
			Ok(t)
		})?,
	)?;
	host.set(
		"hash",
		lua.create_function(|_, data: LuaString| {
			Ok(format!("{:016x}", stencil_hash::stable_hash(&data.as_bytes())))
		})?,
	)?;
	host.set(
		"sha256",
		lua.create_function(|_, data: LuaString| Ok(hex::encode(&Sha256::digest(data.as_bytes()))))?,
	)?;
	host.set(
		"base64",
		lua.create_function(|_, data: LuaString| Ok(STANDARD.encode(data.as_bytes())))?,
	)?;
	host.set(
		"unbase64",
		lua.create_function(|lua, data: LuaString| {
			lua.create_string(STANDARD.decode(data.as_bytes()).map_err(Error::external)?)
		})?,
	)?;
	host.set("round_corner", lua.create_function(round_corner)?)?;
	Ok(())
}

/// Clip a captured page inside its window's lower right corner. Only the
/// corner tile needs coverage sampling; leave existing alpha intact.
fn round_corner(lua: &Lua, (bytes, radius): (LuaString, f64)) -> mlua::Result<LuaString> {
	let mut image = stencil_image::decode(
		stencil_image::Format::Png,
		&bytes.as_bytes(),
		stencil_image::Limits::EMBEDDED,
	)
	.map_err(Error::external)?;
	if !(0.0..=f64::from(image.width.min(image.height))).contains(&radius) {
		return Err(Error::runtime("corner radius outside the image"));
	}
	let side = radius.ceil() as usize;
	let width = image.width as usize;
	for (i, row) in image.pixels.rchunks_exact_mut(width).take(side).enumerate() {
		for (j, pixel) in row.iter_mut().rev().take(side).enumerate() {
			let mut inside = 0;
			for y in 0..4 {
				let dy = (radius - i as f64 - (f64::from(y) + 0.5) / 4.).max(0.);
				for x in 0..4 {
					let dx = (radius - j as f64 - (f64::from(x) + 0.5) / 4.).max(0.);
					inside += u16::from(dx * dx + dy * dy <= radius * radius);
				}
			}
			*pixel = pixel
				.rgb()
				.with_alpha(((u16::from(pixel.a()) * inside + 8) / 16) as u8);
		}
	}
	let mut png = Vec::new();
	stencil_image::encode_png(image.width, image.height, &image.pixels, &mut png)
		.map_err(Error::external)?;
	lua.create_string(png)
}

pub(super) fn install(lua: &Lua) -> mlua::Result<Table> {
	let host = lua.create_table()?;
	let bin = env::current_exe().map_err(Error::external)?;
	let version = bin
		.metadata()
		.and_then(|m| m.modified())
		.map_err(at(&bin))?;
	host.set("bin", bin)?;
	host.set("cwd", env::current_dir().map_err(Error::external)?)?;
	host.set("env", lua.create_function(|_, key: String| Ok(env::var(key).ok()))?)?;
	host.set(
		"which",
		lua.create_function(|_, name: String| {
			Ok(stencil_os::path::which(
				&name,
				&env::var_os("PATH").unwrap_or_default(),
				env::current_dir().ok().as_deref(),
			))
		})?,
	)?;
	host.set(
		"log",
		lua.create_function(|_, text: String| {
			stencil_trace::outln!("{text}");
			Ok(())
		})?,
	)?;
	let start = Instant::now();
	host.set("now", lua.create_function(move |_, ()| Ok(start.elapsed().as_millis() as u64))?)?;
	host.set(
		"sleep",
		lua.create_function(|_, ms: u64| {
			std::thread::sleep(Duration::from_millis(ms));
			Ok(())
		})?,
	)?;
	files(lua, &host)?;
	data(lua, &host)?;
	process::install(lua, &host)?;
	server::install(lua, &host)?;
	let audio = lua.create_table()?;
	// Like takes, include the executable revision when caching native work.
	audio.set("revision", format!("{version:?}"))?;
	crate::dsp::install(lua, &audio)?;
	crate::noise::install(lua, &audio)?;
	crate::partials::install(lua, &audio)?;
	crate::dynamics::install(lua, &audio)?;
	crate::spectrum::install(lua, &audio)?;
	host.set("audio", audio)?;
	Ok(host)
}
