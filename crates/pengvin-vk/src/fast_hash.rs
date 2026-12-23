use std::collections::{HashMap, HashSet};
use std::hash::{BuildHasherDefault, Hasher};

#[derive(Default)]
pub struct FastHasher<const ROTATE: u32 = 0>(u64);

impl<const ROTATE: u32> Hasher for FastHasher<ROTATE> {
    #[inline]
    fn finish(&self) -> u64 {
        let h = self.0 ^ (self.0 >> 32);
        h.rotate_right(ROTATE)
    }

    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        let mut h = self.0;
        let (chunks, rest) = bytes.as_chunks::<8>();
        for &chunk in chunks {
            let w = u64::from_ne_bytes(chunk);
            h = (h.rotate_left(5) ^ w).wrapping_mul(0x517c_c1b7_2722_0a95);
        }
        for &b in rest {
            h = (h.rotate_left(5) ^ u64::from(b)).wrapping_mul(0x517c_c1b7_2722_0a95);
        }
        self.0 = h;
    }

    #[inline]
    fn write_u8(&mut self, i: u8) {
        self.write_u64(u64::from(i));
    }

    #[inline]
    fn write_u16(&mut self, i: u16) {
        self.write_u64(u64::from(i));
    }

    #[inline]
    fn write_u32(&mut self, i: u32) {
        self.0 = (self.0.rotate_left(5) ^ u64::from(i)).wrapping_mul(0x517c_c1b7_2722_0a95);
    }

    #[inline]
    fn write_u64(&mut self, i: u64) {
        self.0 = (self.0.rotate_left(5) ^ i).wrapping_mul(0x517c_c1b7_2722_0a95);
    }

    #[inline]
    fn write_usize(&mut self, i: usize) {
        self.write_u64(i as u64);
    }

    #[inline]
    fn write_i32(&mut self, i: i32) {
        self.write_u32(i as u32);
    }

    #[inline]
    fn write_i64(&mut self, i: i64) {
        self.write_u64(i as u64);
    }
}

/// A map hashed by `FastHasher` (a multiply-rotate over the key's words): for keys that are our own addresses, handles and ids, where SipHash's protection buys nothing.
pub type FastMap<K, V> = HashMap<K, V, BuildHasherDefault<FastHasher>>;

/// A set hashed by `FastHasher`: for internal addresses, handles and ids where SipHash's protection buys nothing.
pub type FastSet<K> = HashSet<K, BuildHasherDefault<FastHasher>>;

#[cfg(test)]
mod tests {
    use std::hash::Hash;

    use super::*;

    fn hash_of<T: Hash>(value: T) -> u64 {
        let mut h = FastHasher::<0>::default();
        value.hash(&mut h);
        h.finish()
    }

    #[test]
    fn fast_map_and_set_preserve_semantics_for_internal_keys() {
        let mut u32_map: FastMap<u32, &str> = FastMap::default();
        assert_eq!(u32_map.insert(7, "a"), None);
        assert_eq!(u32_map.insert(7, "b"), Some("a"));
        assert_eq!(u32_map.get(&7), Some(&"b"));
        assert_eq!(u32_map.remove(&7), Some("b"));
        assert!(u32_map.is_empty());

        let mut u64_map: FastMap<u64, u32> = FastMap::with_capacity_and_hasher(4, Default::default());
        u64_map.insert(0x1000_0000_0001, 11);
        u64_map.insert(0x1000_0000_0002, 22);
        assert_eq!(u64_map.get(&0x1000_0000_0001), Some(&11));
        assert_eq!(u64_map.get(&0x1000_0000_0002), Some(&22));

        let mut usize_map: FastMap<usize, i32> = FastMap::default();
        usize_map.insert(42, -5);
        assert_eq!(usize_map.get(&42), Some(&-5));

        let mut i32_map: FastMap<i32, u8> = FastMap::default();
        i32_map.insert(-1, 9);
        assert_eq!(i32_map.get(&-1), Some(&9));

        let a = 1u64;
        let b = 2u64;
        let ptr_a = &a as *const u64;
        let ptr_b = &b as *const u64;
        let mut ptr_set: FastSet<*const u64> = FastSet::default();
        assert!(ptr_set.insert(ptr_a));
        assert!(!ptr_set.insert(ptr_a));
        assert!(ptr_set.insert(ptr_b));
        assert!(ptr_set.contains(&ptr_a));
        assert!(ptr_set.remove(&ptr_b));
        assert_eq!(ptr_set.len(), 1);

        let mut tuple_map: FastMap<(u32, u32, i32), u64> = FastMap::default();
        tuple_map.insert((1, 2, -3), 99);
        tuple_map.insert((1, 3, -2), 100);
        assert_eq!(tuple_map.get(&(1, 2, -3)), Some(&99));
        assert_eq!(tuple_map.get(&(1, 3, -2)), Some(&100));

        assert_ne!(hash_of(1u32), hash_of(2u32));
        assert_ne!(hash_of(1u64), hash_of(2u64));
        assert_ne!(hash_of(1usize), hash_of(2usize));
        assert_ne!(hash_of(-1i32), hash_of(1i32));
        assert_ne!(hash_of(ptr_a), hash_of(ptr_b));
        assert_ne!(hash_of((1u32, 2u32)), hash_of((2u32, 1u32)));
        assert_ne!(hash_of(1u8), hash_of(2u8));
        assert_ne!(hash_of(1u16), hash_of(2u16));
        assert_ne!(hash_of(-1i64), hash_of(1i64));
    }

    fn assert_well_distributed<const ROTATE: u32, T: Hash>(label: &str, keys: impl IntoIterator<Item = T>) {
        let mut low_buckets = [0u32; 256];
        let mut top_tags = [0u32; 128];
        for key in keys {
            let mut h = FastHasher::<ROTATE>::default();
            key.hash(&mut h);
            let out = h.finish();
            low_buckets[(out & 0xFF) as usize] += 1;
            top_tags[(out >> 57) as usize] += 1;
        }
        let populated_buckets = low_buckets.iter().filter(|&&c| c > 0).count();
        let max_bucket = low_buckets.iter().copied().max().unwrap_or(0);
        let populated_tags = top_tags.iter().filter(|&&c| c > 0).count();
        assert!(
            populated_buckets >= 245,
            "{label} (ROTATE={ROTATE}): only {populated_buckets}/256 low buckets populated"
        );
        assert!(
            max_bucket < 48,
            "{label} (ROTATE={ROTATE}): max low bucket count {max_bucket} >= 48"
        );
        assert!(
            populated_tags >= 120,
            "{label} (ROTATE={ROTATE}): only {populated_tags}/128 top tags populated"
        );
    }

    #[test]
    fn fast_hasher_distributes_aligned_addresses_and_pointers_across_buckets() {
        assert_well_distributed::<0, u64>("64 KiB aligned", (1..=4096u64).map(|i| i << 16));
        assert_well_distributed::<0, u64>("4 KiB aligned", (1..=4096u64).map(|i| i << 12));
        assert_well_distributed::<0, u64>(
            "64B aligned ptr",
            (1..=4096u64).map(|i| 0x7f00_0000_0000u64 + (i << 6)),
        );
        assert_well_distributed::<0, u32>("dense u32", 0..4096u32);

        assert_well_distributed::<32, u64>("64 KiB aligned", (1..=4096u64).map(|i| i << 16));
        assert_well_distributed::<32, u64>("4 KiB aligned", (1..=4096u64).map(|i| i << 12));
        assert_well_distributed::<32, u64>(
            "64B aligned ptr",
            (1..=4096u64).map(|i| 0x7f00_0000_0000u64 + (i << 6)),
        );
        assert_well_distributed::<32, u32>("dense u32", 0..4096u32);
    }
}
