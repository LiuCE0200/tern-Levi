//! Privacy permissions ([`crate::permission`]): Accessibility through
//! `HIServices` (`AXIsProcessTrusted`), Input Monitoring through Quartz
//! (`CGPreflightListenEventAccess`), and their prompts, Full Disk Access
//! by a probe ([`full_disk_access`]), and the Local Network prompt
//! ([`request_local_network`]).

use std::{
	fs::File,
	hash::{BuildHasher as _, Hasher as _, RandomState},
	io,
	os::fd::{AsRawFd as _, FromRawFd as _, OwnedFd},
	ptr,
};

use objc2::{rc::Retained, runtime::AnyObject};
use objc2_core_graphics::{CGPreflightListenEventAccess, CGRequestListenEventAccess};
use objc2_foundation::{NSDictionary, NSNumber, NSString};

use crate::Permission;

#[link(name = "ApplicationServices", kind = "framework")]
unsafe extern "C" {
	/// Whether this process is a trusted Accessibility client.
	fn AXIsProcessTrusted() -> u8;
	/// Whether this process is a trusted Accessibility client; with
	/// `kAXTrustedCheckOptionPrompt` true, asks the user when it is not.
	fn AXIsProcessTrustedWithOptions(options: *const AnyObject) -> u8;
	/// The options key that makes [`AXIsProcessTrustedWithOptions`] prompt.
	static kAXTrustedCheckOptionPrompt: &'static NSString;
}

/// Whether the app holds `permission`; `None` when macOS does not say.
pub fn granted(permission: Permission) -> Option<bool> {
	match permission {
		// SAFETY: a plain query without arguments.
		Permission::Accessibility => Some(unsafe { AXIsProcessTrusted() != 0 }),
		Permission::InputMonitoring => Some(CGPreflightListenEventAccess()),
		Permission::FullDiskAccess => full_disk_access(),
		Permission::LocalNetwork | Permission::DeveloperTools => None,
	}
}

/// The user's privacy database, which only Full Disk Access opens (Apple
/// protects it with the data that permission covers).
const TCC_DB: &str = "Library/Application Support/com.apple.TCC/TCC.db";

/// Whether this process holds Full Disk Access: whether it may open
/// [`TCC_DB`]. `None` when there is no home directory, or opening it fails
/// for another reason than the permission.
fn full_disk_access() -> Option<bool> {
	let path = stencil_os::user::Env::current().home()?.join(TCC_DB);
	match File::open(&path) {
		Ok(_) => Some(true),
		Err(error) if error.kind() == io::ErrorKind::PermissionDenied => Some(false),
		Err(error) => {
			tracing::debug!(path = %path.display(), %error, "cannot probe Full Disk Access");
			None
		},
	}
}

/// Shows the system's prompt for `permission` unless the app holds it;
/// nothing for one without a prompt.
pub fn request(permission: Permission) {
	if granted(permission) == Some(true) {
		return;
	}
	tracing::info!(permission = permission.name(), "asking for a privacy permission");
	match permission {
		Permission::Accessibility => {
			// SAFETY: an immutable HIServices constant (a `CFString`, toll-free
			// bridged with `NSString`).
			let key = unsafe { kAXTrustedCheckOptionPrompt };
			let options: Retained<NSDictionary<NSString, NSNumber>> =
				NSDictionary::from_slices(&[key], &[&*NSNumber::new_bool(true)]);
			// SAFETY: `options` is a valid dictionary (toll-free bridged with
			// `CFDictionary`) for the call's duration.
			unsafe { AXIsProcessTrustedWithOptions(ptr::from_ref(&*options).cast()) };
		},
		Permission::InputMonitoring => {
			CGRequestListenEventAccess();
		},
		Permission::LocalNetwork => request_local_network(),
		// The user adds the app in the permission's pane.
		Permission::FullDiskAccess | Permission::DeveloperTools => {},
	}
}

/// The discard service's port, which [`request_local_network`]'s sockets
/// name: they send nothing, and what reached it would be dropped.
const DISCARD: u16 = 9;

/// Has macOS ask for Local Network access ([`crate::request_permission`]):
/// connects a UDP socket to two random hosts on each broadcast-capable
/// interface's IPv6 link-local network ([`link_local_targets`]).
fn request_local_network() {
	let targets = link_local_targets(&broadcast_ipv6(), [random_host(), random_host()]);
	tracing::debug!(targets = targets.len(), "asking for local network access");
	for target in &targets {
		// SAFETY: a plain socket call; a negative result is an error.
		let fd = unsafe { libc::socket(libc::AF_INET6, libc::SOCK_DGRAM, 0) };
		if fd < 0 {
			return;
		}
		// SAFETY: `fd` is a socket just opened, owned by nothing else.
		let socket = unsafe { OwnedFd::from_raw_fd(fd) };
		let len = libc::socklen_t::try_from(size_of::<libc::sockaddr_in6>())
			.expect("sockaddr_in6 fits socklen_t");
		// SAFETY: `target` is a `sockaddr_in6` of `len` bytes, read for the
		// call's duration. Whether it connects does not matter: the attempt
		// is what has macOS ask.
		unsafe { libc::connect(socket.as_raw_fd(), ptr::from_ref(target).cast(), len) };
	}
}

/// The IPv6 addresses of this machine's broadcast-capable interfaces.
fn broadcast_ipv6() -> Vec<libc::sockaddr_in6> {
	let mut list: *mut libc::ifaddrs = ptr::null_mut();
	// SAFETY: `list` is writable; on success it holds a list freed below.
	if unsafe { libc::getifaddrs(&raw mut list) } != 0 {
		return Vec::new();
	}
	let mut addresses = Vec::new();
	let mut next = list;
	// SAFETY: each node of the list `getifaddrs` returned is valid until
	// `freeifaddrs`; an address is read as `sockaddr_in6` only when its
	// family and length say it is one.
	unsafe {
		while let Some(interface) = next.as_ref() {
			next = interface.ifa_next;
			let Some(address) = interface.ifa_addr.as_ref() else {
				continue;
			};
			if interface.ifa_flags & libc::IFF_BROADCAST.cast_unsigned() != 0
				&& i32::from(address.sa_family) == libc::AF_INET6
				&& usize::from(address.sa_len) >= size_of::<libc::sockaddr_in6>()
			{
				addresses.push(ptr::read_unaligned(interface.ifa_addr.cast::<libc::sockaddr_in6>()));
			}
		}
		libc::freeifaddrs(list);
	}
	addresses
}

/// A random interface id: the low 64 bits of a link-local address.
fn random_host() -> [u8; 8] {
	RandomState::new().build_hasher().finish().to_ne_bytes()
}

/// Where [`request_local_network`] connects: for each link-local address
/// of `addresses` (`fe80::/10`), on its interface, one address per host
/// part of `hosts` at the [`DISCARD`] port.
fn link_local_targets(
	addresses: &[libc::sockaddr_in6],
	hosts: [[u8; 8]; 2],
) -> Vec<libc::sockaddr_in6> {
	addresses
		.iter()
		.filter(|address| {
			let bytes = address.sin6_addr.s6_addr;
			bytes[0] == 0xfe && bytes[1] & 0xc0 == 0x80
		})
		.flat_map(|address| {
			hosts.map(|host| {
				let mut target = *address;
				target.sin6_port = DISCARD.to_be();
				target.sin6_addr.s6_addr[8..].copy_from_slice(&host);
				target
			})
		})
		.collect()
}

#[cfg(test)]
mod tests {
	use super::{DISCARD, link_local_targets};

	/// An IPv6 socket address `address` on interface `scope`.
	fn v6(address: std::net::Ipv6Addr, scope: u32) -> libc::sockaddr_in6 {
		// SAFETY: the struct is plain data, valid all zeroes.
		let mut sa: libc::sockaddr_in6 = unsafe { std::mem::zeroed() };
		sa.sin6_family = libc::AF_INET6 as libc::sa_family_t;
		sa.sin6_addr.s6_addr = address.octets();
		sa.sin6_scope_id = scope;
		sa
	}

	#[test]
	fn local_network_targets_are_random_hosts_on_each_link_local_network() {
		let link = v6("fe80::1c2b:aaff:fe00:1".parse().expect("address"), 7);
		let global = v6("2001:db8::1".parse().expect("address"), 0);
		let hosts = [[1, 2, 3, 4, 5, 6, 7, 8], [9; 8]];
		let targets = link_local_targets(&[global, link], hosts);
		assert_eq!(targets.len(), 2);
		for (target, host) in targets.iter().zip(hosts) {
			let bytes = target.sin6_addr.s6_addr;
			assert_eq!(bytes[..8], link.sin6_addr.s6_addr[..8]);
			assert_eq!(bytes[8..], host);
			assert_eq!(target.sin6_scope_id, 7);
			assert_eq!(u16::from_be(target.sin6_port), DISCARD);
		}
	}
}
