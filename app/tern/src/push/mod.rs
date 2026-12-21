//! The phone's half of "needs you" notifications: what makes a remote host
//! able to notify this device while Tern is closed.
//!
//! A host cannot reach a suspended app, so it posts to the push gateway
//! (the platform repo's `apps/push`), which forwards through APNs or FCM. For
//! that the phone
//!
//! 1. registers its push token with the gateway (`POST /v1/devices`), and tells
//!    it a new one when the system replaces it (`PUT`);
//! 2. mints one grant per remote host it is connected to (`POST
//!    /v1/devices/{device}/grants`) and a random 32-byte key beside it, once,
//!    and keeps both;
//! 3. hands `{gateway, grant, secret, key}` to the host over the authenticated
//!    remote connection every time it connects ([`Link::grant`]), with which
//!    events to push (Settings › Agents › Notifications);
//! 4. gives the keys to the notification extension (iOS) or messaging service
//!    (Android), which open the sealed text the gateway, Apple and Google only
//!    carry ([`Step::keys`]).
//!
//! **Live activities** ride on the same grants. With Live Activity on where
//! the system has them, a grant asks its host to post what its agents do
//! (`PushGrant::activity`), and the phone keeps the gateway's two kinds of
//! token in step with the system's: the one that starts an activity by push
//! (`PUT /v1/devices/{device}/activity`) and each running activity's own
//! (`PUT …/grants/{grant}/activity`), cleared with `null` when the system
//! takes one back or the setting goes off. A press on an activity's button
//! goes the other way ([`Machine::answer`]): sealed with the grant's key and
//! left at the gateway for the host, which needs no connection to the phone
//! for it.
//!
//! A grant ends at the host and the gateway when both settings are off or
//! its host is forgotten. A gateway that no longer knows the device (`404`,
//! `410`: the push service reported the token dead) is registered with
//! again, and every host gets a new grant.
//!
//! [`Machine`] is that logic, one [`Machine::run`] at a time against what
//! the window wants ([`Want`]): the gateway behind [`Transport`], a host's
//! connection behind [`Link`] and the secret store behind [`Store`], so it
//! runs the same against fakes. [`worker::Worker`] runs it on a thread of
//! its own with the real ones; a failed call is tried again after
//! [`Backoff`]'s delay, and nothing a run could not finish is forgotten:
//! the next run starts from what is stored.
//!
//! What is stored (the device's id and secret, each host's grant, secret and
//! key) lives in the secret store under [`ACCOUNT`], never in
//! `settings.json`.

pub mod gateway;
pub mod worker;

use std::{fmt, time::Duration};

use serde::{Deserialize, Serialize};
use stencil_secrets::Secrets;
use stencil_window::system::{PushKey, PushService, PushToken};

pub use self::gateway::{GatewayError, Method, Reply, Request, Transport};
use crate::{
	activity,
	attention::Answer,
	daemon::{client::Client, wire::PushGrant},
	sealed::SealError,
};

/// The secure-store account holding the push state.
pub const ACCOUNT: &str = "push";

/// The gateway Tern's own builds register with.
pub const GATEWAY: &str = "https://push.stencil.so";

/// The first wait before a failed run is tried again.
const RETRY_FIRST: Duration = Duration::from_secs(1);

/// The longest wait between two tries.
const RETRY_MOST: Duration = Duration::from_mins(5);

/// What separates the grant from the pane in a pushed notification's id
/// (`<grant>.pane-<pane id>`).
const PANE_MARK: &str = ".pane-";

/// The pane a pushed notification's `id` is about.
///
/// It is a pane of the host `grants` (grant id, host address) names for the
/// id's grant: the host's address and the pane's id as its daemon numbers
/// it. `None` for an id of another form (a local `pane:12`) or of a grant
/// this phone does not hold.
pub fn pane_of<'a>(id: &str, grants: &'a [(String, String)]) -> Option<(&'a str, u64)> {
	let (grant, pane) = pushed(id)?;
	let (_, host) = grants.iter().find(|(held, _)| held == grant)?;
	Some((host, pane))
}

/// The id of the notification the host holding `grant` pushes about its
/// pane `pane` (its daemon's number): what removes it once seen.
pub fn id(grant: &str, pane: u64) -> String {
	format!("{grant}{PANE_MARK}{pane}")
}

/// What ends the id of a host's live surface where it is a notification
/// (Android: `<grant>.activity`).
const SURFACE_MARK: &str = ".activity";

/// The grant whose host's live surface the notification `id` is.
///
/// It is what a tap on an Android ongoing notification reports. Exactly
/// `<grant>.activity`; never an id [`pushed`] reads, so a click is about
/// a pane or about a surface, not both.
pub fn surface(id: &str) -> Option<&str> {
	id.strip_suffix(SURFACE_MARK)
		.filter(|grant| !grant.is_empty())
}

/// The grant and pane a notification `id` of the pushed form names:
/// exactly `<grant>.pane-<digits>`, nothing before, between or after.
pub fn pushed(id: &str) -> Option<(&str, u64)> {
	let (grant, pane) = id.rsplit_once(PANE_MARK)?;
	if grant.is_empty() || !pane.bytes().all(|b| b.is_ascii_digit()) {
		return None;
	}
	Some((grant, pane.parse().ok()?))
}

/// A host's connection, as far as push goes ([`Client`] in the app).
pub trait Link {
	/// Whether its daemon takes grants (it is at
	/// [`PUSH_LEVEL`](crate::daemon::wire::PUSH_LEVEL)).
	fn pushes(&self) -> bool;

	/// Whether its daemon posts live activities (it is at
	/// [`ACTIVITY_LEVEL`](crate::daemon::wire::ACTIVITY_LEVEL)): one that
	/// does not is not asked to.
	fn activities(&self) -> bool;

	/// Hands it `grant`, replacing one of the same id; waits for its answer.
	///
	/// # Errors
	/// What the host refused with, or that it did not answer.
	fn grant(&self, grant: PushGrant) -> Result<(), String>;

	/// Tells it to stop pushing with `grant`.
	fn revoke(&self, grant: &str);
}

impl Link for Client {
	fn pushes(&self) -> bool {
		Self::pushes(self)
	}

	fn activities(&self) -> bool {
		Self::activities(self)
	}

	fn grant(&self, grant: PushGrant) -> Result<(), String> {
		self.push_grant(grant)
	}

	fn revoke(&self, grant: &str) {
		self.push_revoke(grant);
	}
}

/// Where the push state is kept ([`Secrets`] in the app).
pub trait Store {
	/// The stored bytes, `None` when nothing was stored.
	///
	/// # Errors
	/// The store cannot be read now (a keychain still locked).
	fn read(&self) -> Result<Option<Vec<u8>>, String>;

	/// Replaces the stored bytes.
	///
	/// # Errors
	/// The store refused.
	fn write(&self, bytes: &[u8]) -> Result<(), String>;
}

impl Store for Secrets {
	fn read(&self) -> Result<Option<Vec<u8>>, String> {
		self.get(ACCOUNT).map_err(|e| e.to_string())
	}

	fn write(&self, bytes: &[u8]) -> Result<(), String> {
		self.set(ACCOUNT, bytes).map_err(|e| e.to_string())
	}
}

/// A remote host the phone knows, in a [`Want`].
#[derive(Clone, Debug)]
pub struct HostWant<L> {
	/// Its address (`user@host:port`): what its grant is kept under.
	pub address: String,
	/// What the views call it: its notifications' subtitle.
	pub label:   String,
	/// Its connection while it is attached, with a number that changes with
	/// every new connection (a host is handed its grant once per
	/// connection).
	pub link:    Option<(u64, L)>,
	/// How many times the window showed this host's live surface waiting
	/// on the user, which it can only do without the approval's buttons.
	/// The host is handed its grant again whenever it grows: that makes it
	/// post where its agents stand, buttons included.
	pub nudge:   u64,
}

/// What the window wants pushed, as of now: the input of [`Machine::run`].
#[derive(Clone, Debug)]
pub struct Want<L> {
	/// The gateway's origin ([`gateway::origin`]), or why the one set
	/// cannot be used (nothing is registered or revoked then).
	pub gateway:     Result<String, String>,
	/// The app's id at the push service (APNs' topic).
	pub bundle:      String,
	/// The system's push token, once it gave one.
	pub token:       Option<PushToken>,
	/// Push a pane that starts waiting (Needs attention).
	pub needs:       bool,
	/// Push finished and failed turns (Turn finished).
	pub turns:       bool,
	/// This phone's name, for the hosts' logs and listings.
	pub device:      String,
	/// Every remote host the phone knows, connected or not; a host missing
	/// here was forgotten, and its grant ends.
	pub hosts:       Vec<HostWant<L>>,
	/// Ask the hosts for live activities: Live Activity is on and the
	/// system has them.
	pub activity:    bool,
	/// The system's token that starts a live activity by push. `None`: it
	/// has not said since launch, and the gateway keeps what it has;
	/// `Some(None)`: it has none.
	pub start_token: Option<Option<String>>,
	/// The update token of each running live activity the system told of
	/// since launch, by grant; `None`: that activity's token is gone.
	pub tokens:      Vec<(String, Option<String>)>,
}

impl<L> Want<L> {
	/// Whether anything is to be pushed at all.
	const fn enabled(&self) -> bool {
		self.needs || self.turns
	}

	/// The host at `address`.
	fn host(&self, address: &str) -> Option<&HostWant<L>> {
		self.hosts.iter().find(|h| h.address == address)
	}

	/// The connection of the host at `address`, while attached.
	fn link(&self, address: &str) -> Option<&L> {
		self.host(address)?.link.as_ref().map(|(_, link)| link)
	}
}

/// The phone's registration at a gateway.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Device {
	/// The gateway's origin.
	gateway:  String,
	/// The device's id there.
	id:       String,
	/// Its secret there.
	secret:   String,
	/// The gateway's name for the push service (`ios`, `android`).
	platform: String,
	/// The push service's environment (`sandbox`, `production`).
	env:      String,
	/// The push token the gateway has.
	token:    String,
	/// The token that starts a live activity by push, as the gateway has
	/// it.
	#[serde(default)]
	start:    Option<String>,
}

/// A host's grant and the key its payloads are sealed with.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Grant {
	/// The host's address.
	host:     String,
	/// What the views called the host last.
	label:    String,
	/// The grant's id at the gateway.
	#[expect(
		clippy::struct_field_names,
		reason = "`grant` is the persisted key and the grant id's name across the push wire"
	)]
	grant:    String,
	/// Its secret there, the host's to post with.
	secret:   String,
	/// The AES-256-GCM key, base64url.
	#[serde(with = "key_text")]
	key:      [u8; 32],
	/// The update token of the host's running live activity, as the
	/// gateway has it.
	#[serde(default)]
	activity: Option<String>,
}

/// A 32-byte key as base64url text in the stored JSON.
mod key_text {
	use serde::{Deserialize, Deserializer, Serializer, de::Error};
	use stencil_encoding::base64::{Engine as _, URL_SAFE_NO_PAD};

	/// Writes `key` as text.
	pub(super) fn serialize<S: Serializer>(key: &[u8; 32], to: S) -> Result<S::Ok, S::Error> {
		to.serialize_str(&URL_SAFE_NO_PAD.encode(key))
	}

	/// Reads a key back; anything but 32 bytes is refused.
	pub(super) fn deserialize<'de, D: Deserializer<'de>>(from: D) -> Result<[u8; 32], D::Error> {
		let text = String::deserialize(from)?;
		URL_SAFE_NO_PAD
			.decode(text.as_bytes())
			.ok()
			.and_then(|bytes| <[u8; 32]>::try_from(bytes).ok())
			.ok_or_else(|| D::Error::custom("a push key is 32 bytes of base64url"))
	}
}

/// Everything kept across launches, as JSON in the secret store.
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
struct Stored {
	/// The registration, once made.
	device:  Option<Device>,
	/// The hosts' grants.
	grants:  Vec<Grant>,
	/// Grants of `device` that ended and are still to be deleted at the
	/// gateway.
	ended:   Vec<String>,
	/// Registrations that were replaced (another gateway or push service)
	/// and are still to be deleted where they were made.
	retired: Vec<Device>,
}

/// What a host was handed on which connection: handed again when any of it
/// changes.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Handed {
	/// The host's address.
	host:     String,
	/// The connection's number ([`HostWant::link`]).
	conn:     u64,
	/// The grant's id.
	grant:    String,
	/// Whether waiting panes are pushed.
	needs:    bool,
	/// Whether finished turns are pushed.
	turns:    bool,
	/// Whether it was asked for live activities.
	activity: bool,
	/// [`HostWant::nudge`] when it was handed.
	nudge:    u64,
}

/// A hand-over a host acknowledged: what it pushes to this phone over which
/// connection. The window posts no notification of its own for what the
/// host pushes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pushing {
	/// The host's address.
	pub address:  String,
	/// The connection's number ([`HostWant::link`]): a new connection
	/// pushes nothing for certain until it acknowledged too.
	pub conn:     u64,
	/// It pushes a pane that starts waiting.
	pub needs:    bool,
	/// It pushes finished and failed turns.
	pub turns:    bool,
	/// It posts live activities.
	pub activity: bool,
}

/// A press on a live activity's button, as the system reports it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pressed {
	/// The grant of the host whose activity it was on.
	pub grant:  String,
	/// The approval answered, as the host named it.
	pub ask:    String,
	/// The button: `allow-once`, `allow-session` or `deny`.
	pub answer: String,
}

/// Why a live activity's answer did not reach the gateway
/// ([`Machine::answer`]).
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum AnswerError {
	/// The button is none of the three answers an approval takes.
	#[error("{}", stencil_i18n::tr!("cli.push_mod.error_not_an_answer", detail = _0.as_str()))]
	NotAnAnswer(String),
	/// This phone holds no such grant: nothing could seal the answer, and
	/// no host would take it.
	#[error("{}", stencil_i18n::tr!("cli.push_mod.error_unheld"))]
	Unheld,
	/// The push state, which has the grant's key, could not be read.
	#[error("{0}")]
	Store(String),
	/// The answer could not be sealed.
	#[error("{}", stencil_i18n::tr!("cli.push_mod.error_seal", detail = stencil_i18n::Arg::display(_0)))]
	Seal(#[from] SealError),
	/// The gateway did not take it.
	#[error(transparent)]
	Gateway(#[from] GatewayError),
}

/// The wait before a failed run is tried again: a second, doubling with
/// every failure in a row up to five minutes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Backoff(Duration);

impl Default for Backoff {
	fn default() -> Self {
		Self(RETRY_FIRST)
	}
}

impl Backoff {
	/// The wait after one more failure.
	pub fn failed(&mut self) -> Duration {
		let wait = self.0;
		self.0 = (wait * 2).min(RETRY_MOST);
		wait
	}

	/// A run went through: the next failure waits the shortest again.
	pub fn succeeded(&mut self) {
		*self = Self::default();
	}
}

/// A host's grant as the window needs it: whose it is, and the key the
/// system layer opens its payloads with.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Held {
	/// The host's address.
	pub address: String,
	/// The grant, its key and the host's label.
	pub key:     PushKey,
}

/// What a [`Machine::run`] came to.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Step {
	/// Every grant now held, when the set (or a host's label) changed since
	/// the last run that reported it: the window gives the keys to the
	/// system layer and maps pushed notifications back to their hosts.
	pub keys:    Option<Vec<Held>>,
	/// Every hand-over the hosts acknowledged, when that changed since the
	/// last run that reported it.
	pub pushing: Option<Vec<Pushing>>,
	/// How long to wait before running again although nothing changed: a
	/// call failed and what it was for is still due.
	pub retry:   Option<Duration>,
}

/// The registration state machine; see the [module docs](self).
pub struct Machine<S> {
	/// Where the state is kept.
	store:   S,
	/// The state, once read from the store.
	state:   Option<Stored>,
	/// What each attached host was handed (not kept across launches: a new
	/// launch's connections are new).
	handed:  Vec<Handed>,
	/// The grants last reported ([`Step::keys`]).
	told:    Option<Vec<Held>>,
	/// The acknowledged hand-overs last reported ([`Step::pushing`]).
	acked:   Vec<Pushing>,
	/// The wait after the next failure.
	backoff: Backoff,
}

impl<S> fmt::Debug for Machine<S> {
	/// Without the state: its secrets and keys stay out of logs.
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.debug_struct("Machine")
			.field("loaded", &self.state.is_some())
			.field("handed", &self.handed)
			.field("backoff", &self.backoff)
			.finish_non_exhaustive()
	}
}

impl<S: Store> Machine<S> {
	/// A machine over what `store` holds (read at the first run).
	pub fn new(store: S) -> Self {
		Self {
			store,
			state: None,
			handed: Vec::new(),
			told: None,
			acked: Vec::new(),
			backoff: Backoff::default(),
		}
	}

	/// Brings the gateway, the hosts and the store to what `want` says, as
	/// far as it gets: the first call that fails ends the run, which
	/// [`Step::retry`] asks to repeat.
	pub fn run<L: Link>(&mut self, want: &Want<L>, net: &mut impl Transport) -> Step {
		let retry = match self.reconcile(want, net) {
			Ok(()) => {
				self.backoff.succeeded();
				None
			},
			Err(error) => {
				let wait = self.backoff.failed();
				tracing::warn!(%error, wait_s = wait.as_secs(), "push registration will retry");
				Some(wait)
			},
		};
		// An unread store says nothing about the grants: reporting none
		// would take the keys from the system layer.
		let held = self.state.as_ref().map(|state| {
			state
				.grants
				.iter()
				.map(|g| Held {
					address: g.host.clone(),
					key:     PushKey { grant: g.grant.clone(), key: g.key, host: g.label.clone() },
				})
				.collect::<Vec<_>>()
		});
		let keys = held.filter(|held| self.told.as_ref() != Some(held));
		if let Some(keys) = &keys {
			self.told = Some(keys.clone());
		}
		let same = self.handed.len() == self.acked.len()
			&& self.handed.iter().zip(&self.acked).all(|(handed, acked)| {
				handed.host == acked.address
					&& (handed.conn, handed.needs, handed.turns, handed.activity)
						== (acked.conn, acked.needs, acked.turns, acked.activity)
			});
		let pushing = (!same).then(|| {
			self.acked = self
				.handed
				.iter()
				.map(|h| Pushing {
					address:  h.host.clone(),
					conn:     h.conn,
					needs:    h.needs,
					turns:    h.turns,
					activity: h.activity,
				})
				.collect();
			self.acked.clone()
		});
		Step { keys, pushing, retry }
	}

	/// Leaves the answer `pressed` gave at the gateway for its grant's
	/// host, sealed with the grant's key and stamped `at` (Unix seconds).
	///
	/// It needs only what is stored: the system may have launched the app
	/// for the button alone, with no window's [`Want`] and no host attached.
	///
	/// # Errors
	/// See [`AnswerError`]; nothing is posted unless this phone holds the
	/// grant.
	pub fn answer(
		&mut self,
		pressed: &Pressed,
		at: u64,
		net: &mut impl Transport,
	) -> Result<(), AnswerError> {
		let answer = Answer::of(&pressed.answer)
			.ok_or_else(|| AnswerError::NotAnAnswer(pressed.answer.clone()))?;
		self.load().map_err(AnswerError::Store)?;
		let state = self.state();
		let held = state.grants.iter().find(|g| g.grant == pressed.grant);
		let (Some(device), Some(held)) = (&state.device, held) else {
			return Err(AnswerError::Unheld);
		};
		let reply =
			activity::Reply { ask: pressed.ask.clone(), answer: answer.as_str().to_owned(), at };
		let sealed = activity::seal_reply(&reply, &held.key, &held.grant)?;
		gateway::answer(net, &device.gateway, &device.id, &device.secret, &held.grant, &sealed)?;
		Ok(())
	}

	/// One pass over everything due; the first failure, said.
	fn reconcile<L: Link>(
		&mut self,
		want: &Want<L>,
		net: &mut impl Transport,
	) -> Result<(), String> {
		self.load()?;
		let Ok(origin) = &want.gateway else {
			return Ok(());
		};
		self.retire_replaced(want, origin)?;
		self.end_unwanted(want)?;
		self.delete_retired(net)?;
		self.delete_ended(net)?;
		if !want.enabled() {
			// No grant is left to post an activity with: the token that
			// starts one goes too.
			return match self.tell_tokens(want, origin, net) {
				Ok(()) => Ok(()),
				Err(GatewayError::Gone) => self.forget_device(want),
				Err(GatewayError::Unavailable(why)) => Err(why),
			};
		}
		// A device the gateway forgot registers again, once per run.
		for _ in 0..2 {
			let told = self
				.register_and_mint(want, origin, net)
				.and_then(|()| self.tell_tokens(want, origin, net));
			match told {
				Ok(()) => return self.hand_over(want, origin),
				Err(GatewayError::Gone) => {
					tracing::info!("the push gateway no longer knows this device; registering again");
					self.forget_device(want)?;
				},
				Err(GatewayError::Unavailable(why)) => return Err(why),
			}
		}
		Err(stencil_i18n::tr!("cli.push_mod.the_push_gateway_forgot_the_device_it").into_owned())
	}

	/// Reads the stored state once. Bytes that do not parse count as
	/// nothing stored: the phone registers anew.
	fn load(&mut self) -> Result<(), String> {
		if self.state.is_some() {
			return Ok(());
		}
		let bytes = self.store.read().map_err(|e| {
			stencil_i18n::tr!(
				"cli.push_mod.cannot_read_the_push_state",
				e = stencil_i18n::Arg::display(&e),
			)
		})?;
		let stored = bytes.map_or_else(Stored::default, |bytes| {
			serde_json::from_slice(&bytes).unwrap_or_else(|error| {
				tracing::warn!(%error, "the stored push state does not parse; starting over");
				Stored::default()
			})
		});
		self.state = Some(stored);
		Ok(())
	}

	/// The state ([`Self::load`]ed).
	fn state(&mut self) -> &mut Stored {
		self.state.get_or_insert_default()
	}

	/// Writes the state to the store.
	fn save(&self) -> Result<(), String> {
		let Some(state) = &self.state else {
			return Ok(());
		};
		let bytes = serde_json::to_vec(state).map_err(|e| e.to_string())?;
		self.store.write(&bytes).map_err(|e| {
			stencil_i18n::tr!(
				"cli.push_mod.cannot_keep_the_push_state",
				e = stencil_i18n::Arg::display(&e),
			)
		})
	}

	/// Sets a registration aside that `want` no longer fits (another
	/// gateway, or a token of another push service or environment): it is
	/// deleted where it was made, and its grants end at the hosts.
	fn retire_replaced<L: Link>(&mut self, want: &Want<L>, origin: &str) -> Result<(), String> {
		let named = want.token.as_ref().map(|t| service(t.service));
		let replaced = self.state().device.as_ref().is_some_and(|d| {
			d.gateway != origin
				|| named.is_some_and(|(platform, env)| d.platform != platform || d.env != env)
		});
		if !replaced {
			return Ok(());
		}
		self.revoke_all(want);
		let state = self.state();
		state.retired.extend(state.device.take());
		state.grants.clear();
		state.ended.clear();
		self.save()
	}

	/// Ends the grants `want` no longer keeps: all of them with both
	/// settings off, else those of forgotten hosts. Each is revoked at its
	/// host when attached and queued for deletion at the gateway.
	fn end_unwanted<L: Link>(&mut self, want: &Want<L>) -> Result<(), String> {
		let enabled = want.enabled();
		let Some(state) = &mut self.state else {
			return Ok(());
		};
		let (kept, ended): (Vec<_>, Vec<_>) = std::mem::take(&mut state.grants)
			.into_iter()
			.partition(|g| enabled && want.host(&g.host).is_some());
		state.grants = kept;
		let mut changed = !ended.is_empty();
		for grant in ended {
			if let Some(link) = want.link(&grant.host) {
				link.revoke(&grant.grant);
			}
			state.ended.push(grant.grant);
		}
		// A renamed host's notifications say its new name.
		for grant in &mut state.grants {
			if let Some(host) = want.host(&grant.host)
				&& host.label != grant.label
			{
				grant.label.clone_from(&host.label);
				changed = true;
			}
		}
		let grants = &state.grants;
		self
			.handed
			.retain(|h| grants.iter().any(|g| g.grant == h.grant));
		if changed { self.save() } else { Ok(()) }
	}

	/// Deletes the registrations set aside, each at its own gateway.
	fn delete_retired(&mut self, net: &mut impl Transport) -> Result<(), String> {
		while let Some(device) = self.state().retired.first().cloned() {
			match gateway::unregister(net, &device.gateway, &device.id, &device.secret) {
				Ok(()) | Err(GatewayError::Gone) => {},
				Err(GatewayError::Unavailable(why)) => return Err(why),
			}
			self.state().retired.remove(0);
			self.save()?;
		}
		Ok(())
	}

	/// Deletes the ended grants at the gateway.
	fn delete_ended(&mut self, net: &mut impl Transport) -> Result<(), String> {
		while let Some(grant) = self.state().ended.first().cloned() {
			// Without the device there is nothing to delete them from (the
			// gateway dropped them with it).
			if let Some(device) = self.state().device.clone() {
				match gateway::end(net, &device.gateway, &device.id, &device.secret, &grant) {
					Ok(()) | Err(GatewayError::Gone) => {},
					Err(GatewayError::Unavailable(why)) => return Err(why),
				}
			}
			self.state().ended.remove(0);
			self.save()?;
		}
		Ok(())
	}

	/// Registers the device (or tells the gateway a new token) and mints a
	/// grant with a fresh key for every attached host that has none and
	/// whose daemon takes one.
	fn register_and_mint<L: Link>(
		&mut self,
		want: &Want<L>,
		origin: &str,
		net: &mut impl Transport,
	) -> Result<(), GatewayError> {
		match (self.state().device.clone(), &want.token) {
			// Nothing to register with until the system gives a token.
			(None, None) => return Ok(()),
			(None, Some(token)) => {
				let (platform, env) = service(token.service);
				let made = gateway::register(net, origin, platform, env, &want.bundle, &token.token)?;
				self.state().device = Some(Device {
					gateway:  origin.to_owned(),
					id:       made.id,
					secret:   made.secret,
					platform: platform.to_owned(),
					env:      env.to_owned(),
					token:    token.token.clone(),
					start:    None,
				});
				self.save().map_err(GatewayError::Unavailable)?;
			},
			(Some(device), Some(token)) if device.token != token.token => {
				gateway::retoken(net, origin, &device.id, &device.secret, &token.token)?;
				if let Some(device) = &mut self.state().device {
					device.token.clone_from(&token.token);
				}
				self.save().map_err(GatewayError::Unavailable)?;
			},
			(Some(_), _) => {},
		}
		let Some(device) = self.state().device.clone() else {
			return Ok(());
		};
		for host in &want.hosts {
			let attached = host.link.as_ref().is_some_and(|(_, link)| link.pushes());
			if !attached || self.state().grants.iter().any(|g| g.host == host.address) {
				continue;
			}
			let minted = gateway::mint(net, origin, &device.id, &device.secret)?;
			let grant = minted.id.clone();
			if let Err(error) = self.keep(host, minted) {
				// A grant that could not be kept would be minted again at
				// every try: take it back.
				self.state().grants.retain(|g| g.grant != grant);
				let _ = gateway::end(net, origin, &device.id, &device.secret, &grant);
				return Err(GatewayError::Unavailable(error));
			}
		}
		Ok(())
	}

	/// Tells the gateway the live-activity tokens it does not have as the
	/// system has them: the one that starts an activity by push, and each
	/// grant's running activity's.
	///
	/// A token the system has not said since launch stays as the gateway
	/// has it. With live activities not asked for, the gateway is told it
	/// has none (`null`). A host whose activity has a new token to be
	/// reached by is handed its grant again (every host, for the token that
	/// starts one): that makes it post where its agents stand at once,
	/// with the approval a Lock Screen may answer.
	fn tell_tokens<L>(
		&mut self,
		want: &Want<L>,
		origin: &str,
		net: &mut impl Transport,
	) -> Result<(), GatewayError> {
		let Some(device) = self.state().device.clone() else {
			return Ok(());
		};
		let on = want.activity && want.enabled();
		let start = if on {
			want.start_token.clone()
		} else {
			Some(None)
		};
		if let Some(start) = start.filter(|start| *start != device.start) {
			gateway::start_token(net, origin, &device.id, &device.secret, start.as_deref())?;
			if start.is_some() {
				self.handed.clear();
			}
			if let Some(device) = &mut self.state().device {
				device.start = start;
			}
			self.save().map_err(GatewayError::Unavailable)?;
		}
		for held in self.state().grants.clone() {
			let said = want
				.tokens
				.iter()
				.find(|(grant, _)| *grant == held.grant)
				.map(|(_, token)| token.clone());
			let token = if on { said } else { Some(None) };
			let Some(token) = token.filter(|token| *token != held.activity) else {
				continue;
			};
			let (id, secret) = (&device.id, &device.secret);
			gateway::activity_token(net, origin, id, secret, &held.grant, token.as_deref())?;
			if token.is_some() {
				self.handed.retain(|h| h.grant != held.grant);
			}
			let kept = self
				.state()
				.grants
				.iter_mut()
				.find(|g| g.grant == held.grant);
			if let Some(kept) = kept {
				kept.activity = token;
			}
			self.save().map_err(GatewayError::Unavailable)?;
		}
		Ok(())
	}

	/// Keeps the grant `minted` for `host` with a fresh random key.
	fn keep<L>(&mut self, host: &HostWant<L>, minted: gateway::Made) -> Result<(), String> {
		let mut key = [0; 32];
		getrandom::fill(&mut key).map_err(|e| {
			stencil_i18n::tr!(
				"cli.push_mod.cannot_make_a_push_key",
				e = stencil_i18n::Arg::display(&e),
			)
		})?;
		self.state().grants.push(Grant {
			host: host.address.clone(),
			label: host.label.clone(),
			grant: minted.id,
			secret: minted.secret,
			key,
			activity: None,
		});
		self.save()
	}

	/// Forgets a registration the gateway no longer knows, with its grants
	/// (revoked at the attached hosts, which get new ones).
	fn forget_device<L: Link>(&mut self, want: &Want<L>) -> Result<(), String> {
		self.revoke_all(want);
		let state = self.state();
		state.device = None;
		state.grants.clear();
		state.ended.clear();
		self.save()
	}

	/// Tells every attached host to stop pushing with its grant.
	fn revoke_all<L: Link>(&mut self, want: &Want<L>) {
		for grant in &self.state().grants {
			if let Some(link) = want.link(&grant.host) {
				link.revoke(&grant.grant);
			}
		}
		self.handed.clear();
	}

	/// Hands every attached host its grant, unless this connection already
	/// has it with the same settings. A host is asked for live activities
	/// when they are wanted and its daemon posts them. Every host is tried;
	/// the first refusal is the error.
	fn hand_over<L: Link>(&mut self, want: &Want<L>, origin: &str) -> Result<(), String> {
		let mut failed = None;
		for host in &want.hosts {
			let Some((conn, link)) = &host.link else {
				continue;
			};
			if !link.pushes() {
				continue;
			}
			let Some(grant) = self
				.state()
				.grants
				.iter()
				.find(|g| g.host == host.address)
				.cloned()
			else {
				continue;
			};
			let activity = want.activity && link.activities();
			let handed = Handed {
				host: host.address.clone(),
				conn: *conn,
				grant: grant.grant.clone(),
				needs: want.needs,
				turns: want.turns,
				activity,
				nudge: host.nudge,
			};
			if self.handed.contains(&handed) {
				continue;
			}
			let said = link.grant(PushGrant {
				gateway: origin.to_owned(),
				grant: grant.grant,
				secret: grant.secret,
				key: grant.key,
				device: want.device.clone(),
				needs: want.needs,
				turns: want.turns,
				activity,
			});
			match said {
				Ok(()) => {
					self.handed.retain(|h| h.host != host.address);
					self.handed.push(handed);
				},
				Err(error) => {
					failed.get_or_insert_with(|| {
						stencil_i18n::tr!(
							"cli.push_mod.did_not_take_its_push_grant",
							value_1 = stencil_i18n::Arg::display(&host.label),
							error = stencil_i18n::Arg::display(&error),
						)
					});
				},
			}
		}
		failed.map_or(Ok(()), Err)
	}
}

/// The gateway's names for a push service and its environment.
const fn service(service: PushService) -> (&'static str, &'static str) {
	match service {
		PushService::Apns { sandbox: true } => ("ios", "sandbox"),
		PushService::Apns { sandbox: false } => ("ios", "production"),
		PushService::Fcm => ("android", "production"),
	}
}

#[cfg(test)]
mod tests;
