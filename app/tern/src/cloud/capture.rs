//! Snapshots a checkout as git objects for the machine.
//!
//! The index and the working tree become two synthetic commits made from
//! trees: `write-tree` on a copy of the index, then on that copy after
//! `add --all` and the included ignored files (`**/.env`). The index commit's
//! parent is HEAD, the working-tree commit's parent the index commit, and
//! `git bundle` packs the latter with everything the remote lacks (or the
//! whole history: no remote, or the thin bundle could not be applied).
//! [`super::apply`] rebuilds HEAD, the index and the working tree from
//! them on the machine. Nothing here touches the user's index, working
//! tree or branches: only loose objects are added, as `git stash create`
//! does. [`Capture::tip`] makes the same two commits from a branch tip's
//! tree alone (a discovery's clean checkout).

use std::{
	fs,
	path::{Path, PathBuf},
	process::Command,
	time::{SystemTime, UNIX_EPOCH},
};

use stencil_git::{GitConfig, GitError, Identity, Repo};

use super::{
	BUNDLE, REF,
	manifest::{Checkout, GitUser, Remote},
};

/// Author and committer of the two synthetic commits.
const AUTHOR: (&str, &str) = ("Tern", "cloud@tern.invalid");

/// A captured checkout: what the machine is told, the repository it came
/// from and the temporary directory holding the working copy of the index
/// and the bundle (removed when dropped).
#[derive(Debug)]
pub struct Capture {
	/// What the machine is told.
	pub checkout: Checkout,
	repo:         Repo,
	dir:          PathBuf,
}

impl Capture {
	/// Snapshots the checkout containing `dir`: `include` are the glob
	/// patterns of ignored files to carry (`**/.env`), `git` the settings
	/// of Tern's git blocks (the git executable; its identity is replaced,
	/// the synthetic commits are Tern's). Fails on a directory outside a
	/// repository, mid-merge, or when git fails. The destination defaults
	/// to `~/<projectname>` and the bundle to [`BUNDLE`]; the window may
	/// replace both before sending.
	pub fn new(dir: &Path, include: &[String], git: GitConfig) -> Result<Self, String> {
		Self::with(dir, git, |repo, temp| snapshot(repo, temp, include))
	}

	/// Snapshots branch `branch` at its tip `commit` in the checkout
	/// containing `dir` as a clean checkout of it: the index and the working
	/// tree are the tip's tree, so nothing uncommitted, nothing past the tip
	/// and no ignored file travels (a discovery's source). The checkout
	/// itself is untouched.
	pub fn tip(dir: &Path, branch: &str, commit: &str, git: GitConfig) -> Result<Self, String> {
		Self::with(dir, git, |repo, _| {
			let tree = git_tree(repo, commit)?;
			let (index, worktree) = synthetic(repo, Some(commit), &tree, &tree)?;
			let (remote, merge) = upstream(repo, Some(branch))?;
			let name = super::project_name(&repo.root);
			Ok(Checkout {
				dir: format!("~/{name}"),
				name,
				bundle: String::from(BUNDLE),
				branch: Some(branch.to_owned()),
				head: Some(commit.to_owned()),
				index,
				worktree,
				remote,
				merge,
				full: false,
				user: user(repo)?,
				environment: None,
			})
		})
	}

	/// Opens the checkout containing `dir` with Tern's identity and makes
	/// the temporary directory, in which `checkout` describes it.
	fn with(
		dir: &Path,
		git: GitConfig,
		checkout: impl FnOnce(&Repo, &Path) -> Result<Checkout, String>,
	) -> Result<Self, String> {
		let config = GitConfig {
			identity: Some(Identity { name: AUTHOR.0.into(), email: AUTHOR.1.into() }),
			..git
		};
		let repo = Repo::open(dir, config).map_err(|e| e.to_string())?;
		let dir = temp_dir()?;
		match checkout(&repo, &dir) {
			Ok(checkout) => Ok(Self { checkout, repo, dir }),
			Err(why) => {
				let _ = fs::remove_dir_all(&dir);
				Err(why)
			},
		}
	}

	/// Writes the bundle carrying the working-tree commit (`cloud.bundle`
	/// in the temporary directory) and returns its path: what the remote
	/// lacks, or the whole history with `full` or without a remote, which
	/// the checkout then says.
	pub fn bundle(&mut self, full: bool) -> Result<PathBuf, String> {
		self.write_bundle(full || self.checkout.remote.is_none(), None)
	}

	/// Carries only objects absent from the environment build's commit.
	/// The caller must have verified that commit exists locally.
	pub fn bundle_against(&mut self, commit: &str) -> Result<PathBuf, String> {
		self.write_bundle(false, Some(commit))
	}

	fn write_bundle(&mut self, full: bool, commit: Option<&str>) -> Result<PathBuf, String> {
		let path = self.dir.join(BUNDLE);
		git(&self.repo, &["update-ref", REF, &self.checkout.worktree], None)?;
		let args = ["bundle", "create"];
		let mut command = self.repo.command(&args).map_err(|e| message(&args, e))?;
		command.arg(&path).arg(REF);
		if let Some(commit) = commit {
			command.arg("--not").arg(commit);
		} else if let (false, Some(remote)) = (full, &self.checkout.remote) {
			command
				.arg("--not")
				.arg(format!("--remotes={}", remote.name));
		}
		let created = run(&self.repo, command, &args, None);
		let deleted = git(&self.repo, &["update-ref", "-d", REF], None);
		created?;
		deleted?;
		self.checkout.full = full;
		Ok(path)
	}
}

impl Drop for Capture {
	fn drop(&mut self) {
		if let Err(error) = fs::remove_dir_all(&self.dir) {
			tracing::debug!(dir = %self.dir.display(), %error, "cannot remove the capture directory");
		}
	}
}

/// A fresh private directory `tern-cloud-<pid>-<nanos>` under the
/// temporary directory.
pub(super) fn temp_dir() -> Result<PathBuf, String> {
	let nanos = SystemTime::now()
		.duration_since(UNIX_EPOCH)
		.map_or_default(|d| d.as_nanos());
	let dir = std::env::temp_dir().join(format!("tern-cloud-{}-{nanos}", std::process::id()));
	stencil_os::fs::private_dirs().create(&dir).map_err(|e| {
		stencil_i18n::tr!(
			"daemon.cloud_capture.create",
			dir = stencil_i18n::Arg::display(&dir.display()),
			e = stencil_i18n::Arg::display(&e),
		)
	})?;
	Ok(dir)
}

/// The checkout of `repo`: HEAD and the branch, the two synthetic commits
/// (through a copy of the index in `dir`), the remote, the upstream and
/// the identity.
fn snapshot(repo: &Repo, dir: &Path, include: &[String]) -> Result<Checkout, String> {
	let head = optional(repo, &["rev-parse", "--verify", "--quiet", "HEAD^{commit}"])?;
	let branch = optional(repo, &["symbolic-ref", "--quiet", "--short", "HEAD"])?;
	let index_tree = git(repo, &["write-tree"], None).map_err(|_| {
		stencil_i18n::tr!(
			"daemon.cloud_capture.finish_abort_merge_first",
			root = stencil_i18n::Arg::display(&repo.root.display()),
		)
	})?;
	let worktree_tree = worktree_tree(repo, dir, include)?;
	let (index, worktree) = synthetic(repo, head.as_deref(), &index_tree, &worktree_tree)?;
	let (remote, merge) = upstream(repo, branch.as_deref())?;
	let user = user(repo)?;
	let name = super::project_name(&repo.root);
	Ok(Checkout {
		dir: format!("~/{name}"),
		name,
		bundle: String::from(BUNDLE),
		branch,
		head,
		index,
		worktree,
		remote,
		merge,
		full: false,
		user,
		environment: None,
	})
}

/// The two synthetic commits: the index's (tree `index_tree`, parent
/// `head`) and the working tree's (tree `worktree_tree`, parent the index's).
fn synthetic(
	repo: &Repo,
	head: Option<&str>,
	index_tree: &str,
	worktree_tree: &str,
) -> Result<(String, String), String> {
	let mut args = vec!["commit-tree", "--no-gpg-sign", index_tree];
	if let Some(head) = head {
		args.extend(["-p", head]);
	}
	args.extend(["-m", "Tern cloud: index"]);
	let index = git(repo, &args, None)?;
	let worktree = git(
		repo,
		&[
			"commit-tree",
			"--no-gpg-sign",
			worktree_tree,
			"-p",
			index.as_str(),
			"-m",
			"Tern cloud: working tree",
		],
		None,
	)?;
	Ok((index, worktree))
}

/// Commit `commit`'s tree.
fn git_tree(repo: &Repo, commit: &str) -> Result<String, String> {
	git(repo, &["rev-parse", "--verify", &format!("{commit}^{{tree}}")], None)
}

/// The git identity set in `repo`, when both name and email are.
fn user(repo: &Repo) -> Result<Option<GitUser>, String> {
	Ok(
		match (
			optional(repo, &["config", "--get", "user.name"])?,
			optional(repo, &["config", "--get", "user.email"])?,
		) {
			(Some(name), Some(email)) => Some(GitUser { name, email }),
			_ => None,
		},
	)
}

/// The tree of the working tree: a copy of the index in `dir` with every
/// change and untracked file added, plus the ignored files matching
/// `include`.
fn worktree_tree(repo: &Repo, dir: &Path, include: &[String]) -> Result<String, String> {
	let index = dir.join("index");
	let real = repo
		.root
		.join(git(repo, &["rev-parse", "--git-path", "index"], None)?);
	match fs::copy(&real, &index) {
		Ok(_) => {},
		// A repository without an index yet (fresh `git init`).
		Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
			fs::write(&index, []).map_err(|e| {
				stencil_i18n::tr!(
					"daemon.cloud_capture.write",
					index = stencil_i18n::Arg::display(&index.display()),
					e = stencil_i18n::Arg::display(&e),
				)
			})?;
		},
		Err(error) => {
			return Err(stencil_i18n::tr!(
				"daemon.cloud_capture.copy_index",
				index = stencil_i18n::Arg::display(&index.display()),
				error = stencil_i18n::Arg::display(&error),
			));
		},
	}
	let staged = |args: &[&str], input: Option<&[u8]>| -> Result<Vec<u8>, String> {
		let mut command = repo.command(args).map_err(|e| message(args, e))?;
		command.env("GIT_INDEX_FILE", &index);
		run(repo, command, args, input)
	};
	staged(&["add", "--all"], None)?;
	if !include.is_empty() {
		let mut args = vec!["ls-files", "-z", "--others", "--ignored", "--exclude-standard", "--"];
		let specs: Vec<String> = include.iter().map(|p| format!(":(glob){p}")).collect();
		args.extend(specs.iter().map(String::as_str));
		let listed = staged(&args, None)?;
		let files: Vec<u8> = listed
			.split(|&b| b == 0)
			.filter(|entry| !entry.is_empty())
			.flat_map(|entry| entry.iter().copied().chain([0]))
			.collect();
		if !files.is_empty() {
			staged(
				&["add", "--force", "--pathspec-from-file=-", "--pathspec-file-nul"],
				Some(&files),
			)?;
		}
	}
	let tree = staged(&["write-tree"], None)?;
	Ok(String::from_utf8_lossy(&tree).trim().to_owned())
}

/// The remote the machine clones and the branch's upstream ref on it: the
/// branch's own remote (not `.`), else `origin`, else the first remote,
/// else none. The upstream travels only with the branch's own remote.
pub(crate) fn upstream(
	repo: &Repo,
	branch: Option<&str>,
) -> Result<(Option<Remote>, Option<String>), String> {
	let url_of = |name: &str| git(repo, &["remote", "get-url", name], None).ok();
	if let Some(branch) = branch
		&& let Some(name) = optional(repo, &["config", "--get", &format!("branch.{branch}.remote")])?
		&& name != "."
		&& let Some(url) = url_of(&name)
	{
		let merge = optional(repo, &["config", "--get", &format!("branch.{branch}.merge")])?;
		return Ok((Some(Remote { name, url }), merge));
	}
	if let Some(url) = url_of("origin") {
		return Ok((Some(Remote { name: String::from("origin"), url }), None));
	}
	let listed = git(repo, &["remote"], None)?;
	if let Some(name) = listed.lines().next().filter(|n| !n.is_empty())
		&& let Some(url) = url_of(name)
	{
		return Ok((Some(Remote { name: name.to_owned(), url }), None));
	}
	Ok((None, None))
}

/// `git <args>` in `repo`: its trimmed output.
fn git(repo: &Repo, args: &[&str], input: Option<&[u8]>) -> Result<String, String> {
	let command = repo.command(args).map_err(|e| message(args, e))?;
	run(repo, command, args, input).map(|out| String::from_utf8_lossy(&out).trim().to_owned())
}

/// `git <args>` in `repo` where exit 1 means "there is none" (a missing
/// ref or setting): its trimmed output, or `None`.
fn optional(repo: &Repo, args: &[&str]) -> Result<Option<String>, String> {
	match repo
		.command(args)
		.and_then(|command| stencil_git::run(command, &repo.config.program, args, None))
	{
		Ok(out) => {
			Ok(Some(String::from_utf8_lossy(&out).trim().to_owned()).filter(|s| !s.is_empty()))
		},
		Err(GitError::Failed { code: Some(1), .. }) => Ok(None),
		Err(error) => Err(message(args, error)),
	}
}

/// Runs `command` (`git <args>` in `repo`) with `input` on its standard
/// input and returns its output.
fn run(
	repo: &Repo,
	command: Command,
	args: &[&str],
	input: Option<&[u8]>,
) -> Result<Vec<u8>, String> {
	stencil_git::run(command, &repo.config.program, args, input).map_err(|e| message(args, e))
}

/// A failed `git <args>` for people: git's own words after the subcommand.
fn message(args: &[&str], error: GitError) -> String {
	match error {
		GitError::Failed { message, .. } => format!("git {}: {message}", args.first().unwrap_or(&"")),
		other => other.to_string(),
	}
}
