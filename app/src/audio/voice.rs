//! Whether a peer's decoded audio holds a voice, for their talking dot.
//!
//! Loudness alone lit the dot for typing, a fan or a door. A voice detector
//! (`earshot`) asks the question the dot means: is someone speaking.
//!
//! **The detector wants 16 kHz mono in frames of exactly 256 samples (16 ms).**
//! What arrives is whatever the decoder gives: Opus always decodes at 48 kHz
//! (moq-audio's libopus backend fixes the rate), in as many channels as the
//! sender's stream has -- two from every peer seen in the logs so far -- in
//! 20 ms frames. An AAC stream decodes at its own rate. So the samples are
//! brought down here, whatever the rate and channel count, and re-framed
//! across calls: 20 ms at 16 kHz is 320 samples, a frame and a quarter.
//!
//! **The rate conversion is an average of the input samples that fall in each
//! output sample's span** (three at 48 kHz), and a repeat of the last one when
//! the input is slower than 16 kHz. That is a poor low-pass filter, so some
//! sound above 8 kHz folds back into the top of the band, which would be
//! audible if this were played. It is not played. Speech carries its weight
//! well below 4 kHz, and the detector looks at the shape of the spectrum across
//! forty bands rather than at the top one, so the folding should not move its
//! answer much (inferred from how the detector is built, not measured against
//! a proper resampler). In exchange it costs one add per input sample and
//! needs no filter state between calls beyond a running sum.
//!
//! **Raw per-frame answers are smoothed the way the crate's own segmenter
//! does**, with its default numbers: an average weighted towards the newest
//! score, a higher bar to start than to keep going, and two frames in a row to
//! start. A single frame of a click scoring as voice therefore lights nothing.
//! How long the dot stays on after the voice stops is [`Talking`]'s job, not
//! this module's.
//!
//! **Two things are added that the crate does not ask for**, because without
//! them generated noise read as voice in this module's tests: a faint hiss
//! under everything the detector hears ([`HISS`]), and half a second of that
//! hiss before a new detector hears anything else ([`WARM`]). Neither reaches
//! the speaker.
//!
//! [`Talking`]: super::control::Talking

use std::time::Duration;

use earshot::{Detector, FRAME_SIZE, SAMPLE_RATE};

use super::control::Floor;

/// The rate the detector listens at.
const TARGET: u32 = SAMPLE_RATE as u32;

/// How much of the previous smoothed score each new frame keeps. The crate's
/// segmenter default.
const SMOOTHING: f32 = 0.4;
/// The smoothed score at which a voice starts. The crate's segmenter default.
const ATTACK: f32 = 0.6;
/// The smoothed score below which a voice stops. The crate's segmenter
/// default; lower than [`ATTACK`] so a score hovering near the bar does not
/// flip the answer every frame.
const DECAY: f32 = 0.5;
/// Frames in a row above [`ATTACK`] before a voice counts as started: 32 ms.
/// The crate's segmenter default.
const START: u8 = 2;

/// Peak level of the faint hiss added under everything the detector hears:
/// about -55 dBFS as RMS, a tenth of the loudness bar a talking frame must
/// clear.
///
/// **The detector misjudges noise that follows digital silence.** Fed exact
/// zeros, which is what a sender's noise suppression can make of a quiet room,
/// and then loud noise, it called the noise a voice for over a second; after
/// the same silence with this hiss in it, not at all, and a third of this
/// level was not enough (measured with generated noise, as in this module's
/// tests). Exact zeros are presumably outside what it was trained on
/// (inferred). It changes nothing that is played.
const HISS: f32 = 0.003;

/// Frames of hiss a new detector hears before the peer's audio: half a second.
///
/// **A fresh detector calls loud noise a voice** for its first few hundred
/// milliseconds; after a quiet room it does not (measured, as for [`HISS`]).
/// So each one starts as if it had just heard a quiet room. The cost is the
/// same work as half a second of audio, once per listener.
const WARM: usize = 31;

/// One peer's voice detector, fed their decoded audio as it arrives.
///
/// Lives in that peer's audio task and goes with it; a new listener after a
/// change of route gets a new one, so nothing carries over from the old one.
pub(crate) struct VoiceActivity {
    /// Boxed: the detector is about 5 KB, too much to move around by value
    /// inside an async task's state.
    detector: Box<Detector>,
    framer: Framer,
    gate: Gate,
    hiss: Hiss,
}

impl VoiceActivity {
    /// For audio at `rate` Hz with `channels` interleaved channels.
    pub(crate) fn new(rate: u32, channels: usize) -> Self {
        let mut voice = Self {
            detector: Detector::default_boxed(),
            framer: Framer::new(rate, channels),
            gate: Gate::default(),
            hiss: Hiss::default(),
        };
        voice.warm();
        voice
    }

    /// Forgets everything heard, as if new, without allocating: for a
    /// microphone reopened after a mute, whose last word must not carry over.
    pub(crate) fn restart(&mut self) {
        self.detector.reset();
        self.framer = Framer::new(self.framer.rate, self.framer.channels);
        self.gate = Gate::default();
        self.hiss = Hiss::default();
        self.warm();
    }

    /// See [`WARM`].
    fn warm(&mut self) {
        let mut frame = [0.0f32; FRAME_SIZE];
        for _ in 0..WARM {
            frame.iter_mut().for_each(|sample| *sample = self.hiss.next() * HISS);
            self.detector.predict(&frame[..]);
        }
    }

    /// Takes one stretch of interleaved samples and says whether a voice was
    /// heard in it.
    ///
    /// "In it" means in any detector frame that this stretch completed. A
    /// stretch too short to complete one answers as the last frame did, so a
    /// short read does not switch the dot off.
    pub(crate) fn hear(&mut self, samples: &[f32]) -> bool {
        let mut completed = false;
        let mut heard = false;
        self.listen(samples, false, |_, voiced| {
            completed = true;
            heard |= voiced;
        });
        if completed { heard } else { self.gate.voiced() }
    }

    /// Takes one stretch of interleaved samples and hands `each` every 16 kHz
    /// mono frame it completes, as heard (without [`HISS`]), with whether the
    /// detector called that frame a voice. For cutting speech out
    /// (`audio::segment`), which needs the audio as well as the answer.
    ///
    /// **Non-finite samples become silence here**, before the detector and
    /// before `each`: what is handed on may be kept and passed to a speech
    /// model. The dot's [`hear`](Self::hear) does not do this, so its answers
    /// stay exactly what they were.
    #[allow(dead_code)] // Its caller arrives with the transcriber.
    pub(crate) fn frames(&mut self, samples: &[f32], each: impl FnMut(&[f32; FRAME_SIZE], bool)) {
        self.listen(samples, true, each);
    }

    /// The one path from samples to answers that [`hear`](Self::hear) and
    /// [`frames`](Self::frames) share; `clean` is what tells them apart.
    fn listen(&mut self, samples: &[f32], clean: bool, mut each: impl FnMut(&[f32; FRAME_SIZE], bool)) {
        let Self { detector, framer, gate, hiss } = self;
        let mut heard = [0.0f32; FRAME_SIZE];
        let mut floored = [0.0f32; FRAME_SIZE];
        framer.push(samples, |frame| {
            heard.copy_from_slice(frame);
            if clean {
                heard.iter_mut().filter(|sample| !sample.is_finite()).for_each(|sample| *sample = 0.0);
            }
            for (out, &sample) in floored.iter_mut().zip(&heard) {
                *out = sample + hiss.next() * HISS;
            }
            each(&heard, gate.step(detector.predict(&floored[..]).as_f32()));
        });
    }
}

/// Whether a stretch of audio is someone talking: a voice in it, and loud
/// enough now or a moment ago ([`Floor`]). What both a peer's dot and our own
/// ask, so the two follow one rule.
pub(crate) struct Speech {
    voice: VoiceActivity,
    floor: Floor,
    rate: u32,
    channels: usize,
}

impl Speech {
    pub(crate) fn new(rate: u32, channels: usize) -> Self {
        Self {
            voice: VoiceActivity::new(rate, channels),
            floor: Floor::default(),
            rate,
            channels,
        }
    }

    /// Whether this was made for audio of this shape.
    #[cfg_attr(not(test), expect(dead_code, reason = "fed by our own captured samples, which nothing publishes yet"))]
    pub(crate) fn fits(&self, rate: u32, channels: usize) -> bool {
        self.rate == rate && self.channels == channels
    }

    /// See [`VoiceActivity::restart`].
    #[cfg_attr(not(test), expect(dead_code, reason = "fed by our own captured samples, which nothing publishes yet"))]
    pub(crate) fn restart(&mut self) {
        self.voice.restart();
        self.floor = Floor::default();
    }

    /// Takes one stretch of interleaved samples, of any length, and says
    /// whether it reads as someone talking.
    pub(crate) fn hear(&mut self, samples: &[f32]) -> bool {
        let heard = self.voice.hear(samples);
        let loud = self.floor.push(rms(samples), span(samples.len(), self.rate, self.channels));
        heard && loud
    }
}

/// Root mean square of interleaved samples, all channels together, like
/// `loudness` on bytes.
fn rms(samples: &[f32]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    let sum: f64 = samples.iter().map(|&s| f64::from(s) * f64::from(s)).sum();
    (sum / samples.len() as f64).sqrt() as f32
}

/// How long `count` interleaved samples last.
pub(super) fn span(count: usize, rate: u32, channels: usize) -> Duration {
    if rate == 0 || channels == 0 {
        return Duration::ZERO;
    }
    Duration::from_secs_f64((count / channels) as f64 / f64::from(rate))
}

/// Brings interleaved audio at any rate and channel count to 16 kHz mono, and
/// hands it on in whole detector frames, carrying what is left over to the
/// next call.
struct Framer {
    rate: u32,
    channels: usize,
    /// How far through the current output sample's span the input is, in
    /// units where `rate` is one whole output sample.
    pos: u32,
    /// Sum and count of the input samples in the current span.
    sum: f32,
    count: u32,
    /// The last output sample, repeated when the input is slower than 16 kHz
    /// and a span holds no input sample of its own.
    last: f32,
    frame: [f32; FRAME_SIZE],
    filled: usize,
}

impl Framer {
    fn new(rate: u32, channels: usize) -> Self {
        Self {
            rate,
            channels,
            pos: 0,
            sum: 0.0,
            count: 0,
            last: 0.0,
            frame: [0.0; FRAME_SIZE],
            filled: 0,
        }
    }

    /// Calls `each` with every frame these samples complete. A trailing
    /// partial sample group (fewer values than channels) cannot come from the
    /// decoder, and is ignored if it ever does.
    fn push(&mut self, samples: &[f32], mut each: impl FnMut(&[f32])) {
        // Nothing sensible can be made of no rate or no channels.
        if self.rate == 0 || self.channels == 0 {
            return;
        }
        for group in samples.chunks_exact(self.channels) {
            // Summed and averaged rather than one side taken: the question is
            // whether anyone is talking, not on which side.
            let mono = group.iter().sum::<f32>() / self.channels as f32;
            self.sum += mono;
            self.count += 1;
            self.pos += TARGET;
            while self.pos >= self.rate {
                self.pos -= self.rate;
                let out = if self.count > 0 { self.sum / self.count as f32 } else { self.last };
                self.last = out;
                self.sum = 0.0;
                self.count = 0;
                self.frame[self.filled] = out;
                self.filled += 1;
                if self.filled == FRAME_SIZE {
                    self.filled = 0;
                    each(&self.frame);
                }
            }
        }
    }
}

/// A small, fixed generator for [`HISS`]: the same hiss every run, and no
/// dependency for something that only has to be not-silence.
struct Hiss(u64);

impl Default for Hiss {
    fn default() -> Self {
        Self(0x9e37_79b9_7f4a_7c15)
    }
}

impl Hiss {
    /// Uniform in `-1.0..1.0`.
    fn next(&mut self) -> f32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 40) as f32 / (1u64 << 23) as f32 - 1.0
    }
}

/// Turns the detector's per-frame scores into a steadier yes or no.
#[derive(Debug, Default)]
struct Gate {
    smoothed: f32,
    /// Frames in a row above [`ATTACK`] while not yet voiced.
    run: u8,
    voiced: bool,
}

impl Gate {
    /// Adds one frame's score (`0.0..=1.0`) and returns whether this is voice.
    fn step(&mut self, score: f32) -> bool {
        self.smoothed = SMOOTHING * self.smoothed + (1.0 - SMOOTHING) * score;
        if self.voiced {
            self.voiced = self.smoothed >= DECAY;
        } else if self.smoothed >= ATTACK {
            self.run += 1;
            if self.run >= START {
                self.voiced = true;
            }
        } else {
            self.run = 0;
        }
        if self.voiced {
            self.run = 0;
        }
        self.voiced
    }

    fn voiced(&self) -> bool {
        self.voiced
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Everything a framer hands on, as frames.
    fn frames(framer: &mut Framer, samples: &[f32]) -> Vec<Vec<f32>> {
        let mut out = Vec::new();
        framer.push(samples, |frame| out.push(frame.to_vec()));
        out
    }

    /// Noise from a few different seeds, so a pass is not one lucky sequence.
    fn seeds() -> impl Iterator<Item = Hiss> {
        (1..=8u64).map(|seed| Hiss(seed.wrapping_mul(0x2545_f491_4f6c_dd1d)))
    }

    /// Feeds `signal` (mono, 48 kHz) through a detector in 20 ms stretches,
    /// as the decoder would, and returns the answer for each stretch.
    fn answers(signal: &[f32]) -> Vec<bool> {
        let mut voice = VoiceActivity::new(48_000, 1);
        signal.chunks(960).map(|stretch| voice.hear(stretch)).collect()
    }

    #[test]
    fn twenty_milliseconds_at_48k_is_a_frame_and_a_quarter() {
        let mut framer = Framer::new(48_000, 1);
        // 960 in is 320 out: one frame, 64 left over.
        assert_eq!(frames(&mut framer, &[0.0; 960]).len(), 1);
        assert_eq!(framer.filled, 64);
        // Four stretches make five frames exactly, nothing left.
        let total = 1 + (0..3).map(|_| frames(&mut framer, &[0.0; 960]).len()).sum::<usize>();
        assert_eq!(total, 5);
        assert_eq!(framer.filled, 0);
    }

    #[test]
    fn the_remainder_carries_across_calls() {
        let signal: Vec<f32> = (0..9_600).map(|i| (i as f32 * 0.01).sin()).collect();
        let whole = frames(&mut Framer::new(48_000, 1), &signal);
        // The same audio in awkward pieces: not a multiple of three, nor of
        // a frame.
        let mut framer = Framer::new(48_000, 1);
        let mut pieces = Vec::new();
        for piece in signal.chunks(7) {
            pieces.extend(frames(&mut framer, piece));
        }
        assert_eq!(whole, pieces);
        assert_eq!(whole.len(), 9_600 / 3 / FRAME_SIZE);
    }

    #[test]
    fn three_samples_at_48k_become_their_average() {
        let mut framer = Framer::new(48_000, 1);
        let signal: Vec<f32> = (0..FRAME_SIZE * 3).map(|i| (i % 3) as f32).collect();
        let out = frames(&mut framer, &signal);
        assert_eq!(out.len(), 1);
        assert!(out[0].iter().all(|&s| (s - 1.0).abs() < 1e-6), "0, 1, 2 average to 1");
    }

    #[test]
    fn a_second_at_any_rate_is_a_second_at_16k() {
        for rate in [8_000u32, 16_000, 22_050, 44_100, 48_000, 96_000] {
            let mut framer = Framer::new(rate, 1);
            let mut count = 0;
            // In 20 ms stretches, as the decoder reads, with what is left of
            // a second that does not divide evenly in the last one.
            let stretch = rate as usize / 50;
            let mut fed = 0;
            while fed < rate as usize {
                let n = stretch.min(rate as usize - fed);
                count += frames(&mut framer, &vec![0.0; n]).len();
                fed += n;
            }
            let produced = count * FRAME_SIZE + framer.filled;
            assert_eq!(produced, 16_000, "at {rate} Hz");
        }
    }

    #[test]
    fn stereo_is_averaged_to_mono() {
        let mut framer = Framer::new(48_000, 2);
        // Left loud, right its opposite: they cancel. Left alone: half.
        let cancel: Vec<f32> = (0..FRAME_SIZE * 3).flat_map(|_| [0.8, -0.8]).collect();
        let half: Vec<f32> = (0..FRAME_SIZE * 3).flat_map(|_| [0.8, 0.0]).collect();
        let out = frames(&mut framer, &cancel);
        assert_eq!(out.len(), 1, "two channels make half as many frames as their sample count suggests");
        assert!(out[0].iter().all(|&s| s.abs() < 1e-6));
        let out = frames(&mut framer, &half);
        assert!(out[0].iter().all(|&s| (s - 0.4).abs() < 1e-6));
    }

    #[test]
    fn no_rate_or_no_channels_makes_nothing_rather_than_a_panic() {
        assert!(frames(&mut Framer::new(0, 2), &[0.5; 960]).is_empty());
        assert!(frames(&mut Framer::new(48_000, 0), &[0.5; 960]).is_empty());
    }

    #[test]
    fn one_high_score_does_not_start_a_voice() {
        let mut gate = Gate::default();
        assert!(!gate.step(1.0));
        assert!(!gate.step(0.0));
        assert!(!gate.step(0.0));
    }

    #[test]
    fn a_run_of_high_scores_starts_one_and_low_ones_end_it() {
        let mut gate = Gate::default();
        let started = (0..4).map(|_| gate.step(1.0)).position(|v| v);
        assert_eq!(started, Some(1), "two frames in a row");
        // Hovering between the two bars keeps it going.
        for _ in 0..10 {
            assert!(gate.step(0.55));
        }
        assert!(!gate.step(0.0));
    }

    #[test]
    fn a_short_stretch_answers_as_the_last_frame_did() {
        let mut voice = VoiceActivity::new(48_000, 1);
        voice.gate.voiced = true;
        assert!(voice.hear(&[0.0; 3]), "too short to finish a frame");
    }

    /// A made-up voice: a pulse train at a speaking pitch that drifts, shaped
    /// by three resonances where an "ah" has them, in syllables four times a
    /// second. No recording, so nothing about a real voice is assumed beyond
    /// those textbook numbers.
    pub(crate) fn vowel(seconds: usize) -> Vec<f32> {
        let mut out = source(48_000 * seconds);
        for (i, sample) in out.iter_mut().enumerate() {
            let t = i as f32 / 48_000.0;
            // Syllables: up for most of each quarter second, a short dip between.
            *sample *= (std::f32::consts::PI * (t * 4.0).fract()).sin().max(0.0).powf(0.5);
        }
        // Scaled to an ordinary speaking level.
        let level = rms(&out);
        out.iter_mut().for_each(|s| *s *= 0.1 / level);
        out
    }

    /// The made-up voice with no shaping: `len` samples at 48 kHz.
    fn source(len: usize) -> Vec<f32> {
        const RATE: f32 = 48_000.0;
        // Two-pole resonators at the first three formants of /a/.
        let formants = [(730.0f32, 90.0f32), (1_090.0, 110.0), (2_440.0, 170.0)];
        let mut state = [[0.0f32; 2]; 3];
        let coefficients: Vec<(f32, f32)> = formants
            .iter()
            .map(|&(f, bw)| {
                let r = (-std::f32::consts::PI * bw / RATE).exp();
                (2.0 * r * (2.0 * std::f32::consts::PI * f / RATE).cos(), -r * r)
            })
            .collect();
        let mut phase = 0.0f32;
        let mut out = Vec::with_capacity(len);
        for i in 0..len {
            let t = i as f32 / RATE;
            let pitch = 120.0 + 20.0 * (2.0 * std::f32::consts::PI * 0.7 * t).sin();
            phase += pitch / RATE;
            let mut x = if phase >= 1.0 {
                phase -= 1.0;
                1.0
            } else {
                0.0
            };
            for (s, &(a1, a2)) in state.iter_mut().zip(&coefficients) {
                let y = x + a1 * s[0] + a2 * s[1];
                s[1] = s[0];
                s[0] = y;
                x = y;
            }
            out.push(x);
        }
        out
    }

    /// A short word the way a quick "yeah" goes: up in 20 ms, then dying
    /// away, so it is loudest at its start. `level` is its RMS over its
    /// length.
    pub(crate) fn word(ms: usize, level: f32) -> Vec<f32> {
        let mut out = source(48 * ms);
        for (i, sample) in out.iter_mut().enumerate() {
            let at = i as f32 / 48.0;
            let rise = (at / 20.0).min(1.0);
            let fall = (-(at - 20.0).max(0.0) / (ms as f32 / 4.0)).exp();
            *sample *= rise * fall;
        }
        let measured = rms(&out);
        out.iter_mut().for_each(|s| *s *= level / measured);
        out
    }

    /// The whole of a peer's dot -- detector, loudness floor, hold -- over
    /// `signal` in 20 ms stretches, as `net::audio` runs it.
    fn dot(signal: &[f32]) -> Vec<bool> {
        let mut speech = Speech::new(48_000, 1);
        let mut talking = crate::audio::Talking::default();
        signal.chunks(960).map(|stretch| talking.hear(speech.hear(stretch))).collect()
    }

    /// A short word between a second and a half and a second of digital
    /// silence.
    fn quiet_word(ms: usize, level: f32) -> Vec<f32> {
        let mut signal = vec![0.0; 72_000];
        signal.extend(word(ms, level));
        signal.extend(std::iter::repeat_n(0.0, 48_000));
        signal
    }

    #[test]
    fn a_span_is_samples_per_channel_over_the_rate() {
        assert_eq!(span(960, 48_000, 1), Duration::from_millis(20));
        assert_eq!(span(960, 48_000, 2), Duration::from_millis(10));
        assert_eq!(span(960, 0, 2), Duration::ZERO);
        assert_eq!(span(960, 48_000, 0), Duration::ZERO);
    }

    #[test]
    fn rms_matches_loudness_on_bytes() {
        let samples = [0.5f32, -0.25, 0.0, 1.0];
        let bytes: Vec<u8> = samples.iter().flat_map(|s| s.to_le_bytes()).collect();
        assert!((rms(&samples) - crate::audio::loudness(&bytes)).abs() < 1e-6);
        assert_eq!(rms(&[]), 0.0);
    }

    /// A microphone's buffers are not 20 ms. The same short word in 10 ms
    /// stereo buffers, or in odd 512-frame ones, is still someone talking.
    #[test]
    fn any_buffer_size_hears_a_short_word() {
        let mono = quiet_word(120, 0.02);
        let stereo: Vec<f32> = mono.iter().flat_map(|&s| [s, s]).collect();
        for (frames, channels, signal) in [(480usize, 2usize, &stereo), (512, 2, &stereo), (480, 1, &mono)] {
            let mut speech = Speech::new(48_000, channels);
            let heard = signal.chunks(frames * channels).filter(|buffer| speech.hear(buffer)).count();
            assert!(heard > 0, "{frames} frames x {channels}: never heard");
        }
    }

    /// The detector's answer outlasts a word by a while. After a restart
    /// nothing of the word is left: what follows is judged on its own.
    #[test]
    fn a_restart_forgets_the_last_word() {
        let word = vowel(1);
        let mut kept = VoiceActivity::new(48_000, 1);
        let mut restarted = VoiceActivity::new(48_000, 1);
        for stretch in word.chunks(960) {
            kept.hear(stretch);
            restarted.hear(stretch);
        }
        restarted.restart();
        assert!(kept.hear(&[0.0; 960]), "without a restart the word lingers");
        assert!(!restarted.hear(&[0.0; 960]));
    }

    /// A short word after a second and a half of a quiet room, either
    /// digital silence or a faint hiss, lights the dot, and for long enough
    /// to see. Soft words are at or under the loudness bar on average: one
    /// that fades fast is above it only for its first few frames, before the
    /// detector has made up its mind. Asking for both in the same frame lit
    /// nothing for the 120 ms ones here, which loudness alone used to light.
    #[test]
    fn a_short_word_lights_the_dot_long_enough_to_see() {
        for hissing in [false, true] {
            for level in [0.1f32, 0.02, 0.015] {
                for ms in [120usize, 150, 200, 300] {
                    let mut room = Hiss(7);
                    let mut background = move || if hissing { room.next() * 0.003 } else { 0.0 };
                    let mut signal: Vec<f32> = (0..72_000).map(|_| background()).collect();
                    signal.extend(word(ms, level).into_iter().map(|s| s + background()));
                    signal.extend((0..48_000).map(|_| background()));
                    let lit = dot(&signal).iter().filter(|&&on| on).count();
                    // Fifteen stretches is the 300 ms hold.
                    assert!(lit >= 15, "{ms} ms at {level}, hiss {hissing}: lit for {lit} stretches");
                }
            }
        }
    }

    #[test]
    fn a_made_up_vowel_is_a_voice() {
        let signal = vowel(3);
        let heard = answers(&signal);
        let share = heard.iter().filter(|&&v| v).count() as f32 / heard.len() as f32;
        assert!(share > 0.5, "voiced in only {:.0}% of stretches", share * 100.0);
    }

    #[test]
    fn silence_is_not_a_voice() {
        assert!(answers(&vec![0.0; 48_000 * 2]).iter().all(|&v| !v));
    }

    /// A fan or a hiss from the first moment a listener hears them, far
    /// louder than the loudness bar. A fresh detector without [`WARM`] called
    /// most of the first half second of this a voice.
    #[test]
    fn loud_noise_is_not_a_voice() {
        for mut noise in seeds() {
            let signal: Vec<f32> = (0..48_000 * 3).map(|_| noise.next() * 0.3).collect();
            assert!(rms(&signal) > 0.15);
            let heard = answers(&signal).iter().filter(|&&v| v).count();
            assert_eq!(heard, 0, "noise read as voice in {heard} stretches");
        }
    }

    /// The same noise starting after digital silence, which is what a sender's
    /// noise suppression makes of a quiet room. Without [`HISS`] the detector
    /// called over a second of this a voice.
    #[test]
    fn a_fan_starting_after_silence_is_not_a_voice() {
        for mut noise in seeds() {
            let signal: Vec<f32> =
                (0..48_000 * 5).map(|i| if i < 96_000 { 0.0 } else { noise.next() * 0.3 }).collect();
            let heard = answers(&signal).iter().filter(|&&v| v).count();
            assert_eq!(heard, 0, "noise read as voice in {heard} stretches");
        }
    }

    /// **A known limit, pinned rather than hidden.** Very loud noise (about
    /// -15 dBFS RMS) starting suddenly out of digital silence can read as a
    /// voice for a moment, depending on how long the silence was: measured
    /// over 61 lengths and 8 seeds, a sixth of cases, never more than 240 ms,
    /// and never later than 320 ms after the onset. At a third of that level,
    /// one case in 488; at a tenth, none. What this checks is the bound: it
    /// never goes on.
    #[test]
    fn a_sudden_loud_noise_reads_as_voice_only_at_its_onset() {
        for silence_ms in (0..=2_000).step_by(250) {
            for mut noise in seeds() {
                let start = silence_ms / 20;
                let mut signal = vec![0.0f32; 48 * silence_ms];
                signal.extend((0..48_000 * 2).map(|_| noise.next() * 0.3));
                let late = answers(&signal).iter().enumerate().any(|(k, &v)| v && k > start + 20);
                assert!(!late, "after {silence_ms} ms of silence, still voice 400 ms in");
            }
        }
    }

    #[test]
    fn typing_is_not_a_voice() {
        // Clicks: 5 ms bursts of loud noise that dies away, at a typist's
        // uneven few a second, between digital silence.
        for (seed, mut noise) in seeds().enumerate() {
            let every = 4_000 + seed * 700;
            let signal: Vec<f32> = (0..48_000 * 5)
                .map(|i| {
                    let into = i % every;
                    if into < 240 { noise.next() * 0.9 * (1.0 - into as f32 / 240.0) } else { 0.0 }
                })
                .collect();
            let heard = answers(&signal).iter().filter(|&&v| v).count();
            assert_eq!(heard, 0, "clicks read as voice in {heard} stretches");
        }
    }

    /// A mixed stretch for [`the_dot_answers_as_it_did`]: a vowel, a pause, a
    /// short word, loud noise, a softer vowel, a quiet tail. Stereo at 48 kHz,
    /// the two sides a little different so the averaging is exercised.
    fn mixed() -> Vec<f32> {
        let mut mono = vowel(2);
        mono.extend(std::iter::repeat_n(0.0, 72_000));
        mono.extend(word(300, 0.1));
        mono.extend(std::iter::repeat_n(0.0, 48_000));
        let mut noise = Hiss(3);
        mono.extend((0..48_000).map(|_| noise.next() * 0.3));
        mono.extend(vowel(1).into_iter().map(|s| s * 0.3));
        mono.extend(std::iter::repeat_n(0.0, 48_000));
        mono.iter().enumerate().flat_map(|(i, &s)| [s, s * if i % 2 == 0 { 0.9 } else { 1.1 }]).collect()
    }

    /// Runs of equal answers, as (answer, length), so the recording below stays short.
    fn runs(answers: impl IntoIterator<Item = bool>) -> Vec<(bool, usize)> {
        let mut out: Vec<(bool, usize)> = Vec::new();
        for answer in answers {
            match out.last_mut() {
                Some((last, n)) if *last == answer => *n += 1,
                _ => out.push((answer, 1)),
            }
        }
        out
    }

    /// **The dot's answers, recorded from the implementation before the
    /// detector's frames were shared with the speech cutter**, so that sharing
    /// provably changed nothing the dot sees: in 20 ms stretches and in odd
    /// 7-sample pieces, with and without the loudness floor.
    #[test]
    fn the_dot_answers_as_it_did() {
        let signal = mixed();
        let mut voice = VoiceActivity::new(48_000, 2);
        let mut speech = Speech::new(48_000, 2);
        let stretches = runs(signal.chunks(1_920).map(|s| voice.hear(s)));
        let floored = runs(signal.chunks(1_920).map(|s| speech.hear(s)));
        let mut voice = VoiceActivity::new(48_000, 2);
        let pieces = runs(signal.chunks(14).map(|s| voice.hear(s)));
        assert_eq!(stretches, [(false, 2), (true, 107), (false, 68), (true, 11), (false, 202)]);
        assert_eq!(floored, [(false, 2), (true, 102), (false, 73), (true, 11), (false, 202)]);
        assert_eq!(pieces, [(false, 329), (true, 14701), (false, 9326), (true, 1426), (false, 27704)]);
    }
}
