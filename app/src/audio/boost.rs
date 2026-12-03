//! How loud one person is played, as the listener set it: the per-person
//! volume, its share of the sink's volume, and the boost above 100%.
//!
//! **A boost cannot go through the sink.** moq-audio clamps a sink's volume
//! to `0.0..=1.0`, then sums every sink and hard-clips the sum to ±1. So a
//! volume above 1 is split: the part up to 1 stays on the sink, with the
//! mixer's own click-free ramp, and the rest is applied here to the decoded
//! samples before they are written.
//!
//! **A boost rides a limiter, not a soft clip.** Twice a voice that peaks at
//! 0.7 is 1.4, which the mixer's clip would square off on every loud
//! syllable. A soft clip (tanh) would round those peaks instead, but it
//! bends the waveform of every loud sample whether or not it would have
//! clipped. Here the gain is lowered just enough for a frame's peak to stay
//! under [`CEILING`], and raised again slowly afterwards, so the waveform
//! keeps its shape and only loudness is given up. A whole frame is in hand
//! before it is written, so the limiter sees each frame's peak in advance
//! without adding any delay.
//!
//! The talking dot is decided before any of this (`net::audio`), so the
//! listener's setting never changes whether someone is shown talking.

/// The highest a person's volume can be set: 200% on the slider.
pub const SET_MAX: f32 = 2.0;

/// The gain that setting plays at: the square of it, see [`heard`].
pub const MAX: f32 = SET_MAX * SET_MAX;

/// The peak a boosted frame is held under: about -1 dBFS, below the mixer's
/// clip so a little of another person on top does not tip it over.
pub(crate) const CEILING: f32 = 0.9;

/// How long the gain takes to climb back from 1 to [`MAX`] after the
/// limiter lowered it, and the pace a raised slider is followed at. Slow
/// enough that the return is not heard as pumping between syllables (judged
/// from what limiters commonly use, not tested by ear here).
const RELEASE_SECS: f32 = 0.25;

/// A person's volume as set, from whatever a caller holds: clamped to
/// `0.0..=`[`SET_MAX`], with anything non-finite read as the default.
pub fn clamp(volume: f32) -> f32 {
    if volume.is_finite() { volume.clamp(0.0, SET_MAX) } else { 1.0 }
}

/// The gain a set volume plays at: its square. Loudness as heard grows
/// roughly with the logarithm of the signal, so a slider that multiplied
/// the signal directly did little down to 50% and nearly everything in its
/// last fifth, and 200% was a modest lift. Squared, 50% is a quarter of
/// the signal (about half as loud to the ear), 200% is four times (about
/// twice as loud), and 100% is still exactly 1.
pub(crate) fn heard(set: f32) -> f32 {
    let set = clamp(set);
    set * set
}

/// A gain, whatever arithmetic produced it: `0.0..=`[`MAX`], non-finite
/// read as unity.
fn gain(gain: f32) -> f32 {
    if gain.is_finite() { gain.clamp(0.0, MAX) } else { 1.0 }
}

/// The gain a person plays at: where they are, times what we set for them
/// as it is [`heard`].
/// `place` is the out-of-room volume while they are outside our subroom
/// (zero while that is muted) and 1 otherwise.
pub(crate) fn total(place: f32, personal: f32) -> f32 {
    let place = if place.is_finite() { place.clamp(0.0, 1.0) } else { 1.0 };
    place * heard(personal)
}

/// Splits a total volume into the sink's share (`0.0..=1.0`) and the boost
/// applied to the samples (`1.0..=`[`MAX`]). One of the two is always 1.
pub(crate) fn split(total: f32) -> (f32, f32) {
    let total = gain(total);
    (total.min(1.0), total.max(1.0))
}

/// The boost and its limiter, for one person's sink.
pub(crate) struct Boost {
    /// The gain the last sample was played at.
    applied: f32,
    /// How far the gain may climb per sample frame.
    step: f32,
}

impl Boost {
    pub(crate) fn new(rate: u32) -> Self {
        let frames = (rate.max(1) as f32 * RELEASE_SECS).max(1.0);
        Self { applied: 1.0, step: (MAX - 1.0) / frames }
    }

    /// Applies `boost` (`1.0..=`[`MAX`]) to interleaved `samples` in place,
    /// lowered as far as the frame's peak needs. Returns whether anything
    /// was touched: **at a boost of 1 with nothing left to ramp down, the
    /// samples are left exactly as they came**, so a person at 100% or below
    /// is played as before this existed.
    pub(crate) fn apply(&mut self, samples: &mut [f32], channels: usize, boost: f32) -> bool {
        let boost = gain(boost).max(1.0);
        if boost == 1.0 && self.applied == 1.0 {
            return false;
        }
        let channels = channels.max(1);
        // A non-finite sample would otherwise be multiplied into the mix.
        let mut peak = 0.0f32;
        for sample in samples.iter_mut() {
            if !sample.is_finite() {
                *sample = 0.0;
            }
            peak = peak.max(sample.abs());
        }
        // The most this frame can take; never below unity, which is what it
        // would have been played at without a boost.
        let limit = if peak * boost > CEILING { (CEILING / peak).max(1.0) } else { boost };
        let frames = samples.len() / channels;
        let start = self.applied;
        let end = if limit < start {
            limit
        } else {
            (start + self.step * frames as f32).min(limit)
        };
        // Down at once when this frame would go over at the current gain:
        // that is what a limiter is for, and a louder frame masks the step.
        // Down by a slider, or up for any reason, ramps across the frame.
        // Every gain on a ramp lies between `start` and `end`, and a ramp
        // down only happens when `start` already fits, so none exceeds
        // `limit`.
        let instant = limit < start && peak * start > CEILING;
        for (index, frame) in samples.chunks_exact_mut(channels).enumerate() {
            let gain = if instant || frames == 0 {
                end
            } else {
                start + (end - start) * (index + 1) as f32 / frames as f32
            };
            for sample in frame {
                *sample = (*sample * gain).clamp(-1.0, 1.0);
            }
        }
        self.applied = end;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: u32 = 48_000;
    /// One 20 ms stereo frame.
    const FRAME: usize = 960 * 2;

    fn tone(level: f32) -> Vec<f32> {
        (0..FRAME).map(|i| level * ((i / 2) as f32 * 0.05).sin()).collect()
    }

    fn peak(samples: &[f32]) -> f32 {
        samples.iter().fold(0.0f32, |peak, s| peak.max(s.abs()))
    }

    #[test]
    fn a_boost_of_one_leaves_the_samples_exactly_as_they_were() {
        let mut boost = Boost::new(RATE);
        let original = tone(0.95);
        let mut samples = original.clone();
        assert!(!boost.apply(&mut samples, 2, 1.0));
        assert_eq!(
            samples.iter().map(|s| s.to_bits()).collect::<Vec<_>>(),
            original.iter().map(|s| s.to_bits()).collect::<Vec<_>>(),
            "not even a multiply by one"
        );
    }

    #[test]
    fn a_quiet_voice_is_doubled_once_the_ramp_is_done() {
        let mut boost = Boost::new(RATE);
        // 250 ms of ramp is under thirteen frames.
        for _ in 0..13 {
            boost.apply(&mut tone(0.1), 2, 2.0);
        }
        let original = tone(0.1);
        let mut samples = original.clone();
        assert!(boost.apply(&mut samples, 2, 2.0));
        for (out, input) in samples.iter().zip(&original) {
            assert!((out - input * 2.0).abs() < 1e-6, "{out} is not twice {input}");
        }
    }

    #[test]
    fn a_loud_voice_never_passes_the_ceiling() {
        let mut boost = Boost::new(RATE);
        for level in [0.1, 0.3, 0.6, 0.8, 0.45, 0.85, 0.2, 0.9] {
            for _ in 0..20 {
                let mut samples = tone(level);
                boost.apply(&mut samples, 2, 2.0);
                assert!(peak(&samples) <= CEILING + 1e-6, "{level}: peak {}", peak(&samples));
            }
        }
    }

    #[test]
    fn the_limiter_never_turns_anyone_below_unity() {
        // Already over the ceiling unboosted: played as it would be at 100%.
        let mut boost = Boost::new(RATE);
        let original = tone(0.98);
        let mut samples = original.clone();
        boost.apply(&mut samples, 2, 2.0);
        for (out, input) in samples.iter().zip(&original) {
            assert!((out - input).abs() < 1e-6);
        }
    }

    #[test]
    fn after_a_loud_burst_the_gain_climbs_back_steadily() {
        let mut boost = Boost::new(RATE);
        for _ in 0..20 {
            boost.apply(&mut tone(0.1), 2, 2.0);
        }
        boost.apply(&mut tone(0.9), 2, 2.0);
        assert!((boost.applied - 1.0).abs() < 1e-3, "pulled down to unity: {}", boost.applied);
        let per_frame = (MAX - 1.0) * 0.02 / RELEASE_SECS;
        let mut last = boost.applied;
        for _ in 0..20 {
            boost.apply(&mut tone(0.1), 2, 2.0);
            assert!(boost.applied >= last, "never falls back while quiet");
            assert!(boost.applied - last <= per_frame + 1e-4, "climbs no faster than the release");
            last = boost.applied;
        }
        assert_eq!(last, 2.0, "back to the full boost");
    }

    #[test]
    fn a_slider_change_moves_the_gain_with_no_step() {
        let mut boost = Boost::new(RATE);
        for _ in 0..20 {
            boost.apply(&mut tone(0.1), 2, 2.0);
        }
        // Flat input, so a step in the gain is a step in the output.
        let mut samples = vec![0.1f32; FRAME];
        boost.apply(&mut samples, 2, 1.0);
        let biggest = samples.windows(2).map(|w| (w[1] - w[0]).abs()).fold(0.0f32, f32::max);
        assert!(biggest < 1e-3, "jumped by {biggest}");
        assert!((samples[FRAME - 1] - 0.1).abs() < 1e-6, "ends at unity");
        // And at unity it lets go of the samples again.
        let mut again = vec![0.1f32; FRAME];
        assert!(!boost.apply(&mut again, 2, 1.0));
    }

    #[test]
    fn nothing_non_finite_gets_out() {
        let mut boost = Boost::new(RATE);
        let mut samples = vec![f32::NAN, f32::INFINITY, 0.5, f32::NEG_INFINITY];
        boost.apply(&mut samples, 2, 2.0);
        assert!(samples.iter().all(|s| s.is_finite() && s.abs() <= 1.0), "{samples:?}");
        for bad in [f32::NAN, f32::INFINITY] {
            let mut samples = tone(0.1);
            let original = samples.clone();
            assert!(!Boost::new(RATE).apply(&mut samples, 2, bad), "{bad} is read as no boost");
            assert_eq!(samples, original);
        }
    }

    #[test]
    fn where_they_are_and_what_we_set_multiply() {
        assert_eq!(total(1.0, 1.5), 2.25);
        assert_eq!(total(0.2, 2.0), 0.8);
        assert_eq!(total(0.0, 2.0), 0.0, "a muted subroom stays muted");
        assert_eq!(total(1.0, 0.0), 0.0);
        assert_eq!(total(1.0, 7.0), MAX);
        assert_eq!(total(f32::NAN, 0.5), 0.25);
    }

    #[test]
    fn a_set_volume_is_heard_as_its_square() {
        assert_eq!(heard(0.0), 0.0);
        assert_eq!(heard(0.5), 0.25);
        assert_eq!(heard(1.0), 1.0, "the default is untouched");
        assert_eq!(heard(2.0), MAX);
        assert_eq!(heard(9.0), MAX);
        assert_eq!(heard(f32::NAN), 1.0);
    }

    #[test]
    fn the_sink_takes_up_to_one_and_the_boost_the_rest() {
        assert_eq!(split(0.4), (0.4, 1.0));
        assert_eq!(split(1.0), (1.0, 1.0));
        assert_eq!(split(1.6), (1.0, 1.6));
        assert_eq!(split(5.0), (1.0, MAX));
        assert_eq!(split(-1.0), (0.0, 1.0));
        assert_eq!(split(f32::NAN), (1.0, 1.0));
    }
}
