//! User names for process owners, resolved once per user id and cached.

use std::collections::HashMap;

use sysinfo::Uid;

/// User id → name cache (`None`: the id has no name).
#[derive(Default)]
pub struct Users {
	names: HashMap<Uid, Option<String>>,
}

impl Users {
	/// The name of user `uid`.
	pub fn name(&mut self, uid: &Uid) -> Option<String> {
		if let Some(name) = self.names.get(uid) {
			return name.clone();
		}
		let name = lookup(uid);
		self.names.insert(uid.clone(), name.clone());
		name
	}
}

/// The passwd entry's name of `uid`.
#[cfg(unix)]
fn lookup(uid: &Uid) -> Option<String> {
	stencil_os::user::Account::of(**uid).map(|account| account.name)
}

/// The account name of the SID `uid` (`SYSTEM`, `LOCAL SERVICE`, a user…).
#[cfg(windows)]
fn lookup(uid: &Uid) -> Option<String> {
	use windows_sys::Win32::{
		Foundation::LocalFree,
		Security::{Authorization::ConvertStringSidToSidW, LookupAccountSidW, PSID},
	};

	let text: Vec<u16> = uid.to_string().encode_utf16().chain([0]).collect();
	let mut sid: PSID = std::ptr::null_mut();
	// SAFETY: `text` is NUL-terminated; `sid` receives a LocalAlloc'd SID.
	if unsafe { ConvertStringSidToSidW(text.as_ptr(), &mut sid) } == 0 {
		return None;
	}
	let mut name = [0u16; 256];
	let mut domain = [0u16; 256];
	let mut name_len = name.len() as u32;
	let mut domain_len = domain.len() as u32;
	let mut kind = 0;
	// SAFETY: buffers and their lengths match; `sid` is valid until freed below.
	let ok = unsafe {
		LookupAccountSidW(
			std::ptr::null(),
			sid,
			name.as_mut_ptr(),
			&mut name_len,
			domain.as_mut_ptr(),
			&mut domain_len,
			&mut kind,
		)
	};
	// SAFETY: `sid` came from ConvertStringSidToSidW, which documents LocalFree.
	unsafe { LocalFree(sid) };
	(ok != 0).then(|| String::from_utf16_lossy(&name[..name_len as usize]))
}
