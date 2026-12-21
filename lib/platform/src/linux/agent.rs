//! Linux login agents ([`crate::agent`]): XDG autostart entries,
//! `$XDG_CONFIG_HOME/autostart/<label>.desktop`, which the desktop runs at
//! each login. Desktop settings apps turn one off by writing `Hidden=true`
//! or `X-GNOME-Autostart-enabled=false` into it.

use std::{
	fs, io,
	path::{Path, PathBuf},
};

use stencil_os::user::Env;

use super::associations::quoted;
use crate::{Agent, AgentError, app_identity};

/// `agent`'s autostart entry file.
fn entry_path(agent: &Agent) -> Result<PathBuf, AgentError> {
	let dir = Env::current()
		.config_home()
		.ok_or(AgentError::Unavailable)?;
	Ok(dir
		.join("autostart")
		.join(format!("{}.desktop", agent.label(&app_identity().id))))
}

/// The autostart entry named `name` running `exe` with `args`.
fn entry(name: &str, exe: &str, args: &[&str]) -> String {
	let mut exec = quoted(exe);
	for arg in args {
		exec.push(' ');
		exec.push_str(&quoted(arg));
	}
	// Kept short of a line: rustfmt's `format_strings` rewraps a longer
	// literal and can split a `\n` into `\` + `n`, which wrote [`MALFORMED`].
	format!("[Desktop Entry]\nType=Application\nName={name}\nExec={exec}\n{LAST_LINES}")
}

/// What builds from October to November 2026 wrote in place of [`entry`]'s
/// last two lines: `NoDisplay=true\` and a stray
/// `nX-GNOME-Autostart-enabled=true`.
const MALFORMED: &str = "NoDisplay=true\\\n\t\t nX-GNOME-Autostart-enabled=true\n";

/// [`entry`]'s last two lines, which [`repair`] puts in place of [`MALFORMED`].
const LAST_LINES: &str = "NoDisplay=true\nX-GNOME-Autostart-enabled=true\n";

/// Whether autostart entry `text` is turned off (`Hidden=true` or
/// `X-GNOME-Autostart-enabled=false` in its `[Desktop Entry]` group).
fn turned_off(text: &str) -> bool {
	let mut in_entry = false;
	for line in text.lines().map(str::trim) {
		if line.starts_with('[') {
			in_entry = line == "[Desktop Entry]";
			continue;
		}
		let Some((key, value)) = line.split_once('=') else {
			continue;
		};
		let (key, value) = (key.trim(), value.trim());
		if in_entry
			&& ((key == "Hidden" && value == "true")
				|| (key == "X-GNOME-Autostart-enabled" && value == "false"))
		{
			return true;
		}
	}
	false
}

/// `error` doing `what` to `path`, logged.
fn failed(what: &str, path: &Path, error: &io::Error) -> AgentError {
	let message = format!("cannot {what} {}: {error}", path.display());
	tracing::warn!("{message}");
	AgentError::Failed(message)
}

/// Replaces the entry at `path` with `text` through a temporary file.
fn save(path: &Path, text: &str) -> Result<(), AgentError> {
	let temporary = path.with_extension("desktop.tmp");
	fs::write(&temporary, text).map_err(|error| failed("write", &temporary, &error))?;
	fs::rename(&temporary, path).map_err(|error| {
		let _ = fs::remove_file(&temporary);
		failed("write", path, &error)
	})
}

/// See [`crate::register_login_agent`].
pub fn register(agent: &Agent) -> Result<(), AgentError> {
	let path = entry_path(agent)?;
	let exe = std::env::current_exe()
		.and_then(fs::canonicalize)
		.map_err(|error| AgentError::Failed(format!("no executable path: {error}")))?;
	let text = entry(&app_identity().name, &exe.to_string_lossy(), agent.args);
	if let Some(dir) = path.parent() {
		fs::create_dir_all(dir).map_err(|error| failed("create", dir, &error))?;
	}
	save(&path, &text)?;
	tracing::info!(path = %path.display(), "autostart entry written");
	Ok(())
}

/// See [`crate::unregister_login_agent`].
pub fn unregister(agent: &Agent) -> Result<(), AgentError> {
	let path = entry_path(agent)?;
	match fs::remove_file(&path) {
		Ok(()) => {
			tracing::info!(path = %path.display(), "autostart entry removed");
			Ok(())
		},
		Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
		Err(error) => Err(failed("remove", &path, &error)),
	}
}

/// See [`crate::repair_login_agent`].
pub fn repair(agent: &Agent) -> Result<bool, AgentError> {
	let path = entry_path(agent)?;
	let text = match fs::read_to_string(&path) {
		Ok(text) => text,
		Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
		Err(error) => return Err(failed("read", &path, &error)),
	};
	if !text.contains(MALFORMED) || turned_off(&text) {
		return Ok(false);
	}
	save(&path, &text.replace(MALFORMED, LAST_LINES))?;
	tracing::info!(path = %path.display(), "malformed autostart entry repaired");
	Ok(true)
}

/// See [`crate::login_agent_registered`].
pub fn registered(agent: &Agent) -> Result<bool, AgentError> {
	let path = entry_path(agent)?;
	match fs::read_to_string(&path) {
		Ok(text) => Ok(!turned_off(&text)),
		Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
		Err(error) => Err(failed("read", &path, &error)),
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn entries_quote_the_executable_and_arguments() {
		assert_eq!(
			entry("Example", "/opt/my app/example", &["daemon", "--login"]),
			"[Desktop Entry]\nType=Application\nName=Example\nExec=\"/opt/my app/example\" \
			 \"daemon\" \"--login\"\nNoDisplay=true\nX-GNOME-Autostart-enabled=true\n"
		);
	}

	#[test]
	fn entries_turned_off_by_desktop_settings() {
		let on = entry("Example", "/bin/example", &[]);
		assert!(!turned_off(&on));
		assert!(turned_off(&format!("{on}Hidden=true\n")));
		assert!(turned_off(&on.replace("enabled=true", "enabled=false")));
		assert!(!turned_off(&format!("{on}[Desktop Action x]\nHidden=true\n")));
	}

	#[test]
	fn malformed_entries_repair_to_what_is_written_now() {
		let now = entry("Example", "/bin/example", &[]);
		assert!(now.ends_with(LAST_LINES));
		let malformed = now.replace(LAST_LINES, MALFORMED);
		assert!(!turned_off(&malformed));
		assert_eq!(malformed.replace(MALFORMED, LAST_LINES), now);
	}
}
