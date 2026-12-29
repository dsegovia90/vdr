//! The audio half of a call: a microphone out, every other participant's voice in.
//!
//! Each peer gets a sink of their own on one shared playback engine, which mixes
//! them into a single device stream. That single mix is also what the echo
//! canceller subtracts, so one canceller covers everyone in the room.
//!
//! Deliberately **not** a parallel of the video path, and the difference is the
//! whole design. Video is newest-wins from end to end: the capture tap keeps one
//! frame and overwrites it, and the decoder skips a stalled group the instant a
//! newer one exists, because a dropped frame is invisible. Neither is true of
//! audio. A dropped buffer is audible, so playout wants the *next* samples
//! rather than the freshest, and it wants a little padding to ride out jitter.
//!
//! The two streams are otherwise independent: they share a broadcast and a
//! catalog, but nothing aligns them, and no presentation timestamp is consulted
//! on the way out. Audio plays at the pace the output device pulls it and video
//! paints whenever a frame lands.
//!
//! Most of the hard part is not ours. `moq-audio` ships the jitter buffer, the
//! capture and its encoder, and the echo canceller; when our microphone is
//! open and published is `microphone.rs`'s.
//! What it does **not** do is correct drift: its sink resamples at a fixed
//! ratio, so a peer whose microphone runs fast against our speaker builds up
//! delay -- as does every network stall's backlog -- that only the sink's
//! overflow at about 2.3 s would ever drop. That is why `audio::catchup` sits
//! between the decoder and the sink. The rest here is wiring and the handful of
//! settings whose defaults are wrong for a call.

use std::sync::Arc;
use std::time::Duration;

use moq_audio::{decode, playback};

use crate::audio::boost::{self, Boost};
use crate::audio::catchup::{self, Catchup, Outcome};
use crate::audio::{Controls, Speaking, Speech, Talking, loudness};
use crate::transcribe::feed::{in_our_room, Tap};

/// How far ahead newer audio has to be before a stalled group is abandoned.
///
/// **This has to be set.** The default is `None`, which moq-mux reads as zero
/// and so skips as aggressively as it can -- correct for video, wrong here.
///
/// It is a *skip threshold*, not a playout delay: it costs nothing in the
/// steady state and only bounds how far behind live the consumer will chase a
/// group that has stalled. The padding that actually rides out jitter is the
/// sink's: `playback::Input::latency`, whose 50 ms default we leave alone.
/// Catch-up's thresholds are measured against that depth, so changing it moves
/// them.
const LATENCY_MAX: Duration = Duration::from_millis(200);

/// How many decoded audio frames between rate reports.
///
/// 20 ms a frame, so this is one line every ten seconds -- rarer than the video
/// counters on purpose, because audio arriving at all is the interesting bit and
/// its rate is fixed by the codec rather than by a camera.
const REPORT_EVERY: u32 = 500;

/// Opens the output the user chose, and registers it with `controls` so a
/// choice made mid-call can move it.
///
/// A chosen device that will not open -- unplugged since it was picked -- falls
/// back to the system default with a warning, never to silence. `None` rather
/// than an error when nothing opens at all: a machine with no usable output
/// should still carry a call. The peer simply cannot be heard, which the log
/// says once.
pub(super) async fn open_playback(controls: &Controls) -> Option<playback::Engine> {
    let chosen = controls.output();
    let mut config = playback::Config::default();
    config.device = chosen.clone();
    let (opened, device) = match playback::Engine::open(config).await {
        Err(error) if chosen.is_some() => {
            tracing::warn!("[audio] could not open output {chosen:?}, using the system default: {error:#}");
            (playback::Engine::open(playback::Config::default()).await, None)
        }
        opened => (opened, chosen),
    };
    let engine = match opened {
        Ok(engine) => {
            tracing::info!("[audio] playing through {}", device.as_deref().unwrap_or("the system default output"));
            Some(engine)
        }
        Err(error) => {
            tracing::warn!("[audio] no output device, so the peer will be silent: {error:#}");
            None
        }
    };
    controls.attach_output(engine.as_ref());
    engine
}

/// The call's echo canceller, from the engine playing the call: cancelling
/// an echo means subtracting what that speaker emitted. Its defaults turn on
/// noise suppression and automatic gain too, what a browser gives a call,
/// and cost up to 10 ms of capture latency.
///
/// One per call: the engine refuses a second, and each capture of the call
/// (every unmute and every input) attaches to this one in turn, which keeps
/// its adapted filter across a reopen at the same format (read in
/// moq-audio 0.22.4's `aec.rs`). With no engine there is nothing to cancel,
/// and the microphone goes out plain.
pub(super) fn canceller(engine: Option<&playback::Engine>) -> Option<moq_audio::aec::Control> {
    let Some(engine) = engine else {
        tracing::warn!("[audio] no output device, so nothing to cancel and nothing to cancel it against");
        return None;
    };
    match engine.canceller(moq_audio::aec::Config::default()) {
        Ok(control) => Some(control),
        Err(error) => {
            tracing::warn!("[audio] no echo cancellation: {error:#}");
            None
        }
    }
}

/// Logs how well our echo canceller is doing, every few seconds, and keeps the
/// latest numbers in `metrics` for the stats file.
///
/// **The canceller grades itself** (sonora's statistics): how much echo it
/// removes (ERLE), how loud the echo was to begin with (ERL), where it thinks
/// the echo sits in time, and how likely some got through. A call with echo
/// then says whose machine fails to cancel and why, rather than leaving it to
/// guesswork. Runs until the call aborts it.
pub(super) async fn report_aec(
    canceller: moq_audio::aec::Control,
    metrics: Option<Arc<super::Metrics>>,
) {
    let mut ticker = tokio::time::interval(AEC_REPORT_EVERY);
    loop {
        ticker.tick().await;
        // None until a microphone has been processed, while cancellation is
        // off, and while no microphone is open: nothing to say then.
        let Some(stats) = canceller.statistics() else { continue };
        let snapshot = super::metrics::AecStats::new(&stats, None);
        tracing::info!("[aec] {snapshot}");
        if let Some(metrics) = &metrics {
            metrics.set_aec(snapshot);
        }
    }
}

/// How often the echo canceller's numbers are logged. Often enough to see it
/// settle after a join, rare enough not to drown the log.
const AEC_REPORT_EVERY: Duration = Duration::from_secs(5);

/// What decides how loud a peer outside our subroom is: where we are, and the
/// volume chosen for everyone who is somewhere else.
#[derive(Clone)]
pub(super) struct Rooms {
    /// Ourselves, whose `room()` is the subroom we are in.
    pub local: Arc<super::PeerStats>,
    /// Holds the out-of-room volume and its mute.
    pub controls: Arc<Controls>,
}

/// Waits for one peer's audio rendition, decodes it, and plays it, for as
/// long as they are here: across changes of route and a rendition that
/// changes (see `follow`). Without `asking` (the loopback), a read that ends
/// is the end.
///
/// Runs until the peer leaves, which aborts it. Every failure is *for this
/// peer's audio only* and says so in the log rather than propagating: the
/// call keeps its video.
///
/// `engine` is a clone of the call's one engine -- clones share the device and
/// its mix -- so several of these run at once, one per peer.
pub(super) async fn subscribe(
    asking: Option<super::follow::Asking>,
    broadcast: moq_net::broadcast::Consumer,
    peer: String,
    engine: playback::Engine,
    // Their tile's talking dot, the audio counters for the stats file, and
    // the subroom they say they are in.
    stats: Arc<super::PeerStats>,
    // `None` plays them at full volume always: the loopback has no presence,
    // so no room to be outside of, and is ourselves, so no volume set for us.
    rooms: Option<Rooms>,
    // The loopback's `--audio-stall`: hold decoded audio back this long, once.
    stall: Option<Duration>,
) {
    let voice = Voice {
        peer: peer.clone(),
        engine,
        stats,
        rooms,
        stall,
    };
    super::follow::follow(asking, broadcast, peer, voice).await;
}

/// A peer's voice, as `follow` plays it. **Each player is a new listener**:
/// its own decoder and its own sink, filled to the sink's padding before it
/// plays, so a voice picked up again after a change of route is buffered as
/// at the start of a call, never stitched onto the old sink's backlog.
struct Voice {
    peer: String,
    engine: playback::Engine,
    stats: Arc<super::PeerStats>,
    rooms: Option<Rooms>,
    stall: Option<Duration>,
}

impl super::follow::Reader for Voice {
    const WHAT: &'static str = "audio";

    fn pick(&self, catalog: &super::follow::Catalog) -> Option<super::follow::Rendition> {
        catalog
            .audio
            .renditions
            .iter()
            .next()
            .map(|(name, config)| super::follow::Rendition::new(name, config))
    }

    fn heard(&mut self, first: bool, offered: bool) {
        if first && !offered {
            tracing::debug!("[audio] {} has no audio rendition yet; waiting", self.peer);
        }
    }

    fn play(
        &mut self,
        broadcast: &moq_net::broadcast::Consumer,
        catalog: &super::follow::Catalog,
        rendition: &super::follow::Rendition,
    ) -> super::follow::Playing {
        let config = catalog.audio.renditions.get(&rendition.name).cloned();
        let broadcast = broadcast.clone();
        let name = rendition.name.clone();
        let (peer, engine, stats, rooms) = (self.peer.clone(), self.engine.clone(), self.stats.clone(), self.rooms.clone());
        // Once per subscriber, as it always was.
        let stall = self.stall.take();
        Box::pin(async move {
            let Some(config) = config else { return super::follow::Played::Failed };
            let consumer = match decode::Consumer::new(&broadcast, &config, &name, decode_config()).await {
                Ok(consumer) => consumer,
                // The broadcast went from under it: asked for again.
                Err(moq_audio::Error::Net(error)) => {
                    tracing::debug!("[audio] could not subscribe to {peer}'s audio: {error:#}");
                    return super::follow::Played::Lost;
                }
                Err(error) => {
                    tracing::error!("[audio] no decoder for {peer}'s audio: {error:#}");
                    return super::follow::Played::Failed;
                }
            };
            play(consumer, peer, engine, stats, rooms, stall).await
        })
    }
}

/// Plays one decoded audio track into a sink of its own until the track ends.
async fn play(
    mut consumer: decode::Consumer,
    peer: String,
    engine: playback::Engine,
    stats: Arc<super::PeerStats>,
    rooms: Option<Rooms>,
    stall: Option<Duration>,
) -> super::follow::Played {
    let mut input = playback::Input::default();
    input.format = moq_audio::Format::F32;
    input.sample_rate = consumer.sample_rate();
    input.layout = consumer.layout();
    // Kept: a skip to live opens a fresh sink with the same input.
    let mut sink = match engine.sink(input.clone()) {
        Ok(sink) => sink,
        Err(error) => {
            tracing::error!("[audio] could not add {peer} to the mix: {error:#}");
            return super::follow::Played::Failed;
        }
    };
    let rate = consumer.sample_rate();
    let channels = consumer.layout().channels() as usize;
    tracing::info!("[audio] playing {peer} at {rate} Hz, {channels} channel(s)");

    let mut warned = false;
    let mut decoded = 0u32;
    let mut since = std::time::Instant::now();
    let mut talking = Talking::default();
    // Theirs alone, and new with each listener, like the sink.
    let mut speech = Speech::new(rate, channels);
    // Released when this task ends *or is aborted*, which is how a peer leaving
    // mid-word stops counting as someone talking.
    let mut speaking = Speaking::new(stats.talking_flag());
    // What they say, for the transcript while it is on: new with each
    // listener, like the detector, and a drop guard like `speaking`, so what
    // was open when they left is still sent. None for the loopback, which is
    // ourselves and has our microphone's own tap.
    let mut transcript = rooms
        .as_ref()
        .map(|rooms| Tap::peer(rooms.controls.transcript_feed(), peer.clone(), stats.clone()));
    // When the last frame came, to spot a gap a listener would hear.
    let mut last_frame: Option<std::time::Instant> = None;
    // The sink's own default. A peer already outside our subroom is turned down
    // below before their first frame is written.
    let mut volume = 1.0f32;
    // What the sink's volume cannot do: above 100%, applied to the samples.
    let mut booster = Boost::new(rate);

    let enabled = !crate::args::Args::get().no_catchup;
    let mut catchup = Catchup::new(rate, channels, enabled);
    // Reused for every block, so the decode loop allocates nothing new.
    let mut samples: Vec<f32> = Vec::new();
    let mut bytes: Vec<u8> = Vec::new();
    // Until a sink has accepted its first samples its buffer is empty because
    // nothing has played yet, not because playback went dry.
    let mut fresh = true;
    let mut audio_late = super::metrics::Lateness::default();
    let mut report = Window::new();
    let mut snapshot = Window::new();
    let mut overflow_frames = 0u64;
    let mut discarded = Duration::ZERO;
    // The depth our last write should have left, and when: what the next read
    // is checked against for the sink's own discard.
    let mut expected: Option<(Duration, std::time::Instant)> = None;
    let mut stall = stall;
    let mut first_frame: Option<std::time::Instant> = None;
    // Frames read during the loopback's stall, played as one burst after it.
    let mut held: std::collections::VecDeque<moq_audio::Frame> = std::collections::VecDeque::new();

    loop {
        let frame = match held.pop_front() {
            Some(frame) => frame,
            None => match next_frame(&mut consumer).await {
                Ok(Some(frame)) => frame,
                _ => break,
            },
        };
        stats.audio_frame();
        let now = std::time::Instant::now();
        let first = *first_frame.get_or_insert(now);
        if last_frame.is_some_and(|last| now - last > super::metrics::AUDIO_GAP) {
            stats.audio_gap();
            report.gaps += 1;
        }
        // Read once, before the write, which is the low point of each cycle:
        // what catch-up steers by, and the dry check below.
        let depth = sink.buffered();
        // Checked before this frame refills it: an empty buffer with frames
        // still arriving is playback that went silent while it should not have.
        // moq-audio counts no underruns itself, so this is the closest there is.
        // Not before the first write lands, or that read as one dropout per
        // stream.
        if !fresh && depth.is_zero() {
            stats.audio_ran_dry();
        }
        // **The sink's overflow discard happens on the device's side**, inside
        // its read, so no write ever reports it: a write is refused only when
        // the ring is completely full. It shows instead as the depth falling
        // far further than playing out since the last write explains.
        if let Some((left, at)) = expected {
            let should_be = left.saturating_sub(now - at);
            if should_be > depth + DISCARD_MIN {
                let lost = should_be - depth;
                discarded += lost;
                report.discarded += lost;
            }
        }
        last_frame = Some(now);
        let rms = loudness(&frame.data);
        // The decoder emits little-endian `f32`, which is what the sink takes.
        samples.clear();
        samples.extend(frame.data.as_chunks::<4>().0.iter().map(|chunk| f32::from_le_bytes(*chunk)));
        // Fed every frame, quiet or not, so the detector's sense of what came
        // before stays continuous.
        speaking.set(talking.hear(speech.hear(&samples)));
        // Read once per frame, like the volume below and for it: whether they
        // are in the room we are in *now*, so a move by either of us lands on
        // the next frame with no event to lose.
        let here = rooms
            .as_ref()
            .is_none_or(|rooms| in_our_room(stats.room().as_deref(), rooms.local.room().as_deref()));
        // Beside the dot and before every volume, subroom or boost below:
        // the transcript hears what they sent, however loud we play them.
        // Only while they are in our room: what they say in another subroom
        // was not said to us (see `transcribe::feed`).
        if let Some(transcript) = &mut transcript {
            if here {
                transcript.hear(&samples, rate, channels, std::time::SystemTime::now());
            } else {
                transcript.elsewhere();
            }
        }
        let late = audio_late.observe(frame.timestamp.as_micros().unwrap_or(0) as u64, super::metrics::wall_us());
        decoded += 1;
        if decoded == REPORT_EVERY {
            let elapsed = since.elapsed().as_secs_f32();
            if elapsed > 0.0 {
                tracing::debug!(
                    "[audio] {:.1} frames/s decoded from {peer}",
                    decoded as f32 / elapsed
                );
            }
            decoded = 0;
            since = std::time::Instant::now();
        }
        // **Derived on every frame, never set on a change.** The volume follows
        // from where they are and where we are *now*, so there is no "they
        // left" or "I joined" event whose loss could leave someone in another
        // subroom at full volume. Any change -- their presence, our click, the
        // slider, a reconnect -- lands on the next frame, about 20 ms later.
        // Applied after the talking check above, so their dot is unaffected,
        // and the quieter audio still goes into the mix the echo canceller
        // hears.
        // Our own volume for them multiplies the subroom's, and is read the
        // same way. Its part above 1 is a boost on the samples, below.
        let total = match &rooms {
            Some(rooms) => {
                let place = if here { 1.0 } else { rooms.controls.crosstalk_volume() };
                boost::total(place, rooms.controls.peer_volume(&peer))
            }
            None => 1.0,
        };
        let (wanted, gain) = boost::split(total);
        if wanted != volume {
            sink.control().set_volume(wanted);
            volume = wanted;
        }

        let silent = catchup::is_silent(rms, frame.activity);
        let outcome = catchup.process(&mut samples, depth, silent);
        // After catch-up, so its silence test and stretching see the voice
        // as sent; untouched at 100% and below.
        let boosted = !matches!(outcome, Outcome::Drop) && booster.apply(&mut samples, channels, gain);
        if boosted {
            bytes.clear();
            bytes.extend(samples.iter().flat_map(|sample| sample.to_le_bytes()));
        }
        let written = match outcome {
            // Idle: the decoder's own bytes, untouched.
            Outcome::Play { changed: false } if !boosted => Some(sink.write(&frame.data)),
            Outcome::Play { changed: true } if !boosted => {
                bytes.clear();
                bytes.extend(samples.iter().flat_map(|sample| sample.to_le_bytes()));
                Some(sink.write(&bytes))
            }
            Outcome::Play { .. } => Some(sink.write(&bytes)),
            Outcome::Drop => None,
            Outcome::SkipToLive => {
                tracing::warn!(
                    "[sync] {peer}: {} ms behind, skipped to live",
                    catchup.floor().as_millis()
                );
                // Faded out by the mixer's own ramp before the backlog goes,
                // and the fresh sink starts silent and ramps in, so the jump
                // makes no click.
                sink.control().set_volume(0.0);
                tokio::time::sleep(SKIP_FADE).await;
                match engine.sink(input.clone()) {
                    Ok(replacement) => {
                        sink = replacement;
                        sink.control().set_volume(volume);
                        catchup.skipped();
                        fresh = true;
                        expected = None;
                        // A fresh sink may refuse its first write, as every
                        // sink does before the device has read; that is not an
                        // overflow.
                        let first = if boosted { &bytes[..] } else { &frame.data[..] };
                        if let Ok(write) = sink.write(first) {
                            fresh = write.accepted_sample_frames == 0;
                        }
                        None
                    }
                    // Late is better than silent for the rest of the call:
                    // keep the old sink, turned back up, and let catch-up
                    // drain it.
                    Err(error) => {
                        tracing::warn!("[sync] {peer}: could not open a fresh sink, so not skipping: {error:#}");
                        sink.control().set_volume(volume);
                        catchup.skip_failed();
                        Some(sink.write(if boosted { &bytes[..] } else { &frame.data[..] }))
                    }
                }
            }
        };
        if let Outcome::Drop = outcome {
            expected = Some((depth, now));
        }
        match written {
            Some(Ok(write)) => {
                if write.accepted_sample_frames > 0 {
                    fresh = false;
                }
                let accepted = Duration::from_secs_f64(write.accepted_sample_frames as f64 / rate.max(1) as f64);
                expected = Some((depth + accepted, now));
                // An empty sink drops a write only before the device has read
                // from it. Anywhere else, a drop is the sink overflowing.
                if !depth.is_zero() {
                    let dropped = write.dropped_sample_frames as u64;
                    overflow_frames += dropped;
                    report.overflow_frames += dropped;
                }
            }
            Some(Err(error)) if !warned => {
                tracing::warn!("[audio] playback is dropping samples: {error:#}");
                warned = true;
            }
            Some(Err(_)) | None => {}
        }

        report.observe(depth);
        snapshot.observe(depth);
        let video_late = stats.video_late_ms();
        if now - report.since >= SYNC_REPORT_EVERY {
            let (min, last, max) = (report.min_ms(), report.last_ms(), report.max_ms());
            let removed = catchup.removed();
            let video = video_late.map_or("?".to_string(), |v| format!("+{v}"));
            // Their mouth to our ear, less video's own lateness: audio's
            // transit lateness plus the buffer above the sink's own 50 ms.
            let behind = video_late.map_or("?".to_string(), |v| {
                format!("{}", late as i64 + last as i64 - 50 - v as i64)
            });
            let speed = if enabled { format!("{:.2}x", catchup.rate()) } else { "off".to_string() };
            tracing::info!(
                "[sync] {peer}: buffered {min}/{last}/{max} ms (floor {}), audio late +{late} ms, \
                 video late {video} ms, audio behind video ≈{behind} ms, gaps {}, catch-up {speed}, \
                 removed {:.0}+{:.0} ms, skips {}, sink discarded {} ms, write overflow {} ms",
                catchup.floor().as_millis(),
                report.gaps,
                removed.voiced_ms,
                removed.silent_ms,
                catchup.skips(),
                report.discarded.as_millis(),
                report.overflow_frames * 1000 / rate.max(1) as u64,
            );
            report = Window::new();
        }
        if now - snapshot.since >= SNAPSHOT_EVERY {
            let removed = catchup.removed();
            stats.set_audio_sync(super::metrics::SyncSnapshot {
                buffered_ms: snapshot.last_ms(),
                buffered_min_ms: snapshot.min_ms(),
                buffered_max_ms: snapshot.max_ms(),
                floor_ms: catchup.floor().as_millis() as u32,
                late_ms: late,
                rate: catchup.rate(),
                removed_ms: (removed.voiced_ms + removed.silent_ms) as u32,
                skips: catchup.skips(),
                overflow_ms: (overflow_frames * 1000 / rate.max(1) as u64) as u32,
                discarded_ms: discarded.as_millis() as u32,
            });
            snapshot = Window::new();
        }

        // The loopback's stall. Held back *after* decoding: the track keeps
        // being read at its own pace, so nothing upstream -- the consumer's
        // age limit, the publisher's retention -- can expire the backlog,
        // and it lands whole, as one burst, when the hold ends.
        if let Some(hold) = stall {
            if now - first >= STALL_AFTER {
                tracing::info!("[sync] {peer}: holding audio back for {} ms", hold.as_millis());
                let until = std::time::Instant::now() + hold;
                while std::time::Instant::now() < until {
                    match next_frame(&mut consumer).await {
                        Ok(Some(frame)) => held.push_back(frame),
                        _ => break,
                    }
                }
                stall = None;
            }
        }
    }
    tracing::info!("[audio] {peer}'s audio track ended");
    super::follow::Played::Lost
}

/// How often a `[sync]` line is logged per peer. Often enough to see a drift
/// slope or a step within a minute, rare enough not to drown the log.
const SYNC_REPORT_EVERY: Duration = Duration::from_secs(5);

/// How often the stats file's sync numbers are refreshed: its own cadence.
const SNAPSHOT_EVERY: Duration = Duration::from_secs(1);

/// How long the old sink is given to fade out before it goes: three times the
/// mixer's 3 ms volume ramp.
const SKIP_FADE: Duration = Duration::from_millis(10);

/// A fall in depth this much beyond what playing out explains is the sink
/// discarding its backlog (at about 2.3 s), not jitter.
const DISCARD_MIN: Duration = Duration::from_millis(500);

/// How far into a peer's audio the loopback's `--audio-stall` holds it back.
const STALL_AFTER: Duration = Duration::from_secs(10);

/// The buffer depths seen over one reporting window.
struct Window {
    since: std::time::Instant,
    min: Duration,
    max: Duration,
    last: Duration,
    gaps: u32,
    overflow_frames: u64,
    discarded: Duration,
}

impl Window {
    fn new() -> Self {
        Self {
            since: std::time::Instant::now(),
            min: Duration::MAX,
            max: Duration::ZERO,
            last: Duration::ZERO,
            gaps: 0,
            overflow_frames: 0,
            discarded: Duration::ZERO,
        }
    }

    fn observe(&mut self, depth: Duration) {
        self.min = self.min.min(depth);
        self.max = self.max.max(depth);
        self.last = depth;
    }

    fn min_ms(&self) -> u32 {
        if self.min == Duration::MAX { 0 } else { self.min.as_millis() as u32 }
    }

    fn max_ms(&self) -> u32 {
        self.max.as_millis() as u32
    }

    fn last_ms(&self) -> u32 {
        self.last.as_millis() as u32
    }
}

/// The next decoded frame of a peer's voice.
///
/// A read can also say the stream has a gap or that the sender's encoder
/// ended. Both are passed over for now, so the sink plays what it has and
/// then runs dry, as it did on moq-audio 0.1; 0.22 can instead play comfort
/// noise from an end (`Sink::silence`, then `resume` before the next frame),
/// which waits until playback is reworked against its new sink.
async fn next_frame(consumer: &mut decode::Consumer) -> Result<Option<moq_audio::Frame>, moq_audio::Error> {
    loop {
        match consumer.read().await? {
            Some(decode::Read::Frame(frame)) => return Ok(Some(frame)),
            Some(_) => continue,
            None => return Ok(None),
        }
    }
}

/// The decoder settings, which differ from the defaults in two places.
///
/// Built field by field because [`decode::Options`] is `#[non_exhaustive]`, so
/// there is no struct literal to write. `delay.max` is what moq-audio once
/// called `latency_max` and then `max_age`, with the same trap: unset, it
/// skips a stalled group the moment a newer one exists.
///
/// **No measured playout delay (`estimate = false`, no `delay.min`).** This
/// is load-bearing for catch-up, whose thresholds were measured with nothing
/// between the decoder and the sink holding audio back; a jitter buffer of
/// the decoder's own on top of the sink's has not been measured against it.
/// Today the estimate would hold nothing anyway (read in moq-audio 0.22.4's
/// `decode/consumer.rs`): only a `backpressure` gate, which we never take,
/// holds a packet back (`admit`), and a subscription starting at the oldest
/// group (our `start`) states no minimum, whatever the estimate. Off, the
/// target is fixed at `delay.min`, zero, so taking a gate or a live start
/// later cannot quietly add one.
///
/// Catch-up (`audio::catchup`) was measured against moq-audio 0.1's sink,
/// which resampled at a fixed ratio; 0.22's stretches toward its own latency.
/// Whether the two now pull against each other has not been measured.
pub(super) fn decode_config() -> decode::Options {
    let mut options = decode::Options::default();
    options.delay.max = Some(LATENCY_MAX);
    options.estimate = false;
    options
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Catch-up assumes nothing before the sink holds audio back.
    #[test]
    fn the_decoder_holds_no_playout_delay_of_its_own() {
        let options = decode_config();
        assert!(!options.estimate);
        assert_eq!(options.delay.min, None);
        assert_eq!(options.delay.max, Some(LATENCY_MAX));
        assert_eq!(options.start, decode::Start::Oldest);
    }
}
