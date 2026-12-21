//! Direct argv launches for trusted film preparation. Never interpolate a
//! command through a shell. Long-lived helpers belong to the script VM.

use std::{
	collections::BTreeMap,
	io::{Seek, Write},
	path::PathBuf,
	process::{Child, Command, ExitStatus, Stdio},
};

use mlua::{Error, Lua, LuaString, Table, UserData, UserDataMethods};

struct OwnedChild(Child);

impl Drop for OwnedChild {
	fn drop(&mut self) {
		if !matches!(self.0.try_wait(), Ok(Some(_))) {
			let _ = self.0.kill();
			let _ = self.0.wait();
		}
	}
}

fn code(status: ExitStatus) -> i32 {
	status.code().unwrap_or(-1)
}

impl UserData for OwnedChild {
	fn add_methods<M: UserDataMethods<Self>>(methods: &mut M) {
		methods.add_method_mut("status", |_, child, ()| {
			Ok(child.0.try_wait().map_err(Error::external)?.map(code))
		});
		methods.add_method_mut("stop", |_, child, ()| {
			if child.0.try_wait().map_err(Error::external)?.is_none() {
				let _ = child.0.kill();
			}
			Ok(code(child.0.wait().map_err(Error::external)?))
		});
	}
}

type Launch = (Vec<String>, Option<Table>);
fn command((argv, options): &Launch) -> mlua::Result<Command> {
	let (binary, rest) = argv
		.split_first()
		.ok_or_else(|| Error::runtime("expected an argument vector"))?;
	let mut cmd = Command::new(binary);
	cmd.args(rest).stdin(Stdio::null());
	if let Some(opts) = options {
		if let Some(dir) = opts.get::<Option<PathBuf>>("cwd")? {
			cmd.current_dir(dir);
		}
		if opts.get::<bool>("clear")? {
			cmd.env_clear();
		}
		if let Some(vars) = opts.get::<Option<BTreeMap<String, String>>>("env")? {
			cmd.envs(vars);
		}
		if let Some(data) = opts.get::<Option<LuaString>>("stdin")? {
			// With a file both directions can be arbitrarily large without
			// a pipe writer blocking behind the child's stdout.
			let mut input = tempfile::tempfile().map_err(Error::external)?;
			input.write_all(&data.as_bytes()).map_err(Error::external)?;
			input.rewind().map_err(Error::external)?;
			cmd.stdin(input);
		}
	}
	Ok(cmd)
}

fn inherit(opts: &Option<Table>) -> mlua::Result<bool> {
	opts.as_ref().map_or(Ok(false), |t| t.get("inherit"))
}

fn run(lua: &Lua, args: Launch) -> mlua::Result<(LuaString, LuaString, i32)> {
	let mut cmd = command(&args)?;
	if inherit(&args.1)? {
		cmd.stdout(Stdio::inherit()).stderr(Stdio::inherit());
	}
	let result = cmd
		.output()
		.map_err(|e| Error::runtime(format!("{}: {e}", args.0[0])))?;
	if !result.status.success()
		&& args
			.1
			.as_ref()
			.map(|t| t.get::<Option<bool>>("check"))
			.transpose()?
			.flatten()
			!= Some(false)
	{
		return Err(Error::runtime(format!(
			"{} ({}): {}",
			args.0[0],
			result.status,
			String::from_utf8_lossy(&result.stderr).trim_end()
		)));
	}
	Ok((lua.create_string(result.stdout)?, lua.create_string(result.stderr)?, code(result.status)))
}

pub(super) fn install(lua: &Lua, host: &Table) -> mlua::Result<()> {
	host.set("run", lua.create_function(run)?)?;
	host.set(
		"start",
		lua.create_function(|_, args: Launch| {
			let mut cmd = command(&args)?;
			if !inherit(&args.1)? {
				cmd.stdout(Stdio::null()).stderr(Stdio::null());
			}
			cmd.spawn()
				.map(OwnedChild)
				.map_err(|e| Error::runtime(format!("{}: {e}", args.0[0])))
		})?,
	)
}
