//! One person's audio cut into stretches of speech, for transcription.
//!
//! A speech model is run once per stretch of speech rather than over the
//! whole call: it costs nothing while nobody talks, and a model given a whole
//! turn does better than one given pieces. So each person's audio is cut
//! where they pause, using the same voice detector as the talking dot
//! ([`VoiceActivity`]), and handed on as 16 kHz mono, the rate the models
//! take, with the wall-clock time each stretch began.
//!
//! **No loudness floor here, unlike the dot.** Measured on meeting audio
//! recorded on headsets, which sits around -40 dBFS, the dot's floor dropped
//! quiet speech outright: transcribing what the detector and floor cut cost
//! 3.5 to 4.5 points of word error against whole utterances, and the
//! detector alone 0.5 to 2. The floor is there so the dot does not light for
//! a television in the next room; a transcript of that is a smaller harm than
//! missing what someone said quietly. This cutter, run on the same
//! recordings with the same model, scored 1.15, 3.98 and 16.15 against 1.20,
//! 4.28 and 15.51 for the measurements' own detector-only cutting (clean and
//! harder audiobook readings, meetings; one run each). On the meetings its
//! cuts landed within a frame of the other's, so that gap is a few
//! milliseconds tipping the model's guess, in both directions.
//!
//! **Audio is brought down to 16 kHz by the dot's own averaging**, shared
//! through [`VoiceActivity::frames`] rather than copied. Measured against a
//! proper sinc resampler, the word error moved by at most 0.6 points, either
//! way. Work happens in the detector's 16 ms frames; every rule below is
//! counted in them.
//!
//! **What comes out is bounded whatever goes in.** A cutter holds at most
//! [`MAX`] frames of a segment and [`PRE_ROLL`] frames before one, allocated
//! when it is made, and never more. Non-finite samples become silence before
//! the detector or a segment sees them. A gap in the audio ([`GAP`], or
//! [`Cutter::gap`]) ends the open segment instead of joining what came before
//! the hole to what came after.
//!
//! # Where the cutters go
//!
//! A cutter exists only while transcription is on, so nothing here costs
//! anything otherwise; both places hold an `Option<Cutter>`. Neither is wired
//! yet: what decides that transcription is on, and where segments are sent,
//! belong to the transcriber.
//!
//! - **A peer's voice**: in `net::audio`'s `play`, beside the talking dot's
//!   `speech.hear(&samples)`, with the same `samples` and the time they were
//!   read. That is before catch-up drops or stretches anything and before
//!   our volume or boost for them, so the transcript hears what they sent.
//!   Each listener (each read after a change of route) gets its own cutter,
//!   as it gets its own detector, so a bounce ends a segment by itself.
//!   **The flush must be a drop guard** (like `Speaking` there): a peer
//!   leaving aborts that task, so nothing after its loop runs, and the open
//!   segment would be lost. The guard calls [`Cutter::finish`] and sends
//!   what comes out.
//! - **Our own microphone**: in `audio::control`'s `OwnVoice`, beside its
//!   `Speech`, under the same `try_lock`, which is after echo cancellation.
//!   Its `silence` (the input closed) calls [`Cutter::gap`]; a buffer of
//!   another shape ([`Cutter::fits`]) finishes the cutter and needs a new
//!   one. **That runs on the capture driver's thread, which must not wait.**
//!   Sending a finished segment must therefore never block: a bounded channel
//!   with `try_send`, the segment dropped and counted if the transcriber is
//!   that far behind. A cutter allocates about a megabyte when made, so it is
//!   best made off that thread and handed in when transcription is turned
//!   on; after that it allocates once per finished segment (its copy of the
//!   samples), never per buffer. If that ever shows in capture timing, the
//!   tap can instead hand the 16 kHz frames to another thread and run the
//!   cutter there.

use std::collections::VecDeque;
use std::time::{Duration, SystemTime};

use earshot::{FRAME_SIZE, SAMPLE_RATE};

use super::voice::{span, VoiceActivity};

/// Samples per second in a segment.
const RATE: usize = SAMPLE_RATE;

/// How long one detector frame lasts: 16 ms.
const FRAME: Duration = Duration::from_micros((FRAME_SIZE * 1_000_000 / RATE) as u64);

/// Whole detector frames covering `ms`, rounded up.
const fn frames(ms: usize) -> usize {
    (ms * RATE).div_ceil(1_000 * FRAME_SIZE)
}

/// Frames kept from before the first voiced one: 304 ms.
///
/// **The detector answers late**: two to three frames after a word starts,
/// and its gate wants two voiced frames in a row on top. Without this the
/// first consonant of every segment is lost. Never reaches back into the
/// segment before, because audio in two segments is transcribed twice.
/// Measured: 300 ms is the value the speech measurements used throughout,
/// tuned only as part of the whole cutter, not on its own.
const PRE_ROLL: usize = frames(300);

/// Frames without a voice that end a segment: 608 ms.
///
/// Longer than a breath inside a sentence, so a sentence stays whole, and
/// short enough that text follows a turn within about a second. The quiet is
/// kept at the segment's end, where it costs the model little. Measured, as
/// for [`PRE_ROLL`]: the value the speech measurements used.
const PAUSE: usize = frames(600);

/// Voiced frames a segment needs to be handed on: 32 ms.
///
/// **Short real words are voiced for only a few frames.** Measured on 144
/// meeting clips under a second ("yeah", "no", "yep", "'kay"...): four frames
/// lost five of them that two did not, three of which the model transcribes
/// right when given the clip, and spared it only two of four typing bursts.
/// Two lost nothing against no minimum at all, so it is a floor against a
/// single stray frame, not a filter. Words a model invents from a cough or a
/// key are the transcriber's to catch, by their text.
const MIN_VOICED: usize = 2;

/// Length after which a shorter pause ends a segment: 10 s.
///
/// A long turn would otherwise arrive as text only when it ends. From here
/// a pause the length of a gap between sentences ([`SHORT_PAUSE`]) is
/// enough. Measured with [`MAX`] against cutting only at 30 s: on audiobook
/// readings, where a quarter of segments ran past ten seconds, the word
/// error was no worse (1.15 against 1.25 and 3.98 against 4.03, one run
/// each); meeting turns never got this long.
const SOFT_MAX: usize = frames(10_000);

/// The shorter pause that ends a segment past [`SOFT_MAX`]: 208 ms. A
/// guess, only measured together with [`SOFT_MAX`].
const SHORT_PAUSE: usize = frames(200);

/// The longest a segment gets: 15 s, about 960 KB of samples.
///
/// Someone talking without a [`SHORT_PAUSE`] for five seconds past
/// [`SOFT_MAX`] is cut anyway, at the quietest point since [`SOFT_MAX`]
/// ([`Cut::quietest`]), and the rest begins the next segment. It also bounds
/// what a cutter holds. Measured with [`SOFT_MAX`], above.
const MAX: usize = frames(15_000);

/// Frames either side of each candidate counted in its loudness, when
/// choosing where to cut a long segment.
///
/// One frame is 16 ms, shorter than many sounds inside a word (the closure
/// of a "t", say), so the quietest single frame can sit inside a word. Three
/// together, 48 ms, are quiet mostly between words (inferred, not measured).
const QUIET_SPAN: usize = 1;

/// Time between two stretches of audio, beyond what the second one lasts,
/// that counts as a hole in the audio rather than late delivery.
///
/// A peer's audio comes over the network in bursts, so stretches a few
/// hundred milliseconds late are ordinary and lose nothing; joining across
/// them is right. A second is past that, and past [`PAUSE`], so a segment
/// left open across it would have ended anyway had the audio been there.
/// A guess.
const GAP: Duration = Duration::from_secs(1);

/// A stretch of one person's speech.
#[allow(dead_code)] // Read by the transcriber, which is not here yet.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Segment {
    /// When its first sample was heard, pre-roll included, by the clock
    /// passed to [`Cutter::push`].
    pub(crate) started: SystemTime,
    /// How long it lasts; the length of `samples` at 16 kHz.
    pub(crate) length: Duration,
    /// Mono at 16 kHz, every sample finite.
    pub(crate) samples: Vec<f32>,
}

/// One person's cutter, fed their audio as it arrives.
///
/// Made when transcription is turned on and dropped when it is turned off;
/// it holds everything it will ever need from the start.
// Its caller, the transcriber's taps, arrives with the transcriber.
#[allow(dead_code)]
pub(crate) struct Cutter {
    voice: VoiceActivity,
    cut: Cut,
    rate: u32,
    channels: usize,
    /// When the last stretch arrived, to see a hole in the audio.
    last: Option<SystemTime>,
}

#[allow(dead_code)]
impl Cutter {
    /// For audio at `rate` Hz with `channels` interleaved channels.
    pub(crate) fn new(rate: u32, channels: usize) -> Self {
        Self { voice: VoiceActivity::new(rate, channels), cut: Cut::new(), rate, channels, last: None }
    }

    /// Whether this was made for audio of this shape.
    pub(crate) fn fits(&self, rate: u32, channels: usize) -> bool {
        self.rate == rate && self.channels == channels
    }

    /// Takes one stretch of interleaved samples, of any length, which
    /// finished arriving at `at`, and hands `out` every segment it completes.
    pub(crate) fn push(&mut self, samples: &[f32], at: SystemTime, mut out: impl FnMut(Segment)) {
        let length = span(samples.len(), self.rate, self.channels);
        let late = self.last.and_then(|last| at.duration_since(last).ok());
        if late.is_some_and(|since| since.saturating_sub(length) > GAP) {
            self.gap(&mut out);
        }
        self.last = Some(at);
        let begun = at.checked_sub(length).unwrap_or(at);
        let Self { voice, cut, .. } = self;
        let mut offset = Duration::ZERO;
        voice.frames(samples, |frame, voiced| {
            let when = begun.checked_add(offset).unwrap_or(begun);
            cut.frame(frame, voiced, when, &mut out);
            offset += FRAME;
        });
    }

    /// The audio stopped, or what comes next does not follow on from what
    /// came before: a stall, a change of input, a microphone reopened. Ends
    /// the open segment, and listens to what follows afresh.
    pub(crate) fn gap(&mut self, out: impl FnMut(Segment)) {
        self.cut.close(out);
        self.voice.restart();
        self.last = None;
    }

    /// Nothing more is coming: hands on the open segment, if it is speech.
    pub(crate) fn finish(&mut self, out: impl FnMut(Segment)) {
        self.cut.close(out);
    }
}

/// The cutting rules, frame by frame, apart from the detector so they can be
/// checked against made-up answers.
struct Cut {
    /// The last [`PRE_ROLL`] frames' samples while no segment is open.
    ring: VecDeque<f32>,
    /// The open segment's samples, pre-roll included.
    buffer: Vec<f32>,
    /// Each of its frames' loudness (mean square) and whether it was voiced.
    frames: Vec<(f32, bool)>,
    open: Option<Open>,
}

/// What is known of the open segment beyond its samples.
struct Open {
    started: SystemTime,
    /// Frames without a voice since the last with one.
    quiet: usize,
}

impl Cut {
    fn new() -> Self {
        Self {
            ring: VecDeque::with_capacity(PRE_ROLL * FRAME_SIZE),
            buffer: Vec::with_capacity(MAX * FRAME_SIZE),
            frames: Vec::with_capacity(MAX),
            open: None,
        }
    }

    /// Adds one detector frame, which began at `at`.
    fn frame(&mut self, frame: &[f32; FRAME_SIZE], voiced: bool, at: SystemTime, mut out: impl FnMut(Segment)) {
        let loudness = frame.iter().map(|&s| s * s).sum::<f32>() / FRAME_SIZE as f32;
        let Some(open) = &mut self.open else {
            if !voiced {
                if self.ring.len() >= PRE_ROLL * FRAME_SIZE {
                    self.ring.drain(..FRAME_SIZE);
                }
                self.ring.extend(frame);
                return;
            }
            // The pre-roll's own loudness is not kept, only its samples: it
            // counts as unvoiced and is never where a long segment is cut,
            // being before the first word.
            let before = self.ring.len() / FRAME_SIZE;
            let started = at.checked_sub(FRAME * before as u32).unwrap_or(at);
            self.buffer.extend(self.ring.drain(..));
            self.frames.extend(std::iter::repeat_n((f32::INFINITY, false), before));
            self.buffer.extend(frame);
            self.frames.push((loudness, true));
            self.open = Some(Open { started, quiet: 0 });
            return;
        };
        self.buffer.extend(frame);
        self.frames.push((loudness, voiced));
        open.quiet = if voiced { 0 } else { open.quiet + 1 };
        let length = self.frames.len();
        if open.quiet >= PAUSE || (length >= SOFT_MAX && open.quiet >= SHORT_PAUSE) {
            self.close(out);
        } else if length >= MAX {
            self.split(&mut out);
        }
    }

    /// Hands on the open segment, if it is speech, and starts listening for
    /// the next with nothing held.
    fn close(&mut self, out: impl FnMut(Segment)) {
        if let Some(open) = self.open.take() {
            emit(open.started, &self.buffer, &self.frames, out);
        }
        self.buffer.clear();
        self.frames.clear();
        self.ring.clear();
    }

    /// Cuts a segment that reached [`MAX`] at its quietest point since
    /// [`SOFT_MAX`], hands on what is before it, and keeps the rest open.
    fn split(&mut self, out: impl FnMut(Segment)) {
        let at = self.quietest();
        let Some(open) = &mut self.open else { return };
        emit(open.started, &self.buffer[..at * FRAME_SIZE], &self.frames[..at], out);
        self.buffer.drain(..at * FRAME_SIZE);
        self.frames.drain(..at);
        open.started = open.started.checked_add(FRAME * at as u32).unwrap_or(open.started);
        open.quiet = self.frames.iter().rev().take_while(|(_, voiced)| !voiced).count();
    }

    /// The frame to start the next segment at: from [`SOFT_MAX`] on, the one
    /// quietest with its neighbours ([`QUIET_SPAN`]), preferring frames the
    /// detector did not call voice. Ties go to the earliest.
    fn quietest(&self) -> usize {
        let frames = &self.frames;
        let loudness = |at: usize| {
            let from = at.saturating_sub(QUIET_SPAN);
            let to = (at + QUIET_SPAN + 1).min(frames.len());
            frames[from..to].iter().map(|(loudness, _)| loudness).sum::<f32>()
        };
        // Only where all its neighbours are there to count, so the last
        // frames do not look quiet for having fewer.
        let last = frames.len().saturating_sub(QUIET_SPAN + 1).max(1);
        (SOFT_MAX.min(last)..=last)
            .min_by(|&a, &b| {
                let a = (frames[a].1, loudness(a));
                let b = (frames[b].1, loudness(b));
                a.0.cmp(&b.0).then(a.1.total_cmp(&b.1))
            })
            .unwrap_or(last)
    }
}

/// Hands on `samples` as a segment if enough of `frames` were voiced.
fn emit(started: SystemTime, samples: &[f32], frames: &[(f32, bool)], mut out: impl FnMut(Segment)) {
    if frames.iter().filter(|(_, voiced)| *voiced).count() < MIN_VOICED {
        return;
    }
    out(Segment {
        started,
        length: Duration::from_secs_f64(samples.len() as f64 / RATE as f64),
        samples: samples.to_vec(),
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::voice::tests::{vowel, word};

    /// Where every made-up clock in these tests starts.
    fn zero() -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000)
    }

    /// When frame `k` of a test's made-up frames began.
    fn at(k: usize) -> SystemTime {
        zero() + FRAME * k as u32
    }

    /// Which frame a segment starts at, and how many it holds.
    fn place(segment: &Segment) -> (usize, usize) {
        let from = segment.started.duration_since(zero()).unwrap();
        assert_eq!(segment.samples.len() % FRAME_SIZE, 0);
        assert_eq!(segment.length, Duration::from_secs_f64(segment.samples.len() as f64 / RATE as f64));
        ((from.as_micros() / FRAME.as_micros()) as usize, segment.samples.len() / FRAME_SIZE)
    }

    /// Feeds made-up frames through the rules alone, each `(voiced, level)`,
    /// then finishes, and says where each segment landed.
    fn cut(frames: impl IntoIterator<Item = (bool, f32)>) -> Vec<(usize, usize)> {
        let mut cut = Cut::new();
        let mut out = Vec::new();
        for (k, (voiced, level)) in frames.into_iter().enumerate() {
            cut.frame(&[level; FRAME_SIZE], voiced, at(k), |s| out.push(s));
        }
        cut.close(|s| out.push(s));
        out.iter().map(place).collect()
    }

    /// `n` frames of voice at an ordinary level, or of quiet.
    fn talk(n: usize) -> impl Iterator<Item = (bool, f32)> {
        std::iter::repeat_n((true, 0.1), n)
    }
    fn hush(n: usize) -> impl Iterator<Item = (bool, f32)> {
        std::iter::repeat_n((false, 0.001), n)
    }

    #[test]
    fn the_rules_in_milliseconds() {
        assert_eq!(FRAME, Duration::from_millis(16));
        assert_eq!((PRE_ROLL, PAUSE, SHORT_PAUSE), (19, 38, 13));
        assert_eq!((SOFT_MAX, MAX), (625, 938));
    }

    #[test]
    fn a_segment_starts_a_pre_roll_before_its_first_voiced_frame() {
        let segments = cut(hush(50).chain(talk(10)).chain(hush(60)));
        // Ends when the pause is complete, the pause included.
        assert_eq!(segments, [(50 - PRE_ROLL, PRE_ROLL + 10 + PAUSE)]);
    }

    #[test]
    fn the_pre_roll_is_short_when_there_was_no_time_for_more() {
        assert_eq!(cut(hush(3).chain(talk(10)).chain(hush(60))), [(0, 3 + 10 + PAUSE)]);
    }

    #[test]
    fn the_pre_roll_never_reaches_back_into_the_last_segment() {
        let segments = cut(talk(10).chain(hush(PAUSE + 5)).chain(talk(10)).chain(hush(60)));
        assert_eq!(segments, [(0, 10 + PAUSE), (10 + PAUSE, 5 + 10 + PAUSE)]);
    }

    #[test]
    fn a_pause_shorter_than_the_rule_keeps_one_segment() {
        let one = cut(talk(10).chain(hush(PAUSE - 1)).chain(talk(10)).chain(hush(60)));
        assert_eq!(one, [(0, 10 + PAUSE - 1 + 10 + PAUSE)]);
        let two = cut(talk(10).chain(hush(PAUSE)).chain(talk(10)).chain(hush(60)));
        assert_eq!(two.len(), 2);
    }

    #[test]
    fn too_little_voice_is_not_handed_on() {
        assert!(cut(hush(30).chain(talk(MIN_VOICED - 1)).chain(hush(60))).is_empty());
        assert_eq!(cut(hush(30).chain(talk(MIN_VOICED)).chain(hush(60))).len(), 1);
        // Voiced frames count across the segment, not only in a row.
        let scattered = (0..MIN_VOICED).flat_map(|_| talk(1).chain(hush(5)));
        assert_eq!(cut(hush(30).chain(scattered).chain(hush(60))).len(), 1);
    }

    #[test]
    fn past_the_soft_limit_a_short_pause_ends_a_segment() {
        // Before it, a short pause does not.
        let early = cut(talk(100).chain(hush(SHORT_PAUSE)).chain(talk(100)).chain(hush(60)));
        assert_eq!(early.len(), 1);
        let late = cut(talk(SOFT_MAX + 5).chain(hush(SHORT_PAUSE)).chain(talk(100)).chain(hush(60)));
        assert_eq!(late[0], (0, SOFT_MAX + 5 + SHORT_PAUSE));
        assert_eq!(late.len(), 2);
    }

    /// Everything said is in exactly one segment: each starts where the last
    /// ended.
    fn contiguous(segments: &[(usize, usize)], total: usize) {
        let mut next = 0;
        for &(start, length) in segments {
            assert_eq!(start, next, "{segments:?}");
            assert!(length <= MAX, "{segments:?}");
            next = start + length;
        }
        assert_eq!(next, total, "{segments:?}");
    }

    #[test]
    fn a_long_turn_is_cut_at_its_quietest_point() {
        // Talking without a pause, but softer around frame 700, still voiced:
        // the gap between two words that the detector bridges.
        let level = |k: usize| match k {
            699..=701 => 0.01,
            _ => 0.1,
        };
        let frames: Vec<_> = (0..2_000).map(|k| (true, level(k))).collect();
        let segments = cut(frames);
        assert_eq!(segments[0], (0, 700), "cut in the middle of the quiet");
        contiguous(&segments, 2_000);
    }

    #[test]
    fn a_long_turn_is_cut_where_the_detector_heard_no_voice_first() {
        // A louder frame without a voice wins over a quieter one with it:
        // the detector's word on what is speech counts for more than level.
        let frame = |k: usize| match k {
            650 => (true, 0.001),
            800 => (false, 0.05),
            _ => (true, 0.1),
        };
        let segments = cut((0..1_000).map(frame));
        assert_eq!(segments[0], (0, 800));
        contiguous(&segments, 1_000);
    }

    #[test]
    fn a_turn_with_no_quiet_point_is_still_cut_at_the_limit() {
        let segments = cut(talk(3 * MAX));
        assert_eq!(segments[0], (0, SOFT_MAX), "ties go to the earliest");
        contiguous(&segments, 3 * MAX);
    }

    /// Twenty minutes of talk and quiet in uneven turns, long ones included:
    /// nothing a cutter holds ever grows past what it was made with.
    #[test]
    fn memory_is_bounded_whatever_arrives() {
        let mut cut = Cut::new();
        let held = (cut.buffer.capacity(), cut.frames.capacity(), cut.ring.capacity());
        let mut noise = Noise(5);
        let mut k = 0;
        let mut longest = 0;
        while k < 75_000 {
            let voiced = noise.next() > -0.2;
            let run = ((noise.next() + 1.0) * if voiced { 900.0 } else { 40.0 }) as usize;
            for _ in 0..run {
                cut.frame(&[noise.next() * 0.1; FRAME_SIZE], voiced, at(k), |s| {
                    longest = longest.max(s.samples.len());
                });
                k += 1;
            }
            assert!(cut.buffer.len() <= MAX * FRAME_SIZE);
            assert!(cut.ring.len() <= PRE_ROLL * FRAME_SIZE);
        }
        assert_eq!((cut.buffer.capacity(), cut.frames.capacity(), cut.ring.capacity()), held);
        assert!(longest > SOFT_MAX * FRAME_SIZE, "the long turns were exercised");
        assert!(longest <= MAX * FRAME_SIZE);
    }

    /// A small fixed generator, so a test's noise is the same every run.
    struct Noise(u64);

    impl Noise {
        /// Uniform in `-1.0..1.0`.
        fn next(&mut self) -> f32 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0 >> 40) as f32 / (1u64 << 23) as f32 - 1.0
        }
    }

    /// Feeds 48 kHz audio through a whole cutter in pieces of `piece`
    /// interleaved samples, each arriving as its last sample would, and
    /// finishes.
    fn hear(signal: &[f32], channels: usize, piece: usize) -> Vec<Segment> {
        let mut cutter = Cutter::new(48_000, channels);
        let mut out = Vec::new();
        let mut fed = 0;
        for stretch in signal.chunks(piece) {
            fed += stretch.len();
            let when = zero() + Duration::from_secs_f64((fed / channels) as f64 / 48_000.0);
            cutter.push(stretch, when, |s| out.push(s));
        }
        cutter.finish(|s| out.push(s));
        out
    }

    fn quiet(seconds: f32) -> Vec<f32> {
        vec![0.0; (48_000.0 * seconds) as usize]
    }

    fn stereo(mono: &[f32]) -> Vec<f32> {
        mono.iter().flat_map(|&s| [s, s * 0.8]).collect()
    }

    /// Seconds from the made-up clock's start.
    fn secs(time: SystemTime) -> f32 {
        time.duration_since(zero()).unwrap().as_secs_f32()
    }

    #[test]
    fn a_made_up_vowel_is_one_segment_where_it_was_said() {
        let mut signal = quiet(1.0);
        signal.extend(vowel(2));
        signal.extend(quiet(1.5));
        let segments = hear(&stereo(&signal), 2, 1_920);
        assert_eq!(segments.len(), 1, "{:?}", segments.iter().map(|s| s.length).collect::<Vec<_>>());
        let segment = &segments[0];
        // The detector answers a few frames late; the pre-roll reaches back
        // past the vowel's start.
        let start = secs(segment.started);
        assert!((0.6..1.0).contains(&start), "starts at {start} s");
        let end = start + segment.length.as_secs_f32();
        assert!((3.0..3.9).contains(&end), "ends at {end} s");
        assert_eq!(segment.samples.len(), (segment.length.as_secs_f64() * 16_000.0).round() as usize);
    }

    #[test]
    fn two_sentences_apart_are_two_segments() {
        let mut signal = quiet(1.0);
        signal.extend(vowel(1));
        signal.extend(quiet(1.5));
        signal.extend(vowel(1));
        signal.extend(quiet(1.5));
        assert_eq!(hear(&signal, 1, 960).len(), 2);
    }

    #[test]
    fn a_short_word_is_a_segment() {
        for ms in [150, 200, 300] {
            let mut signal = quiet(1.5);
            signal.extend(word(ms, 0.05));
            signal.extend(quiet(1.0));
            assert_eq!(hear(&signal, 1, 960).len(), 1, "{ms} ms");
        }
    }

    /// The same audio in 20 ms stretches, 10 ms ones, or odd seven-sample
    /// pieces is cut the same, and every run is the same.
    #[test]
    fn how_the_audio_is_delivered_does_not_change_the_cut() {
        let mut signal = quiet(0.7);
        signal.extend(vowel(2));
        signal.extend(quiet(0.9));
        signal.extend(vowel(1));
        signal.extend(quiet(1.0));
        let signal = stereo(&signal);
        let whole = hear(&signal, 2, 1_920);
        assert_eq!(whole, hear(&signal, 2, 1_920), "the same twice");
        for piece in [960, 14] {
            let other = hear(&signal, 2, piece);
            assert_eq!(other.len(), whole.len());
            for (a, b) in whole.iter().zip(&other) {
                assert_eq!(a.samples, b.samples, "pieces of {piece}");
                // Only the clock's reading per piece differs: within a frame.
                let apart = secs(a.started) - secs(b.started);
                assert!(apart.abs() <= 0.016, "pieces of {piece}: {apart} s apart");
            }
        }
    }

    #[test]
    fn silence_noise_and_typing_are_not_segments() {
        assert!(hear(&quiet(5.0), 1, 960).is_empty());
        let mut noise = Noise(9);
        let fan: Vec<f32> = (0..48_000 * 5).map(|_| noise.next() * 0.3).collect();
        assert!(hear(&fan, 1, 960).is_empty());
        let typing: Vec<f32> = (0..48_000 * 5)
            .map(|i| {
                let into = i % 4_700;
                if into < 240 { noise.next() * 0.9 * (1.0 - into as f32 / 240.0) } else { 0.0 }
            })
            .collect();
        assert!(hear(&typing, 1, 960).is_empty());
    }

    #[test]
    fn nothing_that_is_not_a_number_gets_out() {
        let mut signal = quiet(1.0);
        signal.extend(vowel(2));
        signal.extend(quiet(1.0));
        for (i, sample) in signal.iter_mut().enumerate() {
            match i % 997 {
                0 => *sample = f32::NAN,
                1 => *sample = f32::INFINITY,
                2 => *sample = f32::NEG_INFINITY,
                _ => {}
            }
        }
        let segments = hear(&signal, 1, 960);
        assert!(!segments.is_empty(), "the vowel is still heard");
        assert!(segments.iter().all(|s| s.samples.iter().all(|x| x.is_finite())));
        // All of it broken is silence, not a panic and not speech.
        assert!(hear(&vec![f32::NAN; 48_000 * 2], 1, 960).is_empty());
    }

    /// A stall in the middle of a word: what came before is handed on when
    /// the audio resumes, not joined to what follows.
    #[test]
    fn a_hole_in_the_audio_ends_the_segment() {
        let mut signal = quiet(1.0);
        signal.extend(vowel(3));
        signal.extend(quiet(1.0));
        let mut cutter = Cutter::new(48_000, 1);
        let mut out = Vec::new();
        let mut late = Duration::ZERO;
        for (k, stretch) in signal.chunks(960).enumerate() {
            // Two seconds into the recording, nothing for three seconds.
            if k == 100 {
                late = Duration::from_secs(3);
            }
            let when = zero() + FRAME.mul_f32(1.25) * (k as u32 + 1) + late;
            cutter.push(stretch, when, |s| out.push(s));
        }
        cutter.finish(|s| out.push(s));
        assert_eq!(out.len(), 2, "{:?}", out.iter().map(|s| s.length).collect::<Vec<_>>());
        let first_end = secs(out[0].started) + out[0].length.as_secs_f32();
        assert!(first_end <= 2.0 + 1e-3, "the first ends at the hole: {first_end}");
        assert!(secs(out[1].started) >= 5.0 - 0.32, "the second after it: {}", secs(out[1].started));
    }

    /// Late delivery that loses nothing is not a hole.
    #[test]
    fn audio_arriving_in_bursts_is_not_a_hole() {
        let mut signal = quiet(1.0);
        signal.extend(vowel(3));
        signal.extend(quiet(1.0));
        let mut cutter = Cutter::new(48_000, 1);
        let mut out = Vec::new();
        for (k, stretch) in signal.chunks(960).enumerate() {
            // Every 25 stretches arrive together, half a second apart.
            let when = zero() + Duration::from_millis(500) * (k as u32 / 25 + 1);
            cutter.push(stretch, when, |s| out.push(s));
        }
        cutter.finish(|s| out.push(s));
        assert_eq!(out.len(), 1);
    }

    #[test]
    fn a_gap_hands_on_what_is_open_at_once() {
        let mut signal = quiet(1.0);
        signal.extend(vowel(1));
        let mut cutter = Cutter::new(48_000, 1);
        let mut out = Vec::new();
        cutter.push(&signal, zero() + Duration::from_secs(2), |s| out.push(s));
        assert!(out.is_empty(), "still talking");
        cutter.gap(|s| out.push(s));
        assert_eq!(out.len(), 1);
        cutter.finish(|s| out.push(s));
        assert_eq!(out.len(), 1, "nothing left over");
    }

    #[test]
    fn other_rates_and_channel_counts_are_heard() {
        let mut signal = quiet(1.0);
        signal.extend(vowel(2));
        signal.extend(quiet(1.5));
        for (rate, channels) in [(44_100u32, 1usize), (44_100, 2), (48_000, 1)] {
            let signal = if channels == 2 { stereo(&signal) } else { signal.clone() };
            let mut cutter = Cutter::new(rate, channels);
            assert!(cutter.fits(rate, channels) && !cutter.fits(rate, 3 - channels));
            let mut out = Vec::new();
            let piece = rate as usize / 100 * channels;
            for (k, stretch) in signal.chunks(piece).enumerate() {
                cutter.push(stretch, zero() + Duration::from_millis(10) * (k as u32 + 1), |s| out.push(s));
            }
            cutter.finish(|s| out.push(s));
            assert_eq!(out.len(), 1, "{rate} Hz x {channels}");
        }
    }

    /// Real speech, which the repository does not hold: set
    /// `VDR_TEST_SPEECH_WAV` to a 32-bit float WAV of someone talking with
    /// pauses (a few minutes of audiobook, say) and run with `--ignored`.
    /// Prints what it cut, and checks the cut keeps its own rules.
    #[test]
    #[ignore]
    fn real_speech() {
        let Ok(path) = std::env::var("VDR_TEST_SPEECH_WAV") else { return };
        let (samples, rate, channels) = read_float_wav(&std::fs::read(&path).unwrap());
        let mut cutter = Cutter::new(rate, channels);
        let mut out = Vec::new();
        let piece = rate as usize / 50 * channels;
        for (k, stretch) in samples.chunks(piece).enumerate() {
            cutter.push(stretch, zero() + Duration::from_millis(20) * (k as u32 + 1), |s| out.push(s));
        }
        cutter.finish(|s| out.push(s));
        let total = samples.len() as f32 / channels as f32 / rate as f32;
        let kept: f32 = out.iter().map(|s| s.length.as_secs_f32()).sum();
        println!("{} segments, {kept:.1} s of {total:.1} s", out.len());
        for s in &out {
            println!("  {:8.2} s  {:6.2} s", secs(s.started), s.length.as_secs_f32());
        }
        assert!(!out.is_empty());
        for pair in out.windows(2) {
            let end = secs(pair[0].started) + pair[0].length.as_secs_f32();
            assert!(secs(pair[1].started) >= end - 0.02, "overlap at {end}");
        }
        assert!(out.iter().all(|s| s.samples.len() <= MAX * FRAME_SIZE));
    }

    /// Just enough of WAV for [`real_speech`]: 32-bit float, any rate and
    /// channel count.
    fn read_float_wav(bytes: &[u8]) -> (Vec<f32>, u32, usize) {
        let u16_at = |at: usize| u16::from_le_bytes([bytes[at], bytes[at + 1]]);
        let u32_at = |at: usize| u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap());
        assert_eq!(&bytes[..4], b"RIFF");
        let (mut at, mut shape) = (12, None);
        while at + 8 <= bytes.len() {
            let size = u32_at(at + 4) as usize;
            let body = at + 8;
            match &bytes[at..at + 4] {
                b"fmt " => {
                    assert_eq!((u16_at(body), u16_at(body + 14)), (3, 32), "32-bit float only");
                    shape = Some((u32_at(body + 4), u16_at(body + 2) as usize));
                }
                b"data" => {
                    let (rate, channels) = shape.expect("fmt before data");
                    let end = (body + size).min(bytes.len());
                    let samples = bytes[body..end].as_chunks::<4>().0.iter().map(|b| f32::from_le_bytes(*b));
                    return (samples.collect(), rate, channels);
                }
                _ => {}
            }
            at = body + size + size % 2;
        }
        panic!("no data chunk");
    }
}
