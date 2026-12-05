//! The segments waiting for the model, from everyone, oldest first. Pure.
//!
//! **One queue for everyone, because there is one model.** A loaded model
//! is a few hundred megabytes, and two on one machine run only about 1.6
//! times as fast as one (measured on Metal), so every person's segments
//! take turns. Oldest first by when each was said, so whoever spoke first
//! is written first, whoever's segment reached the queue first.
//!
//! **Bounded by the audio waiting, not by the count.** A segment is from a
//! fraction of a second to 15 s long, so a count would bound neither the
//! memory nor the delay. [`Queue::new`]'s bound is the most audio that may
//! wait; past it the oldest waiting segments are dropped, because on a
//! machine that cannot keep up the newest speech is what anyone still
//! wants to read. A drop starts an episode of being behind ([`Behind`]),
//! which lasts until the queue is empty again.

use std::time::{Duration, SystemTime};

/// What a time of being behind has cost so far.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Behind {
    /// Segments dropped unheard.
    pub segments: u64,
    /// The audio they held.
    pub audio: Duration,
}

struct Entry<T> {
    started: SystemTime,
    length: Duration,
    item: T,
}

pub struct Queue<T> {
    entries: Vec<Entry<T>>,
    /// The audio in `entries`.
    audio: Duration,
    bound: Duration,
    behind: Option<Behind>,
}

impl<T> Queue<T> {
    /// Holds at most `bound` of audio waiting; the newest segment is kept
    /// even when it alone is longer.
    pub fn new(bound: Duration) -> Self {
        Self { entries: Vec::new(), audio: Duration::ZERO, bound, behind: None }
    }

    /// Adds a segment said at `started`, `length` long, dropping the oldest
    /// waiting while there is more than the bound.
    pub fn push(&mut self, started: SystemTime, length: Duration, item: T) {
        self.entries.push(Entry { started, length, item });
        self.audio += length;
        while self.audio > self.bound && self.entries.len() > 1 {
            let oldest = self.oldest().expect("not empty");
            let dropped = self.entries.remove(oldest);
            self.audio -= dropped.length;
            self.missed(1, dropped.length);
        }
    }

    /// Counts segments lost before they reached the queue, which is being
    /// behind as much as one dropped from it. Zero is nothing.
    pub fn missed(&mut self, segments: u64, audio: Duration) {
        if segments == 0 {
            return;
        }
        let behind = self.behind.get_or_insert_with(Behind::default);
        behind.segments += segments;
        behind.audio += audio;
    }

    /// Takes the waiting segment said first.
    pub fn pop(&mut self) -> Option<T> {
        let oldest = self.oldest()?;
        let entry = self.entries.remove(oldest);
        self.audio -= entry.length;
        Some(entry.item)
    }

    /// While behind, what it has cost.
    pub fn behind(&self) -> Option<Behind> {
        self.behind
    }

    /// Ends a time of being behind once nothing is waiting, and says what
    /// it cost; `None` while anything waits or when it was not behind.
    pub fn caught_up(&mut self) -> Option<Behind> {
        if self.entries.is_empty() { self.behind.take() } else { None }
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// The audio waiting.
    pub fn audio(&self) -> Duration {
        self.audio
    }

    /// Ties go to the one that arrived first.
    fn oldest(&self) -> Option<usize> {
        self.entries.iter().enumerate().min_by_key(|(_, entry)| entry.started).map(|(at, _)| at)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(secs: u64) -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000 + secs)
    }

    fn s(secs: u64) -> Duration {
        Duration::from_secs(secs)
    }

    #[test]
    fn everyone_takes_turns_by_when_they_spoke() {
        let mut queue = Queue::new(s(120));
        // A long turn of Ada's reaches the queue after Bo's short reply,
        // though she began first.
        queue.push(at(10), s(2), "bo");
        queue.push(at(3), s(9), "ada");
        queue.push(at(12), s(1), "us");
        assert_eq!(queue.pop(), Some("ada"));
        assert_eq!(queue.pop(), Some("bo"));
        assert_eq!(queue.pop(), Some("us"));
        assert_eq!(queue.pop(), None);
        assert_eq!(queue.audio(), Duration::ZERO);
    }

    #[test]
    fn the_same_moment_goes_in_arrival_order() {
        let mut queue = Queue::new(s(120));
        queue.push(at(1), s(1), 1);
        queue.push(at(1), s(1), 2);
        assert_eq!(queue.pop(), Some(1));
    }

    #[test]
    fn past_the_bound_the_oldest_go_and_are_counted() {
        let mut queue = Queue::new(s(20));
        for k in 0..5 {
            queue.push(at(k * 10), s(8), k);
        }
        // 40 s offered, 20 allowed: the two oldest went.
        assert_eq!(queue.len(), 2);
        assert_eq!(queue.audio(), s(16));
        assert_eq!(queue.behind(), Some(Behind { segments: 3, audio: s(24) }));
        assert_eq!(queue.pop(), Some(3));
        assert_eq!(queue.caught_up(), None, "one still waits");
        assert_eq!(queue.pop(), Some(4));
        assert_eq!(queue.caught_up(), Some(Behind { segments: 3, audio: s(24) }));
        assert_eq!(queue.behind(), None);
        assert_eq!(queue.caught_up(), None, "only once");
    }

    #[test]
    fn one_segment_longer_than_the_bound_is_kept() {
        let mut queue = Queue::new(s(5));
        queue.push(at(0), s(15), "long");
        assert_eq!(queue.len(), 1);
        assert_eq!(queue.behind(), None);
    }

    #[test]
    fn a_segment_lost_on_the_way_in_is_being_behind() {
        let mut queue: Queue<()> = Queue::new(s(20));
        assert_eq!(queue.caught_up(), None);
        queue.missed(0, Duration::ZERO);
        assert_eq!(queue.behind(), None, "nothing missed is not behind");
        queue.missed(1, s(3));
        assert_eq!(queue.behind(), Some(Behind { segments: 1, audio: s(3) }));
        assert_eq!(queue.caught_up(), Some(Behind { segments: 1, audio: s(3) }));
    }
}
