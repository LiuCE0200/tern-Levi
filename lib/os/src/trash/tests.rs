use std::{
	fs, io,
	path::{Path, PathBuf},
	process,
	sync::atomic::{AtomicU32, Ordering},
};

use super::{has_trash, trash, untrash};

/// A fresh directory under the temp dir (on the home volume), removed on
/// drop.
struct Scratch(PathBuf);

impl Scratch {
	fn new() -> Self {
		static NEXT: AtomicU32 = AtomicU32::new(0);
		let dir = std::env::temp_dir().join(format!(
			"stencil-trash-{}-{}",
			process::id(),
			NEXT.fetch_add(1, Ordering::Relaxed)
		));
		fs::create_dir_all(&dir).unwrap();
		Self(fs::canonicalize(&dir).unwrap())
	}
}

impl Drop for Scratch {
	fn drop(&mut self) {
		let _ = fs::remove_dir_all(&self.0);
	}
}

/// Trashes `path`, checks it moved, puts it back and checks it returned.
fn round_trip(path: &Path) {
	let trashed = trash(&[path.to_path_buf()]).pop().unwrap().unwrap();
	assert_eq!(trashed.from, path);
	assert!(fs::symlink_metadata(path).is_err(), "still at its path");
	assert!(
		fs::symlink_metadata(&trashed.to).is_ok(),
		"not in the trash at {}",
		trashed.to.display()
	);
	untrash(&trashed).unwrap();
	assert!(fs::symlink_metadata(&trashed.to).is_err(), "left behind in the trash");
}

#[test]
fn trash_round_trips_a_file_and_a_folder() {
	let scratch = Scratch::new();
	assert!(has_trash(&scratch.0));
	let file = scratch.0.join("note.txt");
	fs::write(&file, "kept").unwrap();
	round_trip(&file);
	assert_eq!(fs::read_to_string(&file).unwrap(), "kept");

	let folder = scratch.0.join("folder");
	fs::create_dir_all(folder.join("inner")).unwrap();
	fs::write(folder.join("inner/deep.txt"), "deep").unwrap();
	round_trip(&folder);
	assert_eq!(fs::read_to_string(folder.join("inner/deep.txt")).unwrap(), "deep");
}

#[test]
fn trash_reports_each_path_in_order() {
	let scratch = Scratch::new();
	let (first, missing, last) =
		(scratch.0.join("first same"), scratch.0.join("missing"), scratch.0.join("first same.d"));
	fs::write(&first, "1").unwrap();
	fs::write(&last, "3").unwrap();
	let results = trash(&[first.clone(), missing, last.clone()]);
	assert_eq!(results.len(), 3);
	assert_eq!(results[1].as_ref().unwrap_err().kind(), io::ErrorKind::NotFound);
	for (result, path) in [(&results[0], &first), (&results[2], &last)] {
		let trashed = result.as_ref().unwrap();
		assert_eq!(&trashed.from, path);
		untrash(trashed).unwrap();
		assert!(path.exists());
	}
}

#[test]
fn untrash_refuses_to_replace_a_new_item() {
	let scratch = Scratch::new();
	let file = scratch.0.join("taken.txt");
	fs::write(&file, "old").unwrap();
	let trashed = trash(std::slice::from_ref(&file)).pop().unwrap().unwrap();
	fs::write(&file, "new").unwrap();
	assert_eq!(untrash(&trashed).unwrap_err().kind(), io::ErrorKind::AlreadyExists);
	assert_eq!(fs::read_to_string(&file).unwrap(), "new");
	assert!(trashed.to.exists(), "the trashed copy must stay in the trash");
	fs::remove_file(&file).unwrap();
	untrash(&trashed).unwrap();
	assert_eq!(fs::read_to_string(&file).unwrap(), "old");
}
