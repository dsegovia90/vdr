//! Through whom someone's broadcasts reach us, and where our own go.
//!
//! **What we observe is the last hop only: which of our own sessions a
//! route came in on.** moq-net names it on the route itself
//! (`RouteInfo::peer_node`, origin.rs:800-813 in moq-net 0.22.3): the id the
//! session assigned its peer, for a route a session landed through a
//! `Link::Peer` or `Link::Upstream` handle of the origin, and nothing for a
//! route that entered here, published in-process or landed by a session on
//! a `Link::Local` handle. A route no longer carries the chain of hops it
//! came through, so nothing beyond our own session can be read off it.
//!
//! So every session a join dials is handed a peer handle of the inbound
//! origin, and its id is kept here with the way it is ([`Ways`]): the main
//! relay, a backup by tag, or a host by endpoint id. The sessions we
//! accept, a host's guests', keep the local handle, so a route naming no
//! session is one that came in on a guest's session (our own broadcasts are
//! never read back). Readers are only ever handed the selected route of a
//! path (read in the same doc comment), so the session named is the one the
//! library serves the broadcast from, and when the library moves the read to
//! another of our sessions in place the route is delivered again with the
//! new session's id (`RouteKind::Update`).
//!
//! **Why a peer handle, and what it costs.** The only other difference a
//! peer handle makes to a session of ours that matters here is discovery: a
//! client session on a local handle asks its peer only for what the
//! origin's readers want, one on a peer handle for everything its scope
//! reaches (moq-net's `discovery.rs`, pinned in `routes.rs`). The attendance
//! loop reads the whole room on every join, so both ask for the same thing:
//! every announcement in the room, and no media until something reads it.
//!
//! **Everything beyond the last hop is the sender's word.** What they say
//! in presence (`via`: where their media goes first) names the host before
//! the session we read them on: "via relay, from that host" is a member on
//! a host whose media the relay carries to us, and it is their claim, not
//! something any route shows. A relay or a backup before a host we read
//! them through is never named: it is not a person and has no tile. A path
//! of more than two hops (a host bridged to a host bridged to the relay) is
//! lost: it reads as the last hop and the sender's first.
//!
//! **The last hop is what serves the broadcast, not a measurement of where
//! the bytes came from**: the library serves a read from the route it
//! names, moving make-before-break (read in moq-net, not measured).

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use super::backup::Way;
use super::web::Hop;

/// Through whom someone's broadcasts reach us.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Arrival {
    /// Straight from them, with nobody between.
    Direct,
    /// Through the room's relay (or whatever we joined), and, when they say
    /// so, the host their media goes to first.
    Relay { from: Option<String> },
    /// Through one of the room's backup relays, by its tag, and the host
    /// before it when they say so.
    Backup { tag: String, from: Option<String> },
    /// Through a host, by endpoint id, and the host before it when they say
    /// so.
    Host { id: String, from: Option<String> },
}

/// Where our own broadcasts go.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Sending {
    /// To the room's relay.
    Relay,
    /// To one of the room's backup relays, by its tag (`backup::tag`): the
    /// main relay is not there. Never its link.
    Backup(String),
    /// To a host, by endpoint id: the relay is not there, or the call was
    /// moved to that host (both reach `sessions`' pick the same way).
    Host(String),
    /// Only to our own guests: we host, and nothing else carries.
    Guests,
}

/// Where the room meets, when that is a person's own endpoint rather than a
/// relay server: a room hosted with `--host` has no relay, and its creator's
/// session is what everyone joined.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MeetsAt {
    /// We host the room with `--host`: every guest is on our session.
    Us,
    /// We joined at `iroh://<id>/room`. A person when `id` turns up in the
    /// room; an iroh-enabled relay server otherwise, which never does.
    Endpoint(String),
}

/// The sessions of ours a route can name, by the id each assigned its peer,
/// while each lives: what turns a route's session into a way into the room.
///
/// Ids are drawn at random per connection by moq-tokio and kept across its
/// reconnects (read in its `connection.rs`), so one entry per dial, taken
/// back when the dial is dropped ([`Entered`]).
#[derive(Default)]
pub(crate) struct Ways(Mutex<HashMap<u64, Way>>);

impl Ways {
    /// Keeps `node` as `way` until the returned guard is dropped.
    pub(crate) fn enter(self: &Arc<Self>, node: moq_net::NodeId, way: Way) -> Entered {
        let node = node.get();
        if let Ok(mut ways) = self.0.lock() {
            ways.insert(node, way);
        }
        Entered { ways: self.clone(), node }
    }

    /// The way a route's session is, `None` for one we do not hold (any
    /// more).
    pub(crate) fn of(&self, node: u64) -> Option<Way> {
        self.0.lock().ok().and_then(|ways| ways.get(&node).cloned())
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.0.lock().map(|ways| ways.len()).unwrap_or(0)
    }
}

/// One session's entry in [`Ways`], taken back on drop: a dial is dropped
/// mid-await when a join lets a session go, so a removal written after an
/// await would never run.
pub(crate) struct Entered {
    ways: Arc<Ways>,
    node: u64,
}

impl Drop for Entered {
    fn drop(&mut self) {
        if let Ok(mut ways) = self.ways.0.lock() {
            ways.remove(&self.node);
        }
    }
}

/// Where a route came in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Entry {
    /// On no session of ours that names itself: a guest's, while we host.
    Here,
    /// On one of our sessions, which is this way into the room.
    Session(Way),
}

impl Entry {
    /// What a route's `peer_node` says, given the sessions we hold. `None`
    /// for a session we no longer hold: nothing to say until the route
    /// moves.
    pub(crate) fn of(node: Option<u64>, ways: &Ways) -> Option<Entry> {
        match node {
            None => Some(Entry::Here),
            Some(node) => ways.of(node).map(Entry::Session),
        }
    }
}

/// What we know beside the route when reading it.
pub(crate) struct Known<'a> {
    /// Whose route this is.
    pub(crate) who: &'a str,
    /// Where they say their media goes first (`via` in their presence).
    pub(crate) said: Option<&'a Sending>,
    /// The endpoint id on the far side of our session to the main relay,
    /// when it is a person in the room: a room hosted with `--host` is
    /// joined at `iroh://<host>/room`.
    pub(crate) far: Option<&'a str>,
}

/// Reads where someone's route came in.
pub(crate) fn read(entry: &Entry, known: &Known<'_>) -> Arrival {
    // The host before the last hop, on their word alone.
    let from = |last: Option<&str>| match known.said {
        Some(Sending::Host(id)) if id != known.who && Some(id.as_str()) != last => Some(id.clone()),
        _ => None,
    };
    let host = |id: &str| match id == known.who {
        true => Arrival::Direct,
        false => Arrival::Host { id: id.to_string(), from: from(Some(id)) },
    };
    match entry {
        Entry::Here => Arrival::Direct,
        Entry::Session(Way::Host(id)) => host(id),
        Entry::Session(Way::Main) => match known.far {
            Some(far) => host(far),
            None => Arrival::Relay { from: from(None) },
        },
        Entry::Session(Way::Backup(tag)) => Arrival::Backup { tag: tag.clone(), from: from(None) },
    }
}

/// The path between them and us as `routes.json` says it, nearest them
/// first: the sender's first host when they name one, then the last hop.
/// A backup is said as the meeting place, as the document has no word for
/// one.
pub(crate) fn path_of(arrival: &Arrival) -> Vec<Hop> {
    match arrival {
        Arrival::Direct => Vec::new(),
        Arrival::Relay { from } | Arrival::Backup { from, .. } => from.iter().cloned().map(Hop::Person).chain([Hop::Venue]).collect(),
        Arrival::Host { id, from } => from.iter().cloned().chain([id.clone()]).map(Hop::Person).collect(),
    }
}

/// The hosts someone's broadcasts pass through on their way to us, nearest
/// first: the host we read them through, and the one they say they send to
/// first. A host the route names is carrying their media for us, so a tile
/// can say so; a relay is not a person and has no tile.
pub(crate) fn through(arrival: &Arrival) -> Vec<String> {
    match arrival {
        Arrival::Direct => Vec::new(),
        Arrival::Relay { from } | Arrival::Backup { from, .. } => from.iter().cloned().collect(),
        Arrival::Host { id, from } => std::iter::once(id.clone()).chain(from.clone()).collect(),
    }
}

/// For the log: full ids, and "host" said, so a scripted run can be
/// judged by grepping for an id. A backup by its tag only, never its link.
pub(crate) fn arrival_log(arrival: &Arrival) -> String {
    let from = |from: &Option<String>| from.as_ref().map(|id| format!(", from host {id}")).unwrap_or_default();
    match arrival {
        Arrival::Direct => "directly".to_string(),
        Arrival::Relay { from: before } => format!("via relay{}", from(before)),
        Arrival::Backup { tag, from: before } => format!("via {}{}", super::backup::spoken(tag), from(before)),
        Arrival::Host { id, from: before } => format!("via host {id}{}", from(before)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TAG: &str = "relay:0a1b2c3d";

    fn reading(entry: Entry, who: &str, said: Option<Sending>, far: Option<&str>) -> Arrival {
        read(&entry, &Known { who, said: said.as_ref(), far })
    }

    fn host(id: &str, from: Option<&str>) -> Arrival {
        Arrival::Host { id: id.to_string(), from: from.map(str::to_string) }
    }

    fn on(way: Way) -> Entry {
        Entry::Session(way)
    }

    #[test]
    fn the_session_a_route_came_in_on_is_the_last_hop() {
        assert_eq!(reading(on(Way::Main), "m", Some(Sending::Relay), None), Arrival::Relay { from: None });
        assert_eq!(reading(on(Way::Backup(TAG.into())), "m", None, None), Arrival::Backup { tag: TAG.into(), from: None });
        assert_eq!(reading(on(Way::Host("h".into())), "m", Some(Sending::Host("h".into())), None), host("h", None));
    }

    #[test]
    fn a_hosts_own_through_our_session_to_it_is_direct() {
        assert_eq!(reading(on(Way::Host("h".into())), "h", Some(Sending::Guests), None), Arrival::Direct);
    }

    #[test]
    fn a_route_that_names_no_session_came_in_on_a_guests() {
        assert_eq!(reading(Entry::Here, "g", Some(Sending::Host("us".into())), None), Arrival::Direct);
    }

    #[test]
    fn the_host_before_the_last_hop_is_their_word() {
        // On a host, carried to us by the relay.
        let on_h = Some(Sending::Host("h".into()));
        assert_eq!(reading(on(Way::Main), "m", on_h.clone(), None), Arrival::Relay { from: Some("h".into()) });
        assert_eq!(reading(on(Way::Backup(TAG.into())), "m", on_h.clone(), None), Arrival::Backup { tag: TAG.into(), from: Some("h".into()) });
        // On one host, read through another.
        assert_eq!(reading(on(Way::Host("k".into())), "m", on_h.clone(), None), host("k", Some("h")));
        // On the host we read them through: nobody before it.
        assert_eq!(reading(on(Way::Host("h".into())), "m", on_h, None), host("h", None));
        // A relay before a host is no person, and a sender cannot name itself.
        assert_eq!(reading(on(Way::Host("k".into())), "m", Some(Sending::Relay), None), host("k", None));
        assert_eq!(reading(on(Way::Main), "m", Some(Sending::Host("m".into())), None), Arrival::Relay { from: None });
    }

    #[test]
    fn in_a_room_hosted_with_host_the_far_side_is_that_host() {
        assert_eq!(reading(on(Way::Main), "x", None, Some("x")), Arrival::Direct, "the host's own");
        assert_eq!(reading(on(Way::Main), "m", Some(Sending::Host("x".into())), Some("x")), host("x", None), "another guest's");
    }

    #[test]
    fn a_session_is_known_until_its_dial_is_dropped() {
        let ways = Arc::new(Ways::default());
        let node = moq_net::NodeId::random();
        let entered = ways.enter(node, Way::Host("h".into()));
        assert_eq!(Entry::of(Some(node.get()), &ways), Some(on(Way::Host("h".into()))));
        assert_eq!(Entry::of(None, &ways), Some(Entry::Here));
        drop(entered);
        assert_eq!(Entry::of(Some(node.get()), &ways), None, "a session we no longer hold says nothing");
        assert_eq!(ways.len(), 0);
    }

    #[test]
    fn every_host_a_route_names_is_passed_through_and_a_relay_is_nobody() {
        assert!(through(&Arrival::Direct).is_empty());
        assert!(through(&Arrival::Relay { from: None }).is_empty());
        assert!(through(&Arrival::Backup { tag: TAG.into(), from: None }).is_empty());
        assert_eq!(through(&Arrival::Relay { from: Some("h".into()) }), ["h"]);
        assert_eq!(through(&Arrival::Backup { tag: TAG.into(), from: Some("h".into()) }), ["h"]);
        assert_eq!(through(&host("h", None)), ["h"]);
        assert_eq!(through(&host("h", Some("k"))), ["h", "k"]);
    }

    #[test]
    fn a_path_is_their_first_host_then_the_last_hop() {
        let person = |id: &str| Hop::Person(id.to_string());
        assert_eq!(path_of(&Arrival::Direct), []);
        assert_eq!(path_of(&Arrival::Relay { from: None }), [Hop::Venue]);
        assert_eq!(path_of(&Arrival::Relay { from: Some("h".into()) }), [person("h"), Hop::Venue]);
        assert_eq!(path_of(&Arrival::Backup { tag: TAG.into(), from: None }), [Hop::Venue]);
        assert_eq!(path_of(&host("k", Some("h"))), [person("h"), person("k")]);
    }

    #[test]
    fn logs_say_ids_and_a_backup_by_tag() {
        assert_eq!(arrival_log(&host("h", None)), "via host h");
        assert_eq!(arrival_log(&host("h", Some("k"))), "via host h, from host k");
        assert_eq!(arrival_log(&Arrival::Direct), "directly");
        assert_eq!(arrival_log(&Arrival::Relay { from: Some("h".into()) }), "via relay, from host h");
        assert_eq!(arrival_log(&Arrival::Backup { tag: TAG.into(), from: None }), "via backup 0a1b2c3d");
    }
}
