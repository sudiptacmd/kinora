use std::collections::{BTreeSet, HashMap};

use bytes::Bytes;

pub(crate) const BLOCK_SIZE: usize = 256 * 1024;
pub(crate) const DEFAULT_CACHE_CAP: usize = 256 * 1024 * 1024;

#[derive(Debug)]
pub(crate) struct BlockCache {
    capacity: usize,
    bytes: usize,
    tick: u128,
    blocks: HashMap<u64, (Bytes, u128)>,
    order: BTreeSet<(u128, u64)>,
}

impl BlockCache {
    pub(crate) fn new(capacity: usize) -> Self {
        Self {
            capacity,
            bytes: 0,
            tick: 0,
            blocks: HashMap::new(),
            order: BTreeSet::new(),
        }
    }

    pub(crate) fn contains(&self, index: u64) -> bool {
        self.blocks.contains_key(&index)
    }

    pub(crate) fn capacity(&self) -> usize {
        self.capacity
    }

    pub(crate) fn get(&mut self, index: u64) -> Option<Bytes> {
        let (block, tick) = self.blocks.get_mut(&index)?;
        self.order.remove(&(*tick, index));
        self.tick += 1;
        *tick = self.tick;
        self.order.insert((*tick, index));
        Some(block.clone())
    }

    pub(crate) fn insert(&mut self, index: u64, block: Bytes) {
        if block.is_empty() || block.len() > self.capacity {
            return;
        }
        if let Some((old, tick)) = self.blocks.remove(&index) {
            self.order.remove(&(tick, index));
            self.bytes -= old.len();
        }
        while block.len() > self.capacity - self.bytes {
            let Some((_, oldest)) = self.order.pop_first() else {
                break;
            };
            if let Some((evicted, _)) = self.blocks.remove(&oldest) {
                self.bytes -= evicted.len();
            }
        }
        self.bytes += block.len();
        self.tick += 1;
        self.order.insert((self.tick, index));
        self.blocks.insert(index, (block, self.tick));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn evicts_the_least_recently_read_sparse_block() {
        let mut cache = BlockCache::new(2 * BLOCK_SIZE);
        let full = Bytes::from(vec![17; BLOCK_SIZE]);
        cache.insert(18, full.clone());
        cache.insert(1, full.clone());
        assert_eq!(cache.get(18), Some(full.clone()));
        cache.insert(80, full);
        assert!(!cache.contains(1));
        assert!(cache.contains(18));
        assert!(cache.contains(80));
        assert_eq!(cache.bytes, cache.capacity);
    }

    #[test]
    fn counts_partial_blocks_and_replacements_by_bytes() {
        let mut cache = BlockCache::new(8);
        cache.insert(90, Bytes::from_static(b"abcde"));
        cache.insert(1, Bytes::from_static(b"123"));
        cache.insert(90, Bytes::from_static(b"xy"));
        assert_eq!(cache.bytes, 5);
        assert_eq!(cache.get(90), Some(Bytes::from_static(b"xy")));
        cache.insert(0, Bytes::from_static(b"toolarge!"));
        assert!(!cache.contains(0));
        cache.insert(81, Bytes::from_static(b"tail"));
        assert!(!cache.contains(1));
        assert_eq!(cache.bytes, 6);
    }
}
