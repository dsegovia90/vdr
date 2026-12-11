//! Which short lines are more likely the model's invention than anything
//! said.
//!
//! **The model writes "Yeah." or "Okay." for a cough, a key or a second of
//! room noise**: any clip of about a second or less gets a filler word,
//! whatever is in it, and a stray trigger of the voice detector is a clip
//! of that length. With an open microphone and nobody talking the
//! transcript fills with them.
//!
//! **Its own confidence tells the two apart where nothing else measured
//! did.** On test recordings the least sure token of an invented word on
//! noise scored 0.51 to 0.64 (seven of them), and of a real short reply
//! never under 0.62 (172 of them, median 0.95 when right). Loudness cannot:
//! real quiet replies are quieter than coughs and typing. Padding the clip
//! with quiet removed the inventions and turned one right reply in eleven
//! into a wrong one.
//!
//! So a line is dropped only when it is short in both senses, a word or two
//! from under two seconds of audio, and the model was that unsure of it. A
//! real one-word answer the model was sure of is always a line. The floor
//! comes from few noise recordings and none from a laptop microphone, so it
//! is the number to revisit.

use std::time::Duration;

/// Under this, a short line is taken for an invention, unless the
/// Experimental tab's dial says otherwise.
pub const FLOOR: f32 = 0.62;

/// One press of the dial.
const STEP: f32 = 0.02;

/// The highest the dial goes: at 1 every short line would go.
const TOP: f32 = 0.98;

/// A floor as the dial holds it: two decimals, from 0 (nothing is dropped)
/// to [`TOP`].
pub fn clean(floor: f32) -> f32 {
    if !floor.is_finite() {
        return FLOOR;
    }
    (floor.clamp(0.0, TOP) * 100.0).round() / 100.0
}

/// The floor one press up or down from `floor`.
pub fn stepped(floor: f32, up: bool) -> f32 {
    clean(if up { floor + STEP } else { floor - STEP })
}

/// The most words a line this applies to has.
const WORDS: usize = 2;

/// Segments this long or longer are never doubted.
const SHORT: Duration = Duration::from_secs(2);

/// The confidence of the token the model was least sure of, from each
/// token's; `None` when the model gave none. The runtime says "not
/// produced" as NaN for some models and as a plain zero for others
/// (Moonshine writes 0.0 for every token, read in its source), so neither
/// counts: taken at its word, a zero would drop every short line such a
/// model writes.
pub fn least_sure(tokens: impl Iterator<Item = f32>) -> Option<f32> {
    tokens.filter(|p| p.is_finite() && *p > 0.0).reduce(f32::min)
}

/// Whether a line is short enough for its confidence to be looked at.
pub fn short(text: &str, length: Duration) -> bool {
    length < SHORT && text.split_whitespace().count() <= WORDS
}

/// Whether to drop a line: [`short`], and the model less sure than `floor`.
/// A model that gives no confidence is never doubted.
pub fn doubtful(text: &str, length: Duration, confidence: Option<f32>, floor: f32) -> bool {
    short(text, length) && confidence.is_some_and(|confidence| confidence < floor)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SECOND: Duration = Duration::from_secs(1);

    #[test]
    fn an_unsure_short_word_is_dropped() {
        assert!(doubtful("Yeah.", SECOND, Some(0.55), FLOOR));
        assert!(doubtful("Mm hmm.", SECOND, Some(0.61), FLOOR));
    }

    #[test]
    fn a_sure_short_word_is_kept() {
        assert!(!doubtful("No.", SECOND, Some(0.62), FLOOR));
        assert!(!doubtful("Yeah.", SECOND, Some(0.95), FLOOR));
    }

    #[test]
    fn longer_lines_are_never_doubted() {
        assert!(!doubtful("I think so.", SECOND, Some(0.2), FLOOR));
        assert!(!doubtful("Yeah.", Duration::from_secs(2), Some(0.2), FLOOR));
        assert!(!short("one two three", SECOND));
    }

    #[test]
    fn the_dial_moves_in_steps_and_stays_in_range() {
        assert_eq!(stepped(0.62, true), 0.64);
        assert_eq!(stepped(0.62, false), 0.60);
        assert_eq!(stepped(0.0, false), 0.0);
        assert_eq!(stepped(0.98, true), 0.98);
        assert_eq!(clean(f32::NAN), FLOOR);
        // At zero nothing is dropped, however unsure.
        assert!(!doubtful("Yeah.", SECOND, Some(0.01), 0.0));
    }

    #[test]
    fn a_model_that_gives_no_confidence_is_never_doubted() {
        assert!(!doubtful("Yeah.", SECOND, None, FLOOR));
        // Zeros and NaNs are "not produced", whichever a model writes.
        assert_eq!(least_sure([0.0, 0.0].into_iter()), None);
        assert_eq!(least_sure([f32::NAN].into_iter()), None);
        assert_eq!(least_sure(std::iter::empty()), None);
        assert_eq!(least_sure([0.9, 0.55, 0.0, 0.7].into_iter()), Some(0.55));
    }
}
