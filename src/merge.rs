use crate::Value;
use crate::error::Result;
use std::cmp::Ordering;
use std::collections::BinaryHeap;

pub type KvIter<'a> = Box<dyn Iterator<Item = Result<(Vec<u8>, Value)>> + 'a>;

struct HeapEntry {
    key: Vec<u8>,
    value: Value,
    source: usize,
}

pub struct MergerIter<'a> {
    heap: BinaryHeap<HeapEntry>,
    sources: Vec<KvIter<'a>>,
    failed: bool,
}

impl Ord for HeapEntry {
    fn cmp(&self, other: &Self) -> Ordering {
        self.key
            .cmp(&other.key)
            .then_with(|| self.source.cmp(&other.source))
    }
}

impl PartialOrd for HeapEntry {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Eq for HeapEntry {}

impl PartialEq for HeapEntry {
    fn eq(&self, other: &Self) -> bool {
        // self.key == other.key
        self.cmp(other) == Ordering::Equal
    }
}
