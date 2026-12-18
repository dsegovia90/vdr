//! These sessions under moq-tokio's client and server, through its custom-transport hook:
//! an `iroh://<id>/<path>` dial goes through a `moq_tokio::custom::Dialer` that an endpoint
//! answers, and a session an endpoint accepts becomes a `server::Request` with
//! `moq_tokio::custom::accept`. Reconnecting, the monitor and refusals are moq-tokio's own,
//! running over this crate's sessions.
//!
//! Every endpoint is `Rendezvous::Local` on 127.0.0.1, dialled at its bound address, and the
//! moq-tokio client binds its unused QUIC socket there too: nothing leaves the machine.

use std::{
    net::SocketAddr,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use bytes::Bytes;
use moq_tokio::{Transport, connection::Phase, custom, server::Request};
use vdr_p2p::{Endpoint, Key, Options, PeerAddr, PeerId, Rendezvous};

const WAIT: Duration = Duration::from_secs(20);

fn at(port: u16) -> SocketAddr {
    SocketAddr::from(([127, 0, 0, 1], port))
}

async fn local(port: u16, listen: bool, key: Key) -> Endpoint {
    let mut options = Options::new();
    options.key = key;
    options.rendezvous = Rendezvous::Local;
    options.listen = listen;
    options.bind = Some(at(port));
    Endpoint::bind(options).await.expect("bind on loopback")
}

/// A key file of its own for a test, so an endpoint can come back with the same id.
fn key_file(name: &str) -> (Key, std::path::PathBuf) {
    let dir = std::env::temp_dir().join(format!("vdr-p2p-moq-tokio-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    (Key::File(dir.join("identity")), dir)
}

fn origin() -> moq_net::origin::Producer {
    let (producer, driver) = moq_net::origin::Producer::new(moq_net::origin::Config::default());
    tokio::spawn(moq_net::clock::run(driver));
    producer
}

/// One side of a call: what it publishes and where what it receives lands.
struct Side {
    publish: moq_net::origin::Producer,
    receive: moq_net::origin::Producer,
}

impl Side {
    fn new() -> Self {
        Self {
            publish: origin(),
            receive: origin(),
        }
    }
}

/// Answers every dial of `iroh://<id>/…` by dialling that id from `endpoint`, at `direct`,
/// counting the dials.
fn dial_through(endpoint: Endpoint, direct: SocketAddr, mut dials: custom::Dials) -> Arc<AtomicUsize> {
    let count = Arc::new(AtomicUsize::new(0));
    let counted = count.clone();
    tokio::spawn(async move {
        while let Some(dial) = dials.next().await {
            counted.fetch_add(1, Ordering::SeqCst);
            let endpoint = endpoint.clone();
            tokio::spawn(async move {
                let id: PeerId = dial.url().host_str().expect("an id").parse().expect("a peer id");
                let to = PeerAddr {
                    id,
                    direct: vec![direct],
                };
                match endpoint.dial(to).await {
                    Ok(session) => dial.connect(session),
                    Err(err) => dial.refuse(std::io::Error::other(err)),
                }
            });
        }
    });
    count
}

/// A moq-tokio client offering moq-lite-07 whose `iroh://` dials go to the returned dials.
fn client(side: &Side) -> (moq_tokio::Client, custom::Dials) {
    let mut config = moq_tokio::connect::Config::default();
    config.version = vec![vdr_p2p::lite_07()];
    config.bind = Some(at(0));
    let (dialer, dials) = custom::Dialer::new();
    let client = config
        .init(Default::default())
        .expect("init client")
        .with_dialer("iroh", dialer)
        .with_publisher(side.publish.consume())
        .with_subscriber(side.receive.clone());
    (client, dials)
}

/// Turns every session `endpoint` accepts into a request, until the endpoint closes.
fn serve(endpoint: Endpoint) -> tokio::sync::mpsc::UnboundedReceiver<Request> {
    let (requests, received) = tokio::sync::mpsc::unbounded_channel();
    tokio::spawn(async move {
        let admission = moq_tokio::server::Admission::default();
        while let Some(incoming) = endpoint.accept().await {
            let requests = requests.clone();
            let active = admission.enter().expect("admission open");
            tokio::spawn(async move {
                let Ok(session) = incoming.session().await else { return };
                let server = moq_net::Server::new()
                    .with_versions(vdr_p2p::lite_07().into())
                    .with_timeout(Some(Duration::from_secs(10)));
                let options = custom::Options::new(server, active);
                if let Ok(request) = custom::accept(session, options).await {
                    let _ = requests.send(request);
                }
            });
        }
    });
    received
}

async fn next(requests: &mut tokio::sync::mpsc::UnboundedReceiver<Request>) -> Request {
    tokio::time::timeout(WAIT, requests.recv())
        .await
        .expect("a request in time")
        .expect("still serving")
}

fn url(id: PeerId, rest: &str) -> url::Url {
    format!("iroh://{id}{rest}").parse().expect("an iroh URL")
}

fn millis() -> moq_net::track::Info {
    moq_net::track::Info::default().with_timescale(moq_net::Timescale::MILLI)
}

fn at_ms(ms: u64) -> moq_net::Timestamp {
    moq_net::Timestamp::new(ms, moq_net::Timescale::MILLI).unwrap()
}

/// Publishes a one-frame group every 20 ms on track `t`, for as long as the route is held,
/// once something subscribes.
fn publish(side: &Side, broadcast: &str) -> moq_net::origin::Route {
    let route = side
        .publish
        .route(broadcast, moq_net::origin::RouteOptions::hidden())
        .unwrap();
    let mut track = route.broadcast().create_track("t", millis()).unwrap();
    route.announce().unwrap();
    tokio::spawn(async move {
        loop {
            while track.subscription_changed().await.expect("track open").is_none() {}
            for group in 0.. {
                let frame = moq_net::frame::Frame::new(at_ms(group * 100), Bytes::from(format!("g{group}")));
                if track.append_group(frame).map(|group| group.finish()).is_err() {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }
    });
    route
}

/// Reads `count` groups of track `t` of `broadcast` as `side` received it.
async fn read(side: &Side, broadcast: &str, count: usize) {
    let remote = tokio::time::timeout(
        WAIT,
        side.receive.consume().follow(broadcast, None).unwrap().available(),
    )
    .await
    .expect("announced in time")
    .expect("resolves")
    .expect("a broadcast");
    let mut subscription = remote.track("t").unwrap().subscribe(None).await.expect("subscribe");
    for _ in 0..count {
        let mut group = tokio::time::timeout(WAIT, subscription.recv_group())
            .await
            .expect("a group in time")
            .expect("no error")
            .expect("not ended");
        let frame = group.read_frame().await.expect("frame").expect("a frame");
        assert!(frame.payload.starts_with(b"g"), "{:?}", frame.payload);
    }
}

/// Waits until the monitor reports a phase `want` accepts, returning that observation.
async fn phase(
    monitor: &moq_tokio::connection::Monitor,
    want: impl Fn(&Phase) -> bool,
) -> moq_tokio::connection::Observation {
    let mut seen = monitor.state();
    while !want(&seen.phase) {
        seen = tokio::time::timeout(WAIT, monitor.state_changed(seen.revision))
            .await
            .expect("the phase in time")
            .expect("still running");
    }
    seen
}

/// A dial through the hook connects, the server reads the room's path and query, a track
/// flows each way, and the monitor reports the session as the app reads it.
#[tokio::test]
async fn a_call_through_the_hook_carries_tracks_both_ways() {
    let server = local(15401, true, Key::Throwaway).await;
    let dialler = local(15402, false, Key::Throwaway).await;
    let mut requests = serve(server.clone());
    let (ours, theirs) = (Side::new(), Side::new());
    let (client, dials) = client(&ours);
    let dialled = dial_through(dialler, at(15401), dials);

    let connecting = client.connect(url(server.id(), "/room?door=open"));
    let request = next(&mut requests).await;
    assert_eq!(request.transport(), Transport::Custom);
    assert_eq!(request.path(), "/room");
    assert_eq!(request.query(), Some("door=open"));
    let _session = request
        .with_publisher(theirs.publish.consume())
        .with_subscriber(theirs.receive.clone())
        .ok()
        .await
        .expect("accepted");

    let connection = tokio::time::timeout(WAIT, connecting)
        .await
        .expect("in time")
        .expect("connected");
    assert_eq!(connection.transport(), Some(Transport::Custom));
    assert_eq!(connection.connects(), 1);
    assert_eq!(dialled.load(Ordering::SeqCst), 1);
    let seen = phase(&connection.monitor(), |phase| matches!(phase, Phase::Connected { .. })).await;
    assert!(
        matches!(seen.phase, Phase::Connected { transport: Transport::Custom, version, .. } if version == vdr_p2p::lite_07()),
        "{:?}",
        seen.phase
    );
    assert_eq!(seen.connects, 1);

    let _mine = publish(&ours, "mine");
    let _yours = publish(&theirs, "yours");
    read(&theirs, "mine", 3).await;
    read(&ours, "yours", 3).await;
}

/// The peer's endpoint closes and comes back with the same id: the connection goes
/// Disconnected, moq-tokio dials through the hook again, and the track flows again.
#[tokio::test]
async fn a_restarted_peer_is_dialled_again() {
    let (key, dir) = key_file("restart");
    let server = local(15403, true, key.clone()).await;
    let dialler = local(15404, false, Key::Throwaway).await;
    let mut requests = serve(server.clone());
    let (ours, theirs) = (Side::new(), Side::new());
    let (client, dials) = client(&ours);
    let dialled = dial_through(dialler, at(15403), dials);
    let _yours = publish(&theirs, "yours");

    let connecting = client.connect(url(server.id(), "/room"));
    let first = next(&mut requests)
        .await
        .with_publisher(theirs.publish.consume())
        .ok()
        .await
        .expect("accepted");
    let connection = tokio::time::timeout(WAIT, connecting)
        .await
        .expect("in time")
        .expect("connected");
    read(&ours, "yours", 2).await;

    let monitor = connection.monitor();
    drop(first);
    server.close().await;
    drop(server);
    let down = phase(&monitor, |phase| matches!(phase, Phase::Disconnected { .. })).await;
    assert_eq!(down.connects, 1);

    let server = local(15403, true, key).await;
    let mut requests = serve(server.clone());
    let _second = next(&mut requests)
        .await
        .with_publisher(theirs.publish.consume())
        .ok()
        .await
        .expect("accepted again");
    let up = phase(&monitor, |phase| matches!(phase, Phase::Connected { .. })).await;
    assert_eq!(up.connects, 2);
    assert_eq!(connection.connects(), 2);
    assert!(dialled.load(Ordering::SeqCst) >= 2, "the hook was asked again");
    read(&ours, "yours", 2).await;
    let _ = std::fs::remove_dir_all(dir);
}

/// A host turning the session away (a wrong door) reaches the dialler with its code, through
/// the first dial's error and the monitor's closed phase, and nothing redials.
#[tokio::test]
async fn a_refusal_reaches_the_client_with_its_code() {
    let server = local(15405, true, Key::Throwaway).await;
    let dialler = local(15406, false, Key::Throwaway).await;
    let mut requests = serve(server.clone());
    let ours = Side::new();
    let (client, dials) = client(&ours);
    let dialled = dial_through(dialler, at(15405), dials);

    let connecting = client.connect(url(server.id(), "/room?door=wrong"));
    let monitor = connecting.monitor();
    let request = next(&mut requests).await;
    assert_eq!(request.query(), Some("door=wrong"));
    request.reject(moq_net::SessionError::Unauthorized);

    let err = tokio::time::timeout(WAIT, connecting)
        .await
        .expect("in time")
        .expect_err("refused");
    let unauthorized = |err: &moq_tokio::Error| {
        matches!(
            err,
            moq_tokio::Error::MoqNet(moq_net::Error::Session(moq_net::SessionError::Unauthorized))
        )
    };
    assert!(unauthorized(&err), "{err:?}");
    match monitor.state().phase {
        Phase::Closed {
            failure: Some(failure), ..
        } => assert!(unauthorized(&failure), "{failure:?}"),
        phase => panic!("{phase:?}"),
    }
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_eq!(dialled.load(Ordering::SeqCst), 1, "a refused first dial was retried");
    assert!(requests.try_recv().is_err());
}

/// A peer nobody answers for fails the dial with the carrier's reason, and the first dial is
/// not retried.
#[tokio::test]
async fn an_unreachable_peer_fails_the_first_dial() {
    let dialler = local(15407, false, Key::Throwaway).await;
    // An id with nothing listening behind the address it is dialled at.
    let absent = local(15408, false, Key::Throwaway).await;
    let id = absent.id();
    absent.close().await;
    drop(absent);
    let ours = Side::new();
    let (client, dials) = client(&ours);
    let dialled = dial_through(dialler, at(15408), dials);

    let err = tokio::time::timeout(WAIT, client.connect(url(id, "/room")))
        .await
        .expect("in time")
        .expect_err("nobody there");
    assert!(matches!(err, moq_tokio::Error::Io(_)), "{err:?}");
    assert_eq!(dialled.load(Ordering::SeqCst), 1);
}
