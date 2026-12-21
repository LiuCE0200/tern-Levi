//! Localized messages and startup system locale setup for `stencil-window`.

use std::sync::Once;

stencil_i18n::catalog! {
	domain: "stencil-window",
	files: ["locales/messages.toml", "locales/system.toml"],
}

/// Initializes system locale preferences and number separators once per
/// process.
pub fn init_system_locale() {
	static INIT: Once = Once::new();
	INIT.call_once(|| {
		init();
		read_system_locale();
	});
}

/// Refreshes browser or OS conventions without changing the application's
/// language choice.
pub fn read_system_locale() {
	stencil_i18n::set_system_locales(stencil_platform::preferred_languages());
	stencil_i18n::set_system_separators(stencil_platform::number_format().map(|format| {
		stencil_i18n::NumberSeparators { decimal: format.decimal, group: format.group }
	}));
}

#[cfg(test)]
mod tests {
	use stencil_i18n::{Locale, with_locale};

	#[test]
	fn catalog_validates() {
		super::CATALOG.validate().unwrap();
	}

	#[test]
	fn english_and_pseudo_locale() {
		let text = || stencil_i18n::tr!("gpu.unavailable", error = "detail");
		assert_eq!(with_locale(Locale::EN, text), "no GPU: detail");
		let pseudo = with_locale(Locale::EN_XA, text);
		assert!(pseudo.starts_with('['), "{pseudo}");
		assert_ne!(pseudo, "no GPU: detail");
	}
}
