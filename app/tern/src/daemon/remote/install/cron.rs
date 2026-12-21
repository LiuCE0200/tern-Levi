//! Starting the macOS user agent before any login. launchd starts the system's
//! cron when users have crontabs; cron runs their `@reboot` commands in their
//! own bootstrap domains.

use std::{
	fs::Permissions,
	io::{self, Write as _},
	os::unix::fs::PermissionsExt as _,
	process::{Command, Stdio},
};

use tempfile::{NamedTempFile, TempPath};

use super::LAUNCHD_LABEL;

/// macOS `crontab -e` gives its editor one file to edit in place. Put the job
/// before any `SHELL` or other overrides. Neither listing the old table nor
/// replacing it is our job.
const EDITOR: &str = r#"#!/bin/sh
set -u
if /usr/bin/grep -Fqx -e "$TERN_BOOT_ENTRY" "$1"; then
	exit 0
else
	[ "$?" -eq 1 ] || exit 1
fi
/bin/ed -s "$1" <<EOF
0a
$TERN_BOOT_ENTRY
.
w
q
EOF
"#;

/// Starts the installed agent, not a second listener. A removed plist makes the
/// job inert.
fn entry(label: &str) -> String {
	format!(
		"@reboot domain=user/$(/usr/bin/id -u); plist=\"$HOME/Library/LaunchAgents/{label}.plist\"; \
		 [ ! -f \"$plist\" ] || /bin/launchctl print \"$domain/{label}\" >/dev/null 2>&1 || exec \
		 /bin/launchctl bootstrap \"$domain\" \"$plist\""
	)
}

/// A private executable for the duration of `crontab -e`; it takes no shell
/// command in `VISUAL`.
fn editor() -> io::Result<TempPath> {
	let mut file = NamedTempFile::new()?;
	file.write_all(EDITOR.as_bytes())?;
	file
		.as_file()
		.set_permissions(Permissions::from_mode(0o700))?;
	Ok(file.into_temp_path())
}

/// Adds the background agent to this user's boot jobs without editing the cron
/// spool or using sudo.
///
/// # Errors
/// The user's crontab is disallowed, the edit failed, or the installed table
/// does not contain the job.
pub(super) fn register() -> io::Result<()> {
	let entry = entry(LAUNCHD_LABEL);
	let editor = editor()?;
	// crontab asks about retrying syntax errors. Its editor reads its own
	// commands, not this pipe.
	let (input, mut reply) = io::pipe()?;
	reply.write_all(b"n\n")?;
	drop(reply);
	let edited = Command::new("/usr/bin/crontab")
		.arg("-e")
		.env("VISUAL", editor.as_os_str())
		.env("TERN_BOOT_ENTRY", &entry)
		.env("LC_ALL", "C")
		.stdin(input)
		.output()?;
	if edited.status.success() {
		// Apple's -e can exit successfully even when it could not install the
		// edited file.
		let listing = Command::new("/usr/bin/crontab")
			.arg("-l")
			.stdin(Stdio::null())
			.output()?;
		if listing.status.success()
			&& listing
				.stdout
				.split(|&b| b == b'\n')
				.any(|line| line == entry.as_bytes())
		{
			return Ok(());
		}
		if !listing.status.success() {
			return Err(io::Error::other(format!(
				"crontab -l: {}",
				String::from_utf8_lossy(&listing.stderr).trim()
			)));
		}
	}
	Err(io::Error::other(format!(
		"the boot job was not installed by crontab -e ({}): {}",
		edited.status,
		String::from_utf8_lossy(&edited.stderr).trim(),
	)))
}

#[cfg(test)]
mod tests {
	use std::{
		fs,
		os::unix::fs::MetadataExt as _,
		thread,
		time::{Duration, Instant},
	};

	use super::*;

	#[test]
	fn the_boot_command_loads_the_users_agent_without_a_gui_and_leaves_it_loaded() {
		let home = tempfile::tempdir().unwrap();
		let name = home.path().file_name().unwrap().to_str().unwrap();
		let label = format!("so.stencil.test.boot{name}");
		let job = format!("user/{}/{label}", stencil_os::user::uid());
		let agents = home.path().join("Library/LaunchAgents");
		fs::create_dir_all(&agents).unwrap();
		let marker = home.path().join("started");
		let marker_path = marker.to_string_lossy();
		let path = stencil_xml::value(&marker_path, stencil_xml::Escape::Text);
		fs::write(
			agents.join(format!("{label}.plist")),
			format!(
				"<plist version=\"1.0\"><dict><key>Label</key><string>{label}</\
				 string><key>LimitLoadToSessionType</key><string>Background</\
				 string><key>ProgramArguments</key><array><string>/usr/bin/touch</\
				 string><string>{path}</string></array><key>RunAtLoad</key><true/></dict></plist>"
			),
		)
		.unwrap();

		struct Unload(String);
		impl Drop for Unload {
			fn drop(&mut self) {
				let _ = Command::new("/bin/launchctl")
					.args(["bootout", &self.0])
					.output();
			}
		}
		let _unload = Unload(job);
		let line = entry(&label);
		let boot = || {
			Command::new("/bin/sh")
				.args(["-c", line.strip_prefix("@reboot ").unwrap()])
				.env("HOME", home.path())
				.output()
				.unwrap()
		};
		let first = boot();
		assert!(first.status.success(), "{}", String::from_utf8_lossy(&first.stderr));
		let deadline = Instant::now() + Duration::from_secs(5);
		while !marker.exists() {
			assert!(Instant::now() < deadline, "the user agent never ran");
			thread::sleep(Duration::from_millis(20));
		}
		// Reboot registration can run again if cron restarts. A second bootstrap
		// of the loaded job would fail; the command must recognize the existing
		// background job.
		let second = boot();
		assert!(second.status.success(), "{}", String::from_utf8_lossy(&second.stderr));
	}

	#[test]
	fn boot_registration_keeps_other_jobs_and_edits_the_same_inode_only_once() {
		let dir = tempfile::tempdir().unwrap();
		let editor = editor().unwrap();
		let table = dir.path().join("user table");
		let entry = entry(LAUNCHD_LABEL);
		for original in ["", "# keep\nSHELL=/bin/zsh\n@reboot /usr/local/bin/sync\n0 2 * * * task\n"]
		{
			fs::write(&table, original).unwrap();
			let inode = fs::metadata(&table).unwrap().ino();
			for _ in 0..2 {
				let status = Command::new(editor.as_os_str())
					.arg(&table)
					.env("TERN_BOOT_ENTRY", &entry)
					.status()
					.unwrap();
				assert!(status.success());
			}
			assert_eq!(fs::read_to_string(&table).unwrap(), format!("{entry}\n{original}"));
			assert_eq!(
				fs::metadata(&table).unwrap().ino(),
				inode,
				"crontab -e rejects a replacement inode"
			);
		}
	}
}
