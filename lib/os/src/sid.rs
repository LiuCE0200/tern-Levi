//! Windows user identities (SIDs): whose a process or a file is.
//!
//! [`User`] names a process's user (this one's, or another's by pid), which
//! a named pipe's DACL admits and its server is checked against;
//! [`crate::fs::owned_by_me`] compares a file's owner with it.

use std::{
	io,
	os::windows::io::{AsRawHandle as _, FromRawHandle as _, OwnedHandle},
	ptr,
};

use windows_sys::Win32::{
	Foundation::{HANDLE, LocalFree},
	Security::{
		Authorization::ConvertSidToStringSidW, EqualSid, GetTokenInformation, PSID, TOKEN_QUERY,
		TOKEN_USER, TokenUser,
	},
	System::Threading::{
		GetCurrentProcess, OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION,
	},
};

/// A user, as a process token names it: the token's `TOKEN_USER` (the SID
/// follows it in the same buffer, 8-byte aligned).
pub struct User(Box<[u64]>);

impl User {
	/// The user this process runs as.
	///
	/// # Errors
	/// When the process token cannot be read.
	pub fn current() -> io::Result<Self> {
		// SAFETY: the pseudo handle for this process needs no closing.
		Self::of(unsafe { GetCurrentProcess() })
	}

	/// The user process `pid` runs as: whose server a pipe client reached.
	///
	/// # Errors
	/// When the process cannot be opened or its token read.
	pub fn of_process(pid: u32) -> io::Result<Self> {
		// SAFETY: opens a query-only handle; checked below.
		let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
		if process.is_null() {
			return Err(io::Error::last_os_error());
		}
		// SAFETY: a fresh handle nothing else owns.
		let process = unsafe { OwnedHandle::from_raw_handle(process) };
		Self::of(process.as_raw_handle())
	}

	/// The user of the process `process` is a handle to.
	fn of(process: HANDLE) -> io::Result<Self> {
		let mut token: HANDLE = ptr::null_mut();
		// SAFETY: a process handle with query access and an out-parameter.
		if unsafe { OpenProcessToken(process, TOKEN_QUERY, &raw mut token) } == 0 {
			return Err(io::Error::last_os_error());
		}
		// SAFETY: a fresh handle nothing else owns.
		let token = unsafe { OwnedHandle::from_raw_handle(token) };
		let mut len = 0u32;
		// SAFETY: asks for the size only: no buffer, and `len` receives it.
		unsafe {
			GetTokenInformation(token.as_raw_handle(), TokenUser, ptr::null_mut(), 0, &raw mut len)
		};
		if len == 0 {
			return Err(io::Error::last_os_error());
		}
		let mut buf = vec![0u64; (len as usize).div_ceil(8)].into_boxed_slice();
		// SAFETY: `buf` holds at least `len` bytes, aligned for TOKEN_USER.
		let ok = unsafe {
			GetTokenInformation(
				token.as_raw_handle(),
				TokenUser,
				buf.as_mut_ptr().cast(),
				len,
				&raw mut len,
			)
		};
		if ok == 0 {
			return Err(io::Error::last_os_error());
		}
		Ok(Self(buf))
	}

	/// Its SID (pointing into `self`).
	fn sid(&self) -> PSID {
		// SAFETY: the buffer starts with the TOKEN_USER the token wrote.
		unsafe { (*self.0.as_ptr().cast::<TOKEN_USER>()).User.Sid }
	}

	/// Whether `sid` names this user.
	pub(crate) fn is(&self, sid: PSID) -> bool {
		// SAFETY: two valid SIDs.
		unsafe { EqualSid(self.sid(), sid) != 0 }
	}

	/// Whether `other` is the same user.
	pub fn same(&self, other: &Self) -> bool {
		self.is(other.sid())
	}

	/// Its SID as a string (`S-1-5-21-…`), for a security descriptor.
	///
	/// # Errors
	/// When it cannot be converted.
	pub fn sid_string(&self) -> io::Result<String> {
		let mut text: *mut u16 = ptr::null_mut();
		// SAFETY: a valid SID and an out-parameter the call allocates with
		// LocalAlloc.
		if unsafe { ConvertSidToStringSidW(self.sid(), &raw mut text) } == 0 {
			return Err(io::Error::last_os_error());
		}
		let mut len = 0;
		// SAFETY: `text` is the NUL-terminated string the call allocated;
		// reading stops at its NUL.
		while unsafe { *text.add(len) } != 0 {
			len += 1;
		}
		// SAFETY: `len` UTF-16 units precede the NUL.
		let string = String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(text, len) });
		// SAFETY: allocated by the call above, freed once.
		unsafe { LocalFree(text.cast()) };
		Ok(string)
	}
}
