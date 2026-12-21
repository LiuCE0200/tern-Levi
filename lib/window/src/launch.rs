//! A launch's identity-level requests: the URL schemes and file types the
//! app handles ([`set_associations`], [`associations`]) and the URLs and
//! files a launch, or a forwarded second launch, asks it to open, as the
//! host events the app's extensions receive ([`opens`],
//! [`second_instance`]; `system` hands them to the document).

use std::{
	path::{Path, PathBuf},
	sync::OnceLock,
};

use stencil_platform::{self as platform, Associations, Event};

/// The URL schemes and file types the app handles ([`set_associations`]).
static ASSOCIATIONS: OnceLock<Associations> = OnceLock::new();

/// Sets the URL schemes and file types the app handles.
///
/// They are what the `register` / `unregister` commands and
/// `system`'s registration register; the command line sets
/// `App::BUNDLE`'s before the app boots (a web build, which has no bundle,
/// handles none). Later calls are ignored (returns `false`).
pub fn set_associations(associations: Associations) -> bool {
	ASSOCIATIONS.set(associations).is_ok()
}

/// The URL schemes and file types from [`set_associations`] (none before).
pub fn associations() -> &'static Associations {
	/// What an app without associations handles.
	static NONE: Associations =
		Associations { schemes: Vec::new(), file_types: Vec::new(), folders: false };
	ASSOCIATIONS.get().unwrap_or(&NONE)
}

/// The host events of a launch's open requests.
///
/// These are each URL, then the files
/// (relative paths resolved against `cwd`, `.` components and trailing
/// separators dropped: Windows' folder verb passes `C:\dir\.`) as one
/// [`Event::OpenFiles`].
pub fn opens(urls: Vec<String>, files: Vec<PathBuf>, cwd: &Path) -> Vec<Event> {
	let mut events: Vec<Event> = urls.into_iter().map(Event::OpenUrl).collect();
	if !files.is_empty() {
		let files = files
			.into_iter()
			.map(|file| cwd.join(file).components().collect())
			.collect();
		events.push(Event::OpenFiles(files));
	}
	events
}

/// A forwarded second launch as host events: its [`Event::SecondInstance`]
/// with the arguments left after [`split_launch`](platform::split_launch),
/// then its open requests ([`opens`]).
pub fn second_instance(args: Vec<String>, cwd: PathBuf) -> Vec<Event> {
	let launch = platform::split_launch(args);
	let opens = opens(launch.urls, launch.files, &cwd);
	let mut events = vec![Event::SecondInstance { args: launch.args, cwd }];
	events.extend(opens);
	events
}

#[cfg(test)]
mod tests {
	use std::path::{Path, PathBuf};

	use stencil_platform::Event;

	use super::opens;

	#[test]
	fn opened_folders_lose_the_dot_a_folder_verb_appends() {
		let files = |paths: &[&str], cwd: &str| match opens(
			Vec::new(),
			paths.iter().map(PathBuf::from).collect(),
			Path::new(cwd),
		)
		.as_slice()
		{
			[Event::OpenFiles(files)] => files.clone(),
			other => panic!("{other:?}"),
		};
		if cfg!(windows) {
			assert_eq!(files(&[r"C:\Users\me\.", r"C:\\."], r"D:\"), [
				PathBuf::from(r"C:\Users\me"),
				PathBuf::from(r"C:\")
			]);
		} else {
			assert_eq!(files(&["/home/me/.", "src/./a.rs", "../x/"], "/work"), [
				PathBuf::from("/home/me"),
				PathBuf::from("/work/src/a.rs"),
				PathBuf::from("/work/../x"),
			]);
		}
	}
}
