//! The machine the engine runs on (the session daemon's: the shell's host).

use stencil_os::user;

/// Facts about the machine the shells run on, read once per engine.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Host {
	/// `macos`, `windows`, a BSD, `android`, or Linux's `/etc/os-release`
	/// `ID` lowercased (`linux` when unknown).
	pub os:       String,
	/// The host name up to its first dot.
	pub hostname: String,
	/// The name of the user the engine runs as.
	pub user:     String,
}

impl Host {
	/// Reads this machine's facts.
	#[must_use]
	pub fn detect() -> Self {
		Self { os: os_id(), hostname: hostname(), user: user::name().unwrap_or_default() }
	}
}

/// The `os` fact.
fn os_id() -> String {
	let fixed = if cfg!(target_os = "macos") {
		"macos"
	} else if cfg!(target_os = "ios") {
		"ios"
	} else if cfg!(windows) {
		"windows"
	} else if cfg!(target_os = "android") {
		"android"
	} else if cfg!(target_os = "freebsd") {
		"freebsd"
	} else if cfg!(target_os = "openbsd") {
		"openbsd"
	} else if cfg!(target_os = "netbsd") {
		"netbsd"
	} else if cfg!(target_os = "dragonfly") {
		"dragonfly"
	} else {
		""
	};
	if !fixed.is_empty() {
		return fixed.to_owned();
	}
	std::fs::read_to_string("/etc/os-release")
		.ok()
		.and_then(|text| os_release_id(&text))
		.unwrap_or_else(|| String::from("linux"))
}

/// The `ID=` of an `os-release` file, unquoted and lowercased.
fn os_release_id(text: &str) -> Option<String> {
	let id = text.lines().find_map(|line| line.strip_prefix("ID="))?;
	let id = id.trim().trim_matches(['"', '\'']).to_lowercase();
	(!id.is_empty()).then_some(id)
}

/// The host name up to its first dot.
fn hostname() -> String {
	let name = user::host_name().unwrap_or_default();
	name.split('.').next().unwrap_or_default().to_owned()
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn os_release_id_is_unquoted_and_lowercased() {
		let text = "NAME=\"Ubuntu\"\nID=\"Ubuntu\"\nID_LIKE=debian\n";
		assert_eq!(os_release_id(text).as_deref(), Some("ubuntu"));
		assert_eq!(os_release_id("NAME=x\n"), None);
	}

	#[test]
	fn detect_names_this_machine() {
		let host = Host::detect();
		assert!(!host.os.is_empty());
		assert!(!host.hostname.contains('.'));
	}
}
