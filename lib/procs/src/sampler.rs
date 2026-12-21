//! The synchronous sampler: sysinfo for the process table and totals, the
//! platform GPU reader, thread counts and user names on top.

use std::{collections::HashMap, time::Instant};

use sysinfo::{
	CpuRefreshKind, MemoryRefreshKind, ProcessRefreshKind, ProcessStatus, ProcessesToUpdate,
	RefreshKind, System, UpdateKind,
};

use crate::{Proc, Snapshot, State, Totals, gpu::Gpu, threads::Threads, users::Users};

/// Synchronous sampler: rates are deltas against its previous call.
pub struct Sampler {
	sys:     System,
	gpu:     Gpu,
	threads: Threads,
	users:   Users,
	/// Counters of the previous sample per pid, for rates.
	prev:    HashMap<u32, Counters>,
	/// The counters being collected (last sample's map, reused).
	next:    HashMap<u32, Counters>,
	/// Pid and start time of every process this sample.
	keys:    Vec<(u32, u64)>,
	/// When the previous sample read the process table.
	at:      Option<Instant>,
	seq:     u64,
}

/// Cumulative counters of one process.
#[derive(Clone, Copy)]
struct Counters {
	started: u64,
	/// Its birth ([`stencil_os::process::birth`]), read once per process.
	born:    u64,
	/// CPU time in milliseconds.
	cpu:     u64,
	read:    u64,
	written: u64,
}

impl Sampler {
	/// Creates a sampler; its first [`sample`](Self::sample) reports zero rates.
	pub fn new() -> Self {
		Self {
			sys:     System::new_with_specifics(RefreshKind::nothing())
				.expect("sysinfo has a backend on every `SUPPORTED` platform"),
			gpu:     Gpu::new(),
			threads: Threads::new(),
			users:   Users::default(),
			prev:    HashMap::new(),
			next:    HashMap::new(),
			keys:    Vec::new(),
			at:      None,
			seq:     0,
		}
	}

	/// Samples the process table and machine totals.
	pub fn sample(&mut self) -> Snapshot {
		let begin = Instant::now();
		let span = tracing::trace_span!("sample");
		let _sampling = span.enter();
		self
			.sys
			.refresh_cpu_specifics(CpuRefreshKind::nothing().with_usage());
		self
			.sys
			.refresh_memory_specifics(MemoryRefreshKind::nothing().with_ram().with_swap());
		self.sys.refresh_processes_specifics(
			ProcessesToUpdate::All,
			true,
			ProcessRefreshKind::nothing()
				.with_cpu()
				.with_memory()
				.with_disk_usage()
				.with_user(UpdateKind::OnlyIfNotSet)
				.with_exe(UpdateKind::OnlyIfNotSet)
				.with_cmd(UpdateKind::OnlyIfNotSet)
				.with_cwd(UpdateKind::Always)
				.without_tasks(),
		);
		let now = Instant::now();
		let secs = self
			.at
			.map_or_default(|at| now.duration_since(at).as_secs_f64());
		self.at = Some(now);

		let processes = self.sys.processes();
		span.record("processes", processes.len());
		self.keys.clear();
		self.keys.extend(
			processes
				.values()
				.map(|p| (p.pid().as_u32(), p.start_time())),
		);
		let gpu = self.gpu.sample(&self.keys);
		self.threads.refresh(self.keys.iter().map(|&(pid, _)| pid));

		self.next.clear();
		let mut procs = Vec::with_capacity(processes.len());
		for p in processes.values() {
			let pid = p.pid().as_u32();
			let disk = p.disk_usage();
			let started = p.start_time();
			let known = self.prev.get(&pid).filter(|c| c.started == started);
			let born = known.map_or_else(|| observed_birth(pid, started), |c| c.born);
			let now = Counters {
				started,
				born,
				cpu: p.accumulated_cpu_time(),
				read: disk.total_read_bytes,
				written: disk.total_written_bytes,
			};
			let before = known.filter(|_| secs > 0.0);
			let rate = |now: u64, before: u64| (now.saturating_sub(before) as f64 / secs) as u64;
			let (cpu, disk_read, disk_write) = before.map_or_default(|b| {
				let cpu = now.cpu.saturating_sub(b.cpu) as f64 / 10.0 / secs;
				(cpu as f32, rate(now.read, b.read), rate(now.written, b.written))
			});
			self.next.insert(pid, now);
			let usage = gpu.usage(pid);
			procs.push(Proc {
				pid,
				parent: p.parent().map(|p| p.as_u32()),
				name: p.name().to_string_lossy().into_owned(),
				exe: p.exe().map(ToOwned::to_owned),
				cwd: p.cwd().map(ToOwned::to_owned),
				cmd: p
					.cmd()
					.iter()
					.map(|a| a.to_string_lossy().into_owned())
					.collect(),
				user: p.user_id().and_then(|uid| self.users.name(uid)),
				state: state(p.status()),
				cpu,
				memory: p.memory(),
				gpu: usage.busy,
				gpu_memory: usage.memory,
				disk_read,
				disk_write,
				threads: self.threads.get(pid),
				started: now.started,
				born: now.born,
			});
		}
		std::mem::swap(&mut self.prev, &mut self.next);

		self.seq += 1;
		Snapshot { seq: self.seq, procs, totals: self.totals(gpu.device), took: begin.elapsed() }
	}

	/// Machine totals from the last refresh.
	fn totals(&self, gpu: Option<f32>) -> Totals {
		#[cfg(unix)]
		let load = System::load_average()
			.ok()
			.map(|l| [l.one, l.five, l.fifteen]);
		#[cfg(not(unix))]
		let load = None;
		Totals {
			cpu: self.sys.global_cpu_usage(),
			cores: self.sys.cpus().iter().map(|c| c.usage()).collect(),
			memory_used: self.sys.used_memory(),
			memory_total: self.sys.total_memory(),
			swap_used: self.sys.used_swap(),
			swap_total: self.sys.total_swap(),
			gpu,
			load,
			uptime: System::uptime().unwrap_or(0),
		}
	}
}

impl Default for Sampler {
	fn default() -> Self {
		Self::new()
	}
}

impl std::fmt::Debug for Sampler {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		f.debug_struct("Sampler").field("seq", &self.seq).finish()
	}
}

/// The birth of new process `pid`, which the table says started in unix
/// second `started` ([`stencil_os::process::birth`]), read right after the
/// table: kept only when it falls in that second (give or take one, which
/// the two clocks may round apart), else 0, not known. An id the system gave
/// another process between the table and the read, born in another second,
/// is caught; one born in the same second can't be told from it this way,
/// and keeps the newcomer's birth.
fn observed_birth(pid: u32, started: u64) -> u64 {
	use stencil_os::process::{birth, birth_secs};

	birth(pid)
		.filter(|&born| birth_secs(born).is_some_and(|secs| secs.abs_diff(started) <= 1))
		.unwrap_or(0)
}

/// Our state for a sysinfo status.
const fn state(status: ProcessStatus) -> State {
	match status {
		ProcessStatus::Run => State::Running,
		ProcessStatus::Sleep
		| ProcessStatus::Parked
		| ProcessStatus::Waking
		| ProcessStatus::LockBlocked => State::Sleeping,
		ProcessStatus::Idle => State::Idle,
		ProcessStatus::Stop | ProcessStatus::Tracing | ProcessStatus::Suspended => State::Stopped,
		ProcessStatus::Zombie => State::Zombie,
		_ => State::Other,
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	fn find(snapshot: &Snapshot, pid: u32) -> Option<&Proc> {
		snapshot.procs.iter().find(|p| p.pid == pid)
	}

	#[cfg(any(target_os = "linux", target_os = "macos"))]
	#[test]
	fn a_birth_read_in_another_second_than_the_table_says_stays_unknown() {
		use std::process::{Command, Stdio};

		let mut child = Command::new("sleep")
			.arg("30")
			.stdin(Stdio::null())
			.spawn()
			.unwrap();
		let pid = child.id();
		let started = find(&Sampler::new().sample(), pid)
			.expect("child listed")
			.started;
		let born = observed_birth(pid, started);
		assert_eq!(Some(born), stencil_os::process::birth(pid), "the table's own process");
		// A row whose start the process under that id doesn't share: another
		// process took the id between the table and the read.
		assert_eq!(observed_birth(pid, started - 60), 0, "not attached to the wrong row");
		child.kill().unwrap();
		child.wait().unwrap();
	}

	#[cfg(unix)]
	#[test]
	fn child_is_listed_until_terminated() {
		use std::process::{Command, Stdio};

		let mut child = Command::new("sleep")
			.arg("30")
			.stdin(Stdio::null())
			.spawn()
			.unwrap();
		let pid = child.id();
		let mut sampler = Sampler::new();
		let first = sampler.sample();
		let proc = find(&first, pid).expect("child listed");
		assert_eq!(proc.parent, Some(std::process::id()));
		assert_eq!(proc.name, "sleep");
		assert_eq!(proc.cpu, 0.0);
		assert!(proc.started > 0);
		if cfg!(any(target_os = "linux", target_os = "macos")) {
			assert_eq!(
				Some(proc.born),
				stencil_os::process::birth(pid),
				"named by the system's birth, not its start second"
			);
		}

		child.kill().unwrap();
		child.wait().unwrap();
		let second = sampler.sample();
		assert_eq!(second.seq, first.seq + 1);
		assert!(find(&second, pid).is_none());
	}

	#[test]
	fn busy_thread_shows_as_cpu() {
		let mut sampler = Sampler::new();
		sampler.sample();
		// A fixed amount of work rather than a span of time: however loaded
		// the machine, it adds to the process's CPU time.
		let spin = stencil_thread::Builder::new("procs-test-spin", stencil_thread::Qos::User)
			.spawn(|| {
				let mut n = 0u64;
				for _ in 0..100_000_000u64 {
					n = std::hint::black_box(n.wrapping_add(1));
				}
			})
			.expect("start the spinning thread");
		spin.join().unwrap();
		let snapshot = sampler.sample();
		let me = find(&snapshot, std::process::id()).expect("own process listed");
		assert!(me.cpu > 0.0, "cpu {}", me.cpu);
		assert!(snapshot.totals.memory_used <= snapshot.totals.memory_total);
		assert!(
			snapshot
				.totals
				.cores
				.iter()
				.all(|c| (0.0..=100.0).contains(c))
		);
	}
}
