//! Shell services: opening URLs with other apps and showing files in the
//! Files app (the trash is [`stencil_os::trash`]).

use std::path::Path;

use objc2::{msg_send, runtime::AnyObject};
use objc2_foundation::{NSDictionary, NSString, NSURL};

use super::uikit;
use crate::HostError;

/// Opens `url` with the app that handles its scheme.
pub fn open_url(url: &str) -> Result<(), HostError> {
	let Some(url) = NSURL::URLWithString(&NSString::from_str(url)) else {
		return Err(HostError::Failed(stencil_i18n::tr!("shell.not_url", url = url)));
	};
	tracing::debug!("opening a url with another app");
	let options = NSDictionary::<NSString, AnyObject>::new();
	// SAFETY: `openURL:options:completionHandler:` takes a URL, an options
	// dictionary and an optional completion block.
	let _: () = unsafe {
		msg_send![
			&*uikit::application(),
			openURL: &*url,
			options: &*options,
			completionHandler: std::ptr::null::<AnyObject>()
		]
	};
	Ok(())
}

/// Shows `path` in the Files app (`shareddocuments:` URLs).
pub fn reveal(path: &Path) -> Result<(), HostError> {
	if !path.exists() {
		return Err(HostError::Failed(stencil_i18n::tr!(
			"shell.no_such_file",
			path = path.to_string_lossy()
		)));
	}
	let file = NSURL::from_file_path(path).ok_or_else(|| {
		HostError::Failed(stencil_i18n::tr!("shell.not_file_url", path = path.to_string_lossy()))
	})?;
	let address = file.absoluteString().map_or_default(|a| a.to_string());
	let files = address.replacen("file://", "shareddocuments://", 1);
	open_url(&files)
}
