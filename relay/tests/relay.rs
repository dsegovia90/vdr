//! The relay in process, with clients over its peer-to-peer listener and over QUIC.
//!
//! Everything is on 127.0.0.1: the relay's endpoint is `Rendezvous::Local` and each
//! client dials it at its bound address, the auth server is in process on loopback, and
//! nothing outside is asked anything. Clients are moq-tokio's, dialling `iroh://` through
//! the same custom-transport hook the app uses.

use std::{
    net::SocketAddr,
    path::PathBuf,
    sync::Once,
    time::Duration,
};

use bytes::Bytes;
use moq_relay::Relay;
use moq_tokio::custom;
use vdr_p2p::{Endpoint, Key, Options, PeerAddr, PeerId, Rendezvous};
use vdr_relay::{Listener, listener};

const WAIT: Duration = Duration::from_secs(20);

fn at(port: u16) -> SocketAddr {
    SocketAddr::from(([127, 0, 0, 1], port))
}

fn crypto() {
    static ONCE: Once = Once::new();
    ONCE.call_once(moq_tokio::crypto::install_default);
}

fn folder(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("vdr-relay-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// An auth server in process on `port`, as `moq auth serve --key <public key>` runs, and
/// the key its tokens are signed with.
async fn auth_server(port: u16) -> (url::Url, moq_auth::Key) {
    let dir = folder(&format!("auth-{port}"));
    let key = moq_auth::Key::generate(moq_auth::Algorithm::ES256, Some(moq_auth::KeyId::random())).unwrap();
    let public = dir.join("public.jwk");
    key.public().unwrap().to_file(&public).unwrap();
    let mut policy = moq_auth::serve::Policy::default();
    policy.keys = Some(moq_auth::serve::Keys::File(public));
    let server = moq_auth::serve::Server::new(policy).unwrap();
    let listener = tokio::net::TcpListener::bind(at(port)).await.unwrap();
    tokio::spawn(async move { server.serve(listener).await });
    (format!("http://127.0.0.1:{port}/").parse().unwrap(), key)
}

/// A token for the room `room`, publishing and subscribing to all of it.
fn token(key: &moq_auth::Key, room: &str, change: impl FnOnce(moq_auth::Claims) -> moq_auth::Claims) -> String {
    let claims = moq_auth::Claims::default()
        .with_root(room)
        .with_publish([moq_auth::Prefix::all()])
        .with_subscribe([moq_auth::Prefix::all()]);
    key.sign(&change(claims)).unwrap()
}

/// A relay serving QUIC and plain HTTP on `port` (UDP and TCP), and the peer-to-peer
/// listener on `port + 1`, with `auth` for its `[auth]`.
struct Running {
    addr: PeerAddr,
    port: u16,
    trigger: moq_relay::shutdown::Trigger,
    run: tokio::task::JoinHandle<anyhow::Result<()>>,
}

async fn start(port: u16, auth: impl FnOnce(&mut moq_relay::Config)) -> Running {
    crypto();
    let mut config = moq_relay::Config::default();
    config.listen.bind = Some(moq_tokio::listen::Bind::Addr(at(port)));
    config.listen.tls.generate = vec!["localhost".into()];
    // The certificate's fingerprint, which an `http://` client fetches to pin it.
    config.web.http.listen = Some(at(port));
    auth(&mut config);
    let relay = Relay::load(config).await.expect("relay loads").with_signals(false);
    let listener = Listener::bind(
        &relay,
        listener::Options {
            key: Key::Throwaway,
            rendezvous: Rendezvous::Local,
            bind: Some(at(port + 1)),
        },
    )
    .await
    .expect("listener binds");
    let addr = listener.addr();
    let trigger = relay.shutdown_trigger().clone();
    let ready = relay.ready();
    let run = tokio::spawn(relay.run());
    ready.wait().await.expect("relay serves");
    tokio::spawn(listener.serve());
    Running { addr, port, trigger, run }
}

fn public(config: &mut moq_relay::Config) {
    config.auth.public = vec![moq_auth::Prefix::all()];
}

fn origin() -> moq_net::origin::Producer {
    let (producer, driver) = moq_net::origin::Producer::new(moq_net::origin::Config::default());
    tokio::spawn(moq_net::clock::run(driver));
    producer
}

/// One client: what it publishes and where what it receives lands.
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

/// A moq-tokio client offering moq-lite-07, its `iroh://` dials answered from a local
/// endpoint on `port` at the relay's bound address, as the app answers them.
async fn client(side: &Side, port: u16, relay: &PeerAddr) -> moq_tokio::Client {
    let mut config = moq_tokio::connect::Config::default();
    config.version = vec![vdr_p2p::lite_07()];
    config.bind = Some(at(0));
    let (dialer, mut dials) = custom::Dialer::new();
    let mut options = Options::new();
    options.rendezvous = Rendezvous::Local;
    options.bind = Some(at(port));
    let endpoint = Endpoint::bind(options).await.expect("client endpoint");
    let direct = relay.direct.clone();
    tokio::spawn(async move {
        while let Some(dial) = dials.next().await {
            let endpoint = endpoint.clone();
            let direct = direct.clone();
            tokio::spawn(async move {
                let id: PeerId = dial.url().host_str().expect("an id").parse().expect("a peer id");
                match endpoint.dial(PeerAddr { id, direct }).await {
                    Ok(session) => dial.connect(session),
                    Err(err) => dial.refuse(std::io::Error::other(err)),
                }
            });
        }
        // Once the client is closed: an endpoint dropped without closing sends its peers
        // nothing, and they would wait out their idle timeout.
        endpoint.close().await;
    });
    config
        .init(Default::default())
        .expect("client")
        .with_dialer("iroh", dialer)
        .with_publisher(side.publish.consume())
        .with_subscriber(side.receive.clone())
        .with_reconnect(false)
}

fn over_p2p(relay: &Running, rest: &str) -> url::Url {
    format!("iroh://{}{rest}", relay.addr.id).parse().unwrap()
}

fn over_quic(relay: &Running, rest: &str) -> url::Url {
    format!("http://127.0.0.1:{}{rest}", relay.port).parse().unwrap()
}

/// Connects, or the error the attempt ended with.
async fn connect(client: &moq_tokio::Client, url: url::Url) -> Result<moq_tokio::Connection, moq_tokio::Error> {
    let connection = client.connect(url);
    tokio::time::timeout(WAIT, std::future::IntoFuture::into_future(connection))
        .await
        .expect("an answer in time")
}

fn millis() -> moq_net::track::Info {
    moq_net::track::Info::default().with_timescale(moq_net::Timescale::MILLI)
}

/// Publishes a one-frame group every 20 ms on track `t` once something subscribes.
fn publish(side: &Side, broadcast: &str) -> moq_net::origin::Route {
    let route = side.publish.route(broadcast, moq_net::origin::RouteOptions::default()).unwrap();
    let mut track = route.broadcast().create_track("t", millis()).unwrap();
    route.announce().unwrap();
    tokio::spawn(async move {
        while track.subscription_changed().await.expect("track open").is_none() {}
        for group in 0u64.. {
            let at = moq_net::Timestamp::new(group * 100, moq_net::Timescale::MILLI).unwrap();
            let frame = moq_net::frame::Frame::new(at, Bytes::from(format!("g{group}")));
            if track.append_group(frame).map(|group| group.finish()).is_err() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    });
    route
}

/// Reads `count` groups of track `t` of `broadcast` as `side` received it.
async fn read(side: &Side, broadcast: &str, count: usize) {
    let remote = tokio::time::timeout(WAIT, side.receive.consume().follow(broadcast, None).unwrap().available())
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

/// What a session over each listener sees of a room is the same room: a publisher over
/// the peer-to-peer listener reaches a viewer over QUIC and one over peer to peer, and
/// a publisher over QUIC reaches the peer-to-peer viewer.
#[tokio::test(flavor = "multi_thread")]
async fn a_room_is_one_room_over_either_listener() {
    let relay = start(15620, public).await;

    let alice = Side::new();
    let alice_client = client(&alice, 15622, &relay.addr).await;
    let _alice = connect(&alice_client, over_p2p(&relay, "/room")).await.expect("alice over p2p");
    let _route = publish(&alice, "alice");

    let bob = Side::new();
    let bob_client = client(&bob, 15623, &relay.addr).await;
    let _bob = connect(&bob_client, over_quic(&relay, "/room")).await.expect("bob over quic");
    let _bob_route = publish(&bob, "bob");

    let carol = Side::new();
    let carol_client = client(&carol, 15624, &relay.addr).await;
    let _carol = connect(&carol_client, over_p2p(&relay, "/room")).await.expect("carol over p2p");

    read(&bob, "alice", 5).await;
    read(&carol, "alice", 5).await;
    read(&carol, "bob", 5).await;
    read(&alice, "bob", 5).await;

    // Rooms are paths, whichever listener: another room sees none of this one.
    let dave = Side::new();
    let dave_client = client(&dave, 15625, &relay.addr).await;
    let _dave = connect(&dave_client, over_p2p(&relay, "/other")).await.expect("dave over p2p");
    let mut follow = dave.receive.consume().follow("alice", None).unwrap();
    match tokio::time::timeout(Duration::from_secs(1), follow.available()).await {
        Err(_) | Ok(Ok(None)) => {}
        Ok(other) => panic!("another room saw alice: {:?}", other.map(|found| found.is_some())),
    }

    relay.trigger.start();
}

fn unauthorized(result: Result<moq_tokio::Connection, moq_tokio::Error>) -> bool {
    matches!(result.map(drop).map_err(|err| err.connect_error()), Err(Some(moq_tokio::ConnectError::Unauthorized)))
}

/// A token in the link's query is checked exactly as over QUIC: a valid one joins over
/// either listener, and a forged one or none is refused at once, with the unauthorized
/// code the client reads as a refusal rather than a failure to retry.
#[tokio::test(flavor = "multi_thread")]
async fn a_token_is_checked_as_over_quic() {
    let (auth, key) = auth_server(15630).await;
    let relay = start(15631, |config| config.auth.url = Some(auth)).await;
    let (_, forger) = auth_server(15633).await;
    let good = token(&key, "room", |claims| claims);
    let forged = token(&forger, "room", |claims| claims);
    let elsewhere = token(&key, "other", |claims| claims);

    for (over, port) in [(over_p2p as fn(&Running, &str) -> url::Url, 15634), (over_quic, 15635)] {
        let side = Side::new();
        let client = client(&side, port, &relay.addr).await;
        let joined = connect(&client, over(&relay, &format!("/room?jwt={good}"))).await;
        assert!(joined.is_ok(), "a valid token: {:?}", joined.err());
        drop(joined);

        for (why, rest) in [
            ("a forged token", format!("/room?jwt={forged}")),
            ("another room's token", format!("/room?jwt={elsewhere}")),
            ("no token", "/room".to_string()),
        ] {
            let started = std::time::Instant::now();
            let result = connect(&client, over(&relay, &rest)).await;
            assert!(unauthorized(result), "{why} was not refused as unauthorized");
            assert!(started.elapsed() < Duration::from_secs(5), "{why} took {:?} to refuse", started.elapsed());
        }
        client.close().await;
    }
    relay.trigger.start();
}

/// A grant that caps a bitrate is refused over the peer-to-peer listener, which has no
/// pacer to hold the session to it, and admitted over QUIC, which has. The client is told
/// "unauthorized", as for a bad token.
#[tokio::test(flavor = "multi_thread")]
async fn a_capped_grant_is_refused_over_peer_to_peer_only() {
    let (auth, key) = auth_server(15640).await;
    let relay = start(15641, |config| config.auth.url = Some(auth)).await;
    let capped = token(&key, "room", |claims| claims.with_subscribe_rate(moq_auth::Rate::from_bps(2_000_000).unwrap()));

    let side = Side::new();
    let client = client(&side, 15643, &relay.addr).await;
    let over_quic = connect(&client, over_quic(&relay, &format!("/room?jwt={capped}"))).await;
    assert!(over_quic.is_ok(), "over quic: {:?}", over_quic.err());
    drop(over_quic);
    let over_p2p = connect(&client, over_p2p(&relay, &format!("/room?jwt={capped}"))).await;
    // Said to the client as any refusal is: the relay's log has the reason.
    assert!(unauthorized(over_p2p), "a capped grant was not refused over peer to peer");
    client.close().await;
    relay.trigger.start();
}

/// A drain sends every peer-to-peer session a GOAWAY, turns new peers away, and ends
/// once they have left.
#[tokio::test(flavor = "multi_thread")]
async fn a_drain_sends_a_goaway_and_ends_when_the_peers_leave() {
    let relay = start(15650, public).await;
    let mut options = Options::new();
    options.rendezvous = Rendezvous::Local;
    options.bind = Some(at(15652));
    let endpoint = Endpoint::bind(options).await.unwrap();
    let dialled = endpoint.dial(relay.addr.clone()).await.expect("dial");
    let (session, driver) = moq_net::Client::new()
        .with_versions(vdr_p2p::lite_07().into())
        .with_url("iroh://relay/room".parse().unwrap())
        .connect(kio::clock::now(), dialled)
        .await
        .expect("handshake");
    tokio::spawn(moq_net::clock::run(driver));

    relay.trigger.start();
    let draining = session.draining();
    let goaway = tokio::time::timeout(WAIT, kio::wait(|waiter| draining.poll(waiter))).await.expect("a GOAWAY in time");
    assert!(goaway.is_ok(), "the session closed without a GOAWAY: {:?}", goaway.err());

    // A peer arriving mid-drain is served and told to go at once, as the relay's own
    // listeners do.
    let late = endpoint.dial(relay.addr.clone()).await.expect("dial mid-drain");
    let (late, driver) = moq_net::Client::new()
        .with_versions(vdr_p2p::lite_07().into())
        .with_url("iroh://relay/room".parse().unwrap())
        .connect(kio::clock::now(), late)
        .await
        .expect("handshake mid-drain");
    tokio::spawn(moq_net::clock::run(driver));
    let draining = late.draining();
    let goaway = tokio::time::timeout(WAIT, kio::wait(|waiter| draining.poll(waiter))).await.expect("a GOAWAY in time");
    assert!(goaway.is_ok(), "the late session closed without a GOAWAY: {:?}", goaway.err());
    late.abort(moq_net::Error::Session(moq_net::SessionError::Cancel));

    // The relay waits for us; once we go, it ends well before its deadline.
    assert!(!relay.run.is_finished());
    session.abort(moq_net::Error::Session(moq_net::SessionError::Cancel));
    let ended = tokio::time::timeout(Duration::from_secs(5), relay.run).await.expect("the relay ended once we left");
    ended.unwrap().expect("a clean end");
    endpoint.close().await;
}

/// The binary prints its id on stdout, refuses a key file others can read, logs no token
/// a client presented, and drains and exits cleanly on SIGTERM.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn the_binary_prints_its_id_and_keeps_tokens_out_of_its_log() {
    use std::{io::BufRead as _, os::unix::fs::PermissionsExt as _, process::Stdio};

    let dir = folder("binary");
    let key = dir.join("relay.key");
    let relay = |key: &std::path::Path| {
        std::process::Command::new(env!("CARGO_BIN_EXE_vdr-relay"))
            .args(["--listen", "127.0.0.1:15660", "--listen-tls-generate", "localhost", "--auth-public", ""])
            .args(["--p2p-local", "--p2p-bind", "127.0.0.1:15661", "--p2p-key"])
            .arg(key)
            .env("RUST_LOG", "debug")
            .env_remove("MOQ_LOG_LEVEL")
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap()
    };

    std::fs::write(&key, "000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f").unwrap();
    std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o644)).unwrap();
    let refused = relay(&key).wait_with_output().unwrap();
    assert!(!refused.status.success(), "a key others can read was used");
    std::fs::remove_file(&key).unwrap();

    let mut child = relay(&key);
    let mut stdout = std::io::BufReader::new(child.stdout.take().unwrap());
    let mut line = String::new();
    stdout.read_line(&mut line).unwrap();
    let id: PeerId = line.trim().strip_prefix("peer-to-peer id ").expect("the id line").parse().expect("an id");
    let mode = std::fs::metadata(&key).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600, "the key file was made private");

    // A public relay refuses a session presenting a token; what matters is where it goes.
    const SECRET: &str = "eyJzZWNyZXQi.c2VjcmV0LXRva2Vu.c2lnbmF0dXJlLXNlY3JldA";
    let relay_addr = PeerAddr {
        id,
        direct: vec![at(15661)],
    };
    tokio::time::sleep(Duration::from_millis(300)).await;
    let side = Side::new();
    let client = client(&side, 15662, &relay_addr).await;
    let url: url::Url = format!("iroh://{id}/room?jwt={SECRET}").parse().unwrap();
    let _ = connect(&client, url).await;
    let joined = connect(&client, format!("iroh://{id}/room").parse().unwrap()).await;
    assert!(joined.is_ok(), "a public room over peer to peer: {:?}", joined.err());
    drop(joined);
    client.close().await;

    let stopping = std::time::Instant::now();
    let term = std::process::Command::new("kill").args(["-TERM", &child.id().to_string()]).status().unwrap();
    assert!(term.success());
    let output = tokio::task::spawn_blocking(move || child.wait_with_output()).await.unwrap().unwrap();
    assert!(output.status.success(), "exit after SIGTERM: {:?}", output.status);
    // Nobody is left to drain, so it does not wait out its ten-second window.
    assert!(stopping.elapsed() < Duration::from_secs(5), "took {:?} to stop", stopping.elapsed());
    let log = String::from_utf8_lossy(&output.stderr);
    assert!(log.contains("negotiated"), "no session in the log:\n{log}");
    assert!(!log.contains(SECRET) && !log.contains("c2VjcmV0LXRva2Vu"), "a token reached the log");
    let _ = std::fs::remove_dir_all(&dir);
}
