//! A call: one peer directly, or a room of several on a relay.
//!
//! The shape is the loopback's with the pipe replaced by a real connection.
//! `--listen` runs a `moq_tokio::Server` and `--dial` runs a
//! `moq_tokio::Client` against it; after the handshake the two sides are
//! identical, and so is everything below the transport.
//!
//! **Two modes, side by side.** A 1:1 call is peer to peer with no relay: the
//! listening side is its own tiny server, two processes, one key typed into
//! the other. `--relay` instead joins a **room** on a relay, which everyone in
//! the room is a client of. Each participant publishes once and the relay fans
//! out, so the uplink cost does not grow with the room. To this module a relay
//! is just a server we dial, which is why `--dial` and `--relay` share
//! [`connect`].
//!
//! **`--host` is the third mode: a room whose meeting place is this app.** It
//! accepts as `--listen` does, through the same [`serve`], but on one origin
//! that its guests and its own broadcasts share, behind a door (see
//! [`super::door`]); and it is a room, not a call with one peer. Its guests
//! join it as they would a relay's room, which is why they need nothing new.
//!
//! **Every join holds a set of sessions**: the relay and the room's hosts
//! together, through [`sessions`], so that a host heard of during the call
//! can be dialled then. A join with no hosts and hosting off is a set of one,
//! the relay, until someone in the room says they host it.
//!
//! Every arm converges on [`Peer`], so the claim above is structural rather
//! than a description: anything per-connection is reached the same way
//! whichever side established it.
//!
//! Each side keeps **two origins** -- `outbound` for what we publish, `inbound`
//! for what arrives. They are separate `Origin`s, so both peers can publish at
//! the same well-known path without colliding, and neither needs to know the
//! other's id to subscribe. Rooms are different: there each participant
//! publishes under its own id (see [`participant_of`]).
//!
//! What we hand the encoder is the same [`FrameFeed`] the loopback uses: the
//! pump's fan-out tap. Nothing in `camera/` knows whether a peer is involved.

#[allow(unused_imports)]
use super::fresh::{EncodeAll as _, PublishAll as _};
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use futures_channel::mpsc::UnboundedSender;
use futures_util::StreamExt as _;

#[path = "sessions.rs"]
mod sessions;

#[path = "roster.rs"]
pub(crate) mod roster;

use super::adapt;
use super::arrival;
use super::backup;
use super::audio;
use super::quiet;
use super::door;
use super::runtime::runtime;
use super::share::{self, ShareWish};
use super::status::RemoteStatus;
use super::{Feed, ParticipantEvent};
use crate::args::Peering;
use super::Metrics;
use super::follow;
use super::forwarded::Forwarded;
use super::metrics::{Ask, Clock, FpsMeter, Path, PeerStats, Request, classify};
use super::quality::{self, Link, Seen};
use crate::audio::Controls;
use crate::transcribe::file::Transcripts;
use crate::camera::{FrameFeed, FrameSlot, encode_size, from_decoded};

/// Aborts a task when it goes out of scope.
///
/// `tokio::spawn` detaches, and dropping a `JoinHandle` leaves the task
/// running -- so a helper spawned inside a task that is itself aborted would
/// outlive its parent and keep writing. Every per-call helper wants this.
struct Abort(tokio::task::JoinHandle<()>);

impl Drop for Abort {
    fn drop(&mut self) {
        self.0.abort();
    }
}

impl Abort {
    /// Aborts the task and waits until it has stopped: an abort only asks,
    /// and the task's own drops (an invite it clears on the way out) would
    /// otherwise run whenever it is next polled, after whatever replaces it.
    async fn stop(mut self) {
        self.0.abort();
        let _ = (&mut self.0).await;
    }
}

/// What a connected peer is, whichever side established it.
///
/// The two arms differ only in how they reach this: one dials a client, the
/// other accepts as a server. Everything after is identical -- the module doc
/// has said so since the first call worked -- and before this type existed the
/// claim was true of the media and false of the connection, because the arms
/// converged on a bare "future that resolves when it ends". That erased the
/// connection itself, so the first thing to need it (a bandwidth estimate, for
/// rate control) had to be wired inside one arm as a special case.
///
/// Anything per-connection belongs here rather than in a branch:
/// Connection stats for rtt and loss came next (`stats`).
struct Peer {
    /// Resolves when the connection ends, with why.
    closed: Pin<Box<dyn Future<Output = String> + Send>>,
    /// The transport's own send-bitrate estimate, for a side that has one
    /// lasting the whole attempt, to be mirrored into the call's budget. A
    /// listener has none; its sessions feed the budget as they come.
    bandwidth: Option<moq_net::bandwidth::Consumer>,
    /// Connection figures, when this side has a handle that outlives a single
    /// session. The listening side reports its own from inside the accept loop
    /// instead, since its session is what it has.
    stats: Option<moq_tokio::connection::Monitor>,
}

/// Samples which way our iroh traffic goes, once a second, for as long as the
/// attempt lasts; logs each change, so a log answers the question afterwards.
///
/// From the endpoint's byte counters: see [`Path`] for why
/// those and not the connection's paths, and for the relay-trickle caveat.
async fn watch_path(p2p: super::p2p::P2p, metrics: Arc<Metrics>) {
    let read = || p2p.traffic();
    let mut prev = read();
    let mut shown = Path::Unknown;
    let mut ticker = tokio::time::interval(std::time::Duration::from_secs(1));
    // The first tick is immediate and would compare a sample with itself.
    ticker.tick().await;
    loop {
        ticker.tick().await;
        let next = read();
        let path = classify(&prev, &next);
        prev = next;
        // A quiet second says nothing about the path, so the last answer
        // stands: alone in a room nothing flows for minutes, and a word that
        // blinks out is read as the connection dropping. The attempt's end
        // clears it.
        if path == Path::Unknown || path == shown {
            continue;
        }
        shown = path;
        metrics.set_path(path);
        match path {
            Path::Direct => tracing::info!("iroh path: direct"),
            Path::Relayed => tracing::info!("iroh path: via n0 relay"),
            Path::Mixed => tracing::info!("iroh path: mixed"),
            Path::Unknown => {}
        }
    }
}

/// Turns what the encode loops count into a rate per stream, once a second,
/// for as long as the attempt lasts.
///
/// Timed by the elapsed time actually measured rather than the nominal second,
/// so a late tick does not read as a burst. Writes atomics only: nothing here
/// wakes the page, which samples [`Metrics`] on its own schedule.
///
/// A host's forwarded traffic is read on the same tick, before the second is
/// kept, so each second's figures belong together; its summary is logged when
/// this ends with the attempt.
async fn meter_sent(metrics: Arc<Metrics>, forwarded: Option<Arc<Forwarded>>) {
    let _summary = forwarded.clone().map(Summarise);
    let mut ticker = tokio::time::interval(std::time::Duration::from_secs(1));
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut last = ticker.tick().await;
    loop {
        let now = ticker.tick().await;
        let elapsed = now.duration_since(last);
        if let Some(forwarded) = &forwarded {
            metrics.set_hosting(forwarded.sample(elapsed, metrics.estimate_kbps()));
        }
        metrics.tick_sent(elapsed);
        last = now;
    }
}

/// Logs what hosting came to when the meter is dropped, which is how an
/// attempt ends: aborted, not returned from.
struct Summarise(Arc<Forwarded>);

impl Drop for Summarise {
    fn drop(&mut self) {
        if let Some(summary) = self.0.summary() {
            tracing::info!("{summary}");
        }
    }
}

/// Everything [`connect`] needs, named rather than positional.
struct Connect<'a> {
    config: &'a moq_tokio::client::Config,
    /// Where `iroh://` URLs are dialled.
    p2p: &'a super::p2p::P2p,
    outbound: &'a moq_net::origin::Producer,
    inbound: moq_net::origin::Producer,
    /// A peer's `iroh://<id>`, or a relay's room URL.
    url: url::Url,
    /// Who or what we are connected to, for the log.
    label: String,
    /// The room's label when this is a room on a relay, `None` for one peer.
    room: Option<String>,
    status: UnboundedSender<RemoteStatus>,
    keyframe: Arc<Keyframes>,
    /// Where a room's session is kept as the way to its relay, so a route
    /// can name it (`arrival`); `None` for a call to one peer.
    ways: Option<Arc<arrival::Ways>>,
}

/// What a change of route asks of what we publish, read by the encode loops
/// and our catalogs' writers.
///
/// A session that comes back asks for a keyframe: a subscriber that rejoins
/// mid-stream cannot decode until one arrives. Every change that can move
/// our offer, that one included, also has our catalogs written again
/// (`fresh.rs`), counted in `routes`.
///
/// **One flag per encode loop.** Each loop `swap`s its flag back to false as
/// it acts on it, so a single flag read by the camera and the screen would
/// give the keyframe to whichever loop looked first and leave the other
/// frozen. The count is only read, never taken, so any number of catalogs
/// can follow it.
#[derive(Default)]
pub(super) struct Keyframes {
    pub camera: std::sync::atomic::AtomicBool,
    pub screen: std::sync::atomic::AtomicBool,
    routes: std::sync::atomic::AtomicU64,
}

impl Keyframes {
    /// Asks every loop for a keyframe, and every catalog to be written again.
    fn ask(&self) {
        self.camera.store(true, std::sync::atomic::Ordering::Relaxed);
        self.screen.store(true, std::sync::atomic::Ordering::Relaxed);
        self.rerouted();
    }

    /// Says our offer may have moved, so every catalog is written again.
    pub(super) fn rerouted(&self) {
        self.routes.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }

    /// How many changes of route have been said so far.
    pub(super) fn routes(&self) -> u64 {
        self.routes.load(std::sync::atomic::Ordering::Relaxed)
    }
}

/// Dials out and keeps redialling: a peer directly, or a room on a relay.
///
/// **One function for both, because to the stack they are the same thing.** A
/// relay is just a server we publish into and subscribe from, and a peer
/// running `--listen` is too. What differs is only what "connected" means to
/// the person watching, which `room` decides.
fn connect(args: Connect<'_>) -> Result<Peer, String> {
    let Connect {
        config,
        p2p,
        outbound,
        inbound,
        url,
        label,
        room,
        status,
        keyframe,
        ways,
    } = args;
    let client = p2p.client(config)?;
    // In a room, a peer handle, so every route names the session it came in
    // on; see `arrival`.
    let inbound = match &ways {
        Some(_) => inbound.with_link(moq_net::origin::Link::Peer),
        None => inbound,
    };
    // A `Connecting`: dropping it cancels the dial, so the future below owns
    // it. Its first dial is never retried (only an established session
    // reconnects), so a relay that is down at join fails the join at once,
    // where moq-tokio 0.19 retried for the backoff's budget.
    // A relay that drains is dialled again once, not on every GOAWAY it
    // sends; see `sessions::join`, which does the same.
    let session = client
        .with_restart(moq_tokio::Restart::Handoff)
        .with_publisher(outbound)
        .with_subscriber(inbound)
        .connect(url);
    // Taken before the session moves into the future below. It survives a
    // reconnect, so the estimate follows the link across one rather than being
    // restarted. Toward a relay this is our own uplink to it, which is the
    // right thing to adapt to: everyone downstream is the relay's problem.
    let bandwidth = Some(session.send_bandwidth());
    let stats = Some(session.monitor());
    let entered = ways.map(|ways| ways.enter(session.peer_node(), super::backup::Way::Main));
    Ok(Peer {
        // **The lifecycle, not `closed()`.** They end at the same place --
        // the error the retry loop gives up with -- but this one also says
        // when the link went away and when it came back. Without it a drop
        // is invisible: the loop underneath redials silently, and the
        // interface would go on claiming a connection that was not there.
        //
        // The monitor's `state_changed` gives the latest phase, not every
        // one: a drop and a reconnect between two reads show as one
        // `Connected` with `connects` moved on, which is how a reconnect is
        // told from the first connect.
        closed: Box::pin(async move {
            let session = session;
            let _entered = entered;
            let monitor = session.monitor();
            let mut connected = false;
            let mut revision = 0;
            let mut connects = 0;
            loop {
                let observation = match monitor.state_changed(revision).await {
                    Ok(observation) => observation,
                    Err(error) => return format!("{error:#}"),
                };
                revision = observation.revision;
                match observation.phase {
                    moq_tokio::connection::Phase::Connected { version, transport, .. } => {
                        tracing::info!("session to {label} up over {transport}, speaking {version}");
                        // With one peer, the first connect is the
                        // subscriber's to report: it arrives when the peer's
                        // video does. In a room the session itself is the
                        // news, since nobody else may be there yet.
                        let bounced = connected && observation.connects > connects;
                        connects = observation.connects;
                        if bounced {
                            tracing::info!("reconnected to {label}");
                            keyframe.ask();
                        } else if !connected && room.is_some() {
                            tracing::info!("joined {label}");
                        }
                        let next = match &room {
                            Some(room) => Some(RemoteStatus::InRoom { room: room.clone(), via: None }),
                            None if connected => Some(RemoteStatus::Connected {
                                peer: Some(label.clone()),
                            }),
                            None => None,
                        };
                        if let Some(next) = next {
                            let _ = status.unbounded_send(next);
                        }
                        connected = true;
                    }
                    moq_tokio::connection::Phase::Disconnected { .. } => {
                        tracing::warn!("the session dropped; redialling {label}");
                        let _ = status.unbounded_send(RemoteStatus::Reconnecting);
                    }
                    moq_tokio::connection::Phase::Closed { failure, .. } => {
                        return failure.map_or_else(|| "closed".to_string(), |error| ending(&error));
                    }
                    // Connecting and Migrating are not news we act on, and
                    // `Phase` is non-exhaustive: a variant added upstream is
                    // not either.
                    _ => {}
                }
            }
        }),
        bandwidth,
        stats,
    })
}

/// How a session that was turned away ends, in place of the transport's
/// words; [`explain`] says it to the person.
const TURNED_AWAY: &str = "turned away: the room refused this link";

/// A session's final error as the call keeps it: [`TURNED_AWAY`] for a
/// refusal, which no redial changes, the transport's words otherwise.
///
/// **A refusal arrives with its code** on moq-lite-07, peer to peer as over
/// QUIC: a host's wrong door or a relay's bad token is the first dial's
/// error, or the monitor's closed phase, as `unauthorized` (seen in
/// `vdr-p2p`'s moq-tokio tests and this module's own). Read from the error's
/// kind, not its text, which moq-tokio words differently per transport.
pub(super) fn ending(error: &moq_tokio::Error) -> String {
    if error.connect_error().is_some() || error.is_auth() {
        TURNED_AWAY.to_string()
    } else {
        format!("{error:#}")
    }
}

/// Everything [`serve`] needs, named rather than positional.
struct Serve<'a> {
    /// Where peers reach us.
    p2p: &'a super::p2p::P2p,
    /// What every accepted session is offered.
    publisher: moq_net::origin::Consumer,
    /// Where every accepted session's broadcasts land.
    subscriber: moq_net::origin::Producer,
    /// The room and its door, when this side hosts one; `None` lets anyone in,
    /// as a 1:1 listener always has.
    door: Option<door::Hosting>,
    /// Where each session's bandwidth estimate goes, or `None` when the
    /// guests' links must not steer what we send; see [`host_alongside`].
    estimates: Option<Arc<adapt::Estimates>>,
    metrics: Arc<Metrics>,
    /// Where a host counts what it sends each guest; `None` for a listener.
    forwarded: Option<Arc<Forwarded>>,
    /// Where the last time any guest's session heard anything is kept, for a
    /// join beside this to tell its own link from its relay's; `None` where
    /// nothing reads it.
    heard: Option<Arc<quiet::Heard>>,
}

/// Starts accepting sessions on our endpoint, for as long as the returned
/// task lives. Each message on the receiver is `true` for a session that
/// began and `false` for one that ended; the channel closing says the server
/// did.
async fn serve(
    args: Serve<'_>,
) -> Result<(Abort, futures_channel::mpsc::UnboundedReceiver<bool>), String> {
    let Serve {
        p2p,
        publisher,
        subscriber,
        door,
        estimates,
        metrics,
        forwarded,
        heard,
    } = args;
    // The origins go on the server, so every accepted session gets them, as
    // a socket listener's config gave them before. Only moq-lite-07, the one
    // version the endpoint negotiates, with the accept deadline a listener
    // has by default.
    let server = moq_net::Server::new()
        .with_versions(vdr_p2p::lite_07().into())
        .with_timeout(Some(super::p2p::IDLE_TIMEOUT))
        .with_publisher(publisher)
        .with_subscriber(subscriber);
    Ok(accept(p2p.serve(server), door, estimates, metrics, forwarded, heard))
}

/// Where the accept loop takes its sessions from: our endpoint in the app, a
/// plain local socket in the tests. Both yield the same request.
pub(super) trait Requests: Send + 'static {
    /// The next session to admit, or `None` once nothing more can arrive.
    fn next(&mut self) -> impl Future<Output = Option<moq_tokio::server::Request>> + Send;
}

impl Requests for moq_tokio::Listener {
    async fn next(&mut self) -> Option<moq_tokio::server::Request> {
        self.accept().await.ok()
    }
}

impl Requests for super::p2p::Requests {
    async fn next(&mut self) -> Option<moq_tokio::server::Request> {
        super::p2p::Requests::next(self).await
    }
}

/// The accept loop, apart from where its sessions come from so it can be
/// driven over a plain local socket as well as our endpoint.
///
/// **Our own accept loop, rather than `serve_both`.** That convenience method
/// is exactly this loop, plus a private helper that does `request.ok()` and
/// waits -- but it never hands the session back, and the session is where a
/// bandwidth estimate lives. Without one, a callee sends at its opening rate
/// for the whole call however bad the link gets.
///
/// **The sessions belong to this task.** They used to be spawned loose, so
/// aborting the loop at the end of an attempt stopped new sessions and left
/// the accepted ones running: a listener that hung up stayed connected
/// underneath, serving its origins to whoever was still on the line. Held in a
/// `JoinSet` here, they end with the loop, and with the call.
fn accept(
    mut server: impl Requests,
    door: Option<door::Hosting>,
    estimates: Option<Arc<adapt::Estimates>>,
    metrics: Arc<Metrics>,
    forwarded: Option<Arc<Forwarded>>,
    heard: Option<Arc<quiet::Heard>>,
) -> (Abort, futures_channel::mpsc::UnboundedReceiver<bool>) {
    let (events, receiver) = futures_channel::mpsc::unbounded::<bool>();
    let task = Abort(tokio::spawn(async move {
        let mut sessions = tokio::task::JoinSet::new();
        // `accept` alone is awaited, never raced: handshakes in flight are
        // parked on the server, and a loop that dropped its accept to do
        // something else could lose exactly the reconnection being waited
        // for. Finished sessions are reaped as each new one arrives instead.
        // `None` is the listener's transport gone, which ends the loop.
        while let Some(request) = server.next().await {
            while sessions.try_join_next().is_some() {}
            // Checked before accepting, so someone turned away never sees
            // the room: not who is in it, not a frame. Which check failed is
            // logged; what they presented is not.
            if let Some(refusal) = door.as_ref().and_then(|door| door.admits(request.path(), request.query()).err()) {
                tracing::warn!("turned a guest away: they {refusal}");
                sessions.spawn(async move {
                    request.reject(moq_net::SessionError::Unauthorized);
                });
                continue;
            }
            let _ = events.unbounded_send(true);
            let request = match &forwarded {
                Some(forwarded) => request.with_stats(forwarded.guest()),
                None => request,
            };
            let estimates = estimates.clone();
            let metrics = metrics.clone();
            let events = events.clone();
            let heard = heard.clone();
            sessions.spawn(async move {
                let session = request.ok().await;
                // Ends with this task, so it never outlives the session.
                let _sampling = match (&session, heard) {
                    (Ok(session), Some(heard)) => Some(Abort(tokio::spawn(sample_heard(session.clone(), heard)))),
                    _ => None,
                };
                match (session, estimates) {
                    (Ok(session), Some(estimates)) => adapt::forward(session, estimates, metrics).await,
                    (Ok(session), None) => {
                        let _ = session.closed().await;
                    }
                    (Err(error), _) => tracing::warn!("a session failed to start: {error:#}"),
                }
                let _ = events.unbounded_send(false);
            });
        }
    }));
    (task, receiver)
}

/// Notes in `heard` whenever a guest's session receives anything, on the
/// join's own cadence: a host's evidence that its link works while its relay
/// says nothing. Holds a handle on the session only while it is sampled.
async fn sample_heard(session: moq_net::Session, heard: Arc<quiet::Heard>) {
    let mut ticker = tokio::time::interval(std::time::Duration::from_millis(250));
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut last = None;
    loop {
        ticker.tick().await;
        let bytes = session.stats().bytes_received;
        if bytes.is_some() && bytes != last {
            heard.heard(std::time::Instant::now());
            last = bytes;
        }
    }
}

/// Query parameters that carry a way in: a relay's token, a host's door, and
/// the hosts an invite lists, each with its door.
const SECRET_PARAMS: [&str; 3] = ["jwt", super::door::PARAM, super::door::HOST_PARAM];

/// The URL with any token's value blanked, for logs and labels.
///
/// **A room URL can carry its invitation** (`?jwt=…`, the relay's token,
/// `?door=…`, a hosted room's, or `?host=…`, the hosts an invite lists), and
/// anyone holding it can join that room, so it must never be written anywhere
/// a log or a screenshot might travel. Only our own lines are covered;
/// moq-tokio 0.19's own connection lines print scheme, host and port only
/// (read in its `connect.rs`, `Endpoint`).
pub(crate) fn redacted(url: &url::Url) -> String {
    let mut clean = url.clone();
    let secret = |key: &str| SECRET_PARAMS.contains(&key);
    if url.query_pairs().any(|(key, _)| secret(&key)) {
        let kept: Vec<(String, String)> = url
            .query_pairs()
            .map(|(key, value)| {
                // Plain ASCII: a URL would percent-encode an ellipsis.
                let value = if secret(&key) { "redacted".to_string() } else { value.into_owned() };
                (key.into_owned(), value)
            })
            .collect();
        clean.query_pairs_mut().clear().extend_pairs(kept);
    }
    clean.to_string()
}

/// A call's final error, in words where we know what it means.
///
/// The relay refusing a token arrives as a closed session (`code=6
/// reason=unauthorized`), which moq-native (now moq-tokio) retried like any drop until its
/// budget runs out -- it does not tell a refusal from a flaky link until then.
/// A host turning a guest away at its door closes the session the same way;
/// moq-tokio 0.19 recognises that close and gives up at once, and what
/// reaches us is then the bare word (seen in this module's local-socket test).
/// What reaches us at the end is transport text; this says what to do.
fn explain(error: String) -> String {
    if is_refusal(&error) {
        "the room refused this link: its token or door is missing, expired, or for another room".to_string()
    } else {
        error
    }
}

/// Whether a call's final error is a refusal: a token or a door not taken,
/// which no amount of redialling changes.
fn is_refusal(error: &str) -> bool {
    error.contains("reason=unauthorized") || error.trim() == "unauthorized" || error == TURNED_AWAY
}

/// How a room reads in the status line: its path, and the relay it is on.
///
/// The path *is* the room -- the relay roots each session at the path it
/// connected with -- so two URLs differing only in host are two rooms.
pub(super) fn room_label(url: &url::Url) -> String {
    let path = url.path().trim_matches('/');
    let host = url.host_str().unwrap_or("the relay");
    // An iroh relay's host is a 64-character key; the front is enough to tell
    // two apart on screen, and the log has the whole URL.
    let host = if url.scheme() == "iroh" && host.len() > 12 {
        &host[..12]
    } else {
        host
    };
    if path.is_empty() {
        format!("the relay at {host}")
    } else {
        format!("room {path} on {host}")
    }
}

/// A join's room as its transcript names it: the path, or the relay when the
/// path is empty (as the recent rooms list names it), or the hosted room's
/// name; `None` for a direct call. Never the link, which can carry a token.
fn transcript_room(peering: &Peering) -> Option<String> {
    match peering {
        Peering::Join(url) => {
            let path = url.path().trim_matches('/');
            if !path.is_empty() {
                return Some(path.to_string());
            }
            let host = url.host_str()?;
            // An iroh relay's host is a 64-character key; its front tells two
            // apart, as on screen.
            Some(if url.scheme() == "iroh" && host.len() > 12 { host[..12].to_string() } else { host.to_string() })
        }
        Peering::Host(room) => Some(room.clone()),
        Peering::Dial(_) | Peering::Listen | Peering::Loopback | Peering::Idle => None,
    }
}

/// What a participant publishes their own camera and microphone under.
///
/// The `.hang` suffix is load-bearing: catalog-format detection keys off it,
/// and without it a subscriber finds nothing and says so only by timing out. It
/// therefore has to stay **last**, which is why the participant's id goes in
/// front of it rather than behind.
///
/// One broadcast per (participant, role). A shared screen is [`SCREEN`]: a
/// second source from one person, not a second person.
/// Audio rides here with the camera because the two together are one
/// participant's live presence.
const CAMERA: &str = "camera.hang";

/// Where `participant` publishes.
fn camera_path(participant: &str) -> String {
    format!("{participant}/{CAMERA}")
}

/// What a participant publishes a shared screen under, beside their camera.
///
/// Shaped exactly like the camera's broadcast (one H.264 rendition, track
/// [`TRACK`]), so it is told apart by this path and never by its catalog. The
/// `.hang` suffix stays last for the same reason as [`CAMERA`]'s. A build that
/// predates sharing reads this path as nobody (`participant_of` is `None`), so
/// it sees no share and no error.
const SCREEN: &str = "screen.hang";

/// Where `participant` publishes their screen.
pub(super) fn screen_path(participant: &str) -> String {
    format!("{participant}/{SCREEN}")
}

/// Whose shared screen an announced path is, the twin of [`participant_of`].
fn sharer_of(path: &str) -> Option<&str> {
    let id = path.strip_suffix(SCREEN)?.strip_suffix('/')?;
    (!id.is_empty()).then_some(id)
}

/// A shared screen's delivery priority: above camera video
/// ([`VIDEO_PRIORITY`]), because the screen is what the room is looking at,
/// and below audio (80) and control ([`CONTROL_PRIORITY`]).
pub(super) const SCREEN_PRIORITY: i8 = 70;

/// Where a participant says what they are doing, rather than shows it.
///
/// **A broadcast of its own, not a track inside the camera's.** Being in a call
/// is not the same as publishing video -- someone with the camera off is still
/// here -- and the `.hang` suffix deliberately does not appear, because that is
/// what catalog-format detection keys off and this is not media.
const CONTROL: &str = "control";

/// The document inside it.
const PRESENCE: &str = "presence.json";

/// Beside it: which of this one's sessions every other person's media
/// comes in on, for the room map (`web` says what the document holds).
///
/// **A track of its own, asked for on demand**, rather than more presence.
/// A hundred people each describing ninety-nine paths is kilobytes a
/// person, worth sending only to someone looking at the map. A subscription
/// is what makes a publisher serve a track, so a track nobody has asked for
/// costs nothing on the wire; and its writer works out and writes nothing
/// while it is unused (`publish_routes`), so it costs no work either.
/// Readers ask only while their map is open (`attend`).
const ROUTES: &str = "routes.json";

/// What a routes read asks of the publisher: below audio and video, since
/// it is drawn and never heard, and a few hundred bytes every few seconds.
const ROUTES_PRIORITY: i8 = 50;

/// How long a peer whose routes could not be asked for is left before
/// asking again. An older build has none, and asking it every quarter
/// second, as presence is asked for again, would be a request per peer for
/// nothing.
const ROUTES_AGAIN: std::time::Duration = std::time::Duration::from_secs(10);

/// How often the routes writer looks for a change while it is used.
const ROUTES_TICK: std::time::Duration = std::time::Duration::from_millis(250);

/// How long a departed participant's reader may keep running to deliver their
/// last word. Generous: it only ever runs out on a reader that hears nothing.
const GOODBYE_GRACE: std::time::Duration = std::time::Duration::from_secs(2);

/// How long `Leaving` is given to reach the relay before the broadcast it is
/// carried on is finished.
const GOODBYE_SAY: std::time::Duration = std::time::Duration::from_millis(150);

/// How long the connection is kept after we finish our broadcasts, so the
/// finishes reach the relay before the line closes behind them.
const GOODBYE_FLUSH: std::time::Duration = std::time::Duration::from_millis(250);

/// How much a control message preempts media. Matches what `hang` gives its own
/// catalog, which is the same kind of traffic: small, structural, and useless
/// late.
const CONTROL_PRIORITY: i8 = 100;

/// What a participant says about themselves.
///
/// **State, not messages.** The newest value wins and older ones are dropped, so
/// there is no ordering to get right, nothing to acknowledge and nothing to
/// retry -- a peer that misses an intermediate value still converges on the
/// right answer. That is what `moq-json`'s snapshot mode is for, and it is why
/// this is the cheap shape rather than a compromise.
///
/// Everything here is about the person, not the media: whether they are on the
/// call, and whether their camera and microphone are on *by their choice*. A
/// camera that is off is not a stalled stream, and only the sender can say
/// which it is. Roles, candidacy and topology opinions extend this same
/// document when they come, rather than inventing their own.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
struct Presence {
    state: State,
    /// Absent reads as on: a peer that predates the field never turned it off.
    #[serde(default = "on")]
    camera: bool,
    #[serde(default = "on")]
    mic: bool,
    /// How our camera clock maps to the wall clock, refreshed every couple of
    /// seconds; what lets a peer measure each frame's delay. See `Clock`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    clock: Option<Clock>,
    /// The subroom they are in; absent is the main room. Absent rather than
    /// `null` there, so a document from the main room is byte-for-byte what a
    /// build without subrooms sends, and such a build reads as the main room.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    room: Option<String>,
    /// What we are asking of single peers: an invite to our room, a mute.
    /// Absent when empty, so a document with no requests is what a build
    /// without them sends, and such a build ignores the field.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    requests: Vec<Request>,
    /// Whether they are sharing a screen. Absent is not sharing, so a document
    /// from someone not sharing is what a build without shares sends.
    ///
    /// The announce of the screen's broadcast says this too, but presence says
    /// it in the same document as the sharer's room. And the share goes with
    /// the control broadcast: a share whose sender left can linger on the
    /// relay for a few seconds, so a receiver drops the share's tile when the
    /// sharer's control broadcast goes.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    sharing: bool,
    /// What they call themselves. Absent is no name, so a document without
    /// one is what a build without names sends, and such a build ignores the
    /// field. **A claim, not an identity**: cleaned again on arrival, shown
    /// only, and never a key -- everything stays keyed on the endpoint id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    name: Option<String>,
    /// How their connection is doing, by their own account. Absent is not
    /// reporting: an older build, or someone who turned the connection
    /// features off, so a document without it is byte-for-byte what a build
    /// without reports sends. **Read leniently**: anything unreadable here is
    /// "not reporting", never a failed document, because one parse error
    /// ends listening to that peer.
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "quality::lenient_link")]
    link: Option<Link>,
    /// What they get from each other peer, keyed by endpoint id. Absent when
    /// empty, and read entry by entry as leniently as `link`.
    #[serde(
        default,
        skip_serializing_if = "std::collections::BTreeMap::is_empty",
        deserialize_with = "quality::lenient_seen"
    )]
    seen: std::collections::BTreeMap<String, Seen>,
    /// That they host this room, and how to come in: present only while they
    /// serve it, so a document from someone not hosting is byte-for-byte what
    /// a build without hosting sends, and such a build ignores the field.
    /// **Read leniently**, as `link` is, and it carries a door: `Offer`'s
    /// `Debug` leaves it out.
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "door::lenient_offer")]
    host: Option<door::Offer>,
    /// Where they follow the call to, while they have moving the call
    /// switched on: absent otherwise, so a document without it is
    /// byte-for-byte what a build without moves sends, and such a build
    /// ignores the field. **Read leniently** (`moves::lenient`): a bad value
    /// costs only itself.
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "super::moves::lenient")]
    moved: Option<super::moves::CallOn>,
    /// Where their media goes now: `"relay"`, `"guests"`, or a host's
    /// endpoint id (`web` says what each means). Said by every build that
    /// has it, switch or no switch, for the room's map in the Topology tab;
    /// absent outside a room and from older builds. **Read leniently**: a
    /// bad value is nothing said.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        serialize_with = "super::web::say_via",
        deserialize_with = "super::web::lenient_via"
    )]
    via: Option<arrival::Sending>,
    /// The hosts they hold a session to, by endpoint id, never a door; at
    /// most `web::HELD_MAX`. Absent when empty, and read entry by entry as
    /// leniently as `seen`.
    #[serde(default, skip_serializing_if = "Vec::is_empty", deserialize_with = "super::web::lenient_held")]
    held: Vec<String>,
    /// That they transcribe the call, on their own computer: everyone in it
    /// sees a mark on their tile, which they cannot hide. Absent is not
    /// transcribing, so a document from someone not transcribing is
    /// byte-for-byte what a build without transcription sends, and such a
    /// build ignores the field. **Read leniently** (`lenient_true`): anything
    /// but `true` is not transcribing, never a failed document.
    #[serde(default, skip_serializing_if = "std::ops::Not::not", deserialize_with = "lenient_true")]
    transcribing: bool,
    /// The backup relays they hold that work for them, as full links with
    /// their tokens (`backup::Announced`), so that whoever joined without
    /// them can use them too. Absent when empty, so a document from someone
    /// holding none is byte-for-byte what a build without backups sends, and
    /// such a build ignores the field. **Read so that it cannot fail**
    /// (`backup::lenient_announced`): a parse error's text would quote the
    /// field into the log. A secret: its `Debug` gives tags only.
    #[serde(default, skip_serializing_if = "backup::Announced::is_empty", deserialize_with = "backup::lenient_announced")]
    backups: backup::Announced,
}

/// `true` only when it says exactly that: one bad flag must not end
/// listening to a peer.
fn lenient_true<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<bool, D::Error> {
    use serde::Deserialize;
    Ok(matches!(serde_json::Value::deserialize(deserializer)?, serde_json::Value::Bool(true)))
}

impl Default for Presence {
    fn default() -> Self {
        Self {
            state: State::Here,
            camera: true,
            mic: true,
            clock: None,
            room: None,
            requests: Vec::new(),
            sharing: false,
            name: None,
            link: None,
            seen: std::collections::BTreeMap::new(),
            host: None,
            moved: None,
            via: None,
            held: Vec::new(),
            transcribing: false,
            backups: backup::Announced::default(),
        }
    }
}

impl Presence {
    /// Here, with our camera and microphone as `local` says.
    fn here(local: &PeerStats) -> Self {
        Self {
            state: State::Here,
            camera: local.camera_on(),
            // On only while it is published: switched on, and its device
            // open (not failed, not still opening), so the room is never
            // told of a microphone nobody can hear.
            mic: local.mic_on() && local.mic_sent(),
            clock: local.clock(),
            room: local.room(),
            requests: local.requests(),
            sharing: local.sharing(),
            // Cleaned on the way out as well as in: we send what we would
            // accept, whatever wrote our entry.
            name: local.name().as_deref().and_then(crate::name::clean),
            // **Off means neither publish nor show**: with the switch off
            // neither field is said, and a report already out is withdrawn
            // with the next document.
            link: local.connection_report().then(|| local.link()).flatten().map(Link::clean),
            seen: if local.connection_report() {
                quality::clean_seen(local.seen(), "")
            } else {
                std::collections::BTreeMap::new()
            },
            // Set only while we serve the room; cleaned on the way out too.
            host: local.offer().and_then(door::Offer::clean),
            // The winner we follow, repeated, so a choice outlives whoever
            // made it. Cleaned on the way out too.
            moved: local.followed_move().and_then(super::moves::CallOn::clean),
            // Cleaned on the way out too, as everything here is.
            via: super::web::clean_via(local.sending(), ""),
            held: super::web::clean_held(local.held(), ""),
            // Ours is set by the transcriber, from loading until off.
            transcribing: local.transcribing(),
            // Set by the join, cleaned on the way out too.
            backups: backup::Announced::said(local.backups_said()),
        }
    }
}

/// A peer's subroom as we hold it: a blank name, which comes off the wire
/// unchecked, is the main room. Kept as a subroom it would show as one
/// nobody can name or join, separate from main.
fn subroom(room: Option<String>) -> Option<String> {
    room.filter(|name| !name.trim().is_empty())
}

/// The serde default for the media flags.
fn on() -> bool {
    true
}

/// The one thing a participant currently says.
#[derive(Clone, Copy, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
enum State {
    /// On the call.
    #[default]
    Here,
    /// Going, deliberately. The whole point of having a channel: a peer that
    /// says this is telling us apart from a peer whose network died.
    Leaving,
}

/// Where `participant` publishes theirs.
fn control_path(participant: &str) -> String {
    format!("{participant}/{CONTROL}")
}

/// Whose control broadcast an announced path is.
fn controller_of(path: &str) -> Option<&str> {
    let id = path.strip_suffix(CONTROL)?.strip_suffix('/')?;
    (!id.is_empty()).then_some(id)
}

/// Whose broadcast an announced path is, or `None` if it is not a camera.
///
/// **Self-declared, and therefore not proof.** Between two peers who dialled
/// each other this is simply who they said they were, which is all it needs to
/// be; once a relay is in the middle, only a token scoped to each participant's
/// path would make it binding, and a room token is scoped to the room.
fn participant_of(path: &str) -> Option<&str> {
    let id = path.strip_suffix(CAMERA)?.strip_suffix('/')?;
    (!id.is_empty()).then_some(id)
}

/// The video track inside that broadcast.
const TRACK: &str = "video.avc3";

/// The encoder's pacing hint, not a promise. Matches the loopback.
pub(super) const FRAMERATE: u32 = 30;

/// Set once a hardware encoder has failed mid-call, so every later attempt in
/// this process uses software. One failure is enough to stop trusting a driver:
/// a flaky one would otherwise fail every redial the same way.
static HARDWARE_FAILED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// The software encoder's backend name, as moq-video reports it.
const SOFTWARE_ENCODER: &str = "openh264";

/// Which encoder to ask moq-video for: `--encoder`, unless hardware has
/// already failed in this process.
fn encoder_kind() -> moq_video::encode::Backend {
    use crate::args::EncoderChoice;
    if HARDWARE_FAILED.load(std::sync::atomic::Ordering::Relaxed) {
        return moq_video::encode::Backend::Software;
    }
    match crate::args::Args::get().encoder {
        EncoderChoice::Auto => moq_video::encode::Backend::Auto,
        EncoderChoice::Hardware => moq_video::encode::Backend::Hardware,
        EncoderChoice::Software => moq_video::encode::Backend::Software,
    }
}

/// Picks the encoder for `config`, then gives `broadcast` a catalog and a
/// video track carrying what that encoder will produce.
///
/// The probe encodes one real frame through the chosen backend, so a hardware
/// encoder that opens but cannot encode fails here, before anything is
/// advertised -- and then software gets a turn, recorded in `config.backend` for
/// the encoder built after. Asking for hardware only (`--encoder hardware`)
/// means no second turn. Shared by the camera and the shared screen.
///
/// One function rather than a `probe` returning the rendition, because the
/// rendition's type is `hang`'s, which is deliberately not a dependency here.
pub(super) async fn video_track(
    broadcast: &mut moq_net::broadcast::Producer,
    config: &mut moq_video::encode::Config,
    priority: i8,
) -> Result<(super::fresh::Catalog, super::fresh::Video), String> {
    let catalog = super::fresh::catalog(broadcast)
        .map_err(|error| format!("could not create a catalog: {error:#}"))?;
    let producer = add_video(broadcast, &catalog, config, priority).await?;
    Ok((catalog, producer))
}

/// [`video_track`] into a catalog that already exists, which may already be
/// published: the camera's video joins its broadcast whenever the first frame
/// arrives, after the microphone and possibly mid-call.
async fn add_video(
    broadcast: &moq_net::broadcast::Producer,
    catalog: &super::fresh::Catalog,
    config: &mut moq_video::encode::Config,
    priority: i8,
) -> Result<super::fresh::Video, String> {
    config.backend = encoder_kind();
    let rendition = match config.probe().await {
        Ok(rendition) => rendition,
        Err(error) if config.backend == moq_video::encode::Backend::Auto => {
            tracing::warn!("[video] the hardware encoder failed its probe, using software: {error:#}");
            config.backend = moq_video::encode::Backend::Software;
            config
                .probe()
                .await
                .map_err(|error| format!("could not probe the encoder: {error:#}"))?
        }
        Err(error) => return Err(format!("could not probe the encoder: {error:#}")),
    };
    // Reserved with how often a keyframe comes, so the catalog says how long
    // a viewer may wait to join.
    let reserved = catalog.reserve().with_interval(config.effective_join());
    let track = broadcast
        .create_track(TRACK, reserved.track_info(priority))
        .ok_or_else(|| "could not create a track: the name is taken".to_string())?;
    super::fresh::Video::new(track, reserved, rendition)
        .map_err(|error| format!("could not publish video: {error:#}"))
}

/// [`FRAMERATE`] as the encoder takes it: an exact fraction.
fn framerate() -> moq_video::FrameRate {
    moq_video::FrameRate::new(FRAMERATE, 1).expect("a positive whole frame rate")
}

/// Video's delivery priority: below audio (80) and the control documents
/// ([`CONTROL_PRIORITY`]), as hang's own catalog ranks them.
pub(super) const VIDEO_PRIORITY: i8 = 60;

/// How many decoded frames between rate reports in the log. Matches the paint
/// path's cadence so the two logs are comparable.
const REPORT_EVERY: u32 = 120;


/// How long the transport may go unheard before the session is declared dead.
///
/// The stack's own default is 30 seconds, which suits a publisher feeding a
/// relay and does not suit a call: **it is the entire delay before anything on
/// screen changes**, because nothing else ends a session whose peer has gone
/// quiet. Ten seconds of nothing is already a broken call to the person
/// watching it. Peer to peer it is the endpoint's ([`super::p2p::IDLE_TIMEOUT`],
/// which says why it is no shorter); this is the same figure for the QUIC
/// sessions to a relay.
///
/// The opposite error is real -- declaring a congested link dead when it would
/// have recovered on its own -- so if that shows up this number goes back up
/// rather than the reconnection coming out.
const IDLE_TIMEOUT: std::time::Duration = super::p2p::IDLE_TIMEOUT;

/// How every session we dial is set up, before a join adds its own.
pub(super) fn client_config() -> moq_tokio::client::Config {
    let mut config = moq_tokio::client::Config::default();
    config.connect.backoff = backoff();
    // For sessions to a relay; our endpoint has the same timeout of its own.
    config.quic.idle_timeout = Some(IDLE_TIMEOUT.into());
    // **The WebSocket fallback stays, a long way behind QUIC.** An `http(s)`
    // relay is dialled over QUIC and, after a head start, over a WebSocket
    // as well, and whichever is up first carries the session (read in
    // moq-tokio's `client.rs`, `race_moq_connect`); a WebSocket win is then
    // probed back to QUIC 5 to 10 s later, with a blip as the session moves
    // (seen). At the stock 200 ms head start the WebSocket wins whenever QUIC
    // is slower than that: a `localhost` link to a relay bound to 127.0.0.1
    // alone, where QUIC tries `::1` first (seen), and, inferred from the
    // source, an `http://` link to a distant relay, whose QUIC dial first
    // fetches the certificate's fingerprint over TCP. Kept for a network
    // that passes no UDP, where it is the only way to a relay; peer-to-peer
    // never uses it. Two seconds is far past any QUIC handshake that is
    // going to work.
    config.connect.websocket.delay = Some(WEBSOCKET_HEAD_START.into());
    config
}

/// What a join with several ways in adds to [`client_config`].
///
/// A healthy session to an `http(s)` relay then hears something at least
/// every second, which is what lets a join leave one that went quiet after
/// two (see `quiet`). Only here: a join with one session has nothing to
/// compare with, and is left as it was. iroh sessions ignore it.
pub(super) fn several_ways(mut config: moq_tokio::client::Config) -> moq_tokio::client::Config {
    config.quic.ping_interval = Some(quiet::KEEP_ALIVE.into());
    config.connect.timeout = Some(DIAL_TIMEOUT.into());
    config
}

/// How long QUIC has to connect to a relay before a WebSocket is tried
/// beside it (see `run`).
const WEBSOCKET_HEAD_START: std::time::Duration = std::time::Duration::from_secs(2);

/// How long one dial of a join's way in may take before it counts as failed.
///
/// moq-tokio's default is 30 s, and the first dial of a way that answers
/// nothing (a dead backup, a host behind a firewall) runs to it: the retry
/// window does not cut a dial short (read in moq-net's `reconnect.rs`,
/// `Backoff::timeout`; pinned in `routes.rs`). Such a way showed as dialling
/// for half a minute at a time. A handshake that works takes well under a
/// second to a relay and a few seconds to a host found through the
/// rendezvous; ten leaves room for a slow one.
const DIAL_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

/// How long to keep redialling a dropped peer before giving up on the call.
const RETRY_BUDGET: std::time::Duration = std::time::Duration::from_secs(30);

/// Retry pacing for the dialling side.
///
/// Only the dialling side redials -- the listener has nothing to dial -- but
/// both sides derive their linger from [`RETRY_BUDGET`] (it plus a second, the
/// rule moq-native's `Backoff::linger` used to apply), because what it decides
/// is how long each side holds the *other's* broadcast open waiting for it to
/// come back. The two have to agree or one side tears down a call the other is
/// still repairing.
///
/// The escalation itself is left to the library: 200 ms doubling to 5 s
/// since moq-net 0.22.5 (1 s before), and the jitter matters even between
/// two peers.
fn backoff() -> moq_tokio::Backoff {
    let mut backoff = moq_tokio::Backoff::default();
    backoff.timeout = Some(RETRY_BUDGET.into());
    backoff
}

/// Runs a call on its own thread for the lifetime of the process.
///
/// The thread outlives any one call: an ending is reported and then the loop
/// goes back to idle, so a call that drops for good can be replaced without
/// restarting the app. Only losing the interface itself ends this.
#[allow(clippy::too_many_arguments)]
pub(super) fn spawn(
    decisions: futures_channel::mpsc::UnboundedReceiver<Peering>,
    feed: FrameFeed,
    status: UnboundedSender<RemoteStatus>,
    participants: UnboundedSender<ParticipantEvent>,
    controls: Arc<Controls>,
    metrics: Arc<Metrics>,
    local: Arc<PeerStats>,
    share: ShareWish,
    doors: Arc<door::Doors>,
    hosts: UnboundedSender<HostNews>,
    transcripts: Arc<Transcripts>,
) {
    let spawned = std::thread::Builder::new()
        .name("call".into())
        .spawn(move || {
            let Some(runtime) = runtime() else {
                let _ = status.unbounded_send(RemoteStatus::Failed {
                    error: "no tokio runtime".to_string(),
                });
                return;
            };
            runtime.block_on(async move {
                // Every status passes through the sleep guard on its way out,
                // the final one included, so the guard sees them in the order
                // the interface does.
                let (relay, statuses) = futures_channel::mpsc::unbounded();
                tokio::spawn(crate::awake::follow(statuses, status));
                let status = relay;
                let outcome =
                    run(decisions, feed, &status, participants, controls, metrics, local, share, doors, hosts, &transcripts).await;
                // A join that ended in an error ended all the same.
                transcripts.end();
                match outcome {
                    Ok(()) => {
                        tracing::info!("call ended");
                        let _ = status.unbounded_send(RemoteStatus::Ended);
                    }
                    Err(error) => {
                        tracing::error!("call failed: {error}");
                        let _ = status.unbounded_send(RemoteStatus::Failed { error });
                    }
                }
            });
        });
    if let Err(error) = spawned {
        tracing::warn!("could not spawn the call thread: {error}");
    }
}

/// Binds, publishes, connects, and pumps every participant's video into a slot
/// of its own.
///
/// Errors are formatted rather than typed: they come from several crates with
/// several error types, none of which the UI can do anything with beyond
/// showing the text.
#[allow(clippy::too_many_arguments)]
async fn run(
    mut decisions: futures_channel::mpsc::UnboundedReceiver<Peering>,
    feed: FrameFeed,
    status: &UnboundedSender<RemoteStatus>,
    participants: UnboundedSender<ParticipantEvent>,
    controls: Arc<Controls>,
    metrics: Arc<Metrics>,
    local: Arc<PeerStats>,
    share: ShareWish,
    doors: Arc<door::Doors>,
    hosts: UnboundedSender<HostNews>,
    transcripts: &Transcripts,
) -> Result<(), String> {
    let report = |next: RemoteStatus| {
        let _ = status.unbounded_send(next);
    };

    report(RemoteStatus::Binding);

    let client_config = client_config();
    let p2p = super::p2p::P2p::bind(super::p2p::Setup::app()).await?;

    let me = p2p.id();
    // Logged as well as shown, because this is the string the other side needs
    // and a window is a poor place to copy from.
    tracing::info!("our endpoint id: {me}");
    // Our own transcript lines carry it.
    controls.transcript_feed().set_me(me.to_string());

    // Bound once, reused for every attempt below: cancelling a choice must not
    // cost the endpoint, and our key has to stay the same string the whole time
    // or anyone we already gave it to is stranded.
    // Carries a destination chosen while another attempt was still running, so
    // clicking Connect during a dial redials rather than silently cancelling.
    let mut queued: Option<Peering> = None;
    // Parked between attempts: the blocking camera wait needs to own it, and a
    // cancelled attempt has to give it back for the next one.
    let mut parked = Some(feed);
    // How the last call ended, shown in place of the idle line until the user
    // does something else. Reporting `Idle` unconditionally below would replace
    // it in the same instant, so the reason a call dropped would never be
    // readable -- which is the whole point of having given up.
    let mut ending: Option<RemoteStatus> = None;
    // How long a broadcast outlives losing its session, on both sides. See
    // `backoff`: it is the retry budget plus a second.
    let linger = RETRY_BUDGET + std::time::Duration::from_secs(1);

    loop {
        // Here, at the top of each attempt, is where the last one has ended:
        // what is said after this starts a new transcript.
        transcripts.end();
        // The decision may already be made (`--listen` / `--dial`) or may be the
        // user's to make, in the app. Either way it is awaited *here*, after binding and
        // before the camera: our key must be visible while we wait, and waiting on
        // the camera first would hide it behind a device that may never open.
        report(
            ending
                .take()
                .unwrap_or_else(|| RemoteStatus::Idle { me: me.to_string() }),
        );
        let peering = match queued.take() {
            Some(peering) => peering,
            None => match decisions.next().await {
                // `Idle` on this channel means "take that back" -- see the cancel
                // branch below. Arriving here it just means we are already idle.
                Some(Peering::Idle) => continue,
                Some(peering) => peering,
                None => return Err("the connect control went away".to_string()),
            },
        };

        // Our own key dials nothing: iroh would try to reach an address that is
        // this process. Worth a sentence rather than a hang, because pasting
        // your own key is a thing people do -- and because two instances sharing
        // the saved identity file land here, where the message can say so.
        if matches!(&peering, Peering::Dial(peer) if *peer == me) {
            tracing::warn!("refusing to dial ourselves: {me}");
            ending = Some(RemoteStatus::BadKey {
                reason: "that is your own key. Two windows on one machine need --ephemeral"
                    .to_string(),
            });
            continue;
        }

        report(RemoteStatus::Preparing);
        transcripts.begin(transcript_room(&peering));
        // **The call does not wait for the camera.** Its video is added by the
        // encode thread when the first frame arrives, which for someone whose
        // camera is off may be mid-call or never; until then the broadcast
        // carries the microphone alone.
        let Some(feed) = parked.take() else {
            return Err("the camera feed is gone".to_string());
        };
        // The send budget for everything this attempt publishes, made before
        // the microphone starts, since it reserves as it does. The estimate it
        // divides is fed below, once the attempt knows which side it is; until
        // then, and on a link that never reports one, every slice is "hold
        // your rate", so each stream sends what it was configured for.
        let estimate = moq_net::bandwidth::Producer::new();
        let link = adapt::Link::new(&estimate);
    // Set when a session comes back, read by the encode loop. A subscriber that
    // rejoins mid-stream cannot decode until a keyframe arrives, and the encoder
    // already inserts one every two seconds -- so this only buys back that wait,
    // but the wait is a frozen tile and worth buying.
    let keyframe = Arc::new(Keyframes::default());
        // **A proxy.** Over moq-lite-07 an origin hands a peer only the
        // routes of its own claims unless it is one. A host's outbound is
        // also its inbound (`inbound_for`), relaying guests to guests, so it
        // must be; an origin holding only our own broadcasts is unaffected
        // (inferred from moq-net's notes, not seen).
        let outbound = moq_tokio::origin::spawn_config({
            let mut config = moq_net::origin::Config::default();
            config.proxy = true;
            config
        });
        // The route owns the broadcast: created hidden, announced below once
        // there is something to find, and announced only while it is held.
        let camera_route = outbound
            .route(camera_path(&me.to_string()), moq_net::origin::RouteOptions::hidden())
            .map_err(|error| format!("could not create a broadcast: {error:#}"))?;
        let mut broadcast = camera_route.broadcast().clone();
        // One catalog for the microphone now and the camera whenever it comes.
        let catalog = super::fresh::catalog(&mut broadcast)
            .map_err(|error| format!("could not create a catalog: {error:#}"))?;
        // Written again as our routes change and every few seconds, so
        // someone who joins after a move is not left without it.
        let _freshening = Abort(tokio::spawn(super::fresh::keep(catalog.clone(), keyframe.clone())));

        // Announced beside the camera, and said before anything is shown: the
        // peer knows we are here whether or not a frame ever arrives.
        let control_route = outbound
            .route(control_path(&me.to_string()), moq_net::origin::RouteOptions::hidden())
            .map_err(|error| format!("could not create a control broadcast: {error:#}"))?;
        let control = control_route.broadcast().clone();
        let presence = control
            .create_track(PRESENCE, None)
            .map(Said::new)
            .ok_or_else(|| "could not create a presence track".to_string())?;
        // Shared with the announcer below and with the leave sequence. A plain
        // mutex: every use is a quick update, never held across an await.
        let presence = Arc::new(std::sync::Mutex::new(presence));
        // The first word already carries the camera and microphone as they
        // are, so joining muted is announced from the start.
        say(&presence, Presence::here(&local));
        // Beside presence, and written only while someone is subscribed: the
        // room map is the only reader, and it asks only while it is open.
        let routes_track = control
            .create_track(ROUTES, None)
            .ok_or_else(|| "could not create a routes track".to_string())?;
        let _routes_out = Abort(tokio::spawn(publish_routes(routes_track, local.clone())));
        // Advertised only now that the presence track exists: an announce is
        // acted on at once, so a peer must find the document waiting.
        control_route
            .announce()
            .map_err(|error| format!("could not announce our presence: {error:#}"))?;
        let announcing = Abort(tokio::spawn(announce(presence.clone(), local.clone())));

        let no_audio = crate::args::Args::get().no_audio;
        let engine = if no_audio {
            tracing::info!("[audio] --no-audio: neither the microphone nor the speaker is opened");
            None
        } else {
            audio::open_playback(&controls).await
        };
        // Unmuted, the microphone opens and is published from the start,
        // whoever is here; its owner follows mute, "keep open" and the input
        // on a thread of its own (`microphone.rs`).
        let mut aec_report = None;
        let microphone = if no_audio {
            None
        } else {
            let canceller = audio::canceller(engine.as_ref());
            // A clone: clones share one adaptive filter, so this one sees
            // what the microphone's does.
            aec_report = canceller
                .clone()
                .map(|canceller| Abort(tokio::spawn(audio::report_aec(canceller, Some(metrics.clone())))));
            Some(super::microphone::start(
                controls.clone(),
                super::microphone::Call {
                    broadcast: broadcast.clone(),
                    catalog: catalog.clone(),
                    bandwidth: link.allocator.clone(),
                    canceller,
                    local: Some(local.clone()),
                },
                super::microphone::device(),
            ))
        };
        // The camera broadcast likewise, once its catalog exists. Neither the
        // microphone's track nor the video track is here yet; each is added
        // to the catalog as it comes.
        camera_route
            .announce()
            .map_err(|error| format!("could not announce our camera: {error:#}"))?;

        // **Lingers rather than tearing down.** A session dying abruptly detaches
        // the peer's broadcast from this origin, and with the default zero
        // linger that closes it on the spot: our decoder's read ends, the task
        // returns, the tile goes black -- and nothing ever re-subscribes, so the
        // transport quietly redialling underneath changes nothing. A linger
        // keeps the path announced instead. A session re-attaching within the
        // window is a new route to the same path, which the library takes as
        // the end of the old broadcast and a bounce of the path (inferred
        // from moq-net's source, not seen here): the attendance loop reads
        // that as a change of route, never a leave (`grace.rs`).
        //
        // **A host has one origin, not two.** What its guests publish is
        // offered back out to every other guest, which is what lets them see
        // each other through it; and its own broadcasts sit beside theirs, as
        // a relay room's participants do. `attend` skips our own id, so
        // reading our own announcements back is harmless.
        //
        // **A join shares one too, but only when hosting is on as it
        // starts**, so that the room's members reaching us directly and the
        // relay room are one room: what they publish is offered on to the
        // relay, and the relay's room is offered to them. The library keeps
        // that from looping (a route is never offered back to the session it
        // came in on), which this module's bridge tests show. With hosting off a
        // join is wired exactly as it always was, two origins, until a change
        // to everyone's has been tried by hand. So the switch is read here for
        // the wiring; once wired, a shared join follows it both ways for the
        // rest of the attempt (`keep_hosting`), and one wired apart says why
        // switching on waits for the next join.
        let host_rooms = local.host_rooms();
        // Where the last call was moved says nothing about this one.
        local.forget_moves();
        let shared = shares_origin(&peering, host_rooms);
        let _noting = (wired(&peering, shared) == Wired::Apart).then(|| Abort(tokio::spawn(note_next_join(local.clone()))));
        // Only a host passes on other people's media, so only a host counts it.
        let forwarded = shared.then(|| Forwarded::new(me.to_string()));
        let inbound = inbound_for(&outbound, shared);
        // Where else the room can meet, as the interface put it with the
        // decision. Every join holds a set of sessions (see `sessions`), the
        // relay alone when no hosts are known and we do not host, so that a
        // host heard of during the call is dialled then.
        let known = match &peering {
            Peering::Join(url) => doors.hosts(&crate::recent::identity(url)),
            _ => Vec::new(),
        };
        // Its backup relays, likewise: other relays the room can meet on,
        // watched, because the Topology tab changes them during the call.
        // Read from the watch itself, so what the join starts with and what
        // it hears as news are one sequence.
        let mut backups_watch = match &peering {
            Peering::Join(url) => Some(doors.watch_backups(&crate::recent::identity(url))),
            _ => None,
        };
        let backups: Vec<url::Url> = backups_watch.as_ref().map(|watch| watch.borrow().links.clone()).unwrap_or_default();
        let several = dials_several(&peering);
        // Where what we hear about hosts goes: only a join has a remembered
        // room to keep them with, and a join over several sessions also dials
        // them as the call goes on.
        let (learn, learned) = futures_channel::mpsc::unbounded();
        let mut learned = Some(learned);
        let news = match &peering {
            Peering::Join(url) => Some(RoomNews {
                room: crate::recent::identity(url),
                to: hosts.clone(),
                main: url.clone(),
                me: me.to_string(),
                passed: Arc::default(),
                dial: several.then(|| {
                    let relay = url.clone();
                    Dial {
                        to: learn,
                        locate: Arc::new(move |known: &door::Known| sessions::target(&relay, known)),
                    }
                }),
            }),
            _ => None,
        };
        // Serving the room's members beside the join, while hosting is on.
        let mut alongside: Option<Abort> = None;

        // Read before the match below takes `peering` apart. A hosted room is
        // a room: nobody leaving ends it, and the status line stays on it.
        let in_room = matches!(peering, Peering::Join(_) | Peering::Host(_));
        // Only an iroh call has a path worth naming: an `https://` room goes
        // over plain QUIC, and the endpoint's counters would only ever say
        // "nothing moved".
        let over_iroh = match &peering {
            // As before every join went through the set: a room on an
            // `https://` relay with no hosts known stays without one, and
            // keeps none if it later dials a host heard of during the call
            // over iroh: nothing then logs or reports which way that
            // session's traffic goes (direct or through iroh's relays).
            // Left so for now; it is figures, not the call.
            Peering::Join(url) => {
                url.scheme() == "iroh" || host_rooms || !known.is_empty() || backups.iter().any(|backup| backup.scheme() == "iroh")
            }
            Peering::Dial(_) | Peering::Listen | Peering::Host(_) => true,
            Peering::Loopback | Peering::Idle => false,
        };
        // What reading each person's route needs beside the route itself.
        let routing = Routing {
            ways: Arc::default(),
            far: match &peering {
                Peering::Join(url) if url.scheme() == "iroh" => url.host_str().map(str::to_string),
                _ => None,
            },
        };
        // Where our media goes, for our own tile. A join over several sessions
        // says it as it moves (see `sessions`).
        local.set_sending(match &peering {
            Peering::Join(_) if !several => Some(arrival::Sending::Relay),
            Peering::Host(_) => Some(arrival::Sending::Guests),
            _ => None,
        });
        // For the host borders: without a relay server, the endpoint the room
        // meets at is a person, who carries everyone else's media.
        local.set_meets_at(match &peering {
            Peering::Host(_) => Some(arrival::MeetsAt::Us),
            Peering::Join(_) => routing.far.clone().map(arrival::MeetsAt::Endpoint),
            _ => None,
        });
        let peer_transport: Peer = match peering {
            Peering::Dial(peer) => {
                report(RemoteStatus::Dialing {
                    peer: peer.to_string(),
                });
                tracing::info!("dialing {peer}");
                // iroh dials a public key, not a hostname: the URL's host *is* the
                // endpoint id.
                let url: url::Url = format!("iroh://{peer}")
                    .parse()
                    .map_err(|error| format!("could not build a dial url: {error}"))?;
                connect(Connect {
                    config: &client_config,
                    p2p: &p2p,
                    outbound: &outbound,
                    inbound: inbound.clone(),
                    url,
                    label: peer.to_string(),
                    room: None,
                    status: status.clone(),
                    keyframe: keyframe.clone(),
                    ways: None,
                })?
            }
            Peering::Join(ref url) if !several => {
                let room = room_label(url);
                report(RemoteStatus::Joining { room: room.clone() });
                tracing::info!("joining {room} at {}", redacted(url));
                connect(Connect {
                    config: &client_config,
                    p2p: &p2p,
                    outbound: &outbound,
                    inbound: inbound.clone(),
                    url: url.clone(),
                    label: redacted(url),
                    room: Some(room),
                    status: status.clone(),
                    keyframe: keyframe.clone(),
                    ways: Some(routing.ways.clone()),
                })?
            }
            Peering::Join(ref url) => {
                let room = room_label(url);
                report(RemoteStatus::Joining { room: room.clone() });
                tracing::info!("joining {room} at {}", redacted(url));
                // Serving first, so its guests' links are there to fall back
                // on, and so a relay that is down cannot hold it up.
                let guests = moq_net::bandwidth::Producer::new();
                let guests_link = guests.consume();
                let heard = Arc::new(quiet::Heard::default());
                if shared {
                    alongside = host_alongside(Alongside {
                        p2p: p2p.clone(),
                        shared: outbound.clone(),
                        url: url.clone(),
                        doors: doors.clone(),
                        estimates: adapt::Estimates::new(guests),
                        local: local.clone(),
                        forwarded: forwarded.clone(),
                        heard: heard.clone(),
                    })
                    .await;
                }
                let several_config = several_ways(client_config.clone());
                // Its `iroh://` members (the room's hosts, or the host whose
                // invite this is) are dialled through our endpoint.
                let client = p2p.client(&several_config)?;
                // A scripted run's choice, said as the join starts.
                if let Some(to) = crate::args::Args::get().move_call.clone() {
                    local.move_call(to, &me.to_string());
                }
                let client = match &forwarded {
                    Some(forwarded) => client.with_stats(forwarded.outgoing()),
                    None => client,
                };
                sessions::join(sessions::Join {
                    client,
                    me: me.to_string(),
                    targets: sessions::targets(url, &backups, &known, &me.to_string(), alongside.is_some()),
                    outbound: outbound.clone(),
                    inbound: inbound.clone(),
                    ways: routing.ways.clone(),
                    hosting: shared,
                    estimate: estimate.clone(),
                    guests: alongside.is_some().then_some(guests_link),
                    heard: alongside.is_some().then_some(heard),
                    metrics: metrics.clone(),
                    local: local.clone(),
                    status: status.clone(),
                    keyframe: keyframe.clone(),
                    room,
                    bounce: crate::args::Args::get().bounce,
                    learned: learned.take().unwrap_or_else(|| futures_channel::mpsc::unbounded().1),
                    dials_below: alongside.is_some(),
                    backups: backups_watch.take().unwrap_or_else(|| tokio::sync::watch::channel(super::backup::Handed::default()).1),
                    reached: {
                        let room = crate::recent::identity(url);
                        let to = hosts.clone();
                        Box::new(move |tag: &str| {
                            let _ = to.unbounded_send(HostNews::BackupUp {
                                room: room.clone(),
                                tag: tag.to_string(),
                            });
                        })
                    },
                })
            }
            Peering::Listen => {
                report(RemoteStatus::Listening { me: me.to_string() });
                // The call's own estimate, fed from the live sessions. The
                // dialling side gets a persistent one from `Reconnect`; here
                // the call's is the persistent one, because it has to exist
                // before anyone has called.
                //
                // **Accepting is its own task, not a branch below.** A listener
                // has to watch two things at once -- new sessions and the ones
                // it has -- and `accept` parks half-finished handshakes on the
                // server itself, so dropping it mid-poll to take the other
                // branch could lose exactly the reconnection being waited for.
                let (accepting, mut events) = serve(Serve {
                    p2p: &p2p,
                    publisher: outbound.consume(),
                    subscriber: inbound.clone(),
                    door: None,
                    estimates: Some(adapt::Estimates::new(estimate.clone())),
                    metrics: metrics.clone(),
                    forwarded: None,
                    heard: None,
                })
                .await?;
                let status = status.clone();
                let keyframe = keyframe.clone();
                Peer {
                    // Nothing here dials, so "reconnecting" is only ever a count
                    // of live sessions: the peer redials us. What this adds is
                    // the ending a listener never had -- before it, a peer that
                    // dropped or quit outright left the call sitting at
                    // "connected" on a dead session until the app was restarted.
                    closed: Box::pin(async move {
                        // Aborted with this future, which is what stops the
                        // server when the attempt is over.
                        let _accepting = accepting;
                        let mut live = 0usize;
                        // Only the empty state has a deadline. A listener that
                        // has never been called waits forever, as it always did.
                        let mut empty_since: Option<tokio::time::Instant> = None;

                        loop {
                            let expiry = empty_since.map(|at| at + linger);
                            let expired = async move {
                                match expiry {
                                    Some(at) => tokio::time::sleep_until(at).await,
                                    None => std::future::pending::<()>().await,
                                }
                            };
                            tokio::select! {
                                () = expired => return "the peer did not come back".to_string(),
                                event = events.next() => match event {
                                    Some(true) => {
                                        // Reported on the way back only. The
                                        // first connection is the subscriber's
                                        // to announce, when the peer's video
                                        // actually arrives -- a session exists
                                        // some time before that is true.
                                        if empty_since.take().is_some() {
                                            tracing::info!("the peer is back");
                                            keyframe.ask();
                                            let _ = status.unbounded_send(
                                                RemoteStatus::Connected { peer: None },
                                            );
                                        }
                                        live += 1;
                                    }
                                    Some(false) => {
                                        live = live.saturating_sub(1);
                                        if live == 0 {
                                            tracing::warn!(
                                                "the peer's session ended; waiting for it to come back"
                                            );
                                            empty_since = Some(tokio::time::Instant::now());
                                            let _ = status
                                                .unbounded_send(RemoteStatus::Reconnecting);
                                        }
                                    }
                                    None => return "the listener stopped".to_string(),
                                },
                            }
                        }
                    }),
                    bandwidth: None,
                    stats: None,
                }
            }
            Peering::Host(room) => {
                let hosting = door::Hosting::open(room)?;
                // Guests find us by id alone, which works once a relay
                // server of n0's holds a connection for us; an invite
                // handed out before that is dialled into nothing. Bounded,
                // because a network without n0 can still be reached by a
                // guest on the same network.
                if !p2p.online(std::time::Duration::from_secs(10)).await {
                    tracing::warn!("n0's rendezvous did not answer within 10 s; guests may not find us until it does");
                }
                let room = format!("room {}, hosted here", hosting.room());
                let (accepting, mut events) = serve(Serve {
                    p2p: &p2p,
                    publisher: outbound.consume(),
                    subscriber: inbound.clone(),
                    door: Some(hosting.clone()),
                    estimates: Some(adapt::Estimates::new(estimate.clone())),
                    metrics: metrics.clone(),
                    forwarded: forwarded.clone(),
                    // Hosting alone, there is no relay to judge.
                    heard: None,
                })
                .await?;
                if let Some(forwarded) = &forwarded {
                    forwarded.set_serving(true);
                }
                // **Stdout, not the log.** The invite carries the door, and
                // the log file is what people attach to bug reports. Quoted,
                // because an unquoted `?` is a glob to zsh.
                println!(
                    "Hosting {}. Guests join with:\n  vdr --relay '{}'",
                    hosting.room(),
                    hosting.invite(&me.to_string())
                );
                tracing::info!("hosting {}; the invite went to stdout, not to this log", hosting.room());
                report(RemoteStatus::InRoom { room, via: None });
                Peer {
                    // Guests coming and going is the room's ordinary life,
                    // not the call's: it ends only when we stop serving.
                    closed: Box::pin(async move {
                        let _accepting = accepting;
                        let mut live = 0usize;
                        loop {
                            match events.next().await {
                                Some(true) => {
                                    live += 1;
                                    tracing::info!("a guest came in; {live} connected");
                                }
                                Some(false) => {
                                    live = live.saturating_sub(1);
                                    tracing::info!("a guest's session ended; {live} connected");
                                }
                                None => return "stopped hosting".to_string(),
                            }
                        }
                    }),
                    bandwidth: None,
                    stats: None,
                }
            }
            Peering::Loopback | Peering::Idle => return Err("no peer to call".to_string()),
        };

        // Below here the two sides are the same, which is the point of `Peer`.
        let Peer {
            closed: transport,
            bandwidth,
            stats,
        } = peer_transport;
        let mirroring = bandwidth.map(|source| Abort(tokio::spawn(adapt::mirror(source, estimate.clone()))));
        let rate = adapt::spawn(adapt::Follow {
            stream: adapt::Stream::Camera,
            estimate: link.estimate.clone(),
            lane: link.camera.clone(),
            beside: None,
            metrics: metrics.clone(),
            shown: Box::new(|| true),
        });
        let reporting = stats.map(|stats| {
            let metrics = metrics.clone();
            tokio::spawn(async move {
                let mut ticker = tokio::time::interval(std::time::Duration::from_millis(200));
                loop {
                    ticker.tick().await;
                    if let Some(stats) = stats.stats() {
                        metrics.set_connection(&stats);
                    }
                }
            })
        });
        let pathing = over_iroh.then(|| Abort(tokio::spawn(watch_path(p2p.clone(), metrics.clone()))));
        let metering = Abort(tokio::spawn(meter_sent(metrics.clone(), forwarded.clone())));

        // The person's wish to share a screen, served for this attempt. Its
        // own broadcast on the same outbound origin, so a share started now
        // reaches whoever this attempt connects to.
        let (quit_sharing, share_quit) = tokio::sync::oneshot::channel();
        let mut sharing = Abort(tokio::spawn(share::serve(
            share::Call {
                outbound: outbound.clone(),
                me: me.to_string(),
                local: local.clone(),
                keyframe: keyframe.clone(),
                preview: share.preview(),
                quality: share.quality_choice(),
                metrics: metrics.clone(),
                link: link.clone(),
                switches: share.switches(),
            },
            share.clone(),
            share_quit,
        )));

        // One loop for everything that arrives, because it all starts at the
        // same place: a participant announcing themselves. It replaces two
        // waits on one well-known path, which is what limited a call to exactly
        // two people.
        //
        // `hungup` is how it says the last person left -- deliberately, which is
        // the difference a control plane buys.
        let (hangup, mut hungup) = futures_channel::mpsc::unbounded::<String>();
        let decode = tokio::spawn(attend(
            inbound.consume(),
            me.to_string(),
            Reports {
                status: status.clone(),
                participants: participants.clone(),
                hangup,
                metrics: metrics.clone(),
                in_room,
                rooms: audio::Rooms {
                    local: local.clone(),
                    controls: controls.clone(),
                },
                news,
                routing,
            },
            engine,
        ));

        // **On a blocking thread, not in the `select!` below.** Converting a
        // frame and encoding it are synchronous and take a good fraction of the
        // interval between frames, so a loop doing them yields only when the
        // camera has nothing ready. Left as a branch here it starves everything
        // it shares a task with -- which is the transport, so the call does not
        // connect at all once the machine has no slack, and the cancel channel,
        // so the button waits on a frame.
        //
        // It owns the feed, the encoder and the producer while it runs and
        // hands the feed and the producer back on the way out, because the
        // next attempt needs the feed and this one still has to flush.
        //
        // **It is also where the video starts.** It waits for the camera's
        // first frame, sizes the encoder from it, and only then adds the video
        // track to the broadcast. A camera that is off holds this thread, not
        // the call; a camera turned on mid-call starts the video then.
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let mut encoding = tokio::task::spawn_blocking({
            let metrics = metrics.clone();
            let stop = stop.clone();
            let link = link.clone();
            let keyframe = keyframe.clone();
            let local = local.clone();
            let broadcast = broadcast.clone();
            let catalog = catalog.clone();
            let runtime = tokio::runtime::Handle::current();
            // **The encoder is built here, on the thread that uses it.** It
            // is not `Send` (a hardware session belongs to the thread that
            // opened it), so it can neither be handed in nor handed back. For
            // the same reason it is flushed here, before the feed and the
            // producer go back: the leave sequence below needs the media
            // finished before it says goodbye.
            move || {
                let mut feed = feed;
                // Taken and dropped, not encoded, as before this waited
                // outside: the tap keeps the last frame offered after the
                // camera is switched off, and encoding that would send a still
                // of someone who has turned their camera off.
                let first = loop {
                    if stop.load(std::sync::atomic::Ordering::Relaxed) {
                        return (feed, None, Ok(()));
                    }
                    match feed.wait_timeout(std::time::Duration::from_millis(100)) {
                        Ok(Some(frame)) => break frame,
                        Ok(None) => continue,
                        // Every tap gone: the camera side is shutting down,
                        // which ends the encode loop the same way.
                        Err(_) => return (feed, None, Ok(())),
                    }
                };
                tracing::info!("[video] first camera frame {}x{}; starting video", first.width, first.height);
                // Encoded smaller than captured, when the camera insists on
                // more than the link can carry. The bitrate follows from the
                // size, so this is where it gets decided.
                let (width, height, scale) = encode_size(first.width, first.height);
                metrics.set_encode_size(width, height);
                let mut config = moq_video::encode::Config::new(width, height, framerate());
                let opening_bitrate = crate::camera::bitrate_for(width, height, FRAMERATE);
                config.bitrate = Some(moq_net::bandwidth::Rate::from_bps(opening_bitrate));
                // A blocking thread is not inside the runtime, so it may block
                // on it. The probe is one encode, as it was on the call task.
                let mut producer = match runtime.block_on(add_video(&broadcast, &catalog, &mut config, VIDEO_PRIORITY)) {
                    Ok(producer) => producer,
                    Err(error) => return (feed, None, Err(error)),
                };
                let mut encoder = match moq_video::encode::Encoder::new(&config) {
                    Ok(encoder) => encoder,
                    Err(error) => {
                        let outcome = Err(format!("could not build an encoder: {error:#}"));
                        return (feed, Some(producer), outcome);
                    }
                };
                // Held until the encode loop ends, which is the stream's life:
                // dropping it hands the camera's room to the others. Reserved
                // at the opening rate, the most this encoder ever sends.
                let reservation = link
                    .allocator
                    .reserve(&producer.demand(), moq_net::bandwidth::Rate::from_bps(opening_bitrate));
                link.camera.follow(reservation.consume());
                link.camera.set_ceiling(opening_bitrate);
                // The target starts at the ceiling, and the rate loop only
                // writes when it moves it, so without this a sender the link
                // never holds back would show no rate all call.
                metrics.set_send_kbps((opening_bitrate / 1000) as u32);
                metrics.set_camera_cap_kbps((opening_bitrate / 1000) as u32);
                tracing::info!(
                    "encoding {width}x{height} at the {} rung with {}",
                    crate::args::Args::get().quality,
                    encoder.name()
                );
                metrics.set_encoder(encoder.name());
                let outcome = encode(
                    &mut feed,
                    &mut encoder,
                    &mut producer,
                    Steering {
                        scale,
                        lane: &link.camera,
                        keyframe: &keyframe.camera,
                        stop: &stop,
                        local: &local,
                        metrics: &metrics,
                    },
                );
                // A hardware encoder failing mid-call demotes the rest of this
                // run to software; the call's own retry then reopens on it.
                if demotes(&outcome, encoder.name()) {
                    tracing::warn!("[video] {} failed mid-call; software from now on", encoder.name());
                    HARDWARE_FAILED.store(true, std::sync::atomic::Ordering::Relaxed);
                }
                let outcome = outcome.map_err(Stopped::into_message);
                if let Ok(flushed) = encoder.flush_all() {
                    if !flushed.is_empty() && producer.publish_all(&flushed).is_ok() {
                        metrics.camera_sent(payload_bytes(&flushed));
                    }
                }
                drop(reservation);
                (feed, Some(producer), outcome)
            }
        });

        // Set when the encode thread is what ended the attempt, so the join
        // below knows not to await a handle that has already resolved.
        let mut encoded = None;

        // **Raced by reference, so the connection outlives the race.** Moving
        // it in dropped it the moment anything else won -- a click on Leave,
        // say -- and everything below then said goodbye down a line already
        // hung up. A relay reads a publisher that vanishes like that as a crash
        // and keeps its broadcasts up for its linger (5 s by default), so a
        // deliberate leave reached the room five seconds late.
        let mut transport = transport;
        let outcome = tokio::select! {
            error = &mut transport => Some(Err(error)),
            joined = &mut encoding => match joined {
                Ok(parts) => {
                    let outcome = parts.2.clone();
                    encoded = Some(parts);
                    Some(outcome)
                }
                Err(error) => Some(Err(format!("the encode thread failed: {error}"))),
            },
            left = hungup.next() => {
                match left {
                    Some(who) => tracing::info!("{who} hung up"),
                    None => tracing::warn!("the attendance loop stopped"),
                }
                Some(Ok(()))
            }
            cancelled = decisions.next() => match cancelled {
                Some(Peering::Idle) => None,
                Some(next) => {
                    queued = Some(next);
                    None
                }
                None => Some(Err("the connect control went away".to_string())),
            },
        };

        // Whatever won the race, the encode thread has to be told to stop and
        // then waited for: a blocking task cannot be cancelled out from under
        // itself, and the feed and producer are needed here. The thread has
        // flushed the encoder by the time it returns.
        stop.store(true, std::sync::atomic::Ordering::Relaxed);
        let (feed, producer) = match encoded {
            Some((feed, producer, _)) => (feed, producer),
            None => match encoding.await {
                Ok((feed, producer, _)) => (feed, producer),
                Err(error) => return Err(format!("the encode thread failed: {error}")),
            },
        };

        // **The share stops first**, by the same rule as the camera below: its
        // media finished and its broadcast closed before `Leaving` is said.
        // The wish goes too, so the next call does not start sharing.
        share.set(None);
        let _ = quit_sharing.send(());
        if tokio::time::timeout(share::STOP_WITHIN + std::time::Duration::from_millis(100), &mut sharing.0)
            .await
            .is_err()
        {
            tracing::warn!("[share] the share did not stop in time; leaving anyway");
        }
        drop(sharing);

        // **Finish the media, then say goodbye, then unannounce** -- in that
        // order, because each step is only true once the one before it is.
        // Writing a flushed frame into a broadcast that has already been
        // finished re-announces it, which the peer reads as somebody leaving and
        // immediately rejoining; observed as a `left`/`joined` pair 53
        // microseconds apart before this was ordered properly.
        if let Some(producer) = producer {
            producer.finish().ok();
        }

        // **Said, then shown.** The document is advisory -- it is what lets the
        // peer say "they hung up" rather than "they vanished" -- but `finish`
        // is what ends it: a deliberate unannounce closes the broadcast on the
        // peer immediately, where an abrupt loss lingers for the reconnect
        // window instead. If the last word does not make it, the unannounce
        // still does.
        // The announcer goes first, so nothing it says can follow `Leaving`.
        drop(announcing);
        say(
            &presence,
            Presence {
                state: State::Leaving,
                ..Presence::here(&local)
            },
        );
        // A beat between saying it and ending the broadcast it is said on. A
        // relay tears a cleanly finished broadcast down at once, and a
        // document written in the same instant goes down with it -- observed:
        // with the line kept open the leave arrived instantly but `Leaving`
        // never did. (Before that, an abrupt close made the relay keep the
        // broadcast up for its linger, which delivered the word by accident.)
        // Finishing the presence track first, with no pause, was tried and
        // lost the word just the same: nothing reports that the relay has
        // forwarded it, so a short bound is what there is.
        tokio::time::sleep(GOODBYE_SAY).await;
        control.close();
        broadcast.close();
        // Long enough for the finishes above to leave, then the line goes. No
        // handle says when they have, so this is a bound rather than a wait
        // for something; short, because a leave should feel instant.
        tokio::time::sleep(GOODBYE_FLUSH).await;
        drop(transport);
        // Ends every guest's session with the call, and with it what we say
        // about hosting; the goodbye above still carried it, so nobody reads
        // our leaving as having stopped.
        drop(alongside);
        local.set_offer(None);
        decode.abort();
        rate.abort();
        drop(mirroring);
        if let Some(reporting) = reporting {
            reporting.abort();
        }
        // Before the clear, which resets the path, so nothing writes after it.
        drop(pathing);
        drop(metering);
        metrics.clear();
        drop(aec_report);
        // The publication, then the capture: the device closes.
        drop(microphone);
        controls.detach();
        // Requests went to a room that is gone, and "muted by" was about it.
        // The mic button stays red if the mic is still off, which is honest
        // on its own.
        local.clear_asks();
        // Our report was about a link that is gone.
        local.clear_report();
        // Ends every share's turn, so the bar's "Screen recording is off"
        // does not outlive the call, and a straggling share thread can write
        // nothing into the next one.
        local.begin_share(0);
        // The subroom was in a room that is gone now: the next call starts in
        // its main room, not in a name nobody else is using.
        local.set_room(None);
        // Out of the room, our media goes nowhere.
        local.set_sending(None);
        local.set_held(Vec::new());
        local.set_backup_reach(std::collections::BTreeMap::new());
        local.set_backups_said(Vec::new());
        local.set_meets_at(None);
        // Aborting the loop above stops the per-participant tasks with it, but
        // the tiles are the interface's and have to be taken down by name.
        let _ = participants.unbounded_send(ParticipantEvent::Cleared);

        parked = Some(feed);

        // **An ending is not the end of the thread.** The endpoint is still
        // bound and our key is still the one we handed out, so a call that
        // dropped for good can be replaced from the same window -- which is the
        // difference between a reconnection policy and a restart.
        match outcome {
            Some(Ok(())) => {
                tracing::info!("call ended");
                ending = Some(RemoteStatus::Ended);
            }
            Some(Err(error)) => {
                tracing::error!("call failed: {error}");
                ending = Some(RemoteStatus::Failed {
                    error: explain(error),
                });
            }
            None => tracing::info!("call cancelled; back to idle"),
        }
    }
}

/// Pulls camera frames off the tap, encodes them, and publishes them.
///
/// The loopback's loop verbatim -- which is the point of having had one.
/// What the call thread steers the encode loop with, from outside it.
struct Steering<'a> {
    /// Integer downscale from capture to encode size.
    scale: usize,
    /// The camera's lane, where the rate loop leaves a new bitrate.
    lane: &'a adapt::Lane,
    /// Set when a peer rejoins and needs a keyframe.
    keyframe: &'a std::sync::atomic::AtomicBool,
    /// Set when the attempt is over.
    stop: &'a std::sync::atomic::AtomicBool,
    /// Ourselves: the encode loop records our camera-to-wall-clock pairing.
    local: &'a PeerStats,
    /// Where the bytes it publishes are counted.
    metrics: &'a Metrics,
}

/// The bytes in a batch of encoded frames, as handed to the transport.
pub(super) fn payload_bytes(encoded: &[moq_video::encode::Encoded]) -> usize {
    encoded.iter().map(|frame| frame.payload.len()).sum()
}

/// How the camera's encode loop ended badly.
///
/// **Only the encoder's own failure says anything about the encoder.** A
/// publish that fails is the track's or the session's, and treating it as
/// the hardware encoder failing would put the rest of the process on
/// software for a fault the encoder never had.
#[derive(Debug)]
enum Stopped {
    /// The encoder could not encode a frame.
    Encoder(String),
    /// What it encoded could not be published.
    Publish(String),
}

impl Stopped {
    fn into_message(self) -> String {
        match self {
            Self::Encoder(message) | Self::Publish(message) => message,
        }
    }
}

/// Whether an encode loop that ended with `outcome`, on the encoder named
/// `encoder`, is a hardware encoder failing.
fn demotes(outcome: &Result<(), Stopped>, encoder: &str) -> bool {
    matches!(outcome, Err(Stopped::Encoder(_))) && encoder != SOFTWARE_ENCODER
}

fn encode(
    feed: &mut FrameFeed,
    encoder: &mut moq_video::encode::Encoder,
    producer: &mut super::fresh::Video,
    steering: Steering<'_>,
) -> Result<(), Stopped> {
    let Steering {
        scale,
        lane,
        keyframe,
        stop,
        local,
        metrics,
    } = steering;
    // For as long as this producer: the camera turned off and on again is
    // the same track, and its timeline must keep rising (see `stamps`).
    let mut rising = super::stamps::Rising::default();
    loop {
        // The only way out other than the camera going away. Checked per frame
        // rather than per sleep, so a busy encoder still notices promptly.
        if stop.load(std::sync::atomic::Ordering::Relaxed) {
            return Ok(());
        }
        // Applied here because this thread owns the encoder. A rate arriving
        // mid-frame waits for the next one, which is well inside what the
        // control loop ramps over.
        if let Some(bitrate) = lane.take() {
            if let Err(error) = encoder.set_bitrate(moq_net::bandwidth::Rate::from_bps(bitrate)) {
                tracing::warn!("could not move the encoder to {bitrate} bps: {error:#}");
            }
        }
        // A peer that has just rejoined is holding a frozen tile until it gets
        // one of these. Asked for on the next frame rather than immediately,
        // which is the same rule the bitrate above follows and for the same
        // reason: this thread owns the encoder.
        if keyframe.swap(false, std::sync::atomic::Ordering::Relaxed) {
            if let Err(error) = encoder.cut() {
                tracing::warn!("could not ask the encoder for a keyframe: {error:#}");
            }
        }
        // `take` errors only when every tap has dropped: the camera going away
        // for good, rather than a gap between frames.
        let frame = match feed.take() {
            Ok(Some(frame)) => frame,
            Ok(None) => {
                std::thread::sleep(std::time::Duration::from_millis(2));
                continue;
            }
            Err(_) => return Ok(()),
        };

        let Some(surface) = frame.to_i420_surface(scale) else {
            continue;
        };
        let stamp = rising.stamp(frame.timestamp.as_micros() as u64);
        // The encoder paces on these, so a wrong one stalls the stream.
        let Ok(timestamp) = moq_net::Timestamp::from_micros(stamp) else {
            tracing::warn!("frame timestamp out of range; skipping");
            continue;
        };
        // Pairs this frame's camera time with the wall clock, for the presence
        // document to carry. Taken as the frame is encoded, a few ms after
        // capture, so measured delays read that much short -- small next to
        // what is being measured, and stated where the numbers are reported.
        // The published stamp, not the capture's: it is what a viewer reads.
        local.set_clock(Clock::now(stamp));
        let encoded = encoder
            .encode_all(&moq_video::Frame::new(timestamp, surface))
            .map_err(|error| Stopped::Encoder(format!("encode failed: {error:#}")))?;
        if !encoded.is_empty() {
            if let Err(error) = producer.publish_all(&encoded) {
                match super::stamps::refusal(&error) {
                    // Skipped, and a keyframe asked for, since what follows
                    // a skipped frame cannot be decoded without one.
                    Some(refusal) => {
                        if refusal == super::stamps::Refusal::Rewind {
                            tracing::warn!("[video] the track refused a frame stamped below its edge; skipping it and moving on");
                            rising.refused();
                        } else {
                            tracing::debug!("[video] skipping a frame until the next keyframe");
                        }
                        if let Err(error) = encoder.cut() {
                            tracing::warn!("could not ask the encoder for a keyframe: {error:#}");
                        }
                        continue;
                    }
                    None => return Err(Stopped::Publish(format!("publish failed: {error:#}"))),
                }
            }
            metrics.camera_sent(payload_bytes(&encoded));
            metrics.camera_frames(encoded.len());
        }
    }
}

/// Everywhere the attendance loop reports, gathered so its signature stays
/// readable rather than growing a parameter per audience.
struct Reports {
    /// What the call is doing.
    status: UnboundedSender<RemoteStatus>,
    /// Who is here, and where their frames land.
    participants: UnboundedSender<ParticipantEvent>,
    /// Said once, when the last of them has gone deliberately.
    hangup: UnboundedSender<String>,
    /// Link numbers, for the stats file's link line.
    metrics: Arc<Metrics>,
    /// Whether this is a room on a relay rather than one peer.
    ///
    /// Changes two rules. Everyone leaving does not end it -- a room stays open
    /// for whoever comes next, and only Hang up leaves. And no single peer is
    /// "who we are connected to", so the status line stays on the room.
    in_room: bool,
    /// Our own subroom and the volume for everyone outside it, which each
    /// peer's audio task reads on every frame.
    rooms: audio::Rooms,
    /// Where hosts heard in this room are reported, on a join.
    news: Option<RoomNews>,
    /// What reading each person's route needs beside the route.
    routing: Routing,
}

/// What reading a route needs beside the route (see `arrival`).
struct Routing {
    /// The sessions of ours a route can name, and which way into the room
    /// each is.
    ways: Arc<arrival::Ways>,
    /// The endpoint id we joined at, over iroh: a person, when the room is
    /// hosted with `--host`, or else a relay that is never in the room.
    far: Option<String>,
}

/// Watches who is here, and gives each of them a tile and a decoder.
///
/// **An announcement is the join, and its withdrawal is the leave** -- there is
/// no separate presence mechanism to keep in step with this one. `announced()`
/// yields an announcement for a broadcast appearing and a retraction for it
/// going away, so membership is read off the same stream the media arrives on.
///
/// **But a withdrawal is a leave only once it outlasts its grace**
/// (`grace.rs`). A change of route never reaches this loop: within one
/// identity the library carries reads across, and another identity taking
/// the path keeps it listed. What does is the path served by nothing that
/// reaches us for a moment (the only way to them going, a quick rejoin), and
/// that is no leave while it comes back within the grace: their readers,
/// which follow the path themselves, are already reading it again, into the
/// tile they have. A goodbye said in presence makes every withdrawal of
/// theirs a leave at once.
///
/// This replaced two separate waits on one well-known path, which was the thing
/// that made a call exactly two people. Through a relay this is the whole room:
/// the relay roots our subscription at the room's path, so every participant in
/// it is announced here relative to that path, as `<id>/camera.hang`.
async fn attend(
    inbound: moq_net::origin::Consumer,
    me: String,
    reports: Reports,
    engine: Option<moq_audio::playback::Engine>,
) {
    use super::grace::{GRACE, Strand};
    let Reports {
        status,
        participants,
        hangup,
        metrics,
        in_room,
        rooms,
        news,
        routing,
    } = reports;
    // The stats file, if asked for (`--stats`). A file that cannot be opened is
    // a line in the log, not a failed call.
    let mut stats_file = crate::args::Args::get().stats.as_ref().and_then(|path| {
        std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .map_err(|error| tracing::warn!("cannot write stats to {}: {error}", path.display()))
            .ok()
    });
    // Once a second for the whole call: the connection report, each peer's
    // delays drained into figures, and the stats file when there is one.
    let mut stats_tick = tokio::time::interval(std::time::Duration::from_secs(1));
    let mut reporter = super::report::Reporter::default();
    // Each node's health, judged once a second: logged and written to the
    // stats file, never acted on, and handed to the room map while it is
    // open. Whether the map's slot holds anything, so closing it empties the
    // slot once rather than every second.
    let mut nodes = super::health::Nodes::default();
    let mut health_shown = false;
    let mut announced = inbound.announced();
    // Which session each broadcast's route came in on, as it changes: a
    // move between our sessions is delivered in place, with no listing.
    let mut routes = inbound.routes();
    let mut here = Here::default();
    // **Cloned per participant, never taken.** Clones of an engine share its
    // device and its mix, so each peer becomes one more sink in the same output
    // -- and the echo canceller, built from this engine, subtracts that whole
    // mix. `None` only when there is no output device at all.
    // Where the per-participant readers report a goodbye. One arbiter, so the
    // rule for "is the call over" is written once.
    let (saying, mut said) = futures_channel::mpsc::unbounded::<String>();
    // What peers ask of us, shared by every presence reader in this call.
    let asked = Asked {
        me: me.clone(),
        rooms: rooms.clone(),
        seen: Arc::default(),
    };
    // Whose `routes.json` we read, while our map is open: none otherwise.
    let mut following: std::collections::HashMap<String, Abort> = std::collections::HashMap::new();
    let gone = Gone {
        participants: &participants,
        hangup: &hangup,
        in_room,
        news: news.as_ref(),
    };

    loop {
        let due = here.departures.next();
        let update = tokio::select! {
            update = announced.next() => match update {
                Some(update) => update,
                None => break,
            },
            _ = stats_tick.tick() => {
                reporter.tick(std::time::Instant::now(), &metrics, &rooms.local, &here.people, &here.present, &me);
                let health = judge_nodes(&mut nodes, std::time::Instant::now(), &me, &rooms.local, &here.people, &here.present);
                if rooms.local.map_open() {
                    rooms.local.set_health(health.iter().map(super::health::shown).collect());
                    health_shown = true;
                } else if health_shown {
                    rooms.local.set_health(Vec::new());
                    health_shown = false;
                }
                note_routes(&here.came_in, &here.people, &mut here.routes, &routing, in_room, &rooms.local, &me);
                follow_all_routes(&rooms.local, &here.present, &here.people, &mut following, &inbound);
                if let Some(file) = stats_file.as_mut() {
                    write_stats(file, &me, &rooms.local, &here.people, &metrics, &health);
                }
                // A share whose sharer has since said they stopped is a stop,
                // not a change of route: its tile comes down now.
                for id in here.departures.of(Strand::Screen) {
                    if here.stopped_sharing(&id) {
                        here.departures.release(&id, Strand::Screen);
                        here.screen_left(&id, &gone);
                    }
                }
                continue;
            }
            _ = until(due) => {
                for (id, strand) in here.departures.expired(std::time::Instant::now()) {
                    tracing::info!("{id}'s {} did not come back within {} ms", strand_name(strand), GRACE.as_millis());
                    here.left(&id, strand, &gone);
                }
                continue;
            }
            Some(event) = routes.next() => {
                here.route_changed(&event, &me);
                continue;
            }
            goodbye = said.next() => {
                if let Some(id) = goodbye {
                    tracing::info!("{id} is leaving");
                    here.goodbyes.entry(id.clone()).or_insert(false);
                    here.listening.remove(&id);
                    // Nothing of theirs is coming back on another route.
                    for strand in here.departures.release_all(&id) {
                        here.left(&id, strand, &gone);
                    }
                    if here.present.remove(&id) && here.present.is_empty() {
                        alone(&hangup, id, in_room);
                    }
                }
                continue;
            }
        };
        // A listing: each path present or absent, nothing for a re-priced
        // route. A change of route within one identity is no change here
        // (the library carries the reads across), and another identity
        // taking a path keeps it present, which only the readers' own
        // `follow` sees. Absent is the path served by nothing that reaches
        // us: a leave, or the only way to them gone a moment.
        let (update, active) = match update {
            moq_net::announce::Event::Present(update) => (update, true),
            moq_net::announce::Event::Absent(update) => (update, false),
            _ => continue,
        };
        let path = update.prefix.as_str().to_string();
        // Our own broadcasts come back to us on a join over several sessions,
        // through whoever bridges them: each session offers from a gate with a
        // hop of its own (see `sessions::Gate`), so a session's split horizon
        // no longer hides them. Skipped before asking for the broadcast, so
        // reading them back opens nothing.
        //
        // Through a relay a session's own broadcasts should not come back
        // either -- the relay does not announce a session's own broadcasts
        // back to it -- but that is the relay's rule, not ours, so the check
        // stays for every kind.
        let Some((id, strand)) = controller_of(&path)
            .map(|id| (id, Strand::Presence))
            .or_else(|| sharer_of(&path).map(|id| (id, Strand::Screen)))
            .or_else(|| participant_of(&path).map(|id| (id, Strand::Camera)))
        else {
            tracing::debug!("ignoring an announcement at {path}");
            continue;
        };
        if id == me.as_str() {
            continue;
        }
        let id = id.to_string();
        if !active {
            if here.holds(&id, strand) {
                tracing::debug!("{id}'s {} was withdrawn; waiting for it to come back", strand_name(strand));
                here.departures.retracted(&id, strand, std::time::Instant::now());
            } else {
                here.left(&id, strand, &gone);
            }
            continue;
        }
        let returned = here.departures.announced(&id, strand);
        // Back within the grace, or listed again while we read them: their
        // readers follow the path themselves, and are already reading
        // whatever serves it now. Starting them again would only cut a
        // picture or a voice that carries on.
        if here.reading(&id, strand) {
            match returned {
                Some(at) => tracing::info!("{id}'s {} is back after {} ms", strand_name(strand), at.elapsed().as_millis()),
                None => tracing::debug!("{id}'s {} listed again; still reading it", strand_name(strand)),
            }
            continue;
        }
        let broadcast = match inbound.request(path.as_str(), None).await {
            Ok(broadcast) => broadcast,
            Err(error) => {
                tracing::warn!("could not open the broadcast at {path}: {error:#}");
                // Still a withdrawal waiting to become a leave, rather than a
                // tile left with nothing feeding it.
                if let Some(at) = returned {
                    here.departures.retracted(&id, strand, at);
                }
                continue;
            }
        };
        let stats = here.people.entry(id.clone()).or_default().clone();
        let asking = || follow::Asking {
            inbound: inbound.clone(),
            path: path.clone(),
        };

        match strand {
            Strand::Presence => {
                here.present.insert(id.clone());
                // A reader that ended (said goodbye) is stopped before the
                // new one starts: on its way out it drops their invite, which
                // must not undo what the new one hears.
                if let Some(old) = here.listening.remove(&id) {
                    old.stop().await;
                }
                // Their routes are read again too, while our map is open:
                // the old read may still hang on the presence that went.
                if let Some(old) = following.remove(&id) {
                    old.stop().await;
                    following.insert(id.clone(), Abort(tokio::spawn(follow_routes(inbound.clone(), id.clone(), stats.clone()))));
                }
                here.listening.insert(
                    id.clone(),
                    Abort(tokio::spawn(listen(
                        inbound.clone(),
                        broadcast,
                        id.clone(),
                        saying.clone(),
                        stats,
                        asked.clone(),
                        news.clone(),
                    ))),
                );
            }
            Strand::Screen => {
                // A new tile; the one they have if a reader of it ended. Its
                // old reader goes before the new one starts, so the slot
                // never has two.
                let slot = match here.sharing.remove(&id) {
                    Some((slot, reader)) => {
                        drop(reader);
                        slot
                    }
                    None => {
                        tracing::info!("{id} is sharing a screen");
                        let slot = FrameSlot::default();
                        let _ = participants.unbounded_send(ParticipantEvent::Joined {
                            id: id.clone(),
                            slot: slot.clone(),
                            stats,
                            feed: Feed::Screen,
                        });
                        slot
                    }
                };
                // The seam for a shared screen's sound, which is not sent
                // yet. It would ride in this broadcast, and be played as
                // the camera branch below plays a voice: with a clone of
                // `engine`, `audio::subscribe(broadcast, ..)`.
                let _audio: Option<moq_audio::playback::Engine> = None;
                let reader = Abort(tokio::spawn(watch(
                    asking(),
                    broadcast,
                    slot.clone(),
                    format!("{id}/screen"),
                    // A screen arriving is not the call connecting.
                    None,
                    // **A meter of its own**: `watch` writes frame
                    // rate and delay into it, and the share must not
                    // overwrite their camera's numbers.
                    Arc::new(PeerStats::default()),
                    metrics.clone(),
                )));
                here.sharing.insert(id, (slot, reader));
            }
            Strand::Camera => {
                // The same for a camera.
                let slot = match here.attending.remove(&id) {
                    Some((slot, readers)) => {
                        drop(readers);
                        slot
                    }
                    None => {
                        tracing::info!("{id} joined");
                        if let Some(left) = here.gone.remove(&id) {
                            tracing::info!("{id} back after {} ms", left.elapsed().as_millis());
                        }
                        let slot = FrameSlot::default();
                        let _ = participants.unbounded_send(ParticipantEvent::Joined {
                            id: id.clone(),
                            slot: slot.clone(),
                            stats: stats.clone(),
                            feed: Feed::Camera,
                        });
                        slot
                    }
                };
                let mut tasks = vec![Abort(tokio::spawn(watch(
                    asking(),
                    broadcast.clone(),
                    slot.clone(),
                    id.clone(),
                    (!in_room).then(|| status.clone()),
                    stats.clone(),
                    metrics.clone(),
                )))];
                if let Some(engine) = engine.clone() {
                    let peer = id.clone();
                    let stats = stats.clone();
                    let rooms = rooms.clone();
                    if crate::args::Args::get().audio_stall.is_some() {
                        static IGNORED: std::sync::Once = std::sync::Once::new();
                        IGNORED.call_once(|| tracing::warn!("--audio-stall is for --loopback only; ignored in a call"));
                    }
                    let asking = asking();
                    tasks.push(Abort(tokio::spawn(async move {
                        audio::subscribe(Some(asking), broadcast, peer, engine, stats, Some(rooms), None).await;
                    })));
                } else if !crate::args::Args::get().no_audio {
                    tracing::warn!("[audio] {id} cannot be heard: there is no output device");
                }
                here.attending.insert(id, (slot, tasks));
            }
        }
    }
}

/// Sleeps until `at`, or for ever without one.
async fn until(at: Option<std::time::Instant>) {
    match at {
        Some(at) => tokio::time::sleep_until(at.into()).await,
        None => std::future::pending().await,
    }
}

fn strand_name(strand: super::grace::Strand) -> &'static str {
    match strand {
        super::grace::Strand::Presence => "presence",
        super::grace::Strand::Camera => "camera",
        super::grace::Strand::Screen => "screen",
    }
}

/// Where a leave is told: the tiles, and the call when it leaves us alone.
struct Gone<'a> {
    participants: &'a UnboundedSender<ParticipantEvent>,
    hangup: &'a UnboundedSender<String>,
    in_room: bool,
    /// Where a leave is told to the join's sessions, which let go of a host
    /// that left once its session ends.
    news: Option<&'a RoomNews>,
}

/// Everyone the attendance loop knows of, and what it runs for them.
#[derive(Default)]
struct Here {
    /// Each person's camera tile, and its readers. Dropping the readers
    /// aborts them, so leaving is the same operation as the attempt ending.
    attending: std::collections::HashMap<String, (FrameSlot, Vec<Abort>)>,
    /// When each person's camera last went, so its return can say how long
    /// their tile was gone: what a move of the call is judged by from logs.
    gone: std::collections::HashMap<String, std::time::Instant>,
    /// Who has a live control broadcast. Presence is this, not the camera: a
    /// participant with no video is still on the call, and this is the set
    /// whose emptying means the call is over.
    present: std::collections::HashSet<String>,
    listening: std::collections::HashMap<String, Abort>,
    /// Whose shared screen we are decoding, into which tile. A map of its
    /// own: a share comes and goes without its sharer doing either.
    sharing: std::collections::HashMap<String, (FrameSlot, Abort)>,
    /// One per person, shared by their presence reader and their tile, so
    /// what they say about their camera reaches the tile showing it. Either
    /// broadcast may be announced first, hence get-or-insert at both.
    people: std::collections::HashMap<String, Arc<PeerStats>>,
    /// Which of our sessions each person's camera and presence came in on,
    /// by the id it gave its peer (`None` for none: a guest's), as their
    /// routes last said. Read once a second rather than as it changes, so
    /// their presence has had time to say where their media goes.
    came_in: std::collections::HashMap<(String, super::grace::Strand), Option<u64>>,
    routes: std::collections::HashMap<String, arrival::Arrival>,
    /// Withdrawals waiting to see whether they are a change of route.
    departures: super::grace::Departures,
    /// Who said goodbye, and whether their presence has since been
    /// withdrawn: their withdrawals are leaves at once, a bounce's included,
    /// until nothing of theirs is left here (`forget_if_gone`).
    goodbyes: std::collections::HashMap<String, bool>,
}

impl Here {
    /// Whether a withdrawal of `id`'s `strand` waits out a grace rather
    /// than being a leave at once: only for something we show, and never
    /// after a goodbye, or for a share its sharer has said is over.
    fn holds(&self, id: &str, strand: super::grace::Strand) -> bool {
        use super::grace::Strand;
        if self.goodbyes.contains_key(id) {
            return false;
        }
        match strand {
            Strand::Presence => self.present.contains(id),
            Strand::Camera => self.attending.contains_key(id),
            Strand::Screen => self.sharing.contains_key(id) && !self.stopped_sharing(id),
        }
    }

    /// Whether readers of `id`'s `strand` are running: they follow the
    /// path themselves for as long as they run.
    fn reading(&self, id: &str, strand: super::grace::Strand) -> bool {
        use super::grace::Strand;
        match strand {
            Strand::Presence => self.present.contains(id) && self.listening.contains_key(id),
            Strand::Camera => self.attending.contains_key(id),
            Strand::Screen => self.sharing.contains_key(id),
        }
    }

    /// Whether `id`'s presence, once heard, says they are not sharing.
    fn stopped_sharing(&self, id: &str) -> bool {
        self.people.get(id).is_some_and(|stats| stats.heard() && !stats.sharing())
    }

    /// Notes which session a camera's or a presence's route came in on now,
    /// or that it has none.
    fn route_changed(&mut self, event: &moq_net::origin::RouteEvent, me: &str) {
        use super::grace::Strand;
        use moq_net::origin::RouteKind;
        let path = event.announce.prefix.as_str();
        let Some((id, strand)) = controller_of(path)
            .map(|id| (id, Strand::Presence))
            .or_else(|| participant_of(path).map(|id| (id, Strand::Camera)))
        else {
            return;
        };
        if id == me {
            return;
        }
        let key = (id.to_string(), strand);
        match event.kind {
            RouteKind::Start | RouteKind::Update | RouteKind::Restart => {
                self.came_in.insert(key, event.announce.route.peer_node().map(|node| node.get()));
            }
            RouteKind::End | RouteKind::Offline => {
                self.came_in.remove(&key);
            }
            _ => {}
        }
    }

    fn left(&mut self, id: &str, strand: super::grace::Strand, gone: &Gone) {
        use super::grace::Strand;
        match strand {
            Strand::Presence => self.presence_left(id, gone),
            Strand::Camera => self.camera_left(id, gone),
            Strand::Screen => self.screen_left(id, gone),
        }
    }

    /// Forgets `id`'s goodbye once nothing of theirs is left, their
    /// presence's withdrawal included (a goodbye already takes them out of
    /// `present`), so a later return with the same key is graced like
    /// anyone's.
    fn forget_if_gone(&mut self, id: &str) {
        let presence_gone = self.goodbyes.get(id).copied().unwrap_or(false);
        if presence_gone && !self.present.contains(id) && !self.attending.contains_key(id) && !self.sharing.contains_key(id) {
            self.goodbyes.remove(id);
        }
    }

    fn camera_left(&mut self, id: &str, gone: &Gone) {
        tracing::info!("{id} left");
        self.gone.insert(id.to_string(), std::time::Instant::now());
        self.attending.remove(id);
        // Forgotten once all of their broadcasts are gone, so a rejoin with
        // the same key starts from "on" rather than their last word.
        if !self.present.contains(id) && !self.sharing.contains_key(id) {
            self.people.remove(id);
        }
        let _ = gone.participants.unbounded_send(ParticipantEvent::Left {
            id: id.to_string(),
            feed: Feed::Camera,
        });
        self.forget_if_gone(id);
    }

    fn screen_left(&mut self, id: &str, gone: &Gone) {
        tracing::info!("{id} stopped sharing");
        self.sharing.remove(id);
        if !self.present.contains(id) && !self.attending.contains_key(id) {
            self.people.remove(id);
        }
        let _ = gone.participants.unbounded_send(ParticipantEvent::Left {
            id: id.to_string(),
            feed: Feed::Screen,
        });
        self.forget_if_gone(id);
    }

    fn presence_left(&mut self, id: &str, gone: &Gone) {
        // Their media waiting on a grace goes with them: nothing of theirs
        // comes back on another route once they are gone.
        for strand in self.departures.release_all(id) {
            match strand {
                super::grace::Strand::Camera => self.camera_left(id, gone),
                super::grace::Strand::Screen => self.screen_left(id, gone),
                super::grace::Strand::Presence => {}
            }
        }
        self.came_in.retain(|(who, _), _| who != id);
        if self.routes.remove(id).is_some() {
            if let Some(stats) = self.people.get(id) {
                stats.set_arrival(None);
            }
        }
        // The authoritative goodbye. Deliberate, it arrives at once;
        // abrupt, it waits out the linger and the grace, by which time the
        // reconnect has already given up.
        //
        // **The reader is let go, not killed.** Through a relay the
        // unannounce can overtake the last document -- the `Leaving` said
        // just before it -- and aborting the reader here threw that word
        // away: a hang-up then looked exactly like a drop. It ends by itself
        // once the document arrives or the track closes; the grace only
        // bounds a reader that never hears either.
        if let Some(reader) = self.listening.remove(id) {
            tokio::spawn(async move {
                tokio::time::sleep(GOODBYE_GRACE).await;
                drop(reader);
            });
        }
        if self.present.remove(id) && self.present.is_empty() {
            alone(gone.hangup, id.to_string(), gone.in_room);
        }
        // Their screen goes with them, rather than lingering on the relay
        // after a leave. Their camera is left to its own retract, which
        // `Leaving` already hastens.
        if self.sharing.remove(id).is_some() {
            tracing::info!("{id} left while sharing; dropping their screen");
            let _ = gone.participants.unbounded_send(ParticipantEvent::Left {
                id: id.to_string(),
                feed: Feed::Screen,
            });
        }
        if !self.attending.contains_key(id) {
            self.people.remove(id);
        }
        if let Some(presence_gone) = self.goodbyes.get_mut(id) {
            *presence_gone = true;
        }
        // Only here, past the grace or after a goodbye: a bounce is never
        // told as a leave.
        if let Some(dial) = gone.news.and_then(|news| news.dial.as_ref()) {
            let _ = dial.to.unbounded_send(sessions::Learned::Left(id.to_string()));
        }
        self.forget_if_gone(id);
    }
}

/// Reads through whom each person arrives from the session their route
/// came in on (their camera's, or their presence's while they have none),
/// and on a change sets it on their entry (which their tile polls) and logs
/// it, so a scripted run can be judged from the log. Nobody is read before
/// their presence has arrived: what they say about where their media goes
/// is part of the reading.
///
/// **And works out our `routes.json`, only while it is wanted**: someone
/// subscribed to it, or our own map open. Otherwise nothing beyond the
/// arrivals is worked out, and the last document is let go.
///
/// Outside a room (a call dialled to one peer) there is nobody between.
fn note_routes(
    came_in: &std::collections::HashMap<(String, super::grace::Strand), Option<u64>>,
    people: &std::collections::HashMap<String, Arc<PeerStats>>,
    said: &mut std::collections::HashMap<String, arrival::Arrival>,
    routing: &Routing,
    in_room: bool,
    local: &PeerStats,
    me: &str,
) {
    use super::grace::Strand;
    let far = routing.far.as_deref().filter(|far| people.contains_key(*far));
    let wanted = local.routes_wanted() || local.map_open();
    let mut ways: std::collections::BTreeMap<String, Option<super::web::LastHop>> = std::collections::BTreeMap::new();
    for (id, stats) in people.iter().filter(|(id, stats)| stats.heard() && id.as_str() != me) {
        let node = came_in.get(&(id.clone(), Strand::Camera)).or_else(|| came_in.get(&(id.clone(), Strand::Presence)));
        // No route to them at all, or one through a session we no longer
        // hold: nothing arrives, and what was said before is taken back
        // rather than left standing (a reading of the relay outlived the
        // relay's session that way, seen).
        let arrival = match (node, in_room) {
            (None, _) => None,
            (Some(&node), true) => arrival::Entry::of(node, &routing.ways).map(|entry| {
                if wanted {
                    // What we observed, and nothing of their word: a viewer
                    // has that from their presence.
                    ways.insert(id.clone(), Some(arrival::last_hop(&entry)));
                }
                let sending = stats.sending();
                arrival::read(&entry, &arrival::Known { who: id, said: sending.as_ref(), far })
            }),
            // A call dialled to one peer has no map of a room to draw.
            (Some(_), false) => Some(arrival::Arrival::Direct),
        };
        match arrival {
            Some(arrival) if said.get(id) != Some(&arrival) => {
                tracing::info!("{id} now arrives {}", arrival::arrival_log(&arrival));
                stats.set_arrival(Some(arrival.clone()));
                said.insert(id.clone(), arrival);
            }
            None if said.remove(id).is_some() => {
                tracing::info!("{id} now arrives through no way in we hold");
                stats.set_arrival(None);
            }
            _ => {}
        }
    }
    if !wanted {
        if local.routes_out().is_some() {
            local.set_routes_out(None);
        }
        return;
    }
    // Someone heard whose broadcast has no route to us: not received.
    if in_room {
        for (id, _) in people.iter().filter(|(id, stats)| stats.heard() && id.as_str() != me) {
            ways.entry(id.clone()).or_insert(None);
        }
    }
    let mut roster: Vec<&str> = people.keys().map(String::as_str).chain(std::iter::once(me)).collect();
    roster.sort_unstable();
    let routes = super::web::Routes { ways };
    let document: Arc<[u8]> = super::web::say_routes(&routes, &roster).into();
    if local.routes_out().as_deref() != Some(&*document) {
        local.set_routes_out(Some(document));
    }
}

/// Keeps one routes reader per person present while our map is open, and
/// none while it is closed: what makes the map cost nothing unseen. Logged
/// as it starts and stops, so a run shows that no `routes` subscription is
/// left behind.
fn follow_all_routes(
    local: &PeerStats,
    present: &std::collections::HashSet<String>,
    people: &std::collections::HashMap<String, Arc<PeerStats>>,
    following: &mut std::collections::HashMap<String, Abort>,
    inbound: &moq_net::origin::Consumer,
) {
    if !local.map_open() {
        if !following.is_empty() {
            tracing::info!("the room map closed: following nobody's routes");
            following.clear();
        }
        return;
    }
    let before = following.len();
    following.retain(|id, _| present.contains(id));
    for id in present {
        if following.contains_key(id) {
            continue;
        }
        let Some(stats) = people.get(id) else { continue };
        following.insert(id.clone(), Abort(tokio::spawn(follow_routes(inbound.clone(), id.clone(), stats.clone()))));
    }
    if following.len() != before {
        tracing::info!("the room map is open: following {} people's routes", following.len());
    }
}

/// The moq-json shape [`Said`] writes, for tests that stand in for a peer:
/// every document a group of its own, plain JSON, no deltas.
#[cfg(test)]
fn presence_config() -> moq_json::snapshot::Config {
    moq_json::snapshot::Config::default().with_deltas(false)
}

/// Our presence track: **every document a group of its own**, as the library
/// writes its catalogs, never a snapshot followed by deltas. The library
/// carries a subscription across a change of route at a group boundary; a
/// group held open for deltas has none, and a reader of one was seen to stall
/// for good, with no error, at the first move of the call -- every move
/// changes routes.
///
/// **And every document said is written, changed or not.** moq-json's own
/// producer writes nothing for a value equal to the last, and with the camera
/// off and nothing else happening every document is the same. A reader
/// carried across a change of route waits for the next group, and a relay
/// holding such a read attaches anyone who asks later to it (`fresh.rs`), so
/// someone joining after a move could go without our presence -- our name,
/// our camera, where the call is -- until we next changed something. Written
/// each time, the announcer's re-saying every [`CLOCK_EVERY`] bounds that.
///
/// The bytes are what moq-json writes for one document with no deltas and no
/// compression, so every reader, an older build's included, reads them as it
/// always has.
// A track created with no info is untimed: each frame carries an unscaled
// key that must rise, which the second field counts. The document is state
// and its readers want the newest, so a count does what a clock did.
struct Said(moq_net::track::Producer, u64);

impl Said {
    fn new(track: moq_net::track::Producer) -> Self {
        Self(track, 0)
    }

    fn write(&mut self, presence: &Presence) -> Result<(), String> {
        let document = serde_json::to_vec(presence).map_err(|error| format!("{error:#}"))?;
        let key = self.1;
        self.1 += 1;
        self.0
            .write_frame(moq_net::frame::Frame::new(moq_net::Timestamp::unscaled(key), document))
            .map_err(|error| format!("{error:#}"))
    }
}

/// Publishes one presence document, logging rather than failing: a word that
/// does not get out is a degraded call, not a broken one.
fn say(presence: &std::sync::Mutex<Said>, now: Presence) {
    let Ok(mut presence) = presence.lock() else {
        return;
    };
    if let Err(error) = presence.write(&now) {
        tracing::warn!("could not publish our presence: {error}");
    }
}

/// Re-announces our presence whenever our camera, microphone or name changes, and
/// every [`CLOCK_EVERY`] regardless, so the clock pairing it carries stays fresh.
///
/// **Polled, four times a second.** Two booleans flipped by a click do not earn
/// a notification channel, and a quarter-second lag on "camera off" is not
/// something anyone can see. Runs until the call aborts it.
async fn announce(
    presence: Arc<std::sync::Mutex<Said>>,
    local: Arc<PeerStats>,
) {
    let mut said = Presence::here(&local);
    let mut said_at = tokio::time::Instant::now();
    let mut ticker = tokio::time::interval(std::time::Duration::from_millis(250));
    loop {
        ticker.tick().await;
        local.expire_asks(ASK_FOR);
        let now = Presence::here(&local);
        // What a person did, for the log. The connection report changes with
        // the link, and is only logged as it starts and stops.
        // A move of the call is in it too: followers act on it as it is said,
        // so it must not wait for the clock refresh.
        // Where our media goes and which hosts we hold go at once too: the
        // room's map would otherwise show a move for up to the clock refresh.
        // Transcribing goes at once too: the mark is how the room knows.
        // So do the backups we hold: someone who joined without them may be
        // about to need one.
        let changed = (
            now.camera,
            now.mic,
            &now.room,
            &now.requests,
            now.sharing,
            &now.name,
            now.link.is_some(),
            &now.host,
            &now.moved,
            &now.via,
            &now.held,
            now.transcribing,
        ) != (
            said.camera,
            said.mic,
            &said.room,
            &said.requests,
            said.sharing,
            &said.name,
            said.link.is_some(),
            &said.host,
            &said.moved,
            &said.via,
            &said.held,
            said.transcribing,
        ) || now.backups != said.backups;
        if changed {
            let asking = match now.requests.len() {
                0 => String::new(),
                n => format!(", asking {n}"),
            };
            let sharing = if now.sharing { ", sharing" } else { "" };
            // Whether, not what: the log keys people by id.
            let named = if now.name.is_some() { ", named" } else { "" };
            let reporting = if now.link.is_some() { ", reporting the connection" } else { "" };
            // Whether, never the door.
            let hosting = if now.host.is_some() { ", hosting" } else { "" };
            // Where we say the call is, so a scripted run can see the
            // choice leave the chooser and each follower repeat it.
            let moved = match &now.moved {
                Some(on) => format!(", call on {}", super::moves::describe(on.to.as_deref())),
                None => String::new(),
            };
            let held = held_said(&now.held);
            let transcribing = if now.transcribing { ", transcribing" } else { "" };
            // How many, never which: each is a link with a token.
            let backups = match now.backups.links().len() {
                0 => String::new(),
                n => format!(", announcing {n} backup relay(s)"),
            };
            tracing::info!(
                "now camera {}, mic {}, room {}{asking}{sharing}{named}{reporting}{hosting}{moved}{held}{transcribing}{backups}",
                on_off(now.camera),
                on_off(now.mic),
                room_name(&now.room)
            );
        }
        // The switch flipping goes out at once, either way (the report's
        // presence is in `changed`); a report's new figures wait for the
        // clock refresh, which is also when the reporter makes them.
        let withdrawn = now.seen.is_empty() && !said.seen.is_empty();
        if changed || withdrawn || said_at.elapsed() >= CLOCK_EVERY {
            say(&presence, now.clone());
            said = now;
            said_at = tokio::time::Instant::now();
        }
    }
}

/// Writes our `routes.json` while anyone is subscribed to it, and nothing
/// while nobody is.
///
/// **On the used edge, on any change, and every [`super::fresh::HEARTBEAT`]**:
/// each document a group of its own, as presence is, and written again
/// unchanged, because a reader carried across a change of route waits for
/// a group that may never come otherwise (`fresh.rs`). While unused it
/// waits on the track, no timer running, and says so on our entry, so the
/// attendance loop stops working routes out too; the last document is
/// dropped, so a later reader never gets a stale one first.
///
/// The library counts every live handle to the track as a use: one per
/// subscription a session serves (read in moq-net's publisher), so a
/// subscriber anywhere downstream is one here, through a relay too, which
/// holds its upstream subscription while someone reads through it
/// (inferred, not read in the relay).
async fn publish_routes(mut track: moq_net::track::Producer, local: Arc<PeerStats>) {
    let mut demand = track.demand();
    let mut key = 0u64;
    loop {
        loop {
            match demand.wanted_changed().await {
                Ok(true) => break,
                Ok(false) => {}
                Err(_) => return,
            }
        }
        tracing::info!("our routes are asked for");
        local.set_routes_wanted(true);
        let mut last: Option<Arc<[u8]>> = None;
        let mut written = tokio::time::Instant::now();
        let mut ticker = tokio::time::interval(ROUTES_TICK);
        let closed = loop {
            tokio::select! {
                wanted = demand.wanted_changed() => match wanted {
                    Ok(false) => break false,
                    Ok(true) => {}
                    Err(_) => break true,
                },
                _ = ticker.tick() => {}
            }
            // Nothing until the attendance loop has worked it out, within its
            // second.
            let Some(now) = local.routes_out() else { continue };
            if last.as_ref() != Some(&now) || written.elapsed() >= super::fresh::HEARTBEAT {
                // Untimed, as presence is (see `Said`).
                let at = moq_net::Timestamp::unscaled(key);
                key += 1;
                if let Err(error) = track.write_frame(moq_net::frame::Frame::new(at, now.to_vec())) {
                    tracing::warn!("could not publish our routes: {error:#}");
                }
                last = Some(now);
                written = tokio::time::Instant::now();
            }
        };
        local.set_routes_wanted(false);
        // Our own map reads it too, and keeps it while open.
        if !local.map_open() {
            local.set_routes_out(None);
        }
        if closed {
            return;
        }
        tracing::info!("our routes are no longer asked for");
    }
}

/// Reads one peer's `routes.json` onto their entry, for as long as it runs:
/// `attend` keeps one per person while our map is open and drops it when it
/// closes or they leave, which takes what they said off their entry.
///
/// **Followed as presence is** (`follow::Streams`): another stream of their
/// control broadcast (their app restarted, or published it again) is read
/// at once, and the old one let go, since the path stays listed and nothing
/// else would move the read. A read that ends is asked for again: one that
/// hears nothing within [`follow::PATIENCE`] of starting, or for a heartbeat
/// and that again after a document, is given up and asked again, since a
/// reader carried to a new route may wait for good. A peer whose broadcast
/// has no such track is asked again only after [`ROUTES_AGAIN`].
async fn follow_routes(inbound: moq_net::origin::Consumer, id: String, stats: Arc<PeerStats>) {
    struct Forget(Arc<PeerStats>);
    impl Drop for Forget {
        fn drop(&mut self) {
            self.0.set_reported(None);
        }
    }
    let _forget = Forget(stats.clone());
    let asking = follow::Asking {
        inbound,
        path: control_path(&id),
    };
    let first = loop {
        match asking.inbound.request(asking.path.as_str(), None).await {
            Ok(broadcast) => break broadcast,
            Err(_) => tokio::time::sleep(ROUTES_AGAIN).await,
        }
    };
    let mut streams = follow::Streams::new(Some(&asking), &first);
    let mut broadcast = first;
    // Reads in a row that heard nothing: the first is asked again at once.
    let mut quiet = 0u32;
    loop {
        let read = tokio::select! {
            read = read_routes(&broadcast, &id, &stats) => read,
            fresh = streams.next() => {
                tracing::debug!("{id}'s routes are on a new stream; reading it");
                quiet = 0;
                broadcast = fresh;
                continue;
            }
        };
        let wait = match read {
            RoutesRead::Missing => ROUTES_AGAIN,
            RoutesRead::Quiet => {
                quiet += 1;
                if quiet >= 2 { ROUTES_AGAIN } else { follow::AGAIN }
            }
            RoutesRead::Ended => {
                quiet = 0;
                follow::AGAIN
            }
        };
        // A new stream at once; otherwise, after the wait, the same one if
        // it is still open, or whatever serves the path next.
        broadcast = tokio::select! {
            fresh = streams.next() => fresh,
            _ = tokio::time::sleep(wait) => match broadcast.is_closed() {
                false => broadcast,
                true => streams.next().await,
            },
        };
    }
}

/// How one read of someone's routes ended.
enum RoutesRead {
    /// It could not be asked for: they have no such track, or are gone.
    Missing,
    /// Asked for, and nothing came.
    Quiet,
    /// It was heard, then ended or went quiet.
    Ended,
}

async fn read_routes(broadcast: &moq_net::broadcast::Consumer, id: &str, stats: &PeerStats) -> RoutesRead {
    let Ok(track) = broadcast.track(ROUTES) else { return RoutesRead::Missing };
    let subscription = moq_net::track::Subscription::default()
        .with_ranges([moq_net::track::Range::default().with_priority(ROUTES_PRIORITY)]);
    let subscriber = match tokio::time::timeout(follow::PATIENCE, track.subscribe(subscription)).await {
        Ok(Ok(subscriber)) => subscriber,
        Ok(Err(error)) => {
            tracing::debug!("{id} has no routes to follow: {error:#}");
            return RoutesRead::Missing;
        }
        Err(_) => return RoutesRead::Missing,
    };
    let mut groups = subscriber.ordered();
    let mut heard = false;
    loop {
        let limit = if heard { super::fresh::HEARTBEAT + follow::PATIENCE } else { follow::PATIENCE };
        let mut group = match tokio::time::timeout(limit, groups.next_group()).await {
            Ok(Ok(Some(group))) => group,
            Ok(Ok(None)) | Ok(Err(_)) if !heard => return RoutesRead::Missing,
            Ok(Ok(None)) | Ok(Err(_)) => return RoutesRead::Ended,
            Err(_) if heard => return RoutesRead::Ended,
            Err(_) => return RoutesRead::Quiet,
        };
        let Ok(Ok(Some(frame))) = tokio::time::timeout(follow::PATIENCE, group.read_frame()).await else { continue };
        match super::web::read_routes(&frame.payload, id) {
            Some(reported) => {
                stats.set_reported(Some(Arc::new(reported)));
                heard = true;
            }
            None => tracing::debug!("{id}'s routes could not be read ({} bytes)", frame.payload.len()),
        }
    }
}

/// How often our clock pairing is re-said. Clocks drift slowly; this is about
/// a peer that joins late having one soon, not about precision.
const CLOCK_EVERY: std::time::Duration = std::time::Duration::from_secs(2);

/// How long a request is said before we give up on it. An invite nobody
/// accepts simply goes away; there is no decline.
const ASK_FOR: std::time::Duration = std::time::Duration::from_secs(30);

/// The sessions we hold, for the status line: the relay by name, backups and
/// hosts by count, since `sessions` logs each as it comes and goes. `held`
/// carries the relay as a word and each backup as its tag beside the hosts'
/// ids, so a plain count would call them all hosts.
fn held_said(held: &[String]) -> String {
    let relay = held.iter().any(|id| id == super::web::HELD_RELAY);
    let backups = held.iter().filter(|id| super::backup::valid_tag(id)).count();
    let hosts = held.len() - usize::from(relay) - backups;
    let counted = |n: usize, one: &str, many: &str| format!("{n} {}", if n == 1 { one } else { many });
    let mut parts = Vec::new();
    if relay {
        parts.push("the relay".to_string());
    }
    if backups > 0 {
        parts.push(counted(backups, "backup", "backups"));
    }
    if hosts > 0 {
        parts.push(counted(hosts, "host", "hosts"));
    }
    match parts.split_last() {
        None => String::new(),
        Some((last, [])) => format!(", holding {last}"),
        Some((last, rest)) => format!(", holding {} and {last}", rest.join(", ")),
    }
}

fn on_off(on: bool) -> &'static str {
    if on { "on" } else { "off" }
}

/// A subroom for the log: its name, or "main" for none.
fn room_name(room: &Option<String>) -> &str {
    room.as_deref().unwrap_or("main")
}

/// Judges every node of the call (the relay, each host) from our sessions
/// and everyone's views, logs what changed, and sums them all up at debug
/// every so often. Measured only: nothing here reaches presence, a price
/// or a move; the caller hands it to the room map while that is open.
fn judge_nodes(
    nodes: &mut super::health::Nodes,
    now: std::time::Instant,
    me: &str,
    local: &PeerStats,
    people: &std::collections::HashMap<String, Arc<PeerStats>>,
    present: &std::collections::HashSet<String>,
) -> Vec<super::health::Entry> {
    use super::health;
    let mut ids: Vec<&String> = people.keys().filter(|id| present.contains(*id) && id.as_str() != me).collect();
    ids.sort();
    let peers: Vec<health::Peer<'_>> = ids
        .iter()
        .map(|id| {
            let stats = &people[*id];
            health::Peer {
                id: id.as_str(),
                via: stats.sending().as_ref().and_then(health::node_of_sending),
                seen: stats.seen(),
                arrival: stats.arrival().as_ref().and_then(health::node_of_arrival),
            }
        })
        .collect();
    let our_via = local.sending().as_ref().and_then(health::node_of_sending);
    let views = health::views(me, &local.seen(), our_via, &peers);
    let (entries, changes) = nodes.tick(now, me, &local.sessions(), &views);
    for change in changes {
        if change.loud() {
            tracing::info!("{}", change.said());
        } else {
            tracing::debug!("{}", change.said());
        }
    }
    if nodes.summary_due(now) {
        tracing::debug!("{}", health::summary(&entries));
    }
    entries
}

/// One person's line of `--stats`. `ours` is our own view of every sender,
/// as the connection report has it, or `None` while that report is off.
///
/// `q` and `node` are what the node verdicts are made of on our side: the
/// quality we credit to that sender, and the node it is credited to.
fn peer_line(
    t: f64,
    me: &str,
    peer: &str,
    stats: &PeerStats,
    ours: Option<&std::collections::BTreeMap<String, Seen>>,
) -> serde_json::Value {
    // Drained into these once a second by the reporter, just before.
    let (p50, p95) = stats.delay_percentiles();
    let (gaps, dry) = stats.audio_trouble();
    let sync = stats.audio_sync();
    serde_json::json!({
        "t": t, "me": me, "peer": peer,
        "camera": stats.camera_on(), "mic": stats.mic_on(),
        "fps": stats.video_fps(),
        "delay_p50_ms": p50, "delay_p95_ms": p95,
        "audio_fps": stats.take_audio_frames(),
        "audio_gaps": gaps, "audio_dry": dry,
        "audio_buffered_ms": sync.map(|s| s.buffered_ms),
        "audio_buffered_min_ms": sync.map(|s| s.buffered_min_ms),
        "audio_buffered_max_ms": sync.map(|s| s.buffered_max_ms),
        "audio_floor_ms": sync.map(|s| s.floor_ms),
        "audio_late_ms": sync.map(|s| s.late_ms),
        "video_late_ms": stats.video_late_ms(),
        "video_stalls": stats.stalls(),
        "audio_rate": sync.map(|s| s.rate),
        "audio_removed_ms": sync.map(|s| s.removed_ms),
        "audio_skips": sync.map(|s| s.skips),
        "audio_overflow_ms": sync.map(|s| s.overflow_ms),
        "audio_discarded_ms": sync.map(|s| s.discarded_ms),
        "q": ours.and_then(|ours| ours.get(peer)).map(|seen| seen.q),
        "node": stats.arrival().as_ref().and_then(super::health::node_of_arrival),
    })
}

/// Appends one second's measurements: a line per person we receive, and one
/// for our link, with each node's health. Read by `call-report`.
///
/// Delays are only as good as the two machines' clocks agree (NTP keeps that to
/// a few ms), and run from encode, a few ms after capture, to decode -- the
/// camera sensor and the display are not in them.
fn write_stats(
    file: &mut std::fs::File,
    me: &str,
    local: &PeerStats,
    people: &std::collections::HashMap<String, Arc<PeerStats>>,
    metrics: &Metrics,
    health: &[super::health::Entry],
) {
    use std::io::Write as _;
    let t = super::metrics::wall_us() as f64 / 1e6;
    // Our view of each sender is worked out every tick whatever the switch
    // says (the node verdicts are judged from it), but with the connection
    // report off it is neither published nor shown, so it is not printed
    // either.
    let ours = local.connection_report().then(|| local.seen());
    let mut lines = String::new();
    for (peer, stats) in people {
        lines.push_str(&peer_line(t, me, peer, stats, ours.as_ref()).to_string());
        lines.push('\n');
    }
    let aec = metrics.aec().unwrap_or_default();
    let hosting = metrics.hosting();
    let link = serde_json::json!({
        "t": t, "me": me, "link": true,
        "rtt_ms": metrics.rtt(), "loss_pct": metrics.loss(), "up_kbps": metrics.send_kbps(),
        "camera_cap_kbps": metrics.camera_cap_kbps(), "camera_sent_kbps": metrics.camera_sent_kbps(),
        "camera_sent_fps": metrics.camera_fps(),
        "share_cap_kbps": metrics.share_cap_kbps(), "share_sent_kbps": metrics.share_sent_kbps(),
        "estimate_kbps": metrics.estimate_kbps(),
        "camera_slice_kbps": metrics.camera_slice_kbps(),
        "share_slice_kbps": metrics.share_slice_kbps(), "share_target_kbps": metrics.share_target_kbps(),
        "aec_erle_db": aec.erle_db, "aec_erl_db": aec.erl_db,
        "aec_delay_ms": aec.delay_ms,
        "aec_reference_frames": aec.reference_frames, "aec_reference_rms": aec.reference_rms,
        "hosting": hosting.is_some(), "guests": hosting.map(|h| h.guests),
        "guests_pulling": hosting.map(|h| h.pulling),
        "forwarded_kbps": hosting.map(|h| h.forwarded), "own_out_kbps": hosting.map(|h| h.own),
        "nodes": health.iter().map(super::health::stats).collect::<Vec<_>>(),
    });
    lines.push_str(&link.to_string());
    lines.push('\n');
    if let Err(error) = file.write_all(lines.as_bytes()) {
        tracing::warn!("could not write stats: {error}");
    }
}

/// The last other person has gone, deliberately.
///
/// With one peer that ends the call: there is nobody left to talk to. In a room
/// it does not -- the room is still there for whoever comes next, and leaving
/// it is the user's decision, made with Hang up.
fn alone(hangup: &UnboundedSender<String>, last: String, in_room: bool) {
    if in_room {
        tracing::info!("{last} left; alone in the room, staying");
    } else {
        let _ = hangup.unbounded_send(last);
    }
}

/// Reads one participant's state document for as long as they publish it.
///
/// **A document, not a mailbox.** Every value is the whole of what they are
/// saying, so nothing here tracks what it has seen before or asks for anything
/// to be repeated. Saying *leaving* is the one thing that ends a call from the
/// far side rather than from the transport.
///
/// **Asked for again when the subscription fails** while they are still
/// announced. Every move of the call redials a session, and a presence read
/// through the session that went was seen to fail ("dropped", "internal
/// error") with the path still announced: the announcement only changes
/// route, so nothing else would ever start a new reader, and everything they
/// said from then on -- a mute, a name, a move of the call -- was lost for
/// the rest of the call. The library says as much: a broadcast whose route
/// changes may end, and the next request serves it again. A reader that is
/// asking again ends like any other, when the retraction lets it go.
async fn listen(
    inbound: moq_net::origin::Consumer,
    broadcast: moq_net::broadcast::Consumer,
    id: String,
    saying: UnboundedSender<String>,
    stats: Arc<PeerStats>,
    asked: Asked,
    news: Option<RoomNews>,
) {
    // The door they last said, while this reader has heard them hosting.
    // What decides "they stopped": a document without one, after one with.
    let mut offered: Option<String> = None;
    // Their invite lasts exactly as long as this reader: the leave aborts it
    // rather than letting it return, so a guard is what drops it.
    let _invited = Invited {
        local: asked.rooms.local.clone(),
        from: id.clone(),
    };
    // Followed as a media reader follows (`follow::Streams`): a new stream
    // of theirs (a restart of their app) is read at once, and a read that
    // ends on one still served is asked for again, backing off while the
    // broadcast stays open.
    let asking = follow::Asking {
        inbound,
        path: control_path(&id),
    };
    let mut streams = follow::Streams::new(Some(&asking), &broadcast);
    let mut next = Some(broadcast);
    // Whether we are asking again, so an outage is said once and its end too.
    let mut lost = false;
    let mut again = follow::Again::default();
    let mut ended: Option<moq_net::broadcast::Consumer> = None;
    loop {
        let broadcast = match next.take() {
            Some(broadcast) => broadcast,
            None => {
                let ended = ended.take();
                let fresh = tokio::select! {
                    fresh = streams.next() => Some(fresh),
                    _ = again.wait(ended.as_ref()) => None,
                };
                match (fresh, ended) {
                    (Some(fresh), _) => fresh,
                    (None, Some(ended)) if !ended.is_closed() => ended,
                    (None, _) => streams.next().await,
                }
            }
        };
        again.began();
        let mut presence = match subscribe_presence(&broadcast).await {
            Ok(presence) => presence,
            Err(error) => {
                if !std::mem::replace(&mut lost, true) {
                    tracing::warn!("could not subscribe to {id}'s presence: {error}; asking again");
                }
                ended = Some(broadcast);
                continue;
            }
        };
        loop {
            let read = tokio::select! {
                read = presence.next() => read,
                fresh = streams.next() => {
                    tracing::info!("{id}'s presence is a new stream; reading it");
                    lost = false;
                    next = Some(fresh);
                    break;
                }
            };
            match read {
                Ok(Some(moq_json::Timed { value: Presence {
                    state,
                    camera,
                    mic,
                    clock,
                    room,
                    requests,
                    sharing,
                    name,
                    link,
                    seen,
                    host,
                    moved,
                    via,
                    held,
                    transcribing,
                    backups,
                }, .. })) => {
                    let room = subroom(room);
                    if let Some(clock) = clock {
                        stats.set_clock(clock);
                    }
                    tracing::debug!(
                        "{id} says {state:?}, camera {}, mic {}, room {}",
                        on_off(camera),
                        on_off(mic),
                        room_name(&room)
                    );
                    // Their choice, for their tile: a card instead of a frozen
                    // frame, a badge instead of silence nobody can explain.
                    stats.set_camera(camera);
                    stats.set_mic(mic);
                    stats.set_sharing(sharing);
                    stats.set_transcribing(transcribing);
                    // Never trusted as sent: cleaned here whatever their build
                    // did, and shown only.
                    stats.set_name(name.as_deref().and_then(crate::name::clean));
                    // Cleaned again here, whatever their build did: a report is a
                    // claim like a name, and their own id has no place in it.
                    stats.set_link(link.map(Link::clean));
                    stats.set_seen(quality::clean_seen(seen, &id));
                    // For the room's map: cleaned again with their id, which
                    // has no place in either.
                    stats.set_sending(super::web::clean_via(via, &id));
                    stats.set_held(super::web::clean_held(held, &id));
                    // Read by their audio task on every frame, which is what sets
                    // how loud they are to us.
                    stats.set_room(room.clone());
                    asked.act(&id, &room, mic, &requests);
                    stats.set_hosts_room(host.is_some());
                    // Their hop names them in a route; the door stays here.
                    stats.set_host_hop(host.clone().and_then(door::Offer::clean).map(|offer| offer.hop));
                    stats.set_heard();
                    heard_hosting(&id, state, host, &mut offered, news.as_ref());
                    heard_backups(&id, &backups, news.as_ref());
                    followed(&asked.rooms.local, moved);
                    if std::mem::take(&mut lost) {
                        tracing::info!("{id}'s presence is back");
                    }
                    if state == State::Leaving {
                        // Reported, not acted on: whether the call is over is a
                        // question about everyone, and the loop that tracks
                        // everyone answers it.
                        let _ = saying.unbounded_send(id);
                        return;
                    }
                }
                // Ended without their goodbye: the same as a failure, since
                // only the retraction says they went.
                Ok(None) => {
                    if !std::mem::replace(&mut lost, true) {
                        tracing::info!("{id}'s presence ended without a goodbye; asking again");
                    }
                    ended = Some(broadcast.clone());
                    break;
                }
                Err(error) => {
                    if !std::mem::replace(&mut lost, true) {
                        tracing::info!("lost {id}'s presence ({error:#}); asking again");
                    }
                    ended = Some(broadcast.clone());
                    break;
                }
            }
        }
    }
}

/// The largest presence document read, in bytes, before or after inflating;
/// one larger ends that read as unreadable, and it is asked for again as
/// any read that ends. Ours is a few kilobytes: `seen` and `held` are capped
/// at sixteen entries each and `backups` at four links of at most
/// `backup::LINK_MAX` bytes.
const PRESENCE_BYTES: usize = 64 * 1024;

/// Subscribes to a participant's presence track on `broadcast`.
async fn subscribe_presence(
    broadcast: &moq_net::broadcast::Consumer,
) -> Result<moq_json::snapshot::Consumer<Presence>, String> {
    let track = broadcast.track(PRESENCE).map_err(|error| format!("no presence track: {error:#}"))?;
    // Preempts media, the way hang prioritises its own catalog: this is small
    // and structural, and late it is worthless.
    // The snapshot consumer subscribes itself, at its config's priority.
    // Bounded, so nobody can make everyone hold a document of megabytes:
    // ours is a few kilobytes, with backups' links in it a few more.
    let mut config = moq_json::snapshot::consumer::Config::default();
    config.max_size = Some(PRESENCE_BYTES);
    config.priority = CONTROL_PRIORITY;
    Ok(moq_json::snapshot::Consumer::<Presence>::new(track, config))
}

/// Whether a catalog read ended because the transport under it did -- the
/// session it came through closed, or its route went with a move or a relay
/// going down -- rather than because what arrived could not be read. The
/// first is a reader ending like any other in a call whose routes change,
/// said where the reader ends; only the second is a fault of ours or theirs.
pub(super) fn catalog_cut_off(error: &moq_mux::Error) -> bool {
    matches!(error, moq_mux::Error::Moq(_) | moq_mux::Error::Json(moq_json::Error::Net(_)))
}

/// Takes in where someone says the call is, if we follow moves at all, and
/// says so when it changes where we follow it to.
fn followed(local: &PeerStats, moved: Option<super::moves::CallOn>) {
    let Some(moved) = moved.filter(|_| local.move_calls()) else { return };
    let (to, by) = (moved.to.clone(), moved.by.clone());
    if local.hear_move(moved) {
        tracing::info!("the call moves to {} (said by {by})", super::moves::describe(to.as_deref()));
    }
}

/// What the call tells the interface about the hosts of the room it joined,
/// to keep with the room in `rooms.json`. Carries a door: no `Debug`.
pub(crate) enum HostNews {
    /// `id` says it hosts the room behind `door`; `told_by` is whose
    /// presence said so, which today is always `id`'s own.
    Heard {
        room: String,
        id: String,
        door: String,
        told_by: String,
    },
    /// `id` said it hosted the room and has now said it does not.
    Stopped { room: String, id: String },
    /// Our session to the backup relay tagged `tag` came up: it still
    /// works, so the room's record of it is refreshed. Never adds one.
    BackupUp { room: String, tag: String },
    /// `told_by`'s presence names the backup relay at `link` (cleaned with
    /// their id, never the main relay). Whether it is kept and dialled is
    /// the interface's to say: the switch, removals and the cap live there.
    Backup { room: String, link: String, told_by: String },
}

/// Where a presence reader reports the hosts it hears: the room's identity
/// (`recent::identity`) and the interface's channel.
#[derive(Clone)]
struct RoomNews {
    room: String,
    to: UnboundedSender<HostNews>,
    /// The room's own relay, which no backup is.
    main: url::Url,
    /// Our endpoint id: no `iroh://` backup is us.
    me: String,
    /// The links of the backups passed to the interface this join, by
    /// anyone's reader: everyone repeats what they hold every couple of
    /// seconds, and twenty people announcing one link are one message.
    passed: Arc<std::sync::Mutex<std::collections::BTreeSet<String>>>,
    /// Where a join over several sessions takes in what is heard, to dial a
    /// host during the call rather than only at the next join.
    dial: Option<Dial>,
}

/// A join's way of taking in the hosts heard in presence.
#[derive(Clone)]
struct Dial {
    to: UnboundedSender<sessions::Learned>,
    /// Where a host heard of is dialled (`sessions::target`), or `None`.
    locate: Arc<Locate>,
}

/// Where a host heard of is dialled.
type Locate = dyn Fn(&door::Known) -> Option<sessions::Target> + Send + Sync;

/// Acts on what one document says about hosting.
///
/// **Sent on a change only**: the first door heard from them, a new door, or
/// the switch going off, because every message wakes the page. A document
/// without one, from someone this reader heard hosting, is a host that has
/// stopped, and the only thing that forgets it: leaving says nothing about
/// whether they will host next time, and silence is what a host looks like on
/// the day it is needed.
fn heard_hosting(
    id: &str,
    state: State,
    host: Option<door::Offer>,
    offered: &mut Option<String>,
    news: Option<&RoomNews>,
) {
    match host.and_then(door::Offer::clean) {
        Some(offer) => {
            if offered.as_deref() == Some(offer.door.as_str()) {
                return;
            }
            tracing::info!("{id} hosts this room; keeping it with the room");
            if let Some(news) = news {
                let _ = news.to.unbounded_send(HostNews::Heard {
                    room: news.room.clone(),
                    id: id.to_string(),
                    door: offer.door.clone(),
                    told_by: id.to_string(),
                });
                if let Some(dial) = &news.dial {
                    let known = door::Known {
                        id: id.to_string(),
                        door: offer.door.clone(),
                    };
                    if let Some(target) = (dial.locate)(&known) {
                        let _ = dial.to.unbounded_send(sessions::Learned::Host(target));
                    }
                }
            }
            *offered = Some(offer.door);
        }
        // The goodbye is not a change of mind, whatever it carries.
        None if state == State::Leaving => {}
        None => {
            if offered.take().is_some() {
                tracing::info!("{id} stopped hosting this room; forgetting it");
                if let Some(news) = news {
                    let _ = news.to.unbounded_send(HostNews::Stopped {
                        room: news.room.clone(),
                        id: id.to_string(),
                    });
                    if let Some(dial) = &news.dial {
                        let _ = dial.to.unbounded_send(sessions::Learned::Stopped(id.to_string()));
                    }
                }
            }
        }
    }
}

/// Passes on the backup relays one document names, each link once a join.
///
/// **Never decides anything**: the interface keeps, dials or ignores it.
/// Nothing at all without `news`, which is how `--who` reads presence: it
/// keeps, dials and prints no backup. A link missing from a later document
/// is no withdrawal: what someone stops announcing they may only have lost
/// for a moment.
fn heard_backups(id: &str, backups: &backup::Announced, news: Option<&RoomNews>) {
    let Some(news) = news else { return };
    for link in backup::from_presence(backups, &news.main, id, &news.me) {
        let new = news.passed.lock().is_ok_and(|mut passed| passed.insert(link.clone()));
        if !new {
            continue;
        }
        let tag = backup::Backup::new(&link, &news.main, Some(id), 0).map(|backup| backup.tag()).unwrap_or_default();
        tracing::info!("{id} announces {}", backup::spoken(&tag));
        let _ = news.to.unbounded_send(HostNews::Backup {
            room: news.room.clone(),
            link,
            told_by: id.to_string(),
        });
    }
}

/// Whether an attempt goes through the set of sessions: every join, even
/// one with no hosts known and hosting off, so that a host heard of during
/// the call can be dialled then. Never anything else.
fn dials_several(peering: &Peering) -> bool {
    matches!(peering, Peering::Join(_))
}

/// Whether an attempt's inbound is its outbound: always for a room hosted
/// here, for a join only with hosting on as it starts, never otherwise.
fn shares_origin(peering: &Peering, host_rooms: bool) -> bool {
    match peering {
        Peering::Host(_) => true,
        Peering::Join(_) => host_rooms,
        Peering::Dial(_) | Peering::Listen | Peering::Loopback | Peering::Idle => false,
    }
}

/// The attempt's inbound origin: the outbound itself when shared, or one of
/// its own.
fn inbound_for(outbound: &moq_net::origin::Producer, shared: bool) -> moq_net::origin::Producer {
    if shared { outbound.clone() } else { moq_tokio::origin::spawn() }
}

/// Everything [`host_alongside`] needs, named rather than positional. Owned,
/// because the door is opened again from inside the hosting task each time
/// the switch comes back on.
struct Alongside {
    p2p: super::p2p::P2p,
    /// The one origin the join and its guests share.
    shared: moq_net::origin::Producer,
    /// The room on the relay; its path is the room we host.
    url: url::Url,
    doors: Arc<door::Doors>,
    /// Where the guests' links are gathered, for when nothing else carries
    /// our media.
    estimates: Arc<adapt::Estimates>,
    local: Arc<PeerStats>,
    forwarded: Option<Arc<Forwarded>>,
    /// Where the last time a guest's session heard anything is kept.
    heard: Arc<quiet::Heard>,
}

/// One opening of the door: the accept loop with its sessions, what it says
/// about them, and what we say in presence while it runs.
struct Served {
    accepting: Abort,
    events: futures_channel::mpsc::UnboundedReceiver<bool>,
    offer: door::Offer,
}

impl Alongside {
    /// Starts accepting the room's members behind its door. `None` when it
    /// cannot, logged once here.
    ///
    /// **The room's own door, every time.** It is the one the interface issued
    /// for this room as the join started, which is the one its members saved
    /// with the room, so switching hosting off and on again leaves their
    /// saved invites working, as a rejoin would.
    async fn open(&self) -> Option<Served> {
        let room = self.url.path().trim_matches('/').to_string();
        if room.is_empty() {
            tracing::info!("not hosting: this room is the relay's root, which has no name a guest could ask for");
            return None;
        }
        let Some(entry) = self.doors.get(&crate::recent::identity(&self.url)) else {
            tracing::warn!("not hosting: no door was issued for this room");
            return None;
        };
        let hosting = door::Hosting::with_door(room, entry);
        let served = serve(Serve {
            p2p: &self.p2p,
            publisher: self.shared.consume(),
            subscriber: self.shared.clone(),
            door: Some(hosting.clone()),
            estimates: Some(self.estimates.clone()),
            // The guests' figures stay out of the Network tab, which shows the
            // link carrying our media; see `host_alongside`.
            metrics: Arc::new(Metrics::default()),
            forwarded: self.forwarded.clone(),
            heard: Some(self.heard.clone()),
        })
        .await;
        match served {
            Ok((accepting, events)) => Some(Served {
                accepting,
                events,
                offer: hosting.offer(self.shared.node().get()),
            }),
            Err(error) => {
                tracing::warn!("not hosting: {error}");
                None
            }
        }
    }
}

/// Serves the room's members directly beside a join, behind the room's door,
/// and says so in presence, while hosting is switched on, until the attempt
/// ends. `None` when it cannot as the join starts: logged, and the join goes
/// on regardless.
///
/// **The guests' links steer what we send only when nothing else carries
/// it.** They are gathered apart from the call's estimate, and the join
/// follows the session carrying our media; only a host with no outgoing
/// session left follows its guests instead (see `sessions`). Their
/// connection figures never reach the Network tab, so that it always shows
/// one link.
///
/// Switching hosting off closes the door at once and ends every guest's
/// session with it; switching it on again opens it again in the same call
/// (see [`keep_hosting`]). That needs the join's one shared origin, so it
/// holds only for a join that started with hosting on; one that started with
/// it off is wired apart and waits for the next join (see [`turn`]).
async fn host_alongside(args: Alongside) -> Option<Abort> {
    let first = args.open().await?;
    tracing::info!("hosting this room for its members as well as joining it");
    let local = args.local.clone();
    let forwarded = args.forwarded.clone();
    let args = Arc::new(args);
    Some(Abort(tokio::spawn(keep_hosting(local, forwarded, first, move || {
        let args = args.clone();
        async move { args.open().await }
    }))))
}

/// How an attempt was wired for hosting as it started, which is what the
/// switch can still change during it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Wired {
    /// A join on one shared origin: the door can open and close at will.
    Shared,
    /// A join on two origins, joined with hosting off. What guests publish
    /// could not reach the relay, nor the relay's room them, so nothing is
    /// served before the next join.
    Apart,
    /// Not a join: a room hosted here serves whatever the switch says, and a
    /// direct call or a listener has no room to host.
    Elsewhere,
}

/// What the switch asks of an attempt, given how it was wired and whether
/// the switch was on when we last acted on it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Turn {
    /// Open the door.
    Start,
    /// Close it, turning every guest away.
    Stop,
    /// Switched on where it cannot apply before the next join.
    NextJoin,
    /// Nothing changed that this attempt acts on.
    Stay,
}

/// Acts on an edge, never a level: a door that failed to open, or a server
/// that ended, is tried again only when the switch goes off and on again,
/// never every tick.
fn turn(wired: Wired, switch: bool, acted: bool) -> Turn {
    match (wired, switch, acted) {
        (Wired::Elsewhere, ..) | (_, true, true) | (_, false, false) => Turn::Stay,
        (Wired::Shared, true, false) => Turn::Start,
        (Wired::Shared, false, true) => Turn::Stop,
        (Wired::Apart, true, false) => Turn::NextJoin,
        (Wired::Apart, false, true) => Turn::Stay,
    }
}

/// How an attempt is wired for hosting; see [`Wired`].
fn wired(peering: &Peering, shared: bool) -> Wired {
    match peering {
        Peering::Join(_) if shared => Wired::Shared,
        Peering::Join(_) => Wired::Apart,
        _ => Wired::Elsewhere,
    }
}

/// Keeps the door open while the switch is on and closed while it is off,
/// from `first` until the attempt ends.
///
/// **One task, one door at most.** The accept loop is held here and only
/// here, and is dropped before another is opened, so switching on and off
/// any number of times never leaves two loops on the endpoint or a listener
/// behind. Dropping this task drops whichever is open.
///
/// `open` is how a door is opened, apart so the tests can open one on a
/// plain local socket.
async fn keep_hosting<F, Fut>(local: Arc<PeerStats>, forwarded: Option<Arc<Forwarded>>, first: Served, mut open: F)
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Option<Served>>,
{
    let mut serving = Some(first);
    said_serving(&local, &forwarded, serving.as_ref());
    // The switch as last acted on: on, since the first door is open.
    let mut acted = true;
    let mut live = 0usize;
    // Polled as the presence announcer polls: a quarter of a second to
    // notice a switch is not something anyone can see.
    let mut ticker = tokio::time::interval(std::time::Duration::from_millis(250));
    loop {
        let event = async {
            match serving.as_mut() {
                Some(served) => served.events.next().await,
                None => std::future::pending().await,
            }
        };
        let woke = tokio::select! {
            _ = ticker.tick() => None,
            event = event => Some(event),
        };
        match woke {
            None => match turn(Wired::Shared, local.host_rooms(), acted) {
                Turn::Start => {
                    acted = true;
                    tracing::info!("hosting switched on; opening this room's door again");
                    serving = open().await;
                    live = 0;
                    if serving.is_some() {
                        tracing::info!("hosting this room for its members as well as joining it");
                    }
                    said_serving(&local, &forwarded, serving.as_ref());
                }
                Turn::Stop => {
                    acted = false;
                    if serving.is_some() {
                        tracing::info!("hosting switched off; turning {live} guests away");
                    }
                    closed(&mut serving, &local, &forwarded);
                    live = 0;
                }
                Turn::NextJoin | Turn::Stay => {}
            },
            Some(Some(true)) => {
                live += 1;
                tracing::info!("a guest came in directly; {live} connected");
            }
            Some(Some(false)) => {
                live = live.saturating_sub(1);
                tracing::info!("a direct guest's session ended; {live} connected");
            }
            Some(None) => {
                tracing::warn!("stopped hosting: the server ended");
                closed(&mut serving, &local, &forwarded);
                live = 0;
            }
        }
    }
}

/// Says in presence what is being served now, and counts what we forward
/// only while it is.
fn said_serving(local: &PeerStats, forwarded: &Option<Arc<Forwarded>>, serving: Option<&Served>) {
    local.set_offer(serving.map(|served| served.offer.clone()));
    if let Some(forwarded) = forwarded {
        forwarded.set_serving(serving.is_some());
    }
}

/// The server and its sessions first, then the word: nobody should read the
/// door after it stopped opening.
fn closed(serving: &mut Option<Served>, local: &PeerStats, forwarded: &Option<Arc<Forwarded>>) {
    if let Some(served) = serving.take() {
        drop(served.accepting);
    }
    said_serving(local, forwarded, None);
}

/// Says once per switching on, for a join wired apart, why nothing is served
/// yet; see [`Wired::Apart`].
async fn note_next_join(local: Arc<PeerStats>) {
    let mut acted = local.host_rooms();
    let mut ticker = tokio::time::interval(std::time::Duration::from_millis(250));
    loop {
        ticker.tick().await;
        let switch = local.host_rooms();
        if turn(Wired::Apart, switch, acted) == Turn::NextJoin {
            tracing::info!("hosting switched on; this room was joined with it off, so it is hosted from the next join");
        }
        acted = switch;
    }
}

/// What a presence reader needs to act on requests addressed to us: who we
/// are, our own entry and mic, and what this call has already honoured.
#[derive(Clone)]
struct Asked {
    me: String,
    /// `audio::Rooms` is exactly our entry and our controls, reused as is.
    rooms: audio::Rooms,
    /// `(from, nonce)` of every mute honoured in this call. Per call, not per
    /// reader: a peer whose control broadcast drops and returns gets a fresh
    /// reader, which would otherwise honour a standing mute a second time
    /// after we had unmuted.
    seen: Arc<std::sync::Mutex<std::collections::HashSet<(String, u64)>>>,
}

impl Asked {
    /// Acts on one document from `from`, whose room is `room` and whose mic
    /// is `mic`.
    fn act(&self, from: &str, room: &Option<String>, mic: bool, requests: &[Request]) {
        let local = &self.rooms.local;
        // As the asker: drop what they have already done.
        local.settle(from, room, mic);
        // As the addressee.
        let (mute, invited) = asked_of(&self.me, requests);
        if let Some(nonce) = mute {
            // Marked seen even when the mic is already off, so a later unmute
            // is not undone by the same request.
            if honour(&self.seen, from, nonce) && local.mic_on() {
                // The mic button's own path. `set_enabled` only states the
                // intent, which the microphone's owner acts on on its own
                // thread, so it is fine from this task.
                self.rooms.controls.set_enabled(false);
                local.set_mic(false);
                local.set_muted_by(Some(from.to_string()));
                tracing::info!("muted by {from}");
            }
        }
        // Mirrored, not once per nonce: the invite stands exactly while their
        // document carries it and we are not already in their room.
        if invited && *room != local.room() {
            local.set_invite(from, room.clone());
        } else {
            local.drop_invite(from);
        }
    }
}

/// What `from`'s requests ask of us: a mute to honour (its nonce), and
/// whether we are invited. Requests to anyone else, and kinds from a later
/// build, are ignored.
fn asked_of(me: &str, requests: &[Request]) -> (Option<u64>, bool) {
    let mut mute = None;
    let mut invited = false;
    for request in requests.iter().filter(|request| request.to == me) {
        match request.kind {
            Ask::Mute => mute = Some(request.nonce),
            Ask::Invite => invited = true,
            Ask::Unknown => {}
        }
    }
    (mute, invited)
}

/// Whether `(from, nonce)` is new, marking it seen: a request is acted on
/// once however many times the document carrying it is read.
fn honour(seen: &std::sync::Mutex<std::collections::HashSet<(String, u64)>>, from: &str, nonce: u64) -> bool {
    seen.lock()
        .map(|mut seen| seen.insert((from.to_string(), nonce)))
        .unwrap_or(false)
}

/// Drops one inviter's invite however their reader ends -- it is aborted
/// when they leave, so nothing after its loop runs.
struct Invited {
    local: Arc<PeerStats>,
    from: String,
}

impl Drop for Invited {
    fn drop(&mut self) {
        self.local.drop_invite(&self.from);
    }
}

/// Plays one participant's video into their slot, from their own catalog,
/// for as long as they are here: across changes of route, a camera turned on
/// late, and a rendition that changes (see `follow`).
///
/// **The catalog is theirs, never a local guess.** An early version failed here
/// by passing a *local* config and a hardcoded track name instead, and got `Net(Remote(30))`
/// for it.
async fn watch(
    asking: follow::Asking,
    broadcast: moq_net::broadcast::Consumer,
    slot: FrameSlot,
    peer: String,
    // `None` in a room, where one peer's video arriving is not the call's
    // status -- see `Reports::in_room`.
    status: Option<UnboundedSender<RemoteStatus>>,
    stats: Arc<PeerStats>,
    metrics: Arc<Metrics>,
) {
    let video = Video {
        slot,
        peer: peer.clone(),
        status,
        stats,
        metrics,
        opened: false,
    };
    follow::follow(Some(asking), broadcast, peer, video).await;
}

/// A participant's video, as `follow` plays it.
struct Video {
    slot: FrameSlot,
    peer: String,
    status: Option<UnboundedSender<RemoteStatus>>,
    stats: Arc<PeerStats>,
    metrics: Arc<Metrics>,
    /// Whether a decoder has opened before, so a reopening after a change of
    /// route is not announced like the first.
    opened: bool,
}

impl follow::Reader for Video {
    const WHAT: &'static str = "video";

    fn pick(&self, catalog: &follow::Catalog) -> Option<follow::Rendition> {
        catalog.video.renditions.iter().next().map(|(name, config)| follow::Rendition::new(name, config))
    }

    fn heard(&mut self, first: bool, offered: bool) {
        // **The listening side can name its caller now.** iroh exposes no
        // client identity to a server, so the transport genuinely cannot say
        // who this is -- but the broadcast path can, and does. Said on their
        // first catalog rather than their first video, which a peer with the
        // camera off never sends.
        if !first {
            return;
        }
        if let Some(status) = &self.status {
            let _ = status.unbounded_send(RemoteStatus::Connected {
                peer: Some(self.peer.clone()),
            });
        }
        // **Waits for a video rendition rather than giving up.** A peer whose
        // camera is off publishes its microphone alone, and adds video when
        // the camera produces its first frame -- possibly mid-call.
        if !offered {
            tracing::info!("{} has no video yet; waiting for it", self.peer);
        }
    }

    fn play(
        &mut self,
        broadcast: &moq_net::broadcast::Consumer,
        catalog: &follow::Catalog,
        rendition: &follow::Rendition,
    ) -> follow::Playing {
        let config = catalog.video.renditions.get(&rendition.name).cloned();
        let broadcast = broadcast.clone();
        let name = rendition.name.clone();
        let (slot, peer, stats, metrics) = (self.slot.clone(), self.peer.clone(), self.stats.clone(), self.metrics.clone());
        let again = std::mem::replace(&mut self.opened, true);
        Box::pin(async move {
            let Some(config) = config else { return follow::Played::Failed };
            let mut consumer = match moq_video::decode::Consumer::new(
                &broadcast,
                &config,
                &name,
                // Default options: a zero `max_age`, so a stalled group is skipped as
                // soon as a newer one exists -- video's newest-wins posture.
                moq_video::decode::Options::default(),
            )
            .await
            {
                Ok(consumer) => consumer,
                // The broadcast went from under it: asked for again.
                Err(moq_video::Error::Net(error)) => {
                    tracing::debug!("could not subscribe to {peer}'s video: {error:#}");
                    return follow::Played::Lost;
                }
                Err(error) => {
                    tracing::error!("no decoder for {peer}'s video: {error:#}");
                    return follow::Played::Failed;
                }
            };
            if again {
                tracing::debug!("decoding {peer}'s video again with {}", consumer.name());
            } else {
                tracing::info!("decoding {peer}'s video with {}", consumer.name());
            }
            metrics.set_decoder(consumer.name());

            // The network half's own rate, independent of whether anything is painting.
            // `camera::paint::FrameRate` measures capture against the GPU; this measures
            // what actually arrived from the peer, which is the only number that tells
            // a stalled connection apart from an occluded window.
            let mut decoded = 0u32;
            let mut since = std::time::Instant::now();

            // Per tile, so a stalled peer shows as one tile at zero rather than hiding
            // behind whichever healthy peer wrote the shared number last.
            let meter = FpsMeter::new(stats.clone());

            while let Ok(Some(frame)) = super::fresh::next_video_frame(&mut consumer).await {
                meter.frame();
                stats.frame_arrived(frame.timestamp.as_micros().unwrap_or(0) as u64);
                decoded += 1;
                if decoded == REPORT_EVERY {
                    let elapsed = since.elapsed().as_secs_f32();
                    if elapsed > 0.0 {
                        // Named, because in a room there are several of these lines
                        // and an unnamed rate cannot be told apart from the others.
                        tracing::debug!("[remote] {peer}: {:.1} fps decoded", decoded as f32 / elapsed);
                    }
                    decoded = 0;
                    since = std::time::Instant::now();
                }
                if let Some(frame) = from_decoded(frame) {
                    slot.publish(frame);
                }
            }
            follow::Played::Lost
        })
    }

    /// Frames put on the tile so far, and whether their presence says the
    /// camera is on: what the watch against a frozen read counts.
    fn delivered(&self) -> Option<(u64, bool)> {
        Some((self.slot.published(), self.stats.camera_on()))
    }

    fn stalled(&mut self) -> Option<u32> {
        Some(self.stats.stalled())
    }

    /// The producer is gone, so the last frame must come off the screen
    /// rather than sit there looking live.
    fn stopped(&mut self) {
        self.slot.clear();
    }
}

#[cfg(test)]
mod path_tests {
    use super::*;

    #[test]
    fn a_participant_is_read_off_the_path_they_publish_under() {
        let me = "3929461daf6e4354";
        assert_eq!(participant_of(&camera_path(me)), Some(me));
    }

    #[test]
    fn a_controller_is_read_the_same_way() {
        let me = "3929461daf6e4354";
        assert_eq!(controller_of(&control_path(me)), Some(me));
        // The two must not read each other's paths: a control broadcast is not
        // media, and a camera is not a document.
        assert_eq!(controller_of(&camera_path(me)), None);
        assert_eq!(participant_of(&control_path(me)), None);
    }

    #[test]
    fn control_is_deliberately_not_a_hang_broadcast() {
        // Catalog-format detection keys off the suffix, and this carries a JSON
        // document rather than media.
        assert!(!control_path("anyone").ends_with(".hang"));
    }

    #[test]
    fn nothing_else_is_a_participant() {
        // The old shared path, a bare role, a foreign broadcast, and an empty
        // id: all of them have to read as "not one of ours" rather than as
        // somebody with a strange name.
        for path in ["call.hang", "camera.hang", "/camera.hang", "abc/screen.hang", "abc"] {
            assert_eq!(participant_of(path), None, "{path} should not be a participant");
        }
    }

    #[test]
    fn the_hang_suffix_stays_last() {
        // Catalog-format detection keys off it, and a path that loses it fails
        // as a timeout rather than an error -- so the id goes in front.
        assert!(camera_path("anyone").ends_with(".hang"));
        assert!(screen_path("anyone").ends_with(".hang"));
    }

    #[test]
    fn a_sharer_is_read_off_the_screen_path() {
        assert_eq!(sharer_of("abc/screen.hang"), Some("abc"));
        assert_eq!(sharer_of(&screen_path("3929461daf6e4354")), Some("3929461daf6e4354"));
        for path in ["abc/camera.hang", "abc/control", "screen.hang", "/screen.hang"] {
            assert_eq!(sharer_of(path), None, "{path} should not be a share");
        }
    }
}

#[cfg(test)]
mod presence_tests {
    use super::{HostNews, Link, Presence, RoomNews, Seen, State, Turn, Wired, asked_of, dials_several, door, followed, heard_hosting, held_said, honour, inbound_for, quality, shares_origin, subroom, turn, wired};
    use crate::args::Peering;
    use crate::net::metrics::{Ask, Clock, Request};
    use crate::net::quality::Quality;

    fn request(to: &str, kind: Ask, nonce: u64) -> Request {
        Request {
            to: to.to_string(),
            kind,
            nonce,
        }
    }

    #[test]
    fn requests_survive_the_round_trip() {
        let said = Presence {
            requests: vec![request("a", Ask::Invite, 1), request("b", Ask::Mute, 2)],
            ..Presence::default()
        };
        let json = serde_json::to_string(&said).unwrap();
        assert!(json.contains(r#""kind":"invite""#), "{json}");
        let heard: Presence = serde_json::from_str(&json).unwrap();
        assert_eq!(heard, said);
    }

    #[test]
    fn no_requests_are_said_without_a_requests_key() {
        let json = serde_json::to_string(&Presence::default()).unwrap();
        assert!(!json.contains("requests"), "{json}");
    }

    #[test]
    fn an_unknown_kind_does_not_lose_the_document() {
        let json = r#"{"state":"here","mic":false,"room":"Kitchen",
            "requests":[{"to":"x","kind":"wave","nonce":1},{"to":"y","kind":"mute","nonce":2}]}"#;
        let heard: Presence = serde_json::from_str(json).unwrap();
        assert_eq!(heard.requests[0].kind, Ask::Unknown);
        assert_eq!(heard.requests[1], request("y", Ask::Mute, 2));
        assert!(!heard.mic);
        assert_eq!(heard.room.as_deref(), Some("Kitchen"));
    }

    #[test]
    fn only_requests_to_us_are_ours() {
        assert_eq!(asked_of("me", &[request("you", Ask::Mute, 1), request("you", Ask::Invite, 2)]), (None, false));
        assert_eq!(asked_of("me", &[request("me", Ask::Mute, 7)]), (Some(7), false));
        assert_eq!(asked_of("me", &[request("me", Ask::Invite, 8)]), (None, true));
        assert_eq!(asked_of("me", &[request("me", Ask::Unknown, 9)]), (None, false));
    }

    #[test]
    fn a_mute_is_honoured_once_per_nonce() {
        let seen = std::sync::Mutex::default();
        let document = [request("me", Ask::Mute, 5)];
        let mut mutes = 0;
        for _ in 0..2 {
            if let (Some(nonce), _) = asked_of("me", &document) {
                mutes += honour(&seen, "them", nonce) as u32;
            }
        }
        assert_eq!(mutes, 1, "the same document read twice mutes once");
        assert!(honour(&seen, "them", 6), "a new nonce mutes again");
        assert!(honour(&seen, "other", 5), "the nonce is per asker");
    }

    #[test]
    fn an_older_peer_without_the_flags_reads_as_on() {
        let old: Presence = serde_json::from_str(r#"{"state":"here"}"#).unwrap();
        assert_eq!(old, Presence::default());
        assert!(old.requests.is_empty());
        assert!(old.camera && old.mic);
        assert_eq!(old.room, None, "an older peer is in the main room");
    }

    #[test]
    fn a_blank_room_is_the_main_room() {
        for json in [r#"{"state":"here","room":""}"#, r#"{"state":"here","room":"  "}"#] {
            let heard: Presence = serde_json::from_str(json).unwrap();
            assert_eq!(subroom(heard.room), None, "{json}");
        }
        assert_eq!(subroom(Some("Room 1".into())).as_deref(), Some("Room 1"));
    }

    #[test]
    fn a_subroom_survives_the_round_trip() {
        let said = Presence {
            room: Some("Room 2".to_string()),
            ..Presence::default()
        };
        let heard: Presence = serde_json::from_str(&serde_json::to_string(&said).unwrap()).unwrap();
        assert_eq!(heard.room.as_deref(), Some("Room 2"));
        assert_eq!(heard, said);
    }

    #[test]
    fn sharing_survives_the_round_trip() {
        let said = Presence {
            sharing: true,
            ..Presence::default()
        };
        let json = serde_json::to_string(&said).unwrap();
        assert!(json.contains(r#""sharing":true"#), "{json}");
        let heard: Presence = serde_json::from_str(&json).unwrap();
        assert_eq!(heard, said);
    }

    #[test]
    fn transcribing_survives_the_round_trip() {
        let said = Presence {
            transcribing: true,
            ..Presence::default()
        };
        let json = serde_json::to_string(&said).unwrap();
        assert!(json.contains(r#""transcribing":true"#), "{json}");
        let heard: Presence = serde_json::from_str(&json).unwrap();
        assert_eq!(heard, said);
    }

    #[test]
    fn not_transcribing_is_said_without_the_key_and_an_older_document_reads_as_not() {
        // So an older peer receives exactly the bytes it did before, and a
        // document from an older peer reads as not transcribing.
        let json = serde_json::to_string(&Presence::default()).unwrap();
        assert!(!json.contains("transcribing"), "{json}");
        let old: Presence = serde_json::from_str(r#"{"state":"here","camera":true,"mic":false}"#).unwrap();
        assert!(!old.transcribing);
        assert!(!old.mic);
    }

    #[test]
    fn a_bad_transcribing_value_is_not_transcribing_and_costs_nothing_else() {
        for value in [r#""yes""#, "1", "null", "{}", "false"] {
            let doc = format!(r#"{{"state":"here","mic":false,"name":"Ada","transcribing":{value}}}"#);
            let heard: Presence = serde_json::from_str(&doc).unwrap_or_else(|error| panic!("{doc}: {error}"));
            assert!(!heard.transcribing, "{doc}");
            assert_eq!((heard.mic, heard.name.as_deref()), (false, Some("Ada")), "{doc}");
        }
    }

    /// An older build's reader has no such field and no `deny_unknown_fields`,
    /// so it reads the rest of a document that carries it: shown here with
    /// a struct shaped like the presence before the field existed.
    #[test]
    fn a_reader_without_the_field_ignores_it() {
        #[derive(serde::Deserialize)]
        struct Older {
            #[serde(default = "super::on")]
            mic: bool,
            #[serde(default)]
            name: Option<String>,
        }
        let json = serde_json::to_string(&Presence {
            mic: false,
            name: Some("Ada".to_string()),
            transcribing: true,
            ..Presence::default()
        })
        .unwrap();
        let older: Older = serde_json::from_str(&json).unwrap();
        assert_eq!((older.mic, older.name.as_deref()), (false, Some("Ada")));
    }

    #[test]
    fn not_sharing_is_said_without_a_sharing_key() {
        // So an older peer receives exactly the bytes it did before shares.
        let json = serde_json::to_string(&Presence::default()).unwrap();
        assert!(!json.contains("sharing"), "{json}");
        let old: Presence = serde_json::from_str(r#"{"state":"here"}"#).unwrap();
        assert!(!old.sharing);
    }

    #[test]
    fn the_main_room_is_said_without_a_room_key() {
        // So an older peer receives exactly the bytes it did before subrooms.
        let json = serde_json::to_string(&Presence::default()).unwrap();
        assert!(!json.contains("room"), "{json}");
    }

    #[test]
    fn the_flags_survive_the_round_trip() {
        let said = Presence {
            state: State::Here,
            camera: false,
            mic: true,
            clock: Some(Clock {
                wall_us: 1_700_000_000_000_000,
                media_us: 42,
            }),
            room: None,
            requests: Vec::new(),
            sharing: false,
            name: Some("Ada".to_string()),
            link: None,
            seen: Default::default(),
            host: None,
            moved: None,
            via: None,
            held: Vec::new(),
            transcribing: false,
            backups: Default::default(),
        };
        let heard: Presence = serde_json::from_str(&serde_json::to_string(&said).unwrap()).unwrap();
        assert_eq!(heard, said);
    }

    #[test]
    fn a_name_survives_the_round_trip() {
        let said = Presence {
            name: Some("Ada \u{1F600}".to_string()),
            ..Presence::default()
        };
        let json = serde_json::to_string(&said).unwrap();
        assert!(json.contains(r#""name":"Ada"#), "{json}");
        let heard: Presence = serde_json::from_str(&json).unwrap();
        assert_eq!(heard, said);
    }

    #[test]
    fn no_name_is_said_without_a_name_key() {
        // So an older peer receives exactly the bytes it did before names.
        let json = serde_json::to_string(&Presence::default()).unwrap();
        assert!(!json.contains("name"), "{json}");
    }

    #[test]
    fn an_older_peer_has_no_name() {
        let old: Presence = serde_json::from_str(r#"{"state":"here","mic":false,"room":"Attic"}"#).unwrap();
        assert_eq!(old.name, None);
        assert!(!old.mic);
        assert_eq!(old.room.as_deref(), Some("Attic"));
    }

    /// `Presence` as a build from before names declared it, field for field.
    #[derive(Debug, serde::Deserialize)]
    struct Unnamed {
        state: State,
        #[serde(default = "super::on")]
        camera: bool,
        #[serde(default = "super::on")]
        mic: bool,
        #[serde(default)]
        clock: Option<Clock>,
        #[serde(default)]
        room: Option<String>,
        #[serde(default)]
        requests: Vec<Request>,
        #[serde(default)]
        sharing: bool,
    }

    #[test]
    fn an_older_peer_reads_a_named_document() {
        // What reaches a build without names: the field is ignored, and the
        // rest of the document still counts.
        let said = Presence {
            camera: false,
            mic: false,
            clock: Some(Clock { wall_us: 1, media_us: 2 }),
            room: Some("Attic".to_string()),
            requests: vec![request("x", Ask::Mute, 3)],
            sharing: true,
            name: Some("Ada".to_string()),
            ..Presence::default()
        };
        let json = serde_json::to_string(&said).unwrap();
        let heard: Unnamed = serde_json::from_str(&json).unwrap();
        assert_eq!(heard.state, State::Here);
        assert!(!heard.camera && !heard.mic && heard.sharing);
        assert_eq!(heard.clock, said.clock);
        assert_eq!(heard.room.as_deref(), Some("Attic"));
        assert_eq!(heard.requests, said.requests);
    }

    /// `Presence` as the build before connection reports declared it, field
    /// for field, both ways.
    #[derive(Debug, serde::Serialize, serde::Deserialize)]
    struct Previous {
        state: State,
        #[serde(default = "super::on")]
        camera: bool,
        #[serde(default = "super::on")]
        mic: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        clock: Option<Clock>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        room: Option<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        requests: Vec<Request>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        sharing: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
    }

    fn id(c: char) -> String {
        std::iter::repeat_n(c, 64).collect()
    }

    /// Our own entry with a report standing, as the reporter leaves it.
    fn reporting(on: bool) -> crate::net::PeerStats {
        let local = crate::net::PeerStats::default();
        local.set_name(Some("Ada".into()));
        local.set_mic(false);
        local.set_link(Some(Link { q: Quality::Held, est: Some(2400), rtt: Some(40), fps: Some(30), ..Link::default() }));
        let mut seen = std::collections::BTreeMap::new();
        seen.insert(id('b'), Seen { q: Quality::Good, fps: Some(30), ..Seen::default() });
        local.set_seen(seen);
        local.set_connection_report(on);
        local
    }

    #[test]
    fn switched_off_the_document_is_the_old_shape_byte_for_byte() {
        let local = reporting(false);
        let ours = serde_json::to_string(&Presence::here(&local)).unwrap();
        let old = serde_json::to_string(&Previous {
            state: State::Here,
            camera: true,
            mic: false,
            clock: None,
            room: None,
            requests: Vec::new(),
            sharing: false,
            name: Some("Ada".into()),
        })
        .unwrap();
        assert_eq!(ours, old);
        assert!(!ours.contains("link") && !ours.contains("seen"), "{ours}");
    }

    #[test]
    fn switched_on_the_report_is_said_and_survives_the_round_trip() {
        let said = Presence::here(&reporting(true));
        let json = serde_json::to_string(&said).unwrap();
        assert!(json.contains(r#""link":{"q":"held","est":2400,"rtt":40,"fps":30}"#), "{json}");
        assert!(json.contains(&format!(r#""seen":{{"{}":{{"q":"good","fps":30}}}}"#, id('b'))), "{json}");
        let heard: Presence = serde_json::from_str(&json).unwrap();
        assert_eq!(heard, said);
    }

    #[test]
    fn an_older_peer_is_not_reporting() {
        let old: Presence = serde_json::from_str(r#"{"state":"here","name":"Ada"}"#).unwrap();
        assert_eq!(old.link, None);
        assert!(old.seen.is_empty());
    }

    #[test]
    fn an_older_peer_reads_a_reporting_document() {
        let json = serde_json::to_string(&Presence::here(&reporting(true))).unwrap();
        let heard: Previous = serde_json::from_str(&json).unwrap();
        assert_eq!(heard.name.as_deref(), Some("Ada"));
        assert!(!heard.mic && heard.camera);
    }

    #[test]
    fn a_malformed_report_costs_only_itself() {
        let json = format!(
            r#"{{"state":"here","mic":false,"name":"Ada",
                "link":{{"q":"good","est":"lots"}},
                "seen":{{"{a}":{{"fps":"x"}},"{c}":{{"q":"poor","fps":12,"later":true}},"nope":{{}},"{upper}":{{}}}}}}"#,
            a = id('a'),
            c = id('c'),
            upper = "F".repeat(64),
        );
        let heard: Presence = serde_json::from_str(&json).unwrap();
        assert!(!heard.mic);
        assert_eq!(heard.name.as_deref(), Some("Ada"));
        assert_eq!(heard.link, None, "a bad figure is not reporting");
        assert_eq!(heard.seen.keys().cloned().collect::<Vec<_>>(), vec![id('c')]);
        assert_eq!(heard.seen[&id('c')].q, Quality::Poor);
        // Wrong shapes altogether.
        let heard: Presence = serde_json::from_str(r#"{"state":"here","link":5,"seen":[1,2],"camera":false}"#).unwrap();
        assert_eq!((heard.link, heard.seen.len(), heard.camera), (None, 0, false));
        let heard: Presence = serde_json::from_str(r#"{"state":"here","link":null}"#).unwrap();
        assert_eq!(heard.link, None);
    }

    /// `Presence` as the build before `via` and `held` declared it, field for
    /// field, both ways.
    #[derive(Debug, serde::Serialize, serde::Deserialize)]
    struct Unwoven {
        state: State,
        #[serde(default = "super::on")]
        camera: bool,
        #[serde(default = "super::on")]
        mic: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        clock: Option<Clock>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        room: Option<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        requests: Vec<Request>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        sharing: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "quality::lenient_link")]
        link: Option<Link>,
        #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty", deserialize_with = "quality::lenient_seen")]
        seen: std::collections::BTreeMap<String, Seen>,
        #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "door::lenient_offer")]
        host: Option<door::Offer>,
        #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "crate::net::moves::lenient")]
        moved: Option<crate::net::moves::CallOn>,
    }

    /// Our own entry in a room, our media through host `d`, holding `d` and `e`.
    fn woven() -> crate::net::PeerStats {
        let local = crate::net::PeerStats::default();
        local.set_name(Some("Ada".into()));
        local.set_sending(Some(super::arrival::Sending::Host(id('d'))));
        local.set_held(vec![id('d'), id('e')]);
        local
    }

    #[test]
    fn where_we_send_and_the_hosts_we_hold_are_said_and_survive_the_round_trip() {
        let said = Presence::here(&woven());
        let json = serde_json::to_string(&said).unwrap();
        assert!(json.contains(&format!(r#""via":"{}""#, id('d'))), "{json}");
        assert!(json.contains(&format!(r#""held":["{}","{}"]"#, id('d'), id('e'))), "{json}");
        let heard: Presence = serde_json::from_str(&json).unwrap();
        assert_eq!(heard, said);
        // The two words, and nothing said outside a room.
        for (via, word) in [(super::arrival::Sending::Relay, "relay"), (super::arrival::Sending::Guests, "guests")] {
            let json = serde_json::to_string(&Presence { via: Some(via), ..Presence::default() }).unwrap();
            assert!(json.contains(&format!(r#""via":"{word}""#)), "{json}");
        }
        let json = serde_json::to_string(&Presence::here(&crate::net::PeerStats::default())).unwrap();
        assert!(!json.contains("via") && !json.contains("held"), "{json}");
    }

    #[test]
    fn an_older_peer_says_nowhere_and_holds_nothing() {
        let old = serde_json::to_string(&Unwoven {
            state: State::Here,
            camera: true,
            mic: false,
            clock: None,
            room: None,
            requests: Vec::new(),
            sharing: false,
            name: Some("Ada".into()),
            link: None,
            seen: Default::default(),
            host: None,
            moved: None,
        })
        .unwrap();
        let heard: Presence = serde_json::from_str(&old).unwrap();
        assert_eq!((heard.via, heard.held.len()), (None, 0));
        assert_eq!(heard.name.as_deref(), Some("Ada"));
        assert!(!heard.mic);
    }

    /// A host the call has moved to says its guests and still holds the
    /// relay: both words go out, come back, and leave an older reader able
    /// to read the rest.
    #[test]
    fn a_host_the_call_is_on_says_its_guests_and_holds_the_relay() {
        let local = crate::net::PeerStats::default();
        local.set_name(Some("Ada".into()));
        local.set_sending(Some(super::arrival::Sending::Guests));
        local.set_held(vec![crate::net::web::HELD_RELAY.to_string()]);
        let said = Presence::here(&local);
        let json = serde_json::to_string(&said).unwrap();
        assert!(json.contains(r#""via":"guests""#) && json.contains(r#""held":["relay"]"#), "{json}");
        let heard: Presence = serde_json::from_str(&json).unwrap();
        assert_eq!((heard.via, heard.held), (Some(super::arrival::Sending::Guests), vec!["relay".to_string()]));
        let older: Unwoven = serde_json::from_str(&json).unwrap();
        assert_eq!(older.name.as_deref(), Some("Ada"));
    }

    /// The room hears the microphone is on only while it is switched on and
    /// published: not while it opens or after it failed, nor once muted.
    #[test]
    fn the_microphone_is_said_on_only_while_it_is_published() {
        let local = crate::net::PeerStats::default();
        assert!(local.mic_on());
        assert!(!Presence::here(&local).mic, "on, but nothing published yet");
        local.set_mic_sent(true);
        assert!(Presence::here(&local).mic);
        local.set_mic(false);
        assert!(!Presence::here(&local).mic, "muted, before the owner has caught up");
        local.set_mic(true);
        local.set_mic_sent(false);
        assert!(!Presence::here(&local).mic, "its device failed");
    }

    #[test]
    fn an_older_peer_reads_a_document_that_says_where_we_send() {
        let json = serde_json::to_string(&Presence::here(&woven())).unwrap();
        let heard: Unwoven = serde_json::from_str(&json).unwrap();
        assert_eq!(heard.name.as_deref(), Some("Ada"));
        assert!(heard.camera);
        assert!(!heard.mic, "nothing published in this test");
    }

    #[test]
    fn garbage_in_via_or_held_costs_only_itself() {
        for via in ["5", r#""somewhere""#, "[]", r#"{"to":"x"}"#, "null", r#""RELAY""#] {
            for held in ["7", r#""x""#, r#"{"a":1}"#, "null", r#"[1,"y",null,{}]"#] {
                let json = format!(r#"{{"state":"here","mic":false,"name":"Ada","via":{via},"held":{held},"sharing":true}}"#);
                let heard: Presence = serde_json::from_str(&json).unwrap_or_else(|error| panic!("{json}: {error}"));
                assert_eq!((heard.via, heard.held.len()), (None, 0), "{json}");
                assert!(!heard.mic && heard.sharing, "{json}");
                assert_eq!(heard.name.as_deref(), Some("Ada"));
            }
        }
        // One good field beside a bad one keeps the good one.
        let json = format!(r#"{{"state":"here","via":"relay","held":["{}","no"]}}"#, id('e'));
        let heard: Presence = serde_json::from_str(&json).unwrap();
        assert_eq!(heard.via, Some(super::arrival::Sending::Relay));
        assert_eq!(heard.held, vec![id('e')]);
    }

    #[test]
    fn a_report_from_a_later_build_reads_what_it_can() {
        let heard: Presence =
            serde_json::from_str(r#"{"state":"here","link":{"q":"superb","cam":"warp","path":"satellite","rtt":44,"jitter":3}}"#)
                .unwrap();
        let link = heard.link.unwrap();
        assert_eq!(link.q, Quality::Unknown);
        assert_eq!(link.cam, Some(quality::StreamState::Unknown));
        assert_eq!(link.path, None, "an unknown path is dropped by cleaning");
        assert_eq!(link.rtt, Some(40), "rounded on the way in");
    }

    #[test]
    fn a_report_is_cleaned_on_arrival_and_on_the_way_out() {
        let local = reporting(true);
        local.set_link(Some(Link { est: Some(2_345), rtt: Some(3), ..Link::default() }));
        let mut seen = std::collections::BTreeMap::new();
        for n in 0..30u32 {
            seen.insert(format!("{n:064x}"), Seen::default());
        }
        seen.insert("x".into(), Seen::default());
        local.set_seen(seen.clone());
        let said = Presence::here(&local);
        let link = said.link.clone().unwrap();
        assert_eq!((link.est, link.rtt), (Some(2_300), Some(10)));
        assert_eq!(said.seen.len(), quality::SEEN_MAX);
        // What `listen` does with a sender's own id in their map.
        let theirs = quality::clean_seen(said.seen.clone(), &format!("{:064x}", 0));
        assert!(!theirs.contains_key(&format!("{:064x}", 0)));
    }

    #[test]
    fn a_hostile_name_is_cleaned_on_arrival() {
        // What `listen` does with a name as it comes off the wire.
        let json = format!(r#"{{"state":"here","name":"  \u202eEvil\n\n{}  "}}"#, "x".repeat(100));
        let heard: Presence = serde_json::from_str(&json).unwrap();
        let shown = heard.name.as_deref().and_then(crate::name::clean).unwrap();
        assert!(shown.starts_with("Evil x"), "{shown}");
        assert_eq!(shown.chars().count(), crate::name::MAX);
        let blank: Presence = serde_json::from_str(r#"{"state":"here","name":" \t "}"#).unwrap();
        assert_eq!(blank.name.as_deref().and_then(crate::name::clean), None);
    }

    const DOOR: &str = "00112233445566778899aabbccddeeff";

    /// Our own entry, serving a room behind `DOOR` with hop 7.
    fn hosting(on: bool) -> crate::net::PeerStats {
        let local = reporting(false);
        if on {
            local.set_offer(Some(door::Offer { door: DOOR.to_string(), hop: 7 }));
        }
        local
    }

    #[test]
    fn not_hosting_the_document_is_the_old_shape_byte_for_byte() {
        let ours = serde_json::to_string(&Presence::here(&hosting(false))).unwrap();
        let old = serde_json::to_string(&Presence::here(&reporting(false))).unwrap();
        assert_eq!(ours, old);
        assert!(!ours.contains("host"), "{ours}");
    }

    #[test]
    fn hosting_is_said_and_survives_the_round_trip() {
        let said = Presence::here(&hosting(true));
        let json = serde_json::to_string(&said).unwrap();
        assert!(json.contains(&format!(r#""host":{{"door":"{DOOR}","hop":7}}"#)), "{json}");
        let heard: Presence = serde_json::from_str(&json).unwrap();
        assert_eq!(heard, said);
        assert!(!format!("{said:?}").contains(DOOR), "the door stays out of Debug");
    }

    #[test]
    fn an_older_peer_reads_a_hosting_document_and_is_not_hosting() {
        let json = serde_json::to_string(&Presence::here(&hosting(true))).unwrap();
        let heard: Previous = serde_json::from_str(&json).unwrap();
        assert_eq!(heard.name.as_deref(), Some("Ada"));
        let old: Presence = serde_json::from_str(r#"{"state":"here","name":"Ada"}"#).unwrap();
        assert_eq!(old.host, None);
    }

    #[test]
    fn a_malformed_host_costs_only_itself_and_a_bad_one_is_never_said() {
        let heard: Presence = serde_json::from_str(r#"{"state":"here","name":"Ada","host":{"door":"x","hop":7}}"#).unwrap();
        assert_eq!(heard.host, None);
        assert_eq!(heard.name.as_deref(), Some("Ada"));
        let local = reporting(false);
        local.set_offer(Some(door::Offer { door: "not a door".to_string(), hop: 7 }));
        assert_eq!(Presence::here(&local).host, None, "cleaned on the way out too");
    }

    /// Our entry following a move of the call to host `h`, with the switch
    /// as given.
    fn following(on: bool) -> crate::net::PeerStats {
        let local = reporting(false);
        local.set_move_calls(true);
        local.move_call(Some(id('c')), &id('a'));
        local.set_move_calls(on);
        local
    }

    #[test]
    fn a_move_is_said_only_while_we_follow_moves_and_survives_the_round_trip() {
        let off = serde_json::to_string(&Presence::here(&following(false))).unwrap();
        assert_eq!(off, serde_json::to_string(&Presence::here(&reporting(false))).unwrap(), "the old shape");
        assert!(!off.contains("moved"), "{off}");
        let said = Presence::here(&following(true));
        let json = serde_json::to_string(&said).unwrap();
        assert!(json.contains(&format!(r#""moved":{{"to":"{}","n":1,"by":"{}"}}"#, id('c'), id('a'))), "{json}");
        let heard: Presence = serde_json::from_str(&json).unwrap();
        assert_eq!(heard, said);
    }

    #[test]
    fn an_older_peer_reads_a_moved_document_and_we_read_theirs() {
        let json = serde_json::to_string(&Presence::here(&following(true))).unwrap();
        let heard: Previous = serde_json::from_str(&json).unwrap();
        assert_eq!(heard.name.as_deref(), Some("Ada"));
        let old: Presence = serde_json::from_str(r#"{"state":"here","name":"Ada"}"#).unwrap();
        assert_eq!(old.moved, None);
    }

    #[test]
    fn a_malformed_move_costs_only_itself() {
        for bad in [
            r#""moved":"relay""#.to_string(),
            r#""moved":{"to":"x","n":1,"by":"y"}"#.to_string(),
            format!(r#""moved":{{"n":-1,"by":"{}"}}"#, id('a')),
            format!(r#""moved":{{"n":9007199254740993,"by":"{}"}}"#, id('a')),
        ] {
            let heard: Presence = serde_json::from_str(&format!(r#"{{"state":"here","name":"Ada",{bad}}}"#)).unwrap();
            assert_eq!(heard.moved, None, "{bad}");
            assert_eq!(heard.name.as_deref(), Some("Ada"), "{bad}");
        }
    }

    #[test]
    fn a_heard_move_is_followed_only_with_the_switch_on() {
        let theirs = super::super::moves::CallOn { to: Some(id('c')), n: 3, by: id('b') };
        let local = reporting(false);
        followed(&local, Some(theirs.clone()));
        local.set_move_calls(true);
        assert_eq!(local.call_host(), None, "heard while off, so not taken in");
        followed(&local, Some(theirs));
        assert_eq!(local.call_host(), Some(id('c')));
        local.set_move_calls(false);
        assert_eq!(local.call_host(), None, "off puts us back in the usual order");
    }

    #[test]
    fn a_catalog_cut_off_by_its_transport_is_told_apart_from_one_that_does_not_read() {
        assert!(super::catalog_cut_off(&moq_mux::Error::Moq(moq_net::Error::Stream(moq_net::StreamError::Cancel))));
        assert!(super::catalog_cut_off(&moq_mux::Error::Json(moq_json::Error::Net(moq_net::Error::Dropped))));
        assert!(!super::catalog_cut_off(&moq_mux::Error::Json(moq_json::Error::Json("expected value".into()))));
        assert!(!super::catalog_cut_off(&moq_mux::Error::Json(moq_json::Error::MissingSnapshot)));
    }

    #[test]
    fn a_transcript_names_the_room_never_the_link() {
        let room = |link: &str| super::transcript_room(&Peering::Join(link.parse().unwrap()));
        assert_eq!(room("https://relay.example.com/team?jwt=secret").as_deref(), Some("team"));
        assert_eq!(room("http://localhost:4443/a/b/?door=secret").as_deref(), Some("a/b"));
        assert_eq!(room("https://relay.example.com/?jwt=secret").as_deref(), Some("relay.example.com"));
        let key = "a".repeat(64);
        assert_eq!(room(&format!("iroh://{key}/")).as_deref(), Some("aaaaaaaaaaaa"));
        assert_eq!(super::transcript_room(&Peering::Host("team".into())).as_deref(), Some("team"));
        let peer: iroh::EndpointId = iroh::SecretKey::from_bytes(&[1; 32]).public();
        for other in [Peering::Dial(peer), Peering::Listen, Peering::Loopback, Peering::Idle] {
            assert_eq!(super::transcript_room(&other), None, "{other:?}");
        }
    }

    /// The wiring table: whether the origins are shared, and whether a join
    /// holds several sessions. Every join does, over two origins unless it
    /// hosts.
    #[test]
    fn only_a_hosting_join_or_a_hosted_room_shares_one_origin() {
        let url: url::Url = "https://relay.example.com/team".parse().unwrap();
        let peer: iroh::EndpointId = iroh::SecretKey::from_bytes(&[1; 32]).public();
        for host_rooms in [false, true] {
            assert!(shares_origin(&Peering::Host("team".into()), host_rooms));
            assert_eq!(shares_origin(&Peering::Join(url.clone()), host_rooms), host_rooms);
            for other in [Peering::Dial(peer), Peering::Listen, Peering::Loopback, Peering::Idle] {
                assert!(!shares_origin(&other, host_rooms), "{other:?}");
            }
        }
        let join = Peering::Join(url);
        assert!(dials_several(&join), "every join, hosts known or not");
        for other in [Peering::Host("team".into()), Peering::Dial(peer), Peering::Listen, Peering::Loopback, Peering::Idle] {
            assert!(!dials_several(&other), "{other:?}");
        }
    }

    /// The switch is acted on at its edges: a shared join opens and closes
    /// the door as it turns, a join wired apart only says it waits for the
    /// next one, and nothing else is touched. Nothing is asked twice for one
    /// turn, so a door that failed to open is not retried every tick.
    #[test]
    fn the_switch_opens_and_closes_the_door_only_where_the_join_was_wired_for_it() {
        assert_eq!(turn(Wired::Shared, true, false), Turn::Start);
        assert_eq!(turn(Wired::Shared, false, true), Turn::Stop);
        assert_eq!(turn(Wired::Shared, true, true), Turn::Stay);
        assert_eq!(turn(Wired::Shared, false, false), Turn::Stay);
        assert_eq!(turn(Wired::Apart, true, false), Turn::NextJoin);
        for (switch, acted) in [(false, true), (true, true), (false, false)] {
            assert_eq!(turn(Wired::Apart, switch, acted), Turn::Stay, "{switch} {acted}");
        }
        for switch in [false, true] {
            for acted in [false, true] {
                assert_eq!(turn(Wired::Elsewhere, switch, acted), Turn::Stay);
            }
        }
        // On, off, on again: each edge asked for once, each level never.
        let mut acted = true;
        let mut asked = Vec::new();
        for switch in [true, false, false, true, true, false, true] {
            let next = turn(Wired::Shared, switch, acted);
            if next != Turn::Stay {
                asked.push(next);
            }
            acted = switch;
        }
        assert_eq!(asked, [Turn::Stop, Turn::Start, Turn::Stop, Turn::Start]);

        let url: url::Url = "https://relay.example.com/team".parse().unwrap();
        let peer: iroh::EndpointId = iroh::SecretKey::from_bytes(&[1; 32]).public();
        assert_eq!(wired(&Peering::Join(url.clone()), true), Wired::Shared);
        assert_eq!(wired(&Peering::Join(url), false), Wired::Apart);
        // A room hosted here serves regardless, as it always has; the guests
        // of a relay-less room are joins, and follow the rules above.
        for other in [Peering::Host("team".into()), Peering::Dial(peer), Peering::Listen, Peering::Loopback, Peering::Idle] {
            for shared in [false, true] {
                assert_eq!(wired(&other, shared), Wired::Elsewhere, "{other:?}");
            }
        }
    }

    /// The status line names the relay apart from the backups and hosts it
    /// counts.
    #[test]
    fn the_status_line_counts_the_relay_backups_and_hosts_apart() {
        let relay = super::super::web::HELD_RELAY.to_string();
        let backup = "relay:59a8c39c".to_string();
        let host = "a".repeat(64);
        assert_eq!(held_said(&[]), "");
        assert_eq!(held_said(std::slice::from_ref(&relay)), ", holding the relay");
        assert_eq!(held_said(std::slice::from_ref(&host)), ", holding 1 host");
        assert_eq!(held_said(&[relay.clone(), host.clone(), "b".repeat(64)]), ", holding the relay and 2 hosts");
        assert_eq!(held_said(&[relay.clone(), backup.clone()]), ", holding the relay and 1 backup");
        assert_eq!(held_said(&[relay, backup.clone(), "relay:0000ffff".into(), host.clone()]), ", holding the relay, 2 backups and 1 host");
        assert_eq!(held_said(&[backup, host]), ", holding 1 backup and 1 host");
    }

    /// With hosting off a join keeps two origins, as it always has: the
    /// inbound is a separate origin, with a hop of its own.
    #[tokio::test]
    async fn an_unshared_inbound_is_an_origin_of_its_own() {
        let outbound = moq_tokio::origin::spawn();
        assert_ne!(inbound_for(&outbound, false).node(), outbound.node());
        assert_eq!(inbound_for(&outbound, true).node(), outbound.node());
    }

    fn news() -> (RoomNews, futures_channel::mpsc::UnboundedReceiver<HostNews>) {
        let (to, from) = futures_channel::mpsc::unbounded();
        (
            RoomNews {
                room: "room".to_string(),
                to,
                main: "https://relay.example.com/team?jwt=main".parse().unwrap(),
                me: id('m'),
                passed: std::sync::Arc::default(),
                dial: None,
            },
            from,
        )
    }

    fn offer(door: &str) -> Option<door::Offer> {
        Some(door::Offer { door: door.to_string(), hop: 7 })
    }

    /// What reaches the interface, as `(heard, door)` or `(stopped, "")`.
    fn drained(from: &mut futures_channel::mpsc::UnboundedReceiver<HostNews>) -> Vec<(&'static str, String)> {
        std::iter::from_fn(|| from.try_recv().ok())
            .map(|news| match news {
                HostNews::Heard { door, .. } => ("heard", door),
                HostNews::Stopped { .. } => ("stopped", String::new()),
                HostNews::BackupUp { tag, .. } => ("backup up", tag),
                HostNews::Backup { link, .. } => ("backup", link),
            })
            .collect()
    }

    #[test]
    fn a_host_is_reported_on_a_change_only_and_forgotten_only_when_it_stops() {
        let (news, mut from) = news();
        let other = "ffeeddccbbaa99887766554433221100";
        let mut offered = None;
        let mut say = |state, host| heard_hosting(&id('h'), state, host, &mut offered, Some(&news));
        say(State::Here, None);
        say(State::Here, offer(DOOR));
        say(State::Here, offer(DOOR));
        say(State::Here, offer(other));
        say(State::Leaving, None);
        say(State::Here, None);
        say(State::Here, None);
        say(State::Here, offer("junk"));
        assert_eq!(
            drained(&mut from),
            [("heard", DOOR.to_string()), ("heard", other.to_string()), ("stopped", String::new())]
        );
    }

    /// A join over several sessions is told the same changes, each host as
    /// the target it dials, and nothing for a goodbye.
    #[test]
    fn a_join_is_told_each_host_heard_as_where_to_dial_it_and_when_it_stops() {
        use super::{Dial, sessions};
        let (mut news, _from) = news();
        let (to, mut told) = futures_channel::mpsc::unbounded();
        let relay: url::Url = "iroh://relay/team".parse().unwrap();
        news.dial = Some(Dial {
            to,
            locate: std::sync::Arc::new(move |known: &door::Known| sessions::target(&relay, known)),
        });
        let other = "ffeeddccbbaa99887766554433221100";
        let mut offered = None;
        let mut say = |state, host| heard_hosting(&id('h'), state, host, &mut offered, Some(&news));
        say(State::Here, offer(DOOR));
        say(State::Here, offer(DOOR));
        say(State::Here, offer(other));
        say(State::Leaving, None);
        say(State::Here, None);
        let told: Vec<String> = std::iter::from_fn(|| told.try_recv().ok())
            .map(|learned| match learned {
                sessions::Learned::Host(target) => format!("host {} {}", target.host().unwrap_or_default() == id('h'), target.url.query().unwrap_or_default()),
                sessions::Learned::Stopped(who) => format!("stopped {}", who == id('h')),
                sessions::Learned::Left(_) => "left".to_string(),
            })
            .collect();
        assert_eq!(told, [format!("host true door={DOOR}"), format!("host true door={other}"), "stopped true".to_string()]);
    }

    const BACKUP_TOKEN: &str = "eyJhbGciOiJIUzI1NiJ9.presence-secret.sig";

    /// `Presence` as the build before `backups` declared it, field for
    /// field, both ways.
    #[derive(Debug, serde::Serialize, serde::Deserialize)]
    struct Unbacked {
        state: State,
        #[serde(default = "super::on")]
        camera: bool,
        #[serde(default = "super::on")]
        mic: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        clock: Option<Clock>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        room: Option<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        requests: Vec<Request>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        sharing: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "quality::lenient_link")]
        link: Option<Link>,
        #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty", deserialize_with = "quality::lenient_seen")]
        seen: std::collections::BTreeMap<String, Seen>,
        #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "door::lenient_offer")]
        host: Option<door::Offer>,
        #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "crate::net::moves::lenient")]
        moved: Option<crate::net::moves::CallOn>,
        #[serde(
            default,
            skip_serializing_if = "Option::is_none",
            serialize_with = "crate::net::web::say_via",
            deserialize_with = "crate::net::web::lenient_via"
        )]
        via: Option<crate::net::arrival::Sending>,
        #[serde(default, skip_serializing_if = "Vec::is_empty", deserialize_with = "crate::net::web::lenient_held")]
        held: Vec<String>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not", deserialize_with = "super::lenient_true")]
        transcribing: bool,
    }

    /// The cap on a presence document, through the decoder our consumer
    /// builds from the same configuration: our largest is read, one past the
    /// cap is refused rather than held.
    #[test]
    fn a_presence_document_past_the_cap_is_refused_and_ours_is_well_under_it() {
        let decoder = || {
            let mut config = moq_json::snapshot::consumer::Config::default();
            config.max_size = Some(super::PRESENCE_BYTES);
            moq_json::snapshot::Decoder::<Presence>::new(config)
        };
        // The most we say: every capped field full.
        let local = backed();
        local.set_connection_report(true);
        local.set_seen((0..40u32).map(|n| (format!("{n:064x}"), Seen::default())).collect());
        local.set_held((0..40u32).map(|n| format!("{n:064x}")).collect());
        local.set_backups_said(
            (0..8)
                .map(|n| format!("https://b{n}.example.com/team?jwt={}", "x".repeat(crate::net::backup::LINK_MAX - 40)))
                .collect(),
        );
        let ours = serde_json::to_vec(&Presence::here(&local)).unwrap();
        assert!(ours.len() * 4 < super::PRESENCE_BYTES, "{} bytes", ours.len());
        let mut reading = decoder();
        reading.snapshot(&ours).unwrap();
        assert!(reading.decode().unwrap().is_some());

        let huge = Presence { name: Some("x".repeat(super::PRESENCE_BYTES)), ..Presence::default() };
        let mut reading = decoder();
        assert!(reading.snapshot(&serde_json::to_vec(&huge).unwrap()).is_err());
    }

    /// Our own entry in a room holding two backups that work, as the join
    /// sets it: one with a token, one without, out of order.
    fn backed() -> crate::net::PeerStats {
        let local = crate::net::PeerStats::default();
        local.set_name(Some("Ada".into()));
        local.set_held(vec![id('d')]);
        local.set_backups_said(vec![
            format!("https://b.example.com/team?jwt={BACKUP_TOKEN}"),
            "http://localhost:4444/team".to_string(),
        ]);
        local
    }

    #[test]
    fn the_backups_we_hold_are_said_sorted_and_survive_the_round_trip() {
        let said = Presence::here(&backed());
        assert_eq!(said.backups.links().len(), 2);
        let json = serde_json::to_string(&said).unwrap();
        assert!(json.contains(&format!("https://b.example.com/team?jwt={BACKUP_TOKEN}")), "the link goes whole");
        let heard: Presence = serde_json::from_str(&json).unwrap();
        assert_eq!(heard, said);
        // Out of order in, sorted out, so the announcer sees no change where
        // there is none.
        let again = backed();
        let mut reversed = again.backups_said();
        reversed.reverse();
        again.set_backups_said(reversed);
        assert_eq!(Presence::here(&again).backups, said.backups);
    }

    #[test]
    fn holding_no_backup_the_document_is_the_old_shape_byte_for_byte() {
        let ours = serde_json::to_string(&Presence::here(&woven())).unwrap();
        assert!(!ours.contains("backups"), "{ours}");
        let old: Unbacked = serde_json::from_str(&ours).unwrap();
        assert_eq!(serde_json::to_string(&old).unwrap(), ours);
    }

    #[test]
    fn an_older_peer_reads_a_document_with_backups_and_we_read_theirs() {
        let json = serde_json::to_string(&Presence::here(&backed())).unwrap();
        let older: Unbacked = serde_json::from_str(&json).unwrap();
        assert_eq!(older.name.as_deref(), Some("Ada"));
        assert_eq!(older.held, vec![id('d')]);
        let theirs = serde_json::to_string(&older).unwrap();
        let heard: Presence = serde_json::from_str(&theirs).unwrap();
        assert!(heard.backups.is_empty());
        assert_eq!(heard.name.as_deref(), Some("Ada"));
    }

    #[test]
    fn what_we_announce_never_reaches_debug() {
        let said = Presence::here(&backed());
        let shown = format!("{said:?}");
        assert!(!shown.contains(BACKUP_TOKEN) && !shown.contains("presence-secret") && !shown.contains("b.example.com") && !shown.contains("4444"), "{shown}");
        assert!(shown.contains("relay:"), "{shown}");
    }

    #[test]
    fn garbage_in_backups_costs_only_itself_and_never_fails() {
        let long = format!(r#""https://b.example.com/team?jwt={}""#, "x".repeat(4000));
        let many = format!("[{}]", (0..200).map(|n| format!(r#""https://b{n}.example.com/team""#)).collect::<Vec<_>>().join(","));
        for backups in [
            "5".to_string(),
            r#""https://b.example.com/team?jwt=secret""#.to_string(),
            r#"{"a":"https://b.example.com/team"}"#.to_string(),
            "null".to_string(),
            r#"[1,null,{},[],"ftp://x","not a link",""]"#.to_string(),
            format!("[{long}]"),
            many,
        ] {
            let json = format!(r#"{{"state":"here","mic":false,"name":"Ada","backups":{backups},"sharing":true}}"#);
            let heard: Presence = serde_json::from_str(&json).unwrap_or_else(|_| panic!("a document of {} bytes failed", json.len()));
            assert!(heard.backups.links().len() <= crate::net::backup::BACKUPS_KEPT);
            assert!(!heard.mic && heard.sharing);
            assert_eq!(heard.name.as_deref(), Some("Ada"));
        }
    }

    fn passed_on(from: &mut futures_channel::mpsc::UnboundedReceiver<HostNews>) -> Vec<(String, String)> {
        std::iter::from_fn(|| from.try_recv().ok())
            .filter_map(|news| match news {
                HostNews::Backup { link, told_by, .. } => Some((link, told_by)),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn each_backup_heard_is_passed_on_once_a_join_and_cleaned_with_the_senders_id() {
        use crate::net::backup::Announced;
        let (news, mut from) = news();
        let b = format!("https://b.example.com/team?jwt={BACKUP_TOKEN}");
        let said = Announced::said([
            b.clone(),
            "https://relay.example.com:443/team?jwt=the-main-one".to_string(),
            format!("iroh://{}/team", id('a')),
            format!("iroh://{}/team", id('m')),
        ]);
        super::heard_backups(&id('a'), &said, Some(&news));
        super::heard_backups(&id('a'), &said, Some(&news));
        // Someone else's reader, the same link: no news. Their own new link
        // for the relay is.
        let other = news.clone();
        super::heard_backups(&id('b'), &Announced::said([b.clone()]), Some(&other));
        let fresh = Announced::said(["https://b.example.com/team?jwt=fresh".to_string()]);
        super::heard_backups(&id('b'), &fresh, Some(&other));
        assert_eq!(
            passed_on(&mut from),
            [(b, id('a')), ("https://b.example.com/team?jwt=fresh".to_string(), id('b'))],
            "the main relay, the sender and ourselves are no backups"
        );
        // A sender that is no endpoint id says nothing.
        super::heard_backups("someone", &Announced::said(["https://c.example.com/team".to_string()]), Some(&news));
        assert!(passed_on(&mut from).is_empty());
    }
}

#[cfg(test)]
mod room_tests {
    use super::{TURNED_AWAY, ending, explain, redacted, room_label};

    #[test]
    fn a_token_never_reaches_the_log() {
        let url: url::Url = "https://relay.example.com:4443/test?jwt=secret.token.value".parse().unwrap();
        let shown = redacted(&url);
        assert!(!shown.contains("secret"), "{shown}");
        assert!(shown.contains("relay.example.com:4443/test"), "{shown}");
    }

    #[test]
    fn a_door_never_reaches_the_log_or_the_status_line() {
        let door = "00112233445566778899aabbccddeeff";
        let url: url::Url = format!("iroh://{}/team?door={door}&x=1", "a".repeat(64)).parse().unwrap();
        let shown = redacted(&url);
        assert!(!shown.contains(door), "{shown}");
        assert!(shown.contains("door=redacted") && shown.contains("x=1"), "{shown}");
        let status = crate::net::RemoteStatus::InRoom { room: room_label(&url), via: None }.to_string();
        assert!(!status.contains(door), "{status}");
    }

    #[test]
    fn an_invites_hosts_never_reach_the_log() {
        const DOOR: &str = "00112233445566778899aabbccddeeff";
        let url: url::Url = format!("https://relay.example.com/team?jwt=t&host={}.{DOOR}", "a".repeat(64)).parse().unwrap();
        let shown = redacted(&url);
        assert!(!shown.contains(DOOR), "{shown}");
        assert!(shown.contains("host=redacted"), "{shown}");
    }

    #[test]
    fn a_url_without_a_token_is_left_alone() {
        let url: url::Url = "http://localhost:4443/test".parse().unwrap();
        assert_eq!(redacted(&url), "http://localhost:4443/test");
    }

    #[test]
    fn a_door_that_turned_us_away_is_said_as_refused() {
        assert!(explain(TURNED_AWAY.to_string()).starts_with("the room refused this link"));
    }

    /// A refusal is told by its kind, whatever words the transport used; any
    /// other ending keeps its words.
    #[test]
    fn a_refusal_ends_as_turned_away_and_nothing_else_does() {
        let refused = moq_tokio::Error::MoqNet(moq_net::Error::Session(moq_net::SessionError::Unauthorized));
        assert_eq!(ending(&refused), TURNED_AWAY);
        let expired = moq_tokio::Error::MoqNet(moq_net::Error::Session(moq_net::SessionError::Expired));
        assert_eq!(ending(&expired), TURNED_AWAY);
        let gone = moq_tokio::Error::from(std::io::Error::new(std::io::ErrorKind::TimedOut, "nobody answered"));
        assert_eq!(ending(&gone), "nobody answered");
    }

    #[test]
    fn a_refused_token_is_said_in_words() {
        let raw = "reconnect timed out after 30s: transport: webtransport error: closed: code=6 reason=unauthorized";
        assert!(explain(raw.to_string()).starts_with("the room refused this link"));
        assert!(explain("unauthorized".to_string()).starts_with("the room refused this link"));
        assert_eq!(explain("something else".to_string()), "something else");
    }

    fn label(url: &str) -> String {
        room_label(&url.parse().unwrap())
    }

    #[test]
    fn a_room_is_its_path_on_its_host() {
        assert_eq!(label("http://localhost:4443/test"), "room test on localhost");
        assert_eq!(label("https://relay.example.com/a/b/"), "room a/b on relay.example.com");
    }

    #[test]
    fn no_path_is_the_relay_itself() {
        assert_eq!(label("http://localhost:4443"), "the relay at localhost");
    }

    #[test]
    fn an_iroh_relay_is_shortened() {
        let key = "a".repeat(64);
        assert_eq!(label(&format!("iroh://{key}/test")), "room test on aaaaaaaaaaaa");
    }
}

/// The accept loop over a real local socket: raw QUIC to 127.0.0.1, which
/// carries the request in the SETUP as an iroh dial does. No camera, no
/// microphone, no iroh.
#[cfg(test)]
mod served_tests {
    use super::*;

    /// Long for a local socket; a run that needs it has failed anyway.
    const WITHIN: std::time::Duration = std::time::Duration::from_secs(5);

    /// One shared origin, served on a local port through [`accept`].
    async fn host(door: Option<door::Hosting>) -> (Abort, u16) {
        let shared = crate::net::testing::relaying();
        let mut config = moq_tokio::server::Config::default();
        config.listen.bind = Some(moq_tokio::listen::Bind::Addr(([127, 0, 0, 1], 0).into()));
        config.listen.tls.generate = vec!["localhost".to_string()];
        config.publisher = Some(shared.consume());
        config.subscriber = Some(shared);
        let server = config.init().unwrap().bind().await.unwrap();
        let port = server.local_addr().unwrap().port();
        let estimates = adapt::Estimates::new(moq_net::bandwidth::Producer::new());
        let (task, _) = accept(server, door, Some(estimates), Arc::new(Metrics::default()), None, None);
        (task, port)
    }

    /// Someone who dials `target` once and publishes as `id`, with their own
    /// two origins as the app has.
    struct Guest {
        connection: moq_tokio::Connecting,
        inbound: moq_net::origin::Producer,
        _outbound: moq_net::origin::Producer,
        _camera: moq_net::origin::Route,
    }

    fn guest(port: u16, target: &str, id: &str) -> Guest {
        dial(port, target, id, false)
    }

    /// `redial` as the app has it, which is what decides how long a refusal
    /// takes to be final.
    fn dial(port: u16, target: &str, id: &str, redial: bool) -> Guest {
        let outbound = crate::net::testing::relaying();
        let camera = outbound.route(camera_path(id), moq_net::origin::RouteOptions::default()).unwrap();
        let inbound = crate::net::testing::relaying();
        let mut config = moq_tokio::client::Config::default();
        // On the loopback address as the servers are: a dual-stack port can
        // share its number with another test's server, which then takes
        // this client's answers (see `sessions`' socket tests).
        config.connect.bind = Some(std::net::SocketAddr::from((std::net::Ipv4Addr::LOCALHOST, 0)));
        config.connect.tls.insecure = Some(true);
        let url: url::Url = format!("moqt://localhost:{port}{target}").parse().unwrap();
        let connection = config
            .init()
            .unwrap()
            .with_publisher(outbound.consume())
            .with_subscriber(inbound.clone())
            .with_reconnect(redial)
            .connect(url);
        Guest {
            connection,
            inbound,
            _outbound: outbound,
            _camera: camera,
        }
    }

    /// Waits for `id`'s camera to be announced to `guest`.
    async fn sees(guest: &Guest, id: &str) {
        let mut announced = guest.inbound.consume().announced();
        let wanted = camera_path(id);
        tokio::time::timeout(WITHIN, async {
            while let Some(update) = announced.next().await {
                if crate::net::testing::says(&update, &wanted, true) {
                    return;
                }
            }
            panic!("the announcements ended before {wanted}");
        })
        .await
        .unwrap_or_else(|_| panic!("{wanted} was never announced"));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn guests_see_each_other_through_one_shared_origin() {
        let (_accepting, port) = host(None).await;
        let a = guest(port, "/room", "a");
        let b = guest(port, "/room", "b");
        sees(&a, "b").await;
        sees(&b, "a").await;
    }

    fn team() -> door::Hosting {
        door::Hosting::open("team".to_string()).unwrap()
    }

    /// The path and query of the invite, which is what a guest dials with.
    fn invited(hosting: &door::Hosting) -> String {
        let invite: url::Url = hosting.invite(&"a".repeat(64)).parse().unwrap();
        format!("{}?{}", invite.path(), invite.query().unwrap())
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn invited_guests_see_each_other_through_the_door() {
        let hosting = team();
        let (_accepting, port) = host(Some(hosting.clone())).await;
        let a = guest(port, &invited(&hosting), "a");
        let b = guest(port, &invited(&hosting), "b");
        sees(&a, "b").await;
        sees(&b, "a").await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn the_door_turns_away_a_wrong_door_a_missing_one_and_another_room() {
        let hosting = team();
        let (_accepting, port) = host(Some(hosting.clone())).await;
        let room_only = "/team".to_string();
        let wrong = format!("/team?door={}", "0".repeat(32));
        let elsewhere = invited(&hosting).replace("/team?", "/other?");
        // Redialling, as the app does: a refusal the client took for a drop
        // would keep it trying for the whole retry budget and time out here.
        // The session does come up first -- the door is checked after SETUP
        // -- so it is the ending that says refused.
        for target in [room_only, wrong, elsewhere] {
            let refused = dial(port, &target, "x", true);
            let ended = tokio::time::timeout(WITHIN, async {
                match refused.connection.clone().await {
                    Ok(connection) => connection.closed().await,
                    Err(error) => Err(error),
                }
            })
            .await;
            let Ok(Err(error)) = ended else { panic!("{target} was not refused in time") };
            assert_eq!(error.connect_error(), Some(moq_tokio::ConnectError::Unauthorized), "{target}: {error}");
            assert!(explain(format!("{error:#}")).starts_with("the room refused"), "{error:#}");
        }
    }

    /// A server on a local port whose sessions publish `publisher` and land
    /// in `subscriber`, through [`accept`] with no door.
    async fn serving(publisher: moq_net::origin::Consumer, subscriber: moq_net::origin::Producer) -> (Abort, u16) {
        let mut config = moq_tokio::server::Config::default();
        config.listen.bind = Some(moq_tokio::listen::Bind::Addr(([127, 0, 0, 1], 0).into()));
        config.listen.tls.generate = vec!["localhost".to_string()];
        config.publisher = Some(publisher);
        config.subscriber = Some(subscriber);
        let server = config.init().unwrap().bind().await.unwrap();
        let port = server.local_addr().unwrap().port();
        let estimates = adapt::Estimates::new(moq_net::bandwidth::Producer::new());
        let (task, _) = accept(server, None, Some(estimates), Arc::new(Metrics::default()), None, None);
        (task, port)
    }

    /// A member hosting while in a relay room, as the app wires it: one
    /// origin for its session to the relay, for its guests and for its own
    /// camera, read whole as its attendance loop reads it. Unread, its
    /// session to the relay would ask the relay for nothing (a client on a
    /// local link asks only for what its origin's readers want, moq-net's
    /// `discovery.rs`), and carry nothing from it.
    struct Bridge {
        _reading: Abort,
        _connection: moq_tokio::Connecting,
        _accepting: Abort,
        port: u16,
        _camera: moq_net::origin::Route,
    }

    async fn bridge(relay: u16, id: &str) -> Bridge {
        let shared = crate::net::testing::relaying();
        let camera = shared.route(camera_path(id), moq_net::origin::RouteOptions::default()).unwrap();
        let mut config = moq_tokio::client::Config::default();
        // On the loopback address as the servers are: a dual-stack port can
        // share its number with another test's server, which then takes
        // this client's answers (see `sessions`' socket tests).
        config.connect.bind = Some(std::net::SocketAddr::from((std::net::Ipv4Addr::LOCALHOST, 0)));
        config.connect.tls.insecure = Some(true);
        let url: url::Url = format!("moqt://localhost:{relay}/room").parse().unwrap();
        let connection = config
            .init()
            .unwrap()
            .with_publisher(shared.consume())
            .with_subscriber(shared.clone())
            .with_reconnect(false)
            .connect(url);
        let mut announced = shared.consume().announced();
        let reading = Abort(tokio::spawn(async move { while announced.next().await.is_some() {} }));
        let (accepting, port) = serving(shared.consume(), shared).await;
        Bridge {
            _reading: reading,
            _connection: connection,
            _accepting: accepting,
            port,
            _camera: camera,
        }
    }

    /// Waits for `path` to become announced (`active`) or retracted on a
    /// cursor. The cursor is taken before the change it waits for, so a
    /// retraction that has already happened is still seen: a fresh cursor
    /// says nothing about a path that is gone.
    async fn becomes(announced: &mut moq_net::announce::Consumer, path: &str, active: bool) {
        tokio::time::timeout(WITHIN, async {
            while let Some(update) = announced.next().await {
                if crate::net::testing::says(&update, path, active) {
                    return;
                }
            }
            panic!("the announcements ended before {path}");
        })
        .await
        .unwrap_or_else(|_| panic!("{path} never became {}", if active { "announced" } else { "retracted" }));
    }

    /// The bridge: a guest of the host and a member on the relay see each
    /// other, through the host's one origin. And when the member leaves, they
    /// are gone everywhere: a route the host had offered back to the relay
    /// would keep them announced in a loop that never ends.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_hosting_member_bridges_its_guests_and_the_relay_room() {
        let relay = crate::net::testing::relaying();
        let (_relaying, relay_port) = serving(relay.consume(), relay.clone()).await;
        let host = bridge(relay_port, "h").await;
        let guest_of_host = guest(host.port, "/room", "g");
        let member = guest(relay_port, "/room", "c");
        sees(&guest_of_host, "c").await;
        sees(&guest_of_host, "h").await;
        sees(&member, "g").await;
        sees(&member, "h").await;
        // That the relay has c straight from c, not through the host, was
        // read off the route's hops, which moq-net no longer shows.

        let mut at_relay = relay.consume().announced();
        let mut at_guest = guest_of_host.inbound.consume().announced();
        becomes(&mut at_relay, &camera_path("c"), true).await;
        becomes(&mut at_guest, &camera_path("c"), true).await;
        drop(member);
        becomes(&mut at_relay, &camera_path("c"), false).await;
        becomes(&mut at_guest, &camera_path("c"), false).await;
    }

    /// What the relay is offered by a hosting member: its own camera and its
    /// guests', and **nothing the relay itself sent**. The relay's session
    /// with the host lands in an origin of its own here, so everything in it
    /// is exactly what the host offered; the relay's one route for a member
    /// is then that member's own.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_relay_is_offered_the_host_and_its_guests_and_no_reflection() {
        let relay = crate::net::testing::relaying();
        let (_members, members_port) = serving(relay.consume(), relay.clone()).await;
        let from_host = crate::net::testing::relaying();
        let (_for_host, host_port) = serving(relay.consume(), from_host.clone()).await;
        let member = guest(members_port, "/room", "c");
        let host = bridge(host_port, "h").await;
        let guest_of_host = guest(host.port, "/room", "g");
        // The host has the member, so it could reflect them if it were going to.
        sees(&guest_of_host, "c").await;
        let mut offered_by_host = from_host.consume().announced();
        becomes(&mut offered_by_host, &camera_path("h"), true).await;
        let mut offered_by_host = from_host.consume().announced();
        becomes(&mut offered_by_host, &camera_path("g"), true).await;

        let mut offered = from_host.consume().announced();
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        while let Some(update) = offered.try_next() {
            let path = crate::net::testing::listed(&update).map(|(path, _)| path.to_string());
            assert_ne!(path, Some(camera_path("c")), "the host offered the relay its own member back");
        }
        drop(member);
    }

    /// Weaker than it looks: over this socket, dropping the listener closes its
    /// QUIC connections by itself, so loose session tasks would pass too. Over
    /// iroh the endpoint outlives the server (read in moq-tokio's `Listener`,
    /// not run), and there the sessions' tasks ending is what ends them.
    #[tokio::test(flavor = "multi_thread")]
    async fn sessions_end_with_the_accept_loop() {
        let (accepting, port) = host(None).await;
        let guest = guest(port, "/room", "a");
        let connection = tokio::time::timeout(WITHIN, std::future::IntoFuture::into_future(guest.connection.clone()))
            .await
            .expect("never connected")
            .expect("refused");
        drop(accepting);
        let ended = tokio::time::timeout(WITHIN, connection.closed()).await;
        assert!(ended.is_ok(), "the session outlived the call");
    }

    /// `broadcast`'s video track, written only when asked: each frame 1000
    /// bytes that begin with its number, so a reader can say which it has.
    struct Writer {
        track: moq_net::track::Producer,
        next: u64,
    }

    impl Writer {
        fn new(broadcast: &moq_net::broadcast::Producer) -> Self {
            Self { track: broadcast.create_track(TRACK, crate::net::testing::millis()).unwrap(), next: 0 }
        }

        /// Writes `n` frames 20 ms apart (400 kbps while it lasts), as a camera
        /// paces them, and returns the number of the last. Paced rather than
        /// written at once so that no group is superseded before it is sent.
        async fn write(&mut self, n: u64) -> u64 {
            for _ in 0..n {
                let mut payload = [0u8; 1000];
                payload[..8].copy_from_slice(&self.next.to_le_bytes());
                let frame = moq_net::frame::Frame::new(moq_net::Timestamp::from_millis(self.next * 20).unwrap(), payload.as_slice());
                self.track.write_frame(frame).unwrap();
                self.next += 1;
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
            self.next - 1
        }
    }

    /// What a [`pull`] has read: one more than the highest frame number seen,
    /// zero before any.
    #[derive(Clone, Default)]
    struct Pulled(Arc<std::sync::atomic::AtomicU64>);

    impl Pulled {
        /// Waits until frame `last` has been read.
        async fn reaches(&self, last: u64) {
            tokio::time::timeout(WITHIN, async {
                while self.0.load(std::sync::atomic::Ordering::SeqCst) <= last {
                    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
                }
            })
            .await
            .expect("the puller read the last frame in time");
        }

        fn any(&self) -> bool {
            self.0.load(std::sync::atomic::Ordering::SeqCst) > 0
        }
    }

    /// Reads every group of `path`'s video track as it arrives.
    async fn pull(inbound: &moq_net::origin::Producer, path: String) -> (Abort, Pulled) {
        let consumer = inbound.consume();
        let broadcast = tokio::time::timeout(WITHIN, crate::net::testing::served(&consumer, &path))
            .await
            .expect("announced in time")
            .expect("a broadcast");
        let pulled = Pulled::default();
        let seen = pulled.clone();
        let task = Abort(tokio::spawn(async move {
            let Ok(track) = broadcast.track(TRACK) else { return };
            let Ok(mut subscriber) = track.subscribe(None).await else { return };
            while let Ok(Some(mut group)) = subscriber.recv_group().await {
                while let Ok(Some(frame)) = group.read_frame().await {
                    if let Some(number) = frame.payload.get(..8) {
                        let number = u64::from_le_bytes(number.try_into().unwrap());
                        seen.0.fetch_max(number + 1, std::sync::atomic::Ordering::SeqCst);
                    }
                }
            }
        }));
        (task, pulled)
    }

    /// The host's counters since the last read, as rates over one second
    /// whatever time has passed: so a figure is the bytes counted, and no
    /// scheduling delay in the test moves it.
    fn counted(forwarded: &Forwarded) -> crate::rates::Hosting {
        forwarded.sample(std::time::Duration::from_secs(1), None).expect("serving")
    }

    /// A host behind its door, as the app wires one: one origin for its own
    /// camera and its guests, each guest counted. A guest's media is what it
    /// forwards; its own camera is counted apart.
    ///
    /// Counted by what was written, not by a second of wall time: a stream
    /// paced by sleeps writes fewer frames in a second on a busy machine, which
    /// once read 280 kbps against a floor of 300. Here each side writes fifty
    /// frames of 1000 bytes (400 kbps over a second) between two reads of the
    /// counters, and the second read waits until the puller has the last.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_host_counts_what_it_forwards_apart_from_its_own() {
        let me = "h".repeat(64);
        let hosting = team();
        let shared = crate::net::testing::relaying();
        let own_route = shared.route(camera_path(&me), moq_net::origin::RouteOptions::hidden()).unwrap();
        let own = own_route.broadcast().clone();
        let mut own_writer = Writer::new(&own);
        own_route.announce().unwrap();
        let mut config = moq_tokio::server::Config::default();
        config.listen.bind = Some(moq_tokio::listen::Bind::Addr(([127, 0, 0, 1], 0).into()));
        config.listen.tls.generate = vec!["localhost".to_string()];
        config.publisher = Some(shared.consume());
        config.subscriber = Some(shared);
        let server = config.init().unwrap().bind().await.unwrap();
        let port = server.local_addr().unwrap().port();
        let forwarded = Forwarded::new(me.clone());
        forwarded.set_serving(true);
        let estimates = adapt::Estimates::new(moq_net::bandwidth::Producer::new());
        let (_accepting, _) = accept(
            server,
            Some(hosting.clone()),
            Some(estimates),
            Arc::new(Metrics::default()),
            Some(forwarded.clone()),
            None,
        );

        let a = guest(port, &invited(&hosting), "a");
        let mut a_writer = Writer::new(a._camera.broadcast());
        let b = guest(port, &invited(&hosting), "b");
        sees(&b, "a").await;
        sees(&b, &me).await;

        // Connected, everything announced, both cameras writing, nobody
        // pulling: nothing but control traffic, which is not payload.
        counted(&forwarded);
        tokio::join!(a_writer.write(50), own_writer.write(50));
        let idle = counted(&forwarded);
        assert_eq!(idle, crate::rates::Hosting { forwarded: 0, own: 0, guests: 2, pulling: 0, forwarding: false });

        // b pulls a's video, which we forward, and ours, which is our own.
        // Written until both readers have a frame, then everything already
        // written read, so the next count starts with nothing in flight.
        let (_from_a, a_pulled) = pull(&b.inbound, camera_path("a")).await;
        let (_from_us, own_pulled) = pull(&b.inbound, camera_path(&me)).await;
        tokio::time::timeout(WITHIN, async {
            while !(a_pulled.any() && own_pulled.any()) {
                tokio::join!(a_writer.write(1), own_writer.write(1));
            }
        })
        .await
        .expect("both pulls read a frame in time");
        a_pulled.reaches(a_writer.next - 1).await;
        own_pulled.reaches(own_writer.next - 1).await;
        counted(&forwarded);

        let (a_last, own_last) = tokio::join!(a_writer.write(50), own_writer.write(50));
        a_pulled.reaches(a_last).await;
        own_pulled.reaches(own_last).await;
        let busy = counted(&forwarded);
        assert!((300..=500).contains(&busy.forwarded), "{busy:?}");
        assert!((300..=500).contains(&busy.own), "{busy:?}");
        assert_eq!((busy.guests, busy.pulling), (2, 1), "{busy:?}");
    }
}

/// Calls over our peer-to-peer endpoint, with real sessions on loopback:
/// each endpoint on 127.0.0.1 with no rendezvous, dialled at its bound
/// address, so nothing leaves the machine. The dial goes through
/// moq-tokio's hook and [`connect`], the accepting side through [`serve`]
/// and the accept loop's door, as in the app.
#[cfg(test)]
mod p2p_tests {
    use super::super::p2p::{P2p, Setup};
    use super::*;

    /// Long for loopback; a run that needs it has failed anyway.
    const WITHIN: std::time::Duration = std::time::Duration::from_secs(20);
    const DOOR: &str = "00112233445566778899aabbccddeeff";

    async fn endpoint(port: u16) -> P2p {
        P2p::bind(Setup {
            key: vdr_p2p::Key::Throwaway,
            rendezvous: vdr_p2p::Rendezvous::Local,
            listen: true,
            bind: Some(std::net::SocketAddr::from(([127, 0, 0, 1], port))),
        })
        .await
        .expect("bound on loopback")
    }

    /// A client as the app's, sending its unused QUIC socket from loopback.
    fn config() -> moq_tokio::client::Config {
        let mut config = moq_tokio::client::Config::default();
        config.connect.backoff = backoff();
        config.connect.bind = Some(std::net::SocketAddr::from((std::net::Ipv4Addr::LOCALHOST, 0)));
        config
    }

    /// One shared origin served on `p2p` behind `door`, publishing a camera
    /// as `id`, as a host or a listener does.
    struct Served {
        origin: moq_net::origin::Producer,
        _accepting: Abort,
        _camera: moq_net::origin::Route,
    }

    async fn host(p2p: &P2p, door: Option<door::Hosting>, id: &str) -> Served {
        let origin = crate::net::testing::relaying();
        let (accepting, _) = serve(Serve {
            p2p,
            publisher: origin.consume(),
            subscriber: origin.clone(),
            door,
            estimates: Some(adapt::Estimates::new(moq_net::bandwidth::Producer::new())),
            metrics: Arc::new(Metrics::default()),
            forwarded: None,
            heard: None,
        })
        .await
        .expect("serving");
        let camera = origin.route(camera_path(id), moq_net::origin::RouteOptions::default()).unwrap();
        Served {
            origin,
            _accepting: accepting,
            _camera: camera,
        }
    }

    /// Someone who dialled through [`connect`], publishing a camera as `id`.
    struct Caller {
        inbound: moq_net::origin::Producer,
        ended: tokio::sync::oneshot::Receiver<String>,
        _call: Abort,
        _outbound: moq_net::origin::Producer,
        _camera: moq_net::origin::Route,
    }

    fn call(p2p: &P2p, url: url::Url, id: &str) -> Caller {
        let outbound = crate::net::testing::relaying();
        let camera = outbound.route(camera_path(id), moq_net::origin::RouteOptions::default()).unwrap();
        let inbound = crate::net::testing::relaying();
        let (status, _) = futures_channel::mpsc::unbounded();
        let peer = connect(Connect {
            config: &config(),
            p2p,
            outbound: &outbound,
            inbound: inbound.clone(),
            url,
            label: id.to_string(),
            room: Some("room team".to_string()),
            status,
            keyframe: Arc::default(),
            ways: Some(Arc::default()),
        })
        .expect("a client");
        let (end, ended) = tokio::sync::oneshot::channel();
        let call = Abort(tokio::spawn(async move {
            let _ = end.send(peer.closed.await);
        }));
        Caller {
            inbound,
            ended,
            _call: call,
            _outbound: outbound,
            _camera: camera,
        }
    }

    /// A caller on its own endpoint at `port`, told where `to` is bound.
    async fn caller(port: u16, to: &P2p) -> P2p {
        let p2p = endpoint(port).await;
        for at in to.addrs() {
            p2p.hint(to.id(), at);
        }
        p2p
    }

    async fn sees(origin: &moq_net::origin::Producer, id: &str) {
        let mut announced = origin.consume().announced();
        let wanted = camera_path(id);
        tokio::time::timeout(WITHIN, async {
            while let Some(update) = announced.next().await {
                if crate::net::testing::says(&update, &wanted, true) {
                    return;
                }
            }
            panic!("the announcements ended before {wanted}");
        })
        .await
        .unwrap_or_else(|_| panic!("{wanted} was never announced"));
    }

    fn url(to: &P2p, rest: &str) -> url::Url {
        format!("iroh://{}{rest}", to.id()).parse().unwrap()
    }

    /// `--dial` to a `--listen`: each side sees the other's camera.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_direct_call_carries_both_ways() {
        let listener = endpoint(15511).await;
        let listening = host(&listener, None, "l").await;
        let dialler = caller(15512, &listener).await;
        let started = std::time::Instant::now();
        let dialled = call(&dialler, url(&listener, ""), "d");
        sees(&dialled.inbound, "l").await;
        sees(&listening.origin, "d").await;
        eprintln!("a direct call on loopback: both cameras seen {} ms after the dial", started.elapsed().as_millis());
    }

    /// `--host` with two guests joining with its invite: they see each
    /// other through the host, and the host sees both.
    #[tokio::test(flavor = "multi_thread")]
    async fn invited_guests_see_each_other_through_the_host() {
        let host_p2p = endpoint(15513).await;
        let hosted = host(&host_p2p, Some(door::Hosting::with_door("team".into(), DOOR.into())), "h").await;
        let invite = url(&host_p2p, &format!("/team?door={DOOR}"));
        let (a_p2p, b_p2p) = (caller(15514, &host_p2p).await, caller(15515, &host_p2p).await);
        let a = call(&a_p2p, invite.clone(), "a");
        let b = call(&b_p2p, invite, "b");
        sees(&a.inbound, "b").await;
        sees(&b.inbound, "a").await;
        sees(&a.inbound, "h").await;
        sees(&hosted.origin, "a").await;
        sees(&hosted.origin, "b").await;
    }

    /// A wrong door is turned away at once, with the code, and said as a
    /// refusal: never redialled, never the slow vague failure.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_wrong_door_is_refused_at_once_and_said_so() {
        let host_p2p = endpoint(15516).await;
        let _hosted = host(&host_p2p, Some(door::Hosting::with_door("team".into(), DOOR.into())), "h").await;
        let guest = caller(15517, &host_p2p).await;
        let started = std::time::Instant::now();
        let wrong = call(&guest, url(&host_p2p, &format!("/team?door={}", "f".repeat(32))), "g");
        let ended = tokio::time::timeout(WITHIN, wrong.ended).await.expect("ended in time").expect("an ending");
        let took = started.elapsed();
        eprintln!("a wrong door on loopback: refused after {} ms", took.as_millis());
        assert_eq!(ended, TURNED_AWAY);
        assert!(explain(ended).starts_with("the room refused this link"));
        assert!(took < std::time::Duration::from_secs(3), "{took:?}");
    }

    /// A peer that is up but neither listening for a call nor hosting turns
    /// the dial away at once rather than letting it time out.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_peer_taking_no_calls_fails_the_dial_at_once() {
        let idle = endpoint(15518).await;
        let dialler = caller(15519, &idle).await;
        let started = std::time::Instant::now();
        let refused = call(&dialler, url(&idle, ""), "d");
        let ended = tokio::time::timeout(WITHIN, refused.ended).await.expect("ended in time").expect("an ending");
        let took = started.elapsed();
        eprintln!("a peer taking no calls on loopback: failed after {} ms: {ended}", took.as_millis());
        assert_ne!(ended, TURNED_AWAY);
        assert!(took < std::time::Duration::from_secs(3), "{took:?}");
    }

    /// A peer that is gone fails the dial, at the latest after the idle
    /// timeout, saying nobody answered; the dial is not retried here (the
    /// join retries a first dial, `sessions::first_dial_again`).
    #[tokio::test(flavor = "multi_thread")]
    async fn a_peer_that_is_gone_fails_the_dial() {
        let gone = endpoint(15520).await;
        let dialler = caller(15521, &gone).await;
        gone.close().await;
        drop(gone);
        let gone_id = dialler_target(&dialler);
        let started = std::time::Instant::now();
        let failed = call(&dialler, gone_id, "d");
        let ended = tokio::time::timeout(WITHIN, failed.ended).await.expect("ended in time").expect("an ending");
        eprintln!("a peer that is gone on loopback: failed after {} ms: {ended}", started.elapsed().as_millis());
        assert_ne!(ended, TURNED_AWAY);
    }

    /// The URL of the one peer `p2p` was told about.
    fn dialler_target(p2p: &P2p) -> url::Url {
        let id = p2p.hinted().expect("a hinted peer");
        format!("iroh://{id}").parse().unwrap()
    }
}

#[cfg(test)]
mod encode_tests {
    use super::*;

    #[test]
    fn only_the_encoders_own_failure_demotes_it() {
        let encoder = Err(Stopped::Encoder("encode failed".into()));
        let publish = Err(Stopped::Publish("publish failed".into()));
        assert!(demotes(&encoder, "videotoolbox"));
        assert!(!demotes(&publish, "videotoolbox"), "a publish error is not the encoder's");
        assert!(!demotes(&encoder, SOFTWARE_ENCODER), "software has nowhere to go");
        assert!(!demotes(&Ok(()), "videotoolbox"));
    }

    /// The camera off and on under one producer, as the encode loop keeps
    /// it, with the capture's clock starting again: the track refuses the
    /// restart as it is, and takes it on the published stamps.
    #[tokio::test]
    async fn a_restarted_capture_is_refused_as_it_is_and_taken_rising() {
        let (width, height) = (160, 90);
        let origin = moq_tokio::origin::spawn();
        let broadcast_route = origin.route("restart", moq_net::origin::RouteOptions::hidden()).unwrap();
        let mut broadcast = broadcast_route.broadcast().clone();
        let catalog = moq_mux::catalog::Producer::<()>::new(&mut broadcast, Default::default()).unwrap();
        let mut config = moq_video::encode::Config::new(width, height, framerate());
        config.backend = moq_video::encode::Backend::Software;
        let rendition = config.probe().await.unwrap();
        let reserved = catalog.reserve().with_interval(config.effective_join());
        let track = broadcast.create_track(TRACK, reserved.track_info(VIDEO_PRIORITY)).unwrap();
        let mut producer = moq_video::encode::Publisher::new(track, reserved, rendition).unwrap();
        let mut encoder = moq_video::encode::Encoder::new(&config).unwrap();
        let mut encode = |n: u64, micros: u64| {
            let frame = crate::camera::pattern::frame(width, height, n, std::time::Duration::from_micros(micros));
            let surface = frame.to_i420_surface(1).unwrap();
            let timestamp = moq_net::Timestamp::from_micros(micros).unwrap();
            encoder.cut().unwrap();
            encoder.encode_all(&moq_video::Frame::new(timestamp, surface)).unwrap()
        };

        let mut rising = super::super::stamps::Rising::default();
        for n in 0..5u64 {
            let encoded = encode(n, rising.stamp(1_000_000 + n * 33_333));
            producer.publish_all(&encoded).unwrap();
        }
        // The capture's clock starts again near zero.
        let refused = producer.publish_all(&encode(5, 0)).unwrap_err();
        assert_eq!(super::super::stamps::refusal(&refused), Some(super::super::stamps::Refusal::Rewind));
        for n in 0..5u64 {
            let encoded = encode(10 + n, rising.stamp(n * 33_333));
            producer.publish_all(&encoded).unwrap_or_else(|error| panic!("frame {n} after the restart: {error:#}"));
        }
    }
}

#[cfg(test)]
mod said_tests {
    use super::*;

    /// The same document said twice is two groups, each read whole by the
    /// reader every build uses.
    #[tokio::test]
    async fn an_unchanged_presence_is_written_again() {
        let origin = moq_tokio::origin::spawn();
        let control_route = origin.route(control_path("someone"), moq_net::origin::RouteOptions::hidden()).unwrap();
        let control = control_route.broadcast().clone();
        let presence = std::sync::Mutex::new(Said::new(control.create_track(PRESENCE, None).unwrap()));
        control_route.announce().unwrap();
        let said = Presence {
            name: Some("Someone".into()),
            ..Presence::default()
        };
        say(&presence, said.clone());
        let broadcast = origin.consume().request(control_path("someone").as_str(), None).await.unwrap();
        let mut reading = subscribe_presence(&broadcast).await.unwrap();
        let wait = std::time::Duration::from_secs(2);
        let first = tokio::time::timeout(wait, reading.next()).await.expect("the first document");
        assert_eq!(first.unwrap().map(|timed| timed.value), Some(said.clone()));
        say(&presence, said.clone());
        let again = tokio::time::timeout(wait, reading.next()).await.expect("said again, unchanged");
        assert_eq!(again.unwrap().map(|timed| timed.value), Some(said));
    }

    /// Our routes: nothing written while nobody is subscribed, written on
    /// the used edge and on a change, and quiet again once they go.
    #[tokio::test]
    async fn the_routes_writer_is_quiet_while_nobody_reads() {
        let origin = moq_tokio::origin::spawn();
        let control_route = origin.route(control_path("someone"), moq_net::origin::RouteOptions::hidden()).unwrap();
        let control = control_route.broadcast().clone();
        let track = control.create_track(ROUTES, None).unwrap();
        let watch = track.clone();
        control_route.announce().unwrap();
        let local = Arc::new(PeerStats::default());
        let first: Arc<[u8]> = Arc::from(&br#"{"v":1}"#[..]);
        local.set_routes_out(Some(first.clone()));
        let _writer = Abort(tokio::spawn(publish_routes(track, local.clone())));
        let wait = std::time::Duration::from_secs(2);

        tokio::time::sleep(ROUTES_TICK * 3).await;
        assert_eq!(watch.largest(), None, "nothing written while unused");
        assert!(!local.routes_wanted());

        let broadcast = origin.consume().request(control_path("someone").as_str(), None).await.unwrap();
        let subscriber = broadcast.track(ROUTES).unwrap().subscribe(moq_net::track::Subscription::default()).await.unwrap();
        let mut reader = subscriber.ordered();
        {
            let mut group = tokio::time::timeout(wait, reader.next_group()).await.expect("written on the used edge").unwrap().unwrap();
            assert_eq!(&group.read_frame().await.unwrap().unwrap().payload[..], &first[..]);
        }
        assert!(local.routes_wanted());

        let changed: Arc<[u8]> = Arc::from(&br#"{"v":1,"n":1}"#[..]);
        local.set_routes_out(Some(changed.clone()));
        {
            let mut group = tokio::time::timeout(wait, reader.next_group()).await.expect("a change goes at once").unwrap().unwrap();
            assert_eq!(&group.read_frame().await.unwrap().unwrap().payload[..], &changed[..]);
        }

        drop((reader, broadcast));
        tokio::time::sleep(ROUTES_TICK * 2).await;
        assert!(!local.routes_wanted());
        assert_eq!(local.routes_out(), None, "the last document is let go while our map is closed");
        let after = watch.largest();
        local.set_routes_out(Some(first));
        tokio::time::sleep(ROUTES_TICK * 4).await;
        assert_eq!(watch.largest(), after, "quiet again");
    }

    /// Routes are worked out only while someone wants them, and say every
    /// peer we hear.
    #[test]
    fn routes_are_worked_out_only_while_wanted() {
        let (b, c) = ("b".repeat(64), "c".repeat(64));
        let people: std::collections::HashMap<String, Arc<PeerStats>> =
            [b.clone(), c.clone()].into_iter().map(|id| (id, Arc::new(PeerStats::default()))).collect();
        for stats in people.values() {
            stats.set_heard();
        }
        // Both came in on our session to the relay: b's camera, and c's
        // presence, c having no camera.
        let ways = Arc::new(arrival::Ways::default());
        let node = moq_net::NodeId::random();
        let _relay = ways.enter(node, super::super::backup::Way::Main);
        let came_in = std::collections::HashMap::from([
            ((b.clone(), super::super::grace::Strand::Camera), Some(node.get())),
            ((c.clone(), super::super::grace::Strand::Presence), Some(node.get())),
        ]);
        let routing = Routing { ways: ways.clone(), far: None };
        let local = PeerStats::default();
        let me = "a".repeat(64);
        let mut said = std::collections::HashMap::new();
        note_routes(&came_in, &people, &mut said, &routing, true, &local, &me);
        assert_eq!(local.routes_out(), None);
        assert_eq!(said.len(), 2, "arrivals are read either way");
        assert!(said.values().all(|arrival| *arrival == arrival::Arrival::Relay { from: None }), "{said:?}");
        local.set_map_open(true);
        note_routes(&came_in, &people, &mut said, &routing, true, &local, &me);
        let document = local.routes_out().expect("worked out while the map is open");
        let reported = super::super::web::read_routes(&document, &me).unwrap();
        assert_eq!(reported.default, Some(super::super::web::LastHop::Venue));
        assert!(reported.except.is_empty());
        // A backup by its tag, and someone whose session we no longer hold
        // is not received, until their route moves.
        let tag = "relay:0a1b2c3d";
        let backup = moq_net::NodeId::random();
        let _backup = ways.enter(backup, super::super::backup::Way::Backup(tag.to_string()));
        let came_in = std::collections::HashMap::from([
            ((b.clone(), super::super::grace::Strand::Camera), Some(backup.get())),
            ((c.clone(), super::super::grace::Strand::Presence), Some(moq_net::NodeId::random().get())),
        ]);
        note_routes(&came_in, &people, &mut said, &routing, true, &local, &me);
        // c's reading is taken back rather than left saying the relay.
        assert_eq!(said.get(&b), Some(&arrival::Arrival::Backup { tag: tag.to_string(), from: None }), "{said:?}");
        assert_eq!(said.get(&c), None);
        assert_eq!(people[&c].arrival(), None);
        let reported = super::super::web::read_routes(&local.routes_out().unwrap(), &me).unwrap();
        let ways_in: Vec<Option<super::super::web::LastHop>> = [&b, &c]
            .iter()
            .map(|id| reported.except.get(&id[..8]).cloned().unwrap_or_else(|| reported.default.clone()))
            .collect();
        assert_eq!(ways_in, [Some(super::super::web::LastHop::Backup(tag.to_string())), None]);
        local.set_map_open(false);
        note_routes(&came_in, &people, &mut said, &routing, true, &local, &me);
        assert_eq!(local.routes_out(), None);
    }
}

#[cfg(test)]
mod grace_tests {
    //! The attendance loop across another stream at someone's path (their
    //! app restarted, a share published again): never shown as a leave,
    //! with one set of readers on the stream serving the path; across a
    //! withdrawal and the same announcement within the grace, which is no
    //! leave either; and a withdrawal that does not come back, which is.
    use super::*;
    use super::super::grace::GRACE;
    use std::time::{Duration, Instant};

    /// The attendance loop over `origin`, as the call runs it, with what it
    /// tells the tiles and the call.
    struct Watching {
        events: futures_channel::mpsc::UnboundedReceiver<ParticipantEvent>,
        hangups: futures_channel::mpsc::UnboundedReceiver<String>,
        local: Arc<PeerStats>,
        _attending: Abort,
    }

    fn watching(origin: &moq_net::origin::Producer, in_room: bool) -> Watching {
        let (participants, events) = futures_channel::mpsc::unbounded();
        let (hangup, hangups) = futures_channel::mpsc::unbounded();
        let local = Arc::new(PeerStats::default());
        let reports = Reports {
            status: futures_channel::mpsc::unbounded().0,
            participants,
            hangup,
            metrics: Arc::new(Metrics::default()),
            in_room,
            rooms: audio::Rooms {
                local: local.clone(),
                controls: Arc::default(),
            },
            news: None,
            routing: Routing {
                ways: Arc::default(),
                far: None,
            },
        };
        let attending = Abort(tokio::spawn(attend(origin.consume(), "me".to_string(), reports, None)));
        Watching {
            events,
            hangups,
            local,
            _attending: attending,
        }
    }

    /// What the tiles were told, in short.
    #[derive(Debug, PartialEq)]
    enum Told {
        Joined(Feed),
        Left(Feed),
    }

    impl Watching {
        /// Everything told within `over`.
        async fn told(&mut self, over: Duration) -> Vec<Told> {
            let mut told = Vec::new();
            let until = tokio::time::Instant::now() + over;
            while let Ok(Some(event)) = tokio::time::timeout_at(until, self.events.next()).await {
                match event {
                    ParticipantEvent::Joined { feed, .. } => told.push(Told::Joined(feed)),
                    ParticipantEvent::Left { feed, .. } => told.push(Told::Left(feed)),
                    ParticipantEvent::Cleared => {}
                }
            }
            told
        }

        /// Waits for the next thing told, and when it came.
        async fn next(&mut self, within: Duration) -> (Told, Instant) {
            let event = tokio::time::timeout(within, self.events.next()).await.expect("nothing told in time").expect("told");
            let told = match event {
                ParticipantEvent::Joined { feed, .. } => Told::Joined(feed),
                ParticipantEvent::Left { feed, .. } => Told::Left(feed),
                ParticipantEvent::Cleared => panic!("cleared"),
            };
            (told, Instant::now())
        }

        fn hung_up(&mut self) -> bool {
            self.hangups.try_recv().is_ok()
        }
    }

    /// A broadcast at `path` with a catalog, announced, as a camera or a
    /// share is before it has video.
    fn offered(origin: &moq_net::origin::Producer, path: &str) -> (moq_net::broadcast::Producer, super::super::fresh::Catalog, moq_net::origin::Route) {
        offered_at(origin, path, 0)
    }

    /// The same at `cost`: a cheaper stream takes the path from a dearer one
    /// still there, as a newer one does from a copy left behind.
    fn offered_at(origin: &moq_net::origin::Producer, path: &str, cost: u64) -> (moq_net::broadcast::Producer, super::super::fresh::Catalog, moq_net::origin::Route) {
        let route = origin.route(path, moq_net::origin::RouteOptions::hidden().with_cost(cost)).unwrap();
        let mut broadcast = route.broadcast().clone();
        let catalog = super::super::fresh::catalog(&mut broadcast).unwrap();
        route.announce().unwrap();
        (broadcast, catalog, route)
    }

    /// Waits for `broadcast` to be read, or no longer read.
    async fn read(broadcast: &moq_net::broadcast::Producer, used: bool, what: &str) {
        let demand = broadcast.demand();
        let deadline = Instant::now() + Duration::from_secs(3);
        while demand.wanted() != used {
            assert!(Instant::now() < deadline, "{what}");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    /// Someone's broadcast published again at the same path while the old
    /// one is still there, twice: what the call's readers see when someone
    /// restarts their app before the relay has let their old session go, or
    /// publishes a share again. The path stays listed, so the attendance loop
    /// sees nothing; the readers follow the stream that serves it. No leave,
    /// no second tile, and the old streams are no longer read.
    async fn another_stream_twice(path: &str, feed: Feed) {
        let origin = moq_tokio::origin::spawn();
        let mut w = watching(&origin, true);
        let first = offered_at(&origin, path, 20);
        assert_eq!(w.next(Duration::from_secs(2)).await.0, Told::Joined(feed));
        read(&first.0, true, "the first broadcast was never read").await;
        let mut seen = origin.consume().announced();
        let event = tokio::time::timeout(Duration::from_secs(1), seen.next()).await.unwrap().unwrap();
        assert_eq!(crate::net::testing::listed(&event).map(|(_, present)| present), Some(true));

        let second = offered_at(&origin, path, 10);
        let third = offered_at(&origin, path, 0);
        read(&third.0, true, "the newest stream was never read").await;
        read(&first.0, false, "the first stream was still read after two others took the path").await;
        read(&second.0, false, "the second stream was still read after the next took the path").await;
        assert_eq!(w.told(GRACE + Duration::from_millis(500)).await, Vec::new(), "another stream was shown");
        let mut withdrawn = 0;
        while let Ok(Some(update)) = tokio::time::timeout(Duration::from_millis(100), seen.next()).await {
            withdrawn += usize::from(crate::net::testing::listed(&update).is_some_and(|(_, present)| !present));
        }
        assert_eq!(withdrawn, 0, "the path was withdrawn");
        read(&third.0, true, "the newest stream lost its readers").await;
        assert!(!first.0.demand().wanted() && !second.0.demand().wanted(), "an old stream is read again");

        // The newest goes, and the next one there serves again: followed too.
        drop(third);
        read(&second.0, true, "the stream left serving the path was never read").await;
        assert_eq!(w.told(GRACE + Duration::from_millis(500)).await, Vec::new(), "a stream going was shown");
    }

    #[tokio::test]
    async fn another_stream_of_a_camera_is_no_leave_and_one_reader() {
        another_stream_twice(&camera_path("them"), Feed::Camera).await;
    }

    /// A share stopped and started again at once, or a source switched,
    /// publishes the screen again at the same path: the others keep its
    /// tile.
    #[tokio::test]
    async fn a_share_published_again_is_no_leave_and_one_reader() {
        another_stream_twice(&screen_path("them"), Feed::Screen).await;
    }

    /// The same withdrawal with nothing announced after it is a leave, once
    /// its grace has run out, and not before.
    #[tokio::test]
    async fn a_withdrawal_that_does_not_come_back_is_a_leave_after_the_grace() {
        let origin = moq_tokio::origin::spawn();
        let mut w = watching(&origin, true);
        let camera = offered(&origin, &camera_path("them"));
        assert_eq!(w.next(Duration::from_secs(2)).await.0, Told::Joined(Feed::Camera));
        let withdrawn = Instant::now();
        drop(camera);
        let (told, at) = w.next(GRACE + Duration::from_secs(1)).await;
        assert_eq!(told, Told::Left(Feed::Camera));
        let took = at - withdrawn;
        assert!(took >= GRACE - Duration::from_millis(50), "left after only {took:?}");
        eprintln!("a real leave shown after {took:?}");
    }

    /// Someone who withdraws and is back within the grace, as a quick leave
    /// and rejoin with the same key is, keeps their tile.
    #[tokio::test]
    async fn back_within_the_grace_keeps_the_tile() {
        let origin = moq_tokio::origin::spawn();
        let mut w = watching(&origin, true);
        let camera = offered(&origin, &camera_path("them"));
        assert_eq!(w.next(Duration::from_secs(2)).await.0, Told::Joined(Feed::Camera));
        drop(camera);
        tokio::time::sleep(Duration::from_millis(500)).await;
        let again = offered(&origin, &camera_path("them"));
        read(&again.0, true, "the new broadcast was never read").await;
        assert_eq!(w.told(GRACE + Duration::from_millis(500)).await, Vec::new());
    }

    /// Someone's presence, saying `state`.
    fn present(origin: &moq_net::origin::Producer, id: &str) -> (moq_net::origin::Route, std::sync::Mutex<Said>) {
        present_at(origin, id, 0)
    }

    /// The same at `cost`, as [`offered_at`].
    fn present_at(origin: &moq_net::origin::Producer, id: &str, cost: u64) -> (moq_net::origin::Route, std::sync::Mutex<Said>) {
        let control = origin.route(control_path(id), moq_net::origin::RouteOptions::hidden().with_cost(cost)).unwrap();
        let presence = std::sync::Mutex::new(Said::new(control.broadcast().create_track(PRESENCE, None).unwrap()));
        say(&presence, Presence::default());
        control.announce().unwrap();
        (control, presence)
    }

    /// A goodbye said in presence makes their withdrawals leaves at once.
    #[tokio::test]
    async fn after_a_goodbye_a_withdrawal_is_a_leave_at_once() {
        let origin = moq_tokio::origin::spawn();
        let mut w = watching(&origin, true);
        let (control, presence) = present(&origin, "them");
        read(control.broadcast(), true, "their presence was never read").await;
        let camera = offered(&origin, &camera_path("them"));
        assert_eq!(w.next(Duration::from_secs(2)).await.0, Told::Joined(Feed::Camera));
        say(
            &presence,
            Presence {
                state: State::Leaving,
                ..Presence::default()
            },
        );
        tokio::time::sleep(Duration::from_millis(200)).await;
        let withdrawn = Instant::now();
        drop(camera);
        let (told, at) = w.next(Duration::from_secs(1)).await;
        assert_eq!(told, Told::Left(Feed::Camera));
        assert!(at - withdrawn < Duration::from_millis(500), "a goodbye still waited {:?}", at - withdrawn);
    }

    /// A share whose sharer says they stopped comes down at the next look,
    /// not after the grace.
    #[tokio::test]
    async fn a_share_said_to_be_over_comes_down_without_the_grace() {
        let origin = moq_tokio::origin::spawn();
        let mut w = watching(&origin, true);
        let (control, presence) = present(&origin, "them");
        say(
            &presence,
            Presence {
                sharing: true,
                ..Presence::default()
            },
        );
        read(control.broadcast(), true, "their presence was never read").await;
        let screen = offered(&origin, &screen_path("them"));
        assert_eq!(w.next(Duration::from_secs(2)).await.0, Told::Joined(Feed::Screen));
        say(&presence, Presence::default());
        tokio::time::sleep(Duration::from_millis(200)).await;
        let stopped = Instant::now();
        drop(screen);
        let (told, at) = w.next(Duration::from_secs(2)).await;
        assert_eq!(told, Told::Left(Feed::Screen));
        // At once, or at the next once-a-second look when presence came late.
        assert!(at - stopped < Duration::from_millis(1200), "the share stayed up {:?}", at - stopped);
    }

    /// A call that is not a room ends when the other side goes, but not
    /// when their presence comes as another stream (their app restarted):
    /// only once a withdrawal's grace runs out.
    #[tokio::test]
    async fn a_direct_call_survives_another_stream_and_ends_on_a_leave() {
        let origin = moq_tokio::origin::spawn();
        let mut w = watching(&origin, false);
        let (first, _said) = present_at(&origin, "them", 10);
        read(first.broadcast(), true, "their presence was never read").await;
        let (second, _said_again) = present_at(&origin, "them", 0);
        read(second.broadcast(), true, "the new presence was never read").await;
        read(first.broadcast(), false, "the old presence was still read").await;
        tokio::time::sleep(GRACE + Duration::from_millis(500)).await;
        assert!(!w.hung_up(), "another stream hung the call up");

        let withdrawn = Instant::now();
        drop(first);
        drop(second);
        let deadline = withdrawn + GRACE + Duration::from_secs(1);
        while !w.hung_up() {
            assert!(Instant::now() < deadline, "a leave never ended the call");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(withdrawn.elapsed() >= GRACE - Duration::from_millis(50));
    }

    /// An invite heard before their presence came as another stream stands
    /// after it, each time the path goes to a new stream and back.
    #[tokio::test(flavor = "multi_thread")]
    async fn an_invite_survives_another_stream_of_its_presence() {
        let origin = moq_tokio::origin::spawn();
        let w = watching(&origin, true);
        let inviting = Presence {
            room: Some("side".to_string()),
            requests: vec![Request {
                to: "me".to_string(),
                kind: Ask::Invite,
                nonce: 1,
            }],
            ..Presence::default()
        };
        let (first, said) = present_at(&origin, "them", 10);
        say(&said, inviting.clone());
        let invited = |w: &Watching| w.local.invites().contains_key("them");
        let deadline = Instant::now() + Duration::from_secs(3);
        while !invited(&w) {
            assert!(Instant::now() < deadline, "the invite never arrived");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        for _ in 0..5 {
            let (again, said_again) = present_at(&origin, "them", 0);
            say(&said_again, inviting.clone());
            read(again.broadcast(), true, "the new presence was never read").await;
            read(first.broadcast(), false, "the old presence was still read").await;
            tokio::time::sleep(Duration::from_millis(300)).await;
            assert!(invited(&w), "another stream dropped the invite");
            drop(again);
            drop(said_again);
            read(first.broadcast(), true, "the presence left serving the path was never read again").await;
            tokio::time::sleep(Duration::from_millis(300)).await;
            assert!(invited(&w), "going back to the first stream dropped the invite");
        }
        drop(first);
    }

    /// After a goodbye, another stream of their camera does not undo it:
    /// the last withdrawal is still a leave at once. And once nothing of
    /// theirs is left, the goodbye is forgotten, so a return with the same
    /// key is graced like anyone's.
    #[tokio::test]
    async fn a_goodbye_outlasts_another_stream_and_is_forgotten_once_they_are_gone() {
        let origin = moq_tokio::origin::spawn();
        let mut w = watching(&origin, true);
        let (control, presence) = present(&origin, "them");
        read(control.broadcast(), true, "their presence was never read").await;
        let camera = offered_at(&origin, &camera_path("them"), 10);
        assert_eq!(w.next(Duration::from_secs(2)).await.0, Told::Joined(Feed::Camera));
        say(
            &presence,
            Presence {
                state: State::Leaving,
                ..Presence::default()
            },
        );
        tokio::time::sleep(Duration::from_millis(200)).await;
        let again = offered_at(&origin, &camera_path("them"), 0);
        read(&again.0, true, "the new camera stream was never read").await;
        let _ = w.told(Duration::from_millis(200)).await;
        let withdrawn = Instant::now();
        drop(camera);
        drop(again);
        let (told, at) = w.next(Duration::from_secs(1)).await;
        assert_eq!(told, Told::Left(Feed::Camera));
        assert!(at - withdrawn < Duration::from_millis(500), "the last withdrawal waited {:?}", at - withdrawn);
        drop(control);
        drop(presence);
        tokio::time::sleep(Duration::from_millis(300)).await;

        // Back with the same key: graced again.
        let (_control, _presence) = present(&origin, "them");
        let camera = offered(&origin, &camera_path("them"));
        assert_eq!(w.next(Duration::from_secs(2)).await.0, Told::Joined(Feed::Camera));
        let withdrawn = Instant::now();
        drop(camera);
        let (told, at) = w.next(GRACE + Duration::from_secs(1)).await;
        assert_eq!(told, Told::Left(Feed::Camera));
        assert!(at - withdrawn >= GRACE - Duration::from_millis(50), "a goodbye was remembered past their leave");
    }

    /// With the map open, another stream of someone's control broadcast
    /// (their app restarted before the old session was let go) has its
    /// routes read at once, and the old stream's are let go; and once the
    /// new stream goes, the one left serving the path is read again. The
    /// path stays listed throughout, so only the reader's own following
    /// can see it.
    #[tokio::test]
    async fn another_stream_of_their_presence_has_its_routes_read() {
        let origin = moq_tokio::origin::spawn();
        let w = watching(&origin, true);
        w.local.set_map_open(true);
        let routed = |origin: &moq_net::origin::Producer, cost: u64| {
            let (control, said) = present_at(origin, "them", cost);
            let routes = control.broadcast().create_track(ROUTES, None).unwrap();
            (control, said, routes)
        };
        let first = routed(&origin, 10);
        read(first.0.broadcast(), true, "their presence was never read").await;
        // The routes reader starts at the next once-a-second look.
        let deadline = Instant::now() + Duration::from_secs(3);
        while !first.2.demand().wanted() {
            assert!(Instant::now() < deadline, "their routes were never read");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        // Cheaper, so it serves the path.
        let again = routed(&origin, 0);
        let deadline = Instant::now() + Duration::from_secs(3);
        while first.2.demand().wanted() || !again.2.demand().wanted() {
            assert!(Instant::now() < deadline, "their routes were still read from the old stream ({}) or never from the new ({})", first.2.demand().wanted(), again.2.demand().wanted());
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        drop(again);
        let deadline = Instant::now() + Duration::from_secs(3);
        while !first.2.demand().wanted() {
            assert!(Instant::now() < deadline, "the stream left serving the path never had its routes read again");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }
}

#[cfg(test)]
mod stats_line_tests {
    use super::{PeerStats, Seen, arrival::{Arrival, Sending}, peer_line};
    use crate::net::quality::Quality;
    use std::collections::BTreeMap;

    fn id(c: char) -> String {
        c.to_string().repeat(64)
    }

    /// The analysis that reads `--stats` tells "no view yet" and "report
    /// off" from a judged quality by the `null`, so neither may be printed
    /// as a word.
    #[test]
    fn a_peer_line_carries_our_view_and_its_node_or_null() {
        let (b, c) = (id('b'), id('c'));
        let mut ours = BTreeMap::new();
        ours.insert(b.clone(), Seen { q: Quality::Held, ..Seen::default() });

        let through_relay = PeerStats::default();
        through_relay.set_arrival(Some(Arrival::Relay { from: None }));
        let line = peer_line(1.0, "me", &b, &through_relay, Some(&ours));
        assert_eq!(line["q"], "held");
        assert_eq!(line["node"], "relay");
        // The fields that were there before are still there.
        assert!(line.get("video_late_ms").is_some() && line.get("audio_discarded_ms").is_some(), "{line}");

        // Read through a backup: credited to the backup, by its tag. What
        // the sender says about where they send plays no part.
        let on_backup = PeerStats::default();
        on_backup.set_arrival(Some(Arrival::Backup { tag: "relay:0123abcd".into(), from: None }));
        assert_eq!(peer_line(1.0, "me", &b, &on_backup, Some(&ours))["node"], "relay:0123abcd");
        let said_backup = PeerStats::default();
        said_backup.set_arrival(Some(Arrival::Relay { from: None }));
        said_backup.set_sending(Some(Sending::Backup("relay:0123abcd".into())));
        assert_eq!(peer_line(1.0, "me", &b, &said_backup, Some(&ours))["node"], "relay");

        let through_host = PeerStats::default();
        through_host.set_arrival(Some(Arrival::Host { id: id('h'), from: None }));
        assert_eq!(peer_line(1.0, "me", &b, &through_host, Some(&ours))["node"], id('h').as_str());

        // Nobody between us is no node; an unread route is unknown.
        let direct = PeerStats::default();
        direct.set_arrival(Some(Arrival::Direct));
        assert!(peer_line(1.0, "me", &b, &direct, Some(&ours))["node"].is_null());
        let unread = PeerStats::default();
        let line = peer_line(1.0, "me", &c, &unread, Some(&ours));
        assert!(line["node"].is_null(), "{line}");
        // No entry for them yet.
        assert!(line["q"].is_null(), "{line}");
        // The report switched off: our view is not shown.
        assert!(peer_line(1.0, "me", &b, &through_relay, None)["q"].is_null());

        // An entry with nothing yet to judge by says so as a word.
        ours.insert(c.clone(), Seen::default());
        assert_eq!(peer_line(1.0, "me", &c, &unread, Some(&ours))["q"], "unknown");
    }
}
