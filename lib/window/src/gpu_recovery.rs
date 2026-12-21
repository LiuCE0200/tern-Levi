//! Linux window driver recovery. The next launch can see a failure even when
//! the driver segfaulted and neither the panic hook nor the logger ran.
//!
//! One locked file per app and display protocol, normally in the login's
//! runtime directory. Its mapped header tracks startup and outstanding native
//! presents. The JSON tail names the exact adapter, API and driver and keeps
//! earlier failures for this build. Only a device attempt writes that tail.
//! Explicit choices and headless renders never participate.

use std::{
	fs::{self, File},
	io::{self, Read as _, Seek as _, SeekFrom, Write as _},
	ops::Deref,
	os::unix::{fs::OpenOptionsExt as _, io::AsRawFd as _},
	path::Path,
	ptr::{self, NonNull},
	sync::atomic::{AtomicU32, Ordering},
	time::SystemTime,
};

use stencil_ui::gfx::{CrashedDriver, gpu::Api};
#[cfg(target_os = "linux")]
use stencil_ui::gfx::{GpuChoice, GpuOptions, gpu};

const CLOSED: u32 = 0;
const OPENING: u32 = 1;
const RETRYING: u32 = 2;
const INTERACTIVE: u32 = 3;
const FAILED: u32 = 4;

#[repr(C)]
struct Status {
	phase: AtomicU32,
	calls: AtomicU32,
}

impl Status {
	// A separate window's setup failure (e.g. too many windows) must not
	// change a working main window's driver. Nor can success erase a fault.
	fn finish_setup(&self, phase: u32) {
		let _ = self
			.phase
			.try_update(Ordering::Relaxed, Ordering::Relaxed, |current| {
				matches!(current, OPENING | RETRYING).then_some(phase)
			});
	}

	fn failed(&self) {
		self.phase.store(FAILED, Ordering::Relaxed);
	}

	fn close(&self) {
		let _ = self
			.phase
			.try_update(Ordering::Relaxed, Ordering::Relaxed, |current| {
				(current != FAILED).then_some(CLOSED)
			});
	}
}

struct Mapping(NonNull<Status>);

// SAFETY: the mapping lives as long as its owner and is accessed only through
// atomics, independently of the thread that owns or dereferences it.
unsafe impl Send for Mapping {}
// SAFETY: shared references expose only the two atomic words.
unsafe impl Sync for Mapping {}

impl Deref for Mapping {
	type Target = Status;

	fn deref(&self) -> &Status {
		// SAFETY: `open` mapped an aligned header for the lifetime of `self`.
		unsafe { self.0.as_ref() }
	}
}

impl Drop for Mapping {
	fn drop(&mut self) {
		// SAFETY: this is the original mapping; no borrowed reference outlives
		// it.
		unsafe { libc::munmap(self.0.as_ptr().cast(), size_of::<Status>()) };
	}
}

type Driver = [String; 3];
type Saved = (SystemTime, Driver, Vec<Driver>);

fn driver([name, backend, driver]: Driver) -> CrashedDriver {
	CrashedDriver { name, backend, driver }
}

fn fields(driver: &CrashedDriver) -> [&str; 3] {
	[&driver.name, &driver.backend, &driver.driver]
}

struct Recovery {
	status:  Mapping,
	file:    File,
	build:   SystemTime,
	retry:   Option<CrashedDriver>,
	crashed: Vec<CrashedDriver>,
}

impl Recovery {
	fn open(path: &Path, build: SystemTime) -> io::Result<Self> {
		let mut file = File::options()
			.read(true)
			.write(true)
			.create(true)
			.truncate(false)
			.mode(0o600)
			.custom_flags(libc::O_NOFOLLOW)
			.open(path)?;
		// A second running instance is not evidence that the first crashed.
		file.try_lock()?;
		let size = size_of::<Status>();
		if file.metadata()?.len() < size as u64 {
			file.write_all(&[0; size_of::<Status>()])?;
		}
		// SAFETY: the exclusively locked file has a complete header and is
		// never truncated below it. mmap is page aligned, all bit patterns
		// are valid for the two atomics. Only the tail uses ordinary I/O.
		let address = unsafe {
			libc::mmap(
				ptr::null_mut(),
				size,
				libc::PROT_READ | libc::PROT_WRITE,
				libc::MAP_SHARED,
				file.as_raw_fd(),
				0,
			)
		};
		if address == libc::MAP_FAILED {
			return Err(io::Error::last_os_error());
		}
		let status =
			Mapping(NonNull::new(address.cast()).ok_or_else(|| io::Error::other("null mapping"))?);
		file.seek(SeekFrom::Start(size as u64))?;
		let mut data = Vec::new();
		(&file).take(64 * 1024).read_to_end(&mut data)?;
		let mut retry = None;
		let mut crashed = Vec::new();
		if let Ok((stamp, last, failures)) = serde_json::from_slice::<Saved>(&data)
			&& stamp == build
		{
			crashed.extend(failures.into_iter().map(driver));
			let last = driver(last);
			let phase = status.phase.load(Ordering::Relaxed);
			let calls = status.calls.load(Ordering::Relaxed);
			if matches!(phase, FAILED | RETRYING) || (phase != CLOSED && calls != 0) {
				tracing::warn!(
					?last,
					phase,
					calls,
					"trying another graphics driver after a failed launch or present"
				);
				// The display probe may choose X11 and never arm this record.
				// Preserve an in-flight death across those launches.
				status.failed();
				if !crashed.contains(&last) {
					crashed.push(last);
				}
			} else if phase == OPENING {
				// Outside a native present, require two consecutive interrupted
				// starts on the same driver. A single interruption proves little.
				retry = Some(last);
			}
		}
		status.calls.store(0, Ordering::Relaxed);
		Ok(Self { status, file, build, retry, crashed })
	}

	/// A second adapter on the same API isn't a second failed API. Both
	/// desktop GL and GLES use the compositor's EGL path.
	fn both_apis_failed(&self) -> bool {
		let failed = |api: Api| self.crashed.iter().any(|d| d.backend == api.name());
		failed(Api::Vulkan) && (failed(Api::OpenGl) || failed(Api::OpenGlEs))
	}

	fn opening(&self, current: &CrashedDriver) -> io::Result<()> {
		let failures: Vec<_> = self.crashed.iter().map(fields).collect();
		let data = serde_json::to_vec(&(self.build, fields(current), failures))?;
		let offset = size_of::<Status>() as u64;
		let mut file = &self.file;
		self.status.phase.store(CLOSED, Ordering::Relaxed);
		file.seek(SeekFrom::Start(offset))?;
		file.write_all(&data)?;
		file.set_len(offset + data.len() as u64)?;
		let phase = if self.retry.as_ref() == Some(current) {
			RETRYING
		} else {
			OPENING
		};
		self.status.phase.store(phase, Ordering::Relaxed);
		Ok(())
	}
}

#[cfg(target_os = "linux")]
static ACTIVE: std::sync::OnceLock<Recovery> = std::sync::OnceLock::new();

/// Applies the previous launch's evidence only to automatic window launches.
#[cfg(target_os = "linux")]
pub fn prepare(app: &str, mut options: GpuOptions) -> GpuOptions {
	if !matches!(options.choice, GpuChoice::Auto { .. })
		|| options.prefer.is_some()
		|| std::env::var_os("STENCIL_GPU_API").is_some_and(|name| !name.is_empty())
	{
		return options;
	}
	let env = stencil_os::user::Env::current();
	let Some(dir) = env.runtime_dir(app).or_else(|| env.cache_dir(app)) else {
		return options;
	};
	let start = || {
		fs::create_dir_all(&dir)?;
		let build = fs::metadata("/proc/self/exe")?.modified()?;
		let wayland = || Recovery::open(&dir.join("gpu-wayland"), build);
		let mut probe = None;
		stencil_platform::select_display(|| {
			probe
				.insert(wayland())
				.as_ref()
				.is_ok_and(|record| record.both_apis_failed())
		});
		match stencil_platform::gpu_display() {
			Ok(stencil_platform::GpuDisplay::Wayland(_)) => probe.unwrap_or_else(wayland),
			Ok(stencil_platform::GpuDisplay::Xcb { .. }) => {
				Recovery::open(&dir.join("gpu-x11"), build)
			},
			Err(error) => Err(io::Error::other(error.to_string())),
		}
	};
	match start() {
		Ok(recovery) => {
			let recovery = ACTIVE.get_or_init(|| recovery);
			options.crashed.clone_from(&recovery.crashed);
			gpu::watch_presents(&recovery.status.calls);
			stencil_platform::on_presentation_error(failed);
			// `exit` also covers launch errors and --exit-after-first-frame.
			// SAFETY: `close` has the C ABI and only updates a static atomic.
			unsafe { libc::atexit(close) };
		},
		Err(error) => tracing::debug!(%error, "graphics driver recovery unavailable"),
	}
	options
}

/// Tracks each actual adapter attempt, including the fallback API.
#[cfg(target_os = "linux")]
pub fn opening(info: &gpu::AdapterInfo) {
	if let Some(active) = ACTIVE.get()
		&& let Err(error) = active.opening(&CrashedDriver::from(info))
	{
		tracing::warn!(%error, "cannot record the graphics driver");
	}
}

/// The first window is taking input after presenting its first frame.
#[cfg(target_os = "linux")]
pub fn interactive() {
	if let Some(active) = ACTIVE.get() {
		active.status.finish_setup(INTERACTIVE);
	}
}

/// Initial window setup failed before any window became interactive.
#[cfg(target_os = "linux")]
pub fn failed_setup() {
	if let Some(active) = ACTIVE.get() {
		active.status.finish_setup(FAILED);
	}
}

/// The GPU worker or the compositor explicitly reported a fatal failure.
#[cfg(target_os = "linux")]
pub fn failed() {
	if let Some(active) = ACTIVE.get() {
		active.status.failed();
	}
}

#[cfg(target_os = "linux")]
extern "C" fn close() {
	if let Some(active) = ACTIVE.get() {
		active.status.close();
	}
}

#[cfg(test)]
mod tests {
	use std::time::{Duration, UNIX_EPOCH};

	use super::*;

	fn mesa(api: &str) -> CrashedDriver {
		CrashedDriver {
			name:    String::from("AMD Radeon 890M"),
			backend: api.to_owned(),
			driver:  String::from("Mesa 26.3.2"),
		}
	}

	#[test]
	fn a_compositor_rejection_survives_exit_and_a_later_native_fault_survives_without_exit() {
		let dir = tempfile::tempdir().unwrap();
		let path = dir.path().join("gpu-wayland");
		let open = || Recovery::open(&path, UNIX_EPOCH).unwrap();
		let vk = mesa("Vulkan");
		let gl = mesa("OpenGL");
		{
			let launch = open();
			launch.opening(&vk).unwrap();
			launch.status.finish_setup(INTERACTIVE);
			launch.status.failed();
			launch.status.close();
		}
		{
			let launch = open();
			assert_eq!(launch.crashed, [vk.clone()]);
			launch.opening(&gl).unwrap();
			launch.status.finish_setup(INTERACTIVE);
			// A segfault in the EGL worker skips both the guard and atexit.
			launch.status.calls.store(1, Ordering::Relaxed);
		}
		let next = open();
		assert_eq!(next.crashed, [vk, gl]);
		assert!(next.both_apis_failed());
		drop(next);
		// Selecting X11 must not lose the late GL fault on the next start.
		assert!(open().both_apis_failed());
		let updated = Recovery::open(&path, UNIX_EPOCH + Duration::from_secs(1)).unwrap();
		assert!(updated.crashed.is_empty());
	}

	#[test]
	fn either_gl_variant_and_vulkan_are_needed_to_leave_wayland() {
		for apis in [["OpenGL ES", "OpenGL", "Vulkan"], ["OpenGL ES", "OpenGL ES", "Vulkan"]] {
			let dir = tempfile::tempdir().unwrap();
			let path = dir.path().join("gpu-wayland");
			let open = || Recovery::open(&path, UNIX_EPOCH).unwrap();
			for api in apis {
				let launch = open();
				assert!(!launch.both_apis_failed());
				launch.opening(&mesa(api)).unwrap();
				launch.status.failed();
			}
			assert!(open().both_apis_failed());
			let x11 = Recovery::open(&dir.path().join("gpu-x11"), UNIX_EPOCH).unwrap();
			assert!(x11.crashed.is_empty());
		}
	}

	#[test]
	fn only_repeated_abrupt_starts_on_the_same_driver_count() {
		let dir = tempfile::tempdir().unwrap();
		let path = dir.path().join("gpu-wayland");
		let open = || Recovery::open(&path, UNIX_EPOCH).unwrap();
		let vk = mesa("Vulkan");
		let gl = mesa("OpenGL");
		open().opening(&vk).unwrap();
		{
			let launch = open();
			assert!(launch.crashed.is_empty());
			launch.opening(&vk).unwrap();
			// Vulkan could not present; the window tried GL instead.
			launch.opening(&gl).unwrap();
		}
		{
			let launch = open();
			assert!(launch.crashed.is_empty());
			launch.opening(&gl).unwrap();
		}
		assert_eq!(open().crashed, [gl]);
	}

	#[test]
	fn clean_or_unrelated_exits_and_additional_windows_do_not_poison_the_device() {
		let dir = tempfile::tempdir().unwrap();
		let path = dir.path().join("gpu-x11");
		fs::write(&path, b"truncated").unwrap();
		let open = || Recovery::open(&path, UNIX_EPOCH).unwrap();
		let vk = mesa("Vulkan");
		{
			let launch = open();
			launch.opening(&vk).unwrap();
			assert!(Recovery::open(&path, UNIX_EPOCH).is_err());
			launch.status.calls.store(1, Ordering::Relaxed);
			launch.status.close();
		}
		{
			let launch = open();
			assert!(launch.crashed.is_empty());
			launch.opening(&vk).unwrap();
			launch.status.finish_setup(INTERACTIVE);
			launch.status.finish_setup(FAILED);
			// Termination after launch, but not in a presentation call.
		}
		assert!(open().crashed.is_empty());
	}
}
