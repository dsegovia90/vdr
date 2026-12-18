//! Who is in a room, read without joining it: the network half of
//! `vdr --who` (`crate::who` is the rest).
//!
//! **A session that subscribes and never publishes.** Membership is what a
//! call reads it from: the announcements of each person's control broadcast
//! (`<id>/control`) and camera (`<id>/camera.hang`), parsed by the call's own
//! [`controller_of`] and [`participant_of`]. Who they are is read with the
//! call's own presence reader, [`listen`], into an entry of their own, so a
//! name is cleaned by `name::clean` exactly as on a tile. Nothing is
//! published: the session has no publisher origin at all, so there is no
//! broadcast of ours for anyone's announcements to carry, and a member's app,
//! which knows people only by what is announced, has nothing to show as a
//! join or a leave. Subscribing to someone's presence is not seen by them
//! either: through a relay it is the relay that subscribes, once for everyone,
//! and nothing in the app acts on who reads that track (the routes track is
//! the one that waits to be read, and it is not asked for here).
//!
//! **No identity of ours.** An `http(s)` relay is dialled over plain QUIC,
//! which needs no key. An `iroh://` one needs an endpoint, and gets a fresh
//! random key for this run alone: never the app's saved key, so it cannot be
//! taken for the running app's session, nor clash with it on the relay.
//!
//! **One dial, no redialling.** The app redials a dropped session for thirty
//! seconds, which is also how long a refused token takes to be said there.
//! Here the first failure is the answer, and the caller's timeout bounds a
//! relay that never answers at all.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures_util::StreamExt as _;

use super::{Abort, Asked, PeerStats, controller_of, is_refusal, listen, participant_of};
use crate::who::{Person, Settle};

/// The most a goodbye to the relay may add to the answer: a close waits on
/// the far side, which may be the thing that is not answering.
const CLOSE_WITHIN: Duration = Duration::from_millis(300);

/// Why the room could not be read. Said to the person on stderr.
#[derive(Debug, PartialEq)]
pub(crate) enum Untold {
    /// The relay or the host answered and turned us away.
    Refused,
    /// The session could not be made, or ended before the room was read.
    Failed(String),
    /// Nothing decisive within the timeout.
    NoAnswer,
}

impl std::fmt::Display for Untold {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Refused => f.write_str("the room refused this link: its token or door is missing, expired, or for another room"),
            Self::Failed(why) => write!(f, "could not reach the room: {why}"),
            Self::NoAnswer => f.write_str(
                "no answer from the room within the timeout (a relay can take 30 s to refuse a token; try a longer --timeout to tell)",
            ),
        }
    }
}

/// How long to watch.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Timing {
    pub settle: Duration,
    pub patience: Duration,
    pub timeout: Duration,
}

/// Reads who is in the room at `url`, dialling it with a client of its own.
pub(crate) async fn who(url: url::Url, timing: Timing) -> Result<Vec<Person>, Untold> {
    // Refused before anything is bound, as the app refuses to join one.
    if super::super::p2p::refused_relay(&url) {
        return Err(Untold::Failed(super::super::p2p::NO_IROH_RELAYS.to_string()));
    }
    let mut config = moq_tokio::client::Config::default();
    config.quic.idle_timeout = Some(super::IDLE_TIMEOUT.into());
    if url.scheme() != "iroh" {
        let client = config.clone().init().map_err(|error| Untold::Failed(format!("could not build a client: {error:#}")))?;
        return read(client, url, timing).await;
    }
    // A throwaway key, never the app's identity file, and an endpoint that
    // takes no sessions: nobody can reach this run, only it them.
    let p2p = super::super::p2p::P2p::bind(super::super::p2p::Setup {
        key: vdr_p2p::Key::Throwaway,
        rendezvous: vdr_p2p::Rendezvous::N0,
        listen: false,
        bind: None,
    })
    .await
    .map_err(Untold::Failed)?;
    let client = p2p.client(&config).map_err(Untold::Failed)?;
    let read = read(client, url, timing).await;
    let _ = tokio::time::timeout(CLOSE_WITHIN, p2p.close()).await;
    read
}

/// The reading itself, on a client the caller built: the app's, or a test's
/// over a local socket.
pub(crate) async fn read(client: moq_tokio::Client, url: url::Url, timing: Timing) -> Result<Vec<Person>, Untold> {
    let deadline = Instant::now() + timing.timeout;
    let inbound = moq_tokio::origin::spawn();
    // Taken before the dial, so the room's first announcements land in it.
    let mut announced = inbound.consume().announced();
    // Subscriber only: no publisher origin, so nothing of ours can be
    // announced to the room.
    let client = client.with_subscriber(inbound.clone()).with_reconnect(false);
    let connection = client.connect(url);

    let up = tokio::select! {
        up = std::future::IntoFuture::into_future(connection.clone()) => up,
        () = tokio::time::sleep_until(deadline.into()) => {
            drop(connection);
            let _ = tokio::time::timeout(CLOSE_WITHIN, client.close()).await;
            return Err(Untold::NoAnswer);
        }
    };
    let connection = match up {
        Ok(connection) => connection,
        Err(error) => return Err(untold(&error)),
    };

    let mut settle = Settle::new(timing.settle, timing.patience);
    settle.connected(Instant::now());
    let mut room = Room::default();
    // Their goodbyes, from the presence readers.
    let (saying, mut said) = futures_channel::mpsc::unbounded::<String>();
    // A throwaway entry of our own for what presence asks of us. Our id is
    // empty, which no request names, so nobody can invite or mute us.
    let asked = Asked {
        me: String::new(),
        rooms: super::audio::Rooms {
            local: Arc::new(PeerStats::default()),
            controls: Arc::default(),
        },
        seen: Arc::default(),
    };
    // How many presences have been heard, so the first word from each
    // counts as a change.
    let mut heard = 0;
    let mut poll = tokio::time::interval(Duration::from_millis(50));

    let outcome = loop {
        let now = Instant::now();
        let all_heard = room.heard() == room.present.len();
        if settle.done(now, all_heard) {
            break Ok(());
        }
        if now >= deadline {
            break if settle.tellable(now) { Ok(()) } else { Err(Untold::NoAnswer) };
        }
        tokio::select! {
            update = announced.next() => match update {
                Some(update) => {
                    if room.take(update, &inbound, &saying, &asked).await {
                        settle.changed(Instant::now());
                    }
                }
                None => break Err(Untold::Failed("the session ended".to_string())),
            },
            goodbye = said.next() => {
                if let Some(id) = goodbye {
                    room.left(&id);
                    settle.changed(Instant::now());
                }
            }
            closed = connection.closed() => break Err(match closed {
                Err(error) => untold(&error),
                Ok(()) => Untold::Failed("the session ended".to_string()),
            }),
            _ = poll.tick() => {
                let now_heard = room.heard();
                if now_heard != heard {
                    heard = now_heard;
                    settle.changed(Instant::now());
                }
            }
        }
    };
    let people = room.people();
    drop(room);
    drop(connection);
    // Says goodbye to the relay now, rather than leaving it to time the
    // session out.
    let _ = tokio::time::timeout(CLOSE_WITHIN, client.close()).await;
    outcome.map(|()| people)
}

/// What a session's ending says, in our words.
fn untold(error: &moq_tokio::Error) -> Untold {
    let text = format!("{error:#}");
    if error.connect_error().is_some() || is_refusal(&text) {
        Untold::Refused
    } else {
        Untold::Failed(scrub(&text))
    }
}

/// Blanks the value of every secret parameter (`jwt=`, `door=`, `host=`) in
/// an error's text before it is printed. The transport's errors can quote a
/// URL (a failed certificate fetch quotes the one it asked, read in
/// moq-tokio's `noq.rs`), and whether that ever carries the room's query is
/// not something to find out on someone's terminal.
fn scrub(text: &str) -> String {
    let mut out = text.to_string();
    for key in super::SECRET_PARAMS {
        let marker = format!("{key}=");
        let mut from = 0;
        while let Some(at) = out[from..].find(&marker) {
            let start = from + at + marker.len();
            let end = out[start..]
                .find(|c: char| c == '&' || c == '#' || c == ')' || c == '"' || c == '\'' || c.is_whitespace())
                .map_or(out.len(), |len| start + len);
            out.replace_range(start..end, "redacted");
            from = start + "redacted".len();
        }
    }
    out
}

/// Everyone announced so far, and their presence readers.
#[derive(Default)]
struct Room {
    /// Each control broadcast's owner, their entry, and the reader filling it.
    present: BTreeMap<String, (Arc<PeerStats>, Abort)>,
    /// Who has a camera broadcast: a build that announces one without a
    /// control broadcast is still someone in the room.
    cameras: BTreeSet<String>,
    /// Who said goodbye: gone, whatever is still announced for them.
    gone: HashSet<String>,
}

impl Room {
    /// Takes in one announcement. Returns whether the room changed.
    async fn take(
        &mut self,
        update: moq_net::announce::Event,
        inbound: &moq_net::origin::Producer,
        saying: &futures_channel::mpsc::UnboundedSender<String>,
        asked: &Asked,
    ) -> bool {
        let (update, active) = match update {
            moq_net::announce::Event::Present(update) => (update, true),
            moq_net::announce::Event::Absent(update) => (update, false),
            _ => return false,
        };
        let path = update.prefix.as_str().to_string();
        if let Some(id) = controller_of(&path) {
            let id = id.to_string();
            if !active {
                return self.present.remove(&id).is_some();
            }
            if self.gone.contains(&id) {
                return false;
            }
            let broadcast = match inbound.consume().request(path.as_str(), None).await {
                Ok(broadcast) => broadcast,
                Err(error) => {
                    tracing::debug!("could not open {id}'s presence: {error:#}");
                    return false;
                }
            };
            let stats = Arc::new(PeerStats::default());
            let reader = Abort(tokio::spawn(listen(
                inbound.consume(),
                broadcast,
                id.clone(),
                saying.clone(),
                stats.clone(),
                asked.clone(),
                None,
            )));
            // A bounce's new route: the old reader goes, the new one reads.
            self.present.insert(id, (stats, reader));
            return true;
        }
        if let Some(id) = participant_of(&path) {
            return if active { self.cameras.insert(id.to_string()) } else { self.cameras.remove(id) };
        }
        false
    }

    fn left(&mut self, id: &str) {
        self.present.remove(id);
        self.gone.insert(id.to_string());
    }

    /// How many of those present have said who they are.
    fn heard(&self) -> usize {
        self.present.values().filter(|(stats, _)| stats.heard()).count()
    }

    /// Everyone here, as their presence describes them, in print order.
    fn people(&self) -> Vec<Person> {
        let ids: BTreeSet<&String> = self.present.keys().chain(self.cameras.iter()).filter(|id| !self.gone.contains(*id)).collect();
        let mut people: Vec<Person> = ids
            .into_iter()
            .map(|id| match self.present.get(id) {
                Some((stats, _)) if stats.heard() => Person {
                    id: id.clone(),
                    name: stats.name(),
                    camera: Some(stats.camera_on()),
                    mic: Some(stats.mic_on()),
                    sharing: Some(stats.sharing()),
                    subroom: stats.room(),
                    hosting: Some(stats.hosts_room()),
                },
                _ => Person::unheard(id),
            })
            .collect();
        crate::who::sort(&mut people);
        people
    }
}

/// Reading a room over a real local socket: raw QUIC to 127.0.0.1, members
/// wired as a call wires them (a control broadcast its announcer keeps
/// saying, a camera, and the call's own attendance loop). No camera,
/// microphone or iroh.
#[cfg(test)]
mod tests {
    use super::super::super::ParticipantEvent;
    use super::super::{Presence, Said, State, accept, announce, camera_path, control_path, door, say, PRESENCE};
    use super::*;

    fn crypto() {
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    }

    fn id(c: char) -> String {
        std::iter::repeat_n(c, 64).collect()
    }

    /// Short, so the tests are quick; the shape is the app's.
    const TIMING: Timing = Timing {
        settle: Duration::from_millis(300),
        patience: Duration::from_millis(1500),
        timeout: Duration::from_secs(5),
    };

    /// A client as `who` builds one, minus iroh, sending from the loopback
    /// address the servers listen on (see `sessions`' socket tests for why).
    fn client() -> moq_tokio::Client {
        crypto();
        let mut config = moq_tokio::client::Config::default();
        config.connect.bind = Some(std::net::SocketAddr::from((std::net::Ipv4Addr::LOCALHOST, 0)));
        config.connect.tls.insecure = Some(true);
        config.init().unwrap()
    }

    /// A relay room: one shared origin served on a local port, through the
    /// call's own accept loop, behind `door` if given.
    async fn relay(door: Option<door::Hosting>) -> (moq_net::origin::Producer, u16, Abort) {
        crypto();
        let shared = crate::net::testing::relaying();
        let mut config = moq_tokio::server::Config::default();
        config.listen.bind = Some(moq_tokio::listen::Bind::Addr(([127, 0, 0, 1], 0).into()));
        config.listen.tls.generate = vec!["localhost".to_string()];
        config.publisher = Some(shared.consume());
        config.subscriber = Some(shared.clone());
        let server = config.init().unwrap().bind().await.unwrap();
        let port = server.local_addr().unwrap().port();
        let (accepting, _) = accept(server, door, None, Arc::new(super::super::Metrics::default()), None, None, None);
        (shared, port, accepting)
    }

    fn url(port: u16, room: &str) -> url::Url {
        format!("moqt://localhost:{port}/{room}").parse().unwrap()
    }

    /// Someone in the room, as a call has them.
    struct Member {
        /// Every id their attendance loop gave a tile.
        tiles: futures_channel::mpsc::UnboundedReceiver<ParticipantEvent>,
        _connection: moq_tokio::Connecting,
        presence: Arc<std::sync::Mutex<Said>>,
        _control: moq_net::origin::Route,
        _camera: moq_net::origin::Route,
        _announcing: Abort,
        _attending: Abort,
    }

    fn member(port: u16, me: &str, local: PeerStats) -> Member {
        use super::super::{Reports, Routing, attend};
        let local = Arc::new(local);
        let outbound = crate::net::testing::relaying();
        let control = outbound.route(control_path(me), moq_net::origin::RouteOptions::hidden()).unwrap();
        let track = control.broadcast().create_track(PRESENCE, None).unwrap();
        let presence = Arc::new(std::sync::Mutex::new(Said::new(track)));
        say(&presence, Presence::here(&local));
        control.announce().unwrap();
        let announcing = Abort(tokio::spawn(announce(presence.clone(), local.clone())));
        let camera = outbound.route(camera_path(me), moq_net::origin::RouteOptions::default()).unwrap();
        let inbound = crate::net::testing::relaying();
        let connection = client()
            .with_publisher(outbound.consume())
            .with_subscriber(inbound.clone())
            .connect(url(port, "room"));
        let (participants, tiles) = futures_channel::mpsc::unbounded();
        let reports = Reports {
            status: futures_channel::mpsc::unbounded().0,
            participants,
            hangup: futures_channel::mpsc::unbounded().0,
            metrics: Arc::new(super::super::Metrics::default()),
            in_room: true,
            rooms: super::super::audio::Rooms {
                local: local.clone(),
                controls: Arc::default(),
            },
            news: None,
            routing: Routing {
                guests: Arc::default(),
                ours: inbound.node().get(),
                far: None,
            },
        };
        let attending = Abort(tokio::spawn(attend(inbound.consume(), me.to_string(), reports, None)));
        Member {
            tiles,
            presence,
            _connection: connection,
            _control: control,
            _camera: camera,
            _announcing: announcing,
            _attending: attending,
        }
    }

    /// Takes every tile `member` has been given so far.
    fn tiles(member: &mut Member) -> Vec<String> {
        let mut ids = Vec::new();
        while let Ok(event) = member.tiles.try_recv() {
            if let ParticipantEvent::Joined { id, .. } = event {
                ids.push(id);
            }
        }
        ids
    }

    /// Waits until `member` has a tile for each of `ids`.
    async fn sees(member: &mut Member, ids: &[String]) {
        let mut seen = std::collections::HashSet::new();
        tokio::time::timeout(Duration::from_secs(5), async {
            while !ids.iter().all(|id| seen.contains(id)) {
                if let Some(ParticipantEvent::Joined { id, .. }) = member.tiles.next().await {
                    seen.insert(id);
                }
            }
        })
        .await
        .unwrap_or_else(|_| panic!("saw only {seen:?}"));
    }

    fn named(name: &str) -> PeerStats {
        let local = PeerStats::default();
        local.set_name(Some(name.to_string()));
        local
    }

    const BACKUP_TOKEN: &str = "eyJhbGciOiJIUzI1NiJ9.who-secret.sig";

    #[tokio::test(flavor = "multi_thread")]
    async fn three_members_are_read_with_their_names_and_never_see_the_reader() {
        let (relay_origin, port, _relaying) = relay(None).await;
        let ana = named("  Ana\u{202E} ");
        ana.set_room(Some("Kitchen".to_string()));
        // Ana holds a backup relay and says so, link and token: the reader
        // must neither show it nor dial it.
        ana.set_backups_said(vec![format!("https://backup.example.com:4444/room?jwt={BACKUP_TOKEN}")]);
        let bo = named("Bo");
        bo.set_camera(false);
        bo.set_mic(false);
        let mut a = member(port, &id('a'), ana);
        let mut b = member(port, &id('b'), bo);
        let mut c = member(port, &id('c'), PeerStats::default());
        sees(&mut a, &[id('b'), id('c')]).await;
        sees(&mut b, &[id('a'), id('c')]).await;
        sees(&mut c, &[id('a'), id('b')]).await;
        // Every path the relay is offered while the reader is there, taken
        // as it comes: a cursor read afterwards would not show one that came
        // and went.
        let offered = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let mut at_relay = relay_origin.consume().announced();
        let _watching = Abort(tokio::spawn({
            let offered = offered.clone();
            async move {
                while let Some(update) = at_relay.next().await {
                    if let Some((path, _)) = crate::net::testing::listed(&update) {
                        offered.lock().unwrap().push(path.to_string());
                    }
                }
            }
        }));

        let people = read(client(), url(port, "room"), TIMING).await.expect("the room is read");

        let ids: Vec<&str> = people.iter().map(|person| person.id.as_str()).collect();
        assert_eq!(people.len(), 3, "{people:?}");
        assert_eq!(ids, [id('a'), id('b'), id('c')].iter().map(String::as_str).collect::<Vec<_>>(), "Ana, Bo, then cccccccc");
        let ana = &people[0];
        assert_eq!(ana.name.as_deref(), Some("Ana"), "cleaned as on a tile");
        assert_eq!(ana.subroom.as_deref(), Some("Kitchen"));
        // Her microphone is on, but said off while this build sends none.
        let mic = Some(crate::net::audio::MICROPHONE_SENT);
        assert_eq!((ana.camera, ana.mic, ana.sharing, ana.hosting), (Some(true), mic, Some(false), Some(false)));
        let bo = &people[1];
        assert_eq!((bo.name.as_deref(), bo.camera, bo.mic), (Some("Bo"), Some(false), Some(false)));
        assert_eq!(people[2].name, None);
        assert_eq!(crate::who::text(&people), format!("3 people\nAna\nBo\n{}\n", crate::name::short(&id('c'))));
        for said in [crate::who::text(&people), crate::who::json(&people), format!("{people:?}")] {
            assert!(!said.contains(BACKUP_TOKEN) && !said.contains("backup.example.com") && !said.contains("4444"), "{said}");
        }

        // Long enough for anything the reader had announced to have arrived.
        tokio::time::sleep(Duration::from_millis(500)).await;
        let members = [id('a'), id('b'), id('c')];
        for path in offered.lock().unwrap().iter() {
            assert!(members.iter().any(|member| path.starts_with(member.as_str())), "the relay was offered {path}");
        }
        for member in [&mut a, &mut b, &mut c] {
            let more = tiles(member);
            assert!(more.is_empty(), "a member was given a tile for {more:?}");
        }
    }

    #[test]
    fn a_secret_quoted_in_an_error_is_blanked() {
        let text = "error sending request for url (http://h:4443/team?jwt=abc.def&door=0123&x=1): refused";
        let clean = scrub(text);
        assert!(!clean.contains("abc.def") && !clean.contains("0123"), "{clean}");
        assert!(clean.contains("jwt=redacted&door=redacted&x=1): refused"), "{clean}");
        assert_eq!(scrub("no url here"), "no url here");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn an_empty_room_is_read_as_nobody_after_the_settle_time() {
        let (_relay, port, _relaying) = relay(None).await;
        let started = Instant::now();
        let people = read(client(), url(port, "room"), TIMING).await.expect("an empty room is an answer");
        assert!(people.is_empty(), "{people:?}");
        assert!(started.elapsed() >= TIMING.settle, "answered before the room could have said anything");
        assert!(started.elapsed() < TIMING.timeout, "waited out the timeout: {:?}", started.elapsed());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn someone_whose_last_word_is_goodbye_is_not_listed() {
        let (_relay, port, _relaying) = relay(None).await;
        let mut a = member(port, &id('a'), named("Ana"));
        let mut b = member(port, &id('b'), named("Bo"));
        sees(&mut a, &[id('b')]).await;
        sees(&mut b, &[id('a')]).await;
        // b leaves as a call does, but its broadcasts stay up, as a relay
        // can keep them a moment: the word alone takes b off the list.
        drop(b._announcing);
        say(&b.presence, Presence { state: State::Leaving, ..Presence::default() });
        let people = read(client(), url(port, "room"), TIMING).await.expect("read");
        let ids: Vec<&str> = people.iter().map(|person| person.id.as_str()).collect();
        assert_eq!(ids, [id('a').as_str()], "{people:?}");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_refused_link_is_refused_not_empty() {
        let (_relay, port, _relaying) = relay(Some(door::Hosting::open("team".to_string()).unwrap())).await;
        let started = Instant::now();
        let read = read(client(), url(port, "team"), TIMING).await;
        assert_eq!(read, Err(Untold::Refused));
        assert!(started.elapsed() < TIMING.timeout, "a refusal waited out the timeout");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_relay_that_is_not_there_is_untold_not_empty() {
        // Held, so nothing else in the process is given the port; connected
        // to the discard port, so it answers nobody (see `sessions`' tests).
        let socket = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        socket.connect("127.0.0.1:9").unwrap();
        let port = socket.local_addr().unwrap().port();
        let timing = Timing { timeout: Duration::from_millis(1500), ..TIMING };
        let started = Instant::now();
        let read = read(client(), url(port, "room"), timing).await;
        assert!(matches!(read, Err(Untold::NoAnswer | Untold::Failed(_))), "{read:?}");
        assert!(started.elapsed() < Duration::from_secs(3), "the timeout did not bound it: {:?}", started.elapsed());
    }
}
