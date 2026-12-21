use std::{fs, process::Command};

use super::*;
use crate::testing::Fixture;

/// The fact `out` holds.
fn fact(out: Out) -> CoreFact {
	match out {
		Out::Core(fact) => fact,
		other => panic!("not a core fact: {other:?}"),
	}
}

fn dir_of(fx: &Fixture) -> Dir {
	match fact(fx.compute(&DIR)) {
		CoreFact::Dir(dir) => dir,
		other => panic!("{other:?}"),
	}
}

fn vcs_of(fx: &Fixture) -> Option<Vcs> {
	match fact(fx.compute(&VCS)) {
		CoreFact::Vcs(vcs) => vcs,
		other => panic!("{other:?}"),
	}
}

#[test]
fn posix_home_abbreviates_on_any_host() {
	assert!(rooted(Path::new("/home/yuto")));
	assert!(!rooted(Path::new("home/yuto")));
	let dir = dir(Path::new("/home/yuto/src"), Some(Path::new("/home/yuto")));
	assert_eq!(dir.root, "~");
	assert_eq!(dir.parts, vec![String::from("src")]);
}

/// A temporary home directory, spelled as the OS resolves it (macOS's
/// `/var` is a link to `/private/var`).
fn home() -> (tempfile::TempDir, PathBuf) {
	let dir = tempfile::tempdir().expect("tempdir");
	let path = fs::canonicalize(dir.path()).expect("canonicalize");
	(dir, path)
}

fn env_with_home(home: &Path) -> Vec<(&'static str, String)> {
	vec![
		("HOME", home.to_string_lossy().into_owned()),
		("PATH", std::env::var("PATH").unwrap_or_default()),
	]
}

fn fixture(cwd: &Path, env: &[(&'static str, String)]) -> Fixture {
	let env: Vec<(&str, &str)> = env.iter().map(|(k, v)| (*k, v.as_str())).collect();
	Fixture::new(cwd, &env)
}

/// Runs git in `dir`; false when git is missing.
fn git(dir: &Path, args: &[&str]) -> bool {
	let out = Command::new("git")
		.args([
			"-c",
			"user.name=T",
			"-c",
			"user.email=t@t",
			"-c",
			"commit.gpgsign=false",
			"-c",
			"tag.gpgsign=false",
		])
		.args(args)
		.current_dir(dir)
		.env("GIT_CONFIG_NOSYSTEM", "1")
		.env("HOME", dir)
		.output();
	match out {
		Ok(out) => {
			assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
			true
		},
		Err(_) => false,
	}
}

fn has_git() -> bool {
	Command::new("git")
		.arg("--version")
		.output()
		.is_ok_and(|o| o.status.success())
}

#[test]
fn dir_under_home_starts_at_tilde_with_anchors() {
	let (_tmp, home) = home();
	let cwd = home.join("proj/sub");
	fs::create_dir_all(&cwd).expect("mkdir");
	fs::write(home.join("proj/Cargo.toml"), "").expect("write");
	let dir = dir_of(&fixture(&cwd, &env_with_home(&home)));
	assert_eq!(dir.root, "~");
	assert_eq!(dir.parts, ["proj", "sub"]);
	assert_eq!(dir.anchors, [0]);
	assert_eq!(dir.repo, None);
	assert!(dir.writable);
	assert!(dir.short.is_empty());
	let at_home = dir_of(&fixture(&home, &env_with_home(&home)));
	assert_eq!(at_home.root, "~");
	assert!(at_home.parts.is_empty());
}

#[cfg(unix)]
#[test]
fn dir_outside_home_starts_at_the_root() {
	let (_tmp, base) = home();
	let elsewhere = tempfile::tempdir().expect("tempdir");
	let dir = dir_of(&fixture(&base, &env_with_home(elsewhere.path())));
	assert_eq!(dir.root, "/");
	let expected: Vec<String> = base
		.iter()
		.skip(1)
		.map(|p| p.to_string_lossy().into_owned())
		.collect();
	assert_eq!(dir.parts, expected);
	assert_eq!(dir.sep, "/");
}

#[cfg(windows)]
#[test]
fn a_remote_posix_dir_keeps_its_slashes_on_windows() {
	let dir = super::dir(Path::new("/home/user/src"), Some(Path::new(r"C:\Users\me")));
	assert_eq!(dir.root, "/");
	assert_eq!(dir.parts, ["home", "user", "src"]);
	assert_eq!(dir.sep, "/");
}

#[test]
fn long_dirs_get_unique_prefixes() {
	let (_tmp, home) = home();
	let one = home.join("projects_with_a_long_name_one");
	fs::create_dir_all(home.join("projects_with_a_long_name_two")).expect("mkdir");
	let cwd = one
		.join("inner_directory_name_that_is_quite_long")
		.join(".hidden_and_also_long")
		.join("x");
	fs::create_dir_all(&cwd).expect("mkdir");
	let dir = dir_of(&fixture(&cwd, &env_with_home(&home)));
	assert_eq!(dir.short, ["projects_with_a_long_name_o", "i", ".h", "x"]);
	// Cached until a directory on the way changes.
	fs::create_dir(one.join("inner_other")).expect("mkdir");
	let dir = dir_of(&fixture(&cwd, &env_with_home(&home)));
	assert_eq!(dir.short, ["projects_with_a_long_name_o", "inner_d", ".h", "x"]);
}

#[cfg(unix)]
#[test]
fn read_only_dirs_are_not_writable() {
	use std::os::unix::fs::PermissionsExt;
	if stencil_os::user::is_root() {
		return;
	}
	let (_tmp, home) = home();
	let cwd = home.join("ro");
	fs::create_dir(&cwd).expect("mkdir");
	fs::set_permissions(&cwd, fs::Permissions::from_mode(0o555)).expect("chmod");
	let dir = dir_of(&fixture(&cwd, &env_with_home(&home)));
	fs::set_permissions(&cwd, fs::Permissions::from_mode(0o755)).expect("chmod");
	assert!(!dir.writable);
}

#[test]
fn vcs_reports_a_work_tree() {
	if !has_git() {
		return;
	}
	let (_tmp, home) = home();
	let repo = home.join("repo");
	fs::create_dir(&repo).expect("mkdir");
	assert!(git(&repo, &["init", "-q", "-b", "main"]));
	let fx = fixture(&repo, &env_with_home(&home));
	let fresh = vcs_of(&fx).expect("a work tree");
	assert_eq!((fresh.branch.as_str(), fresh.commit.as_str()), ("main", ""));

	fs::write(repo.join("kept"), "1").expect("write");
	fs::write(repo.join("gone"), "1").expect("write");
	git(&repo, &["add", "."]);
	git(&repo, &["commit", "-q", "-m", "WIP: first"]);
	fs::write(repo.join("kept"), "2").expect("write");
	git(&repo, &["rm", "-q", "gone"]);
	fs::write(repo.join("new"), "").expect("write");
	let sub = repo.join("sub");
	fs::create_dir(&sub).expect("mkdir");
	let vcs = vcs_of(&fixture(&sub, &env_with_home(&home))).expect("a work tree");
	assert_eq!(vcs.branch, "main");
	assert_eq!(vcs.commit.len(), 40);
	assert!(vcs.wip);
	assert_eq!((vcs.staged, vcs.staged_deleted), (1, 1));
	assert_eq!((vcs.unstaged, vcs.unstaged_deleted), (1, 0));
	assert_eq!(vcs.untracked, 1);
	assert_eq!(vcs.action, "");
	let dir = dir_of(&fixture(&sub, &env_with_home(&home)));
	assert_eq!(
		(dir.parts.as_slice(), dir.repo),
		(&["repo".to_owned(), "sub".to_owned()][..], Some(0))
	);
	assert_eq!(dir.anchors, [0]);

	git(&repo, &["stash", "-q", "-u"]);
	git(&repo, &["update-ref", "refs/remotes/origin/main", "HEAD"]);
	git(&repo, &["config", "remote.origin.url", "git@example.com:o/r.git"]);
	git(&repo, &["config", "remote.origin.fetch", "+refs/heads/*:refs/remotes/origin/*"]);
	git(&repo, &["config", "branch.main.remote", "origin"]);
	git(&repo, &["config", "branch.main.merge", "refs/heads/main"]);
	git(&repo, &["commit", "-q", "--allow-empty", "-m", "second"]);
	let vcs = vcs_of(&fx).expect("a work tree");
	assert_eq!((vcs.stashes, vcs.ahead, vcs.behind), (1, 1, 0));
	assert_eq!(vcs.remote, "main");
	assert_eq!(vcs.remote_url, "git@example.com:o/r.git");
	assert!(!vcs.wip);
	assert_eq!(vcs.staged + vcs.unstaged + vcs.untracked, 0);

	fs::write(repo.join(".git/MERGE_HEAD"), "").expect("write");
	assert_eq!(vcs_of(&fx).expect("a work tree").action, "merge");
	fs::remove_file(repo.join(".git/MERGE_HEAD")).expect("remove");

	git(&repo, &["tag", "v1"]);
	git(&repo, &["checkout", "-q", "--detach"]);
	let vcs = vcs_of(&fx).expect("a work tree");
	assert_eq!((vcs.branch.as_str(), vcs.tag.as_str()), ("", "v1"));
	assert_eq!(vcs.remote, "");

	assert_eq!(vcs_of(&fixture(&home, &env_with_home(&home))), None);
}

#[test]
fn status_lines_are_counted() {
	let out = "# branch.oid (initial)\n# branch.head (detached)\n# branch.upstream \
	           origin/feature/x\n# branch.ab +3 -2\n# stash 4\n1 .D N... 100644 100644 000000 a b \
	           f\n1 MM N... 100644 100644 100644 a b g\n2 R. N... 100644 100644 100644 a b R100 \
	           h\ti\nu UU N... 1 2 3 4 a b c j\n? k\n? l\n";
	let (vcs, upstream) = parse_status(out);
	assert_eq!(upstream, "origin/feature/x");
	assert_eq!((vcs.commit.as_str(), vcs.branch.as_str()), ("", ""));
	assert_eq!((vcs.ahead, vcs.behind, vcs.stashes), (3, 2, 4));
	assert_eq!((vcs.staged, vcs.unstaged, vcs.unstaged_deleted), (2, 2, 1));
	assert_eq!((vcs.conflicted, vcs.untracked), (1, 2));
}

#[test]
fn remotes_come_from_the_branch_config() {
	let config =
		"[core]\n\tbare = false\n[remote \"up\"]\n\turl = https://example.com/u.git\n[remote \
		 \"origin\"]\n\turl = git@example.com:o/r.git\n[branch \"main\"]\n\tremote = origin\n";
	assert_eq!(
		remote_of(config, "main"),
		Some(("origin".to_owned(), "git@example.com:o/r.git".to_owned()))
	);
	assert_eq!(remote_of(config, "other"), None);
}

#[test]
fn wip_is_a_whole_word() {
	assert!(has_wip("wip"));
	assert!(has_wip("[WIP] stuff"));
	assert!(!has_wip("wipe the floor"));
	assert!(!has_wip("Wip"));
}

#[test]
fn context_reads_the_shell() {
	let mut fx = Fixture::new("/", &[("USER", "alice"), ("SSH_TTY", "/dev/ttys001")]);
	fx.state.uid = Some(0);
	fx.host.hostname = String::from("box");
	let CoreFact::Context(ctx) = fact(fx.compute(&CONTEXT)) else {
		panic!("not a context");
	};
	assert_eq!(ctx, Context {
		user: "alice".into(),
		host: "box".into(),
		root: true,
		ssh:  true,
		sudo: false,
	});
	fx.state.env.clear();
	fx.state.uid = Some(501);
	fx.host.user = String::from("bob");
	let CoreFact::Context(ctx) = fact(fx.compute(&CONTEXT)) else {
		panic!("not a context");
	};
	assert_eq!((ctx.user.as_str(), ctx.root, ctx.ssh), ("bob", false, false));
}

#[test]
fn time_is_hh_mm_ss() {
	let CoreFact::Time(time) = fact(Fixture::new("/", &[]).compute(&TIME)) else {
		panic!("not a time");
	};
	let bytes = time.as_bytes();
	assert_eq!(bytes.len(), 8, "{time}");
	assert!(bytes[2] == b':' && bytes[5] == b':', "{time}");
}

#[test]
fn environment_markers_follow_their_variables() {
	assert_eq!(Fixture::new("/", &[]).compute(&DIRENV), Out::Hidden);
	assert_eq!(
		Fixture::new("/", &[("DIRENV_DIR", "-/x")]).compute(&DIRENV),
		Out::Core(CoreFact::Direnv(true))
	);
	assert_eq!(Fixture::new("/", &[]).compute(&VIRTUALENV), Out::Hidden);
	assert_eq!(
		Fixture::new("/", &[("VIRTUAL_ENV", "/p/.venv")]).compute(&VIRTUALENV),
		Out::Core(CoreFact::Venv("/p/.venv".into()))
	);
	let conda = |env: &[(&str, &str)]| Fixture::new("/", env).compute(&ANACONDA);
	assert_eq!(conda(&[]), Out::Hidden);
	let ml = Out::Core(CoreFact::Conda("ml".into()));
	assert_eq!(conda(&[("CONDA_PREFIX", "/opt/conda/envs/ml/")]), ml);
	assert_eq!(
		conda(&[("CONDA_PREFIX", "/opt/conda/envs/ml"), ("CONDA_PROMPT_MODIFIER", "false")]),
		ml
	);
	assert_eq!(
		conda(&[("CONDA_PREFIX", "/opt/conda"), ("CONDA_PROMPT_MODIFIER", "(base) ")]),
		Out::Core(CoreFact::Conda("base".into()))
	);
}

/// Writes an executable `name` into `bin` that prints `output` and logs
/// each run to `bin/<name>.log`.
#[cfg(unix)]
fn fake_tool(bin: &Path, name: &str, output: &str) {
	use std::os::unix::fs::PermissionsExt;
	let path = bin.join(name);
	let log = bin.join(format!("{name}.log"));
	fs::write(&path, format!("#!/bin/sh\necho run >> '{}'\necho '{output}'\n", log.display()))
		.expect("write");
	fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).expect("chmod");
}

#[cfg(unix)]
fn runs(bin: &Path, name: &str) -> usize {
	fs::read_to_string(bin.join(format!("{name}.log"))).map_or_default(|l| l.lines().count())
}

#[cfg(unix)]
#[test]
fn tool_versions_show_only_in_projects_and_are_cached() {
	let (_tmp, home) = home();
	let bin = home.join("bin");
	fs::create_dir(&bin).expect("mkdir");
	fake_tool(&bin, "node", "v22.1.0");
	fake_tool(&bin, "go", "go version go1.23.4 darwin/arm64");
	fake_tool(&bin, "rustc", "rustc 1.85.0 (4d91de4e4 2025-02-17)");
	let project = home.join("app");
	let cwd = project.join("src");
	fs::create_dir_all(&cwd).expect("mkdir");
	let env = [
		("HOME", home.to_string_lossy().into_owned()),
		("PATH", format!("{}:/bin:/usr/bin", bin.display())),
	];
	let fx = fixture(&cwd, &env);
	assert_eq!(fx.compute(&NODE_VERSION), Out::Hidden);
	assert_eq!(fx.compute(&GO_VERSION), Out::Hidden);
	assert_eq!(fx.compute(&RUST_VERSION), Out::Hidden);

	fs::write(project.join("package.json"), "{}").expect("write");
	fs::write(project.join("go.mod"), "module x").expect("write");
	fs::write(project.join("Cargo.toml"), "").expect("write");
	assert_eq!(fx.compute(&NODE_VERSION), Out::Core(CoreFact::Node("22.1.0".into())));
	assert_eq!(fx.compute(&GO_VERSION), Out::Core(CoreFact::Go("1.23.4".into())));
	assert_eq!(fx.compute(&RUST_VERSION), Out::Core(CoreFact::Rust("1.85.0".into())));
	assert_eq!(fx.compute(&NODE_VERSION), Out::Core(CoreFact::Node("22.1.0".into())));
	assert_eq!(runs(&bin, "node"), 1);
	fs::write(project.join(".nvmrc"), "20").expect("write");
	fx.compute(&NODE_VERSION);
	assert_eq!(runs(&bin, "node"), 2);

	// GOPATH counts as a Go project.
	let gopath = home.join("gp");
	let in_gopath = gopath.join("src/x");
	fs::create_dir_all(&in_gopath).expect("mkdir");
	let mut env = env.to_vec();
	env.push(("GOPATH", gopath.to_string_lossy().into_owned()));
	assert_eq!(
		fixture(&in_gopath, &env).compute(&GO_VERSION),
		Out::Core(CoreFact::Go("1.23.4".into()))
	);
}

#[cfg(unix)]
#[test]
fn bun_follows_the_nearest_project_without_disabling_a_node_only_layout() {
	use crate::segments::languages::BunVersion;

	let (_tmp, home) = home();
	let cwd = home.join("app/child/src");
	fs::create_dir_all(&cwd).expect("mkdir");
	fs::write(home.join("app/bun.lock"), "").expect("write");
	let bin = home.join("bin");
	fs::create_dir(&bin).expect("mkdir");
	let fx = fixture(&cwd, &[
		("HOME", home.to_string_lossy().into_owned()),
		("PATH", bin.to_string_lossy().into_owned()),
	]);
	assert_eq!(fx.compute(&BunVersion), Out::Hidden);
	fake_tool(&bin, "bun", "1.2.3");
	fake_tool(&bin, "node", "v22.1.0");
	let Out::Segments(bun) = fx.compute(&BunVersion) else {
		panic!("expected Bun without a package.json");
	};
	assert_eq!(bun[0].content, "1.2.3");
	let bun = Out::Segments(bun);
	assert_eq!(fx.compute(&BunVersion), bun);
	assert_eq!(runs(&bin, "bun"), 1);

	fs::write(home.join("app/child/package.json"), "{}").expect("write");
	assert_eq!(fx.compute(&BunVersion), Out::Hidden);
	assert_eq!(fx.compute(&NODE_VERSION), Out::Core(CoreFact::Node("22.1.0".into())));

	fs::write(home.join("app/child/bun.lockb"), "").expect("write");
	assert_eq!(fx.compute(&NODE_VERSION), Out::Core(CoreFact::Node("22.1.0".into())));
	assert_eq!(fx.compute(&BunVersion), bun);
	assert_eq!(runs(&bin, "bun"), 2);
}

#[cfg(unix)]
#[test]
fn lockfile_changes_switch_the_prompt_without_changing_directory() {
	use std::time::Instant;

	use stencil_thread::Wake;

	let (_tmp, home) = home();
	let cwd = home.join("src");
	fs::create_dir(&cwd).expect("mkdir");
	fs::write(home.join("package.json"), "{}").expect("write");
	fake_tool(&home, "node", "v22.1.0");
	fake_tool(&home, "bun", "1.2.3");
	let fx = fixture(&cwd, &[
		("HOME", home.to_string_lossy().into_owned()),
		("PATH", home.to_string_lossy().into_owned()),
	]);
	let (tx, rx) = flume::unbounded();
	let engine = crate::Engine::new(Wake::Channel(tx));
	engine.open(1, vec!["node_version".into(), "bun_version".into()]);
	let prompt = |node: &str, bun: Option<&str>| {
		engine.observe(1, &cwd, &fx.state, true);
		let deadline = Instant::now() + Duration::from_secs(5);
		loop {
			for (_, values) in engine.drain() {
				let shown = values.extra.get("bun_version").and_then(|v| v.first());
				if values.core.node == node && shown.map(|s| s.content.as_str()) == bun {
					return;
				}
			}
			rx.recv_deadline(deadline).expect("runtime switch");
		}
	};
	prompt("22.1.0", None);
	for name in ["bun.lock", "bun.lockb"] {
		let lock = home.join(name);
		fs::write(&lock, "").expect("write");
		prompt("22.1.0", Some("1.2.3"));
		fs::remove_file(lock).expect("remove");
		prompt("22.1.0", None);
	}
}

#[test]
fn versions_parse() {
	assert_eq!(node_version("v22.11.0").as_deref(), Some("22.11.0"));
	assert_eq!(node_version("22.11.0"), None);
	assert_eq!(go_version("go version go1.23.4 linux/amd64").as_deref(), Some("1.23.4"));
	assert_eq!(
		rust_version("rustc 1.85.0-nightly (x 2025-01-01)").as_deref(),
		Some("1.85.0-nightly")
	);
	assert_eq!(rust_version("error"), None);
}
