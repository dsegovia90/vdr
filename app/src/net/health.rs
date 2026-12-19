//! How healthy each node of a call is (the relay, each host), as a measure
//! only: nothing here prices a route, moves the call or says anything in
//! presence. It is logged and written to `--stats`, so real calls can show
//! how often a node is slow before anything acts on it, and shown on the
//! Topology tab's map ([`Shown`]) while that is open, and only then.
//!
//! **Two kinds of evidence.** Our own session to each node (its round trip,
//! its loss, what it carried), sampled once a second from the statistics the
//! quiet detector already reads; and what receivers report about media that
//! reaches them through that node (`seen` in presence, and our own judgement
//! of each sender).
//!
//! **Our own sessions show loss only on the way up.** The loss counters are
//! the transport's own count of packets it sent and declared lost (read in
//! web-transport-iroh's `Stats`, which hands over the connection's
//! `lost_packets`), and QUIC declares lost only packets that ask for an
//! acknowledgement, never acknowledgements themselves (RFC 9002, not read in
//! the transport's code). So a session that mostly receives shows
//! next to no loss whatever happens on its way down, and loss is judged only
//! on a session we send on ([`SENDING_KBPS`]). Trouble on the way down is
//! visible only through receivers' reports: frames late or missing.
//!
//! **An idle session's round trip is its keep-alives'.** A session carrying
//! nothing but keep-alives (every second on `http(s)`, about every five on
//! iroh, see `quiet`; over iroh it is the selected path's, read in
//! web-transport-iroh) has a round trip that is real but up to that old, and
//! taken on an empty path; it is marked `idle`.
//!
//! **Sampling costs nothing new.** The quiet detector already reads every
//! live session's statistics each pass; the same read is kept whole here,
//! once a second. A read only asks the session's driver for a fresh sample
//! of the transport's counters (read in moq-net's `Session::stats`).
//!
//! **The receive estimate is logged, never judged.** `estimated_recv_rate`
//! is the far side's own send estimate, reported over PROBE; on an idle
//! session it says only what the far side was given to send (inferred: an
//! application-limited estimator reports roughly what it carries).
//!
//! **A bad node, not one person.** A report verdict stands only if it still
//! holds with any one person taken out, as sender and as receiver: one
//! person's download makes a column of bad views, one person's upload a row,
//! and neither survives removing that person. A poor round trip of ours
//! counts against the node only while another session of ours is fast, and
//! our own sessions saying "slow" when the room's reports say "fine" is
//! slow from here only. A call of two has no views that survive removing
//! someone, so its verdicts rest on our own sessions.
//!
//! **A view is credited to one node of its path.** Another receiver's, to
//! the sender's first hop, on the sender's word (their `via`); our own, to
//! the last hop, the session of ours the media came in on, which we observe
//! (`arrival`). Both are wrong when a host bridges a sender through the
//! relay to a receiver, so `--stats` carries the counts behind each verdict
//! (`views`, `views_poor`, `views_held`) for such cases to be found later.
//! Without our own views, three people make only four views of a node, and
//! no verdict of reports survives taking one person out.
//!
//! **The numbers are guesses** except where they are `quality`'s, to be
//! tuned against real slow calls.
//!
//! Pure: times are passed in, no I/O, no atomics.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::time::{Duration, Instant};

use super::arrival::{Arrival, Sending};
use super::quality::{self, Judge, Quality, Seen};

/// Seven samples a second apart: six seconds, as [`quality::LossWindow`].
const SAMPLES: usize = 7;
/// Below this each way, a session carries keep-alives only.
pub(crate) const IDLE_KBPS: u32 = 32;
/// From this up, we send enough on a session for its loss to mean something.
pub(crate) const SENDING_KBPS: u32 = 64;
/// A round trip held from here (a guess; poor is `quality`'s).
pub(crate) const RTT_HELD: u32 = 250;
/// Another session of ours under this is "fine": the slow one is the node.
pub(crate) const RTT_FINE: u32 = 200;
/// How long a better verdict must hold before it is taken.
pub(crate) const HOLD: Duration = Duration::from_secs(10);
/// How often the debug line sums every node up.
pub(crate) const SUMMARY_EVERY: Duration = Duration::from_secs(10);

/// What our verdict on a node is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Health {
    Good,
    Held,
    Sluggish,
    Unknown,
}

impl Health {
    pub(crate) fn word(self) -> &'static str {
        match self {
            Health::Good => "good",
            Health::Held => "held",
            Health::Sluggish => "sluggish",
            Health::Unknown => "unknown",
        }
    }

    fn quality(self) -> Quality {
        match self {
            Health::Good => Quality::Good,
            Health::Held => Quality::Held,
            Health::Sluggish => Quality::Poor,
            Health::Unknown => Quality::Unknown,
        }
    }

    fn of(quality: Quality) -> Health {
        match quality {
            Quality::Good => Health::Good,
            Quality::Held => Health::Held,
            Quality::Poor => Health::Sluggish,
            Quality::Unknown => Health::Unknown,
        }
    }

    fn worse_than_good(self) -> bool {
        matches!(self, Health::Held | Health::Sluggish)
    }
}

/// What a verdict rests on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Why {
    /// Our session's round trip.
    OwnRtt,
    /// Our session's loss on the way up.
    OwnLoss,
    /// Receivers' views through the node.
    Reports,
    /// Slow from our session, fine in everyone's views.
    HereOnly,
    /// Every session of ours is slow: likely our own link.
    Ours,
    None,
}

impl Why {
    pub(crate) fn word(self) -> &'static str {
        match self {
            Why::OwnRtt => "own_rtt",
            Why::OwnLoss => "own_loss",
            Why::Reports => "reports",
            Why::HereOnly => "here_only",
            Why::Ours => "ours",
            Why::None => "none",
        }
    }
}

/// A node: the relay (or wherever the room meets), a backup relay by its
/// tag, or a host by endpoint id.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum Node {
    Relay,
    /// A backup relay, by `backup::tag`: never its link.
    Backup(String),
    Host(String),
}

impl Node {
    /// From the key views use: `"relay"`, a backup's tag, or an id.
    fn from_key(key: &str) -> Node {
        match key {
            RELAY => Node::Relay,
            tag if super::backup::valid_tag(tag) => Node::Backup(tag.to_string()),
            id => Node::Host(id.to_string()),
        }
    }

    pub(crate) fn key(&self) -> &str {
        match self {
            Node::Relay => RELAY,
            Node::Backup(tag) => tag,
            Node::Host(id) => id,
        }
    }

    /// How a sentence names it: never an address; a backup as
    /// `backup <8 hex>`, a host by its short id.
    pub(crate) fn spoken(&self) -> String {
        match self {
            Node::Relay => "the relay".to_string(),
            Node::Backup(tag) => super::backup::spoken(tag),
            Node::Host(id) => format!("host {}", crate::name::short(id)),
        }
    }
}

const RELAY: &str = "relay";

/// One reading of a session's running totals.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Sample {
    pub(crate) rtt_ms: Option<u32>,
    pub(crate) bytes_sent: Option<u64>,
    pub(crate) bytes_received: Option<u64>,
    pub(crate) packets_sent: Option<u64>,
    pub(crate) packets_lost: Option<u64>,
    pub(crate) down_est_kbps: Option<u32>,
}

impl Sample {
    /// `down` is the session's receive estimate (`recv_bandwidth`), which
    /// moq-net keeps apart from its stats.
    pub(crate) fn of(stats: &moq_net::session::Stats, down: Option<moq_net::bandwidth::Rate>) -> Self {
        Sample {
            rtt_ms: stats.rtt.map(|rtt| rtt.as_millis().min(u128::from(u32::MAX)) as u32),
            bytes_sent: stats.bytes_sent,
            bytes_received: stats.bytes_received,
            packets_sent: stats.packets_sent,
            packets_lost: stats.packets_lost,
            down_est_kbps: down.map(|rate| (rate.as_bps() / 1000).min(u64::from(u32::MAX)) as u32),
        }
    }

    /// Whether any running total went backwards: a new connection.
    fn behind(&self, before: &Sample) -> bool {
        let back = |now: Option<u64>, was: Option<u64>| matches!((now, was), (Some(now), Some(was)) if now < was);
        back(self.bytes_sent, before.bytes_sent)
            || back(self.bytes_received, before.bytes_received)
            || back(self.packets_sent, before.packets_sent)
            || back(self.packets_lost, before.packets_lost)
    }
}

/// One session's last few seconds of samples.
#[derive(Clone, Debug, Default)]
pub(crate) struct Window {
    samples: VecDeque<(Instant, Sample)>,
}

impl Window {
    /// Whether a second has passed since the last sample.
    pub(crate) fn due(&self, now: Instant) -> bool {
        self.samples
            .back()
            .is_none_or(|(at, _)| now.saturating_duration_since(*at) >= Duration::from_secs(1))
    }

    pub(crate) fn push(&mut self, now: Instant, sample: Sample) {
        if self.samples.back().is_some_and(|(_, last)| sample.behind(last)) {
            self.samples.clear();
        }
        if self.samples.len() == SAMPLES {
            self.samples.pop_front();
        }
        self.samples.push_back((now, sample));
    }

    pub(crate) fn clear(&mut self) {
        self.samples.clear();
    }

    /// The session summed up, once there are two samples a second apart.
    pub(crate) fn own(&self, node: Node, carrier: bool) -> Option<Own> {
        let (&(t0, first), &(t1, last)) = (self.samples.front()?, self.samples.back()?);
        let ms = t1.saturating_duration_since(t0).as_millis() as u64;
        if ms < 1000 {
            return None;
        }
        let kbps = |a: Option<u64>, b: Option<u64>| {
            Some((b?.saturating_sub(a?).saturating_mul(8) / ms).min(u64::from(u32::MAX)) as u32)
        };
        let rx_kbps = kbps(first.bytes_received, last.bytes_received);
        let tx_kbps = kbps(first.bytes_sent, last.bytes_sent);
        let idle = rx_kbps.unwrap_or(0) < IDLE_KBPS && tx_kbps.unwrap_or(0) < IDLE_KBPS;
        let loss = match (first.packets_sent, last.packets_sent, first.packets_lost, last.packets_lost) {
            (Some(s0), Some(s1), Some(l0), Some(l1)) if tx_kbps.unwrap_or(0) >= SENDING_KBPS && s1 > s0 => {
                Some((l1.saturating_sub(l0).saturating_mul(1000) / (s1 - s0)).min(1000) as u32)
            }
            _ => None,
        };
        Some(Own {
            node,
            rtt_ms: last.rtt_ms,
            loss,
            rx_kbps,
            tx_kbps,
            down_est_kbps: last.down_est_kbps,
            idle,
            carrier,
        })
    }
}

/// One session of ours, summed up over its window.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Own {
    pub(crate) node: Node,
    pub(crate) rtt_ms: Option<u32>,
    /// On the way up, in tenths of a percent; only while we send enough.
    pub(crate) loss: Option<u32>,
    pub(crate) rx_kbps: Option<u32>,
    pub(crate) tx_kbps: Option<u32>,
    /// The far side's send estimate towards us. Logged, never judged.
    pub(crate) down_est_kbps: Option<u32>,
    /// Keep-alives only: its round trip is theirs.
    pub(crate) idle: bool,
    /// It carries our media.
    pub(crate) carrier: bool,
}

/// What one receiver gets from one sender, credited to the node between.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct View {
    pub(crate) sender: String,
    pub(crate) receiver: String,
    pub(crate) node: String,
    pub(crate) q: Quality,
}

/// The node a sender's media goes to first, by what they say.
pub(crate) fn node_of_sending(sending: &Sending) -> Option<String> {
    match sending {
        Sending::Relay => Some(RELAY.to_string()),
        Sending::Backup(tag) => Some(tag.clone()),
        Sending::Host(id) => Some(id.clone()),
        // Straight to their guests: they are the node, and a person.
        Sending::Guests => None,
    }
}

/// The node someone's media reached us through: the session of ours it
/// came in on, the main relay, a backup by its tag, or a host (`arrival`).
/// Observed, not anyone's word. A sender on a host whose media the relay
/// carries to us is credited to the relay, the last node before us.
pub(crate) fn node_of_arrival(arrival: &Arrival) -> Option<String> {
    match arrival {
        Arrival::Direct => None,
        Arrival::Relay { .. } => Some(RELAY.to_string()),
        Arrival::Backup { tag, .. } => Some(tag.clone()),
        Arrival::Host { id, .. } => Some(id.clone()),
    }
}

/// Someone else in the room, as far as views go.
pub(crate) struct Peer<'a> {
    pub(crate) id: &'a str,
    /// Where their media goes first, as a node key.
    pub(crate) via: Option<String>,
    /// What they say they get from each sender; empty when they do not say.
    pub(crate) seen: BTreeMap<String, Seen>,
    /// The node their media reaches us through.
    pub(crate) arrival: Option<String>,
}

/// Every view in the room we can credit to a node: ours of each peer, and
/// each peer's of each sender we can place. A sender who says no `via` is
/// left out rather than guessed at.
pub(crate) fn views(me: &str, ours: &BTreeMap<String, Seen>, our_via: Option<String>, peers: &[Peer<'_>]) -> Vec<View> {
    let mut out = Vec::new();
    let mut add = |sender: &str, receiver: &str, node: Option<&String>, q: Quality| {
        let Some(node) = node else { return };
        // A node that is one of the two ends is a person, not a node between.
        if node == sender || node == receiver || q == Quality::Unknown {
            return;
        }
        out.push(View {
            sender: sender.to_string(),
            receiver: receiver.to_string(),
            node: node.clone(),
            q,
        });
    };
    for peer in peers {
        if let Some(seen) = ours.get(peer.id) {
            add(peer.id, me, peer.arrival.as_ref(), seen.q);
        }
    }
    for receiver in peers {
        for (sender, seen) in &receiver.seen {
            let via = if sender == me {
                our_via.as_ref()
            } else {
                match peers.iter().find(|peer| peer.id == sender) {
                    Some(peer) => peer.via.as_ref(),
                    None => continue,
                }
            };
            add(sender, receiver.id, via, seen.q);
        }
    }
    out
}

/// The views through one node, counted, and what they say together.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Tally {
    pub(crate) views: usize,
    pub(crate) poor: usize,
    pub(crate) held: usize,
    /// Good, held or poor only when it survives taking out any one person.
    pub(crate) q: Quality,
}

/// At least two views at `level` or worse, and half or more of them.
fn bad(views: &[&View], level: Quality) -> bool {
    let worse = views
        .iter()
        .filter(|view| match level {
            Quality::Poor => view.q == Quality::Poor,
            _ => matches!(view.q, Quality::Held | Quality::Poor),
        })
        .count();
    worse >= 2 && worse * 2 >= views.len()
}

/// Whether `test` holds for the views, and for them with any one person
/// taken out, with something left each time.
fn robust(views: &[&View], test: impl Fn(&[&View]) -> bool) -> bool {
    let people: BTreeSet<&str> = views.iter().flat_map(|view| [view.sender.as_str(), view.receiver.as_str()]).collect();
    !views.is_empty()
        && test(views)
        && people.iter().all(|person| {
            let rest: Vec<&View> = views.iter().copied().filter(|view| view.sender != *person && view.receiver != *person).collect();
            !rest.is_empty() && test(&rest)
        })
}

pub(crate) fn tally(views: &[View], node: &str) -> Tally {
    let through: Vec<&View> = views.iter().filter(|view| view.node == node).collect();
    let q = if robust(&through, |views| bad(views, Quality::Poor)) {
        Quality::Poor
    } else if robust(&through, |views| bad(views, Quality::Held)) {
        Quality::Held
    } else if robust(&through, |views| !bad(views, Quality::Held)) {
        Quality::Good
    } else {
        Quality::Unknown
    };
    Tally {
        views: through.len(),
        poor: through.iter().filter(|view| view.q == Quality::Poor).count(),
        held: through.iter().filter(|view| view.q == Quality::Held).count(),
        q,
    }
}

/// A verdict before hysteresis, with what it rests on and why in words.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Verdict {
    pub(crate) health: Health,
    pub(crate) why: Why,
    pub(crate) reason: String,
}

fn verdict_of(health: Health, why: Why, reason: String) -> Verdict {
    Verdict { health, why, reason }
}

/// What our own session to a node says, beside our other sessions.
fn own_verdict(own: &Own, others: &[&Own]) -> Verdict {
    let rtt = own.rtt_ms;
    let keepalive = if own.idle { ", keep-alive only" } else { "" };
    let fastest = others
        .iter()
        .filter_map(|other| Some((other.rtt_ms?, *other)))
        .min_by_key(|(rtt, _)| *rtt)
        .filter(|(rtt, _)| *rtt < RTT_FINE);
    if let Some(ms) = rtt.filter(|ms| *ms >= quality::RTT_POOR) {
        return match fastest {
            Some((fast, other)) => verdict_of(
                Health::Sluggish,
                Why::OwnRtt,
                format!("round trip {ms} ms{keepalive} while {} is {fast} ms", other.node.spoken()),
            ),
            None => verdict_of(
                Health::Held,
                Why::Ours,
                format!("round trip {ms} ms{keepalive}, and no session of ours is fast: could be our own link"),
            ),
        };
    }
    if let Some(loss) = own.loss.filter(|loss| *loss >= quality::LOSS_HELD) {
        return verdict_of(
            Health::Held,
            Why::OwnLoss,
            format!("losing {:.1}% on the way up: could be our own link", f64::from(loss) / 10.0),
        );
    }
    if let Some(ms) = rtt.filter(|ms| *ms >= RTT_HELD) {
        return verdict_of(Health::Held, Why::OwnRtt, format!("round trip {ms} ms{keepalive}"));
    }
    match rtt {
        Some(ms) => verdict_of(Health::Good, Why::OwnRtt, format!("round trip {ms} ms{keepalive}")),
        None => verdict_of(Health::Unknown, Why::None, "nothing to judge by".to_string()),
    }
}

/// A node's verdict from our session to it (if we hold one), our other
/// sessions, and the views through it.
pub(crate) fn verdict(own: Option<&Own>, others: &[&Own], tally: Tally) -> Verdict {
    let mine = own.map(|own| own_verdict(own, others));
    let views = |what: &str, count: usize| {
        format!("{count} of {} views through it are {what}, not one person's", tally.views)
    };
    if tally.q == Quality::Poor {
        return verdict_of(Health::Sluggish, Why::Reports, views("poor", tally.poor));
    }
    if let Some(mine) = &mine {
        if mine.health == Health::Sluggish {
            if tally.q == Quality::Good {
                return verdict_of(Health::Held, Why::HereOnly, format!("{}; everyone's views through it are fine", mine.reason));
            }
            return mine.clone();
        }
    }
    if tally.q == Quality::Held {
        return verdict_of(Health::Held, Why::Reports, views("held or worse", tally.poor + tally.held));
    }
    if let Some(mine) = mine.as_ref().filter(|mine| mine.health == Health::Held) {
        return mine.clone();
    }
    if let Some(mine) = mine.as_ref().filter(|mine| mine.health == Health::Good) {
        return mine.clone();
    }
    if tally.q == Quality::Good {
        return verdict_of(Health::Good, Why::Reports, format!("{} views through it are fine", tally.views));
    }
    verdict_of(Health::Unknown, Why::None, "nothing to judge by".to_string())
}

/// One node as of a tick.
#[derive(Clone, Debug)]
pub(crate) struct Entry {
    pub(crate) node: Node,
    /// After hysteresis.
    pub(crate) shown: Health,
    pub(crate) raw: Verdict,
    pub(crate) own: Option<Own>,
    pub(crate) tally: Tally,
}

/// A node whose shown verdict changed, for the log.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Change {
    pub(crate) node: Node,
    /// `None` for the first verdict on this node.
    pub(crate) from: Option<Health>,
    pub(crate) to: Health,
    pub(crate) reason: String,
}

impl Change {
    /// Worth an info line: it is, or was, worse than good. Settling to good
    /// at a join is not.
    pub(crate) fn loud(&self) -> bool {
        self.to.worse_than_good() || self.from.is_some_and(Health::worse_than_good)
    }

    pub(crate) fn said(&self) -> String {
        match self.from {
            Some(from) => format!("{} now looks {} (was {}): {}", self.node.spoken(), self.to.word(), from.word(), self.reason),
            None => format!("{} looks {}: {}", self.node.spoken(), self.to.word(), self.reason),
        }
    }
}

/// Every node's verdict across ticks.
#[derive(Debug, Default)]
pub(crate) struct Nodes {
    judges: BTreeMap<Node, (Judge, Option<Health>)>,
    summed: Option<Instant>,
}

impl Nodes {
    /// One tick: every node we hold a session to or see views through
    /// (never ourselves), judged, and those whose shown verdict changed.
    pub(crate) fn tick(&mut self, now: Instant, me: &str, owns: &[Own], views: &[View]) -> (Vec<Entry>, Vec<Change>) {
        let mut nodes: BTreeSet<Node> = owns.iter().map(|own| own.node.clone()).collect();
        nodes.extend(views.iter().map(|view| Node::from_key(&view.node)));
        nodes.retain(|node| node.key() != me);
        self.judges.retain(|node, _| nodes.contains(node));
        let mut entries = Vec::new();
        let mut changes = Vec::new();
        for node in nodes {
            let own = owns.iter().find(|own| own.node == node);
            let others: Vec<&Own> = owns.iter().filter(|other| other.node != node).collect();
            let tally = tally(views, node.key());
            let raw = verdict(own, &others, tally);
            let (judge, said) = self.judges.entry(node.clone()).or_insert_with(|| (Judge::with_hold(HOLD), None));
            let shown = Health::of(judge.observe(raw.health.quality(), now));
            if *said != Some(shown) {
                changes.push(Change {
                    node: node.clone(),
                    from: *said,
                    to: shown,
                    reason: raw.reason.clone(),
                });
                *said = Some(shown);
            }
            entries.push(Entry {
                node,
                shown,
                raw,
                own: own.cloned(),
                tally,
            });
        }
        (entries, changes)
    }

    /// Whether the summary line is due, every [`SUMMARY_EVERY`].
    pub(crate) fn summary_due(&mut self, now: Instant) -> bool {
        if self.summed.is_some_and(|at| now.saturating_duration_since(at) < SUMMARY_EVERY) {
            return false;
        }
        self.summed = Some(now);
        true
    }
}

/// Every node in one line, for the periodic debug line.
pub(crate) fn summary(entries: &[Entry]) -> String {
    if entries.is_empty() {
        return "link health: no nodes".to_string();
    }
    let parts: Vec<String> = entries
        .iter()
        .map(|entry| {
            let mut said = Vec::new();
            if let Some(own) = &entry.own {
                if let Some(rtt) = own.rtt_ms {
                    said.push(format!("rtt {rtt} ms"));
                }
                if let Some(loss) = own.loss {
                    said.push(format!("loss {:.1}% up", f64::from(loss) / 10.0));
                }
                if own.idle {
                    said.push("keep-alive only".to_string());
                } else if let (Some(rx), Some(tx)) = (own.rx_kbps, own.tx_kbps) {
                    said.push(format!("{rx}/{tx} kbps in/out"));
                }
                if own.carrier {
                    said.push("carries our media".to_string());
                }
            } else {
                said.push("no session of ours".to_string());
            }
            if entry.tally.views > 0 {
                said.push(format!("{} views, {} poor, {} held", entry.tally.views, entry.tally.poor, entry.tally.held));
            }
            format!("{} {} ({})", entry.node.spoken(), entry.shown.word(), said.join(", "))
        })
        .collect();
    format!("link health: {}", parts.join("; "))
}

/// A node's verdict as the Topology tab's map shows it: the entry with its
/// figures rounded to what is written, so that two ticks which read the same
/// compare equal and the map's poller, which sends only a change, stays
/// quiet. Round trips jitter by a few milliseconds every second; unrounded,
/// every tick would wake the page.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Shown {
    pub(crate) node: Node,
    /// After hysteresis: what the map draws.
    pub(crate) shown: Health,
    /// Before it, so the readout can say when better is on its way.
    pub(crate) raw: Health,
    pub(crate) why: Why,
    /// Our own session to it; `None` when we hold none.
    pub(crate) session: Option<Session>,
    /// Views through it, and how many of them count against it (poor for
    /// sluggish, held or worse for held). Zero unless the verdict rests on
    /// views, so a count that changes behind another reason changes nothing.
    pub(crate) views: usize,
    pub(crate) bad: usize,
}

/// Our own session to a node, rounded for the screen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Session {
    /// To the nearest 10 ms.
    pub(crate) rtt_ms: Option<u32>,
    /// On the way up, in whole percent, rounded down so that 0 is "under
    /// 1%"; `None` while we send too little on it for loss to mean anything.
    pub(crate) loss_pct: Option<u32>,
    pub(crate) idle: bool,
    pub(crate) carrier: bool,
}

impl Health {
    /// Better first; unknown is not on the scale, as for the judge.
    fn rank(self) -> Option<u8> {
        match self {
            Health::Good => Some(0),
            Health::Held => Some(1),
            Health::Sluggish => Some(2),
            Health::Unknown => None,
        }
    }
}

impl Shown {
    /// Whether the raw verdict is better than the one shown: the judge is
    /// waiting out [`HOLD`] before it takes it.
    pub(crate) fn better_pending(&self) -> bool {
        matches!((self.raw.rank(), self.shown.rank()), (Some(raw), Some(shown)) if raw < shown)
    }
}

/// An entry as the map shows it.
pub(crate) fn shown(entry: &Entry) -> Shown {
    let (views, bad) = match (entry.raw.why, entry.raw.health) {
        (Why::Reports, Health::Sluggish) => (entry.tally.views, entry.tally.poor),
        (Why::Reports | Why::HereOnly, _) => (entry.tally.views, entry.tally.poor + entry.tally.held),
        _ => (0, 0),
    };
    Shown {
        node: entry.node.clone(),
        shown: entry.shown,
        raw: entry.raw.health,
        why: entry.raw.why,
        session: entry.own.as_ref().map(|own| Session {
            rtt_ms: own.rtt_ms.map(|ms| ms.saturating_add(5) / 10 * 10),
            loss_pct: own.loss.map(|tenths| tenths / 10),
            idle: own.idle,
            carrier: own.carrier,
        }),
        views,
        bad,
    }
}

/// One node's entry in a `--stats` line. Hosts by full id, as `peer` is.
pub(crate) fn stats(entry: &Entry) -> serde_json::Value {
    let own = entry.own.as_ref();
    serde_json::json!({
        "node": entry.node.key(),
        "verdict": entry.shown.word(),
        "raw": entry.raw.health.word(),
        "why": entry.raw.why.word(),
        "rtt_ms": own.and_then(|own| own.rtt_ms),
        "loss_pct": own.and_then(|own| own.loss).map(|loss| f64::from(loss) / 10.0),
        "rx_kbps": own.and_then(|own| own.rx_kbps),
        "tx_kbps": own.and_then(|own| own.tx_kbps),
        "down_est_kbps": own.and_then(|own| own.down_est_kbps),
        "idle": own.map(|own| own.idle),
        "carrier": own.map(|own| own.carrier),
        "views": entry.tally.views,
        "views_poor": entry.tally.poor,
        "views_held": entry.tally.held,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_backup_is_its_own_node_named_by_its_tag() {
        let tag = "relay:0123abcd";
        assert_eq!(Node::from_key(tag), Node::Backup(tag.to_string()));
        assert_eq!(Node::from_key("relay:nope"), Node::Host("relay:nope".to_string()), "not a tag: as before");
        assert_eq!(Node::Backup(tag.to_string()).key(), tag);
        assert_eq!(Node::Backup(tag.to_string()).spoken(), "backup 0123abcd");
        assert_eq!(node_of_sending(&Sending::Backup(tag.to_string())).as_deref(), Some(tag));
        let backup = Arrival::Backup { tag: tag.to_string(), from: None };
        assert_eq!(node_of_arrival(&backup).as_deref(), Some(tag));
        // The session we read them on, whatever they say: on a host the
        // relay carries to us, they are the relay's.
        assert_eq!(node_of_arrival(&Arrival::Relay { from: Some("h".repeat(64)) }).as_deref(), Some(RELAY));
        let host = Arrival::Host { id: "h".repeat(64), from: None };
        assert_eq!(node_of_arrival(&host), Some("h".repeat(64)));
        assert_eq!(node_of_arrival(&Arrival::Direct), None);
    }

    fn id(c: char) -> String {
        c.to_string().repeat(64)
    }

    fn own(node: Node, rtt: u32) -> Own {
        Own {
            node,
            rtt_ms: Some(rtt),
            loss: None,
            rx_kbps: Some(500),
            tx_kbps: Some(500),
            down_est_kbps: None,
            idle: false,
            carrier: false,
        }
    }

    fn host(c: char) -> Node {
        Node::Host(id(c))
    }

    fn view(sender: char, receiver: char, node: &str, q: Quality) -> View {
        View {
            sender: id(sender),
            receiver: id(receiver),
            node: node.to_string(),
            q,
        }
    }

    /// Every view among `people` through the relay, `q` unless `bad` says.
    fn room(people: &[char], q: impl Fn(char, char) -> Quality) -> Vec<View> {
        let mut out = Vec::new();
        for &s in people {
            for &r in people {
                if s != r {
                    out.push(view(s, r, RELAY, q(s, r)));
                }
            }
        }
        out
    }

    fn sample(rtt: u32, sent: u64, received: u64, packets: u64, lost: u64) -> Sample {
        Sample {
            rtt_ms: Some(rtt),
            bytes_sent: Some(sent),
            bytes_received: Some(received),
            packets_sent: Some(packets),
            packets_lost: Some(lost),
            down_est_kbps: None,
        }
    }

    #[test]
    fn a_window_needs_a_second_and_takes_one_sample_a_second() {
        let start = Instant::now();
        let mut window = Window::default();
        assert!(window.due(start));
        window.push(start, sample(40, 0, 0, 0, 0));
        assert!(!window.due(start + Duration::from_millis(500)));
        assert!(window.own(Node::Relay, false).is_none());
        window.push(start + Duration::from_secs(1), sample(40, 125_000, 0, 100, 10));
        let own = window.own(Node::Relay, true).unwrap();
        assert_eq!((own.tx_kbps, own.rx_kbps, own.idle, own.carrier), (Some(1000), Some(0), false, true));
        assert_eq!(own.loss, Some(100), "10 of 100 sent lost is 10%");
    }

    #[test]
    fn loss_is_judged_only_on_a_session_we_send_on() {
        let start = Instant::now();
        let mut window = Window::default();
        window.push(start, sample(40, 0, 0, 0, 0));
        // Receiving a megabit, sending only acknowledgements and keep-alives.
        window.push(start + Duration::from_secs(1), sample(40, 2_000, 125_000, 50, 5));
        let own = window.own(Node::Relay, false).unwrap();
        assert_eq!(own.loss, None);
        assert!(!own.idle);
    }

    #[test]
    fn a_session_with_keep_alives_only_is_idle_and_says_so() {
        let start = Instant::now();
        let mut window = Window::default();
        window.push(start, sample(30, 0, 0, 0, 0));
        window.push(start + Duration::from_secs(2), sample(30, 300, 300, 4, 0));
        let own = window.own(host('h'), false).unwrap();
        assert!(own.idle);
        let verdict = verdict(Some(&own), &[], Tally::default());
        assert_eq!(verdict.health, Health::Good);
        assert!(verdict.reason.contains("keep-alive only"), "{}", verdict.reason);
    }

    #[test]
    fn totals_that_go_backwards_start_the_window_again() {
        let start = Instant::now();
        let mut window = Window::default();
        window.push(start, sample(40, 1_000_000, 0, 1000, 0));
        window.push(start + Duration::from_secs(1), sample(40, 10, 0, 1, 0));
        assert!(window.own(Node::Relay, false).is_none());
    }

    #[test]
    fn a_slow_session_while_another_is_fast_is_the_node() {
        let relay = own(Node::Relay, 600);
        let other = own(host('h'), 40);
        let verdict = verdict(Some(&relay), &[&other], Tally::default());
        assert_eq!((verdict.health, verdict.why), (Health::Sluggish, Why::OwnRtt));
        assert!(verdict.reason.contains(&format!("host {}", crate::name::short(&id('h')))), "{}", verdict.reason);
    }

    #[test]
    fn every_session_slow_is_likely_our_own_link() {
        let relay = own(Node::Relay, 600);
        let other = own(host('h'), 500);
        let verdict = verdict(Some(&relay), &[&other], Tally::default());
        assert_eq!((verdict.health, verdict.why), (Health::Held, Why::Ours));
        assert_eq!(super::verdict(Some(&relay), &[], Tally::default()).why, Why::Ours);
    }

    #[test]
    fn loss_of_ours_is_never_more_than_held() {
        let mut relay = own(Node::Relay, 40);
        relay.loss = Some(200);
        let other = own(host('h'), 40);
        let verdict = verdict(Some(&relay), &[&other], Tally::default());
        assert_eq!((verdict.health, verdict.why), (Health::Held, Why::OwnLoss));
    }

    #[test]
    fn a_node_bad_for_everyone_is_sluggish_by_reports() {
        let views = room(&['a', 'b', 'c'], |_, _| Quality::Poor);
        let tally = tally(&views, RELAY);
        assert_eq!((tally.views, tally.poor, tally.q), (6, 6, Quality::Poor));
        let verdict = verdict(None, &[], tally);
        assert_eq!((verdict.health, verdict.why), (Health::Sluggish, Why::Reports));
    }

    #[test]
    fn one_persons_download_is_not_the_node() {
        let views = room(&['a', 'b', 'c'], |_, r| if r == 'c' { Quality::Poor } else { Quality::Good });
        assert_eq!(tally(&views, RELAY).q, Quality::Good);
    }

    #[test]
    fn one_persons_upload_is_not_the_node() {
        let views = room(&['a', 'b', 'c', 'd'], |s, _| if s == 'a' { Quality::Poor } else { Quality::Good });
        assert_eq!(tally(&views, RELAY).q, Quality::Good);
    }

    #[test]
    fn held_views_spread_across_the_room_hold_the_node() {
        let views = room(&['a', 'b', 'c'], |_, _| Quality::Held);
        let verdict = verdict(None, &[], tally(&views, RELAY));
        assert_eq!((verdict.health, verdict.why), (Health::Held, Why::Reports));
    }

    #[test]
    fn two_people_say_nothing_about_the_node_by_themselves() {
        let views = room(&['a', 'b'], |_, _| Quality::Poor);
        assert_eq!(tally(&views, RELAY).q, Quality::Unknown);
        assert_eq!(verdict(None, &[], tally(&views, RELAY)).health, Health::Unknown);
    }

    #[test]
    fn slow_from_here_while_everyone_sees_it_fine_is_held_here_only() {
        let views = room(&['a', 'b', 'c'], |_, _| Quality::Good);
        let relay = own(Node::Relay, 600);
        let other = own(host('h'), 40);
        let verdict = verdict(Some(&relay), &[&other], tally(&views, RELAY));
        assert_eq!((verdict.health, verdict.why), (Health::Held, Why::HereOnly));
    }

    #[test]
    fn views_are_credited_to_where_the_sender_goes_and_where_ours_arrived() {
        let me = id('m');
        let (a, b) = (id('a'), id('b'));
        let ours = BTreeMap::from([(id('a'), Seen { q: Quality::Poor, ..Seen::default() })]);
        let peers = vec![
            Peer {
                id: &a,
                via: Some(id('h')),
                seen: BTreeMap::from([
                    (me.clone(), Seen { q: Quality::Held, ..Seen::default() }),
                    // b says no via: left out.
                    (id('b'), Seen { q: Quality::Poor, ..Seen::default() }),
                ]),
                arrival: Some(RELAY.to_string()),
            },
            Peer {
                id: &b,
                via: None,
                // A peer whose report is switched off says nothing.
                seen: BTreeMap::new(),
                arrival: None,
            },
        ];
        let got = views(&me, &ours, Some(RELAY.to_string()), &peers);
        assert_eq!(got, vec![view('a', 'm', RELAY, Quality::Poor), view('m', 'a', RELAY, Quality::Held)]);
    }

    /// The views a call of three makes, as `judge_nodes` gathers them on
    /// `m`: everyone on the relay saying so, each report and ours graded by
    /// `q`, and our own views credited where the route came in when
    /// `arrived`.
    fn three(q: impl Fn(char, char) -> Quality, arrived: bool) -> Vec<View> {
        let (me, a, b) = (id('m'), id('a'), id('b'));
        let seen = |receiver: char, senders: [char; 2]| {
            senders.iter().map(|&sender| (id(sender), Seen { q: q(sender, receiver), ..Seen::default() })).collect::<BTreeMap<_, _>>()
        };
        let arrival = arrived.then(|| node_of_arrival(&Arrival::Relay { from: None })).flatten();
        let relay = node_of_sending(&Sending::Relay);
        let peers = vec![
            Peer { id: &a, via: relay.clone(), seen: seen('a', ['m', 'b']), arrival: arrival.clone() },
            Peer { id: &b, via: relay.clone(), seen: seen('b', ['m', 'a']), arrival },
        ];
        views(&me, &seen('m', ['a', 'b']), relay, &peers)
    }

    #[test]
    fn in_a_call_of_three_our_own_views_make_a_relay_bad_for_everyone_sluggish() {
        let views = three(|_, _| Quality::Poor, true);
        let tally = tally(&views, RELAY);
        assert_eq!((tally.views, tally.poor, tally.q), (6, 6, Quality::Poor));
        assert_eq!(verdict(None, &[], tally).why, Why::Reports);
        // Without them there are four, and no verdict survives taking one
        // person out.
        let without = three(|_, _| Quality::Poor, false);
        assert_eq!((tally_of(&without).views, tally_of(&without).q), (4, Quality::Unknown));
    }

    #[test]
    fn in_a_call_of_three_one_persons_bad_network_is_not_the_relay() {
        // Our own download, and then b's upload, alone.
        for bad in [|_: char, r: char| r == 'm', |s: char, _: char| s == 'b'] {
            let views = three(|s, r| if bad(s, r) { Quality::Poor } else { Quality::Good }, true);
            assert_eq!(tally(&views, RELAY).views, 6);
            assert_ne!(tally(&views, RELAY).q, Quality::Poor);
            assert_ne!(verdict(None, &[], tally(&views, RELAY)).health, Health::Sluggish);
        }
    }

    fn tally_of(views: &[View]) -> Tally {
        tally(views, RELAY)
    }

    #[test]
    fn a_view_through_one_of_its_own_ends_is_no_view_of_a_node() {
        let me = id('m');
        let h = id('h');
        let peers = vec![Peer {
            id: &h,
            via: None,
            seen: BTreeMap::from([(me.clone(), Seen { q: Quality::Poor, ..Seen::default() })]),
            arrival: None,
        }];
        assert!(views(&me, &BTreeMap::new(), Some(id('h')), &peers).is_empty());
    }

    #[test]
    fn worse_is_shown_at_once_and_better_only_after_the_hold() {
        let start = Instant::now();
        let mut nodes = Nodes::default();
        let me = id('m');
        let at = |s: u64| start + Duration::from_secs(s);
        let fast = [own(Node::Relay, 40), own(host('h'), 40)];
        let slow = [own(Node::Relay, 600), own(host('h'), 40)];
        let (_, first) = nodes.tick(at(0), &me, &fast, &[]);
        assert_eq!(first.len(), 2);
        assert!(first.iter().all(|change| change.from.is_none() && change.to == Health::Good && !change.loud()));
        let (_, worse) = nodes.tick(at(1), &me, &slow, &[]);
        assert_eq!(worse.len(), 1);
        assert!(worse[0].loud());
        assert_eq!(worse[0].said(), format!("the relay now looks sluggish (was good): round trip 600 ms while host {} is 40 ms", crate::name::short(&id('h'))));
        for s in 2..11 {
            assert!(nodes.tick(at(s), &me, &fast, &[]).1.is_empty(), "better too soon at {s}s");
        }
        let (entries, better) = nodes.tick(at(12), &me, &fast, &[]);
        assert_eq!(better.len(), 1);
        assert_eq!((better[0].from, better[0].to, better[0].loud()), (Some(Health::Sluggish), Health::Good, true));
        assert_eq!(entries[0].shown, Health::Good);
    }

    #[test]
    fn we_are_never_one_of_the_nodes() {
        let me = id('m');
        let views = vec![view('a', 'b', &me, Quality::Poor)];
        let (entries, _) = Nodes::default().tick(Instant::now(), &me, &[], &views);
        assert!(entries.is_empty());
    }

    #[test]
    fn what_the_map_shows_is_rounded_before_it_is_compared() {
        let me = id('m');
        let entry = |rtt: u32, loss: Option<u32>| {
            let mut relay = own(Node::Relay, rtt);
            relay.loss = loss;
            relay.carrier = true;
            Nodes::default().tick(Instant::now(), &me, &[relay], &[]).0.remove(0)
        };
        assert_eq!(shown(&entry(41, Some(3))), shown(&entry(44, Some(9))), "both about 40 ms, both under 1%");
        assert_ne!(shown(&entry(41, None)), shown(&entry(56, None)));
        let at = shown(&entry(56, Some(17)));
        assert_eq!(at.session, Some(Session { rtt_ms: Some(60), loss_pct: Some(1), idle: false, carrier: true }));
        assert_eq!((at.shown, at.raw, at.why, at.views, at.bad), (Health::Good, Health::Good, Why::OwnRtt, 0, 0));
        assert!(!at.better_pending());
    }

    #[test]
    fn the_views_behind_a_verdict_are_counted_only_when_it_rests_on_them() {
        let poor = Nodes::default().tick(Instant::now(), &id('m'), &[], &room(&['a', 'b', 'c'], |_, _| Quality::Poor)).0;
        let at = shown(&poor[0]);
        assert_eq!((at.shown, at.why, at.views, at.bad, at.session), (Health::Sluggish, Why::Reports, 6, 6, None));
        let held = room(&['a', 'b', 'c'], |s, _| if s == 'a' { Quality::Poor } else { Quality::Held });
        let at = shown(&Nodes::default().tick(Instant::now(), &id('m'), &[], &held).0[0]);
        assert_eq!((at.shown, at.views, at.bad), (Health::Held, 6, 6));
        // Our own round trip decides: the views are not the reason.
        let fine = room(&['a', 'b', 'c'], |_, _| Quality::Good);
        let at = shown(&Nodes::default().tick(Instant::now(), &id('m'), &[own(Node::Relay, 300)], &fine).0[0]);
        assert_eq!((at.shown, at.why, at.views), (Health::Held, Why::OwnRtt, 0));
    }

    #[test]
    fn better_is_pending_while_the_hold_runs() {
        let start = Instant::now();
        let mut nodes = Nodes::default();
        let me = id('m');
        nodes.tick(start, &me, &[own(Node::Relay, 600), own(host('h'), 40)], &[]);
        let (entries, _) = nodes.tick(start + Duration::from_secs(1), &me, &[own(Node::Relay, 40), own(host('h'), 40)], &[]);
        let at = shown(&entries[0]);
        assert_eq!((at.shown, at.raw), (Health::Sluggish, Health::Good));
        assert!(at.better_pending());
    }

    #[test]
    fn the_summary_and_the_stats_entry_say_what_was_measured() {
        let mut relay = own(Node::Relay, 40);
        relay.carrier = true;
        relay.loss = Some(5);
        let mut spare = own(host('h'), 30);
        spare.idle = true;
        let (entries, _) = Nodes::default().tick(Instant::now(), &id('m'), &[relay, spare], &[]);
        let line = summary(&entries);
        assert!(line.starts_with("link health: the relay good (rtt 40 ms, loss 0.5% up, 500/500 kbps in/out, carries our media); host "), "{line}");
        assert!(line.contains("keep-alive only"), "{line}");
        let json = stats(&entries[0]);
        assert_eq!(json["node"], "relay");
        assert_eq!(json["verdict"], "good");
        assert_eq!(json["why"], "own_rtt");
        assert_eq!(json["carrier"], true);
        assert_eq!(json["views"], 0);
        assert_eq!(stats(&entries[1])["node"], id('h'));
    }
}
