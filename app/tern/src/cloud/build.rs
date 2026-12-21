//! Background, single-flight self-hosted environment builds.

use std::{
	fs,
	io::{self, Read},
	path::{Path, PathBuf},
	sync::Arc,
	thread,
	time::{Duration, Instant},
};

use serde::Deserialize;
use sha2::{Digest as _, Sha256};
use stencil_e2b::{Client, NewSandbox, SandboxRef};
use stencil_git::{GitConfig, GitError, Repo};

use super::{
	capture,
	env_store::{Building, Record, Snapshot, Store},
	environment::ProjectKey,
	environments::EnvError,
	machines::ProviderId,
	provider::Provider,
};
use crate::daemon::remote::boot::{Boot, BuildJob, Builds, Mode, Seed, Source};

const BUNDLE: &str = "/home/user/.cache/tern/build/source.bundle";
const BOOT: &str = "/home/user/.config/tern/boot.json";
const STATUS: &str = "/tmp/tern-build/status.json";
const LOG: &str = "/tmp/tern-build/log";
const SETUP_TIMEOUT: u32 = 1800;
const LOG_LIMIT: usize = 1024 * 1024;

#[derive(Clone, Copy)]
struct Poll {
	interval: Duration,
	limit:    Duration,
}

const POLL: Poll = Poll { interval: Duration::from_secs(5), limit: Duration::from_mins(40) };

fn api(provider: &Provider) -> Result<&str, EnvError> {
	match &provider.id {
		ProviderId::SelfHosted { api } => Ok(api),
		ProviderId::Stencil => {
			Err(EnvError::Conflict("Local builds require a self-hosted provider".into()))
		},
	}
}

pub(super) fn start(
	store: Arc<Store>,
	provider: Provider,
	project: ProjectKey,
	root: PathBuf,
) -> Result<(), EnvError> {
	launch(store, provider, project, root, POLL, None)
}

fn launch(
	store: Arc<Store>,
	provider: Provider,
	project: ProjectKey,
	root: PathBuf,
	poll: Poll,
	distributions: Option<Builds>,
) -> Result<(), EnvError> {
	let key = Store::key(api(&provider)?, &project);
	{
		let mut state = store.state.lock();
		if !state.records.contains_key(&key) {
			return Err(EnvError::Conflict("No environment".into()));
		}
		if state.running.contains(&key) {
			state.pending.insert(key, root);
			return Ok(());
		}
		let mut record = state.records[&key].clone();
		record.building = Some(Building {
			builder_sandbox: String::new(),
			started_at:      jiff::Timestamp::now(),
			version:         record.version,
		});
		record.last_error = None;
		store.put(&mut state, &key, record)?;
		state.running.insert(key.clone());
	}
	let worker_store = store.clone();
	let worker_key = key.clone();
	let spawned = stencil_thread::Builder::new("tern-environment-build", stencil_thread::Qos::User)
		.spawn(move || {
			let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
				worker(&worker_store, &provider, &project, &worker_key, root, poll, distributions)
			}));
			if let Err(error) =
				result.unwrap_or_else(|_| Err(EnvError::Http("Builder interrupted by panic".into())))
			{
				tracing::error!(%project, %error, "environment build failed");
				let mut state = worker_store.state.lock();
				state.running.remove(&worker_key);
				state.pending.remove(&worker_key);
				if let Some(old) = state.records.get(&worker_key) {
					let mut record = old.clone();
					record.last_error = Some(error.to_string());
					// Keep a recorded builder for lookup/startup cleanup when its
					// provider could not confirm deletion.
					if record
						.building
						.as_ref()
						.is_some_and(|b| b.builder_sandbox.is_empty())
					{
						record.building = None;
					}
					if let Err(error) = worker_store.put(&mut state, &worker_key, record) {
						tracing::error!(%error, "cannot persist environment failure");
					}
				}
			}
		});
	if let Err(error) = spawned {
		let mut state = store.state.lock();
		state.running.remove(&key);
		let mut record = state.records[&key].clone();
		record.building = None;
		record.last_error = Some(error.to_string());
		store.put(&mut state, &key, record)?;
		return Err(error.into());
	}
	Ok(())
}

fn worker(
	store: &Arc<Store>,
	provider: &Provider,
	project: &ProjectKey,
	key: &str,
	mut root: PathBuf,
	poll: Poll,
	distributions: Option<Builds>,
) -> Result<(), EnvError> {
	loop {
		let record = store.state.lock().records[key].clone();
		let outcome =
			attempt(store, provider, project, key, &root, &record, poll, distributions.clone());
		let mut state = store.state.lock();
		let mut current = state.records[key].clone();
		// A definition may have been saved while this attempt was running.
		// Publish its snapshot with its own hash, never the newer definition's.
		let dropped = publish(&mut current, &outcome);
		if let Err(error) = store.put(&mut state, key, current) {
			drop(state);
			if let Ok(snapshot) = &outcome.result
				&& let Err(cleanup) = provider.client.delete_template(&snapshot.id)
			{
				tracing::warn!(%cleanup, snapshot = %snapshot.id, "cannot discard unrecorded snapshot");
			}
			return Err(error.into());
		}
		let next = if outcome.cleanup_error.is_none() {
			state.pending.remove(key)
		} else {
			None
		};
		if next.is_none() {
			state.running.remove(key);
			state.pending.remove(key);
		}
		drop(state);
		if let Some(dropped) = dropped
			&& let Err(error) = provider.client.delete_template(&dropped.id)
			&& error != stencil_e2b::Error::NotFound
		{
			tracing::warn!(snapshot = %dropped.id, %error, "cannot delete old environment snapshot");
		}
		let Some(next) = next else {
			return Ok(());
		};
		root = next;
		let mut state = store.state.lock();
		let mut record = state.records[key].clone();
		record.building = Some(Building {
			builder_sandbox: String::new(),
			started_at:      jiff::Timestamp::now(),
			version:         record.version,
		});
		record.last_error = None;
		store.put(&mut state, key, record)?;
	}
}

fn publish(record: &mut Record, outcome: &Outcome) -> Option<Snapshot> {
	let dropped = match &outcome.result {
		Ok(snapshot) => {
			let dropped = record.previous.take();
			record.previous = record.active.replace(snapshot.clone());
			record.last_error = None;
			dropped
		},
		Err(error) => {
			record.last_error = Some(error.to_string());
			None
		},
	};
	record.last_log_path.clone_from(&outcome.log);
	if outcome.cleanup_error.is_none() {
		record.building = None;
	}
	if let Some(error) = &outcome.cleanup_error {
		record.last_error = Some(error.clone());
	}
	dropped
}

/// Recover records whose process-local worker no longer exists. Keep the
/// sandbox id if deletion fails, so subsequent lookups can retry cleanup.
pub(super) fn recover(
	store: &Store,
	provider: &Provider,
	api: &str,
	project: Option<&ProjectKey>,
) -> Result<(), EnvError> {
	let abandoned: Vec<_> = {
		let state = store.state.lock();
		state
			.records
			.iter()
			.filter_map(|(key, record)| {
				let (record_api, record_project): (String, ProjectKey) =
					serde_json::from_str(key).ok()?;
				if record_api != api.trim_end_matches('/')
					|| project.is_some_and(|p| p != &record_project)
					|| state.running.contains(key)
				{
					return None;
				}
				record
					.building
					.as_ref()
					.map(|building| (key.clone(), building.builder_sandbox.clone()))
			})
			.collect()
	};
	for (key, builder) in abandoned {
		let killed = if builder.is_empty() {
			Ok(())
		} else {
			provider.client.kill(&builder)
		};
		let mut state = store.state.lock();
		// A lookup can race another lookup's recovery, but cannot erase a newly
		// claimed build with the same project key.
		if state.running.contains(&key) {
			continue;
		}
		let Some(old) = state.records.get(&key) else {
			continue;
		};
		if old
			.building
			.as_ref()
			.is_none_or(|b| b.builder_sandbox != builder)
		{
			continue;
		}
		let mut record = old.clone();
		record.last_error = Some("interrupted".into());
		match killed {
			Ok(()) | Err(stencil_e2b::Error::NotFound) => {
				record.building = None;
			},
			Err(error) => {
				store.put(&mut state, &key, record)?;
				return Err(error.into());
			},
		}
		store.put(&mut state, &key, record)?;
	}
	Ok(())
}

/// Returns the selected upstream and the local default branch. Stencil can
/// save a remote-less project; local builders additionally require a remote.
pub(super) fn default_branch(root: &Path) -> Result<(Option<String>, String), EnvError> {
	let repo = Repo::open(root, GitConfig::default()).map_err(|e| EnvError::Http(e.to_string()))?;
	let current = match repo.git(&["symbolic-ref", "--quiet", "--short", "HEAD"]) {
		Ok(branch) => Some(branch.trim().to_owned()),
		Err(GitError::Failed { code: Some(1), .. }) => None,
		Err(error) => return Err(EnvError::Http(error.to_string())),
	};
	let (remote, _) = capture::upstream(&repo, current.as_deref()).map_err(EnvError::Http)?;
	let default = remote
		.as_ref()
		.and_then(|remote| {
			repo
				.git(&[
					"symbolic-ref",
					"--quiet",
					"--short",
					&format!("refs/remotes/{}/HEAD", remote.name),
				])
				.ok()
				.and_then(|head| {
					head
						.trim()
						.strip_prefix(&format!("{}/", remote.name))
						.map(str::to_owned)
				})
		})
		.or(current)
		.ok_or(EnvError::NoRemoteOrDefaultBranch)?;
	repo
		.git(&["rev-parse", "--verify", &format!("refs/heads/{default}^{{commit}}")])
		.map_err(|_| EnvError::NoRemoteOrDefaultBranch)?;
	let remote = remote.map(|remote| {
		// HTTPS remotes may contain a personal token; never bake one into a
		// snapshot. SSH's nonsecret username remains useful for future pushes.
		if let Ok(mut url) = url::Url::parse(&remote.url) {
			let _ = url.set_password(None);
			if matches!(url.scheme(), "http" | "https") {
				let _ = url.set_username("");
			}
			url.to_string()
		} else {
			remote.url
		}
	});
	Ok((remote, default))
}

struct Bundle {
	dir:    PathBuf,
	path:   PathBuf,
	commit: String,
	remote: String,
	branch: String,
	sha256: String,
}

impl Bundle {
	fn new(root: &Path) -> Result<Self, EnvError> {
		let (remote, branch) = default_branch(root)?;
		let remote = remote.ok_or(EnvError::NoRemoteOrDefaultBranch)?;
		let repo =
			Repo::open(root, GitConfig::default()).map_err(|e| EnvError::Http(e.to_string()))?;
		let mut nonce = [0; 16];
		getrandom::fill(&mut nonce).map_err(|e| EnvError::Http(e.to_string()))?;
		let dir =
			std::env::temp_dir().join(format!("tern-env-{}", stencil_encoding::hex::encode(&nonce)));
		stencil_os::fs::private_dirs().create(&dir)?;
		let mut bundle = Self {
			path: dir.join("source.bundle"),
			dir,
			commit: String::new(),
			remote,
			branch,
			sha256: String::new(),
		};
		let args = ["bundle", "create"];
		let mut command = repo
			.command(&args)
			.map_err(|e| EnvError::Http(e.to_string()))?;
		command
			.arg(&bundle.path)
			.arg(format!("refs/heads/{}", bundle.branch));
		stencil_git::run(command, &repo.config.program, &args, None)
			.map_err(|e| EnvError::Http(e.to_string()))?;
		// Read the bundled ref, not the checkout's potentially advancing branch:
		// the recorded commit must identify the bytes the builder receives.
		let args = ["bundle", "list-heads"];
		let mut command = repo
			.command(&args)
			.map_err(|e| EnvError::Http(e.to_string()))?;
		command
			.arg(&bundle.path)
			.arg(format!("refs/heads/{}", bundle.branch));
		let heads = stencil_git::run(command, &repo.config.program, &args, None)
			.map_err(|e| EnvError::Http(e.to_string()))?;
		String::from_utf8_lossy(&heads)
			.split_whitespace()
			.next()
			.ok_or(EnvError::NoRemoteOrDefaultBranch)?
			.clone_into(&mut bundle.commit);
		let mut file = fs::File::open(&bundle.path)?;
		let mut hash = Sha256::new();
		let mut bytes = [0; 8192];
		loop {
			let n = file.read(&mut bytes)?;
			if n == 0 {
				break;
			}
			hash.update(&bytes[..n]);
		}
		bundle.sha256 = stencil_encoding::hex::encode(&hash.finalize());
		Ok(bundle)
	}
}

impl Drop for Bundle {
	fn drop(&mut self) {
		let _ = fs::remove_dir_all(&self.dir);
	}
}

struct Builder {
	client: Client,
	id:     String,
	closed: bool,
}

impl Builder {
	fn close(&mut self) -> Result<(), stencil_e2b::Error> {
		match self.client.kill(&self.id) {
			Ok(()) | Err(stencil_e2b::Error::NotFound) => {
				self.closed = true;
				Ok(())
			},
			Err(error) => Err(error),
		}
	}
}

impl Drop for Builder {
	fn drop(&mut self) {
		if !self.closed
			&& let Err(error) = self.close()
		{
			tracing::error!(builder = %self.id, %error, "cannot kill environment builder");
		}
	}
}

struct Outcome {
	result:        Result<Snapshot, EnvError>,
	log:           Option<PathBuf>,
	cleanup_error: Option<String>,
}

fn attempt(
	store: &Store,
	provider: &Provider,
	project: &ProjectKey,
	key: &str,
	root: &Path,
	record: &Record,
	poll: Poll,
	distributions: Option<Builds>,
) -> Outcome {
	let mut builder: Option<Builder> = None;
	let mut sandbox: Option<SandboxRef> = None;
	let result = (|| {
		let bundle = Bundle::new(root)?;
		let builds = match distributions {
			Some(builds) => builds,
			None => super::job::builds().map_err(EnvError::Http)?,
		};
		let mut nonce = [0; 32];
		getrandom::fill(&mut nonce).map_err(|e| EnvError::Http(e.to_string()))?;
		let started = Instant::now();
		let template = provider.environment_template(record.definition.size);
		let created = provider.client.create(
			&NewSandbox {
				template_id: template.clone(),
				timeout_s:   u64::from(SETUP_TIMEOUT) + 600,
				auto_pause:  false,
				metadata:    [("tern-build".into(), "1".into()), ("project".into(), project.0.clone())]
					.into(),
			},
			&stencil_encoding::hex::encode(&nonce),
		)?;
		builder = Some(Builder {
			client: provider.client.clone(),
			id:     created.sandbox_id.clone(),
			closed: false,
		});
		sandbox = created
			.envd_access_token
			.filter(|t| !t.is_empty())
			.map(|token| SandboxRef { id: created.sandbox_id.clone(), envd_token: token });
		{
			let mut state = store.state.lock();
			let mut current = state.records[key].clone();
			current.building = Some(Building {
				builder_sandbox: created.sandbox_id.clone(),
				started_at:      jiff::Timestamp::now(),
				version:         record.version,
			});
			store.put(&mut state, key, current)?;
		}
		let sandbox = sandbox
			.as_ref()
			.ok_or_else(|| EnvError::Http("Builder has no envd access token".into()))?;
		provider
			.client
			.write_file(sandbox, BUNDLE, fs::File::open(&bundle.path)?)?;
		let boot = Boot {
			seed: Seed(nonce),
			builds,
			mode: Mode::Build(BuildJob {
				source:     Source::File { path: BUNDLE.into(), sha256: bundle.sha256.clone() },
				project:    project.0.clone(),
				version:    record.version,
				remote:     bundle.remote.clone(),
				branch:     bundle.branch.clone(),
				definition: record.definition.clone(),
				timeout_s:  SETUP_TIMEOUT,
			}),
		};
		let bytes = serde_json::to_vec(&boot).map_err(|e| EnvError::Http(e.to_string()))?;
		provider
			.client
			.write_file(sandbox, BOOT, bytes.as_slice())?;
		wait(&provider.client, sandbox, started, poll)?;
		let name = format!(
			"tern-env-{}-v{}-{}",
			sanitized(project),
			record.version,
			&bundle.commit[..bundle.commit.len().min(12)]
		);
		let snapshot = provider.client.snapshot(&created.sandbox_id, &name)?;
		Ok(Snapshot {
			id: snapshot.snapshot_id,
			commit: bundle.commit.clone(),
			definition_hash: record.definition_hash.clone(),
			template,
			built_at: jiff::Timestamp::now(),
		})
	})();
	// Read the log on success and every failure after envd credentials exist.
	let log = sandbox
		.as_ref()
		.and_then(|sandbox| match provider.client.read_file(sandbox, LOG) {
			Ok(Some(bytes)) => {
				let path = store.log_path(project, record.version);
				let bytes = &bytes[bytes.len().saturating_sub(LOG_LIMIT)..];
				let saved = (|| -> io::Result<()> {
					fs::create_dir_all(path.parent().expect("log has parent"))?;
					fs::write(&path, bytes)
				})();
				match saved {
					Ok(()) => Some(path),
					Err(error) => {
						tracing::warn!(%error, "cannot save environment build log");
						None
					},
				}
			},
			Ok(None) => None,
			Err(error) => {
				tracing::warn!(%error, "cannot read environment build log");
				None
			},
		});
	let cleanup_error = builder
		.as_mut()
		.and_then(|b| b.close().err())
		.map(|e| e.to_string());
	Outcome { result, log, cleanup_error }
}

#[derive(Deserialize)]
struct Status {
	state:     String,
	exit_code: Option<i32>,
	error:     Option<String>,
}

fn wait(
	client: &Client,
	sandbox: &SandboxRef,
	started: Instant,
	poll: Poll,
) -> Result<(), EnvError> {
	loop {
		if started.elapsed() >= poll.limit {
			return Err(EnvError::Http("Environment build timed out".into()));
		}
		if let Some(bytes) = client.read_file(sandbox, STATUS)? {
			let status: Status = serde_json::from_slice(&bytes)
				.map_err(|e| EnvError::Http(format!("Invalid build status: {e}")))?;
			return match status.state.as_str() {
				"ready" => Ok(()),
				"failed" => Err(EnvError::Http(
					status
						.error
						.filter(|e| !e.is_empty())
						.unwrap_or_else(|| format!("Setup failed (exit {:?})", status.exit_code)),
				)),
				other => Err(EnvError::Http(format!("Unknown build status: {other}"))),
			};
		}
		thread::sleep(
			poll
				.interval
				.min(poll.limit.saturating_sub(started.elapsed())),
		);
	}
}

fn sanitized(project: &ProjectKey) -> String {
	project
		.0
		.chars()
		.map(|c| {
			if c.is_ascii_alphanumeric() || c == '-' {
				c
			} else {
				'-'
			}
		})
		.take(80)
		.collect()
}

#[cfg(test)]
pub(super) use tests::{Fixture, provider, record, repo, snapshot};

#[cfg(test)]
mod tests {
	use std::{
		collections::BTreeMap,
		io::{BufRead, BufReader, Write},
		net::TcpListener,
		process::Command,
		thread::JoinHandle,
	};

	use serde_json::{Value, json};

	use super::*;

	pub struct Request {
		pub method:  String,
		pub target:  String,
		pub headers: BTreeMap<String, String>,
		pub body:    Vec<u8>,
	}

	pub struct Fixture {
		pub url: String,
		thread:  JoinHandle<Vec<Request>>,
	}

	impl Fixture {
		pub fn new(replies: Vec<(u16, String)>) -> Self {
			Self::gated(replies, None)
		}

		fn gated(
			replies: Vec<(u16, String)>,
			gate: Option<(usize, flume::Receiver<()>, flume::Sender<()>)>,
		) -> Self {
			let listener = TcpListener::bind("127.0.0.1:0").unwrap();
			listener.set_nonblocking(true).unwrap();
			let url = format!("http://{}", listener.local_addr().unwrap());
			let thread = stencil_thread::Builder::new("build-fixture", stencil_thread::Qos::User);
			let thread = thread.spawn(move || {
				let mut requests = Vec::new();
				for (index, (status, body)) in replies.into_iter().enumerate() {
					let deadline = Instant::now() + Duration::from_secs(10);
					let stream = loop {
						match listener.accept() {
							Ok((stream, _)) => break stream,
							Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
								assert!(Instant::now() < deadline, "fixture request missing");
								thread::sleep(Duration::from_millis(1));
							},
							Err(error) => panic!("{error}"),
						}
					};
					stream.set_nonblocking(false).unwrap();
					stream
						.set_read_timeout(Some(Duration::from_secs(5)))
						.unwrap();
					stream
						.set_write_timeout(Some(Duration::from_secs(5)))
						.unwrap();
					let mut reader = BufReader::new(stream);
					let mut line = String::new();
					reader.read_line(&mut line).unwrap();
					let mut words = line.split_whitespace();
					let method = words.next().unwrap().to_owned();
					let target = words.next().unwrap().to_owned();
					let mut headers = BTreeMap::new();
					loop {
						line.clear();
						assert!(reader.read_line(&mut line).unwrap() > 0);
						if line == "\r\n" {
							break;
						}
						let (key, value) = line.trim_end().split_once(':').unwrap();
						headers.insert(key.to_ascii_lowercase(), value.trim().to_owned());
					}
					if headers.get("expect").is_some_and(|v| v == "100-continue") {
						reader
							.get_mut()
							.write_all(b"HTTP/1.1 100 Continue\r\n\r\n")
							.unwrap();
					}
					let mut bytes = Vec::new();
					if headers
						.get("transfer-encoding")
						.is_some_and(|v| v == "chunked")
					{
						loop {
							line.clear();
							reader.read_line(&mut line).unwrap();
							let n =
								usize::from_str_radix(line.trim().split(';').next().unwrap(), 16).unwrap();
							if n == 0 {
								loop {
									line.clear();
									reader.read_line(&mut line).unwrap();
									if line == "\r\n" {
										break;
									}
								}
								break;
							}
							let start = bytes.len();
							bytes.resize(start + n, 0);
							reader.read_exact(&mut bytes[start..]).unwrap();
							let mut crlf = [0; 2];
							reader.read_exact(&mut crlf).unwrap();
							assert_eq!(crlf, *b"\r\n");
						}
					} else {
						let n = headers
							.get("content-length")
							.map_or(0, |s| s.parse().unwrap());
						bytes.resize(n, 0);
						reader.read_exact(&mut bytes).unwrap();
					}
					if let Some((at, gate, reached)) = &gate
						&& index == *at
					{
						reached.send(()).unwrap();
						gate.recv_timeout(Duration::from_secs(5)).unwrap();
					}
					write!(
						reader.get_mut(),
						"HTTP/1.1 {status} OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
						body.len()
					)
					.unwrap();
					requests.push(Request { method, target, headers, body: bytes });
				}
				requests
			});
			let thread = thread.expect("fixture thread");
			Self { url, thread }
		}

		pub fn finish(self) -> Vec<Request> {
			self.thread.join().unwrap()
		}
	}

	pub fn provider(url: &str) -> Provider {
		Provider {
			client:             Client::new(stencil_e2b::Config {
				api:     url.into(),
				sandbox: stencil_e2b::Sandboxes::Base(url.into()),
				auth:    stencil_e2b::Auth::ApiKey("api-secret".into()),
				timeout: Duration::from_secs(2),
			}),
			template:           "team/tern-default".into(),
			keepalive_api:      url.into(),
			id:                 ProviderId::SelfHosted { api: url.into() },
			pause_after_min:    30,
			environment_auth:   None,
			rebuild_after_days: 7,
		}
	}

	pub fn record() -> Record {
		let boot: Boot =
			serde_json::from_str(include_str!("../../goldens/fixtures/cloud/boot-build.json"))
				.unwrap();
		let Mode::Build(job) = boot.mode else {
			panic!("not a build")
		};
		Record {
			definition_hash: job.definition.hash(),
			definition:      job.definition,
			version:         3,
			active:          None,
			previous:        None,
			building:        None,
			last_error:      None,
			last_log_path:   None,
		}
	}

	pub fn snapshot(id: &str) -> Snapshot {
		Snapshot {
			id:              id.into(),
			commit:          "old-commit".into(),
			definition_hash: record().definition_hash,
			template:        "team/tern-default".into(),
			built_at:        jiff::Timestamp::from_second(100).unwrap(),
		}
	}

	fn git(root: &Path, args: &[&str]) -> String {
		let output = Command::new("git")
			.current_dir(root)
			.args(args)
			.output()
			.unwrap();
		assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
		String::from_utf8(output.stdout).unwrap().trim().to_owned()
	}

	pub fn repo() -> tempfile::TempDir {
		let dir = tempfile::tempdir().unwrap();
		git(dir.path(), &["init", "--object-format=sha1", "-b", "main"]);
		git(dir.path(), &["config", "user.name", "Test"]);
		git(dir.path(), &["config", "user.email", "test@example.invalid"]);
		git(dir.path(), &["config", "commit.gpgsign", "false"]);
		fs::write(dir.path().join("source"), "source content\n").unwrap();
		git(dir.path(), &["add", "source"]);
		git(dir.path(), &["commit", "-m", "source"]);
		git(dir.path(), &["remote", "add", "origin", "https://token@github.com/stencil-hq/pi.git"]);
		let commit = git(dir.path(), &["rev-parse", "HEAD"]);
		git(dir.path(), &["update-ref", "refs/remotes/origin/main", &commit]);
		git(dir.path(), &["symbolic-ref", "refs/remotes/origin/HEAD", "refs/remotes/origin/main"]);
		dir
	}

	const CREATED: &str = r#"{"sandboxID":"builder","templateID":"team/tern-default","clientID":"team","envdVersion":"0.4.0","envdAccessToken":"envd-secret"}"#;
	fn reply(status: u16, body: &str) -> (u16, String) {
		(status, body.into())
	}

	fn shape(value: &Value) -> Value {
		match value {
			Value::Object(object) => {
				Value::Object(object.iter().map(|(k, v)| (k.clone(), shape(v))).collect())
			},
			Value::Array(_) => json!("array"),
			Value::String(_) => json!("string"),
			Value::Number(_) => json!("number"),
			Value::Bool(_) => json!("boolean"),
			Value::Null => Value::Null,
		}
	}

	#[test]
	fn bundle_uses_upstream_default_not_worktree_branch_and_requires_remote() {
		let root = repo();
		let main = git(root.path(), &["rev-parse", "HEAD"]);
		git(root.path(), &["checkout", "-b", "feature"]);
		fs::write(root.path().join("source"), "feature only\n").unwrap();
		git(root.path(), &["commit", "-am", "feature"]);
		let bundle = Bundle::new(root.path()).unwrap();
		assert_eq!(bundle.branch, "main");
		assert_eq!(bundle.commit, main);
		assert_eq!(bundle.remote, "https://github.com/stencil-hq/pi.git");
		git(root.path(), &["symbolic-ref", "--delete", "refs/remotes/origin/HEAD"]);
		let bundle = Bundle::new(root.path()).unwrap();
		assert_eq!(bundle.branch, "feature");
		git(root.path(), &["remote", "remove", "origin"]);
		assert!(matches!(Bundle::new(root.path()), Err(EnvError::NoRemoteOrDefaultBranch)));
	}

	#[test]
	fn orchestrator_delivers_bundle_boot_polls_snapshots_and_kills() {
		let fixture = Fixture::new(vec![
			reply(201, CREATED),
			reply(200, ""),
			reply(200, ""),
			reply(404, ""),
			reply(404, ""),
			reply(200, r#"{"state":"ready","exit_code":0,"setup_ms":1,"total_ms":2,"error":null}"#),
			reply(201, r#"{"snapshotID":"snapshot","names":["name"]}"#),
			reply(200, "setup log"),
			reply(204, ""),
		]);
		let provider = provider(&fixture.url);
		let temp = tempfile::tempdir().unwrap();
		let store = Store::at(temp.path().join("environments.json")).unwrap();
		let project = ProjectKey("github.com/stencil-hq/pi".into());
		let key = Store::key(&fixture.url, &project);
		let mut record = record();
		record.active = Some(snapshot("active"));
		record.previous = Some(snapshot("previous"));
		store
			.put(&mut store.state.lock(), &key, record.clone())
			.unwrap();
		let root = repo();
		let fixture_boot: Boot =
			serde_json::from_str(include_str!("../../goldens/fixtures/cloud/boot-build.json"))
				.unwrap();
		let outcome = attempt(
			&store,
			&provider,
			&project,
			&key,
			root.path(),
			&record,
			Poll { interval: Duration::ZERO, limit: Duration::from_secs(5) },
			Some(fixture_boot.builds),
		);
		assert!(outcome.cleanup_error.is_none());
		assert!(outcome.result.is_ok(), "{:?}", outcome.result);
		let dropped = publish(&mut record, &outcome).unwrap();
		assert_eq!(dropped.id, "previous");
		assert_eq!(record.previous.as_ref().unwrap().id, "active");
		assert_eq!(record.active.as_ref().unwrap().id, "snapshot");
		assert_eq!(fs::read_to_string(outcome.log.unwrap()).unwrap(), "setup log");
		let requests = fixture.finish();
		let creation: Value = serde_json::from_slice(&requests[0].body).unwrap();
		assert_eq!(creation["templateID"], "team/tern-default");
		assert_eq!(creation["timeout"], 2400);
		assert_eq!(creation["metadata"], json!({"tern-build":"1","project":project.0}));
		assert_eq!(requests[1].headers["x-access-token"], "envd-secret");
		assert!(!requests[1].headers.contains_key("x-api-key"));
		assert!(requests[1].body.starts_with(b"# v2 git bundle"));
		assert!(requests[1].target.contains("source.bundle"));
		let boot: Value = serde_json::from_slice(&requests[2].body).unwrap();
		let fixture_json: Value =
			serde_json::from_str(include_str!("../../goldens/fixtures/cloud/boot-build.json"))
				.unwrap();
		assert_eq!(shape(&boot), shape(&fixture_json));
		assert_eq!(boot["mode"]["build"]["remote"], "https://github.com/stencil-hq/pi.git");
		assert_eq!(boot["mode"]["build"]["timeout_s"], 1800);
		assert_eq!(boot["mode"]["build"]["branch"], "main");
		assert_eq!(
			boot["mode"]["build"]["source"]["file"]["sha256"],
			stencil_encoding::hex::encode(&Sha256::digest(&requests[1].body))
		);
		assert_eq!(requests[6].method, "POST");
		assert_eq!(requests[6].target, "/sandboxes/builder/snapshots");
		assert_eq!(requests[8].method, "DELETE");
		assert_eq!(requests[8].target, "/sandboxes/builder");
	}

	#[test]
	fn failure_and_timeout_keep_active_and_kill_builder() {
		for timeout in [false, true] {
			let mut replies = vec![reply(201, CREATED), reply(200, ""), reply(200, "")];
			if !timeout {
				replies.push(reply(200, r#"{"state":"failed","exit_code":17,"error":"setup broke"}"#));
			}
			replies.extend([reply(200, "failed log"), reply(204, "")]);
			let fixture = Fixture::new(replies);
			let provider = provider(&fixture.url);
			let temp = tempfile::tempdir().unwrap();
			let store = Store::at(temp.path().join("environments.json")).unwrap();
			let project = ProjectKey("github.com/stencil-hq/pi".into());
			let key = Store::key(&fixture.url, &project);
			let mut record = record();
			record.active = Some(snapshot("active"));
			store
				.put(&mut store.state.lock(), &key, record.clone())
				.unwrap();
			let root = repo();
			let boot: Boot =
				serde_json::from_str(include_str!("../../goldens/fixtures/cloud/boot-build.json"))
					.unwrap();
			let outcome = attempt(
				&store,
				&provider,
				&project,
				&key,
				root.path(),
				&record,
				Poll {
					interval: Duration::ZERO,
					limit:    if timeout {
						Duration::ZERO
					} else {
						Duration::from_secs(5)
					},
				},
				Some(boot.builds),
			);
			assert!(outcome.result.is_err());
			assert!(outcome.cleanup_error.is_none());
			assert!(publish(&mut record, &outcome).is_none());
			assert_eq!(record.active.as_ref().unwrap().id, "active");
			assert!(record.building.is_none());
			assert!(record.last_error.as_ref().unwrap().contains(if timeout {
				"timed out"
			} else {
				"setup broke"
			}));
			let requests = fixture.finish();
			assert_eq!(requests.last().unwrap().method, "DELETE");
			assert_eq!(requests.last().unwrap().target, "/sandboxes/builder");
			assert!(!requests.iter().any(|r| r.target.ends_with("/snapshots")));
		}
	}

	#[test]
	fn background_build_is_single_flight_and_queues_the_latest_definition() {
		let ready = r#"{"state":"ready","exit_code":0,"error":null}"#;
		let mut replies = Vec::new();
		for id in ["snapshot-v3", "snapshot-v4"] {
			replies.extend([
				reply(201, CREATED),
				reply(200, ""),
				reply(200, ""),
				reply(200, ready),
				reply(201, &format!(r#"{{"snapshotID":"{id}","names":[]}}"#)),
				reply(200, "log"),
				reply(204, ""),
			]);
			// The second build drops the original active snapshot.
			if id == "snapshot-v4" {
				replies.push(reply(204, ""));
			}
		}
		let (release, gate) = flume::bounded(1);
		let (reached, waiting) = flume::bounded(1);
		let fixture = Fixture::gated(replies, Some((0, gate, reached)));
		let provider = provider(&fixture.url);
		let temp = tempfile::tempdir().unwrap();
		let store = Store::at(temp.path().join("environments.json")).unwrap();
		let project = ProjectKey("github.com/stencil-hq/pi".into());
		let key = Store::key(&fixture.url, &project);
		let mut record = record();
		record.active = Some(snapshot("original"));
		store.put(&mut store.state.lock(), &key, record).unwrap();
		let root = repo();
		let boot: Boot =
			serde_json::from_str(include_str!("../../goldens/fixtures/cloud/boot-build.json"))
				.unwrap();
		let poll = Poll { interval: Duration::ZERO, limit: Duration::from_secs(5) };
		launch(
			store.clone(),
			provider.clone(),
			project.clone(),
			root.path().to_owned(),
			poll,
			Some(boot.builds),
		)
		.unwrap();
		// Launch returned while create is still gated. The arrival notification
		// proves the worker captured version 3 before the next save.
		waiting.recv_timeout(Duration::from_secs(5)).unwrap();
		{
			let mut state = store.state.lock();
			let mut newer = state.records[&key].clone();
			newer.version = 4;
			newer.definition.setup.push_str("\nprintf 'new version'");
			newer.definition_hash = newer.definition.hash();
			store.put(&mut state, &key, newer).unwrap();
		}
		launch(store.clone(), provider, project, root.path().to_owned(), poll, None).unwrap();
		assert_eq!(store.state.lock().running.len(), 1);
		release.send(()).unwrap();
		let requests = fixture.finish();
		let deadline = Instant::now() + Duration::from_secs(5);
		while store.state.lock().running.contains(&key) {
			assert!(Instant::now() < deadline, "worker did not finish");
			thread::sleep(Duration::from_millis(1));
		}
		let state = store.state.lock();
		let saved = &state.records[&key];
		assert_eq!(saved.active.as_ref().unwrap().id, "snapshot-v4");
		assert_eq!(saved.previous.as_ref().unwrap().id, "snapshot-v3");
		assert!(saved.building.is_none());
		assert_eq!(
			requests
				.iter()
				.filter(|r| r.target == "/v2/sandboxes")
				.count(),
			2
		);
		let boots: Vec<Value> = requests
			.iter()
			.filter(|r| r.method == "POST" && r.target.contains("boot.json"))
			.map(|r| serde_json::from_slice(&r.body).unwrap())
			.collect();
		assert_eq!(boots[0]["mode"]["build"]["version"], 3);
		assert_eq!(boots[1]["mode"]["build"]["version"], 4);
		assert_eq!(requests.last().unwrap().target, "/templates/original");
	}

	#[test]
	fn refusals_at_upload_status_and_snapshot_still_log_and_kill() {
		for stage in 0..3 {
			let mut replies = vec![reply(201, CREATED)];
			if stage == 0 {
				replies.push(reply(500, r#"{"code":500,"message":"upload failed"}"#));
			} else {
				replies.extend([reply(200, ""), reply(200, "")]);
				if stage == 1 {
					replies.push(reply(200, "not JSON"));
				} else {
					replies.push(reply(200, r#"{"state":"ready","exit_code":0,"error":null}"#));
					replies.push(reply(500, r#"{"code":500,"message":"snapshot failed"}"#));
				}
			}
			replies.extend([reply(200, "diagnostic log"), reply(204, "")]);
			let fixture = Fixture::new(replies);
			let provider = provider(&fixture.url);
			let temp = tempfile::tempdir().unwrap();
			let store = Store::at(temp.path().join("environments.json")).unwrap();
			let project = ProjectKey("github.com/stencil-hq/pi".into());
			let key = Store::key(&fixture.url, &project);
			let record = record();
			store
				.put(&mut store.state.lock(), &key, record.clone())
				.unwrap();
			let root = repo();
			let boot: Boot =
				serde_json::from_str(include_str!("../../goldens/fixtures/cloud/boot-build.json"))
					.unwrap();
			let outcome = attempt(
				&store,
				&provider,
				&project,
				&key,
				root.path(),
				&record,
				Poll { interval: Duration::ZERO, limit: Duration::from_secs(5) },
				Some(boot.builds),
			);
			assert!(outcome.result.is_err());
			assert!(outcome.cleanup_error.is_none());
			assert_eq!(fs::read_to_string(outcome.log.unwrap()).unwrap(), "diagnostic log");
			let requests = fixture.finish();
			assert_eq!(requests.last().unwrap().method, "DELETE");
			assert_eq!(requests.last().unwrap().target, "/sandboxes/builder");
		}
	}

	#[test]
	fn missing_envd_token_still_kills_recorded_builder() {
		let fixture = Fixture::new(vec![
			reply(
				201,
				r#"{"sandboxID":"builder","templateID":"tern-default","clientID":"team","envdVersion":"0.4.0"}"#,
			),
			reply(204, ""),
		]);
		let provider = provider(&fixture.url);
		let temp = tempfile::tempdir().unwrap();
		let store = Store::at(temp.path().join("environments.json")).unwrap();
		let project = ProjectKey("github.com/stencil-hq/pi".into());
		let key = Store::key(&fixture.url, &project);
		let mut record = record();
		store
			.put(&mut store.state.lock(), &key, record.clone())
			.unwrap();
		let root = repo();
		let boot: Boot =
			serde_json::from_str(include_str!("../../goldens/fixtures/cloud/boot-build.json"))
				.unwrap();
		let outcome = attempt(
			&store,
			&provider,
			&project,
			&key,
			root.path(),
			&record,
			Poll { interval: Duration::ZERO, limit: Duration::from_secs(5) },
			Some(boot.builds),
		);
		assert!(outcome.result.is_err());
		assert!(outcome.cleanup_error.is_none());
		publish(&mut record, &outcome);
		assert!(record.building.is_none());
		let requests = fixture.finish();
		assert_eq!(requests[1].method, "DELETE");
		assert_eq!(requests[1].target, "/sandboxes/builder");
	}

	#[test]
	fn interrupted_recovery_kills_only_abandoned_builder() {
		let fixture = Fixture::new(vec![reply(204, "")]);
		let provider = provider(&fixture.url);
		let temp = tempfile::tempdir().unwrap();
		let path = temp.path().join("environments.json");
		let store = Store::at(path.clone()).unwrap();
		let project = ProjectKey("github.com/stencil-hq/pi".into());
		let key = Store::key(&fixture.url, &project);
		let mut record = record();
		record.active = Some(snapshot("active"));
		record.building = Some(Building {
			builder_sandbox: "abandoned".into(),
			started_at:      jiff::Timestamp::now(),
			version:         3,
		});
		store.put(&mut store.state.lock(), &key, record).unwrap();
		drop(store);
		let store = Store::at(path).unwrap();
		let live_key = Store::key(&fixture.url, &ProjectKey("github.com/stencil-hq/live".into()));
		{
			let mut state = store.state.lock();
			let mut live = state.records[&key].clone();
			live.building.as_mut().unwrap().builder_sandbox = "live".into();
			store.put(&mut state, &live_key, live).unwrap();
			state.running.insert(live_key.clone());
		}
		recover(&store, &provider, &fixture.url, None).unwrap();
		let state = store.state.lock();
		assert_eq!(
			state.records[&live_key]
				.building
				.as_ref()
				.unwrap()
				.builder_sandbox,
			"live"
		);
		let recovered = &state.records[&key];
		assert!(recovered.building.is_none());
		assert_eq!(recovered.last_error.as_deref(), Some("interrupted"));
		assert_eq!(recovered.active.as_ref().unwrap().id, "active");
		let requests = fixture.finish();
		assert_eq!(requests[0].target, "/sandboxes/abandoned");
	}
}
