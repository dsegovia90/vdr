//! Our peer-to-peer endpoint: the app's side of `vdr-p2p`.
//!
//! One endpoint per process, bound once with our identity, so the id people
//! were given stays the same string for the whole run. Everything else in the
//! app reaches a peer the way it reaches a relay, through moq-tokio:
//!
//! - **Dialling** goes through moq-tokio's custom-transport hook: a client
//!   built by [`P2p::client`] sends every `iroh://<id>/…` URL here, and we
//!   answer with a session to that id. moq-tokio then runs the handshake,
//!   carries the URL's path and query (a host's door) in SETUP, redials an
//!   established session that drops, and reports every phase on its monitor,
//!   as it does over a socket. Nothing of ours reconnects.
//! - **Accepting** hands each session that knocks to whoever is serving
//!   ([`P2p::serve`]) as a `moq_tokio::server::Request`, the same type a
//!   socket listener yields, so the call's accept loop and its door check are
//!   the ones a local socket runs in the tests. While nobody serves, a peer
//!   is turned away at once rather than left to time out.
//!
//! **A first dial is not retried by moq-tokio** (only an established session
//! reconnects); the call retries a never-connected member within its budget
//! (`sessions::first_dial_again`), whatever its scheme.
//!
//! **n0's relays can carry media.** With n0's rendezvous a session whose hole
//! punch has not succeeded (yet, or at all) goes through n0's public relay
//! servers, media included, exactly as 0.11 did. This module measures it
//! ([`P2p::traffic`] for the path indicator, each session's path in the log)
//! and does not prevent it.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

use futures_channel::mpsc::{UnboundedReceiver, UnboundedSender};
use futures_util::StreamExt as _;
use moq_tokio::custom;

/// How long a peer may go unheard before its session is declared dead, and
/// so also how long a dial to a peer that never answers takes to fail: the
/// handshake gives up at the same timeout.
///
/// **Ten seconds, as on 0.11.** It is the entire delay before a call notices
/// a peer that vanished, so shorter is better for the person watching; but
/// the carrier sends a keep-alive every five seconds (read in iroh 1.5's
/// `endpoint/quic.rs`, `HEARTBEAT_INTERVAL`), so anything under ten would
/// let one lost heartbeat end a healthy session. A dial to someone offline
/// therefore says "Dialing…" for about ten seconds before failing; a peer
/// that is online and refuses, or turns a wrong door away, answers at once.
///
/// Set on the endpoint, so dialling and accepting share it.
pub(crate) const IDLE_TIMEOUT: Duration = Duration::from_secs(10);

/// Whether an `iroh://<relay-id>/<room>` link to a relay is dialled.
///
/// **The one place to flip** once a relay that accepts peer-to-peer sessions
/// exists: no relay on this version of the protocol does yet. A link to a
/// room hosted by a person always carries its door, and is never one of
/// these ([`refused_relay`]).
pub(crate) const IROH_RELAYS: bool = false;

/// What a refused `iroh://` relay link says.
pub(crate) const NO_IROH_RELAYS: &str = "iroh:// relay links do not work in this version yet: no relay accepts them. Join an http(s) room, or a room hosted by a person (its link has a door)";

/// Whether `url` is an `iroh://` relay link this build refuses: an `iroh`
/// link without a door, which is a relay's, while [`IROH_RELAYS`] is off.
pub(crate) fn refused_relay(url: &url::Url) -> bool {
    !IROH_RELAYS && url.scheme() == "iroh" && !url.query_pairs().any(|(key, _)| key == super::door::PARAM)
}

/// Which identity the endpoint comes up with.
///
/// Three answers, in order. `--secret` is forwarded into `IROH_SECRET` by
/// `args`: hex is the key itself, anything else a path to a key file, as
/// 0.11 read it. `--ephemeral` (and `--profile`, through the settings'
/// folder) decides the rest: a throwaway key, or the key file beside the
/// settings, which is created on first use and read back afterwards, so our
/// id outlives the process and a key someone wrote down still dials.
///
/// The one hazard is two instances on one machine picking up the same file
/// and being the same endpoint. That is what `--ephemeral` is for, and what
/// the call's self-dial check catches when nobody remembered.
pub(crate) fn identity() -> vdr_p2p::Key {
    if let Ok(secret) = std::env::var("IROH_SECRET") {
        let hex = secret.trim();
        return if hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            vdr_p2p::Key::Secret(secret)
        } else {
            vdr_p2p::Key::File(secret.into())
        };
    }
    if crate::args::Args::get().ephemeral {
        return vdr_p2p::Key::Throwaway;
    }
    match crate::settings::identity_path() {
        Some(path) => vdr_p2p::Key::File(path),
        None => vdr_p2p::Key::Throwaway,
    }
}

/// How to bind: the app's identity on n0's rendezvous, unless a test says
/// otherwise.
pub(crate) struct Setup {
    pub key: vdr_p2p::Key,
    pub rendezvous: vdr_p2p::Rendezvous,
    /// Whether peers may open sessions to us. Off for `vdr --who`.
    pub listen: bool,
    /// One local address rather than every interface (the tests' loopback).
    pub bind: Option<SocketAddr>,
}

impl Setup {
    /// The app's own: its identity, n0's rendezvous, listening.
    pub(crate) fn app() -> Self {
        Self {
            key: identity(),
            rendezvous: vdr_p2p::Rendezvous::N0,
            listen: true,
            bind: None,
        }
    }
}

/// Addresses to try for a peer beside what lookup finds, by id. Only the
/// tests fill it, since on loopback nothing is looked up.
type Hints = Arc<Mutex<HashMap<vdr_p2p::PeerId, Vec<SocketAddr>>>>;

/// Who is serving now, if anyone: where an accepted peer goes, and which
/// serving that is, so an old one going away never clears a newer one.
type Slot = Arc<Mutex<Option<(u64, UnboundedSender<vdr_p2p::Incoming>)>>>;

/// Our endpoint, with the dialer every client of ours uses for `iroh://`.
/// Clones share it.
#[derive(Clone)]
pub(crate) struct P2p {
    endpoint: vdr_p2p::Endpoint,
    dialer: custom::Dialer,
    /// The answering task's, filled only by the tests ([`P2p::hint`]).
    #[cfg(test)]
    hints: Hints,
    slot: Slot,
    serial: Arc<std::sync::atomic::AtomicU64>,
    _tasks: Arc<Tasks>,
}

/// The endpoint's own tasks, stopped when the last clone goes.
struct Tasks(Vec<tokio::task::JoinHandle<()>>);

impl Drop for Tasks {
    fn drop(&mut self) {
        for task in &self.0 {
            task.abort();
        }
    }
}

impl P2p {
    /// Binds the endpoint and starts answering dials, and accepting if
    /// `setup.listen`.
    pub(crate) async fn bind(setup: Setup) -> Result<Self, String> {
        let mut options = vdr_p2p::Options::new();
        options.key = setup.key;
        options.rendezvous = setup.rendezvous;
        options.listen = setup.listen;
        options.bind = setup.bind;
        options.idle_timeout = IDLE_TIMEOUT;
        let endpoint = vdr_p2p::Endpoint::bind(options).await.map_err(|error| format!("could not bind an endpoint: {error}"))?;
        let hints = Hints::default();
        let slot = Slot::default();
        let (dialer, dials) = custom::Dialer::new();
        let mut tasks = vec![tokio::spawn(answer_dials(endpoint.clone(), dials, hints.clone()))];
        if setup.listen {
            tasks.push(tokio::spawn(route_incoming(endpoint.clone(), slot.clone())));
        }
        Ok(Self {
            endpoint,
            dialer,
            #[cfg(test)]
            hints,
            slot,
            serial: Arc::default(),
            _tasks: Arc::new(Tasks(tasks)),
        })
    }

    /// Our id: what peers dial, and what everything is keyed on.
    pub(crate) fn id(&self) -> iroh::EndpointId {
        iroh::EndpointId::from_bytes(&self.endpoint.id().to_bytes()).expect("an endpoint's id is a public key")
    }

    /// Waits, at most `within`, until peers can find us by id alone; whether
    /// they can.
    pub(crate) async fn online(&self, within: Duration) -> bool {
        tokio::time::timeout(within, self.endpoint.online()).await.is_ok()
    }

    /// A client from `config` that dials `iroh://` URLs through us.
    pub(crate) fn client(&self, config: &moq_tokio::client::Config) -> Result<moq_tokio::Client, String> {
        let client = config.clone().init().map_err(|error| format!("could not build a client: {error:#}"))?;
        Ok(client.with_dialer("iroh", self.dialer.clone()))
    }

    /// Bytes sent and received so far, direct and through a relay server.
    pub(super) fn traffic(&self) -> super::metrics::Counts {
        let traffic = self.endpoint.traffic();
        super::metrics::Counts {
            direct: traffic.direct,
            relay: traffic.relayed,
        }
    }

    /// Starts serving: every peer that opens a session to us from now on
    /// comes out of the returned [`Requests`] after its SETUP, read with
    /// `server` (its versions, deadline and origins), until it is dropped.
    /// One serving at a time; a newer one takes over from an older one.
    pub(crate) fn serve(&self, server: moq_net::Server) -> Requests {
        let serial = self.serial.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let (incoming, mut knocking) = futures_channel::mpsc::unbounded::<vdr_p2p::Incoming>();
        *self.slot.lock().unwrap_or_else(|poison| poison.into_inner()) = Some((serial, incoming));
        let (requests, received) = futures_channel::mpsc::unbounded();
        let task = tokio::spawn(async move {
            let admission = moq_tokio::server::Admission::default();
            let mut handshakes = tokio::task::JoinSet::new();
            while let Some(incoming) = knocking.next().await {
                while handshakes.try_join_next().is_some() {}
                let Some(active) = admission.enter() else { break };
                let server = server.clone();
                let requests = requests.clone();
                handshakes.spawn(async move {
                    let started = Instant::now();
                    let session = match tokio::time::timeout(IDLE_TIMEOUT, incoming.session()).await {
                        Ok(Ok(session)) => Arc::new(session),
                        Ok(Err(error)) => return tracing::info!("a peer's session failed to start: {error}"),
                        Err(_) => return tracing::info!("a peer's handshake took over {}s", IDLE_TIMEOUT.as_secs()),
                    };
                    let peer = session.peer();
                    tracing::info!("{} reached us over iroh in {} ms, {}", peer.short(), started.elapsed().as_millis(), said(session.network_path()));
                    tokio::spawn(watch_session(Arc::downgrade(&session), peer, started));
                    match custom::accept(session, custom::Options::new(server, active)).await {
                        Ok(request) => {
                            let _ = requests.unbounded_send(request);
                        }
                        Err(error) => tracing::info!("{}'s SETUP failed: {error:#}", peer.short()),
                    }
                });
            }
        });
        Requests {
            received,
            _serving: Serving {
                slot: self.slot.clone(),
                serial,
                task,
            },
        }
    }

    /// Adds addresses to try for `id`, for a peer nothing can look up.
    #[cfg(test)]
    pub(crate) fn hint(&self, id: iroh::EndpointId, at: SocketAddr) {
        let id = vdr_p2p::PeerId::from_bytes(id.as_bytes()).expect("an endpoint id");
        self.hints.lock().unwrap().entry(id).or_default().push(at);
    }

    /// The one peer [`P2p::hint`] told us of, if any.
    #[cfg(test)]
    pub(crate) fn hinted(&self) -> Option<iroh::EndpointId> {
        let hints = self.hints.lock().unwrap();
        let id = hints.keys().next()?;
        iroh::EndpointId::from_bytes(&id.to_bytes()).ok()
    }

    /// Where we are bound, for a test's peer to dial.
    #[cfg(test)]
    pub(crate) fn addrs(&self) -> Vec<SocketAddr> {
        self.endpoint.addr().direct
    }

    /// Closes every session and stops listening.
    pub(crate) async fn close(&self) {
        self.endpoint.close().await
    }
}

/// Sessions peers opened to us, each a request read up to its SETUP.
pub(crate) struct Requests {
    received: UnboundedReceiver<moq_tokio::server::Request>,
    _serving: Serving,
}

impl Requests {
    /// The next request, or `None` once the endpoint stops accepting.
    pub(crate) async fn next(&mut self) -> Option<moq_tokio::server::Request> {
        self.received.next().await
    }
}

/// One serving's hold on the endpoint: dropping it stops its handshakes and
/// turns later peers away, unless a newer serving has taken over.
struct Serving {
    slot: Slot,
    serial: u64,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for Serving {
    fn drop(&mut self) {
        self.task.abort();
        let mut slot = self.slot.lock().unwrap_or_else(|poison| poison.into_inner());
        if slot.as_ref().is_some_and(|(serial, _)| *serial == self.serial) {
            *slot = None;
        }
    }
}

/// Hands every peer that knocks to whoever serves, or turns it away at once.
async fn route_incoming(endpoint: vdr_p2p::Endpoint, slot: Slot) {
    while let Some(incoming) = endpoint.accept().await {
        let to = slot.lock().unwrap_or_else(|poison| poison.into_inner()).as_ref().map(|(_, to)| to.clone());
        let unserved = match to {
            Some(to) => to.unbounded_send(incoming).err().map(|error| error.into_inner()),
            None => Some(incoming),
        };
        if let Some(incoming) = unserved {
            tracing::info!("turned a peer away: we are not taking calls or hosting now");
            incoming.refuse();
        }
    }
}

/// Answers every dial a client of ours makes to an `iroh://` URL, each in a
/// task of its own so a peer that never answers holds up nobody else.
async fn answer_dials(endpoint: vdr_p2p::Endpoint, mut dials: custom::Dials, hints: Hints) {
    while let Some(dial) = dials.next().await {
        let endpoint = endpoint.clone();
        let hints = hints.clone();
        tokio::spawn(async move {
            let Some(id) = dial.url().host_str().and_then(|host| host.parse::<vdr_p2p::PeerId>().ok()) else {
                dial.refuse(std::io::Error::new(std::io::ErrorKind::InvalidInput, "that is not an endpoint id"));
                return;
            };
            let direct = hints.lock().unwrap_or_else(|poison| poison.into_inner()).get(&id).cloned().unwrap_or_default();
            let started = Instant::now();
            tracing::info!("dialling {} over iroh", id.short());
            match endpoint.dial(vdr_p2p::PeerAddr { id, direct }).await {
                Ok(session) => {
                    let session = Arc::new(session);
                    tracing::info!("reached {} over iroh in {} ms, {}", id.short(), started.elapsed().as_millis(), said(session.network_path()));
                    tokio::spawn(watch_session(Arc::downgrade(&session), id, started));
                    dial.connect(session);
                }
                Err(error) => {
                    tracing::warn!("could not reach {} over iroh after {} ms: {error}", id.short(), started.elapsed().as_millis());
                    dial.refuse(unreached(&error));
                }
            }
        });
    }
}

/// A failed dial in the words the call shows: not found, nobody answering
/// within the timeout, or an answer that was a no.
fn unreached(error: &vdr_p2p::DialError) -> std::io::Error {
    use std::io::{Error, ErrorKind};
    match error {
        vdr_p2p::DialError::Connect(why) => Error::new(ErrorKind::NotFound, format!("could not find them on the network ({why})")),
        vdr_p2p::DialError::Handshake(why) if why.contains("timed out") => Error::new(
            ErrorKind::TimedOut,
            format!("nobody answered within {} s: they may be offline, not listening, or unreachable from this network", IDLE_TIMEOUT.as_secs()),
        ),
        other => Error::new(ErrorKind::ConnectionRefused, format!("they did not take the call ({other})")),
    }
}

fn said(path: vdr_p2p::NetworkPath) -> &'static str {
    match path {
        vdr_p2p::NetworkPath::Direct => "direct",
        vdr_p2p::NetworkPath::Relayed => "through an n0 relay",
        vdr_p2p::NetworkPath::Unknown => "path not chosen yet",
    }
}

/// Logs each change of a session's path for as long as it lasts, with the
/// time since the dial began, so a log says when a hole punch succeeded.
/// Holds the session weakly, so it never keeps one open.
async fn watch_session(session: Weak<vdr_p2p::Session>, peer: vdr_p2p::PeerId, started: Instant) {
    let mut last = session.upgrade().map(|session| session.network_path());
    let mut ticker = tokio::time::interval(Duration::from_millis(250));
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        ticker.tick().await;
        let Some(path) = session.upgrade().map(|session| session.network_path()) else { return };
        if Some(path) != last && path != vdr_p2p::NetworkPath::Unknown {
            tracing::info!("the session with {} is now {}, {} s after the dial", peer.short(), said(path), started.elapsed().as_secs());
            last = Some(path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn url(text: &str) -> url::Url {
        text.parse().unwrap()
    }

    /// A relay's `iroh://` link is refused while no relay takes one; a host's,
    /// which carries its door, never is, and other schemes are not judged.
    #[test]
    fn only_an_iroh_link_without_a_door_is_a_refused_relay() {
        let id = "a".repeat(64);
        assert!(refused_relay(&url(&format!("iroh://{id}/team"))));
        assert!(refused_relay(&url(&format!("iroh://{id}/team?jwt=t"))));
        assert!(!refused_relay(&url(&format!("iroh://{id}/team?door={}", "0".repeat(32)))));
        assert!(!refused_relay(&url("https://relay.example.com/team")));
        assert!(!refused_relay(&url("http://localhost:4443/team")));
    }

    /// The key file the app has always used keeps its id, and is read, not
    /// replaced, on the next bind.
    #[tokio::test]
    async fn the_identity_file_keeps_its_endpoint_id() {
        let dir = std::env::temp_dir().join(format!("vdr-p2p-identity-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("identity");
        let key = "000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f";
        std::fs::write(&path, key).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
        let setup = || Setup {
            key: vdr_p2p::Key::File(path.clone()),
            rendezvous: vdr_p2p::Rendezvous::Local,
            listen: false,
            bind: Some(SocketAddr::from(([127, 0, 0, 1], 0))),
        };
        let first = P2p::bind(setup()).await.unwrap();
        let id = first.id();
        first.close().await;
        let again = P2p::bind(setup()).await.unwrap();
        assert_eq!(again.id(), id);
        assert_eq!(id, <iroh::SecretKey as std::str::FromStr>::from_str(key).unwrap().public());
        again.close().await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_dial_that_timed_out_says_nobody_answered() {
        let timed_out = vdr_p2p::DialError::Handshake("timed out".into());
        assert_eq!(unreached(&timed_out).kind(), std::io::ErrorKind::TimedOut);
        let refused = vdr_p2p::DialError::Handshake("closed by peer: refused".into());
        assert_eq!(unreached(&refused).kind(), std::io::ErrorKind::ConnectionRefused);
    }
}
