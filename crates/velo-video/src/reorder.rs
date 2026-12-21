//! Puts frames that come out in decode order into presentation order.

use std::collections::BinaryHeap;
use std::cmp::Reverse;

use velo_core::{Micros, VideoFrame};

struct ByPts(VideoFrame);

impl PartialEq for ByPts {
    fn eq(&self, o: &Self) -> bool {
        self.0.pts == o.0.pts
    }
}
impl Eq for ByPts {}
impl PartialOrd for ByPts {
    fn partial_cmp(&self, o: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(o))
    }
}
impl Ord for ByPts {
    fn cmp(&self, o: &Self) -> std::cmp::Ordering {
        self.0.pts.cmp(&o.0.pts)
    }
}

/// Holds up to `depth` frames and releases the earliest once it is full.
pub struct Reorder {
    heap: BinaryHeap<Reverse<ByPts>>,
    depth: usize,
    draining: bool,
    last_out: Micros,
}

impl Reorder {
    pub fn new(depth: usize) -> Self {
        Self { heap: BinaryHeap::new(), depth, draining: false, last_out: Micros::MIN }
    }

    pub fn push(&mut self, f: VideoFrame) {
        self.heap.push(Reverse(ByPts(f)));
    }

    pub fn pop(&mut self) -> Option<VideoFrame> {
        while self.draining || self.heap.len() > self.depth {
            let Reverse(ByPts(f)) = self.heap.pop()?;
            // A frame older than one already shown would make time run backwards.
            if f.pts >= self.last_out {
                self.last_out = f.pts;
                return Some(f);
            }
        }
        None
    }

    pub fn drain(&mut self) {
        self.draining = true;
    }

    pub fn clear(&mut self) {
        self.heap.clear();
        self.draining = false;
        self.last_out = Micros::MIN;
    }
}
