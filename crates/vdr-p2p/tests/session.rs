//! moq-net 0.22 sessions over two real endpoints in one process, on loopback.
//!
//! Every endpoint here is `Rendezvous::Local` bound to 127.0.0.1: nothing leaves the
//! machine, and no outside service is asked anything. The one test that needs the
//! internet is ignored and says why.

use std::{net::SocketAddr, sync::Arc, time::Duration};

use bytes::Bytes;
use moq_net::transport::{
    Error as _, Metrics as _,
    poll::{RecvStream as _, SendStream as _, Session as _},
};
use vdr_p2p::{Endpoint, NetworkPath, Options, Rendezvous, Session};

const WAIT: Duration = Duration::from_secs(10);

fn at(port: u16) -> SocketAddr {
    SocketAddr::from(([127, 0, 0, 1], port))
}

async fn local(port: u16, listen: bool) -> Endpoint {
    local_with(port, listen, |_| {}).await
}

async fn local_with(port: u16, listen: bool, change: impl FnOnce(&mut Options)) -> Endpoint {
    let mut options = Options::new();
    options.rendezvous = Rendezvous::Local;
    options.listen = listen;
    options.bind = Some(at(port));
    change(&mut options);
    Endpoint::bind(options).await.expect("bind on loopback")
}

/// A dialled session and the accepted one at the other end, with their endpoints.
async fn pair(port: u16) -> (Session, Session, [Endpoint; 2]) {
    let server = local(port, true).await;
    let client = local(port + 1, false).await;
    let accepting = {
        let server = server.clone();
        tokio::spawn(async move { server.accept().await.expect("open").session().await.expect("accepted") })
    };
    let dialled = tokio::time::timeout(WAIT, client.dial(server.addr())).await.expect("dial in time").expect("dial");
    let accepted = tokio::time::timeout(WAIT, accepting).await.expect("accept in time").unwrap();
    (dialled, accepted, [client, server])
}

/// An origin with a node id of its own: each side of a session is a different node.
fn origin() -> moq_net::origin::Producer {
    let (producer, driver) = moq_net::origin::Producer::new(moq_net::origin::Config::default());
    tokio::spawn(moq_net::clock::run(driver));
    producer
}

fn millis() -> moq_net::track::Info {
    moq_net::track::Info::default().with_timescale(moq_net::Timescale::MILLI)
}

fn at_ms(ms: u64) -> moq_net::Timestamp {
    moq_net::Timestamp::new(ms, moq_net::Timescale::MILLI).unwrap()
}

/// One side of a moq session: what it publishes and where what it receives lands.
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

/// A moq session each way over the pair: the dialler is the client.
async fn moq_pair(port: u16, client: &Side, server: &Side) -> (moq_net::Session, moq_net::Session, [Endpoint; 2]) {
    let (dialled, accepted, endpoints) = pair(port).await;
    let server_config = moq_net::Server::new()
        .with_versions(vdr_p2p::lite_07().into())
        .with_publisher(server.publish.consume())
        .with_subscriber(server.receive.clone());
    let accepting = tokio::spawn(async move {
        let (session, driver) = server_config.accept(kio::clock::now(), accepted).await.expect("server handshake");
        tokio::spawn(moq_net::clock::run(driver));
        session
    });
    let (session, driver) = moq_net::Client::new()
        .with_versions(vdr_p2p::lite_07().into())
        .with_url("iroh://peer/room".parse().unwrap())
        .with_publisher(client.publish.consume())
        .with_subscriber(client.receive.clone())
        .connect(kio::clock::now(), dialled)
        .await
        .expect("client handshake");
    tokio::spawn(moq_net::clock::run(driver));
    let accepted = tokio::time::timeout(WAIT, accepting).await.expect("accepted in time").unwrap();
    (session, accepted, endpoints)
}

/// Publishes a group of two frames every 20 ms on a new track, for as long as the route
/// is held, once something subscribes.
fn publish(side: &Side, broadcast: &str) -> moq_net::origin::Route {
    let route = side.publish.route(broadcast, moq_net::origin::RouteOptions::hidden()).unwrap();
    let mut track = route.broadcast().create_track("t", millis()).unwrap();
    route.announce().unwrap();
    tokio::spawn(async move {
        while track.subscription_changed().await.expect("track open").is_none() {}
        for group in 0.. {
            let start = group * 100;
            let Ok(mut producer) =
                track.append_group(moq_net::frame::Frame::new(at_ms(start), Bytes::from(format!("g{group}f0"))))
            else {
                return;
            };
            producer
                .write_frame(moq_net::frame::Frame::new(at_ms(start + 1), Bytes::from(format!("g{group}f1"))))
                .unwrap();
            producer.finish().unwrap();
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    });
    route
}

/// Reads `count` groups of the track at `broadcast` that `side` received, as group
/// numbers, checking each arrived whole and in order.
async fn read(side: &Side, broadcast: &str, count: usize) -> Vec<u64> {
    let remote = tokio::time::timeout(WAIT, side.receive.consume().follow(broadcast, None).unwrap().available())
        .await
        .expect("announced in time")
        .expect("resolves")
        .expect("a broadcast");
    let mut subscription = remote.track("t").unwrap().subscribe(None).await.expect("subscribe");
    let mut got = Vec::new();
    while got.len() < count {
        let mut group = tokio::time::timeout(WAIT, subscription.recv_group())
            .await
            .expect("a group in time")
            .expect("no error")
            .expect("not ended");
        let mut frames = Vec::new();
        while let Some(frame) = group.read_frame().await.expect("frame") {
            frames.push(String::from_utf8(frame.payload.to_vec()).unwrap());
        }
        let number: u64 = frames[0].trim_start_matches('g').split('f').next().unwrap().parse().unwrap();
        assert_eq!(frames, [format!("g{number}f0"), format!("g{number}f1")], "a whole group");
        got.push(number);
    }
    assert!(got.windows(2).all(|pair| pair[1] > pair[0]), "in order: {got:?}");
    got
}

#[tokio::test]
async fn a_dial_reaches_the_right_peer_on_lite_07() {
    let (dialled, accepted, [client, server]) = pair(15201).await;
    assert_eq!(dialled.peer(), server.id());
    assert_eq!(accepted.peer(), client.id());
    assert_eq!(dialled.protocol(), Some("moq-lite-07"));
    assert_eq!(accepted.protocol(), Some("moq-lite-07"));
    assert_eq!(dialled.address(), moq_net::transport::Address::Setup);
}

#[tokio::test]
async fn announce_subscribe_and_groups_flow_both_ways() {
    let (client, server) = (Side::new(), Side::new());
    let (session, accepted, _endpoints) = moq_pair(15203, &client, &server).await;
    assert_eq!(session.version(), vdr_p2p::lite_07());
    assert_eq!(accepted.version(), vdr_p2p::lite_07());

    let _up = publish(&client, "from-client");
    let _down = publish(&server, "from-server");
    let (at_server, at_client) = tokio::join!(read(&server, "from-client", 5), read(&client, "from-server", 5));
    assert_eq!(at_server.len(), 5);
    assert_eq!(at_client.len(), 5);
}

/// A host's refusal reaches the dialler as a refusal, with its code, not as a dropped
/// connection to dial again. The client's handshake on lite-07 does not wait for the
/// server's answer, so the refusal arrives as the session's end.
#[tokio::test]
async fn a_refusal_keeps_its_code() {
    let (dialled, accepted, _endpoints) = pair(15205).await;
    let refusing = tokio::spawn(async move {
        let handshake = moq_net::Server::new()
            .with_versions(vdr_p2p::lite_07().into())
            .handshake(kio::clock::now(), accepted)
            .await
            .expect("setup read");
        // The room's path and query reach the host, for its door check.
        assert_eq!(handshake.path(), "/room?door=wrong");
        handshake.close(moq_net::Error::Session(moq_net::SessionError::Unauthorized));
    });
    let side = Side::new();
    let (session, driver) = moq_net::Client::new()
        .with_versions(vdr_p2p::lite_07().into())
        .with_url("iroh://peer/room?door=wrong".parse().unwrap())
        .with_publisher(side.publish.consume())
        .with_subscriber(side.receive.clone())
        .connect(kio::clock::now(), dialled)
        .await
        .expect("the client side of the handshake");
    tokio::spawn(moq_net::clock::run(driver));
    let err = tokio::time::timeout(WAIT, session.closed()).await.expect("refused in time");
    tokio::time::timeout(WAIT, refusing).await.expect("in time").unwrap();
    assert!(
        matches!(err, moq_net::Error::Session(moq_net::SessionError::Unauthorized)),
        "{err:?}"
    );
}

/// A polite close reaches the other side as a close, not a failure.
#[tokio::test]
async fn a_clean_close_ends_both_sides() {
    let (client, server) = (Side::new(), Side::new());
    let (session, accepted, _endpoints) = moq_pair(15207, &client, &server).await;
    tokio::time::timeout(WAIT, session.close()).await.expect("closed in time").expect("clean close");
    let err = tokio::time::timeout(WAIT, accepted.closed()).await.expect("seen in time");
    assert!(matches!(err, moq_net::Error::Session(moq_net::SessionError::Cancel)), "{err:?}");
}

#[tokio::test]
async fn stream_codes_survive_both_ways() {
    let (dialled, accepted, _endpoints) = pair(15209).await;

    // A reset reaches the reader with its code.
    let mut send = dialled.open_uni(Default::default()).await.unwrap();
    send.write_chunk(Bytes::from_static(b"hi")).await.unwrap();
    let mut recv = accepted.accept_uni().await.unwrap();
    assert_eq!(recv.read_chunk(16).await.unwrap().unwrap(), &b"hi"[..]);
    send.reset(6);
    send.closed().await.expect("our own reset closes the stream");
    let err = loop {
        match recv.read_chunk(16).await {
            Err(err) => break err,
            Ok(Some(_)) => continue,
            Ok(None) => panic!("a reset stream read as finished"),
        }
    };
    assert_eq!(err.stream_error(), Some(6));

    // A stop reaches the writer with its code.
    let (mut send, _) = dialled.open_bi(Default::default()).await.unwrap();
    send.write_chunk(Bytes::from_static(b"x")).await.unwrap();
    let (_, mut recv) = accepted.accept_bi().await.unwrap();
    assert_eq!(recv.read_chunk(16).await.unwrap().unwrap(), &b"x"[..]);
    recv.stop(9);
    let err = tokio::time::timeout(WAIT, send.closed()).await.expect("stop in time").unwrap_err();
    assert_eq!(err.stream_error(), Some(9));

    // A finish is read as the end, and acknowledged.
    let mut send = dialled.open_uni(Default::default()).await.unwrap();
    send.write_chunk(Bytes::from_static(b"end")).await.unwrap();
    send.finish().unwrap();
    let mut recv = accepted.accept_uni().await.unwrap();
    assert_eq!(recv.read_chunk(16).await.unwrap().unwrap(), &b"end"[..]);
    assert_eq!(recv.read_chunk(16).await.unwrap(), None);
    tokio::time::timeout(WAIT, send.closed()).await.expect("ack in time").expect("finished");
}

/// A writer that goes away unfinished is never read as complete.
#[tokio::test]
async fn a_dropped_stream_is_reset() {
    let (dialled, accepted, _endpoints) = pair(15211).await;
    let mut send = dialled.open_uni(Default::default()).await.unwrap();
    send.write_chunk(Bytes::from_static(b"half")).await.unwrap();
    drop(send);
    let mut recv = accepted.accept_uni().await.unwrap();
    let ended = loop {
        match tokio::time::timeout(WAIT, recv.read_chunk(16)).await.expect("in time") {
            Ok(Some(_)) => continue,
            other => break other,
        }
    };
    assert!(ended.is_err(), "read as finished: {ended:?}");
}

/// A close code from the transport's own close reaches the peer's `closed`.
#[tokio::test]
async fn a_transport_close_carries_its_code() {
    let (dialled, accepted, _endpoints) = pair(15213).await;
    dialled.close(2, "unauthorized");
    let err = tokio::time::timeout(WAIT, accepted.closed()).await.expect("in time");
    assert_eq!(err.session_error(), Some((2, "unauthorized".to_string())));
    let ours = dialled.closed().await;
    assert_eq!(ours.close_kind(), moq_net::transport::CloseKind::Closed);
}

#[tokio::test]
async fn datagrams_go_both_ways() {
    let (dialled, accepted, _endpoints) = pair(15215).await;
    assert!(dialled.max_datagram_size() > 0);
    dialled.send_datagram(Bytes::from_static(b"ping"), Default::default()).unwrap();
    let got = tokio::time::timeout(WAIT, accepted.recv_datagram()).await.expect("in time").unwrap();
    assert_eq!(got, &b"ping"[..]);
}

/// The session reports what moq-net's stats and send budget read, and says its path is
/// direct: nothing on loopback goes through a relay.
#[tokio::test]
async fn metrics_and_the_path_are_reported() {
    let (dialled, accepted, [client, _server]) = pair(15217).await;
    let mut send = dialled.open_uni(Default::default()).await.unwrap();
    send.write_chunk(Bytes::from(vec![7u8; 256 << 10])).await.unwrap();
    send.finish().unwrap();
    let mut recv = accepted.accept_uni().await.unwrap();
    while recv.read_chunk(usize::MAX).await.unwrap().is_some() {}

    let metrics = dialled.metrics();
    assert!(metrics.rtt().is_some());
    assert!(metrics.estimated_send_rate().is_some_and(|rate| rate.as_bps() > 0));
    assert!(metrics.packets_sent().is_some_and(|sent| sent > 0));
    let wire = dialled.wire().unwrap();
    drop(metrics);
    assert_eq!(dialled.network_path(), NetworkPath::Direct);
    let traffic = client.traffic();
    assert!(traffic.direct > 256 << 10, "{traffic:?}");
    assert_eq!(traffic.relayed, 0);
    // The wire counters exist; moq-net refreshes them when its stats read them.
    let _ = wire.sent_bytes();
}

/// Observed: the dialler is not told why. With no ALPN in common the attempt simply times
/// out (bounded by the idle timeout), so a dial to an old peer, or to one that does not
/// listen, is slow to fail rather than refused.
#[tokio::test]
async fn a_peer_with_no_shared_version_is_refused() {
    let server = local(15219, true).await;
    let client = local_with(15220, false, |options| {
        options.versions = "moq-lite-06".parse::<moq_net::Version>().unwrap().into();
        options.idle_timeout = Duration::from_secs(1);
    })
    .await;
    let accepting = {
        let server = server.clone();
        tokio::spawn(async move { server.accept().await.unwrap().session().await })
    };
    let dial = tokio::time::timeout(WAIT * 3, client.dial(server.addr())).await.expect("in time");
    assert!(dial.is_err());
    assert!(tokio::time::timeout(WAIT, accepting).await.expect("in time").unwrap().is_err());
}

/// An endpoint that does not listen cannot be opened a session to: what an invisible
/// observer needs.
#[tokio::test]
async fn an_endpoint_that_does_not_listen_takes_no_sessions() {
    let quiet = local(15221, false).await;
    let client = local_with(15222, false, |options| options.idle_timeout = Duration::from_secs(1)).await;
    let dial = tokio::time::timeout(WAIT * 3, client.dial(quiet.addr())).await.expect("in time");
    assert!(dial.is_err());
}

/// A peer whose endpoint closes ends our session with a plain close, which moq-net reads
/// as the session ending, never as a refusal.
#[tokio::test]
async fn a_peer_closing_its_endpoint_ends_the_session() {
    let (dialled, accepted, [_client, server]) = pair(15223).await;
    drop(accepted);
    server.close().await;
    let err = tokio::time::timeout(WAIT, dialled.closed()).await.expect("ended in time");
    assert_eq!(err.session_error().map(|(code, _)| code), Some(0), "{err:?}");
    assert!(matches!(
        moq_net::Error::from_transport(err),
        moq_net::Error::Session(moq_net::SessionError::Cancel)
    ));
}

/// The same moq session over n0's rendezvous, dialled by id alone. Needs the internet
/// (n0's DNS lookup and relays), so it is ignored by default; run it with
/// `cargo test -p vdr-p2p -- --ignored`.
#[tokio::test]
#[ignore = "needs the internet: n0's lookup and relay servers"]
async fn a_peer_is_found_by_id_alone_through_n0() {
    let server = Endpoint::bind(Options { listen: true, ..Options::new() }).await.unwrap();
    let client = Endpoint::bind(Options::new()).await.unwrap();
    tokio::time::timeout(Duration::from_secs(30), server.online()).await.expect("online in time");
    let accepting = {
        let server = server.clone();
        tokio::spawn(async move { server.accept().await.unwrap().session().await.unwrap() })
    };
    let dialled = tokio::time::timeout(Duration::from_secs(30), client.dial(server.id()))
        .await
        .expect("found in time")
        .unwrap();
    let accepted = accepting.await.unwrap();
    assert_eq!(dialled.peer(), server.id());
    assert_eq!(accepted.peer(), client.id());
    // A session starts on the relay; a hole punch moves it to a direct path. Which one
    // it ends on depends on the network, so it is printed, not asserted.
    let session = Arc::new(dialled);
    let first = session.network_path();
    let mut last = first;
    for _ in 0..50 {
        last = session.network_path();
        if last == NetworkPath::Direct {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    eprintln!("path from the dialler: {first:?} at first, {last:?} after up to 5 s");
}

/// A session accepted holding its window back grants the peer only that much until the
/// window is raised, as moq-net raises it when a server answers SETUP.
#[tokio::test]
async fn a_held_window_grants_nothing_more_until_it_is_raised() {
    const HELD: u64 = 16 * 1024;
    let server = local(15601, true).await;
    let client = local(15602, false).await;
    let accepting = {
        let server = server.clone();
        tokio::spawn(async move { server.accept().await.expect("open").session_with(HELD).await.expect("accepted") })
    };
    let dialled = tokio::time::timeout(WAIT, client.dial(server.addr())).await.expect("dial in time").expect("dial");
    let accepted = tokio::time::timeout(WAIT, accepting).await.expect("accept in time").unwrap();

    // Nothing reads on the server, so only the credit granted lets bytes through.
    let mut send = dialled.open_uni(Default::default()).await.unwrap();
    let writing = send.write_chunk(Bytes::from(vec![7u8; 256 * 1024]));
    tokio::pin!(writing);
    assert!(
        tokio::time::timeout(Duration::from_millis(500), &mut writing).await.is_err(),
        "a held session let more than its window through"
    );

    let mut raised = moq_net::transport::Limits::default();
    raised.receive_window = std::num::NonZeroU64::new(4 << 20);
    accepted.set_limits(raised).expect("the window can be raised");
    tokio::time::timeout(WAIT, writing).await.expect("the raised window lets the rest through").unwrap();
    drop(accepted);
}
