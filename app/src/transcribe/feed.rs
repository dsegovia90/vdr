//! Where each person's audio is cut into segments for the transcriber, and
//! the way those segments travel to it.
//!
//! **Off costs one atomic load per buffer.** Every tap asks the shared
//! [`Feed`] which turn-on it belongs to (its generation; zero is off). While
//! off, a tap holds no cutter, allocates nothing and sends nothing; the
//! moment it sees off it drops what it had, unsent, because something said
//! after the switch went off must not reach the transcript.
//!
//! **A pause is off to the taps** ([`Feed::set_paused`]), with the
//! transcriber's channel kept, so its model stays loaded. Every turn-on and
//! every resume is a generation of the feed's own, so a tap that did not see
//! a pause (no buffer came during it) still starts afresh after it, never
//! stitching what was said before the pause to what is said after.
//!
//! **A tap never waits.** Our own microphone's tap runs on the capture
//! driver's thread, where the next buffer waits for it, so a segment goes to
//! the transcriber with `try_send` on a bounded channel: if the worker is so
//! far behind that the channel is full, the segment is dropped and counted
//! ([`Feed::take_missed`]), never queued without bound. The sender is
//! fetched with `try_lock` once per turn-on; the lock is held only to swap
//! it.
//!
//! **A cutter is made on the tap's own thread**, on the first buffer after
//! transcription is turned on (about a megabyte, once per turn-on and per
//! change of the audio's shape, never per buffer), as our talking dot's
//! detector already is on the microphone's thread.
//!
//! **Each tap is a drop guard.** A peer leaving aborts the task reading
//! their audio, so nothing after its loop runs; the tap's `Drop` hands on
//! the segment open at that moment, so the last thing they said before
//! leaving is not lost.
//!
//! **Only the people in our room are transcribed** ([`in_our_room`]): the
//! same subroom as ours, or the main room while we are in it. Someone in
//! another subroom is heard, if at all, as crosstalk, and what they say there
//! is not said to us. Their tap is told so on every buffer
//! ([`Tap::elsewhere`]) and behaves as if transcription were off for them:
//! the open segment is dropped unsent, because a move reaches us by presence,
//! later than the audio, so the end of it may already be speech from the other
//! room. Back in our room, the next buffer starts a fresh cutter.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{SyncSender, TrySendError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use crate::audio::segment::{Cutter, Segment};
use crate::net::PeerStats;

/// Who said a segment.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Speaker {
    /// Us, through our own microphone. Our id and name are filled in when
    /// the transcriber takes the segment, not when it was cut (see
    /// `worker`).
    Me,
    /// Someone else, by endpoint id, with their name as shown when the
    /// segment was cut.
    Peer { id: String, name: Option<String> },
}

/// A segment on its way to the transcriber.
pub struct Piece {
    pub speaker: Speaker,
    pub segment: Segment,
}

impl std::fmt::Debug for Piece {
    /// Never the samples: what someone said stays out of every log.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Piece").field("length", &self.segment.length).finish_non_exhaustive()
    }
}

/// What the taps share with the transcriber: whether it is on, and where
/// segments go. One per process, held by the audio controls.
#[derive(Default)]
pub struct Feed {
    /// What the taps follow: the current generation, or zero while off or
    /// paused. Written only under `slot`'s lock.
    generation: AtomicU64,
    /// Where segments go, and whether we are paused.
    slot: Mutex<Slot>,
    /// Segments a tap could not send because the channel was full, and
    /// their audio in milliseconds, since the transcriber last looked.
    missed: AtomicU64,
    missed_ms: AtomicU64,
    /// Our endpoint id once bound, for our own lines.
    me: Mutex<Option<String>>,
    /// Whether a turn-on is current, for what must follow it without
    /// polling: the call's hold on our own microphone (`net::audio`'s
    /// `hold_microphone`).
    running: tokio::sync::watch::Sender<bool>,
}

/// The feed's state behind its lock.
#[derive(Default)]
struct Slot {
    /// Bumped at every turn-on and every pause or resume.
    generation: u64,
    /// The transcriber's channel, while it is on.
    sender: Option<SyncSender<Piece>>,
    paused: bool,
}

impl Slot {
    /// Whether the taps are fed: on, and not paused.
    fn live(&self) -> bool {
        self.sender.is_some() && !self.paused
    }
}

impl Feed {
    /// The current generation, or zero while off or paused.
    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::Acquire)
    }

    /// Starts a turn-on whose segments go to `sender`. `generation` is the
    /// transcriber's, never zero; the taps follow one of the feed's own.
    pub(crate) fn open(&self, generation: u64, sender: SyncSender<Piece>) {
        debug_assert_ne!(generation, 0);
        let Ok(mut slot) = self.slot.lock() else { return };
        slot.sender = Some(sender);
        slot.generation += 1;
        self.follow(&slot);
    }

    /// Turns the taps off: each drops its cutter at its next buffer.
    pub(crate) fn close(&self) {
        let Ok(mut slot) = self.slot.lock() else { return };
        slot.sender = None;
        self.follow(&slot);
    }

    /// Pauses or resumes the taps. Paused is off to them: each drops its
    /// cutter, unsent, at its next buffer. The transcriber's channel stays.
    pub(crate) fn set_paused(&self, paused: bool) {
        let Ok(mut slot) = self.slot.lock() else { return };
        if slot.paused != paused {
            slot.paused = paused;
            slot.generation += 1;
            self.follow(&slot);
        }
    }

    /// Makes what the taps and `running` see match `slot`.
    fn follow(&self, slot: &Slot) {
        let live = slot.live();
        self.generation.store(if live { slot.generation } else { 0 }, Ordering::Release);
        self.running.send_if_modified(|running| std::mem::replace(running, live) != live);
    }

    /// Follows whether transcription is running: `true` from a turn-on to
    /// the next off or pause.
    pub(crate) fn running(&self) -> tokio::sync::watch::Receiver<bool> {
        self.running.subscribe()
    }

    /// Segments lost on the way in since the last look, and their audio.
    pub(super) fn take_missed(&self) -> (u64, Duration) {
        let count = self.missed.swap(0, Ordering::Relaxed);
        let ms = self.missed_ms.swap(0, Ordering::Relaxed);
        (count, Duration::from_millis(ms))
    }

    /// Records our endpoint id, once the call has bound it.
    pub(crate) fn set_me(&self, id: String) {
        if let Ok(mut me) = self.me.lock() {
            *me = Some(id);
        }
    }

    /// Our endpoint id, or `None` before binding (and in the loopback,
    /// which binds nothing).
    pub(super) fn me(&self) -> Option<String> {
        self.me.lock().ok().and_then(|me| me.clone())
    }

    /// This generation's sender, if the lock is free and it is still current.
    pub(super) fn sender(&self, generation: u64) -> Option<SyncSender<Piece>> {
        let slot = self.slot.try_lock().ok()?;
        if slot.generation != generation || !slot.live() {
            return None;
        }
        slot.sender.clone()
    }

    fn count_missed(&self, length: Duration) {
        self.missed.fetch_add(1, Ordering::Relaxed);
        self.missed_ms.fetch_add(length.as_millis() as u64, Ordering::Relaxed);
    }
}

/// Whether a peer is transcribed now: only while in the room we are in.
/// Each side is a subroom's name, or `None` for the main room.
///
/// A peer whose presence has not arrived yet has no room recorded, so counts
/// as in the main room, as their volume does (`net::audio`'s `play` uses this
/// for both).
pub(crate) fn in_our_room(theirs: Option<&str>, ours: Option<&str>) -> bool {
    theirs == ours
}

/// One person's tap: feeds their audio to a cutter while transcription is
/// on, and sends what it cuts.
pub(crate) struct Tap {
    feed: Arc<Feed>,
    who: Who,
    live: Option<Live>,
}

enum Who {
    Me,
    /// The id, and their entry, whose name is read as each segment is cut.
    Peer(String, Arc<PeerStats>),
}

/// What a tap holds while transcription is on.
struct Live {
    generation: u64,
    sender: SyncSender<Piece>,
    /// `None` until the first buffer, and after a change of shape.
    cutter: Option<Cutter>,
}

impl Tap {
    /// The tap for our own microphone, after echo cancellation.
    pub(crate) fn me(feed: Arc<Feed>) -> Self {
        Self { feed, who: Who::Me, live: None }
    }

    /// The tap for a peer's decoded voice.
    pub(crate) fn peer(feed: Arc<Feed>, id: String, stats: Arc<PeerStats>) -> Self {
        Self { feed, who: Who::Peer(id, stats), live: None }
    }

    /// Takes one buffer of interleaved samples that finished arriving at
    /// `at`. Does nothing beyond one atomic load while transcription is off.
    pub(crate) fn hear(&mut self, samples: &[f32], rate: u32, channels: usize, at: SystemTime) {
        let generation = self.feed.generation();
        if generation == 0 {
            self.live = None;
            return;
        }
        if self.live.as_ref().is_none_or(|live| live.generation != generation) {
            // A new turn-on: what the old one had open is not sent.
            self.live = self.feed.sender(generation).map(|sender| Live { generation, sender, cutter: None });
        }
        let Self { feed, who, live } = self;
        let Some(live) = live else { return };
        let Live { sender, cutter, .. } = live;
        let mut out = |segment: Segment| send(feed, who, sender, segment);
        if let Some(old) = cutter.as_mut().filter(|cutter| !cutter.fits(rate, channels.max(1))) {
            old.finish(&mut out);
            *cutter = None;
        }
        cutter
            .get_or_insert_with(|| Cutter::new(rate, channels.max(1)))
            .push(samples, at, &mut out);
    }

    /// They are not in our room: drops what was open, unsent, as turning
    /// transcription off would, and holds nothing until they are back.
    pub(crate) fn elsewhere(&mut self) {
        self.live = None;
    }

    /// The audio stopped, or what comes next does not follow on: hands on
    /// the open segment and listens afresh.
    #[cfg_attr(not(test), expect(dead_code, reason = "fed by our own captured samples, which nothing publishes yet"))]
    pub(crate) fn gap(&mut self) {
        self.flush(|cutter, out| cutter.gap(out));
    }

    fn flush(&mut self, how: impl FnOnce(&mut Cutter, &mut dyn FnMut(Segment))) {
        let Self { feed, who, live } = self;
        let Some(Live { generation, sender, cutter: Some(cutter) }) = live else { return };
        if feed.generation() != *generation {
            return;
        }
        how(cutter, &mut |segment| send(feed, who, sender, segment));
    }
}

impl Drop for Tap {
    fn drop(&mut self) {
        self.flush(|cutter, out| cutter.finish(out));
    }
}

/// Sends one segment, never waiting: dropped and counted if the channel is
/// full, dropped silently if the transcriber has gone.
fn send(feed: &Feed, who: &Who, sender: &SyncSender<Piece>, segment: Segment) {
    let speaker = match who {
        Who::Me => Speaker::Me,
        Who::Peer(id, stats) => Speaker::Peer { id: id.clone(), name: stats.name() },
    };
    let length = segment.length;
    match sender.try_send(Piece { speaker, segment }) {
        Ok(()) | Err(TrySendError::Disconnected(_)) => {}
        Err(TrySendError::Full(_)) => feed.count_missed(length),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::voice_tests::vowel;
    use std::sync::mpsc::{sync_channel, Receiver};

    fn zero() -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000)
    }

    fn quiet(seconds: f32) -> Vec<f32> {
        vec![0.0; (48_000.0 * seconds) as usize]
    }

    /// A second of quiet, two of a made-up vowel, a second and a half of
    /// quiet: one segment, at 48 kHz mono.
    fn sentence() -> Vec<f32> {
        let mut signal = quiet(1.0);
        signal.extend(vowel(2));
        signal.extend(quiet(1.5));
        signal
    }

    /// Feeds `signal` in 20 ms buffers from `from` on, and returns when it
    /// ended.
    fn feed(tap: &mut Tap, signal: &[f32], from: SystemTime) -> SystemTime {
        let mut at = from;
        for stretch in signal.chunks(960) {
            at += Duration::from_secs_f64(stretch.len() as f64 / 48_000.0);
            tap.hear(stretch, 48_000, 1, at);
        }
        at
    }

    fn on(feed: &Feed, generation: u64, capacity: usize) -> Receiver<Piece> {
        let (tx, rx) = sync_channel(capacity);
        feed.open(generation, tx);
        rx
    }

    fn ada() -> (String, Arc<PeerStats>) {
        let stats = Arc::new(PeerStats::default());
        stats.set_name(Some("Ada".to_string()));
        ("a".repeat(64), stats)
    }

    #[test]
    fn off_holds_nothing_and_sends_nothing() {
        let shared = Arc::new(Feed::default());
        let (id, stats) = ada();
        let mut tap = Tap::peer(shared.clone(), id, stats);
        feed(&mut tap, &sentence(), zero());
        assert!(tap.live.is_none(), "no cutter while off");
        drop(tap);
        assert_eq!(shared.take_missed(), (0, Duration::ZERO));
    }

    #[test]
    fn on_sends_what_was_said_with_who_said_it() {
        let shared = Arc::new(Feed::default());
        let rx = on(&shared, 1, 8);
        let (id, stats) = ada();
        let mut tap = Tap::peer(shared.clone(), id.clone(), stats.clone());
        feed(&mut tap, &sentence(), zero());
        let piece = rx.try_recv().expect("a segment");
        assert_eq!(piece.speaker, Speaker::Peer { id: id.clone(), name: Some("Ada".to_string()) });
        let start = piece.segment.started.duration_since(zero()).unwrap().as_secs_f32();
        assert!((0.6..1.0).contains(&start), "starts at {start} s");
        // A name changed since is what the next segment carries.
        stats.set_name(Some("Ada L".to_string()));
        feed(&mut tap, &sentence(), zero() + Duration::from_secs(10));
        let piece = rx.try_recv().expect("a second segment");
        assert_eq!(piece.speaker, Speaker::Peer { id, name: Some("Ada L".to_string()) });
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn turned_off_mid_sentence_sends_nothing_of_it() {
        let shared = Arc::new(Feed::default());
        let rx = on(&shared, 1, 8);
        let mut tap = Tap::me(shared.clone());
        let signal = sentence();
        let half = feed(&mut tap, &signal[..48_000 * 2], zero());
        shared.close();
        feed(&mut tap, &signal[48_000 * 2..], half);
        drop(tap);
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn a_new_turn_on_starts_afresh_and_sends_to_the_new_transcriber() {
        let shared = Arc::new(Feed::default());
        let first = on(&shared, 1, 8);
        let mut tap = Tap::me(shared.clone());
        let signal = sentence();
        let half = feed(&mut tap, &signal[..48_000 * 2], zero());
        // Off and on again between two buffers: the tap never saw the off.
        let second = on(&shared, 2, 8);
        feed(&mut tap, &signal[48_000 * 2..], half);
        assert!(first.try_recv().is_err(), "nothing to the old one");
        // The half sentence after the turn-on is speech of its own.
        assert!(second.try_recv().is_ok());
    }

    #[test]
    fn leaving_mid_sentence_hands_on_what_was_said() {
        let shared = Arc::new(Feed::default());
        let rx = on(&shared, 1, 8);
        let (id, stats) = ada();
        let mut tap = Tap::peer(shared, id, stats);
        let mut signal = quiet(1.0);
        signal.extend(vowel(2));
        feed(&mut tap, &signal, zero());
        assert!(rx.try_recv().is_err(), "still open");
        drop(tap);
        assert!(rx.try_recv().is_ok());
    }

    #[test]
    fn a_gap_hands_on_the_open_segment() {
        let shared = Arc::new(Feed::default());
        let rx = on(&shared, 1, 8);
        let mut tap = Tap::me(shared);
        let mut signal = quiet(1.0);
        signal.extend(vowel(2));
        feed(&mut tap, &signal, zero());
        tap.gap();
        assert!(rx.try_recv().is_ok());
    }

    #[test]
    fn a_change_of_shape_finishes_one_cutter_and_starts_another() {
        let shared = Arc::new(Feed::default());
        let rx = on(&shared, 1, 8);
        let mut tap = Tap::me(shared);
        let mut signal = quiet(1.0);
        signal.extend(vowel(2));
        let at = feed(&mut tap, &signal, zero());
        let stereo: Vec<f32> = sentence().iter().flat_map(|&s| [s, s]).collect();
        tap.hear(&stereo[..1_920], 48_000, 2, at);
        assert!(rx.try_recv().is_ok(), "the mono segment, finished");
    }

    #[test]
    fn running_follows_on_and_off() {
        let shared = Feed::default();
        let mut running = shared.running();
        assert!(!*running.borrow_and_update());
        let _rx = on(&shared, 1, 8);
        assert!(running.has_changed().unwrap());
        assert!(*running.borrow_and_update());
        // A restart is on to on: nothing for a follower to do.
        let _rx = on(&shared, 2, 8);
        assert!(!running.has_changed().unwrap());
        shared.close();
        assert!(!*running.borrow_and_update());
    }

    #[test]
    fn paused_holds_nothing_and_a_resume_starts_afresh() {
        let shared = Arc::new(Feed::default());
        let rx = on(&shared, 1, 8);
        let mut running = shared.running();
        assert!(*running.borrow_and_update());
        let (id, stats) = ada();
        let mut tap = Tap::peer(shared.clone(), id, stats);
        let signal = sentence();
        let half = feed(&mut tap, &signal[..48_000 * 2], zero());
        shared.set_paused(true);
        assert_eq!(shared.generation(), 0, "paused is off to the taps");
        assert!(!*running.borrow_and_update(), "and lets the microphone go");
        let later = feed(&mut tap, &signal[48_000 * 2..], half);
        assert!(tap.live.is_none(), "no cutter while paused");
        assert!(rx.try_recv().is_err(), "the half sentence was dropped, not sent");
        // Paused again changes nothing; a turn-on while paused stays paused.
        shared.set_paused(true);
        let rx = on(&shared, 2, 8);
        assert_eq!(shared.generation(), 0);
        shared.set_paused(false);
        assert!(*running.borrow_and_update());
        feed(&mut tap, &signal, later + Duration::from_secs(5));
        assert!(rx.try_recv().is_ok(), "transcribed again once resumed");
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn a_tap_that_missed_the_pause_still_starts_afresh() {
        let shared = Arc::new(Feed::default());
        let rx = on(&shared, 1, 8);
        let mut tap = Tap::me(shared.clone());
        let signal = sentence();
        let half = feed(&mut tap, &signal[..48_000 * 2], zero());
        // Paused and resumed between two buffers.
        shared.set_paused(true);
        shared.set_paused(false);
        feed(&mut tap, &signal[48_000 * 2..], half);
        drop(tap);
        // Only what came after the resume: the tail of the vowel, if
        // anything, never the first half joined to it.
        while let Ok(piece) = rx.try_recv() {
            assert!(piece.segment.started >= half, "a segment from before the pause got out");
        }
    }

    #[test]
    fn only_our_own_room_is_transcribed() {
        // Both in the main room.
        assert!(in_our_room(None, None));
        // Both in the same subroom.
        assert!(in_our_room(Some("Kitchen"), Some("Kitchen")));
        // We in a subroom, they in the main room.
        assert!(!in_our_room(None, Some("Kitchen")));
        // They in a subroom, we in the main room.
        assert!(!in_our_room(Some("Kitchen"), None));
        // Different subrooms.
        assert!(!in_our_room(Some("Kitchen"), Some("Garden")));
    }

    #[test]
    fn a_peer_whose_room_is_not_known_yet_counts_as_in_the_main_room() {
        // No presence yet: their entry has no room, as for the main room.
        let unknown = PeerStats::default().room();
        assert!(in_our_room(unknown.as_deref(), None));
        assert!(!in_our_room(unknown.as_deref(), Some("Kitchen")));
    }

    #[test]
    fn moving_away_mid_sentence_sends_nothing_of_it_and_coming_back_resumes() {
        let shared = Arc::new(Feed::default());
        let rx = on(&shared, 1, 8);
        let (id, stats) = ada();
        let mut tap = Tap::peer(shared, id, stats);
        let signal = sentence();
        // Half a sentence in our room, then they move.
        let half = feed(&mut tap, &signal[..48_000 * 2], zero());
        tap.elsewhere();
        assert!(tap.live.is_none(), "no cutter while elsewhere");
        assert!(rx.try_recv().is_err(), "the open segment was dropped, not sent");
        // Back in our room a while later: a whole sentence is cut afresh.
        feed(&mut tap, &signal, half + Duration::from_secs(5));
        assert!(rx.try_recv().is_ok(), "transcribed again once back");
        drop(tap);
        assert!(rx.try_recv().is_err(), "and only what was said once back");
    }

    #[test]
    fn a_full_channel_drops_and_counts_never_waits() {
        let shared = Arc::new(Feed::default());
        let rx = on(&shared, 1, 1);
        let mut tap = Tap::me(shared.clone());
        let mut at = zero();
        for _ in 0..3 {
            at = feed(&mut tap, &sentence(), at);
        }
        let (count, audio) = shared.take_missed();
        assert_eq!(count, 2);
        assert!(audio > Duration::from_secs(4), "{audio:?}");
        assert!(rx.try_recv().is_ok());
        assert_eq!(shared.take_missed(), (0, Duration::ZERO), "counted once");
    }
}
