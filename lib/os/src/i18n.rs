stencil_i18n::catalog! {
	domain: "stencil-os",
	files: ["locales/messages.toml"],
}

#[cfg(test)]
mod tests {
	use super::CATALOG;

	#[test]
	fn validates_catalog() {
		CATALOG.validate().unwrap();
	}

	#[cfg(unix)]
	#[test]
	fn descriptor_error_uses_active_locale() {
		use std::{io, os::unix::net::UnixStream};

		use stencil_i18n::{Locale, with_locale};

		let (socket, _peer) = UnixStream::pair().unwrap();
		let invalid = || {
			let error = crate::fd::send(&socket, &[], &[]).unwrap_err();
			assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
			error.to_string()
		};
		assert_eq!(
			with_locale(Locale::EN, invalid),
			"descriptors go with 1 byte at least, at most MAX_FDS of them"
		);
		let pseudo = with_locale(Locale::EN_XA, invalid);
		assert!(pseudo.starts_with('[') && !pseudo.contains("descriptors"), "{pseudo}");
		assert!(pseudo.contains("MAX_FDS"), "{pseudo}");
	}

	#[cfg(unix)]
	#[test]
	fn signal_error_uses_active_locale() {
		use std::io;

		use stencil_i18n::{Locale, with_locale};

		use crate::process::{Signal, signal};

		let invalid = || {
			let error = signal(0, Signal::Terminate).unwrap_err();
			assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
			error.to_string()
		};
		assert_eq!(with_locale(Locale::EN, invalid), "pid out of range");
		let pseudo = with_locale(Locale::EN_XA, invalid);
		assert!(pseudo.starts_with('[') && !pseudo.contains("out of range"), "{pseudo}");
	}
}
