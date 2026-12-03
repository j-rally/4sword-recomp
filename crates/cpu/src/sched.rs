//! Cycle-timestamped event queue.

use std::cmp::Reverse;
use std::collections::BinaryHeap;

#[derive(Default)]
pub struct Scheduler {
    heap: BinaryHeap<Reverse<(u64, u64, u32, u64)>>,
    seq: u64,
}

impl Scheduler {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn push(&mut self, time: u64, id: u32, param: u64) {
        self.seq += 1;
        self.heap.push(Reverse((time, self.seq, id, param)));
    }
    pub fn next_time(&self) -> Option<u64> {
        self.heap.peek().map(|e| e.0 .0)
    }
    /// Pop the next event if it is due at `now`.
    pub fn pop_due(&mut self, now: u64) -> Option<(u64, u32, u64)> {
        if self.heap.peek()?.0 .0 <= now {
            let Reverse((t, _, id, p)) = self.heap.pop().unwrap();
            Some((t, id, p))
        } else {
            None
        }
    }
    /// Remove all queued events with the given id.
    pub fn cancel(&mut self, id: u32) {
        let v: Vec<_> = self.heap.drain().filter(|e| e.0 .2 != id).collect();
        self.heap = v.into();
    }
}
