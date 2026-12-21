//! The GitHub token Send to cloud sends.
//!
//! What the user's own tools hold, in a pane's environment
//! ([`stencil_login::env`]): `gh auth token` first, else what git's credential
//! helper stores for `https://github.com` (`git credential fill`, prompts
//! off). On the machine, `tern cloud apply` signs `gh` in with it and
//! points git's credential helper at `gh`, so private remotes clone and
//! push there as here.

use std::time::{Duration, Instant};

use stencil_login::env;
use stencil_os::{
	bounded::{self, Bounded},
	console,
};

/// How long `gh` or the credential helper gets to answer.
const TIMEOUT: Duration = Duration::from_secs(10);
/// The most output either may write: a token is well under a kilobyte.
const LIMIT: usize = 64 * 1024;

/// The token for `github.com`, from `gh` or git's credential helper; `None`
/// when neither has one.
pub fn token() -> Option<String> {
	gh().or_else(credential)
}

/// `gh auth token --hostname github.com`: its trimmed output when it has a
/// token.
fn gh() -> Option<String> {
	let args = ["auth", "token", "--hostname", "github.com"];
	let output = env::command("gh", &args)
		.ok_or(Bounded::NotFound)
		.and_then(|mut command| {
			console::windowless(&mut command);
			bounded::output(command, None, Instant::now() + TIMEOUT, LIMIT)
		});
	match output {
		Ok(out) => Some(String::from_utf8_lossy(&out).trim().to_owned()).filter(|t| !t.is_empty()),
		Err(Bounded::NotFound) => {
			tracing::debug!("gh is not installed");
			None
		},
		Err(Bounded::Failed(why)) => {
			tracing::debug!(why = %why, "gh has no GitHub token");
			None
		},
	}
}

/// `git credential fill` for `https://github.com`: the `password=` line
/// when a helper has one stored.
fn credential() -> Option<String> {
	let args = ["credential", "fill"];
	let input = b"protocol=https\nhost=github.com\n\n";
	let output = env::command("git", &args)
		.ok_or(Bounded::NotFound)
		.and_then(|mut command| {
			console::windowless(&mut command)
				.env("GIT_TERMINAL_PROMPT", "0")
				.env("GCM_INTERACTIVE", "never");
			bounded::output(command, Some(input), Instant::now() + TIMEOUT, LIMIT)
		});
	match output {
		Ok(out) => password(&String::from_utf8_lossy(&out)),
		Err(Bounded::NotFound) => {
			tracing::debug!("git is not installed");
			None
		},
		Err(Bounded::Failed(why)) => {
			tracing::debug!(why = %why, "git's credential helper has no GitHub token");
			None
		},
	}
}

/// The `password=` value of a credential helper's answer.
fn password(answer: &str) -> Option<String> {
	answer
		.lines()
		.find_map(|line| line.strip_prefix("password="))
		.map(str::trim)
		.filter(|p| !p.is_empty())
		.map(str::to_owned)
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn the_password_line_is_the_token() {
		let answer = "protocol=https\nhost=github.com\nusername=ada\npassword=gho_abc123\n";
		assert_eq!(password(answer).as_deref(), Some("gho_abc123"));
		assert_eq!(password("protocol=https\nhost=github.com\n"), None);
		assert_eq!(password("password=\n"), None);
	}
}
