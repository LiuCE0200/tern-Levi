//! Who is acting in a session: the identity chain from the person at the
//! keyboard to the local user their programs run as.
//!
//! A local window's chain is one [`Method::Local`] hop. Connecting through
//! `tern remote serve` appends the hop the server verified (an SSH key or a
//! Tailscale login, from which address, acting as which user on which
//! host); hops a client brings from an earlier connection (it runs inside a
//! remote pane itself) are carried along as it claims them. Every pane
//! records the chain of the connection that started it, exposes it to its
//! programs as [`IDENTITY_ENV`] and answers `tern whoami` with it.
//!
//! # Example
//! ```ignore
//! let chain = Identity { hops: vec![Hop {
//! 	principal: "alice@github".into(),
//! 	method:    Method::Tailscale,
//! 	from:      "100.101.102.103".into(),
//! 	host:      "server".into(),
//! 	user:      "alice".into(),
//! }] };
//! assert_eq!(chain.to_string(), "alice@github via tailscale from 100.101.102.103 as alice@server");
//! ```

use std::fmt;

use serde::{Deserialize, Serialize};
use stencil_os::user;

/// Pane environment variable holding the pane's [`Identity`] as JSON.
pub const IDENTITY_ENV: &str = "TERN_IDENTITY";
/// Pane environment variable holding the pane's id in its daemon.
pub const PANE_ENV: &str = "TERN_PANE";
/// Pane environment variable holding its daemon's socket (`tern whoami`
/// asks there).
pub const PANE_SOCKET_ENV: &str = "TERN_PANE_SOCKET";
/// Pane environment variable holding the window key of the window that
/// shows the pane (empty: the first window): scripts run there edit that
/// window's structure.
pub const WINDOW_KEY_ENV: &str = "TERN_WINDOW_KEY";

/// Longest identity string kept (principals, hosts, users, addresses).
const MAX_LEN: usize = 128;
/// Most hops a chain keeps: a client cannot grow it without bound.
pub const MAX_HOPS: usize = 8;

/// How a hop's principal proved who it is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Method {
	/// The local user at a window on the machine itself.
	Local,
	/// A signature by an SSH key the acting user's `authorized_keys` lists.
	SshKey,
	/// The Tailscale login of the connecting node, from Tailscale's `whois`.
	Tailscale,
}

impl fmt::Display for Method {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.write_str(match self {
			Self::Local => "local",
			Self::SshKey => "ssh key",
			Self::Tailscale => "tailscale",
		})
	}
}

/// One link of the chain: a principal authenticated one way, from one
/// place, acting as a user on a host.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hop {
	/// Who: a Tailscale login (`alice@github`), an SSH key fingerprint
	/// and comment (`SHA256:… me@laptop`), or the local user name.
	pub principal: String,
	/// How it was verified.
	pub method:    Method,
	/// Where from: the peer's address (empty for [`Method::Local`]).
	pub from:      String,
	/// The host it reached.
	pub host:      String,
	/// The local user it acts as there.
	pub user:      String,
}

impl Hop {
	/// A hop with every string [`sanitize`]d.
	pub fn new(principal: &str, method: Method, from: &str, host: &str, user: &str) -> Self {
		Self {
			principal: sanitize(principal),
			method,
			from: sanitize(from),
			host: sanitize(host),
			user: sanitize(user),
		}
	}
}

impl fmt::Display for Hop {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		match self.method {
			Method::Local => write!(f, "{}@{} (local)", self.user, self.host),
			method => write!(
				f,
				"{} via {method} from {} as {}@{}",
				self.principal, self.from, self.user, self.host
			),
		}
	}
}

/// The acting principal, verification method and local user of an
/// [`Identity`]: what parked state is bound to.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Actor {
	/// Who (see [`Hop::principal`]).
	pub principal: String,
	/// How it was verified.
	pub method:    Method,
	/// The local user it acts as.
	pub user:      String,
}

/// The chain, origin first; the last hop is the one acting here.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Identity {
	/// The hops, origin first.
	pub hops: Vec<Hop>,
}

impl Identity {
	/// The user running this process at this machine.
	pub fn local() -> Self {
		let user = sanitize(&user::name().unwrap_or_else(|| String::from("unknown")));
		Self { hops: vec![Hop::new(&user, Method::Local, "", &hostname(), &user)] }
	}

	/// The hop acting on this host (the last one).
	///
	/// # Panics
	/// Never for chains built here: they always have a hop.
	pub fn acting(&self) -> &Hop {
		self.hops.last().expect("an identity chain has a hop")
	}

	/// Who acts here, for keying parked state: the acting hop without its
	/// `from` (the peer address changes when a client reconnects over a new
	/// path, yet it is the same principal) or `host` (always this one).
	pub fn actor(&self) -> Actor {
		let hop = self.acting();
		Actor { principal: hop.principal.clone(), method: hop.method, user: hop.user.clone() }
	}

	/// `prior` (what a client claims about how it got where it connects
	/// from; the newest `MAX_HOPS - 1` hops kept) followed by the hop the
	/// server verified.
	pub fn chain(prior: Vec<Hop>, verified: Hop) -> Self {
		let skip = prior.len().saturating_sub(MAX_HOPS - 1);
		let mut hops: Vec<Hop> = prior
			.into_iter()
			.skip(skip)
			.map(|h| Hop::new(&h.principal, h.method, &h.from, &h.host, &h.user))
			.collect();
		hops.push(verified);
		Self { hops }
	}

	/// A short name for the person behind the chain, for a list a program
	/// shows (`audio-endpoints`): its origin hop's `user@host` when that is
	/// a machine's own user (a client started in a Tern pane brings its
	/// local hop), else the principal that hop verified: a Tailscale login,
	/// or an SSH key's comment (its fingerprint when it has none).
	pub fn label(&self) -> String {
		let Some(hop) = self.hops.first() else {
			return String::new();
		};
		match hop.method {
			Method::Local => format!("{}@{}", hop.user, hop.host),
			Method::Tailscale => hop.principal.clone(),
			Method::SshKey => hop
				.principal
				.split_once(' ')
				.map(|(_, comment)| comment.trim())
				.filter(|comment| !comment.is_empty())
				.unwrap_or(&hop.principal)
				.to_owned(),
		}
	}

	/// The chain as the pane environment carries it ([`IDENTITY_ENV`]).
	pub fn to_env(&self) -> String {
		serde_json::to_string(self).unwrap_or_default()
	}

	/// The chain in [`IDENTITY_ENV`] of this process, if it runs in a Tern
	/// pane (a client connecting onward brings it as its prior hops).
	pub fn from_env() -> Option<Self> {
		let json = std::env::var(IDENTITY_ENV).ok()?;
		serde_json::from_str::<Self>(&json)
			.ok()
			.filter(|i| !i.hops.is_empty())
	}
}

impl fmt::Display for Identity {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		for (i, hop) in self.hops.iter().enumerate() {
			if i > 0 {
				f.write_str(" → ")?;
			}
			write!(f, "{hop}")?;
		}
		Ok(())
	}
}

/// `s` safe to log, record and show: control characters (terminal escapes,
/// newlines forging log lines) become `?`, and it is cut to 128 chars.
pub fn sanitize(s: &str) -> String {
	s.chars()
		.take(MAX_LEN)
		.map(|c| if c.is_control() { '?' } else { c })
		.collect()
}

/// This machine's name ([`user::display_host_name`]) up to the first dot,
/// [`sanitize`]d (`localhost` when the system reports none).
pub fn hostname() -> String {
	let name = user::display_host_name().unwrap_or_default();
	match name.split('.').next() {
		Some(short) if !short.is_empty() => sanitize(short),
		_ => String::from("localhost"),
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	/// A remote hop.
	fn hop(principal: &str, host: &str) -> Hop {
		Hop::new(principal, Method::Tailscale, "100.64.0.9", host, "me")
	}

	#[test]
	fn actors_ignore_the_peer_address() {
		let at = |from: &str| Hop::new("me@github", Method::Tailscale, from, "h", "me");
		let a = Identity::chain(vec![], at("100.64.0.9"));
		let b = Identity::chain(vec![], at("100.64.0.7"));
		assert_ne!(a, b);
		assert_eq!(a.actor(), b.actor());
	}

	#[test]
	fn chains_read_origin_first_and_act_as_the_last_hop() {
		let chain = Identity::chain(
			vec![hop("me@github", "a")],
			Hop::new("SHA256:x me", Method::SshKey, "a", "b", "root"),
		);
		assert_eq!(
			chain.to_string(),
			"me@github via tailscale from 100.64.0.9 as me@a → SHA256:x me via ssh key from a as \
			 root@b"
		);
		assert_eq!(chain.acting().user, "root");
		let back: Identity = serde_json::from_str(&chain.to_env()).expect("json");
		assert_eq!(back, chain);
	}

	#[test]
	fn claimed_hops_are_sanitized_and_bounded() {
		let prior: Vec<Hop> = (0..20)
			.map(|i| Hop { principal: format!("evil\x1b[2J{i}\n"), ..hop("x", "h") })
			.collect();
		let chain = Identity::chain(prior, hop("me@github", "b"));
		assert_eq!(chain.hops.len(), MAX_HOPS, "only the newest claims are kept");
		assert_eq!(chain.hops[0].principal, "evil?[2J13?");
		assert_eq!(sanitize(&"x".repeat(500)).len(), 128);
	}
}
