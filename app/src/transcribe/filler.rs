//! Words a model invents from a cough or a key, caught by their text. Pure.
//!
//! **Parakeet answers some non-speech with a word.** A cough, a burst of
//! typing or a fan that gets past the voice detector comes back as "Yeah.",
//! "Okay." or "Uh" rather than as nothing. The detector cannot be made
//! stricter without losing real short words (`audio::segment`'s
//! `MIN_VOICED`), so the transcriber drops a segment that is both short
//! ([`SHORT`]) and, as text, one word from [`FILLERS`]. Only for a model
//! whose table entry says it does this (`invents_fillers`): the Moonshine
//! models invented nothing in the same measurements, so for them the rule
//! would cost real words and catch nothing.
//!
//! **What it costs is real backchannel.** Through the detector, with its
//! pre-roll and the quiet kept at the end, a spoken "yeah" is as long as an
//! invented one, so the rule cannot tell them apart and drops both.
//! Measured on the speech measurements' own outputs (detector without the
//! loudness floor, the cutting `audio::segment` reproduces to within a
//! frame), one run each, [`SHORT`] = 1.15 s and [`FILLERS`] as here:
//!
//! | Set | Model | Segments with text | Dropped |
//! |---|---|---|---|
//! | non-speech (coughs, typing, fan, piano, hiss) | Parakeet | 7 | 7: "Yeah." ×5, "Okay.", "Uh" (0.61-1.14 s) |
//! | non-speech | Moonshine Small, Medium | 0 | 0 |
//! | meeting headsets, two streams, 8 min | Parakeet | 175 | 20 |
//! | meeting headsets | Moonshine Small / Medium | 171 / 176 | 14 / 15 |
//! | audiobook readings, clean and harder | all three | 98, 131 | 0 |
//!
//! Of Parakeet's 20 on the meetings, matched to the reference by time:
//! 13 overlap an utterance that is a lone "yeah" or "okay" (real words
//! lost, observed), 1 a lone "hmm", and 6 a longer utterance, where the
//! segment held a fragment (2 of those plainly a real "yeah" at the end of
//! "um otherwise yeah" and "yeah so yeah"; the other 4 came out as a wrong
//! word anyway). So about one segment in twelve on meeting speech, each a
//! one-word backchannel, against every invented word in the non-speech set
//! (inferred to hold in real calls; not yet measured in one). The
//! transcriber counts what it drops, so that can be watched.
//!
//! Run again through this app's own cutter, fed the same recordings at
//! 48 kHz in 20 ms stretches as a peer's decoded voice is, with Parakeet on
//! Metal (one run, `worker`'s ignored `what_the_filler_rule_drops`): the
//! same 7 inventions on the non-speech set, all dropped, and 19 of 175
//! segments with text dropped on the meetings, every one a lone "Yeah." or
//! "Okay." of 0.82-1.14 s.
//!
//! **Why 1.15 s:** the longest invented word was 1.14 s. At 1.0 s the rule
//! would let 3 of the 7 through and still drop 7 real ones; at 1.2 s it
//! drops 31 on the meetings for nothing more caught.

use std::time::Duration;

/// A segment at least this long is never dropped by its text.
pub const SHORT: Duration = Duration::from_millis(1_150);

/// What a lone invented word can be, lower case, without punctuation.
///
/// "yeah", "okay" and "uh" are what Parakeet was seen to invent; "you" is
/// what Moonshine Small gave for a "hmm". The rest are the same words spelt
/// otherwise and the hesitation sounds, which say nothing on their own
/// either way.
pub const FILLERS: &[&str] = &["yeah", "okay", "ok", "uh", "um", "you", "huh", "hmm", "mm"];

/// Whether `text`, transcribed from a segment `length` long, is a filler
/// the model is likely to have invented and should be dropped.
pub fn invented(text: &str, length: Duration) -> bool {
    if length >= SHORT {
        return false;
    }
    let mut words = words(text);
    match (words.next(), words.next()) {
        (Some(word), None) => FILLERS.contains(&word.as_str()),
        _ => false,
    }
}

/// The words of `text`, lower case, keeping letters, digits and
/// apostrophes inside a word. "Mm-hmm" is one word, "mmhmm".
fn words(text: &str) -> impl Iterator<Item = String> + '_ {
    text.split_whitespace()
        .map(|word| {
            word.chars()
                .filter(|c| c.is_alphanumeric() || *c == '\'')
                .flat_map(char::to_lowercase)
                .collect::<String>()
                .trim_matches('\'')
                .to_string()
        })
        .filter(|word| !word.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ms(ms: u64) -> Duration {
        Duration::from_millis(ms)
    }

    #[test]
    fn a_short_lone_filler_is_dropped() {
        for text in ["Yeah.", "Okay.", "Uh", "you", "Hmm?", "Huh?", "OK!", "  yeah  ", "'Yeah'"] {
            assert!(invented(text, ms(900)), "{text:?}");
        }
    }

    #[test]
    fn the_longest_invention_measured_is_caught_and_the_limit_is_kept() {
        assert!(invented("Okay.", ms(1_140)));
        assert!(!invented("Okay.", SHORT));
        assert!(!invented("Yeah.", ms(2_000)));
    }

    #[test]
    fn more_than_one_word_is_never_dropped() {
        for text in ["Yeah, yeah.", "Okay so", "Yeah. Okay.", "uh huh"] {
            assert!(!invented(text, ms(500)), "{text:?}");
        }
    }

    #[test]
    fn other_short_words_are_kept() {
        for text in ["No.", "Right.", "Yep.", "Sure.", "Alright.", "Mm-hmm.", "Exactly.", "Yes"] {
            assert!(!invented(text, ms(500)), "{text:?}");
        }
    }

    /// Empty text is not a filler: the transcriber drops it for being
    /// empty, and counts it apart.
    #[test]
    fn nothing_is_not_a_filler() {
        for text in ["", "   ", ".", "..."] {
            assert!(!invented(text, ms(500)), "{text:?}");
        }
    }
}
