//! Whether the daemon runs elevated, which decides its pipe's name, and at
//! high integrity, which decides its pipe's integrity label. Whose a
//! process or a file is: `stencil_os::sid`.

use std::{
	io,
	os::windows::io::{AsRawHandle as _, FromRawHandle as _, OwnedHandle},
	ptr,
};

use windows_sys::Win32::{
	Foundation::HANDLE,
	Security::{
		GetSidSubAuthority, GetSidSubAuthorityCount, GetTokenInformation, TOKEN_ELEVATION,
		TOKEN_INFORMATION_CLASS, TOKEN_MANDATORY_LABEL, TOKEN_QUERY, TokenElevation,
		TokenIntegrityLevel,
	},
	System::Threading::{GetCurrentProcess, OpenProcessToken},
};

/// `SECURITY_MANDATORY_HIGH_RID`: the high integrity level's RID.
const HIGH_RID: u32 = 0x3000;

/// Whether this process runs elevated (Run as administrator, or an
/// administrator account UAC doesn't split): its programs then have the
/// administrator's rights, which a daemon the user's other processes
/// started never has. Asked once.
pub(in crate::daemon) fn elevated() -> bool {
	static ELEVATED: std::sync::LazyLock<bool> = std::sync::LazyLock::new(|| {
		let mut elevation = TOKEN_ELEVATION { TokenIsElevated: 0 };
		token_info(TokenElevation, (&raw mut elevation).cast(), size_of::<TOKEN_ELEVATION>())
			.is_some_and(|()| elevation.TokenIsElevated != 0)
	});
	*ELEVATED
}

/// Whether this process's token is of high integrity (or above), the only
/// one that may label what it creates high integrity: an elevated token
/// need not be (a non-administrator holding some privilege is reported
/// elevated at medium integrity), and creating a pipe labeled above the
/// token's level fails with `ERROR_PRIVILEGE_NOT_HELD` (tern-sdk#499).
/// Asked once.
pub(in crate::daemon) fn high_integrity() -> bool {
	static HIGH: std::sync::LazyLock<bool> = std::sync::LazyLock::new(|| {
		// A TOKEN_MANDATORY_LABEL followed by its SID (at most 68 bytes).
		let mut buf = [0u64; 16];
		if token_info(TokenIntegrityLevel, buf.as_mut_ptr().cast(), size_of_val(&buf)).is_none() {
			return false;
		}
		// SAFETY: GetTokenInformation filled `buf` with a TOKEN_MANDATORY_LABEL
		// whose SID lies within it; an integrity SID has one sub-authority,
		// its RID.
		unsafe {
			let label = &*buf.as_ptr().cast::<TOKEN_MANDATORY_LABEL>();
			let sid = label.Label.Sid;
			let count = u32::from(*GetSidSubAuthorityCount(sid));
			count > 0 && *GetSidSubAuthority(sid, count - 1) >= HIGH_RID
		}
	});
	*HIGH
}

/// Reads token information `class` of this process into `out` (`len`
/// bytes); `None`, logged, when it cannot.
fn token_info(
	class: TOKEN_INFORMATION_CLASS,
	out: *mut core::ffi::c_void,
	len: usize,
) -> Option<()> {
	let mut token: HANDLE = ptr::null_mut();
	// SAFETY: the pseudo handle for this process needs no closing, and an
	// out-parameter.
	if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &raw mut token) } == 0 {
		tracing::warn!(error = %io::Error::last_os_error(), "cannot open this process's token");
		return None;
	}
	// SAFETY: a fresh handle nothing else owns.
	let token = unsafe { OwnedHandle::from_raw_handle(token) };
	let mut written = 0u32;
	// SAFETY: `out` holds `len` bytes for the class the caller asks for,
	// `written` an out-parameter.
	let ok = unsafe {
		GetTokenInformation(token.as_raw_handle(), class, out, len as u32, &raw mut written)
	};
	if ok == 0 {
		tracing::warn!(error = %io::Error::last_os_error(), class, "cannot read this process's token");
		return None;
	}
	Some(())
}
