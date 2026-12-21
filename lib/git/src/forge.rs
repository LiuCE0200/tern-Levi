//! The code host behind a repository: which github.com repository a remote
//! names, and the GitHub token API calls authenticate with.

/// `(owner, repo)` of a github.com remote URL: `https://github.com/o/r.git`,
/// `ssh://git@github.com/o/r`, scp-style `git@github.com:o/r.git`; `None`
/// for other hosts or malformed paths.
pub fn github_repo(url: &str) -> Option<(String, String)> {
	let url = url.trim();
	let (authority, path) = match url.split_once("://") {
		Some((_, rest)) => rest.split_once('/')?,
		None => url.split_once(':')?,
	};
	let host = authority
		.rsplit_once('@')
		.map_or(authority, |(_, host)| host);
	let host = host.split_once(':').map_or(host, |(host, _)| host);
	if !["github.com", "www.github.com", "ssh.github.com"]
		.iter()
		.any(|known| host.eq_ignore_ascii_case(known))
	{
		return None;
	}
	let path = path.trim_matches('/');
	let path = path.strip_suffix(".git").unwrap_or(path);
	let (owner, repo) = path.split_once('/')?;
	let valid = |part: &str| !part.is_empty() && !part.contains(['/', '?', '#', ' ']);
	(valid(owner) && valid(repo)).then(|| (owner.to_owned(), repo.to_owned()))
}

/// The GitHub token API calls send: `GITHUB_TOKEN` or `GH_TOKEN` when set,
/// else what `gh auth token` prints (desktop only; asked at most every few
/// minutes). Starts a process: call it off the UI thread.
pub fn github_token() -> Option<String> {
	["GITHUB_TOKEN", "GH_TOKEN"]
		.iter()
		.filter_map(|name| std::env::var(name).ok())
		.map(|token| token.trim().to_owned())
		.find(|token| !token.is_empty())
		.or_else(gh_token)
}

/// `gh auth token` for github.com, remembered for [`GH_TTL`] (signing in or
/// out shows within it).
#[cfg(desktop)]
fn gh_token() -> Option<String> {
	use std::time::Instant;

	use parking_lot::Mutex;

	/// The last answer and when it was asked.
	static LAST: Mutex<Option<(Instant, Option<String>)>> = Mutex::new(None);
	let mut last = LAST.lock();
	if let Some((asked, token)) = &*last
		&& asked.elapsed() < GH_TTL
	{
		return token.clone();
	}
	let token = ask_gh();
	*last = Some((Instant::now(), token.clone()));
	token
}

/// Off desktop there is no `gh` to ask.
#[cfg(not(desktop))]
const fn gh_token() -> Option<String> {
	None
}

/// How long a `gh auth token` answer stands.
#[cfg(desktop)]
const GH_TTL: std::time::Duration = std::time::Duration::from_secs(300);

/// Runs `gh auth token --hostname github.com`; `None` when `gh` is missing,
/// signed out or fails.
#[cfg(desktop)]
fn ask_gh() -> Option<String> {
	use std::process::{Command, Stdio};

	const ARGS: [&str; 4] = ["auth", "token", "--hostname", "github.com"];
	let mut command = Command::new("gh");
	stencil_vcs::git::program::with_login_path(&mut command);
	stencil_os::console::windowless(&mut command)
		.args(ARGS)
		.env("GH_PROMPT_DISABLED", "1")
		.env("GH_NO_UPDATE_NOTIFIER", "1")
		.stdin(Stdio::null());
	match crate::run(command, "gh", &ARGS, None) {
		Ok(out) => {
			let token = String::from_utf8_lossy(&out).trim().to_owned();
			(!token.is_empty()).then_some(token)
		},
		Err(error) => {
			tracing::debug!(%error, "no token from gh");
			None
		},
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	/// An owned `(owner, repo)`.
	fn pair(owner: &str, repo: &str) -> (String, String) {
		(owner.to_owned(), repo.to_owned())
	}

	#[test]
	fn github_repo_parses_https_ssh_and_scp_remotes() {
		assert_eq!(
			github_repo("https://github.com/rust-lang/rust.git"),
			Some(pair("rust-lang", "rust"))
		);
		assert_eq!(github_repo("https://user:tok@github.com/o/r/"), Some(pair("o", "r")));
		assert_eq!(github_repo("git@github.com:o/r.git"), Some(pair("o", "r")));
		assert_eq!(github_repo("ssh://git@github.com/o/r"), Some(pair("o", "r")));
		assert_eq!(github_repo("ssh://git@ssh.github.com:443/o/r.git"), Some(pair("o", "r")));
		assert_eq!(github_repo(" GitHub.com:o/r "), Some(pair("o", "r")));
		assert_eq!(github_repo("https://gitlab.com/o/r.git"), None);
		assert_eq!(github_repo("git@bitbucket.org:o/r.git"), None);
		assert_eq!(github_repo("https://github.com/o"), None);
		assert_eq!(github_repo("https://github.com/o/r/tree/main"), None);
		assert_eq!(github_repo("/local/path/repo"), None);
	}
}
