//! Zero-crate fast non-cryptographic `FxHasher` (64-bit word-at-a-time FNV/Fx mix)
//! for hot JS property tables, lexical scopes, shape transitions, and VM maps.

use std::collections::{HashMap, HashSet};
use std::hash::{BuildHasher, Hasher};

const FX_K: u64 = 0x517cc1b727220a95;

#[derive(Default, Clone)]
pub struct FxHasher {
    hash: u64,
}

impl FxHasher {
    #[inline]
    fn add_to_hash(&mut self, i: u64) {
        self.hash = (self.hash.rotate_left(5) ^ i).wrapping_mul(FX_K);
    }
}

impl Hasher for FxHasher {
    #[inline]
    fn finish(&self) -> u64 {
        self.hash
    }

    #[inline]
    fn write(&mut self, mut bytes: &[u8]) {
        while bytes.len() >= 8 {
            let chunk = u64::from_ne_bytes(bytes[..8].try_into().unwrap());
            self.add_to_hash(chunk);
            bytes = &bytes[8..];
        }
        if bytes.len() >= 4 {
            let chunk = u32::from_ne_bytes(bytes[..4].try_into().unwrap()) as u64;
            self.add_to_hash(chunk);
            bytes = &bytes[4..];
        }
        if bytes.len() >= 2 {
            let chunk = u16::from_ne_bytes(bytes[..2].try_into().unwrap()) as u64;
            self.add_to_hash(chunk);
            bytes = &bytes[2..];
        }
        if !bytes.is_empty() {
            self.add_to_hash(bytes[0] as u64);
        }
    }

    #[inline]
    fn write_u8(&mut self, i: u8) {
        self.add_to_hash(i as u64);
    }

    #[inline]
    fn write_u16(&mut self, i: u16) {
        self.add_to_hash(i as u64);
    }

    #[inline]
    fn write_u32(&mut self, i: u32) {
        self.add_to_hash(i as u64);
    }

    #[inline]
    fn write_u64(&mut self, i: u64) {
        self.add_to_hash(i);
    }

    #[inline]
    fn write_usize(&mut self, i: usize) {
        self.add_to_hash(i as u64);
    }
}

#[derive(Default, Clone, Copy, Debug)]
pub struct FxBuildHasher;

impl BuildHasher for FxBuildHasher {
    type Hasher = FxHasher;

    #[inline]
    fn build_hasher(&self) -> FxHasher {
        FxHasher { hash: 0 }
    }
}

/// SplitMix64 finalizer for pointer-valued keys.
///
/// Heap addresses are aligned, so page-aligned pointers differ only in high
/// bits. Hashing them raw would give every key the same low bucket bits and
/// degrade the hash table into linear probing. This mix is a bijection on
/// `u64`, so distinct addresses never collide in the mixed value itself.
#[inline]
pub(crate) fn mix_address(address: usize) -> usize {
    let mut z = (address as u64).wrapping_add(0x9e37_79b9_7f4a_7c15);
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    (z ^ (z >> 31)) as usize
}

pub type FxHashMap<K, V> = HashMap<K, V, FxBuildHasher>;
pub type FxHashSet<K> = HashSet<K, FxBuildHasher>;

#[inline]
pub fn fx_hash_map<K, V>() -> FxHashMap<K, V> {
    HashMap::with_hasher(FxBuildHasher)
}

#[inline]
pub fn fx_hash_map_with_capacity<K, V>(cap: usize) -> FxHashMap<K, V> {
    HashMap::with_capacity_and_hasher(cap, FxBuildHasher)
}

#[inline]
pub fn fx_hash_set<K>() -> FxHashSet<K> {
    HashSet::with_hasher(FxBuildHasher)
}

#[inline]
pub fn fx_hash_set_with_capacity<K>(cap: usize) -> FxHashSet<K> {
    HashSet::with_capacity_and_hasher(cap, FxBuildHasher)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ferrum_html::NodeId;
    use std::hash::{Hash, Hasher};

    #[test]
    fn mix_address_spreads_aligned_pointer_keys() {
        // Page-aligned addresses share their low 12 bits; raw FxHash keys
        // would all land in the same small-table bucket.
        let mut raw_buckets = [0usize; 256];
        let mut mixed_buckets = [0usize; 256];
        for i in 0..4096usize {
            let address = 0x1000_0000usize + i * 4096;
            let mut raw = FxHasher::default();
            raw.write_usize(address);
            raw_buckets[(raw.finish() as usize) & 255] += 1;

            let mut mixed = FxHasher::default();
            mixed.write_usize(mix_address(address));
            mixed_buckets[(mixed.finish() as usize) & 255] += 1;
        }
        let raw_used = raw_buckets.iter().filter(|&&n| n > 0).count();
        assert!(raw_used <= 4, "raw aligned addresses should cluster: {raw_used}");
        let used = mixed_buckets.iter().filter(|&&n| n > 0).count();
        let max = *mixed_buckets.iter().max().unwrap();
        assert!(
            used >= 200,
            "mixed addresses must spread over buckets: {used}/256 used"
        );
        assert!(max <= 80, "mixed address buckets must stay balanced: max {max}");

        #[cfg(target_pointer_width = "64")]
        {
            let unique: FxHashSet<usize> = (0..4096usize)
                .map(|i| mix_address(0x1000_0000usize + i * 16))
                .collect();
            assert_eq!(unique.len(), 4096, "mix must stay injective on 64-bit");
        }
    }

    fn buckets_for(
        keys: impl Iterator<Item = NodeId>,
        masks: &[usize],
    ) -> Vec<Vec<u32>> {
        let mut counts: Vec<Vec<u32>> = masks.iter().map(|m| vec![0u32; *m]).collect();
        for id in keys {
            let mut h = FxHasher::default();
            id.hash(&mut h);
            let hash = h.finish() as usize;
            for (counts, mask) in counts.iter_mut().zip(masks) {
                counts[hash & (*mask - 1)] += 1;
            }
        }
        counts
    }

    #[test]
    fn node_id_fx_hash_is_uniform_across_slots_and_generations() {
        const N: usize = 50_000;
        // Fresh arena nodes share generation 1; the old derived Hash only
        // wrote the raw `slot << 26 | 1` token, so a multiply-only hasher
        // collapsed all of them onto one low-bit bucket.
        let counts = buckets_for(
            (1..=N).map(|slot| NodeId::from_slot(slot, 1)),
            &[1024, 16],
        );
        for (counts, mask) in counts.iter().zip([1024usize, 16usize]) {
            let occupied = counts.iter().filter(|&&count| count > 0).count();
            let max = u64::from(counts.iter().copied().max().unwrap_or(0));
            assert!(
                occupied * 4 >= mask * 3,
                "NodeId hashes only reach {occupied}/{mask} low-bit buckets"
            );
            let mean = (N / mask) as u64;
            assert!(
                max <= mean * 8,
                "NodeId hash bucket overloaded: max {max} vs mean {mean} ({mask} buckets)"
            );
        }

        // Slot reuse produces different generations for the same slot; they
        // must not collide with the previous generation either.
        let mut hashes = Vec::new();
        for generation in 1..=16 {
            let mut h = FxHasher::default();
            NodeId::from_slot(7, generation).hash(&mut h);
            hashes.push(h.finish());
        }
        hashes.sort_unstable();
        hashes.dedup();
        assert_eq!(hashes.len(), 16, "generation must reach the hash");
    }

    #[test]
    fn node_id_fx_hash_map_handles_50k_inserts_and_lookups() {
        // Deterministic functional guard: with the old multiply-only hash all
        // 50k fresh nodes (generation 1) collapsed into one low-bit probe
        // chain. With mixing every lookup below succeeds and the map size is
        // exact; wall-clock performance is covered separately by the ignored
        // benchmark to keep debug test builds stable on slow machines.
        const N: usize = 50_000;
        let ids: Vec<NodeId> = (1..=N).map(|slot| NodeId::from_slot(slot, 1)).collect();
        let mut map: FxHashMap<NodeId, u32> = fx_hash_map_with_capacity(N);
        for (index, &id) in ids.iter().enumerate() {
            map.insert(id, index as u32);
        }
        assert_eq!(map.len(), N);
        for (index, &id) in ids.iter().enumerate() {
            assert_eq!(map.get(&id), Some(&(index as u32)));
        }
        // Composite keys such as `(NodeId, &'static str)` (dom_collections) and
        // `(NodeId, String)` (node_listeners) hash the same promoted NodeId.
        let mut composite: FxHashMap<(NodeId, &'static str), u32> =
            fx_hash_map_with_capacity(N);
        for (index, &id) in ids.iter().enumerate() {
            composite.insert((id, "event"), index as u32);
        }
        for (index, &id) in ids.iter().enumerate() {
            assert_eq!(composite.get(&(id, "event")), Some(&(index as u32)));
        }
    }

    #[test]
    #[ignore = "wall-clock benchmark; run explicitly with --ignored --release"]
    fn node_id_fx_hash_map_50k_inserts_lookup_benchmark() {
        const N: usize = 50_000;
        let ids: Vec<NodeId> = (1..=N).map(|slot| NodeId::from_slot(slot, 1)).collect();
        let start = std::time::Instant::now();
        let mut map: FxHashMap<NodeId, u32> = fx_hash_map_with_capacity(N);
        for (index, &id) in ids.iter().enumerate() {
            map.insert(id, index as u32);
        }
        for (index, &id) in ids.iter().enumerate() {
            assert_eq!(map.get(&id), Some(&(index as u32)));
        }
        let elapsed = start.elapsed();
        assert!(
            elapsed < std::time::Duration::from_secs(2),
            "50k NodeId inserts/lookups took {elapsed:?}"
        );
    }
}
