//! What the transcript panel holds and does, with no window: the lines in the
//! order they were said, a marked range, the text a copy puts on the
//! clipboard, and whether the pane is at its bottom.
//!
//! **Lines arrive out of order.** The transcriber takes the oldest waiting
//! segment first, but a long turn reaches it only when it ends, after a
//! shorter reply that started later. So each line is inserted by when it
//! was said; two that started at the same instant keep their arrival order.
//!
//! **The panel keeps the last [`CAP`] lines.** Past that the oldest goes,
//! and is counted, so the panel can say how many are only in the file. A
//! late line older than everything kept goes the same way. The file is the
//! whole record; this is a view of its end.
//!
//! **Each speaker's name has a colour, given in the order people first
//! speak**: the first peer heard takes the first of [`COLOURS`], the next
//! the second, round again past the last. Nothing is drawn by chance, so two
//! people share a colour only once more than [`COLOURS`] have spoken. It is
//! per join and per machine, and our own lines keep their own colour, which
//! is not one of these.
//!
//! **A program's post is an entry too** ([`Item::Post`]), placed by when it
//! arrived among lines placed by when they were said, so it sits where it
//! came in the conversation. It is copied as the file writes it, marked so
//! it cannot be read as anyone's speech.
//!
//! **A range is held by line, not by position**: an insert moves positions,
//! and a line said between the two ends that arrives late belongs in it.

use std::collections::VecDeque;
use std::time::SystemTime;

use crate::transcribe::file::Stamp;
use crate::transcribe::worker::{Line, Post, Status};

/// The most lines the panel keeps.
pub const CAP: usize = 2000;

/// How many colours speakers' names are told apart by; the panel holds the
/// classes.
pub const COLOURS: usize = 8;

/// How near its bottom, in pixels, the pane still counts as following: a
/// scroll that stops a few pixels short is not a decision to read back.
const SLACK: f64 = 24.0;

/// What an entry holds: something said, or a program's post.
#[derive(Clone, Debug, PartialEq)]
pub enum Item {
    Line(Line),
    Post(Post),
}

impl Item {
    /// When it was said, or when the post arrived: what it is placed by.
    pub fn at(&self) -> SystemTime {
        match self {
            Item::Line(line) => line.started,
            Item::Post(post) => post.at,
        }
    }
}

/// One entry, with an id that stays with it while others come and go.
#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    pub id: u64,
    pub item: Item,
}

/// The lines kept, oldest first.
#[derive(Debug, Default)]
pub struct Lines {
    entries: VecDeque<Entry>,
    next: u64,
    /// Lines let go to stay within the cap.
    trimmed: u64,
    /// The peers who have spoken, in the order they first did. Kept past
    /// the cap, so nobody changes colour when their first line goes.
    speakers: Vec<String>,
}

impl Lines {
    /// Puts `line` where its start time says, keeping at most [`CAP`].
    pub fn insert(&mut self, line: Line) {
        self.insert_within(Item::Line(line), CAP);
    }

    /// Puts a program's post where its arrival says, as [`insert`](Self::insert).
    pub fn post(&mut self, post: Post) {
        self.insert_within(Item::Post(post), CAP);
    }

    fn insert_within(&mut self, item: Item, cap: usize) {
        let at = self.entries.partition_point(|entry| entry.item.at() <= item.at());
        if at == 0 && self.entries.len() >= cap {
            // Older than everything kept, with no room: it would be the
            // first to go.
            self.trimmed += 1;
            return;
        }
        // A post is nobody's speech, and takes no colour.
        match &item {
            Item::Line(line) if !line.own && !self.speakers.contains(&line.id) => self.speakers.push(line.id.clone()),
            _ => {}
        }
        let id = self.next;
        self.next += 1;
        self.entries.insert(at, Entry { id, item });
        while self.entries.len() > cap {
            self.entries.pop_front();
            self.trimmed += 1;
        }
    }

    pub fn entries(&self) -> &VecDeque<Entry> {
        &self.entries
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// How many lines were let go for the cap.
    pub fn trimmed(&self) -> u64 {
        self.trimmed
    }

    /// Which of the [`COLOURS`] a line's speaker has; `None` for our own
    /// lines.
    pub fn colour(&self, line: &Line) -> Option<usize> {
        if line.own {
            return None;
        }
        self.speakers.iter().position(|id| *id == line.id).map(|at| at % COLOURS)
    }

    /// Where the line with `id` is now.
    pub fn position(&self, id: u64) -> Option<usize> {
        self.entries.iter().position(|entry| entry.id == id)
    }

    /// Everything gone, as at a new join, colours included. Ids keep counting, so a range
    /// held from before can never match a new line.
    pub fn clear(&mut self) {
        self.entries.clear();
        self.trimmed = 0;
        self.speakers.clear();
    }
}

/// A marked range: a first click, then a last.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Selection {
    first: Option<u64>,
    last: Option<u64>,
}

impl Selection {
    /// A click on the line `id`: the first end, then the last, then a new
    /// range starting there. A second click on a line marked alone unmarks
    /// it, so there is a way back to nothing marked without the button.
    pub fn click(self, id: u64) -> Self {
        match (self.first, self.last) {
            (Some(first), None) if first == id => Self::default(),
            (Some(first), Some(last)) if first == id && last == id => Self::default(),
            (Some(first), None) => Self { first: Some(first), last: Some(id) },
            _ => Self { first: Some(id), last: None },
        }
    }

    pub fn is_empty(&self) -> bool {
        self.first.is_none()
    }

    /// One end chosen, waiting for the other.
    pub fn waiting(&self) -> bool {
        self.first.is_some() && self.last.is_none()
    }

    /// The marked positions, inclusive, in order whichever end came first.
    /// A range waiting for its last line is its first line alone.
    pub fn range(&self, lines: &Lines) -> Option<(usize, usize)> {
        let first = lines.position(self.first?)?;
        let last = match self.last {
            Some(id) => lines.position(id)?,
            None => first,
        };
        Some((first.min(last), first.max(last)))
    }

    /// Itself, or nothing once a line it ends on has gone.
    pub fn kept(self, lines: &Lines) -> Self {
        let gone = |id: Option<u64>| id.is_some_and(|id| lines.position(id).is_none());
        if gone(self.first) || gone(self.last) { Self::default() } else { self }
    }
}

/// The time of day a line is shown with: local, as the transcript file has
/// it, so the panel, a copy and the file agree.
pub fn clock(at: SystemTime) -> String {
    Stamp::local(at).time(':')
}

/// Who said a line, as shown and copied: their name, "You" for our own
/// with none set, or a stranger's short id.
pub fn speaker(line: &Line) -> String {
    match (&line.name, line.own) {
        (Some(name), _) => name.clone(),
        (None, true) => "You".to_string(),
        (None, false) => crate::name::short(&line.id),
    }
}

/// What a post's tool is called on screen: its name, or "Tool".
pub fn tool(post: &Post) -> String {
    post.tool.clone().unwrap_or_else(|| "Tool".to_string())
}

/// One entry as a copy writes it: exactly as the transcript file does, so a
/// copy and the file read the same. A post can be several lines.
pub fn copy_line(item: &Item) -> String {
    match item {
        Item::Line(line) => crate::transcribe::file::show_line(line),
        Item::Post(post) => crate::transcribe::file::show_post(post),
    }
}

/// What a copy puts on the clipboard: one entry after another, each ending
/// in a newline.
pub fn copy_text<'a>(entries: impl IntoIterator<Item = &'a Entry>) -> String {
    entries.into_iter().map(|entry| copy_line(&entry.item) + "\n").collect()
}

/// Whether the pane is at its bottom, from its `scroll` event.
///
/// `max` is the event's `scroll_height`, which in blitz is how far the pane
/// can scroll (taffy's `Layout::scroll_height`: the overflow less the box),
/// not a browser's content height.
pub fn at_bottom(top: f64, max: f64) -> bool {
    top >= max - SLACK
}

/// What the panel's heading says the transcriber is doing; `dropped` is how
/// many segments this turn-on has let go unheard while behind.
pub fn status_text(status: &Status, dropped: u64) -> String {
    match status {
        Status::Off => "Off".to_string(),
        Status::Loading => "Loading the model\u{2026}".to_string(),
        Status::On if dropped == 0 => "Listening".to_string(),
        Status::On => format!("Listening \u{b7} {dropped} dropped while behind"),
        Status::Behind => format!("Behind \u{b7} {dropped} dropped so far"),
        Status::Paused => "Paused".to_string(),
        Status::Failed(reason) => format!("Failed: {reason}"),
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, UNIX_EPOCH};

    use super::*;

    fn line(at: u64, text: &str) -> Line {
        Line {
            started: UNIX_EPOCH + Duration::from_secs(at),
            length: Duration::from_secs(1),
            id: "abcdef0123456789".to_string(),
            own: false,
            name: Some("Ana".to_string()),
            text: text.to_string(),
        }
    }

    fn said_by(id: &str, at: u64) -> Line {
        Line { id: id.to_string(), ..line(at, "x") }
    }

    #[test]
    fn speakers_take_colours_in_the_order_they_first_speak() {
        let mut lines = Lines::default();
        // The second to speak is heard first: order is by arrival here,
        // not by when it was said.
        lines.insert(said_by("b", 20));
        lines.insert(said_by("a", 10));
        lines.insert(said_by("b", 30));
        assert_eq!(lines.colour(&said_by("b", 0)), Some(0));
        assert_eq!(lines.colour(&said_by("a", 0)), Some(1));
        assert_eq!(lines.colour(&said_by("nobody yet", 0)), None);
    }

    #[test]
    fn our_own_lines_take_no_colour_and_use_none_up() {
        let mut lines = Lines::default();
        let ours = Line { own: true, ..said_by("us", 10) };
        lines.insert(ours.clone());
        lines.insert(said_by("a", 20));
        assert_eq!(lines.colour(&ours), None);
        assert_eq!(lines.colour(&said_by("a", 0)), Some(0));
    }

    #[test]
    fn a_colour_outlives_the_cap_and_comes_round_again() {
        let mut lines = Lines::default();
        for (at, id) in (0..COLOURS as u64 + 1).zip('a'..) {
            lines.insert_within(Item::Line(said_by(&id.to_string(), at)), 2);
        }
        assert_eq!(lines.entries().len(), 2);
        assert_eq!(lines.colour(&said_by("a", 0)), Some(0));
        assert_eq!(lines.colour(&said_by("b", 0)), Some(1));
        // One more speaker than there are colours shares the first.
        assert_eq!(lines.colour(&said_by("i", 0)), Some(0));
    }

    #[test]
    fn a_new_join_starts_the_colours_again() {
        let mut lines = Lines::default();
        lines.insert(said_by("a", 10));
        lines.insert(said_by("b", 20));
        lines.clear();
        lines.insert(said_by("b", 30));
        assert_eq!(lines.colour(&said_by("b", 0)), Some(0));
        assert_eq!(lines.colour(&said_by("a", 0)), None);
    }

    fn texts(lines: &Lines) -> Vec<&str> {
        lines
            .entries()
            .iter()
            .map(|entry| match &entry.item {
                Item::Line(line) => line.text.as_str(),
                Item::Post(post) => post.text.as_str(),
            })
            .collect()
    }

    fn post(at: u64, text: &str) -> Post {
        Post { at: UNIX_EPOCH + Duration::from_secs(at), tool: Some("kepler".to_string()), text: text.to_string() }
    }

    #[test]
    fn a_post_goes_where_it_arrived_among_lines_said() {
        let mut lines = Lines::default();
        lines.insert(line(10, "a"));
        lines.insert(line(30, "c"));
        lines.post(post(20, "answer"));
        // Said before the post arrived, transcribed after: above it.
        lines.insert(line(15, "late"));
        assert_eq!(texts(&lines), ["a", "late", "answer", "c"]);
    }

    #[test]
    fn a_post_is_copied_as_the_file_writes_it() {
        let mut lines = Lines::default();
        lines.insert(line(10, "question"));
        lines.post(post(20, "one\ntwo"));
        let copied = copy_text(lines.entries());
        assert!(copied.contains("  Ana: question\n>> "), "{copied}");
        assert!(copied.ends_with("  kepler (tool): one\n>> two\n"), "{copied}");
        let ids: Vec<u64> = lines.entries().iter().map(|entry| entry.id).collect();
        let range = Selection::default().click(ids[0]).click(ids[1]);
        assert_eq!(range.range(&lines), Some((0, 1)));
        assert_eq!(tool(&post(1, "x")), "kepler");
        assert_eq!(tool(&Post { tool: None, ..post(1, "x") }), "Tool");
    }

    #[test]
    fn a_late_line_goes_where_it_was_said() {
        let mut lines = Lines::default();
        lines.insert(line(10, "a"));
        lines.insert(line(30, "c"));
        lines.insert(line(20, "b"));
        lines.insert(line(5, "first"));
        assert_eq!(texts(&lines), ["first", "a", "b", "c"]);
    }

    #[test]
    fn lines_said_at_once_keep_their_arrival_order() {
        let mut lines = Lines::default();
        lines.insert(line(10, "one"));
        lines.insert(line(10, "two"));
        lines.insert(line(10, "three"));
        assert_eq!(texts(&lines), ["one", "two", "three"]);
    }

    #[test]
    fn past_the_cap_the_oldest_go_and_are_counted() {
        let mut lines = Lines::default();
        for at in 0..5 {
            lines.insert_within(Item::Line(line(at, &at.to_string())), 3);
        }
        assert_eq!(texts(&lines), ["2", "3", "4"]);
        assert_eq!(lines.trimmed(), 2);
    }

    #[test]
    fn a_late_line_older_than_all_kept_is_dropped_when_full() {
        let mut lines = Lines::default();
        for at in 10..13 {
            lines.insert_within(Item::Line(line(at, &at.to_string())), 3);
        }
        lines.insert_within(Item::Line(line(1, "late")), 3);
        assert_eq!(texts(&lines), ["10", "11", "12"]);
        assert_eq!(lines.trimmed(), 1);
        // With room, it goes in at the front.
        lines.insert_within(Item::Line(line(1, "late")), 4);
        assert_eq!(texts(&lines), ["late", "10", "11", "12"]);
    }

    #[test]
    fn clearing_forgets_lines_and_the_count() {
        let mut lines = Lines::default();
        for at in 0..5 {
            lines.insert_within(Item::Line(line(at, "x")), 3);
        }
        let old = lines.entries()[0].id;
        lines.clear();
        assert!(lines.is_empty());
        assert_eq!(lines.trimmed(), 0);
        lines.insert(line(0, "new"));
        assert_ne!(lines.entries()[0].id, old);
    }

    fn three() -> (Lines, Vec<u64>) {
        let mut lines = Lines::default();
        for at in [10, 20, 30] {
            lines.insert(line(at, &at.to_string()));
        }
        let ids = lines.entries().iter().map(|entry| entry.id).collect();
        (lines, ids)
    }

    #[test]
    fn a_range_is_first_click_then_last_in_either_order() {
        let (lines, ids) = three();
        let one = Selection::default().click(ids[0]);
        assert!(one.waiting());
        assert_eq!(one.range(&lines), Some((0, 0)));
        assert_eq!(one.click(ids[2]).range(&lines), Some((0, 2)));
        let backwards = Selection::default().click(ids[2]).click(ids[1]);
        assert_eq!(backwards.range(&lines), Some((1, 2)));
        assert!(!backwards.waiting());
    }

    #[test]
    fn a_third_click_starts_again() {
        let (lines, ids) = three();
        let again = Selection::default().click(ids[0]).click(ids[2]).click(ids[1]);
        assert!(again.waiting());
        assert_eq!(again.range(&lines), Some((1, 1)));
    }

    #[test]
    fn one_click_is_a_range_of_one_and_the_same_line_again_is_none() {
        let (lines, ids) = three();
        assert_eq!(Selection::default().click(ids[1]).range(&lines), Some((1, 1)));
        assert_eq!(Selection::default().click(ids[1]).click(ids[1]).range(&lines), None);
    }

    #[test]
    fn a_line_arriving_late_inside_a_range_is_in_it() {
        let (mut lines, ids) = three();
        let range = Selection::default().click(ids[0]).click(ids[1]);
        lines.insert(line(15, "late"));
        assert_eq!(range.range(&lines), Some((0, 2)));
        assert_eq!(texts(&lines)[1], "late");
    }

    #[test]
    fn a_range_whose_end_has_gone_is_cleared() {
        let mut lines = Lines::default();
        for at in 0..3 {
            lines.insert_within(Item::Line(line(at, "x")), 3);
        }
        let first = lines.entries()[0].id;
        let last = lines.entries()[2].id;
        let range = Selection::default().click(first).click(last);
        assert_eq!(range.kept(&lines), range);
        lines.insert_within(Item::Line(line(9, "y")), 3);
        assert_eq!(range.range(&lines), None);
        assert!(range.kept(&lines).is_empty());
    }

    #[test]
    fn a_second_click_on_a_line_marked_alone_unmarks_it() {
        let once = Selection::default().click(7);
        assert!(!once.is_empty());
        assert!(once.click(7).is_empty());
        // A range is not undone by a click on one of its ends: that starts anew.
        let range = Selection::default().click(7).click(9);
        assert!(!range.click(7).is_empty());
    }

    #[test]
    fn the_clock_is_the_files() {
        let at = UNIX_EPOCH + Duration::from_secs(86_400 * 3 + 3600 * 13 + 60 * 4 + 5);
        assert_eq!(clock(at), Stamp::local(at).time(':'));
        assert_eq!(clock(at).len(), 8);
    }

    #[test]
    fn copied_lines_are_the_files_lines() {
        let mut ours = line(3600, "right, then the bounce");
        ours.own = true;
        ours.name = None;
        let mut lines = Lines::default();
        lines.insert(line(3599, "so the relay restarts"));
        lines.insert(ours);
        let copied = copy_text(lines.entries());
        let expected: String =
            lines.entries().iter().map(|entry| match &entry.item {
                Item::Line(line) => crate::transcribe::file::show_line(line) + "\n",
                Item::Post(_) => unreachable!("lines only"),
            }).collect();
        assert_eq!(copied, expected);
        assert!(copied.contains("  Ana: so the relay restarts\n"));
        assert!(copied.ends_with("  you: right, then the bounce\n"));
        assert_eq!(copy_text(lines.entries().range(1..2)).lines().count(), 1);
    }

    #[test]
    fn the_status_says_how_much_was_dropped() {
        assert_eq!(status_text(&Status::Loading, 0), "Loading the model\u{2026}");
        assert_eq!(status_text(&Status::On, 0), "Listening");
        assert_eq!(status_text(&Status::Behind, 3), "Behind \u{b7} 3 dropped so far");
        assert_eq!(status_text(&Status::On, 3), "Listening \u{b7} 3 dropped while behind");
        assert_eq!(status_text(&Status::Failed("no model".to_string()), 0), "Failed: no model");
        assert_eq!(status_text(&Status::Paused, 3), "Paused");
    }

    #[test]
    fn the_bottom_is_where_the_pane_cannot_scroll_further() {
        assert!(at_bottom(0.0, 0.0));
        assert!(at_bottom(500.0, 500.0));
        assert!(at_bottom(480.0, 500.0));
        assert!(!at_bottom(400.0, 500.0));
    }
}
