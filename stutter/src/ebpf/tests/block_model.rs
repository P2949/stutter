//! The block maps as the kernel holds them, with a capacity so that refusals can be played.

use std::collections::{HashMap, HashSet};

use super::counts_and_keys::{Contested, InFlight, IoStart, QueuedKey, QueuedRequests};

/// Marks, and whether one was lost.
pub(super) struct Marks {
    pub marks: HashSet<u64>,
    pub capacity: usize,
    pub lost: bool,
}

impl Default for Marks {
    fn default() -> Self {
        Self {
            marks: HashSet::new(),
            capacity: usize::MAX,
            lost: false,
        }
    }
}

impl Marks {
    fn mark(&mut self, key: u64) -> bool {
        if self.marks.contains(&key) {
            return true;
        }
        let room = self.marks.len() < self.capacity;
        if room {
            self.marks.insert(key);
        }
        room
    }
}

macro_rules! contested {
    ($model:ty) => {
        impl Contested for $model {
            fn mark(&mut self, key: u64) -> bool {
                self.shared.mark(key)
            }

            fn marked(&self, key: u64) -> bool {
                self.shared.marks.contains(&key)
            }

            fn lose_track(&mut self) {
                self.shared.lost = true;
            }

            fn lost_track(&self) -> bool {
                self.shared.lost
            }
        }
    };
}

pub(super) struct QueuedModel {
    pub records: HashMap<QueuedKey, u32>,
    pub capacity: usize,
    pub shared: Marks,
}

impl Default for QueuedModel {
    fn default() -> Self {
        Self {
            records: HashMap::new(),
            capacity: usize::MAX,
            shared: Marks::default(),
        }
    }
}

contested!(QueuedModel);

impl QueuedRequests for QueuedModel {
    fn insert_new(&mut self, key: &QueuedKey, queuer: u32) -> bool {
        let taken = !self.records.contains_key(key) && self.records.len() < self.capacity;
        if taken {
            self.records.insert(*key, queuer);
        }
        taken
    }

    fn get(&self, key: &QueuedKey) -> Option<u32> {
        self.records.get(key).copied()
    }

    fn remove(&mut self, key: &QueuedKey) {
        self.records.remove(key);
    }
}

#[derive(Default)]
pub(super) struct FlightModel {
    pub starts: HashMap<u64, IoStart>,
    pub full: bool,
    pub shared: Marks,
}

contested!(FlightModel);

impl InFlight for FlightModel {
    fn put_new_start(&mut self, key: u64, start: IoStart) -> bool {
        let taken = !self.full && !self.starts.contains_key(&key);
        if taken {
            self.starts.insert(key, start);
        }
        taken
    }

    fn start(&self, key: u64) -> Option<IoStart> {
        self.starts.get(&key).copied()
    }

    fn drop_start(&mut self, key: u64) {
        self.starts.remove(&key);
    }
}
