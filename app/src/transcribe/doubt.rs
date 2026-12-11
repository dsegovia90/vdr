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

/// Under this, a short line is taken for an invention.
pub const FLOOR: f32 = 0.62;

/// The most words a line this applies to has.
const WORDS: usize = 2;

/// Segments this long or longer are never doubted.
const SHORT: Duration = Duration::from_secs(2);

/// Whether a line is short enough for its confidence to be looked at.
pub fn short(text: &str, length: Duration) -> bool {
    length < SHORT && text.split_whitespace().count() <= WORDS
}

/// Whether to drop a line: [`short`], and the model less sure than
/// [`FLOOR`]. A model that gives no confidence is never doubted.
pub fn doubtful(text: &str, length: Duration, confidence: Option<f32>) -> bool {
    short(text, length) && confidence.is_some_and(|confidence| confidence < FLOOR)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SECOND: Duration = Duration::from_secs(1);

    #[test]
    fn an_unsure_short_word_is_dropped() {
        assert!(doubtful("Yeah.", SECOND, Some(0.55)));
        assert!(doubtful("Mm hmm.", SECOND, Some(0.61)));
    }

    #[test]
    fn a_sure_short_word_is_kept() {
        assert!(!doubtful("No.", SECOND, Some(0.62)));
        assert!(!doubtful("Yeah.", SECOND, Some(0.95)));
    }

    #[test]
    fn longer_lines_are_never_doubted() {
        assert!(!doubtful("I think so.", SECOND, Some(0.2)));
        assert!(!doubtful("Yeah.", Duration::from_secs(2), Some(0.2)));
        assert!(!short("one two three", SECOND));
    }

    #[test]
    fn a_model_that_gives_no_confidence_is_never_doubted() {
        assert!(!doubtful("Yeah.", SECOND, None));
    }
}
