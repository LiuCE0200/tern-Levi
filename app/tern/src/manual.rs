//! Tern's manual ([`tern_docs`]) as Markdown files for a file block to
//! show: `tern docs --pane` and the palette's Open Tern manual and Search
//! Tern manual (`crate::view::manual`).
//!
//! [`root`] writes the book once per build into Tern's cache folder
//! (`manual/<hash>`, the hash of its pages): each page at its path in the
//! book, so its links reach the other pages, closed by a line linking the
//! page before it, the contents and the page after it; the contents page
//! ([`contents`]) lists every page under its part. The files are read-only,
//! so a block shows them as a reader and a link followed shows its page in
//! that same block. Writing a new book removes the earlier builds' books.
//!
//! The book is English, so what it adds to the pages is too.

use std::{
	fmt::Write as _,
	fs, io,
	path::{Path, PathBuf},
};

use tern_docs::Page;

/// The contents page's file name, without `.md`.
const CONTENTS: &str = "contents";

/// What the book adds to the pages, in the hash: change it when they
/// change.
const ADDED: &str = "contents, and a line of links closing each page";

/// The folder holding this build's book, written first when it is not
/// there yet.
///
/// # Errors
/// When the system names no cache folder, or the book cannot be written
/// there.
pub fn root() -> io::Result<PathBuf> {
	let base = stencil_os::user::Env::current()
		.cache_dir("Tern")
		.ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))?
		.join("manual");
	let name = format!("{:016x}", hash());
	let root = base.join(&name);
	if root.is_dir() {
		return Ok(root);
	}
	fs::create_dir_all(&base)?;
	// Written aside and moved in whole: a book that is there is complete.
	let staging = base.join(format!(".{name}-{}", std::process::id()));
	if let Err(error) = write(&staging).and_then(|()| fs::rename(&staging, &root)) {
		let _ = fs::remove_dir_all(&staging);
		// Unless another Tern moved its copy in meanwhile.
		if !root.is_dir() {
			return Err(error);
		}
	}
	for entry in fs::read_dir(&base).into_iter().flatten().flatten() {
		let other = entry.file_name();
		let other = other.to_string_lossy();
		// Another Tern's book being written starts with a dot.
		if other != name && !other.starts_with('.') {
			let _ = fs::remove_dir_all(entry.path());
		}
	}
	Ok(root)
}

/// `page`'s file in the book at `root`.
#[must_use]
pub fn file(root: &Path, page: &Page) -> PathBuf {
	let mut path = root.to_path_buf();
	path.extend(page.path.split('/'));
	path.as_mut_os_string().push(".md");
	path
}

/// The contents page of the book at `root`.
#[must_use]
pub fn contents(root: &Path) -> PathBuf {
	root.join(format!("{CONTENTS}.md"))
}

/// The hash naming this build's book: its pages and what it adds to them.
fn hash() -> u64 {
	let mut hasher = stencil_hash::StableHasher::new();
	let pages = tern_docs::pages()
		.iter()
		.flat_map(|page| [page.path, page.title, page.part, page.text]);
	for text in std::iter::once(ADDED).chain(pages) {
		hasher.update(text.as_bytes());
		hasher.update(&[0]);
	}
	hasher.digest()
}

/// Writes the book into folder `dir`.
fn write(dir: &Path) -> io::Result<()> {
	let pages = tern_docs::pages();
	let mut text = String::new();
	for (at, page) in pages.iter().enumerate() {
		text.clear();
		// Only added after the page: its lines keep their numbers, which the
		// search's hits name.
		text.push_str(page.text.trim_end());
		text.push_str("\n\n---\n\n");
		let up = "../".repeat(page.path.matches('/').count());
		if let Some(before) = at.checked_sub(1).and_then(|at| pages.get(at)) {
			text.push_str("← ");
			link(&mut text, before.title, &up, before.path);
			text.push_str(" · ");
		}
		link(&mut text, "Contents", &up, CONTENTS);
		if let Some(after) = pages.get(at + 1) {
			text.push_str(" · ");
			link(&mut text, after.title, &up, after.path);
			text.push_str(" →");
		}
		text.push('\n');
		put(&file(dir, page), &text)?;
	}
	text.clear();
	text.push_str("# Contents\n");
	let mut part = None;
	for page in pages {
		if part != Some(page.part) {
			part = Some(page.part);
			text.push('\n');
			if !page.part.is_empty() {
				let _ = write!(text, "## {}\n\n", page.part);
			}
		}
		text.push_str("- ");
		link(&mut text, page.title, "", page.path);
		text.push('\n');
	}
	put(&contents(dir), &text)
}

/// Appends a Markdown link titled `title` to the page at `path` in the book
/// (without `.md`), from a page `up` (`../` once per folder) below its
/// folder.
fn link(out: &mut String, title: &str, up: &str, path: &str) {
	let _ = write!(out, "[{title}]({up}{path}.md)");
}

/// Writes `text` to the file at `path`, read-only.
fn put(path: &Path, text: &str) -> io::Result<()> {
	if let Some(dir) = path.parent() {
		fs::create_dir_all(dir)?;
	}
	fs::write(path, text)?;
	let mut permissions = fs::metadata(path)?.permissions();
	permissions.set_readonly(true);
	fs::set_permissions(path, permissions)
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn each_page_links_its_neighbours_and_the_contents_from_its_folder() {
		let dir = std::env::temp_dir().join(format!("tern-manual-{}", std::process::id()));
		let _ = fs::remove_dir_all(&dir);
		write(&dir).expect("the book is written");
		let pages = tern_docs::pages();
		let nested = pages
			.iter()
			.position(|page| page.path.contains('/'))
			.expect("a page in a folder");
		let page = &pages[nested];
		let text = fs::read_to_string(file(&dir, page)).expect("the page's file");
		assert!(text.starts_with(page.text.trim_end()), "the page's own lines come first");
		let footer = text.lines().last().expect("a closing line");
		for neighbour in [nested - 1, nested + 1]
			.into_iter()
			.filter_map(|at| pages.get(at))
		{
			let target = format!("(../{}.md)", neighbour.path);
			assert!(footer.contains(&target), "{target} in {footer:?}");
			assert!(file(&dir, neighbour).is_file());
		}
		assert!(footer.contains("[Contents](../contents.md)"), "{footer:?}");
		let listed = fs::read_to_string(contents(&dir)).expect("the contents");
		for page in pages {
			assert!(listed.contains(&format!("]({}.md)", page.path)), "{} listed", page.path);
		}
		assert!(
			fs::metadata(file(&dir, page))
				.expect("the page's file")
				.permissions()
				.readonly()
		);
		let _ = fs::remove_dir_all(&dir);
	}
}
