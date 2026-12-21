use std::collections::{HashMap, HashSet};
use std::hash::Hash;
use std::ops::RangeInclusive;
use std::time::{Duration, Instant};

use crate::kitty;

const REFUSALS: u8 = 3;
const REFUSAL_WINDOW: Duration = Duration::from_secs(2);

pub struct Ids {
    next: u32,
}

impl Ids {
    pub fn new(first: u32) -> Self {
        Ids { next: first }
    }

    pub fn alloc(&mut self) -> u32 {
        let id = self.next;
        self.next = self.next.wrapping_add(1).max(1);
        id
    }
}

struct Losses<K> {
    seen: HashMap<K, (u8, Instant)>,
}

impl<K> Default for Losses<K> {
    fn default() -> Self {
        Losses {
            seen: HashMap::new(),
        }
    }
}

impl<K: Hash + Eq> Losses<K> {
    fn record(&mut self, key: K, now: Instant) {
        let (count, last) = self.seen.entry(key).or_insert((0, now));
        if now.saturating_duration_since(*last) > REFUSAL_WINDOW {
            *count = 0;
        }
        *count = count.saturating_add(1);
        *last = now;
    }

    fn refused(&self, key: &K) -> bool {
        self.seen
            .get(key)
            .is_some_and(|(count, _)| *count >= REFUSALS)
    }
}

#[derive(Default)]
pub struct Tiles {
    live: HashMap<u32, u32>,
    /// Hash of each uploaded tile's pixels, by image id.
    hashes: HashMap<u32, u64>,
    /// Tiles of the previous layout, reused where their pixels are unchanged.
    retired: HashMap<u32, u32>,
    placed: HashSet<u32>,
    parts: HashMap<u32, u32>,
    /// Tiles of a replaced layout, freed once the new ones are placed.
    stale: Vec<u32>,
    losses: Losses<u32>,
}

impl Tiles {
    pub fn get(&self, t: u32) -> Option<u32> {
        self.live.get(&t).copied()
    }

    pub fn contains(&self, t: u32) -> bool {
        self.live.contains_key(&t)
    }

    pub fn refused(&self, t: u32) -> bool {
        self.losses.refused(&t)
    }

    /// Sets aside the current tiles: redrawing a tile reuses the old image if
    /// its pixels come out the same. The rest are freed when replaced or evicted.
    pub fn retire(&mut self) {
        for (t, id) in self.live.drain() {
            if let Some(old) = self.retired.insert(t, id) {
                self.stale.push(old);
            }
        }
        self.losses = Losses::default();
    }

    pub fn unchanged(&self, t: u32, hash: u64) -> bool {
        let old = self.retired.get(&t);
        old.is_some_and(|id| self.hashes.get(id) == Some(&hash))
    }

    pub fn reuse(&mut self, t: u32, hash: u64) -> Option<u32> {
        let old = self.retired.remove(&t)?;
        if self.hashes.get(&old) == Some(&hash) {
            self.live.insert(t, old);
            Some(old)
        } else {
            self.stale.push(old);
            None
        }
    }

    pub fn insert(&mut self, t: u32, id: u32, hash: u64) {
        self.hashes.insert(id, hash);
        self.live.insert(t, id);
    }

    pub fn set_parts(&mut self, t: u32, n: u32) -> u32 {
        self.parts.insert(t, n).unwrap_or(0)
    }

    pub fn show(&mut self, out: &mut Vec<u8>, now: HashSet<u32>) {
        for t in self.placed.difference(&now) {
            if let Some(id) = self.live.get(t).or(self.retired.get(t)) {
                kitty::unplace(out, *id);
            }
            self.parts.remove(t);
        }
        self.placed = now;
    }

    fn free(&mut self, out: &mut Vec<u8>, id: u32) {
        self.hashes.remove(&id);
        kitty::free(out, id);
    }

    pub fn free_stale(&mut self, out: &mut Vec<u8>) {
        for id in std::mem::take(&mut self.stale) {
            self.free(out, id);
        }
    }

    pub fn evict(&mut self, out: &mut Vec<u8>, keep: &RangeInclusive<u32>) -> bool {
        let far: Vec<u32> = (self.live.keys())
            .chain(self.retired.keys())
            .filter(|t| !keep.contains(t))
            .copied()
            .collect();
        for t in &far {
            let ids = [self.live.remove(t), self.retired.remove(t)];
            for id in ids.into_iter().flatten() {
                self.free(out, id);
            }
        }
        !far.is_empty()
    }

    pub fn lost(&mut self, id: u32, now: Instant) {
        let tile = self.live.iter().find_map(|(t, i)| (*i == id).then_some(*t));
        if let Some(t) = tile {
            self.live.remove(&t);
            self.placed.remove(&t);
            self.losses.record(t, now);
        }
        self.hashes.remove(&id);
        self.retired.retain(|_, i| *i != id);
    }

    pub fn free_all(&mut self, out: &mut Vec<u8>) {
        self.retire();
        let all: Vec<u32> = (self.retired.drain().map(|(_, id)| id))
            .chain(self.stale.drain(..))
            .collect();
        for id in all {
            self.free(out, id);
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Piece {
    Text { row: u32, col: u32 },
    Thumb { w: u32 },
}

#[derive(Default)]
pub struct Pieces {
    images: HashMap<(u64, Piece), u32>,
    placed: HashSet<u32>,
    offsets: HashMap<u64, f32>,
    losses: Losses<(u64, Piece)>,
}

impl Pieces {
    pub fn get(&self, key: u64, piece: Piece) -> Option<u32> {
        self.images.get(&(key, piece)).copied()
    }

    pub fn insert(&mut self, key: u64, piece: Piece, id: u32) {
        self.images.insert((key, piece), id);
    }

    pub fn refused(&self, key: u64, piece: Piece) -> bool {
        self.losses.refused(&(key, piece))
    }

    pub fn offset(&self, key: u64) -> f32 {
        self.offsets.get(&key).copied().unwrap_or(0.0)
    }

    pub fn offset_mut(&mut self, key: u64) -> &mut f32 {
        self.offsets.entry(key).or_insert(0.0)
    }

    pub fn show(&mut self, out: &mut Vec<u8>, now: HashSet<u32>) {
        for id in self.placed.difference(&now) {
            kitty::unplace(out, *id);
        }
        self.placed = now;
    }

    pub fn prune(&mut self, out: &mut Vec<u8>, keep: &HashSet<u64>) {
        let placed = &mut self.placed;
        self.images.retain(|(key, _), id| {
            let kept = keep.contains(key);
            if !kept {
                placed.remove(id);
                kitty::free(out, *id);
            }
            kept
        });
        self.offsets.retain(|key, _| keep.contains(key));
        self.losses = Losses::default();
    }

    pub fn lost(&mut self, id: u32, now: Instant) -> bool {
        let piece = self
            .images
            .iter()
            .find_map(|(k, i)| (*i == id).then_some(*k));
        let Some(piece) = piece else {
            return false;
        };
        self.images.remove(&piece);
        self.placed.remove(&id);
        self.losses.record(piece, now);
        true
    }

    pub fn free_all(&mut self, out: &mut Vec<u8>) {
        self.prune(out, &HashSet::new());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn freed(ids: &[u32]) -> Vec<u8> {
        let mut out = Vec::new();
        for id in ids {
            kitty::free(&mut out, *id);
        }
        out
    }

    #[test]
    fn a_redrawn_tile_with_the_same_pixels_keeps_its_image() {
        let mut tiles = Tiles::default();
        tiles.insert(0, 5, 99);
        tiles.retire();
        assert_eq!(tiles.get(0), None);
        assert_eq!(tiles.reuse(0, 99), Some(5));
        assert_eq!(tiles.get(0), Some(5));
        let mut out = Vec::new();
        tiles.free_stale(&mut out);
        assert_eq!(out, b"");
    }

    #[test]
    fn a_redrawn_tile_with_new_pixels_frees_the_old_image() {
        let mut tiles = Tiles::default();
        tiles.insert(0, 5, 99);
        tiles.retire();
        assert_eq!(tiles.reuse(0, 100), None);
        tiles.insert(0, 6, 100);
        let mut out = Vec::new();
        tiles.free_stale(&mut out);
        assert_eq!(out, freed(&[5]));
        assert_eq!(tiles.get(0), Some(6));
    }

    #[test]
    fn eviction_frees_live_and_retired_tiles_out_of_range() {
        let mut tiles = Tiles::default();
        tiles.insert(0, 5, 1);
        tiles.insert(9, 6, 2);
        tiles.retire();
        tiles.insert(1, 7, 3);
        tiles.insert(8, 8, 4);
        let mut out = Vec::new();
        assert!(tiles.evict(&mut out, &(0..=3)));
        let mut ids = [6, 8];
        if out != freed(&ids) {
            ids.reverse();
        }
        assert_eq!(out, freed(&ids));
        assert_eq!((tiles.get(1), tiles.get(8)), (Some(7), None));
        assert_eq!(tiles.reuse(0, 1), Some(5));
        assert!(!tiles.evict(&mut out, &(0..=3)));
    }

    #[test]
    fn a_tile_lost_three_times_running_is_refused_until_the_next_layout() {
        let mut tiles = Tiles::default();
        let start = Instant::now();
        for (n, id) in [5, 6, 7].into_iter().enumerate() {
            assert!(!tiles.refused(0));
            tiles.insert(0, id, 1);
            tiles.lost(id, start + Duration::from_millis(10 * n as u64));
            assert_eq!(tiles.get(0), None);
        }
        assert!(tiles.refused(0));
        assert!(!tiles.refused(1));
        tiles.retire();
        assert!(!tiles.refused(0));
    }

    #[test]
    fn tiles_lost_now_and_then_are_uploaded_again() {
        let mut tiles = Tiles::default();
        let start = Instant::now();
        for (n, id) in (5..15).enumerate() {
            tiles.insert(0, id, 1);
            tiles.lost(id, start + REFUSAL_WINDOW * 2 * n as u32);
        }
        assert!(!tiles.refused(0));
    }

    #[test]
    fn pruning_frees_the_images_of_code_blocks_that_are_gone() {
        let mut pieces = Pieces::default();
        let text = Piece::Text { row: 0, col: 0 };
        pieces.insert(1, text, 5);
        pieces.insert(2, text, 6);
        *pieces.offset_mut(1) = 40.0;
        *pieces.offset_mut(2) = 50.0;
        let mut out = Vec::new();
        pieces.prune(&mut out, &HashSet::from([2]));
        assert_eq!(out, freed(&[5]));
        assert_eq!((pieces.get(1, text), pieces.get(2, text)), (None, Some(6)));
        assert_eq!((pieces.offset(1), pieces.offset(2)), (0.0, 50.0));
    }
}
