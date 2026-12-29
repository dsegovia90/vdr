//! What moq-net 0.22 does when one broadcast can arrive by more than one way.
//!
//! Test-only. A join holds several sessions at once (the relay, its backups,
//! the room's hosts), offers our media through a gate per session, and lets
//! the library choose which way each viewer's copy comes in. Everything that
//! design rests on is the library's behaviour rather than ours: what a reader
//! sees when the way changes, how routes are ranked, how a price change
//! travels, what a host's origin passes on, and what demand looks like. Each
//! test pins one such fact, so a bump that changes it fails here rather than
//! in a call.
//!
//! Real sessions over QUIC on the loopback address, through moq-tokio's own
//! client and server, negotiating moq-lite-07 as every path of ours does. A
//! relay is what a host also is: one proxying origin handed to every session
//! it accepts, as publisher and subscriber. A gate is what a join gives each
//! session: an origin of its own with a claim on our path, answered from the
//! outbound origin the camera publishes into. A viewer reads through a
//! proxying inbound origin with a session to each relay, as a member does.
//!
//! Which session carries the stream is read from what each gate's session
//! uploads, because that is the cost we care about and the one thing a
//! route's metadata cannot show: a frame every 20 ms of 1000 bytes is about
//! 50 kB/s, and a session carrying nothing sends almost nothing.

use std::net::{Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use moq_net::origin::{self, Claim, Link, Priority, RouteKind, RouteOptions};
use moq_net::Identity;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

use super::testing::{listed, millis, relaying};

const PATH: &str = "alice/camera";
const TRACK: &str = "video";
const FRAME: usize = 1000;
/// A session carrying the stream sends at least this...
const CARRYING: u64 = 25_000;
/// ...and one that carries nothing, under this (keep-alives, announcements,
/// acknowledgements; measured at under 100 B/s).
const IDLE: u64 = 8_000;

/// Long enough for anything on loopback, short enough that a hang fails fast.
const PATIENCE: Duration = Duration::from_secs(5);

/// How long to watch for something that should not happen.
const QUIET: Duration = Duration::from_millis(800);

/// The longest a reader may wait between two frames across a change of
/// route that is meant to be invisible: frames come every 20 ms, and the
/// switches measured here left gaps of about 30 ms.
const SEAMLESS: Duration = Duration::from_millis(300);

/// Aborts its task when dropped, so a test that fails leaves nothing behind.
struct Task(JoinHandle<()>);

impl Drop for Task {
    fn drop(&mut self) {
        self.0.abort();
    }
}

fn crypto() {
    // Both rustls backends are in the tree, so it will not pick one itself;
    // main does the same for the app.
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
}

fn on_loopback(port: u16) -> SocketAddr {
    SocketAddr::from((Ipv4Addr::LOCALHOST, port))
}

/// One shared origin behind a listener on the loopback address: a relay, or
/// a host.
struct Relay {
    origin: origin::Producer,
    port: u16,
    sessions: Arc<Mutex<Vec<moq_net::Session>>>,
    _accepting: Task,
}

impl Relay {
    /// Proxying, as a relay's origin is and a host's must be.
    async fn start() -> Relay {
        Relay::sharing(relaying()).await
    }

    async fn sharing(origin: origin::Producer) -> Relay {
        crypto();
        let mut config = moq_tokio::server::Config::default();
        config.listen.bind = Some(moq_tokio::listen::Bind::Addr(on_loopback(0)));
        config.listen.tls.generate = vec!["localhost".to_string()];
        config.publisher = Some(origin.consume());
        config.subscriber = Some(origin.clone());
        let mut server = config.init().expect("server config").bind().await.expect("bind");
        let port = server.local_addr().expect("bound address").port();
        let sessions = Arc::new(Mutex::new(Vec::new()));
        let kept = sessions.clone();
        let accepting = tokio::spawn(async move {
            while let Ok(request) = server.accept().await {
                let kept = kept.clone();
                tokio::spawn(async move {
                    if let Ok(session) = request.ok().await {
                        kept.lock().unwrap().push(session);
                    }
                });
            }
        });
        Relay {
            origin,
            port,
            sessions,
            _accepting: Task(accepting),
        }
    }

    fn url(&self) -> url::Url {
        at(self.port)
    }

    /// Ends every session at once, as a relay that dies does, and stops
    /// accepting. The close is given a moment to reach the wire before the
    /// endpoint goes, so peers learn of it now and not at their idle timeout.
    async fn stop(self) {
        for session in self.sessions.lock().unwrap().iter() {
            session.abort(moq_net::Error::Stream(moq_net::StreamError::Cancel));
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    /// Tells every session it holds to go elsewhere, with no address and no
    /// deadline, as a relay that starts to drain does, closing none.
    fn goaway(&self) {
        for session in self.sessions.lock().unwrap().iter() {
            session.goaway(moq_net::goaway::Goaway::new()).expect("a first goaway");
        }
    }

    fn sessions(&self) -> usize {
        self.sessions.lock().unwrap().len()
    }
}

pub(in crate::net) fn at(port: u16) -> url::Url {
    format!("moqt://localhost:{port}").parse().unwrap()
}

/// A client as the app builds one, minus iroh, sending from the loopback
/// address as the servers listen on it: left to its default it binds a
/// dual-stack port, which macOS may number like another test's server, and
/// that server then takes this client's answers (see `sessions`' tests).
fn client_config() -> moq_tokio::client::Config {
    crypto();
    let mut config = moq_tokio::client::Config::default();
    config.connect.bind = Some(on_loopback(0));
    config.connect.tls.insecure = Some(true);
    config.connect.backoff.timeout = Some(PATIENCE.into());
    config
}

pub(in crate::net) fn client() -> moq_tokio::Client {
    client_config().init().expect("client config")
}

pub(in crate::net) async fn established(connecting: moq_tokio::Connecting) -> moq_tokio::Connection {
    tokio::time::timeout(PATIENCE, connecting)
        .await
        .expect("connected in time")
        .expect("connected")
}

/// Our camera: a route on the outbound origin, a frame every 20 ms carrying
/// its own number.
struct Camera {
    outbound: origin::Producer,
    route: origin::Route,
    _writing: Task,
}

fn camera() -> Camera {
    let outbound = moq_tokio::origin::spawn();
    let route = outbound.route(PATH, RouteOptions::hidden()).unwrap();
    let mut track = route.broadcast().create_track(TRACK, millis()).unwrap();
    route.announce().unwrap();
    let writing = tokio::spawn(async move {
        for n in 0u64.. {
            let mut payload = n.to_be_bytes().to_vec();
            payload.resize(FRAME, 0);
            let frame = moq_net::frame::Frame::new(moq_net::Timestamp::from_millis(n * 20).unwrap(), payload);
            if track.write_frame(frame).is_err() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    });
    Camera {
        outbound,
        route,
        _writing: Task(writing),
    }
}

/// What a join gives one session: an origin of its own with a claim on our
/// path, answered from the outbound origin. Dropping it withdraws the claim.
struct Gate {
    origin: origin::Producer,
    claim: Arc<Claim>,
    _serving: Task,
}

impl Gate {
    fn offer(camera: &Camera, options: RouteOptions) -> Gate {
        let origin = moq_tokio::origin::spawn();
        let claim = Arc::new(origin.claim(PATH, options).unwrap());
        let handler = claim.clone();
        let source = camera.outbound.consume();
        let serving = tokio::spawn(async move {
            while let Some(request) = handler.requested().await {
                match source.request(PATH, None).await {
                    Ok(broadcast) => request.serve(broadcast),
                    Err(error) => request.reject(error),
                }
            }
        });
        Gate {
            origin,
            claim,
            _serving: Task(serving),
        }
    }

    async fn dial(&self, relay: &Relay) -> moq_tokio::Connection {
        established(client().with_publisher(&self.origin).connect(relay.url())).await
    }
}

/// One identity given to every gate of a run, so the gates are one stream.
fn shared(identity: &Identity) -> RouteOptions {
    RouteOptions::default().with_identity(identity.clone(), 0)
}

/// What a reader of the path saw, in order.
#[derive(Debug)]
enum Seen {
    /// `follow` handed out another broadcast.
    Broadcast,
    /// A frame arrived.
    Frame,
    /// `follow` said the path went offline.
    Offline,
}

/// Reads the path as a viewer would: `follow`, and the video of each
/// broadcast it yields, for as long as it lasts.
struct Reader {
    seen: mpsc::UnboundedReceiver<(Instant, Seen)>,
    log: Vec<(Instant, Seen)>,
    _following: Task,
}

impl Reader {
    /// Drops what it read of a broadcast once `follow` hands out the next,
    /// as the follow docs ask.
    fn follow(origin: &origin::Producer) -> Reader {
        Reader::start(origin, false)
    }

    /// Keeps reading every broadcast `follow` hands out until it ends.
    fn hoarding(origin: &origin::Producer) -> Reader {
        Reader::start(origin, true)
    }

    fn start(origin: &origin::Producer, keep: bool) -> Reader {
        let consumer = origin.consume();
        let (tx, seen) = mpsc::unbounded_channel();
        let following = tokio::spawn(async move {
            let mut following = consumer.follow(PATH, None).unwrap();
            let mut readers = Vec::new();
            loop {
                let broadcast = match following.available().await {
                    Ok(Some(broadcast)) => broadcast,
                    Ok(None) => {
                        let _ = tx.send((Instant::now(), Seen::Offline));
                        continue;
                    }
                    Err(_) => return,
                };
                let _ = tx.send((Instant::now(), Seen::Broadcast));
                if !keep {
                    readers.clear();
                }
                let tx = tx.clone();
                readers.push(Task(tokio::spawn(async move {
                    let subscribed = match broadcast.track(TRACK) {
                        Ok(track) => track.subscribe(None).await.ok(),
                        Err(_) => None,
                    };
                    let Some(mut subscriber) = subscribed else { return };
                    while let Ok(Some(mut group)) = subscriber.recv_group().await {
                        while let Ok(Some(_)) = group.read_frame().await {
                            let _ = tx.send((Instant::now(), Seen::Frame));
                        }
                    }
                })));
            }
        });
        Reader {
            seen,
            log: Vec::new(),
            _following: Task(following),
        }
    }

    /// Waits for `count` frames that arrive from now on, keeping everything
    /// seen meanwhile, including what was waiting in the channel from before.
    async fn frames(&mut self, count: usize) {
        let since = Instant::now();
        let mut frames = 0;
        while frames < count {
            let seen = tokio::time::timeout(PATIENCE, self.seen.recv())
                .await
                .expect("frames in time")
                .expect("still reading");
            if seen.0 >= since && matches!(seen.1, Seen::Frame) {
                frames += 1;
            }
            self.log.push(seen);
        }
    }

    /// Keeps everything seen for `over`.
    async fn watch(&mut self, over: Duration) {
        let until = tokio::time::Instant::now() + over;
        while let Ok(Some(seen)) = tokio::time::timeout_at(until, self.seen.recv()).await {
            self.log.push(seen);
        }
    }

    /// Waits until `follow` says the path went offline.
    async fn offline(&mut self) {
        loop {
            let seen = tokio::time::timeout(PATIENCE, self.seen.recv())
                .await
                .expect("offline in time")
                .expect("still reading");
            let offline = matches!(seen.1, Seen::Offline);
            self.log.push(seen);
            if offline {
                return;
            }
        }
    }

    /// How many broadcasts `follow` handed out after `since`.
    fn broadcasts(&self, since: Instant) -> usize {
        self.log.iter().filter(|(at, seen)| *at >= since && matches!(seen, Seen::Broadcast)).count()
    }

    /// How many times `follow` said the path went offline after `since`.
    fn offlines(&self, since: Instant) -> usize {
        self.log.iter().filter(|(at, seen)| *at >= since && matches!(seen, Seen::Offline)).count()
    }

    /// The longest wait between two frames, from the last one before `since`.
    fn longest_gap(&self, since: Instant) -> Duration {
        let frames: Vec<Instant> = self.log.iter().filter(|(_, seen)| matches!(seen, Seen::Frame)).map(|(at, _)| *at).collect();
        let first = frames.iter().rposition(|at| *at < since).unwrap_or(0);
        frames[first..].windows(2).map(|pair| pair[1] - pair[0]).max().unwrap_or_default()
    }
}

/// How often a session's counters are sampled while someone reads them
/// (moq-net's `POLL_INTERVAL`), and a margin.
const SAMPLED: Duration = Duration::from_millis(150);

/// Bytes a second a connection sends, measured over `over`.
async fn upload(connection: &moq_tokio::Connection, over: Duration) -> u64 {
    let monitor = connection.monitor();
    rate(over, || monitor.stats().and_then(|stats| stats.bytes_sent).unwrap_or(0)).await
}

/// A counter's rate over `over`, read every 20 ms so the session keeps
/// sampling its transport.
async fn rate(over: Duration, total: impl Fn() -> u64) -> u64 {
    let ask = |until: Instant| {
        let total = &total;
        async move {
            while Instant::now() < until {
                total();
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            total()
        }
    };
    let start = ask(Instant::now() + SAMPLED).await;
    let end = ask(Instant::now() + over).await;
    end.saturating_sub(start) * 1000 / over.as_millis() as u64
}

/// What two sessions upload at once, over half a second.
async fn uploads(a: &moq_tokio::Connection, b: &moq_tokio::Connection) -> (u64, u64) {
    let over = Duration::from_millis(500);
    tokio::join!(upload(a, over), upload(b, over))
}

/// Which of two sessions carries the stream: `Some(0)` or `Some(1)` when one
/// does and the other is idle, `None` otherwise.
fn carrier((a, b): (u64, u64)) -> Option<usize> {
    match (a, b) {
        (a, b) if a >= CARRYING && b < IDLE => Some(0),
        (a, b) if b >= CARRYING && a < IDLE => Some(1),
        _ => None,
    }
}

/// Waits until `which` alone carries, failing after `PATIENCE`.
async fn carried_by(a: &moq_tokio::Connection, b: &moq_tokio::Connection, which: usize) {
    let deadline = Instant::now() + PATIENCE;
    loop {
        let rates = uploads(a, b).await;
        if carrier(rates) == Some(which) {
            return;
        }
        assert!(Instant::now() < deadline, "never carried by {which} alone: {rates:?} B/s");
    }
}

/// The next route event for our path within `wait`.
async fn next_route(routes: &mut origin::Routes, wait: Duration) -> Option<(RouteKind, origin::RouteInfo)> {
    let deadline = tokio::time::Instant::now() + wait;
    loop {
        let event = tokio::time::timeout_at(deadline, routes.next()).await.ok()??;
        if event.announce.prefix.as_str() == PATH {
            return Some((event.kind, event.announce.route));
        }
    }
}

/// Every route event for our path until nothing changes for `quiet`.
async fn settle(routes: &mut origin::Routes, quiet: Duration) -> Vec<(RouteKind, origin::RouteInfo)> {
    let mut events = Vec::new();
    while let Some(event) = next_route(routes, quiet).await {
        events.push(event);
    }
    events
}

/// Waits until our path is listed present. An announcement stream
/// coalesces what it has not handed out yet, so a path listed and then
/// withdrawn before anyone looked is never listed at all.
async fn present(announced: &mut moq_net::announce::Consumer) {
    loop {
        let event = tokio::time::timeout(PATIENCE, announced.next()).await.expect("listed in time").expect("listing");
        if listed(&event) == Some((PATH, true)) {
            return;
        }
    }
}

/// Whether our path was listed absent within `over`.
async fn went_absent(announced: &mut moq_net::announce::Consumer, over: Duration) -> bool {
    let until = tokio::time::Instant::now() + over;
    while let Ok(Some(event)) = tokio::time::timeout_at(until, announced.next()).await {
        if listed(&event) == Some((PATH, false)) {
            return true;
        }
    }
    false
}

/// A viewer with a session to each relay.
struct Viewer {
    inbound: origin::Producer,
    _sessions: Vec<moq_tokio::Connection>,
}

async fn viewer(relays: &[&Relay]) -> Viewer {
    viewer_on(relays, relaying()).await
}

async fn viewer_on(relays: &[&Relay], inbound: origin::Producer) -> Viewer {
    let mut sessions = Vec::new();
    for relay in relays {
        sessions.push(established(client().with_subscriber(inbound.clone()).connect(relay.url())).await);
    }
    Viewer {
        inbound,
        _sessions: sessions,
    }
}

/// A camera offered through a gate on each of two relays, and a viewer on
/// both.
struct Call {
    a: Relay,
    b: Relay,
    _camera: Camera,
    gate_a: Gate,
    gate_b: Gate,
    p_a: moq_tokio::Connection,
    p_b: moq_tokio::Connection,
    viewer: Viewer,
}

impl Call {
    async fn new(options_a: RouteOptions, options_b: RouteOptions) -> Call {
        let a = Relay::start().await;
        let b = Relay::start().await;
        let camera = camera();
        let gate_a = Gate::offer(&camera, options_a);
        let gate_b = Gate::offer(&camera, options_b);
        let p_a = gate_a.dial(&a).await;
        let p_b = gate_b.dial(&b).await;
        let viewer = viewer(&[&a, &b]).await;
        Call {
            a,
            b,
            _camera: camera,
            gate_a,
            gate_b,
            p_a,
            p_b,
            viewer,
        }
    }

    async fn carrier(&self) -> Option<usize> {
        carrier(uploads(&self.p_a, &self.p_b).await)
    }

    async fn carried_by(&self, which: usize) {
        carried_by(&self.p_a, &self.p_b, which).await
    }
}

/// Every path of ours speaks moq-lite-07: two of our endpoints with their
/// default version lists settle on it.
#[tokio::test]
async fn our_endpoints_negotiate_lite07() {
    let relay = Relay::start().await;
    let connection = established(client().connect(relay.url())).await;
    assert_eq!(connection.version(), Some("moq-lite-07".parse().unwrap()));
}

/// Two gates offering one path under one identity are one stream: the
/// viewer pulls it through one session only, and when that relay dies the
/// library carries the reader across to the other with no new broadcast, no
/// offline, no withdrawal of the path and no gap a viewer would see. The
/// route event is an update in place.
#[tokio::test]
async fn one_identity_switches_relays_invisibly_when_the_carrier_dies() {
    let identity = Identity::random();
    let call = Call::new(shared(&identity), shared(&identity)).await;
    let mut routes = call.viewer.inbound.consume().routes();
    let mut announced = call.viewer.inbound.consume().announced();
    present(&mut announced).await;
    let mut reader = Reader::follow(&call.viewer.inbound);
    reader.frames(10).await;
    settle(&mut routes, Duration::from_millis(300)).await;
    let carrying = call.carrier().await.expect("one session carries, never both");

    let Call { a, b, p_a, p_b, .. } = call;
    let (dying, _kept, surviving) = if carrying == 0 { (a, b, &p_b) } else { (b, a, &p_a) };
    let stopped = Instant::now();
    dying.stop().await;

    let (kind, _) = next_route(&mut routes, PATIENCE).await.expect("the route changes");
    assert_eq!(kind, RouteKind::Update, "within one identity a change of way is an update");
    assert!(!went_absent(&mut announced, QUIET).await, "the path is never listed absent");
    reader.frames(25).await;
    assert_eq!(reader.broadcasts(stopped), 0, "follow hands out nothing new");
    assert_eq!(reader.offlines(stopped), 0);
    let gap = reader.longest_gap(stopped);
    assert!(gap < SEAMLESS, "the reader waited {gap:?} for a frame");
    assert!(upload(surviving, Duration::from_millis(500)).await >= CARRYING);
}

/// Two gates under two identities are two streams. Only one is pulled,
/// while the reader drops what it read of a broadcast once follow hands out
/// the next. When the carrying relay dies, the route event is a restart,
/// the path stays listed, and follow hands out the other identity's
/// broadcast, which reads on at once.
#[tokio::test]
async fn another_identity_restarts_the_reader_when_the_carrier_dies() {
    let call = Call::new(RouteOptions::default(), RouteOptions::default()).await;
    let mut routes = call.viewer.inbound.consume().routes();
    let mut announced = call.viewer.inbound.consume().announced();
    present(&mut announced).await;
    let mut reader = Reader::follow(&call.viewer.inbound);
    reader.frames(10).await;
    settle(&mut routes, Duration::from_millis(300)).await;
    let carrying = call.carrier().await.expect("one session carries, never both");

    let Call { a, b, .. } = call;
    let (dying, _kept) = if carrying == 0 { (a, b) } else { (b, a) };
    let stopped = Instant::now();
    dying.stop().await;

    let (kind, _) = next_route(&mut routes, PATIENCE).await.expect("the route changes");
    assert_eq!(kind, RouteKind::Restart, "another identity taking the path is a restart");
    assert!(!went_absent(&mut announced, QUIET).await, "the path stays listed");
    reader.frames(25).await;
    assert_eq!(reader.broadcasts(stopped), 1, "follow hands out the other identity's broadcast");
    assert_eq!(reader.offlines(stopped), 0);
}

/// A broadcast that lost the path to another identity stays with its
/// readers for as long as its own route lasts, and goes on pulling through
/// its session: a reader that keeps it costs a second upload. Dropping it
/// when follow hands out the next one stops that.
#[tokio::test]
async fn a_read_left_on_the_old_identity_keeps_its_session_uploading() {
    for hoarding in [true, false] {
        let a = Relay::start().await;
        let b = Relay::start().await;
        let camera = camera();
        let gate_a = Gate::offer(&camera, RouteOptions::default().with_cost(20));
        let p_a = gate_a.dial(&a).await;
        let viewer = viewer(&[&a, &b]).await;
        let mut reader = if hoarding { Reader::hoarding(&viewer.inbound) } else { Reader::follow(&viewer.inbound) };
        reader.frames(10).await;

        // Cheaper, under an identity of its own: it takes the path.
        let gate_b = Gate::offer(&camera, RouteOptions::default().with_cost(10));
        let p_b = gate_b.dial(&b).await;
        let since = Instant::now();
        reader.frames(10).await;
        reader.watch(Duration::from_millis(300)).await;
        assert_eq!(reader.broadcasts(since), 1, "follow hands out the cheaper identity's broadcast");

        let (up_a, up_b) = uploads(&p_a, &p_b).await;
        assert!(up_b >= CARRYING, "the new identity is pulled: {up_b} B/s");
        match hoarding {
            true => assert!(up_a >= CARRYING, "the old one too, while it is read: {up_a} B/s"),
            false => assert!(up_a < IDLE, "the old one goes quiet once its read is dropped: {up_a} B/s"),
        }
    }
}

/// A cheaper claim wins, and `Claim::set_cost` on a live claim moves the
/// winner: the viewer hears the new price within moments, the other session
/// takes over the upload and the first goes quiet, and the reader never
/// notices. Only the winning route is reported: re-pricing the loser while
/// it stays the loser says nothing downstream. One unit cheaper wins, at
/// once; nothing holds the old winner in place.
#[tokio::test]
async fn a_live_reprice_moves_the_carrier_without_a_restart() {
    let identity = Identity::random();
    let call = Call::new(shared(&identity).with_cost(10), shared(&identity).with_cost(20)).await;
    let mut routes = call.viewer.inbound.consume().routes();
    let began = Instant::now();
    let mut reader = Reader::follow(&call.viewer.inbound);
    reader.frames(10).await;
    let events = settle(&mut routes, Duration::from_millis(300)).await;
    assert_eq!(events.last().expect("announced").1.cost().value(), 12, "{events:?}");
    call.carried_by(0).await;

    let repriced = Instant::now();
    call.gate_b.claim.set_cost(5).unwrap();
    let (kind, route) = next_route(&mut routes, PATIENCE).await.expect("the new price arrives");
    let heard = repriced.elapsed();
    assert_eq!((kind, route.cost().value()), (RouteKind::Update, 7));
    assert!(heard < Duration::from_millis(500), "heard after {heard:?}");
    call.carried_by(1).await;
    eprintln!("reprice: heard after {heard:?}, carried by the other within {:?}", repriced.elapsed());

    // The loser re-priced, still the loser: nothing reaches the viewer.
    call.gate_a.claim.set_cost(9).unwrap();
    assert!(next_route(&mut routes, QUIET).await.is_none(), "a loser's price is not reported");

    // One unit dearer than the other is enough to lose, at once.
    call.gate_b.claim.set_cost(10).unwrap();
    let (_, route) = next_route(&mut routes, PATIENCE).await.expect("the winner changes");
    assert_eq!(route.cost().value(), 11);
    call.carried_by(0).await;
    reader.frames(10).await;
    assert_eq!(reader.broadcasts(began), 1, "one broadcast all along");
    assert!(reader.longest_gap(repriced) < SEAMLESS);
}

/// `Route::set_cost` on a live exact route re-prices it in place too.
#[tokio::test]
async fn a_live_route_reprices_in_place() {
    let relay = Relay::start().await;
    let camera = camera();
    let _publishing = established(client().with_publisher(&camera.outbound).connect(relay.url())).await;
    let viewer = viewer(&[&relay]).await;
    let mut routes = viewer.inbound.consume().routes();
    let (kind, route) = next_route(&mut routes, PATIENCE).await.expect("announced");
    assert_eq!((kind, route.cost().value()), (RouteKind::Start, 2));

    camera.route.set_cost(40).unwrap();
    let (kind, route) = next_route(&mut routes, PATIENCE).await.expect("re-priced");
    assert_eq!((kind, route.cost().value()), (RouteKind::Update, 42));
}

/// A route's cost at a reader is the claim's own plus every link's on the
/// way, each link priced by whoever dialled it, and an unpriced link costs
/// one. A relay passes on its winner's cost and adds nothing of its own.
#[tokio::test]
async fn link_costs_add_up_along_the_way() {
    let relay = Relay::start().await;
    let camera = camera();
    let gate = Gate::offer(&camera, RouteOptions::default().with_cost(10));
    let _publishing = gate.dial(&relay).await;
    let inbound = relaying();
    let _viewing = established(client().with_cost(7).with_subscriber(inbound.clone()).connect(relay.url())).await;

    let mut at_relay = relay.origin.consume().routes();
    let (_, route) = next_route(&mut at_relay, PATIENCE).await.expect("announced at the relay");
    assert_eq!(route.cost().value(), 10 + 1, "the claim, and the gate's unpriced link");
    let mut at_viewer = inbound.consume().routes();
    let (_, route) = next_route(&mut at_viewer, PATIENCE).await.expect("announced at the viewer");
    assert_eq!(route.cost().value(), 10 + 1 + 7, "and the viewer's own link");
}

/// A link cannot be free on moq-lite-07: our own side refuses to send a
/// zero price in its SETUP, so the dial fails. A link's price is set at the
/// dial and nothing changes it on a live session.
#[tokio::test]
async fn a_free_link_is_refused_on_lite07() {
    let relay = Relay::start().await;
    let dialled = tokio::time::timeout(PATIENCE, client().with_cost(0).connect(relay.url()))
        .await
        .expect("an answer in time");
    assert!(dialled.is_err(), "a free link is refused");
    let _accepted = established(client().with_cost(1).connect(relay.url())).await;
}

/// A route of equal rank that arrives later takes the path over: within one
/// identity that is invisible to the reader, but it moves the upload. Seen
/// every time, whichever relay's or gate's node id is lower, and whether the
/// viewer's origin takes the sessions as local or as peers. moq-net's docs
/// say the opposite (a route of equal rank that arrives later never
/// displaces the one in use); this pins what it does.
#[tokio::test]
async fn an_equal_newcomer_takes_the_path_over() {
    for link in [Link::Local, Link::Peer] {
        let identity = Identity::random();
        let a = Relay::start().await;
        let b = Relay::start().await;
        let camera = camera();
        let gate_a = Gate::offer(&camera, shared(&identity).with_cost(10));
        let p_a = gate_a.dial(&a).await;
        let viewer = viewer_on(&[&a, &b], relaying().with_link(link)).await;
        let mut reader = Reader::follow(&viewer.inbound);
        reader.frames(10).await;

        let arrived = Instant::now();
        let gate_b = Gate::offer(&camera, shared(&identity).with_cost(10));
        let p_b = gate_b.dial(&b).await;
        carried_by(&p_a, &p_b, 1).await;
        reader.frames(10).await;
        assert_eq!(reader.broadcasts(arrived), 0, "{link:?}: invisible to the reader");
        assert!(reader.longest_gap(arrived) < SEAMLESS, "{link:?}");
    }
}

/// A link's priority ranks before any price, and a route ranks by the
/// lowest priority on its way: promoting the link we read on gains nothing
/// while the links before it are neutral, and demoting the other one does
/// what promoting was meant to.
#[tokio::test]
async fn link_priority_beats_cost_but_only_a_demotion_counts() {
    let identity = Identity::random();
    let a = Relay::start().await;
    let b = Relay::start().await;
    let camera = camera();
    let gate_a = Gate::offer(&camera, shared(&identity).with_cost(100));
    let gate_b = Gate::offer(&camera, shared(&identity).with_cost(1));
    let p_a = gate_a.dial(&a).await;
    let p_b = gate_b.dial(&b).await;

    let promoted = (Priority::new(1), Priority::default(), 1);
    let demoted = (Priority::default(), Priority::new(-1), 0);
    for (on_a, on_b, carries) in [promoted, demoted] {
        let inbound = relaying();
        let _via_a = established(client().with_subscriber(inbound.clone().with_priority(on_a)).connect(a.url())).await;
        let _via_b = established(client().with_subscriber(inbound.clone().with_priority(on_b)).connect(b.url())).await;
        let mut reader = Reader::follow(&inbound);
        reader.frames(10).await;
        carried_by(&p_a, &p_b, carries).await;
    }
}

/// A host's shared origin passes its guests one another's routes only when
/// it proxies. Without, a guest hears of the host's own broadcasts only, and
/// a request for another guest's path finds nothing to route through.
#[tokio::test]
async fn a_host_passes_guests_on_only_as_a_proxy() {
    for proxy in [false, true] {
        let mut config = origin::Config::default();
        config.proxy = proxy;
        let host = Relay::sharing(moq_tokio::origin::spawn_config(config)).await;
        let _own = host.origin.route("host/camera", RouteOptions::default()).unwrap();
        let camera = camera();
        let _publishing = established(client().with_publisher(&camera.outbound).connect(host.url())).await;
        let inbound = relaying();
        let _viewing = established(client().with_subscriber(inbound.clone()).connect(host.url())).await;

        let mut announced = inbound.consume().announced();
        let mut present = Vec::new();
        while let Ok(Some(event)) = tokio::time::timeout(QUIET, announced.next()).await {
            if let Some((path, true)) = listed(&event) {
                present.push(path.to_string());
            }
        }
        present.sort();
        let requested = tokio::time::timeout(PATIENCE, inbound.consume().request(PATH, None))
            .await
            .expect("an answer in time");
        match proxy {
            true => {
                assert_eq!(present, [PATH, "host/camera"]);
                assert!(requested.is_ok());
            }
            false => {
                assert_eq!(present, ["host/camera"], "only the host's own");
                let refused = matches!(requested, Err(moq_net::Error::Stream(moq_net::StreamError::Unroutable)));
                assert!(refused, "{:?}", requested.map(|_| ()));
            }
        }
    }
}

/// A client session on an origin of the default (local) link asks its
/// peer to announce only what that origin's readers want, and nothing
/// while nobody reads (moq-net's `discovery.rs`); one on a peer link asks
/// for everything its scope reaches, at once. So a member bridging two
/// relays with one proxying origin carries nothing between them unless
/// something on it reads the room, as a host's attendance loop does, or
/// its sessions are peer links.
#[tokio::test]
async fn a_bridge_asks_its_relays_only_for_what_it_reads() {
    for (link, read) in [(Link::Local, false), (Link::Local, true), (Link::Peer, false)] {
        let a = Relay::start().await;
        let b = Relay::start().await;
        let camera = camera();
        let _publishing = established(client().with_publisher(&camera.outbound).connect(a.url())).await;
        let bridge = relaying();
        let _reading = read.then(|| {
            let mut announced = bridge.consume().announced();
            Task(tokio::spawn(async move { while announced.next().await.is_some() {} }))
        });
        let subscriber = bridge.clone().with_link(link);
        let _to_a = established(client().with_publisher(bridge.consume()).with_subscriber(subscriber.clone()).connect(a.url())).await;
        let _to_b = established(client().with_publisher(bridge.consume()).with_subscriber(subscriber).connect(b.url())).await;
        let viewer = viewer(&[&b]).await;
        let bridged = tokio::time::timeout(QUIET * 2, super::testing::served(&viewer.inbound.consume(), PATH)).await.ok().flatten().is_some();
        assert_eq!(bridged, read || link == Link::Peer, "{link:?}, read: {read}");
        if bridged {
            Reader::follow(&viewer.inbound).frames(5).await;
        }
    }
}

/// A route names the session it came in on only where the session was
/// given a peer or upstream handle of the origin, and then by the id the
/// session assigned its peer. On a local handle, as the app's are now, it
/// names nothing. Reading works the same either way.
#[tokio::test]
async fn peer_node_names_the_session_only_on_a_peer_link() {
    let relay = Relay::start().await;
    let camera = camera();
    let _publishing = established(client().with_publisher(&camera.outbound).connect(relay.url())).await;
    for link in [Link::Local, Link::Peer, Link::Upstream] {
        let inbound = relaying();
        let viewing = established(client().with_subscriber(inbound.clone().with_link(link)).connect(relay.url())).await;
        let mut routes = inbound.consume().routes();
        let (_, route) = next_route(&mut routes, PATIENCE).await.expect("announced");
        let expected = (link != Link::Local).then(|| viewing.peer_node());
        assert_eq!(route.peer_node(), expected, "{link:?}");
        Reader::follow(&inbound).frames(5).await;
    }
}

/// Dropping the only claim ends the path: the route event says its
/// publisher ended it, the path is listed absent and follow says it went
/// offline. Nothing is withdrawn by hand.
#[tokio::test]
async fn dropping_the_only_claim_ends_the_path() {
    let relay = Relay::start().await;
    let camera = camera();
    let gate = Gate::offer(&camera, RouteOptions::default());
    let _publishing = gate.dial(&relay).await;
    let viewer = viewer(&[&relay]).await;
    let mut routes = viewer.inbound.consume().routes();
    let mut announced = viewer.inbound.consume().announced();
    present(&mut announced).await;
    let mut reader = Reader::follow(&viewer.inbound);
    reader.frames(5).await;
    settle(&mut routes, Duration::from_millis(200)).await;

    drop(gate);
    let (kind, _) = next_route(&mut routes, PATIENCE).await.expect("the route goes");
    assert_eq!(kind, RouteKind::End);
    assert!(went_absent(&mut announced, PATIENCE).await);
    reader.offline().await;
}

/// The only relay dying is not at once a leave: the route is first held
/// unavailable, still listed, then goes offline with the path listed absent
/// and follow saying so, within moments (about 0.7 s measured). Any grace
/// on our side counts from the second step, not the first.
#[tokio::test]
async fn the_only_relay_dying_holds_the_route_unavailable_then_takes_it_offline() {
    let relay = Relay::start().await;
    let camera = camera();
    let gate = Gate::offer(&camera, RouteOptions::default());
    let _publishing = gate.dial(&relay).await;
    let viewer = viewer(&[&relay]).await;
    let mut routes = viewer.inbound.consume().routes();
    let mut reader = Reader::follow(&viewer.inbound);
    reader.frames(5).await;
    settle(&mut routes, Duration::from_millis(200)).await;

    let stopped = Instant::now();
    relay.stop().await;
    let (kind, route) = next_route(&mut routes, PATIENCE).await.expect("the route changes");
    assert_eq!(kind, RouteKind::Update);
    assert!(!route.available(), "held, unavailable");
    let (kind, _) = next_route(&mut routes, PATIENCE).await.expect("then it goes");
    assert_eq!(kind, RouteKind::Offline, "offline, not ended: its publisher may still serve it");
    let gone = stopped.elapsed();
    reader.offline().await;
    eprintln!("the only relay died: offline after {gone:?}");
}

/// Demand is per broadcast and only reads count: holding a resolved
/// broadcast is not demand and sends nothing, the first reader turns it on
/// within moments, a second reader and the first leaving change nothing,
/// and the last leaving turns it off again, after which nothing is sent.
#[tokio::test]
async fn demand_follows_readers_and_an_unread_offer_sends_no_media() {
    let relay = Relay::start().await;
    let camera = camera();
    let mut demand = camera.route.broadcast().demand();
    assert!(!demand.wanted_changed().await.unwrap(), "nobody reads yet");
    let gate = Gate::offer(&camera, RouteOptions::default());
    let publishing = gate.dial(&relay).await;
    let viewer = viewer(&[&relay]).await;

    let _held = super::testing::served(&viewer.inbound.consume(), PATH).await.expect("resolved");
    assert!(!demand.wanted());
    assert!(upload(&publishing, Duration::from_millis(500)).await < IDLE, "an offer nobody reads costs no media");

    let mut first = Reader::follow(&viewer.inbound);
    let wanted = tokio::time::timeout(PATIENCE, demand.wanted_changed()).await.expect("wanted in time");
    assert!(wanted.unwrap());
    first.frames(5).await;
    let mut second = Reader::follow(&viewer.inbound);
    second.frames(5).await;
    drop(first);
    assert!(tokio::time::timeout(QUIET, demand.wanted_changed()).await.is_err(), "still wanted, nothing to say");

    drop(second);
    let wanted = tokio::time::timeout(PATIENCE, demand.wanted_changed()).await.expect("unwanted in time");
    assert!(!wanted.unwrap());
    assert!(upload(&publishing, Duration::from_millis(500)).await < IDLE);
}

/// A UDP forwarder on the loopback address: what a client dials, passed on
/// to whichever server it points at now, counting what the client sends.
struct Forward {
    port: u16,
    target: Arc<Mutex<SocketAddr>>,
    sent: Arc<AtomicUsize>,
    _forwarding: Task,
}

impl Forward {
    async fn to(port: u16) -> Forward {
        let socket = tokio::net::UdpSocket::bind(on_loopback(0)).await.unwrap();
        let upstream = tokio::net::UdpSocket::bind(on_loopback(0)).await.unwrap();
        let target = Arc::new(Mutex::new(on_loopback(port)));
        let sent = Arc::new(AtomicUsize::new(0));
        let local = socket.local_addr().unwrap().port();
        let (to, counted) = (target.clone(), sent.clone());
        let forwarding = tokio::spawn(async move {
            let mut client: Option<SocketAddr> = None;
            let (mut out, mut back) = ([0u8; 2048], [0u8; 2048]);
            loop {
                tokio::select! {
                    got = socket.recv_from(&mut out) => {
                        let Ok((len, from)) = got else { return };
                        client = Some(from);
                        counted.fetch_add(1, Ordering::Relaxed);
                        let target = *to.lock().unwrap();
                        let _ = upstream.send_to(&out[..len], target).await;
                    }
                    got = upstream.recv_from(&mut back) => {
                        let Ok((len, _)) = got else { return };
                        if let Some(client) = client {
                            let _ = socket.send_to(&back[..len], client).await;
                        }
                    }
                }
            }
        });
        Forward {
            port: local,
            target,
            sent,
            _forwarding: Task(forwarding),
        }
    }
}

/// A connection's first dial is never tried again, however long the handle
/// is held: once it fails it stays closed and sends nothing more, though
/// the same address now answers a fresh dial. Only an established session
/// reconnects. Here the first answer is a refusal; that a dial into nothing
/// ends the same way is read in moq-tokio's docs, not seen here.
#[tokio::test]
async fn the_first_dial_is_never_retried() {
    crypto();
    let mut config = moq_tokio::server::Config::default();
    config.listen.bind = Some(moq_tokio::listen::Bind::Addr(on_loopback(0)));
    config.listen.tls.generate = vec!["localhost".to_string()];
    config.listen.version = vec!["moq-lite-05".parse().unwrap()];
    let mut refusing = config.init().unwrap().bind().await.unwrap();
    let port = refusing.local_addr().unwrap().port();
    let _refusing = Task(tokio::spawn(async move {
        while let Ok(request) = refusing.accept().await {
            let _ = request.ok().await;
        }
    }));
    let forward = Forward::to(port).await;
    let mut config = client_config();
    config.connect.version = vec!["moq-lite-07".parse().unwrap()];
    let connecting = config.init().unwrap().connect(at(forward.port));
    let first = tokio::time::timeout(PATIENCE, connecting.clone()).await.expect("an answer in time");
    assert!(first.is_err(), "refused");

    let relay = Relay::start().await;
    *forward.target.lock().unwrap() = on_loopback(relay.port);
    let before = forward.sent.load(Ordering::Relaxed);
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_eq!(forward.sent.load(Ordering::Relaxed), before, "not a packet more");
    assert_eq!(relay.sessions(), 0);
    let closed = matches!(connecting.monitor().state().phase, moq_tokio::connection::Phase::Closed { .. });
    assert!(closed);

    let _fresh = established(client().connect(at(forward.port))).await;
}

/// A first dial into an address that answers nothing (a socket that never
/// reads, so no refusal comes back either) runs to the dial's own deadline,
/// `connect.timeout`, however short the retry window: the window only stops
/// a new walk of the addresses starting (moq-net's `reconnect.rs`,
/// `Backoff::timeout`), and the walk's last address runs to the deadline.
/// moq-tokio's default deadline is 30 s, which is why such a dial seemed
/// never to end under a 5 s window.
#[tokio::test]
async fn a_first_dial_into_nothing_ends_at_the_dial_deadline_not_the_retry_window() {
    let silent = std::net::UdpSocket::bind(on_loopback(0)).unwrap();
    let mut config = client_config();
    config.connect.backoff.timeout = Some(Duration::from_millis(500).into());
    config.connect.timeout = Some(Duration::from_secs(2).into());
    let started = Instant::now();
    let dialled = tokio::time::timeout(Duration::from_secs(10), config.init().unwrap().connect(at(silent.local_addr().unwrap().port())))
        .await
        .expect("the dial ended");
    let took = started.elapsed();
    assert!(dialled.is_err(), "nothing answered, yet it connected");
    assert!(took >= Duration::from_millis(1900), "ended at the retry window, {took:?}");
    assert!(took < Duration::from_secs(4), "ran past its own deadline, {took:?}");
    drop(silent);
}

/// A relay that says GOAWAY with no address and no deadline: its routes
/// rank below the other relay's at once, so the viewer's copy moves there,
/// invisibly within one identity. Our client then migrates to the same
/// relay on a new session, whose route wins again. Nothing reaches the
/// reader but frames.
#[tokio::test]
async fn a_goaway_moves_the_route_off_and_back_without_a_restart() {
    let identity = Identity::random();
    let call = Call::new(shared(&identity).with_cost(1), shared(&identity).with_cost(5)).await;
    let mut routes = call.viewer.inbound.consume().routes();
    let mut reader = Reader::follow(&call.viewer.inbound);
    reader.frames(10).await;
    settle(&mut routes, Duration::from_millis(200)).await;
    call.carried_by(0).await;
    let sessions = call.a.sessions();

    let told = Instant::now();
    call.a.goaway();
    let (kind, route) = next_route(&mut routes, PATIENCE).await.expect("the route moves");
    assert_eq!((kind, route.cost().value()), (RouteKind::Update, 7), "to the other relay");
    let (kind, route) = next_route(&mut routes, PATIENCE).await.expect("and back");
    assert_eq!((kind, route.cost().value()), (RouteKind::Update, 3), "the migrated session's route");
    assert!(call.p_a.connects() >= 2, "our client migrated");
    assert!(call.a.sessions() > sessions, "to the same relay");
    call.carried_by(0).await;
    reader.frames(10).await;
    assert_eq!(reader.broadcasts(told), 0);
    assert!(reader.longest_gap(told) < SEAMLESS);
}

/// A track written once and then left alone, as a catalog is, read across
/// an invisible switch, and asked for afresh afterwards on the same
/// broadcast and on a fresh resolution: every reader gets the group the
/// publisher has.
#[tokio::test]
async fn a_quiet_track_still_answers_a_later_reader_after_a_switch() {
    const CATALOG: &str = "catalog.json";
    let identity = Identity::random();
    let a = Relay::start().await;
    let b = Relay::start().await;
    let camera = camera();
    let mut catalog = camera.route.broadcast().create_track(CATALOG, millis()).unwrap();
    let written = moq_net::frame::Frame::new(moq_net::Timestamp::from_millis(1).unwrap(), vec![1u8; 10]);
    catalog.write_frame(written).unwrap();
    let gate_a = Gate::offer(&camera, shared(&identity).with_cost(1));
    let gate_b = Gate::offer(&camera, shared(&identity).with_cost(5));
    let _p_a = gate_a.dial(&a).await;
    let _p_b = gate_b.dial(&b).await;
    let viewer = viewer(&[&a, &b]).await;

    async fn read(broadcast: moq_net::broadcast::Consumer) -> moq_net::track::Subscriber {
        let mut subscriber = broadcast.track(CATALOG).unwrap().subscribe(None).await.unwrap();
        let group = tokio::time::timeout(PATIENCE, subscriber.recv_group()).await.expect("a group in time");
        assert!(matches!(group, Ok(Some(_))), "a group");
        subscriber
    }
    let broadcast = super::testing::served(&viewer.inbound.consume(), PATH).await.expect("resolved");
    let _first = read(broadcast.clone()).await;
    let mut routes = viewer.inbound.consume().routes();
    settle(&mut routes, Duration::from_millis(200)).await;

    a.stop().await;
    next_route(&mut routes, PATIENCE).await.expect("the route moves");
    let _second = read(broadcast).await;
    let again = super::testing::served(&viewer.inbound.consume(), PATH).await.expect("resolved again");
    let _third = read(again).await;
}

/// Our relay's binary (`VDR_TEST_RELAY_BIN`, a `vdr-relay`), open to every
/// path, on a loopback port: QUIC alone, which `moqt://` dials.
pub(in crate::net) struct Binary {
    child: std::process::Child,
    port: u16,
}

impl Binary {
    pub(in crate::net) fn start(port: u16) -> Option<Binary> {
        let bin = std::env::var("VDR_TEST_RELAY_BIN").ok()?;
        let dir = std::env::temp_dir().join(format!("vdr-routes-relay-{port}"));
        std::fs::create_dir_all(&dir).ok()?;
        let log = std::fs::File::create(dir.join("relay.log")).ok()?;
        let child = std::process::Command::new(bin)
            .args(["--listen", &format!("127.0.0.1:{port}"), "--listen-tls-generate", "localhost", "--auth-public", ""])
            .env("RUST_LOG", "info")
            .stdout(log.try_clone().ok()?)
            .stderr(log)
            .spawn()
            .ok()?;
        Some(Binary { child, port })
    }

    pub(in crate::net) fn url(&self) -> url::Url {
        at(self.port)
    }

    /// SIGTERM: the relay drains its sessions with a GOAWAY, then exits.
    fn term(&self) {
        let _ = std::process::Command::new("kill").args(["-TERM", &self.child.id().to_string()]).status();
    }

    /// Waits up to `within` for the process to end.
    async fn exited(&mut self, within: Duration) -> bool {
        let until = Instant::now() + within;
        while Instant::now() < until {
            if matches!(self.child.try_wait(), Ok(Some(_))) {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        false
    }
}

impl Drop for Binary {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// What one client does across our relay's drain under `restart`: each
/// phase it reports, when, and how many sessions it started, from a SIGTERM
/// to the relay's exit and a few seconds past it.
async fn across_a_drain(port: u16, restart: moq_tokio::Restart) -> (Vec<(Duration, String)>, u64, Duration) {
    let mut relay = Binary::start(port).expect("VDR_TEST_RELAY_BIN");
    tokio::time::sleep(Duration::from_secs(1)).await;
    let camera = camera();
    let gate = Gate::offer(&camera, RouteOptions::default());
    let connecting = client().with_restart(restart).with_publisher(&gate.origin).connect(relay.url());
    let _connected = established(connecting.clone()).await;
    // Past the policy's healthy uptime (1 s), as a call's session is.
    tokio::time::sleep(Duration::from_secs(2)).await;
    let monitor = connecting.monitor();
    let before = monitor.presence().sessions_started;
    let told = Instant::now();
    relay.term();
    let mut seen = Vec::new();
    let mut revision = monitor.state().revision;
    let mut exit = None;
    while told.elapsed() < Duration::from_secs(14) {
        if exit.is_none() && matches!(relay.child.try_wait(), Ok(Some(_))) {
            exit = Some(told.elapsed());
        }
        if let Ok(Ok(observed)) = tokio::time::timeout(Duration::from_millis(50), monitor.state_changed(revision)).await {
            revision = observed.revision;
            let phase = match observed.phase {
                moq_tokio::connection::Phase::Connecting { .. } => "connecting",
                moq_tokio::connection::Phase::Connected { .. } => "connected",
                moq_tokio::connection::Phase::Disconnected { .. } => "disconnected",
                moq_tokio::connection::Phase::Migrating { .. } => "migrating",
                moq_tokio::connection::Phase::Closed { .. } => "closed",
                _ => "other",
            };
            seen.push((told.elapsed(), phase.to_string()));
        }
    }
    let started = monitor.presence().sessions_started - before;
    (seen, started, exit.unwrap_or(Duration::MAX))
}

/// How a client's restart policy meets our relay's drain (SIGTERM: a GOAWAY
/// naming no address to every session, every session admitted afterwards
/// sent one at once, a force-close at the ten-second deadline). Under
/// `Redial` the client dials the draining relay again on every GOAWAY, about
/// once a second until the deadline; under `Handoff` it dials once, and then
/// serves on until the relay closes the session. Either way the relay holds
/// on to the deadline, since a session is open throughout. Needs
/// `VDR_TEST_RELAY_BIN`; run with `--ignored --nocapture`.
#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn on_our_relay_a_drain_is_redialled_once_under_handoff_and_every_goaway_under_redial() {
    if std::env::var("VDR_TEST_RELAY_BIN").is_err() {
        eprintln!("VDR_TEST_RELAY_BIN is not set; nothing to run");
        return;
    }
    let (redial, redials, redial_exit) = across_a_drain(16010, moq_tokio::Restart::Redial).await;
    let (handoff, handoffs, handoff_exit) = across_a_drain(16011, moq_tokio::Restart::Handoff).await;
    eprintln!("Redial: {redials} sessions to the draining relay, exit at {redial_exit:?}: {redial:?}");
    eprintln!("Handoff: {handoffs} sessions to the draining relay, exit at {handoff_exit:?}: {handoff:?}");
    assert!(redials >= 3, "Redial dialled the draining relay {redials} times");
    assert_eq!(handoffs, 1, "Handoff dialled the draining relay {handoffs} times");
}

/// One identity offered on two of our relays, the cheaper carrying, and a
/// viewer on both; then the carrying relay gets SIGTERM, which drains it
/// with a GOAWAY and an exit once its sessions leave or its window (10 s)
/// ends (moq-relay's own handling, read in its `relay.rs` and
/// `shutdown.rs`). Pinned: the reader is handed no new broadcast and never
/// goes offline, and the upload moves to the other relay. The figures are
/// printed; on a debug build on loopback, over three runs, the route moved
/// once, the longest gap was 30 to 110 ms, and the relay exited only at its
/// 10 s deadline: each client redials it on every GOAWAY (which names no
/// address, so "reconnect to me"), is admitted while the drain still holds
/// sessions, and is told to go again, about once a second, so it never
/// empties early. Needs `VDR_TEST_RELAY_BIN` (a `vdr-relay`); run with `--ignored`.
#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn on_our_relay_a_sigterm_moves_one_identity_to_the_other_relay() {
    let (Some(mut a), Some(b)) = (Binary::start(15670), Binary::start(15671)) else {
        eprintln!("VDR_TEST_RELAY_BIN is not set; nothing to run");
        return;
    };
    tokio::time::sleep(Duration::from_secs(1)).await;
    let identity = Identity::random();
    let camera = camera();
    let gate_a = Gate::offer(&camera, shared(&identity).with_cost(1));
    let gate_b = Gate::offer(&camera, shared(&identity).with_cost(5));
    let p_a = established(client().with_publisher(&gate_a.origin).connect(a.url())).await;
    let p_b = established(client().with_publisher(&gate_b.origin).connect(b.url())).await;
    let inbound = relaying();
    let _on_a = established(client().with_subscriber(inbound.clone()).connect(a.url())).await;
    let _on_b = established(client().with_subscriber(inbound.clone()).connect(b.url())).await;
    let mut routes = inbound.consume().routes();
    let mut reader = Reader::follow(&inbound);
    reader.frames(10).await;
    settle(&mut routes, Duration::from_millis(300)).await;
    carried_by(&p_a, &p_b, 0).await;

    let told = Instant::now();
    a.term();
    let exited = a.exited(Duration::from_secs(15)).await;
    let exit = told.elapsed();
    let events = settle(&mut routes, Duration::from_millis(500)).await;
    reader.frames(25).await;
    let broadcasts = reader.broadcasts(told);
    let offlines = reader.offlines(told);
    let gap = reader.longest_gap(told);
    let after = uploads(&p_a, &p_b).await;
    eprintln!(
        "SIGTERM on the carrying relay: exited {exited} after {exit:?}; route events {:?}; broadcasts {broadcasts}, offlines {offlines}, longest gap {gap:?}; uploads after (a, b) {after:?} B/s",
        events.iter().map(|(kind, route)| (kind, route.cost().value())).collect::<Vec<_>>()
    );
    assert!(exited, "the relay did not exit within 15 s of SIGTERM");
    assert_eq!(broadcasts, 0, "follow handed out a new broadcast");
    assert_eq!(offlines, 0, "the path went offline");
    assert_eq!(carrier(after), Some(1), "the upload did not move to the other relay");
    drop(b);
}

