//! Our microphone during a call: when the device is open, what is published
//! from it, and what else hears it (our talking dot, the transcript).
//!
//! **Upstream's model, with this deciding when a capture exists.** On
//! moq-audio 0.22 the open device *is* a `capture::Producer`: dropping it is
//! the only way to close the device, and it ends every consumer of it, the
//! published track included. A publication is one consumer handed to
//! `encode::publish_capture`; dropping its driver ends that track, and
//! publishing again is a new track under a new unique name, which viewers
//! follow through the catalog. So:
//!
//! - **Unmuted in a call**: a capture is open and published, whoever is in
//!   the room or listening. Nothing waits for demand.
//! - **Muted** (the default): the publication goes, then the capture. The
//!   device closes, so the microphone light goes out and a Bluetooth headset
//!   can go back to its music sound. An unmute opens it again: a new track.
//! - **Muted with "Keep the microphone open while muted"**: the capture
//!   and the publication both stay, and the publication is muted
//!   (`Publication::set_muted`): one track across the mute, which ends its
//!   audio where it stands (a viewer's decoder reads an end, and plays
//!   comfort noise or silence) and resumes at the unmute with the first
//!   buffer captured after it. Nothing captured while muted reaches the
//!   wire (upstream skips every buffer captured before the unmute, even one
//!   delivered after it), and nothing reaches our dot or the transcript
//!   (their reader is drained at the unmute) or the meter (upstream keeps
//!   measuring the level while muted, so `Controls::level` says zero while
//!   muted itself). Presence says the microphone is off while muted.
//! - **Another input**: the publication and the capture go, then the new
//!   device opens and is published, a new track. In that order because the
//!   echo canceller takes one live microphone at a time.
//! - **A device that will not open, or fails**: the status says so, presence
//!   says the microphone is off, and it is tried again only at the next
//!   unmute, choice of input, or "keep open" turned on, never in a loop.
//!
//! Every consumer of a capture gets the samples after echo cancellation,
//! noise suppression and gain, which run in the capture itself (read in
//! moq-audio 0.22.4's `aec.rs` and `capture/buffer.rs`), so our dot and the
//! transcript hear what the encoder is given, from a consumer of their own.
//!
//! **A publication encodes whether or not anyone listens** (`on_demand`
//! off). moq-audio 0.22.5 made a capture publication wait for a subscriber
//! by default, holding raw audio meanwhile and replaying it to the first one;
//! ours is live from the unmute, as it was, so the status says live and a
//! viewer who arrives later hears now, not the last seconds before it came.
//!
//! **One thread, the "microphone" thread, for all of it.** On macOS the
//! capture's `open` and `run` futures were not `Send` up to moq-audio
//! 0.22.4 (its `capture.rs` asserted `Send` only off macOS); from 0.22.5 it
//! asserts them `Send` on every backend (`assert_capture_send`), so that
//! reason is gone. They are still driven here with `Runtime::block_on` on a
//! thread of our own, for the second reason below. The
//! encoder's driver (which is `Send`) and the taps run on the same thread,
//! beside the capture: each is a few milliseconds of work per buffer at
//! most, and none may sit behind anything else. **Not in the call's own
//! `select!`**, for the reason the old driver had a thread: the video encode
//! loop does not yield while frames arrive, and two futures in one `select!`
//! are one task, so audio set up there silently never runs (and looks fixed
//! in a release build, where the work fits between frames).
//!
//! **The intent comes from `Controls`** as a `Want` (muted or not, kept open
//! or not, which input), followed here; the interface never waits on a
//! device. What this has goes back to `Controls` (the publication, a
//! failure), and whether anything is published to our presence entry
//! (`mic_sent`), which is what the room is told.
//!
//! **The seam for tests is [`Open`]**: the one function that turns a
//! capture configuration into an open `capture::Producer`. The app opens a
//! device (`capture::Producer::open`); a test opens a source fed from memory
//! (moq-audio's `memory` feature, ours), so everything after the device is
//! the real thing.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::task::Poll;
use std::time::Duration;

use moq_audio::{aec, capture, encode};

use super::metrics::PeerStats;
use crate::audio::control::{SampleTap, Want};
use crate::audio::Controls;

/// A capture being opened. Not `Send`: on macOS it holds the device's
/// handles across awaits.
pub(super) type Opening = Pin<Box<dyn Future<Output = Result<capture::Producer, moq_audio::Error>>>>;

/// What opens a capture from its configuration. See the module doc.
pub(super) type Open = Arc<dyn Fn(capture::Config) -> Opening + Send + Sync>;

/// Opens the real device.
pub(super) fn device() -> Open {
    Arc::new(|config| Box::pin(capture::Producer::open(config)))
}

/// What a call gives its microphone: where to publish, and against what.
pub(super) struct Call {
    pub broadcast: moq_net::broadcast::Producer,
    pub catalog: super::fresh::Catalog,
    /// The call's send budget. moq-audio reserves its bitrate against it, at
    /// audio's priority, and does not follow the slice back (read): what this
    /// buys is the video streams sizing themselves against what is left.
    pub bandwidth: moq_net::bandwidth::Allocator,
    /// The playback engine's echo canceller, if there is one: every capture
    /// of this call attaches to it, one at a time.
    pub canceller: Option<aec::Control>,
    /// Our presence entry, told whether anything is published (`mic_sent`).
    /// `None` for the loopback, which has no presence.
    pub local: Option<Arc<PeerStats>>,
}

/// The call's microphone, for as long as this is held. Dropping it ends the
/// owner: the publication, then the capture, so the device closes.
pub(super) struct Microphone {
    _stop: tokio::sync::oneshot::Sender<()>,
}

/// Starts the call's microphone on its own thread. Never waits on a device.
pub(super) fn start(controls: Arc<Controls>, call: Call, open: Open) -> Microphone {
    let (stop, stopped) = tokio::sync::oneshot::channel();
    // Here rather than on the thread, so the status reads "opening" from the
    // moment the call has a microphone, and a detach at the end of the call
    // is always after it.
    let owner = controls.begin_call();
    let failing = controls.clone();
    let spawned = std::thread::Builder::new().name("microphone".into()).spawn(move || {
        let Some(runtime) = super::runtime::runtime() else {
            tracing::warn!("[audio] no runtime, so the microphone cannot run");
            controls.set_failed(owner, true);
            return;
        };
        runtime.block_on(run(owner, controls, call, open, stopped));
    });
    if let Err(error) = spawned {
        tracing::warn!("[audio] could not spawn the microphone thread: {error}");
        failing.set_failed(owner, true);
    }
    Microphone { _stop: stop }
}

/// How many times an open refused because the echo canceller is still held
/// is tried again. The canceller is let go as the old capture's stream is
/// torn down, which happens as it drops (read in moq-audio's `aec.rs`); a
/// retry only covers a teardown that is not yet complete (inferred, not
/// seen).
const BUSY_TRIES: u32 = 3;
const BUSY_WAIT: Duration = Duration::from_millis(50);

/// An open capture.
struct Opened {
    /// The input it was opened for, as asked.
    device: Option<String>,
    /// The capture's own delivery: dropping it closes the device.
    run: Pin<Box<dyn Future<Output = Result<(), moq_audio::Error>>>>,
    /// Our taps' consumer, read for as long as the capture is open, muted
    /// or not. A publication is a clone of it, so it starts where this has
    /// read to.
    reader: capture::Consumer,
}

impl Opened {
    /// Drops every buffer already captured, so a publication cloned from the
    /// reader now starts at the next one: what was captured while muted with
    /// the device kept open must not reach the wire at the unmute.
    fn drain(&mut self) {
        let waiter = kio::Waiter::noop();
        while let Poll::Ready(Ok(_)) = self.reader.poll_read(&waiter) {}
    }

    /// The rate and channels every consumer of this capture shares.
    fn shape(&self) -> (u32, u32) {
        let input = self.reader.input();
        (input.sample_rate, input.layout.channels())
    }
}

/// A publication of the open capture.
struct Publishing {
    /// The unmute it was made for, or last unmuted at (`Want::unmutes`).
    unmutes: u64,
    /// Muted in place, the device kept open (`Publication::set_muted`).
    muted: bool,
    publication: encode::Publication,
    /// The encoder's driver: dropping it ends the track, unfinished, and
    /// takes its rendition out of the catalog.
    driver: Pin<Box<dyn Future<Output = Result<(), moq_audio::Error>> + Send>>,
}

/// What woke the owner.
enum Event {
    Stop,
    Want,
    /// The capture's delivery ended: the device failed or stopped.
    Closed(Result<(), moq_audio::Error>),
    /// The publication's driver ended.
    Unpublished(Result<(), moq_audio::Error>),
    Buffer(Result<capture::Buffer, moq_audio::Error>),
}

/// The owner: follows the intent until the call drops its [`Microphone`].
async fn run(owner: u64, controls: Arc<Controls>, call: Call, open: Open, mut stopped: tokio::sync::oneshot::Receiver<()>) {
    let voice = controls.voice_tap();
    let mut want = controls.want();
    let mut capture: Option<Opened> = None;
    let mut publishing: Option<Publishing> = None;
    // The `Want::retries` at which the device last failed: not tried again
    // until that moves.
    let mut failed: Option<u64> = None;
    loop {
        let now = want.borrow_and_update().clone();
        if failed.is_some_and(|at| at != now.retries) {
            failed = None;
            controls.set_failed(owner, false);
        }
        let same_device = capture.as_ref().is_some_and(|opened| opened.device == now.device);

        // What is not wanted goes, the publication before its capture. A
        // publication made for an earlier unmute outlived a mute nobody saw
        // here, so it goes, unless the device is kept open: then it was
        // muted in place (below) and lives on.
        let kept = now.keep_open && same_device && publishing.is_some();
        let keep = kept || (now.enabled && same_device && publishing.as_ref().is_some_and(|p| p.unmutes == now.unmutes));
        if !keep && publishing.take().is_some() {
            set_sent(&call, false);
            controls.set_publication(owner, None);
            voice.silence();
            tracing::info!("[audio] stopped publishing the microphone");
        }
        if !((now.enabled || now.keep_open) && same_device) && capture.take().is_some() {
            voice.silence();
            tracing::info!("[audio] closed the microphone");
        }
        // Kept open: a mute mutes the publication, one track across it, and
        // the unmute clears it. A mute and unmute too quick to see here is
        // still a mute: what was said between them must not go out.
        if let (Some(published), Some(opened)) = (publishing.as_mut(), capture.as_mut()) {
            let muted = !now.enabled;
            if muted && !published.muted {
                published.publication.set_muted(true);
                published.muted = true;
                voice.silence();
                tracing::info!("[audio] muted the microphone's track, the device kept open");
            } else if !muted && (published.muted || published.unmutes != now.unmutes) {
                if !published.muted {
                    published.publication.set_muted(true);
                }
                // Our taps' reader holds what was captured while muted.
                opened.drain();
                published.publication.set_muted(false);
                published.muted = false;
                published.unmutes = now.unmutes;
                tracing::info!("[audio] unmuted the microphone's track");
            }
        }

        // What is wanted and missing: the device, then its publication.
        let mut fresh = false;
        if (now.enabled || now.keep_open) && capture.is_none() && failed.is_none() {
            let opening = open_capture(&open, &now, call.canceller.clone());
            let opened = tokio::select! {
                biased;
                _ = &mut stopped => break,
                opened = opening => opened,
            };
            match opened {
                Ok(opened) => {
                    tracing::info!("[audio] opened {}", describe(&opened.device));
                    capture = Some(opened);
                    fresh = true;
                }
                Err(error) => {
                    tracing::warn!("[audio] could not open {}: {error:#}", describe(&now.device));
                    failed = Some(now.retries);
                    controls.set_failed(owner, true);
                }
            }
            // The intent may have moved while the device opened (up to five
            // seconds, when a permission is refused): act on the newest.
            if want.has_changed().unwrap_or(false) {
                continue;
            }
        }
        if now.enabled && publishing.is_none() && failed.is_none() {
            if let Some(opened) = capture.as_mut() {
                // A capture just opened has heard nothing from before the
                // unmute; one kept open through a mute has.
                if !fresh {
                    opened.drain();
                }
                match publish(&call, opened, now.unmutes) {
                    Ok(published) => {
                        tracing::info!("[audio] publishing the microphone");
                        controls.set_publication(owner, Some(published.publication.clone()));
                        publishing = Some(published);
                    }
                    // A device whose format no encoder takes (more than two
                    // channels, say) fails the same way at every unmute.
                    Err(error) => {
                        tracing::warn!("[audio] could not publish the microphone: {error:#}");
                        capture = None;
                        failed = Some(now.retries);
                        controls.set_failed(owner, true);
                    }
                }
            }
        }
        // Muted in place is not sent: presence says off.
        set_sent(&call, publishing.as_ref().is_some_and(|p| !p.muted));

        let event = {
            let (delivering, reader) = match capture.as_mut() {
                Some(opened) => (Some(&mut opened.run), Some(&mut opened.reader)),
                None => (None, None),
            };
            let driver = publishing.as_mut().map(|published| &mut published.driver);
            tokio::select! {
                biased;
                _ = &mut stopped => Event::Stop,
                ended = maybe(delivering) => Event::Closed(ended),
                ended = maybe(driver) => Event::Unpublished(ended),
                changed = want.changed() => if changed.is_ok() { Event::Want } else { Event::Stop },
                buffer = read(reader) => Event::Buffer(buffer),
            }
        };
        match event {
            Event::Stop => break,
            Event::Want => {}
            Event::Buffer(Ok(buffer)) => {
                // Read always, so a capture kept open through a mute never
                // falls behind; heard only while published and switched on.
                // Not by `want` alone: an unmute seen here before the loop
                // drained what was captured while muted must not be heard.
                if publishing.as_ref().is_some_and(|p| !p.muted) && want.borrow().enabled {
                    if let Some(opened) = capture.as_ref() {
                        let (rate, channels) = opened.shape();
                        voice.samples(&buffer.data, rate, channels);
                    }
                }
            }
            Event::Unpublished(ended) => {
                publishing = None;
                set_sent(&call, false);
                controls.set_publication(owner, None);
                voice.silence();
                // Either way not published again until asked: a track that
                // ended on its own (our broadcast closing) would end again.
                match ended {
                    Ok(()) => tracing::info!("[audio] the microphone's track ended"),
                    Err(error) => tracing::warn!("[audio] the microphone's publication failed: {error:#}"),
                }
                failed = Some(now.retries);
                controls.set_failed(owner, true);
            }
            // The device failed or stopped: every consumer ends with it,
            // the publication's too.
            Event::Closed(_) | Event::Buffer(Err(_)) => {
                let error = match event {
                    Event::Closed(Err(error)) | Event::Buffer(Err(error)) => format!("{error:#}"),
                    _ => "it stopped".to_string(),
                };
                if publishing.take().is_some() {
                    set_sent(&call, false);
                    controls.set_publication(owner, None);
                }
                capture = None;
                voice.silence();
                tracing::warn!("[audio] the microphone stopped: {error}");
                failed = Some(now.retries);
                controls.set_failed(owner, true);
            }
        }
    }
    // The publication before the capture, as at a mute.
    drop(publishing);
    set_sent(&call, false);
    drop(capture);
    voice.silence();
    controls.end_call(owner);
}

/// Tells our presence entry whether anything is published.
fn set_sent(call: &Call, sent: bool) {
    if let Some(local) = &call.local {
        local.set_mic_sent(sent);
    }
}

/// Awaits `future` if there is one, and never otherwise.
async fn maybe<F: Future + Unpin>(future: Option<&mut F>) -> F::Output {
    match future {
        Some(future) => future.await,
        None => std::future::pending().await,
    }
}

/// The reader's next buffer if there is a reader, and never otherwise.
async fn read(reader: Option<&mut capture::Consumer>) -> Result<capture::Buffer, moq_audio::Error> {
    match reader {
        Some(reader) => reader.read().await,
        None => std::future::pending().await,
    }
}

/// Opens the input `want` names, attached to the call's echo canceller.
async fn open_capture(open: &Open, want: &Want, canceller: Option<aec::Control>) -> Result<Opened, moq_audio::Error> {
    let mut config = capture::Config::default();
    config.source = capture::Source::Microphone(want.device.clone());
    config.aec = canceller;
    let mut tries = 0;
    let producer = loop {
        match open(config.clone()).await {
            Err(moq_audio::Error::Busy(_)) if tries < BUSY_TRIES => {
                tries += 1;
                tokio::time::sleep(BUSY_WAIT).await;
            }
            opened => break opened?,
        }
    };
    let reader = producer.consume();
    Ok(Opened {
        device: want.device.clone(),
        run: Box::pin(producer.run()),
        reader,
    })
}

/// Publishes the open capture as a new track, from the next buffer the taps'
/// reader has not read.
///
/// **Discontinuous transmission stays off** (no `Kind::Voice`). It saves
/// bandwidth through silence and marks that silence on the wire, and it was
/// audible: a soft knock about twice a second whenever the other person was
/// not talking, Opus refreshing the decoder's comfort-noise model. One voice
/// needs no saving, and the talking dot reads decoded audio anyway.
fn publish(call: &Call, opened: &Opened, unmutes: u64) -> Result<Publishing, moq_audio::Error> {
    let mut options = encode::Capture::new(opened.reader.clone());
    // Live from the start, listened to or not: see the module doc.
    options.on_demand = false;
    options.encode.bandwidth = call.bandwidth.clone();
    let (publication, driver) = encode::publish_capture(call.broadcast.clone(), call.catalog.clone(), options)?;
    Ok(Publishing {
        unmutes,
        muted: false,
        publication,
        driver: Box::pin(driver.run()),
    })
}

/// Names an input for the log: an id from the device list, or the default.
fn describe(device: &Option<String>) -> String {
    match device {
        Some(id) => id.clone(),
        None => "the system default input".to_string(),
    }
}

#[cfg(test)]
pub(super) mod tests {
    //! The owner against a capture fed from memory: generated audio through
    //! the real capture fan-out, `publish_capture` and its encoder, on an
    //! in-process origin, read by our real follower with the decoder set up
    //! as a peer's voice is (`audio::decode_config`), with no sink. No
    //! device is opened.

    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::Mutex;
    use std::time::Instant;

    use moq_audio::decode;

    use super::*;
    use crate::net::follow::{self, Asking, Catalog, Played, Playing, Reader, Rendition};

    pub(in crate::net) const RATE: u32 = 48_000;
    /// What a device delivers at a time: 10 ms, mono.
    const BUFFER: usize = 480;
    const PATIENCE: Duration = Duration::from_secs(5);

    /// The device layer: every capture opened, in order, and whether the
    /// next open is refused as a denied permission is.
    #[derive(Default)]
    pub(in crate::net) struct Devices {
        pub opened: Mutex<Vec<(Option<String>, capture::Memory)>>,
        pub attempts: AtomicUsize,
        pub refuse: AtomicBool,
        /// What the feeder pushes: a voice, or near silence.
        pub talking: AtomicBool,
    }

    impl Devices {
        pub(in crate::net) fn open(self: &Arc<Self>) -> Open {
            let devices = self.clone();
            Arc::new(move |config: capture::Config| {
                let devices = devices.clone();
                Box::pin(async move {
                    devices.attempts.fetch_add(1, Ordering::SeqCst);
                    if devices.refuse.load(Ordering::SeqCst) {
                        return Err(moq_audio::Error::Capture("permission denied (a test's)".into()));
                    }
                    let (producer, memory) = capture::Producer::memory(RATE, 1)?;
                    let device = match &config.source {
                        capture::Source::Microphone(device) => device.clone(),
                        _ => None,
                    };
                    devices.opened.lock().unwrap().push((device, memory));
                    Ok(producer)
                })
            })
        }

        pub(in crate::net) fn opened(&self) -> usize {
            self.opened.lock().unwrap().len()
        }

        /// Whether the capture opened `index`th is still open.
        pub(in crate::net) fn is_open(&self, index: usize) -> bool {
            self.opened.lock().unwrap()[index].1.is_open()
        }

        pub(in crate::net) fn any_open(&self) -> bool {
            self.opened.lock().unwrap().iter().any(|(_, memory)| memory.is_open())
        }

        /// Pushes 10 ms to every open capture every 10 ms, as a device
        /// would, until aborted: a made-up "ah" while `talking`, otherwise
        /// near silence.
        pub(in crate::net) fn feed(self: &Arc<Self>) -> tokio::task::JoinHandle<()> {
            let devices = self.clone();
            tokio::spawn(async move {
                let voice = ah();
                let mut at = 0;
                let mut tick = tokio::time::interval(Duration::from_millis(10));
                loop {
                    tick.tick().await;
                    let buffer: Vec<f32> = if devices.talking.load(Ordering::SeqCst) {
                        let chunk = voice[at..at + BUFFER].to_vec();
                        at = (at + BUFFER) % (voice.len() - BUFFER);
                        chunk
                    } else {
                        vec![0.0001; BUFFER]
                    };
                    for (_, memory) in devices.opened.lock().unwrap().iter() {
                        memory.push(buffer.clone());
                    }
                }
            })
        }
    }

    /// A made-up "ah" (a pulse train through three vowel resonances) at an
    /// ordinary speaking level, as `audio::control`'s tests make one.
    fn ah() -> Vec<f32> {
        let mut out = Vec::with_capacity(48_000);
        let (mut phase, mut state) = (0.0f32, [[0.0f32; 2]; 3]);
        let resonances: Vec<(f32, f32)> = [(730.0f32, 90.0f32), (1_090.0, 110.0), (2_440.0, 170.0)]
            .iter()
            .map(|&(f, bw)| {
                let r = (-std::f32::consts::PI * bw / 48_000.0).exp();
                (2.0 * r * (2.0 * std::f32::consts::PI * f / 48_000.0).cos(), -r * r)
            })
            .collect();
        for _ in 0..48_000 {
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

    /// What a viewer saw: the audio renditions each catalog offered, every
    /// decoded frame with the track it came on and when, and every end the
    /// publisher declared on a track (a mute in place), with when.
    #[derive(Clone, Default)]
    pub(in crate::net) struct Seen {
        pub offered: Arc<Mutex<Vec<String>>>,
        pub frames: Arc<Mutex<Vec<(String, Instant, u64)>>>,
        pub ends: Arc<Mutex<Vec<(String, Instant)>>>,
        pub players: Arc<AtomicUsize>,
    }

    impl Seen {
        /// The first frame on a track other than `not`, after `since`.
        pub(in crate::net) fn first_after(&self, since: Instant, not: Option<&str>) -> Option<(String, Instant, u64)> {
            self.frames
                .lock()
                .unwrap()
                .iter()
                .find(|(track, at, _)| *at >= since && Some(track.as_str()) != not)
                .cloned()
        }

        pub(in crate::net) fn frames_after(&self, since: Instant) -> usize {
            self.frames.lock().unwrap().iter().filter(|(_, at, _)| *at >= since).count()
        }

        /// The ends declared on `track` after `since`.
        pub(in crate::net) fn ends_after(&self, since: Instant, track: &str) -> usize {
            self.ends.lock().unwrap().iter().filter(|(on, at)| *at >= since && on == track).count()
        }

        pub(in crate::net) fn offered(&self) -> Vec<String> {
            self.offered.lock().unwrap().clone()
        }
    }

    /// A peer's voice as `audio::Voice` reads it (the same pick and decoder
    /// options), recording what it decodes instead of playing it.
    pub(in crate::net) struct Viewer(pub Seen);

    impl Reader for Viewer {
        const WHAT: &'static str = "audio";

        fn pick(&self, catalog: &Catalog) -> Option<Rendition> {
            *self.0.offered.lock().unwrap() = catalog.audio.renditions.keys().cloned().collect();
            catalog.audio.renditions.iter().next().map(|(name, config)| Rendition::new(name, config))
        }

        fn play(&mut self, broadcast: &moq_net::broadcast::Consumer, catalog: &Catalog, rendition: &Rendition) -> Playing {
            let config = catalog.audio.renditions.get(&rendition.name).cloned();
            let (broadcast, name, seen) = (broadcast.clone(), rendition.name.clone(), self.0.clone());
            seen.players.fetch_add(1, Ordering::SeqCst);
            Box::pin(async move {
                let Some(config) = config else { return Played::Failed };
                let Ok(mut consumer) = decode::Consumer::new(&broadcast, &config, &name, super::super::audio::decode_config()).await else {
                    return Played::Lost;
                };
                loop {
                    match consumer.read().await {
                        Ok(Some(decode::Read::Frame(frame))) => {
                            let stamp = frame.timestamp.as_micros().unwrap_or(0) as u64;
                            seen.frames.lock().unwrap().push((name.clone(), Instant::now(), stamp));
                        }
                        Ok(Some(decode::Read::End { .. })) => seen.ends.lock().unwrap().push((name.clone(), Instant::now())),
                        Ok(Some(_)) => {}
                        Ok(None) | Err(_) => return Played::Lost,
                    }
                }
            })
        }
    }

    /// A call's broadcast on an in-process origin, our microphone published
    /// into it, and a viewer following it.
    struct Room {
        controls: Arc<Controls>,
        local: Arc<PeerStats>,
        catalog: super::super::fresh::Catalog,
        microphone: Option<Microphone>,
        seen: Seen,
        _origin: moq_net::origin::Producer,
        _route: moq_net::origin::Route,
        _viewer: tokio::task::JoinHandle<()>,
        _feeding: tokio::task::JoinHandle<()>,
    }

    impl Drop for Room {
        fn drop(&mut self) {
            self._viewer.abort();
            self._feeding.abort();
        }
    }

    impl Room {
        /// The call starts with `controls` as they are.
        async fn start(controls: Arc<Controls>, devices: Arc<Devices>) -> Room {
            let origin = moq_tokio::origin::spawn();
            let route = origin.route("me", moq_net::origin::RouteOptions::hidden()).unwrap();
            let mut broadcast = route.broadcast().clone();
            let catalog = super::super::fresh::catalog(&mut broadcast).unwrap();
            route.announce().unwrap();
            let local = Arc::new(PeerStats::default());
            local.set_mic(controls.enabled());
            let microphone = start(
                controls.clone(),
                Call {
                    broadcast: broadcast.clone(),
                    catalog: catalog.clone(),
                    bandwidth: moq_net::bandwidth::Allocator::unlimited(),
                    canceller: None,
                    local: Some(local.clone()),
                },
                devices.open(),
            );
            let seen = Seen::default();
            let reading = origin.consume().request("me", None).await.unwrap();
            let asking = Asking { inbound: origin.consume(), path: "me".into() };
            let viewer = tokio::spawn(follow::follow(Some(asking), reading, "me".into(), Viewer(seen.clone())));
            let feeding = devices.feed();
            Room {
                controls,
                local,
                catalog,
                microphone: Some(microphone),
                seen,
                _origin: origin,
                _route: route,
                _viewer: viewer,
                _feeding: feeding,
            }
        }

        /// What the mic button does.
        fn set_mic(&self, on: bool) {
            self.controls.set_enabled(on);
            self.local.set_mic(on);
        }

        /// The room is told the microphone is on: what presence says.
        fn said_on(&self) -> bool {
            self.local.mic_on() && self.local.mic_sent()
        }

        /// Waits until the viewer decodes a frame of a track other than
        /// `not`, after `since`; its track.
        async fn plays(&self, since: Instant, not: Option<&str>) -> String {
            until(|| self.seen.first_after(since, not).is_some(), "the viewer to play a new track").await;
            self.seen.first_after(since, not).unwrap().0
        }

        /// Waits until our microphone is published and said on.
        async fn live(&self) {
            until(|| self.controls.status() == MicStatus::Live && self.said_on(), "the microphone to be live").await;
        }
    }

    use crate::audio::MicStatus;

    pub(in crate::net) async fn until(mut done: impl FnMut() -> bool, what: &str) {
        let deadline = Instant::now() + PATIENCE;
        while !done() {
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    /// Unmuted, the device opens and is published whoever is listening, the
    /// room is told the microphone is on, and a viewer plays it; our level
    /// and dot hear what is sent.
    #[tokio::test(flavor = "multi_thread")]
    async fn unmuted_it_is_open_published_and_said_on() {
        let devices = Arc::new(Devices::default());
        devices.talking.store(true, Ordering::SeqCst);
        let room = Room::start(Arc::default(), devices.clone()).await;
        room.live().await;
        let track = room.plays(Instant::now(), None).await;
        assert_eq!(room.seen.offered(), [track]);
        assert_eq!(devices.opened(), 1);
        until(|| room.controls.level() > 0.0, "a level").await;
        until(|| room.controls.talked(), "our dot").await;
    }

    /// A mute (closed by default): the publication goes, then the device;
    /// the room is told it is off, the viewer stops being offered it, and
    /// the dot, the level and the transcript hear nothing. The unmute opens
    /// the device again, a new track the viewer plays.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_mute_closes_the_device_and_an_unmute_is_a_new_track() {
        let devices = Arc::new(Devices::default());
        devices.talking.store(true, Ordering::SeqCst);
        let room = Room::start(Arc::default(), devices.clone()).await;
        let (tx, rx) = std::sync::mpsc::sync_channel(8);
        room.controls.transcript_feed().open(1, tx);
        room.live().await;
        let first = room.plays(Instant::now(), None).await;

        room.set_mic(false);
        assert!(!room.said_on(), "said off at once");
        until(|| !devices.is_open(0), "the device to close").await;
        assert!(!room.local.mic_sent());
        assert_eq!(room.controls.status(), MicStatus::Muted);
        until(|| room.seen.offered().is_empty(), "the rendition to leave the catalog").await;
        // What was being said when the mute came is sent as it closes: drain it.
        while rx.try_recv().is_ok() {}
        let muted = Instant::now();
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(room.seen.frames_after(muted + Duration::from_millis(50)), 0, "frames while muted");
        assert_eq!(room.controls.level(), 0.0);
        assert!(!room.controls.talked());
        assert!(rx.try_recv().is_err(), "transcribed while muted");

        let unmuted = Instant::now();
        room.set_mic(true);
        room.live().await;
        let second = room.plays(unmuted, Some(&first)).await;
        assert_ne!(second, first, "a new track");
        assert_eq!(devices.opened(), 2, "a new capture");
        assert!(devices.is_open(1));
        until(|| room.controls.talked(), "our dot again").await;
    }

    /// Muted and unmuted faster than the owner looks: what was said between
    /// was muted, so the publication is still a new one.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_mute_too_quick_to_see_is_still_a_new_track() {
        let devices = Arc::new(Devices::default());
        let room = Room::start(Arc::default(), devices.clone()).await;
        room.live().await;
        let first = room.plays(Instant::now(), None).await;
        let unmuted = Instant::now();
        room.set_mic(false);
        room.set_mic(true);
        let second = room.plays(unmuted, Some(&first)).await;
        assert_ne!(second, first);
        room.live().await;
    }

    /// Kept open, a mute mutes the publication in place: the device stays
    /// open, the track stays (still offered, the same name), the viewer reads
    /// one end of its audio and then no frames, the room is told the
    /// microphone is off, and nothing it hears while muted reaches the wire,
    /// the level, the dot or the transcript. The unmute resumes the same
    /// track on the same device, with nothing from before the unmute.
    #[tokio::test(flavor = "multi_thread")]
    async fn kept_open_a_mute_keeps_the_device_and_the_track() {
        let devices = Arc::new(Devices::default());
        let controls = Arc::new(Controls::default());
        controls.set_keep_open(true);
        let room = Room::start(controls, devices.clone()).await;
        let (tx, rx) = std::sync::mpsc::sync_channel(8);
        room.controls.transcript_feed().open(1, tx);
        room.live().await;
        let track = room.plays(Instant::now(), None).await;

        let muting = Instant::now();
        room.set_mic(false);
        until(|| !room.local.mic_sent(), "presence to say nothing is sent").await;
        assert!(!room.said_on());
        until(|| room.seen.ends_after(muting, &track) > 0, "the viewer to read an end").await;
        assert!(devices.is_open(0), "the device stays open");
        assert_eq!(room.controls.status(), MicStatus::Muted);
        assert_eq!(room.seen.offered(), std::slice::from_ref(&track), "the track stays offered");
        // What was being said when the mute came is sent as it lands: drain it.
        while rx.try_recv().is_ok() {}
        let muted = Instant::now();
        devices.talking.store(true, Ordering::SeqCst);
        tokio::time::sleep(Duration::from_millis(700)).await;
        devices.talking.store(false, Ordering::SeqCst);
        tokio::time::sleep(Duration::from_millis(700)).await;
        assert_eq!(room.seen.frames_after(muted + Duration::from_millis(50)), 0, "frames while muted");
        // The end comes as the mute lands, and nothing more while muted. It
        // was seen read twice within a millisecond, with the codec's drain
        // between: moq-audio's decoder, not a second mute.
        assert_eq!(room.seen.ends_after(muted + Duration::from_millis(50), &track), 0, "an end long after the mute");
        assert_eq!(room.controls.level(), 0.0, "the meter heard a muted microphone");
        assert!(!room.controls.talked(), "the dot lit while muted");
        assert!(rx.try_recv().is_err(), "transcribed while muted");
        assert!(!room.said_on(), "said on while muted");

        // Talking straight through the unmute: nothing from before it goes out.
        devices.talking.store(true, Ordering::SeqCst);
        tokio::time::sleep(Duration::from_millis(100)).await;
        let unmuted = Instant::now();
        let unmuted_at = room.catalog.clock().now().as_micros().unwrap() as u64;
        room.set_mic(true);
        until(|| room.seen.frames_after(unmuted) > 0, "frames again after the unmute").await;
        let (again, _, stamp) = room.seen.first_after(unmuted, None).unwrap();
        assert_eq!(again, track, "the same track");
        assert_eq!(room.seen.offered(), std::slice::from_ref(&track));
        assert_eq!(devices.opened(), 1, "the same capture");
        assert!(stamp + 2_000 >= unmuted_at, "audio from {} us before the unmute went out", unmuted_at - stamp);
        room.live().await;
        until(|| room.controls.talked(), "our dot again").await;
        assert_eq!(room.seen.players.load(Ordering::SeqCst), 1, "the viewer played one track throughout");
    }

    /// Kept open, a mute and unmute faster than the owner looks is still a
    /// mute: the viewer reads an end, and the track goes on.
    #[tokio::test(flavor = "multi_thread")]
    async fn kept_open_a_mute_too_quick_to_see_still_ends_the_audio() {
        let devices = Arc::new(Devices::default());
        let controls = Arc::new(Controls::default());
        controls.set_keep_open(true);
        let room = Room::start(controls, devices.clone()).await;
        room.live().await;
        let track = room.plays(Instant::now(), None).await;
        let muting = Instant::now();
        room.set_mic(false);
        room.set_mic(true);
        until(|| room.seen.ends_after(muting, &track) > 0, "the viewer to read an end").await;
        let after = Instant::now();
        until(|| room.seen.frames_after(after) > 0, "frames again").await;
        assert_eq!(room.seen.first_after(after, None).unwrap().0, track);
        room.live().await;
    }

    /// Unmuted with nobody subscribed, the microphone is encoded and live
    /// all the same: moq-audio's capture publications wait for a subscriber
    /// by default, and ours must not.
    #[tokio::test(flavor = "multi_thread")]
    async fn live_with_nobody_listening() {
        let devices = Arc::new(Devices::default());
        let controls = Arc::new(Controls::default());
        let origin = moq_tokio::origin::spawn();
        let route = origin.route("me", moq_net::origin::RouteOptions::hidden()).unwrap();
        let mut broadcast = route.broadcast().clone();
        let catalog = super::super::fresh::catalog(&mut broadcast).unwrap();
        let local = Arc::new(PeerStats::default());
        local.set_mic(true);
        let _microphone = start(
            controls.clone(),
            Call {
                broadcast,
                catalog,
                bandwidth: moq_net::bandwidth::Allocator::unlimited(),
                canceller: None,
                local: Some(local.clone()),
            },
            devices.open(),
        );
        let _feeding = devices.feed();
        until(|| controls.status() == MicStatus::Live, "live with no subscriber").await;
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(controls.status(), MicStatus::Live, "waiting for a subscriber");
        assert!(local.mic_sent());
        drop(route);
    }

    /// Another input mid-call: the old device closes before the new one
    /// opens, and the new one is a new track the viewer plays.
    #[tokio::test(flavor = "multi_thread")]
    async fn another_input_is_a_new_capture_and_a_new_track() {
        let devices = Arc::new(Devices::default());
        let room = Room::start(Arc::default(), devices.clone()).await;
        room.live().await;
        let first = room.plays(Instant::now(), None).await;
        let switched = Instant::now();
        room.controls.set_device(Some("usb".into()));
        let second = room.plays(switched, Some(&first)).await;
        assert_ne!(second, first);
        assert_eq!(devices.opened(), 2);
        assert!(!devices.is_open(0));
        assert_eq!(devices.opened.lock().unwrap()[1].0.as_deref(), Some("usb"));
        room.live().await;
    }

    /// A device that will not open: failed, said off, never retried on its
    /// own, and tried again at the next unmute and at a choice of input. One
    /// that fails mid-call is the same.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_device_that_fails_is_tried_again_at_the_next_unmute_or_input() {
        let devices = Arc::new(Devices::default());
        devices.refuse.store(true, Ordering::SeqCst);
        let room = Room::start(Arc::default(), devices.clone()).await;
        until(|| room.controls.status() == MicStatus::Failed, "failed").await;
        assert!(!room.said_on());
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(devices.attempts.load(Ordering::SeqCst), 1, "retried on its own");

        devices.refuse.store(false, Ordering::SeqCst);
        room.set_mic(false);
        assert_eq!(room.controls.status(), MicStatus::Muted);
        room.set_mic(true);
        room.live().await;
        room.plays(Instant::now(), None).await;

        // Fails while live: every consumer ends with it.
        devices.opened.lock().unwrap()[0].1.fail(moq_audio::Error::Capture("unplugged (a test's)".into()));
        until(|| room.controls.status() == MicStatus::Failed, "failed mid-call").await;
        assert!(!room.said_on());
        until(|| room.seen.offered().is_empty(), "the rendition to leave the catalog").await;

        let attempts = devices.attempts.load(Ordering::SeqCst);
        room.controls.set_device(Some("usb".into()));
        room.live().await;
        assert_eq!(devices.attempts.load(Ordering::SeqCst), attempts + 1);
    }

    /// The end of the call closes everything and says nothing is sent.
    #[tokio::test(flavor = "multi_thread")]
    async fn ending_the_call_closes_everything() {
        let devices = Arc::new(Devices::default());
        let mut room = Room::start(Arc::default(), devices.clone()).await;
        room.live().await;
        room.plays(Instant::now(), None).await;
        drop(room.microphone.take());
        until(|| !devices.any_open(), "the device to close").await;
        until(|| room.controls.status() == MicStatus::Idle, "idle").await;
        assert!(!room.local.mic_sent());
        until(|| room.seen.offered().is_empty(), "the rendition to leave the catalog").await;
    }

    /// Transcription needs nothing of its own: muted is closed, and nothing
    /// is captured; kept open it is captured and heard by nothing; unmuted
    /// it is transcribed, alone in the room.
    #[tokio::test(flavor = "multi_thread")]
    async fn transcribing_while_muted_captures_nothing_unless_kept_open() {
        let devices = Arc::new(Devices::default());
        let controls = Arc::new(Controls::default());
        let (tx, rx) = std::sync::mpsc::sync_channel(8);
        controls.transcript_feed().open(1, tx);
        controls.set_enabled(false);
        let room = Room::start(controls, devices.clone()).await;
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(devices.attempts.load(Ordering::SeqCst), 0, "a muted call opened the device");

        room.controls.set_keep_open(true);
        until(|| devices.opened() == 1, "the device kept open").await;
        devices.talking.store(true, Ordering::SeqCst);
        tokio::time::sleep(Duration::from_millis(700)).await;
        devices.talking.store(false, Ordering::SeqCst);
        tokio::time::sleep(Duration::from_millis(1_200)).await;
        assert!(rx.try_recv().is_err(), "transcribed while muted");
        assert!(!room.controls.talked());

        room.set_mic(true);
        room.live().await;
        devices.talking.store(true, Ordering::SeqCst);
        tokio::time::sleep(Duration::from_millis(700)).await;
        devices.talking.store(false, Ordering::SeqCst);
        let piece = tokio::task::spawn_blocking(move || rx.recv_timeout(PATIENCE)).await.unwrap();
        assert_eq!(piece.expect("transcribed once unmuted").speaker, crate::transcribe::feed::Speaker::Me);
    }

    /// Turning "keep open" off while muted closes the device.
    #[tokio::test(flavor = "multi_thread")]
    async fn keep_open_turned_off_while_muted_closes_the_device() {
        let devices = Arc::new(Devices::default());
        let controls = Arc::new(Controls::default());
        controls.set_keep_open(true);
        controls.set_enabled(false);
        let room = Room::start(controls, devices.clone()).await;
        until(|| devices.opened() == 1, "the device kept open").await;
        assert!(!room.said_on());
        room.controls.set_keep_open(false);
        until(|| !devices.is_open(0), "the device to close").await;
    }

    /// Every log line, for the relay test's count of what a viewer says.
    #[derive(Clone, Default)]
    struct Lines(Arc<Mutex<Vec<u8>>>);

    impl std::io::Write for Lines {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl Lines {
        fn take(&self) -> String {
            String::from_utf8_lossy(&std::mem::take(&mut *self.0.lock().unwrap())).into_owned()
        }
    }

    /// Ten mutes and unmutes over our relay (`VDR_TEST_RELAY_BIN`, a
    /// `vdr-relay`), the viewer on a session of its own: how long after each
    /// unmute it decodes the new track, whether it was offered the audio
    /// while muted, and what it logged per mute. Prints the figures; fails
    /// on a viewer that never plays the new track, plays audio while we are
    /// muted, or says a lost read. Run with `--ignored --nocapture`.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore]
    async fn on_our_relay_ten_mutes_are_ten_new_tracks_a_viewer_plays() {
        let Some(relay) = super::super::routes::Binary::start(16140) else {
            eprintln!("VDR_TEST_RELAY_BIN is not set; nothing to run");
            return;
        };
        let lines = Lines::default();
        let writer = lines.clone();
        let _ = tracing_subscriber::fmt()
            .with_env_filter("vdr=debug")
            .with_writer(move || writer.clone())
            .with_ansi(false)
            .try_init();
        tokio::time::sleep(Duration::from_secs(1)).await;

        let out = moq_tokio::origin::spawn();
        let route = out.route("me", moq_net::origin::RouteOptions::hidden()).unwrap();
        let mut broadcast = route.broadcast().clone();
        let catalog = super::super::fresh::catalog(&mut broadcast).unwrap();
        route.announce().unwrap();
        let _sending = super::super::routes::established(super::super::routes::client().with_publisher(&out).connect(relay.url())).await;

        let devices = Arc::new(Devices::default());
        let _feeding = devices.feed();
        let controls = Arc::new(Controls::default());
        let local = Arc::new(PeerStats::default());
        let _microphone = start(
            controls.clone(),
            Call {
                broadcast: broadcast.clone(),
                catalog,
                bandwidth: moq_net::bandwidth::Allocator::unlimited(),
                canceller: None,
                local: Some(local.clone()),
            },
            devices.open(),
        );

        let inbound = super::super::testing::relaying();
        let _viewing = super::super::routes::established(super::super::routes::client().with_subscriber(inbound.clone()).connect(relay.url())).await;
        let reading = tokio::time::timeout(PATIENCE, super::super::testing::served(&inbound.consume(), "me"))
            .await
            .expect("served in time")
            .expect("served");
        let seen = Seen::default();
        let asking = Asking { inbound: inbound.consume(), path: "me".into() };
        let viewer = tokio::spawn(follow::follow(Some(asking), reading, "me".into(), Viewer(seen.clone())));

        until(|| seen.first_after(Instant::now() - PATIENCE, None).is_some(), "the first track").await;
        let mut track = seen.first_after(Instant::now() - PATIENCE, None).unwrap().0;
        tokio::time::sleep(Duration::from_millis(500)).await;
        lines.take();
        let mut delays = Vec::new();
        let mut said = Vec::new();
        for round in 0..10 {
            controls.set_enabled(false);
            local.set_mic(false);
            let muted = Instant::now();
            assert!(!(local.mic_on() && local.mic_sent()), "round {round}: said on while muted");
            until(|| seen.offered().is_empty(), "the rendition to leave the viewer's catalog").await;
            let gone = muted.elapsed();
            tokio::time::sleep(Duration::from_millis(1_000)).await;
            let late = seen.frames_after(muted + Duration::from_millis(200));
            assert_eq!(late, 0, "round {round}: {late} frames reached the viewer while muted");

            let unmuted = Instant::now();
            controls.set_enabled(true);
            local.set_mic(true);
            until(|| seen.first_after(unmuted, Some(&track)).is_some(), "the viewer to play the new track").await;
            let (next, at, _) = seen.first_after(unmuted, Some(&track)).unwrap();
            assert_ne!(next, track);
            until(|| local.mic_on() && local.mic_sent(), "said on again").await;
            delays.push((gone, at - unmuted));
            track = next;
            tokio::time::sleep(Duration::from_millis(1_000)).await;
            let logged = lines.take();
            let viewer_lines: Vec<String> = logged
                .lines()
                .filter(|line| line.contains("vdr::net::follow") || line.contains("vdr::net::audio"))
                .map(str::to_string)
                .collect();
            said.push(viewer_lines);
        }
        viewer.abort();
        for (round, ((gone, back), lines)) in delays.iter().zip(&said).enumerate() {
            eprintln!(
                "round {round}: rendition gone from the viewer's catalog {} ms after the mute, new track decoded {} ms after the unmute, {} viewer line(s)",
                gone.as_millis(),
                back.as_millis(),
                lines.len()
            );
            for line in lines {
                eprintln!("    {line}");
            }
        }
        eprintln!("players started: {}", seen.players.load(Ordering::SeqCst));
        for (round, lines) in said.iter().enumerate() {
            assert!(
                !lines.iter().any(|line| line.contains("asking again") || line.contains("lost me")),
                "round {round}: the viewer said a lost read: {lines:?}"
            );
        }
    }
}
