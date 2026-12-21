//! The permission guide (port of `PermissionGuides` and
//! `GlobalInputMonitor`'s permission handling).
//!
//! When the pet comes out it asks for Accessibility, then Input Monitoring,
//! when the global input monitor lacks either (the system prompt plus
//! Swift's guide alert, once); the runtime keeps retrying the monitor until
//! both are granted. The permissions are Tern's: the pet runs in its
//! process.

#[cfg(target_os = "macos")]
use stencil_window::system::{DialogResult, Permission};

use super::Pet;

/// The Accessibility guide alert (Swift's text and buttons).
#[cfg(target_os = "macos")]
fn accessibility_guide() -> stencil_window::system::MessageBox {
	use stencil_i18n::tr;
	let buttons = [
		tr!("permissions.open_accessibility"),
		tr!("permissions.open_input_monitoring"),
		tr!("permissions.later"),
	];
	let cancel = Some(buttons.len() - 1);
	stencil_window::system::MessageBox {
		message: tr!("permissions.title").into_owned(),
		detail: Some(tr!("permissions.detail").into_owned()),
		buttons: buttons.map(std::borrow::Cow::into_owned).into(),
		default: 0,
		cancel,
		..stencil_window::system::MessageBox::default()
	}
}

/// The settings pane the guide's button `index` opens, if any.
#[cfg(target_os = "macos")]
const fn guide_pane(index: usize) -> Option<Permission> {
	match index {
		0 => Some(Permission::Accessibility),
		1 => Some(Permission::InputMonitoring),
		_ => None,
	}
}

impl Pet {
	/// Asks for the input monitor's permissions when the pet comes out
	/// (macOS gates them; other hosts have no such gate).
	#[cfg(target_os = "macos")]
	pub(super) fn check_permissions(&mut self) {
		// Swift prompts for Accessibility first and Input Monitoring only
		// once that is granted; the guide shows once either way.
		let missing = [Permission::Accessibility, Permission::InputMonitoring]
			.into_iter()
			.find(|p| self.system.permission(*p) == Some(false));
		if let Some(permission) = missing {
			self.system.request_permission(permission);
			// The guide's answer opens the settings pane its button names.
			self
				.system
				.message_box_then(accessibility_guide(), |pet: &mut Self, result| {
					if let DialogResult::Message { button, .. } = result
						&& let Some(permission) = guide_pane(button)
					{
						pet.system.open_permission_settings(permission);
					}
				});
		}
	}
}
