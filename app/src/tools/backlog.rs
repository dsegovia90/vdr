//! What a new follower is sent first: the last few minutes of lines and
//! posts, in the order they were said (or arrived). Pure.
//!
//! **Kept by time, as the panel's lines are**: the transcriber writes a long
//! turn only when it ends, after a shorter reply that started later, so an
//! item goes where its time says; two at the same instant keep their arrival
//! order. Live items are sent as they arrive instead, each with its time.
//!
//! **Bounded by age and by count**, so a long call costs a few minutes of
//! text, not the whole call.

use std::collections::VecDeque;
use std::time::{Duration, SystemTime};

/// The most items kept, whatever their age: as many as the panel keeps.
pub const COUNT_MAX: usize = crate::transcript::CAP;

/// Items with the time they are placed by.
#[derive(Debug)]
pub struct Backlog<T> {
    items: VecDeque<(SystemTime, T)>,
    age: Duration,
    count: usize,
}

impl<T: Clone> Backlog<T> {
    /// Keeps what is at most `age` old (by the clock given to
    /// [`insert`](Self::insert)), and at most `count` items.
    pub fn new(age: Duration, count: usize) -> Self {
        Self { items: VecDeque::new(), age, count }
    }

    /// Puts `item` where `at` says, then lets go of what is now too old by
    /// `now`, or past the count, oldest first.
    pub fn insert(&mut self, at: SystemTime, item: T, now: SystemTime) {
        let place = self.items.partition_point(|(kept, _)| *kept <= at);
        self.items.insert(place, (at, item));
        let oldest = now.checked_sub(self.age).unwrap_or(SystemTime::UNIX_EPOCH);
        while self.items.front().is_some_and(|(kept, _)| *kept < oldest) || self.items.len() > self.count {
            self.items.pop_front();
        }
    }

    /// Everything from `cutoff` on, oldest first.
    pub fn since(&self, cutoff: SystemTime) -> Vec<T> {
        let first = self.items.partition_point(|(kept, _)| *kept < cutoff);
        self.items.range(first..).map(|(_, item)| item.clone()).collect()
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.items.len()
    }
}

/// Where a follow asking for `back` starts, at `now`: never before the
/// join that is going on (or was last) began, so a follower is not sent the
/// last call's lines.
pub fn cutoff(now: SystemTime, back: Duration, join_began: Option<SystemTime>) -> SystemTime {
    let wanted = now.checked_sub(back).unwrap_or(SystemTime::UNIX_EPOCH);
    match join_began {
        Some(began) => wanted.max(began),
        None => wanted,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(secs: u64) -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000 + secs)
    }

    #[test]
    fn kept_in_the_order_said_with_ties_in_arrival_order() {
        let mut backlog = Backlog::new(Duration::from_secs(600), 100);
        let now = at(100);
        backlog.insert(at(10), "a", now);
        backlog.insert(at(30), "c", now);
        backlog.insert(at(20), "b", now);
        backlog.insert(at(20), "b2", now);
        assert_eq!(backlog.since(at(0)), ["a", "b", "b2", "c"]);
        assert_eq!(backlog.since(at(20)), ["b", "b2", "c"]);
        assert_eq!(backlog.since(at(31)), Vec::<&str>::new());
    }

    #[test]
    fn too_old_or_too_many_are_let_go() {
        let mut backlog = Backlog::new(Duration::from_secs(60), 3);
        backlog.insert(at(0), 0, at(0));
        backlog.insert(at(30), 1, at(30));
        backlog.insert(at(70), 2, at(70));
        assert_eq!(backlog.since(at(0)), [1, 2], "a minute old is gone");
        backlog.insert(at(71), 3, at(71));
        backlog.insert(at(72), 4, at(72));
        assert_eq!(backlog.since(at(0)), [2, 3, 4], "three at most");
        assert_eq!(backlog.len(), 3);
    }

    #[test]
    fn a_follow_starts_no_earlier_than_the_join() {
        let back = Duration::from_secs(120);
        assert_eq!(cutoff(at(300), back, None), at(180));
        assert_eq!(cutoff(at(300), back, Some(at(100))), at(180));
        assert_eq!(cutoff(at(300), back, Some(at(250))), at(250));
    }
}
