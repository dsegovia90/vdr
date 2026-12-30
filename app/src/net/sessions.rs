//! A join that can meet in more than one place: the room's relay and the
//! members who host it, dialled together, the call living on whatever answers.
//!
//! **Only a join that has somewhere else to go comes here**: the room has
//! hosts saved or invited, or we host it ourselves. Everyone else joins
//! through the single session `connect` makes, wired exactly as before.
//!
//! **Listen on all, carry on one, one stream everywhere.** Every session
//! lands in the same inbound origin. What we publish is offered through an
//! origin of its own per session ([`Gate`]), every gate naming each of our
//! broadcasts by its one identity, so all our ways in are one stream to the
//! library: when the route a viewer reads by dies or another becomes best,
//! the library carries the read across in place, with no new broadcast and
//! no withdrawal of the path (`routes.rs` pins it). It carries on one
//! session, the first live one in [`targets`]' order, at its way's price;
//! one more holds a spare at a price that keeps it unused. Every price, of a
//! link and of an offer, is `price`'s, whose module doc has the whole table
//! and why. Offered on every session at once, a stream would be pulled once
//! per route a viewer happened to rank first: one upload per host instead of
//! one.
//!
//! **The order is the relay, then the hosts by endpoint id**, which every app
//! works out the same way from the same saved list without asking anyone. So
//! when the relay is down, everyone who can reach the same first host meets
//! there, and nobody's media has to cross between hosts.
//!
//! **A room's backup relays come between the two** (`backup::Way`): the
//! main relay, the backups by tag, then the hosts. A backup is a relay in
//! every way that matters here: dialled with its own link and token and no
//! door, priced a step above the main relay and far below any host (so a
//! viewer prefers it over any host), and judged by the quiet detector, so one that freezes while it
//! carries is left as the main relay is. What stays the main relay's alone:
//! the start's [`HOLD`] for it to answer first, the word "relay" in what we
//! say, and the room's identity. A member whose link names no backup is on
//! the main relay only: with it down, nothing carries between it and the
//! rest, as with a host nobody else reaches.
//!
//! **Backups come and go during a call too** ([`Backups`],
//! [`reconcile_backups`]): the interface hands the join the whole set it
//! should hold whenever it changes (a backup added or removed on the
//! Topology tab), and the join dials the new ones and lets go of the rest,
//! by the same make-before-break as a host it no longer wants. The
//! interface alone decides what is in the set, so what the room's presence
//! names goes through it and never comes here directly. What comes back out
//! is what we announce ([`said_backups`]): the backups whose session works
//! for us, for whoever joined without them.
//!
//! **Moving is make-before-break**: the new offer is made (or the spare
//! re-priced) before the old one is withdrawn, so a viewer always has a
//! route of the one stream to be carried across to. The old offer is never
//! dropped on its own: a session that died carries nothing, and one that
//! comes back finds it still offered. Moving down happens at once; moving
//! back up waits until the better session has held for [`HOLD`], so a relay
//! that flaps does not drag everyone with it.
//!
//! **Host links are dear** (`price::link`): a member dials a host as an
//! expensive link, so a viewer reaching someone both ways prefers the relay.
//! Without it a host's own video, one hop away directly and two through a
//! relay, would be pulled straight from the host by every member: N-1 uploads
//! on the host's line while the relay sat idle.
//!
//! **A host publishes everything on every session.** Its one shared origin is
//! the bridge between its guests and the rest of the room, and a guest's
//! broadcast has to reach the relay through it with its own route intact,
//! which an offer re-made through a gate would lose. Pricing keeps the extra
//! routes unused while a cheaper one exists. A host dials only the hosts
//! whose id sorts below its own, so two hosts hold one session between them,
//! not two.
//!
//! **A host heard of during the call is dialled then** ([`Learned`],
//! [`Hosts`]), by the same rules as one known at join: its door, its price,
//! the spare. Two hosts that have not dialled each other make two rooms when
//! the relay goes, each with whoever reaches it, so the rule above has to
//! hold whichever of them joined first. A session is added at the end of the
//! list but ranked by id ([`ranked`]), so our media still goes where
//! everyone else's does. It is hung up when the host's presence says it no
//! longer hosts, or names another door; a host that left is let go only once
//! its session has ended, never on the word alone (see [`Hosts`]).
//!
//! **Known limit: a partition.** A guest who can reach only a host, while that
//! host cannot reach a relay everyone else is on, loses whoever offers on the
//! relay: their media goes one way, and nothing carries it across. Accepted
//! for now, because the common failure is the relay itself going down, which
//! this handles; telling a bridged host from a cut-off one needs more than
//! what a session can see, and belongs with promotion policy.
//!
//! **The call can be moved to a host, as an experiment** (`super::super::moves`
//! says how the room agrees where). Following a move does two things here.
//! The chosen host goes first in the order our media is offered in, so our
//! offer moves there the way it moves anywhere, and falls back to the usual
//! order when we cannot reach it, the host bridging us in from the relay. And
//! our link to that host is dialled again as the cheapest link of all, below
//! the relay's, because moving offers alone would not move the media: the
//! host bridges everything to the relay, and the relay's routes would still
//! win at every viewer, so the media would go through the host and then the
//! relay anyway. A link's price is fixed for the life of its session, hence
//! the redial; the old session is kept a moment, as an old offer is. **Known
//! limit: links between hosts are not re-priced**, only links from the
//! members who dial the chosen host, so a second host still reaches the room
//! through the relay while it is up.
//!
//! **The estimate follows the session carrying our media**, as do the
//! connection figures in the Network tab and in the report we send: that link
//! is what our encoding has to fit. A host with no outgoing session left falls
//! back to its guests' links, which are then what carries its media.
//!
//! **A spare offer, always.** With one offer, a session that dies leaves
//! viewers with no route to us at all: the library holds the route
//! unavailable for under a second, then takes the path offline, and our
//! media is back only once our offer has moved and been announced afresh,
//! a new read from our newest group (the attendance loop's grace keeps the
//! tile). So the same identity is also offered on a second session, the
//! first other live one in [`pick`]'s order ([`spare`]), at a price
//! (`price::SPARE` more than any carrier's) that keeps it unused while the
//! carrier works. Viewers then hold a route of the one stream that outlives
//! the carrier, and the library carries every read across to it in place:
//! about 30 ms on a
//! carrier that closes (`routes.rs`, and on two of our relays). When the
//! carrier goes or the call moves, the spare is promoted by **re-pricing it
//! in place**, not by withdrawing one offer and making another, and the
//! next live session becomes the spare. An offer is withdrawn only when its
//! session leaves the pair, and only through its own gate.
//!
//! **Never on a backup we only heard announced** ([`may_hold_spare`]). A
//! backup named in someone's presence is a relay anyone in the room could
//! have named; we dial it, and our media moves to it if the call fails over
//! there, but it holds no standing copy of our media while another way
//! carries us. The spare goes to the next way in the shared order that may
//! hold it: a chosen backup (from our link, or kept as our own), else a
//! host. With nothing allowed there is no spare, and a failover to an
//! announced backup is the path going offline and coming back, as above.
//!
//! Every route to our carrier is cheaper than our spare, wherever it is
//! read: through the relay, through a host bridging two relays, through two
//! hosts while the relay is down (`price`'s tests work each one out, and the
//! socket tests below measure the spare session's upload with everything
//! healthy).
//!
//! **A relay that stops answering** without closing still holds the best
//! route to us at every viewer until something marks it: the library ranks
//! every route through a session unheard for twice its ping interval below
//! the rest (draining, read in moq-net's `RouteInfo::draining`), so reads
//! move to the spare then, in place, about two seconds after the freeze on
//! our one-second pings (seen on two of our relays).
//!
//! **So a relay that goes quiet is left sooner** (`super::super::quiet` has
//! the rule and why it is relative): each pass samples what every session has
//! received, and a relay session that has heard nothing for its limit while
//! another of ours (or, when we host, a guest's session) has been heard is
//! given up ([`Member::give_up`]). That hangs it up from our side, so its
//! routes go here as a lost session's do, and every read through it is
//! carried across to whatever route of the stream is left; the same pass
//! promotes the spare. It then rests and is dialled again
//! like any session that ended, and our media waits a hold before moving back
//! to it that grows each time it is left again soon after
//! (`quiet::Hold`). Everyone acts by the same rule on their own session:
//! members, and the host a second later, so that its members' media has
//! moved to it before it lets go of the relay.
//!
//! **A relay that says it is going away** (a GOAWAY, which our relay sends
//! on SIGINT or SIGTERM) makes its session [`State::Draining`]: still heard
//! through, still counted as a way in, but never picked to carry our media
//! or a spare. So our media moves make before break while the old session
//! still serves, and the library itself already ranks every route through
//! a draining session last, so reads move to the spare in place before the
//! relay's deadline. How the session is dialled again meanwhile is
//! `Restart::Handoff`'s (see `join`): once, and then held until the relay
//! closes it. A session our own client moves off the WebSocket fallback is
//! not draining, though moq-tokio reports both as a migration.
//!
//! **A host needs no spare.** It offers its one origin on every session, so
//! viewers already hold its own media through the relay and directly, under
//! its routes' own identities, and it holds each member through the relay
//! and through the member's spare: when the relay goes, its own readers and
//! its guests' are carried across like anyone's.
//!
//! **A host learns the relay's routes because its sessions ask for the
//! whole room.** Every session a join dials is handed a peer handle of the
//! inbound origin (`Link::Peer`), so that each route names the session it
//! came in on (`arrival`), and a client session on a peer handle asks its
//! peer for everything its scope reaches (read in moq-net's
//! `discovery.rs`). On a local handle it would ask only for what the
//! origin's readers want, which on a join is the same, since its attendance
//! loop reads the whole room; a bridge on local handles that nobody reads
//! asks for nothing and carries nothing (pinned in `routes.rs`). The
//! sessions a host accepts keep the local handle: a route naming no session
//! is a guest's.

use std::sync::Arc;
use std::time::{Duration, Instant};

use futures_channel::mpsc::UnboundedSender;
use futures_util::StreamExt as _;

use super::super::adapt;
use super::super::backup::{self, Way};
use super::super::door;
use super::super::health;
use super::super::price::{self, Kind, Role};
use super::super::quiet::{self, Quiet};
use super::super::status::{RemoteStatus, Via};
use super::super::{Metrics, PeerStats};
use super::{Abort, Keyframes, Peer, TURNED_AWAY, ending, is_refusal, redacted};

/// How long a better session must stay up before our media moves back to it.
pub(super) const HOLD: Duration = Duration::from_secs(2);

/// How long an ended session waits before it is dialled again, while the
/// call goes on elsewhere. Said in the log as "15s"; change both together.
pub(super) const REST: Duration = Duration::from_secs(15);

/// How long an old offer outlives the new one being made: long enough for
/// the new one to be announced, after which the viewer's subscription moves
/// across rather than ending.
const MOVE_OVERLAP: Duration = Duration::from_secs(1);

/// How often the set looks at its timers and at whether we still host.
const TICK: Duration = Duration::from_millis(250);

/// Where one session goes.
#[derive(Clone, PartialEq)]
pub(super) struct Target {
    /// Which way into the room: the main relay, a backup relay by its tag, or
    /// a host by its endpoint id.
    pub(super) way: Way,
    /// What to dial. A host's carries its door and a relay's its token:
    /// never logged, and each only ever sent to the place it names.
    pub(super) url: url::Url,
}

/// By hand: a host's URL carries its door, a relay's its token.
impl std::fmt::Debug for Target {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Target").field("way", &self.way).finish_non_exhaustive()
    }
}

impl Target {
    /// The host's endpoint id, for a host.
    pub(super) fn host(&self) -> Option<&str> {
        match &self.way {
            Way::Host(id) => Some(id),
            Way::Main | Way::Backup(_) => None,
        }
    }

    /// A relay server, the main one or a backup: dialled and judged as a
    /// relay, never as a host.
    pub(super) fn relay_like(&self) -> bool {
        !matches!(self.way, Way::Host(_))
    }

    /// A backup relay at `url` (a cleaned link, its token alone in the query).
    pub(super) fn backup(url: url::Url) -> Self {
        Target {
            way: Way::Backup(backup::tag(&backup::identity(&url))),
            url,
        }
    }
}

/// The sessions a join holds, in the order our media prefers them: the main
/// relay, then each backup relay by tag, then each host by endpoint id (see
/// `backup::Way`). Leaves out ourselves, a host that is the relay we were
/// given or one of its backups, a backup that is the main relay, a second
/// link to one backup, and a host whose door is not one. A host (`hosting`)
/// dials only hosts below its own id: the one above dials it.
///
/// **A backup is dialled with its own link and nothing else**: its token goes
/// to it alone, as the main relay's goes to the main relay.
pub(super) fn targets(relay: &url::Url, backups: &[url::Url], hosts: &[door::Known], me: &str, hosting: bool) -> Vec<Target> {
    let relays = backup_targets(relay, backups);
    let mut ids: Vec<&door::Known> = hosts
        .iter()
        .filter(|host| dials(&host.id, relay, me, hosting))
        .filter(|host| !relays.iter().any(|backup| backup.url.host_str() == Some(host.id.as_str())))
        .collect();
    ids.sort_by(|a, b| a.id.cmp(&b.id));
    ids.dedup_by(|a, b| a.id == b.id);
    let mut targets = vec![Target {
        way: Way::Main,
        url: relay.clone(),
    }];
    targets.extend(relays);
    targets.extend(ids.into_iter().filter_map(|host| target(relay, host)).take(HOSTS_DIALLED));
    targets
}

/// The backup relays of [`targets`], alone: by tag, none that is the main
/// relay `relay`, one link per relay (the first given), at most
/// `backup::BACKUPS_KEPT`. What a join holds sessions to, at the start and
/// each time the set it is handed changes.
pub(super) fn backup_targets(relay: &url::Url, backups: &[url::Url]) -> Vec<Target> {
    let main = backup::identity(relay);
    let mut relays: Vec<Target> = backups
        .iter()
        .filter(|url| backup::identity(url) != main)
        .map(|url| Target::backup(url.clone()))
        .collect();
    relays.sort_by(|a, b| a.way.cmp(&b.way));
    relays.dedup_by(|a, b| a.way == b.way);
    relays.truncate(backup::BACKUPS_KEPT);
    relays
}

/// Whether a join dials the host `id`: never ourselves or the relay we were
/// given, and from a host only a host below it, so two hosts hold one
/// session between them, whichever of them heard of the other first.
pub(super) fn dials(id: &str, relay: &url::Url, me: &str, hosting: bool) -> bool {
    id != me && Some(id) != relay.host_str() && (!hosting || id < me)
}

/// Where a host is dialled: its endpoint, at the relay room's path, with its
/// door. `None` for a door that is not one.
pub(super) fn target(relay: &url::Url, host: &door::Known) -> Option<Target> {
    if !door::is_door(&host.door) {
        return None;
    }
    let mut url = url::Url::parse(&format!("iroh://{}", host.id)).ok()?;
    url.set_path(relay.path());
    url.query_pairs_mut().append_pair(door::PARAM, &host.door);
    Some(Target {
        way: Way::Host(host.id.clone()),
        url,
    })
}

/// The most hosts a join holds sessions to: as many as a room keeps.
pub(super) const HOSTS_DIALLED: usize = crate::recent::HOSTS_KEPT;

/// What the room's presence tells a join about a host as the call goes on.
#[derive(Debug)]
pub(super) enum Learned {
    /// It hosts the room, dialled at this target (which carries its door).
    Host(Target),
    /// Its presence says it no longer hosts the room.
    Stopped(String),
    /// It left the room: its presence went for longer than the attendance
    /// loop's grace, or it said goodbye.
    Left(String),
}

/// The hosts a join wants a session to: those known at join and those heard
/// since, less any that stopped hosting.
///
/// **The lowest ids are dialled, not the latest heard**, past
/// [`HOSTS_DIALLED`] ([`kept`]): everyone who hears the same hosts then holds
/// the same ones whatever order they heard them in, and our media goes to the
/// lowest one when the relay is down, so everyone meets there.
///
/// **A host that left is kept until its session ends.** Its leave is read
/// off its presence going, which is also what our own link failing looks
/// like when that session was the only way to it; cutting a session that
/// still works, or one the stack is still redialling, on that word could end
/// a call that would have carried on. A host whose session gave up after it
/// left is let go, and found again if its presence is heard again.
///
/// **A host's door is acted on at most once per [`DOOR_SETTLE`]**, the
/// latest heard winning: each change of door can mean a dial, ours and
/// everyone's, and a door is whatever someone's presence says.
#[derive(Debug, Default)]
pub(super) struct Hosts {
    wanted: std::collections::BTreeMap<String, Target>,
    left: std::collections::BTreeSet<String>,
    /// A door heard while the last one acted on was still settling.
    pending: std::collections::BTreeMap<String, Target>,
    /// When each host's door was last acted on.
    changed: std::collections::BTreeMap<String, Instant>,
}

/// How long a host's door is held before another change of it is acted on.
pub(super) const DOOR_SETTLE: Duration = Duration::from_secs(5);

impl Hosts {
    pub(super) fn new(known: impl IntoIterator<Item = Target>) -> Self {
        let mut hosts = Self::default();
        for target in known {
            if let Some(id) = target.host().map(str::to_string) {
                hosts.wanted.insert(id, target);
            }
        }
        hosts
    }

    /// Takes in what presence said `now`. Whether it changed what is wanted;
    /// a door changed too soon after the last waits for [`Self::settle`].
    pub(super) fn learn(&mut self, learned: Learned, now: Instant) -> bool {
        match learned {
            Learned::Host(target) => {
                let Some(id) = target.host().map(str::to_string) else { return false };
                let back = self.left.remove(&id);
                self.pending.remove(&id);
                match self.wanted.get(&id) {
                    Some(had) if *had == target => back,
                    Some(_) if self.changed.get(&id).is_some_and(|at| now.duration_since(*at) < DOOR_SETTLE) => {
                        self.pending.insert(id, target);
                        back
                    }
                    _ => {
                        self.changed.insert(id.clone(), now);
                        self.wanted.insert(id, target);
                        true
                    }
                }
            }
            Learned::Stopped(id) => {
                self.left.remove(&id);
                self.pending.remove(&id);
                self.changed.remove(&id);
                self.wanted.remove(&id).is_some()
            }
            Learned::Left(id) => self.wanted.contains_key(&id) && self.left.insert(id),
        }
    }

    /// Acts on each door that waited out [`DOOR_SETTLE`]. Whether any did.
    pub(super) fn settle(&mut self, now: Instant) -> bool {
        let due: Vec<String> = self
            .pending
            .keys()
            .filter(|id| self.changed.get(*id).is_none_or(|at| now.duration_since(*at) >= DOOR_SETTLE))
            .cloned()
            .collect();
        for id in &due {
            if let Some(target) = self.pending.remove(id) {
                self.changed.insert(id.clone(), now);
                self.wanted.insert(id.clone(), target);
            }
        }
        !due.is_empty()
    }

    /// Whether `id` has left the room since it was last heard hosting.
    pub(super) fn has_left(&self, id: &str) -> bool {
        self.left.contains(id)
    }

    /// Lets a host that left go, once its session has ended.
    pub(super) fn let_go(&mut self, id: &str) {
        if self.left.remove(id) {
            self.wanted.remove(id);
            self.pending.remove(id);
            self.changed.remove(id);
        }
    }

    /// Every host wanted, by id; [`kept`] says which to hold.
    pub(super) fn want(&self) -> Vec<&Target> {
        self.wanted.values().collect()
    }
}

/// The backup relays a join wants a session to: those it started with,
/// then whatever set the interface hands it from then on (the Topology tab
/// adding or removing one, later what the room announces). The interface
/// decides what is in the set; this only follows it.
///
/// **One no longer in the set is let go at once**: it was removed here, and
/// a removal is never a guess. **A new link for one in the set is acted on
/// at most once per [`DOOR_SETTLE`]**, the latest winning, as a host's door
/// is: each can mean a dial.
#[derive(Debug, Default)]
pub(super) struct Backups {
    wanted: std::collections::BTreeMap<String, Target>,
    /// A link given while the last one acted on was still settling.
    pending: std::collections::BTreeMap<String, Target>,
    /// When each backup's link was last acted on.
    changed: std::collections::BTreeMap<String, Instant>,
}

impl Backups {
    pub(super) fn new(known: impl IntoIterator<Item = Target>) -> Self {
        let mut backups = Self::default();
        for target in known {
            if let Way::Backup(tag) = &target.way {
                backups.wanted.insert(tag.clone(), target);
            }
        }
        backups
    }

    /// Takes in the whole set the join should now hold, as links, beside
    /// the main relay `relay`. Whether it changed what is wanted; a link
    /// changed too soon after the last waits for [`Self::settle`].
    pub(super) fn set(&mut self, relay: &url::Url, urls: &[url::Url], now: Instant) -> bool {
        let given: std::collections::BTreeMap<String, Target> = backup_targets(relay, urls)
            .into_iter()
            .filter_map(|target| match &target.way {
                Way::Backup(tag) => Some((tag.clone(), target)),
                _ => None,
            })
            .collect();
        let gone: Vec<String> = self.wanted.keys().filter(|tag| !given.contains_key(*tag)).cloned().collect();
        let mut changed = !gone.is_empty();
        for tag in gone {
            self.wanted.remove(&tag);
            self.pending.remove(&tag);
            self.changed.remove(&tag);
        }
        for (tag, target) in given {
            self.pending.remove(&tag);
            match self.wanted.get(&tag) {
                Some(had) if *had == target => {}
                Some(_) if self.changed.get(&tag).is_some_and(|at| now.duration_since(*at) < DOOR_SETTLE) => {
                    self.pending.insert(tag, target);
                }
                _ => {
                    self.changed.insert(tag.clone(), now);
                    self.wanted.insert(tag, target);
                    changed = true;
                }
            }
        }
        changed
    }

    /// Acts on each link that waited out [`DOOR_SETTLE`]. Whether any did.
    pub(super) fn settle(&mut self, now: Instant) -> bool {
        let due: Vec<String> = self
            .pending
            .keys()
            .filter(|tag| self.changed.get(*tag).is_none_or(|at| now.duration_since(*at) >= DOOR_SETTLE))
            .cloned()
            .collect();
        for tag in &due {
            if let Some(target) = self.pending.remove(tag) {
                self.changed.insert(tag.clone(), now);
                self.wanted.insert(tag.clone(), target);
            }
        }
        !due.is_empty()
    }

    /// Every backup wanted, by tag.
    pub(super) fn want(&self) -> Vec<&Target> {
        self.wanted.values().collect()
    }
}

/// Which of the `wanted` hosts, sorted by id, to hold a session to: every one
/// whose session already works (`working`), then the lowest of the rest, up
/// to [`HOSTS_DIALLED`] in all.
///
/// **A session that works is never given up for a lower id.** A door is
/// whatever someone's presence says, so eight made-up hosts with low ids
/// would otherwise push out every real one and split the room again when the
/// relay goes. The price: past eight hosts, members who heard them in
/// different orders can hold slightly different sets, and some media may
/// cross between hosts. That is the safer side: a host that bridges is
/// slower, a host nobody holds a session to is a split.
pub(super) fn kept(wanted: &[&str], working: &[&str]) -> Vec<String> {
    let mut kept: Vec<String> = wanted.iter().filter(|id| working.contains(id)).map(|id| id.to_string()).collect();
    for id in wanted {
        if kept.len() >= HOSTS_DIALLED {
            break;
        }
        if !kept.iter().any(|held| held == id) {
            kept.push(id.to_string());
        }
    }
    kept
}

/// The order of `members` our media prefers: the main relay, the backups by
/// tag, then the hosts by endpoint id, whatever order they were added in,
/// with any retired last.
fn ranked(members: &[Member]) -> Vec<usize> {
    let mut order: Vec<usize> = (0..members.len()).collect();
    order.sort_by(|&a, &b| {
        let key = |at: usize| (members[at].state == State::Retired, &members[at].target.way);
        key(a).cmp(&key(b))
    });
    order
}

/// Where one session is.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum State {
    /// Dialled, not up yet.
    Dialing,
    /// Up since then.
    Live(Instant),
    /// Up, but its far side said it is going away: it still serves what it
    /// carries, and we still hear through it, but nothing new of ours goes
    /// onto it. A session that a GOAWAY reached refuses new requests, so not
    /// even a spare could be pulled through it.
    Draining,
    /// Dropped; the stack is redialling it.
    Redialling,
    /// Gave up; dialled again from then if the call is still going.
    Resting(Instant),
    /// Turned away; not dialled again this call.
    Refused,
    /// A host no longer wanted: it stopped hosting, its door changed, or it
    /// left and its session ended. Never dialled again; a host heard again
    /// gets a session of its own.
    Retired,
}

impl State {
    /// Up and taking new offers: where our media or a spare may go.
    fn live(self) -> bool {
        matches!(self, State::Live(_))
    }

    /// Up at all, draining included: what we hear through, and what keeps
    /// the call going.
    fn up(self) -> bool {
        matches!(self, State::Live(_) | State::Draining)
    }

    /// Still trying, so the call is not over while this is.
    fn trying(self) -> bool {
        matches!(self, State::Dialing | State::Redialling)
    }
}

/// Which session carries our media: `current` while it is live, unless a
/// better one has held for [`HOLD`]; otherwise the best live one at once.
/// `None` when none is live.
///
/// **The relay gets [`HOLD`] from the start of the join to answer first.**
/// Without it the first session up wins, which on a quick link to a host is
/// the host, and our media would go through it for two seconds before moving
/// back: a move at the start of every join, for nothing.
///
/// `preferred`, the host the call has been moved to, goes first in the order
/// and the rest keep theirs; when it is not live the order is the usual one.
///
/// `holds` is each session's own hold before our media moves up to it, where
/// one was left as quiet and has been made to wait longer ([`quiet::Hold`]);
/// [`HOLD`] for any it does not name. A draining session is never picked: it
/// is not live.
pub(super) fn pick(
    states: &[State],
    current: Option<usize>,
    now: Instant,
    started: Instant,
    preferred: Option<usize>,
    holds: &[Duration],
) -> Option<usize> {
    if states.first() == Some(&State::Dialing) && now.duration_since(started) < HOLD {
        return None;
    }
    let order = order(states.len(), preferred);
    if let Some(current) = current.filter(|&at| states.get(at).is_some_and(|state| state.live())) {
        let rank = order.iter().position(|&at| at == current).unwrap_or(order.len());
        let held = order[..rank]
            .iter()
            .copied()
            .find(|&at| {
                let hold = holds.get(at).copied().unwrap_or(HOLD);
                matches!(states[at], State::Live(since) if now.duration_since(since) >= hold)
            });
        return Some(held.unwrap_or(current));
    }
    order.into_iter().find(|&at| states[at].live())
}

/// The order our media prefers the sessions in: `preferred` first, when it
/// is one of them, and the rest as listed.
fn order(len: usize, preferred: Option<usize>) -> Vec<usize> {
    let preferred = preferred.filter(|&at| at < len);
    preferred.into_iter().chain((0..len).filter(|&at| Some(at) != preferred)).collect()
}

/// Which session keeps the spare offer beside `carrier`: the first other live
/// one in [`pick`]'s order, so it is where our media would go next, among
/// those that carry a route's price (`priced`). One that does not would hand
/// the spare on free, and whoever reached us only that way would pull it.
/// No hold: a spare carries nothing until it is needed. Never a draining
/// session, even with nothing else: its far side refuses new requests, so a
/// spare there could never be pulled, and it is about to close anyway.
/// `allowed` is `priced` and [`may_hold_spare`] together, one per session.
pub(super) fn spare(states: &[State], allowed: &[bool], carrier: usize, preferred: Option<usize>) -> Option<usize> {
    order(states.len(), preferred)
        .into_iter()
        .filter(|&at| at != carrier)
        .find(|&at| states[at].live() && allowed.get(at).copied().unwrap_or(false))
}

/// Whether the session reaching `way` may hold our spare offer: any way in
/// but a backup we know of only from someone's presence (`announced`, by
/// tag; see `backup::Handed`).
pub(super) fn may_hold_spare(way: &Way, announced: &std::collections::BTreeSet<String>) -> bool {
    match way {
        Way::Backup(tag) => !announced.contains(tag),
        Way::Main | Way::Host(_) => true,
    }
}

/// Whether a session at `version` carries a route's price. moq-lite-06 added
/// it; older versions, and the IETF drafts we never speak to each other, do
/// not. Read from the name, so a later lite version counts as carrying it.
pub(super) fn carries_price(version: moq_net::Version) -> bool {
    let name = version.as_str();
    name.starts_with("moq-lite-") && !matches!(name, "moq-lite-01" | "moq-lite-02" | "moq-lite-03" | "moq-lite-04" | "moq-lite-05")
}

/// Where we say our media goes (`via` in presence), given the way the
/// session carrying it reaches.
///
/// **A host the call has moved to says its guests**, though it still offers
/// on the relay: everyone who follows the move reads it directly, so saying
/// "relay" drew it on the room's map as sending to a relay nobody pulled
/// from. Anyone who does not follow the move and does read it through the
/// relay says so in their own report of routes, which the map draws as it
/// is. The session to the relay stays in what we say we hold.
pub(super) fn says(carrier: &Way, serving: bool, call_host: Option<&str>, me: &str) -> super::super::arrival::Sending {
    use super::super::arrival::Sending;
    match carrier {
        _ if serving && call_host == Some(me) => Sending::Guests,
        Way::Main => Sending::Relay,
        Way::Backup(tag) => Sending::Backup(tag.clone()),
        Way::Host(id) => Sending::Host(id.clone()),
    }
}

/// What the status line says about where we are: `ways` beside `states`,
/// one each.
pub(super) fn via(states: &[State], ways: &[&Way], hosting: bool) -> Via {
    let up = |kind: fn(&Way) -> bool| states.iter().zip(ways).filter(|(state, way)| state.up() && kind(way)).count();
    Via {
        relay: up(|way| *way == Way::Main) > 0,
        backups: up(|way| matches!(way, Way::Backup(_))),
        hosts: up(|way| matches!(way, Way::Host(_))),
        hosting,
    }
}

/// How a join over several sessions ends: `None` while it goes on. It goes
/// on while anything is up, anything is still being tried, or we host. At the
/// end the reason is the relay's, or "turned away" if every one refused us.
pub(super) fn ended(states: &[State], hosting: bool, errors: &[Option<String>]) -> Option<String> {
    if hosting || states.iter().any(|state| state.up() || state.trying()) {
        return None;
    }
    if states.iter().filter(|state| **state != State::Retired).all(|state| *state == State::Refused) {
        return Some(TURNED_AWAY.to_string());
    }
    Some(
        errors
            .iter()
            .flatten()
            .next()
            .cloned()
            .unwrap_or_else(|| "every way into the room closed".to_string()),
    )
}

/// What one session offers of ours: an origin of its own, with a claim on
/// each of our paths, priced for that session alone.
///
/// **A gate per session, because a price is per session.** A session
/// publishes one whole origin, so offering our media on some sessions and
/// not others, and at the carrier's price on one and the spare's on
/// another, takes an origin per session; [`Offer::reprice`] then moves our
/// media between sessions in place (`Claim::set_cost`), with no withdrawal.
///
/// **Every gate offers each broadcast under its one identity**: the one
/// its route on the outbound origin was given (minted when the camera,
/// control or screen route was made, fixed for its life). So all our ways
/// in are one stream to the library, which switches a reader from one to
/// another in place, with no new broadcast and no withdrawal of the path
/// (`routes.rs` pins it: about 30 ms on a carrier dying, nothing on a
/// reprice). Two identities on one path are two streams instead: a switch
/// between them restarts every reader, and a reader left on the old one
/// keeps its session uploading. A broadcast made again at the same path (a
/// share stopped and started) has a new identity, as it must: its groups
/// count from zero again, and one identity promises readers one key space.
///
/// Our broadcasts reach our inbound back through whoever bridges them: a
/// session's split horizon hides only what came through its own gate. Only
/// their announcements: `attend` passes over our own paths before asking
/// for anything, and nothing reads our inbound into a gate.
pub(super) struct Gate {
    pub(super) origin: moq_net::origin::Producer,
}

impl Gate {
    pub(super) fn new(outbound: &moq_net::origin::Producer) -> Self {
        let _ = outbound;
        Self {
            origin: moq_tokio::origin::spawn(),
        }
    }

    /// Offers everything we publish under `me/` through this gate at `price`,
    /// as it is announced, until the returned offer is dropped: our camera,
    /// our control broadcast, and a shared screen when there is one. Each
    /// under its outbound route's identity, so every gate offers one stream.
    pub(super) fn offer(&self, outbound: &moq_net::origin::Producer, me: &str, price: u64) -> Offer {
        let gate = self.origin.clone();
        let source = outbound.consume();
        let ours = format!("{me}/");
        let (pricing, mut priced) = tokio::sync::watch::channel(price);
        let serving = Abort(tokio::spawn(async move {
            let mut routes = source.routes();
            // Each path's claim, the identity it names, and what serves it.
            // Dropping both withdraws the offer; the claim itself is shared
            // so it can be re-priced.
            let mut offered: std::collections::HashMap<String, (moq_net::Identity, Arc<moq_net::origin::Claim>, Abort)> =
                std::collections::HashMap::new();
            loop {
                tokio::select! {
                    event = routes.next() => {
                        let Some(event) = event else { return };
                        let path = event.announce.prefix.as_str().to_string();
                        if !path.starts_with(&ours) {
                            continue;
                        }
                        let gone = matches!(event.kind, moq_net::origin::RouteKind::End | moq_net::origin::RouteKind::Offline);
                        if gone {
                            offered.remove(&path);
                            continue;
                        }
                        let identity = event.announce.route.identity().clone();
                        // A re-price or a change of availability on the
                        // outbound route is nothing to a gate.
                        if offered.get(&path).is_some_and(|(held, ..)| *held == identity) {
                            continue;
                        }
                        let options = moq_net::origin::RouteOptions::default()
                            .with_cost(*priced.borrow())
                            .with_identity(identity.clone(), 0);
                        let claim = match gate.claim(path.as_str(), options) {
                            Ok(claim) => Arc::new(claim),
                            Err(error) => {
                                tracing::warn!("could not offer {path}: {error:#}");
                                continue;
                            }
                        };
                        let handler = claim.clone();
                        let source = source.clone();
                        let served = path.clone();
                        let pinned = identity.clone();
                        let serving = Abort(tokio::spawn(async move {
                            // Ends once the claim is withdrawn. Pinned, so the
                            // claim serves only the stream it names.
                            while let Some(request) = handler.requested().await {
                                match source.request(served.as_str(), pinned.clone()).await {
                                    Ok(broadcast) => request.serve(broadcast),
                                    Err(error) => request.reject(error),
                                }
                            }
                        }));
                        // Made before the old one, if any, is dropped here.
                        offered.insert(path, (identity, claim, serving));
                    }
                    changed = priced.changed() => {
                        // The offer was dropped: so is this, and every route
                        // with it.
                        if changed.is_err() {
                            return;
                        }
                        // In place, at another price (`Claim::set_cost`).
                        let at = *priced.borrow_and_update();
                        for (path, (_, claim, _)) in &offered {
                            if let Err(error) = claim.set_cost(at) {
                                tracing::warn!("could not re-price {path}: {error:#}");
                            }
                        }
                    }
                }
            }
        }));
        Offer {
            _serving: serving,
            pricing,
        }
    }
}

/// Our broadcasts offered through one gate, at a price that can change in
/// place. Dropping it withdraws them.
pub(super) struct Offer {
    _serving: Abort,
    pricing: tokio::sync::watch::Sender<u64>,
}

impl Offer {
    /// Offers everything at `price` from now on, without withdrawing it.
    fn reprice(&self, price: u64) {
        self.pricing.send_replace(price);
    }

    /// What everything is offered at now.
    fn price(&self) -> u64 {
        *self.pricing.borrow()
    }
}

/// How long a session that has never been up waits before it is dialled
/// again, when nothing else of the join is up: `None` once it has been up,
/// or once the wait would end past `budget` since it was first dialled, and
/// it then ends as before.
///
/// moq-tokio 0.22 never retries a first dial (read in its `connection.rs`,
/// `Connecting`: "is never retried ... call `Client::connect` again"), where
/// 0.19 retried it within the call's retry budget. Without this, a relay
/// that is briefly unreachable as the join starts ends the join at once.
/// The waits are moq-net's own reconnect backoff (200 ms doubling to 5 s,
/// read in 0.22.6's `reconnect.rs`; it began at 1 s up to 0.22.4), as a
/// dropped session is redialled. A refusal is
/// not an ending, so it still fails at once.
pub(super) fn first_dial_again(joined: bool, attempts: u32, since: Duration, budget: Duration) -> Option<Duration> {
    if joined {
        return None;
    }
    let backoff = moq_net::reconnect::Backoff::default();
    let grown = backoff.initial.saturating_mul(backoff.multiplier.max(1).saturating_pow(attempts));
    let wait = backoff.max.map_or(grown, |max| grown.min(max));
    (since + wait <= budget).then_some(wait)
}

/// What one session reports to the set.
#[derive(Debug)]
enum Event {
    /// Up, and whether it carries a route's price ([`carries_price`]), over
    /// `transport`.
    Live { priced: bool, transport: moq_tokio::Transport },
    /// Its far side said it is going away, and it serves on until then.
    Draining,
    Down,
    Ended(String),
    Refused(String),
}

/// Which of a connection's sessions the set has been told of, so a drop the
/// monitor folded away is still said.
///
/// moq-tokio's `Monitor::state_changed` gives the latest phase, not every one
/// (read in moq-tokio 0.22.3's `connection.rs`, `poll_state`): a session that
/// drops and comes back between two reads shows as one more `Connected`, its
/// `connects` moved on. Said as a second `Live`, the set would never know its
/// routes went and came back, so no keyframe would be asked for.
#[derive(Debug, Default)]
pub(super) struct Returns {
    /// `connects` as of the last `Connected` said.
    connects: u64,
    /// Whether the set was last told this session is up.
    up: bool,
}

impl Returns {
    /// A `Connected` with `connects` sessions so far: whether a drop went
    /// unsaid before it, so `Down` must be said ahead of `Live`.
    pub(super) fn connected(&mut self, connects: u64) -> bool {
        let missed = self.up && connects > self.connects;
        self.connects = connects;
        self.up = true;
        missed
    }

    /// A phase that already told the set the session is not simply up
    /// (dropped or migrating), so the next `Connected` is expected.
    pub(super) fn left(&mut self) {
        self.up = false;
    }
}

/// Everything [`join`] needs, named rather than positional.
pub(super) struct Join {
    /// The client every session is dialled with: over iroh in the app, a
    /// plain local socket in the tests.
    pub(super) client: moq_tokio::Client,
    pub(super) me: String,
    pub(super) targets: Vec<Target>,
    /// Where our own broadcasts are made.
    pub(super) outbound: moq_net::origin::Producer,
    /// Where everything arrives; the outbound itself when we host.
    pub(super) inbound: moq_net::origin::Producer,
    /// Where each session is kept as the way into the room it is, so a
    /// route can name it (`arrival`).
    pub(super) ways: Arc<super::super::arrival::Ways>,
    /// Whether this join started with hosting on: one shared origin, offered
    /// whole on every session. Whether we still serve is read off `local`.
    pub(super) hosting: bool,
    /// The call's estimate, which the session carrying our media feeds.
    pub(super) estimate: moq_net::bandwidth::Producer,
    /// Our guests' slowest link, for when we host and nothing else carries.
    pub(super) guests: Option<moq_net::bandwidth::Consumer>,
    /// When our guests' sessions were last heard, when we host: evidence
    /// that our own link works while a session of ours has gone quiet.
    pub(super) heard: Option<Arc<quiet::Heard>>,
    pub(super) metrics: Arc<Metrics>,
    pub(super) local: Arc<PeerStats>,
    pub(super) status: UnboundedSender<RemoteStatus>,
    pub(super) keyframe: Arc<Keyframes>,
    /// The room as the status line names it.
    pub(super) room: String,
    /// Move the call round the relay and every host this often
    /// (`--bounce`), to test moving it.
    pub(super) bounce: Option<Duration>,
    /// What presence says about the room's hosts from now on.
    pub(super) learned: futures_channel::mpsc::UnboundedReceiver<Learned>,
    /// Whether we dial only the hosts below our id, as a host does: the same
    /// answer [`targets`] was given, so a host heard of later is judged as
    /// one known at join. Not `hosting`: a join wired to host whose door
    /// failed to open is no host to anyone, and dials every host.
    pub(super) dials_below: bool,
    /// The backup relays the interface wants held from now on, as links.
    /// What it holds now is read off `targets`; only a change is acted on.
    pub(super) backups: tokio::sync::watch::Receiver<backup::Handed>,
    /// Told a backup's tag each time its session comes up, so the room's
    /// record of it is refreshed.
    pub(super) reached: Box<dyn Fn(&str) + Send + Sync>,
}

/// One session of the set.
struct Member {
    target: Target,
    gate: Option<Gate>,
    state: State,
    error: Option<String>,
    /// Ever up, so a return reads as one.
    joined: bool,
    /// Dialled again at a new price while up, so its answer is not a return.
    redialled: bool,
    session: Option<Session>,
    /// Whether its session, when last up, carried a route's price.
    priced: bool,
    /// What we offer on it, and what for. Only with a gate.
    offer: Option<(Offer, Role)>,
    /// How long it must hold before our media moves up to it again, longer
    /// each time it is left as quiet.
    hold: quiet::Hold,
    /// How long it may hear nothing before it counts as quiet.
    limit: Duration,
    /// Which dialling of this slot its session's events come from, so one
    /// from a session it no longer holds is not taken for its own.
    generation: u64,
    /// When it was retired, after which its slot may go to another host
    /// once what it kept for the overlap has gone.
    retired: Option<Instant>,
    /// Whether the log has said its host has a new door, while its session
    /// keeps the old one.
    door_noted: bool,
    /// Whether its session was dialled as the host the call is on.
    free: bool,
    /// The way in its session was dialled as, which its link and our offer
    /// on it are priced by (`price`). `None` until first dialled.
    kind: Option<Kind>,
    /// What its session's transport is, once up: a WebSocket session is not
    /// judged quiet, since nothing on it is guaranteed to arrive every
    /// second and its received count was seen not to move at all.
    transport: Option<moq_tokio::Transport>,
    /// Its session's last few seconds, for judging its node. Measured only.
    health: health::Window,
    /// When it was first dialled, from which a first dial's retries are
    /// budgeted ([`first_dial_again`]).
    born: Instant,
    /// How many times its first dial has been tried again.
    first_dials: u32,
    /// When a first dial that failed is tried again, while `Redialling`.
    retry_at: Option<Instant>,
}

impl Member {
    /// A session to `target`, not dialled yet.
    fn new(target: Target, hosting: bool, outbound: &moq_net::origin::Producer) -> Self {
        Member {
            limit: quiet::limit(&target.url, hosting),
            gate: (!hosting).then(|| Gate::new(outbound)),
            state: State::Dialing,
            error: None,
            joined: false,
            redialled: false,
            session: None,
            priced: false,
            offer: None,
            hold: quiet::Hold::new(),
            generation: 0,
            retired: None,
            door_noted: false,
            free: false,
            kind: None,
            transport: None,
            health: health::Window::default(),
            born: Instant::now(),
            first_dials: 0,
            retry_at: None,
            target,
        }
    }

    /// Gives this session up: hangs it up, so its routes go here and at the
    /// far side as a lost session's do (marking nothing stale), and rests it
    /// before it is dialled again. The next pass moves our media to the spare
    /// by re-pricing it. What an ending session does, and what anything that
    /// judged a session dead before its transport did would call.
    fn give_up(&mut self, error: String) {
        // Aborted rather than only dropped, so the close goes out at once
        // with the session's own routes, whatever else still holds a handle.
        if let Some(session) = self.session.take() {
            session.connection.abort(moq_net::Error::Stream(moq_net::StreamError::Cancel));
        }
        self.error = Some(error);
        self.state = State::Resting(Instant::now() + REST);
    }

    /// Retires a host session for good. Its session, offer and gate are kept
    /// a moment, as an old offer is, so that if it carried our media the next
    /// pass moves it before the old one goes; then hung up as a lost session
    /// is, so its routes go without marking anything stale, and everything it
    /// ran is dropped. The slot keeps nothing live.
    fn retire(&mut self, now: Instant) {
        self.state = State::Retired;
        self.retired = Some(now);
        let session = self.session.take();
        let offer = self.offer.take();
        let gate = self.gate.take();
        tokio::spawn(async move {
            tokio::time::sleep(MOVE_OVERLAP).await;
            if let Some(session) = session {
                session.connection.abort(moq_net::Error::Stream(moq_net::StreamError::Cancel));
            }
            drop(offer);
            drop(gate);
        });
    }

    /// Whether this slot may be given to another host: retired, and past
    /// the overlap its old session and offer were kept for.
    fn free(&self, now: Instant) -> bool {
        self.retired.is_some_and(|at| now.duration_since(at) >= MOVE_OVERLAP)
    }
}

/// Holds a session to every host `hosts` wants and to no other: retires the
/// rest, and dials each one wanted that has none, in a retired slot when one
/// is free so the list stays as long as the most hosts held at once. Whether
/// any session was added or retired, so our gates are said again.
fn reconcile(
    members: &mut Vec<Member>,
    hosts: &mut Hosts,
    now: Instant,
    new: &dyn Fn(Target) -> Member,
    quiet: &mut Quiet,
    call_host: Option<&str>,
    dial: &mut dyn FnMut(usize, &Member) -> Session,
) -> bool {
    hosts.settle(now);
    for id in members
        .iter()
        .filter(|member| matches!(member.state, State::Resting(_) | State::Refused))
        .filter_map(|member| member.target.host().map(str::to_string))
        .filter(|id| hosts.has_left(id))
        .collect::<Vec<_>>()
    {
        tracing::info!("host {id} left the room and its session ended; not dialling it again");
        hosts.let_go(&id);
    }
    let wanted: Vec<Target> = hosts.want().into_iter().cloned().collect();
    let ids: Vec<&str> = wanted.iter().filter_map(Target::host).collect();
    let working: Vec<String> = members
        .iter()
        .filter(|member| member.state != State::Retired && member.state.up())
        .filter_map(|member| member.target.host().map(str::to_string))
        .collect();
    let working: Vec<&str> = working.iter().map(String::as_str).collect();
    let kept = kept(&ids, &working);
    let want: Vec<Target> = wanted.iter().filter(|target| target.host().is_some_and(|id| kept.iter().any(|kept| kept == id))).cloned().collect();
    let mut changed = false;
    for index in 0..members.len() {
        let member = &mut members[index];
        if member.state == State::Retired {
            continue;
        }
        // Hosts only: backups are `reconcile_backups`', and the main relay
        // is the join's for its whole life.
        let Some(id) = member.target.host().map(str::to_string) else { continue };
        match want.iter().find(|target| target.host() == Some(id.as_str())) {
            None => {
                if ids.contains(&id.as_str()) {
                    tracing::info!("letting {} go: more hosts than we hold, and its session is not up", spoken(member));
                } else {
                    tracing::info!("hanging up {}: it no longer hosts the room", spoken(member));
                }
                member.retire(now);
                changed = true;
            }
            Some(target) if *target == member.target => {}
            // **A new door does not hang up a session that works**: the host
            // let us in with the old one, and that session stays good. The
            // new one is for the next dial, which is when this session is
            // next not up.
            Some(_) if member.state.up() => {
                if !std::mem::replace(&mut member.door_noted, true) {
                    tracing::info!("{} has a new door; keeping the session it let us in with until it next drops", spoken(member));
                }
            }
            Some(target) => {
                tracing::info!("dialling {} again, at its new door", spoken(member));
                if let Some(old) = member.session.take() {
                    old.connection.abort(moq_net::Error::Stream(moq_net::StreamError::Cancel));
                }
                member.target = target.clone();
                member.generation += 1;
                member.state = State::Dialing;
                member.error = None;
                member.redialled = false;
                member.door_noted = false;
                redial(members, index, call_host == Some(id.as_str()), dial);
            }
        }
    }
    for target in want {
        if members
            .iter()
            .any(|member| member.state != State::Retired && member.target.way == target.way)
        {
            continue;
        }
        let mut member = new(target);
        // At its price from the start when the call is already on it, rather
        // than dialled at the usual price and again, as chosen, a pass later.
        let chosen = call_host.is_some() && member.target.host() == call_host;
        let index = match members.iter().position(|slot| slot.free(now)) {
            Some(at) => {
                member.generation = members[at].generation + 1;
                at
            }
            None => members.len(),
        };
        tracing::info!("dialling {}, heard of during the call", spoken(&member));
        if index == members.len() {
            members.push(member);
        } else {
            members[index] = member;
        }
        redial(members, index, chosen, dial);
        // A slot new to this host: its history, or our guests' when it is
        // one past the end, is not this session's.
        quiet.forget(index);
        changed = true;
    }
    changed
}

/// Holds a session to every backup relay `backups` wants and to no other,
/// as [`reconcile`] does for hosts: retires the rest (kept a moment, so one
/// carrying our media is replaced before it is cut), and dials each one
/// wanted that has none, in a retired slot when one is free. A new link for
/// a backup whose session is up is kept for its next dial, as a host's new
/// door is: the session it has works. Whether any session was added or
/// retired, so our gates are said again.
fn reconcile_backups(
    members: &mut Vec<Member>,
    backups: &mut Backups,
    now: Instant,
    new: &dyn Fn(Target) -> Member,
    quiet: &mut Quiet,
    dial: &mut dyn FnMut(usize, &Member) -> Session,
) -> bool {
    backups.settle(now);
    let want: Vec<Target> = backups.want().into_iter().cloned().collect();
    let mut changed = false;
    for index in 0..members.len() {
        let member = &mut members[index];
        if member.state == State::Retired || !matches!(member.target.way, Way::Backup(_)) {
            continue;
        }
        match want.iter().find(|target| target.way == member.target.way) {
            None => {
                tracing::info!("hanging up {}: removed here", spoken(member));
                member.retire(now);
                changed = true;
            }
            Some(target) if *target == member.target => {}
            Some(_) if member.state.up() => {
                if !std::mem::replace(&mut member.door_noted, true) {
                    tracing::info!("{} has a new link; keeping the session it has until it next drops", spoken(member));
                }
            }
            Some(target) => {
                tracing::info!("dialling {} again, at its new link", spoken(member));
                if let Some(old) = member.session.take() {
                    old.connection.abort(moq_net::Error::Stream(moq_net::StreamError::Cancel));
                }
                member.target = target.clone();
                member.generation += 1;
                member.state = State::Dialing;
                member.error = None;
                member.redialled = false;
                member.door_noted = false;
                redial(members, index, false, dial);
            }
        }
    }
    for target in want {
        if members
            .iter()
            .any(|member| member.state != State::Retired && member.target.way == target.way)
        {
            continue;
        }
        let mut member = new(target);
        let index = match members.iter().position(|slot| slot.free(now)) {
            Some(at) => {
                member.generation = members[at].generation + 1;
                at
            }
            None => members.len(),
        };
        // Neutral on purpose: the set arrives whole from the interface, which
        // alone knows whether a backup was added on the tab or announced.
        tracing::info!("dialling {}", spoken(&member));
        if index == members.len() {
            members.push(member);
        } else {
            members[index] = member;
        }
        redial(members, index, false, dial);
        // A slot new to this relay: what it heard before is not this
        // session's.
        quiet.forget(index);
        changed = true;
    }
    changed
}

/// The links of the backup relays we announce in presence: those whose
/// session is live and has been for [`HOLD`], at the link it was dialled
/// with.
///
/// **Only a backup that works for us**, because everyone who hears it dials
/// it. One that refused us is not live, and is never dialled again at that
/// link; one a relay lets connect for an instant before turning its token
/// away (moq-relay 0.17 does) never lasts the hold. One going away is not
/// said either. What the join holds is what the interface handed it, so with
/// announced backups switched off we pass on none that others announced.
fn said_backups(members: &[Member], now: Instant) -> Vec<String> {
    members
        .iter()
        .filter(|member| matches!(member.target.way, Way::Backup(_)))
        .filter(|member| matches!(member.state, State::Live(since) if now.saturating_duration_since(since) >= HOLD))
        .map(|member| member.target.url.to_string())
        .collect()
}

/// How a session to a backup relay is doing, for the Topology tab; `None`
/// for one let go.
fn reach(state: State) -> Option<backup::Reach> {
    match state {
        State::Dialing => Some(backup::Reach::Dialling),
        State::Live(_) => Some(backup::Reach::Up),
        State::Draining => Some(backup::Reach::Draining),
        State::Redialling | State::Resting(_) => Some(backup::Reach::Retrying),
        State::Refused => Some(backup::Reach::TurnedAway),
        State::Retired => None,
    }
}

/// How the log names a session: the main relay by its redacted address, a
/// backup by its tag alone (its link is a secret, and names a relay the room
/// may not want named), a host by its id.
fn named(member: &Member, relay: &str) -> String {
    match &member.target.way {
        Way::Main => relay.to_string(),
        Way::Backup(_) | Way::Host(_) => spoken(member),
    }
}

/// The node a session goes to, for its health.
fn node(member: &Member) -> health::Node {
    match &member.target.way {
        Way::Main => health::Node::Relay,
        Way::Backup(tag) => health::Node::Backup(tag.clone()),
        Way::Host(id) => health::Node::Host(id.clone()),
    }
}

/// How a sentence about a session names it: "the relay", a backup as
/// `backup <8 hex>`, or a host by its id.
fn spoken(member: &Member) -> String {
    match &member.target.way {
        Way::Main => "the relay".to_string(),
        Way::Backup(tag) => backup::spoken(tag),
        Way::Host(id) => format!("host {id}"),
    }
}

/// A dialled session: its status task (which owns the connection, so
/// dropping this hangs up), and what the set follows when it carries us.
struct Session {
    _running: Abort,
    /// A handle on the connection the status task owns, to hang it up: a
    /// clone of its `Connecting`, which shares the one dial.
    connection: moq_tokio::Connecting,
    bandwidth: moq_net::bandwidth::Consumer,
    /// Its receive estimate, for its node's health. Holding it is also what
    /// makes the session sample its transport for it.
    down: moq_net::bandwidth::Consumer,
    monitor: moq_tokio::connection::Monitor,
    /// This session as a way into the room, for as long as it is dialled.
    _entered: super::super::arrival::Entered,
}

/// Feeds the call's estimate and connection figures from one source.
struct Following {
    _estimate: Abort,
    _stats: Option<Abort>,
}

/// Dials every target, and returns the join as a [`Peer`] whose ending is
/// the end of the last way into the room.
pub(super) fn join(args: Join) -> Peer {
    let Join {
        client,
        me,
        targets,
        outbound,
        inbound,
        ways,
        hosting,
        estimate,
        guests,
        heard: guests_heard,
        metrics,
        local,
        status,
        keyframe,
        room,
        bounce,
        learned,
        dials_below,
        backups: mut backup_news,
        reached,
    } = args;
    let mut learned = Some(learned);
    let relay_url = targets[0].url.clone();
    let mut hosts_wanted = Hosts::new(targets.iter().cloned());
    // What we start with is `targets`; the watch's present value is that
    // same set, so only what changes after this is news.
    // Which of them we only heard announced, as they are now and as the
    // interface hands them from here on: where the spare may not go.
    let mut announced = backup_news.borrow_and_update().announced.clone();
    let mut backup_news = Some(backup_news);
    let mut backups_wanted = Backups::new(targets.iter().cloned());
    let (events, mut heard) = futures_channel::mpsc::unbounded::<(usize, u64, Event)>();
    let dial = {
        let inbound = inbound.clone();
        let outbound = outbound.clone();
        let ways = ways.clone();
        move |index: usize, member: &Member| -> Session {
            // **Wait out a restart rather than redial into it.** A relay that
            // says it is going away without naming anywhere else is the one
            // process at that address shutting down: dialling it again at
            // once only reaches the process that is leaving. Our media moves
            // to another session meanwhile (see `Event::Draining`), and the
            // relay is dialled again as after any drop once it has closed.
            // moq-tokio no longer has a way to wait the restart out. Its
            // nearest is `Handoff`: one redial, which a draining relay admits
            // and sends a GOAWAY at once, after which the client serves on
            // that session until the relay closes it at its deadline, then
            // reconnects as after any drop. Against our relay: one session
            // more per drain, where the default (`Redial`) dialled it again
            // on every GOAWAY, about once a second to the deadline
            // (`routes.rs` pins both).
            let client = client
                .clone()
                .with_restart(moq_tokio::Restart::Handoff)
                .with_cost(price::link(member.kind.unwrap_or(Kind::Main)));
            let client = match &member.gate {
                Some(gate) => client.with_publisher(&gate.origin),
                None => client.with_publisher(&outbound),
            };
            // Dropping every clone of a `Connecting` cancels the dial. Its
            // first dial is never retried: only an established session
            // reconnects, so a member down at join stays down.
            // A peer handle, so every route names the session it came in
            // on, which `entered` keeps as this way in (see `arrival`).
            let connection = client
                .with_subscriber(inbound.clone().with_link(moq_net::origin::Link::Peer))
                .connect(member.target.url.clone());
            let entered = ways.enter(connection.peer_node(), member.target.way.clone());
            let handle = connection.clone();
            let bandwidth = connection.send_bandwidth();
            let down = connection.recv_bandwidth();
            let monitor = connection.monitor();
            let events = events.clone();
            let generation = member.generation;
            let label = redacted(&member.target.url);
            let running = Abort(tokio::spawn(async move {
                let say = |event| {
                    let _ = events.unbounded_send((index, generation, event));
                };
                // The live session's going-away notice. Under `Restart::Wait`
                // one naming no other address changes no status, so it is
                // watched here; one that does is `Migrating`.
                let mut going: Option<moq_net::goaway::Consumer> = None;
                // Whether the live session's GOAWAY was already said.
                let mut told = false;
                let mut revision = 0;
                let mut returns = Returns::default();
                let monitor = connection.monitor();
                loop {
                    let watched = going.clone();
                    let goaway = async move {
                        match watched {
                            // A GOAWAY has only a `poll`, no future, hence
                            // kio's `wait`; `Err` once closed without one.
                            Some(going) => kio::wait(|waiter| going.poll(waiter)).await.ok(),
                            None => std::future::pending().await,
                        }
                    };
                    let observed = tokio::select! {
                        observed = monitor.state_changed(revision) => observed,
                        notice = goaway => {
                            // Said once per session; a session that closed
                            // without one has nothing more to say either.
                            going = None;
                            if notice.is_some() {
                                told = true;
                                say(Event::Draining);
                            }
                            continue;
                        }
                    };
                    // The latest phase, not every one: `state_changed`
                    // coalesces, so a drop and a reconnect between two reads
                    // arrive as one `Connected`, which `returns` tells apart
                    // by `connects`.
                    match observed.map(|observed| {
                        revision = observed.revision;
                        (observed.connects, observed.phase)
                    }) {
                        Ok((connects, moq_tokio::connection::Phase::Connected { version, transport, .. })) => {
                            // Once per session: a reconnect may land on
                            // another transport.
                            tracing::info!("session to {label} up over {transport}, speaking {version}");
                            let priced = carries_price(version);
                            // Established by now, so this resolves at once.
                            going = connection.clone().await.ok().and_then(|live| live.draining());
                            told = false;
                            if returns.connected(connects) {
                                say(Event::Down);
                            }
                            say(Event::Live { priced, transport });
                        }
                        // A migration is either the far side going away
                        // (its GOAWAY, which the watcher above may not have
                        // seen yet) or our own client moving a session off
                        // the WebSocket fallback once QUIC gets through,
                        // make before break, to the same place. Only the
                        // first is the relay draining; the second, said as
                        // draining, moved our media off and back for a
                        // change of transport (seen).
                        Ok((_, moq_tokio::connection::Phase::Migrating { transport, .. })) => {
                            let heard = going
                                .take()
                                .is_some_and(|going| matches!(going.poll(&kio::Waiter::noop()), std::task::Poll::Ready(Ok(_))));
                            returns.left();
                            match (std::mem::take(&mut told), heard) {
                                (true, _) => {}
                                (false, true) => say(Event::Draining),
                                (false, false) => tracing::info!("moving the session to {label} off {transport}"),
                            }
                        }
                        Ok((_, moq_tokio::connection::Phase::Disconnected { .. })) => {
                            going = None;
                            returns.left();
                            say(Event::Down);
                        }
                        Ok((_, moq_tokio::connection::Phase::Closed { failure: Some(error), .. })) | Err(error) => {
                            let error = ending(&error);
                            say(if is_refusal(&error) { Event::Refused(error) } else { Event::Ended(error) });
                            return;
                        }
                        Ok(_) => {}
                    }
                }
            }));
            Session {
                _running: running,
                connection: handle,
                bandwidth,
                down,
                monitor,
                _entered: entered,
            }
        }
    };

    let mut members: Vec<Member> = targets.into_iter().map(|target| Member::new(target, hosting, &outbound)).collect();
    let backups = members.iter().filter(|member| matches!(member.target.way, Way::Backup(_))).count();
    let hosts = members.iter().filter(|member| member.target.host().is_some()).count();
    if backups > 0 {
        tracing::info!("dialling the relay, {backups} backup relays and {hosts} saved hosts");
    } else {
        tracing::info!("dialling the relay and {hosts} saved hosts");
    }
    // Where the call is said to be as we join, so its host is dialled at its
    // price from the start rather than dialled twice.
    let mut chosen = chosen_member(&members, &local);
    // A dialling pass: `dial` is shared, and `redial` wants it mutable.
    let mut dial = dial;
    for index in 0..members.len() {
        redial(&mut members, index, chosen == Some(index), &mut dial);
    }
    if let Some(every) = bounce {
        tracing::info!("bouncing every {}s between the relay and {hosts} hosts", every.as_secs());
    }
    let path = members[0].target.url.path().trim_matches('/').to_string();
    let relay_label = redacted(&members[0].target.url);

    Peer {
        closed: Box::pin(async move {
            let started = Instant::now();
            let mut carrier: Option<usize> = None;
            // Held, and replaced only below: dropping it stops what it feeds.
            let mut _following: Option<Following> = None;
            let mut on_guests = false;
            let mut said: Option<Via> = None;
            let mut down_said = false;
            let mut next_bounce = bounce.map(|every| started + every);
            // Each session's history of hearing anything, and our guests'
            // one past them, for leaving a session that went quiet.
            let mut quiet = Quiet::default();
            let mut ticker = tokio::time::interval(TICK);
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                tokio::select! {
                    event = heard.next() => {
                        let Some((index, generation, event)) = event else { return "the sessions stopped".to_string() };
                        // A session let go, or one its slot no longer holds,
                        // may still have been heard from.
                        if members[index].state == State::Retired || members[index].generation != generation {
                            continue;
                        }
                        // Whether the call goes on elsewhere, so an ending here
                        // is said as a retry or as what it is.
                        let elsewhere = (hosting && local.offer().is_some())
                            || members.iter().enumerate().any(|(at, member)| at != index && member.state.up());
                        let member = &mut members[index];
                        let name = |member: &Member| named(member, &relay_label);
                        match event {
                            Event::Live { priced, transport } if std::mem::take(&mut member.redialled) && member.state.live() => {
                                member.priced = priced;
                                member.transport = Some(transport);
                                tracing::info!("{} answered at its new price", name(member));
                            }
                            Event::Live { priced, transport } => {
                                member.priced = priced;
                                member.transport = Some(transport);
                                quiet.forget(index);
                                member.health.clear();
                                if !priced && member.gate.is_some() && !hosting {
                                    tracing::info!("{} carries no route price, so it holds no spare offer of ours", name(member));
                                }
                                if let Way::Backup(tag) = &member.target.way {
                                    reached(tag);
                                }
                                match (&member.target.way, member.joined) {
                                    (Way::Main, false) => tracing::info!("joined {relay_label}"),
                                    (Way::Backup(_) | Way::Host(_), false) => tracing::info!("joined {path} through {}", spoken(member)),
                                    (_, true) => {
                                        tracing::info!("reconnected to {}", name(member));
                                        keyframe.ask();
                                    }
                                }
                                member.joined = true;
                                member.state = State::Live(Instant::now());
                            }
                            // Acted on once, from the notice or from a
                            // migration, whichever the status task saw first.
                            Event::Draining => {
                                if member.state.live() {
                                    member.state = State::Draining;
                                    if carrier == Some(index) {
                                        tracing::info!("{} says it is going away; moving our media", spoken(member));
                                    } else {
                                        tracing::info!("{} says it is going away; nothing new of ours goes on it", spoken(member));
                                    }
                                }
                            }
                            Event::Down => {
                                // Once per drop, not once per failed redial.
                                if member.state != State::Redialling {
                                    tracing::warn!("the session dropped; redialling {}", name(member));
                                }
                                member.state = State::Redialling;
                            }
                            Event::Ended(error) => {
                                let again = if elsewhere {
                                    None
                                } else {
                                    first_dial_again(member.joined, member.first_dials, member.born.elapsed(), super::RETRY_BUDGET)
                                };
                                member.give_up(error);
                                match (again, member.target.relay_like(), elsewhere) {
                                    (Some(wait), ..) => {
                                        // Still trying, so the join goes on.
                                        member.first_dials += 1;
                                        member.state = State::Redialling;
                                        member.retry_at = Some(Instant::now() + wait);
                                        tracing::warn!("{} is unreachable; trying again in {}s", spoken(member), wait.as_secs());
                                    }
                                    (None, true, true) => tracing::warn!("{} is unreachable; trying again in 15s", spoken(member)),
                                    (None, false, true) => tracing::info!("{} is unreachable; trying again in 15s", spoken(member)),
                                    (None, true, false) => tracing::warn!("{} is unreachable", spoken(member)),
                                    (None, false, false) => tracing::info!("{} is unreachable", spoken(member)),
                                }
                            }
                            Event::Refused(error) => {
                                member.session = None;
                                member.error = Some(error);
                                member.state = State::Refused;
                                tracing::warn!("turned away by {}; not trying it again this call", spoken(member));
                            }
                        }
                        // A session coming, going or changing its price can
                        // move a route to us, here or at whoever reads us
                        // through it, so our catalogs are written again.
                        keyframe.rerouted();
                    }
                    news = async {
                        match learned.as_mut() {
                            Some(learned) => learned.next().await,
                            None => std::future::pending().await,
                        }
                    } => match news {
                        None => learned = None,
                        // The same rule as at join: a host dials only below.
                        Some(Learned::Host(target)) if !target.host().is_some_and(|id| dials(id, &relay_url, &me, dials_below)) => {}
                        Some(news) => {
                            hosts_wanted.learn(news, Instant::now());
                        }
                    },
                    changed = async {
                        match backup_news.as_mut() {
                            Some(news) => news.changed().await,
                            None => std::future::pending().await,
                        }
                    } => match (changed, backup_news.as_mut()) {
                        (Ok(()), Some(news)) => {
                            let handed = news.borrow_and_update().clone();
                            backups_wanted.set(&relay_url, &handed.links, Instant::now());
                            announced = handed.announced;
                        }
                        _ => backup_news = None,
                    },
                    _ = ticker.tick() => {}
                }

                // Hosts heard of, or let go, since the last pass: a session
                // to each one wanted and to no other.
                let call_host = local.call_host();
                let new = |target| Member::new(target, hosting, &outbound);
                reconcile(&mut members, &mut hosts_wanted, Instant::now(), &new, &mut quiet, call_host.as_deref(), &mut dial);
                // The backup relays added or removed since, the same way.
                reconcile_backups(&mut members, &mut backups_wanted, Instant::now(), &new, &mut quiet, &mut dial);
                local.set_backup_reach(
                    members
                        .iter()
                        .filter_map(|member| match &member.target.way {
                            Way::Backup(tag) => reach(member.state).map(|reach| (tag.clone(), reach)),
                            _ => None,
                        })
                        .collect(),
                );
                let guests_at = members.len();

                let now = Instant::now();
                let serving = hosting && local.offer().is_some();
                let states: Vec<State> = members.iter().map(|member| member.state).collect();
                let errors: Vec<Option<String>> = members.iter().map(|member| member.error.clone()).collect();
                if let Some(error) = ended(&states, serving, &errors) {
                    return error;
                }

                // A first dial that failed with nothing else up, when its wait
                // is over (`first_dial_again`).
                for index in 0..members.len() {
                    let member = &mut members[index];
                    if member.state == State::Redialling && member.retry_at.is_some_and(|at| now >= at) {
                        member.retry_at = None;
                        member.state = State::Dialing;
                        redial(&mut members, index, chosen == Some(index), &mut dial);
                    }
                }

                // A session that gave up is dialled again once its rest is
                // over, for as long as the join goes on, so a relay that
                // comes back is found. Still trying counts as going on: a
                // backup left while the main relay carried, which then
                // drained, would otherwise rest until the main relay was
                // back, with nothing carrying the call meanwhile (seen).
                let going = serving || states.iter().any(|state| state.up() || state.trying());
                for index in 0..members.len() {
                    if let State::Resting(until) = members[index].state {
                        if going && now >= until {
                            members[index].state = State::Dialing;
                            redial(&mut members, index, chosen == Some(index), &mut dial);
                        }
                    }
                }

                // A session that hears nothing while another of ours is
                // heard is left now rather than at its idle timeout. Its
                // routes go as a lost session's, the pass below moves our
                // media to the spare, and it rests and is dialled again as
                // one that ended does.
                // One read of each session's statistics feeds both this and
                // the node health below, which only measures.
                for (index, member) in members.iter_mut().enumerate() {
                    match (&member.session, member.state.up()) {
                        (Some(session), true) => {
                            let stats = session.monitor.stats();
                            let bytes = stats.as_ref().and_then(|stats| stats.bytes_received);
                            // Only a relay (main or backup) is judged; a host
                            // is evidence. And only over QUIC, whose pings
                            // every second the limits are set against.
                            let judged = member.target.relay_like() && quiet::judged(member.transport);
                            quiet.observe(index, bytes, member.limit, judged, now);
                            if let Some(stats) = stats.filter(|_| member.health.due(now)) {
                                member.health.push(now, health::Sample::of(&stats, session.down.peek()));
                            }
                        }
                        _ => {
                            quiet.forget(index);
                            member.health.clear();
                        }
                    }
                }
                if let Some(guests_heard) = &guests_heard {
                    quiet.heard(guests_at, guests_heard.last(), quiet::QUIET_IROH);
                }
                if let Some(verdict) = quiet.quiet(now) {
                    let evidence = match members.get(verdict.heard) {
                        Some(other) => format!("{} is heard", spoken(other)),
                        None => "our guests are heard".to_string(),
                    };
                    let member = &mut members[verdict.quiet];
                    member.hold.left(now);
                    tracing::info!(
                        "{} went quiet for {:.1}s while {evidence}; leaving it, trying it again in 15s, and holding our media off it for {}s once it is back",
                        spoken(member),
                        verdict.silent.as_secs_f64(),
                        member.hold.hold().as_secs(),
                    );
                    member.give_up(format!("{} went quiet", spoken(member)));
                    quiet.forget(verdict.quiet);
                }
                for member in members.iter_mut() {
                    if let State::Live(since) = member.state {
                        member.hold.up(since, now);
                    }
                }

                let states: Vec<State> = members.iter().map(|member| member.state).collect();
                let holds: Vec<Duration> = members.iter().map(|member| member.hold.hold()).collect();
                // Which hosts we hold a session to, for our presence: the
                // announcer says it at once when this changes, so the room's
                // map follows a host joining or dropping within its poll.
                // Draining counts, since we still hear through it. The
                // session to where the room meets is said as the word, as in
                // `via`: without it, someone whose media goes through a host
                // shows no line to the relay they also hold.
                local.set_held(super::super::web::clean_held(
                    members
                        .iter()
                        .filter(|member| member.state.up())
                        .map(|member| match &member.target.way {
                            Way::Main => super::super::web::HELD_RELAY.to_string(),
                            Way::Backup(tag) | Way::Host(tag) => tag.clone(),
                        }),
                    "",
                ));
                // The backups we tell the room of, so that whoever joined
                // without them can use them too: said at once when this
                // changes, as `held` is.
                local.set_backups_said(said_backups(&members, now));
                // Until the relay has answered or failed once, a host with
                // nobody else up is still joining, not cut off.
                let relay_tried = states.first().is_some_and(|state| *state != State::Dialing);
                // A bounce moves the call on, for everyone following moves;
                // what follows below applies it here like any other move.
                if next_bounce.is_some_and(|due| now >= due) {
                    if local.move_calls() {
                        // The relay and the hosts: a backup is no stop.
                        let stops: Vec<Option<String>> = ranked(&members)
                            .into_iter()
                            .filter(|&at| members[at].state != State::Retired)
                            .filter(|&at| !matches!(members[at].target.way, Way::Backup(_)))
                            .map(|at| members[at].target.host().map(str::to_string))
                            .collect();
                        let on = local.call_host();
                        local.move_call(super::super::moves::next_stop(&stops, on.as_deref()), &me);
                    }
                    next_bounce = bounce.map(|every| now + every);
                }

                // The call moved: the host it left is dialled again at the
                // usual price and the one it went to as the chosen host. A
                // session that is not up keeps none to replace; its next dial
                // reads the price.
                let now_chosen = chosen_member(&members, &local);
                if now_chosen != chosen {
                    for index in [chosen, now_chosen].into_iter().flatten() {
                        let free = now_chosen == Some(index);
                        // Not up to redial, or dialled at this price already.
                        if members[index].session.is_none() || members[index].free == free {
                            continue;
                        }
                        let id = members[index].target.host().unwrap_or_default().to_string();
                        if free {
                            tracing::info!("the call is on host {id}; dialling it again at the price of the host the call is on");
                        } else {
                            tracing::info!("the call left host {id}; dialling it again at the usual price");
                        }
                        let old = members[index].session.take();
                        redial(&mut members, index, free, &mut dial);
                        let member = &mut members[index];
                        member.redialled = member.state.live();
                        if let Some(old) = old {
                            // Kept a moment, as an old offer is, so what is
                            // pulled through it moves to the new session.
                            tokio::spawn(async move {
                                tokio::time::sleep(MOVE_OVERLAP).await;
                                drop(old);
                            });
                        }
                        if carrier == Some(index) {
                            if let Some(session) = &member.session {
                                _following = Some(follow(session, &estimate, &metrics));
                            }
                        }
                    }
                    chosen = now_chosen;
                }

                // Ranked by id, so a host added late takes its place in the
                // order everyone shares rather than the end.
                let rank = ranked(&members);
                let ranked_at = |index: usize| rank.iter().position(|&at| at == index);
                let ranked_states: Vec<State> = rank.iter().map(|&at| states[at]).collect();
                let ranked_holds: Vec<Duration> = rank.iter().map(|&at| holds[at]).collect();
                let ranked_chosen = chosen.and_then(ranked_at);
                let next = pick(&ranked_states, carrier.and_then(ranked_at), now, started, ranked_chosen, &ranked_holds).map(|at| rank[at]);
                // With nothing live, every offer stays as it is: a session
                // that died carries nothing, and one that comes back finds
                // it still offered.
                if let Some(next) = next {
                    let allowed: Vec<bool> = rank
                        .iter()
                        .map(|&at| members[at].priced && may_hold_spare(&members[at].target.way, &announced))
                        .collect();
                    // A host offers its one origin on every session already.
                    let spare_at = (!hosting)
                        .then(|| ranked_at(next).and_then(|next| spare(&ranked_states, &allowed, next, ranked_chosen)))
                        .flatten()
                        .map(|at| rank[at]);
                    if arrange(&mut members, next, spare_at, &outbound, &me, &relay_label) {
                        keyframe.rerouted();
                    }
                }
                if next.is_some() && next != carrier {
                    let index = next.unwrap_or_default();
                    let member = &members[index];
                    tracing::info!("our media goes through {}", spoken(member));
                    if let Some(session) = &member.session {
                        _following = Some(follow(session, &estimate, &metrics));
                    }
                    keyframe.ask();
                    carrier = next;
                    on_guests = false;
                } else if next.is_none() && serving && !on_guests && relay_tried {
                    if states.first() == Some(&State::Draining) {
                        tracing::info!("still hosting; the relay is going away");
                    } else {
                        tracing::info!("still hosting; no way to the relay");
                    }
                    local.set_sending(Some(super::super::arrival::Sending::Guests));
                    _following = guests.clone().map(|guests| follow_guests(guests, &estimate));
                    // Every guest reading our own media through the relay
                    // is carried across to its direct route, in place. A
                    // read that loses frames on the way waits for the next
                    // group: a keyframe now, rather than the rest of the
                    // encoder's interval.
                    keyframe.ask();
                    carrier = None;
                    on_guests = true;
                }

                // Said again whenever the carrier or the call's place changes;
                // set only on a change, since the announcer acts on it.
                if let Some(carrier) = carrier.filter(|_| !on_guests) {
                    let call_host = local.call_host();
                    let now = says(&members[carrier].target.way, serving, call_host.as_deref(), &me);
                    if local.sending().as_ref() != Some(&now) {
                        if now == super::super::arrival::Sending::Guests {
                            tracing::info!("the call is on us: our media goes to our guests");
                        }
                        local.set_sending(Some(now));
                    }
                }

                // Each live session summed up, for the attendance loop to
                // judge the nodes by: measured and logged, never acted on.
                let carrying = carrier.filter(|_| !on_guests);
                local.set_sessions(
                    members
                        .iter()
                        .enumerate()
                        .filter(|(_, member)| member.state != State::Retired && member.state.up())
                        .filter_map(|(index, member)| member.health.own(node(member), carrying == Some(index)))
                        .collect(),
                );

                let ways: Vec<&Way> = members.iter().map(|member| &member.target.way).collect();
                let now_via = via(&states, &ways, serving);
                if now_via.relay || now_via.backups > 0 || now_via.hosts > 0 || (now_via.hosting && relay_tried) {
                    if said != Some(now_via) {
                        let _ = status.unbounded_send(RemoteStatus::InRoom {
                            room: room.clone(),
                            via: Some(now_via),
                        });
                        said = Some(now_via);
                        down_said = false;
                    }
                } else if said.is_some() && !down_said {
                    let _ = status.unbounded_send(RemoteStatus::Reconnecting);
                    said = None;
                    down_said = true;
                }
            }
        }),
        bandwidth: None,
        stats: None,
    }
}

/// Puts each session's offer where it should be, at its way's price as the
/// carrier or the spare (`price::offer`), the rest withdrawn. Whether any offer
/// changed.
///
/// **Make before break, and re-price rather than withdraw.** A session that
/// keeps an offer, changing only what it is for, is re-priced in place, so a
/// spare becomes the carrier with no withdrawal for anyone to see. A new
/// offer is made by a task as our paths are read back, so one leaving the
/// pair is kept a moment longer rather than dropped in the same instant; a
/// session that died carries nothing meanwhile.
fn arrange(
    members: &mut [Member],
    carrier: usize,
    spare: Option<usize>,
    outbound: &moq_net::origin::Producer,
    me: &str,
    relay: &str,
) -> bool {
    let mut changed = false;
    for (index, member) in members.iter_mut().enumerate() {
        let want = if index == carrier {
            Some(Role::Carrier)
        } else if Some(index) == spare {
            Some(Role::Spare)
        } else {
            None
        };
        let had = member.offer.as_ref().map(|(_, role)| *role);
        let kind = member.kind.unwrap_or(Kind::Main);
        if want == had {
            // The same role at another price: the session was dialled again
            // as another kind of way (the call moved to or off its host).
            if let (Some((offer, role)), Some(_)) = (&member.offer, want) {
                let price = price::offer(kind, *role);
                if offer.price() != price {
                    offer.reprice(price);
                    changed = true;
                }
            }
            continue;
        }
        let name = named(member, relay);
        match (had, want) {
            (None, Some(role)) => {
                let Some(gate) = &member.gate else { continue };
                member.offer = Some((gate.offer(outbound, me, price::offer(kind, role)), role));
                changed = true;
                if role == Role::Spare {
                    tracing::info!("a spare offer on {name}");
                }
            }
            (Some(_), Some(role)) => {
                if let Some((offer, held)) = member.offer.as_mut() {
                    offer.reprice(price::offer(kind, role));
                    *held = role;
                }
                changed = true;
                match role {
                    Role::Carrier => tracing::info!("the spare on {name} now carries our media"),
                    Role::Spare => tracing::info!("our offer on {name} is the spare now"),
                }
            }
            (Some(was), None) => {
                if let Some((old, _)) = member.offer.take() {
                    tokio::spawn(async move {
                        tokio::time::sleep(MOVE_OVERLAP).await;
                        drop(old);
                    });
                }
                changed = true;
                if was == Role::Spare {
                    tracing::info!("the spare on {name} is closed");
                }
            }
            (None, None) => {}
        }
    }
    changed
}

/// Which session goes to the host the call has been moved to, if we follow
/// moves and hold one to it.
fn chosen_member(members: &[Member], local: &PeerStats) -> Option<usize> {
    let host = local.call_host()?;
    members
        .iter()
        .position(|member| member.state != State::Retired && member.target.host() == Some(host.as_str()))
}

/// The way in `members[index]` is for its next dial, `chosen` when it is
/// the host the call has been moved to: its place among the ways of its kind
/// still held, past any step another of them was dialled at, so no two are
/// ever priced alike (`price`).
fn kind_of(members: &[Member], index: usize, chosen: bool) -> Kind {
    let way = &members[index].target.way;
    let alike = |other: &Way| matches!((way, other), (Way::Backup(_), Way::Backup(_)) | (Way::Host(_), Way::Host(_)));
    let others = || {
        members
            .iter()
            .enumerate()
            .filter(move |(at, member)| *at != index && member.state != State::Retired && alike(&member.target.way))
            .map(|(_, member)| member)
    };
    let place = others().filter(|member| member.target.way < *way).count();
    let taken: Vec<u64> = others()
        .filter_map(|member| match member.kind {
            Some(Kind::Backup(step) | Kind::Host(step)) => Some(step),
            _ => None,
        })
        .collect();
    match way {
        Way::Main => Kind::Main,
        Way::Host(_) if chosen => Kind::Chosen,
        Way::Backup(_) => Kind::Backup(price::step(place, &taken)),
        Way::Host(_) => Kind::Host(price::step(place, &taken)),
    }
}

/// Dials `members[index]` afresh as the way in it now is.
fn redial(members: &mut [Member], index: usize, chosen: bool, dial: &mut dyn FnMut(usize, &Member) -> Session) {
    let kind = kind_of(members, index, chosen);
    let member = &mut members[index];
    member.free = chosen;
    member.kind = Some(kind);
    member.session = Some(dial(index, member));
}

/// Follows one session: its estimate into the call's, its figures into the
/// Network tab, until the returned handle is dropped.
fn follow(session: &Session, estimate: &moq_net::bandwidth::Producer, metrics: &Arc<Metrics>) -> Following {
    // Nothing measured on the old link applies to the new one; the rate
    // policy holds its target while there is no estimate.
    let _ = estimate.set(None);
    let monitor = session.monitor.clone();
    let metrics = metrics.clone();
    Following {
        _estimate: Abort(tokio::spawn(adapt::mirror(session.bandwidth.clone(), estimate.clone()))),
        _stats: Some(Abort(tokio::spawn(async move {
            let mut ticker = tokio::time::interval(Duration::from_millis(200));
            loop {
                ticker.tick().await;
                if let Some(stats) = monitor.stats() {
                    metrics.set_connection(&stats);
                }
            }
        }))),
    }
}

/// Follows our guests' slowest link, when hosting is all that is left.
fn follow_guests(guests: moq_net::bandwidth::Consumer, estimate: &moq_net::bandwidth::Producer) -> Following {
    let _ = estimate.set(None);
    Following {
        _estimate: Abort(tokio::spawn(adapt::mirror(guests, estimate.clone()))),
        _stats: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DOOR: &str = "00112233445566778899aabbccddeeff";

    fn id(c: char) -> String {
        std::iter::repeat_n(c, 64).collect()
    }

    fn known(c: char) -> door::Known {
        door::Known {
            id: id(c),
            door: DOOR.to_string(),
        }
    }

    /// moq-net's backoff, until the budget runs out; never for a session
    /// that has been up, whose redials are the library's.
    #[test]
    fn a_first_dial_is_tried_again_on_the_backoff_until_the_budget() {
        let budget = Duration::from_secs(30);
        let secs = Duration::from_secs;
        let ms = Duration::from_millis;
        let waits: Vec<Option<Duration>> = (0..6).map(|attempts| first_dial_again(false, attempts, Duration::ZERO, budget)).collect();
        assert_eq!(waits, [Some(ms(200)), Some(ms(400)), Some(ms(800)), Some(ms(1_600)), Some(ms(3_200)), Some(secs(5))]);
        assert_eq!(first_dial_again(false, 20, Duration::ZERO, budget), Some(secs(5)), "capped, never overflowing");
        assert_eq!(first_dial_again(false, 5, secs(25), budget), Some(secs(5)), "ends exactly at the budget");
        assert_eq!(first_dial_again(false, 5, secs(26), budget), None, "past the budget it ends");
        assert_eq!(first_dial_again(true, 0, Duration::ZERO, budget), None, "it has been up");
    }

    /// A drop and a return folded into one `Connected` is said as both; a
    /// drop already said, a migration, or the first connect is not said again.
    #[test]
    fn a_return_the_monitor_folded_into_one_connect_is_said_as_a_drop_first() {
        let mut returns = Returns::default();
        assert!(!returns.connected(1), "the first connect");
        assert!(!returns.connected(1), "the same session, another revision");
        assert!(returns.connected(2), "dropped and back between two reads");
        returns.left();
        assert!(!returns.connected(3), "the drop was said");
        returns.left();
        assert!(!returns.connected(4), "after a migration");
        assert!(returns.connected(6), "folded again");
    }

    fn relay() -> url::Url {
        "http://localhost:4443/team".parse().unwrap()
    }

    fn hosts_of(targets: &[Target]) -> Vec<Option<String>> {
        targets.iter().map(|target| target.host().map(|id| id[..1].to_string())).collect()
    }

    /// Every way a join holds is priced apart, in the order everyone shares,
    /// and a host heard of later never takes a step another live host holds.
    #[tokio::test]
    async fn every_way_is_priced_apart_and_in_order() {
        let outbound = crate::net::testing::relaying();
        let backup = |n: u16| Target::backup(format!("https://b{n}.example:443/team").parse().unwrap());
        let host = |c: char| target(&relay(), &known(c)).expect("a door");
        let mut members: Vec<Member> = targets(&relay(), &[backup(2).url, backup(1).url], &[known('c'), known('a')], &id('m'), false)
            .into_iter()
            .map(|target| Member::new(target, false, &outbound))
            .collect();
        for index in 0..members.len() {
            let kind = kind_of(&members, index, false);
            members[index].kind = Some(kind);
        }
        let kinds: Vec<Kind> = members.iter().map(|member| member.kind.unwrap()).collect();
        assert_eq!(kinds, [Kind::Main, Kind::Backup(0), Kind::Backup(1), Kind::Host(0), Kind::Host(1)]);
        let links: Vec<u64> = kinds.iter().map(|&kind| price::link(kind)).collect();
        assert!(links.windows(2).all(|pair| pair[0] < pair[1]), "{links:?}");
        // The call moved to host c: it is the chosen way, cheapest of all.
        assert_eq!(kind_of(&members, 4, true), Kind::Chosen);
        // Host b, heard of now, sorts between a and c, whose steps are taken.
        members.push(Member::new(host('b'), false, &outbound));
        assert_eq!(kind_of(&members, 5, false), Kind::Host(2));
    }

    #[test]
    fn the_relay_comes_first_then_hosts_by_id_whatever_order_they_were_heard_in() {
        let one = targets(&relay(), &[], &[known('c'), known('a'), known('b')], &id('f'), false);
        let other = targets(&relay(), &[], &[known('b'), known('c'), known('a'), known('a')], &id('f'), false);
        assert_eq!(hosts_of(&one), [None, Some("a".into()), Some("b".into()), Some("c".into())]);
        assert_eq!(hosts_of(&one), hosts_of(&other));
        assert_eq!(one[1].url.as_str(), format!("iroh://{}/team?door={DOOR}", id('a')));
    }

    #[test]
    fn we_and_the_relay_itself_and_a_bad_door_are_never_dialled_as_hosts() {
        let relay: url::Url = format!("iroh://{}/team?door={DOOR}", id('b')).parse().unwrap();
        let bad = door::Known {
            id: id('d'),
            door: "not a door".to_string(),
        };
        let found = targets(&relay, &[], &[known('a'), known('b'), known('c'), bad], &id('c'), false);
        assert_eq!(hosts_of(&found), [None, Some("a".into())]);
    }

    /// Nine hosts heard in two different orders, before any session to
    /// them is up: the same eight kept, the lowest ids, so everyone holds the
    /// same ones.
    #[test]
    fn the_same_nine_hosts_heard_in_any_order_keep_the_same_lowest_eight() {
        let nine: Vec<char> = "123456789".chars().collect();
        let heard = |order: &[char]| {
            let mut hosts = Hosts::default();
            for c in order {
                hosts.learn(Learned::Host(target(&relay(), &known(*c)).unwrap()), Instant::now());
            }
            let ids: Vec<String> = hosts.want().into_iter().map(|target| target.host().unwrap().to_string()).collect();
            kept(&ids.iter().map(String::as_str).collect::<Vec<_>>(), &[])
        };
        let forwards = heard(&nine);
        let mut shuffled = nine.clone();
        shuffled.reverse();
        shuffled.swap(0, 4);
        assert_eq!(forwards, heard(&shuffled));
        assert_eq!(forwards, "12345678".chars().map(id).collect::<Vec<_>>());
    }

    /// Eight hosts held and working, then eight more claiming lower ids: none
    /// of the working ones is given up. A slot opens only when one of them
    /// stops working, and then the lowest newcomer takes it.
    #[test]
    fn hosts_with_lower_ids_never_evict_sessions_that_work() {
        let all: Vec<String> = "0123456789abcdef".chars().map(id).collect();
        let wanted: Vec<&str> = all.iter().map(String::as_str).collect();
        let held: Vec<&str> = wanted[8..].to_vec();
        let mut kept_now = kept(&wanted, &held);
        kept_now.sort();
        assert_eq!(kept_now, all[8..].to_vec(), "a lower id evicted a working session");
        let mut kept_now = kept(&wanted, &held[..7]);
        kept_now.sort();
        let mut expected = vec![id('0')];
        expected.extend(all[8..15].iter().cloned());
        assert_eq!(kept_now, expected);
    }

    /// What presence says changes what is wanted: a new host or a new door
    /// does, the same again does not, a stop takes it out, and a leave only
    /// marks it until its session ends, unless it is heard again first.
    #[test]
    fn hosts_follow_what_presence_says() {
        let now = Instant::now();
        let mut hosts = Hosts::new(targets(&relay(), &[], &[known('a')], &id('z'), false));
        let a = || target(&relay(), &known('a')).unwrap();
        assert!(!hosts.learn(Learned::Host(a()), now), "heard again as it was known");
        let mut moved = a();
        moved.url.set_query(Some("door=ffeeddccbbaa99887766554433221100"));
        assert!(hosts.learn(Learned::Host(moved.clone()), now), "a new door");
        assert_eq!(hosts.want(), vec![&moved]);
        assert!(hosts.learn(Learned::Left(id('a')), now));
        assert!(hosts.has_left(&id('a')));
        assert_eq!(hosts.want().len(), 1, "a leave alone cuts nothing");
        assert!(hosts.learn(Learned::Host(moved.clone()), now), "back before its session ended");
        assert!(!hosts.has_left(&id('a')));
        hosts.learn(Learned::Left(id('a')), now);
        hosts.let_go(&id('a'));
        assert!(hosts.want().is_empty(), "let go once its session ended");
        assert!(!hosts.learn(Learned::Left(id('b')), now), "a leave of someone not hosting");
        hosts.learn(Learned::Host(a()), now);
        assert!(hosts.learn(Learned::Stopped(id('a')), now));
        assert!(hosts.want().is_empty());
    }

    /// A burst of doors for one host: the first change is acted on, the rest
    /// wait out the settle, and then only the latest is, once.
    #[test]
    fn a_burst_of_doors_is_acted_on_once_and_the_latest_wins() {
        let start = Instant::now();
        let mut hosts = Hosts::new(targets(&relay(), &[], &[known('a')], &id('z'), false));
        let door = |n: u8| {
            let mut at = target(&relay(), &known('a')).unwrap();
            at.url.set_query(Some(&format!("door={}", format!("{n:02x}").repeat(16))));
            at
        };
        assert!(hosts.learn(Learned::Host(door(1)), start), "the first change");
        let mut acted = 0;
        for n in 2..=40u8 {
            let now = start + Duration::from_millis(100) * u32::from(n);
            acted += usize::from(hosts.learn(Learned::Host(door(n)), now));
            acted += usize::from(hosts.settle(now));
        }
        assert_eq!(acted, 0, "a change acted on within the settle");
        assert_eq!(hosts.want(), vec![&door(1)]);
        assert!(hosts.settle(start + DOOR_SETTLE));
        assert_eq!(hosts.want(), vec![&door(40)], "the latest wins");
        assert!(!hosts.settle(start + DOOR_SETTLE * 3), "and only once");
    }

    fn ways_of(targets: &[Target]) -> Vec<Way> {
        targets.iter().map(|target| target.way.clone()).collect()
    }

    /// The main relay, the backups by tag (whatever order the link listed
    /// them in), then the hosts by id; the main relay given again as a
    /// backup, a second link to one backup, a host that is a backup's
    /// endpoint and backups past the cap are left out.
    #[test]
    fn backups_come_after_the_main_relay_by_tag_and_before_the_hosts() {
        let backup = |text: &str| -> url::Url { text.parse().unwrap() };
        let relay_b = format!("iroh://{}/team", id('b'));
        let listed = [
            backup("https://c.example.com/team?jwt=one"),
            backup("http://localhost:4443/team?jwt=again"),
            backup(&relay_b),
            backup("https://c.example.com:443/team?jwt=two"),
        ];
        let found = targets(&relay(), &listed, &[known('e'), known('b'), known('a')], &id('f'), false);
        let tags: Vec<String> = [backup("https://c.example.com/team"), backup(&relay_b)].iter().map(|url| backup::tag(&backup::identity(url))).collect();
        let mut sorted = tags.clone();
        sorted.sort();
        let mut want = vec![Way::Main];
        want.extend(sorted.into_iter().map(Way::Backup));
        want.extend([Way::Host(id('a')), Way::Host(id('e'))]);
        assert_eq!(ways_of(&found), want, "the main relay again and the host that is backup b are left out");
        let c = found.iter().find(|target| target.way == Way::Backup(tags[0].clone())).unwrap();
        assert_eq!(c.url.as_str(), "https://c.example.com/team?jwt=one", "the first link listed for a relay, its own token");
        assert!(found.iter().filter(|target| target.way != Way::Backup(tags[0].clone())).all(|target| !target.url.as_str().contains("jwt=one")));
        let many: Vec<url::Url> = (0..6).map(|n| backup(&format!("https://b{n}.example.com/team"))).collect();
        let found = targets(&relay(), &many, &[], &id('f'), false);
        assert_eq!(found.len(), 1 + backup::BACKUPS_KEPT);
        assert!(found.iter().all(|target| target.relay_like()));
        assert!(!format!("{found:?}").contains("example.com"), "a target never shows its link");
    }

    /// What a join holds of the backups mid-call is what it would hold had
    /// it joined with them.
    #[test]
    fn the_backups_alone_are_the_backups_a_join_starts_with() {
        let backup = |text: &str| -> url::Url { text.parse().unwrap() };
        let listed: Vec<url::Url> = [
            "https://c.example.com/team?jwt=one",
            "https://relay.example.com/team?jwt=main",
            "https://c.example.com:443/team?jwt=two",
            "https://d.example.com/team",
        ]
        .into_iter()
        .map(backup)
        .chain((0..6).map(|n| backup(&format!("https://b{n}.example.com/team"))))
        .collect();
        let alone = backup_targets(&relay(), &listed);
        let joined: Vec<Target> = targets(&relay(), &listed, &[known('a')], &id('f'), false)
            .into_iter()
            .filter(|target| matches!(target.way, Way::Backup(_)))
            .collect();
        assert_eq!(alone, joined);
        assert_eq!(alone.len(), backup::BACKUPS_KEPT);
    }

    fn tagged(text: &str) -> String {
        backup::tag(&backup::identity(&text.parse().unwrap()))
    }

    fn wanted_links(backups: &Backups) -> Vec<String> {
        backups.want().into_iter().map(|target| target.url.to_string()).collect()
    }

    /// The set handed mid-call: one removed goes at once, one added comes at
    /// once, and a burst of links for one relay is acted on once per settle,
    /// the latest winning.
    #[test]
    fn backups_follow_the_set_the_interface_hands_and_a_burst_of_links_settles() {
        let url = |text: &str| -> url::Url { text.parse().unwrap() };
        let start = Instant::now();
        let b = "https://b.example.com/team?jwt=one";
        let mut backups = Backups::new(targets(&relay(), &[url(b)], &[known('a')], &id('f'), false));
        assert_eq!(wanted_links(&backups), [b], "hosts and the main relay are not backups");
        assert!(!backups.set(&relay(), &[url(b)], start), "the same set again");

        let c = "https://c.example.com/team";
        assert!(backups.set(&relay(), &[url(b), url(c)], start), "one added");
        let mut want = vec![b.to_string(), c.to_string()];
        want.sort_by_key(|link| tagged(link));
        assert_eq!(wanted_links(&backups), want);

        assert!(backups.set(&relay(), &[url(c)], start), "one removed");
        assert_eq!(wanted_links(&backups), [c]);

        // c was acted on at `start`: a new link within the settle waits.
        let soon = start + Duration::from_secs(1);
        assert!(!backups.set(&relay(), &[url("https://c.example.com/team?jwt=two")], soon));
        assert!(!backups.set(&relay(), &[url("https://c.example.com/team?jwt=three")], soon));
        assert_eq!(wanted_links(&backups), [c]);
        assert!(!backups.settle(soon));
        assert!(backups.settle(start + DOOR_SETTLE));
        assert_eq!(wanted_links(&backups), ["https://c.example.com/team?jwt=three"], "the latest of the burst");

        // A link waiting to settle goes with its relay.
        let later = start + DOOR_SETTLE + Duration::from_secs(1);
        assert!(!backups.set(&relay(), &[url("https://c.example.com/team?jwt=four")], later));
        assert!(backups.set(&relay(), &[], later));
        assert!(backups.want().is_empty());
        assert!(!backups.settle(later + DOOR_SETTLE * 2), "nothing was left to settle");
        assert!(backups.want().is_empty());
    }

    /// With a backup the spare goes to it, the first priced live session
    /// after the main relay; with the main relay down the backup carries and
    /// the spare is the next one.
    #[test]
    fn the_spare_goes_to_the_first_backup_and_the_call_goes_to_it_when_the_main_relay_is_down() {
        use State::*;
        let start = Instant::now();
        let at = |ms: u64| start + Duration::from_millis(ms);
        // Main relay, a backup, a host: in `ranked` order.
        let priced = [true; 3];
        assert_eq!(spare(&[Live(at(0)), Live(at(0)), Live(at(0))], &priced, 0, None), Some(1));
        let pick = |states: &[State], current, now, preferred| pick(states, current, now, start, preferred, &[]);
        assert_eq!(pick(&[Resting(at(0)), Live(at(0)), Live(at(0))], None, at(100), None), Some(1), "the backup before any host");
        assert_eq!(spare(&[Resting(at(0)), Live(at(0)), Live(at(0))], &priced, 1, None), Some(2));
        assert_eq!(pick(&[Dialing, Live(at(0)), Live(at(0))], None, at(500), None), None, "the main relay first gets its moment");
        assert_eq!(pick(&[Live(at(9000)), Live(at(0)), Live(at(0))], Some(1), at(10_000), None), Some(1), "back only once it has held");
        assert_eq!(pick(&[Live(at(9000)), Live(at(0)), Live(at(0))], Some(1), at(11_000), None), Some(0));
    }

    /// A move is to a host, never to a backup. While the call is on a
    /// backup, a move to a host we hold takes our media there, as from the
    /// main relay; when that host is not live the backup keeps it.
    #[test]
    fn a_move_in_force_while_on_a_backup_goes_to_its_host_or_stays_on_the_backup() {
        use State::*;
        let start = Instant::now();
        let at = |ms: u64| start + Duration::from_millis(ms);
        let pick = |states: &[State], current, preferred| pick(states, current, at(10_000), start, preferred, &[]);
        assert_eq!(pick(&[Resting(at(0)), Live(at(0)), Live(at(0))], Some(1), Some(2)), Some(2));
        assert_eq!(pick(&[Resting(at(0)), Live(at(0)), Resting(at(0))], Some(1), Some(2)), Some(1));
    }

    #[test]
    fn a_host_dials_only_the_hosts_below_it() {
        let found = targets(&relay(), &[], &[known('a'), known('c'), known('e')], &id('d'), true);
        assert_eq!(hosts_of(&found), [None, Some("a".into()), Some("c".into())]);
    }

    #[test]
    fn a_host_target_never_shows_its_door() {
        let found = targets(&relay(), &[], &[known('a')], &id('f'), false);
        assert!(!format!("{found:?}").contains(DOOR));
    }

    #[test]
    fn our_media_moves_down_at_once_and_back_up_only_once_the_better_one_held() {
        let start = Instant::now();
        let at = |ms: u64| start + Duration::from_millis(ms);
        use State::*;
        let pick = |states: &[State], current, now| pick(states, current, now, start, None, &[]);
        assert_eq!(pick(&[Dialing, Dialing], None, at(0)), None);
        assert_eq!(pick(&[Dialing, Live(at(0))], None, at(500)), None, "the relay gets a moment to answer");
        assert_eq!(pick(&[Dialing, Live(at(0))], None, at(2000)), Some(1), "then a host while the relay still dials");
        assert_eq!(pick(&[Resting(at(9)), Live(at(0))], None, at(100)), Some(1), "at once once the relay failed");
        assert_eq!(pick(&[Live(at(2100)), Live(at(0))], Some(1), at(2500)), Some(1), "the relay has not held yet");
        assert_eq!(pick(&[Live(at(2100)), Live(at(0))], Some(1), at(4200)), Some(0), "now it has");
        assert_eq!(pick(&[Redialling, Live(at(0)), Live(at(0))], Some(0), at(3000)), Some(1), "down at once");
        assert_eq!(pick(&[Live(at(0)), Live(at(0))], None, at(0)), Some(0), "the first choice needs no hold");
        assert_eq!(pick(&[Refused, Resting(at(0)), Live(at(0))], Some(1), at(0)), Some(2));
    }

    #[test]
    fn the_host_the_call_moved_to_goes_first_and_the_rest_keep_their_order() {
        let start = Instant::now();
        let at = |ms: u64| start + Duration::from_millis(ms);
        use State::*;
        let pick = |states: &[State], current, now, preferred| pick(states, current, now, start, preferred, &[]);
        let all = [Live(at(0)), Live(at(0)), Live(at(0))];
        assert_eq!(pick(&all, Some(0), at(5000), Some(2)), Some(2), "held, so at once");
        assert_eq!(pick(&all, None, at(5000), Some(1)), Some(1));
        assert_eq!(pick(&all, Some(2), at(5000), None), Some(0), "back to the usual order");
        assert_eq!(
            pick(&[Live(at(0)), Live(at(0)), Live(at(4000))], Some(0), at(5000), Some(2)),
            Some(0),
            "not until it has held"
        );
        assert_eq!(pick(&[Live(at(0)), Live(at(0)), Resting(at(0))], Some(2), at(5000), Some(2)), Some(0), "unreachable: the usual order");
        assert_eq!(pick(&[Redialling, Live(at(0)), Resting(at(0))], None, at(5000), Some(2)), Some(1));
        assert_eq!(pick(&[Live(at(0)), Live(at(0))], Some(1), at(5000), Some(1)), Some(1), "stays on it");
        assert_eq!(pick(&all, Some(1), at(5000), Some(9)), Some(0), "a host we do not hold is no preference");
    }

    #[test]
    fn the_spare_is_the_first_other_live_session_that_carries_a_price() {
        use State::*;
        let now = Instant::now();
        let all = [Live(now), Live(now), Live(now)];
        let priced = [true, true, true];
        assert_eq!(spare(&all, &priced, 0, None), Some(1), "the relay carries, the first host waits");
        assert_eq!(spare(&all, &priced, 1, None), Some(0), "where our media would go next: the relay");
        assert_eq!(spare(&all, &priced, 2, Some(2)), Some(0), "moved to a host: the relay is next");
        assert_eq!(spare(&all, &priced, 0, Some(2)), Some(2), "moved, not yet there: the chosen host");
        assert_eq!(spare(&all, &[false, true, true], 2, Some(2)), Some(1), "a relay that cannot carry the price is passed over");
        assert_eq!(spare(&all, &[false, true, true], 1, None), Some(2));
        assert_eq!(spare(&[Live(now), Live(now)], &[false, true], 1, Some(1)), None, "nowhere priced to put it");
        assert_eq!(spare(&[Redialling, Live(now), Resting(now), Live(now)], &[true; 4], 1, None), Some(3), "only a live one");
        assert_eq!(spare(&[Live(now)], &[true], 0, None), None, "the relay alone");
        assert_eq!(spare(&all, &[true], 0, None), None, "a price never heard is no price");
    }

    #[test]
    fn a_session_that_says_it_is_going_away_carries_nothing_new_but_still_counts_as_up() {
        use State::*;
        let start = Instant::now();
        let at = |ms: u64| start + Duration::from_millis(ms);
        let pick = |states: &[State], current| pick(states, current, at(5000), start, None, &[]);
        assert_eq!(pick(&[Draining, Live(at(0))], Some(0)), Some(1), "off it at once");
        assert_eq!(pick(&[Draining, Live(at(4000))], Some(0)), Some(1), "down needs no hold");
        assert_eq!(pick(&[Draining, Redialling], Some(0)), None, "nowhere else: the offer stays where it is");
        assert_eq!(pick(&[Live(at(0)), Draining], Some(0)), Some(0));
        let priced = [true; 3];
        assert_eq!(spare(&[Live(at(0)), Draining, Live(at(0))], &priced, 0, None), Some(2));
        assert_eq!(spare(&[Live(at(0)), Draining], &priced[..2], 0, None), None, "never a spare on it, even alone");
        assert_eq!(via(&[Draining, Live(at(0))], &[&Way::Main, &Way::Host(id('h'))], false), Via { relay: true, backups: 0, hosts: 1, hosting: false });
        assert_eq!(ended(&[Draining, Refused], false, &[None, None]), None, "the call goes on through it");
    }

    #[test]
    fn a_session_left_as_quiet_waits_its_own_hold_before_our_media_moves_back() {
        use State::*;
        let start = Instant::now();
        let at = |ms: u64| start + Duration::from_millis(ms);
        let holds = [Duration::from_secs(8), HOLD];
        let pick = |states: &[State], current, now| pick(states, current, now, start, None, &holds);
        let back = [Live(at(10_000)), Live(at(0))];
        assert_eq!(pick(&back, Some(1), at(12_000)), Some(1), "the usual hold is not enough");
        assert_eq!(pick(&back, Some(1), at(17_999)), Some(1));
        assert_eq!(pick(&back, Some(1), at(18_000)), Some(0), "its own hold");
    }

    #[test]
    fn a_route_price_is_carried_from_moq_lite_06_on() {
        let version = |name: &str| name.parse::<moq_net::Version>().expect("a version this moq-net knows");
        for older in ["moq-lite-01", "moq-lite-02", "moq-lite-03", "moq-lite-04", "moq-lite-05", "moq-transport-18"] {
            assert!(!carries_price(version(older)), "{older}");
        }
        for newer in ["moq-lite-06", "moq-lite-07"] {
            assert!(carries_price(version(newer)), "{newer}");
        }
    }

    #[test]
    fn a_host_the_call_is_on_says_its_guests_and_everyone_else_their_carrier() {
        use super::super::super::arrival::Sending;
        let (me, other) = (id('c'), id('d'));
        let host = Way::Host(other.clone());
        assert_eq!(says(&Way::Main, true, Some(&me), &me), Sending::Guests, "the call is on us");
        assert_eq!(says(&Way::Main, true, None, &me), Sending::Relay, "the call is on the relay");
        assert_eq!(says(&Way::Main, true, Some(&other), &me), Sending::Relay, "the call is on another host we reach through the relay");
        assert_eq!(says(&host, true, Some(&other), &me), Sending::Host(other.clone()));
        assert_eq!(says(&Way::Main, false, Some(&me), &me), Sending::Relay, "not serving: nobody reads us as a host");
        assert_eq!(says(&host, false, None, &me), Sending::Host(other.clone()));
        let backup = Way::Backup("relay:0123abcd".to_string());
        assert_eq!(says(&backup, false, None, &me), Sending::Backup("relay:0123abcd".to_string()), "a backup by its tag");
        assert_eq!(says(&backup, true, Some(&me), &me), Sending::Guests);
    }

    /// The spare never goes to a backup we only heard announced: it skips
    /// to the next way allowed, a host here, and with none allowed there is
    /// no spare.
    #[test]
    fn the_spare_skips_a_backup_we_only_heard_announced() {
        use State::*;
        let now = Instant::now();
        let (chosen, heard) = ("relay:0000aaaa".to_string(), "relay:0000bbbb".to_string());
        let announced: std::collections::BTreeSet<String> = [heard.clone()].into();
        // In `ranked` order: the main relay, two backups, a host.
        let ways = [Way::Main, Way::Backup(chosen.clone()), Way::Backup(heard.clone()), Way::Host(id('h'))];
        let allowed = |ways: &[Way]| -> Vec<bool> { ways.iter().map(|way| may_hold_spare(way, &announced)).collect() };
        assert_eq!(allowed(&ways), [true, true, false, true]);
        let live = [Live(now); 4];
        assert_eq!(spare(&live, &allowed(&ways), 0, None), Some(1), "a chosen backup holds it as before");
        let no_chosen = [Way::Main, Way::Backup(heard.clone()), Way::Host(id('h'))];
        assert_eq!(spare(&live[..3], &allowed(&no_chosen), 0, None), Some(2), "past the announced backup to the host");
        let only_heard = [Way::Main, Way::Backup(heard.clone())];
        assert_eq!(spare(&live[..2], &allowed(&only_heard), 0, None), None, "nothing allowed: no spare");
        // The call failing over to the announced backup is not the spare:
        // `pick` still takes it, and the spare then goes back to the main
        // relay when it returns.
        let start = now;
        assert_eq!(pick(&[Resting(now), Live(now)], None, now + Duration::from_secs(3), start, None, &[]), Some(1));
        assert!(may_hold_spare(&Way::Backup(chosen), &announced), "chosen and never announced");
        assert!(may_hold_spare(&Way::Main, &announced) && may_hold_spare(&Way::Host(id('h')), &announced));
    }

    #[test]
    fn the_join_ends_only_when_every_way_in_is_gone_and_we_do_not_host() {
        use State::*;
        let now = Instant::now();
        let errors = [Some("relay gone".to_string()), None];
        assert_eq!(ended(&[Dialing, Refused], false, &errors), None);
        assert_eq!(ended(&[Resting(now), Live(now)], false, &errors), None);
        assert_eq!(ended(&[Resting(now), Refused], true, &errors), None, "a host stays");
        assert_eq!(ended(&[Resting(now), Refused], false, &errors).as_deref(), Some("relay gone"));
        assert_eq!(ended(&[Refused, Refused], false, &errors).as_deref(), Some(TURNED_AWAY));
        assert_eq!(ended(&[Refused, Retired], false, &errors).as_deref(), Some(TURNED_AWAY), "a host let go is no way in");
        assert_eq!(ended(&[Live(now), Retired], false, &errors), None);
    }

    #[test]
    fn the_status_says_where_we_are() {
        use State::*;
        let now = Instant::now();
        let (main, host) = (Way::Main, Way::Host(id('h')));
        let backup = Way::Backup("relay:0123abcd".to_string());
        assert_eq!(via(&[Live(now), Dialing], &[&main, &host], false), Via { relay: true, backups: 0, hosts: 0, hosting: false });
        assert_eq!(via(&[Resting(now), Live(now), Live(now)], &[&main, &host, &host], true), Via { relay: false, backups: 0, hosts: 2, hosting: true });
        assert_eq!(
            via(&[Resting(now), Live(now), Live(now)], &[&main, &backup, &host], false),
            Via { relay: false, backups: 1, hosts: 1, hosting: false },
            "a backup is no host"
        );
    }
}

/// The set over real sessions on local sockets: raw QUIC to 127.0.0.1, as
/// `routes.rs` and the served tests run them; one test reaches a host over
/// our peer-to-peer endpoint instead, as the app does.
#[cfg(test)]
mod socket_tests {
    use super::super::super::fresh::{EncodeAll as _, PublishAll as _};
    use super::super::{accept, camera_path};
    use super::*;

    const WITHIN: Duration = Duration::from_secs(5);

    fn crypto() {
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    }

    fn id(c: char) -> String {
        std::iter::repeat_n(c, 64).collect()
    }

    /// One shared origin behind a local port: a relay, or a host. Keeps the
    /// sessions it accepts so it can end them the way one that dies does.
    struct Meeting {
        origin: moq_net::origin::Producer,
        port: u16,
        sessions: Arc<std::sync::Mutex<Vec<moq_net::Session>>>,
        _accepting: Abort,
    }

    impl Meeting {
        async fn start() -> Meeting {
            Self::sharing(crate::net::testing::relaying()).await
        }

        async fn sharing(origin: moq_net::origin::Producer) -> Meeting {
            Self::on(0, origin).await
        }

        /// On a given port, so a relay can come up where members are already
        /// dialling it.
        async fn on(port: u16, origin: moq_net::origin::Producer) -> Meeting {
            Self::try_on(port, origin).await.expect("bound")
        }

        /// The same, for a port that may still be held a moment by a relay
        /// that just stopped there.
        async fn try_on(port: u16, origin: moq_net::origin::Producer) -> Option<Meeting> {
            Self::speaking(port, origin, Vec::new()).await
        }

        /// A relay that speaks no later than moq-lite-05, as the production
        /// one does: its routes carry no price.
        async fn older() -> Meeting {
            let versions = vec!["moq-lite-05".parse().expect("a version this moq-net knows")];
            Self::speaking(0, crate::net::testing::relaying(), versions).await.expect("bound")
        }

        /// `versions` empty speaks every version, as a default server does.
        /// `None` when the port cannot be bound.
        async fn speaking(port: u16, origin: moq_net::origin::Producer, versions: Vec<moq_net::Version>) -> Option<Meeting> {
            crypto();
            let mut config = moq_tokio::server::Config::default();
            config.listen.version = versions;
            config.listen.bind = Some(moq_tokio::listen::Bind::Addr(([127, 0, 0, 1], port).into()));
            config.listen.tls.generate = vec!["localhost".to_string()];
            config.publisher = Some(origin.consume());
            config.subscriber = Some(origin.clone());
            let mut server = config.init().ok()?.bind().await.ok()?;
            let port = server.local_addr().unwrap().port();
            let sessions = Arc::new(std::sync::Mutex::new(Vec::new()));
            let kept = sessions.clone();
            let accepting = Abort(tokio::spawn(async move {
                while let Ok(request) = server.accept().await {
                    let kept = kept.clone();
                    tokio::spawn(async move {
                        if let Ok(session) = request.ok().await {
                            kept.lock().unwrap().push(session);
                        }
                    });
                }
            }));
            Some(Meeting {
                origin,
                port,
                sessions,
                _accepting: accepting,
            })
        }

        fn url(&self) -> url::Url {
            at(self.port)
        }

        /// Ends every session at once, as a relay that dies does, and stops
        /// accepting.
        async fn stop(self) {
            for session in self.sessions.lock().unwrap().iter() {
                session.abort(moq_net::Error::Stream(moq_net::StreamError::Cancel));
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    fn at(port: u16) -> url::Url {
        format!("moqt://localhost:{port}/team").parse().unwrap()
    }

    /// A local port held for a server that is down, or not up yet, that
    /// refuses meanwhile as a port nothing listens on does.
    ///
    /// Bound and then dropped, the port is free for anything else in the
    /// process to be given, and the tests run side by side: another test's
    /// server or client could take it, and a member dialling "nothing" would
    /// reach that. So the socket keeps it, connected to an address nothing
    /// sends from: datagrams from anywhere else match no socket, and the
    /// sender is refused at once, as it is by a port that is not bound.
    struct Reserved(std::net::UdpSocket);

    impl Reserved {
        fn new() -> Reserved {
            let socket = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
            // The discard port: nothing on this machine sends from it.
            socket.connect("127.0.0.1:9").unwrap();
            Reserved(socket)
        }

        fn port(&self) -> u16 {
            self.0.local_addr().unwrap().port()
        }

        fn url(&self) -> url::Url {
            at(self.port())
        }

        /// Lets the port go, for a server to bind it straight after.
        fn release(self) -> u16 {
            self.port()
        }
    }

    /// How long a test client keeps trying a way in before giving up on it.
    /// Well short of the app's own budget, so a test of a dead address does
    /// not wait that out, but longer than a live one can take on a busy
    /// machine, where QUIC may have to send a lost handshake packet again:
    /// after a second, and again two seconds later, before any round trip has
    /// been measured. A join rests a session that gave up for longer than any
    /// test here waits, so a budget too short fails the test outright.
    const GIVE_UP: Duration = Duration::from_secs(5);

    /// Where every test client sends from: the loopback address, as every
    /// test server listens on it.
    ///
    /// Left to its default, a client binds a dual-stack `[::]` port, and
    /// macOS hands out the same port number to a socket on `[::]` and to one
    /// on `127.0.0.1`: one test's client and another's server. A packet to
    /// `127.0.0.1` on that port goes to the more specific socket, the server,
    /// so the client never hears its answers until that server goes. Traced:
    /// handshakes of 4.3 s or none at all, the server's replies arriving at
    /// another test's server and refused there; about one dial in a hundred
    /// with many at once. Two sockets on `127.0.0.1` are never given one
    /// port. The app's own listener binds `[::]`, so this is the tests' doing.
    ///
    /// It also spares every dial of `localhost` a quarter of a second: the
    /// `[::1]` attempt, which cannot be sent from here, fails at once rather
    /// than holding the IPv4 one back until the race lets it go.
    const LOOPBACK: std::net::SocketAddr = std::net::SocketAddr::new(std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST), 0);

    /// A client as the app's, minus iroh, giving up on a dead address after
    /// [`GIVE_UP`].
    fn client() -> moq_tokio::Client {
        crypto();
        let mut config = moq_tokio::client::Config::default();
        config.connect.bind = Some(LOOPBACK);
        config.connect.tls.insecure = Some(true);
        config.connect.backoff.timeout = Some(GIVE_UP.into());
        // As a join's client pings: what the quiet limits are set against.
        config.quic.ping_interval = Some(quiet::KEEP_ALIVE.into());
        config.init().unwrap()
    }

    /// A member of the room joining through the set, publishing a camera
    /// with a frame every 20 ms.
    struct Member {
        inbound: moq_net::origin::Producer,
        /// Its sessions as ways into the room, for reading its routes.
        ways: Arc<super::super::super::arrival::Ways>,
        statuses: futures_channel::mpsc::UnboundedReceiver<RemoteStatus>,
        ended: tokio::sync::oneshot::Receiver<String>,
        _camera: Option<moq_net::origin::Route>,
        _writing: Option<Abort>,
        _joined: Abort,
        /// What its presence readers would tell it of the room's hosts.
        learn: futures_channel::mpsc::UnboundedSender<Learned>,
        /// The backup relays the interface would hand it, from now on.
        backups: tokio::sync::watch::Sender<backup::Handed>,
        /// The tags of the backups whose session came up, as told.
        reached: Arc<std::sync::Mutex<Vec<String>>>,
    }

    fn member(me: &str, targets: Vec<Target>) -> Member {
        member_with(me, targets, client())
    }

    /// A client that keeps redialling a relay that is down, and notices it
    /// back within half a second, as the app's does within its budget.
    fn patient_client() -> moq_tokio::Client {
        crypto();
        let mut config = moq_tokio::client::Config::default();
        config.connect.bind = Some(LOOPBACK);
        config.connect.tls.insecure = Some(true);
        config.connect.backoff.initial = Some(Duration::from_millis(200).into());
        config.connect.backoff.max = Some(Duration::from_millis(500).into());
        config.connect.backoff.timeout = Some(Duration::from_secs(60).into());
        config.quic.ping_interval = Some(quiet::KEEP_ALIVE.into());
        config.init().unwrap()
    }

    fn member_with(me: &str, targets: Vec<Target>, client: moq_tokio::Client) -> Member {
        member_as(me, targets, client, Arc::new(PeerStats::default()))
    }

    /// A member whose own entry is `local`, where moves of the call are
    /// switched on and made.
    fn member_as(me: &str, targets: Vec<Target>, client: moq_tokio::Client, local: Arc<PeerStats>) -> Member {
        member_from(me, targets, client, local, crate::net::testing::relaying())
    }

    /// The same, publishing from `outbound`, where something else of ours
    /// may already be.
    fn member_from(
        me: &str,
        targets: Vec<Target>,
        client: moq_tokio::Client,
        local: Arc<PeerStats>,
        outbound: moq_net::origin::Producer,
    ) -> Member {
        member_sending(me, targets, client, local, outbound, 100)
    }

    /// The same, with frames of `bytes` each.
    fn member_sending(
        me: &str,
        targets: Vec<Target>,
        client: moq_tokio::Client,
        local: Arc<PeerStats>,
        outbound: moq_net::origin::Producer,
        bytes: usize,
    ) -> Member {
        let camera = outbound.route(camera_path(me), moq_net::origin::RouteOptions::hidden()).unwrap();
        let mut track = camera.broadcast().create_track("video", crate::net::testing::millis()).unwrap();
        camera.announce().unwrap();
        let writing = Abort(tokio::spawn(async move {
            for n in 0u64.. {
                let frame = moq_net::frame::Frame::new(moq_net::Timestamp::from_millis(n * 20).unwrap(), vec![0u8; bytes]);
                if track.write_frame(frame).is_err() {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }));
        let mut member = joined(me, targets, client, local, outbound);
        member._camera = Some(camera);
        member._writing = Some(writing);
        member
    }

    /// A member joined through the set with nothing of its own published
    /// yet: what it offers is whatever `outbound` comes to hold.
    fn joined(
        me: &str,
        targets: Vec<Target>,
        client: moq_tokio::Client,
        local: Arc<PeerStats>,
        outbound: moq_net::origin::Producer,
    ) -> Member {
        joined_asking(me, targets, client, local, outbound, Arc::new(Keyframes::default()))
    }

    /// The same, asking for a keyframe through `keyframe` when our media
    /// moves, as the call does of its encode thread.
    fn joined_asking(
        me: &str,
        targets: Vec<Target>,
        client: moq_tokio::Client,
        local: Arc<PeerStats>,
        outbound: moq_net::origin::Producer,
        keyframe: Arc<Keyframes>,
    ) -> Member {
        let inbound = crate::net::testing::relaying();
        let ways: Arc<super::super::super::arrival::Ways> = Arc::default();
        let (status, statuses) = futures_channel::mpsc::unbounded();
        let (learn, learned) = futures_channel::mpsc::unbounded();
        let (backups, watched) = tokio::sync::watch::channel(backup::Handed::default());
        let reached: Arc<std::sync::Mutex<Vec<String>>> = Arc::default();
        let told = reached.clone();
        let peer = join(Join {
            client,
            me: me.to_string(),
            targets,
            outbound,
            inbound: inbound.clone(),
            ways: ways.clone(),
            hosting: false,
            estimate: moq_net::bandwidth::Producer::new(),
            guests: None,
            heard: None,
            metrics: Arc::new(Metrics::default()),
            local,
            status,
            keyframe,
            room: "room team".to_string(),
            bounce: None,
            learned,
            dials_below: false,
            backups: watched,
            reached: Box::new(move |tag| told.lock().unwrap().push(tag.to_string())),
        });
        let (end, ended) = tokio::sync::oneshot::channel();
        let joined = Abort(tokio::spawn(async move {
            let _ = end.send(peer.closed.await);
        }));
        Member {
            inbound,
            ways,
            statuses,
            ended,
            _camera: None,
            _writing: None,
            _joined: joined,
            learn,
            backups,
            reached,
        }
    }

    fn relay_at(url: url::Url) -> Target {
        Target { way: Way::Main, url }
    }

    fn host_at(c: char, url: url::Url) -> Target {
        Target { way: Way::Host(id(c)), url }
    }

    /// Waits for `path` to be announced (`active`) or retracted at `origin`.
    async fn becomes(origin: &moq_net::origin::Producer, path: &str, active: bool) {
        let mut announced = origin.consume().announced();
        tokio::time::timeout(WITHIN, async {
            while let Some(update) = announced.next().await {
                if crate::net::testing::says(&update, path, active) {
                    return;
                }
            }
        })
        .await
        .unwrap_or_else(|_| panic!("{path} never became {}", if active { "announced" } else { "retracted" }));
    }

    /// Whether `path` is announced at `origin` within `wait`.
    async fn heard_within(origin: &moq_net::origin::Producer, path: &str, wait: Duration) -> bool {
        let mut announced = origin.consume().announced();
        tokio::time::timeout(wait, async {
            while let Some(update) = announced.next().await {
                if crate::net::testing::says(&update, path, true) {
                    return;
                }
            }
            std::future::pending::<()>().await;
        })
        .await
        .is_ok()
    }

    /// The route `origin` serves `path` by, if it has one within a moment:
    /// the first a fresh cursor replays for it.
    async fn route_within(origin: &moq_net::origin::Producer, path: &str) -> Option<moq_net::origin::RouteInfo> {
        let mut routes = origin.consume().routes();
        tokio::time::timeout(Duration::from_millis(200), async {
            while let Some(event) = routes.next().await {
                let gone = matches!(event.kind, moq_net::origin::RouteKind::End | moq_net::origin::RouteKind::Offline);
                if event.announce.prefix.as_str() == path && !gone {
                    return Some(event.announce.route);
                }
            }
            None
        })
        .await
        .ok()
        .flatten()
    }

    /// Which of `member`'s sessions its best route to `path` came in on, as
    /// the attendance loop reads it: the id the session gave its peer, kept
    /// as a way into the room, or none at all (`Entry::Here`).
    async fn came_in(member: &Member, path: &str) -> Option<super::super::super::arrival::Entry> {
        let route = route_within(&member.inbound, path).await?;
        super::super::super::arrival::Entry::of(route.peer_node().map(|node| node.get()), &member.ways)
    }

    /// Waits until `member` reads `who`'s camera as `wanted`, `who` saying
    /// `said` about where its media goes.
    async fn arrives(member: &Member, who: &str, said: Option<&super::super::super::arrival::Sending>, wanted: super::super::super::arrival::Arrival) {
        use super::super::super::arrival::{Known, read};
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut last = None;
        loop {
            last = came_in(member, &camera_path(who)).await.map(|entry| read(&entry, &Known { who, said, far: None })).or(last);
            if last.as_ref() == Some(&wanted) {
                return;
            }
            assert!(Instant::now() < deadline, "{who} never arrived {wanted:?}; last {last:?}");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    /// The next status that names the ways in.
    async fn next_via(member: &mut Member) -> Via {
        tokio::time::timeout(WITHIN, async {
            loop {
                if let Some(RemoteStatus::InRoom { via: Some(via), .. }) = member.statuses.next().await {
                    return via;
                }
            }
        })
        .await
        .expect("a status saying where we are")
    }

    /// A relay down as the join starts, with nothing else to join through,
    /// is joined once it comes up. moq-tokio's first dial keeps trying for
    /// its own connect timeout (observed: 30 s against a refused local port,
    /// `moqt` and `http` alike), so this holds without our redials too.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_relay_down_at_join_that_comes_up_soon_is_joined() {
        let down = Reserved::new();
        let mut m = member("m", vec![relay_at(down.url())]);
        tokio::time::sleep(Duration::from_secs(2)).await;
        assert!(m.ended.try_recv().is_err(), "the join ended with its first dial");
        let relay = Meeting::on(down.release(), crate::net::testing::relaying()).await;
        becomes(&relay.origin, &camera_path("m"), true).await;
        assert!(m.ended.try_recv().is_err(), "the join ended");
    }

    /// A first dial that fails at once (here an address nothing can be sent
    /// to), with nothing else to join through, is dialled again on the
    /// backoff rather than ending the join, until the budget.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_first_dial_that_fails_at_once_does_not_end_the_join() {
        let mut m = member("m", vec![relay_at("moqt://127.0.0.1:0/team".parse().unwrap())]);
        // Past the first dial and two redials (1 s, then 2 s later).
        tokio::time::sleep(Duration::from_millis(3500)).await;
        assert!(m.ended.try_recv().is_err(), "the join ended with a first dial");
    }

    /// A backup at an address that answers nothing at all (no refusal
    /// either, as a machine that is off or a firewall that drops): the join
    /// goes on through the main relay from the start, says the relay and no
    /// backup, shows the backup as dialling and then retrying, never ends
    /// because of it, and tries it again after each rest, not in a loop.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_backup_that_answers_nothing_neither_holds_up_nor_ends_the_join_and_is_tried_on_its_rest() {
        let relay = Meeting::start().await;
        let silent = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let port = silent.local_addr().unwrap().port();
        // Each attempt is a QUIC connection of its own: count the distinct
        // connection ids its Initial packets carry. Retransmits repeat one.
        let attempts = Arc::new(std::sync::Mutex::new(std::collections::HashSet::<Vec<u8>>::new()));
        let counted = attempts.clone();
        let _listening = Abort(tokio::spawn(async move {
            let mut packet = [0u8; 2048];
            while let Ok((len, _)) = silent.recv_from(&mut packet).await {
                let long_initial = len > 6 && packet[0] & 0xb0 == 0x80;
                let id_len = usize::from(packet[5]);
                if long_initial && 6 + id_len <= len {
                    counted.lock().unwrap().insert(packet[6..6 + id_len].to_vec());
                }
            }
        }));
        let backup: url::Url = format!("moqt://127.0.0.1:{port}/team").parse().unwrap();
        let mut config = moq_tokio::client::Config::default();
        crypto();
        config.connect.bind = Some(LOOPBACK);
        config.connect.tls.insecure = Some(true);
        config.connect.backoff.timeout = Some(GIVE_UP.into());
        config.connect.timeout = Some(Duration::from_secs(2).into());
        config.quic.ping_interval = Some(quiet::KEEP_ALIVE.into());
        let local = Arc::new(PeerStats::default());
        let started = Instant::now();
        let mut m = member_as("m", vec![relay_at(relay.url()), backup_at(backup.clone())], config.init().unwrap(), local.clone());
        becomes(&relay.origin, &camera_path("m"), true).await;
        assert!(started.elapsed() < Duration::from_secs(2), "the dead backup held the join up: {:?}", started.elapsed());
        assert_eq!(next_via(&mut m).await, Via { relay: true, backups: 0, hosts: 0, hosting: false });
        let tag = backup::tag(&backup::identity(&backup));
        assert_eq!(local.backup_reach().get(&tag), Some(&backup::Reach::Dialling));
        // Past its first dial's deadline: resting until it is tried again.
        tokio::time::sleep(Duration::from_secs(3)).await;
        assert_eq!(local.backup_reach().get(&tag), Some(&backup::Reach::Retrying));
        // Past one rest and the next dial.
        tokio::time::sleep(REST + Duration::from_secs(1)).await;
        assert!(m.ended.try_recv().is_err(), "the join ended");
        assert!(heard_within(&relay.origin, &camera_path("m"), Duration::from_millis(200)).await);
        let tried = attempts.lock().unwrap().len();
        assert_eq!(tried, 2, "dialled {tried} times in {:?}", started.elapsed());
    }

    /// A backup that gave up and rests, and then the main relay drops too,
    /// still being redialled: the backup is dialled again when its rest is
    /// over, though nothing is up, and the call goes on there. It used to
    /// rest until something came up, which with the main relay gone was
    /// never.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_resting_backup_is_dialled_again_while_nothing_else_is_up() {
        let relay = Meeting::start().await;
        let reserved = Reserved::new();
        let backup: url::Url = at(reserved.port());
        crypto();
        let mut config = moq_tokio::client::Config::default();
        config.connect.bind = Some(LOOPBACK);
        config.connect.tls.insecure = Some(true);
        config.connect.backoff.initial = Some(Duration::from_millis(200).into());
        config.connect.backoff.max = Some(Duration::from_millis(500).into());
        config.connect.backoff.timeout = Some(Duration::from_secs(60).into());
        config.connect.timeout = Some(Duration::from_secs(2).into());
        config.quic.ping_interval = Some(quiet::KEEP_ALIVE.into());
        let local = Arc::new(PeerStats::default());
        let m = member_as("m", vec![relay_at(relay.url()), backup_at(backup.clone())], config.init().unwrap(), local.clone());
        becomes(&relay.origin, &camera_path("m"), true).await;
        let tag = backup::tag(&backup::identity(&backup));
        until("the backup never rested", || local.backup_reach().get(&tag) == Some(&backup::Reach::Retrying)).await;
        let far = Meeting::on(reserved.release(), crate::net::testing::relaying()).await;
        relay.stop().await;
        // Its rest, and a moment for the dial.
        let found = heard_within(&far.origin, &camera_path("m"), REST + Duration::from_secs(5)).await;
        assert!(found, "the resting backup was never dialled again");
        drop(m);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_relay_that_is_down_at_join_does_not_hold_up_a_host() {
        let host = Meeting::start().await;
        let down = Reserved::new();
        let started = Instant::now();
        let mut m = member("m", vec![relay_at(down.url()), host_at('a', host.url())]);
        becomes(&host.origin, &camera_path("m"), true).await;
        assert_eq!(next_via(&mut m).await, Via { relay: false, backups: 0, hosts: 1, hosting: false });
        // The relay's moment to answer first, and no more: its own retries
        // would take the whole budget.
        assert!(started.elapsed() < Duration::from_secs(4), "it waited on the relay: {:?}", started.elapsed());
        // The relay gives up, and the call goes on through the host.
        tokio::time::sleep((started + GIVE_UP + Duration::from_secs(1)).saturating_duration_since(Instant::now())).await;
        assert!(m.ended.try_recv().is_err(), "the join ended with a host still up");
        assert!(heard_within(&host.origin, &camera_path("m"), Duration::from_millis(200)).await);
    }

    /// The relay dies: our spare on the host is re-priced to carry, and a
    /// viewer holding both keeps the path listed throughout, its route moved
    /// to the host in place.
    #[tokio::test(flavor = "multi_thread")]
    async fn when_the_relay_dies_our_media_moves_to_the_host_and_a_viewer_on_both_keeps_it() {
        let relay = Meeting::start().await;
        let host = Meeting::start().await;
        let _m = member("m", vec![relay_at(relay.url()), host_at('a', host.url())]);
        let viewer = member("v", vec![relay_at(relay.url()), host_at('a', host.url())]);
        becomes(&relay.origin, &camera_path("m"), true).await;
        becomes(&host.origin, &camera_path("m"), true).await;
        routed(&viewer.inbound, &camera_path("m"), Through::Relay, "the viewer never had m through the relay").await;
        let (_watching, retracted) = retractions(&viewer.inbound, &camera_path("m"));

        let died = Instant::now();
        relay.stop().await;
        routed(&host.origin, &camera_path("m"), Through::Host, "m's spare on the host never carried").await;
        let moved = died.elapsed();
        routed(&viewer.inbound, &camera_path("m"), Through::Host, "the viewer never had m through the host").await;
        let back = died.elapsed();
        assert_eq!(count(&retracted), 0, "the viewer lost m's path");
        assert!(moved < Duration::from_secs(2), "the offer took {moved:?} to move");
        assert!(back < Duration::from_secs(5), "the viewer took {back:?} to have m through the host");
    }

    /// With the spare on, the host hears us too, but at the spare's price,
    /// and the relay hears us free: the carrier and the spare, told apart by
    /// what they cost.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_spare_is_offered_on_the_host_at_its_price_and_the_carrier_free() {
        let relay = Meeting::start().await;
        let host = Meeting::start().await;
        let _m = member("m", vec![relay_at(relay.url()), host_at('a', host.url())]);
        becomes(&relay.origin, &camera_path("m"), true).await;
        becomes(&host.origin, &camera_path("m"), true).await;
        let carried = route_within(&relay.origin, &camera_path("m")).await.expect("m on the relay");
        let spare = route_within(&host.origin, &camera_path("m")).await.expect("m on the host");
        assert!(carried.cost().value() < price::HOST_LINK, "{carried:?}");
        assert!(spare.cost().value() >= price::SPARE + price::HOST_LINK, "{spare:?}");
    }

    /// A refused session is dropped rather than redialled for the whole
    /// budget; when every way in refuses, the join ends saying so.
    #[tokio::test(flavor = "multi_thread")]
    async fn when_every_way_in_turns_us_away_the_join_ends_at_once_saying_so() {
        crypto();
        let shared = crate::net::testing::relaying();
        let mut config = moq_tokio::server::Config::default();
        config.listen.bind = Some(moq_tokio::listen::Bind::Addr(([127, 0, 0, 1], 0).into()));
        config.listen.tls.generate = vec!["localhost".to_string()];
        config.publisher = Some(shared.consume());
        config.subscriber = Some(shared);
        let server = config.init().unwrap().bind().await.unwrap();
        let port = server.local_addr().unwrap().port();
        let hosting = door::Hosting::open("team".to_string()).unwrap();
        let estimates = adapt::Estimates::new(moq_net::bandwidth::Producer::new());
        let (_accepting, _) = accept(server, Some(hosting), Some(estimates), Arc::new(Metrics::default()), None, None);
        // No door: what a member holding an old one presents, as far as the
        // host can tell.
        let started = Instant::now();
        let m = member("m", vec![relay_at(at(port)), host_at('a', at(port))]);
        let ended = tokio::time::timeout(WITHIN, m.ended).await.expect("ended in time").expect("an ending");
        assert_eq!(ended, TURNED_AWAY, "{ended}");
        assert!(started.elapsed() < Duration::from_secs(4), "{:?}", started.elapsed());
    }

    /// A host the call was moved to, reached over our peer-to-peer endpoint
    /// (on loopback, no rendezvous), carries our media: its link is priced
    /// as the chosen host's (`price`), the cheapest moq-lite-07 accepts, and
    /// our camera reaches it straight, below any host's price.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_host_the_call_moved_to_is_dialled_peer_to_peer_and_carries_us() {
        use super::super::super::p2p::{P2p, Setup};
        const DOOR: &str = "00112233445566778899aabbccddeeff";
        crypto();
        let bind = |port: u16| {
            P2p::bind(Setup {
                key: vdr_p2p::Key::Throwaway,
                rendezvous: vdr_p2p::Rendezvous::Local,
                listen: true,
                bind: Some(std::net::SocketAddr::from(([127, 0, 0, 1], port))),
            })
        };
        let relay = Meeting::start().await;
        let host = bind(15531).await.unwrap();
        let shared = crate::net::testing::relaying();
        let (_accepting, _) = super::super::serve(super::super::Serve {
            p2p: &host,
            publisher: shared.consume(),
            subscriber: shared.clone(),
            door: Some(door::Hosting::with_door("team".into(), DOOR.into())),
            estimates: None,
            metrics: Arc::new(Metrics::default()),
            forwarded: None,
            heard: None,
        })
        .await
        .unwrap();
        let ours = bind(15532).await.unwrap();
        for at in host.addrs() {
            ours.hint(host.id(), at);
        }
        let host_id = host.id().to_string();
        let local = Arc::new(PeerStats::default());
        local.set_move_calls(true);
        local.move_call(Some(host_id.clone()), "m");
        assert_eq!(local.call_host().as_deref(), Some(host_id.as_str()));
        let to_host = target(&relay.url(), &door::Known { id: host_id, door: DOOR.into() }).expect("a door");
        let mut config = moq_tokio::client::Config::default();
        config.connect.bind = Some(LOOPBACK);
        config.connect.tls.insecure = Some(true);
        config.connect.backoff.timeout = Some(GIVE_UP.into());
        config.quic.ping_interval = Some(quiet::KEEP_ALIVE.into());
        let client = ours.client(&config).unwrap();
        let _m = member_as("m", vec![relay_at(relay.url()), to_host], client, local);
        becomes(&shared, &camera_path("m"), true).await;
        // First as the spare, while the relay carries; then, once the host's
        // session has held for `HOLD`, as the carrier at the chosen price.
        let started = Instant::now();
        let mut seen = None;
        while started.elapsed() < HOLD + WITHIN {
            seen = route_within(&shared, &camera_path("m")).await;
            if seen.as_ref().is_some_and(|route| route.cost().value() < price::HOST_LINK) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        panic!("m never carried by the host: {seen:?}");
    }

    /// A hosting member's own camera, as a member dialling both the relay
    /// and that host sees it: through the relay, because the host link is
    /// priced. Unpriced, it would be one hop away directly and pulled from
    /// the host by every member.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_hosts_own_camera_is_reached_through_the_relay_not_straight_from_the_host() {
        let relay = Meeting::start().await;
        // The host: one origin for its camera, its session to the relay, and
        // its guests.
        let shared = crate::net::testing::relaying();
        let camera_route = shared.route(camera_path("h"), moq_net::origin::RouteOptions::hidden()).unwrap();
        let camera = camera_route.broadcast().clone();
        camera_route.announce().unwrap();
        let _to_relay = client()
            .with_publisher(shared.consume())
            .with_subscriber(shared.clone())
            .connect(relay.url());
        let host = Meeting::sharing(shared).await;
        becomes(&relay.origin, &camera_path("h"), true).await;

        let m = member("m", vec![relay_at(relay.url()), host_at('h', host.url())]);
        becomes(&m.inbound, &camera_path("h"), true).await;
        // Both routes have time to arrive and be ranked.
        tokio::time::sleep(Duration::from_millis(800)).await;
        routed(&m.inbound, &camera_path("h"), Through::Relay, "m reaches the host's camera straight from it").await;
        drop(camera);
    }

    /// Deliberate: a member carried on the main relay, with its spare on a
    /// backup, reaches a viewer who holds only the backup through a host
    /// bridging the two, not through its own spare. The route the viewer
    /// reads costs a few links, nowhere near a spare's price, so the spare
    /// stays a spare while the carrier lives (`price`'s module doc says why).
    #[tokio::test(flavor = "multi_thread")]
    async fn a_host_bridging_two_relays_carries_a_member_to_the_far_one_and_its_spare_stays_unused() {
        let main = Meeting::start().await;
        let far = Meeting::start().await;
        let _m = member("m", vec![relay_at(main.url()), backup_at(far.url())]);
        becomes(&main.origin, &camera_path("m"), true).await;
        // The spare is on the far relay before anything bridges.
        let spare = route_within(&far.origin, &camera_path("m")).await;
        assert!(spare.as_ref().is_some_and(|route| route.cost().value() >= price::SPARE), "{spare:?}");
        let _bridge = bridge(&[main.port, far.port]);
        let v = member("v", vec![relay_at(far.url())]);
        let deadline = Instant::now() + WITHIN;
        let mut seen = None;
        while Instant::now() < deadline {
            seen = route_within(&v.inbound, &camera_path("m")).await.or(seen);
            if seen.as_ref().is_some_and(|route| route.available() && route.cost().value() < price::HOST_LINK) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert!(seen.as_ref().is_some_and(|route| route.cost().value() < price::HOST_LINK), "never through the bridge: {seen:?}");
        // And it stays there.
        tokio::time::sleep(Duration::from_secs(1)).await;
        let later = route_within(&v.inbound, &camera_path("m")).await;
        assert!(later.as_ref().is_some_and(|route| route.cost().value() < price::HOST_LINK), "{later:?}");
    }

    /// The direction that went wrong: a host serving a member while the relay
    /// is down, the relay coming back, and the member moving its offer up to
    /// it. The member's offer leaves the host's session while the host is
    /// also on the relay, and the host must keep it through the relay rather
    /// than lose it. Then the relay dies again, and the host gets the member
    /// back directly.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_host_keeps_a_member_who_moves_up_to_the_relay_and_back() {
        let reserved = Reserved::new();
        let port = reserved.port();
        // The host: one origin for its session to the relay and its guests.
        let shared = crate::net::testing::relaying();
        let _reading = reading_the_room(&shared);
        let host = Meeting::sharing(shared.clone()).await;
        let _to_relay = patient_client()
            .with_publisher(shared.consume())
            .with_subscriber(shared.clone())
            .connect(at(port));
        let _m = member_with("m", vec![relay_at(at(port)), host_at('h', host.url())], patient_client());
        routed(&shared, &camera_path("m"), Through::Host, "m never carried on the host").await;

        let relay = Meeting::on(reserved.release(), crate::net::testing::relaying()).await;
        // Moved once the relay has m straight from m as its carrier: one link,
        // where through the host it is a host's link more, and the spare far
        // more again.
        routed(&relay.origin, &camera_path("m"), Through::Relay, "m never moved up to the relay").await;
        // Past the overlap, when the old offer leaves the host's session. A
        // host that lost m then has no route to it at all.
        tokio::time::sleep(MOVE_OVERLAP + Duration::from_secs(1)).await;
        routed(&shared, &camera_path("m"), Through::Relay, "the host lost m when m moved to the relay").await;

        relay.stop().await;
        routed(&shared, &camera_path("m"), Through::Host, "the host never had m back directly").await;
    }

    /// Our own entry with moves of the call switched on.
    fn following() -> Arc<PeerStats> {
        let local = Arc::new(PeerStats::default());
        local.set_move_calls(true);
        local
    }

    /// Which way a route comes, told by its price alone: a route no longer
    /// names its hops. Through relays every link costs one, so a route
    /// through the relay is the carrier's few; through a host the member's
    /// link into it alone is [`price::HOST_LINK`]; a spare costs [`price::SPARE`]
    /// more. A link to the host the call was moved to is priced like a
    /// relay's, so this cannot tell that host from the relay.
    #[derive(Clone, Copy, Debug)]
    enum Through {
        Relay,
        Host,
    }

    impl Through {
        fn is(self, route: &moq_net::origin::RouteInfo) -> bool {
            let cost = route.cost().value();
            route.available()
                && match self {
                    Through::Relay => cost < price::HOST_LINK,
                    Through::Host => (price::HOST_LINK..price::SPARE).contains(&cost),
                }
        }
    }

    /// Waits until `origin`'s best route to `path` comes `through`.
    async fn routed(origin: &moq_net::origin::Producer, path: &str, through: Through, what: &str) {
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut last = None;
        loop {
            last = route_within(origin, path).await.or(last);
            if last.as_ref().is_some_and(|route| through.is(route)) {
                return;
            }
            assert!(Instant::now() < deadline, "{what}: {last:?}");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    /// Waits until `member`'s best route to `path` came in on its session
    /// that is `way`.
    async fn routed_through(member: &Member, path: &str, way: Way, what: &str) {
        let deadline = Instant::now() + Duration::from_secs(10);
        let wanted = Some(super::super::super::arrival::Entry::Session(way));
        loop {
            if came_in(member, path).await == wanted {
                return;
            }
            assert!(Instant::now() < deadline, "{what}");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    /// Reads every path announced at `origin` for as long as it is held, as
    /// a host's attendance loop does: what makes its sessions to a relay
    /// ask for the whole room (`discovery.rs` in moq-net: a client session
    /// on a local link asks only for what its origin's readers want).
    fn reading_the_room(origin: &moq_net::origin::Producer) -> Abort {
        let mut announced = origin.consume().announced();
        Abort(tokio::spawn(async move { while announced.next().await.is_some() {} }))
    }

    /// A host bridging to the relay, with a member and a viewer dialling
    /// both. Moving the call to the host moves the media too: the viewer
    /// gets the member, and the host's own camera, through the host rather
    /// than through the relay, which every route the host bridges would
    /// otherwise still prefer. And back again.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_call_moved_to_a_host_goes_through_it_and_back() {
        let relay = Meeting::start().await;
        let shared = crate::net::testing::relaying();
        let camera_route = shared.route(camera_path("h"), moq_net::origin::RouteOptions::hidden()).unwrap();
        let camera = camera_route.broadcast().clone();
        camera_route.announce().unwrap();
        let _to_relay = client()
            .with_publisher(shared.consume())
            .with_subscriber(shared.clone())
            .connect(relay.url());
        let host = Meeting::sharing(shared).await;
        let (through_relay, through_host) = (Way::Main, Way::Host(id('h')));

        let (on_m, on_v) = (following(), following());
        let _m = member_as("m", vec![relay_at(relay.url()), host_at('h', host.url())], client(), on_m.clone());
        let v = member_as("v", vec![relay_at(relay.url()), host_at('h', host.url())], client(), on_v.clone());
        routed_through(&v, &camera_path("m"), through_relay.clone(), "m never arrived through the relay").await;
        routed_through(&v, &camera_path("h"), through_relay.clone(), "h never arrived through the relay").await;

        on_m.move_call(Some(id('h')), "m");
        on_v.move_call(Some(id('h')), "v");
        routed_through(&v, &camera_path("m"), through_host.clone(), "m never came through the host").await;
        routed_through(&v, &camera_path("h"), through_host, "h's own camera never came straight from it").await;

        on_m.move_call(None, "m");
        on_v.move_call(None, "v");
        routed_through(&v, &camera_path("m"), through_relay.clone(), "m never went back to the relay").await;
        routed_through(&v, &camera_path("h"), through_relay, "h never went back to the relay").await;
        drop(camera);
    }

    /// A member as a call wires one, for what travels in presence: a camera,
    /// a control broadcast the call's own announcer keeps saying, and the
    /// call's own reader of everyone else in the room, all on `local`.
    struct Talker {
        member: Member,
        local: Arc<PeerStats>,
        _control: moq_net::origin::Route,
        _announcing: Abort,
        _attending: Abort,
    }

    fn talker(me: &str, targets: Vec<Target>, local: Arc<PeerStats>) -> Talker {
        talker_with(me, targets, client(), local)
    }

    fn talker_with(me: &str, targets: Vec<Target>, client: moq_tokio::Client, local: Arc<PeerStats>) -> Talker {
        let outbound = crate::net::testing::relaying();
        let (control, announcing) = saying(me, &outbound, &local);
        let member = member_from(me, targets, client, local.clone(), outbound);
        let attending = attending_with(me, &member.inbound, &member.ways, &local, None);
        Talker {
            member,
            local,
            _control: control,
            _announcing: announcing,
            _attending: attending,
        }
    }

    /// Our control broadcast on `outbound`, kept said by the call's own
    /// announcer from `local`.
    fn saying(me: &str, outbound: &moq_net::origin::Producer, local: &Arc<PeerStats>) -> (moq_net::origin::Route, Abort) {
        use super::super::{Presence, Said, announce, control_path, say, PRESENCE};
        let control = outbound.route(control_path(me), moq_net::origin::RouteOptions::hidden()).unwrap();
        let track = control.broadcast().create_track(PRESENCE, None).unwrap();
        let presence = Arc::new(std::sync::Mutex::new(Said::new(track)));
        say(&presence, Presence::here(local));
        control.announce().unwrap();
        (control, Abort(tokio::spawn(announce(presence, local.clone()))))
    }

    /// The call's own reader of everyone announced at `inbound`.
    fn attending(me: &str, inbound: &moq_net::origin::Producer, local: &Arc<PeerStats>) -> Abort {
        attending_with(me, inbound, &Arc::default(), local, None)
    }

    /// The same, telling `news` of the hosts it hears.
    fn attending_with(
        me: &str,
        inbound: &moq_net::origin::Producer,
        ways: &Arc<super::super::super::arrival::Ways>,
        local: &Arc<PeerStats>,
        news: Option<super::super::RoomNews>,
    ) -> Abort {
        use super::super::{Reports, Routing, attend};
        let reports = Reports {
            status: futures_channel::mpsc::unbounded().0,
            participants: futures_channel::mpsc::unbounded().0,
            hangup: futures_channel::mpsc::unbounded().0,
            metrics: Arc::new(Metrics::default()),
            in_room: true,
            rooms: super::super::super::audio::Rooms {
                local: local.clone(),
                controls: Arc::default(),
            },
            news,
            routing: Routing {
                ways: ways.clone(),
                far: None,
            },
        };
        Abort(tokio::spawn(attend(inbound.consume(), me.to_string(), reports, None)))
    }

    /// Waits until `local` follows the call to `to` as chosen by `by`.
    async fn follows(local: &PeerStats, to: Option<char>, by: char, what: &str) {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let on = local.followed_move();
            if on.as_ref().is_some_and(|on| on.to == to.map(id) && on.by == id(by)) {
                return;
            }
            assert!(Instant::now() < deadline, "{what}; following {on:?}");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    /// Past the overlap a move keeps its old sessions for, so the next move
    /// starts from routes that have finished changing, as a person's does.
    async fn settle() {
        tokio::time::sleep(MOVE_OVERLAP + Duration::from_millis(500)).await;
    }

    /// A host bridging to a relay, as in a real room: one origin for its
    /// session to the relay and its guests, read whole as a host's
    /// attendance loop reads it.
    struct Bridged {
        relay: Meeting,
        host: Meeting,
        _to_relay: moq_tokio::Connecting,
        _reading: Abort,
    }

    async fn bridged() -> Bridged {
        bridged_to(Meeting::start().await).await
    }

    /// The same, to a given relay.
    async fn bridged_to(relay: Meeting) -> Bridged {
        let shared = crate::net::testing::relaying();
        let reading = reading_the_room(&shared);
        let to_relay = client()
            .with_publisher(shared.consume())
            .with_subscriber(shared.clone())
            .connect(relay.url());
        let host = Meeting::sharing(shared).await;
        Bridged {
            relay,
            host,
            _to_relay: to_relay,
            _reading: reading,
        }
    }

    impl Bridged {
        fn targets(&self) -> Vec<Target> {
            vec![relay_at(self.relay.url()), host_at('c', self.host.url())]
        }
    }

    /// The whole path of a move, as the app runs it: one member's choice
    /// goes out in its presence, through whichever way its media goes, and
    /// another member's reader takes it in. Back and forth, because every
    /// move changes the way the chooser's presence arrives by.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_move_said_by_one_member_is_followed_by_another_every_time() {
        let room = bridged().await;
        let b = talker(&id('b'), room.targets(), following());
        let a = talker(&id('a'), room.targets(), following());
        becomes(&a.member.inbound, &super::super::control_path(&id('b')), true).await;
        // Past the first documents, so what follows is a change heard.
        tokio::time::sleep(Duration::from_secs(1)).await;
        for round in 0..3 {
            b.local.move_call(Some(id('c')), &id('b'));
            follows(&a.local, Some('c'), 'b', &format!("a never followed b to the host, round {round}")).await;
            settle().await;
            b.local.move_call(None, &id('b'));
            follows(&a.local, None, 'b', &format!("a never followed b back to the relay, round {round}")).await;
            settle().await;
        }
    }

    /// The host itself on the call, as a hosting member is: one origin for
    /// its own broadcasts, its session to the relay and its guests, read by
    /// the call's own reader. Every move redials a member's session to it,
    /// and what the host read through the old one has to carry on.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_hosting_member_follows_every_move_said_by_a_guest() {
        let relay = Meeting::start().await;
        let shared = crate::net::testing::relaying();
        let on_h = following();
        let (_control, _announcing) = saying(&id('c'), &shared, &on_h);
        let _attending = attending(&id('c'), &shared, &on_h);
        let _to_relay = client()
            .with_publisher(shared.consume())
            .with_subscriber(shared.clone())
            .connect(relay.url());
        let host = Meeting::sharing(shared.clone()).await;
        let targets = || vec![relay_at(relay.url()), host_at('c', host.url())];
        let b = talker(&id('b'), targets(), following());
        routed(&shared, &super::super::control_path(&id('b')), Through::Relay, "the host never heard b through the relay").await;
        tokio::time::sleep(Duration::from_secs(1)).await;
        for round in 0..3 {
            b.local.move_call(Some(id('c')), &id('b'));
            follows(&on_h, Some('c'), 'b', &format!("the host never followed b to itself, round {round}")).await;
            settle().await;
            b.local.move_call(None, &id('b'));
            follows(&on_h, None, 'b', &format!("the host never followed b back to the relay, round {round}")).await;
            settle().await;
        }
    }

    /// A choice outlives whoever made it: every follower repeats it, so
    /// someone joining after the chooser has gone still hears it.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_late_joiner_hears_the_move_after_its_chooser_has_left() {
        let room = bridged().await;
        let b = talker(&id('b'), room.targets(), following());
        let a = talker(&id('a'), room.targets(), following());
        b.local.move_call(Some(id('c')), &id('b'));
        follows(&a.local, Some('c'), 'b', "a never followed b").await;
        drop(b);
        let d = talker(&id('d'), room.targets(), following());
        follows(&d.local, Some('c'), 'b', "a late joiner never heard the move from those still here").await;
    }

    /// A presence read that fails while its path is still announced is
    /// asked for again: the announcement does not change, so nothing else
    /// would ever start a new reader, and what they say next is still heard.
    /// The failure here is their track aborting under a broadcast that stays;
    /// in a call it is a route going away under the read.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_presence_read_that_fails_while_still_announced_is_asked_for_again() {
        use super::super::{Asked, Presence, control_path, listen, presence_config, PRESENCE};
        let origin = crate::net::testing::relaying();
        let control_route = origin.route(control_path(&id('b')), moq_net::origin::RouteOptions::hidden()).unwrap();
        let control = control_route.broadcast().clone();
        let mut first = moq_json::snapshot::Producer::new(control.create_track(PRESENCE, None).unwrap(), presence_config());
        first.update(&Presence::default(), moq_net::Timestamp::unscaled(0)).unwrap();
        control_route.announce().unwrap();

        let local = following();
        let asked = Asked {
            me: id('a'),
            rooms: super::super::super::audio::Rooms {
                local: local.clone(),
                controls: Arc::default(),
            },
            seen: Arc::default(),
        };
        let broadcast = origin.consume().request(control_path(&id('b')).as_str(), None).await.unwrap();
        let (saying, _said) = futures_channel::mpsc::unbounded();
        let _reading = Abort(tokio::spawn(listen(
            origin.consume(),
            broadcast,
            id('b'),
            saying,
            Arc::new(PeerStats::default()),
            asked,
            None,
        )));
        tokio::time::sleep(Duration::from_millis(300)).await;

        // Dropped unfinished while read, which ends the track with
        // `Error::Dropped` for its readers while the broadcast stays
        // announced: a track created upfront is never asked for again, only
        // one a request handler served is (read in moq-net 0.22.3's
        // `model/track.rs`, `Alive`'s drop and `drop_wanted`).
        drop(first);
        tokio::time::sleep(Duration::from_millis(100)).await;
        let chooser = following();
        chooser.move_call(Some(id('c')), &id('b'));
        let mut second = moq_json::snapshot::Producer::new(control.create_track(PRESENCE, None).unwrap(), presence_config());
        second.update(&Presence::here(&chooser), moq_net::Timestamp::unscaled(0)).unwrap();
        follows(&local, Some('c'), 'b', "the reader never asked for b's presence again").await;
    }

    /// The relay dying moves everyone's presence to the host, and a move
    /// said after that is still heard.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_move_is_heard_after_the_relay_dies() {
        let room = bridged().await;
        let b = talker(&id('b'), room.targets(), following());
        let a = talker(&id('a'), room.targets(), following());
        routed(&a.member.inbound, &super::super::control_path(&id('b')), Through::Relay, "a never heard b").await;
        room.relay.stop().await;
        routed(&a.member.inbound, &super::super::control_path(&id('b')), Through::Host, "b's presence never came through the host").await;
        b.local.move_call(Some(id('c')), &id('b'));
        follows(&a.local, Some('c'), 'b', "a never heard b move the call once the relay was gone").await;
    }

    /// Someone who cannot reach the host the call moved to stays in the
    /// usual order, offering on the relay, and the host bridges them to
    /// whoever reaches only the host.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_member_who_cannot_reach_the_chosen_host_is_bridged_in() {
        let relay = Meeting::start().await;
        let shared = crate::net::testing::relaying();
        let _reading = reading_the_room(&shared);
        let _to_relay = client()
            .with_publisher(shared.consume())
            .with_subscriber(shared.clone())
            .connect(relay.url());
        let host = Meeting::sharing(shared.clone()).await;

        let (on_m, on_v) = (following(), following());
        on_m.move_call(Some(id('h')), "m");
        on_v.move_call(Some(id('h')), "v");
        let (unreachable, down) = (Reserved::new(), Reserved::new());
        let dialled = Instant::now();
        let mut m = member_as("m", vec![relay_at(relay.url()), host_at('h', unreachable.url())], client(), on_m.clone());
        let v = member_as("v", vec![relay_at(down.url()), host_at('h', host.url())], client(), on_v);
        // v reaches the relay only through the host, and m straight.
        becomes(&relay.origin, &camera_path("v"), true).await;
        routed(&relay.origin, &camera_path("m"), Through::Relay, "m never carried on the relay").await;
        becomes(&v.inbound, &camera_path("m"), true).await;
        assert_eq!(on_m.sending(), Some(super::super::super::arrival::Sending::Relay));
        // Past the time a lost session takes to give up: m stays, and so
        // does v's way to it.
        tokio::time::sleep((dialled + GIVE_UP + Duration::from_secs(1)).saturating_duration_since(Instant::now())).await;
        assert!(m.ended.try_recv().is_err(), "m's join ended with the relay up");
        assert!(route_within(&v.inbound, &camera_path("m")).await.is_some(), "v lost m");
    }

    /// Arrival is read off the session a route came in on: m and v both on
    /// the relay and a host, m's media carried by the relay, reads "via
    /// relay"; m on the host alone reads "via that host"; the host's own
    /// camera, read on our session to it, "directly".
    #[tokio::test(flavor = "multi_thread")]
    async fn arrival_names_the_relay_or_the_host_a_route_came_in_on() {
        use super::super::super::arrival::{Arrival, Sending};
        let relay = Meeting::start().await;
        let shared = crate::net::testing::relaying();
        let _own = shared.route(camera_path(&id('a')), moq_net::origin::RouteOptions::default()).unwrap();
        let host = Meeting::sharing(shared).await;
        let both = || vec![relay_at(relay.url()), host_at('a', host.url())];
        let _m = member("m", both());
        let _k = member("k", vec![host_at('a', host.url())]);
        let v = member("v", both());
        arrives(&v, "m", Some(&Sending::Relay), Arrival::Relay { from: None }).await;
        arrives(&v, "k", Some(&Sending::Host(id('a'))), Arrival::Host { id: id('a'), from: None }).await;
        arrives(&v, &id('a'), Some(&Sending::Guests), Arrival::Direct).await;
        assert_eq!(v.ways.len(), 2, "one way in per session");
    }

    /// With the main relay down at join, the call forms on the backup, and
    /// a viewer reads m through the backup by its tag.
    #[tokio::test(flavor = "multi_thread")]
    async fn arrival_names_the_backup_a_route_came_in_on() {
        use super::super::super::arrival::Arrival;
        let down = Reserved::new();
        let b = Meeting::start().await;
        let targets = || vec![relay_at(down.url()), backup_at(b.url())];
        let _m = member("m", targets());
        let v = member("v", targets());
        let tag = backup::tag(&backup::identity(&b.url()));
        arrives(&v, "m", Some(&backup_sending(&b.url())), Arrival::Backup { tag, from: None }).await;
    }

    /// The route mark, read by the call's own attendance loop, follows m's
    /// media from one of our sessions to another in place: a viewer on the
    /// relay and a host has m through the relay, through the host once the
    /// relay dies, and through the relay again once it is back. The move is
    /// one route updated, never a new one, and m's tile is never made again.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_viewer_reads_m_through_the_host_while_the_relay_is_down_and_the_relay_after() {
        use super::super::super::arrival::Arrival;
        use moq_net::origin::RouteKind;
        let relay = Meeting::start().await;
        let port = relay.port;
        let host = Meeting::start().await;
        let targets = || vec![relay_at(at(port)), host_at('a', host.url())];
        let _m = talker_with("m", targets(), patient_client(), Arc::new(PeerStats::default()));
        let v = member_with("v", targets(), patient_client());
        let (_attending, tiles) = attending_tiles("v", &v);
        // Each change of session at m's camera, and how it was delivered,
        // drained as it comes, so nothing is coalesced away.
        let changes: Arc<std::sync::Mutex<Vec<RouteKind>>> = Arc::default();
        let _changes = {
            let mut routes = v.inbound.consume().routes();
            let changes = changes.clone();
            Abort(tokio::spawn(async move {
                let mut last = None;
                while let Some(event) = routes.next().await {
                    if event.announce.prefix.as_str() != camera_path("m") {
                        continue;
                    }
                    let node = event.announce.route.peer_node();
                    if last.is_some_and(|last| last != node) {
                        changes.lock().unwrap().push(event.kind);
                    }
                    last = Some(node);
                }
            }))
        };

        let shows = |wanted: Arrival, what: &'static str| {
            let tiles = tiles.clone();
            async move {
                until(what, || tiles.lock().unwrap().get("m").and_then(|(stats, _)| stats.arrival()) == Some(wanted.clone())).await;
            }
        };
        shows(Arrival::Relay { from: None }, "m never showed through the relay").await;
        relay.stop().await;
        shows(Arrival::Host { id: id('a'), from: None }, "m never showed through the host").await;
        let relay = relay_again(port).await;
        shows(Arrival::Relay { from: None }, "m never showed through the relay again").await;
        assert_eq!(tiles.lock().unwrap().get("m").map(|(_, joined)| *joined), Some(1), "m's tile was made again");

        // Every change of session at m's camera was in place.
        let kinds = changes.lock().unwrap().clone();
        eprintln!("m's camera changed session {} times: {kinds:?}", kinds.len());
        assert!(kinds.len() >= 2, "the session changed {} times", kinds.len());
        assert!(kinds.iter().all(|kind| *kind == RouteKind::Update), "{kinds:?}");
        drop(relay);
    }

    /// The same with a backup relay: when the main relay's session ends, m's
    /// route moves in place to the backup and the call's own reading says so
    /// within a couple of seconds, rather than going on saying the relay.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_viewer_reads_m_through_the_backup_soon_after_the_main_relay_ends() {
        use super::super::super::arrival::Arrival;
        let relay = Meeting::start().await;
        let backup = Meeting::start().await;
        let targets = || vec![relay_at(relay.url()), backup_at(backup.url())];
        let _m = talker_with("m", targets(), patient_client(), Arc::new(PeerStats::default()));
        let v = member_with("v", targets(), patient_client());
        let (_attending, tiles) = attending_tiles("v", &v);
        let reads = |wanted: &Arrival| tiles.lock().unwrap().get("m").and_then(|(stats, _)| stats.arrival()).as_ref() == Some(wanted);
        until("m never showed through the relay", || reads(&Arrival::Relay { from: None })).await;
        let stopped = Instant::now();
        relay.stop().await;
        let tag = backup::tag(&backup::identity(&backup.url()));
        until("m never showed through the backup", || reads(&Arrival::Backup { tag: tag.clone(), from: None })).await;
        let took = stopped.elapsed();
        eprintln!("m read through the backup {took:?} after the main relay ended");
        assert!(took < Duration::from_secs(3), "{took:?}");
    }

    /// Each camera tile the call's attendance loop on `member` makes: its
    /// entry, and how many times it was made.
    type Tiles = Arc<std::sync::Mutex<std::collections::HashMap<String, (Arc<PeerStats>, usize)>>>;

    /// The call's own reader of everyone announced on `member`, its routes
    /// read by `member`'s ways in, and the tiles it makes.
    fn attending_tiles(me: &str, member: &Member) -> (Abort, Tiles) {
        use super::super::super::{Feed, ParticipantEvent};
        use super::super::{Reports, Routing, attend};
        let (participants, mut events) = futures_channel::mpsc::unbounded();
        let reports = Reports {
            status: futures_channel::mpsc::unbounded().0,
            participants,
            hangup: futures_channel::mpsc::unbounded().0,
            metrics: Arc::new(Metrics::default()),
            in_room: true,
            rooms: super::super::super::audio::Rooms {
                local: Arc::new(PeerStats::default()),
                controls: Arc::default(),
            },
            news: None,
            routing: Routing {
                ways: member.ways.clone(),
                far: None,
            },
        };
        let tiles: Tiles = Arc::default();
        let made = tiles.clone();
        let collecting = Abort(tokio::spawn(async move {
            while let Some(event) = events.next().await {
                if let ParticipantEvent::Joined { id, stats, feed: Feed::Camera, .. } = event {
                    made.lock().unwrap().entry(id).or_insert((stats, 0)).1 += 1;
                }
            }
        }));
        let reading = Abort(tokio::spawn(attend(member.inbound.consume(), me.to_string(), reports, None)));
        (Abort(tokio::spawn(async move {
            let _held = (collecting, reading);
            std::future::pending::<()>().await
        })), tiles)
    }

    /// A camera as the call publishes one: a catalog from the start, and the
    /// video track added to it when the camera is turned on, encoded from the
    /// test pattern on a thread of its own, as the encode thread does, which
    /// cuts a keyframe when asked.
    struct Camera {
        broadcast: moq_net::broadcast::Producer,
        _route: moq_net::origin::Route,
        catalog: super::super::super::fresh::Catalog,
        encoding: Option<Encoding>,
        keyframe: Arc<Keyframes>,
    }

    /// The encode thread, stopped and waited for when dropped.
    struct Encoding {
        stop: Arc<std::sync::atomic::AtomicBool>,
        thread: Option<std::thread::JoinHandle<()>>,
    }

    impl Drop for Encoding {
        fn drop(&mut self) {
            self.stop.store(true, std::sync::atomic::Ordering::Relaxed);
            if let Some(thread) = self.thread.take() {
                let _ = thread.join();
            }
        }
    }

    /// Small, so a debug build encodes it in time.
    const PATTERN: (u32, u32) = (320, 180);

    /// Our camera on `outbound`, switched off.
    fn camera(me: &str, outbound: &moq_net::origin::Producer) -> Camera {
        let broadcast_route = outbound.route(camera_path(me), moq_net::origin::RouteOptions::hidden()).unwrap();
        let mut broadcast = broadcast_route.broadcast().clone();
        let catalog = super::super::super::fresh::catalog(&mut broadcast).unwrap();
        broadcast_route.announce().unwrap();
        Camera {
            broadcast,
            _route: broadcast_route,
            catalog,
            encoding: None,
            keyframe: Arc::new(Keyframes::default()),
        }
    }

    impl Camera {
        fn turn_on(&mut self) {
            use super::super::{VIDEO_PRIORITY, add_video, framerate};
            let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let runtime = tokio::runtime::Handle::current();
            let (broadcast, catalog, stopping) = (self.broadcast.clone(), self.catalog.clone(), stop.clone());
            let keyframe = self.keyframe.clone();
            let thread = std::thread::spawn(move || {
                let (width, height) = PATTERN;
                let mut config = moq_video::encode::Config::new(width, height, framerate());
                config.bitrate = Some(moq_net::bandwidth::Rate::from_bps(crate::camera::bitrate_for(width, height, 30)));
                let mut producer = runtime.block_on(add_video(&broadcast, &catalog, &mut config, VIDEO_PRIORITY)).unwrap();
                let mut encoder = moq_video::encode::Encoder::new(&config).unwrap();
                let start = Instant::now();
                let every = Duration::from_secs(1) / 30;
                for n in 0u32.. {
                    if stopping.load(std::sync::atomic::Ordering::Relaxed) {
                        break;
                    }
                    if let Some(wait) = (start + every * n).checked_duration_since(Instant::now()) {
                        std::thread::sleep(wait);
                    }
                    if keyframe.camera.swap(false, std::sync::atomic::Ordering::Relaxed) {
                        encoder.cut().unwrap();
                    }
                    let frame = crate::camera::pattern::frame(width, height, n as u64, start.elapsed());
                    let surface = frame.to_i420_surface(1).unwrap();
                    let timestamp = moq_net::Timestamp::from_micros(frame.timestamp.as_micros() as u64).unwrap();
                    let encoded = encoder.encode_all(&moq_video::Frame::new(timestamp, surface)).unwrap();
                    if !encoded.is_empty() && producer.publish_all(&encoded).is_err() {
                        break;
                    }
                }
                let _ = producer.finish();
            });
            self.encoding = Some(Encoding {
                stop,
                thread: Some(thread),
            });
        }
    }

    /// When each of someone's camera frames reached its tile at a viewer,
    /// and how many times a camera tile there was taken down.
    #[derive(Clone, Default)]
    struct Arrivals(Arc<std::sync::Mutex<Vec<Instant>>>, Arc<std::sync::atomic::AtomicUsize>);

    impl Arrivals {
        fn count(&self) -> usize {
            self.0.lock().unwrap().len()
        }

        /// The camera tiles taken down: what a person sees as a leave.
        fn left(&self) -> usize {
            self.1.load(std::sync::atomic::Ordering::Relaxed)
        }

        /// Waits for `more` frames beyond those seen so far.
        async fn more(&self, more: usize, what: &str) {
            let from = self.count();
            let deadline = Instant::now() + Duration::from_secs(10);
            while self.count() < from + more {
                assert!(Instant::now() < deadline, "{what}: {} of {more} frames", self.count() - from);
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }

        /// The longest wait between frames from `from` on, counting the wait
        /// from `from` to the first.
        fn longest_gap(&self, from: Instant) -> Duration {
            let times = self.0.lock().unwrap();
            let mut last = from;
            let mut longest = Duration::ZERO;
            for at in times.iter().filter(|at| **at > from) {
                longest = longest.max(*at - last);
                last = *at;
            }
            longest
        }
    }

    /// The call's own reader of everyone at `inbound`, as [`attending`],
    /// counting the frames each camera tile is given.
    fn viewing(me: &str, inbound: &moq_net::origin::Producer) -> (Abort, Abort, Arrivals) {
        viewing_of(me, inbound, None)
    }

    /// The same, counting only `who`'s camera when given.
    fn viewing_of(me: &str, inbound: &moq_net::origin::Producer, who: Option<&str>) -> (Abort, Abort, Arrivals) {
        use super::super::super::{Feed, ParticipantEvent};
        use super::super::{Reports, Routing, attend};
        let local = Arc::new(PeerStats::default());
        let ways: Arc<super::super::super::arrival::Ways> = Arc::default();
        let (participants, mut events) = futures_channel::mpsc::unbounded();
        let reports = Reports {
            status: futures_channel::mpsc::unbounded().0,
            participants,
            hangup: futures_channel::mpsc::unbounded().0,
            metrics: Arc::new(Metrics::default()),
            in_room: true,
            rooms: super::super::super::audio::Rooms {
                local,
                controls: Arc::default(),
            },
            news: None,
            routing: Routing {
                ways: ways.clone(),
                far: None,
            },
        };
        let arrivals = Arrivals::default();
        let counting = arrivals.clone();
        let who = who.map(str::to_string);
        let tiles = Abort(tokio::spawn(async move {
            while let Some(event) = events.next().await {
                if let ParticipantEvent::Left { id, feed: Feed::Camera } = &event {
                    if who.as_ref().is_none_or(|who| who == id) {
                        counting.1.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    }
                    continue;
                }
                if let ParticipantEvent::Joined { id, slot, feed: Feed::Camera, .. } = event {
                    if who.as_ref().is_some_and(|who| *who != id) {
                        continue;
                    }
                    let counting = counting.clone();
                    let seen = Arc::new(std::sync::atomic::AtomicU64::new(slot.published()));
                    let watched = slot.clone();
                    slot.watch(Arc::new(move || {
                        let now = watched.published();
                        if seen.swap(now, std::sync::atomic::Ordering::Relaxed) != now {
                            counting.0.lock().unwrap().push(Instant::now());
                        }
                    }));
                }
            }
        }));
        let reading = Abort(tokio::spawn(attend(inbound.consume(), me.to_string(), reports, None)));
        (reading, tiles, arrivals)
    }

    /// A relay a member reaches on a fixed port, so it can be stopped and
    /// brought back where members are already dialling it.
    async fn relay_again(port: u16) -> Meeting {
        let deadline = Instant::now() + WITHIN;
        loop {
            if let Some(relay) = Meeting::try_on(port, crate::net::testing::relaying()).await {
                return relay;
            }
            assert!(Instant::now() < deadline, "the relay's port never came free");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    /// A member with a camera of its own, and a viewer reading it the way
    /// the call does, both on the relay and a host.
    struct Watched {
        camera: Camera,
        arrivals: Arrivals,
        on_m: Arc<PeerStats>,
        _m: Member,
        _v: Member,
        _reading: Abort,
        _tiles: Abort,
    }

    fn watched(targets: impl Fn() -> Vec<Target>) -> Watched {
        let outbound = crate::net::testing::relaying();
        let camera = camera("m", &outbound);
        let on_m = Arc::new(PeerStats::default());
        let m = joined_asking("m", targets(), patient_client(), on_m.clone(), outbound, camera.keyframe.clone());
        let v = member_with("v", targets(), patient_client());
        let (reading, tiles, arrivals) = viewing("v", &v.inbound);
        Watched {
            camera,
            arrivals,
            on_m,
            _m: m,
            _v: v,
            _reading: reading,
            _tiles: tiles,
        }
    }

    /// Someone whose camera is off when their route changes, and who turns it
    /// on after: the viewer gets the video. The route changes because the
    /// relay goes, and the camera's broadcast moves to the host.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_camera_turned_on_after_its_route_changed_is_seen() {
        let relay = Meeting::start().await;
        let port = relay.port;
        let host = Meeting::start().await;
        let host_url = host.url();
        let mut w = watched(|| vec![relay_at(at(port)), host_at('a', host_url.clone())]);
        becomes(&w._v.inbound, &camera_path("m"), true).await;
        // The viewer's readers are up and waiting for video.
        tokio::time::sleep(Duration::from_millis(500)).await;
        relay.stop().await;
        routed(&w._v.inbound, &camera_path("m"), Through::Host, "m never came through the host").await;
        tokio::time::sleep(Duration::from_secs(1)).await;
        w.camera.turn_on();
        w.arrivals.more(30, "the viewer never saw the camera turned on after the route changed").await;
    }

    /// Video flowing through the relay keeps flowing when the relay stops and
    /// a host is there, and again when the relay comes back and the camera
    /// moves back up to it, with no tile leaving. Each change is carried
    /// across in place, so a gap is a moment, not a group.
    #[tokio::test(flavor = "multi_thread")]
    async fn video_keeps_arriving_when_the_relay_stops_and_when_it_comes_back() {
        use super::super::super::arrival::Sending;
        let relay = Meeting::start().await;
        let port = relay.port;
        let host = Meeting::start().await;
        let host_url = host.url();
        let mut w = watched(|| vec![relay_at(at(port)), host_at('a', host_url.clone())]);
        w.camera.turn_on();
        w.arrivals.more(30, "no video through the relay").await;
        until("m's media never went to the relay", || w.on_m.sending() == Some(Sending::Relay)).await;
        tokio::time::sleep(Duration::from_millis(500)).await;

        let stopped = Instant::now();
        relay.stop().await;
        routed(&w._v.inbound, &camera_path("m"), Through::Host, "m never came through the host").await;
        w.arrivals.more(60, "video stopped when the relay did").await;
        let down = w.arrivals.longest_gap(stopped);

        let _relay = relay_again(port).await;
        until("m's media never went back to the relay", || w.on_m.sending() == Some(Sending::Relay)).await;
        let back = Instant::now();
        routed(&w._v.inbound, &camera_path("m"), Through::Relay, "m never went back to the relay").await;
        tokio::time::sleep(MOVE_OVERLAP + Duration::from_secs(1)).await;
        w.arrivals.more(30, "video stopped when the relay came back").await;
        let up = w.arrivals.longest_gap(back);
        eprintln!("relay stopped: gap {down:?}; back: gap {up:?}");
        assert_eq!(w.arrivals.left(), 0, "the viewer's tile for m left");
        assert!(down < SWITCH, "video was gone {down:?} when the relay stopped");
        assert!(up < SWITCH, "video was gone {up:?} when the relay came back");
    }

    /// The longest a viewer may go without a frame across a change of route
    /// that the library carries across in place: frames every 33 ms, a
    /// switch of some 30 to 100 ms seen, and a margin for a debug build on a
    /// busy machine. A read that had to be asked for again from the newest
    /// group would wait up to the encoder's keyframe interval, two seconds:
    /// this bound is what tells the two apart.
    const SWITCH: Duration = Duration::from_millis(1000);

    /// A member and a viewer in a room a host bridges to the relay, both
    /// following moves of the call, the viewer reading the member's camera
    /// the way the call does.
    struct Moving {
        room: Bridged,
        camera: Camera,
        arrivals: Arrivals,
        on_m: Arc<PeerStats>,
        on_v: Arc<PeerStats>,
        v: Member,
        _m: Member,
        _reading: Abort,
        _tiles: Abort,
    }

    async fn moving() -> Moving {
        moving_on(Meeting::start().await).await
    }

    /// The same on a given relay.
    async fn moving_on(relay: Meeting) -> Moving {
        let room = bridged_to(relay).await;
        let (on_m, on_v) = (following(), following());
        let outbound = crate::net::testing::relaying();
        let camera = camera("m", &outbound);
        let m = joined_asking("m", room.targets(), client(), on_m.clone(), outbound, camera.keyframe.clone());
        let v = member_as("v", room.targets(), client(), on_v.clone());
        let (reading, tiles, arrivals) = viewing("v", &v.inbound);
        routed(&v.inbound, &camera_path("m"), Through::Relay, "m never arrived through the relay").await;
        Moving {
            room,
            camera,
            arrivals,
            on_m,
            on_v,
            v,
            _m: m,
            _reading: reading,
            _tiles: tiles,
        }
    }

    impl Moving {
        /// Moves the call to the host (`Some`) or back to the relay, waits
        /// until the viewer has m that way, and past the overlap.
        async fn to(&self, host: bool, what: &str) {
            use super::super::super::arrival::Sending;
            let (to, sending) = match host {
                true => (Some(id('c')), Sending::Host(id('c'))),
                false => (None, Sending::Relay),
            };
            self.on_m.move_call(to.clone(), "m");
            self.on_v.move_call(to, "v");
            // A route to the host the call is on is priced as a relay's, so
            // where m's media goes is read off m.
            until(what, || self.on_m.sending() == Some(sending.clone())).await;
            settle().await;
        }
    }

    /// The fault as it was seen: a camera off while the call moves to a host
    /// and back. A catalog read cut off with m still announced used to leave
    /// the camera turned on after blank for the rest of the call.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_camera_turned_on_after_the_call_moved_is_seen() {
        let mut w = moving().await;
        tokio::time::sleep(Duration::from_millis(500)).await;
        for round in 0..2 {
            w.to(true, &format!("m never came through the host, round {round}")).await;
            w.to(false, &format!("m never went back to the relay, round {round}")).await;
        }
        w.camera.turn_on();
        w.arrivals.more(30, "the viewer never saw the camera turned on after the call moved").await;
    }

    /// Video keeps arriving across every move of the call, there and back.
    #[tokio::test(flavor = "multi_thread")]
    async fn video_keeps_arriving_across_every_move_of_the_call() {
        let mut w = moving().await;
        w.camera.turn_on();
        w.arrivals.more(30, "no video through the relay").await;
        for round in 0..2 {
            for host in [true, false] {
                let moved = Instant::now();
                w.to(host, &format!("the call never moved, round {round}")).await;
                w.arrivals.more(30, &format!("video stopped after a move, round {round}")).await;
                let gap = w.arrivals.longest_gap(moved);
                eprintln!("moved to the {}, round {round}: longest gap {gap:?}", if host { "host" } else { "relay" });
                assert!(gap < SWITCH, "video was gone {gap:?} moving to the {}, round {round}", if host { "host" } else { "relay" });
            }
        }
    }

    /// Counts the retractions of `path` at `origin` from now on: what makes
    /// a tile leave.
    fn retractions(origin: &moq_net::origin::Producer, path: &str) -> (Abort, Arc<std::sync::atomic::AtomicUsize>) {
        let count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counting = count.clone();
        let mut announced = origin.consume().announced();
        let path = path.to_string();
        let watching = Abort(tokio::spawn(async move {
            while let Some(update) = announced.next().await {
                if crate::net::testing::says(&update, &path, false) {
                    counting.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                }
            }
        }));
        (watching, count)
    }

    fn count(of: &std::sync::atomic::AtomicUsize) -> usize {
        of.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Waits out the attendance loop's grace from `from`, the last moment a
    /// withdrawal could have happened, with a margin: a withdrawal that was
    /// going to be a leave has been told by then, so asserting no leave
    /// earlier would race the very failure it is there to catch.
    async fn past_the_grace(from: Instant) {
        tokio::time::sleep_until((from + super::super::super::grace::GRACE + Duration::from_millis(500)).into()).await;
    }



    /// A clean relay stop with a host there: the viewer's read of the member
    /// is carried across to the member's spare on the host in place. The
    /// path is never withdrawn, no tile leaves, and the gap is a moment.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_relay_that_stops_is_carried_across_to_the_spare_not_a_leave() {
        let mut w = moving().await;
        w.camera.turn_on();
        w.arrivals.more(30, "no video through the relay").await;
        let (_watching, retracted) = retractions(&w.v.inbound, &camera_path("m"));
        let stopped = Instant::now();
        w.room.relay.stop().await;
        routed(&w.v.inbound, &camera_path("m"), Through::Host, "m never came through the host").await;
        let flipped = Instant::now();
        w.arrivals.more(75, "video stopped when the relay did").await;
        let gap = w.arrivals.longest_gap(stopped);
        // Past the grace, so a leave would have shown.
        past_the_grace(flipped).await;
        w.arrivals.more(10, "video stopped after the relay did").await;
        eprintln!("relay stopped: gap {gap:?}, {} withdrawals", count(&retracted));
        assert_eq!(w.arrivals.left(), 0, "the viewer's tile for m left");
        assert_eq!(count(&retracted), 0, "the viewer's path to m was withdrawn");
        assert!(gap < SWITCH, "video was gone {gap:?} when the relay stopped");
    }

    /// Moving the call to a host and back: never a leave, never a
    /// withdrawal, and each gap a moment, since the spare and the carrier
    /// are one stream re-priced in place.
    async fn moves_are_never_a_leave(relay: Meeting) {
        let mut w = moving_on(relay).await;
        w.camera.turn_on();
        w.arrivals.more(30, "no video through the relay").await;
        let (_watching, retracted) = retractions(&w.v.inbound, &camera_path("m"));
        let mut settled = Instant::now();
        for round in 0..2 {
            for host in [true, false] {
                let moved = Instant::now();
                w.to(host, &format!("the call never moved, round {round}")).await;
                settled = Instant::now();
                w.arrivals.more(30, &format!("video stopped after a move, round {round}")).await;
                let gap = w.arrivals.longest_gap(moved);
                eprintln!("moved to the {}, round {round}: gap {gap:?}", if host { "host" } else { "relay" });
                assert!(gap < SWITCH, "video was gone {gap:?} moving to the {}, round {round}", if host { "host" } else { "relay" });
            }
        }
        // The last move's old session goes a moment after it settles.
        past_the_grace(settled).await;
        w.arrivals.more(10, "video stopped after the last move").await;
        eprintln!("moves: {} withdrawals", count(&retracted));
        assert_eq!(w.arrivals.left(), 0, "the viewer's tile for m left across a move");
        assert_eq!(count(&retracted), 0, "a move withdrew the viewer's path to m");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_call_moved_to_a_host_and_back_is_never_a_leave() {
        moves_are_never_a_leave(Meeting::start().await).await;
    }

    /// A viewer that hangs up its own session to the relay, with the relay
    /// still up and a host bridging it, keeps reading m: what came through
    /// that session goes as a lost session's routes do, and the read is
    /// carried across to the route through the host, no tile leaving and no
    /// withdrawal. What leaving a quiet relay from our side relies on.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_relay_session_hung_up_here_carries_the_viewers_read_to_the_host() {
        let room = bridged().await;
        let outbound = crate::net::testing::relaying();
        let mut theirs = camera("m", &outbound);
        let _m = joined_asking("m", room.targets(), client(), Arc::new(PeerStats::default()), outbound, theirs.keyframe.clone());
        let inbound = crate::net::testing::relaying();
        let nothing = crate::net::testing::relaying();
        let to_relay = client()
            .with_publisher(nothing.consume())
            .with_subscriber(inbound.clone())
            .connect(room.relay.url());
        let _to_host = client()
            .with_cost(price::HOST_LINK)
            .with_publisher(nothing.consume())
            .with_subscriber(inbound.clone())
            .connect(room.host.url());
        let (_reading, _tiles, arrivals) = viewing("v", &inbound);
        theirs.turn_on();
        arrivals.more(30, "no video through the relay").await;
        routed(&inbound, &camera_path("m"), Through::Relay, "m never arrived through the relay").await;
        // The host's route has had time to arrive beside it.
        tokio::time::sleep(Duration::from_millis(500)).await;
        let (_watching, retracted) = retractions(&inbound, &camera_path("m"));
        let cut = Instant::now();
        to_relay.abort(moq_net::Error::Stream(moq_net::StreamError::Cancel));
        routed(&inbound, &camera_path("m"), Through::Host, "m never came through the host").await;
        let flipped = Instant::now();
        arrivals.more(75, "video stopped when we hung up on the relay").await;
        let gap = arrivals.longest_gap(cut);
        past_the_grace(flipped).await;
        arrivals.more(10, "video stopped after we hung up on the relay").await;
        eprintln!("hung up: gap {gap:?}, {} withdrawals", count(&retracted));
        assert_eq!(arrivals.left(), 0, "the viewer's tile for m left");
        assert_eq!(count(&retracted), 0, "the viewer's path to m was withdrawn");
        assert!(gap < SWITCH, "video was gone {gap:?}");
    }

    /// The identity `origin` serves `path` under, once it has a route to it.
    async fn identity_at(origin: &moq_net::origin::Producer, path: &str) -> moq_net::Identity {
        let deadline = Instant::now() + WITHIN;
        loop {
            if let Some(route) = route_within(origin, path).await {
                return route.identity().clone();
            }
            assert!(Instant::now() < deadline, "{path} never reached the origin");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    /// Every way in a join offers each of our broadcasts on is one stream:
    /// the carrier and the spare name the same identity, our camera's and
    /// our control broadcast's alike, and the identity is the one our
    /// outbound route was given. A broadcast made again at the path is a
    /// new stream, offered everywhere under its new identity.
    #[tokio::test(flavor = "multi_thread")]
    async fn every_way_in_offers_each_broadcast_as_one_stream() {
        let relay = Meeting::start().await;
        let host = Meeting::start().await;
        let outbound = crate::net::testing::relaying();
        let local = Arc::new(PeerStats::default());
        let (control, _announcing) = saying("m", &outbound, &local);
        let camera = outbound.route(camera_path("m"), moq_net::origin::RouteOptions::default()).unwrap();
        let _m = joined("m", vec![relay_at(relay.url()), host_at('a', host.url())], client(), local, outbound.clone());
        routed(&relay.origin, &camera_path("m"), Through::Relay, "m never carried on the relay").await;
        let spare = route_within(&host.origin, &camera_path("m")).await.expect("no spare on the host");
        assert!(spare.cost().value() >= price::SPARE, "{spare:?}");
        for (path, route) in [(camera_path("m"), &camera), (super::super::control_path("m"), &control)] {
            let (carried, spared) = (identity_at(&relay.origin, &path).await, identity_at(&host.origin, &path).await);
            assert_eq!(carried, spared, "{path}: the carrier and the spare are two streams");
            assert_eq!(carried, route.identity(), "{path}: not our route's own identity");
        }

        drop(camera);
        let again = outbound.route(camera_path("m"), moq_net::origin::RouteOptions::default()).unwrap();
        let deadline = Instant::now() + WITHIN;
        while identity_at(&relay.origin, &camera_path("m")).await != again.identity()
            || identity_at(&host.origin, &camera_path("m")).await != again.identity()
        {
            assert!(Instant::now() < deadline, "the camera made again was not offered as its new stream everywhere");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    /// A relay stopping under a reader of the member: the library hands the
    /// reader no new broadcast and never says the path went offline. The
    /// read is carried across to the spare on the host in place.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_relay_stopping_hands_a_reader_no_new_stream() {
        let relay = Meeting::start().await;
        let host = Meeting::start().await;
        let _m = member("m", vec![relay_at(relay.url()), host_at('a', host.url())]);
        let v = member("v", vec![relay_at(relay.url()), host_at('a', host.url())]);
        routed(&v.inbound, &camera_path("m"), Through::Relay, "v never had m through the relay").await;
        becomes(&host.origin, &camera_path("m"), true).await;
        let handed = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let offline = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let (counting, going) = (handed.clone(), offline.clone());
        let mut following = v.inbound.consume().follow(camera_path("m").as_str(), None).unwrap();
        let _following = Abort(tokio::spawn(async move {
            let mut kept = None;
            loop {
                match following.available().await {
                    Ok(Some(broadcast)) => {
                        counting.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        let mut subscriber = broadcast.track("video").unwrap().subscribe(None).await.unwrap();
                        kept = Some(Abort(tokio::spawn(async move {
                            while let Ok(Some(mut group)) = subscriber.recv_group().await {
                                while let Ok(Some(_)) = group.read_frame().await {}
                            }
                        })));
                    }
                    Ok(None) => {
                        going.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    }
                    Err(_) => return,
                }
                let _ = &kept;
            }
        }));
        until("the reader was never handed m", || count(&handed) == 1).await;
        tokio::time::sleep(Duration::from_millis(500)).await;
        relay.stop().await;
        routed(&v.inbound, &camera_path("m"), Through::Host, "v never had m through the host").await;
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert_eq!(count(&handed), 1, "the reader was handed another stream");
        assert_eq!(count(&offline), 0, "the path went offline");
    }

    /// Someone restarting their app keeps their id but is a new stream at
    /// every path of theirs. Their old copy frozen rather than gone (its
    /// sessions not yet timed out, as after a crash), the new one joining
    /// beside it: the viewer's tile is never taken down and shows the new
    /// stream's frames within moments, once the frozen copy's routes rank
    /// below it. Their old copy closed instead: the path goes and comes
    /// back within the grace, and the tile shows the new stream again.
    #[tokio::test(flavor = "multi_thread")]
    async fn an_app_restarted_as_a_new_stream_is_shown_again_without_a_stuck_tile() {
        for frozen in [true, false] {
            let relay = Meeting::start().await;
            let to_relay = Path::to(relay.port).await;
            let v = member("v", vec![relay_at(relay.url())]);
            let (_reading, _tiles, arrivals) = viewing_of("v", &v.inbound, Some("m"));
            let outbound = crate::net::testing::relaying();
            let mut old_camera = camera("m", &outbound);
            let old = joined_asking("m", vec![relay_at(to_relay.url())], client(), Arc::new(PeerStats::default()), outbound, old_camera.keyframe.clone());
            old_camera.turn_on();
            arrivals.more(30, "no video from m's first copy").await;

            let restarted = Instant::now();
            let _old = if frozen {
                to_relay.set(DROP);
                Some((old, old_camera))
            } else {
                drop(old);
                drop(old_camera);
                None
            };
            let outbound = crate::net::testing::relaying();
            let mut new_camera = camera("m", &outbound);
            let _new = joined_asking("m", vec![relay_at(relay.url())], client(), Arc::new(PeerStats::default()), outbound, new_camera.keyframe.clone());
            new_camera.turn_on();
            let before = arrivals.count();
            let deadline = restarted + Duration::from_secs(10);
            while arrivals.count() < before + 30 {
                assert!(Instant::now() < deadline, "frozen {frozen}: the tile never showed the new stream");
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            let back = restarted.elapsed();
            past_the_grace(Instant::now()).await;
            arrivals.more(10, "the new stream stopped").await;
            eprintln!("restarted (old copy frozen {frozen}): new frames after {back:?}, tiles taken down {}", arrivals.left());
            assert_eq!(arrivals.left(), 0, "frozen {frozen}: the tile was taken down");
        }
    }

    /// A network path between members and a server, over UDP, that can fail:
    /// it forwards everything, drops everything, or drops a share of the
    /// packets, both ways, as `loss` (a percentage) says from one packet to
    /// the next, and can hold every packet a while each way (`delay`, in
    /// milliseconds). Members dial its port instead of the server's.
    struct Path {
        port: u16,
        loss: Arc<std::sync::atomic::AtomicU8>,
        delay: Arc<std::sync::atomic::AtomicU64>,
        _forwarding: Abort,
    }

    /// Sends one packet on, after the path's delay when it has one: a task
    /// per packet, so a slow path is a slow path, not a narrow one.
    async fn pass_on(delay: &std::sync::atomic::AtomicU64, send: impl std::future::Future<Output = ()> + Send + 'static) {
        match delay.load(std::sync::atomic::Ordering::Relaxed) {
            0 => send.await,
            ms => {
                tokio::spawn(async move {
                    tokio::time::sleep(Duration::from_millis(ms)).await;
                    send.await;
                });
            }
        }
    }

    /// Every packet through.
    const FORWARD: u8 = 0;
    /// Nothing through: a server that died without a word, as far as anyone
    /// on this path can tell.
    const DROP: u8 = 100;

    impl Path {
        async fn to(server: u16) -> Path {
            use tokio::net::UdpSocket;
            let socket = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
            let port = socket.local_addr().unwrap().port();
            let loss = Arc::new(std::sync::atomic::AtomicU8::new(FORWARD));
            let dropping = loss.clone();
            let delay = Arc::new(std::sync::atomic::AtomicU64::new(0));
            let holding = delay.clone();
            let forwarding = Abort(tokio::spawn(async move {
                // One upstream socket per client, so the server tells them apart.
                let mut clients: std::collections::HashMap<std::net::SocketAddr, (Arc<UdpSocket>, Abort)> =
                    std::collections::HashMap::new();
                let mut buffer = vec![0u8; 65_536];
                let mut seed = 0x9e37_79b9_7f4a_7c15u64;
                loop {
                    let Ok((length, from)) = socket.recv_from(&mut buffer).await else { continue };
                    if let std::collections::hash_map::Entry::Vacant(slot) = clients.entry(from) {
                        let upstream = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
                        upstream.connect(("127.0.0.1", server)).await.unwrap();
                        let back = upstream.clone();
                        let socket = socket.clone();
                        let dropping = dropping.clone();
                        let holding = holding.clone();
                        let returning = Abort(tokio::spawn(async move {
                            let mut buffer = vec![0u8; 65_536];
                            let mut seed = from.port() as u64 | 1;
                            loop {
                                let Ok(length) = back.recv(&mut buffer).await else {
                                    tokio::time::sleep(Duration::from_millis(5)).await;
                                    continue;
                                };
                                if passes(&dropping, &mut seed) {
                                    let packet = buffer[..length].to_vec();
                                    let socket = socket.clone();
                                    pass_on(&holding, async move {
                                        let _ = socket.send_to(&packet, from).await;
                                    })
                                    .await;
                                }
                            }
                        }));
                        slot.insert((upstream, returning));
                    }
                    if passes(&dropping, &mut seed) {
                        let upstream = clients[&from].0.clone();
                        let packet = buffer[..length].to_vec();
                        pass_on(&holding, async move {
                            let _ = upstream.send(&packet).await;
                        })
                        .await;
                    }
                }
            }));
            Path {
                port,
                loss,
                delay,
                _forwarding: forwarding,
            }
        }

        /// Holds every packet `ms` each way from now on.
        fn slow(&self, ms: u64) {
            self.delay.store(ms, std::sync::atomic::Ordering::Relaxed);
        }

        fn url(&self) -> url::Url {
            at(self.port)
        }

        fn set(&self, loss: u8) {
            self.loss.store(loss, std::sync::atomic::Ordering::Relaxed);
        }
    }

    /// Whether one packet gets through, by a cheap generator of our own.
    fn passes(loss: &std::sync::atomic::AtomicU8, seed: &mut u64) -> bool {
        let loss = loss.load(std::sync::atomic::Ordering::Relaxed);
        if loss == FORWARD {
            return true;
        }
        *seed ^= *seed << 13;
        *seed ^= *seed >> 7;
        *seed ^= *seed << 17;
        (*seed % 100) as u8 >= loss
    }

    /// A member hosting the room, as the app runs one: one origin for its
    /// own broadcasts, its guests and its join; a server of its own its
    /// guests reach it on, noting when their sessions hear anything; and its
    /// join on the relay, hosting.
    struct Hosted {
        origin: moq_net::origin::Producer,
        port: u16,
        local: Arc<PeerStats>,
        _accepting: Abort,
        _joined: Abort,
        learn: futures_channel::mpsc::UnboundedSender<Learned>,
    }

    async fn hosted(relay: url::Url) -> Hosted {
        hosted_as('c', vec![relay_at(relay)]).await
    }

    /// A member hosting the room as `me`, joined to `targets`, the first of
    /// which is the relay.
    async fn hosted_as(me: char, targets: Vec<Target>) -> Hosted {
        hosted_behind(me, targets, None).await
    }

    /// The same, letting in only guests who present `door`'s, when given.
    async fn hosted_behind(me: char, targets: Vec<Target>, door: Option<door::Hosting>) -> Hosted {
        hosted_through(me, targets, door, client()).await
    }

    /// The same, dialling with `client`.
    async fn hosted_through(me: char, targets: Vec<Target>, door: Option<door::Hosting>, client: moq_tokio::Client) -> Hosted {
        crypto();
        let shared = crate::net::testing::relaying();
        let mut config = moq_tokio::server::Config::default();
        config.listen.bind = Some(moq_tokio::listen::Bind::Addr(([127, 0, 0, 1], 0).into()));
        config.listen.tls.generate = vec!["localhost".to_string()];
        config.publisher = Some(shared.consume());
        config.subscriber = Some(shared.clone());
        let server = config.init().unwrap().bind().await.unwrap();
        let port = server.local_addr().unwrap().port();
        let heard = Arc::new(quiet::Heard::default());
        let estimates = adapt::Estimates::new(moq_net::bandwidth::Producer::new());
        let offer = match &door {
            Some(door) => door.offer(shared.node().get()),
            None => door::Hosting::open("team".to_string()).unwrap().offer(shared.node().get()),
        };
        let (accepting, _) = accept(server, door, Some(estimates), Arc::new(Metrics::default()), None, Some(heard.clone()));
        let local = Arc::new(PeerStats::default());
        local.set_offer(Some(offer));
        let (learn, learned) = futures_channel::mpsc::unbounded();
        let host = join(Join {
            client,
            me: id(me),
            targets,
            outbound: shared.clone(),
            inbound: shared.clone(),
            ways: Arc::default(),
            hosting: true,
            estimate: moq_net::bandwidth::Producer::new(),
            guests: None,
            heard: Some(heard),
            metrics: Arc::new(Metrics::default()),
            local: local.clone(),
            status: futures_channel::mpsc::unbounded().0,
            keyframe: Arc::new(Keyframes::default()),
            room: "room team".to_string(),
            bounce: None,
            learned,
            dials_below: true,
            backups: tokio::sync::watch::channel(backup::Handed::default()).1,
            reached: Box::new(|_| {}),
        });
        let joined = Abort(tokio::spawn(async move {
            let _ = host.closed.await;
        }));
        let deadline = Instant::now() + WITHIN;
        while !sending_through_relay(&local) {
            assert!(Instant::now() < deadline, "the host never joined the relay");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        Hosted {
            origin: shared,
            port,
            local,
            _accepting: accepting,
            _joined: joined,
            learn,
        }
    }

    /// A room whose relay and host the members reach only through paths
    /// that can fail: the relay behind one, the host (hosting, its own join
    /// on the relay through that same path) behind another. m publishes a
    /// camera that cuts a keyframe when its media moves, as the call's does;
    /// v reads it as the call does, through the relay, with m's spare on the
    /// host.
    struct Behind {
        relay: Meeting,
        host: Hosted,
        to_relay: Path,
        to_host: Path,
        arrivals: Arrivals,
        on_m: Arc<PeerStats>,
        m: Member,
        v: Member,
        _camera: Camera,
        _reading: Abort,
        _tiles: Abort,
    }

    async fn behind() -> Behind {
        let relay = Meeting::start().await;
        let to_relay = Path::to(relay.port).await;
        let host = hosted(to_relay.url()).await;
        let to_host = Path::to(host.port).await;
        let targets = || vec![relay_at(to_relay.url()), host_at('c', to_host.url())];
        let on_m = Arc::new(PeerStats::default());
        let outbound = crate::net::testing::relaying();
        let mut camera = camera("m", &outbound);
        let m = joined_asking("m", targets(), client(), on_m.clone(), outbound, camera.keyframe.clone());
        let v = joined("v", targets(), client(), Arc::new(PeerStats::default()), crate::net::testing::relaying());
        let (reading, tiles, arrivals) = viewing("v", &v.inbound);
        camera.turn_on();
        arrivals.more(30, "no video through the relay").await;
        routed(&v.inbound, &camera_path("m"), Through::Relay, "m never arrived through the relay").await;
        // The spare is offered, and every route has arrived and been ranked.
        tokio::time::sleep(Duration::from_secs(1)).await;
        Behind {
            relay,
            host,
            to_relay,
            to_host,
            arrivals,
            on_m,
            m,
            v,
            _camera: camera,
            _reading: reading,
            _tiles: tiles,
        }
    }

    /// Whether `member` has said, since this was last asked, that it is no
    /// longer on the relay: what leaving it shows as.
    fn left_the_relay(member: &mut Member) -> bool {
        let mut left = false;
        while let Ok(status) = member.statuses.try_recv() {
            if let RemoteStatus::InRoom { via: Some(via), .. } = status {
                left |= !via.relay;
            }
        }
        left
    }

    fn sending_through_relay(local: &PeerStats) -> bool {
        local.sending() == Some(super::super::super::arrival::Sending::Relay)
    }

    /// The longest a viewer may go without a frame when the relay goes
    /// silent and a host is there. Everything then comes through the host,
    /// which leaves the relay at its own quiet limit, [`quiet::HOSTING_EXTRA`]
    /// after its members, within a tick of the join and a stale sample; its
    /// read of m is then bounced to m directly and read again from m's newest
    /// group.
    /// Measured 2.6 to 3.6 s over twenty runs (about half a second less with
    /// no extra second for the host); the bound leaves a margin for a debug
    /// build on a busy machine.
    const QUIET_GAP: Duration = Duration::from_millis(
        (quiet::QUIET_QUIC.as_millis() + quiet::HOSTING_EXTRA.as_millis()) as u64 + 1500,
    );

    /// The relay stops answering (killed, frozen, or its network gone), and
    /// nobody's session to it has ended. Everyone still hears the host, so
    /// the library ranks the silent relay's routes last once its sessions go
    /// unheard and carries the viewer's read to the host in place; each
    /// member, and the host, then leaves the relay at its quiet limit. No
    /// leave, no withdrawal.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_relay_that_goes_silent_is_left_and_the_video_comes_through_the_host() {
        let r = behind().await;
        let (_watching, retracted) = retractions(&r.v.inbound, &camera_path("m"));
        let cut = Instant::now();
        r.to_relay.set(DROP);
        routed(&r.v.inbound, &camera_path("m"), Through::Host, "m never came through the host").await;
        let flipped = Instant::now();
        r.arrivals.more(60, "video stopped when the relay went silent").await;
        let gap = r.arrivals.longest_gap(cut);
        past_the_grace(flipped).await;
        r.arrivals.more(10, "video stopped after the relay went silent").await;
        until("m's media never left the relay", || r.on_m.sending() == Some(super::super::super::arrival::Sending::Host(id('c')))).await;
        until("the host never left the relay", || r.host.local.sending() == Some(super::super::super::arrival::Sending::Guests)).await;
        eprintln!("silent relay: gap {gap:?}, {} withdrawals", count(&retracted));
        assert_eq!(r.arrivals.left(), 0, "the viewer's tile for m left");
        assert_eq!(count(&retracted), 0, "the viewer's path to m was withdrawn");
        assert!(gap < QUIET_GAP, "video was gone {gap:?} when the relay went silent");
    }

    /// Watches `local`'s carrier for `over`, and says whether it ever left
    /// the relay.
    async fn ever_left(local: &PeerStats, over: Duration) -> bool {
        let until = Instant::now() + over;
        let mut left = false;
        while Instant::now() < until {
            left |= !sending_through_relay(local);
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        left
    }

    /// Our own link stalls: every session is silent at once, for longer than
    /// the quiet limit, then everything comes back. Nothing is left, and our
    /// media never moves: nothing was heard to say the relay was the fault.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_link_that_stalls_everywhere_and_comes_back_leaves_nothing() {
        let mut r = behind().await;
        left_the_relay(&mut r.m);
        left_the_relay(&mut r.v);
        let (_watching, lost) = retractions(&r.relay.origin, &camera_path("m"));
        r.to_relay.set(DROP);
        r.to_host.set(DROP);
        let stalled = ever_left(&r.on_m, Duration::from_millis(2500)).await;
        r.to_relay.set(FORWARD);
        r.to_host.set(FORWARD);
        let moved = ever_left(&r.on_m, Duration::from_secs(5)).await;
        assert!(!stalled && !moved, "m's media left the relay");
        assert!(!left_the_relay(&mut r.m), "m left the relay");
        assert!(!left_the_relay(&mut r.v), "v left the relay");
        assert_eq!(count(&lost), 0, "the relay lost m");
        r.arrivals.more(30, "video never came back").await;
        routed(&r.v.inbound, &camera_path("m"), Through::Relay, "m no longer comes through the relay").await;
    }

    /// A bad path to the relay, losing a third of its packets for five
    /// seconds, is not a silent one while it carries a call: nothing is left.
    ///
    /// The host watches m through the relay, as a hosting member on a call
    /// does. Without that its session to the relay carries only keep-alives
    /// and their acknowledgements, a few packets a second, and QUIC sends a
    /// lost one again on a doubling timer, so three seconds hold only about
    /// five answers: at a third lost each way, all of them now and then are,
    /// and that session really does hear nothing for its limit (measured:
    /// 3.36 s, five answers in a row dropped). Leaving it then is the rule
    /// doing what it says. A session carrying video hears dozens of packets
    /// a second, and the same loss never silences it for a second.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_lossy_relay_path_is_not_left() {
        let mut r = behind().await;
        let (_host_reading, _host_tiles, host_sees) = viewing_of(&id('c'), &r.host.origin, Some("m"));
        host_sees.more(30, "the host saw no video from m").await;
        routed(&r.host.origin, &camera_path("m"), Through::Relay, "the host never had m through the relay").await;
        left_the_relay(&mut r.m);
        left_the_relay(&mut r.v);
        let (_watching, lost) = retractions(&r.relay.origin, &camera_path("m"));
        r.to_relay.set(30);
        let lossy = ever_left(&r.on_m, Duration::from_secs(5)).await;
        r.to_relay.set(FORWARD);
        let after = ever_left(&r.on_m, Duration::from_secs(1)).await;
        assert!(!lossy && !after, "m's media left the relay");
        assert!(!left_the_relay(&mut r.m), "m left the relay");
        assert!(!left_the_relay(&mut r.v), "v left the relay");
        assert!(sending_through_relay(&r.host.local), "the host left the relay");
        assert_eq!(count(&lost), 0, "the relay lost m");
        r.arrivals.more(30, "video never came back").await;
    }

    /// Each of `local`'s sessions judged as the attendance loop would with
    /// nobody's views: by our own sessions alone.
    fn judged(local: &PeerStats) -> Vec<(health::Node, health::Verdict)> {
        let owns = local.sessions();
        owns.iter()
            .map(|own| {
                let others: Vec<&health::Own> = owns.iter().filter(|other| other.node != own.node).collect();
                (own.node.clone(), health::verdict(Some(own), &others, health::Tally::default()))
            })
            .collect()
    }

    /// The verdict on one node, when `local` holds a summed-up session to it.
    fn judged_of(local: &PeerStats, node: &health::Node) -> Option<health::Verdict> {
        judged(local).into_iter().find(|(at, _)| at == node).map(|(_, verdict)| verdict)
    }

    /// A relay path that turns slow (300 ms each way) while the host's stays
    /// clean makes m's session to the relay sluggish by its round trip, and
    /// the host's stays fast; before that, neither is. Nothing here is a
    /// bound on time: each wait is for a state, with a deadline far past it.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_slow_relay_path_is_judged_sluggish_and_a_clean_one_is_not() {
        let r = behind().await;
        let host = health::Node::Host(id('c'));
        let deadline = Instant::now() + Duration::from_secs(20);
        while judged_of(&r.on_m, &health::Node::Relay).is_none() || judged_of(&r.on_m, &host).is_none() {
            assert!(Instant::now() < deadline, "m never summed up both sessions: {:?}", r.on_m.sessions());
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        for _ in 0..3 {
            for (node, verdict) in judged(&r.on_m) {
                assert_ne!(verdict.health, health::Health::Sluggish, "{node:?} on a clean path: {verdict:?}");
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
        assert!(r.on_m.sessions().iter().any(|own| own.node == health::Node::Relay && own.carrier), "{:?}", r.on_m.sessions());

        r.to_relay.slow(300);
        let deadline = Instant::now() + Duration::from_secs(30);
        let verdict = loop {
            match judged_of(&r.on_m, &health::Node::Relay) {
                Some(verdict) if verdict.health == health::Health::Sluggish => break verdict,
                other => assert!(Instant::now() < deadline, "the slow relay was never judged sluggish: {other:?}"),
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        };
        assert_eq!(verdict.why, health::Why::OwnRtt, "{verdict:?}");
        let other = judged_of(&r.on_m, &host).expect("m lost its session to the host");
        assert_ne!(other.health, health::Health::Sluggish, "the host on a clean path: {other:?}");
        eprintln!("slow relay: {}", verdict.reason);
        // What the attendance loop would log and write, from the same figures.
        let (entries, changes) = health::Nodes::default().tick(Instant::now(), &id('m'), &r.on_m.sessions(), &[]);
        for change in &changes {
            eprintln!("slow relay, said: {}", change.said());
        }
        eprintln!("slow relay, summed: {}", health::summary(&entries));
        let relay = entries.iter().find(|entry| entry.node == health::Node::Relay).expect("no entry for the relay");
        eprintln!("slow relay, stats: {}", health::stats(relay));
        assert_eq!(relay.shown, health::Health::Sluggish);
    }

    /// How long the relay below gives its sessions once it says it is going.
    const DRAIN: Duration = Duration::from_secs(3);

    /// A relay that says it is going away, as ours does when it is stopped:
    /// our media moves to the host while the relay still serves, so the
    /// viewer sees no gap across the relay's deadline, and no withdrawal.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_relay_going_away_moves_our_media_before_it_closes() {
        let relay = Meeting::start().await;
        let host = hosted(relay.url()).await;
        let targets = || vec![relay_at(relay.url()), host_at('c', at(host.port))];
        let on_m = Arc::new(PeerStats::default());
        let outbound = crate::net::testing::relaying();
        let mut camera = camera("m", &outbound);
        let _m = joined_asking("m", targets(), client(), on_m.clone(), outbound, camera.keyframe.clone());
        let v = joined("v", targets(), client(), Arc::new(PeerStats::default()), crate::net::testing::relaying());
        let (_reading, _tiles, arrivals) = viewing("v", &v.inbound);
        camera.turn_on();
        arrivals.more(30, "no video through the relay").await;
        routed(&v.inbound, &camera_path("m"), Through::Relay, "m never arrived through the relay").await;
        tokio::time::sleep(Duration::from_secs(1)).await;
        let (_watching, retracted) = retractions(&v.inbound, &camera_path("m"));
        let said = Instant::now();
        for session in relay.sessions.lock().unwrap().iter() {
            let _ = session.goaway(moq_net::goaway::Goaway::new().with_timeout(Some(DRAIN)));
        }
        while sending_through_relay(&on_m) {
            assert!(said.elapsed() < Duration::from_millis(500), "m's media was still on the relay {:?} after it said it was going", said.elapsed());
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let moved = said.elapsed();
        tokio::time::sleep_until((said + DRAIN + Duration::from_secs(2)).into()).await;
        let gap = arrivals.longest_gap(said);
        // The relay closes at its deadline, the last withdrawal there is.
        past_the_grace(said + DRAIN).await;
        arrivals.more(10, "video stopped after the relay went").await;
        eprintln!("going away: moved in {moved:?}, gap {gap:?}, {} withdrawals", count(&retracted));
        assert_eq!(arrivals.left(), 0, "the viewer's tile for m left");
        assert_eq!(count(&retracted), 0, "the viewer's path to m was withdrawn");
        assert!(gap < SWITCH, "video was gone {gap:?} across the relay going away");
    }

    /// The host itself: its relay goes silent while its guests are heard,
    /// and it leaves the relay too, a second after its members do, and
    /// carries on hosting.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_host_leaves_a_silent_relay_while_its_guests_are_heard() {
        let relay = Meeting::older().await;
        let to_relay = Path::to(relay.port).await;
        let host = hosted(to_relay.url()).await;
        let _m = member("m", vec![relay_at(to_relay.url()), host_at('c', at(host.port))]);
        becomes(&host.origin, &camera_path("m"), true).await;
        tokio::time::sleep(Duration::from_secs(1)).await;
        let cut = Instant::now();
        to_relay.set(DROP);
        let deadline = cut + Duration::from_secs(8);
        while host.local.sending() != Some(super::super::super::arrival::Sending::Guests) {
            assert!(Instant::now() < deadline, "the host never left the silent relay");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        // Measured from the cut; the host's last byte from an idle relay
        // came up to a keep-alive before it.
        let took = cut.elapsed();
        let limit = quiet::QUIET_QUIC + quiet::HOSTING_EXTRA;
        assert!(took >= limit - quiet::KEEP_ALIVE - Duration::from_millis(250), "the host left after only {took:?}");
        assert!(took < limit + Duration::from_millis(1500), "the host took {took:?} to leave");
        eprintln!("host left the relay after {took:?}");
    }

    /// The longest a frame may be late while nothing that carries it changes:
    /// a frame is due every 33 ms, and a debug build on a busy machine is
    /// late now and then.
    const STEADY: Duration = Duration::from_millis(500);

    /// The host goes while the relay carries everyone: the member's spare on
    /// it closes, and viewers, who never used it, see nothing change.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_host_that_stops_while_the_relay_carries_changes_nothing_for_viewers() {
        let mut w = moving().await;
        w.camera.turn_on();
        w.arrivals.more(30, "no video through the relay").await;
        let (_watching, retracted) = retractions(&w.v.inbound, &camera_path("m"));
        let stopped = Instant::now();
        drop(w.room._to_relay);
        w.room.host.stop().await;
        w.arrivals.more(60, "video stopped when the host did").await;
        let gap = w.arrivals.longest_gap(stopped);
        assert_eq!(count(&retracted), 0, "the viewer lost m");
        assert!(gap < STEADY, "video was gone {gap:?} when an unused host stopped");
        routed(&w.v.inbound, &camera_path("m"), Through::Relay, "m no longer comes through the relay").await;
    }

    /// Reads `path`'s video at `origin` for as long as it is there, asking
    /// again when a read ends, as a viewer does.
    fn reading(origin: &moq_net::origin::Producer, path: String) -> Abort {
        let consumer = origin.consume();
        Abort(tokio::spawn(async move {
            loop {
                if let Ok(broadcast) = consumer.request(path.as_str(), None).await {
                    if let Ok(track) = broadcast.track("video") {
                        if let Ok(mut subscriber) = track.subscribe(None).await {
                            while let Ok(Some(mut group)) = subscriber.recv_group().await {
                                while let Ok(Some(_)) = group.read_frame().await {}
                            }
                        }
                    }
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        }))
    }

    /// Bytes a second a host receives over every session it accepted,
    /// measured over `over`: what its guests upload to it.
    async fn received(host: &Meeting, over: Duration) -> u64 {
        rate(over, || host.sessions.lock().unwrap().iter().map(|session| session.stats().bytes_received.unwrap_or(0)).sum()).await
    }

    /// Bytes a second a connection sends, measured over `over`.
    async fn sent(connection: &moq_tokio::Connecting, over: Duration) -> u64 {
        let monitor = connection.monitor();
        rate(over, || monitor.stats().and_then(|stats| stats.bytes_sent).unwrap_or(0)).await
    }

    /// How often a session's counters are sampled while someone reads them
    /// (moq-net's `POLL_INTERVAL`, read in its source), and a margin.
    const SAMPLED: Duration = Duration::from_millis(150);

    /// The rate of a byte counter over `over`.
    ///
    /// **A session's counters are a sample, taken when they are asked for.**
    /// A read returns the last sample and asks for the next, and sampling
    /// pauses once nobody has asked for a while. So the first read after a
    /// pause is as old as the last read before it: read once at each end, a
    /// window measured what the counters did since the previous measurement,
    /// seconds earlier, rather than over `over`. After a relay stop that
    /// counted the half-second before the spare carried, and the rate came out
    /// at half the stream. Asked for throughout instead, both ends are at most
    /// one sample old.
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

    /// What the member sends: 2000 bytes every 20 ms, 100 kB/s.
    const FRAME: usize = 2000;

    /// Well below the member's stream: keep-alives, announcements and the
    /// acknowledgements of what the host itself reads.
    const IDLE: u64 = 10_000;

    /// With everything healthy nobody pulls through a spare: the member, the
    /// host and a viewer all read the member, all through the relay. The
    /// spare session's upload (what the host receives from its guests) and
    /// the bridging host's upload to the relay stay at keep-alive level. Then
    /// the relay stops and the same measure carries the stream, which shows
    /// the spare was there all along.
    async fn nobody_pulls_the_spare_while_everything_is_healthy(relay: Meeting) {
        let room = bridged_to(relay).await;
        let _m = member_sending("m", room.targets(), client(), Arc::new(PeerStats::default()), crate::net::testing::relaying(), FRAME);
        let v = joined("v", room.targets(), client(), Arc::new(PeerStats::default()), crate::net::testing::relaying());
        let _v_reads = reading(&v.inbound, camera_path("m"));
        let _host_reads = reading(&room.host.origin, camera_path("m"));
        routed(&v.inbound, &camera_path("m"), Through::Relay, "v never had m through the relay").await;
        routed(&room.host.origin, &camera_path("m"), Through::Relay, "the host never had m through the relay").await;
        tokio::time::sleep(Duration::from_millis(1500)).await;

        let spare = received(&room.host, Duration::from_secs(1)).await;
        let bridging = sent(&room._to_relay, Duration::from_secs(1)).await;
        assert!(spare < IDLE, "the spare session uploads {spare} B/s with the relay up");
        assert!(bridging < IDLE, "the host uploads {bridging} B/s to the relay with the relay up");

        room.relay.stop().await;
        routed(&room.host.origin, &camera_path("m"), Through::Host, "the host had no spare of m to fall back on").await;
        tokio::time::sleep(Duration::from_millis(500)).await;
        let carrying = received(&room.host, Duration::from_secs(1)).await;
        assert!(carrying > IDLE * 5, "the spare carried only {carrying} B/s once the relay was gone");
    }


    #[tokio::test(flavor = "multi_thread")]
    async fn nobody_pulls_the_spare_while_everything_is_healthy_on_a_lite07_relay() {
        nobody_pulls_the_spare_while_everything_is_healthy(Meeting::start().await).await;
    }

    /// The host itself, when the relay stops: a guest reading the host's own
    /// video, and the host reading a member, both carry on with no leave and
    /// no withdrawal. The host needs no spare of its own (it offers on every
    /// session already); what it reads of the member is carried across to
    /// the member's spare on it.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_hosts_own_video_and_its_view_of_a_member_carry_on_when_the_relay_stops() {
        let room = bridged().await;
        let shared = room.host.origin.clone();
        let mut own = camera("h", &shared);
        let outbound = crate::net::testing::relaying();
        let mut theirs = camera("m", &outbound);
        let _m = joined_asking("m", room.targets(), client(), Arc::new(PeerStats::default()), outbound, theirs.keyframe.clone());
        let v = joined("v", room.targets(), client(), Arc::new(PeerStats::default()), crate::net::testing::relaying());
        let (_v_reading, _v_tiles, of_host) = viewing_of("v", &v.inbound, Some("h"));
        let (_h_reading, _h_tiles, of_member) = viewing_of("h", &shared, Some("m"));
        own.turn_on();
        theirs.turn_on();
        of_host.more(30, "no video from the host").await;
        of_member.more(30, "the host saw no video from m").await;
        routed(&v.inbound, &camera_path("h"), Through::Relay, "v never had the host through the relay").await;
        routed(&shared, &camera_path("m"), Through::Relay, "the host never had m through the relay").await;
        let (_watching_host, host_left) = retractions(&v.inbound, &camera_path("h"));
        let (_watching_member, member_left) = retractions(&shared, &camera_path("m"));

        let stopped = Instant::now();
        room.relay.stop().await;
        of_host.more(75, "the host's video stopped when the relay did").await;
        of_member.more(75, "the host's view of m stopped when the relay did").await;
        let (host_gap, member_gap) = (of_host.longest_gap(stopped), of_member.longest_gap(stopped));
        past_the_grace(stopped + Duration::from_millis(500)).await;
        of_host.more(10, "the host's video stopped after the relay did").await;
        of_member.more(10, "the host's view of m stopped after the relay did").await;
        eprintln!(
            "relay stopped under the host: host's video gap {host_gap:?}, its view of m {member_gap:?}, {} and {} withdrawals",
            count(&host_left),
            count(&member_left)
        );
        assert_eq!(of_host.left(), 0, "the viewer's tile for the host left");
        assert_eq!(of_member.left(), 0, "the host's tile for m left");
        assert_eq!(count(&host_left) + count(&member_left), 0, "a path was withdrawn");
        assert!(host_gap < SWITCH, "the host's video was gone {host_gap:?}");
        assert!(member_gap < SWITCH, "the host's view of m was gone {member_gap:?}");
    }

    /// Hosting switched off and on again in the same call opens the room's
    /// door again: a guest holding it gets in, one without it is turned away,
    /// at most one accept loop is ever open, and a guest turned away by the
    /// switch is gone from the host. A guest's broadcast came in on no
    /// session of the host's that names itself, which is how the host reads
    /// it as direct (`arrival`).
    #[tokio::test(flavor = "multi_thread")]
    async fn hosting_switched_off_and_on_again_lets_guests_in_again() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use super::super::{Served, keep_hosting};

        /// One open accept loop, counted until it is dropped.
        struct Open(Arc<AtomicUsize>);
        impl Drop for Open {
            fn drop(&mut self) {
                self.0.fetch_sub(1, Ordering::SeqCst);
            }
        }

        crypto();
        let shared = crate::net::testing::relaying();
        let local = Arc::new(PeerStats::default());
        local.set_host_rooms(true);
        let hosting = door::Hosting::open("team".to_string()).unwrap();
        let offer = hosting.offer(shared.node().get());
        let open_now = Arc::new(AtomicUsize::new(0));
        let opened = Arc::new(AtomicUsize::new(0));
        let port = Arc::new(std::sync::Mutex::new(0u16));
        let open = {
            let (shared, open_now, opened, port) = (shared.clone(), open_now.clone(), opened.clone(), port.clone());
            move || {
                let (shared, hosting, open_now, opened, port) =
                    (shared.clone(), hosting.clone(), open_now.clone(), opened.clone(), port.clone());
                async move {
                    let mut config = moq_tokio::server::Config::default();
                    config.listen.bind = Some(moq_tokio::listen::Bind::Addr(([127, 0, 0, 1], 0).into()));
                    config.listen.tls.generate = vec!["localhost".to_string()];
                    config.publisher = Some(shared.consume());
                    config.subscriber = Some(shared.clone());
                    let server = config.init().ok()?.bind().await.ok()?;
                    *port.lock().unwrap() = server.local_addr()?.port();
                    let offer = hosting.offer(shared.node().get());
                    let (accepting, events) = accept(server, Some(hosting), None, Arc::new(Metrics::default()), None, None);
                    opened.fetch_add(1, Ordering::SeqCst);
                    open_now.fetch_add(1, Ordering::SeqCst);
                    let counted = Open(open_now);
                    let accepting = Abort(tokio::spawn(async move {
                        let _held = (accepting, counted);
                        std::future::pending::<()>().await
                    }));
                    Some(Served { accepting, events, offer })
                }
            }
        };
        let open_first = open.clone();
        let first = open_first().await.expect("the first door opens");
        let _hosting = Abort(tokio::spawn(keep_hosting(local.clone(), None, first, open)));

        // Until what the switch asks for is what is served, and said.
        let settles = |on: bool, times: usize| {
            let (local, open_now, opened) = (local.clone(), open_now.clone(), opened.clone());
            async move {
                tokio::time::timeout(WITHIN, async {
                    while local.offer().is_some() != on
                        || open_now.load(Ordering::SeqCst) != usize::from(on)
                        || opened.load(Ordering::SeqCst) != times
                    {
                        tokio::time::sleep(Duration::from_millis(20)).await;
                    }
                })
                .await
                .unwrap_or_else(|_| panic!("never settled {}", if on { "on" } else { "off" }));
            }
        };
        settles(true, 1).await;
        assert_eq!(local.offer(), Some(offer.clone()));
        for times in [2, 3] {
            local.set_host_rooms(false);
            settles(false, times - 1).await;
            assert!(!local.hosting(), "our own entry stops saying so");
            local.set_host_rooms(true);
            settles(true, times).await;
            assert!(local.hosting(), "and says so again");
        }
        // The same room's door, every time, so its members' saved invites work.
        assert_eq!(local.offer(), Some(offer.clone()));

        let at_door = |door: Option<&str>| {
            let mut url = at(*port.lock().unwrap());
            if let Some(door) = door {
                url.set_query(Some(&format!("{}={door}", door::PARAM)));
            }
            url
        };
        let wrong = door::fresh().unwrap();
        let w = member("w", vec![relay_at(at_door(Some(&wrong)))]);
        let ended = tokio::time::timeout(WITHIN, w.ended).await.expect("ended in time").expect("an ending");
        assert_eq!(ended, TURNED_AWAY, "{ended}");
        let _g = member("g", vec![relay_at(at_door(Some(&offer.door)))]);
        becomes(&shared, &camera_path("g"), true).await;
        let route = route_within(&shared, &camera_path("g")).await.expect("the guest's camera has a route");
        assert_eq!(route.peer_node(), None, "a guest's route names no session of ours");

        local.set_host_rooms(false);
        settles(false, 3).await;
        // Polled, not awaited as an update: the session can be gone before a
        // watcher would be listening for its retraction.
        let gone = Instant::now();
        while heard_within(&shared, &camera_path("g"), Duration::from_millis(200)).await {
            assert!(gone.elapsed() < WITHIN, "the guest was never turned away");
        }
    }

    /// A camera of `me`'s on `origin`, a small frame every 20 ms.
    fn publishing(me: &str, origin: &moq_net::origin::Producer) -> (moq_net::origin::Route, Abort) {
        let camera = origin.route(camera_path(me), moq_net::origin::RouteOptions::hidden()).unwrap();
        let mut track = camera.broadcast().create_track("video", crate::net::testing::millis()).unwrap();
        camera.announce().unwrap();
        let writing = Abort(tokio::spawn(async move {
            for n in 0u64.. {
                if track.write_frame(moq_net::frame::Frame::new(moq_net::Timestamp::from_millis(n * 20).unwrap(), vec![0u8; 100])).is_err() {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }));
        (camera, writing)
    }

    /// How long each of some paths has gone unannounced at one origin, at
    /// most, from when they were all first there: what the attendance loop
    /// takes for a leave once it outlasts the grace.
    struct Absences {
        gaps: Arc<std::sync::Mutex<Gaps>>,
        _watching: Abort,
    }

    /// Each path's withdrawal in progress, if any, and its longest yet.
    type Gaps = std::collections::HashMap<String, (Option<Instant>, Duration)>;

    impl Absences {
        /// Waits until every one of `paths` is announced at `origin`, then
        /// watches them.
        async fn of(origin: &moq_net::origin::Producer, paths: &[String], what: &str) -> Absences {
            for path in paths {
                assert!(heard_within(origin, path, Duration::from_secs(10)).await, "{what}: {path} never arrived");
            }
            let gaps: Gaps = paths.iter().map(|path| (path.clone(), (None, Duration::ZERO))).collect();
            let gaps = Arc::new(std::sync::Mutex::new(gaps));
            let writing = gaps.clone();
            let mut announced = origin.consume().announced();
            let watching = Abort(tokio::spawn(async move {
                while let Some(update) = announced.next().await {
                    let mut gaps = writing.lock().unwrap();
                    let Some((path, present)) = crate::net::testing::listed(&update) else { continue };
                    let Some((since, longest)) = gaps.get_mut(path) else { continue };
                    match (present, *since) {
                        (true, Some(at)) => {
                            *longest = (*longest).max(at.elapsed());
                            *since = None;
                        }
                        (false, None) => *since = Some(Instant::now()),
                        _ => {}
                    }
                }
            }));
            Absences { gaps, _watching: watching }
        }

        /// Each path that has been gone for `limit` or longer, and for how long.
        fn over(&self, limit: Duration) -> Vec<(String, Duration)> {
            let gaps = self.gaps.lock().unwrap();
            let mut over: Vec<(String, Duration)> = gaps
                .iter()
                .map(|(path, (since, longest))| (path.clone(), (*longest).max(since.map(|at| at.elapsed()).unwrap_or_default())))
                .filter(|(_, gap)| *gap >= limit)
                .collect();
            over.sort();
            over
        }
    }

    /// Everyone's camera but `me`'s, of `everyone`.
    fn others(me: &str, everyone: &[&str]) -> Vec<String> {
        everyone.iter().filter(|who| **who != me).map(|who| camera_path(who)).collect()
    }

    /// Two hosts that know each other from the start, each with a guest who
    /// knows only that host, all on the relay. The relay stops: the two hosts'
    /// session to each other carries each side's guest across, and nobody is
    /// gone from anybody's view for as long as a leave takes.
    #[tokio::test(flavor = "multi_thread")]
    async fn two_hosts_that_know_each_other_keep_the_room_whole_when_the_relay_stops() {
        let relay = Meeting::older().await;
        let p = hosted_as('c', vec![relay_at(relay.url())]).await;
        let h = hosted_as('h', vec![relay_at(relay.url()), host_at('c', at(p.port))]).await;
        let _p_camera = publishing("p", &p.origin);
        let _h_camera = publishing("h", &h.origin);
        let a = member("a", vec![relay_at(relay.url()), host_at('c', at(p.port))]);
        let b = member("b", vec![relay_at(relay.url()), host_at('h', at(h.port))]);
        let everyone = ["a", "b", "p", "h"];
        let views = [
            Absences::of(&a.inbound, &others("a", &everyone), "a").await,
            Absences::of(&b.inbound, &others("b", &everyone), "b").await,
            Absences::of(&p.origin, &others("p", &everyone), "p").await,
            Absences::of(&h.origin, &others("h", &everyone), "h").await,
        ];
        // Every spare offered and every route ranked.
        tokio::time::sleep(Duration::from_secs(1)).await;
        let stopped = Instant::now();
        relay.stop().await;
        past_the_grace(stopped + Duration::from_secs(1)).await;
        for (who, view) in everyone.iter().zip(&views) {
            let gone = view.over(super::super::super::grace::GRACE);
            assert!(gone.is_empty(), "{who} lost {gone:?}");
        }
    }

    /// Waits until `local` says it holds a session to every one of `hosts`
    /// (`held`), or to none of them.
    async fn holding(local: &PeerStats, hosts: &[char], held: bool, what: &str) {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let now = local.held();
            if hosts.iter().all(|c| now.contains(&id(*c)) == held) {
                return;
            }
            assert!(Instant::now() < deadline, "{what}: holding {now:?}");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    /// Tells a join that each of `hosts`, a letter and a port, hosts the room.
    fn tell(learn: &futures_channel::mpsc::UnboundedSender<Learned>, hosts: &[(char, u16)]) {
        for (c, port) in hosts {
            let _ = learn.unbounded_send(Learned::Host(host_at(*c, at(*port))));
        }
    }

    /// The fault as it was seen: two hosts, and two guests on the relay, who
    /// all hear of both hosts during the call rather than at join. The relay
    /// stops: the higher host has dialled the lower, each guest holds both,
    /// everyone's media meets at the lower host, and nobody is gone from
    /// anybody's view for as long as a leave takes. Before hosts were dialled
    /// as they were heard of, this split the room.
    #[tokio::test(flavor = "multi_thread")]
    async fn two_hosts_heard_of_during_the_call_keep_the_room_whole_when_the_relay_stops() {
        let lost = two_hosts_and_two_guests_through_a_relay_stop(true).await;
        assert!(lost.is_empty(), "{lost:?}");
    }

    /// The control: the same room, nobody told of the hosts, so nobody
    /// dials them and the stop splits it. Without this the check above could
    /// pass by seeing no loss at all.
    #[tokio::test(flavor = "multi_thread")]
    async fn two_hosts_nobody_is_told_of_split_the_room_when_the_relay_stops() {
        let lost = two_hosts_and_two_guests_through_a_relay_stop(false).await;
        assert!(!lost.is_empty(), "nobody lost anybody, so the check cannot see a split");
    }

    /// Two hosts and two guests, all on the relay alone at join, each told
    /// of both hosts (`told`) during the call; then the relay stops. Who lost
    /// whom for as long as a leave takes.
    async fn two_hosts_and_two_guests_through_a_relay_stop(told: bool) -> Vec<String> {
        use super::super::super::arrival::Sending;
        let relay = Meeting::older().await;
        let p = hosted_as('c', vec![relay_at(relay.url())]).await;
        let h = hosted_as('e', vec![relay_at(relay.url())]).await;
        let _p_camera = publishing("p", &p.origin);
        let _h_camera = publishing("h", &h.origin);
        let (on_a, on_b) = (Arc::new(PeerStats::default()), Arc::new(PeerStats::default()));
        let a = member_as("a", vec![relay_at(relay.url())], client(), on_a.clone());
        let b = member_as("b", vec![relay_at(relay.url())], client(), on_b.clone());
        let everyone = ["a", "b", "p", "h"];
        let views = [
            Absences::of(&a.inbound, &others("a", &everyone), "a").await,
            Absences::of(&b.inbound, &others("b", &everyone), "b").await,
            Absences::of(&p.origin, &others("p", &everyone), "p").await,
            Absences::of(&h.origin, &others("h", &everyone), "h").await,
        ];
        if told {
            let hosts = [('c', p.port), ('e', h.port)];
            for learn in [&a.learn, &b.learn, &p.learn, &h.learn] {
                tell(learn, &hosts);
            }
            holding(&on_a, &['c', 'e'], true, "a never dialled both hosts").await;
            holding(&on_b, &['c', 'e'], true, "b never dialled both hosts").await;
            holding(&h.local, &['c'], true, "the higher host never dialled the lower").await;
        }
        // Spares offered, routes ranked.
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert!(!p.local.held().contains(&id('e')), "the lower host dialled the higher too");

        let stopped = Instant::now();
        relay.stop().await;
        past_the_grace(stopped + Duration::from_secs(1)).await;
        let mut lost = Vec::new();
        for (who, view) in everyone.iter().zip(&views) {
            let gone = view.over(super::super::super::grace::GRACE);
            if !gone.is_empty() {
                lost.push(format!("{who} lost {gone:?}"));
            }
        }
        if told {
            assert_eq!(on_a.sending(), Some(Sending::Host(id('c'))), "a's media is not at the lower host");
            assert_eq!(on_b.sending(), Some(Sending::Host(id('c'))), "b's media is not at the lower host");
        }
        lost
    }

    /// A guest as a call wires one, on the relay alone at join: its presence
    /// said, everyone's read, and each host it hears of told to its join,
    /// dialled at the port `hosts` gives that host's id. Counts the leaves
    /// told to the join.
    struct Guest {
        member: Member,
        local: Arc<PeerStats>,
        lefts: Arc<std::sync::atomic::AtomicUsize>,
        _control: moq_net::origin::Route,
        _announcing: Abort,
        _attending: Abort,
        _forwarding: Abort,
    }

    fn guest_hearing(me: &str, relay: url::Url, hosts: Vec<(String, u16)>) -> Guest {
        use super::super::{Dial, RoomNews};
        let local = Arc::new(PeerStats::default());
        let outbound = crate::net::testing::relaying();
        let (control, announcing) = saying(me, &outbound, &local);
        let member = member_from(me, vec![relay_at(relay)], client(), local.clone(), outbound);
        let (to, mut from) = futures_channel::mpsc::unbounded::<Learned>();
        let lefts = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let (counting, learn) = (lefts.clone(), member.learn.clone());
        let forwarding = Abort(tokio::spawn(async move {
            while let Some(learned) = from.next().await {
                if matches!(learned, Learned::Left(_)) {
                    counting.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                }
                let _ = learn.unbounded_send(learned);
            }
        }));
        let ports: std::collections::HashMap<String, u16> = hosts.into_iter().collect();
        let locate = move |known: &door::Known| {
            let mut url = at(*ports.get(&known.id)?);
            url.query_pairs_mut().append_pair(door::PARAM, &known.door);
            Some(Target {
                way: Way::Host(known.id.clone()),
                url,
            })
        };
        let news = RoomNews {
            room: "team".to_string(),
            to: futures_channel::mpsc::unbounded().0,
            main: at(0),
            me: me.to_string(),
            passed: Arc::default(),
            dial: Some(Dial {
                to,
                locate: Arc::new(locate),
            }),
        };
        let attending = attending_with(me, &member.inbound, &member.ways, &local, Some(news));
        Guest {
            member,
            local,
            lefts,
            _control: control,
            _announcing: announcing,
            _attending: attending,
            _forwarding: forwarding,
        }
    }

    /// A host that says so in presence, with a camera of its own.
    struct Saying {
        host: Hosted,
        _control: moq_net::origin::Route,
        _announcing: Abort,
        _camera: (moq_net::origin::Route, Abort),
    }

    async fn saying_host(me: char, relay: url::Url) -> Saying {
        let host = hosted_as(me, vec![relay_at(relay)]).await;
        let (control, announcing) = saying(&id(me), &host.origin, &host.local);
        let camera = publishing(&id(me), &host.origin);
        Saying {
            host,
            _control: control,
            _announcing: announcing,
            _camera: camera,
        }
    }

    /// One host, and two guests who joined on the relay alone before it
    /// said it hosts: each hears it in presence and dials it then. The relay
    /// stops: the guests still see the host and each other. And the bounce
    /// of the host's presence that the stop makes is not a leave, so each
    /// guest keeps its session to the host. Before hosts were dialled as they
    /// were heard of, both guests were cut off.
    #[tokio::test(flavor = "multi_thread")]
    async fn guests_who_hear_of_a_host_during_the_call_keep_it_when_the_relay_stops() {
        let relay = Meeting::older().await;
        let h = saying_host('e', relay.url()).await;
        let hosts = || vec![(id('e'), h.host.port)];
        let g = guest_hearing("g", relay.url(), hosts());
        let m = guest_hearing("m", relay.url(), hosts());
        let host = id('e');
        let g_view = Absences::of(&g.member.inbound, &[camera_path(&host), camera_path("m")], "g").await;
        let h_view = Absences::of(&h.host.origin, &[camera_path("g"), camera_path("m")], "the host").await;
        holding(&g.local, &['e'], true, "g never dialled the host it heard of").await;
        holding(&m.local, &['e'], true, "m never dialled the host it heard of").await;
        tokio::time::sleep(Duration::from_secs(1)).await;

        let stopped = Instant::now();
        relay.stop().await;
        past_the_grace(stopped + Duration::from_secs(1)).await;
        let gone = g_view.over(super::super::super::grace::GRACE);
        assert!(gone.is_empty(), "g lost {gone:?}");
        let gone = h_view.over(super::super::super::grace::GRACE);
        assert!(gone.is_empty(), "the host lost {gone:?}");
        for guest in [&g, &m] {
            assert_eq!(count(&guest.lefts), 0, "a bounce was told as a leave");
            assert!(guest.local.held().contains(&host), "a guest let go of the host after a bounce");
        }
    }

    /// A host that stops hosting during the call: its presence says so, and
    /// each guest that dialled it hangs that session up, while the room goes
    /// on through the relay with nobody gone.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_host_that_stops_hosting_is_hung_up_and_nobody_leaves() {
        let relay = Meeting::older().await;
        let h = saying_host('e', relay.url()).await;
        let mut g = guest_hearing("g", relay.url(), vec![(id('e'), h.host.port)]);
        let host = id('e');
        let view = Absences::of(&g.member.inbound, &[camera_path(&host)], "g").await;
        holding(&g.local, &['e'], true, "g never dialled the host it heard of").await;
        tokio::time::sleep(Duration::from_secs(1)).await;
        h.host.local.set_offer(None);
        holding(&g.local, &['e'], false, "g kept its session to a host that stopped hosting").await;
        // From the hang-up itself, which comes an overlap after the session
        // is let go: a loss it caused for good has outlasted the grace by then.
        past_the_grace(Instant::now() + MOVE_OVERLAP).await;
        let gone = view.over(super::super::super::grace::GRACE);
        assert!(gone.is_empty(), "g lost {gone:?}");
        assert!(g.member.ended.try_recv().is_err(), "the join ended");
    }

    /// A host heard of with a door it does not open: turned away, the call
    /// goes on through the relay, and no session to it is held. Heard again
    /// with its own door, it is dialled.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_host_heard_of_with_the_wrong_door_is_turned_away_and_dialled_again_with_the_right_one() {
        let relay = Meeting::older().await;
        let door = door::Hosting::open("team".to_string()).unwrap();
        let right = door.offer(1).door;
        let h = hosted_behind('e', vec![relay_at(relay.url())], Some(door)).await;
        let local = Arc::new(PeerStats::default());
        let mut g = member_as("g", vec![relay_at(relay.url())], client(), local.clone());
        becomes(&h.origin, &camera_path("g"), true).await;
        let behind = |door: &str| {
            let mut url = at(h.port);
            url.query_pairs_mut().append_pair(door::PARAM, door);
            host_at('e', url)
        };
        let _ = g.learn.unbounded_send(Learned::Host(behind(&door::fresh().unwrap())));
        let until = Instant::now() + Duration::from_secs(3);
        while Instant::now() < until {
            assert!(!local.held().contains(&id('e')), "a session held through the wrong door");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert!(g.ended.try_recv().is_err(), "the join ended when a host turned it away");
        let _ = g.learn.unbounded_send(Learned::Host(behind(&right)));
        holding(&local, &['e'], true, "the host was not dialled with its own door").await;
    }

    /// Every join now goes through the set, the relay alone when no hosts
    /// are known. What the relay is offered by such a join, beside a join
    /// wired as one was before: the same broadcasts, nothing else, at the
    /// same price.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_join_of_the_relay_alone_offers_it_the_same_broadcasts_at_the_same_price_as_a_plain_join() {
        let relay = Meeting::older().await;
        let through_set = crate::net::testing::relaying();
        let _set = member_from("s", vec![relay_at(relay.url())], client(), Arc::new(PeerStats::default()), through_set.clone());
        let plain = crate::net::testing::relaying();
        let _camera = publishing("p", &plain);
        let _plain = client()
            .with_publisher(plain.consume())
            .with_subscriber(crate::net::testing::relaying())
            .connect(relay.url());
        let (s, p) = (camera_path("s"), camera_path("p"));
        becomes(&relay.origin, &s, true).await;
        becomes(&relay.origin, &p, true).await;
        // Nothing else is offered: only what each publishes.
        let mut announced = relay.origin.consume().announced();
        let mut paths = Vec::new();
        while let Ok(Some(update)) = tokio::time::timeout(Duration::from_millis(500), announced.next()).await {
            if let Some((path, true)) = crate::net::testing::listed(&update) {
                paths.push(path.to_string());
            }
        }
        paths.sort();
        assert_eq!(paths, [p.clone(), s.clone()]);
        let by_set = route_within(&relay.origin, &s).await.expect("the set's route");
        let by_plain = route_within(&relay.origin, &p).await.expect("the plain route");
        let _ = (&through_set, &plain);
        assert_eq!(by_set.cost(), by_plain.cost(), "{by_set:?} beside {by_plain:?}");
    }

    /// A session to nowhere, as a dial makes one: what `reconcile` is
    /// handed in a test that counts dials rather than making them.
    fn nowhere(down: &Reserved) -> Session {
        let connection = client().connect(down.url());
        Session {
            _running: Abort(tokio::spawn(std::future::pending())),
            bandwidth: connection.send_bandwidth(),
            down: connection.recv_bandwidth(),
            monitor: connection.monitor(),
            _entered: Arc::new(super::super::super::arrival::Ways::default()).enter(connection.peer_node(), Way::Main),
            connection,
        }
    }

    /// A host whose door changes again and again while its session is not
    /// up: the list of sessions stays as long as the most held at once, no
    /// retired slot keeps a session, offer or gate once its overlap is over,
    /// and a burst of doors within the settle dials once.
    #[tokio::test(flavor = "multi_thread")]
    async fn many_doors_for_one_host_keep_the_set_bounded_and_dial_once_per_settle() {
        let down = Reserved::new();
        let outbound = crate::net::testing::relaying();
        let new = |target| super::Member::new(target, false, &outbound);
        let mut members = vec![new(relay_at(down.url()))];
        let mut hosts = Hosts::default();
        let mut quiet = Quiet::default();
        let dials = std::cell::Cell::new(0usize);
        let mut dial = |_: usize, _: &super::Member| {
            dials.set(dials.get() + 1);
            nowhere(&down)
        };
        let door = |n: u32| {
            let mut url = down.url();
            url.set_query(Some(&format!("door={n:032x}")));
            host_at('a', url)
        };
        let start = Instant::now();
        for n in 0..30 {
            let now = start + (DOOR_SETTLE + MOVE_OVERLAP) * n;
            hosts.learn(Learned::Host(door(n)), now);
            reconcile(&mut members, &mut hosts, now, &new, &mut quiet, None, &mut dial);
        }
        assert_eq!(dials.get(), 30, "each settled door dialled once");
        assert!(members.len() <= 3, "{} slots for one host", members.len());
        // Past the last overlap, every retired slot has let go of all it held.
        tokio::time::sleep(MOVE_OVERLAP + Duration::from_millis(200)).await;
        for member in members.iter().filter(|member| member.state == State::Retired) {
            assert!(member.session.is_none() && member.offer.is_none() && member.gate.is_none(), "a retired slot keeps something live");
        }
        let live = members.iter().filter(|member| member.state != State::Retired && member.gate.is_some()).count();
        assert_eq!(live, 2, "the relay's gate and the host's");

        let burst = start + (DOOR_SETTLE + MOVE_OVERLAP) * 30;
        let before = dials.get();
        for n in 0..20 {
            let now = burst + Duration::from_millis(100) * n;
            hosts.learn(Learned::Host(door(100 + n)), now);
            reconcile(&mut members, &mut hosts, now, &new, &mut quiet, None, &mut dial);
        }
        assert_eq!(dials.get(), before + 1, "a burst dialled more than once");
        reconcile(&mut members, &mut hosts, burst + DOOR_SETTLE * 2, &new, &mut quiet, None, &mut dial);
        assert_eq!(dials.get(), before + 2, "the latest door of the burst was never dialled");
    }

    /// We announce a backup only while its session is live and has been for
    /// the hold, at the link we dialled: never one dialling, refused,
    /// resting, going away or let go, never the main relay or a host.
    #[tokio::test(flavor = "multi_thread")]
    async fn only_a_backup_live_for_the_hold_is_announced() {
        let outbound = crate::net::testing::relaying();
        let new = |target| super::Member::new(target, false, &outbound);
        let link = |name: &str| -> url::Url { format!("https://{name}.example.com/team?jwt=t").parse().unwrap() };
        let now = Instant::now() + HOLD * 4;
        let states = [
            State::Live(now - HOLD),
            State::Live(now - HOLD / 2),
            State::Dialing,
            State::Refused,
            State::Resting(now),
            State::Redialling,
            State::Draining,
            State::Retired,
        ];
        let mut members = vec![new(relay_at(link("main"))), new(host_at('h', link("host")))];
        members[0].state = State::Live(now - HOLD * 2);
        members[1].state = State::Live(now - HOLD * 2);
        for (n, state) in states.into_iter().enumerate() {
            let mut member = new(backup_at(link(&format!("b{n}"))));
            member.state = state;
            members.push(member);
        }
        assert_eq!(said_backups(&members, now), ["https://b0.example.com/team?jwt=t"]);
        assert!(said_backups(&members[..2], now).is_empty());
    }

    /// Backups added and removed mid-call, with dials counted: an added one
    /// is dialled once, a removed one is retired and its slot not reused
    /// before the overlap, a new link while up keeps the session and one
    /// while down is dialled, and more than the cap are never held.
    #[tokio::test(flavor = "multi_thread")]
    async fn backups_added_and_removed_mid_call_are_dialled_and_let_go_once() {
        let down = Reserved::new();
        let outbound = crate::net::testing::relaying();
        let new = |target| super::Member::new(target, false, &outbound);
        let main = down.url();
        let mut members = vec![new(relay_at(main.clone()))];
        let mut backups = Backups::new(members.iter().map(|member| member.target.clone()));
        let mut quiet = Quiet::default();
        let dials = std::cell::Cell::new(0usize);
        let mut dial = |_: usize, _: &super::Member| {
            dials.set(dials.get() + 1);
            nowhere(&down)
        };
        let link = |host: &str, token: &str| -> url::Url { format!("https://{host}/team?jwt={token}").parse().unwrap() };
        let tagged = |text: &str| backup::tag(&backup::identity(&text.parse().unwrap()));
        let held = |members: &[super::Member]| -> Vec<String> {
            let mut tags: Vec<String> = members
                .iter()
                .filter(|member| member.state != State::Retired)
                .filter_map(|member| match &member.target.way {
                    Way::Backup(tag) => Some(tag.clone()),
                    _ => None,
                })
                .collect();
            tags.sort();
            tags
        };
        let start = Instant::now();
        let mut pass = |members: &mut Vec<super::Member>, backups: &mut Backups, now: Instant| {
            reconcile_backups(members, backups, now, &new, &mut quiet, &mut dial)
        };

        backups.set(&main, &[link("b.example.com", "one")], start);
        assert!(pass(&mut members, &mut backups, start), "a backup added is a change");
        assert_eq!(dials.get(), 1);
        assert_eq!(held(&members), [tagged("https://b.example.com/team")]);
        assert!(!pass(&mut members, &mut backups, start), "and dialled once");
        assert_eq!(dials.get(), 1);

        backups.set(&main, &[], start);
        assert!(pass(&mut members, &mut backups, start), "a backup removed is a change");
        assert!(held(&members).is_empty());
        assert_eq!(members[1].state, State::Retired);

        // Added again within the overlap: a slot of its own, since the old
        // one still holds what it kept for the overlap.
        backups.set(&main, &[link("c.example.com", "one")], start);
        pass(&mut members, &mut backups, start);
        assert_eq!(members.len(), 3, "a retired slot was reused before its overlap");
        assert_eq!(dials.get(), 2);
        // Past the overlap, a retired slot is free for the next.
        let later = start + MOVE_OVERLAP;
        backups.set(&main, &[link("c.example.com", "one"), link("d.example.com", "one")], later);
        pass(&mut members, &mut backups, later);
        assert_eq!(members.len(), 3, "the free slot was not reused");
        assert_eq!(dials.get(), 3);

        // A new link for one whose session is up is kept for its next dial.
        let c = members.iter().position(|member| member.target.way == Way::Backup(tagged("https://c.example.com/team"))).unwrap();
        members[c].state = State::Live(later);
        let settled = later + DOOR_SETTLE;
        backups.set(&main, &[link("c.example.com", "two"), link("d.example.com", "one")], settled);
        pass(&mut members, &mut backups, settled);
        assert_eq!(dials.get(), 3, "a session that works was hung up for a new link");
        assert!(members[c].target.url.as_str().ends_with("jwt=one"));
        // Once it is down, the new link is dialled.
        members[c].state = State::Redialling;
        pass(&mut members, &mut backups, settled);
        assert_eq!(dials.get(), 4);
        assert!(members[c].target.url.as_str().ends_with("jwt=two"));
        assert_eq!(members[c].state, State::Dialing);

        // Never more than the cap, whatever is handed.
        let many: Vec<url::Url> = (0..9).map(|n| link(&format!("e{n}.example.com"), "x")).collect();
        backups.set(&main, &many, settled);
        pass(&mut members, &mut backups, settled);
        assert_eq!(held(&members).len(), backup::BACKUPS_KEPT);
        assert_eq!(members[0].target.way, Way::Main, "the main relay stays first and is never let go");
        assert_ne!(members[0].state, State::Retired);
        let tags = held(&members).join(" ");
        assert!(!tags.contains("example.com"));
    }

    /// The host carrying our media, with the relay gone, says a new door.
    /// The session it let us in with stays good, so it is kept: nobody there
    /// loses our media, and the new door waits for the next dial. This host
    /// still opens only its first door, so a session redialled with the new
    /// one would be turned away: hanging up the working one loses m.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_new_door_from_the_host_carrying_our_media_keeps_its_session() {
        use super::super::super::arrival::Sending;
        let relay = Meeting::older().await;
        let first = door::fresh().unwrap();
        let h = hosted_behind('e', vec![relay_at(relay.url())], Some(door::Hosting::with_door("team".to_string(), first.clone()))).await;
        let on_m = Arc::new(PeerStats::default());
        let m = member_as("m", vec![relay_at(relay.url())], client(), on_m.clone());
        let door = |door: &str| {
            let mut url = at(h.port);
            url.query_pairs_mut().append_pair(door::PARAM, door);
            host_at('e', url)
        };
        let _ = m.learn.unbounded_send(Learned::Host(door(&first)));
        holding(&on_m, &['e'], true, "m never dialled the host").await;
        tokio::time::sleep(Duration::from_secs(1)).await;
        relay.stop().await;
        let deadline = Instant::now() + WITHIN;
        while on_m.sending() != Some(Sending::Host(id('e'))) {
            assert!(Instant::now() < deadline, "m's media never moved to the host");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let view = Absences::of(&h.origin, &[camera_path("m")], "the host").await;
        let changed = Instant::now();
        let _ = m.learn.unbounded_send(Learned::Host(door(&door::fresh().unwrap())));
        past_the_grace(changed + MOVE_OVERLAP + Duration::from_secs(1)).await;
        let gone = view.over(super::super::super::grace::GRACE);
        assert!(gone.is_empty(), "the host lost {gone:?}");
        assert!(on_m.held().contains(&id('e')), "m hung up the host");
        assert_eq!(on_m.sending(), Some(Sending::Host(id('e'))));
    }

    /// A host heard of after the call was moved to it: dialled once, as the
    /// chosen host, not at the usual price and then again.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_host_heard_of_after_the_call_moved_to_it_is_dialled_once() {
        let room = bridged().await;
        let on_m = following();
        on_m.move_call(Some(id('c')), "m");
        let m = member_as("m", vec![relay_at(room.relay.url())], client(), on_m.clone());
        becomes(&room.relay.origin, &camera_path("m"), true).await;
        let _ = m.learn.unbounded_send(Learned::Host(host_at('c', room.host.url())));
        holding(&on_m, &['c'], true, "m never dialled the host the call is on").await;
        tokio::time::sleep(MOVE_OVERLAP + Duration::from_secs(1)).await;
        let dialled = room.host.sessions.lock().unwrap().len();
        assert_eq!(dialled, 1, "the host was dialled {dialled} times");
    }

    /// Two hosts and two guests holding sessions to both, as in a room where
    /// everyone heard of both hosts. The relay stops, the guests' media goes
    /// to the lower host, the relay comes back, and the guests' media moves
    /// back to it once it has held. The higher host, which reads the guests
    /// the way the call does, must still be getting every guest's frames
    /// well past that move. This stand-in relay follows route changes, and
    /// the room passes on it; stock moq-relay 0.14 does not (the test below).
    #[tokio::test(flavor = "multi_thread")]
    async fn a_second_host_keeps_seeing_the_guests_after_the_relay_comes_back() {
        use super::super::super::arrival::Sending;
        let relay = Meeting::older().await;
        let port = relay.port;
        let h = hosted_through('c', vec![relay_at(at(port))], None, patient_client()).await;
        let d = hosted_through('e', vec![relay_at(at(port)), host_at('c', at(h.port))], None, patient_client()).await;
        let targets = || vec![relay_at(at(port)), host_at('c', at(h.port)), host_at('e', at(d.port))];
        let mut guests = Vec::new();
        for me in ["a", "b"] {
            let local = Arc::new(PeerStats::default());
            let outbound = crate::net::testing::relaying();
            let mut camera = camera(me, &outbound);
            let member = joined_asking(me, targets(), patient_client(), local.clone(), outbound, camera.keyframe.clone());
            camera.turn_on();
            guests.push((me, local, camera, member));
        }
        let views: Vec<(&str, (Abort, Abort, Arrivals))> =
            ["a", "b"].into_iter().map(|who| (who, viewing_of(&id('e'), &d.origin, Some(who)))).collect();
        for (who, (_, _, arrivals)) in &views {
            arrivals.more(30, &format!("the second host never saw {who}")).await;
        }

        relay.stop().await;
        for (who, (_, _, arrivals)) in &views {
            arrivals.more(30, &format!("the second host lost {who} when the relay stopped")).await;
        }
        let relay = relay_again(port).await;
        let back = Instant::now();
        let deadline = Instant::now() + Duration::from_secs(15);
        for (me, local, _, _) in &guests {
            while local.sending() != Some(Sending::Relay) {
                assert!(Instant::now() < deadline, "{me}'s media never went back to the relay");
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        }
        // Well past the move, its overlap and the grace.
        tokio::time::sleep(MOVE_OVERLAP + super::super::super::grace::GRACE + Duration::from_secs(1)).await;
        // Frames still arriving, then no gap since the relay came back as
        // long as the one after which `follow` replaces a stranded read. Not
        // a count in a fixed window: that measures how fast a debug build on
        // a loaded machine encodes and decodes two cameras, not whether the
        // read is stranded. A stranded read either stays silent, failing the
        // wait, or is rescued only after a gap of at least `STALLED`, failing
        // the second check.
        let stalled = super::super::super::follow::STALLED;
        for (who, (_, _, arrivals)) in &views {
            arrivals.more(30, &format!("the second host stopped getting {who}'s frames after the guests moved back")).await;
            let gap = arrivals.longest_gap(back);
            eprintln!("{who}: longest gap since the relay came back {gap:?}");
            assert!(gap < stalled, "the second host went {gap:?} without {who}'s frames after the relay came back");
        }
        drop(relay);
    }

    /// Our relay (`vdr-relay`) run from its binary, for what only a real
    /// relay shows: `VDR_TEST_RELAY_BIN` names the binary, and the relay
    /// listens on `port` (QUIC on UDP, the certificate's fingerprint over
    /// HTTP on TCP) with a self-signed certificate.
    struct Process {
        child: std::process::Child,
    }

    /// Our relay's config file for `port`: open to every path, or asking the
    /// auth server on `auth` about every session. moq-relay's own format,
    /// which refuses a key it does not know and a wildcard prefix: the empty
    /// prefix is everything.
    fn relay_config(port: u16, auth: Option<u16>) -> String {
        let auth = match auth {
            Some(auth) => format!("url = \"http://127.0.0.1:{auth}\""),
            None => "public = \"\"".to_string(),
        };
        format!(
            "[log]\nlevel = \"debug\"\n[listen]\nbind = \"127.0.0.1:{port}\"\ntls.generate = [\"localhost\"]\n[web.http]\nlisten = \"127.0.0.1:{port}\"\n[auth]\n{auth}\n"
        )
    }

    #[test]
    fn our_relay_is_configured_open_or_asking_an_auth_server() {
        let open = relay_config(1, None);
        assert!(open.contains("bind = \"127.0.0.1:1\"") && open.contains("[web.http]\nlisten = \"127.0.0.1:1\""), "{open}");
        assert!(open.contains("public = \"\"") && !open.contains("**"), "{open}");
        let asking = relay_config(1, Some(2));
        assert!(asking.contains("url = \"http://127.0.0.1:2\"") && !asking.contains("public"), "{asking}");
    }

    impl Process {
        fn start(port: u16) -> Option<Process> {
            Self::start_with(port, None)
        }

        /// The same, asking `moq auth serve` on `auth` about every session
        /// instead of letting everyone in.
        ///
        /// Returns once the relay answers on its HTTP listener, which it
        /// opens with its QUIC one; a relay that exits first (a config it
        /// refuses) fails the test with its log's path.
        fn start_with(port: u16, auth: Option<u16>) -> Option<Process> {
            let bin = std::env::var("VDR_TEST_RELAY_BIN").ok()?;
            let dir = std::env::temp_dir().join(format!("vdr-test-relay-{port}"));
            std::fs::create_dir_all(&dir).ok()?;
            std::fs::write(dir.join("relay.toml"), relay_config(port, auth)).ok()?;
            let log = std::fs::OpenOptions::new().create(true).append(true).open(dir.join("relay.log")).ok()?;
            let mut child = std::process::Command::new(bin)
                .arg("relay.toml")
                .current_dir(&dir)
                .stdout(log.try_clone().ok()?)
                .stderr(log)
                .spawn()
                .ok()?;
            let deadline = Instant::now() + Duration::from_secs(10);
            let address = std::net::SocketAddr::from(([127, 0, 0, 1], port));
            tokio::task::block_in_place(|| {
                while std::net::TcpStream::connect_timeout(&address, Duration::from_millis(200)).is_err() {
                    if let Ok(Some(status)) = child.try_wait() {
                        panic!("the relay on {port} exited at start ({status}); see {}", dir.join("relay.log").display());
                    }
                    assert!(Instant::now() < deadline, "the relay on {port} never answered; see {}", dir.join("relay.log").display());
                    std::thread::sleep(Duration::from_millis(50));
                }
            });
            Some(Process { child })
        }

        /// A polite stop, as SIGTERM gives one: the relay drains its
        /// sessions with a GOAWAY, then exits, which our relay does only at
        /// its drain deadline (ten seconds) because every client redials it
        /// and is let in again until then. Waits for the exit, so the port is
        /// free for a relay started again.
        fn stop(mut self) {
            self.signal("-TERM");
            let child = &mut self.child;
            let _ = tokio::task::block_in_place(|| child.wait());
        }

        /// Freezes it, as a relay whose machine stops answering: its sockets
        /// stay open and nothing is said.
        fn freeze(&self) {
            self.signal("-STOP");
        }

        fn thaw(&self) {
            self.signal("-CONT");
        }

        fn signal(&self, signal: &str) {
            let _ = std::process::Command::new("kill").args([signal, &self.child.id().to_string()]).status();
        }
    }

    /// How many sessions our relay on `port` admitted after it began to
    /// drain, read from its log.
    fn admitted_while_draining(port: u16) -> usize {
        let log = std::env::temp_dir().join(format!("vdr-test-relay-{port}")).join("relay.log");
        let text = std::fs::read_to_string(log).unwrap_or_default();
        let Some(drain) = text.rfind("shutdown signal received") else { return 0 };
        text[drain..].matches("session accepted").count()
    }

    impl Drop for Process {
        fn drop(&mut self) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }

    /// The hand test's room on a real relay (ours): two hosts, two guests
    /// holding sessions to both, a polite stop, the relay back, the guests'
    /// media back on it. The higher host must still get every guest's
    /// frames. On moq-relay 0.14 its reads of the guests, open across the
    /// guests' move back, froze for good (on master too) with no bounce
    /// reaching it; a plain member in its place did not. With the watch in
    /// `follow` they are asked for again, a freeze of about six seconds.
    /// Needs `VDR_TEST_RELAY_BIN`; run with `--ignored`.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore]
    async fn on_a_real_relay_a_second_host_keeps_seeing_the_guests_after_the_relay_comes_back() {
        on_a_real_relay(true).await;
    }

    /// The same with a plain member in the second host's place.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore]
    async fn on_a_real_relay_a_member_keeps_seeing_the_guests_after_the_relay_comes_back() {
        on_a_real_relay(false).await;
    }

    async fn on_a_real_relay(second_host: bool) {
        use super::super::super::arrival::Sending;
        let port = Reserved::new().release();
        let Some(relay) = Process::start(port) else {
            eprintln!("VDR_TEST_RELAY_BIN is not set; nothing to run");
            return;
        };
        let h = hosted_through('c', vec![relay_at(at(port))], None, patient_client()).await;
        let d = hosted_through('e', vec![relay_at(at(port)), host_at('c', at(h.port))], None, patient_client()).await;
        let targets = || match second_host {
            true => vec![relay_at(at(port)), host_at('c', at(h.port)), host_at('e', at(d.port))],
            false => vec![relay_at(at(port)), host_at('c', at(h.port))],
        };
        let v = joined("v", vec![relay_at(at(port)), host_at('c', at(h.port))], patient_client(), Arc::new(PeerStats::default()), crate::net::testing::relaying());
        let watched = if second_host { d.origin.clone() } else { v.inbound.clone() };
        let mut guests = Vec::new();
        for me in ["a", "b"] {
            let local = Arc::new(PeerStats::default());
            let outbound = crate::net::testing::relaying();
            let mut camera = camera(me, &outbound);
            let member = joined_asking(me, targets(), patient_client(), local.clone(), outbound, camera.keyframe.clone());
            camera.turn_on();
            guests.push((me, local, camera, member));
        }
        let views: Vec<(&str, (Abort, Abort, Arrivals))> =
            ["a", "b"].into_iter().map(|who| (who, viewing_of(&id('e'), &watched, Some(who)))).collect();
        for (who, (_, _, arrivals)) in &views {
            arrivals.more(30, &format!("the second host never saw {who}")).await;
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
        relay.stop();
        for (who, (_, _, arrivals)) in &views {
            arrivals.more(30, &format!("the second host lost {who} when the relay stopped")).await;
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
        let _relay = Process::start(port).expect("the relay again");
        let back = Instant::now();
        let deadline = Instant::now() + Duration::from_secs(30);
        for (me, local, _, _) in &guests {
            while local.sending() != Some(Sending::Relay) {
                assert!(Instant::now() < deadline, "{me}'s media never went back to the relay");
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        }
        // Past the move, and past what it takes a frozen read to be noticed
        // and asked for again (`follow::STALLED`), so a read the watch had
        // to rescue counts, but one left frozen does not.
        tokio::time::sleep(MOVE_OVERLAP + super::super::super::follow::STALLED + super::super::super::follow::AGAIN_MAX + Duration::from_secs(2)).await;
        let mut stuck = Vec::new();
        for (who, (_, _, arrivals)) in &views {
            eprintln!("{who}: longest gap since the relay came back {:?}", arrivals.longest_gap(back));
            let from = arrivals.count();
            tokio::time::sleep(Duration::from_secs(2)).await;
            let got = arrivals.count() - from;
            if got < 30 {
                stuck.push(format!("{who}: {got} frames in 2 s"));
            }
        }
        assert!(stuck.is_empty(), "the second host after the guests moved back: {stuck:?}");
    }

    // Backup relays: a second relay the room can meet on, dialled beside the
    // main one as a relay (no door, no host's price, judged when quiet).
    // Two in-process relays as A (main) and B (backup). Final states only,
    // polled with ceilings well past what each takes: no timing assertion.

    fn backup_at(url: url::Url) -> Target {
        Target::backup(url)
    }

    /// What `url` is said as, as a backup: its tag.
    fn backup_sending(url: &url::Url) -> super::super::super::arrival::Sending {
        super::super::super::arrival::Sending::Backup(backup::tag(&backup::identity(url)))
    }

    /// The most any of these waits for a state: far past the hold, the quiet
    /// limit, a rest and a redial, on a busy machine.
    const CEILING: Duration = Duration::from_secs(40);

    async fn until(what: &str, test: impl Fn() -> bool) {
        let deadline = Instant::now() + CEILING;
        while !test() {
            assert!(Instant::now() < deadline, "{what}");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    /// A member of a room with a backup, its entry, and its reads of the
    /// others' frames.
    struct OnBoth {
        member: Member,
        local: Arc<PeerStats>,
        reads: Vec<(Abort, Tally)>,
    }

    fn on_both(me: &str, targets: Vec<Target>, others: &[&str]) -> OnBoth {
        let local = Arc::new(PeerStats::default());
        let member = member_as(me, targets, patient_client(), local.clone());
        let reads = others.iter().map(|who| tally(&member.inbound, who)).collect();
        OnBoth { member, local, reads }
    }

    impl OnBoth {
        /// Waits for `more` frames from every other member.
        async fn sees_everyone(&self, more: usize, what: &str) {
            for (_, read) in &self.reads {
                read.more(more, what).await;
            }
        }
    }

    /// The main relay is down when everyone joins: the call forms on the
    /// backup, everyone says so, and the status line says it in words.
    #[tokio::test(flavor = "multi_thread")]
    async fn with_the_main_relay_down_at_join_the_call_forms_on_the_backup() {
        let down = Reserved::new();
        let b = Meeting::start().await;
        let targets = || vec![relay_at(down.url()), backup_at(b.url())];
        let mut m = on_both("m", targets(), &["v"]);
        let v = on_both("v", targets(), &["m"]);
        m.sees_everyone(20, "m never saw v on the backup").await;
        v.sees_everyone(20, "v never saw m on the backup").await;
        until("m never said its media goes to the backup", || m.local.sending() == Some(backup_sending(&b.url()))).await;
        assert!(heard_within(&b.origin, &camera_path("m"), WITHIN).await);
        let mut via = next_via(&mut m.member).await;
        while via.backups == 0 {
            via = next_via(&mut m.member).await;
        }
        assert_eq!(via, Via { relay: false, backups: 1, hosts: 0, hosting: false });
        assert!(m.local.held().contains(&backup::tag(&backup::identity(&b.url()))));
    }

    /// Everyone on both relays; the main one dies: everyone ends up on the
    /// backup and still sees everyone. It comes back: our media goes back to
    /// it once it has held, and everyone still sees everyone.
    #[tokio::test(flavor = "multi_thread")]
    async fn when_the_main_relay_dies_the_call_goes_on_on_the_backup_and_comes_back() {
        let a = Meeting::start().await;
        let port = a.port;
        let b = Meeting::start().await;
        let targets = || vec![relay_at(at(port)), backup_at(b.url())];
        let m = on_both("m", targets(), &["v", "w"]);
        let v = on_both("v", targets(), &["m", "w"]);
        let w = on_both("w", targets(), &["m", "v"]);
        let all = [&m, &v, &w];
        for member in all {
            member.sees_everyone(20, "not everyone was seen on the main relay").await;
        }
        let relay = super::super::super::arrival::Sending::Relay;
        until("someone's media never went to the main relay", || all.iter().all(|member| member.local.sending() == Some(relay.clone()))).await;
        assert!(heard_within(&b.origin, &camera_path("m"), WITHIN).await, "the backup never held m's spare");

        a.stop().await;
        until("someone's media never moved to the backup", || {
            all.iter().all(|member| member.local.sending() == Some(backup_sending(&b.url())))
        })
        .await;
        for member in all {
            member.sees_everyone(50, "not everyone was seen on the backup").await;
        }

        let _a_again = relay_again(port).await;
        until("someone's media never went back to the main relay", || all.iter().all(|member| member.local.sending() == Some(relay.clone()))).await;
        for member in all {
            member.sees_everyone(50, "not everyone was seen once the main relay was back").await;
        }
    }

    /// The main relay stops answering without a word (its path drops every
    /// packet): the backup is heard, so the main relay is left as quiet and
    /// the call goes on on the backup. The gap is printed, not asserted.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_main_relay_that_goes_silent_is_left_for_the_backup() {
        let a = Meeting::start().await;
        let to_a = Path::to(a.port).await;
        let b = Meeting::start().await;
        let targets = || vec![relay_at(to_a.url()), backup_at(b.url())];
        let m = on_both("m", targets(), &["v"]);
        let v = on_both("v", targets(), &["m"]);
        v.sees_everyone(30, "v never saw m on the main relay").await;
        let relay = super::super::super::arrival::Sending::Relay;
        until("m's media never went to the main relay", || m.local.sending() == Some(relay.clone())).await;
        let cut = Instant::now();
        to_a.set(DROP);
        until("m's media never left the silent main relay", || m.local.sending() == Some(backup_sending(&b.url()))).await;
        v.sees_everyone(50, "v lost m when the main relay went silent").await;
        eprintln!("silent main relay: v's longest gap for m {:?}", v.reads[0].1.longest_gap(cut));
        m.sees_everyone(50, "m lost v when the main relay went silent").await;
    }

    /// A backup carrying the call goes silent too while a host is heard: it
    /// is left the same way, and the call goes on through the host.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_backup_carrying_the_call_that_goes_silent_is_left_for_a_host() {
        let down = Reserved::new();
        let b = Meeting::start().await;
        let to_b = Path::to(b.port).await;
        let host = Meeting::start().await;
        let targets = || vec![relay_at(down.url()), backup_at(to_b.url()), host_at('h', host.url())];
        let m = on_both("m", targets(), &["v"]);
        let v = on_both("v", targets(), &["m"]);
        until("m's media never went to the backup", || m.local.sending() == Some(backup_sending(&to_b.url()))).await;
        v.sees_everyone(30, "v never saw m on the backup").await;
        to_b.set(DROP);
        let host_sending = super::super::super::arrival::Sending::Host(id('h'));
        until("m's media never left the silent backup", || m.local.sending() == Some(host_sending.clone())).await;
        v.sees_everyone(50, "v lost m when the backup went silent").await;
    }

    /// One member joined with an older link (no backup), one with the new:
    /// on a live main relay they see each other. With the main relay gone
    /// the older one has nowhere to go and is simply absent: accepted, as a
    /// partition with no host is.
    #[tokio::test(flavor = "multi_thread")]
    async fn an_old_link_and_a_new_one_meet_on_the_main_relay_and_part_without_it() {
        let a = Meeting::start().await;
        let b = Meeting::start().await;
        let old = on_both("o", vec![relay_at(a.url())], &["n"]);
        let new = on_both("n", vec![relay_at(a.url()), backup_at(b.url())], &["o"]);
        old.sees_everyone(20, "the old link never saw the new").await;
        new.sees_everyone(20, "the new link never saw the old").await;
        a.stop().await;
        until("n's media never moved to the backup", || new.local.sending() == Some(backup_sending(&b.url()))).await;
        past_the_grace(Instant::now()).await;
        assert!(!heard_within(&new.member.inbound, &camera_path("o"), Duration::from_secs(2)).await, "o reached n with no way to the backup");
    }

    /// A backup added during the call, by both members: dialled, told as
    /// reached, holding a spare of ours; then the main relay stops and the
    /// call goes on on it.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_backup_added_mid_call_is_dialled_and_carries_the_call_when_the_main_relay_stops() {
        let a = Meeting::start().await;
        let b = Meeting::start().await;
        let tag = backup::tag(&backup::identity(&b.url()));
        let m = on_both("m", vec![relay_at(a.url())], &["v"]);
        let v = on_both("v", vec![relay_at(a.url())], &["m"]);
        m.sees_everyone(20, "m never saw v on the main relay").await;
        v.sees_everyone(20, "v never saw m on the main relay").await;
        assert!(m.local.backup_reach().is_empty(), "no backup yet");
        for member in [&m, &v] {
            member.member.backups.send_replace(backup::Handed::chosen(vec![b.url()]));
        }
        until("m never held the backup added", || m.local.held().contains(&tag)).await;
        until("m never said the backup is up", || m.local.backup_reach().get(&tag) == Some(&backup::Reach::Up)).await;
        assert_eq!(*m.member.reached.lock().unwrap(), std::slice::from_ref(&tag), "told once that it came up");
        assert!(heard_within(&b.origin, &camera_path("m"), WITHIN).await, "the backup never held m's spare");
        until("v never held the backup added", || v.local.held().contains(&tag)).await;

        a.stop().await;
        until("someone's media never moved to the backup added", || {
            [&m, &v].iter().all(|member| member.local.sending() == Some(backup_sending(&b.url())))
        })
        .await;
        m.sees_everyone(50, "m lost v when the main relay stopped").await;
        v.sees_everyone(50, "v lost m when the main relay stopped").await;
    }

    /// A member as a call wires one, on `targets`: its presence said (with
    /// the backups its join announces), everyone's read, and the backups
    /// presence names taken in as the interface takes them with the switch
    /// on (`backup::takes`, then `backup::heard`) and handed to the join as
    /// the whole set it should hold. Its id is `me`, an endpoint id, as a
    /// sender's must be for its announcement to count.
    struct Hearing {
        on: OnBoth,
        _control: moq_net::origin::Route,
        _announcing: Abort,
        _attending: Abort,
        _interface: Abort,
    }

    fn hearing(me: &str, targets: Vec<Target>, others: &[&str]) -> Hearing {
        use super::super::{HostNews, RoomNews};
        let main = targets[0].url.clone();
        let local = Arc::new(PeerStats::default());
        let outbound = crate::net::testing::relaying();
        let (control, announcing) = saying(me, &outbound, &local);
        let linked: Vec<url::Url> = targets
            .iter()
            .filter(|target| matches!(target.way, Way::Backup(_)))
            .map(|target| target.url.clone())
            .collect();
        let member = member_sending(me, targets, patient_client(), local.clone(), outbound, 100);
        let (to, mut from) = futures_channel::mpsc::unbounded::<HostNews>();
        let hand = member.backups.clone();
        let room = main.clone();
        let interface = Abort(tokio::spawn(async move {
            let now = crate::recent::now();
            let mut used: Vec<backup::Backup> = linked.iter().filter_map(|url| backup::Backup::new(url.as_str(), &room, None, now)).collect();
            let mut dropped = backup::Dropped::new();
            while let Some(news) = from.next().await {
                let HostNews::Backup { link, told_by, .. } = news else { continue };
                let Some(heard) = backup::Backup::new(&link, &room, Some(&told_by), now) else { continue };
                if backup::takes(&used, &heard) && backup::heard(&mut used, &mut dropped, heard, now) {
                    hand.send_replace(backup::Handed::of(&used));
                }
            }
        }));
        let news = RoomNews {
            room: "team".to_string(),
            to,
            main,
            me: me.to_string(),
            passed: Arc::default(),
            dial: None,
        };
        let attending = attending_with(me, &member.inbound, &member.ways, &local, Some(news));
        let reads = others.iter().map(|who| tally(&member.inbound, who)).collect();
        Hearing {
            on: OnBoth { member, local, reads },
            _control: control,
            _announcing: announcing,
            _attending: attending,
            _interface: interface,
        }
    }

    /// An older link (the main relay alone) and a newer one (with a backup)
    /// in one room, through presence: the newer member announces the backup
    /// once its session has held, the older one hears it, takes it in and
    /// dials it. Returns the two once each sees the other and the older one
    /// holds the backup.
    async fn an_old_link_hearing_of(main: url::Url, backup_url: url::Url) -> (Hearing, Hearing) {
        let (o, n) = (id('c'), id('d'));
        let tag = backup::tag(&backup::identity(&backup_url));
        let old = hearing(&o, vec![relay_at(main.clone())], &[n.as_str()]);
        let new = hearing(&n, vec![relay_at(main), backup_at(backup_url.clone())], &[o.as_str()]);
        old.on.sees_everyone(20, "the old link never saw the new").await;
        new.on.sees_everyone(20, "the new link never saw the old").await;
        until("the new link never announced its backup", || new.on.local.backups_said() == [backup_url.to_string()]).await;
        until("the old link never dialled the backup it heard of", || old.on.local.held().contains(&tag)).await;
        until("the old link never said it holds the backup", || old.on.local.backup_reach().get(&tag) == Some(&backup::Reach::Up)).await;
        // Holding it for the hold, the old link announces it too: the same
        // link, which the new link already uses, so nothing changes there.
        until("the old link never passed the backup on", || old.on.local.backups_said() == [backup_url.to_string()]).await;
        (old, new)
    }

    /// With the main relay gone, both go on on the backup the old link
    /// learned of, and still see each other. `cut` is when the main relay
    /// was stopped; each side's longest gap is printed: the old link's media
    /// had no spare on the backup it only heard announced, the new link's
    /// had one on the backup it chose.
    async fn both_go_on_on(old: &Hearing, new: &Hearing, backup_url: &url::Url, cut: Instant) {
        until("someone's media never moved to the backup", || {
            [old, new].iter().all(|member| member.on.local.sending() == Some(backup_sending(backup_url)))
        })
        .await;
        old.on.sees_everyone(50, "the old link lost the new when the main relay stopped").await;
        new.on.sees_everyone(50, "the new link lost the old when the main relay stopped").await;
        eprintln!(
            "main relay stopped: the new link's longest gap for the old (announced backup, no spare) {:?}, the old link's for the new (chosen backup, spare) {:?}",
            new.on.reads[0].1.longest_gap(cut),
            old.on.reads[0].1.longest_gap(cut)
        );
    }

    /// Listens on the backup at `url` alone, as nobody of ours: what it is
    /// offered shows here. Held for as long as the returned connection is.
    fn listening_on(url: url::Url) -> (moq_net::origin::Producer, moq_tokio::Connecting) {
        let origin = crate::net::testing::relaying();
        let connection = patient_client().with_subscriber(origin.clone()).connect(url);
        (origin, connection)
    }

    /// While the main relay carries, the backup the new link chose holds its
    /// spare, and nothing of the old link's, which only heard of it.
    async fn no_spare_on_an_announced_backup(backup_url: url::Url) {
        let (o, n) = (id('c'), id('d'));
        let (on_backup, _listening) = listening_on(backup_url);
        assert!(heard_within(&on_backup, &camera_path(&n), WITHIN).await, "the new link's spare never reached the backup it chose");
        assert!(
            !heard_within(&on_backup, &camera_path(&o), Duration::from_secs(2)).await,
            "the old link put a spare on a backup it only heard announced"
        );
    }

    fn https_at(port: u16) -> url::Url {
        format!("https://localhost:{port}/team").parse().unwrap()
    }

    /// The case `an_old_link_and_a_new_one_meet_on_the_main_relay_and_part_without_it`
    /// leaves apart, through the call's own presence path: the old link
    /// learns the backup from the new one's presence, and the room stays
    /// whole when the main relay stops.
    #[tokio::test(flavor = "multi_thread")]
    async fn an_old_link_learns_the_backup_from_presence_and_keeps_the_room_when_the_main_relay_stops() {
        let a = Meeting::start().await;
        let b = Meeting::start().await;
        let (old, new) = an_old_link_hearing_of(https_at(a.port), https_at(b.port)).await;
        no_spare_on_an_announced_backup(https_at(b.port)).await;
        let cut = Instant::now();
        a.stop().await;
        both_go_on_on(&old, &new, &https_at(b.port), cut).await;
    }

    /// The same on two relay processes (ours), dialled as the app dials one
    /// (`http://`, its certificate fetched and pinned), the main one stopped
    /// politely. Needs `VDR_TEST_RELAY_BIN`; run with `--ignored`.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore]
    async fn on_two_real_relays_an_old_link_learns_the_backup_from_presence_and_goes_on_when_the_main_relay_stops() {
        let (pa, pb) = (Reserved::new().release(), Reserved::new().release());
        let Some(relay_a) = Process::start(pa) else {
            eprintln!("VDR_TEST_RELAY_BIN is not set; nothing to run");
            return;
        };
        let _relay_b = Process::start(pb).expect("the second relay");
        let http = |port: u16| -> url::Url { format!("http://127.0.0.1:{port}/team").parse().unwrap() };
        let (old, new) = an_old_link_hearing_of(http(pa), http(pb)).await;
        no_spare_on_an_announced_backup(http(pb)).await;
        let cut = Instant::now();
        relay_a.stop();
        both_go_on_on(&old, &new, &http(pb), cut).await;
    }

    /// The backup carrying m's media while the main relay was down is
    /// removed as the main relay comes back, before m's media would have
    /// moved back on its own: it moves back at once, the backup is hung
    /// up, and v still sees m.
    #[tokio::test(flavor = "multi_thread")]
    async fn removing_the_backup_carrying_the_call_moves_our_media_to_the_main_relay_and_hangs_it_up() {
        let a = Meeting::start().await;
        let port = a.port;
        let b = Meeting::start().await;
        let tag = backup::tag(&backup::identity(&b.url()));
        let targets = || vec![relay_at(at(port)), backup_at(b.url())];
        let m = on_both("m", targets(), &["v"]);
        let v = on_both("v", targets(), &["m"]);
        let relay = super::super::super::arrival::Sending::Relay;
        until("m's media never went to the main relay", || m.local.sending() == Some(relay.clone())).await;
        a.stop().await;
        until("m's media never moved to the backup", || m.local.sending() == Some(backup_sending(&b.url()))).await;
        v.sees_everyone(30, "v lost m on the backup").await;

        let _a_again = relay_again(port).await;
        let back = super::super::super::web::HELD_RELAY.to_string();
        until("m never held the main relay again", || m.local.held().contains(&back)).await;
        assert_eq!(m.local.sending(), Some(backup_sending(&b.url())), "m's media moved back before the backup could be removed");
        m.member.backups.send_replace(backup::Handed::default());
        until("m's media never moved back once its backup was removed", || m.local.sending() == Some(relay.clone())).await;
        until("m never hung up the backup", || !m.local.held().contains(&tag)).await;
        until("m still says it has a backup", || m.local.backup_reach().is_empty()).await;
        v.sees_everyone(50, "v lost m when m's backup was removed").await;
        let deadline = Instant::now() + CEILING;
        while heard_within(&b.origin, &camera_path("m"), Duration::from_millis(500)).await {
            assert!(Instant::now() < deadline, "the backup still offers m");
        }
    }

    // A room that meets on two independent relays: what the library and two
    // real relay processes (ours) do with it, before the join dials a backup
    // relay. The tests print what they saw (`--nocapture`) and assert only
    // what held on every run: never how long anything took.

    /// Two relays on two ports, up and accepting. `None` without
    /// `VDR_TEST_RELAY_BIN`.
    async fn two_relays() -> Option<((Process, u16), (Process, u16))> {
        let (pa, pb) = (Reserved::new().release(), Reserved::new().release());
        let a = Process::start(pa)?;
        let b = Process::start(pb)?;
        Some(((a, pa), (b, pb)))
    }

    /// What a frame of [`numbered`] carries: its number, then padding.
    const NUMBERED: usize = 2000;

    /// `me`'s camera path on `outbound`, a frame of [`NUMBERED`] bytes every
    /// 20 ms (100 kB/s) whose first eight bytes number it, so a reader can
    /// tell a frame it got twice.
    fn numbered(me: &str, outbound: &moq_net::origin::Producer) -> (moq_net::origin::Route, Abort) {
        let camera = outbound.route(camera_path(me), moq_net::origin::RouteOptions::hidden()).unwrap();
        let mut track = camera.broadcast().create_track("video", crate::net::testing::millis()).unwrap();
        camera.announce().unwrap();
        let writing = Abort(tokio::spawn(async move {
            for n in 0u64.. {
                let mut frame = vec![0u8; NUMBERED];
                frame[..8].copy_from_slice(&n.to_be_bytes());
                if track.write_frame(moq_net::frame::Frame::new(moq_net::Timestamp::from_millis(n * 20).unwrap(), frame)).is_err() {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }));
        (camera, writing)
    }

    /// A member at the library's level: its own numbered camera, and a
    /// session per relay into one inbound origin. A relay given a price is
    /// offered our camera through a gate of its own at that price, as the
    /// join offers its carrier (0) and its spare ([`price::SPARE`]); one with
    /// `None` is only listened on.
    struct Node {
        inbound: moq_net::origin::Producer,
        connections: Vec<moq_tokio::Connecting>,
        _offers: Vec<(Gate, Offer)>,
        _camera: (moq_net::origin::Route, Abort),
    }

    fn node(me: &str, relays: &[(u16, Option<u64>)]) -> Node {
        let outbound = crate::net::testing::relaying();
        let inbound = crate::net::testing::relaying();
        let camera = numbered(me, &outbound);
        let mut offers = Vec::new();
        let mut connections = Vec::new();
        for (port, price) in relays {
            let client = patient_client().with_subscriber(inbound.clone());
            let connection = match price {
                Some(price) => {
                    let gate = Gate::new(&outbound);
                    let offer = gate.offer(&outbound, me, *price);
                    let connection = client.with_publisher(&gate.origin).connect(at(*port));
                    offers.push((gate, offer));
                    connection
                }
                None => client.connect(at(*port)),
            };
            connections.push(connection);
        }
        Node {
            inbound,
            connections,
            _offers: offers,
            _camera: camera,
        }
    }

    /// A member offering its whole origin on every relay, as a host does on
    /// each of its sessions, and reading the whole room on it, as a host's
    /// attendance loop does: what reaches it one way is offered the other.
    /// Unread, its sessions would ask the relays for nothing and carry
    /// nothing (`routes.rs` pins it).
    struct Bridge {
        connections: Vec<moq_tokio::Connecting>,
        _reading: Abort,
    }

    fn bridge(relays: &[u16]) -> Bridge {
        let shared = crate::net::testing::relaying();
        let reading = reading_the_room(&shared);
        let connections = relays.iter().map(|port| patient_client().with_publisher(shared.consume()).with_subscriber(shared.clone()).connect(at(*port))).collect();
        Bridge {
            connections,
            _reading: reading,
        }
    }

    /// Every frame of `who`'s numbered camera a reader at `inbound` got, as
    /// the call reads: asking again whenever a read ends.
    #[derive(Clone, Default)]
    struct Tally(Arc<std::sync::Mutex<Tallied>>);

    /// When each numbered frame arrived, and how many reads were started.
    type Tallied = (Vec<(Instant, u64)>, usize);

    impl Tally {
        fn count(&self) -> usize {
            self.0.lock().unwrap().0.len()
        }

        /// How many reads were started: one, unless a read ended.
        fn reads(&self) -> usize {
            self.0.lock().unwrap().1
        }

        /// Frames got more than once since `from`.
        fn doubled(&self, from: Instant) -> usize {
            let tally = self.0.lock().unwrap();
            let mut seen = std::collections::HashSet::new();
            tally.0.iter().filter(|(at, _)| *at > from).filter(|(_, n)| !seen.insert(*n)).count()
        }

        /// Frame numbers skipped since `from`: frames never got.
        fn skipped(&self, from: Instant) -> u64 {
            let tally = self.0.lock().unwrap();
            let mut numbers: Vec<u64> = tally.0.iter().filter(|(at, _)| *at > from).map(|(_, n)| *n).collect();
            numbers.sort_unstable();
            numbers.dedup();
            numbers.windows(2).map(|pair| pair[1] - pair[0] - 1).sum()
        }

        fn longest_gap(&self, from: Instant) -> Duration {
            let tally = self.0.lock().unwrap();
            let mut last = from;
            let mut longest = Duration::ZERO;
            for (at, _) in tally.0.iter().filter(|(at, _)| *at > from) {
                longest = longest.max(*at - last);
                last = *at;
            }
            longest
        }

        async fn more(&self, more: usize, what: &str) {
            let from = self.count();
            let deadline = Instant::now() + Duration::from_secs(30);
            while self.count() < from + more {
                assert!(Instant::now() < deadline, "{what}: {} of {more} frames", self.count() - from);
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }
    }

    /// Reads `who` at `inbound` into a [`Tally`]. Like the call's readers it
    /// starts again whenever the path is announced afresh (a bounce): the
    /// library bounces the path when a better route appears, but a read
    /// already open stays on the route it was given (seen on two relays).
    fn tally(inbound: &moq_net::origin::Producer, who: &str) -> (Abort, Tally) {
        let consumer = inbound.consume();
        let path = camera_path(who);
        let tally = Tally::default();
        let counting = tally.clone();
        let (bounced, mut bounces) = tokio::sync::watch::channel(0u64);
        let mut announced = consumer.announced();
        let watched = path.clone();
        let watching = tokio::spawn(async move {
            while let Some(update) = announced.next().await {
                if crate::net::testing::says(&update, &watched, true) {
                    bounced.send_modify(|n| *n += 1);
                }
            }
        });
        let reading = Abort(tokio::spawn(async move {
            let _watching = Abort(watching);
            loop {
                bounces.borrow_and_update();
                let read = async {
                    let Ok(broadcast) = consumer.request(path.as_str(), None).await else { return };
                    counting.0.lock().unwrap().1 += 1;
                    let subscribed = match broadcast.track("video") {
                        Ok(track) => track.subscribe(None).await.ok(),
                        Err(_) => None,
                    };
                    let Some(mut subscriber) = subscribed else { return };
                    while let Ok(Some(mut group)) = subscriber.recv_group().await {
                        while let Ok(Some(frame)) = group.read_frame().await {
                            let number = frame.payload.get(..8).and_then(|head| head.try_into().ok()).map(u64::from_be_bytes);
                            if let Some(number) = number {
                                counting.0.lock().unwrap().0.push((Instant::now(), number));
                            }
                        }
                    }
                };
                tokio::select! {
                    _ = read => tokio::time::sleep(Duration::from_millis(50)).await,
                    _ = bounces.changed() => {}
                }
            }
        }));
        (reading, tally)
    }

    /// Every change of the route to `path` at `origin`: when, what kind and
    /// at what cost. (How many hops it came over is no longer shown.)
    type Heard = Arc<std::sync::Mutex<Vec<(Instant, String, u64)>>>;

    fn announcements(origin: &moq_net::origin::Producer, path: &str) -> (Abort, Heard) {
        let mut routes = origin.consume().routes();
        let path = path.to_string();
        let heard = Heard::default();
        let noting = heard.clone();
        let watching = Abort(tokio::spawn(async move {
            while let Some(event) = routes.next().await {
                if event.announce.prefix.as_str() == path {
                    let kind = format!("{:?}", event.kind);
                    noting.lock().unwrap().push((Instant::now(), kind, event.announce.route.cost().value()));
                }
            }
        }));
        (watching, heard)
    }

    fn kinds(heard: &Heard, from: Instant) -> Vec<String> {
        heard.lock().unwrap().iter().filter(|(at, ..)| *at >= from).map(|(_, kind, cost)| format!("{kind}@{cost}")).collect()
    }

    /// Bytes a second a connection receives, measured over `over`.
    async fn got(connection: &moq_tokio::Connecting, over: Duration) -> u64 {
        let monitor = connection.monitor();
        rate(over, || monitor.stats().and_then(|stats| stats.bytes_received).unwrap_or(0)).await
    }

    /// Received and sent, in bytes a second, by each of `connections` over
    /// the same `over`.
    async fn traffic(connections: &[&moq_tokio::Connecting], over: Duration) -> Vec<(u64, u64)> {
        let measured = connections.iter().map(|connection| async move { tokio::join!(got(connection, over), sent(connection, over)) });
        futures_util::future::join_all(measured).await
    }

    /// Waits for every connection to be up.
    async fn connected(connections: &[&moq_tokio::Connecting]) {
        let deadline = Instant::now() + Duration::from_secs(15);
        let up = |connection: &&&moq_tokio::Connecting| {
            matches!(connection.monitor().state().phase, moq_tokio::connection::Phase::Connected { .. })
        };
        while !connections.iter().all(|connection| up(&connection)) {
            assert!(Instant::now() < deadline, "a session never came up");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    /// One publisher offering through both relays, at the carrier's and the
    /// spare's prices, and a viewer listening on both: one broadcast, every
    /// frame once, carried by the cheaper relay alone. Then the carrying
    /// relay stops (`freeze`: frozen instead, then thawed) and comes back.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore]
    async fn on_two_real_relays_one_publisher_offering_on_both_is_one_broadcast_carried_once() {
        on_two_real_relays_one_publisher(false).await;
    }

    /// The same with the carrying relay frozen rather than stopped.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore]
    async fn on_two_real_relays_one_publisher_offering_on_both_when_the_carrier_freezes() {
        on_two_real_relays_one_publisher(true).await;
    }

    async fn on_two_real_relays_one_publisher(freeze: bool) {
        let Some(((a, pa), (b, pb))) = two_relays().await else {
            eprintln!("VDR_TEST_RELAY_BIN is not set; nothing to run");
            return;
        };
        let m = node("m", &[(pa, Some(0)), (pb, Some(price::SPARE))]);
        let v = node("v", &[(pa, None), (pb, None)]);
        let (_watching, heard) = announcements(&v.inbound, &camera_path("m"));
        let (_reading, tally) = tally(&v.inbound, "m");
        connected(&[&m.connections[0], &m.connections[1], &v.connections[0], &v.connections[1]]).await;
        let versions: Vec<_> = v.connections.iter().chain(&m.connections).map(|connection| match connection.monitor().state().phase {
                moq_tokio::connection::Phase::Connected { version, .. } => Some(version),
                _ => None,
            })
            .collect();
        eprintln!("versions (v→A, v→B, m→A, m→B): {versions:?}");
        tally.more(100, "the viewer never got m").await;
        let steady = Instant::now();
        tokio::time::sleep(Duration::from_secs(3)).await;
        let route = route_within(&v.inbound, &camera_path("m")).await;
        let used = traffic(&[&v.connections[0], &v.connections[1], &m.connections[0], &m.connections[1]], Duration::from_secs(3)).await;
        eprintln!("steady: announcements {:?}", kinds(&heard, Instant::now() - Duration::from_secs(60)));
        eprintln!("steady: best route {route:?}");
        eprintln!("steady: (received, sent) B/s v→A {:?} v→B {:?} m→A {:?} m→B {:?}", used[0], used[1], used[2], used[3]);
        eprintln!(
            "steady: {} frames, {} doubled, {} skipped, {} reads",
            tally.count(),
            tally.doubled(steady),
            tally.skipped(steady),
            tally.reads()
        );
        // A new stream at the path is a `Start`, or a `Restart` when another
        // identity takes over from one already there.
        let active = heard.lock().unwrap().iter().filter(|(_, kind, ..)| matches!(kind.as_str(), "Start" | "Restart")).count();
        assert_eq!(active, 1, "m was announced more than once with both relays up: {:?}", kinds(&heard, steady - Duration::from_secs(60)));
        assert_eq!(tally.doubled(steady), 0, "a frame arrived twice");
        assert!(used[0].0 > 50_000 && used[1].0 < 10_000, "the spare relay carried m: {used:?}");

        let reads = tally.reads();
        let cut = Instant::now();
        let a = if freeze {
            a.freeze();
            Some(a)
        } else {
            a.stop();
            None
        };
        tally.more(100, "the viewer lost m when A went").await;
        tokio::time::sleep(Duration::from_secs(2)).await;
        let used = traffic(&[&v.connections[1], &m.connections[1]], Duration::from_secs(2)).await;
        eprintln!(
            "A {}: longest gap {:?}, {} doubled, {} skipped, {} more reads, announcements {:?}",
            if freeze { "frozen" } else { "stopped" },
            tally.longest_gap(cut),
            tally.doubled(cut),
            tally.skipped(cut),
            tally.reads() - reads,
            kinds(&heard, cut)
        );
        eprintln!("A gone: (received, sent) B/s v→B {:?} m→B {:?}", used[0], used[1]);

        // A comes back. Frozen for longer than a session's idle timeout, a
        // thawed relay's sessions are already gone; stopped, a new process.
        let a = match a {
            Some(a) => {
                tokio::time::sleep(Duration::from_secs(10)).await;
                a.thaw();
                a
            }
            None => Process::start(pa).expect("A again"),
        };
        let back = Instant::now();
        let reads = tally.reads();
        let deadline = back + Duration::from_secs(40);
        let mut returned = None;
        while Instant::now() < deadline {
            let used = traffic(&[&v.connections[0]], Duration::from_secs(1)).await;
            if used[0].0 > 50_000 {
                returned = Some(back.elapsed());
                break;
            }
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
        let used = traffic(&[&v.connections[0], &v.connections[1], &m.connections[0], &m.connections[1]], Duration::from_secs(2)).await;
        eprintln!(
            "A back: carrying again after {returned:?}; longest gap {:?}, {} doubled, {} skipped, {} more reads, announcements {:?}",
            tally.longest_gap(back),
            tally.doubled(back),
            tally.skipped(back),
            tally.reads() - reads,
            kinds(&heard, back)
        );
        eprintln!("A back: (received, sent) B/s v→A {:?} v→B {:?} m→A {:?} m→B {:?}", used[0], used[1], used[2], used[3]);
        drop((a, b));
    }

    /// The call's own join with the second relay given to it as a host would
    /// be (`price::HOST_LINK`, ranked after the relay, never judged quiet): a
    /// member with a camera and a viewer, both on both, and the first relay
    /// stopped or frozen, then back.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore]
    async fn on_two_real_relays_a_join_holding_both_goes_on_when_the_first_stops() {
        on_two_real_relays_a_join(false, Second::Host).await;
    }

    #[tokio::test(flavor = "multi_thread")]
    #[ignore]
    async fn on_two_real_relays_a_join_holding_both_goes_on_when_the_first_freezes() {
        on_two_real_relays_a_join(true, Second::Host).await;
    }

    /// The same with the second relay given as what it is, a backup: dialled
    /// as a relay and judged when quiet, as the main one is.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore]
    async fn on_two_real_relays_a_join_with_a_backup_goes_on_when_the_main_relay_stops() {
        on_two_real_relays_a_join(false, Second::Chosen).await;
    }

    #[tokio::test(flavor = "multi_thread")]
    #[ignore]
    async fn on_two_real_relays_a_join_with_a_backup_goes_on_when_the_main_relay_freezes() {
        on_two_real_relays_a_join(true, Second::Chosen).await;
    }

    /// The same with the backup one both members only heard announced: it
    /// holds no spare of m's, and m's media moves to it only when the main
    /// relay stops.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore]
    async fn on_two_real_relays_a_join_with_an_announced_backup_goes_on_when_the_main_relay_stops() {
        on_two_real_relays_a_join(false, Second::Announced).await;
    }

    #[tokio::test(flavor = "multi_thread")]
    #[ignore]
    async fn on_two_real_relays_a_join_with_an_announced_backup_goes_on_when_the_main_relay_freezes() {
        on_two_real_relays_a_join(true, Second::Announced).await;
    }

    /// Links written as `localhost` to our relays bound to 127.0.0.1 alone,
    /// dialled as the app dials them (bound to every address, so QUIC tries
    /// `::1` first and gets nowhere): with the app's head start every session
    /// comes up on QUIC, and m's media stays on the main relay throughout.
    /// Needs `VDR_TEST_RELAY_BIN`; run with `--ignored`.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore]
    async fn on_two_real_relays_localhost_links_come_up_on_quic_and_stay() {
        on_two_real_relays_localhost_links(super::super::client_config()).await;
    }

    /// The same with the stock head start, which lets the WebSocket win at
    /// once: every session starts on it, and a WebSocket session, whose
    /// received count does not move, is not left as quiet while QUIC ones
    /// are heard, so m's media still stays on the main relay. Before, it was
    /// left within seconds of the backup moving to QUIC. Needs
    /// `VDR_TEST_RELAY_BIN`; run with `--ignored`.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore]
    async fn on_two_real_relays_a_websocket_session_is_not_left_as_quiet() {
        let mut config = super::super::client_config();
        config.connect.websocket.delay = None;
        on_two_real_relays_localhost_links(config).await;
    }

    async fn on_two_real_relays_localhost_links(config: moq_tokio::client::Config) {
        use super::super::super::arrival::Sending;
        // What the join says, with `RUST_LOG` set.
        let _ = tracing_subscriber::fmt()
            .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
            .with_writer(std::io::stderr)
            .try_init();
        let Some(((_a, pa), (_b, pb))) = two_relays().await else {
            eprintln!("VDR_TEST_RELAY_BIN is not set; nothing to run");
            return;
        };
        crypto();
        let http = |port: u16| -> url::Url { format!("http://localhost:{port}/team").parse().unwrap() };
        let targets = || vec![relay_at(http(pa)), backup_at(http(pb))];
        let config = super::super::several_ways(config);
        let local = Arc::new(PeerStats::default());
        let outbound = crate::net::testing::relaying();
        let mut camera = camera("m", &outbound);
        let _m = joined_asking("m", targets(), config.clone().init().unwrap(), local.clone(), outbound, camera.keyframe.clone());
        let v = member_with("v", targets(), config.init().unwrap());
        camera.turn_on();
        let (_reading, _tiles, arrivals) = viewing_of("v", &v.inbound, Some("m"));
        arrivals.more(60, "the viewer never saw m").await;
        let from = Instant::now();
        let mut left = false;
        // Past the fallback's first probe of QUIC (5 to 10 s), and the quiet
        // limit after it.
        while from.elapsed() < Duration::from_secs(15) {
            left |= local.sending() != Some(Sending::Relay);
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        eprintln!("m left the main relay: {left}; longest gap {:?}", arrivals.longest_gap(from));
        assert!(!left, "m's media left the main relay");
    }

    /// What the second relay is to the join.
    #[derive(Clone, Copy, PartialEq)]
    enum Second {
        /// Dialled as a host would be.
        Host,
        /// A backup from our own link.
        Chosen,
        /// A backup we only heard announced.
        Announced,
    }

    async fn on_two_real_relays_a_join(freeze: bool, as_second: Second) {
        use super::super::super::arrival::Sending;
        let Some(((a, pa), (b, pb))) = two_relays().await else {
            eprintln!("VDR_TEST_RELAY_BIN is not set; nothing to run");
            return;
        };
        let second = || if as_second == Second::Host { host_at('b', at(pb)) } else { backup_at(at(pb)) };
        let targets = || vec![relay_at(at(pa)), second()];
        let local = Arc::new(PeerStats::default());
        let outbound = crate::net::testing::relaying();
        let mut camera = camera("m", &outbound);
        let m = joined_asking("m", targets(), patient_client(), local.clone(), outbound, camera.keyframe.clone());
        let v = member_with("v", targets(), patient_client());
        if as_second == Second::Announced {
            let handed = backup::Handed {
                links: vec![at(pb)],
                announced: [backup::tag(&backup::identity(&at(pb)))].into(),
            };
            for member in [&m, &v] {
                member.backups.send_replace(handed.clone());
            }
        }
        camera.turn_on();
        let (_reading, _tiles, arrivals) = viewing_of("v", &v.inbound, Some("m"));
        arrivals.more(60, "the viewer never saw m").await;
        tokio::time::sleep(Duration::from_secs(2)).await;
        // What B is offered of m's while A carries: its spare, unless B is a
        // backup m only heard announced.
        let (on_b, _listening) = listening_on(at(pb));
        let spare_on_b = heard_within(&on_b, &camera_path("m"), Duration::from_secs(3)).await;
        eprintln!("A carrying: B offered m's camera {spare_on_b}");
        assert_eq!(spare_on_b, as_second != Second::Announced, "where m's spare is");
        let cut = Instant::now();
        let a = if freeze {
            a.freeze();
            Some(a)
        } else {
            a.stop();
            None
        };
        arrivals.more(60, "the viewer lost m when A went").await;
        eprintln!(
            "A {}: longest gap {:?}, tiles taken down {}, m sending {:?}",
            if freeze { "frozen" } else { "stopped" },
            arrivals.longest_gap(cut),
            arrivals.left(),
            local.sending()
        );
        let a = match a {
            Some(a) => {
                tokio::time::sleep(Duration::from_secs(10)).await;
                a.thaw();
                a
            }
            None => {
                // Each member's session to A is dialled again once, as
                // `Restart::Handoff` does, and then held until A's deadline:
                // two sessions admitted while A drained, not one a second.
                let admitted = admitted_while_draining(pa);
                eprintln!("A stopped: {admitted} sessions admitted while it drained");
                assert!(admitted <= 2, "A was dialled {admitted} times while it drained");
                tokio::time::sleep(Duration::from_secs(2)).await;
                Process::start(pa).expect("A again")
            }
        };
        let back = Instant::now();
        let deadline = back + Duration::from_secs(40);
        while local.sending() != Some(Sending::Relay) && Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let returned = (local.sending() == Some(Sending::Relay)).then(|| back.elapsed());
        tokio::time::sleep(MOVE_OVERLAP + Duration::from_secs(3)).await;
        arrivals.more(30, "the viewer lost m when A came back").await;
        eprintln!(
            "A back: m's media on A after {returned:?}; longest gap {:?}, tiles taken down {}",
            arrivals.longest_gap(back),
            arrivals.left()
        );
        assert_eq!(arrivals.left(), 0, "m's tile was taken down");
        drop((a, b));
    }

    /// `moq auth serve` answering one relay with one key: what makes that
    /// relay take only tokens signed with it. Needs `VDR_TEST_MOQ_BIN`, a
    /// `moq` from moq-cli 0.22: 0.14's auth server answers our relay's
    /// requests with an error.
    struct Auth {
        child: std::process::Child,
        port: u16,
        key: std::path::PathBuf,
    }

    impl Auth {
        fn start(name: &str) -> Option<Auth> {
            let bin = std::env::var("VDR_TEST_MOQ_BIN").ok()?;
            let port = std::net::TcpListener::bind("127.0.0.1:0").ok()?.local_addr().ok()?.port();
            let dir = std::env::temp_dir().join(format!("vdr-test-auth-{name}-{port}"));
            std::fs::create_dir_all(&dir).ok()?;
            let key = dir.join("key.jwk");
            let made = std::process::Command::new(&bin).args(["auth", "generate", "--out"]).arg(&key).output().ok()?;
            if !made.status.success() {
                return None;
            }
            let log = std::fs::File::create(dir.join("auth.log")).ok()?;
            let child = std::process::Command::new(&bin)
                .args(["auth", "serve", "--listen", &format!("127.0.0.1:{port}"), "--key"])
                .arg(&key)
                .stdout(log.try_clone().ok()?)
                .stderr(log)
                .spawn()
                .ok()?;
            Some(Auth { child, port, key })
        }

        /// A token for the room `team`, publishing and subscribing anywhere
        /// in it. Never printed.
        fn token(&self) -> String {
            let bin = std::env::var("VDR_TEST_MOQ_BIN").expect("VDR_TEST_MOQ_BIN");
            let signed = std::process::Command::new(bin)
                // The empty prefix is the whole room; a wildcard is refused.
                .args(["auth", "sign", "--root", "team", "--publish", "", "--subscribe", "", "--key"])
                .arg(&self.key)
                .output()
                .expect("moq auth sign");
            assert!(signed.status.success(), "moq auth sign failed");
            String::from_utf8(signed.stdout).expect("a token").trim().to_string()
        }
    }

    impl Drop for Auth {
        fn drop(&mut self) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }

    /// Two real relays, each taking only tokens signed with its own key, as
    /// two relays run by different people do. A room's main link carries A's
    /// token and its backup B's: both sessions come up, so each relay was
    /// given its own; the call moves to B when A stops. A member whose
    /// backup link carries A's token is turned away by B and stays on A.
    /// Needs `VDR_TEST_RELAY_BIN` and `VDR_TEST_MOQ_BIN`.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore]
    async fn on_two_real_relays_with_tokens_each_relay_gets_its_own() {
        let (Some(auth_a), Some(auth_b)) = (Auth::start("a"), Auth::start("b")) else {
            eprintln!("VDR_TEST_MOQ_BIN is not set; nothing to run");
            return;
        };
        let (pa, pb) = (Reserved::new().release(), Reserved::new().release());
        let Some(a) = Process::start_with(pa, Some(auth_a.port)) else {
            eprintln!("VDR_TEST_RELAY_BIN is not set; nothing to run");
            return;
        };
        let b = Process::start_with(pb, Some(auth_b.port)).expect("B");
        let with = |port: u16, token: &str| {
            let mut url = at(port);
            url.query_pairs_mut().append_pair("jwt", token);
            url
        };
        let (token_a, token_b) = (auth_a.token(), auth_b.token());
        let targets = || vec![relay_at(with(pa, &token_a)), backup_at(with(pb, &token_b))];
        let tag = backup::tag(&backup::identity(&at(pb)));
        let m = on_both("m", targets(), &["v"]);
        let v = on_both("v", targets(), &["m"]);
        let wrong = on_both("x", vec![relay_at(with(pa, &token_a)), backup_at(with(pb, &token_a))], &["m"]);
        v.sees_everyone(30, "v never saw m").await;
        until("m never held both relays", || {
            let held = m.local.held();
            held.contains(&super::super::super::web::HELD_RELAY.to_string()) && held.contains(&tag)
        })
        .await;
        wrong.sees_everyone(30, "x never saw m on the main relay").await;
        tokio::time::sleep(Duration::from_secs(5)).await;
        assert!(!wrong.local.held().contains(&tag), "B let in a session with A's token");
        let cut = Instant::now();
        a.stop();
        until("m never moved to the backup", || m.local.sending() == Some(backup_sending(&at(pb)))).await;
        v.sees_everyone(50, "v lost m when A stopped").await;
        eprintln!("tokens, A stopped: v's longest gap for m {:?}", v.reads[0].1.longest_gap(cut));
        drop(b);
    }

    /// Three members who hold different relays: x both, y only B, z only A.
    /// Who sees whom, and whether anything runs away; then a member offering
    /// its whole origin on both, as a host does, and what bridging costs it.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore]
    async fn on_two_real_relays_members_on_one_each_meet_only_through_a_bridge() {
        let Some(((a, pa), (b, pb))) = two_relays().await else {
            eprintln!("VDR_TEST_RELAY_BIN is not set; nothing to run");
            return;
        };
        let x = node("x", &[(pa, Some(0)), (pb, Some(price::SPARE))]);
        let y = node("y", &[(pb, Some(0))]);
        let z = node("z", &[(pa, Some(0))]);
        let members = [("x", &x), ("y", &y), ("z", &z)];
        let mut tallies = Vec::new();
        for (viewer, at) in members {
            for (who, _) in members {
                if who != viewer {
                    let (reading, tally) = tally(&at.inbound, who);
                    tallies.push((viewer, who, reading, tally));
                }
            }
        }
        let all: Vec<&moq_tokio::Connecting> = members.iter().flat_map(|(_, node)| node.connections.iter()).collect();
        connected(&all).await;
        tokio::time::sleep(Duration::from_secs(5)).await;
        let sees = |tallies: &[(&str, &str, Abort, Tally)]| {
            tallies.iter().map(|(viewer, who, _, tally)| format!("{viewer}←{who}:{}", tally.count())).collect::<Vec<_>>()
        };
        eprintln!("split: frames seen {:?}", sees(&tallies));
        let seen = |tallies: &[(&str, &str, Abort, Tally)], viewer: &str, who: &str| {
            tallies.iter().find(|(v, w, ..)| *v == viewer && *w == who).is_some_and(|(.., tally)| tally.count() > 0)
        };
        assert!(seen(&tallies, "x", "y") && seen(&tallies, "x", "z") && seen(&tallies, "y", "x") && seen(&tallies, "z", "x"));
        assert!(!seen(&tallies, "y", "z") && !seen(&tallies, "z", "y"), "y and z met with nobody bridging them");
        let used = traffic(&all, Duration::from_secs(20)).await;
        eprintln!("split over 20 s: (received, sent) B/s x→A, x→B, y→B, z→A {used:?}");

        let h = bridge(&[pa, pb]);
        connected(&h.connections.iter().collect::<Vec<_>>()).await;
        let bridged = Instant::now();
        let deadline = bridged + Duration::from_secs(15);
        while !(seen(&tallies, "y", "z") && seen(&tallies, "z", "y")) && Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        eprintln!("bridged: y and z meet after {:?}", bridged.elapsed());
        tokio::time::sleep(Duration::from_secs(3)).await;
        let counts: Vec<usize> = tallies.iter().map(|(.., tally)| tally.count()).collect();
        let mut watched: Vec<&moq_tokio::Connecting> = all.clone();
        watched.extend(h.connections.iter());
        let used = traffic(&watched, Duration::from_secs(20)).await;
        let frames: Vec<String> = tallies
            .iter()
            .zip(&counts)
            .map(|((viewer, who, _, tally), from)| format!("{viewer}←{who}:{}/s", (tally.count() - from) / 20))
            .collect();
        eprintln!("bridged over 20 s: frames {frames:?}");
        eprintln!("bridged over 20 s: (received, sent) B/s x→A, x→B, y→B, z→A, h→A, h→B {used:?}");
        let doubled: Vec<usize> = tallies.iter().map(|(.., tally)| tally.doubled(bridged)).collect();
        eprintln!("bridged: doubled frames per pair {doubled:?}");
        assert!(seen(&tallies, "y", "z") && seen(&tallies, "z", "y"), "the bridge did not join y and z");
        drop((a, b));
    }
}
