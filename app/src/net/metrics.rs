//! What the connection is doing, for the person on it to see.
//!
//! Everything here was already being computed and then thrown at the log, where
//! it is no use to anyone who is not running the app from a terminal with
//! `RUST_LOG` set. Almost none of it costs a measurement of its own: the rates
//! are counters the decode loops already keep, the connection figures come from
//! a struct QUIC maintains whether or not we read it, and what each outgoing
//! stream sends is one atomic add per encoded frame.
//!
//! Shared as atomics rather than messaged. Several threads write single numbers
//! -- the call thread, the rate loop, both decode tasks -- and one reader
//! samples the lot a couple of times a second. A channel per number would be
//! more machinery than the numbers are worth, and a lock would put the decode
//! loops behind the interface's sampling.
//!
//! **Zero means "not known yet"** throughout, which is why the getters return
//! `Option`. A connection reports nothing until it has something to report, and
//! showing a confident `0 ms` in the meantime would be a lie about the link
//! rather than an absence of information.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering};
use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use super::quality::{Link, Reports, Seen, StreamState};
use crate::rates::{History, Second};

/// The echo canceller's grade of itself, from sonora's statistics, in the
/// units a person reads: dB and ms.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct AecStats {
    /// Echo-return-loss enhancement: how much the canceller removes, in dB.
    /// Under ~10 dB, a far end hears itself.
    pub erle_db: Option<f64>,
    /// Echo return loss: how much quieter the echo already was than what
    /// played, in dB. Low means loud speakers close to the mic.
    pub erl_db: Option<f64>,
    /// Where it has aligned the speaker signal against the microphone, in ms.
    /// A value that keeps moving is the sign of a mic and speaker on
    /// different clocks.
    pub delay_ms: Option<i32>,
    /// What it was told the speakers played over the last second: frames
    /// (about 100 when playback runs) and their RMS level. Zero frames means
    /// it is cancelling against nothing.
    pub reference_frames: Option<u32>,
    pub reference_rms: Option<f32>,
}

impl AecStats {
    /// From sonora's statistics and, when something counts them, the
    /// reference frames it was given (nothing does on moq-audio 0.22, where
    /// the bug that counter found is fixed).
    ///
    /// The delay is sonora's `delay_ms`, the one it fills; its median and
    /// standard-deviation fields, and the residual-echo and divergence ones,
    /// stay empty in this configuration (no echo detector), so they are left
    /// out rather than printed as "?".
    pub fn new(stats: &moq_audio::aec::Stats, reference: Option<(u32, f32)>) -> Self {
        Self {
            erle_db: stats.echo_return_loss_enhancement,
            erl_db: stats.echo_return_loss,
            delay_ms: stats.delay.map(|delay| delay.as_millis() as i32),
            reference_frames: reference.map(|(frames, _)| frames),
            reference_rms: reference.map(|(_, rms)| rms),
        }
    }
}

impl std::fmt::Display for AecStats {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let db = |v: Option<f64>| v.map_or("?".to_string(), |v| format!("{v:.1} dB"));
        write!(
            f,
            "erle {}, erl {}, delay {} ms",
            db(self.erle_db),
            db(self.erl_db),
            self.delay_ms.map_or("?".to_string(), |v| v.to_string()),
        )?;
        // Unmeasured is left out rather than printed as "?", which would read
        // as a reference that stopped arriving.
        if let Some(frames) = self.reference_frames {
            write!(
                f,
                ", speaker reference {frames} frames/s at rms {}",
                self.reference_rms.map_or("?".to_string(), |v| format!("{v:.4}")),
            )?;
        }
        Ok(())
    }
}

/// Which way our iroh traffic went over the last sample: straight to the peer,
/// or through one of n0's relay servers.
///
/// **Read off the endpoint's byte counters, not off the connection.**
/// moq-tokio never hands out the iroh `Connection`, so watching its paths
/// directly is out of reach. The endpoint's counters are the next best thing,
/// and here they are exact rather than approximate: a call has one iroh peer
/// (the relay, or the person dialled), so endpoint-wide is per-connection.
///
/// This is the measurement, not the enforcement. Known caveat, unverified:
/// iroh may keep a trickle going over the relay after it has chosen a direct
/// path (keepalives), which would read as `Mixed` on a call whose media is in
/// fact direct. We show what the counters say.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u8)]
pub enum Path {
    /// Nothing moved, or the call is not over iroh at all.
    #[default]
    Unknown = 0,
    Direct = 1,
    Relayed = 2,
    /// Both moved: the moment of a migration, or a relay trickle beside a
    /// direct path.
    Mixed = 3,
}

impl Path {
    fn from_u8(value: u8) -> Self {
        match value {
            1 => Path::Direct,
            2 => Path::Relayed,
            3 => Path::Mixed,
            _ => Path::Unknown,
        }
    }
}

/// Running byte totals in both directions, split by how they travelled.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Counts {
    /// Over IPv4 or IPv6, straight to the peer.
    pub direct: u64,
    /// Through an n0 relay server.
    pub relay: u64,
}

/// Bytes per sample under which a side is a heartbeat, not traffic.
///
/// iroh keeps the relay path alive as a backup while a direct path carries
/// the call, with a QUIC keepalive every few seconds: measured on a LAN call
/// as a one-second "mixed" blip every ten seconds, a few dozen bytes. Media
/// is hundreds of kilobytes a second, so anything under this is the
/// heartbeat. The same floor applies to the direct side, where a probe is
/// not a path either.
const HEARTBEAT: u64 = 1024;

/// Which path carried traffic between two samples of the counters.
pub(super) fn classify(prev: &Counts, next: &Counts) -> Path {
    let moved = |next: u64, prev: u64| next.saturating_sub(prev) > HEARTBEAT;
    match (moved(next.direct, prev.direct), moved(next.relay, prev.relay)) {
        (true, false) => Path::Direct,
        (false, true) => Path::Relayed,
        (true, true) => Path::Mixed,
        (false, false) => Path::Unknown,
    }
}

/// Live numbers for the current call.
#[derive(Default)]
pub struct Metrics {
    /// The echo canceller's latest grade of itself, if it has given one.
    aec: std::sync::Mutex<Option<AecStats>>,
    rtt_ms: AtomicU32,
    /// Loss in hundredths of a percent, so a tenth of a percent survives.
    loss_bp: AtomicU32,
    send_kbps: AtomicU32,
    estimate_kbps: AtomicU32,
    width: AtomicU32,
    height: AtomicU32,
    /// Our video encoder and the last peer's video decoder, by backend name
    /// ("videotoolbox", "vaapi", "openh264"...), so a tester can say which
    /// they got without opening a log.
    codecs: std::sync::Mutex<(Option<String>, Option<String>)>,
    /// A [`Path`], as its discriminant.
    path: AtomicU8,
    /// What each outgoing stream may send and what it did. See [`Sent`].
    camera: Sent,
    share: Sent,
    /// Each video stream's slice of the link, as its rate loop follows it: for
    /// the share, after leaving room for the camera's floor. A starved stream's
    /// slice is a real zero, hence [`Known`].
    camera_slice: Known,
    share_slice: Known,
    /// What the share's rate loop asked its encoder for; zero while there is
    /// no share. The camera's is `send_kbps`.
    share_target_kbps: AtomicU32,
    /// QUIC's running totals of packets lost and sent, for loss over the last
    /// few seconds rather than since the connection opened. Zero sent is "not
    /// known".
    packets_lost: AtomicU64,
    packets_sent: AtomicU64,
    /// Each video stream's own rate-loop state, as a [`StreamState`]
    /// discriminant; detail for the connection report.
    camera_state: AtomicU8,
    share_state: AtomicU8,
    /// The last minute of the above, for the Network tab. Behind a lock
    /// rather than atomics because it is a list; taken once a second by the
    /// meter and once a second by the tab while it is open, never on an
    /// encode thread.
    history: std::sync::Mutex<History>,
    /// What we forward for others while hosting, as of the last second;
    /// `None` while not hosting. Written by the same once-a-second meter.
    hosting: std::sync::Mutex<Option<crate::rates::Hosting>>,
}

/// One outgoing stream's cap, and the bytes it actually handed the transport.
///
/// **Bytes as encoded, not as sent on the wire.** Counted where the encoder's
/// output is published, so it excludes QUIC and MoQ framing and retransmission,
/// and includes anything the transport later drops from a congested queue. It
/// answers "what did the encoder produce against its cap", which is the number
/// a sender's own settings control.
///
/// The counter is bumped on the encode thread, once per published frame, so it
/// is a single atomic add; a once-a-second tick ([`Metrics::tick_sent`]) turns
/// it into a rate, the same split as `FpsMeter` and for the same reason: a
/// stalled stream reads zero rather than its last healthy number.
#[derive(Default)]
struct Sent {
    /// Bytes published since the last tick.
    bytes: AtomicU64,
    /// The rate over the last whole tick, or [`UNKNOWN`] before the first tick
    /// since the stream got a cap.
    kbps: AtomicU32,
    /// What the encoder was configured for; zero while there is no stream.
    cap_kbps: AtomicU32,
    /// Set when the stream starts: the tick in progress began before it and
    /// would read short, so it is discarded rather than reported.
    fresh: AtomicBool,
    /// Frames published since the last tick, and the rate over the last whole
    /// tick ([`UNKNOWN`] before one), as for the bytes.
    frames: AtomicU32,
    fps: AtomicU32,
}

impl Sent {
    fn count(&self, bytes: usize) {
        self.bytes.fetch_add(bytes as u64, Ordering::Relaxed);
    }

    fn count_frames(&self, frames: usize) {
        self.frames.fetch_add(frames as u32, Ordering::Relaxed);
    }

    /// Records a new cap; zero says the stream has ended.
    fn set_cap(&self, kbps: u32) {
        let was = self.cap_kbps.swap(kbps, Ordering::Relaxed);
        if (was == 0) != (kbps == 0) {
            self.fresh.store(true, Ordering::Relaxed);
            self.kbps.store(UNKNOWN, Ordering::Relaxed);
            self.fps.store(UNKNOWN, Ordering::Relaxed);
        }
    }

    /// Turns the bytes since the last tick, `elapsed` ago, into a rate.
    fn tick(&self, elapsed: Duration) {
        let bytes = self.bytes.swap(0, Ordering::Relaxed);
        let frames = self.frames.swap(0, Ordering::Relaxed);
        if self.cap_kbps.load(Ordering::Relaxed) == 0 || self.fresh.swap(false, Ordering::Relaxed) {
            return;
        }
        let ms = elapsed.as_millis().max(1) as u64;
        // Bits per millisecond is kilobits per second.
        let kbps = (bytes * 8 / ms).min(UNKNOWN as u64 - 1) as u32;
        self.kbps.store(kbps, Ordering::Relaxed);
        let fps = (frames as u64 * 1000 + ms / 2) / ms;
        self.fps.store(fps.min(UNKNOWN as u64 - 1) as u32, Ordering::Relaxed);
    }

    /// Frames a second over the last whole tick, as [`Sent::kbps`].
    fn fps(&self) -> Option<u32> {
        if self.cap_kbps.load(Ordering::Relaxed) == 0 {
            return None;
        }
        match self.fps.load(Ordering::Relaxed) {
            UNKNOWN => None,
            fps => Some(fps),
        }
    }

    /// The rate over the last whole tick: `None` while there is no stream or
    /// before its first whole tick, and `Some(0)` for one sending nothing.
    fn kbps(&self) -> Option<u32> {
        if self.cap_kbps.load(Ordering::Relaxed) == 0 {
            return None;
        }
        match self.kbps.load(Ordering::Relaxed) {
            UNKNOWN => None,
            kbps => Some(kbps),
        }
    }

    fn clear(&self) {
        self.bytes.store(0, Ordering::Relaxed);
        self.cap_kbps.store(0, Ordering::Relaxed);
        self.kbps.store(UNKNOWN, Ordering::Relaxed);
        self.frames.store(0, Ordering::Relaxed);
        self.fps.store(UNKNOWN, Ordering::Relaxed);
        self.fresh.store(false, Ordering::Relaxed);
    }
}

/// A rate that may be zero, beside "not known": stored one up, so the
/// atomic's default of zero is the unknown.
#[derive(Default)]
struct Known(AtomicU32);

impl Known {
    fn set(&self, kbps: Option<u32>) {
        self.0.store(kbps.map_or(0, |kbps| kbps.saturating_add(1)), Ordering::Relaxed);
    }

    fn get(&self) -> Option<u32> {
        self.0.load(Ordering::Relaxed).checked_sub(1)
    }
}

impl Metrics {
    /// Round-trip time to the peer.
    pub fn rtt(&self) -> Option<u32> {
        nonzero(&self.rtt_ms)
    }

    /// Packet loss as a percentage.
    pub fn loss(&self) -> Option<f32> {
        nonzero(&self.loss_bp).map(|bp| bp as f32 / 100.0)
    }

    /// The camera's target rate: what it opened at, until rate control moves
    /// it. A target, not a measurement; see [`Metrics::camera_sent_kbps`].
    pub fn send_kbps(&self) -> Option<u32> {
        nonzero(&self.send_kbps)
    }

    /// What the transport thinks the link will carry.
    pub fn estimate_kbps(&self) -> Option<u32> {
        nonzero(&self.estimate_kbps)
    }

    /// The size we encode at, which is not the size the camera captures.
    pub fn encode_size(&self) -> Option<(u32, u32)> {
        Some((nonzero(&self.width)?, nonzero(&self.height)?))
    }

    /// The encoder and decoder backends in use, as `(encoder, decoder)`.
    pub fn codecs(&self) -> (Option<String>, Option<String>) {
        self.codecs.lock().map(|codecs| codecs.clone()).unwrap_or_default()
    }

    /// Whether our iroh traffic is going direct or through n0's relays.
    pub fn path(&self) -> Path {
        Path::from_u8(self.path.load(Ordering::Relaxed))
    }

    pub(super) fn set_path(&self, path: Path) {
        self.path.store(path as u8, Ordering::Relaxed);
    }

    pub(super) fn set_encoder(&self, name: &str) {
        if let Ok(mut codecs) = self.codecs.lock() {
            codecs.0 = Some(name.to_string());
        }
    }

    pub(super) fn set_decoder(&self, name: &str) {
        if let Ok(mut codecs) = self.codecs.lock() {
            codecs.1 = Some(name.to_string());
        }
    }

    pub(super) fn set_encode_size(&self, width: u32, height: u32) {
        self.width.store(width, Ordering::Relaxed);
        self.height.store(height, Ordering::Relaxed);
    }

    pub(super) fn set_send_kbps(&self, kbps: u32) {
        self.send_kbps.store(kbps, Ordering::Relaxed);
    }

    pub(super) fn set_estimate_kbps(&self, kbps: Option<u32>) {
        self.estimate_kbps.store(kbps.unwrap_or(0), Ordering::Relaxed);
    }

    /// The rate the camera's encoder opened at, which rate control never
    /// exceeds; `None` until there is an encoder.
    pub fn camera_cap_kbps(&self) -> Option<u32> {
        nonzero(&self.camera.cap_kbps)
    }

    /// What the camera's encoder produced over the last whole second.
    pub fn camera_sent_kbps(&self) -> Option<u32> {
        self.camera.kbps()
    }

    /// The rate the running screen share's encoder opened at, which its rate
    /// loop never exceeds; `None` while not sharing.
    pub fn share_cap_kbps(&self) -> Option<u32> {
        nonzero(&self.share.cap_kbps)
    }

    /// What the screen share's encoder produced over the last whole second.
    pub fn share_sent_kbps(&self) -> Option<u32> {
        self.share.kbps()
    }

    /// The camera's slice of the link: `None` before it reserved one, while
    /// nobody watches it, or with no estimate.
    pub fn camera_slice_kbps(&self) -> Option<u32> {
        self.camera_slice.get()
    }

    /// What the share's rate loop follows: its slice, less any room left for
    /// the camera. `None` while not sharing, and as for the camera.
    pub fn share_slice_kbps(&self) -> Option<u32> {
        self.share_cap_kbps()?;
        self.share_slice.get()
    }

    /// The share's target rate: what it opened at, until its rate loop moves
    /// it. `None` while not sharing.
    pub fn share_target_kbps(&self) -> Option<u32> {
        self.share_cap_kbps()?;
        nonzero(&self.share_target_kbps)
    }

    /// Records what a stream's rate loop follows.
    pub(super) fn set_slice_kbps(&self, stream: super::adapt::Stream, kbps: Option<u32>) {
        match stream {
            super::adapt::Stream::Camera => self.camera_slice.set(kbps),
            super::adapt::Stream::Share => self.share_slice.set(kbps),
        }
    }

    /// Records the rate a stream's rate loop asked its encoder for.
    pub(super) fn set_target_kbps(&self, stream: super::adapt::Stream, kbps: u32) {
        match stream {
            super::adapt::Stream::Camera => self.set_send_kbps(kbps),
            super::adapt::Stream::Share => self.share_target_kbps.store(kbps, Ordering::Relaxed),
        }
    }

    pub(super) fn set_camera_cap_kbps(&self, kbps: u32) {
        self.camera.set_cap(kbps);
    }

    pub(super) fn set_share_cap_kbps(&self, kbps: u32) {
        self.share.set_cap(kbps);
    }

    /// Bytes of camera video handed to the transport. Called per frame on the
    /// encode thread.
    pub(super) fn camera_sent(&self, bytes: usize) {
        self.camera.count(bytes);
    }

    /// Bytes of screen video handed to the transport, likewise.
    pub(super) fn share_sent(&self, bytes: usize) {
        self.share.count(bytes);
    }

    /// Camera frames handed to the transport. Called per publish on the
    /// encode thread.
    pub(super) fn camera_frames(&self, frames: usize) {
        self.camera.count_frames(frames);
    }

    /// The camera frame rate we sent over the last whole second; `None`
    /// without an encoder.
    pub fn camera_fps(&self) -> Option<u32> {
        self.camera.fps()
    }

    /// QUIC's `(lost, sent)` packet totals for the connection, if it has
    /// reported any.
    pub fn packets(&self) -> Option<(u64, u64)> {
        match self.packets_sent.load(Ordering::Relaxed) {
            0 => None,
            sent => Some((self.packets_lost.load(Ordering::Relaxed), sent)),
        }
    }

    /// Records a stream's rate-loop state.
    pub(super) fn set_stream_state(&self, stream: super::adapt::Stream, state: super::adapt::State) {
        let value = match state {
            super::adapt::State::Unknown => 0,
            super::adapt::State::AtCeiling => 1,
            super::adapt::State::Held => 2,
        };
        match stream {
            super::adapt::Stream::Camera => self.camera_state.store(value, Ordering::Relaxed),
            super::adapt::Stream::Share => self.share_state.store(value, Ordering::Relaxed),
        }
    }

    /// The camera's rate-loop state; unknown without an encoder.
    pub fn camera_state(&self) -> Option<StreamState> {
        self.camera_cap_kbps()?;
        Some(stream_state(self.camera_state.load(Ordering::Relaxed)))
    }

    /// The share's rate-loop state; `None` while not sharing.
    pub fn share_state(&self) -> Option<StreamState> {
        self.share_cap_kbps()?;
        Some(stream_state(self.share_state.load(Ordering::Relaxed)))
    }

    /// Turns the byte counts since the last call, `elapsed` ago, into rates.
    ///
    /// Also where the last minute is kept: this is the one place that already
    /// runs once a second for the length of a call.
    pub(super) fn tick_sent(&self, elapsed: Duration) {
        self.camera.tick(elapsed);
        self.share.tick(elapsed);
        let second = Second {
            camera_sent: self.camera_sent_kbps(),
            camera_cap: self.camera_cap_kbps(),
            camera_target: self.send_kbps(),
            share_sent: self.share_sent_kbps(),
            share_cap: self.share_cap_kbps(),
            share_target: self.share_target_kbps(),
            camera_slice: self.camera_slice_kbps(),
            share_slice: self.share_slice_kbps(),
            estimate: self.estimate_kbps(),
            hosting: self.hosting(),
        };
        if let Ok(mut history) = self.history.lock() {
            history.push(second);
        }
    }

    /// The last minute of what was sent, oldest first; empty outside a call,
    /// and empty rather than a panic if the lock was poisoned.
    pub fn last_minute(&self) -> Vec<Second> {
        self.history.lock().map(|history| history.seconds()).unwrap_or_default()
    }

    /// Records a connection snapshot.
    ///
    /// Loss is cumulative over the connection rather than recent, because that
    /// is what QUIC counts. It answers "has this link been dropping packets",
    /// not "is it dropping them now" -- a call that struggled for ten seconds
    /// and recovered keeps a non-zero figure, which is the honest reading of a
    /// total.
    pub(super) fn set_connection(&self, stats: &moq_net::session::Stats) {
        if let Some(rtt) = stats.rtt {
            self.rtt_ms.store(rtt.as_millis() as u32, Ordering::Relaxed);
        }
        if let (Some(lost), Some(sent)) = (stats.packets_lost, stats.packets_sent) {
            self.packets_lost.store(lost, Ordering::Relaxed);
            self.packets_sent.store(sent, Ordering::Relaxed);
            if sent > 0 {
                let bp = (lost as f64 / sent as f64 * 10_000.0).round() as u32;
                self.loss_bp.store(bp, Ordering::Relaxed);
            }
        }
    }

    /// What we forwarded and sent over the last second while hosting.
    pub fn hosting(&self) -> Option<crate::rates::Hosting> {
        self.hosting.lock().ok().and_then(|hosting| *hosting)
    }

    pub(super) fn set_hosting(&self, hosting: Option<crate::rates::Hosting>) {
        if let Ok(mut slot) = self.hosting.lock() {
            *slot = hosting;
        }
    }

    /// The echo canceller's latest numbers.
    pub fn aec(&self) -> Option<AecStats> {
        self.aec.lock().ok().and_then(|aec| *aec)
    }

    pub(super) fn set_aec(&self, stats: AecStats) {
        if let Ok(mut aec) = self.aec.lock() {
            *aec = Some(stats);
        }
    }

    /// Forgets everything, for when a call ends.
    pub(super) fn clear(&self) {
        if let Ok(mut aec) = self.aec.lock() {
            *aec = None;
        }
        if let Ok(mut codecs) = self.codecs.lock() {
            *codecs = (None, None);
        }
        self.set_path(Path::Unknown);
        self.set_hosting(None);
        self.camera.clear();
        self.share.clear();
        self.camera_slice.set(None);
        self.share_slice.set(None);
        self.packets_lost.store(0, Ordering::Relaxed);
        self.packets_sent.store(0, Ordering::Relaxed);
        self.camera_state.store(0, Ordering::Relaxed);
        self.share_state.store(0, Ordering::Relaxed);
        if let Ok(mut history) = self.history.lock() {
            history.clear();
        }
        for field in [
            &self.rtt_ms,
            &self.loss_bp,
            &self.send_kbps,
            &self.estimate_kbps,
            &self.share_target_kbps,
            &self.width,
            &self.height,
        ] {
            field.store(0, Ordering::Relaxed);
        }
    }
}

impl PartialEq for Metrics {
    /// Identity, never contents -- see `audio::Controls` for why.
    fn eq(&self, other: &Self) -> bool {
        std::ptr::eq(self, other)
    }
}

fn stream_state(value: u8) -> StreamState {
    match value {
        1 => StreamState::Cap,
        2 => StreamState::Held,
        _ => StreamState::Unknown,
    }
}

fn nonzero(field: &AtomicU32) -> Option<u32> {
    match field.load(Ordering::Relaxed) {
        0 => None,
        value => Some(value),
    }
}

/// Live numbers for one participant, as their tile shows them.
///
/// **Per participant, because the call-wide figure was a lie in a room.** Each
/// peer's decoder wrote the same incoming-fps number, so the screen showed
/// whichever had written last -- a stalled peer was invisible behind a healthy
/// one. Everything here is about one stream; what is about the link as a whole
/// stays in [`Metrics`].
pub struct PeerStats {
    /// Incoming video, in tenths of a frame per second, or [`UNKNOWN`] before
    /// the first measurement. **Not zero for unknown**, unlike [`Metrics`]: a
    /// stalled stream measures zero, and that is exactly the number a tile has
    /// to be able to show.
    fps_tenths: AtomicU32,
    /// Whether they are talking. Shared with the audio task's `Speaking` guard,
    /// which owns turning it off however that task ends.
    talking: Arc<AtomicBool>,
    /// Whether their camera is on, as they say in their presence document --
    /// or, for our own tile, as we set it. On until told otherwise.
    camera_on: AtomicBool,
    /// Whether their microphone is on, the same way.
    mic_on: AtomicBool,
    /// For our own entry only: whether our microphone is published now, a
    /// capture open and its track out. What presence says beside `mic_on`,
    /// so a microphone that failed to open, or is still opening, is not
    /// announced as one the room can hear.
    mic_sent: AtomicBool,
    /// How their camera clock maps to wall-clock time, as they last said.
    /// For our own entry, the mapping we say. See [`Clock`].
    clock: std::sync::Mutex<Option<Clock>>,
    /// The subroom they are in, as they say in their presence document, or
    /// `None` for the main room. For our own entry, the one we chose.
    room: std::sync::Mutex<Option<String>>,
    /// What they call themselves, cleaned (`crate::name::clean`), or `None`.
    /// For our own entry, the name we chose. Shown only; never a key.
    name: std::sync::Mutex<Option<String>>,
    /// What we are asking of other peers, each with when we asked. Our own
    /// entry only; a peer's requests are acted on as they arrive, not kept.
    asks: std::sync::Mutex<Vec<(Request, Instant)>>,
    /// Who invites us, to which room (`None` is main). Our own entry only.
    /// Keyed by inviter so each inviter's task writes only its own invite.
    invites: std::sync::Mutex<BTreeMap<String, Option<String>>>,
    /// The peer whose request turned our microphone off. Our own entry only;
    /// cleared by our own unmute, nobody else's.
    muted_by: std::sync::Mutex<Option<String>>,
    /// Delays of their frames this second, in ms, and how late each was
    /// against their earliest: drained once a second by [`PeerStats::roll`]
    /// into the figures below, whether or not a stats file is being written.
    delays: std::sync::Mutex<Vec<u32>>,
    lates: std::sync::Mutex<Vec<u32>>,
    /// Last second's median and 95th-percentile delay, and median lateness.
    delay_percentiles: std::sync::Mutex<(Option<u32>, Option<u32>)>,
    late_median: AtomicU32,
    /// Whether we tell the room how our connection is doing and show what
    /// others tell us. Our own entry only; the Network tab sets it.
    connection_report: AtomicBool,
    /// Whether we host the rooms we join. Our own entry only; the
    /// Topology tab sets it, and a join reads it as it starts.
    host_rooms: AtomicBool,
    /// Whether tiles of people who could host have a border, brighter while
    /// they carry the call. Our own entry only; the Topology tab sets it.
    show_routes: AtomicBool,
    /// Their origin's hop while they say they host, as cleaned on arrival;
    /// zero when they do not. Only whether there is one is read now
    /// ([`Self::hosting`]): a route no longer carries hops for it to name.
    host_hop: AtomicU64,
    /// Whether any presence document of theirs has arrived, so a route is
    /// not read before we could know they host.
    heard: AtomicBool,
    /// Through whom their broadcasts reach us, as last read; `None` before
    /// the first reading and after they leave.
    arrival: std::sync::Mutex<Option<super::arrival::Arrival>>,
    /// Where our own broadcasts go, `None` outside a room; on a peer's entry,
    /// where they say theirs go (`via` in presence), `None` while they say
    /// nothing.
    sending: std::sync::Mutex<Option<super::arrival::Sending>>,
    /// The hosts we hold a session to, cleaned and sorted (`web::clean_held`);
    /// on a peer's entry, the ones they say they hold (`held` in presence).
    held: std::sync::Mutex<Vec<String>>,
    /// Each session of our join summed up, for judging the nodes. Meaningful
    /// on our own entry; nothing on screen reads it.
    sessions: std::sync::Mutex<Vec<super::health::Own>>,
    /// Each node's verdict as the map shows it. Our own entry only; written
    /// once a second while the map is open, emptied once as it closes.
    health: std::sync::Mutex<Vec<super::health::Shown>>,
    /// Where the room meets, when it is an endpoint we can name. Our own
    /// entry only; `None` outside a room and in a room on a relay server.
    meets_at: std::sync::Mutex<Option<super::arrival::MeetsAt>>,
    /// Whether the room map is on screen. Our own entry only; the map sets
    /// it as it mounts and clears it as it goes, and the call asks everyone
    /// for their `routes.json` only while it is set.
    map_open: AtomicBool,
    /// Whether anyone is subscribed to our `routes.json`, as its writer last
    /// saw. Our own entry only; while neither this nor `map_open` is set,
    /// no route of ours is worked out beyond what a tile needs.
    routes_wanted: AtomicBool,
    /// Our `routes.json` as last worked out, `None` while nobody wants it.
    /// Our own entry only: the writer sends it, our map reads it.
    routes_out: std::sync::Mutex<Option<Arc<[u8]>>>,
    /// What they say in their `routes.json`, cleaned, while our map is open
    /// and theirs has arrived; `None` otherwise.
    reported: std::sync::Mutex<Option<Arc<super::web::Reported>>>,
    /// What we say about hosting this room, while we are serving it. Our own
    /// entry only; the presence announcer reads it. Carries the door.
    offer: std::sync::Mutex<Option<super::door::Offer>>,
    /// Whether we follow and say where the call is moved. Our own entry
    /// only; the Topology tab sets it.
    move_calls: AtomicBool,
    /// Whether backup relays others announce are used, kept and passed on.
    /// Our own entry only; read on the interface's side alone
    /// (`backup::usable`), never by the call.
    announced_backups: AtomicBool,
    /// How each session of our join to a backup relay is doing, by tag. Our
    /// own entry only; set by `sessions` as it changes, for the Topology
    /// tab's list.
    backup_reach: std::sync::Mutex<BTreeMap<String, super::backup::Reach>>,
    /// The links, tokens and all, of the backup relays our join holds that
    /// work for us, for the `backups` field of our presence. Our own entry
    /// only; set by `sessions` as it changes. Never logged or shown.
    backups_said: std::sync::Mutex<Vec<String>>,
    /// Where the call is, as the winning choice we heard or made; repeated
    /// in our presence while `move_calls` is on. Our own entry only.
    call_on: std::sync::Mutex<Option<super::moves::CallOn>>,
    /// Whether they say they host the room, from their presence; what puts
    /// "Move the call here" on their tile.
    hosts_room: AtomicBool,
    /// Their report on their own link, as cleaned on arrival; for our own
    /// entry, the report we would send. `None` is not reporting.
    link: std::sync::Mutex<Option<Link>>,
    /// What they get from each other peer, keyed by endpoint id, as cleaned
    /// on arrival; for our own entry, what we get.
    seen: std::sync::Mutex<BTreeMap<String, Seen>>,
    /// Their reports over the last couple of minutes, one per report time.
    reports: std::sync::Mutex<Reports>,
    /// Audio frames decoded this second.
    audio_frames: AtomicU32,
    /// Gaps of more than [`AUDIO_GAP`] between their decoded audio frames, ever.
    audio_gaps: AtomicU32,
    /// Times their playback buffer was found empty while frames still came.
    audio_dry: AtomicU32,
    /// How late their camera frames arrive against the earliest any has, and
    /// the latest reading in ms ([`UNKNOWN`] before the first).
    video_late: std::sync::Mutex<Lateness>,
    video_late_ms: AtomicU32,
    /// Times a player of their video was replaced for delivering nothing
    /// while they said their camera was on (`follow::STALLED`), ever: a
    /// safety net that should not fire, counted so a run shows whether it
    /// does.
    stalls: AtomicU32,
    /// Their playout buffer and what catch-up did to it, as their audio task
    /// last said. `None` before their first audio.
    audio_sync: std::sync::Mutex<Option<SyncSnapshot>>,
    /// Whether they are sharing a screen: a peer's from their presence
    /// document, ours set by the share thread while it publishes.
    sharing: AtomicBool,
    /// Whether they transcribe the call: a peer's from their presence
    /// document, ours set by the transcriber as it turns on and off.
    transcribing: AtomicBool,
    /// Why our last share did not start or ended early, in words for the bar.
    /// Our own entry only; cleared when the next share is attempted.
    share_problem: std::sync::Mutex<Option<String>>,
    /// Which of our shares may write `sharing` and `share_problem`: the
    /// newest one begun. Our own entry only. A share being replaced finishes
    /// on its own thread after the next has begun, and must not clear the
    /// new one's flag or report into it.
    share_turn: std::sync::atomic::AtomicU64,
}

/// "Camera time `media_us` was wall-clock time `wall_us`" -- what lets another
/// machine read a frame's timestamp, whose epoch is the sender's camera's.
///
/// Frame timestamps are the capturing camera's own clock, meaningless on any
/// other machine. A sender says this pairing in its presence document; a
/// receiver then turns each frame's timestamp into the wall-clock moment it was
/// captured, and the difference from its own clock is the delay. That only
/// holds while both machines' clocks agree, which NTP keeps to within a few ms
/// -- the measurement is only as good as that, and says so.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Clock {
    pub wall_us: u64,
    pub media_us: u64,
}

impl Clock {
    /// Pairs a camera timestamp with the wall clock now.
    pub fn now(media_us: u64) -> Self {
        Self {
            wall_us: wall_us(),
            media_us,
        }
    }

    /// How long ago, by our own wall clock, a frame stamped `media_us` was
    /// captured. `None` when the answer is negative beyond clock noise -- the
    /// clocks disagree, and a delay of less than nothing is not a number.
    pub fn delay_ms(&self, media_us: u64, now_wall_us: u64) -> Option<u32> {
        let captured = self.wall_us as i128 + media_us as i128 - self.media_us as i128;
        let delay = (now_wall_us as i128 - captured) / 1000;
        u32::try_from(delay).ok()
    }
}

/// One peer asking one peer to do something, said in the asker's presence
/// document. Every peer reads it; only `to` acts on it, once per nonce.
///
/// An invite carries no room: it means "join the room I am in", which the
/// asker's own presence already says, so the two can never disagree.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Request {
    pub to: String,
    pub kind: Ask,
    /// The asker's wall clock in µs when it asked: unique per asker without a
    /// counter, and distinct across its restarts.
    pub nonce: u64,
}

/// What a [`Request`] asks.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Ask {
    /// Join the asker's room.
    Invite,
    /// Turn your microphone off.
    Mute,
    /// A kind from a later build. Without this, an unknown kind would fail
    /// the whole presence document, and a failed parse ends listening to
    /// that peer.
    #[serde(other)]
    Unknown,
}

/// Microseconds since the Unix epoch, by this machine's wall clock.
pub fn wall_us() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_micros() as u64)
}

/// How late a stream is running, against the earliest it has ever been.
///
/// Keeps the smallest `wall - media` offset seen; a frame's lateness is how far
/// its own offset sits above that. The two clocks need not agree on anything:
/// their constant difference cancels, so no NTP and no clock mapping from the
/// sender is needed. What is left is extra transit time plus the drift between
/// their media clock and our wall clock, so it shows *growth*, never an
/// absolute delay.
#[derive(Clone, Copy, Debug, Default)]
pub struct Lateness {
    least: Option<i64>,
    last: Option<i64>,
}

/// A jump this large in one step is the sender's timeline restarting (their
/// microphone or camera reopening), not lateness: start again from it.
const LATENESS_RESET_US: i64 = 2_000_000;

impl Lateness {
    /// Notes a frame stamped `media_us` arriving at `now_us`, and returns how
    /// late it is in ms.
    pub fn observe(&mut self, media_us: u64, now_us: u64) -> u32 {
        let offset = now_us as i64 - media_us as i64;
        if self.last.is_some_and(|last| (offset - last).abs() > LATENESS_RESET_US) {
            self.least = None;
        }
        self.last = Some(offset);
        let least = self.least.map_or(offset, |least| least.min(offset));
        self.least = Some(least);
        ((offset - least) / 1000) as u32
    }
}

/// One peer's playout buffer and what catch-up has done to it, for the stats
/// file. Depths are as sampled just before each write.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct SyncSnapshot {
    /// The depth at the latest write, and the least and most over the last
    /// second.
    pub buffered_ms: u32,
    pub buffered_min_ms: u32,
    pub buffered_max_ms: u32,
    /// The least depth over the last second of audio, which catch-up steers by.
    pub floor_ms: u32,
    /// How late their audio arrives against the earliest it has.
    pub late_ms: u32,
    /// The playback rate catch-up is aiming for; 1.0 when idle.
    pub rate: f32,
    /// Audio catch-up has taken out, over the whole call.
    pub removed_ms: u32,
    /// Times it jumped to live.
    pub skips: u32,
    /// Audio a write was refused for a full ring, over the whole call. Rare:
    /// the sink discards before its ring fills, which is the next field.
    pub overflow_ms: u32,
    /// Audio the sink discarded to snap back from its 2.3 s overflow, over the
    /// whole call. Inferred from the depth falling far more than playing out
    /// explains, because the discard happens on the device's side and nothing
    /// reports it.
    pub discarded_ms: u32,
}

/// A pause between audio frames that a listener would hear: three missing 20 ms
/// frames, minus some scheduling slack.
pub const AUDIO_GAP: Duration = Duration::from_millis(60);

/// No measurement yet.
const UNKNOWN: u32 = u32::MAX;

impl PartialEq for PeerStats {
    /// Identity, never contents -- see `audio::Controls` for why.
    fn eq(&self, other: &Self) -> bool {
        std::ptr::eq(self, other)
    }
}

impl Default for PeerStats {
    fn default() -> Self {
        Self {
            fps_tenths: AtomicU32::new(UNKNOWN),
            talking: Arc::default(),
            camera_on: AtomicBool::new(true),
            mic_on: AtomicBool::new(true),
            mic_sent: AtomicBool::new(false),
            clock: std::sync::Mutex::new(None),
            room: std::sync::Mutex::new(None),
            name: std::sync::Mutex::new(None),
            asks: std::sync::Mutex::new(Vec::new()),
            invites: std::sync::Mutex::new(BTreeMap::new()),
            muted_by: std::sync::Mutex::new(None),
            delays: std::sync::Mutex::new(Vec::new()),
            lates: std::sync::Mutex::new(Vec::new()),
            delay_percentiles: std::sync::Mutex::new((None, None)),
            late_median: AtomicU32::new(UNKNOWN),
            connection_report: AtomicBool::new(true),
            host_rooms: AtomicBool::new(false),
            show_routes: AtomicBool::new(false),
            host_hop: AtomicU64::new(0),
            heard: AtomicBool::new(false),
            arrival: std::sync::Mutex::new(None),
            sending: std::sync::Mutex::new(None),
            held: std::sync::Mutex::new(Vec::new()),
            sessions: std::sync::Mutex::new(Vec::new()),
            health: std::sync::Mutex::new(Vec::new()),
            meets_at: std::sync::Mutex::new(None),
            map_open: AtomicBool::new(false),
            routes_wanted: AtomicBool::new(false),
            routes_out: std::sync::Mutex::new(None),
            reported: std::sync::Mutex::new(None),
            offer: std::sync::Mutex::new(None),
            move_calls: AtomicBool::new(false),
            announced_backups: AtomicBool::new(true),
            backup_reach: std::sync::Mutex::new(BTreeMap::new()),
            backups_said: std::sync::Mutex::new(Vec::new()),
            call_on: std::sync::Mutex::new(None),
            hosts_room: AtomicBool::new(false),
            link: std::sync::Mutex::new(None),
            seen: std::sync::Mutex::new(BTreeMap::new()),
            reports: std::sync::Mutex::new(Reports::default()),
            audio_frames: AtomicU32::new(0),
            audio_gaps: AtomicU32::new(0),
            audio_dry: AtomicU32::new(0),
            video_late: std::sync::Mutex::new(Lateness::default()),
            video_late_ms: AtomicU32::new(UNKNOWN),
            stalls: AtomicU32::new(0),
            audio_sync: std::sync::Mutex::new(None),
            sharing: AtomicBool::new(false),
            transcribing: AtomicBool::new(false),
            share_problem: std::sync::Mutex::new(None),
            share_turn: std::sync::atomic::AtomicU64::new(0),
        }
    }
}

impl PeerStats {
    /// Their video, as it arrives: `None` before the first second is up, and
    /// `Some(0.0)` for a stream that has stalled.
    pub fn video_fps(&self) -> Option<f32> {
        match self.fps_tenths.load(Ordering::Relaxed) {
            UNKNOWN => None,
            tenths => Some(tenths as f32 / 10.0),
        }
    }

    /// Whether they are talking right now.
    pub fn talking(&self) -> bool {
        self.talking.load(Ordering::Relaxed)
    }

    /// Whether their camera is on.
    pub fn camera_on(&self) -> bool {
        self.camera_on.load(Ordering::Relaxed)
    }

    /// Whether their microphone is on.
    pub fn mic_on(&self) -> bool {
        self.mic_on.load(Ordering::Relaxed)
    }

    /// Records whether their camera is on.
    pub fn set_camera(&self, on: bool) {
        self.camera_on.store(on, Ordering::Relaxed);
    }

    /// Records whether their microphone is on.
    pub fn set_mic(&self, on: bool) {
        self.mic_on.store(on, Ordering::Relaxed);
    }

    /// Whether our microphone is published now (our own entry only).
    pub fn mic_sent(&self) -> bool {
        self.mic_sent.load(Ordering::Relaxed)
    }

    /// Records whether our microphone is published now: the microphone's
    /// owner sets it as its publication comes and goes.
    pub(crate) fn set_mic_sent(&self, sent: bool) {
        self.mic_sent.store(sent, Ordering::Relaxed);
    }

    /// The subroom they are in, or `None` for the main room.
    pub fn room(&self) -> Option<String> {
        self.room.lock().ok().and_then(|room| room.clone())
    }

    /// Records which subroom they are in; `None` is the main room.
    ///
    /// On our own entry, a change of room also withdraws our invites: an
    /// invite means "join the room I am in", and that room is no longer it.
    /// Mutes stand. A peer's entry has no asks, so this costs it nothing.
    pub fn set_room(&self, room: Option<String>) {
        let changed = match self.room.lock() {
            Ok(mut slot) => {
                let changed = *slot != room;
                *slot = room;
                changed
            }
            Err(_) => false,
        };
        if changed {
            self.retain_asks(|request| request.kind != Ask::Invite);
        }
    }

    /// What they call themselves, or `None` for no name.
    pub fn name(&self) -> Option<String> {
        self.name.lock().ok().and_then(|name| name.clone())
    }

    /// Records what they call themselves. Takes a name already cleaned: the
    /// boundaries it crosses are where that happens, so it is visible there.
    pub fn set_name(&self, name: Option<String>) {
        if let Ok(mut slot) = self.name.lock() {
            *slot = name;
        }
    }

    /// Whether they are sharing a screen.
    pub fn sharing(&self) -> bool {
        self.sharing.load(Ordering::Relaxed)
    }

    /// Records whether they are sharing a screen.
    pub fn set_sharing(&self, on: bool) {
        self.sharing.store(on, Ordering::Relaxed);
    }

    /// Whether they transcribe the call. Everyone sees it on their tile.
    pub fn transcribing(&self) -> bool {
        self.transcribing.load(Ordering::Relaxed)
    }

    /// Records whether they transcribe the call.
    pub fn set_transcribing(&self, on: bool) {
        self.transcribing.store(on, Ordering::Relaxed);
    }

    /// Makes `turn` our current share, clearing the last one's problem. Turns
    /// must be unique; `0` is nobody's, which is how a leave ends them all.
    pub fn begin_share(&self, turn: u64) {
        self.share_turn.store(turn, Ordering::SeqCst);
        self.set_share_problem(None);
        if turn == 0 {
            self.set_sharing(false);
        }
    }

    /// Whether `turn` is still our current share.
    pub fn share_is_current(&self, turn: u64) -> bool {
        turn != 0 && self.share_turn.load(Ordering::SeqCst) == turn
    }

    /// Records whether we share, if `turn` is still the current share.
    pub fn set_own_sharing(&self, turn: u64, on: bool) {
        if self.share_is_current(turn) {
            self.set_sharing(on);
        }
    }

    /// Records why our share failed, if `turn` is still the current share.
    pub fn set_own_share_problem(&self, turn: u64, problem: String) {
        if self.share_is_current(turn) {
            self.set_share_problem(Some(problem));
        }
    }

    /// Why our last share failed, if it did.
    pub fn share_problem(&self) -> Option<String> {
        self.share_problem.lock().ok().and_then(|problem| problem.clone())
    }

    /// Records why our share failed; `None` as a new one is attempted.
    pub fn set_share_problem(&self, problem: Option<String>) {
        if let Ok(mut slot) = self.share_problem.lock() {
            *slot = problem;
        }
    }

    /// Asks `to` for something. Replaces a standing request of the same kind
    /// to the same peer with a fresh nonce and time, so asking again both
    /// refreshes the timeout and counts as a new request (a second mute after
    /// they unmuted works).
    pub fn ask(&self, to: &str, kind: Ask) {
        if let Ok(mut asks) = self.asks.lock() {
            asks.retain(|(request, _)| !(request.to == to && request.kind == kind));
            let request = Request {
                to: to.to_string(),
                kind,
                nonce: wall_us(),
            };
            asks.push((request, Instant::now()));
        }
    }

    /// What we are asking, as our presence document says it.
    pub fn requests(&self) -> Vec<Request> {
        self.asks
            .lock()
            .map(|asks| asks.iter().map(|(request, _)| request.clone()).collect())
            .unwrap_or_default()
    }

    /// Drops requests older than `ttl`.
    pub fn expire_asks(&self, ttl: Duration) {
        if let Ok(mut asks) = self.asks.lock() {
            asks.retain(|(_, asked)| asked.elapsed() < ttl);
        }
    }

    /// Drops what `to` has already done: our invite once they are in our
    /// room, our mute once their mic is off. A satisfied request stops being
    /// said within one document.
    pub fn settle(&self, to: &str, their_room: &Option<String>, their_mic: bool) {
        let ours = self.room();
        self.retain_asks(|request| {
            request.to != to
                || match request.kind {
                    Ask::Invite => *their_room != ours,
                    Ask::Mute => their_mic,
                    Ask::Unknown => true,
                }
        });
    }

    fn retain_asks(&self, keep: impl Fn(&Request) -> bool) {
        if let Ok(mut asks) = self.asks.lock() {
            asks.retain(|(request, _)| keep(request));
        }
    }

    /// Who invites us, to which room (`None` is main).
    pub fn invites(&self) -> BTreeMap<String, Option<String>> {
        self.invites.lock().map(|invites| invites.clone()).unwrap_or_default()
    }

    /// Records that `from` invites us to `room`.
    pub fn set_invite(&self, from: &str, room: Option<String>) {
        if let Ok(mut invites) = self.invites.lock() {
            if invites.get(from) != Some(&room) {
                invites.insert(from.to_string(), room);
            }
        }
    }

    /// Forgets `from`'s invite, if any.
    pub fn drop_invite(&self, from: &str) {
        if let Ok(mut invites) = self.invites.lock() {
            invites.remove(from);
        }
    }

    /// The peer whose request muted us, until we unmute.
    pub fn muted_by(&self) -> Option<String> {
        self.muted_by.lock().ok().and_then(|by| by.clone())
    }

    /// Records who muted us; `None` once we unmute ourselves.
    pub fn set_muted_by(&self, by: Option<String>) {
        if let Ok(mut slot) = self.muted_by.lock() {
            *slot = by;
        }
    }

    /// Forgets our asks, our invites and who muted us, for when a call ends:
    /// none of them means anything in the next one.
    pub fn clear_asks(&self) {
        if let Ok(mut asks) = self.asks.lock() {
            asks.clear();
        }
        if let Ok(mut invites) = self.invites.lock() {
            invites.clear();
        }
        self.set_muted_by(None);
    }

    /// Their latest camera-to-wall-clock mapping, if they have said one.
    pub fn clock(&self) -> Option<Clock> {
        self.clock.lock().ok().and_then(|clock| *clock)
    }

    /// Records a camera-to-wall-clock mapping.
    pub fn set_clock(&self, clock: Clock) {
        if let Ok(mut slot) = self.clock.lock() {
            *slot = Some(clock);
        }
    }

    /// Notes a frame of theirs stamped `media_us` arriving now. Without a clock
    /// from them yet, there is nothing to measure against, and nothing is noted.
    ///
    /// Their lateness is noted either way: it needs no clock from them, only
    /// our own, because it is measured against their earliest frame.
    pub(super) fn frame_arrived(&self, media_us: u64) {
        let now = wall_us();
        if let Ok(mut late) = self.video_late.lock() {
            let ms = late.observe(media_us, now);
            self.video_late_ms.store(ms, Ordering::Relaxed);
            push_bounded(&self.lates, ms);
        }
        let Some(delay) = self.clock().and_then(|clock| clock.delay_ms(media_us, now)) else {
            return;
        };
        push_bounded(&self.delays, delay);
    }

    /// This second's delays, emptied for the next.
    #[cfg(test)]
    fn take_delays(&self) -> Vec<u32> {
        self.delays.lock().map(|mut d| std::mem::take(&mut *d)).unwrap_or_default()
    }

    /// Turns this second's delays and lateness into their percentiles, and
    /// empties them for the next. Called once a second for everyone in the
    /// call; before, the delays were only drained while a stats file was
    /// written, and grew for the length of every other call.
    pub(super) fn roll(&self) {
        let take = |list: &std::sync::Mutex<Vec<u32>>| list.lock().map(|mut d| std::mem::take(&mut *d)).unwrap_or_default();
        let mut delays = take(&self.delays);
        let mut lates = take(&self.lates);
        delays.sort_unstable();
        lates.sort_unstable();
        if let Ok(mut slot) = self.delay_percentiles.lock() {
            *slot = (percentile(&delays, 0.5), percentile(&delays, 0.95));
        }
        self.late_median
            .store(percentile(&lates, 0.5).unwrap_or(UNKNOWN), Ordering::Relaxed);
    }

    /// Last second's median and 95th-percentile delay, by both wall clocks.
    pub(super) fn delay_percentiles(&self) -> (Option<u32>, Option<u32>) {
        self.delay_percentiles.lock().map(|slot| *slot).unwrap_or_default()
    }

    /// Last second's median lateness against their earliest frame.
    pub(super) fn late_median(&self) -> Option<u32> {
        match self.late_median.load(Ordering::Relaxed) {
            UNKNOWN => None,
            ms => Some(ms),
        }
    }

    /// Whether the connection report is on. Meaningful on our own entry.
    pub fn connection_report(&self) -> bool {
        self.connection_report.load(Ordering::Relaxed)
    }

    pub fn set_connection_report(&self, on: bool) {
        self.connection_report.store(on, Ordering::Relaxed);
    }

    /// Whether we host the rooms we join. Meaningful on our own entry.
    pub fn host_rooms(&self) -> bool {
        self.host_rooms.load(Ordering::Relaxed)
    }

    pub fn set_host_rooms(&self, on: bool) {
        self.host_rooms.store(on, Ordering::Relaxed);
    }

    /// Whether tiles show host borders. Meaningful on our own entry.
    pub fn show_routes(&self) -> bool {
        self.show_routes.load(Ordering::Relaxed)
    }

    pub fn set_show_routes(&self, on: bool) {
        self.show_routes.store(on, Ordering::Relaxed);
    }

    /// Their origin's hop while they host, or `None`.
    pub(super) fn host_hop(&self) -> Option<u64> {
        match self.host_hop.load(Ordering::Relaxed) {
            0 => None,
            hop => Some(hop),
        }
    }

    pub(super) fn set_host_hop(&self, hop: Option<u64>) {
        self.host_hop.store(hop.unwrap_or(0), Ordering::Relaxed);
    }

    /// Whether they host the room, as they last said; for our own entry,
    /// whether we serve it now.
    pub fn hosting(&self) -> bool {
        self.host_hop().is_some() || self.offer().is_some()
    }

    pub(super) fn heard(&self) -> bool {
        self.heard.load(Ordering::Relaxed)
    }

    pub(super) fn set_heard(&self) {
        self.heard.store(true, Ordering::Relaxed);
    }

    /// Through whom their broadcasts reach us.
    pub fn arrival(&self) -> Option<super::arrival::Arrival> {
        self.arrival.lock().ok().and_then(|slot| slot.clone())
    }

    pub(super) fn set_arrival(&self, arrival: Option<super::arrival::Arrival>) {
        if let Ok(mut slot) = self.arrival.lock() {
            *slot = arrival;
        }
    }

    /// Where our own broadcasts go, or on a peer's entry where they say
    /// theirs go.
    pub fn sending(&self) -> Option<super::arrival::Sending> {
        self.sending.lock().ok().and_then(|slot| slot.clone())
    }

    pub(super) fn set_sending(&self, sending: Option<super::arrival::Sending>) {
        if let Ok(mut slot) = self.sending.lock() {
            *slot = sending;
        }
    }

    /// The hosts we hold a session to, or on a peer's entry the ones they
    /// say they hold. Endpoint ids only, never a door.
    pub fn held(&self) -> Vec<String> {
        self.held.lock().map(|held| held.clone()).unwrap_or_default()
    }

    /// Takes a list already cleaned. Whether it changed, so a caller that
    /// samples sessions on every pass need not log the same list again.
    pub(super) fn set_held(&self, held: Vec<String>) -> bool {
        self.held.lock().is_ok_and(|mut slot| {
            let changed = *slot != held;
            *slot = held;
            changed
        })
    }

    /// Each session of our join, summed up over its last few seconds.
    pub(super) fn sessions(&self) -> Vec<super::health::Own> {
        self.sessions.lock().map(|sessions| sessions.clone()).unwrap_or_default()
    }

    pub(super) fn set_sessions(&self, sessions: Vec<super::health::Own>) {
        if let Ok(mut slot) = self.sessions.lock() {
            *slot = sessions;
        }
    }

    /// Each node's verdict, as the map shows it. Meaningful on our own entry,
    /// and only while the map is open.
    pub(crate) fn health(&self) -> Vec<super::health::Shown> {
        self.health.lock().map(|health| health.clone()).unwrap_or_default()
    }

    pub(super) fn set_health(&self, health: Vec<super::health::Shown>) {
        if let Ok(mut slot) = self.health.lock() {
            *slot = health;
        }
    }

    /// Where the room meets, when it is an endpoint. Meaningful on our own
    /// entry.
    pub fn meets_at(&self) -> Option<super::arrival::MeetsAt> {
        self.meets_at.lock().ok().and_then(|slot| slot.clone())
    }

    pub(super) fn set_meets_at(&self, at: Option<super::arrival::MeetsAt>) {
        if let Ok(mut slot) = self.meets_at.lock() {
            *slot = at;
        }
    }

    /// Whether the room map is on screen. Meaningful on our own entry.
    pub fn map_open(&self) -> bool {
        self.map_open.load(Ordering::Relaxed)
    }

    pub fn set_map_open(&self, open: bool) {
        self.map_open.store(open, Ordering::Relaxed);
    }

    pub(super) fn routes_wanted(&self) -> bool {
        self.routes_wanted.load(Ordering::Relaxed)
    }

    pub(super) fn set_routes_wanted(&self, wanted: bool) {
        self.routes_wanted.store(wanted, Ordering::Relaxed);
    }

    /// Our `routes.json` as last worked out.
    pub fn routes_out(&self) -> Option<Arc<[u8]>> {
        self.routes_out.lock().ok().and_then(|slot| slot.clone())
    }

    pub(super) fn set_routes_out(&self, routes: Option<Arc<[u8]>>) {
        if let Ok(mut slot) = self.routes_out.lock() {
            *slot = routes;
        }
    }

    /// What they last said in their `routes.json`.
    pub fn reported(&self) -> Option<Arc<super::web::Reported>> {
        self.reported.lock().ok().and_then(|slot| slot.clone())
    }

    pub(super) fn set_reported(&self, reported: Option<Arc<super::web::Reported>>) {
        if let Ok(mut slot) = self.reported.lock() {
            *slot = reported;
        }
    }

    /// What we say about hosting the room we are in, while we serve it.
    pub(super) fn offer(&self) -> Option<super::door::Offer> {
        self.offer.lock().ok().and_then(|offer| offer.clone())
    }

    pub(super) fn set_offer(&self, offer: Option<super::door::Offer>) {
        if let Ok(mut slot) = self.offer.lock() {
            *slot = offer;
        }
    }

    /// Whether we follow and say where the call is moved. Meaningful on our
    /// own entry.
    pub fn move_calls(&self) -> bool {
        self.move_calls.load(Ordering::Relaxed)
    }

    pub fn set_move_calls(&self, on: bool) {
        self.move_calls.store(on, Ordering::Relaxed);
    }

    /// Whether backup relays others announce are used. Meaningful on our
    /// own entry; on unless turned off, as the setting is.
    pub fn announced_backups(&self) -> bool {
        self.announced_backups.load(Ordering::Relaxed)
    }

    pub fn set_announced_backups(&self, on: bool) {
        self.announced_backups.store(on, Ordering::Relaxed);
    }

    /// How each session to a backup relay is doing, by tag: never a link.
    /// Empty outside a join.
    pub fn backup_reach(&self) -> BTreeMap<String, super::backup::Reach> {
        self.backup_reach.lock().map(|reach| reach.clone()).unwrap_or_default()
    }

    /// Whether it changed.
    pub(super) fn set_backup_reach(&self, reach: BTreeMap<String, super::backup::Reach>) -> bool {
        self.backup_reach.lock().is_ok_and(|mut slot| {
            let changed = *slot != reach;
            *slot = reach;
            changed
        })
    }

    /// The links of the backup relays we announce: secrets, for our
    /// presence only. Empty outside a join.
    pub(super) fn backups_said(&self) -> Vec<String> {
        self.backups_said.lock().map(|said| said.clone()).unwrap_or_default()
    }

    /// Whether it changed.
    pub(super) fn set_backups_said(&self, links: Vec<String>) -> bool {
        self.backups_said.lock().is_ok_and(|mut slot| {
            let changed = *slot != links;
            *slot = links;
            changed
        })
    }

    /// Where the call is, as we follow it: the host's endpoint id, `None`
    /// for the relay. `None` too while the switch is off, so turning it off
    /// puts our media back in the automatic order at once.
    pub fn call_host(&self) -> Option<String> {
        self.followed_move().and_then(|on| on.to)
    }

    /// The choice we follow, while the switch is on.
    pub(crate) fn followed_move(&self) -> Option<super::moves::CallOn> {
        if !self.move_calls() {
            return None;
        }
        self.call_on.lock().ok().and_then(|on| on.clone())
    }

    /// Takes in a choice someone said; true when it is now the one we follow.
    pub(crate) fn hear_move(&self, heard: super::moves::CallOn) -> bool {
        self.call_on.lock().is_ok_and(|mut on| super::moves::hear(&mut on, heard))
    }

    /// Moves the call to `to` (`None` is the relay), as `me`, winning over
    /// whatever we follow now.
    pub fn move_call(&self, to: Option<String>, me: &str) {
        if let Ok(mut on) = self.call_on.lock() {
            let mine = super::moves::choose(on.as_ref(), to, me);
            tracing::info!("moving the call to {}", super::moves::describe(mine.to.as_deref()));
            *on = Some(mine);
        }
    }

    /// Forgets where the last call was, so a new one starts in the automatic
    /// order rather than repeating an old room's choice.
    pub(super) fn forget_moves(&self) {
        if let Ok(mut on) = self.call_on.lock() {
            *on = None;
        }
    }

    /// Whether they say they host the room.
    pub fn hosts_room(&self) -> bool {
        self.hosts_room.load(Ordering::Relaxed)
    }

    pub(super) fn set_hosts_room(&self, on: bool) {
        self.hosts_room.store(on, Ordering::Relaxed);
    }

    /// Their report on their link, or ours on our own entry.
    pub fn link(&self) -> Option<Link> {
        self.link.lock().ok().and_then(|link| link.clone())
    }

    /// Records a report. Takes one already cleaned, as names do.
    pub fn set_link(&self, link: Option<Link>) {
        if let Ok(mut slot) = self.link.lock() {
            *slot = link;
        }
    }

    /// What they get from each other peer, or what we get on our own entry.
    pub fn seen(&self) -> BTreeMap<String, Seen> {
        self.seen.lock().map(|seen| seen.clone()).unwrap_or_default()
    }

    pub fn set_seen(&self, seen: BTreeMap<String, Seen>) {
        if let Ok(mut slot) = self.seen.lock() {
            *slot = seen;
        }
    }

    /// Notes their report as it stands, as one point of their history.
    pub(super) fn push_report(&self) {
        let link = self.link();
        if let Ok(mut reports) = self.reports.lock() {
            reports.push(link);
        }
    }

    /// Their reports, oldest first, a gap where there was none.
    pub fn reports(&self) -> Vec<Option<Link>> {
        self.reports.lock().map(|reports| reports.points()).unwrap_or_default()
    }

    /// Forgets our report and its history, for when a call ends.
    pub(super) fn clear_report(&self) {
        self.set_link(None);
        self.set_seen(BTreeMap::new());
        if let Ok(mut reports) = self.reports.lock() {
            reports.clear();
        }
    }

    /// One of their audio frames was decoded.
    pub(super) fn audio_frame(&self) {
        self.audio_frames.fetch_add(1, Ordering::Relaxed);
    }

    /// Audio frames decoded since the last call.
    pub(super) fn take_audio_frames(&self) -> u32 {
        self.audio_frames.swap(0, Ordering::Relaxed)
    }

    /// A hearable gap opened in their audio.
    pub(super) fn audio_gap(&self) {
        self.audio_gaps.fetch_add(1, Ordering::Relaxed);
    }

    /// Their playback ran dry.
    pub(super) fn audio_ran_dry(&self) {
        self.audio_dry.fetch_add(1, Ordering::Relaxed);
    }

    /// Audio gaps and dry spells so far.
    pub(super) fn audio_trouble(&self) -> (u32, u32) {
        (
            self.audio_gaps.load(Ordering::Relaxed),
            self.audio_dry.load(Ordering::Relaxed),
        )
    }

    /// How late their latest camera frame was against their earliest, in ms,
    /// or `None` before any arrived.
    pub(super) fn video_late_ms(&self) -> Option<u32> {
        match self.video_late_ms.load(Ordering::Relaxed) {
            UNKNOWN => None,
            ms => Some(ms),
        }
    }

    /// A player of their video was replaced as stalled: how many times now.
    pub(super) fn stalled(&self) -> u32 {
        self.stalls.fetch_add(1, Ordering::Relaxed) + 1
    }

    /// How many times a player of their video was replaced as stalled.
    pub(super) fn stalls(&self) -> u32 {
        self.stalls.load(Ordering::Relaxed)
    }

    /// Their audio's latest sync numbers, for the stats file.
    pub(super) fn audio_sync(&self) -> Option<SyncSnapshot> {
        self.audio_sync.lock().ok().and_then(|sync| *sync)
    }

    /// Records their audio's sync numbers.
    pub(super) fn set_audio_sync(&self, sync: SyncSnapshot) {
        if let Ok(mut slot) = self.audio_sync.lock() {
            *slot = Some(sync);
        }
    }

    /// Records whether they are talking. For our own tile, from the
    /// microphone meter; a remote peer's comes from their decoded audio.
    pub fn set_talking(&self, on: bool) {
        self.talking.store(on, Ordering::Relaxed);
    }

    /// The flag the audio side raises while they talk.
    pub(super) fn talking_flag(&self) -> Arc<AtomicBool> {
        self.talking.clone()
    }

    fn set_video_fps(&self, fps: f32) {
        self.fps_tenths
            .store((fps * 10.0).round().max(0.0) as u32, Ordering::Relaxed);
    }
}

/// Most frames a second's list holds before it stops growing. Far above any
/// frame rate, so it never trims a real second; it bounds a list nobody
/// drains (a screen share's meter is no one's entry).
const PER_SECOND: usize = 512;

fn push_bounded(list: &std::sync::Mutex<Vec<u32>>, value: u32) {
    if let Ok(mut list) = list.lock() {
        if list.len() < PER_SECOND {
            list.push(value);
        }
    }
}

/// The value at quantile `q` of a sorted list.
fn percentile(sorted: &[u32], q: f64) -> Option<u32> {
    (!sorted.is_empty()).then(|| sorted[((sorted.len() - 1) as f64 * q).round() as usize])
}

/// Counts decoded frames and publishes the rate once a second.
///
/// **Counted where frames arrive, timed somewhere else.** Publishing the rate
/// from inside a decode loop would update it only when a frame arrives, so a
/// stalled stream would leave its last healthy number on screen for as long as
/// it was stalled -- showing 30 fps through the freeze it is meant to reveal. A
/// ticker reading a counter reports the truth, which during a stall is zero.
///
/// Must be made inside the tokio runtime; it spawns the ticker, and stops it
/// when dropped.
pub(super) struct FpsMeter {
    counted: Arc<AtomicU32>,
    ticker: tokio::task::JoinHandle<()>,
}

/// How often a meter publishes. Faster than the log on purpose: the log is for
/// comparing runs afterwards, this is for watching a link misbehave.
const FPS_WINDOW: Duration = Duration::from_secs(1);

impl FpsMeter {
    pub(super) fn new(stats: Arc<PeerStats>) -> Self {
        let counted = Arc::new(AtomicU32::new(0));
        let ticker = tokio::spawn({
            let counted = counted.clone();
            async move {
                let mut ticker = tokio::time::interval(FPS_WINDOW);
                ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
                loop {
                    ticker.tick().await;
                    let frames = counted.swap(0, Ordering::Relaxed);
                    stats.set_video_fps(frames as f32 / FPS_WINDOW.as_secs_f32());
                }
            }
        });
        Self { counted, ticker }
    }

    /// One frame arrived.
    pub(super) fn frame(&self) {
        self.counted.fetch_add(1, Ordering::Relaxed);
    }
}

impl Drop for FpsMeter {
    fn drop(&mut self) {
        self.ticker.abort();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_aec_line_leaves_out_a_reference_nobody_counted() {
        let mut stats = moq_audio::aec::Stats::default();
        stats.echo_return_loss_enhancement = Some(12.34);
        stats.echo_return_loss = Some(-20.0);
        stats.delay = Some(Duration::from_millis(12));
        assert_eq!(
            AecStats::new(&stats, None).to_string(),
            "erle 12.3 dB, erl -20.0 dB, delay 12 ms"
        );
        assert_eq!(
            AecStats::new(&stats, Some((100, 0.01))).to_string(),
            "erle 12.3 dB, erl -20.0 dB, delay 12 ms, speaker reference 100 frames/s at rms 0.0100"
        );
        assert_eq!(
            AecStats::new(&moq_audio::aec::Stats::default(), None).to_string(),
            "erle ?, erl ?, delay ? ms"
        );
    }

    #[test]
    fn a_path_is_whichever_counters_moved() {
        let at = |direct, relay| Counts { direct, relay };
        assert_eq!(classify(&at(0, 0), &at(0, 0)), Path::Unknown);
        assert_eq!(classify(&at(500, 300), &at(500, 300)), Path::Unknown);
        assert_eq!(classify(&at(0, 0), &at(1200, 0)), Path::Direct);
        assert_eq!(classify(&at(0, 0), &at(0, 1200)), Path::Relayed);
        // Hole punching succeeds mid-second: both moved.
        assert_eq!(classify(&at(0, 5000), &at(8000, 6500)), Path::Mixed);
        // ...and the second after, only direct does.
        assert_eq!(classify(&at(8000, 6500), &at(90000, 6500)), Path::Direct);
        // The relay keepalive beside a direct call is not a path.
        assert_eq!(classify(&at(90000, 6500), &at(180000, 6560)), Path::Direct);
        // Nor is a probe beside a relayed one.
        assert_eq!(classify(&at(0, 6500), &at(60, 96500)), Path::Relayed);
    }

    #[test]
    fn a_path_survives_its_atomic() {
        let metrics = Metrics::default();
        assert_eq!(metrics.path(), Path::Unknown);
        for path in [Path::Direct, Path::Relayed, Path::Mixed, Path::Unknown] {
            metrics.set_path(path);
            assert_eq!(metrics.path(), path);
        }
        metrics.set_path(Path::Relayed);
        metrics.clear();
        assert_eq!(metrics.path(), Path::Unknown);
    }

    #[test]
    fn a_replaced_share_cannot_touch_the_next() {
        let local = PeerStats::default();
        local.begin_share(1);
        local.begin_share(2);
        local.set_own_sharing(2, true);
        // The old share finishing late, after the new one said `sharing`.
        local.set_own_sharing(1, false);
        local.set_own_share_problem(1, "old".into());
        assert!(local.sharing());
        assert_eq!(local.share_problem(), None);
    }

    #[test]
    fn a_leave_ends_every_turn() {
        let local = PeerStats::default();
        local.begin_share(3);
        local.set_own_share_problem(3, "Screen recording is off".into());
        local.begin_share(0);
        assert_eq!(local.share_problem(), None);
        assert!(!local.sharing());
        local.set_own_sharing(3, true);
        local.set_own_sharing(0, true);
        assert!(!local.sharing(), "turn 0 is nobody's");
    }

    #[test]
    fn a_frame_maps_through_the_senders_clock() {
        // Camera time 5 s was wall time 1000 s; a frame stamped 5.1 s,
        // arriving at wall 1000.25 s, took 150 ms.
        let clock = Clock {
            wall_us: 1_000_000_000,
            media_us: 5_000_000,
        };
        assert_eq!(clock.delay_ms(5_100_000, 1_000_250_000), Some(150));
    }

    #[test]
    fn disagreeing_clocks_give_no_number_rather_than_a_wrong_one() {
        let clock = Clock {
            wall_us: 1_000_000_000,
            media_us: 0,
        };
        assert_eq!(clock.delay_ms(2_000_000, 1_000_000_000), None);
    }

    #[test]
    fn no_clock_no_delays() {
        let stats = PeerStats::default();
        stats.frame_arrived(123);
        assert!(stats.take_delays().is_empty());
    }

    #[test]
    fn camera_and_mic_are_on_until_told_otherwise() {
        let stats = PeerStats::default();
        assert!(stats.camera_on() && stats.mic_on());
        stats.set_camera(false);
        assert!(!stats.camera_on() && stats.mic_on());
    }

    #[test]
    fn a_new_peer_has_no_rate_yet() {
        assert_eq!(PeerStats::default().video_fps(), None);
    }

    #[test]
    fn a_stalled_peer_reads_zero_not_unknown() {
        let stats = PeerStats::default();
        stats.set_video_fps(0.0);
        assert_eq!(stats.video_fps(), Some(0.0));
    }

    fn kinds(stats: &PeerStats) -> Vec<(String, Ask)> {
        stats.requests().into_iter().map(|r| (r.to, r.kind)).collect()
    }

    #[test]
    fn asking_again_replaces_the_same_request_with_a_new_nonce() {
        let stats = PeerStats::default();
        stats.ask("a", Ask::Mute);
        stats.ask("a", Ask::Invite);
        let first = stats.requests()[0].nonce;
        std::thread::sleep(Duration::from_millis(2));
        stats.ask("a", Ask::Mute);
        let requests = stats.requests();
        assert_eq!(requests.len(), 2);
        let mute = requests.iter().find(|r| r.kind == Ask::Mute).unwrap();
        assert_ne!(mute.nonce, first);
    }

    #[test]
    fn settling_drops_only_what_was_done() {
        let stats = PeerStats::default();
        stats.set_room(Some("Kitchen".into()));
        for to in ["a", "b"] {
            stats.ask(to, Ask::Invite);
            stats.ask(to, Ask::Mute);
        }
        // `a` is still elsewhere with the mic on: nothing settles.
        stats.settle("a", &None, true);
        assert_eq!(stats.requests().len(), 4);
        // `a` joins us: the invite goes, the mute stays.
        stats.settle("a", &Some("Kitchen".into()), true);
        // `b` turns the mic off: the mute goes, the invite stays.
        stats.settle("b", &None, false);
        assert_eq!(
            kinds(&stats),
            vec![("a".into(), Ask::Mute), ("b".into(), Ask::Invite)]
        );
    }

    #[test]
    fn asks_expire() {
        let stats = PeerStats::default();
        stats.ask("a", Ask::Invite);
        stats.expire_asks(Duration::from_secs(30));
        assert_eq!(stats.requests().len(), 1);
        stats.expire_asks(Duration::ZERO);
        assert!(stats.requests().is_empty());
    }

    #[test]
    fn changing_room_withdraws_invites_but_not_mutes() {
        let stats = PeerStats::default();
        stats.ask("a", Ask::Invite);
        stats.ask("a", Ask::Mute);
        stats.set_room(None);
        assert_eq!(stats.requests().len(), 2, "the same room keeps both");
        stats.set_room(Some("Kitchen".into()));
        assert_eq!(kinds(&stats), vec![("a".into(), Ask::Mute)]);
    }

    #[test]
    fn invites_are_per_inviter_and_clear_at_teardown() {
        let stats = PeerStats::default();
        stats.set_invite("a", Some("Kitchen".into()));
        stats.set_invite("b", None);
        stats.drop_invite("a");
        assert_eq!(stats.invites().into_iter().collect::<Vec<_>>(), vec![("b".into(), None)]);
        stats.set_muted_by(Some("b".into()));
        stats.ask("b", Ask::Mute);
        stats.clear_asks();
        assert!(stats.invites().is_empty() && stats.requests().is_empty());
        assert_eq!(stats.muted_by(), None);
    }

    #[test]
    fn lateness_is_relative_and_restarts_on_a_jump() {
        // A constant offset between unrelated clocks reads as on time.
        let mut late = Lateness::default();
        for i in 0..100u64 {
            assert_eq!(late.observe(i * 20_000, 5_000_000_000 + i * 20_000), 0);
        }
        // Media running 1 % slow against the wall: 10 ms late per second.
        let mut late = Lateness::default();
        let mut last = 0;
        for i in 0..=50u64 {
            last = late.observe(i * 99_000, 7_000_000 + i * 100_000);
        }
        assert_eq!(last, 50, "5 s at 1 %");
        // Their timeline restarts 3 s on: that is the new earliest.
        assert_eq!(late.observe(0, 7_000_000 + 5_100_000 + 3_000_000), 0);
        assert_eq!(late.observe(100_000, 7_000_000 + 8_100_000 + 140_000), 40);
    }

    #[test]
    fn video_lateness_needs_no_clock() {
        let stats = PeerStats::default();
        assert_eq!(stats.video_late_ms(), None);
        stats.frame_arrived(123);
        assert_eq!(stats.video_late_ms(), Some(0));
        assert!(stats.take_delays().is_empty(), "still no delay without a clock");
    }

    #[test]
    fn a_sent_rate_needs_a_stream_and_a_whole_second() {
        let metrics = Metrics::default();
        let second = Duration::from_secs(1);
        // No camera encoder: bytes are no rate, and no cap is none.
        metrics.camera_sent(10_000);
        metrics.tick_sent(second);
        assert_eq!((metrics.camera_cap_kbps(), metrics.camera_sent_kbps()), (None, None));

        // The encoder opens mid-second: that second is partial, so unreported.
        metrics.set_camera_cap_kbps(2500);
        metrics.camera_sent(50_000);
        metrics.tick_sent(second);
        assert_eq!(metrics.camera_cap_kbps(), Some(2500));
        assert_eq!(metrics.camera_sent_kbps(), None);

        // A whole second of 250 kB is 2000 kbps.
        metrics.camera_sent(200_000);
        metrics.camera_sent(50_000);
        metrics.tick_sent(second);
        assert_eq!(metrics.camera_sent_kbps(), Some(2000));

        // A stalled encoder reads zero, not its last rate.
        metrics.tick_sent(second);
        assert_eq!(metrics.camera_sent_kbps(), Some(0));

        // The share is its own stream.
        assert_eq!(metrics.share_sent_kbps(), None);

        // Every tick since the cap was set is a second of history.
        let minute = metrics.last_minute();
        assert_eq!(minute.len(), 3);
        assert_eq!(minute.iter().map(|s| s.camera_sent).collect::<Vec<_>>(), vec![None, Some(2000), Some(0)]);

        metrics.clear();
        assert_eq!((metrics.camera_cap_kbps(), metrics.camera_sent_kbps()), (None, None));
        assert!(metrics.last_minute().is_empty());
    }

    #[test]
    fn a_new_cap_on_a_running_share_keeps_its_rate() {
        let metrics = Metrics::default();
        let second = Duration::from_secs(1);
        metrics.set_share_cap_kbps(2500);
        metrics.tick_sent(second);
        metrics.share_sent(125_000);
        metrics.tick_sent(second);
        assert_eq!(metrics.share_sent_kbps(), Some(1000));
        // Sharp, mid-share: the stream did not restart.
        metrics.set_share_cap_kbps(6000);
        assert_eq!((metrics.share_cap_kbps(), metrics.share_sent_kbps()), (Some(6000), Some(1000)));
        metrics.set_share_cap_kbps(0);
        assert_eq!((metrics.share_cap_kbps(), metrics.share_sent_kbps()), (None, None));
    }

    #[test]
    fn a_starved_slice_is_zero_not_unknown() {
        use super::super::adapt::Stream;
        let metrics = Metrics::default();
        assert_eq!(metrics.camera_slice_kbps(), None);
        metrics.set_slice_kbps(Stream::Camera, Some(0));
        assert_eq!(metrics.camera_slice_kbps(), Some(0));
        metrics.set_slice_kbps(Stream::Camera, None);
        assert_eq!(metrics.camera_slice_kbps(), None);

        // The share's figures mean nothing outside a share, whatever a loop
        // stopping late wrote.
        metrics.set_slice_kbps(Stream::Share, Some(900));
        metrics.set_target_kbps(Stream::Share, 900);
        assert_eq!((metrics.share_slice_kbps(), metrics.share_target_kbps()), (None, None));
        metrics.set_share_cap_kbps(2500);
        assert_eq!((metrics.share_slice_kbps(), metrics.share_target_kbps()), (Some(900), Some(900)));

        metrics.set_slice_kbps(Stream::Camera, Some(300));
        metrics.clear();
        assert_eq!(metrics.camera_slice_kbps(), None);
        metrics.set_share_cap_kbps(2500);
        assert_eq!((metrics.share_slice_kbps(), metrics.share_target_kbps()), (None, None));
    }

    #[test]
    fn delays_drain_every_second_and_never_grow_without_bound() {
        let stats = PeerStats::default();
        stats.set_clock(Clock { wall_us: wall_us(), media_us: 0 });
        for _ in 0..PER_SECOND + 100 {
            stats.frame_arrived(0);
        }
        assert_eq!(stats.delays.lock().unwrap().len(), PER_SECOND);
        stats.roll();
        assert!(stats.delays.lock().unwrap().is_empty());
        assert!(stats.delay_percentiles().0.is_some());
        assert_eq!(stats.late_median(), Some(0));
        // A second with no frames has no figures.
        stats.roll();
        assert_eq!(stats.delay_percentiles(), (None, None));
        assert_eq!(stats.late_median(), None);
    }

    #[test]
    fn the_frame_rate_sent_is_counted_like_the_bytes() {
        let metrics = Metrics::default();
        let second = Duration::from_secs(1);
        assert_eq!(metrics.camera_fps(), None);
        metrics.set_camera_cap_kbps(2500);
        metrics.tick_sent(second);
        for _ in 0..30 {
            metrics.camera_frames(1);
        }
        metrics.tick_sent(second);
        assert_eq!(metrics.camera_fps(), Some(30));
        metrics.clear();
        assert_eq!(metrics.camera_fps(), None);
    }

    #[test]
    fn a_stream_state_needs_its_stream() {
        use super::super::adapt::{State, Stream};
        let metrics = Metrics::default();
        metrics.set_stream_state(Stream::Camera, State::Held);
        assert_eq!(metrics.camera_state(), None, "no encoder, no state");
        metrics.set_camera_cap_kbps(2500);
        assert_eq!(metrics.camera_state(), Some(StreamState::Held));
        assert_eq!(metrics.share_state(), None);
    }

    #[test]
    fn a_rate_keeps_its_tenths() {
        let stats = PeerStats::default();
        stats.set_video_fps(23.84);
        assert_eq!(stats.video_fps(), Some(23.8));
    }
}
