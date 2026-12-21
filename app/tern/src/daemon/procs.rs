//! Process sessions' payloads ([`super::wire::Request::Procs`],
//! [`super::wire::Reply::Procs`]): JSON, as git sessions' are.
//!
//! A task-manager block showing a remote host's processes holds a session
//! with that host's daemon: the window tells it how often to sample
//! ([`ProcsRequest::Run`]; the first takes a lease on the host daemon's one
//! sampler, `stencil_procs::Hub::shared`, which its browser views of blocks
//! lease too), hears every sample ([`ProcsReply::Sample`]), and has the host
//! signal processes there ([`ProcsRequest::Signal`], answered by
//! [`ProcsReply::Signaled`]).
//!
//! The widget bar's meters showing a remote host hold a session that samples
//! the host's vital signs instead ([`ProcsRequest::Vitals`]; the first starts
//! a `stencil_procs::VitalsMonitor` there), and hear each sample
//! ([`ProcsReply::Vitals`]).
//!
//! A tab under the pointer holds one that measures what its panes' processes
//! use ([`ProcsRequest::Load`]; the first takes a lease on that sampler),
//! and hears each pane's share of every sample ([`ProcsReply::Load`],
//! [`load`]).

use std::io;

use serde::{Deserialize, Serialize};
use stencil_hash::HashMap;
use stencil_os::process::Signal;
use stencil_procs::{Snapshot, Vitals};

/// What a window asks a process session.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ProcsRequest {
	/// Sample every `every_ms` milliseconds while `on`, else pause (the
	/// last sample stays). The first one that is `on` starts sampling, at
	/// once.
	Run {
		/// Sampling, or paused.
		on:       bool,
		/// The interval.
		every_ms: u64,
	},
	/// Sample the machine's vital signs (not its processes) every
	/// `every_ms` milliseconds while `on`, else pause, as [`Self::Run`] does
	/// ([`super::wire::VITALS_LEVEL`]).
	Vitals {
		/// Sampling, or paused.
		on:       bool,
		/// The interval.
		every_ms: u64,
	},
	/// Measure what the processes of `panes` (the daemon's pane ids) use,
	/// every `every_ms` milliseconds while `on`, else pause, as
	/// [`Self::Run`] does ([`super::wire::LOAD_LEVEL`]); a later one changes
	/// the panes too.
	Load {
		/// Sampling, or paused.
		on:       bool,
		/// The interval.
		every_ms: u64,
		/// The panes.
		panes:    Vec<u64>,
	},
	/// Sample now, also while paused (after a signal).
	Refresh,
	/// Send `signal` to each of `targets` (id and name, the name only
	/// echoed back), answered by [`ProcsReply::Signaled`]. A target whose
	/// id no longer names the process born at its `born`
	/// ([`stencil_procs::Proc::born`]) is left alone and answered as gone;
	/// one whose birth is 0 or absent (not known, or an older window's) is
	/// refused, never signaled by its id alone
	/// ([`stencil_procs::signal_exact`]).
	Signal {
		/// The signal.
		signal:  Signal,
		/// The processes.
		targets: Vec<(u32, String)>,
		/// Each target's birth, in order (absent from older windows, whose
		/// targets are then refused).
		#[serde(default)]
		born:    Vec<u64>,
	},
	/// End the session (its sampler stops).
	Close,
}

/// What a process session reports.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum ProcsReply {
	/// The host's newest sample.
	Sample(Snapshot),
	/// The host's newest vital signs ([`ProcsRequest::Vitals`]).
	Vitals(Vitals),
	/// What the panes [`ProcsRequest::Load`] names use as of the host's
	/// newest sample ([`load`]).
	Load(Loads),
	/// How [`ProcsRequest::Signal`] went, per target (`None`: sent).
	Signaled {
		/// The signal.
		signal:  Signal,
		/// Each target, with why it could not be signaled.
		results: Vec<(u32, String, Option<Refusal>)>,
	},
	/// The host samples nothing for this session (a machine without a
	/// process table, too many sessions), and why.
	Failed(String),
}

/// [`ProcsReply::Sample`] of `snapshot` as JSON, without copying the sample.
///
/// # Errors
/// When serde cannot encode it.
pub fn sample_json(snapshot: &Snapshot) -> serde_json::Result<String> {
	/// [`ProcsReply`]'s `Sample`, borrowed: the same JSON.
	#[derive(Serialize)]
	enum Borrowed<'a> {
		/// The sample.
		Sample(&'a Snapshot),
	}
	serde_json::to_string(&Borrowed::Sample(snapshot))
}

/// What some panes' processes use, and the machine they share
/// ([`ProcsReply::Load`]).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Loads {
	/// Each pane's; panes running no program there are left out.
	pub panes:  Vec<PaneLoad>,
	/// The machine's logical CPUs.
	pub cores:  usize,
	/// The machine's physical memory in bytes.
	pub memory: u64,
}

/// What one pane's processes use together ([`Loads`]).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct PaneLoad {
	/// The pane (the daemon's id).
	pub pane:   u64,
	/// Percent of one core since the previous sample (can exceed 100);
	/// `None` from a session's first sample, which measures no share yet.
	pub cpu:    Option<f32>,
	/// Resident memory in bytes.
	pub memory: u64,
}

/// What each of `roots` (a pane, its program's process id) uses in `snapshot`.
///
/// A pane's program counts with every process below it; panes whose program
/// is not in the sample are left out. The machine's CPUs and memory come too.
pub fn load(snapshot: &Snapshot, roots: &[(u64, u32)]) -> Loads {
	let procs = &snapshot.procs;
	let at: HashMap<u32, usize> = procs.iter().enumerate().map(|(i, p)| (p.pid, i)).collect();
	let mut children: HashMap<u32, Vec<usize>> = HashMap::default();
	for (i, p) in procs.iter().enumerate() {
		if let Some(parent) = p.parent {
			children.entry(parent).or_default().push(i);
		}
	}
	// Measured from the second sample on: the first has no rates.
	let rated = snapshot.seq > 1;
	let mut seen = vec![false; procs.len()];
	let mut stack = Vec::new();
	let panes = roots
		.iter()
		.filter_map(|&(pane, pid)| {
			let root = *at.get(&pid)?;
			let (mut cpu, mut memory) = (0.0, 0);
			stack.push(root);
			while let Some(i) = stack.pop() {
				// A reused id could make a cycle, or nest one pane's program
				// under another's.
				if std::mem::replace(&mut seen[i], true) {
					continue;
				}
				let p = &procs[i];
				cpu += p.cpu;
				memory += p.memory;
				stack.extend(children.get(&p.pid).into_iter().flatten());
			}
			Some(PaneLoad { pane, cpu: rated.then_some(cpu), memory })
		})
		.collect();
	Loads { panes, cores: snapshot.totals.cores.len(), memory: snapshot.totals.memory_total }
}

/// Why a host could not signal a process.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Refusal {
	/// The process already exited.
	Gone,
	/// It belongs to another user.
	Denied,
	/// The host cannot send that signal.
	Unsupported,
	/// Anything else, as the host's system said it.
	Other(String),
}

impl From<&io::Error> for Refusal {
	fn from(error: &io::Error) -> Self {
		match error.kind() {
			io::ErrorKind::NotFound => Self::Gone,
			io::ErrorKind::PermissionDenied => Self::Denied,
			io::ErrorKind::Unsupported => Self::Unsupported,
			_ => Self::Other(error.to_string()),
		}
	}
}

impl From<Refusal> for io::Error {
	fn from(refusal: Refusal) -> Self {
		match refusal {
			Refusal::Gone => io::ErrorKind::NotFound.into(),
			Refusal::Denied => io::ErrorKind::PermissionDenied.into(),
			Refusal::Unsupported => io::ErrorKind::Unsupported.into(),
			Refusal::Other(message) => Self::other(message),
		}
	}
}

#[cfg(test)]
mod tests {
	use std::time::Duration;

	use stencil_procs::{Proc, State, Totals};

	use super::*;

	fn proc(pid: u32, parent: Option<u32>, cpu: f32, memory: u64) -> Proc {
		Proc {
			pid,
			parent,
			name: String::from("zsh"),
			exe: None,
			cwd: None,
			cmd: vec![String::from("-zsh")],
			user: Some(String::from("me")),
			state: State::Sleeping,
			cpu,
			memory,
			gpu: None,
			gpu_memory: None,
			disk_read: 0,
			disk_write: 0,
			threads: Some(1),
			started: 7,
			born: 0,
		}
	}

	fn sample(seq: u64, procs: Vec<Proc>) -> Snapshot {
		Snapshot { seq, procs, totals: Totals::default(), took: Duration::ZERO }
	}

	#[test]
	fn a_panes_load_sums_its_program_and_everything_below_it() {
		let procs = vec![
			proc(1, None, 50.0, 1000),
			proc(10, Some(1), 1.0, 10),
			proc(11, Some(10), 2.0, 20),
			proc(12, Some(11), 4.0, 40),
			proc(20, Some(1), 8.0, 80),
		];
		let roots = [(7, 10), (8, 20), (9, 99)];
		let loads = load(&sample(2, procs.clone()), &roots);
		assert_eq!(loads.panes, [PaneLoad { pane: 7, cpu: Some(7.0), memory: 70 }, PaneLoad {
			pane:   8,
			cpu:    Some(8.0),
			memory: 80,
		},]);
		let first = load(&sample(1, procs), &roots);
		assert_eq!(first.panes[0], PaneLoad { pane: 7, cpu: None, memory: 70 }, "no rates yet");
	}

	#[test]
	fn a_process_counts_once_however_its_ids_loop() {
		let procs = vec![proc(10, Some(11), 1.0, 10), proc(11, Some(10), 2.0, 20)];
		let loads = load(&sample(2, procs), &[(7, 10), (8, 11)]);
		assert_eq!(loads.panes, [PaneLoad { pane: 7, cpu: Some(3.0), memory: 30 }, PaneLoad {
			pane:   8,
			cpu:    Some(0.0),
			memory: 0,
		},]);
	}

	#[test]
	fn a_borrowed_sample_reads_back_as_a_sample_reply() {
		let proc = proc(42, Some(1), 1.5, 4096);
		let snapshot = Snapshot {
			totals: Totals { cpu: 12.0, ..Totals::default() },
			took: Duration::from_millis(5),
			..sample(3, vec![proc.clone()])
		};
		let json = sample_json(&snapshot).expect("encodes");
		let Ok(ProcsReply::Sample(back)) = serde_json::from_str::<ProcsReply>(&json) else {
			panic!("not a sample: {json}");
		};
		assert_eq!((back.seq, back.procs, back.totals), (3, vec![proc], snapshot.totals));
	}
}
