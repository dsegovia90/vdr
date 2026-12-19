//! The room as a web of nodes: who is in it, where each person's media goes,
//! and which sessions are held, as everyone says it in presence.
//!
//! **Two presence fields feed it, said by every build that has them**, with
//! no switch, because they cost a few dozen bytes and say nothing a session
//! does not already show to whoever is at its far end:
//!
//! - `via`: where our media goes now. `"relay"` is wherever the room meets
//!   (the relay server, or the creator of a room hosted with `--host`, whom
//!   a guest joined as `iroh://<creator>/room`); an endpoint id is a host
//!   carrying it; `"guests"` is a host that carries for its guests and sends
//!   nowhere further (the creator of a room without a relay server, or a host
//!   cut off from the relay). Those words cannot be mistaken for an id, which
//!   is 64 lowercase hex.
//! - `held`: the hosts we hold a session to, by endpoint id, **never their
//!   doors**, and `"relay"` while our session to where the room meets is up,
//!   meaning the same place as in `via`. Without the word, someone whose
//!   media goes through a host showed no line to the relay they also hold. A
//!   host dials only the hosts whose id sorts below its own, so a session
//!   between two hosts is said by one of them; that is enough, since an edge
//!   has no direction here.
//!
//! **A backup relay is said by its tag in either field** (`relay:` and eight
//! hex, never its link) and drawn as a node of its own ([`Kind::Backup`]),
//! at most [`BACKUPS_DRAWN`] of them.
//!
//! **Which way media travels comes from the receivers, in `routes.json`**, a
//! track of its own beside presence, asked for only while someone has the
//! map open (see `call.rs`). Each receiver says, for every other person,
//! the one thing it observes: **which of its own sessions their media came
//! in on** ([`LastHop`]): its session to where the room meets, to a backup
//! relay (by tag), to a host (by id), or a session someone dialled to it (a
//! guest's, while it hosts). That is the route's last hop as the library
//! names it (`arrival.rs`); a route carries no chain of hops beyond it, so
//! nothing further back is anyone's observation. The document:
//!
//! ```json
//! {"v":2,"d":"relay","x":{"c9d8e7f6":"5a5a5a5a","0b1c2d3e":"relay:0a1b2c3d",
//!  "77aa77aa":"guest","5a5a5a5a":null}}
//! ```
//!
//! `d` is the way in of everyone not in `x`, and `x` the exceptions by
//! endpoint-id prefix: `"relay"` the meeting place (the same word as
//! `via`'s), a backup's tag, a host's id prefix, `"guest"` a session someone
//! dialled to the author, and `null` not received.
//!
//! **A viewer stitches everyone's one-hop reports into paths**
//! ([`build_reported`]), sender to receiver:
//!
//! - **The last leg is observed**: the node the receiver saw the media come
//!   in from. A sender seen on our session to the sender itself is direct.
//! - **When that node is a person who reports too** (a host), what it saw
//!   is the leg before, and so on back: a host serves what it forwards from
//!   the route it reads itself (inferred from the library's origin, which
//!   hands its readers and its sessions the same selected route).
//! - **Before a relay, a backup, or a person who does not report, it is the
//!   sender's word** (`via`), and only when someone's `held` says a session
//!   joins the node they send to and the node the media was seen on: the
//!   path then goes through both. Otherwise the path goes from the sender
//!   straight to the node it was seen on, and that is drawn as **where a
//!   sender's word and its receivers part** ([`disagreements`]): they say
//!   one place, and nothing anyone says joins it to where their media was
//!   seen. A host on a host on the relay (three hops) is one such case: what
//!   lies between is nobody's observation and is lost.
//! - **A guest's session names no one**: the media came in on a session
//!   someone dialled to the receiver. It is taken to be the host the sender
//!   says it sends to, when that host holds a session to the receiver, and
//!   the sender itself otherwise (inferred, as `arrival` reads it).
//!
//! **Presence is the fallback, as it was the whole picture before.** A `via`
//! always draws its sayer's media leaving for where it points, and for
//! someone who reports nothing (their map and everyone's closed until a
//! moment ago, or their document not yet here) coming back over it too
//! (assumed: they receive where they send); `held` draws the sessions that
//! carry nothing. A peer who says nothing (whose presence has not arrived)
//! is drawn with an **assumed** link to the meeting place, since that is
//! where a member joined through one session sends, though nobody said so.
//!
//! **Only what we can place is drawn.** An id that names nobody in the room as
//! we see it makes no edge and no node, so a sender cannot grow the picture
//! with made-up ids.
//!
//! Pure, apart from [`person`], which samples a [`PeerStats`] the way a tile
//! does, so the graph can be built on the interface's side from `local` and
//! every peer's entry without asking the call thread anything.

use std::collections::{BTreeMap, BTreeSet};

use super::arrival::{MeetsAt, Sending};
use super::health::{Node as HealthNode, Shown};
use super::metrics::PeerStats;
use super::quality::valid_id;

/// At most this many ids in a `held` list, ours or a peer's. A member dials
/// the room's kept hosts (`recent::HOSTS_KEPT`, eight) and at most one more
/// named by its invite, so a real list never comes near this, however many
/// of a hundred people host. Twice that leaves room for a later build to keep
/// more, and bounds what a hostile sender costs at about a kilobyte.
pub(crate) const HELD_MAX: usize = 16;

/// `via` on the wire for the place the room meets.
const VIA_RELAY: &str = "relay";
/// The same place in a `held` list: our session to it is up.
pub(crate) const HELD_RELAY: &str = VIA_RELAY;
/// `via` on the wire for a host that sends only to its own guests.
const VIA_GUESTS: &str = "guests";

/// `via` as it goes out. Only called for `Some`: the field is skipped when
/// there is nothing to say.
pub(crate) fn say_via<S: serde::Serializer>(via: &Option<Sending>, serializer: S) -> Result<S::Ok, S::Error> {
    match via {
        Some(Sending::Relay) => serializer.serialize_str(VIA_RELAY),
        Some(Sending::Guests) => serializer.serialize_str(VIA_GUESTS),
        Some(Sending::Backup(tag)) => serializer.serialize_str(tag),
        Some(Sending::Host(id)) => serializer.serialize_str(id),
        None => serializer.serialize_none(),
    }
}

/// `via` as it comes off the wire: anything unreadable is nothing said,
/// never a failed document, because one parse error ends listening to that
/// peer. A backup relay is said by its tag (`relay:` and eight hex), which a
/// build without backups reads as nothing said: it is no id.
pub(crate) fn lenient_via<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<Option<Sending>, D::Error> {
    let value = <serde_json::Value as serde::Deserialize>::deserialize(deserializer)?;
    Ok(match value {
        serde_json::Value::String(text) => match text.as_str() {
            VIA_RELAY => Some(Sending::Relay),
            VIA_GUESTS => Some(Sending::Guests),
            tag if super::backup::valid_tag(tag) => Some(Sending::Backup(text)),
            _ => clean_via(Some(Sending::Host(text)), ""),
        },
        _ => None,
    })
}

/// `held` as it comes off the wire: anything but a list is an empty one, and
/// entries that are not ids, [`HELD_RELAY`] or a backup's tag are dropped one
/// by one. A build without backups drops a tag the same way.
pub(crate) fn lenient_held<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<Vec<String>, D::Error> {
    let value = <serde_json::Value as serde::Deserialize>::deserialize(deserializer)?;
    let serde_json::Value::Array(entries) = value else {
        return Ok(Vec::new());
    };
    let ids = entries.into_iter().filter_map(|entry| match entry {
        serde_json::Value::String(id) => Some(id),
        _ => None,
    });
    Ok(clean_held(ids, ""))
}

/// A `via` as we keep or send it: a host is a well-formed id other than the
/// sender's own, a backup a well-formed tag, or nothing is said.
pub(crate) fn clean_via(via: Option<Sending>, sender: &str) -> Option<Sending> {
    match via {
        Some(Sending::Host(id)) if !valid_id(&id) || id == sender => None,
        Some(Sending::Backup(tag)) if !super::backup::valid_tag(&tag) => None,
        via => via,
    }
}

/// A `held` list as we keep or send it: [`HELD_RELAY`], backups' tags and
/// well-formed ids other than the sender's own, sorted, once each, at most
/// [`HELD_MAX`]. Sorted so that the same sessions are always the same
/// document, and a re-say is a real change; the word first, so the cap never
/// drops it. A backup's tag sorts after every id (`r` is past hex), so a
/// cap could drop tags first; a real list (nine hosts, four backups) never
/// reaches it.
pub(crate) fn clean_held(held: impl IntoIterator<Item = String>, sender: &str) -> Vec<String> {
    let mut held: Vec<String> = held
        .into_iter()
        .filter(|id| *id == HELD_RELAY || super::backup::valid_tag(id) || (valid_id(id) && id != sender))
        .collect();
    held.sort_by(|a, b| (a != HELD_RELAY, a).cmp(&(b != HELD_RELAY, b)));
    held.dedup();
    held.truncate(HELD_MAX);
    held
}

/// Which of a receiver's own sessions someone's media came in on: the one
/// thing about their path it observes, as it says it in `routes.json`.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum LastHop {
    /// A session someone dialled to the receiver: a guest's, while it
    /// hosts. Whose is not named (see the module doc).
    Guest,
    /// Its session to wherever the room meets, the same place as `via`'s
    /// "relay".
    Venue,
    /// Its session to a backup relay, by tag, never its link.
    Backup(String),
    /// Its session to a host: a full endpoint id on the writer's side, the
    /// prefix as said on the reader's.
    Host(String),
}

/// The most a `routes.json` document may be, checked before it is parsed.
/// A hundred people each an exception is under 3 KB.
pub(crate) const ROUTES_BYTES: usize = 16 * 1024;
/// At most this many exceptions in a document, written or read: more than a
/// room of a hundred, so only a hostile sender comes near it.
pub(crate) const EXCEPT_MAX: usize = 128;
/// How long an id prefix in `routes.json` is: the first of these that no one
/// else in the writer's roster shares. Eight hex digits collide in a room of
/// a hundred about once in four hundred thousand rooms.
const PREFIXES: [usize; 3] = [8, 12, 16];
/// The document's shape. Another value reads as nothing said, so a later
/// build that changes a meaning changes this.
const ROUTES_VERSION: u64 = 2;
/// The meeting place as a way in, as `via` says it.
const ROUTES_VENUE: &str = VIA_RELAY;
/// A session someone dialled to the author.
const ROUTES_GUEST: &str = "guest";

/// What we say in `routes.json`, with full ids: how every other person's
/// media comes in to us.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Routes {
    /// Each peer we hear: the session of ours their media came in on, or
    /// `None` when nothing of theirs reaches us.
    pub(crate) ways: BTreeMap<String, Option<LastHop>>,
}

/// What a receiver says in `routes.json`, as read and cleaned.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Reported {
    /// The way in of everyone not in `except`; `None` when not said.
    pub default: Option<LastHop>,
    /// Ways in by endpoint-id prefix; `None` is "not received", and so is
    /// a value that does not read.
    pub except: BTreeMap<String, Option<LastHop>>,
}

/// The shortest prefix of `id` in [`PREFIXES`] that nobody else in `roster`
/// shares, or the longest when even that is shared: a reader then cannot
/// match it to one person and drops it.
fn prefix<'a>(id: &'a str, roster: &[&str]) -> &'a str {
    for len in PREFIXES {
        let Some(mine) = id.get(..len) else { return id };
        if !roster.iter().any(|other| *other != id && other.starts_with(mine)) {
            return mine;
        }
    }
    id.get(..PREFIXES[PREFIXES.len() - 1]).unwrap_or(id)
}

/// `routes` as it goes out: every peer whose way in is the commonest one
/// left to the default, the rest as exceptions, ids shortened against
/// `roster` (everyone we know of, us included). Kept under
/// [`ROUTES_BYTES`] by leaving exceptions out, last first, which a reader
/// then takes for the default: wrong for them, never a document refused.
pub(crate) fn say_routes(routes: &Routes, roster: &[&str]) -> Vec<u8> {
    use serde_json::{Map, Value};
    let way = |hop: &LastHop| -> Value {
        match hop {
            LastHop::Guest => Value::from(ROUTES_GUEST),
            LastHop::Venue => Value::from(ROUTES_VENUE),
            LastHop::Backup(tag) => Value::from(tag.as_str()),
            LastHop::Host(id) => Value::from(prefix(id, roster)),
        }
    };
    let mut counts: BTreeMap<&LastHop, usize> = BTreeMap::new();
    for said in routes.ways.values().flatten() {
        *counts.entry(said).or_default() += 1;
    }
    // The commonest, and of equals the one that sorts first, so the same
    // ways are always the same document.
    let default = counts.iter().max_by(|a, b| a.1.cmp(b.1).then_with(|| b.0.cmp(a.0))).map(|(said, _)| *said);
    let mut except: Vec<(&str, Value)> = routes
        .ways
        .iter()
        .filter(|(_, said)| said.as_ref() != default)
        .take(EXCEPT_MAX)
        .map(|(id, said)| (prefix(id, roster), said.as_ref().map_or(Value::Null, way)))
        .collect();
    loop {
        let mut doc = Map::new();
        doc.insert("v".into(), Value::from(ROUTES_VERSION));
        if let Some(default) = default {
            doc.insert("d".into(), way(default));
        }
        if !except.is_empty() {
            doc.insert("x".into(), Value::Object(except.iter().map(|(id, said)| (id.to_string(), said.clone())).collect()));
        }
        let bytes = serde_json::to_vec(&Value::Object(doc)).unwrap_or_default();
        if bytes.len() <= ROUTES_BYTES || except.is_empty() {
            return bytes;
        }
        let drop = except.len() / 8 + 1;
        except.truncate(except.len().saturating_sub(drop));
    }
}

/// A `routes.json` document as it comes off the wire, from `sender`:
/// `None` when it is too large to look at or is not JSON at all. Anything
/// else reads, field by field (see [`clean_reported`]).
pub fn read_routes(bytes: &[u8], sender: &str) -> Option<Reported> {
    if bytes.len() > ROUTES_BYTES {
        return None;
    }
    let doc: serde_json::Value = serde_json::from_slice(bytes).ok()?;
    Some(clean_reported(&doc, sender))
}

/// What a document says, each field read on its own so a bad one costs
/// only itself, in the manner of [`lenient_held`]: keys that are not
/// lowercase hex, the sender's own id as a key or a host, and ways in that
/// do not read are dropped, and the exceptions are capped. Another version
/// reads as nothing said.
pub fn clean_reported(doc: &serde_json::Value, sender: &str) -> Reported {
    use serde_json::Value;
    let Some(doc) = doc.as_object() else { return Reported::default() };
    if doc.get("v").is_some_and(|version| version.as_u64() != Some(ROUTES_VERSION)) {
        return Reported::default();
    }
    let except = doc
        .get("x")
        .and_then(Value::as_object)
        .map(|except| {
            except
                .iter()
                .filter(|(key, _)| is_prefix(key) && !sender.starts_with(key.as_str()))
                // A way in that does not read is no way in: never the
                // default, which the writer meant them not to have.
                .map(|(key, said)| (key.clone(), clean_last(said, sender)))
                .take(EXCEPT_MAX)
                .collect()
        })
        .unwrap_or_default();
    Reported {
        default: doc.get("d").and_then(|said| clean_last(said, sender)),
        except,
    }
}

/// An id or the start of one: lowercase hex, at least the shortest prefix.
fn is_prefix(text: &str) -> bool {
    (PREFIXES[0]..=64).contains(&text.len()) && text.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

/// One way in as read: the two words, a backup's tag, or a host's prefix
/// that is not the author's own (no session of theirs leads to themselves).
fn clean_last(said: &serde_json::Value, sender: &str) -> Option<LastHop> {
    let text = said.as_str()?;
    match text {
        ROUTES_VENUE => Some(LastHop::Venue),
        ROUTES_GUEST => Some(LastHop::Guest),
        tag if super::backup::valid_tag(tag) => Some(LastHop::Backup(text.to_string())),
        prefix if is_prefix(prefix) && !sender.starts_with(prefix) => Some(LastHop::Host(text.to_string())),
        _ => None,
    }
}

/// What a node in the web is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Kind {
    /// A relay server: a square. Never a person.
    Relay,
    /// Someone in the room: a circle.
    Participant,
    /// One of the room's backup relays, by its tag (`relay:` and eight hex),
    /// never its link: a square like a relay's, framed twice.
    Backup,
}

/// At most this many backup relays are drawn: as many as a room keeps.
pub const BACKUPS_DRAWN: usize = super::backup::BACKUPS_KEPT;

/// One node of the web.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Node {
    pub kind: Kind,
    /// A participant's endpoint id; for a relay, whatever id the caller gave
    /// it, which must not look like an endpoint id.
    pub id: String,
    /// A participant's cleaned name, or a relay's label; `None` to show the
    /// short id.
    pub name: Option<String>,
    /// Whether they could host the room: a host-coloured border.
    pub can_host: bool,
    /// Whether this is us.
    pub me: bool,
    /// The node a person says their media goes to (`via`), when it is one.
    pub says: Option<usize>,
    /// How healthy it looks from here ([`with_health`]): only the meeting
    /// place, backup relays and hosts, never us, and only while the map is
    /// open.
    pub health: Option<Shown>,
}

/// What an edge says about the link between two nodes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum State {
    /// A session is held: data could flow. Grey.
    Held,
    /// Someone who says nothing, drawn to the meeting place, because that is
    /// where a build without these fields sends. A guess, so it is drawn as
    /// one, and loses to anything anyone says.
    Assumed,
    /// Someone's media is sent over it now, one way or both.
    Flowing,
}

/// One edge, undirected: `from` sorts before `to`, and so does its index.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Edge {
    pub from: String,
    pub to: String,
    pub state: State,
    /// How many people's media travels from `from` to `to` over it: one per
    /// sender and receiver whose path takes it that way.
    pub forth: u32,
    /// The same, from `to` to `from`.
    pub back: u32,
}

impl Edge {
    /// Whether media travels from `from` to `to`.
    pub fn carries_forth(&self) -> bool {
        self.forth > 0
    }

    /// Whether media travels from `to` to `from`.
    pub fn carries_back(&self) -> bool {
        self.back > 0
    }
}

/// One person's media to one other, by index into [`Web::nodes`]: the
/// sender first, the receiver last, whatever carries it between.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Flow {
    pub path: Vec<usize>,
}

impl Flow {
    pub fn sender(&self) -> usize {
        self.path[0]
    }

    pub fn receiver(&self) -> usize {
        self.path[self.path.len() - 1]
    }

    /// What carries it, nearest the sender first; empty when direct.
    pub fn between(&self) -> &[usize] {
        &self.path[1..self.path.len() - 1]
    }
}

/// The whole picture: nodes sorted by id, edges by their two ends, flows by
/// their paths, so equal inputs give equal webs and a redraw can be skipped
/// when nothing changed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Web {
    pub nodes: Vec<Node>,
    pub edges: Vec<Edge>,
    pub flows: Vec<Flow>,
}

impl Web {
    pub fn index_of(&self, id: &str) -> Option<usize> {
        self.nodes.binary_search_by(|node| node.id.as_str().cmp(id)).ok()
    }
}

/// One person as the web needs them, from their entry or ours.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Person {
    pub id: String,
    pub name: Option<String>,
    pub can_host: bool,
    pub me: bool,
    /// Where their media goes, as they say (ours, as `sessions` set it).
    /// `None` on a peer is someone who says nothing.
    pub via: Option<Sending>,
    /// The hosts they hold a session to, cleaned, and [`HELD_RELAY`] for the
    /// meeting place.
    pub held: Vec<String>,
}

impl Person {
    /// The same person with only the backup relays in `drawn`: a `via` to
    /// any other is nothing said, and any other tag in `held` is no line, as
    /// a build without backups reads them.
    fn keeping(&self, drawn: &BTreeSet<String>) -> Person {
        let kept = |tag: &String| drawn.contains(tag);
        Person {
            via: self.via.clone().filter(|via| !matches!(via, Sending::Backup(tag) if !kept(tag))),
            held: self.held.iter().filter(|held| !super::backup::valid_tag(held) || kept(held)).cloned().collect(),
            ..self.clone()
        }
    }

    /// The backup relays they name, in `via` or `held`, well-formed only:
    /// `Person` can be made without the cleaning that checks them.
    fn backups(&self) -> impl Iterator<Item = &str> {
        let via = match &self.via {
            Some(Sending::Backup(tag)) => Some(tag.as_str()),
            _ => None,
        };
        via.into_iter().chain(self.held.iter().map(String::as_str)).filter(|tag| super::backup::valid_tag(tag))
    }
}

/// Which of everyone's backup relays are drawn, at most [`BACKUPS_DRAWN`]:
/// those we name first, then those the most people name, then by tag. A
/// sender naming many tags gives each one voice, so it cannot push out the
/// ones two or more people name.
fn drawn_backups(people: &[Person]) -> BTreeSet<String> {
    let mut named: BTreeMap<&str, (bool, usize)> = BTreeMap::new();
    for person in people {
        let theirs: BTreeSet<&str> = person.backups().collect();
        for tag in theirs {
            let entry = named.entry(tag).or_default();
            entry.0 |= person.me;
            entry.1 += 1;
        }
    }
    let mut order: Vec<(&str, (bool, usize))> = named.into_iter().collect();
    order.sort_by(|a, b| (!a.1.0, std::cmp::Reverse(a.1.1), a.0).cmp(&(!b.1.0, std::cmp::Reverse(b.1.1), b.0)));
    order.into_iter().take(BACKUPS_DRAWN).map(|(tag, _)| tag.to_string()).collect()
}

/// A relay server, as a node.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Relay {
    pub id: String,
    pub name: Option<String>,
}

/// The id a relay server is given when the room was joined by URL: never an
/// endpoint id, and never the relay's address, which can be private.
pub const RELAY_ID: &str = "relay";

/// Where "relay" points in a room, and the relay node to draw for it when it
/// is a server rather than a person.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Meeting {
    pub venue: String,
    pub relay: Option<Relay>,
}

/// Where the room meets, from our own `meets_at` and who is in it. For a room
/// only; a direct call meets nowhere and passes no venue to [`build`].
///
/// A room hosted with `--host` meets at its creator: that is us
/// ([`MeetsAt::Us`]), or the endpoint we joined when it turns out to be
/// someone in the room. An endpoint that is nobody here is an iroh-enabled
/// relay server; until its creator's presence arrives, a room without a
/// relay server looks the same, and is drawn that way for that moment.
pub fn meeting(meets_at: Option<&MeetsAt>, me: &str, people: &[Person]) -> Meeting {
    match meets_at {
        Some(MeetsAt::Us) => Meeting { venue: me.to_string(), relay: None },
        Some(MeetsAt::Endpoint(id)) if people.iter().any(|person| &person.id == id) => {
            Meeting { venue: id.clone(), relay: None }
        }
        Some(MeetsAt::Endpoint(id)) => Meeting {
            venue: id.clone(),
            relay: Some(Relay { id: id.clone(), name: None }),
        },
        None => Meeting {
            venue: RELAY_ID.to_string(),
            relay: Some(Relay { id: RELAY_ID.to_string(), name: None }),
        },
    }
}

/// Each node's health put on the web: the meeting place takes the verdict on
/// "the relay", which means wherever the room meets (a relay server, or the
/// person who hosts a `--host` room), and a host takes the verdict on it by
/// id, and a backup relay the verdict on it by tag. Nobody else has one:
/// never us, never someone who does not host, never a relay the room does
/// not meet at and that is no backup. Should the meeting place have a verdict
/// as a host too, the one on it as the meeting place wins: that is the
/// session the room runs on.
pub(crate) fn with_health(mut web: Web, venue: &str, health: &[Shown]) -> Web {
    let find = |node: &HealthNode| health.iter().find(|shown| shown.node == *node).cloned();
    for node in &mut web.nodes {
        node.health = if node.me {
            None
        } else if node.id == venue {
            find(&HealthNode::Relay).or_else(|| find(&HealthNode::Host(node.id.clone())))
        } else if node.kind == Kind::Backup {
            find(&HealthNode::Backup(node.id.clone()))
        } else if node.kind == Kind::Participant && node.can_host {
            find(&HealthNode::Host(node.id.clone()))
        } else {
            None
        };
    }
    web
}

/// One person, sampled from their entry: cheap locks and atomics only, so
/// the interface can poll it.
pub fn person(id: &str, me: bool, stats: &PeerStats) -> Person {
    Person {
        id: id.to_string(),
        name: stats.name(),
        // As the tiles judge it: they say they host, or, on ours, we serve.
        can_host: stats.hosting() || stats.hosts_room(),
        me,
        via: stats.sending(),
        held: stats.held(),
    }
}

/// The web of a room from presence alone: what a room of builds without
/// `routes.json` draws, and every room while the reports are on their way.
pub fn build(people: &[Person], relays: &[Relay], venue: Option<&str>) -> Web {
    build_reported(people, relays, venue, &BTreeMap::new())
}

/// Where a receiver saw someone's media come in, once named.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Seen<'p> {
    /// On its session to this node.
    At(&'p str),
    /// On a session someone dialled to it.
    Guest,
}

/// Everyone's reports and words, ready to stitch into paths (see the module
/// doc for the rule, and what in it is observed, said or inferred).
struct Stitch<'p> {
    /// For each receiver that reports, each sender it says anything of:
    /// where it saw them come in, `None` for not received.
    seen: BTreeMap<&'p str, BTreeMap<&'p str, Option<Seen<'p>>>>,
    /// The node each person says their media goes to (`via`), when it is
    /// one and not themselves.
    says: BTreeMap<&'p str, &'p str>,
    /// Pairs of nodes some `held` says a session joins, lower id first.
    joined: BTreeSet<(&'p str, &'p str)>,
    /// Everyone in the room, by id.
    people: BTreeSet<&'p str>,
}

impl<'p> Stitch<'p> {
    fn new(people: &'p [Person], reported: &'p BTreeMap<String, Reported>, venue: Option<&'p str>, nodes: &BTreeSet<&'p str>) -> Self {
        let mut ids: Vec<&str> = people.iter().map(|person| person.id.as_str()).collect();
        ids.sort_unstable();
        ids.dedup();
        let matching = |prefix: &str| -> Option<&'p str> {
            let start = ids.partition_point(|id| *id < prefix);
            let mut found = ids[start..].iter().take_while(|id| id.starts_with(prefix));
            let first = found.next()?;
            found.next().is_none().then_some(*first)
        };
        let node = |id: &'p str| nodes.get(id).copied();
        let named = |hop: &'p LastHop| -> Option<Seen<'p>> {
            match hop {
                LastHop::Guest => Some(Seen::Guest),
                LastHop::Venue => venue.map(Seen::At),
                LastHop::Backup(tag) => node(tag).map(Seen::At),
                LastHop::Host(prefix) => matching(prefix).map(Seen::At),
            }
        };
        let mut seen = BTreeMap::new();
        for (receiver, report) in reported {
            let Ok(at) = ids.binary_search(&receiver.as_str()) else { continue };
            let receiver = ids[at];
            // An exception whose prefix fits several people is nobody's, and
            // those it fits are left undrawn rather than given the default the
            // writer meant them not to have.
            let mut except: BTreeMap<&str, Option<&LastHop>> = BTreeMap::new();
            for (key, said) in &report.except {
                match matching(key) {
                    Some(id) => {
                        except.entry(id).or_insert(said.as_ref());
                    }
                    None => {
                        let start = ids.partition_point(|id| *id < key.as_str());
                        for id in ids[start..].iter().take_while(|id| id.starts_with(key.as_str())) {
                            except.insert(id, None);
                        }
                    }
                }
            }
            let theirs: BTreeMap<&str, Option<Seen>> = ids
                .iter()
                .filter(|&&sender| sender != receiver)
                .filter_map(|&sender| {
                    let said = match except.get(sender) {
                        Some(said) => *said,
                        None => report.default.as_ref(),
                    };
                    // A way in that names nothing we can draw is no way in:
                    // not drawn, rather than drawn wrong.
                    Some((sender, Some(named(said?)?)))
                })
                .collect();
            seen.insert(receiver, theirs);
        }
        let mut says = BTreeMap::new();
        let mut joined = BTreeSet::new();
        let pair = |a: &'p str, b: &'p str| if a < b { (a, b) } else { (b, a) };
        for person in people {
            let id = person.id.as_str();
            let to = match &person.via {
                Some(Sending::Relay) => venue,
                Some(Sending::Host(to)) | Some(Sending::Backup(to)) => node(to),
                Some(Sending::Guests) | None => None,
            };
            if let Some(to) = to.filter(|&to| to != id) {
                says.entry(id).or_insert(to);
            }
            for held in &person.held {
                let to = if held == HELD_RELAY { venue } else { node(held) };
                if let Some(to) = to.filter(|&to| to != id) {
                    joined.insert(pair(id, to));
                }
            }
        }
        Stitch { seen, says, joined, people: ids.into_iter().collect() }
    }

    fn joined(&self, a: &str, b: &str) -> bool {
        let pair = if a < b { (a, b) } else { (b, a) };
        self.joined.contains(&pair)
    }

    /// The path `sender`'s media takes to `receiver`, both included, or
    /// `None` when `receiver` reports nothing of it: what it observed is
    /// its last leg. `beyond` holds the receivers already on the way, so a
    /// path never comes back through one.
    fn path(&self, sender: &'p str, receiver: &'p str, beyond: &mut Vec<&'p str>) -> Option<Vec<&'p str>> {
        let seen = (*self.seen.get(receiver)?.get(sender)?)?;
        // Seen coming in from a receiver already on the way: the reports
        // contradict each other, and this one is not followed.
        if matches!(seen, Seen::At(at) if beyond.contains(&at)) {
            return None;
        }
        beyond.push(receiver);
        let mut path = match seen {
            Seen::At(at) if at == sender || at == receiver => vec![sender],
            Seen::At(at) => self.before(sender, at, beyond),
            // Whose session it was is not observed: the host they say they
            // send to, when it holds one to the receiver; else their own.
            Seen::Guest => match self.says.get(sender) {
                Some(&host) if self.people.contains(host) && !beyond.contains(&host) && self.joined(host, receiver) => {
                    self.before(sender, host, beyond)
                }
                _ => vec![sender],
            },
        };
        beyond.pop();
        path.push(receiver);
        Some(path)
    }

    /// How `sender`'s media reached `at`, ending there: what `at` observed
    /// when it is a person who reports, else the sender's word when a
    /// stated session joins where they say they send to `at`, else
    /// straight (where their word and what was seen part).
    fn before(&self, sender: &'p str, at: &'p str, beyond: &mut Vec<&'p str>) -> Vec<&'p str> {
        if !beyond.contains(&at) {
            if let Some(path) = self.path(sender, at, beyond) {
                return path;
            }
        }
        match self.says.get(sender) {
            Some(&to) if to != at && !beyond.contains(&to) && self.joined(to, at) => vec![sender, to, at],
            _ => vec![sender, at],
        }
    }

    /// Every path the reports give, sender first, by id.
    fn paths(&self) -> Vec<Vec<&'p str>> {
        let mut paths = Vec::new();
        for (&receiver, theirs) in &self.seen {
            for &sender in theirs.keys() {
                if let Some(path) = self.path(sender, receiver, &mut Vec::new()) {
                    paths.push(path);
                }
            }
        }
        paths
    }
}

/// The web of a room: `people` (us included), the relay servers to draw,
/// `venue`, the node a `via` of "relay" lands on (a relay's id or a
/// person's; `None` in a direct call), and what each receiver reported,
/// by their id.
///
/// **Which way media travels is read from the receivers.** Each flow's
/// path, sender to receiver, is stitched from everyone's reports and words
/// (the module doc says how), takes every link it crosses one way, and a
/// link's two directions are counted apart. Where nobody reports, presence
/// stands in, as it always did: a `via` carries from its sayer to where it
/// points, and back as well when the sayer reports nothing of what it
/// receives (assumed: someone who reports nothing receives where it sends).
pub fn build_reported(
    people: &[Person],
    relays: &[Relay],
    venue: Option<&str>,
    reported: &BTreeMap<String, Reported>,
) -> Web {
    // **Backup relays are drawn by tag**, those anyone names in `via` or
    // `held`, us included, so someone who holds none still sees one others
    // are on. A tag past the cap is read as a build without backups reads
    // it: that `via` is nothing said, and that tag in `held` is no line.
    let backups = drawn_backups(people);
    let kept: Vec<Person> = people.iter().map(|person| person.keeping(&backups)).collect();
    let people = &kept[..];
    let mut base: BTreeMap<&str, Node> = BTreeMap::new();
    for relay in relays {
        base.entry(&relay.id).or_insert_with(|| Node {
            kind: Kind::Relay,
            id: relay.id.clone(),
            name: relay.name.clone(),
            can_host: false,
            me: false,
            says: None,
            health: None,
        });
    }
    // A tag is never an id or the word, so it takes no other node's place; the name is left to the map, which says it.
    for tag in &backups {
        base.entry(tag).or_insert_with(|| Node {
            kind: Kind::Backup,
            id: tag.clone(),
            name: None,
            can_host: false,
            me: false,
            says: None,
            health: None,
        });
    }
    // A person wins over a relay of the same id: someone in the room is who
    // the endpoint turned out to be.
    for person in people {
        base.insert(
            &person.id,
            Node {
                kind: Kind::Participant,
                id: person.id.clone(),
                name: person.name.clone(),
                can_host: person.can_host,
                me: person.me,
                says: None,
                health: None,
            },
        );
    }
    let venue = venue.filter(|venue| base.contains_key(venue));

    let mut nodes: Vec<Node> = base.into_values().collect();
    let index = |id: &str| nodes.binary_search_by(|node| node.id.as_str().cmp(id)).ok();

    let ids: BTreeSet<&str> = nodes.iter().map(|node| node.id.as_str()).collect();
    let mut flows: Vec<Flow> = Stitch::new(people, reported, venue, &ids)
        .paths()
        .iter()
        .filter_map(|path| {
            let mut path: Vec<usize> = path.iter().map(|id| index(id)).collect::<Option<_>>()?;
            path.dedup();
            (path.len() >= 2).then_some(Flow { path })
        })
        .collect();
    flows.sort();

    /// A link as it is gathered: what presence says of it, and the streams
    /// each way, `forth` from the lower index to the higher.
    #[derive(Default)]
    struct Link {
        state: Option<State>,
        forth: u32,
        back: u32,
    }
    let mut links: BTreeMap<(usize, usize), Link> = BTreeMap::new();
    let mut said = |a: usize, b: usize, state: State| {
        if a != b {
            let slot = &mut links.entry((a.min(b), a.max(b))).or_default().state;
            *slot = Some((*slot).map_or(state, |seen| seen.max(state)));
        }
    };
    let venue_at = venue.and_then(index);
    for person in people {
        let Some(at) = index(&person.id) else { continue };
        for host in &person.held {
            let to = if host == HELD_RELAY { venue_at } else { index(host) };
            if let Some(to) = to {
                said(at, to, State::Held);
            }
        }
        if person.via.is_none() && !person.me && person.held.is_empty() {
            if let Some(to) = venue_at {
                said(at, to, State::Assumed);
            }
        }
    }
    let carry = |links: &mut BTreeMap<(usize, usize), Link>, from: usize, to: usize, streams: u32| {
        if from == to {
            return;
        }
        let link = links.entry((from.min(to), from.max(to))).or_default();
        let count = if from < to { &mut link.forth } else { &mut link.back };
        *count = count.saturating_add(streams);
    };
    for flow in &flows {
        for pair in flow.path.windows(2) {
            carry(&mut links, pair[0], pair[1], 1);
        }
    }
    let mut says = Vec::new();
    for person in people {
        let Some(at) = index(&person.id) else { continue };
        let to = match &person.via {
            Some(Sending::Relay) => venue_at,
            // Like a host: carried there, always forth, and back too when
            // they report nothing of what they receive.
            Some(Sending::Host(id)) | Some(Sending::Backup(id)) => index(id),
            Some(Sending::Guests) | None => None,
        };
        let Some(to) = to.filter(|&to| to != at) else { continue };
        says.push((at, to));
        let link = links.entry((at.min(to), at.max(to))).or_default();
        let (out, back) = if at < to { (&mut link.forth, &mut link.back) } else { (&mut link.back, &mut link.forth) };
        *out = (*out).max(1);
        if !reported.contains_key(&person.id) {
            *back = (*back).max(1);
        }
    }

    for (at, to) in says {
        nodes[at].says = Some(to);
    }
    let edges = links
        .into_iter()
        .map(|((a, b), link)| Edge {
            from: nodes[a].id.clone(),
            to: nodes[b].id.clone(),
            state: if link.forth + link.back > 0 { State::Flowing } else { link.state.unwrap_or(State::Held) },
            forth: link.forth,
            back: link.back,
        })
        .collect();
    Web { nodes, edges, flows }
}

/// `web` with a line both ways between `me` and each of `straight`: a
/// direct call, where the one session between two people carries both ways
/// and nobody says a `via`, since nothing meets anywhere. Ids that are not
/// nodes draw nothing, as in [`build`], and the edges stay sorted.
pub fn direct(mut web: Web, me: &str, straight: &[&str]) -> Web {
    let Some(at) = web.index_of(me) else { return web };
    for &them in straight {
        let Some(other) = web.index_of(them).filter(|&other| other != at) else { continue };
        let (from, to) = (web.nodes[at.min(other)].id.clone(), web.nodes[at.max(other)].id.clone());
        match web.edges.iter_mut().find(|seen| seen.from == from && seen.to == to) {
            Some(seen) => {
                seen.state = State::Flowing;
                seen.forth = seen.forth.max(1);
                seen.back = seen.back.max(1);
            }
            None => web.edges.push(Edge { from, to, state: State::Flowing, forth: 1, back: 1 }),
        }
    }
    web.edges.sort_by(|a, b| (&a.from, &a.to).cmp(&(&b.from, &b.to)));
    web
}

/// Where what a sender says of its own media and what its receivers see
/// part: it says it sends to `says`, and `count` receivers see its media
/// arrive first through `seen` (the receiver itself when direct).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Disagreement {
    pub says: usize,
    pub seen: usize,
    pub count: usize,
}

/// Every place `id`'s own `via` and its receivers' first hop part, by the
/// node seen. Nothing for someone who says no `via`, or who sends only to
/// their guests.
pub fn disagreements(web: &Web, id: &str) -> Vec<Disagreement> {
    let Some(at) = web.index_of(id) else { return Vec::new() };
    let Some(says) = web.nodes[at].says else { return Vec::new() };
    let mut seen: BTreeMap<usize, usize> = BTreeMap::new();
    for flow in web.flows.iter().filter(|flow| flow.sender() == at) {
        let first = flow.path[1];
        if first != says {
            *seen.entry(first).or_default() += 1;
        }
    }
    seen.into_iter().map(|(seen, count)| Disagreement { says, seen, count }).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(c: char) -> String {
        std::iter::repeat_n(c, 64).collect()
    }

    fn numbered(n: usize) -> String {
        format!("{n:064x}")
    }

    fn says(who: &str, via: Option<Sending>, held: &[&str]) -> Person {
        Person {
            id: who.to_string(),
            via,
            held: held.iter().map(|id| id.to_string()).collect(),
            ..Person::default()
        }
    }

    fn host(who: &str) -> Option<Sending> {
        Some(Sending::Host(who.to_string()))
    }

    fn server() -> Vec<Relay> {
        vec![Relay { id: RELAY_ID.to_string(), name: None }]
    }

    fn edge(a: &str, b: &str, state: State) -> (String, String, State) {
        let (from, to) = if a < b { (a, b) } else { (b, a) };
        (from.to_string(), to.to_string(), state)
    }

    /// The edges as the tests before directions compared them.
    trait Lines {
        fn lines(&self) -> Vec<(String, String, State)>;
    }

    impl Lines for Web {
        fn lines(&self) -> Vec<(String, String, State)> {
            self.edges.iter().map(|edge| (edge.from.clone(), edge.to.clone(), edge.state)).collect()
        }
    }

    fn verdict(node: HealthNode, shown: crate::net::health::Health) -> Shown {
        Shown { node, shown, raw: shown, why: crate::net::health::Why::OwnRtt, session: None, views: 0, bad: 0 }
    }

    #[test]
    fn health_goes_to_the_meeting_place_and_hosts_only() {
        use crate::net::health::Health;
        let (me, h, plain, gone) = (id('a'), id('b'), id('c'), id('d'));
        let people = vec![
            Person { id: me.clone(), me: true, can_host: true, ..says(&me, Some(Sending::Relay), &[]) },
            Person { can_host: true, ..says(&h, Some(Sending::Relay), &[]) },
            says(&plain, Some(Sending::Relay), &[]),
        ];
        let health = vec![
            verdict(HealthNode::Relay, Health::Good),
            verdict(HealthNode::Host(h.clone()), Health::Held),
            // Not a host, us, and nobody here: none of them is drawn with one.
            verdict(HealthNode::Host(plain.clone()), Health::Sluggish),
            verdict(HealthNode::Host(me.clone()), Health::Sluggish),
            verdict(HealthNode::Host(gone.clone()), Health::Sluggish),
        ];
        let web = with_health(build(&people, &server(), Some(RELAY_ID)), RELAY_ID, &health);
        let of = |who: &str| web.nodes[web.index_of(who).unwrap()].health.as_ref().map(|shown| shown.shown);
        assert_eq!(of(RELAY_ID), Some(Health::Good));
        assert_eq!(of(&h), Some(Health::Held));
        assert_eq!((of(&plain), of(&me)), (None, None));
        assert!(web.index_of(&gone).is_none());

        // A `--host` room meets at its creator: the relay's verdict is theirs,
        // and wins over one on them as a host.
        let web = with_health(build(&people, &[], Some(&h)), &h, &health);
        let of = |who: &str| web.nodes[web.index_of(who).unwrap()].health.as_ref().map(|shown| shown.shown);
        assert_eq!(of(&h), Some(Health::Good));
        assert!(web.index_of(RELAY_ID).is_none());
        // Without one on the meeting place, theirs as a host stands.
        let web = with_health(build(&people, &[], Some(&h)), &h, &health[1..]);
        assert_eq!(web.nodes[web.index_of(&h).unwrap()].health.as_ref().map(|shown| shown.shown), Some(Health::Held));
        // We host it: nothing on us, ever.
        let web = with_health(build(&people, &[], Some(&me)), &me, &health);
        assert_eq!(web.nodes[web.index_of(&me).unwrap()].health, None);
    }

    /// What the presence fields read as, from a JSON value.
    #[derive(serde::Deserialize)]
    struct Fields {
        #[serde(default, deserialize_with = "lenient_via")]
        via: Option<Sending>,
        #[serde(default, deserialize_with = "lenient_held")]
        held: Vec<String>,
    }

    fn read(json: &str) -> Fields {
        serde_json::from_str(json).unwrap()
    }

    #[test]
    fn via_reads_the_two_words_and_an_id_and_nothing_else() {
        assert_eq!(read(r#"{"via":"relay"}"#).via, Some(Sending::Relay));
        assert_eq!(read(r#"{"via":"guests"}"#).via, Some(Sending::Guests));
        assert_eq!(read(&format!(r#"{{"via":"{}"}}"#, id('a'))).via, host(&id('a')));
        for garbage in [r#""Relay""#, r#""abc""#, "5", "null", "[1]", r#"{"host":"x"}"#, &format!(r#""{}""#, "F".repeat(64))] {
            assert_eq!(read(&format!(r#"{{"via":{garbage}}}"#)).via, None, "{garbage}");
        }
    }

    #[test]
    fn held_keeps_ids_only_sorted_once_each_and_capped() {
        let json = format!(r#"{{"held":["{b}",7,"nope","{a}","{b}",null,"{upper}"]}}"#, a = id('a'), b = id('b'), upper = "A".repeat(64));
        assert_eq!(read(&json).held, vec![id('a'), id('b')]);
        for garbage in ["5", r#""x""#, "{}", "null", "true"] {
            assert!(read(&format!(r#"{{"held":{garbage}}}"#)).held.is_empty(), "{garbage}");
        }
        let many: Vec<String> = (0..100).map(numbered).collect();
        let json = serde_json::json!({ "held": many }).to_string();
        assert_eq!(read(&json).held.len(), HELD_MAX);
    }

    const TAG: &str = "relay:0123abcd";

    #[test]
    fn a_backup_is_said_and_read_by_its_tag_and_a_bad_tag_is_nothing() {
        #[derive(serde::Serialize)]
        struct Out {
            #[serde(serialize_with = "say_via")]
            via: Option<Sending>,
        }
        let said = serde_json::to_string(&Out { via: Some(Sending::Backup(TAG.to_string())) }).unwrap();
        assert_eq!(said, format!(r#"{{"via":"{TAG}"}}"#));
        assert_eq!(read(&said).via, Some(Sending::Backup(TAG.to_string())));
        for bad in ["relay:0123ABCD", "relay:0123abc", "relay:", "relay:0123abcde"] {
            assert_eq!(read(&format!(r#"{{"via":"{bad}"}}"#)).via, None, "{bad}");
        }
        assert_eq!(clean_via(Some(Sending::Backup("relay:nope".to_string())), ""), None);
        let json = format!(r#"{{"held":["{b}","{TAG}","relay","relay:x","{a}"]}}"#, a = id('a'), b = id('b'));
        assert_eq!(read(&json).held, vec![HELD_RELAY.to_string(), id('a'), id('b'), TAG.to_string()]);
    }

    /// What a build without backups makes of ours: its `lenient_via` read
    /// any other word as a host and cleaned it (`clean_via` of a `Host`,
    /// unchanged here), and its `lenient_held` kept only the word and ids.
    /// A tag is neither, so `via` is nothing said and the tag leaves `held`:
    /// the rest of the document reads as before.
    #[test]
    fn an_older_build_reads_a_backup_as_nothing_said() {
        assert_eq!(clean_via(Some(Sending::Host(TAG.to_string())), ""), None);
        assert!(!valid_id(TAG) && TAG != HELD_RELAY);
    }

    #[test]
    fn a_sender_naming_itself_is_cleaned_away() {
        assert_eq!(clean_via(host(&id('a')), &id('a')), None);
        assert_eq!(clean_via(Some(Sending::Relay), &id('a')), Some(Sending::Relay));
        assert_eq!(clean_held([id('a'), id('b')], &id('a')), vec![id('b')]);
    }

    #[test]
    fn via_says_what_it_reads() {
        for via in [Sending::Relay, Sending::Guests, Sending::Host(id('c'))] {
            let mut json = serde_json::Serializer::new(Vec::new());
            say_via(&Some(via.clone()), &mut json).unwrap();
            let json = format!(r#"{{"via":{}}}"#, String::from_utf8(json.into_inner()).unwrap());
            assert_eq!(read(&json).via, Some(via));
        }
    }

    #[test]
    fn a_plain_relay_room_is_a_star_all_flowing() {
        let people: Vec<Person> =
            ['a', 'b', 'c'].map(|c| Person { me: c == 'a', ..says(&id(c), Some(Sending::Relay), &[]) }).into();
        let web = build(&people, &server(), Some(RELAY_ID));
        assert_eq!(web.nodes.len(), 4);
        assert_eq!(web.nodes.iter().filter(|node| node.kind == Kind::Relay).count(), 1);
        assert!(web.nodes.iter().find(|node| node.id == id('a')).unwrap().me);
        assert_eq!(
            web.lines(),
            ['a', 'b', 'c'].map(|c| edge(&id(c), RELAY_ID, State::Flowing)).to_vec()
        );
    }

    #[test]
    fn a_host_carrying_takes_its_members_and_sends_on_to_the_relay() {
        let h = id('d');
        let people = vec![
            Person { can_host: true, ..says(&h, Some(Sending::Relay), &[]) },
            says(&id('a'), host(&h), &[&h]),
            says(&id('b'), host(&h), &[&h]),
        ];
        let web = build(&people, &server(), Some(RELAY_ID));
        assert_eq!(
            web.lines(),
            vec![
                edge(&id('a'), &h, State::Flowing),
                edge(&id('b'), &h, State::Flowing),
                edge(&h, RELAY_ID, State::Flowing),
            ]
        );
        assert!(web.nodes.iter().find(|node| node.id == h).unwrap().can_host);
    }

    #[test]
    fn mixed_relay_and_host_with_spares_held() {
        let (h, k) = (id('8'), id('9'));
        let people = vec![
            Person { can_host: true, ..says(&h, Some(Sending::Relay), &[]) },
            // k dials h, the host below it.
            Person { can_host: true, ..says(&k, Some(Sending::Relay), &[&h]) },
            says(&id('a'), Some(Sending::Relay), &[&h, &k]),
            says(&id('b'), host(&h), &[&h, &k]),
        ];
        let web = build(&people, &server(), Some(RELAY_ID));
        let mut expected = vec![
            edge(&h, &k, State::Held),
            edge(&h, RELAY_ID, State::Flowing),
            edge(&k, RELAY_ID, State::Flowing),
            edge(&id('a'), &h, State::Held),
            edge(&id('a'), &k, State::Held),
            edge(&id('a'), RELAY_ID, State::Flowing),
            edge(&id('b'), &h, State::Flowing),
            edge(&id('b'), &k, State::Held),
        ];
        expected.sort();
        assert_eq!(web.lines(), expected);
    }

    #[test]
    fn a_room_without_a_relay_meets_at_its_creator() {
        let c = id('c');
        let people = vec![
            Person { me: true, ..says(&c, Some(Sending::Guests), &[]) },
            // A guest joined at `iroh://<c>/room`: its far side is "the relay".
            says(&id('a'), Some(Sending::Relay), &[]),
            says(&id('b'), Some(Sending::Relay), &[]),
        ];
        let at = meeting(Some(&MeetsAt::Us), &c, &people);
        assert_eq!(at, Meeting { venue: c.clone(), relay: None });
        let web = build(&people, &[], Some(&at.venue));
        assert!(web.nodes.iter().all(|node| node.kind == Kind::Participant));
        assert_eq!(web.lines(), vec![edge(&id('a'), &c, State::Flowing), edge(&id('b'), &c, State::Flowing)]);
        // The same room from a guest's seat.
        assert_eq!(meeting(Some(&MeetsAt::Endpoint(c.clone())), &id('a'), &people).relay, None);
        // An iroh relay server is nobody in the room, and is drawn as a relay.
        let r = meeting(Some(&MeetsAt::Endpoint(id('e'))), &id('a'), &people);
        assert_eq!(r.relay.map(|relay| relay.id), Some(id('e')));
    }

    #[test]
    fn someone_who_says_nothing_is_assumed_on_the_relay() {
        let people = vec![
            Person { me: true, ..says(&id('a'), Some(Sending::Relay), &[]) },
            says(&id('b'), None, &[]),
        ];
        let web = build(&people, &server(), Some(RELAY_ID));
        assert_eq!(web.nodes.len(), 3, "still a node");
        assert_eq!(web.lines()[1], edge(&id('b'), RELAY_ID, State::Assumed));
        // Saying anything at all ends the guess, and so does being us.
        let people = vec![Person { me: true, ..says(&id('a'), None, &[]) }, says(&id('b'), None, &[&id('a')])];
        assert_eq!(build(&people, &server(), Some(RELAY_ID)).lines(), vec![edge(&id('a'), &id('b'), State::Held)]);
    }

    #[test]
    fn held_carries_the_word_for_the_meeting_place_first_and_never_capped_away() {
        let json = format!(r#"{{"held":["{b}","relay","Relay","{a}","relay"]}}"#, a = id('a'), b = id('b'));
        assert_eq!(read(&json).held, vec![HELD_RELAY.to_string(), id('a'), id('b')]);
        let mut many: Vec<String> = (0..100).map(numbered).collect();
        many.push(HELD_RELAY.to_string());
        let held = clean_held(many, "");
        assert_eq!(held.len(), HELD_MAX);
        assert_eq!(held[0], HELD_RELAY);
        // `guests` is a `via` word only.
        assert!(clean_held(["guests".to_string()], "").is_empty());
    }

    #[test]
    fn someone_through_a_host_who_holds_the_relay_has_a_grey_line_to_it() {
        let h = id('d');
        let people = vec![
            Person { can_host: true, ..says(&h, Some(Sending::Relay), &[HELD_RELAY]) },
            says(&id('a'), host(&h), &[HELD_RELAY, &h]),
        ];
        let web = build(&people, &server(), Some(RELAY_ID));
        assert_eq!(
            web.lines(),
            vec![
                edge(&id('a'), &h, State::Flowing),
                edge(&id('a'), RELAY_ID, State::Held),
                edge(&h, RELAY_ID, State::Flowing),
            ]
        );
        // The same in a room meeting at an iroh relay server, whose id is not
        // the word.
        let at = meeting(Some(&MeetsAt::Endpoint(id('e'))), &id('a'), &people);
        let web = build(&people, &[at.relay.clone().unwrap()], Some(&at.venue));
        assert!(web.lines().contains(&edge(&id('a'), &id('e'), State::Held)));
        // And in a direct call, with no meeting place, the word draws nothing.
        assert_eq!(build(&[says(&id('a'), None, &[HELD_RELAY])], &[], None).lines(), vec![]);
    }

    #[test]
    fn ids_that_name_nobody_draw_nothing() {
        let people = vec![says(&id('a'), host(&id('f')), &[&id('e')])];
        let web = build(&people, &server(), Some(RELAY_ID));
        assert_eq!(web.nodes.len(), 2);
        assert!(web.lines().is_empty());
        // A venue that is not drawn takes no edges either.
        assert!(build(&[says(&id('a'), Some(Sending::Relay), &[])], &[], Some(RELAY_ID)).lines().is_empty());
    }

    #[test]
    fn a_direct_call_draws_one_flowing_line_between_the_two() {
        let (me, them) = (id('b'), id('a'));
        let people = vec![Person { me: true, ..says(&me, None, &[]) }, says(&them, None, &[])];
        let web = build(&people, &[], None);
        assert!(web.lines().is_empty(), "nothing said, nothing meets");
        let web = direct(web, &me, &[&them, &id('f'), &me]);
        assert_eq!(web.lines(), vec![edge(&me, &them, State::Flowing)], "and nobody unknown, nor us to us");
        // Saying it again changes nothing.
        assert_eq!(direct(web.clone(), &me, &[&them]), web);
    }

    #[test]
    fn a_link_said_both_ways_is_one_edge_at_its_strongest() {
        let (a, h) = (id('a'), id('d'));
        let people = vec![says(&a, host(&h), &[&h]), says(&h, None, &[&a])];
        assert_eq!(build(&people, &[], None).lines(), vec![edge(&a, &h, State::Flowing)]);
    }

    #[test]
    fn a_hundred_people_and_fifty_relays_build_quickly_and_the_same_every_time() {
        let relays: Vec<Relay> = (0..50).map(|n| Relay { id: format!("relay-{n:02}"), name: None }).collect();
        let hosts: Vec<String> = (0..8).map(numbered).collect();
        let people: Vec<Person> = (0..100)
            .map(|n| {
                let via = match n % 3 {
                    0 => Some(Sending::Relay),
                    1 => host(&hosts[n % hosts.len()]),
                    _ => None,
                };
                let held: Vec<&str> = hosts.iter().map(String::as_str).collect();
                Person { can_host: n < 8, me: n == 42, ..says(&numbered(n), via, &held) }
            })
            .collect();
        let started = std::time::Instant::now();
        let web = build(&people, &relays, Some("relay-00"));
        let reversed: Vec<Person> = people.iter().rev().cloned().collect();
        let again = build(&reversed, &relays.iter().rev().cloned().collect::<Vec<_>>(), Some("relay-00"));
        assert!(started.elapsed() < std::time::Duration::from_millis(200), "{:?}", started.elapsed());
        assert_eq!(web, again, "the order things arrive in changes nothing");
        assert_eq!(web.nodes.len(), 150);
        assert!(web.nodes.windows(2).all(|pair| pair[0].id < pair[1].id));
        assert!(web.edges.windows(2).all(|pair| (&pair[0].from, &pair[0].to) < (&pair[1].from, &pair[1].to)));
        assert!(web.edges.iter().all(|edge| edge.from < edge.to));
    }

    // What receivers report, and what it draws.

    fn person(who: &str, via: Option<Sending>, held: &[&str]) -> Person {
        says(who, via, held)
    }

    /// `author`'s report, through the wire and back, with ways in by full id.
    fn report(author: &str, ways: &[(&str, Option<LastHop>)], roster: &[&str]) -> (String, Reported) {
        let routes = Routes { ways: ways.iter().map(|(id, way)| (id.to_string(), way.clone())).collect() };
        let document = say_routes(&routes, roster);
        (author.to_string(), read_routes(&document, author).expect("our own document reads"))
    }

    fn on_host(id: &str) -> Option<LastHop> {
        Some(LastHop::Host(id.to_string()))
    }

    fn on_backup(tag: &str) -> Option<LastHop> {
        Some(LastHop::Backup(tag.to_string()))
    }

    const ON_RELAY: Option<LastHop> = Some(LastHop::Venue);
    const ON_GUEST: Option<LastHop> = Some(LastHop::Guest);

    /// Whether media travels from `a` to `b` on their edge.
    fn carries(web: &Web, a: &str, b: &str) -> bool {
        let (from, to) = if a < b { (a, b) } else { (b, a) };
        let edge = web.edges.iter().find(|edge| edge.from == from && edge.to == to).unwrap_or_else(|| panic!("no edge {a} {b}"));
        if a == from { edge.carries_forth() } else { edge.carries_back() }
    }

    /// The path drawn for `from`'s media to `to`, by id, when there is one.
    fn path(web: &Web, from: &str, to: &str) -> Option<Vec<String>> {
        let flow = web.flows.iter().find(|flow| web.nodes[flow.sender()].id == from && web.nodes[flow.receiver()].id == to)?;
        Some(flow.path.iter().map(|&at| web.nodes[at].id.clone()).collect())
    }

    fn ids(path: &[&str]) -> Option<Vec<String>> {
        Some(path.iter().map(|id| id.to_string()).collect())
    }

    #[test]
    fn prefixes_lengthen_on_a_collision_and_an_ambiguous_one_is_dropped() {
        let x = format!("abcdef01{}", "1".repeat(56));
        let y = format!("abcdef01{}", "2".repeat(56));
        let (z1, z2) = (format!("0123456789abcdef{}", "a".repeat(48)), format!("0123456789abcdef{}", "b".repeat(48)));
        let plain = id('c');
        let roster = [x.as_str(), y.as_str(), z1.as_str(), z2.as_str(), plain.as_str()];
        assert_eq!(prefix(&plain, &roster), "cccccccc");
        assert_eq!(prefix(&x, &roster), "abcdef011111");
        assert_eq!(prefix(&z1, &roster), "0123456789abcdef", "even sixteen collide: the longest");
        let author = id('9');
        let (_, said) = report(&author, &[(&x, on_host(&x)), (&y, None), (&z1, on_host(&x)), (&plain, ON_RELAY)], &roster);
        // x's and z1's way in is the default; y's exception is under the
        // lengthened prefix, and so is the host's.
        assert_eq!(said.default, Some(LastHop::Host("abcdef011111".into())));
        assert!(said.except.contains_key("abcdef012222") && said.except.contains_key("cccccccc"));
        // Read against the same roster: x and y each match one person, the
        // sixteen-digit prefix both z's, so it is dropped.
        let people: Vec<Person> = roster.iter().chain([&author.as_str()]).map(|who| person(who, None, &[])).collect();
        let reported = BTreeMap::from([(author.clone(), said)]);
        let web = build_reported(&people, &[], None, &reported);
        assert_eq!(path(&web, &x, &author), ids(&[&x, &author]), "on our session to them: direct");
        assert!(path(&web, &y, &author).is_none(), "not received");
        assert_eq!(path(&web, &z1, &author), ids(&[&z1, &x, &author]));
        assert!(path(&web, &plain, &author).is_none(), "no meeting place in a direct call");
        let (_, ambiguous) = report(&author, &[(&z1, on_host(&x)), (&x, ON_GUEST), (&y, ON_GUEST)], &[x.as_str(), z1.as_str(), z2.as_str()]);
        let web = build_reported(&people, &[], None, &BTreeMap::from([(author.clone(), ambiguous)]));
        assert!(path(&web, &z1, &author).is_none() && path(&web, &z2, &author).is_none(), "ambiguous, so nobody's");
    }

    #[test]
    fn the_default_and_exceptions_round_trip_and_null_is_not_received() {
        let (a, b, c, d, e) = (id('a'), id('b'), id('c'), id('d'), id('e'));
        let roster = [a.as_str(), b.as_str(), c.as_str(), d.as_str(), e.as_str()];
        let (_, said) = report(&a, &[(&b, ON_RELAY), (&c, ON_RELAY), (&d, None), (&e, on_backup(TAG))], &roster);
        assert_eq!(said.default, ON_RELAY);
        assert_eq!(said.except, BTreeMap::from([("dddddddd".to_string(), None), ("eeeeeeee".to_string(), on_backup(TAG))]));
        // Every way in reads as it was said.
        for way in [LastHop::Guest, LastHop::Venue, LastHop::Backup(TAG.into()), LastHop::Host(b.clone())] {
            let (_, said) = report(&a, &[(&c, Some(way.clone()))], &roster);
            let way = match way {
                LastHop::Host(_) => LastHop::Host("bbbbbbbb".into()),
                way => way,
            };
            assert_eq!(said.default, Some(way));
        }
        // Everyone on the default says no exceptions at all. Compared as
        // JSON, not text: the order of the keys is serde_json's, which
        // another crate in the build can change (qlog turns on its
        // `preserve_order`), and no reader depends on it.
        let document = say_routes(&Routes { ways: BTreeMap::from([(b.clone(), ON_RELAY), (c.clone(), ON_RELAY)]) }, &roster);
        let said: serde_json::Value = serde_json::from_slice(&document).unwrap();
        assert_eq!(said, serde_json::json!({"d": "relay", "v": 2}));
        // A host by prefix, a backup by tag, never a link.
        let document = say_routes(&Routes { ways: BTreeMap::from([(b.clone(), on_host(&c)), (d.clone(), on_backup(TAG)), (e.clone(), on_backup(TAG))]) }, &roster);
        let said: serde_json::Value = serde_json::from_slice(&document).unwrap();
        assert_eq!(said, serde_json::json!({"d": TAG, "v": 2, "x": {"bbbbbbbb": "cccccccc"}}));
    }

    #[test]
    fn every_cap_holds() {
        // Too large to look at, whatever it says.
        let padded = format!(r#"{{"v":2,"pad":"{}"}}"#, "x".repeat(ROUTES_BYTES));
        assert!(read_routes(padded.as_bytes(), "").is_none());
        // The exceptions capped.
        let except: serde_json::Map<String, serde_json::Value> =
            (0..200).map(|n| (format!("{n:08x}"), serde_json::json!("relay"))).collect();
        let said = clean_reported(&serde_json::json!({"v": 2, "x": except}), "");
        assert_eq!(said.except.len(), EXCEPT_MAX);
        // The writer keeps under the size, leaving exceptions out.
        let roster: Vec<String> = (0..2000).map(|n| format!("{:016x}{}", n * 7919 + 1, "0".repeat(48))).collect();
        let refs: Vec<&str> = roster.iter().map(String::as_str).collect();
        let routes = Routes {
            ways: roster.iter().enumerate().map(|(n, id)| (id.clone(), if n % 2 == 0 { on_host(&roster[(n + 1) % roster.len()]) } else { ON_RELAY })).collect(),
        };
        let document = say_routes(&routes, &refs);
        assert!(document.len() <= ROUTES_BYTES, "{}", document.len());
        let said = read_routes(&document, "").unwrap();
        assert!(!said.except.is_empty() && said.except.len() <= EXCEPT_MAX);
    }

    #[test]
    fn one_bad_field_costs_only_itself() {
        let me = id('e');
        let doc = serde_json::json!({
            "v": 2,
            "d": 5,
            "x": {
                "ZZZZZZZZ": "relay",
                "abcdef01": ["relay"],
                "eeeeeeee": "relay",
                "aaaaaaaa": "bbbbbbbb",
                "bbbbbbbb": "eeeeeeee",
                "cccccccc": null,
                "dddddddd": "Relay",
                "ffffffff": "relay:https://x",
                "11111111": "relay:0123abcd",
                "22222222": "guest",
            },
        });
        let said = clean_reported(&doc, &me);
        assert_eq!(said.default, None);
        assert_eq!(
            said.except,
            BTreeMap::from([
                ("11111111".to_string(), on_backup(TAG)),
                ("22222222".to_string(), ON_GUEST),
                ("aaaaaaaa".to_string(), on_host("bbbbbbbb")),
                ("abcdef01".to_string(), None),
                ("bbbbbbbb".to_string(), None),
                ("cccccccc".to_string(), None),
                ("dddddddd".to_string(), None),
                ("ffffffff".to_string(), None),
            ]),
            "the author's own id as a key or a host and a non-hex key go; a way in that does not read is not received"
        );
        // Not an object, or another version (the old shape's included):
        // nothing said.
        assert_eq!(clean_reported(&serde_json::json!([1, 2]), ""), Reported::default());
        assert_eq!(clean_reported(&serde_json::json!({"v": 1, "d": ["relay"]}), ""), Reported::default());
        assert_eq!(clean_reported(&serde_json::json!({"v": 3, "d": "relay"}), ""), Reported::default());
        assert!(read_routes(b"{not json", "").is_none());
    }

    /// A relay room of three, everyone on the relay.
    fn relay_room() -> (Vec<Person>, BTreeMap<String, Reported>) {
        let (a, b, c) = (id('a'), id('b'), id('c'));
        let roster = [a.as_str(), b.as_str(), c.as_str()];
        let people = vec![
            Person { me: true, ..person(&a, Some(Sending::Relay), &[HELD_RELAY]) },
            person(&b, Some(Sending::Relay), &[HELD_RELAY]),
            person(&c, Some(Sending::Relay), &[HELD_RELAY]),
        ];
        let reported = roster
            .iter()
            .map(|&author| {
                let ways: Vec<(&str, Option<LastHop>)> = roster.iter().filter(|&&other| other != author).map(|&other| (other, ON_RELAY)).collect();
                report(author, &ways, &roster)
            })
            .collect();
        (people, reported)
    }

    #[test]
    fn in_a_relay_room_every_link_to_the_relay_carries_both_ways() {
        let (people, reported) = relay_room();
        let web = build_reported(&people, &server(), Some(RELAY_ID), &reported);
        assert_eq!(web.nodes.len(), 4);
        assert_eq!(web.flows.len(), 6);
        for c in ['a', 'b', 'c'] {
            assert!(carries(&web, &id(c), RELAY_ID) && carries(&web, RELAY_ID, &id(c)), "{c}");
            let edge = web.edges.iter().find(|edge| edge.from == id(c)).unwrap();
            assert_eq!((edge.forth, edge.back), (2, 2), "{c} sends to two and hears two");
        }
        assert!(web.flows.iter().all(|flow| flow.between() == [web.index_of(RELAY_ID).unwrap()]));
        assert!(people.iter().all(|person| disagreements(&web, &person.id).is_empty()));
    }

    /// The call moved to host h, which says its guests while holding the
    /// relay. a follows the move and reads h directly; b does not, and reads
    /// h through the relay. The map shows h sending to the relay only
    /// because b's report says so, and not at all when nobody reads it there.
    #[test]
    fn a_host_the_call_moved_to_sends_to_the_relay_only_when_someone_reads_it_there() {
        let (h, a, b) = (id('d'), id('a'), id('b'));
        let roster = [h.as_str(), a.as_str(), b.as_str()];
        let people = vec![
            person(&h, Some(Sending::Guests), &[HELD_RELAY]),
            person(&a, host(&h), &[&h, HELD_RELAY]),
            person(&b, Some(Sending::Relay), &[HELD_RELAY]),
        ];
        let from_a = report(&a, &[(&h, on_host(&h)), (&b, ON_RELAY)], &roster);
        let through_relay = report(&b, &[(&h, ON_RELAY), (&a, ON_RELAY)], &roster);
        let reported: BTreeMap<String, Reported> = [from_a.clone(), through_relay].into_iter().collect();
        let web = build_reported(&people, &server(), Some(RELAY_ID), &reported);
        assert!(carries(&web, &h, RELAY_ID), "b reads h through the relay, and the map must show it");
        assert!(carries(&web, RELAY_ID, &b));
        assert!(carries(&web, &h, &a));
        // a's media reaches b by a's word, joined to the relay by h's session.
        assert_eq!(path(&web, &a, &b), ids(&[&a, &h, RELAY_ID, &b]));
        assert!(disagreements(&web, &a).is_empty());

        let direct = report(&b, &[(&h, on_host(&h)), (&a, ON_RELAY)], &roster);
        let reported: BTreeMap<String, Reported> = [from_a, direct].into_iter().collect();
        let web = build_reported(&people, &server(), Some(RELAY_ID), &reported);
        let (at_h, relay) = (web.index_of(&h).unwrap(), web.index_of(RELAY_ID).unwrap());
        assert!(
            !web.flows.iter().any(|flow| flow.sender() == at_h && flow.between().contains(&relay)),
            "nobody reads h through the relay, and its own word is its guests"
        );
        // What it does carry to the relay is a's, by a's word.
        assert_eq!(path(&web, &a, &b), ids(&[&a, &h, RELAY_ID, &b]));
    }

    #[test]
    fn a_call_moved_to_a_host_carries_through_it_and_leaves_the_relay_held() {
        let (a, b, h) = (id('a'), id('b'), id('d'));
        let roster = [a.as_str(), b.as_str(), h.as_str()];
        let people = vec![
            Person { can_host: true, ..person(&h, Some(Sending::Relay), &[HELD_RELAY]) },
            Person { me: true, ..person(&a, host(&h), &[HELD_RELAY, &h]) },
            person(&b, host(&h), &[HELD_RELAY, &h]),
        ];
        let reported = BTreeMap::from([
            report(&a, &[(&b, on_host(&h)), (&h, on_host(&h))], &roster),
            report(&b, &[(&a, on_host(&h)), (&h, on_host(&h))], &roster),
            // The host hears its guests on their sessions to it.
            report(&h, &[(&a, ON_GUEST), (&b, ON_GUEST)], &roster),
        ]);
        let web = build_reported(&people, &server(), Some(RELAY_ID), &reported);
        for guest in [&a, &b] {
            assert!(carries(&web, guest, &h) && carries(&web, &h, guest));
            let edge = web.edges.iter().find(|edge| &edge.from == guest && edge.to == RELAY_ID).unwrap();
            assert_eq!(edge.state, State::Held, "held, nothing on it");
        }
        assert_eq!(path(&web, &b, &a), ids(&[&b, &h, &a]));
        // The host sends on to the relay, as it says, and nobody reports
        // hearing anything from it.
        assert!(carries(&web, &h, RELAY_ID) && !carries(&web, RELAY_ID, &h));
    }

    #[test]
    fn with_the_relay_stopped_a_guest_sends_through_one_host_and_hears_the_other_straight() {
        // H1 and H2 host, H2 dialled H1; G sends via H1 and holds both; K
        // sends via H2.
        let (h1, h2, g, k) = (id('1'), id('2'), id('a'), id('b'));
        let roster = [h1.as_str(), h2.as_str(), g.as_str(), k.as_str()];
        let people = vec![
            Person { can_host: true, ..person(&h1, Some(Sending::Guests), &[]) },
            Person { can_host: true, ..person(&h2, Some(Sending::Guests), &[&h1]) },
            Person { me: true, ..person(&g, host(&h1), &[&h1, &h2]) },
            person(&k, host(&h2), &[&h1, &h2]),
        ];
        let reported = BTreeMap::from([
            report(&g, &[(&h1, on_host(&h1)), (&h2, on_host(&h2)), (&k, on_host(&h2))], &roster),
            report(&h1, &[(&g, ON_GUEST), (&h2, ON_GUEST), (&k, ON_GUEST)], &roster),
            report(&h2, &[(&g, on_host(&h1)), (&h1, on_host(&h1)), (&k, ON_GUEST)], &roster),
            report(&k, &[(&g, on_host(&h1)), (&h1, on_host(&h1)), (&h2, on_host(&h2))], &roster),
        ]);
        let web = build_reported(&people, &[], None, &reported);
        // G–H1 both ways: G sends there, and hears H1 straight.
        assert!(carries(&web, &g, &h1) && carries(&web, &h1, &g));
        // G–H2: H2's media straight to G; G's goes to H2 through H1.
        assert!(carries(&web, &h2, &g) && !carries(&web, &g, &h2));
        assert_eq!(path(&web, &g, &h2), ids(&[&g, &h1, &h2]));
        let edge = web.edges.iter().find(|edge| edge.from == h2 && edge.to == g).unwrap();
        assert_eq!(edge.state, State::Flowing);
        // H1 carries G's media on to H2 and K; K's reaches H1 through H2,
        // whose session to H1 is the guest session K's media came in on.
        assert!(carries(&web, &h1, &h2) && carries(&web, &h1, &k));
        assert_eq!(path(&web, &k, &h1), ids(&[&k, &h2, &h1]));
        assert!(disagreements(&web, &g).is_empty() && disagreements(&web, &k).is_empty());
    }

    /// A host with guests and a member on the relay: from the relay's side
    /// the guests' media comes through the host, by their word and the
    /// host's session to the relay; from a guest's, the member's comes
    /// through the host, which saw it come in on the relay.
    #[test]
    fn a_host_with_guests_from_the_relay_side_and_from_a_guest() {
        let (h, g1, g2, m) = (id('d'), id('a'), id('b'), id('c'));
        let roster = [h.as_str(), g1.as_str(), g2.as_str(), m.as_str()];
        let people = vec![
            Person { can_host: true, ..person(&h, Some(Sending::Relay), &[HELD_RELAY]) },
            person(&g1, host(&h), &[&h]),
            person(&g2, host(&h), &[&h]),
            Person { me: true, ..person(&m, Some(Sending::Relay), &[HELD_RELAY]) },
        ];
        let reported = BTreeMap::from([
            report(&h, &[(&g1, ON_GUEST), (&g2, ON_GUEST), (&m, ON_RELAY)], &roster),
            report(&g1, &[(&h, on_host(&h)), (&g2, on_host(&h)), (&m, on_host(&h))], &roster),
            report(&g2, &[(&h, on_host(&h)), (&g1, on_host(&h)), (&m, on_host(&h))], &roster),
            report(&m, &[(&h, ON_RELAY), (&g1, ON_RELAY), (&g2, ON_RELAY)], &roster),
        ]);
        let web = build_reported(&people, &server(), Some(RELAY_ID), &reported);
        assert_eq!(path(&web, &g1, &m), ids(&[&g1, &h, RELAY_ID, &m]), "from the relay's side");
        assert_eq!(path(&web, &m, &g1), ids(&[&m, RELAY_ID, &h, &g1]), "from a guest's");
        assert_eq!(path(&web, &g2, &g1), ids(&[&g2, &h, &g1]));
        assert_eq!(path(&web, &h, &m), ids(&[&h, RELAY_ID, &m]));
        assert!([&g1, &g2, &m].iter().all(|id| disagreements(&web, id).is_empty()));
        // The host's own media reaches its guests straight, beside what it
        // sends to the relay: drawn, as it always was, as its word and what
        // its guests see parting.
        let at_h = web.index_of(&h).unwrap();
        let relay = web.index_of(RELAY_ID).unwrap();
        assert_eq!(
            disagreements(&web, &h),
            vec![Disagreement { says: relay, seen: web.index_of(&g1).unwrap(), count: 1 }, Disagreement { says: relay, seen: web.index_of(&g2).unwrap(), count: 1 }]
        );
        assert!(web.flows.iter().filter(|flow| flow.sender() == at_h).count() == 3);
        // The same with the host's report missing: its guests' media still
        // reaches the relay by their word and its session.
        let mut without = reported.clone();
        without.remove(&h);
        let web = build_reported(&people, &server(), Some(RELAY_ID), &without);
        assert_eq!(path(&web, &g1, &m), ids(&[&g1, &h, RELAY_ID, &m]));
        assert_eq!(path(&web, &m, &g1), ids(&[&m, RELAY_ID, &h, &g1]), "the host's leg by the member's word");
    }

    /// A member on a host bridged to another host: the hosts' own reports
    /// give every leg. A host past that, two hops from the relay, is lost
    /// from the relay's side, and drawn as where the member's word and what
    /// is seen part.
    #[test]
    fn a_member_bridged_through_a_host() {
        let (h1, h2, s, r, m) = (id('1'), id('2'), id('a'), id('b'), id('c'));
        let roster = [h1.as_str(), h2.as_str(), s.as_str(), r.as_str(), m.as_str()];
        let people = vec![
            Person { can_host: true, ..person(&h1, Some(Sending::Relay), &[HELD_RELAY]) },
            // H2 dialled H1, the host below it, and has no relay.
            Person { can_host: true, ..person(&h2, host(&h1), &[&h1]) },
            person(&s, host(&h2), &[&h2]),
            person(&r, host(&h1), &[&h1]),
            Person { me: true, ..person(&m, Some(Sending::Relay), &[HELD_RELAY]) },
        ];
        let reported = BTreeMap::from([
            report(&h1, &[(&s, ON_GUEST), (&h2, ON_GUEST), (&r, ON_GUEST), (&m, ON_RELAY)], &roster),
            report(&h2, &[(&s, ON_GUEST), (&h1, on_host(&h1)), (&r, on_host(&h1)), (&m, on_host(&h1))], &roster),
            report(&r, &[(&s, on_host(&h1)), (&h1, on_host(&h1)), (&h2, on_host(&h1)), (&m, on_host(&h1))], &roster),
            report(&m, &[(&s, ON_RELAY), (&h1, ON_RELAY), (&h2, ON_RELAY), (&r, ON_RELAY)], &roster),
        ]);
        let web = build_reported(&people, &server(), Some(RELAY_ID), &reported);
        assert_eq!(path(&web, &s, &r), ids(&[&s, &h2, &h1, &r]), "every leg observed by a host");
        assert_eq!(path(&web, &m, &s), None, "s reports nothing");
        assert_eq!(path(&web, &h2, &m), ids(&[&h2, &h1, RELAY_ID, &m]));
        // From the relay's side s is three hops away: what lies between is
        // nobody's observation, and its word (H2) has no session to the
        // relay. Drawn straight to the relay, and flagged.
        assert_eq!(path(&web, &s, &m), ids(&[&s, RELAY_ID, &m]));
        let (relay, at_h2) = (web.index_of(RELAY_ID).unwrap(), web.index_of(&h2).unwrap());
        assert_eq!(disagreements(&web, &s), vec![Disagreement { says: at_h2, seen: relay, count: 1 }]);
    }

    /// Their word and what is seen part: a says the relay, but its media
    /// reached the host over its own session to it (the host says so), and
    /// b and c read it there.
    #[test]
    fn a_sender_seen_arriving_elsewhere_than_it_says_is_a_disagreement() {
        let (a, b, c, h) = (id('a'), id('b'), id('c'), id('d'));
        let roster = [a.as_str(), b.as_str(), c.as_str(), h.as_str()];
        let people = vec![
            Person { me: true, ..person(&a, Some(Sending::Relay), &[HELD_RELAY, &h]) },
            person(&b, Some(Sending::Relay), &[HELD_RELAY, &h]),
            person(&c, Some(Sending::Relay), &[HELD_RELAY, &h]),
            Person { can_host: true, ..person(&h, Some(Sending::Relay), &[HELD_RELAY]) },
        ];
        let reported = BTreeMap::from([
            report(&b, &[(&a, on_host(&h)), (&c, ON_RELAY), (&h, ON_RELAY)], &roster),
            report(&c, &[(&a, on_host(&h)), (&b, ON_RELAY), (&h, ON_RELAY)], &roster),
            report(&h, &[(&a, ON_GUEST), (&b, ON_RELAY), (&c, ON_RELAY)], &roster),
        ]);
        let web = build_reported(&people, &server(), Some(RELAY_ID), &reported);
        assert_eq!(path(&web, &a, &b), ids(&[&a, &h, &b]));
        let (relay, at_h) = (web.index_of(RELAY_ID).unwrap(), web.index_of(&h).unwrap());
        assert_eq!(disagreements(&web, &a), vec![Disagreement { says: relay, seen: at_h, count: 3 }]);
        assert!(disagreements(&web, &b).is_empty());
        // Had the host seen it on the relay, the word holds and b and c
        // read it through the relay, then the host.
        let mut agreeing = reported.clone();
        agreeing.insert(h.clone(), report(&h, &[(&a, ON_RELAY), (&b, ON_RELAY), (&c, ON_RELAY)], &roster).1);
        let web = build_reported(&people, &server(), Some(RELAY_ID), &agreeing);
        assert_eq!(path(&web, &a, &b), ids(&[&a, RELAY_ID, &h, &b]));
        assert!(disagreements(&web, &a).is_empty());
    }

    /// A guest's session names nobody: it is the host the sender says it
    /// sends to when that host holds a session to the receiver, and the
    /// sender's own otherwise.
    #[test]
    fn a_guest_session_is_the_hosts_the_sender_names_when_it_holds_one_to_us() {
        let (h, k, s) = (id('1'), id('2'), id('a'));
        let roster = [h.as_str(), k.as_str(), s.as_str()];
        let people = |k_holds_h: bool| {
            let k_holds: Vec<&str> = if k_holds_h { vec![&h] } else { Vec::new() };
            vec![
                Person { can_host: true, me: true, ..person(&h, Some(Sending::Guests), &[]) },
                Person { can_host: true, ..person(&k, Some(Sending::Guests), &k_holds) },
                person(&s, host(&k), &[&h, &k]),
            ]
        };
        let reported = BTreeMap::from([report(&h, &[(&s, ON_GUEST)], &roster)]);
        let web = build_reported(&people(true), &[], None, &reported);
        assert_eq!(path(&web, &s, &h), ids(&[&s, &k, &h]));
        let web = build_reported(&people(false), &[], None, &reported);
        assert_eq!(path(&web, &s, &h), ids(&[&s, &h]), "nothing joins k to us: their own");
    }

    #[test]
    fn a_room_hosted_with_host_meets_at_its_creator() {
        let (c, g1, g2) = (id('c'), id('a'), id('b'));
        let roster = [c.as_str(), g1.as_str(), g2.as_str()];
        let people = vec![
            Person { can_host: true, ..person(&c, Some(Sending::Guests), &[]) },
            Person { me: true, ..person(&g1, Some(Sending::Relay), &[HELD_RELAY]) },
            person(&g2, Some(Sending::Relay), &[HELD_RELAY]),
        ];
        let reported = BTreeMap::from([
            report(&c, &[(&g1, ON_GUEST), (&g2, ON_GUEST)], &roster),
            report(&g1, &[(&c, ON_RELAY), (&g2, ON_RELAY)], &roster),
        ]);
        let at = meeting(Some(&MeetsAt::Endpoint(c.clone())), &g1, &people);
        let web = build_reported(&people, &[], Some(&at.venue), &reported);
        assert_eq!(path(&web, &c, &g1), ids(&[&c, &g1]));
        assert_eq!(path(&web, &g2, &g1), ids(&[&g2, &c, &g1]));
        assert_eq!(path(&web, &g1, &c), ids(&[&g1, &c]));
        assert!(people.iter().all(|person| disagreements(&web, &person.id).is_empty()));
    }

    /// Two reports that each say they read someone through the other end in
    /// a path, never a loop.
    #[test]
    fn reports_that_point_at_each_other_end_in_a_path() {
        let (h, k, s) = (id('1'), id('2'), id('a'));
        let roster = [h.as_str(), k.as_str(), s.as_str()];
        let people = vec![
            Person { can_host: true, ..person(&h, Some(Sending::Relay), &[HELD_RELAY, &k]) },
            Person { can_host: true, ..person(&k, Some(Sending::Relay), &[HELD_RELAY]) },
            person(&s, Some(Sending::Relay), &[HELD_RELAY]),
        ];
        let reported = BTreeMap::from([
            report(&h, &[(&s, on_host(&k))], &roster),
            report(&k, &[(&s, on_host(&h))], &roster),
        ]);
        let web = build_reported(&people, &server(), Some(RELAY_ID), &reported);
        assert_eq!(path(&web, &s, &h), ids(&[&s, RELAY_ID, &k, &h]));
        assert_eq!(path(&web, &s, &k), ids(&[&s, RELAY_ID, &h, &k]));
    }

    #[test]
    fn a_way_in_that_names_nobody_draws_nothing() {
        let (a, b) = (id('a'), id('b'));
        let roster = [a.as_str(), b.as_str()];
        let people = vec![Person { me: true, ..person(&a, Some(Sending::Relay), &[HELD_RELAY]) }, person(&b, Some(Sending::Relay), &[HELD_RELAY])];
        for way in [on_host(&id('f')), on_backup(TAG)] {
            let reported = BTreeMap::from([report(&a, &[(&b, way.clone())], &roster)]);
            let web = build_reported(&people, &server(), Some(RELAY_ID), &reported);
            assert!(web.flows.is_empty(), "{way:?}");
            assert_eq!(web.nodes.len(), 3, "and makes no node");
        }
    }

    #[test]
    fn someone_who_reports_nothing_is_drawn_from_presence() {
        // Nobody reports: every `via` carries both ways.
        let people = vec![
            Person { me: true, ..says(&id('a'), Some(Sending::Relay), &[HELD_RELAY]) },
            says(&id('b'), Some(Sending::Relay), &[HELD_RELAY]),
            says(&id('c'), None, &[]),
        ];
        let web = build(&people, &server(), Some(RELAY_ID));
        assert!(carries(&web, &id('a'), RELAY_ID) && carries(&web, RELAY_ID, &id('a')));
        assert!(carries(&web, &id('b'), RELAY_ID) && carries(&web, RELAY_ID, &id('b')));
        assert_eq!(web.lines()[2], edge(&id('c'), RELAY_ID, State::Assumed));
        assert!(web.flows.is_empty());
        // We report; they do not (their map closed, and nobody asked them).
        // Their own line is still both ways (assumed back: they receive
        // where they send), ours is as we report it.
        let roster = [id('a'), id('b'), id('c')];
        let roster: Vec<&str> = roster.iter().map(String::as_str).collect();
        let reported = BTreeMap::from([report(&id('a'), &[(&id('b'), ON_RELAY), (&id('c'), None)], &roster)]);
        let web = build_reported(&people, &server(), Some(RELAY_ID), &reported);
        assert!(carries(&web, &id('b'), RELAY_ID) && carries(&web, RELAY_ID, &id('b')));
        assert!(carries(&web, RELAY_ID, &id('a')), "we hear b through it");
        assert!(carries(&web, &id('a'), RELAY_ID), "we say we send there");
        assert_eq!(web.lines()[2].2, State::Assumed, "nobody reports c's media");
    }

    #[test]
    fn equal_reports_build_an_equal_web_whatever_the_order() {
        let (people, reported) = relay_room();
        let web = build_reported(&people, &server(), Some(RELAY_ID), &reported);
        let reversed: Vec<Person> = people.iter().rev().cloned().collect();
        assert_eq!(build_reported(&reversed, &server(), Some(RELAY_ID), &reported), web);
        assert!(web.flows.windows(2).all(|pair| pair[0] < pair[1]));
    }

    // Backup relays.

    fn tag(n: u32) -> String {
        format!("relay:{n:08x}")
    }

    fn backup(tag: &str) -> Option<Sending> {
        Some(Sending::Backup(tag.to_string()))
    }

    fn kind_of(web: &Web, id: &str) -> Option<Kind> {
        web.index_of(id).map(|at| web.nodes[at].kind)
    }

    fn touches(web: &Web, id: &str) -> usize {
        web.edges.iter().filter(|edge| edge.from == id || edge.to == id).count()
    }

    #[test]
    fn a_held_backup_is_a_node_of_its_own_with_a_grey_line() {
        let (me, b) = (id('a'), id('b'));
        let people = vec![
            Person { me: true, ..says(&me, Some(Sending::Relay), &[HELD_RELAY, TAG]) },
            says(&b, Some(Sending::Relay), &[HELD_RELAY]),
        ];
        let web = build(&people, &server(), Some(RELAY_ID));
        assert_eq!(kind_of(&web, TAG), Some(Kind::Backup));
        assert_eq!(web.nodes[web.index_of(TAG).unwrap()].name, None, "named by the map, from its tag");
        assert!(web.lines().contains(&edge(&me, TAG, State::Held)));
        assert_eq!(touches(&web, TAG), 1);
        // Right after the main relay in the nodes' order, so on the arc.
        assert_eq!(web.index_of(TAG), web.index_of(RELAY_ID).map(|at| at + 1));
    }

    #[test]
    fn a_backup_only_others_name_is_still_drawn() {
        let (me, b) = (id('a'), id('b'));
        let people = vec![
            Person { me: true, ..says(&me, Some(Sending::Relay), &[HELD_RELAY]) },
            says(&b, Some(Sending::Relay), &[HELD_RELAY, TAG]),
        ];
        let web = build(&people, &server(), Some(RELAY_ID));
        assert_eq!(kind_of(&web, TAG), Some(Kind::Backup));
        assert!(web.lines().contains(&edge(&b, TAG, State::Held)));
        assert!(!web.lines().iter().any(|line| line.0 == me && line.1 == TAG));
    }

    #[test]
    fn a_via_to_a_backup_carries_to_it_as_a_host_does() {
        let (me, b) = (id('a'), id('b'));
        let people = vec![
            Person { me: true, ..says(&me, Some(Sending::Relay), &[HELD_RELAY]) },
            says(&b, backup(TAG), &[TAG]),
        ];
        let web = build(&people, &server(), Some(RELAY_ID));
        let at = web.index_of(TAG).unwrap();
        assert_eq!(web.nodes[web.index_of(&b).unwrap()].says, Some(at));
        // Nobody reports: forth, and back too, as from someone on a host.
        assert!(carries(&web, &b, TAG) && carries(&web, TAG, &b));
        assert!(!web.lines().iter().any(|line| line.0 == b && line.1 == RELAY_ID), "not assumed on the relay");
    }

    /// A relay room of three with one backup. `failover`: nobody holds the
    /// main relay and everyone is on the backup.
    fn backup_room(failover: bool) -> (Vec<Person>, BTreeMap<String, Reported>) {
        let (a, b, c) = (id('a'), id('b'), id('c'));
        let roster = [a.as_str(), b.as_str(), c.as_str()];
        let (via, held, way): (Option<Sending>, &[&str], Option<LastHop>) =
            if failover { (backup(TAG), &[TAG], on_backup(TAG)) } else { (Some(Sending::Relay), &[HELD_RELAY, TAG], ON_RELAY) };
        let people = vec![
            Person { me: true, ..person(&a, via.clone(), held) },
            person(&b, via.clone(), held),
            person(&c, via.clone(), held),
        ];
        let reported = roster
            .iter()
            .map(|&author| {
                let ways: Vec<(&str, Option<LastHop>)> = roster.iter().filter(|&&other| other != author).map(|&other| (other, way.clone())).collect();
                report(author, &ways, &roster)
            })
            .collect();
        (people, reported)
    }

    #[test]
    fn with_the_main_relay_down_the_media_goes_through_the_backup() {
        let (people, reported) = backup_room(true);
        let web = build_reported(&people, &server(), Some(RELAY_ID), &reported);
        assert_eq!(web.nodes.len(), 5, "three people, the relay and the backup");
        assert_eq!(touches(&web, RELAY_ID), 0, "nobody reaches the main relay");
        let at = web.index_of(TAG).unwrap();
        assert_eq!(web.flows.len(), 6);
        assert!(web.flows.iter().all(|flow| flow.between() == [at]), "{:?}", web.flows);
        for c in ['a', 'b', 'c'] {
            assert!(carries(&web, &id(c), TAG) && carries(&web, TAG, &id(c)), "{c}");
        }
        assert!(people.iter().all(|person| disagreements(&web, &person.id).is_empty()));
    }

    #[test]
    fn with_both_held_the_media_goes_through_the_main_relay_and_the_backup_is_held() {
        let (people, reported) = backup_room(false);
        let web = build_reported(&people, &server(), Some(RELAY_ID), &reported);
        let relay = web.index_of(RELAY_ID).unwrap();
        assert!(web.flows.iter().all(|flow| flow.between() == [relay]), "{:?}", web.flows);
        let to_backup: Vec<&Edge> = web.edges.iter().filter(|edge| edge.to == TAG || edge.from == TAG).collect();
        assert_eq!(to_backup.len(), 3);
        assert!(to_backup.iter().all(|edge| edge.state == State::Held && edge.forth + edge.back == 0));
    }

    /// When the room splits, someone holding both relays who reads a sender
    /// on the backup alone says so, and is drawn reading them there.
    #[test]
    fn someone_holding_both_who_reads_a_sender_on_the_backup_is_drawn_reading_it_there() {
        let (a, b, c) = (id('a'), id('b'), id('c'));
        let roster = [a.as_str(), b.as_str(), c.as_str()];
        let people = vec![
            Person { me: true, ..person(&a, Some(Sending::Relay), &[HELD_RELAY, TAG]) },
            person(&b, backup(TAG), &[TAG]),
            person(&c, Some(Sending::Relay), &[HELD_RELAY]),
        ];
        let reported = BTreeMap::from([
            report(&a, &[(&b, on_backup(TAG)), (&c, ON_RELAY)], &roster),
            // c, on the main relay alone, reads b there: someone bridged it,
            // and nothing anyone holds says who.
            report(&c, &[(&b, ON_RELAY), (&a, ON_RELAY)], &roster),
        ]);
        let web = build_reported(&people, &server(), Some(RELAY_ID), &reported);
        assert_eq!(path(&web, &b, &a), ids(&[&b, TAG, &a]));
        assert_eq!(path(&web, &b, &c), ids(&[&b, RELAY_ID, &c]));
        let (relay, tag) = (web.index_of(RELAY_ID).unwrap(), web.index_of(TAG).unwrap());
        assert_eq!(disagreements(&web, &b), vec![Disagreement { says: tag, seen: relay, count: 1 }]);
    }

    #[test]
    fn at_most_four_backups_ours_first_then_the_most_named_and_one_sender_cannot_crowd_them_out() {
        let (me, b, c, hostile) = (id('a'), id('b'), id('c'), id('d'));
        let flood: Vec<String> = (0..16).map(|n| tag(0x100 + n)).collect();
        let mut flooded: Vec<&str> = flood.iter().map(String::as_str).collect();
        let (ours, shared) = (tag(0xfff), tag(0xffe));
        flooded.push(&shared);
        let people = vec![
            Person { me: true, ..says(&me, Some(Sending::Relay), &[HELD_RELAY, &ours]) },
            says(&b, Some(Sending::Relay), &[HELD_RELAY, &shared]),
            says(&c, Some(Sending::Relay), &[HELD_RELAY, &shared]),
            // Its via names a tag that does not make the cut.
            says(&hostile, backup(&flood[15]), &flooded),
        ];
        let web = build(&people, &server(), Some(RELAY_ID));
        let drawn: Vec<&str> = web.nodes.iter().filter(|node| node.kind == Kind::Backup).map(|node| node.id.as_str()).collect();
        assert_eq!(drawn.len(), BACKUPS_DRAWN);
        assert!(drawn.contains(&ours.as_str()) && drawn.contains(&shared.as_str()), "{drawn:?}");
        // Then by tag: the hostile sender's lowest two.
        assert!(drawn.contains(&flood[0].as_str()) && drawn.contains(&flood[1].as_str()), "{drawn:?}");
        // An undrawn tag in `via` is nothing said, and in `held` no line.
        assert_eq!(web.nodes[web.index_of(&hostile).unwrap()].says, None);
        assert_eq!(touches(&web, &hostile), 3, "shared and two of the flood, nothing more: {:?}", web.lines());
        // The same whatever order people arrive in.
        let reversed: Vec<Person> = people.iter().rev().cloned().collect();
        assert_eq!(build(&reversed, &server(), Some(RELAY_ID)), web);
    }

    #[test]
    fn a_malformed_tag_is_nothing_said() {
        let (me, b) = (id('a'), id('b'));
        // Made without the cleaning, as a caller could.
        let people = vec![
            Person { me: true, ..says(&me, Some(Sending::Relay), &[HELD_RELAY]) },
            says(&b, backup("relay:NOPE0000"), &["relay:0123", "relay:https://x"]),
        ];
        let web = build(&people, &server(), Some(RELAY_ID));
        assert!(web.nodes.iter().all(|node| node.kind != Kind::Backup));
        assert_eq!(web.nodes[web.index_of(&b).unwrap()].says, None);
        // The bad `held` entries are no backups, and name nobody either.
        assert_eq!(touches(&web, &b), 0);
    }

    #[test]
    fn a_backup_takes_its_own_verdict_and_not_the_main_relays() {
        use crate::net::health::Health;
        let (people, reported) = backup_room(true);
        let health = vec![
            verdict(HealthNode::Relay, Health::Sluggish),
            verdict(HealthNode::Backup(TAG.to_string()), Health::Good),
            verdict(HealthNode::Backup(tag(7)), Health::Held),
        ];
        let web = with_health(build_reported(&people, &server(), Some(RELAY_ID), &reported), RELAY_ID, &health);
        let of = |who: &str| web.nodes[web.index_of(who).unwrap()].health.as_ref().map(|shown| shown.shown);
        assert_eq!(of(TAG), Some(Health::Good));
        assert_eq!(of(RELAY_ID), Some(Health::Sluggish));
        assert!(web.index_of(&tag(7)).is_none(), "a verdict draws no node");
    }

    #[test]
    fn a_hundred_people_with_four_backups_build_quickly_and_the_same_every_time() {
        let tags: Vec<String> = (0..4).map(tag).collect();
        let people: Vec<Person> = (0..100)
            .map(|n| {
                let mut held: Vec<&str> = vec![HELD_RELAY];
                held.extend(tags.iter().map(String::as_str));
                let via = if n % 7 == 3 { backup(&tags[n % 4]) } else { Some(Sending::Relay) };
                Person { me: n == 42, ..says(&numbered(n), via, &held) }
            })
            .collect();
        let started = std::time::Instant::now();
        let web = build(&people, &server(), Some(RELAY_ID));
        let reversed: Vec<Person> = people.iter().rev().cloned().collect();
        let again = build(&reversed, &server(), Some(RELAY_ID));
        assert!(started.elapsed() < std::time::Duration::from_millis(200), "{:?}", started.elapsed());
        assert_eq!(web, again);
        assert_eq!(web.nodes.iter().filter(|node| node.kind == Kind::Backup).count(), 4);
    }
}
