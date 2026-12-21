//! The harness side of a film: compile scenario lines into the source clock,
//! play each missing take once, and hand the resulting archive to the editor.

use std::{collections::BTreeMap, env, io::Write, process};

use stencil_film::{Direction, Event, Export, Movie, Source, archive::Take};
use stencil_window::cli::{Usage, split};

use super::*;

mod inlay;
mod record;
use inlay::Inlays;
pub(super) use record::Recorder;

#[derive(Default)]
struct Options {
	export:  Export,
	out:     Option<PathBuf>,
	plan:    Option<PathBuf>,
	data:    Option<PathBuf>,
	cache:   Option<PathBuf>,
	capture: Option<String>,
	fresh:   bool,
	recut:   bool,
}

fn parse<A: Harness>(args: Vec<String>) -> Result<(Options, PathBuf, Vec<String>), String> {
	let mut opts = Options::default();
	let beat = |s: &str| {
		s.parse::<f64>()
			.ok()
			.filter(|v| v.is_finite() && *v >= 0.)
			.ok_or_else(|| Usage(format!("expected a beat, got {s:?}")))
	};
	let args = split::<A>(
		args,
		|f| {
			matches!(
				f,
				"--plan"
					| "--cache"
					| "--out"
					| "--still"
					| "--sheet"
					| "--draft"
					| "--mute"
					| "--fresh"
					| "--recut"
					| "--from"
					| "--to"
					| "--data"
					| "--capture"
			)
		},
		|f, value| {
			match f {
				"--cache" => opts.cache = Some(value()?.into()),
				"--plan" => opts.plan = Some(value()?.into()),
				"--out" => opts.out = Some(value()?.into()),
				"--data" => opts.data = Some(value()?.into()),
				"--from" => opts.export.from = Some(beat(&value()?)?),
				"--to" => opts.export.to = Some(beat(&value()?)?),
				"--still" => opts.export.stills.push(beat(&value()?)?),
				"--sheet" => {
					for s in value()?.split(',') {
						opts.export.stills.push(beat(s)?);
					}
				},
				"--capture" => opts.capture = Some(value()?),
				"--draft" => opts.export.draft = true,
				"--mute" => opts.export.mute = true,
				"--fresh" => opts.fresh = true,
				"--recut" => opts.recut = true,
				_ => unreachable!(),
			}
			Ok(())
		},
	)
	.map_err(|e| e.0)?;
	let [path] = args.positional.as_slice() else {
		return Err("film expects one Lua project, scenario, plan or recording directory".into());
	};
	if opts.fresh && opts.recut {
		return Err("use --fresh or --recut, not both".into());
	}
	Ok((opts, path.into(), args.app))
}

/// The leading `size` and everything before `record start` are staging, not
/// picture.
fn prepare<A: Harness>(
	commands: &Commands,
	src: &mut Source,
	bpm: f64,
	automatic: bool,
) -> Result<(), String> {
	let ms = 60_000. / bpm;
	let recorded = src.session.is_some();
	if usize::from(recorded) + usize::from(src.source.is_some()) + usize::from(!src.steps.is_empty())
		> 1
	{
		return Err("choose one of session, source or steps".into());
	}
	let input = if let Some(path) = src.source.take() {
		fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?
	} else if let Some(path) = src.session.take() {
		let lines = A::World::film_session(&path)?;
		src.revision.push_str(&format!(
			"{:?}",
			fs::metadata(&path)
				.and_then(|m| m.modified())
				.map_err(|e| e.to_string())?
		));
		lines.join("\n")
	} else {
		std::mem::take(&mut src.steps).join("\n")
	};
	let parsed = scenario::parse::<A::World>(commands, &input, "take").map_err(|e| {
		if recorded {
			format!("invalid recording input on line {}", e.line)
		} else {
			e.to_string()
		}
	})?;
	let bounded = parsed
		.iter()
		.any(|s| matches!(s.cmd, Command::Op(Op::Record(Record::Start { .. }))));
	let mut staging = bounded;
	let mut speed = 1.;
	let mut time = 0.;
	let mut marks = std::mem::take(&mut src.direct);
	for (i, step) in parsed.into_iter().enumerate() {
		if i == 0
			&& let Command::Op(Op::Size { w, h, scale }) = step.cmd
		{
			src.width.get_or_insert(w);
			src.height.get_or_insert(h);
			src.scale = src.scale.or(scale);
			if let Some(index) = marks.iter().position(|m| m.step == step.line) {
				let mark = marks.remove(index);
				src.events.push(Event {
					direction: mark.direction,
					target: mark.target,
					..Event::default()
				});
			}
			continue;
		}
		let mut event = Event { at: time, ..Event::default() };
		if let Command::Op(Op::Record(record)) = step.cmd {
			match record {
				Record::Start { speed: rate, .. } if staging => {
					staging = false;
					speed = rate;
				},
				Record::Speed(rate) if !staging => speed = rate,
				Record::Stop if !staging => break,
				_ => return Err(format!("unexpected record command on line {}", step.line)),
			}
			event.speed = Some(speed);
			src.events.push(event);
			continue;
		}
		if staging {
			src.setup.push(step.src);
			continue;
		}
		if let Some(index) = marks.iter().position(|m| m.step == step.line) {
			let mark = marks.remove(index);
			event.direction = mark.direction;
			event.target = mark.target;
		}
		let mut advance = 0.;
		match &step.cmd {
			Command::Op(Op::Wait(wait)) => {
				let delay = *wait / ms / speed;
				// Run the entire app interval, including recorded daemon traffic,
				// even when the automatic edit compresses a long pause.
				if automatic && (recorded || !bounded) && delay > 3. {
					event.speed = Some(speed * delay / 3.);
					src.events.push(event);
					time += 3.;
					src.events
						.push(Event { at: time, speed: Some(speed), ..Event::default() });
					continue;
				}
				if event.direction != Direction::Auto {
					src.events.push(event);
				}
				time += delay;
				continue;
			},
			Command::Op(Op::Shot(_) | Op::Compare { .. } | Op::Boxes(_)) => continue,
			Command::Op(Op::Type(text)) => {
				advance = TYPE_DELAY_MS * text.chars().count() as f64;
			},
			Command::Op(Op::Size { .. }) => advance = RESIZE_MS,
			_ => {},
		}
		if automatic && event.target.is_none() {
			event.target = match &step.cmd {
				Command::Op(Op::Click { target: ClickTarget::Selector(s), .. } | Op::Hover(s)) => {
					Some(s.clone())
				},
				Command::Op(Op::Type(_) | Op::Key(_) | Op::Commit { .. }) => Some("@focus".into()),
				_ => None,
			};
		}
		event.cmd = step.src;
		src.events.push(event);
		time += advance / ms / speed;
	}
	if let Some(mark) = marks.first() {
		return Err(format!("direction has no picture step {}", mark.step));
	}
	for event in &mut src.events {
		if event.cmd.contains('\n') {
			return Err("each event runs one scenario line".into());
		}
		if automatic
			&& event.target.is_none()
			&& (event.cmd.starts_with("type ") || event.cmd.starts_with("key "))
		{
			event.target = Some("@focus".into())
		}
	}
	src.events.sort_by(|a, b| a.at.total_cmp(&b.at));
	let last = src.events.last().map_or(0., |e| e.at);
	src.duration.get_or_insert(if bounded {
		time.max(1. / 60.)
	} else {
		time.max(last + 2.).max(4.)
	});
	let viewport = Viewport::of(&A::window(), 2.);
	let w = *src.width.get_or_insert(viewport.width);
	let h = *src.height.get_or_insert(viewport.height);
	let scale = *src.scale.get_or_insert(viewport.scale);
	if ![w, h, scale].iter().all(|v| v.is_finite() && *v > 0.)
		|| (w * scale).max(h * scale) > 16384.
		|| w * h * scale * scale > 67_108_864.
	{
		return Err("invalid capture viewport".into());
	}
	Ok(())
}

/// A change in the edit must not cause another execution of the recorded
/// commands.
fn key<A: Harness>(
	source: &Source,
	inlays: &Inlays,
	app: &[String],
	fps: u32,
	bpm: f64,
) -> Result<String, String> {
	use std::hash::Hasher;
	let mut hash = stencil_hash::StableHasher::default();
	let mut input = std::io::BufWriter::new(HasherWriter(&mut hash));
	let params = (
		A::NAME,
		app,
		env::current_dir().map_err(|e| e.to_string())?,
		fps,
		bpm,
		source.width,
		source.height,
		source.scale,
		source.dark,
		source.duration,
		&source.env,
		&source.revision,
		&source.setup,
		&source.tracks,
	);
	serde_json::to_writer(&mut input, &params).map_err(|e| e.to_string())?;
	inlays.write_key(&mut input)?;
	for event in &source.events {
		if !event.cmd.is_empty() || event.speed.is_some() {
			serde_json::to_writer(&mut input, &(event.at, &event.cmd, event.speed, event.sync))
				.map_err(|e| e.to_string())?;
		}
	}
	input.flush().map_err(|e| e.to_string())?;
	drop(input);
	Ok(format!("{:016x}", hash.finish()))
}

struct HasherWriter<'a>(&'a mut stencil_hash::StableHasher);
impl Write for HasherWriter<'_> {
	fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
		std::hash::Hasher::write(self.0, bytes);
		Ok(bytes.len())
	}

	fn flush(&mut self) -> std::io::Result<()> {
		Ok(())
	}
}

pub(crate) fn run<A: Harness>(args: Vec<String>) -> Result<(), String> {
	if let [flag, rest @ ..] = args.as_slice()
		&& flag == "--run"
	{
		let Some((path, args)) = rest.split_first() else {
			return Err("film --run expects a trusted Lua script".into());
		};
		return stencil_film::run(Path::new(path), args);
	}
	let (opts, path, app) = parse::<A>(args)?;
	let mut movie = Movie::load(&path, opts.data.as_deref())?;
	let commands = Commands::of::<A>();
	for (name, src) in &mut movie.takes {
		prepare::<A>(&commands, src, movie.bpm, movie.shots.is_empty())
			.map_err(|e| format!("{name}: {e}"))?;
	}
	movie.direct()?;
	if let Some(plan) = &opts.plan
		&& opts.capture.is_none()
	{
		movie.publish(plan)?;
		if opts.out.is_none() && opts.export.stills.is_empty() {
			return Ok(());
		}
	}
	let cache = opts
		.cache
		.unwrap_or_else(|| PathBuf::from("target/film").join(A::NAME));
	let exe = env::current_exe().map_err(|e| e.to_string())?;
	let stamp = exe
		.metadata()
		.and_then(|m| m.modified())
		.map_err(|e| e.to_string())?;
	let mut takes = BTreeMap::new();
	let mut session = None;
	let ranges = movie.ranges(&opts.export)?;
	let names = if let Some(only) = opts.capture.as_deref() {
		[only].into()
	} else {
		movie.needed(&ranges)
	};
	let fps = if opts.export.draft {
		movie.fps.div_ceil(2)
	} else {
		movie.fps
	};
	for name in names {
		let src = movie
			.takes
			.get(name)
			.ok_or_else(|| format!("unknown take {name}"))?;
		if src.title.is_some() {
			continue;
		}
		let inlays = Inlays::read(&src.inlays)?;
		let dir = cache
			.join(if opts.export.draft { "draft" } else { "full" })
			.join(key::<A>(src, &inlays, &app, fps, movie.bpm)?);
		let fresh = opts.fresh || opts.capture.is_some();
		let loaded = if !fresh
			&& (opts.recut
				|| dir
					.metadata()
					.and_then(|m| m.modified())
					.is_ok_and(|t| t >= stamp))
		{
			Take::open(&dir)?
		} else {
			None
		};
		let take = if let Some(take) = loaded {
			take
		} else if !src.env.is_empty() && opts.capture.is_none() {
			// Isolate each take's process environment, even with live worker
			// threads.
			let status = process::Command::new(&exe)
				.args(env::args_os().skip(1))
				.arg("--capture")
				.arg(name)
				.envs(&src.env)
				.status()
				.map_err(|e| e.to_string())?;
			if !status.success() {
				return Err(format!("take {name} failed ({status})"));
			}
			Take::open(&dir)?.ok_or_else(|| format!("take {name} produced no frames"))?
		} else {
			outln!("filming {name}");
			if session.is_none() {
				session = Some(Box::new(Session::<A>::new(app.clone())?));
			}
			session
				.as_mut()
				.unwrap()
				.record_take(name, src, inlays, &dir, fps, movie.bpm, opts.export.draft)
				.map_err(|e| format!("{name}: {e}"))?
		};
		takes.insert(name.to_string(), take);
	}
	if opts.capture.is_some() {
		return Ok(());
	}
	let out = opts.out.unwrap_or_else(|| {
		if opts.export.stills.is_empty() {
			movie
				.out
				.clone()
				.unwrap_or_else(|| path.with_extension("mp4"))
		} else {
			path.with_extension("png")
		}
	});
	if let Some(dir) = out.parent().filter(|d| !d.as_os_str().is_empty()) {
		fs::create_dir_all(dir).map_err(|e| e.to_string())?;
	}
	let gpu;
	let device = if let Some(session) = &session {
		&session.gpu
	} else {
		gpu = Gpu::with_options(
			stencil_window::gpu_options(gfx::GpuOptions::default()).map_err(|e| e.to_string())?,
		)
		.map_err(|e| e.to_string())?;
		&gpu
	};
	movie.render(device, &takes, &opts.export, &out)?;
	outln!("{}", out.display());
	Ok(())
}
