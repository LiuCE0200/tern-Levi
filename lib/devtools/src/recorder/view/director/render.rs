//! A Recorder session owns one private project, including its capture cache.
//! Keep even deletion off the window thread: takes can be large.

use std::{
	fs, io,
	path::{Path, PathBuf},
	process::{Command, Stdio},
	sync::Arc,
};

use stencil_thread::{Builder, Qos, Wake};
use stencil_ui::gfx;

pub(super) enum Output {
	Still(f64),
	Movie(PathBuf),
}

pub(super) enum Rendered {
	Still { pixels: gfx::ImageData, beat: f64, end: f64 },
	Movie(PathBuf),
}

pub(super) struct Worker {
	jobs:    flume::Sender<(Arc<str>, Output, Wake)>,
	results: flume::Receiver<Result<Rendered, String>>,
}

impl Worker {
	pub(super) fn start() -> io::Result<Self> {
		let (jobs, requests) = flume::bounded::<(Arc<str>, Output, Wake)>(1);
		let (answers, results) = flume::bounded(1);
		Builder::new("devtools-film", Qos::User).spawn(move || {
			let mut project = tempfile::Builder::new();
			project.prefix("stencil-film-");
			#[cfg(unix)]
			{
				use std::os::unix::fs::PermissionsExt;
				project.permissions(fs::Permissions::from_mode(0o700));
			}
			let dir = project.tempdir();
			while let Ok((script, output, wake)) = requests.recv() {
				let result = match &dir {
					Ok(dir) => render(dir.path(), &script, output).map_err(|e| e.to_string()),
					Err(error) => Err(error.to_string()),
				};
				if answers.send(result).is_err() {
					break;
				}
				wake.wake();
			}
		})?;
		Ok(Self { jobs, results })
	}

	pub(super) fn submit(&self, script: Arc<str>, output: Output, wake: Wake) -> Result<(), String> {
		self
			.jobs
			.try_send((script, output, wake))
			.map_err(|err| err.to_string())
	}

	pub(super) fn completed(&self) -> Option<Result<Rendered, String>> {
		match self.results.try_recv() {
			Ok(result) => Some(result),
			Err(flume::TryRecvError::Empty) => None,
			Err(error) => Some(Err(error.to_string())),
		}
	}
}

#[derive(serde::Deserialize)]
struct Plan {
	to: f64,
}

fn render(dir: &Path, script: &str, output: Output) -> io::Result<Rendered> {
	let source = dir.join("recording.lua");
	let still = dir.join("frame.png");
	let plan = dir.join("plan.json");
	fs::write(&source, script)?;
	// Never forward the inspector's argv (including its child-process flag),
	// stdin, or user-supplied command words. The CLI reads only our snapshot.
	let mut command = Command::new(std::env::current_exe()?);
	command
		.arg("film")
		.arg(source)
		.arg("--cache")
		.arg(dir.join("cache"))
		.stdin(Stdio::null())
		.stdout(Stdio::null());
	match &output {
		Output::Still(beat) => {
			command
				.arg("--draft")
				.arg("--still")
				.arg(beat.to_string())
				.arg("--plan")
				.arg(&plan)
				.arg("--out")
				.arg(&still);
		},
		Output::Movie(path) => {
			command.arg("--out").arg(path);
		},
	}
	let result = command.output()?;
	if !result.status.success() {
		let log = String::from_utf8_lossy(&result.stderr);
		let detail = log.lines().rev().find(|line| !line.trim().is_empty());
		return Err(io::Error::other(
			detail.map_or_else(|| result.status.to_string(), str::to_owned),
		));
	}
	let beat = match output {
		Output::Movie(path) => return Ok(Rendered::Movie(path)),
		Output::Still(beat) => beat,
	};
	let Plan { to } = serde_json::from_slice(&fs::read(plan)?).map_err(io::Error::other)?;
	let bitmap = stencil_image::decode(
		stencil_image::Format::Png,
		&fs::read(still)?,
		stencil_image::Limits::EMBEDDED,
	)
	.map_err(io::Error::other)?
	.premultiply();
	let pixels = gfx::ImageData {
		width:  bitmap.width,
		height: bitmap.height,
		format: gfx::ImageFormat::Rgba8Premul,
		bytes:  bitmap.into_bytes(),
	};
	Ok(Rendered::Still { pixels, beat: beat.min(to), end: to })
}
