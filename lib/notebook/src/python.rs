//! Python interpreters: their types on every target; on process targets
//! (not wasm32 or iOS) discovery on this machine (filesystem only), the
//! default for a folder, and probing one by running it.
//!
//! Discovery looks at virtual environments in the folder and its parents,
//! `$VIRTUAL_ENV`, `$CONDA_PREFIX` and conda's environments, pyenv and
//! uv-managed installs, python.org and Homebrew installs, `python3*` on
//! `PATH` and, on Windows, the `py` launcher. Interpreters are deduplicated
//! by environment (a venv's directory) or canonical executable.

use std::path::PathBuf;
#[cfg(desktop)]
use std::{
	collections::HashSet,
	ffi::OsString,
	fs,
	io::Read,
	path::Path,
	process::{Command, Stdio},
	thread,
	time::{Duration, Instant},
};

use serde::{Deserialize, Serialize};
#[cfg(desktop)]
use stencil_thread::{Builder, Qos};

#[cfg(desktop)]
use crate::kernel::Error;

/// Where an interpreter was found.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Source {
	/// A virtual environment (folder `.venv`/`venv`, `$VIRTUAL_ENV`).
	Venv,
	/// A conda environment.
	Conda,
	/// A pyenv version.
	Pyenv,
	/// A uv-managed Python.
	Uv,
	/// `PATH`, Homebrew, python.org or the system.
	Path,
	/// The Windows `py` launcher.
	Launcher,
	/// Chosen by the user (settings or the session), not discovered.
	Configured,
}

/// A Python interpreter.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Interpreter {
	/// The executable.
	pub path:   PathBuf,
	/// A short name for pickers: `.venv`, `venv (../)`, `conda: base`,
	/// `pyenv 3.12.3`, `uv 3.13.1`, `Homebrew 3.14`, `/usr/bin/python3`.
	pub label:  String,
	/// Where it was found.
	pub source: Source,
}

/// What running an interpreter told.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Probe {
	/// `3.14.7`.
	pub version:        String,
	/// `CPython`, `PyPy`, …
	pub implementation: String,
	/// `sys.executable`.
	pub executable:     PathBuf,
	/// `sys.prefix`.
	pub prefix:         PathBuf,
	/// The virtual or conda environment's name, if any.
	pub env_name:       Option<String>,
}

impl Probe {
	/// `Python 3.14.7 · .venv`.
	pub fn label(&self) -> String {
		crate::kernel::label(&self.implementation, &self.version, self.env_name.as_deref())
	}
}

/// Folder environments looked for in the folder and its parents.
#[cfg(desktop)]
const FOLDER_ENVS: &[&str] = &[".venv", "venv", "env", ".env"];
/// How many parents up folder environments are looked for.
#[cfg(desktop)]
const MAX_DEPTH: usize = 32;
/// How long [`probe`] lets the interpreter run.
#[cfg(desktop)]
const PROBE_TIMEOUT: Duration = Duration::from_secs(15);

/// Prints what [`Probe`] holds as JSON (valid Python 2 too, so old
/// interpreters are reported rather than failing to parse).
#[cfg(desktop)]
const PROBE_SCRIPT: &str = r#"
import json, os, platform, sys
p = sys.prefix
b = getattr(sys, "base_prefix", getattr(sys, "real_prefix", p))
name = None
if p != b:
    name = os.path.basename(p.rstrip(os.sep)) or None
elif os.path.isdir(os.path.join(p, "conda-meta")):
    if os.environ.get("CONDA_PREFIX") == p:
        name = os.environ.get("CONDA_DEFAULT_ENV")
    if not name:
        parent = os.path.basename(os.path.dirname(p.rstrip(os.sep)))
        name = os.path.basename(p.rstrip(os.sep)) if parent == "envs" else "base"
sys.stdout.write(json.dumps({"version": platform.python_version(), "implementation": platform.python_implementation(), "executable": sys.executable, "prefix": p, "env_name": name, "supported": sys.version_info >= (3, 8)}))
"#;

#[derive(Deserialize)]
#[cfg(desktop)]
struct ProbeOutput {
	version:        String,
	implementation: String,
	executable:     PathBuf,
	prefix:         PathBuf,
	env_name:       Option<String>,
	supported:      bool,
}

/// A variable from `env`, or this process's environment when `None`.
#[cfg(desktop)]
fn var(env: Option<&[(String, String)]>, key: &str) -> Option<OsString> {
	let value = match env {
		Some(env) => env
			.iter()
			.rev()
			.find(|(name, _)| {
				if cfg!(windows) {
					name.eq_ignore_ascii_case(key)
				} else {
					name == key
				}
			})
			.map(|(_, value)| OsString::from(value)),
		None => std::env::var_os(key),
	};
	value.filter(|value| !value.is_empty())
}

/// The user's home in `env` ([`stencil_os::user::Env::home`]).
#[cfg(desktop)]
fn home(env: Option<&[(String, String)]>) -> Option<PathBuf> {
	stencil_os::user::Env::new(&|key: &str| var(env, key)).home()
}

/// The interpreter inside an environment directory (venv or conda).
#[cfg(desktop)]
fn env_python(dir: &Path) -> Option<PathBuf> {
	let candidates: &[&str] = if cfg!(windows) {
		&["Scripts\\python.exe", "python.exe"]
	} else {
		&["bin/python", "bin/python3"]
	};
	candidates
		.iter()
		.map(|name| dir.join(name))
		.find(|path| path.is_file())
}

/// Whether `dir` is a virtual or conda environment.
#[cfg(desktop)]
fn is_env(dir: &Path) -> bool {
	dir.join("pyvenv.cfg").is_file() || dir.join("conda-meta").is_dir()
}

/// The environment directory an executable belongs to, if any.
#[cfg(desktop)]
fn env_of(exe: &Path) -> Option<&Path> {
	let parent = exe.parent()?;
	if is_env(parent) {
		return Some(parent);
	}
	let grandparent = parent.parent()?;
	is_env(grandparent).then_some(grandparent)
}

/// Collects interpreters, dropping ones already listed.
#[cfg(desktop)]
struct List {
	seen:  HashSet<PathBuf>,
	items: Vec<Interpreter>,
}

#[cfg(desktop)]
impl List {
	fn new() -> Self {
		Self { seen: HashSet::new(), items: Vec::new() }
	}

	fn add(&mut self, path: PathBuf, label: String, source: Source) {
		let Ok(canonical) = fs::canonicalize(&path) else {
			return;
		};
		let key = env_of(&path)
			.and_then(|dir| fs::canonicalize(dir).ok())
			.unwrap_or(canonical);
		if self.seen.insert(key) {
			self.items.push(Interpreter { path, label, source });
		}
	}
}

/// Folder environments from `dir` up: `(python, label)`.
#[cfg(desktop)]
fn folder_envs(dir: &Path) -> Vec<(PathBuf, String)> {
	let mut found = Vec::new();
	for (depth, ancestor) in dir.ancestors().take(MAX_DEPTH).enumerate() {
		for name in FOLDER_ENVS {
			let env = ancestor.join(name);
			if !is_env(&env) {
				continue;
			}
			if let Some(python) = env_python(&env) {
				let label = if depth == 0 {
					(*name).to_owned()
				} else {
					stencil_i18n::tr!(
						"interpreter.venv_parent",
						name = *name,
						parent = "../".repeat(depth)
					)
				};
				found.push((python, label));
			}
		}
	}
	found
}

#[cfg(desktop)]
fn dir_name(path: &Path) -> String {
	path
		.file_name()
		.map_or_default(|name| name.to_string_lossy().into_owned())
}

/// `conda: name` for an environment directory.
#[cfg(desktop)]
fn conda_label(prefix: &Path, env: Option<&[(String, String)]>) -> String {
	if var(env, "CONDA_PREFIX").is_some_and(|p| Path::new(&p) == prefix)
		&& let Some(name) = var(env, "CONDA_DEFAULT_ENV")
	{
		return stencil_i18n::tr!("interpreter.conda", name = name.display().to_string());
	}
	let parent = prefix.parent().map_or_default(dir_name);
	if parent == "envs" {
		stencil_i18n::tr!("interpreter.conda", name = dir_name(prefix))
	} else {
		stencil_i18n::tr!("interpreter.conda_base").into_owned()
	}
}

/// Conda installations: roots holding `envs/`.
#[cfg(desktop)]
fn conda_roots(env: Option<&[(String, String)]>) -> Vec<PathBuf> {
	let mut roots = Vec::new();
	if let Some(exe) = var(env, "CONDA_EXE") {
		// `<root>/bin/conda` or `<root>\Scripts\conda.exe`.
		if let Some(root) = Path::new(&exe).parent().and_then(Path::parent) {
			roots.push(root.to_path_buf());
		}
	}
	if let Some(root) = var(env, "MAMBA_ROOT_PREFIX") {
		roots.push(PathBuf::from(root));
	}
	if let Some(home) = home(env) {
		for name in [
			"miniconda3",
			"anaconda3",
			"miniforge3",
			"mambaforge",
			"micromamba",
			"opt/miniconda3",
			"opt/anaconda3",
			"opt/miniforge3",
			".conda",
		] {
			roots.push(home.join(name));
		}
	}
	if cfg!(windows) {
		if let Some(local) = var(env, "LOCALAPPDATA") {
			for name in ["miniconda3", "anaconda3", "miniforge3"] {
				roots.push(Path::new(&local).join(name));
			}
		}
		if let Some(data) = var(env, "PROGRAMDATA") {
			for name in ["miniconda3", "anaconda3", "miniforge3"] {
				roots.push(Path::new(&data).join(name));
			}
		}
	} else {
		for root in [
			"/opt/conda",
			"/opt/miniconda3",
			"/opt/anaconda3",
			"/opt/miniforge3",
			"/opt/homebrew/Caskroom/miniconda/base",
			"/opt/homebrew/Caskroom/miniforge/base",
			"/usr/local/Caskroom/miniconda/base",
			"/usr/local/Caskroom/miniforge/base",
		] {
			roots.push(PathBuf::from(root));
		}
	}
	roots.retain(|root| root.is_dir());
	roots
}

#[cfg(desktop)]
fn conda_envs(env: Option<&[(String, String)]>, list: &mut List) {
	let mut prefixes = Vec::new();
	for root in conda_roots(env) {
		prefixes.push(root.clone());
		if let Ok(entries) = fs::read_dir(root.join("envs")) {
			let mut envs: Vec<_> = entries.flatten().map(|entry| entry.path()).collect();
			envs.sort();
			prefixes.extend(envs);
		}
	}
	if let Some(home) = home(env)
		&& let Ok(text) = fs::read_to_string(home.join(".conda").join("environments.txt"))
	{
		prefixes.extend(
			text
				.lines()
				.map(str::trim)
				.filter(|line| !line.is_empty())
				.map(PathBuf::from),
		);
	}
	for prefix in prefixes {
		if !prefix.join("conda-meta").is_dir() {
			continue;
		}
		if let Some(python) = env_python(&prefix) {
			list.add(python, conda_label(&prefix, env), Source::Conda);
		}
	}
}

#[cfg(desktop)]
fn sorted_dirs(dir: &Path) -> Vec<PathBuf> {
	let Ok(entries) = fs::read_dir(dir) else {
		return Vec::new();
	};
	let mut dirs: Vec<_> = entries
		.flatten()
		.map(|entry| entry.path())
		.filter(|path| path.is_dir())
		.collect();
	dirs.sort();
	dirs
}

#[cfg(desktop)]
fn pyenv(env: Option<&[(String, String)]>, list: &mut List) {
	let root = var(env, "PYENV_ROOT")
		.map(PathBuf::from)
		.or_else(|| home(env).map(|h| h.join(".pyenv")));
	let Some(root) = root else {
		return;
	};
	let versions = if cfg!(windows) {
		root.join("pyenv-win").join("versions")
	} else {
		root.join("versions")
	};
	for version in sorted_dirs(&versions) {
		let python = if cfg!(windows) {
			version.join("python.exe")
		} else {
			version.join("bin/python")
		};
		if python.is_file() {
			list.add(
				python,
				stencil_i18n::tr!("interpreter.pyenv", version = dir_name(&version)),
				Source::Pyenv,
			);
		}
	}
}

/// `uv 3.13.1` from an install directory like
/// `cpython-3.13.1-macos-aarch64-none`.
#[cfg(desktop)]
fn uv_label(dir: &Path) -> String {
	let name = dir_name(dir);
	let mut parts = name.split('-');
	let implementation = parts.next().unwrap_or_default();
	let version = parts.next().unwrap_or_default();
	if implementation == "cpython" {
		stencil_i18n::tr!("interpreter.uv", version = version)
	} else {
		stencil_i18n::tr!(
			"interpreter.uv_implementation",
			implementation = implementation,
			version = version
		)
	}
}

#[cfg(desktop)]
fn uv(env: Option<&[(String, String)]>, list: &mut List) {
	let root = var(env, "UV_PYTHON_INSTALL_DIR")
		.map(PathBuf::from)
		.or_else(|| {
			if cfg!(windows) {
				var(env, "APPDATA").map(|data| Path::new(&data).join("uv").join("python"))
			} else {
				var(env, "XDG_DATA_HOME")
					.map(PathBuf::from)
					.or_else(|| home(env).map(|home| home.join(".local").join("share")))
					.map(|data| data.join("uv").join("python"))
			}
		});
	let Some(root) = root else {
		return;
	};
	for install in sorted_dirs(&root) {
		let python = if cfg!(windows) {
			install.join("python.exe")
		} else {
			install.join("bin/python3")
		};
		if !python.is_file() {
			continue;
		}
		// Minor-version aliases link to the full install; label by the target.
		let label = uv_label(&fs::canonicalize(&install).unwrap_or_else(|_| install.clone()));
		list.add(python, label, Source::Uv);
	}
}

/// `3.14` from `.../python@3.14/...` or a `python3.14` file name.
#[cfg(desktop)]
fn version_in(path: &Path) -> Option<String> {
	let text = path.to_string_lossy();
	if let Some(at) = text.find("python@") {
		let version: String = text[at + 7..]
			.chars()
			.take_while(|c| c.is_ascii_digit() || *c == '.')
			.collect();
		if !version.is_empty() {
			return Some(version);
		}
	}
	let name = dir_name(path);
	let version = name.strip_prefix("python")?.trim_end_matches(".exe");
	(!version.is_empty() && version.chars().all(|c| c.is_ascii_digit() || c == '.'))
		.then(|| version.to_owned())
}

/// The uv install directory (`…/uv/python/cpython-3.13.1-…`) holding a
/// canonical executable path.
#[cfg(desktop)]
fn uv_install(canonical: &Path) -> Option<&Path> {
	canonical.ancestors().find(|dir| {
		dir.parent()
			.is_some_and(|parent| parent.ends_with("uv/python"))
	})
}

/// The label and source of an interpreter found on `PATH`.
#[cfg(desktop)]
fn path_label(path: &Path) -> (String, Source) {
	let canonical = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
	if let Some(install) = uv_install(&canonical) {
		return (uv_label(install), Source::Uv);
	}
	(system_label(path, &canonical), Source::Path)
}

#[cfg(desktop)]
fn system_label(path: &Path, canonical: &Path) -> String {
	let text = canonical.to_string_lossy();
	let homebrew = ["/opt/homebrew/", "/usr/local/Cellar/", "/home/linuxbrew/.linuxbrew/"];
	if homebrew.iter().any(|prefix| text.starts_with(prefix)) || text.contains("/Cellar/python") {
		return match version_in(canonical) {
			Some(version) => stencil_i18n::tr!("interpreter.homebrew", version = version),
			None => "Homebrew".to_owned(),
		};
	}
	if text.starts_with("/Library/Frameworks/Python.framework/")
		&& let Some(version) = version_in(canonical)
	{
		return stencil_i18n::tr!("interpreter.python_org", version = version);
	}
	path.display().to_string()
}

/// Whether a file name on `PATH` is a Python interpreter worth listing.
#[cfg(desktop)]
fn is_python_name(name: &str) -> bool {
	if cfg!(windows) {
		let name = name.to_ascii_lowercase();
		return name == "python.exe" || name == "python3.exe";
	}
	if name == "python" || name == "python3" {
		return true;
	}
	name
		.strip_prefix("python3.")
		.is_some_and(|minor| !minor.is_empty() && minor.chars().all(|c| c.is_ascii_digit()))
}

#[cfg(desktop)]
fn path_dirs(env: Option<&[(String, String)]>) -> Vec<PathBuf> {
	var(env, "PATH").map_or_default(|path| std::env::split_paths(&path).collect())
}

#[cfg(desktop)]
fn on_path(env: Option<&[(String, String)]>, list: &mut List) {
	for dir in path_dirs(env) {
		// The Microsoft Store's `python.exe` stubs open the Store instead.
		if dir.ends_with("WindowsApps") {
			continue;
		}
		let Ok(entries) = fs::read_dir(&dir) else {
			continue;
		};
		let mut names: Vec<String> = entries
			.flatten()
			.map(|entry| entry.file_name().to_string_lossy().into_owned())
			.filter(|name| is_python_name(name))
			.collect();
		// `python3` before `python3.14` before `python`: the shortest
		// versioned name labels the interpreter.
		names.sort_by_key(|name| (name == "python", name.len(), name.clone()));
		for name in names {
			let path = dir.join(&name);
			if !path.is_file() {
				continue;
			}
			let (label, source) = match env_of(&path) {
				Some(env_dir) => (dir_name(env_dir), Source::Venv),
				None => path_label(&path),
			};
			list.add(path, label, source);
		}
	}
}

#[cfg(desktop)]
fn installs(env: Option<&[(String, String)]>, list: &mut List) {
	if cfg!(windows) {
		if let Some(local) = var(env, "LOCALAPPDATA") {
			let programs = Path::new(&local).join("Programs").join("Python");
			for install in sorted_dirs(&programs) {
				let python = install.join("python.exe");
				let name = dir_name(&install);
				let Some(digits) = name.strip_prefix("Python") else {
					continue;
				};
				let digits: String = digits.chars().take_while(char::is_ascii_digit).collect();
				if python.is_file() && digits.len() >= 2 {
					let label = stencil_i18n::tr!(
						"interpreter.python_version",
						major = &digits[..1],
						minor = &digits[1..]
					);
					list.add(python, label, Source::Path);
				}
			}
			let launcher = programs.join("Launcher").join("py.exe");
			if launcher.is_file() {
				list.add(
					launcher,
					stencil_i18n::tr!("interpreter.launcher").into_owned(),
					Source::Launcher,
				);
			}
		}
		if let Some(windows) = var(env, "SystemRoot").or_else(|| var(env, "WINDIR")) {
			let launcher = Path::new(&windows).join("py.exe");
			if launcher.is_file() {
				list.add(
					launcher,
					stencil_i18n::tr!("interpreter.launcher").into_owned(),
					Source::Launcher,
				);
			}
		}
	} else {
		for version in sorted_dirs(Path::new("/Library/Frameworks/Python.framework/Versions")) {
			let python = version.join("bin/python3");
			if python.is_file() {
				list.add(
					python,
					stencil_i18n::tr!("interpreter.python_org", version = dir_name(&version)),
					Source::Path,
				);
			}
		}
	}
}

/// Every interpreter found for a notebook in `dir`, most specific first.
///
/// The order: folder environments, `$VIRTUAL_ENV`, `$CONDA_PREFIX`, conda
/// environments, `PATH`, pyenv, uv, python.org installs and the `py`
/// launcher. Reads the filesystem only; runs nothing.
#[cfg(desktop)]
pub fn discover(dir: &Path, env: Option<&[(String, String)]>) -> Vec<Interpreter> {
	let mut list = List::new();
	for (python, label) in folder_envs(dir) {
		list.add(python, label, Source::Venv);
	}
	if let Some(venv) = var(env, "VIRTUAL_ENV").map(PathBuf::from)
		&& let Some(python) = env_python(&venv)
	{
		list.add(python, dir_name(&venv), Source::Venv);
	}
	if let Some(prefix) = var(env, "CONDA_PREFIX").map(PathBuf::from)
		&& let Some(python) = env_python(&prefix)
	{
		let label = conda_label(&prefix, env);
		list.add(python, label, Source::Conda);
	}
	conda_envs(env, &mut list);
	on_path(env, &mut list);
	pyenv(env, &mut list);
	uv(env, &mut list);
	installs(env, &mut list);
	list.items
}

/// The first of `names` that is an executable on `env`'s `PATH`.
#[cfg(desktop)]
fn which(env: Option<&[(String, String)]>, names: &[&str]) -> Option<PathBuf> {
	let path = var(env, "PATH")?;
	names
		.iter()
		.find_map(|name| stencil_os::path::which(name, &path, None))
}

/// The interpreter a notebook in `dir` uses unless one was chosen: a folder
/// environment up the tree, `$VIRTUAL_ENV`, `$CONDA_PREFIX`, then `python3`
/// or `python` on `PATH` (the `py` launcher on Windows).
#[cfg(desktop)]
pub fn default_for(dir: &Path, env: Option<&[(String, String)]>) -> Option<PathBuf> {
	if let Some((python, _)) = folder_envs(dir).into_iter().next() {
		return Some(python);
	}
	for key in ["VIRTUAL_ENV", "CONDA_PREFIX"] {
		if let Some(python) = var(env, key).and_then(|dir| env_python(Path::new(&dir))) {
			return Some(python);
		}
	}
	let names: &[&str] = if cfg!(windows) {
		&["python.exe", "python3.exe", "py.exe"]
	} else {
		&["python3", "python"]
	};
	which(env, names)
}

/// Runs the interpreter to learn its version and environment. Blocks for
/// as long as the interpreter takes to start (call it off the UI thread);
/// fails for interpreters older than 3.8.
#[cfg(desktop)]
pub fn probe(path: &Path, env: Option<&[(String, String)]>) -> Result<Probe, Error> {
	let failed = |message: String| Error::Probe { python: path.to_path_buf(), message };
	let mut command = Command::new(path);
	command
		.args(["-c", PROBE_SCRIPT])
		.stdin(Stdio::null())
		.stdout(Stdio::piped())
		.stderr(Stdio::piped());
	if let Some(env) = env {
		command.env_clear();
		command.envs(env.iter().map(|(key, value)| (key, value)));
	}
	stencil_os::console::windowless(&mut command);
	let mut child = command
		.spawn()
		.map_err(|source| Error::Spawn { python: path.to_path_buf(), source })?;
	let (Some(mut stdout), Some(mut stderr)) = (child.stdout.take(), child.stderr.take()) else {
		let _ = child.kill();
		let _ = child.wait();
		return Err(failed(stencil_i18n::tr!("interpreter.missing_pipes").into_owned()));
	};
	let errors = Builder::new("notebook-probe-stderr", Qos::User).spawn(move || {
		let mut text = String::new();
		let _ = stderr.read_to_string(&mut text);
		text
	});
	let output = Builder::new("notebook-probe-stdout", Qos::User).spawn(move || {
		let mut bytes = Vec::new();
		let _ = stdout.read_to_end(&mut bytes);
		bytes
	});
	let (errors, output) = match (errors, output) {
		(Ok(errors), Ok(output)) => (errors, output),
		(Err(error), _) | (_, Err(error)) => {
			let _ = child.kill();
			let _ = child.wait();
			return Err(failed(stencil_i18n::tr!(
				"interpreter.unreadable",
				error = error.to_string()
			)));
		},
	};
	let deadline = Instant::now() + PROBE_TIMEOUT;
	let status = loop {
		match child.try_wait() {
			Ok(Some(status)) => break status,
			Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(10)),
			Ok(None) => {
				let _ = child.kill();
				let _ = child.wait();
				return Err(failed(stencil_i18n::tr!(
					"interpreter.timeout",
					seconds = PROBE_TIMEOUT.as_secs()
				)));
			},
			Err(error) => return Err(failed(error.to_string())),
		}
	};
	let bytes = output.join().unwrap_or_default();
	let errors = errors.join().unwrap_or_default();
	if !status.success() {
		let errors = errors.trim();
		if errors.is_empty() {
			return Err(failed(stencil_i18n::tr!("interpreter.exited", status = status.to_string())));
		}
		// The last lines say what went wrong (a traceback's exception).
		let lines: Vec<&str> = errors.lines().collect();
		return Err(failed(lines[lines.len().saturating_sub(3)..].join("\n")));
	}
	let probe: ProbeOutput = serde_json::from_slice(&bytes).map_err(|error| {
		failed(stencil_i18n::tr!("interpreter.unexpected_output", error = error.to_string()))
	})?;
	if !probe.supported {
		return Err(failed(format!(
			"{} {} is too old: notebooks need Python 3.8 or newer",
			probe.implementation, probe.version
		)));
	}
	Ok(Probe {
		version:        probe.version,
		implementation: probe.implementation,
		executable:     probe.executable,
		prefix:         probe.prefix,
		env_name:       probe.env_name,
	})
}

#[cfg(test)]
#[cfg(desktop)]
mod tests {
	use super::*;

	fn fake_env(dir: &Path) -> PathBuf {
		fs::create_dir_all(dir).unwrap();
		fs::write(dir.join("pyvenv.cfg"), "home = /usr/bin\n").unwrap();
		let python = if cfg!(windows) {
			dir.join("Scripts\\python.exe")
		} else {
			dir.join("bin/python")
		};
		fs::create_dir_all(python.parent().unwrap()).unwrap();
		fs::write(&python, "").unwrap();
		python
	}

	#[test]
	fn folder_envs_are_found_up_the_tree_and_labelled_by_distance() {
		let root = tempfile::tempdir().unwrap();
		let project = root.path().join("project");
		let notebooks = project.join("notebooks");
		fs::create_dir_all(&notebooks).unwrap();
		let near = fake_env(&notebooks.join(".venv"));
		let far = fake_env(&project.join("venv"));
		let env = [("PATH".to_owned(), String::new())];

		let found = discover(&notebooks, Some(&env));
		let labels: Vec<_> = found.iter().map(|i| (i.label.as_str(), i.source)).collect();
		assert_eq!(&labels[..2], &[(".venv", Source::Venv), ("venv (../)", Source::Venv)]);
		assert_eq!(found[0].path, near);
		assert_eq!(found[1].path, far);
		assert_eq!(default_for(&notebooks, Some(&env)), Some(near));
		assert_eq!(default_for(&project, Some(&env)), Some(far));
	}

	#[test]
	fn an_env_reached_twice_is_listed_once() {
		let root = tempfile::tempdir().unwrap();
		let python = fake_env(&root.path().join(".venv"));
		let bin = python.parent().unwrap().to_string_lossy().into_owned();
		let env = [
			("VIRTUAL_ENV".to_owned(), root.path().join(".venv").to_string_lossy().into_owned()),
			("PATH".to_owned(), bin),
		];
		let found = discover(root.path(), Some(&env));
		assert_eq!(found.iter().filter(|i| i.source == Source::Venv).count(), 1);
		assert_eq!(found[0].label, ".venv");
	}

	#[test]
	fn labels_name_where_an_interpreter_comes_from() {
		assert_eq!(uv_label(Path::new("/u/cpython-3.13.1-macos-aarch64-none")), "uv 3.13.1");
		assert_eq!(uv_label(Path::new("/u/pypy-3.10.14-linux-x86_64-gnu")), "uv pypy 3.10.14");
		assert_eq!(
			version_in(Path::new("/opt/homebrew/Cellar/python@3.14/3.14.7/bin/python3.14")).as_deref(),
			Some("3.14")
		);
		assert_eq!(version_in(Path::new("/usr/bin/python3.12")).as_deref(), Some("3.12"));
		assert!(!is_python_name("python3-config"));
		assert!(!is_python_name("python3.12-config"));
	}
}
