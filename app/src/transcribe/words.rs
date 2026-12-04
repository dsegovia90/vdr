//! "Words to know": names and terms the person lists so the speech model
//! spells them right, and the one cleaning every list goes through, whether
//! typed, saved or read back from a hand-edited settings file (pure).
//!
//! **Case is kept and compared exactly.** The runtime matches a term in the
//! case it is listed in (only its first letter is also tried flipped), so
//! "vdr" and "VDR" are two different terms to it, and both may be wanted.
//!
//! **A term that is too long is cut, not dropped**, so it stays in the list
//! the tab shows, where it can be seen and removed. Dropping it would lose
//! it without a word.
//!
//! **Order is kept**: the runtime takes the terms in priority order.

/// The longest term kept, in characters. Product names and jargon are a
/// few words; anything longer is a sentence, which the list is not for.
pub const TERM_MAX: usize = 64;

/// The most terms kept. The measurements listed a few dozen; this is room
/// to spare without the list becoming a dictionary.
pub const COUNT_MAX: usize = 200;

/// The list as it is used: control characters removed, white space trimmed
/// and runs of it made one space, empty terms and repeats dropped, each cut
/// to [`TERM_MAX`] characters, at most [`COUNT_MAX`], first come first kept.
pub fn clean<I, S>(terms: I) -> Vec<String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut kept: Vec<String> = Vec::new();
    for term in terms {
        if kept.len() >= COUNT_MAX {
            break;
        }
        let Some(term) = clean_one(term.as_ref()) else { continue };
        if !kept.contains(&term) {
            kept.push(term);
        }
    }
    kept
}

fn clean_one(term: &str) -> Option<String> {
    let spaced: String = term.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
    let joined = spaced.split_whitespace().collect::<Vec<_>>().join(" ");
    let cut: String = joined.chars().take(TERM_MAX).collect();
    let cut = cut.trim_end();
    (!cut.is_empty()).then(|| cut.to_string())
}

/// What was typed into the field, as terms: one per line or separated by
/// commas. Not cleaned; [`clean`] does that with the rest of the list.
pub fn split(typed: &str) -> impl Iterator<Item = &str> {
    typed.split([',', '\n', '\r'])
}

/// `list` with what was typed added at its end, cleaned.
pub fn add(list: &[String], typed: &str) -> Vec<String> {
    clean(list.iter().map(String::as_str).chain(split(typed)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trims_drops_empties_and_repeats_and_keeps_order() {
        assert_eq!(clean(["  Parakeet ", "", "   ", "MoQ", "Parakeet", "iroh"]), ["Parakeet", "MoQ", "iroh"]);
    }

    #[test]
    fn case_makes_a_different_term() {
        assert_eq!(clean(["vdr", "VDR", "vdr"]), ["vdr", "VDR"]);
    }

    #[test]
    fn control_characters_go_and_inner_space_is_one_space() {
        assert_eq!(clean(["Blitz\u{0}Dom", "a\tb", "two   words", "\u{7}\u{1b}"]), ["Blitz Dom", "a b", "two words"]);
    }

    #[test]
    fn a_long_term_is_cut_at_a_character_not_a_byte() {
        let long = "é".repeat(TERM_MAX + 10);
        let kept = clean([long.as_str()]);
        assert_eq!(kept[0].chars().count(), TERM_MAX);
        // Cut where a space was: no trailing space is left.
        let spaced = format!("{} tail", "x".repeat(TERM_MAX - 1));
        assert_eq!(clean([spaced.as_str()]), ["x".repeat(TERM_MAX - 1)]);
    }

    #[test]
    fn at_most_the_cap_the_first_ones_kept() {
        let many: Vec<String> = (0..COUNT_MAX + 50).map(|k| format!("term{k}")).collect();
        let kept = clean(&many);
        assert_eq!(kept.len(), COUNT_MAX);
        assert_eq!(kept.first().map(String::as_str), Some("term0"));
        assert_eq!(kept.last().map(String::as_str), Some(format!("term{}", COUNT_MAX - 1).as_str()));
    }

    #[test]
    fn typed_text_splits_on_commas_and_lines_and_adds_at_the_end() {
        let list = vec!["MoQ".to_string()];
        assert_eq!(add(&list, "iroh, Blitz\nStylo,,MoQ\r\nVello "), ["MoQ", "iroh", "Blitz", "Stylo", "Vello"]);
        assert_eq!(add(&list, "  "), ["MoQ"]);
    }
}
