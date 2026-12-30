//! Only keep the requested rows from each read, including empty posting lists.
//! Limit both payload bytes and directory size. Two generations avoid evicting
//! the whole previous lookup just as its results are needed for the next hop.
use std::collections::HashMap;
use std::ops::Range;

#[derive(Debug, Default)]
pub(super) struct Cache<const BYTES: usize, const ROWS: usize> {
    current: Generation,
    previous: Generation,
}

#[derive(Debug, Default)]
struct Generation {
    bytes: Vec<u8>,
    positions: HashMap<i64, Range<u32>>,
}

impl<const BYTES: usize, const ROWS: usize> Cache<BYTES, ROWS> {
    pub(super) const MAX_ENTRY: usize = BYTES / 16;

    pub(super) fn get(&self, id: i64) -> Option<&[u8]> {
        for generation in [&self.current, &self.previous] {
            if let Some(range) = generation.positions.get(&id) {
                return Some(&generation.bytes[range.start as usize..range.end as usize]);
            }
        }
        None
    }

    pub(super) fn insert(&mut self, id: i64, len: usize) -> Option<&mut [u8]> {
        // A single large relation should not displace a batch of small ways.
        if len > Self::MAX_ENTRY {
            return None;
        }
        if self.current.bytes.len() + len > BYTES || self.current.positions.len() >= ROWS {
            std::mem::swap(&mut self.current, &mut self.previous);
            self.current.bytes.clear();
            self.current.positions.clear();
        }
        let bytes = &mut self.current.bytes;
        let start = bytes.len();
        // Keep capacity on powers of two to avoid growing past the byte limit.
        if start + len > bytes.capacity() {
            bytes.reserve_exact((start + len).next_power_of_two() - start);
        }
        bytes.resize(start + len, 0);
        self.current
            .positions
            .insert(id, start as u32..bytes.len() as u32);
        Some(&mut bytes[start..])
    }
}

#[test]
fn rollover_keeps_one_previous_generation_and_bounds_both_limits() {
    let mut cache = Cache::<128, 20>::default();
    for i in 0..17 {
        cache
            .insert(i, 8)
            .unwrap()
            .copy_from_slice(&i.to_le_bytes());
    }
    assert!(cache.get(0).is_some());
    assert!(cache.insert(100, 9).is_none());
    for id in 17..37 {
        cache.insert(id, 0).unwrap();
    }
    assert!(cache.get(0).is_none());
    assert!(cache.get(16).is_some());
    assert_eq!(cache.get(36), Some([].as_slice()));
}
