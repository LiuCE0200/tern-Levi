//! The daemon machine's processes and vital signs, and what its panes'
//! processes use, sampled there ([`Client::procs_session`],
//! [`Client::vitals_session`], [`Client::load_session`]).

use super::*;

/// What a [`ProcsSession`], a [`VitalsSession`] or a [`LoadSession`] shares
/// with the reader.
#[derive(Debug, Default)]
pub(super) struct Sampled {
	/// Its samples, news and the run a reconnect sends again.
	state: Mutex<SampledState>,
}

/// What a [`Sampled`] guards.
#[derive(Debug, Default)]
struct SampledState {
	/// The newest process sample, renumbered by the session
	/// ([`Self::received`]).
	latest:   Option<Arc<stencil_procs::Snapshot>>,
	/// The newest vital signs, renumbered likewise.
	vitals:   Option<stencil_procs::Vitals>,
	/// The newest panes' loads and their number, numbered likewise.
	load:     Option<(u64, crate::daemon::procs::Loads)>,
	/// Samples received so far: the host's numbering starts over with
	/// every connection, the session's does not.
	received: u64,
	/// Signal outcomes and failures, not taken yet.
	news:     VecDeque<crate::daemon::procs::ProcsReply>,
	/// The last [`crate::daemon::procs::ProcsRequest::Run`],
	/// [`crate::daemon::procs::ProcsRequest::Vitals`] or
	/// [`crate::daemon::procs::ProcsRequest::Load`] sent: sent again after a
	/// reconnect.
	run:      Option<crate::daemon::procs::ProcsRequest>,
}

impl Sampled {
	/// Files a reply ([`crate::daemon::procs::ProcsReply`] JSON).
	pub(super) fn file(&self, id: u64, json: &str) {
		use crate::daemon::procs::ProcsReply;
		match serde_json::from_str::<ProcsReply>(json) {
			Ok(ProcsReply::Sample(mut snapshot)) => {
				let mut state = self.state.lock();
				state.received += 1;
				snapshot.seq = state.received;
				state.latest = Some(Arc::new(snapshot));
			},
			Ok(ProcsReply::Vitals(mut vitals)) => {
				let mut state = self.state.lock();
				state.received += 1;
				vitals.seq = state.received;
				state.vitals = Some(vitals);
			},
			Ok(ProcsReply::Load(load)) => {
				let mut state = self.state.lock();
				state.received += 1;
				state.load = Some((state.received, load));
			},
			Ok(news) => self.state.lock().news.push_back(news),
			Err(error) => tracing::warn!(id, %error, "malformed process reply"),
		}
	}

	/// Sends session `id` on `shared` the last run again, so the host
	/// samples again.
	pub(super) fn reconnect(&self, shared: &Shared, id: u64) {
		let run = self.state.lock().run.clone();
		if let Some(run) = run {
			send_procs(shared, id, &run);
		}
	}
}

/// Sends process session `id` `request` ([`Request::Procs`]).
fn send_procs(shared: &Shared, id: u64, request: &crate::daemon::procs::ProcsRequest) {
	match serde_json::to_string(request) {
		Ok(json) => shared.send(&Request::Procs { id, json }),
		Err(error) => tracing::warn!(id, %error, "cannot encode a process request"),
	}
}

/// The daemon's machine's processes ([`Client::procs_session`]).
///
/// The host samples them while [`ProcsSession::run`] says so and every sample
/// arrives in the background ([`ProcsSession::latest`], numbered by the
/// session so a reconnect never goes back), waking the window; signals go
/// to processes there ([`ProcsSession::signal`], their outcome in
/// [`ProcsSession::take_news`]).
///
/// A network link that reconnects re-sends the last run, so the host
/// samples again; [`ProcsSession::reattach`] moves the session to the next
/// connection. Dropping it stops the host's sampler.
#[derive(Debug)]
pub struct ProcsSession {
	/// The session on the connection.
	link: ProcsLink,
}

impl ProcsSession {
	/// Samples every `every` while `on`, else pauses (the newest sample
	/// stays); the first that is `on` samples at once.
	pub fn run(&self, on: bool, every: Duration) {
		let every_ms = u64::try_from(every.as_millis()).unwrap_or(u64::MAX);
		self
			.link
			.run(crate::daemon::procs::ProcsRequest::Run { on, every_ms });
	}

	/// Samples at once (also while paused).
	pub fn refresh(&self) {
		self.link.send(&crate::daemon::procs::ProcsRequest::Refresh);
	}

	/// Sends `signal` to each of `targets` (id, name and birth) on the host,
	/// which signals only the process born then; how it went comes as a
	/// [`crate::daemon::procs::ProcsReply::Signaled`].
	pub fn signal(&self, signal: stencil_os::process::Signal, targets: Vec<(u32, String, u64)>) {
		let (targets, born) = targets
			.into_iter()
			.map(|(pid, name, born)| ((pid, name), born))
			.unzip();
		self
			.link
			.send(&crate::daemon::procs::ProcsRequest::Signal { signal, targets, born });
	}

	/// The newest sample.
	pub fn latest(&self) -> Option<Arc<stencil_procs::Snapshot>> {
		self.link.sampled.state.lock().latest.clone()
	}

	/// Signal outcomes and failures that arrived since the last call.
	pub fn take_news(&self) -> Vec<crate::daemon::procs::ProcsReply> {
		self.link.sampled.state.lock().news.drain(..).collect()
	}

	/// Whether [`Self::take_news`] has anything.
	pub fn has_news(&self) -> bool {
		!self.link.sampled.state.lock().news.is_empty()
	}

	/// Moves the session to `client`, a new connection to the same daemon
	/// (after [`Update::Lost`], a redial reached it again): the last run
	/// goes out again.
	pub fn reattach(&mut self, client: &Client) {
		self.link.reattach(client);
	}
}

/// The daemon's machine's vital signs: what the widget bar's meters show
/// for a remote host ([`Client::vitals_session`]).
///
/// The host samples them while [`VitalsSession::run`] says so and every
/// sample arrives in the background ([`VitalsSession::latest`], numbered by
/// the session so a reconnect never goes back), waking the window as a
/// process session's do. A network link that reconnects re-sends the last
/// run; [`VitalsSession::reattach`] moves the session to the next
/// connection. Dropping it stops the host's sampler.
#[derive(Debug)]
pub struct VitalsSession {
	/// The session on the connection.
	link: ProcsLink,
}

impl VitalsSession {
	/// Samples every `every` while `on`, else pauses (the newest sample
	/// stays); the first that is `on` samples at once.
	pub fn run(&self, on: bool, every: Duration) {
		let every_ms = u64::try_from(every.as_millis()).unwrap_or(u64::MAX);
		self
			.link
			.run(crate::daemon::procs::ProcsRequest::Vitals { on, every_ms });
	}

	/// The newest sample.
	pub fn latest(&self) -> Option<stencil_procs::Vitals> {
		self.link.sampled.state.lock().vitals.clone()
	}

	/// Moves the session to `client`, a new connection to the same daemon
	/// (after [`Update::Lost`], a redial reached it again): the last run
	/// goes out again.
	pub fn reattach(&mut self, client: &Client) {
		self.link.reattach(client);
	}
}

/// What the processes of some of the daemon's panes use: what a tab's
/// tooltip adds up while the pointer rests on it ([`Client::load_session`]).
///
/// The host measures them while [`LoadSession::run`] says so and every
/// sample arrives in the background ([`LoadSession::latest`]), waking the
/// window as a process session's do. A network link that reconnects
/// re-sends the last run; [`LoadSession::reattach`] moves the session to the
/// next connection. Dropping it stops the host's sampler.
#[derive(Debug)]
pub struct LoadSession {
	/// The session on the connection.
	link: ProcsLink,
}

impl LoadSession {
	/// Measures `panes` (the daemon's pane ids) every `every` while `on`,
	/// else pauses (the newest sample stays); the first that is `on`
	/// samples at once.
	pub fn run(&self, on: bool, every: Duration, panes: Vec<u64>) {
		let every_ms = u64::try_from(every.as_millis()).unwrap_or(u64::MAX);
		self
			.link
			.run(crate::daemon::procs::ProcsRequest::Load { on, every_ms, panes });
	}

	/// The newest sample and its number, counted by the session from 1 (the
	/// first measures no CPU yet).
	pub fn latest(&self) -> Option<(u64, crate::daemon::procs::Loads)> {
		self.link.sampled.state.lock().load.clone()
	}

	/// Moves the session to `client`, a new connection to the same daemon
	/// (after [`Update::Lost`], a redial reached it again): the last run
	/// goes out again.
	pub fn reattach(&mut self, client: &Client) {
		self.link.reattach(client);
	}
}

/// A process session's place on its connection, shared by
/// [`ProcsSession`], [`VitalsSession`] and [`LoadSession`]: its id there,
/// what arrived for it, and the connection. Dropping it ends the session.
#[derive(Debug)]
pub(super) struct ProcsLink {
	/// Its id on the connection.
	pub(super) id:      u64,
	/// What arrived for it.
	pub(super) sampled: Arc<Sampled>,
	/// The connection.
	pub(super) shared:  Arc<Shared>,
}

impl ProcsLink {
	/// A new session on connection `shared`.
	pub(super) fn open(shared: &Arc<Shared>) -> Self {
		let sampled = Arc::new(Sampled::default());
		let id = shared.subsystems().procs.insert(Arc::clone(&sampled));
		Self { id, sampled, shared: Arc::clone(shared) }
	}

	/// Sends `request`.
	pub(super) fn send(&self, request: &crate::daemon::procs::ProcsRequest) {
		send_procs(&self.shared, self.id, request);
	}

	/// Sends `run` (a `Run`, `Vitals` or `Load`) unless it was the last one
	/// sent, keeping it to send again after a reconnect.
	pub(super) fn run(&self, run: crate::daemon::procs::ProcsRequest) {
		let mut state = self.sampled.state.lock();
		if state.run.as_ref() == Some(&run) {
			return;
		}
		self.send(&run);
		state.run = Some(run);
	}

	/// Moves the session to `client`'s connection, sending the last run
	/// there.
	pub(super) fn reattach(&mut self, client: &Client) {
		if Arc::ptr_eq(&self.shared, &client.shared) {
			return;
		}
		self.shared.subsystems().procs.remove(self.id);
		self.shared = Arc::clone(&client.shared);
		self.id = self
			.shared
			.subsystems()
			.procs
			.insert(Arc::clone(&self.sampled));
		self.sampled.reconnect(&self.shared, self.id);
	}
}

impl Drop for ProcsLink {
	fn drop(&mut self) {
		self.shared.subsystems().procs.remove(self.id);
		self.send(&crate::daemon::procs::ProcsRequest::Close);
	}
}

impl Client {
	/// The daemon's machine's processes, sampled there: nothing is sampled
	/// until [`ProcsSession::run`] says so; dropping it ends the session.
	pub fn procs_session(&self) -> ProcsSession {
		ProcsSession { link: ProcsLink::open(&self.shared) }
	}

	/// The daemon's machine's vital signs, sampled there for the widget
	/// bar's meters: nothing is sampled until [`VitalsSession::run`] says
	/// so; dropping it ends the session.
	pub fn vitals_session(&self) -> VitalsSession {
		VitalsSession { link: ProcsLink::open(&self.shared) }
	}

	/// What the processes of some of the daemon's panes use, measured there
	/// for a tab's tooltip: nothing is measured until [`LoadSession::run`]
	/// says so; dropping it ends the session.
	pub fn load_session(&self) -> LoadSession {
		LoadSession { link: ProcsLink::open(&self.shared) }
	}
}
