//! The Disk card's sampler: a thread that lists the mounted volumes and
//! measures the home disk's read and write rates every [`EVERY`], for as long
//! as the card holding it shows (dropping it stops the thread at its next
//! turn). Listing asks every mount for its name and capacity, which a stale
//! network mount can stall, so it never runs on the UI thread.

use std::{
	path::Path,
	time::{Duration, Instant},
};

use stencil_thread::{Builder, Qos, Wake};
use sysinfo::{Disk, DiskKind, DiskRefreshKind, Disks};

use super::{Medium, Turn, Volume};

/// How often the sampler takes a turn.
const EVERY: Duration = Duration::from_secs(1);

/// Mount points under which only the system mounts (snapshots, firmlinks,
/// simulators, boot and runtime file systems): never listed.
const SYSTEM: &[&str] = &[
	"/System/Volumes",
	"/private",
	"/Library/Developer",
	"/dev",
	"/proc",
	"/sys",
	"/snap",
	"/boot",
	"/efi",
	"/var/lib",
	"/tmp",
];

/// File systems that hold no one's files: never listed.
const VIRTUAL: &[&str] = &[
	"autofs", "devfs", "devtmpfs", "efivarfs", "nullfs", "overlay", "proc", "ramfs", "squashfs",
	"sysfs", "tmpfs",
];

/// The card's sampler thread: its turns arrive on [`Self::turns`].
pub struct Sampler {
	/// Each turn, as it lands (the window wakes after each).
	pub turns: flume::Receiver<Turn>,
	/// Dropped with the sampler: the thread sees it gone and ends.
	_stop:     flume::Sender<()>,
}

impl Sampler {
	/// Starts the thread, which takes a turn at once, then every [`EVERY`],
	/// waking the window with `wake` after each; `None` when no thread
	/// started.
	pub fn start(wake: Wake) -> Option<Self> {
		let (tx, turns) = flume::bounded(4);
		let (stop, stopped) = flume::bounded::<()>(1);
		Builder::new("tern-disk-card", Qos::Utility)
			.spawn(move || run(&tx, &stopped, &wake))
			.map_err(|error| tracing::warn!(%error, "cannot start the disk card's sampler"))
			.ok()?;
		Some(Self { turns, _stop: stop })
	}
}

/// The thread: list and measure, send, wait for the next turn or the card
/// gone.
fn run(tx: &flume::Sender<Turn>, stopped: &flume::Receiver<()>, wake: &Wake) {
	let refresh = DiskRefreshKind::nothing()
		.with_storage()
		.with_kind()
		.with_io_usage();
	let mut disks = match Disks::new_with_refreshed_list_specifics(refresh) {
		Ok(disks) => disks,
		Err(error) => {
			tracing::debug!(%error, "cannot list disks");
			return;
		},
	};
	let home = stencil_os::user::home();
	let mut at = Instant::now();
	let mut secs = None;
	loop {
		match tx.try_send(turn(&disks, home.as_deref(), secs)) {
			Ok(()) => wake.wake(),
			Err(flume::TrySendError::Full(_)) => {},
			Err(flume::TrySendError::Disconnected(_)) => return,
		}
		match stopped.recv_timeout(EVERY) {
			Err(flume::RecvTimeoutError::Timeout) => {},
			Ok(()) | Err(flume::RecvTimeoutError::Disconnected) => return,
		}
		disks.refresh_specifics(true, refresh);
		let now = Instant::now();
		secs = Some(now.duration_since(at).as_secs_f64());
		at = now;
	}
}

/// What `disks` show: the volume holding `home`, its disk's rates over the
/// `secs` since the previous refresh (none on the first), the volumes in
/// its space, and every other one a person mounted.
fn turn(disks: &Disks, home: Option<&Path>, secs: Option<f64>) -> Turn {
	let list: &[Disk] = disks;
	let at = home.and_then(|home| deepest(home, list.iter().map(Disk::mount_point)));
	let disk = at.map(|i| &list[i]);
	let rates = secs.zip(disk).map(|(secs, disk)| {
		let usage = disk.usage();
		[rate(usage.read_bytes, secs), rate(usage.written_bytes, secs)]
	});
	let home = disk.map(volume);
	let mut others = Vec::new();
	let mut shared = Vec::new();
	for (i, disk) in list.iter().enumerate() {
		if Some(i) == at
			|| disk.total_space() == 0
			|| !listed(disk.mount_point(), &disk.file_system().to_string_lossy())
		{
			continue;
		}
		let v = volume(disk);
		match &home {
			Some(home) if same_space(home, &v) => shared.push(v.name),
			_ => others.push(v),
		}
	}
	others.sort_by_cached_key(|v| v.name.to_lowercase());
	others.dedup_by(|a, b| a.mount == b.mount);
	shared.sort_by_cached_key(|n| n.to_lowercase());
	shared.dedup();
	Turn { home, others, shared, rates }
}

/// A sysinfo disk as the card shows it.
fn volume(disk: &Disk) -> Volume {
	let mount = disk.mount_point().to_path_buf();
	let raw = disk.name().to_string_lossy();
	// Linux names a volume by its device (`/dev/nvme0n1p2`): its mount
	// point says more.
	let name = if raw.is_empty() || raw.starts_with('/') {
		mount
			.file_name()
			.map_or_else(|| mount.display().to_string(), |n| n.to_string_lossy().into_owned())
	} else {
		raw.into_owned()
	};
	Volume {
		name,
		mount,
		fs: disk.file_system().to_string_lossy().into_owned(),
		medium: match disk.kind() {
			DiskKind::SSD => Medium::Ssd,
			DiskKind::HDD => Medium::Hdd,
			DiskKind::Unknown(_) => Medium::Unknown,
		},
		total: disk.total_space(),
		free: disk.available_space().min(disk.total_space()),
		removable: disk.is_removable(),
		read_only: disk.is_read_only(),
	}
}

/// Index of the mount point holding `home`: the longest one it lies under.
fn deepest<'a>(home: &Path, mounts: impl Iterator<Item = &'a Path>) -> Option<usize> {
	mounts
		.enumerate()
		.filter(|(_, mount)| home.starts_with(mount))
		.max_by_key(|(_, mount)| mount.as_os_str().len())
		.map(|(i, _)| i)
}

/// Whether the card lists a volume mounted at `mount` with file system
/// `fs`: not one of the system's own mounts, not a virtual file system,
/// not hidden (a `.`-named part, as Time Machine's).
fn listed(mount: &Path, fs: &str) -> bool {
	let system = SYSTEM.iter().any(|p| mount.starts_with(p))
		|| (mount.starts_with("/run") && !mount.starts_with("/run/media"));
	let hidden = mount
		.components()
		.any(|c| c.as_os_str().to_string_lossy().starts_with('.'));
	!system && !hidden && !VIRTUAL.contains(&fs.to_ascii_lowercase().as_str())
}

/// Whether `v` takes its space from the same pool as `home` (another
/// volume of its APFS container or Btrfs file system): the same file
/// system, size and, but for writes between the two reads, free space.
fn same_space(home: &Volume, v: &Volume) -> bool {
	v.fs == home.fs && v.total == home.total && v.free.abs_diff(home.free) <= home.total / 200
}

/// Bytes per second for `bytes` over `secs`.
fn rate(bytes: u64, secs: f64) -> u64 {
	if secs <= 0.0 {
		return 0;
	}
	#[expect(
		clippy::cast_possible_truncation,
		clippy::cast_sign_loss,
		clippy::cast_precision_loss,
		reason = "a rate in whole bytes"
	)]
	let rate = (bytes as f64 / secs) as u64;
	rate
}

#[cfg(test)]
mod tests {
	use super::*;

	fn vol(fs: &str, total: u64, free: u64) -> Volume {
		Volume {
			name: String::from("v"),
			mount: "/v".into(),
			fs: fs.to_owned(),
			medium: Medium::Ssd,
			total,
			free,
			removable: false,
			read_only: false,
		}
	}

	#[test]
	fn disk_card_lists_people_s_volumes_only() {
		assert!(listed(Path::new("/Volumes/Backup"), "exfat"));
		assert!(listed(Path::new("/run/media/me/USB"), "vfat"));
		assert!(listed(Path::new("/work"), "apfs"));
		assert!(!listed(Path::new("/System/Volumes/Data"), "apfs"));
		assert!(!listed(Path::new("/Volumes/.timemachine/x"), "apfs"));
		assert!(!listed(Path::new("/run/user/1000"), "ext4"));
		assert!(!listed(Path::new("/mnt/scratch"), "tmpfs"));
		assert!(!listed(Path::new("/Library/Developer/CoreSimulator/Volumes/iOS"), "apfs"));
	}

	#[test]
	fn disk_card_finds_volumes_in_home_s_space() {
		let home = vol("apfs", 1000, 400);
		assert!(same_space(&home, &vol("apfs", 1000, 401)));
		assert!(!same_space(&home, &vol("apfs", 1000, 100)));
		assert!(!same_space(&home, &vol("exfat", 1000, 400)));
		assert!(!same_space(&home, &vol("apfs", 2000, 400)));
	}
}
