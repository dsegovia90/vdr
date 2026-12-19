//! Reading what someone offers -- their video, their voice, their screen --
//! for as long as they are here, whichever way it comes.
//!
//! **One stream, followed across its identities.** Every way someone's
//! broadcast reaches us under one identity is one stream to the library: a
//! change of route within it (a relay going, the call moving, a spare
//! taking over) carries the read across in place, with no new broadcast, so
//! nothing here sees it (`routes.rs` pins it). Another identity taking the
//! path is another stream: they restarted the app, or published the
//! broadcast again (a share stopped and started). The library keeps the path
//! listed throughout, so the attendance loop sees nothing; only its `follow`
//! hands out the new broadcast. So each reader follows the path itself
//! ([`Streams`]) and starts again on each new stream at once, its player
//! replaced, since groups count afresh in a new stream.
//!
//! **A read that ends on a stream that is still served is asked for again,
//! backing off while the broadcast stays open.** A track can end while its
//! broadcast stays (its publisher dropped it unfinished), and asked for again
//! at once it would most likely end the same way, so the wait doubles up to
//! [`AGAIN_MAX`]. A read whose broadcast closed waits for the stream that
//! serves the path next: `follow` hands it out, even under the same identity
//! after a gap.
//!
//! **The catalog and the media are read apart.** The catalog is followed for
//! the whole call, not read once until something is offered, so a rendition
//! added, removed or changed later (a camera turned on, a new encoder) is
//! acted on. The player of a rendition runs in a task of its own and is left
//! alone while it is healthy: a catalog cut off under a player that is still
//! delivering costs the player nothing, and a player is only replaced when
//! the rendition it plays changes, its read ends, or a new stream takes over.
//! Its read is never cancelled from here, which the decoders do not survive.
//!
//! What a player does with what it reads is its own: video stays newest-wins
//! and audio stays buffered (`audio.rs`), and a player that is replaced
//! starts as a new subscriber of either kind would. A catalog that arrives
//! again unchanged, as a publisher writes it after a change of route
//! (`fresh.rs`), is the same renditions and replaces nobody.
//!
//! **A read that hears no catalog at all is asked for again too.** A
//! catalog's newest group is there for any new reader, so a first one that
//! has not come within [`PATIENCE`] is not coming on this read. Only the
//! first catalog of a read is waited for like this: after it, a catalog that
//! is quiet has simply not changed.
//!
//! **A player that delivers nothing while its sender says it sends is
//! replaced** ([`STALLED`]), and each time is counted (the log, and
//! `video_stalls` in `--stats`). A safety net: it was built for reads left on
//! a copy whose source went quiet without ending, seen with an older relay,
//! and nothing on moq-lite-07 is known to need it. A frozen picture with
//! nothing in the log is the failure it stops; the count says whether it
//! still fires.

use std::future::Future;
use std::pin::Pin;
use std::time::Duration;

use moq_mux::catalog::Stream as _;

/// How long a reader waits before asking again for a broadcast it lost: the
/// time a route takes to settle after a session goes, near enough.
pub(in crate::net) const AGAIN: Duration = Duration::from_millis(250);

/// The longest a reader waits before asking again for a broadcast whose
/// reads keep ending while it stays open: long enough that a track the
/// library will not serve again costs a request every few seconds, not four
/// a second; short enough that a read that could come back is not left long.
pub(in crate::net) const AGAIN_MAX: Duration = Duration::from_secs(4);

/// How long a read has to have lasted to count as a good one, after which
/// the wait starts again from [`AGAIN`]. By how long it lasted, not by
/// whether it delivered anything: a read the library will not serve again
/// still hears its catalog or presence every time, so having heard something
/// says nothing, while a read that keeps ending lasts milliseconds.
const GOOD: Duration = AGAIN_MAX;

/// How long to wait before asking again for a broadcast, by how the last
/// read of it ended.
#[derive(Debug)]
pub(in crate::net) struct Again {
    wait: Duration,
    /// When the current read began.
    began: Option<tokio::time::Instant>,
}

impl Default for Again {
    fn default() -> Self {
        Self { wait: AGAIN, began: None }
    }
}

impl Again {
    /// A read began now.
    pub(in crate::net) fn began(&mut self) {
        self.began = Some(tokio::time::Instant::now());
    }

    /// Waits before the next ask. `ended` is the broadcast whose read just
    /// ended, or `None` when there was no read to judge by (an ask that was
    /// refused, a catalog that never came), which waits [`AGAIN`].
    pub(in crate::net) async fn wait(&mut self, ended: Option<&moq_net::broadcast::Consumer>) {
        let lasted = self.began.take().map(|at| at.elapsed());
        match ended {
            // Its route changed: the next ask is the new route's.
            Some(ended) if ended.is_closed() => self.wait = AGAIN,
            Some(ended) => {
                let wait = self.after(lasted);
                tokio::select! {
                    _ = ended.closed() => self.wait = AGAIN,
                    _ = tokio::time::sleep(wait) => {}
                }
            }
            None => tokio::time::sleep(AGAIN).await,
        }
    }

    /// The wait for a read that ended with its broadcast open after
    /// `lasted`, doubling the one after it unless the read was a good one.
    fn after(&mut self, lasted: Option<Duration>) -> Duration {
        if lasted.is_some_and(|lasted| lasted >= GOOD) {
            self.wait = AGAIN;
        }
        let wait = self.wait;
        self.wait = (self.wait * 2).min(AGAIN_MAX);
        wait
    }
}

/// How long a picture whose read ended is left up before it is taken down,
/// if no player has taken over by then. Longer than a route change takes to
/// be served again (`sessions.rs` measures it), so a change of route shows as
/// a moment's freeze, not a blank tile; short enough that a picture is never
/// mistaken for live.
const HOLD: Duration = Duration::from_millis(2500);

/// How long a read waits for its first catalog before asking again. A
/// catalog that is there arrives in a round trip, well under a second even
/// through a relay, so three seconds of nothing means it is not there on
/// this route. Shorter than the publisher's own rewrite (`fresh.rs`), so a
/// better route, if asking again finds one, is not left waiting on it.
pub(in crate::net) const PATIENCE: Duration = Duration::from_secs(3);

/// How long a watched player may deliver nothing while its sender says it
/// is sending before it is replaced. Well past any freeze a change of route
/// makes (a group, two seconds) and a sender at its link's floor, which
/// still sends a frame every second or so; short enough that a frozen tile is
/// back within seconds.
pub(in crate::net) const STALLED: Duration = Duration::from_secs(5);

/// How often a watched player's count is looked at.
const WATCH_EVERY: Duration = Duration::from_secs(1);

/// Whether a watched player has gone quiet: the count it was last seen at,
/// and since when.
#[derive(Debug, Default)]
struct Quiet {
    seen: Option<(u64, tokio::time::Instant)>,
}

impl Quiet {
    /// Looks at `count` at `now`, `sending` whether the sender says it
    /// sends. Whether it has delivered nothing for [`STALLED`] while sending.
    fn stalled(&mut self, count: u64, sending: bool, now: tokio::time::Instant) -> bool {
        match self.seen {
            Some((seen, since)) if seen == count && sending => now.duration_since(since) >= STALLED,
            _ => {
                self.seen = Some((count, now));
                false
            }
        }
    }

    /// A new player, or none: start counting afresh.
    fn reset(&mut self) {
        self.seen = None;
    }
}

/// Whether the first catalog of a read is late, and whether that has been
/// said: once an outage, however many reads it takes.
#[derive(Debug, Default)]
struct Overdue {
    /// When the current read is given up on, while it has heard nothing.
    due: Option<tokio::time::Instant>,
    said: bool,
}

impl Overdue {
    /// A read began at `now`.
    fn began(&mut self, now: tokio::time::Instant) {
        self.due = Some(now + PATIENCE);
    }

    /// Its catalog arrived: nothing is due, and a later outage is said anew.
    fn heard(&mut self) {
        self.due = None;
        self.said = false;
    }

    /// The read was given up on: whether to say so.
    fn lapsed(&mut self) -> bool {
        self.due = None;
        !std::mem::replace(&mut self.said, true)
    }
}

/// A peer's catalog, as the library reads it.
pub(in crate::net) type Catalog = moq_mux::catalog::hang::Catalog<()>;

/// One rendition a catalog offers.
#[derive(Clone, Debug, PartialEq)]
pub(in crate::net) struct Rendition {
    pub name: String,
    /// What a decoder is opened from, written out, so a change to any of it
    /// (a new codec, a new size) is a different rendition.
    pub key: String,
}

/// The parts of a rendition's description that a decoder is opened from.
/// Everything else in it (the bitrate, a stall hint, the frame rate) is
/// rewritten as the sender's rate control moves, and replacing a healthy
/// player on each of those would freeze the picture every few seconds.
const OPENED_FROM: [&str; 8] = [
    "broadcast",
    "codec",
    "description",
    "codedWidth",
    "codedHeight",
    "container",
    "sampleRate",
    "channelCount",
];

impl Rendition {
    pub(in crate::net) fn new(name: &str, config: &impl serde::Serialize) -> Self {
        let key = match serde_json::to_value(config) {
            Ok(serde_json::Value::Object(mut fields)) => {
                fields.retain(|field, _| OPENED_FROM.contains(&field.as_str()));
                serde_json::Value::Object(fields).to_string()
            }
            _ => String::new(),
        };
        Self {
            name: name.to_string(),
            key,
        }
    }
}

/// How a player ended.
pub(in crate::net) enum Played {
    /// Its read ended: the broadcast went, or its route did. Worth asking
    /// for again.
    Lost,
    /// It could not play this rendition at all (no decoder for it). Not
    /// tried again until the catalog offers something else.
    Failed,
}

/// A player's run, spawned by [`follow`].
pub(in crate::net) type Playing = Pin<Box<dyn Future<Output = Played> + Send>>;

/// One kind of thing to read out of a peer's broadcast.
pub(in crate::net) trait Reader: Send {
    /// What it is, for the log: "video", "audio".
    const WHAT: &'static str;

    /// The rendition to play out of `catalog`, if it offers one.
    fn pick(&self, catalog: &Catalog) -> Option<Rendition>;

    /// A player for `rendition`, which `catalog` offers, read from `broadcast`.
    fn play(&mut self, broadcast: &moq_net::broadcast::Consumer, catalog: &Catalog, rendition: &Rendition) -> Playing;

    /// A catalog arrived; `first` for the first ever, `offered` whether it
    /// has something to play.
    fn heard(&mut self, _first: bool, _offered: bool) {}

    /// Nothing is playing any more: the rendition was withdrawn, or the read
    /// ended and nothing took over within [`HOLD`].
    fn stopped(&mut self) {}

    /// How many things its player has delivered so far, and whether the
    /// sender says it is sending them, for the watch against a player that
    /// goes quiet without ending ([`STALLED`]). `None`, the default, for a
    /// reader that is not watched.
    fn delivered(&self) -> Option<(u64, bool)> {
        None
    }

    /// Its player was replaced for delivering nothing ([`STALLED`]): how
    /// many times that has happened for this peer, when it keeps count.
    fn stalled(&mut self) -> Option<u32> {
        None
    }
}

/// Where to ask for a peer's broadcast again.
pub(in crate::net) struct Asking {
    pub inbound: moq_net::origin::Consumer,
    pub path: String,
}

/// The streams that serve one path, as the library's `follow` hands them
/// out, less the one already being read.
pub(in crate::net) struct Streams {
    following: Option<moq_net::origin::Following>,
    /// The broadcast being read before `follow` handed out anything, to
    /// tell its first answer, the stream already being read, from a new
    /// one. Every later answer is new: the library hands a stream out once.
    reading: Option<moq_net::broadcast::Consumer>,
}

impl Streams {
    /// Follows `asking`'s path, reading `broadcast` now. Without `asking`
    /// there is nothing to follow, and no new stream ever comes.
    pub(in crate::net) fn new(asking: Option<&Asking>, broadcast: &moq_net::broadcast::Consumer) -> Self {
        let following = asking.and_then(|asking| match asking.inbound.follow(asking.path.as_str(), None) {
            Ok(following) => Some(following),
            Err(error) => {
                tracing::warn!("cannot follow {}: {error:#}", asking.path);
                None
            }
        });
        Self {
            following,
            reading: Some(broadcast.clone()),
        }
    }

    /// The next stream to read: one under another identity, or the path's
    /// stream again once the one being read has closed. The path going
    /// offline is waited through, since whether that is a leave is the
    /// attendance loop's to say. Never returns without a path to follow.
    /// Safe to drop while waiting: the library keeps its progress.
    pub(in crate::net) async fn next(&mut self) -> moq_net::broadcast::Consumer {
        let Some(following) = self.following.as_mut() else {
            return std::future::pending().await;
        };
        loop {
            match following.available().await {
                Ok(Some(broadcast)) => {
                    let same = self.reading.take().is_some_and(|reading| {
                        !reading.is_closed() && reading.info().identity.is_some() && reading.info().identity == broadcast.info().identity
                    });
                    if same {
                        continue;
                    }
                    return broadcast;
                }
                // Offline: the next one is whatever serves it next.
                Ok(None) => self.reading = None,
                Err(moq_net::Error::Closed) => return std::future::pending().await,
                // A refusal: the library waits for the route to change
                // before it asks again, so this does not spin.
                Err(error) => tracing::debug!("following a path: {error:#}"),
            }
        }
    }

}

/// Follows `broadcast`'s catalog and plays what `reader` picks from it,
/// until aborted. Without `asking` (the loopback, which has no routes), a
/// read that ends is the end, as before routes could change.
pub(in crate::net) async fn follow<R: Reader>(
    asking: Option<Asking>,
    broadcast: moq_net::broadcast::Consumer,
    peer: String,
    mut reader: R,
) {
    let what = R::WHAT;
    let mut streams = Streams::new(asking.as_ref(), &broadcast);
    let mut next = Some(broadcast);
    // Whether we are asking again, so an outage is said once and its end too.
    let mut lost = false;
    let mut first = true;
    let mut playing: Option<(Rendition, Task)> = None;
    let mut failed: Option<Rendition> = None;
    // Only with somewhere to ask again: the loopback's catalog is in this
    // process and has no route to wait on.
    let mut overdue = Overdue::default();
    // A follower that is asked to read again (a change of route, see
    // `grace.rs`) may take over a tile still showing the last picture: it
    // comes down within [`HOLD`] unless this follower plays something, so a
    // camera turned off across the change is not left frozen on screen.
    let mut held: Option<tokio::time::Instant> = asking.as_ref().map(|_| tokio::time::Instant::now() + HOLD);
    let mut again = Again::default();
    // The broadcast whose read just ended, when one did: how long to wait
    // before asking again depends on whether it has closed.
    let mut ended: Option<moq_net::broadcast::Consumer> = None;
    // The broadcast last read, however its read ended: what is read again
    // after the wait while it is open.
    let mut last: Option<moq_net::broadcast::Consumer> = None;
    let mut quiet = Quiet::default();
    loop {
        let broadcast = match next.take() {
            Some(broadcast) => broadcast,
            None => {
                if asking.is_none() {
                    return;
                }
                // A new stream at once; otherwise, after the wait, the same
                // broadcast if it is still open, or the next stream if not.
                let ended = ended.take();
                let fresh = tokio::select! {
                    fresh = streams.next() => Some(fresh),
                    _ = again.wait(ended.as_ref()) => None,
                };
                if held.is_some_and(|at| at <= tokio::time::Instant::now()) {
                    held = None;
                    if playing.is_none() {
                        reader.stopped();
                    }
                }
                match (fresh, last.take().filter(|last| !last.is_closed())) {
                    (Some(fresh), _) => fresh,
                    (None, Some(last)) => last,
                    (None, None) => {
                        let fresh = streams.next().await;
                        if held.is_some_and(|at| at <= tokio::time::Instant::now()) {
                            held = None;
                            if playing.is_none() {
                                reader.stopped();
                            }
                        }
                        fresh
                    }
                }
            }
        };
        if asking.is_some() {
            overdue.began(tokio::time::Instant::now());
        }
        last = Some(broadcast.clone());
        again.began();
        // The subscribe is waited on with the same patience as what it
        // brings: a route with nothing behind it can hold either.
        let subscribing = moq_mux::catalog::Consumer::<()>::new(&broadcast, moq_mux::catalog::CatalogFormat::Hang);
        let subscribed = match overdue.due {
            Some(due) => tokio::time::timeout_at(due, subscribing).await.ok(),
            None => Some(subscribing.await),
        };
        let mut catalog = match subscribed {
            Some(Ok(catalog)) => catalog,
            Some(Err(error)) => {
                lose(&mut lost, &peer, what, &format!("no catalog: {error:#}"));
                ended = Some(broadcast);
                continue;
            }
            None => {
                late(&mut overdue, &mut lost, &peer, what);
                continue;
            }
        };
        loop {
            let watched = playing.is_some() && reader.delivered().is_some();
            let finished = async {
                match playing.as_mut() {
                    Some((_, task)) => (&mut task.0).await,
                    None => std::future::pending().await,
                }
            };
            let hold = async {
                match held {
                    Some(at) => tokio::time::sleep_until(at).await,
                    None => std::future::pending().await,
                }
            };
            let due = async {
                match overdue.due {
                    Some(at) => tokio::time::sleep_until(at).await,
                    None => std::future::pending().await,
                }
            };
            let watch = async move {
                match watched {
                    true => tokio::time::sleep(WATCH_EVERY).await,
                    false => std::future::pending().await,
                }
            };
            tokio::select! {
                fresh = streams.next() => {
                    // Another stream: its groups count afresh, so whatever
                    // plays the old one is let go, the picture held until
                    // the new one plays.
                    tracing::info!("{peer}'s {what} is a new stream; reading it");
                    if playing.take().is_some() {
                        held.get_or_insert(tokio::time::Instant::now() + HOLD);
                    }
                    failed = None;
                    quiet.reset();
                    lost = false;
                    next = Some(fresh);
                    break;
                }
                snapshot = catalog.next() => match snapshot {
                    Ok(Some(moq_json::Timed { value: snapshot, .. })) => {
                        overdue.heard();
                        if std::mem::take(&mut lost) {
                            tracing::info!("{peer}'s {what} is back");
                        }
                        let wanted = reader.pick(&snapshot);
                        reader.heard(std::mem::take(&mut first), wanted.is_some());
                        match wanted {
                            None => {
                                failed = None;
                                let was_playing = playing.take().is_some();
                                if was_playing || held.take().is_some() {
                                    if was_playing {
                                        tracing::info!("{peer} stopped offering {what}");
                                    }
                                    reader.stopped();
                                }
                            }
                            Some(wanted) => {
                                let same = playing.as_ref().is_some_and(|(rendition, _)| *rendition == wanted);
                                if !same && failed.as_ref() != Some(&wanted) {
                                    if playing.is_some() {
                                        tracing::info!("{peer} changed their {what}; playing the new one");
                                    }
                                    failed = None;
                                    let task = Task(tokio::spawn(reader.play(&broadcast, &snapshot, &wanted)));
                                    playing = Some((wanted, task));
                                    quiet.reset();
                                }
                            }
                        }
                    }
                    Ok(None) => {
                        lose(&mut lost, &peer, what, "its catalog ended");
                        ended = Some(broadcast.clone());
                        break;
                    }
                    Err(error) if crate::net::call::catalog_cut_off(&error) => {
                        lose(&mut lost, &peer, what, &format!("catalog cut off: {error:#}"));
                        ended = Some(broadcast.clone());
                        break;
                    }
                    Err(error) => {
                        tracing::error!("could not read {peer}'s catalog: {error:#}");
                        return;
                    }
                },
                played = finished => {
                    let rendition = playing.take().map(|(rendition, _)| rendition);
                    match played {
                        Ok(Played::Failed) => {
                            failed = rendition;
                            reader.stopped();
                        }
                        // Lost, or the player panicked: either way its read
                        // is gone, and the broadcast with it, most likely.
                        Ok(Played::Lost) | Err(_) => {
                            held.get_or_insert(tokio::time::Instant::now() + HOLD);
                            lose(&mut lost, &peer, what, "its read ended");
                            ended = Some(broadcast.clone());
                            break;
                        }
                    }
                }
                _ = hold => {
                    held = None;
                    if playing.is_none() {
                        reader.stopped();
                    }
                }
                _ = due => {
                    late(&mut overdue, &mut lost, &peer, what);
                    break;
                }
                _ = watch => {
                    let Some((count, sending)) = reader.delivered() else { continue };
                    if quiet.stalled(count, sending, tokio::time::Instant::now()) {
                        // Dropped, not left: a player on a read that has gone
                        // quiet would be kept by the next catalog as healthy.
                        playing = None;
                        quiet.reset();
                        held.get_or_insert(tokio::time::Instant::now() + HOLD);
                        let times = reader.stalled().map(|times| format!(", stall {times} for them")).unwrap_or_default();
                        // Said whether or not an outage is already said: the
                        // count is what judges the safety net.
                        tracing::info!("{peer}'s {what} delivered nothing for {}s while they say it is on; replacing the player{times}", STALLED.as_secs());
                        lose(&mut lost, &peer, what, &format!("nothing for {}s while they say it is on", STALLED.as_secs()));
                        ended = Some(broadcast.clone());
                        break;
                    }
                }
            }
        }
    }
}

/// Says an outage once: the asking again that follows is quiet.
fn lose(lost: &mut bool, peer: &str, what: &str, why: &str) {
    if !std::mem::replace(lost, true) {
        tracing::info!("lost {peer}'s {what} ({why}); asking again");
    }
}

/// Says, once an outage, that a read's first catalog did not come, and
/// counts it as lost, so its return is said as any other.
fn late(overdue: &mut Overdue, lost: &mut bool, peer: &str, what: &str) {
    if overdue.lapsed() {
        tracing::info!("no catalog for {peer}'s {what} within {}s; asking again", PATIENCE.as_secs());
    }
    *lost = true;
}

/// A player's task, aborted when dropped: replacing or ending the follower
/// ends its player too.
struct Task(tokio::task::JoinHandle<Played>);

impl Drop for Task {
    fn drop(&mut self) {
        self.0.abort();
    }
}

#[cfg(test)]
mod tests {
    use super::{Overdue, Quiet, Rendition, PATIENCE, STALLED};
    use serde_json::json;
    use std::time::Duration;

    #[test]
    fn a_read_is_due_its_catalog_within_patience_of_beginning() {
        let mut overdue = Overdue::default();
        assert_eq!(overdue.due, None, "nothing is due before a read");
        let start = tokio::time::Instant::now();
        overdue.began(start);
        assert_eq!(overdue.due, Some(start + PATIENCE));
        overdue.heard();
        assert_eq!(overdue.due, None, "a read that has heard is never late");
    }

    #[test]
    fn a_late_catalog_is_said_once_an_outage() {
        let mut overdue = Overdue::default();
        let start = tokio::time::Instant::now();
        overdue.began(start);
        assert!(overdue.lapsed(), "the first lapse is said");
        assert_eq!(overdue.due, None);
        // Asked again, and late again: quiet.
        overdue.began(start + PATIENCE + Duration::from_millis(250));
        assert!(!overdue.lapsed());
        overdue.began(start + PATIENCE * 2);
        assert!(!overdue.lapsed());
        // Back, then lost again later: said again.
        overdue.began(start + PATIENCE * 3);
        overdue.heard();
        overdue.began(start + PATIENCE * 10);
        assert!(overdue.lapsed());
    }

    #[test]
    fn a_player_is_stalled_only_after_delivering_nothing_for_long_while_sending() {
        let start = tokio::time::Instant::now();
        let at = |ms: u64| start + Duration::from_millis(ms);
        let mut quiet = Quiet::default();
        assert!(!quiet.stalled(10, true, at(0)));
        assert!(!quiet.stalled(10, true, at(4000)), "not yet");
        assert!(!quiet.stalled(11, true, at(4500)), "a frame resets it");
        assert!(!quiet.stalled(11, true, at(4500 + 4900)));
        assert!(quiet.stalled(11, true, at(4500 + STALLED.as_millis() as u64)), "nothing for the whole of it");
        let mut quiet = Quiet::default();
        assert!(!quiet.stalled(3, false, at(0)));
        assert!(!quiet.stalled(3, false, at(60_000)), "a camera said to be off is never stalled");
        assert!(!quiet.stalled(3, true, at(60_000)), "counted from when it says it is on again");
        assert!(quiet.stalled(3, true, at(60_000 + STALLED.as_millis() as u64)));
    }

    #[test]
    fn asking_again_is_paced() {
        // The longest a read waits plus the pause before the next ask: what
        // keeps a route with nothing behind it from being asked in a spin.
        assert!(PATIENCE + super::AGAIN >= Duration::from_secs(3));
        assert!(PATIENCE < super::super::fresh::HEARTBEAT, "asked again before a heartbeat would end the wait");
    }

    /// A player's starts and a reader's catalogs, counted.
    #[derive(Clone, Default)]
    struct Counted {
        plays: std::sync::Arc<std::sync::atomic::AtomicUsize>,
        heard: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    }

    impl super::Reader for Counted {
        const WHAT: &'static str = "video";

        fn pick(&self, catalog: &super::Catalog) -> Option<Rendition> {
            let (name, config) = catalog.video.renditions.iter().next()?;
            Some(Rendition::new(name, config))
        }

        fn play(&mut self, _: &moq_net::broadcast::Consumer, _: &super::Catalog, _: &Rendition) -> super::Playing {
            self.plays.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            Box::pin(std::future::pending())
        }

        fn heard(&mut self, _first: bool, _offered: bool) {
            self.heard.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
    }

    /// Our catalog written again after a change of route reaches the
    /// follower each time, and never restarts the player it already has.
    #[tokio::test]
    async fn a_catalog_written_again_restarts_no_player() {
        let origin = moq_tokio::origin::spawn();
        let broadcast_route = origin.route("again", moq_net::origin::RouteOptions::hidden()).unwrap();
        let mut broadcast = broadcast_route.broadcast().clone();
        let mut catalog = super::super::fresh::catalog(&mut broadcast).unwrap();
        let mut config = moq_video::encode::Config::new(160, 90, moq_video::FrameRate::new(30, 1).unwrap());
        config.backend = moq_video::encode::Backend::Software;
        let rendition = config.probe().await.unwrap();
        let reserved = catalog.reserve().with_interval(config.effective_join());
        let track = broadcast.create_track("video.avc3", reserved.track_info(60)).unwrap();
        let _video = moq_video::encode::Publisher::new(track, reserved, rendition).unwrap();
        broadcast_route.announce().unwrap();

        let reading = origin.consume().request("again", None).await.unwrap();
        let counted = Counted::default();
        let following = tokio::spawn(super::follow(None, reading, "someone".into(), counted.clone()));
        let heard = |count: usize| {
            let counted = counted.clone();
            async move {
                tokio::time::timeout(Duration::from_secs(2), async {
                    while counted.heard.load(std::sync::atomic::Ordering::Relaxed) < count {
                        tokio::time::sleep(Duration::from_millis(10)).await;
                    }
                })
                .await
                .unwrap_or_else(|_| panic!("catalog {count} never reached the follower"));
            }
        };
        heard(1).await;
        for count in 2..=4 {
            assert!(super::super::fresh::rewrite(&mut catalog));
            heard(count).await;
        }
        assert_eq!(counted.plays.load(std::sync::atomic::Ordering::Relaxed), 1, "one player, never replaced");
        following.abort();
    }

    #[test]
    fn asking_again_doubles_up_to_its_cap() {
        let mut again = super::Again::default();
        let waits: Vec<Duration> = (0..8).map(|_| again.after(Some(Duration::from_millis(5)))).collect();
        assert_eq!(waits[0], super::AGAIN);
        assert_eq!(waits[1], super::AGAIN * 2);
        assert!(waits.windows(2).all(|pair| pair[1] >= pair[0]));
        assert_eq!(*waits.last().unwrap(), super::AGAIN_MAX);
    }

    /// A read that lasted, lost after a long call, is asked for again at
    /// once-a-quarter-second pace, not at the cap the bad reads before it
    /// climbed to.
    #[test]
    fn a_good_read_starts_the_wait_again() {
        let mut again = super::Again::default();
        let short = Some(Duration::from_millis(5));
        for _ in 0..6 {
            again.after(short);
        }
        assert_eq!(again.after(short), super::AGAIN_MAX, "climbed to the cap");
        assert_eq!(again.after(Some(super::GOOD)), super::AGAIN, "a good read resets it");
        assert_eq!(again.after(short), super::AGAIN * 2);
    }

    /// A player whose read ends at once, every time, as one reading a track
    /// the library ended while its broadcast stays.
    #[derive(Clone, Default)]
    struct Ending {
        plays: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    }

    impl super::Reader for Ending {
        const WHAT: &'static str = "video";

        fn pick(&self, catalog: &super::Catalog) -> Option<Rendition> {
            let (name, config) = catalog.video.renditions.iter().next()?;
            Some(Rendition::new(name, config))
        }

        fn play(&mut self, _: &moq_net::broadcast::Consumer, _: &super::Catalog, _: &Rendition) -> super::Playing {
            self.plays.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            Box::pin(async { super::Played::Lost })
        }
    }

    /// A read that keeps ending while its broadcast stays open is asked for
    /// again ever more slowly, not four times a second for ever.
    #[tokio::test]
    async fn a_read_that_keeps_ending_on_an_open_broadcast_backs_off() {
        let origin = moq_tokio::origin::spawn();
        let broadcast_route = origin.route("ending", moq_net::origin::RouteOptions::hidden()).unwrap();
        let mut broadcast = broadcast_route.broadcast().clone();
        let catalog = super::super::fresh::catalog(&mut broadcast).unwrap();
        let mut config = moq_video::encode::Config::new(160, 90, moq_video::FrameRate::new(30, 1).unwrap());
        config.backend = moq_video::encode::Backend::Software;
        let rendition = config.probe().await.unwrap();
        let reserved = catalog.reserve().with_interval(config.effective_join());
        let track = broadcast.create_track("video.avc3", reserved.track_info(60)).unwrap();
        let _video = moq_video::encode::Publisher::new(track, reserved, rendition).unwrap();
        broadcast_route.announce().unwrap();

        let reading = origin.consume().request("ending", None).await.unwrap();
        let ending = Ending::default();
        let asking = super::Asking {
            inbound: origin.consume(),
            path: "ending".to_string(),
        };
        let following = tokio::spawn(super::follow(Some(asking), reading, "someone".into(), ending.clone()));
        // Without the back-off: a play every AGAIN and a round trip, about
        // nine. With it: at 0, 0.25, 0.75 and 1.75 s.
        tokio::time::sleep(Duration::from_millis(2200)).await;
        let plays = ending.plays.load(std::sync::atomic::Ordering::Relaxed);
        following.abort();
        assert!((2..=5).contains(&plays), "{plays} plays in 2.2 s");
    }

    /// A player that never delivers and never ends, while its sender says
    /// it sends: what a read left on a copy that went quiet looks like.
    #[derive(Clone, Default)]
    struct Frozen {
        plays: std::sync::Arc<std::sync::atomic::AtomicUsize>,
        off: bool,
    }

    impl super::Reader for Frozen {
        const WHAT: &'static str = "video";

        fn pick(&self, catalog: &super::Catalog) -> Option<Rendition> {
            let (name, config) = catalog.video.renditions.iter().next()?;
            Some(Rendition::new(name, config))
        }

        fn play(&mut self, _: &moq_net::broadcast::Consumer, _: &super::Catalog, _: &Rendition) -> super::Playing {
            self.plays.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            Box::pin(std::future::pending())
        }

        fn delivered(&self) -> Option<(u64, bool)> {
            Some((0, !self.off))
        }
    }

    /// The frozen player is replaced and the broadcast asked for again once
    /// it has delivered nothing for [`STALLED`]; one whose sender says the
    /// camera is off is left alone.
    #[tokio::test]
    async fn a_player_that_delivers_nothing_while_its_sender_sends_is_replaced() {
        for off in [false, true] {
            let origin = moq_tokio::origin::spawn();
            let broadcast_route = origin.route("frozen", moq_net::origin::RouteOptions::hidden()).unwrap();
        let mut broadcast = broadcast_route.broadcast().clone();
            let catalog = super::super::fresh::catalog(&mut broadcast).unwrap();
            let mut config = moq_video::encode::Config::new(160, 90, moq_video::FrameRate::new(30, 1).unwrap());
            config.backend = moq_video::encode::Backend::Software;
            let rendition = config.probe().await.unwrap();
            let reserved = catalog.reserve().with_interval(config.effective_join());
            let track = broadcast.create_track("video.avc3", reserved.track_info(60)).unwrap();
            let _video = moq_video::encode::Publisher::new(track, reserved, rendition).unwrap();
            broadcast_route.announce().unwrap();

            let reading = origin.consume().request("frozen", None).await.unwrap();
            let frozen = Frozen { off, ..Frozen::default() };
            let asking = super::Asking {
                inbound: origin.consume(),
                path: "frozen".to_string(),
            };
            let following = tokio::spawn(super::follow(Some(asking), reading, "someone".into(), frozen.clone()));
            tokio::time::sleep(STALLED + super::AGAIN_MAX + Duration::from_secs(2)).await;
            let plays = frozen.plays.load(std::sync::atomic::Ordering::Relaxed);
            following.abort();
            match off {
                false => assert!(plays >= 2, "a frozen player was never replaced ({plays} plays)"),
                true => assert_eq!(plays, 1, "a player whose camera is said to be off was replaced"),
            }
        }
    }

    #[test]
    fn what_rate_control_rewrites_is_the_same_rendition() {
        let before = json!({"codec": "avc3.42e01f", "codedWidth": 640, "codedHeight": 360, "bitrate": 900_000, "framerate": 30.0});
        let after = json!({"codec": "avc3.42e01f", "codedWidth": 640, "codedHeight": 360, "bitrate": 400_000, "stalled": true});
        assert_eq!(Rendition::new("video.avc3", &before), Rendition::new("video.avc3", &after));
    }

    #[test]
    fn what_a_decoder_opens_from_is_a_new_rendition() {
        let base = json!({"codec": "avc3.42e01f", "codedWidth": 640, "codedHeight": 360});
        for changed in [
            json!({"codec": "avc3.64001f", "codedWidth": 640, "codedHeight": 360}),
            json!({"codec": "avc3.42e01f", "codedWidth": 1280, "codedHeight": 720}),
            json!({"codec": "avc3.42e01f", "codedWidth": 640, "codedHeight": 360, "description": "0142"}),
        ] {
            assert_ne!(Rendition::new("video.avc3", &base), Rendition::new("video.avc3", &changed), "{changed}");
        }
        assert_ne!(Rendition::new("a", &base), Rendition::new("b", &base), "another track");
    }

    #[test]
    fn audio_is_told_apart_by_its_rate_and_channels() {
        let mono = json!({"codec": "opus", "sampleRate": 48_000, "channelCount": 1, "bitrate": 32_000});
        let stereo = json!({"codec": "opus", "sampleRate": 48_000, "channelCount": 2, "bitrate": 32_000});
        assert_ne!(Rendition::new("audio", &mono), Rendition::new("audio", &stereo));
    }
}
