//! Whose turn it is: the first that came, when there is a slot.

use std::collections::{BTreeSet, VecDeque};

#[derive(Debug, Default)]
pub struct Queue {
    waiting: VecDeque<String>,
    running: BTreeSet<String>,
}

impl Queue {
    pub fn add(&mut self, id: String) {
        self.waiting.push_back(id);
    }

    /// The next job that may start with this many slots. It holds its slot from here on.
    pub fn next(&mut self, slots: usize) -> Option<String> {
        if self.running.len() >= slots {
            return None;
        }
        let id = self.waiting.pop_front()?;
        self.running.insert(id.clone());
        Some(id)
    }

    /// Give up a slot.
    pub fn end(&mut self, id: &str) {
        self.running.remove(id);
    }

    /// Take a job out that has not started. Answers whether it was there.
    pub fn leave(&mut self, id: &str) -> bool {
        let before = self.waiting.len();
        self.waiting.retain(|waiting| waiting != id);
        self.waiting.len() != before
    }

    pub fn waiting(&self) -> impl Iterator<Item = &String> {
        self.waiting.iter()
    }

    /// How many there are, running or not.
    pub fn len(&self) -> usize {
        self.waiting.len() + self.running.len()
    }

    pub fn is_idle(&self) -> bool {
        self.len() == 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jobs_start_in_order_and_never_more_than_there_are_slots() {
        let mut queue = Queue::default();
        ["a", "b", "c", "d"].into_iter().for_each(|id| queue.add(id.into()));
        assert_eq!([queue.next(2), queue.next(2), queue.next(2)], [Some("a".into()), Some("b".into()), None]);
        assert!(queue.leave("c"));
        assert!(!queue.leave("a"), "it runs");
        queue.end("b");
        assert_eq!(queue.next(2), Some("d".into()));
        // Fewer slots than run: nothing is stopped, and nothing starts.
        queue.add("e".into());
        queue.end("a");
        assert_eq!(queue.next(1), None);
        queue.end("d");
        assert_eq!(queue.next(1), Some("e".into()));
        queue.end("e");
        assert!(queue.is_idle());
    }
}
