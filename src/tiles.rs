use std::collections::HashMap;
use std::hash::Hash;
use std::time::{Duration, Instant};

use crate::kitty::{self, ImageId};

const REFUSALS: u8 = 3;
const REFUSAL_WINDOW: Duration = Duration::from_secs(2);

pub struct Ids {
    next: ImageId,
}

impl Ids {
    pub fn new(first: ImageId) -> Self {
        Ids { next: first }
    }

    pub fn alloc(&mut self) -> ImageId {
        let id = self.next;
        self.next = id.next();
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

struct Tile {
    id: ImageId,
    pixels: u64,
    used: u64,
}

#[derive(Default)]
pub struct Tiles {
    images: HashMap<u64, Tile>,
    shown: HashMap<ImageId, u32>,
    losses: Losses<u64>,
    clock: u64,
}

impl Tiles {
    #[cfg(test)]
    pub fn contains(&self, key: u64) -> bool {
        self.images.contains_key(&key)
    }

    pub fn refused(&self, key: u64) -> bool {
        self.losses.refused(&key)
    }

    pub fn now(&self) -> u64 {
        self.clock
    }

    pub fn get(&mut self, key: u64) -> Option<ImageId> {
        let tile = self.images.get_mut(&key)?;
        self.clock += 1;
        tile.used = self.clock;
        Some(tile.id)
    }

    pub fn insert(&mut self, key: u64, id: ImageId, pixels: u64) {
        self.clock += 1;
        let tile = Tile {
            id,
            pixels,
            used: self.clock,
        };
        self.images.insert(key, tile);
    }

    pub fn relaid(&mut self) {
        self.losses = Losses::default();
    }

    pub fn show(&mut self, out: &mut Vec<u8>, now: HashMap<ImageId, u32>) {
        for (id, parts) in &self.shown {
            match now.get(id) {
                None => kitty::unplace(out, *id),
                Some(n) => (n + 1..=*parts).for_each(|p| kitty::unplace_part(out, *id, p)),
            }
        }
        self.shown = now;
    }

    pub fn trim(&mut self, out: &mut Vec<u8>, budget: u64, since: u64) -> bool {
        let mut total: u64 = self.images.values().map(|tile| tile.pixels).sum();
        let mut idle: Vec<(u64, u64)> = (self.images.iter())
            .filter(|(_, tile)| tile.used <= since && !self.shown.contains_key(&tile.id))
            .map(|(key, tile)| (tile.used, *key))
            .collect();
        idle.sort_unstable();
        let mut freed = false;
        for (_, key) in idle {
            if total <= budget {
                break;
            }
            if let Some(tile) = self.images.remove(&key) {
                total -= tile.pixels;
                kitty::free(out, tile.id);
                freed = true;
            }
        }
        freed
    }

    pub fn lost(&mut self, id: ImageId, now: Instant) {
        let key = (self.images.iter()).find_map(|(key, tile)| (tile.id == id).then_some(*key));
        if let Some(key) = key {
            self.images.remove(&key);
            self.shown.remove(&id);
            self.losses.record(key, now);
        }
    }

    pub fn free_all(&mut self, out: &mut Vec<u8>) {
        for (_, tile) in self.images.drain() {
            kitty::free(out, tile.id);
        }
        self.shown.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(n: u32) -> ImageId {
        ImageId::new(n).unwrap()
    }

    fn freed(ids: &[u32]) -> Vec<u8> {
        let mut out = Vec::new();
        for n in ids {
            kitty::free(&mut out, id(*n));
        }
        out
    }

    #[test]
    fn trimming_frees_the_images_unused_longest_down_to_the_budget() {
        let mut tiles = Tiles::default();
        tiles.insert(10, id(5), 100);
        tiles.insert(11, id(6), 100);
        tiles.insert(12, id(7), 100);
        assert_eq!(tiles.get(10), Some(id(5)));
        let mut out = Vec::new();
        assert!(tiles.trim(&mut out, 150, tiles.now()));
        assert_eq!(out, freed(&[6, 7]));
        assert_eq!((tiles.get(10), tiles.get(11)), (Some(id(5)), None));
        assert!(!tiles.trim(&mut out, 150, tiles.now()));
    }

    #[test]
    fn trimming_spares_images_on_screen_and_those_used_since() {
        let mut tiles = Tiles::default();
        tiles.insert(10, id(5), 100);
        tiles.insert(11, id(6), 100);
        tiles.insert(12, id(7), 100);
        let mut out = Vec::new();
        tiles.show(&mut out, HashMap::from([(id(5), 1)]));
        let since = tiles.now();
        assert_eq!(tiles.get(12), Some(id(7)));
        out.clear();
        assert!(tiles.trim(&mut out, 0, since));
        assert_eq!(out, freed(&[6]));
        assert!(tiles.contains(10) && tiles.contains(12));
    }

    #[test]
    fn an_image_no_longer_shown_is_unplaced_and_one_shown_less_loses_parts() {
        let mut tiles = Tiles::default();
        let mut out = Vec::new();
        tiles.show(&mut out, HashMap::from([(id(5), 3), (id(6), 1)]));
        assert_eq!(out, b"");
        tiles.show(&mut out, HashMap::from([(id(5), 1)]));
        let mut gone = Vec::new();
        kitty::unplace_part(&mut gone, id(5), 2);
        kitty::unplace_part(&mut gone, id(5), 3);
        let mut whole = Vec::new();
        kitty::unplace(&mut whole, id(6));
        let either = [
            [gone.clone(), whole.clone()].concat(),
            [whole, gone].concat(),
        ];
        assert!(either.contains(&out));
    }

    #[test]
    fn a_tile_lost_three_times_running_is_refused_until_the_next_layout() {
        let mut tiles = Tiles::default();
        let start = Instant::now();
        for (n, id) in [5, 6, 7].map(id).into_iter().enumerate() {
            assert!(!tiles.refused(40));
            tiles.insert(40, id, 1);
            tiles.lost(id, start + Duration::from_millis(10 * n as u64));
            assert_eq!(tiles.get(40), None);
        }
        assert!(tiles.refused(40));
        assert!(!tiles.refused(41));
        tiles.relaid();
        assert!(!tiles.refused(40));
    }

    #[test]
    fn tiles_lost_now_and_then_are_uploaded_again() {
        let mut tiles = Tiles::default();
        let start = Instant::now();
        for (n, id) in (5..15).map(id).enumerate() {
            tiles.insert(40, id, 1);
            tiles.lost(id, start + REFUSAL_WINDOW * 2 * n as u32);
        }
        assert!(!tiles.refused(40));
    }
}
