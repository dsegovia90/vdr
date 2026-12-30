//! The microphone as the interface sees it: mute, a chosen input, a level, and
//! whether anyone else is talking.
//!
//! The interface only ever states an intent here ([`Want`]): muted or not,
//! the device kept open or not, which input. The call's microphone owner
//! (`net::microphone`) follows it on a thread of its own, since opening a
//! device waits for its first buffer, and reports back what it has (the
//! publication, a failure), which the interface polls with the level. So
//! a click never waits on a device, and a peer's mute request can be
//! honoured from any task.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::sync::Mutex;
use std::time::{Duration, SystemTime};

use moq_audio::{encode, playback};

use super::voice::Speech;
use crate::net::runtime::runtime;
use crate::transcribe::feed::{Feed, Tap};

/// Loudness, as RMS on a linear scale, above which a frame counts as speech.
///
/// Speech at ordinary levels sits an order of magnitude above this; a quiet room
/// arriving from a sender that runs noise suppression sits well below it. The
/// gap between the two is wide, which is why a plain threshold is enough and no
/// calibration is offered.
///
/// It is a floor under the voice detector, not the whole test: a stretch
/// must hold a voice, and it or one just before it must be this loud
/// ([`Floor`]). The detector does not care how
/// loud a voice is, so without the floor a television in the sender's next
/// room, or what their echo canceller leaves of our own voice, could light
/// their dot (inferred, not heard). Keeping the old bar also means the change
/// to voice detection only ever turns the dot off where it used to light, never
/// on where it used to stay dark. Our own tile follows the same rule.
const TALKING: f32 = 0.02;

/// How many frames the indicator stays on after the last one above threshold.
///
/// Frames are 20 ms, so this is 300 ms. It exists because speech is not
/// continuous: the gaps between words and either side of a plosive fall below
/// any threshold, and an indicator that followed them exactly would flicker
/// through every sentence.
const HOLD: u32 = 15;

/// What the microphone is doing.
///
/// Ours rather than `moq_audio`'s, because the interface needs states the
/// crate does not have -- there is no publication at all between calls, nor
/// while muted -- and because muted is a thing the user did, not a thing the
/// device is.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MicStatus {
    /// No call, so nothing is published.
    #[default]
    Idle,
    /// Muted. The device is closed, so the hardware light goes out; or,
    /// with "Keep the microphone open while muted" on, it stays open and
    /// nothing it hears is published, measured or tapped.
    Muted,
    /// Published and waiting for someone to listen. Never reached while the
    /// owner publishes continuously, as it does; kept for the crate's
    /// on-demand state.
    Waiting,
    /// Opening the device.
    Starting,
    /// Capturing and publishing.
    Live,
    /// The input could not be opened, or failed. Tried again at the next
    /// unmute, choice of input, or turning "keep open" on.
    Failed,
}

impl MicStatus {
    /// Whether this should read as a problem rather than as progress.
    pub fn is_error(self) -> bool {
        self == Self::Failed
    }
}

impl std::fmt::Display for MicStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Idle => write!(f, "Microphone idle"),
            Self::Muted => write!(f, "Muted"),
            Self::Waiting => write!(f, "Microphone ready"),
            Self::Starting => write!(f, "Opening the microphone..."),
            Self::Live => write!(f, "Microphone live"),
            Self::Failed => write!(f, "Microphone unavailable"),
        }
    }
}

/// What the user has asked of the microphone. Outlives every call: muting
/// while idle has to still be true when the next call starts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Want {
    pub enabled: bool,
    /// Muting keeps the device open, publishing nothing, instead of closing it.
    pub keep_open: bool,
    /// The input, by the id `devices` reports; `None` is the system default.
    pub device: Option<String>,
    /// Bumped at every unmute. A publication made before the latest one
    /// outlived a mute its owner never saw (a mute and unmute faster than it
    /// looked), so it is replaced: what was said in between was muted.
    pub unmutes: u64,
    /// Bumped by everything worth trying a failed device again for: an
    /// unmute, a choice of input, "keep open" turned on.
    pub retries: u64,
}

impl Default for Want {
    fn default() -> Self {
        Self {
            // Unmuted, like every other calling app. A call that starts silent
            // and says so only in a control the user has not looked at yet is a
            // call that starts with "you're on mute".
            enabled: true,
            keep_open: false,
            device: None,
            unmutes: 0,
            retries: 0,
        }
    }
}

/// What the call's microphone owner has, as the interface reads it.
#[derive(Default)]
struct Live {
    /// Which owner wrote this. One whose call has ended may still be
    /// closing when the next call's starts, and must not write over it.
    owner: u64,
    /// A call's owner is running.
    in_call: bool,
    /// The publication while one exists: unmuted, the device open.
    publication: Option<encode::Publication>,
    /// The device would not open, or failed, and has not been tried since.
    failed: bool,
}

/// Each owner's number, for [`Live::owner`]. Zero is nobody.
static OWNERS: AtomicU64 = AtomicU64::new(1);

/// Where the call is heard: the chosen output, and the engine playing into it
/// while a call is up. Separate for the reason [`Mic`] is.
#[derive(Default)]
struct Output {
    /// `None` is the system default.
    device: Option<String>,
    engine: Option<playback::Engine>,
}

/// How loud everyone outside our subroom is played, as the user set it.
///
/// A listener setting: it never crosses the wire, and it applies to every
/// out-of-room peer at once.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Crosstalk {
    /// `0.0..=1.0`. At `1.0` a subroom is only a label.
    pub volume: f32,
    /// Silent, whatever `volume` says; unmuting returns to it.
    pub muted: bool,
}

impl Default for Crosstalk {
    fn default() -> Self {
        Self {
            // A guess: quiet enough to talk over, loud enough to follow what
            // the main room is doing.
            volume: 0.2,
            muted: false,
        }
    }
}

/// The shared handle: one per process, held by the interface and by the call.
#[derive(Default)]
pub struct Controls {
    /// What the user asked for; the microphone's owner follows it.
    want: tokio::sync::watch::Sender<Want>,
    /// What the owner has.
    live: Mutex<Live>,
    output: Mutex<Output>,
    crosstalk: Mutex<Crosstalk>,
    /// How loud each person is played, as we set it, keyed by endpoint id;
    /// someone absent is at 1. A listener setting, like `crosstalk`.
    voices: Mutex<BTreeMap<String, f32>>,
    /// Whether we are talking, heard on what we send. Outlives each call's
    /// publication, like the rest of this.
    own: Arc<OwnVoice>,
}

impl PartialEq for Controls {
    /// Identity, never contents.
    ///
    /// Dioxus wants this so it can skip re-rendering a component whose props
    /// have not changed. Comparing contents would be both wrong and useless
    /// here: there is exactly one of these per process, so the answer is always
    /// "the same one", while its contents change fifty times a second without
    /// the prop having changed at all. What is drawn from those contents is
    /// sampled into a signal instead.
    fn eq(&self, other: &Self) -> bool {
        std::ptr::eq(self, other)
    }
}

impl Controls {
    /// Whether the microphone is on: the last [`set_enabled`](Self::set_enabled),
    /// whoever called it -- our own button, or a peer's mute request.
    pub fn enabled(&self) -> bool {
        self.want.borrow().enabled
    }

    /// Mute or unmute.
    ///
    /// Muting closes the device rather than publishing silence: the call's
    /// microphone owner drops the publication, whose track ends and whose
    /// rendition leaves the catalog, and then the capture, so the
    /// microphone light goes out and a Bluetooth headset can go back to
    /// its music sound. An unmute opens the device again and publishes a
    /// new track, which viewers follow through the catalog.
    ///
    /// **Unless the device is kept open** ([`set_keep_open`](Self::set_keep_open)),
    /// for a Bluetooth headset that changes between call and music sound
    /// each time its microphone opens or closes. Then muting mutes the
    /// publication in place, one track across the mute: the device stays
    /// open, and nothing it hears reaches the wire, the level, our dot or the
    /// transcript. The light stays on; that is the cost the person chose.
    ///
    /// Never waits: the owner acts on it on its own thread.
    pub fn set_enabled(&self, enabled: bool) {
        // The taps' own guard, at once, whatever the owner has done yet.
        self.own.muted.store(!enabled, Ordering::Relaxed);
        self.want.send_if_modified(|want| {
            if want.enabled == enabled {
                return false;
            }
            want.enabled = enabled;
            if enabled {
                want.unmutes += 1;
                want.retries += 1;
            }
            true
        });
    }

    /// Whether muting keeps the device open (the Profile tab's switch).
    pub fn keeps_open(&self) -> bool {
        self.want.borrow().keep_open
    }

    /// Keep the device open while muted, or close it on mute as before.
    ///
    /// Takes effect at once, mid-call and muted included: turned on while
    /// muted, the device opens and publishes nothing; turned off while
    /// muted, it closes.
    pub fn set_keep_open(&self, keep_open: bool) {
        self.want.send_if_modified(|want| {
            if want.keep_open == keep_open {
                return false;
            }
            want.keep_open = keep_open;
            if keep_open {
                want.retries += 1;
            }
            true
        });
    }

    /// Choose an input by the id [`devices`](super::devices) reports, or `None`
    /// for the system default.
    ///
    /// **Live during a call**: the owner closes the old device (the echo
    /// canceller takes one live microphone at a time) and opens the new one,
    /// which is a new track; the peer's player follows it through the
    /// catalog, so they hear a new microphone, not a new participant.
    pub fn set_device(&self, device: Option<String>) {
        self.want.send_if_modified(|want| {
            if want.device == device {
                return false;
            }
            want.device = device;
            want.retries += 1;
            true
        });
    }

    /// What the user has asked for, followed by the call's microphone owner.
    pub(crate) fn want(&self) -> tokio::sync::watch::Receiver<Want> {
        self.want.subscribe()
    }

    /// Post-processing loudness of the most recent buffer, `0.0..=1.0`.
    ///
    /// Measured after echo cancellation and noise suppression, so it is what the
    /// peer will actually hear rather than what the room is doing. Zero while
    /// the input is closed and between calls, and always while muted, even
    /// with the device kept open: the meter must not say a muted microphone
    /// hears anything. Kept open, the publication is muted in place, and
    /// moq-audio keeps measuring its level while muted (read in 0.22.11's
    /// `encode/capture.rs`, `Publication::level`), so both the switch and the
    /// publication's own mute are checked here.
    pub fn level(&self) -> f32 {
        if !self.enabled() {
            return 0.0;
        }
        self.live
            .lock()
            .ok()
            .and_then(|live| live.publication.as_ref().filter(|p| !p.muted()).map(|p| p.level().rms()))
            .unwrap_or(0.0)
    }

    /// Whether we have talked since the last time this was asked: a voice in
    /// what we send, loud enough, by the same rule as a peer's dot. Asking
    /// clears it, so a word shorter than the asker's interval still counts
    /// once. False while the input is closed, which includes muted.
    pub(crate) fn talked(&self) -> bool {
        self.own.heard.swap(false, Ordering::Relaxed)
    }

    /// Our talking dot and transcript: fed from a consumer of the capture
    /// of its own, beside the encoder's, so it hears the samples the
    /// encoder is given (after echo cancellation, noise suppression and
    /// gain, which run in the capture itself).
    pub(crate) fn voice_tap(&self) -> VoiceTap {
        VoiceTap(self.own.clone())
    }

    /// What the transcriber shares with every tap: our microphone's here,
    /// and each peer's in `net::audio`.
    pub(crate) fn transcript_feed(&self) -> Arc<Feed> {
        self.own.feed.clone()
    }

    /// What the microphone is doing.
    pub fn status(&self) -> MicStatus {
        let enabled = self.enabled();
        let Ok(live) = self.live.lock() else {
            return MicStatus::Idle;
        };
        status(enabled, &live)
    }

    /// A call's microphone owner starts: from now until [`end_call`] or
    /// [`detach`], the status is the owner's. Returns its number, which
    /// every report from it carries.
    ///
    /// [`end_call`]: Self::end_call
    /// [`detach`]: Self::detach
    pub(crate) fn begin_call(&self) -> u64 {
        let owner = OWNERS.fetch_add(1, Ordering::Relaxed);
        if let Ok(mut live) = self.live.lock() {
            *live = Live { owner, in_call: true, ..Live::default() };
        }
        owner
    }

    /// The owner's publication now, or none (muted, closed, failed).
    pub(crate) fn set_publication(&self, owner: u64, publication: Option<encode::Publication>) {
        self.report(owner, |live| live.publication = publication);
    }

    /// Whether the owner's device failed and has not been tried since.
    pub(crate) fn set_failed(&self, owner: u64, failed: bool) {
        self.report(owner, |live| live.failed = failed);
    }

    /// The owner is done: nothing open, nothing published.
    pub(crate) fn end_call(&self, owner: u64) {
        self.report(owner, |live| *live = Live::default());
    }

    /// Applies an owner's report if it is still the current one.
    fn report(&self, owner: u64, change: impl FnOnce(&mut Live)) {
        if let Ok(mut live) = self.live.lock() {
            if live.in_call && live.owner == owner {
                change(&mut live);
            }
        }
    }

    /// Choose an output by the id [`devices`](super::devices) reports, or
    /// `None` for the system default.
    ///
    /// **Live during a call.** The engine moves to the new device and keeps
    /// every peer's sink, so nobody is reconnected; the echo canceller's
    /// reference follows the engine, not the device.
    pub fn set_output(&self, device: Option<String>) {
        let Ok(mut output) = self.output.lock() else { return };
        if output.device == device {
            return;
        }
        output.device = device.clone();
        let Some(engine) = output.engine.clone() else { return };
        let Some(runtime) = runtime() else { return };
        runtime.spawn(switch_output(engine, device));
    }

    /// The output a new call should open: the user's choice, or `None` for the
    /// system default.
    pub(crate) fn output(&self) -> Option<String> {
        self.output.lock().ok().and_then(|output| output.device.clone())
    }

    /// Hand over the engine a new call just opened, so a choice made during
    /// the call can move it.
    pub(crate) fn attach_output(&self, engine: Option<&playback::Engine>) {
        if let Ok(mut output) = self.output.lock() {
            output.engine = engine.cloned();
        }
    }

    /// The volume a peer outside our subroom plays at: `0.0` while muted.
    ///
    /// Read by every peer's audio task on every frame, so a change here is
    /// heard within one frame.
    pub fn crosstalk_volume(&self) -> f32 {
        let crosstalk = self.crosstalk();
        if crosstalk.muted { 0.0 } else { crosstalk.volume }
    }

    /// The out-of-room volume and mute, for the menu to show.
    pub fn crosstalk(&self) -> Crosstalk {
        self.crosstalk.lock().map(|c| *c).unwrap_or_default()
    }

    /// Sets the out-of-room volume, clamped to `0.0..=1.0`. A non-finite value
    /// is ignored: it would otherwise reach every sink.
    pub fn set_crosstalk_volume(&self, volume: f32) {
        if !volume.is_finite() {
            return;
        }
        if let Ok(mut crosstalk) = self.crosstalk.lock() {
            crosstalk.volume = volume.clamp(0.0, 1.0);
        }
    }

    /// Mutes or unmutes everyone outside our subroom.
    pub fn set_crosstalk_muted(&self, muted: bool) {
        if let Ok(mut crosstalk) = self.crosstalk.lock() {
            crosstalk.muted = muted;
        }
    }

    /// How loud `who` is played, `0.0..=2.0`, as we set it for them; 1 for
    /// anyone we have not.
    ///
    /// Read by their audio task on every frame, like the crosstalk volume.
    pub fn peer_volume(&self, who: &str) -> f32 {
        self.voices.lock().ok().and_then(|voices| voices.get(who).copied()).unwrap_or(1.0)
    }

    /// Sets how loud `who` is played, clamped to `0.0..=2.0`. A non-finite
    /// value is ignored, as for the crosstalk volume.
    pub fn set_peer_volume(&self, who: &str, volume: f32) {
        if !volume.is_finite() {
            return;
        }
        let volume = super::boost::clamp(volume);
        if let Ok(mut voices) = self.voices.lock() {
            if volume == 1.0 {
                voices.remove(who);
            } else {
                voices.insert(who.to_string(), volume);
            }
        }
    }

    /// Forget the microphone's owner and the engine when their call ends.
    pub(crate) fn detach(&self) {
        if let Ok(mut live) = self.live.lock() {
            *live = Live::default();
        }
        if let Ok(mut output) = self.output.lock() {
            output.engine = None;
        }
    }
}

/// Moves a live engine to `device`.
///
/// **A failed switch falls back to the system default.** `moq_audio` leaves the
/// engine on no device at all when a switch fails, and a call that goes silent
/// because a headset was unplugged between the scan and the click is worse
/// than one that plays through the speakers.
async fn switch_output(engine: playback::Engine, device: Option<String>) {
    let mut config = playback::Config::default();
    config.device = device.clone();
    let Err(error) = engine.switch(config).await else {
        tracing::info!("[audio] output switched to {}", device.as_deref().unwrap_or("the system default"));
        return;
    };
    tracing::warn!("[audio] could not switch output to {device:?}: {error:#}");
    if device.is_none() {
        return;
    }
    if let Err(error) = engine.switch(playback::Config::default()).await {
        tracing::warn!("[audio] the system default output failed too, so peers are silent: {error:#}");
    } else {
        tracing::info!("[audio] fell back to the system default output");
    }
}

/// What the microphone is doing, from whether it is switched on and what the
/// call's owner has.
fn status(enabled: bool, live: &Live) -> MicStatus {
    if !live.in_call {
        return MicStatus::Idle;
    }
    // Muted is what it is, whether the device is closed or kept open, and
    // whatever a failure before the mute was: it is retried at the unmute.
    if !enabled {
        return MicStatus::Muted;
    }
    if live.failed {
        return MicStatus::Failed;
    }
    let Some(publication) = live.publication.as_ref() else {
        // Unmuted in a call with nothing published yet: the device is opening.
        return MicStatus::Starting;
    };
    match publication.state().status() {
        encode::Status::Waiting => MicStatus::Waiting,
        encode::Status::Starting => MicStatus::Starting,
        encode::Status::Live => MicStatus::Live,
        encode::Status::Failed(_) => MicStatus::Failed,
        // `Ended` or `Cancelled`: the owner is replacing it or the call is
        // ending, so the device is about to open again or close. Non-exhaustive
        // upstream, so this also catches whatever is added next.
        _ => MicStatus::Starting,
    }
}

/// Our own voice detector, run on the microphone's samples as a consumer of
/// the capture beside the encoder's.
///
/// **On the microphone's thread, which also delivers the capture and runs
/// the encoder, so nothing here may wait or allocate per buffer**: a tap
/// that falls more than the capture's short history behind loses audio.
/// The detector is built on the first buffer and only reset after that.
/// The lock is only ever taken from that one thread, and with `try_lock`,
/// so it never waits; the interface reads the atomic. Each detector frame
/// puts about 4 KB on that thread's stack (the crate's working arrays),
/// which a thread's default stack holds easily (inferred).
///
/// **The transcript's tap is here too**, for the same samples, under a lock
/// of its own taken the same way. It hears nothing while we are muted: a
/// mute closes the capture, or with the device kept open the owner reads
/// and drops every buffer before this, and calls [`silence`](SampleTap::silence)
/// as the mute begins. A buffer that arrives anyway while the switch says
/// muted is taken as silence, by the dot and the transcript alike.
struct OwnVoice {
    speech: Mutex<Option<Speech>>,
    /// Talking heard since the interface last asked. Set, never cleared,
    /// by a buffer; cleared by asking and by silence.
    heard: AtomicBool,
    /// The input closed since the last buffer, so the next one starts over.
    closed: AtomicBool,
    /// Whether the microphone is switched off, as last set.
    muted: AtomicBool,
    feed: Arc<Feed>,
    transcript: Mutex<Tap>,
}

impl Default for OwnVoice {
    fn default() -> Self {
        let feed = Arc::new(Feed::default());
        Self {
            speech: Mutex::default(),
            heard: AtomicBool::default(),
            closed: AtomicBool::default(),
            muted: AtomicBool::default(),
            transcript: Mutex::new(Tap::me(feed.clone())),
            feed,
        }
    }
}

/// Where our own captured samples go: the talking dot and the transcript.
pub(crate) trait SampleTap {
    fn samples(&self, samples: &[f32], rate: u32, channels: u32);
    fn silence(&self);
}

/// The handle the microphone's owner feeds [`OwnVoice`] through.
#[derive(Clone)]
pub(crate) struct VoiceTap(Arc<OwnVoice>);

impl SampleTap for VoiceTap {
    fn samples(&self, samples: &[f32], rate: u32, channels: u32) {
        self.0.samples(samples, rate, channels);
    }

    fn silence(&self) {
        self.0.silence();
    }
}

impl SampleTap for OwnVoice {
    fn samples(&self, samples: &[f32], rate: u32, channels: u32) {
        // Muted, nothing heard counts, whatever arrives: the owner not
        // passing it on is the guarantee, this is the second one.
        if self.muted.load(Ordering::Relaxed) {
            self.silence();
            return;
        }
        let Ok(mut speech) = self.speech.try_lock() else { return };
        let channels = channels as usize;
        let speech = match &mut *speech {
            Some(speech) if speech.fits(rate, channels) => {
                // Reopened after a mute or a change of input: the last word
                // heard before must not light the dot now.
                if self.closed.swap(false, Ordering::Relaxed) {
                    speech.restart();
                }
                speech
            }
            // The first buffer, or an input of another shape: the one
            // allocation, not repeated per buffer.
            slot => {
                self.closed.store(false, Ordering::Relaxed);
                slot.insert(Speech::new(rate, channels))
            }
        };
        if speech.hear(samples) {
            self.heard.store(true, Ordering::Relaxed);
        }
        if let Ok(mut transcript) = self.transcript.try_lock() {
            transcript.hear(samples, rate, channels, SystemTime::now());
        }
    }

    fn silence(&self) {
        self.heard.store(false, Ordering::Relaxed);
        self.closed.store(true, Ordering::Relaxed);
        if let Ok(mut transcript) = self.transcript.try_lock() {
            transcript.gap();
        }
    }
}

/// One peer's talking dot, which goes out however their audio task ends.
///
/// **A guard, because a peer's audio task does not get to finish.** A peer
/// leaving aborts the task reading their audio, so nothing written after its
/// loop ever runs -- a flag cleared on the way out stayed on whenever someone
/// left mid-word. Dropping this clears it whichever way the task ends.
pub(crate) struct Speaking {
    /// The flag their tile reads.
    own: Arc<AtomicBool>,
    on: bool,
}

impl Speaking {
    pub(crate) fn new(own: Arc<AtomicBool>) -> Self {
        Self { own, on: false }
    }

    /// Records what this peer's talking window concluded.
    pub(crate) fn set(&mut self, talking: bool) {
        if talking != self.on {
            self.on = talking;
            self.own.store(talking, Ordering::Relaxed);
        }
    }
}

impl Drop for Speaking {
    fn drop(&mut self) {
        self.set(false);
    }
}

/// Turns decoded audio into a stable answer to "is that person talking".
///
/// **Measured from the samples, not from the codec.** Opus can mark the frames
/// a sender withheld while silent, and reading that is free -- no decoding, no
/// threshold, and it works on senders that are not us. We used it, and it cost
/// more than it saved: getting the mark requires the *sender* to enable
/// discontinuous transmission, and doing that put an audible knock in the
/// stream roughly twice a second through every silence, as Opus refreshed the
/// decoder's comfort-noise model. A talking dot is not worth a sound.
///
/// It was also never quite right. The mark says what the sender withheld, which
/// is only the same thing as silence when the sender chose to withhold at all --
/// so a peer with that setting off read as talking for as long as they were
/// connected, and there was nothing a receiver could do about it. Loudness has
/// no such asymmetry: it is a property of the audio rather than of how the
/// other end was configured. So is voice, which is what a peer's dot asks
/// about now ([`VoiceActivity`](super::voice::VoiceActivity)): loudness alone
/// lit it for typing, a fan or a door.
#[derive(Debug)]
pub(crate) struct Talking {
    /// Frames left before the indicator goes out.
    hold: u32,
    /// What a frame above threshold resets `hold` to.
    full: u32,
}

impl Default for Talking {
    /// For decoded audio, one push per 20 ms frame: [`HOLD`] frames is 300 ms.
    fn default() -> Self {
        Self { hold: 0, full: HOLD }
    }
}

impl Talking {
    /// For a caller that pushes once every `every`, holding the same 300 ms
    /// as decoded audio does -- the microphone meter samples at its own pace,
    /// and 15 of *its* samples would hold the dot for a second.
    pub(crate) fn every(every: std::time::Duration) -> Self {
        let hold_ms = u128::from(HOLD) * 20;
        let full = (hold_ms / every.as_millis().max(1)).max(1) as u32;
        Self { hold: 0, full }
    }

    /// Adds a frame that held a voice or did not, judged loud enough by
    /// [`Floor`], and returns whether this reads as talking.
    pub(crate) fn hear(&mut self, talking: bool) -> bool {
        if talking {
            self.hold = self.full;
        } else {
            self.hold = self.hold.saturating_sub(1);
        }
        self.hold > 0
    }
}

/// Whether a frame of this loudness is loud enough to be someone talking.
fn loud_enough(rms: f32) -> bool {
    rms >= TALKING
}

/// How long after a loud stretch the floor still counts as met.
///
/// **The voice detector answers late and a short word fades fast.** Measured
/// on made-up words, the detector's answer turns to voice two to three 20 ms
/// frames after the word's first loud frame. A quick, soft "yeah" can be above
/// [`TALKING`] only in those first frames, so asking for voice and loudness
/// in the *same* frame never lit the dot for it, where loudness alone used to.
/// A hundred milliseconds covers that delay with some to spare.
///
/// A duration rather than a count of calls, because the two callers hear
/// different lengths: a peer's decoded audio in 20 ms frames, our microphone
/// in whatever buffers the device delivers.
const LOUD_WINDOW: Duration = Duration::from_millis(100);

/// The loudness floor under the voice detector, met by anything loud in the
/// last [`LOUD_WINDOW`] rather than only by what is heard now.
#[derive(Debug)]
pub(crate) struct Floor {
    /// How long since the end of the last loud stretch.
    quiet_for: Duration,
}

impl Default for Floor {
    /// Starts quiet: nothing heard yet is loud.
    fn default() -> Self {
        Self { quiet_for: LOUD_WINDOW }
    }
}

impl Floor {
    /// Adds one stretch of audio, `length` long, and says whether the floor
    /// is met now.
    pub(crate) fn push(&mut self, rms: f32, length: Duration) -> bool {
        self.quiet_for = if loud_enough(rms) { Duration::ZERO } else { self.quiet_for.saturating_add(length) };
        self.quiet_for < LOUD_WINDOW
    }
}

/// Loudness of one decoded frame, as RMS on a linear scale.
///
/// The bytes are interleaved `f32`, which is what the consumer is built to emit;
/// a trailing partial sample cannot occur, and `chunks_exact` would ignore one
/// anyway. Channels are summed rather than handled separately: the question is
/// whether anyone is talking, not which side of the stereo field they are on.
pub(crate) fn loudness(samples: &[u8]) -> f32 {
    let mut sum = 0.0f64;
    let mut count = 0u32;
    for chunk in samples.as_chunks::<4>().0 {
        let sample = f32::from_le_bytes(*chunk);
        sum += (sample as f64) * (sample as f64);
        count += 1;
    }
    if count == 0 {
        return 0.0;
    }
    (sum / count as f64).sqrt() as f32
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(frames: impl IntoIterator<Item = f32>) -> bool {
        let mut talking = Talking::default();
        let mut last = false;
        for rms in frames {
            last = talking.hear(loud_enough(rms));
        }
        last
    }

    fn pcm(samples: &[f32]) -> Vec<u8> {
        samples.iter().flat_map(|s| s.to_le_bytes()).collect()
    }

    /// A word in 10 ms stereo buffers, as a microphone delivers them.
    fn spoken(controls: &Controls, word: &[f32]) {
        let tap = controls.voice_tap();
        let mut buffer = Vec::with_capacity(960);
        for chunk in word.chunks(480) {
            buffer.clear();
            buffer.extend(chunk.iter().flat_map(|&s| [s, s]));
            tap.0.samples(&buffer, 48_000, 2);
        }
    }

    /// A made-up "ah" (a pulse train through three vowel resonances) at an
    /// ordinary speaking level, after a moment of silence.
    fn ah() -> Vec<f32> {
        let mut out = vec![0.0f32; 24_000];
        let (mut phase, mut state) = (0.0f32, [[0.0f32; 2]; 3]);
        let resonances: Vec<(f32, f32)> = [(730.0f32, 90.0f32), (1_090.0, 110.0), (2_440.0, 170.0)]
            .iter()
            .map(|&(f, bw)| {
                let r = (-std::f32::consts::PI * bw / 48_000.0).exp();
                (2.0 * r * (2.0 * std::f32::consts::PI * f / 48_000.0).cos(), -r * r)
            })
            .collect();
        for _ in 0..24_000 {
            phase += 120.0 / 48_000.0;
            let mut x = if phase >= 1.0 {
                phase -= 1.0;
                1.0
            } else {
                0.0
            };
            for (s, &(a1, a2)) in state.iter_mut().zip(&resonances) {
                let y = x + a1 * s[0] + a2 * s[1];
                s[1] = s[0];
                s[0] = y;
                x = y;
            }
            out.push(x);
        }
        let peak = out.iter().fold(0.0f32, |m, s| m.max(s.abs()));
        out.iter_mut().for_each(|s| *s *= 0.3 / peak);
        out
    }

    #[test]
    fn our_own_voice_is_heard_once_per_asking() {
        let controls = Controls::default();
        assert!(!controls.talked(), "nothing said yet");
        spoken(&controls, &ah());
        assert!(controls.talked());
        assert!(!controls.talked(), "asking clears it");
    }

    #[test]
    fn our_own_silence_and_noise_are_not_talking() {
        let controls = Controls::default();
        spoken(&controls, &[0.0; 48_000]);
        assert!(!controls.talked());
        // From the first moment, as `voice`'s own noise tests; out of silence
        // it can read as a voice at its onset, which those tests pin down.
        let controls = Controls::default();
        let mut seed = 0x9e37_79b9_7f4a_7c15u64;
        let noise: Vec<f32> = (0..96_000)
            .map(|_| {
                seed ^= seed << 13;
                seed ^= seed >> 7;
                seed ^= seed << 17;
                ((seed >> 40) as f32 / (1u64 << 23) as f32 - 1.0) * 0.3
            })
            .collect();
        spoken(&controls, &noise);
        assert!(!controls.talked());
    }

    /// Muting closes the input, which the tap hears as silence: the dot goes
    /// out as it did when it followed the level, and what was being said
    /// does not light it again at unmute.
    #[test]
    fn muting_clears_our_own_dot_and_unmuting_starts_over() {
        let controls = Controls::default();
        spoken(&controls, &ah());
        controls.voice_tap().0.silence();
        assert!(!controls.talked(), "muted: cleared");
        spoken(&controls, &[0.0; 9_600]);
        assert!(!controls.talked(), "unmuted into silence: nothing carried over");
        spoken(&controls, &ah());
        assert!(controls.talked(), "and talking again is heard");
    }

    /// Muted, nothing of ours reaches the transcript, whatever the driver
    /// delivers; unmuted, it does again.
    #[test]
    fn muted_we_are_not_transcribed() {
        let controls = Controls::default();
        let (tx, rx) = std::sync::mpsc::sync_channel(8);
        controls.transcript_feed().open(1, tx);
        controls.set_enabled(false);
        spoken(&controls, &ah());
        spoken(&controls, &[0.0; 48_000]);
        controls.voice_tap().0.silence();
        assert!(rx.try_recv().is_err(), "nothing while muted");
        controls.set_enabled(true);
        spoken(&controls, &ah());
        spoken(&controls, &[0.0; 48_000]);
        let piece = rx.try_recv().expect("heard again once unmuted");
        assert_eq!(piece.speaker, crate::transcribe::feed::Speaker::Me);
    }

    /// Unmuted mid-word and muted again: what was said before the mute is
    /// sent at once, as the input closes.
    #[test]
    fn muting_hands_on_what_was_said_before_it() {
        let controls = Controls::default();
        let (tx, rx) = std::sync::mpsc::sync_channel(8);
        controls.transcript_feed().open(1, tx);
        spoken(&controls, &ah());
        assert!(rx.try_recv().is_err(), "still open");
        controls.set_enabled(false);
        controls.voice_tap().0.silence();
        assert!(rx.try_recv().is_ok());
    }

    #[test]
    fn transcription_off_sends_nothing_of_ours() {
        let controls = Controls::default();
        spoken(&controls, &ah());
        spoken(&controls, &[0.0; 48_000]);
        let feed = controls.transcript_feed();
        assert_eq!(feed.generation(), 0);
        let (tx, rx) = std::sync::mpsc::sync_channel(8);
        // Turned on after the word: it is not sent.
        feed.open(1, tx);
        controls.voice_tap().0.silence();
        assert!(rx.try_recv().is_err());
    }

    /// Each intent is a change only once, and what bumps the counters the
    /// owner follows: an unmute is both, a choice of input or "keep open"
    /// turned on is worth retrying a failed device for, a mute is neither.
    #[test]
    fn the_intent_counts_unmutes_and_what_is_worth_a_retry() {
        let controls = Controls::default();
        let mut want = controls.want();
        let first = want.borrow_and_update().clone();
        assert!(first.enabled && !first.keep_open && first.device.is_none());

        controls.set_enabled(false);
        assert!(want.has_changed().unwrap());
        let muted = want.borrow_and_update().clone();
        assert_eq!((muted.unmutes, muted.retries), (first.unmutes, first.retries), "a mute is neither");
        controls.set_enabled(false);
        assert!(!want.has_changed().unwrap(), "the same value is not a change");

        controls.set_enabled(true);
        let unmuted = want.borrow_and_update().clone();
        assert_eq!((unmuted.unmutes, unmuted.retries), (first.unmutes + 1, first.retries + 1));

        controls.set_keep_open(true);
        let kept = want.borrow_and_update().clone();
        assert!(kept.keep_open && controls.keeps_open());
        assert_eq!((kept.unmutes, kept.retries), (unmuted.unmutes, unmuted.retries + 1));
        controls.set_keep_open(true);
        assert!(!want.has_changed().unwrap());
        controls.set_keep_open(false);
        assert_eq!(want.borrow_and_update().retries, kept.retries, "turning it off is no retry");

        controls.set_device(Some("usb".into()));
        let chosen = want.borrow_and_update().clone();
        assert_eq!(chosen.device.as_deref(), Some("usb"));
        assert_eq!((chosen.unmutes, chosen.retries), (unmuted.unmutes, kept.retries + 1));
        controls.set_device(Some("usb".into()));
        assert!(!want.has_changed().unwrap());
    }

    /// Muted with the device kept open, the driver hears nothing to tap;
    /// if a buffer reached the tap anyway, neither the dot nor the
    /// transcript would take it.
    #[test]
    fn kept_open_and_muted_our_dot_and_transcript_hear_nothing() {
        let controls = Controls::default();
        let (tx, rx) = std::sync::mpsc::sync_channel(8);
        controls.transcript_feed().open(1, tx);
        controls.set_keep_open(true);
        controls.set_enabled(false);
        spoken(&controls, &ah());
        spoken(&controls, &[0.0; 48_000]);
        assert!(!controls.talked(), "the dot lit while muted");
        assert!(rx.try_recv().is_err(), "transcribed while muted");

        controls.set_enabled(true);
        spoken(&controls, &ah());
        assert!(controls.talked(), "heard again once unmuted");
        spoken(&controls, &[0.0; 48_000]);
        assert!(rx.try_recv().is_ok(), "transcribed again once unmuted");
    }

    #[test]
    fn crosstalk_starts_quiet_and_unmuted() {
        let controls = Controls::default();
        assert_eq!(controls.crosstalk_volume(), 0.2);
    }

    #[test]
    fn muted_crosstalk_is_silent_whatever_the_volume() {
        let controls = Controls::default();
        controls.set_crosstalk_volume(0.8);
        controls.set_crosstalk_muted(true);
        assert_eq!(controls.crosstalk_volume(), 0.0);
        controls.set_crosstalk_muted(false);
        assert_eq!(controls.crosstalk_volume(), 0.8, "unmuting returns to the volume");
    }

    #[test]
    fn crosstalk_volume_is_clamped() {
        let controls = Controls::default();
        controls.set_crosstalk_volume(1.7);
        assert_eq!(controls.crosstalk_volume(), 1.0);
        controls.set_crosstalk_volume(-0.3);
        assert_eq!(controls.crosstalk_volume(), 0.0);
        controls.set_crosstalk_volume(f32::NAN);
        assert_eq!(controls.crosstalk_volume(), 0.0, "NaN is ignored");
    }

    #[test]
    fn a_person_is_at_full_volume_until_set_and_clamped_after() {
        let controls = Controls::default();
        assert_eq!(controls.peer_volume("a"), 1.0);
        controls.set_peer_volume("a", 1.5);
        assert_eq!(controls.peer_volume("a"), 1.5);
        assert_eq!(controls.peer_volume("b"), 1.0, "only them");
        controls.set_peer_volume("a", 3.0);
        assert_eq!(controls.peer_volume("a"), 2.0);
        controls.set_peer_volume("a", -1.0);
        assert_eq!(controls.peer_volume("a"), 0.0);
        controls.set_peer_volume("a", f32::NAN);
        assert_eq!(controls.peer_volume("a"), 0.0, "NaN is ignored");
        controls.set_peer_volume("a", 1.0);
        assert_eq!(controls.peer_volume("a"), 1.0);
    }

    #[test]
    fn each_peer_has_their_own_dot() {
        let (alice_dot, bob_dot) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicBool::new(false)));
        let mut alice = Speaking::new(alice_dot.clone());
        let mut bob = Speaking::new(bob_dot.clone());
        alice.set(true);
        bob.set(true);
        alice.set(false);
        assert!(!alice_dot.load(Ordering::Relaxed));
        assert!(bob_dot.load(Ordering::Relaxed), "bob is still talking");
    }

    #[test]
    fn a_peer_leaving_mid_word_turns_their_dot_off() {
        let own = Arc::new(AtomicBool::new(false));
        let mut alice = Speaking::new(own.clone());
        alice.set(true);
        assert!(own.load(Ordering::Relaxed));
        // What aborting their audio task does: the guard drops while on.
        drop(alice);
        assert!(!own.load(Ordering::Relaxed));
    }

    #[test]
    fn a_slower_sampler_holds_the_same_time() {
        // At 66 ms a sample, 300 ms is about 4 samples, not 15.
        let mut talking = Talking::every(std::time::Duration::from_millis(66));
        talking.hear(loud_enough(0.1));
        let mut on_for = 0;
        while talking.hear(loud_enough(0.0)) {
            on_for += 1;
        }
        assert!((3..=5).contains(&on_for), "held for {on_for} samples");
    }

    #[test]
    fn speech_reads_as_talking() {
        assert!(run(std::iter::repeat_n(0.1, 10)));
    }

    #[test]
    fn a_quiet_room_reads_as_quiet() {
        assert!(!run(std::iter::repeat_n(0.001, 100)));
    }

    /// The gaps between words fall below any threshold, and must not flicker
    /// the indicator off mid-sentence.
    #[test]
    fn a_gap_between_words_does_not_read_as_stopping() {
        let mut talking = Talking::default();
        for _ in 0..20 {
            talking.hear(loud_enough(0.1));
        }
        // Shorter than the hold: still talking.
        let mut last = true;
        for _ in 0..HOLD - 1 {
            last = talking.hear(loud_enough(0.0));
        }
        assert!(last, "a pause shorter than the hold is still talking");
    }

    #[test]
    fn talking_goes_out_once_the_hold_expires() {
        let mut talking = Talking::default();
        talking.hear(loud_enough(0.1));
        let mut last = true;
        for _ in 0..HOLD {
            last = talking.hear(loud_enough(0.0));
        }
        assert!(!last);
    }

    /// Voice in one frame of a stretch of silence lights the dot for the hold
    /// and no longer: the same window as loudness had.
    #[test]
    fn one_voiced_frame_holds_for_the_hold() {
        let mut talking = Talking::default();
        assert!(talking.hear(true));
        let on_for = (0..HOLD * 2).take_while(|_| talking.hear(false)).count();
        assert_eq!(on_for as u32, HOLD - 1);
    }

    #[test]
    fn the_floor_is_the_old_bar() {
        assert!(loud_enough(TALKING));
        assert!(!loud_enough(TALKING * 0.9));
    }

    const FRAME: Duration = Duration::from_millis(20);

    #[test]
    fn the_floor_starts_unmet() {
        assert!(!Floor::default().push(0.0, FRAME));
    }

    /// A word loud only at its start still meets the floor when the detector
    /// catches up with it a few frames later, and not long after: four more
    /// 20 ms frames, as when the window was counted in frames.
    #[test]
    fn a_loud_frame_meets_the_floor_for_the_window() {
        let mut floor = Floor::default();
        assert!(floor.push(0.1, FRAME));
        let met = (0..10).take_while(|_| floor.push(0.0, FRAME)).count();
        assert_eq!(met, 4);
    }

    /// The same window whatever the buffer size: a microphone's 10 ms buffers
    /// keep it met for nine more, not four.
    #[test]
    fn the_window_is_time_not_calls() {
        let mut floor = Floor::default();
        floor.push(0.1, Duration::from_millis(10));
        let met = (0..20).take_while(|_| floor.push(0.0, Duration::from_millis(10))).count();
        assert_eq!(met, 9);
    }

    #[test]
    fn silence_never_starts_the_indicator() {
        let mut talking = Talking::default();
        assert!(!talking.hear(loud_enough(0.0)), "no audio must not read as talking");
    }

    #[test]
    fn loudness_of_silence_is_zero() {
        assert_eq!(loudness(&pcm(&[0.0, 0.0, 0.0, 0.0])), 0.0);
    }

    #[test]
    fn loudness_is_rms_not_peak() {
        // A full-scale sample among three silent ones is a quarter of the
        // energy, so RMS is 0.5 -- not the 1.0 a peak meter would report.
        let measured = loudness(&pcm(&[1.0, 0.0, 0.0, 0.0]));
        assert!((measured - 0.5).abs() < 1e-6, "got {measured}");
    }

    #[test]
    fn loudness_ignores_sign() {
        let positive = loudness(&pcm(&[0.5, 0.5]));
        let alternating = loudness(&pcm(&[0.5, -0.5]));
        assert!((positive - alternating).abs() < 1e-6);
    }

    #[test]
    fn loudness_of_nothing_is_zero_rather_than_a_division_by_zero() {
        assert_eq!(loudness(&[]), 0.0);
    }

    /// Idle outside a call; in one, muted whenever switched off (closed or
    /// kept open, failed or not), and otherwise opening, live or failed as
    /// the owner reports, until the call ends.
    #[test]
    fn the_status_follows_the_switch_and_the_owner() {
        let controls = Controls::default();
        assert_eq!(controls.status(), MicStatus::Idle);
        let owner = controls.begin_call();
        assert_eq!(controls.status(), MicStatus::Starting, "unmuted, nothing published yet");
        controls.set_failed(owner, true);
        assert_eq!(controls.status(), MicStatus::Failed);
        assert!(controls.status().is_error());
        controls.set_enabled(false);
        assert_eq!(controls.status(), MicStatus::Muted, "a failure is retried at the unmute");
        controls.set_enabled(true);
        controls.set_failed(owner, false);
        assert_eq!(controls.status(), MicStatus::Starting);
        assert_eq!(controls.level(), 0.0, "nothing open, nothing heard");
        controls.end_call(owner);
        assert_eq!(controls.status(), MicStatus::Idle);
    }

    /// An owner whose call ended, still closing as the next call's starts,
    /// writes nothing over it.
    #[test]
    fn an_old_owner_cannot_write_over_the_next_call() {
        let controls = Controls::default();
        let old = controls.begin_call();
        controls.detach();
        let new = controls.begin_call();
        controls.set_failed(old, true);
        assert_eq!(controls.status(), MicStatus::Starting);
        controls.end_call(old);
        assert_eq!(controls.status(), MicStatus::Starting, "still the new call's");
        controls.end_call(new);
        assert_eq!(controls.status(), MicStatus::Idle);
    }
}
