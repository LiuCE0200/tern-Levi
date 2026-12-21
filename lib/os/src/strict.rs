//! Who could have written a user's `~/.ssh`: sshd's `StrictModes` as Debian
//! and Ubuntu ship it.
//!
//! Upstream OpenSSH ignores an `authorized_keys` that anyone but its user
//! (or root) could have written, and so does it when `.ssh` or the home
//! holding it could be. Debian's sshd, and with it most Linux hosts, allows
//! one harmless case: write access for a group whose only member is the
//! user — the private group `useradd` makes for every account, which
//! `umask 002` setups hand down to every file and folder. This module follows
//! that rule ([`foreign_writers`]), so a home sshd lets in is let in here too,
//! while write access for others, or for a group anyone else is in, still
//! disqualifies the file.

use std::{ffi::CStr, fs::Metadata, os::unix::fs::MetadataExt as _};

use parking_lot::Mutex;

use crate::{errno, user::Account};

/// Why the file `meta` describes could have been written by someone other
/// than `uid` or root, if it could: another owner, write access for
/// others, or for a group with members besides `uid`.
pub fn foreign_writers(meta: &Metadata, uid: libc::uid_t) -> Option<String> {
	if meta.uid() != uid && meta.uid() != 0 {
		return Some(stencil_i18n::tr!("permissions.owner", uid = meta.uid()));
	}
	if meta.mode() & 0o002 != 0 {
		return Some(stencil_i18n::tr!("permissions.others").into_owned());
	}
	if meta.mode() & 0o020 != 0 && !sole_member(meta.gid(), uid) {
		return Some(stencil_i18n::tr!("permissions.group", gid = meta.gid()));
	}
	None
}

/// Whether `uid` is the one member of group `gid`, through its primary
/// group or the group's member list (a group the database does not know,
/// or a password database that cannot be read through, counts as someone
/// else's).
fn sole_member(gid: libc::gid_t, uid: libc::uid_t) -> bool {
	let (Some(listed), Some(primary)) = (listed_members(gid), primary_members(gid)) else {
		return false;
	};
	let listed: Vec<Option<libc::uid_t>> = listed
		.iter()
		.map(|name| Account::lookup(name).map(|account| account.uid))
		.collect();
	only(uid, &primary, &listed)
}

/// Whether `uid` is a group's only member, given the accounts whose
/// primary group it is (`primary`) and those its member list names
/// (`listed`; `None` for a name no account has): nobody else among either,
/// and someone at all (a group without members guards a setgid program,
/// not a user's files).
fn only(uid: libc::uid_t, primary: &[libc::uid_t], listed: &[Option<libc::uid_t>]) -> bool {
	let mut members = primary
		.iter()
		.copied()
		.map(Some)
		.chain(listed.iter().copied());
	let mut any = false;
	members.all(|member| {
		any = true;
		member == Some(uid)
	}) && any
}

/// The names group `gid`'s member list holds, `None` when the group
/// database has no such group.
fn listed_members(gid: libc::gid_t) -> Option<Vec<String>> {
	let mut len = 1024;
	loop {
		let mut buf = vec![libc::c_char::default(); len];
		// SAFETY: group is plain data; zeroes are a valid empty entry.
		let mut group: libc::group = unsafe { std::mem::zeroed() };
		let mut result = std::ptr::null_mut();
		// SAFETY: getgrgid_r fills `group` from `buf`, both valid for the
		// call; `result` says whether it found the group.
		let rc =
			unsafe { libc::getgrgid_r(gid, &raw mut group, buf.as_mut_ptr(), len, &raw mut result) };
		if rc == libc::ERANGE && len < 1 << 20 {
			len *= 4;
			continue;
		}
		if rc != 0 || result.is_null() {
			return None;
		}
		let mut names = Vec::new();
		let mut at = group.gr_mem;
		// SAFETY: on success `gr_mem` is a null-terminated array of strings
		// pointing into `buf`, which outlives the loop.
		unsafe {
			while !at.is_null() && !(*at).is_null() {
				names.push(CStr::from_ptr(*at).to_string_lossy().into_owned());
				at = at.add(1);
			}
		}
		return Some(names);
	}
}

/// The uids of the accounts whose primary group is `gid`, from an
/// enumeration of the password database; `None` when the enumeration
/// failed part of the way (a member could be missing).
fn primary_members(gid: libc::gid_t) -> Option<Vec<libc::uid_t>> {
	/// `getpwent`'s position is the process's: one enumeration at a time.
	static ENUMERATION: Mutex<()> = Mutex::new(());
	let _alone = ENUMERATION.lock();
	let mut uids = Vec::new();
	// SAFETY: setpwent, getpwent and endpwent touch only libc's enumeration
	// state, which ENUMERATION keeps to this call; each entry is read before
	// the next getpwent replaces it.
	let failed = unsafe {
		libc::setpwent();
		let failed = loop {
			errno::set(0);
			let entry = libc::getpwent();
			if entry.is_null() {
				// The end and an error both return null; only an error sets
				// errno (ENOENT is what some name services leave at the end).
				break !matches!(errno::get(), 0 | libc::ENOENT);
			}
			if (*entry).pw_gid == gid {
				uids.push((*entry).pw_uid);
			}
		};
		libc::endpwent();
		failed
	};
	(!failed).then_some(uids)
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn a_group_counts_as_the_users_own_only_when_nobody_else_is_in_it() {
		let (me, other) = (1000, 1001);
		assert!(only(me, &[me], &[]), "a private group");
		assert!(only(me, &[me], &[Some(me)]), "a private group also listing the user");
		assert!(only(me, &[], &[Some(me)]), "a group listing only the user");
		assert!(!only(me, &[me, other], &[]), "another account's primary group too");
		assert!(!only(me, &[me], &[Some(other)]), "another member listed");
		assert!(!only(me, &[me], &[None]), "a listed name no account has");
		assert!(!only(me, &[], &[]), "a group without members");
	}
}
