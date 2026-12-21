//! A submitted draft as `session/prompt` content blocks: its text, `@path`
//! mentions as embedded text resources or resource links, and images (typed
//! paths and pasted attachments).

use std::{
	collections::HashSet,
	fs,
	path::{Path, PathBuf},
};

use stencil_acp::acp::{
	self, ContentBlock, EmbeddedResource, EmbeddedResourceResource, ImageContent, ResourceLink,
	TextContent, TextResourceContents,
};
use stencil_encoding::base64::{Engine as _, STANDARD};
use stencil_filetype::FileType;
use stencil_image::Format;

use crate::composer::Attachment;

/// The largest `@file` embedded as a text resource; bigger ones are linked.
const EMBED_MAX: u64 = 256 * 1024;

/// A prompt's blocks and what happened to its images.
#[derive(Clone, Debug)]
pub struct Prompt {
	/// The `session/prompt` content: text, resource links, images.
	pub blocks:  Vec<ContentBlock>,
	/// One optional preview blob per image block, in send order.
	pub images:  Vec<Option<String>>,
	/// The images found but left out: the agent doesn't take images.
	pub dropped: usize,
}

/// The blocks for draft `text` typed in `cwd` with pasted `attachments`.
///
/// - The text itself, as typed.
/// - Each `@path` (or `@'quoted path'`) naming something under `cwd`: when
///   `caps.embedded_context` and it is a UTF-8 file of at most 256 KiB, a
///   text `resource` `{uri, text, mimeType}`; else a `resource_link`
///   `{uri: "file://<abs>", name: <rel>}`.
/// - Each existing absolute path to a raster image supported by this build —
///   bare, backslash-escaped as Tern types dropped files, or quoted — and each
///   attachment: an `image` when `caps.image`, else counted in
///   [`Prompt::dropped`].
///
/// Paths that don't exist (or can't be read) are left as text only.
pub fn build(
	text: &str,
	cwd: &Path,
	attachments: Vec<Attachment>,
	caps: &acp::PromptCapabilities,
) -> Prompt {
	let images_ok = caps.image;
	let mut prompt = Prompt { blocks: Vec::new(), images: Vec::new(), dropped: 0 };
	if !text.trim().is_empty() {
		prompt
			.blocks
			.push(ContentBlock::Text(TextContent::new(text)));
	}
	let root = fs::canonicalize(cwd).ok();
	let mut links = HashSet::new();
	let mut paths = Vec::new();
	for word in words(text) {
		if let Some(rel) = word.strip_prefix('@') {
			let Some(root) = &root else {
				continue;
			};
			let Ok(abs) = fs::canonicalize(root.join(rel)) else {
				continue;
			};
			let Ok(name) = abs.strip_prefix(root) else {
				continue;
			};
			if name.is_empty() || !links.insert(abs.clone()) {
				continue;
			}
			let Some(uri) = stencil_os::path::file_url(&abs) else {
				continue;
			};
			let block = if let Some(text) = caps.embedded_context.then(|| embeddable(&abs)).flatten() {
				let contents = TextResourceContents::new(text, uri).mime_type(text_mime(&abs));
				ContentBlock::Resource(EmbeddedResource::new(
					EmbeddedResourceResource::TextResourceContents(contents),
				))
			} else {
				let name = name.to_string_lossy().replace('\\', "/");
				ContentBlock::ResourceLink(ResourceLink::new(name, uri))
			};
			prompt.blocks.push(block);
		} else if let Some(image) = image_path(&word)
			&& !paths.contains(&image)
		{
			paths.push(image);
		}
	}
	let typed = paths.iter().filter_map(|(path, kind)| {
		let mime = kind.mime();
		if !images_ok {
			return Some(Attachment::new(Vec::new(), mime.to_owned()));
		}
		match fs::read(path) {
			Ok(data) => Some(Attachment::new(data, mime.to_owned())),
			Err(error) => {
				tracing::debug!(%error, path = %path.display(), "a typed image is unreadable");
				None
			},
		}
	});
	for Attachment { data, mime, preview } in typed.chain(attachments) {
		if images_ok {
			let image = ImageContent::new(STANDARD.encode(data), mime);
			prompt.blocks.push(ContentBlock::Image(image));
			prompt.images.push(preview.map(|p| p.blob));
		} else {
			prompt.dropped += 1;
		}
	}
	prompt
}

/// `path`'s text when it is a regular UTF-8 file of at most [`EMBED_MAX`]
/// bytes.
fn embeddable(path: &Path) -> Option<String> {
	let meta = fs::metadata(path).ok()?;
	if !meta.is_file() || meta.len() > EMBED_MAX {
		return None;
	}
	match fs::read(path) {
		Ok(data) => String::from_utf8(data).ok(),
		Err(error) => {
			tracing::debug!(%error, path = %path.display(), "a mentioned file is unreadable");
			None
		},
	}
}

/// The MIME type of embedded UTF-8 text; don't advertise a binary format
/// merely because a text file has its extension.
fn text_mime(path: &Path) -> String {
	FileType::from_path(path)
		.filter(|kind| kind.is_text())
		.unwrap_or(FileType::PlainText)
		.mime()
		.to_owned()
}

/// The candidate words of `text`: `@` mentions and absolute paths, starting
/// at a word start, unquoted and unescaped. Plain words are skipped so an
/// apostrophe in prose never opens a quote.
fn words(text: &str) -> Vec<String> {
	let mut out = Vec::new();
	let mut rest = text;
	while let Some(start) = rest.find(|c: char| !c.is_whitespace()) {
		rest = &rest[start..];
		let (mention, body) = match rest.strip_prefix('@') {
			Some(body) => (true, body),
			None => (false, rest),
		};
		let path_like = mention || body.starts_with(['/', '\\', '\'', '"']) || drive(body);
		let parsed = path_like.then(|| word(body)).flatten();
		let end = match parsed {
			Some((word, len)) => {
				out.push(if mention { format!("@{word}") } else { word });
				// Windows paths typed as they are: their backslashes are
				// separators.
				if !mention && body.starts_with(|c: char| c.is_ascii_alphabetic()) {
					out.push(body[..len].to_owned());
				}
				rest.len() - body.len() + len
			},
			None => rest.find(char::is_whitespace).unwrap_or(rest.len()),
		};
		rest = &rest[end..];
	}
	out
}

/// Whether `s` starts with a Windows drive (`C:\`, `C:/`).
const fn drive(s: &str) -> bool {
	let b = s.as_bytes();
	b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && matches!(b[2], b'\\' | b'/')
}

/// The shell word at the start of `s` (backslash escapes, `'…'` and `"…"`
/// quoting) and its length; `None` when a quote isn't closed.
fn word(s: &str) -> Option<(String, usize)> {
	let mut out = String::new();
	let mut chars = s.char_indices();
	while let Some((i, c)) = chars.next() {
		match c {
			c if c.is_whitespace() => return Some((out, i)),
			'\\' => out.extend(chars.next().map(|(_, c)| c)),
			'\'' => loop {
				match chars.next()? {
					(_, '\'') => break,
					(_, c) => out.push(c),
				}
			},
			'"' => loop {
				match chars.next()? {
					(_, '"') => break,
					(_, '\\') => {
						let (_, c) = chars.next()?;
						if !matches!(c, '"' | '\\' | '$' | '`') {
							out.push('\\');
						}
						out.push(c);
					},
					(_, c) => out.push(c),
				}
			},
			c => out.push(c),
		}
	}
	Some((out, s.len()))
}

/// `word` as an existing absolute image file, trailing punctuation allowed.
fn image_path(word: &str) -> Option<(PathBuf, FileType)> {
	let trimmed = word.trim_end_matches(['.', ',', ';', ':', '!', '?', ')']);
	std::iter::once(word)
		.chain((trimmed != word).then_some(trimmed))
		.map(Path::new)
		.find_map(|path| {
			if !path.is_absolute() {
				return None;
			}
			let kind = FileType::from_path(path)?;
			(Format::from_file_type(kind).is_some() && path.is_file()).then(|| (path.to_owned(), kind))
		})
}

#[cfg(test)]
mod tests {
	use super::*;

	fn image(block: &ContentBlock) -> Option<(&str, &str)> {
		match block {
			ContentBlock::Image(image) => Some((&image.data, &image.mime_type)),
			_ => None,
		}
	}

	#[test]
	fn typed_image_paths_and_mentions_become_blocks() {
		let dir = tempfile::tempdir().unwrap();
		let root = fs::canonicalize(dir.path()).unwrap();
		fs::create_dir(root.join("my shots")).unwrap();
		fs::write(root.join("my shots/a b.png"), b"png").unwrap();
		fs::write(root.join("c.JPG"), b"jpg").unwrap();
		fs::write(root.join("vector.svg"), b"<svg/>").unwrap();
		fs::write(root.join("photo.tiff"), b"tiff").unwrap();
		fs::create_dir(root.join("src")).unwrap();
		fs::write(root.join("src/main.rs"), b"fn main() {}").unwrap();
		let escaped = root
			.join("my shots/a b.png")
			.display()
			.to_string()
			.replace(' ', "\\ ");
		let quoted = format!("'{}'", root.join("c.JPG").display());
		let missing = root.join("gone.png").display().to_string();
		let text = format!(
			"don't look at {escaped} and \"{}\", {quoted}. {missing} '{}' '{}' @src/main.rs @nope.rs \
			 @../outside",
			root.join("c.JPG").display(),
			root.join("vector.svg").display(),
			root.join("photo.tiff").display()
		);
		let pasted = Attachment::new(b"gif".to_vec(), "image/gif".into());
		let caps = acp::PromptCapabilities::new().image(true);
		let prompt = build(&text, &root, vec![pasted.clone()], &caps);

		let ContentBlock::Text(first) = &prompt.blocks[0] else {
			panic!("the text comes first: {:?}", prompt.blocks);
		};
		assert_eq!(first.text, text);
		let links: Vec<_> = prompt
			.blocks
			.iter()
			.filter_map(|b| match b {
				ContentBlock::ResourceLink(link) => Some((link.name.as_str(), link.uri.as_str())),
				_ => None,
			})
			.collect();
		let uri = format!("file://{}", root.join("src/main.rs").display());
		assert_eq!(links, [("src/main.rs", uri.as_str())]);
		let images: Vec<_> = prompt.blocks.iter().filter_map(image).collect();
		assert_eq!(images, [
			(STANDARD.encode(b"png").as_str(), "image/png"),
			(STANDARD.encode(b"jpg").as_str(), "image/jpeg"),
			(STANDARD.encode(b"tiff").as_str(), "image/tiff"),
			(STANDARD.encode(b"gif").as_str(), "image/gif"),
		]);
		assert_eq!((prompt.images.len(), prompt.dropped), (4, 0));

		let without = build(&text, &root, vec![pasted], &acp::PromptCapabilities::new());
		assert_eq!(without.blocks.iter().filter_map(image).count(), 0);
		assert_eq!((without.images.len(), without.dropped), (0, 4));
	}

	#[test]
	fn mentions_embed_small_text_files_when_the_agent_takes_them() {
		let dir = tempfile::tempdir().unwrap();
		let root = fs::canonicalize(dir.path()).unwrap();
		fs::create_dir(root.join("src")).unwrap();
		fs::write(root.join("src/lib.rs"), "pub fn f() {}\n").unwrap();
		fs::write(root.join("big.txt"), "x".repeat(300 * 1024)).unwrap();
		fs::write(root.join("blob.bin"), [0xff, 0xfe, 0x00, 0x80]).unwrap();
		let text = "see @src/lib.rs @big.txt @blob.bin @src";
		let url = |rel: &str| format!("file://{}", root.join(rel).display());

		let caps = acp::PromptCapabilities::new().embedded_context(true);
		let prompt = build(text, &root, Vec::new(), &caps);
		assert!(matches!(&prompt.blocks[0], ContentBlock::Text(first) if first.text == text));
		let ContentBlock::Resource(embedded) = &prompt.blocks[1] else {
			panic!("the text file is embedded: {:?}", prompt.blocks);
		};
		let EmbeddedResourceResource::TextResourceContents(contents) = &embedded.resource else {
			panic!("as a text resource: {embedded:?}");
		};
		assert_eq!(
			(contents.uri.as_str(), contents.text.as_str(), contents.mime_type.as_deref()),
			(url("src/lib.rs").as_str(), "pub fn f() {}\n", Some("text/x-rust"))
		);
		let links: Vec<_> = prompt.blocks[2..]
			.iter()
			.map(|block| match block {
				ContentBlock::ResourceLink(link) => link.name.as_str(),
				other => panic!("big, binary and directory mentions stay links: {other:?}"),
			})
			.collect();
		assert_eq!(links, ["big.txt", "blob.bin", "src"]);

		let off = build(text, &root, Vec::new(), &acp::PromptCapabilities::new());
		assert!(
			off.blocks[1..]
				.iter()
				.all(|block| matches!(block, ContentBlock::ResourceLink(_)))
		);
		assert_eq!(off.blocks.len(), 5);
	}
}
