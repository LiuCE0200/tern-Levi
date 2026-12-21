//! Toast notifications through `WinRT` (`Windows.UI.Notifications`) for an
//! unpackaged app.
//!
//! Toasts need an `AppUserModelID`.
//! [`set_app_id`](super::taskbar::set_app_id) gives the process the app's id
//! ([`app_identity`]) at startup; the first notification
//! registers it for the user (`HKCU\Software\Classes\AppUserModelId\<id>`
//! with the app's display name and icon), which lets an app without a
//! package or Start-menu shortcut post toasts. Windows asks for no
//! permission: the user turns an app's notifications off in Settings, where
//! posts are then silently dropped.
//!
//! Each toast is tagged with its notification id (hashed when longer than
//! the 64 characters a tag holds) in a group per window, so posting an id
//! again replaces its toast and the window's toasts go away with it.
//! Clicks arrive through the toast's `Activated` event on a `WinRT` thread,
//! which posts them to the window ([`WM_TOAST`]); they are only reported
//! while the app runs (no COM activator relaunches it).

use std::{cell::RefCell, fmt::Write, fs, path::PathBuf};

use windows::{
	Data::Xml::Dom::XmlDocument,
	Foundation::TypedEventHandler,
	UI::Notifications::{
		ToastActivatedEventArgs, ToastNotification, ToastNotificationManager, ToastNotifier,
	},
};
use windows_core::{HSTRING, IInspectable, Interface};
use windows_sys::Win32::{
	Foundation::{HWND, LPARAM},
	System::Registry::{HKEY_CURRENT_USER, REG_SZ, RegSetKeyValueW},
	UI::WindowsAndMessaging::PostMessageW,
};

use super::{menu::wide, window::WM_TOAST};
use crate::{Event, HostError, Notification, NotificationAction, app_identity};

/// Most characters a toast's tag or group holds.
const MAX_TAG: usize = 64;
/// The `launch` argument of a click on the toast itself.
const LAUNCH: &str = "n";
/// The prefix of an action button's `arguments` (followed by its id).
const ACTION: &str = "a:";

/// The process's `AppUserModelID`: the app's reverse-DNS id.
fn app_id() -> &'static str {
	&app_identity().id
}

/// Registers [`app_id`] for the current user with `name` as its display
/// name (the toasts' header and the Settings entry) and the app's icon, if
/// any, as its logo ([`icon_file`]; toasts post without it when it can't be
/// written).
fn register(name: &str) -> Result<(), HostError> {
	set_value("DisplayName", name)?;
	if let Some(icon) = icon_file() {
		let _ = set_value("IconUri", &icon.to_string_lossy());
	}
	Ok(())
}

/// The app's icon as a PNG file for toasts: `icon.png` in the app's state
/// folder (`%LOCALAPPDATA%\<app id>`), rewritten on every registration so a
/// new build's icon replaces an old one.
fn icon_file() -> Option<PathBuf> {
	let png = app_identity().icon?.png_for(256);
	let dir = stencil_os::user::Env::current().state_dir(app_id())?;
	let path = dir.join("icon.png");
	fs::create_dir_all(&dir)
		.inspect_err(|e| tracing::warn!(error = %e, "cannot create the toast icon folder"))
		.ok()?;
	fs::write(&path, png)
		.inspect_err(|e| tracing::warn!(error = %e, "cannot write the toast icon"))
		.ok()?;
	Some(path)
}

/// Sets the string `name` of the app id's registration to `value`.
fn set_value(name: &str, value: &str) -> Result<(), HostError> {
	let key = wide(&format!(r"Software\Classes\AppUserModelId\{}", app_id()));
	let value = wide(value);
	// SAFETY: every string is NUL-terminated; the data is `value` with its
	// NUL, as `REG_SZ` expects.
	let status = unsafe {
		RegSetKeyValueW(
			HKEY_CURRENT_USER,
			key.as_ptr(),
			wide(name).as_ptr(),
			REG_SZ,
			value.as_ptr().cast(),
			(value.len() * 2) as u32,
		)
	};
	if status == 0 {
		Ok(())
	} else {
		let error = std::io::Error::from_raw_os_error(status as i32);
		tracing::warn!(status, value = name, error = %error, "cannot register the toast app id");
		Err(HostError::Failed(error.to_string()))
	}
}

/// A toast click on its way to the window's thread.
struct Clicked {
	/// The notification's id.
	id:     String,
	/// The action button's id; `None` for the toast itself.
	action: Option<String>,
}

/// One window's toasts.
pub struct Toasts {
	/// The notifier, created (and the app id registered) on the first post.
	notifier: RefCell<Option<ToastNotifier>>,
	/// Posted toasts by notification id, kept alive so their `Activated`
	/// handlers stay attached.
	posted:   RefCell<Vec<(String, ToastNotification)>>,
}

impl Toasts {
	/// No toasts yet.
	pub const fn new() -> Self {
		Self { notifier: RefCell::new(None), posted: RefCell::new(Vec::new()) }
	}

	/// Posts `notification` from `hwnd` (whose clicks it reports), replacing
	/// the toast with the same id; `name` is the app's display name.
	pub fn post(
		&self,
		hwnd: HWND,
		name: &str,
		notification: &Notification,
	) -> Result<(), HostError> {
		let _span = tracing::debug_span!("toast_post").entered();
		let notifier = self.notifier(name)?;
		let toast = toast(hwnd, notification).map_err(|error| {
			tracing::warn!(code = error.code().0, error = %error, "cannot build the toast");
			HostError::Failed(error.message())
		})?;
		notifier.Show(&toast).map_err(|error| {
			tracing::warn!(code = error.code().0, error = %error, "cannot show the toast");
			HostError::Failed(error.message())
		})?;
		tracing::debug!(
			actions = notification.actions.len(),
			silent = notification.silent,
			"toast posted"
		);
		let mut posted = self.posted.borrow_mut();
		posted.retain(|(id, _)| *id != notification.id);
		posted.push((notification.id.clone(), toast));
		Ok(())
	}

	/// The notifier, registering the app id on first use.
	fn notifier(&self, name: &str) -> Result<ToastNotifier, HostError> {
		if let Some(notifier) = self.notifier.borrow().as_ref() {
			return Ok(notifier.clone());
		}
		register(name)?;
		let notifier = ToastNotificationManager::CreateToastNotifierWithId(&HSTRING::from(app_id()))
			.map_err(|error| {
				tracing::warn!(code = error.code().0, error = %error, "cannot create the notifier");
				HostError::Failed(error.message())
			})?;
		self.notifier.replace(Some(notifier.clone()));
		Ok(notifier)
	}

	/// Removes the toast `id` posted from `hwnd` (shown or in the
	/// notification center); no-op when there is none.
	pub fn remove(&self, hwnd: HWND, id: &str) {
		let before = self.posted.borrow().len();
		self.posted.borrow_mut().retain(|(posted, _)| posted != id);
		if self.posted.borrow().len() == before {
			return;
		}
		if let Ok(history) = ToastNotificationManager::History()
			&& let Err(e) = history.RemoveGroupedTagWithId(
				&HSTRING::from(tag(id)),
				&HSTRING::from(group(hwnd)),
				&HSTRING::from(app_id()),
			) {
			tracing::debug!(error = %e, "cannot remove the toast");
		}
	}

	/// Removes every toast `hwnd` posted (the window is closing).
	pub fn clear(&self, hwnd: HWND) {
		if self.posted.take().is_empty() {
			return;
		}
		if let Ok(history) = ToastNotificationManager::History()
			&& let Err(e) =
				history.RemoveGroupWithId(&HSTRING::from(group(hwnd)), &HSTRING::from(app_id()))
		{
			tracing::debug!(error = %e, "cannot remove the window's toasts");
		}
	}
}

/// The toast for `notification`, tagged and grouped for `hwnd`, whose
/// clicks post [`WM_TOAST`] to it.
fn toast(hwnd: HWND, notification: &Notification) -> windows_core::Result<ToastNotification> {
	let content = XmlDocument::new()?;
	content.LoadXml(&HSTRING::from(toast_xml(notification)))?;
	let toast = ToastNotification::CreateToastNotification(&content)?;
	toast.SetTag(&HSTRING::from(tag(&notification.id)))?;
	toast.SetGroup(&HSTRING::from(group(hwnd)))?;
	let id = notification.id.clone();
	let window = hwnd as isize;
	toast.Activated(&TypedEventHandler::<ToastNotification, IInspectable>::new(
		move |_, args| {
			let arguments = args
				.as_ref()
				.and_then(|args| args.cast::<ToastActivatedEventArgs>().ok())
				.and_then(|args| args.Arguments().ok())
				.map_or_default(|arguments| arguments.to_string_lossy());
			let clicked =
				Box::into_raw(Box::new(Clicked { id: id.clone(), action: action(&arguments) }));
			// SAFETY: posting is thread-safe; the window's thread takes the box
			// back in `clicked`, or it is freed here when posting fails.
			unsafe {
				if PostMessageW(window as HWND, WM_TOAST, 0, clicked as LPARAM) == 0 {
					tracing::warn!(
						error = %std::io::Error::last_os_error(),
						"cannot post the toast click to the window"
					);
					drop(Box::from_raw(clicked));
				}
			}
			Ok(())
		},
	))?;
	Ok(toast)
}

/// The event for a [`WM_TOAST`] message's `lParam`.
///
/// # Safety
///
/// `lparam` is the `Clicked` box a toast's `Activated` handler posted, taken
/// exactly once.
pub unsafe fn clicked(lparam: LPARAM) -> Event {
	// SAFETY: per the contract, a leaked `Box<Clicked>`.
	let clicked = unsafe { Box::from_raw(lparam as *mut Clicked) };
	Event::NotificationClicked { id: clicked.id, action: clicked.action }
}

/// The toast XML of `notification`: title and body in the generic template,
/// a button per action (its `arguments` [`ACTION`] and the action id), no
/// sound when silent. The subtitle is not shown.
fn toast_xml(notification: &Notification) -> String {
	let mut xml = format!(
		r#"<toast launch="{LAUNCH}"><visual><binding template="ToastGeneric"><text>{}</text><text>{}</text></binding></visual>"#,
		stencil_xml::value(&notification.title, stencil_xml::Escape::Text),
		stencil_xml::value(&notification.body, stencil_xml::Escape::Text),
	);
	if !notification.actions.is_empty() {
		xml.push_str("<actions>");
		for NotificationAction { id, label, .. } in &notification.actions {
			let _ = write!(
				xml,
				r#"<action content="{}" arguments="{}" activationType="foreground"/>"#,
				stencil_xml::value(label, stencil_xml::Escape::Attribute),
				stencil_xml::value(&format!("{ACTION}{id}"), stencil_xml::Escape::Attribute),
			);
		}
		xml.push_str("</actions>");
	}
	if notification.silent {
		xml.push_str(r#"<audio silent="true"/>"#);
	}
	xml.push_str("</toast>");
	xml
}

/// The action id in a toast's activation `arguments`; `None` for a click on
/// the toast itself.
fn action(arguments: &str) -> Option<String> {
	arguments.strip_prefix(ACTION).map(str::to_owned)
}

/// The toast tag of notification `id`: the id itself when it fits, else
/// `#` and its 64-bit FNV-1a hash.
fn tag(id: &str) -> String {
	if id.encode_utf16().count() <= MAX_TAG {
		return id.to_owned();
	}
	let hash = stencil_hash::fnv1a_64(id.as_bytes());
	format!("#{hash:016x}")
}

/// The toast group of `hwnd`'s notifications.
fn group(hwnd: HWND) -> String {
	format!("w{:x}", hwnd as usize)
}
