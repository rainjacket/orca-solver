//! Fixed-size bitset backed by `Vec<u64>` for high-performance set operations
//! on crossword candidate sets (~100K bits).
//!
//! Invariant: bits at positions >= `num_bits` in the last block are always
//! zero. `count_ones`, iteration, and equality rely on this;
//! `set`/`test` bounds checks are debug-only, and `blocks_mut` exposes raw
//! blocks — callers must preserve the invariant.

use std::fmt;

/// The core data structure for candidate filtering. See module docs.
#[derive(Clone, PartialEq, Eq)]
pub struct BitSet {
    blocks: Vec<u64>,
    num_bits: usize,
}

impl BitSet {
    /// Create a new bitset with all bits cleared.
    pub fn new(num_bits: usize) -> Self {
        let num_blocks = num_bits.div_ceil(64);
        BitSet {
            blocks: vec![0u64; num_blocks],
            num_bits,
        }
    }

    /// Create a new bitset with all bits set.
    pub fn new_all_set(num_bits: usize) -> Self {
        let num_blocks = num_bits.div_ceil(64);
        let mut blocks = vec![!0u64; num_blocks];
        // Clear excess bits in the last block
        let excess = num_blocks * 64 - num_bits;
        if excess > 0 {
            let last = blocks.len() - 1;
            blocks[last] >>= excess;
        }
        BitSet { blocks, num_bits }
    }

    /// Set bit at index.
    pub fn set(&mut self, idx: usize) {
        debug_assert!(idx < self.num_bits);
        self.blocks[idx / 64] |= 1u64 << (idx % 64);
    }

    /// Test whether bit at index is set.
    pub fn test(&self, idx: usize) -> bool {
        debug_assert!(idx < self.num_bits);
        (self.blocks[idx / 64] & (1u64 << (idx % 64))) != 0
    }

    /// Count of set bits.
    pub fn count_ones(&self) -> u32 {
        self.blocks.iter().map(|b| b.count_ones()).sum()
    }

    /// Iterate over indices of set bits.
    #[inline]
    pub fn iter_ones(&self) -> impl Iterator<Item = usize> + '_ {
        self.blocks
            .iter()
            .enumerate()
            .flat_map(|(i, &block)| bits(block).map(move |bit| i * 64 + bit))
    }

    /// Raw blocks access for low-level operations.
    pub fn blocks(&self) -> &[u64] {
        &self.blocks
    }

    /// Mutable raw blocks access.
    pub fn blocks_mut(&mut self) -> &mut [u64] {
        &mut self.blocks
    }
}

impl fmt::Debug for BitSet {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "BitSet({} bits, {} set)",
            self.num_bits,
            self.count_ones()
        )
    }
}

/// Indices of the set bits of `word`, lowest first.
#[inline]
pub fn bits(mut word: u64) -> impl Iterator<Item = usize> {
    std::iter::from_fn(move || {
        if word == 0 {
            return None;
        }
        let bit = word.trailing_zeros() as usize;
        word &= word - 1;
        Some(bit)
    })
}

/// Indices (A = 0) of the letters in a 26-bit mask, in alphabetical order.
#[inline]
pub fn letters(mask: u32) -> impl Iterator<Item = usize> {
    bits(mask.into())
}

/// The mask of all 26 letters.
pub const ALL_LETTERS: u32 = (1 << 26) - 1;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_new_empty() {
        let bs = BitSet::new(100);
        assert_eq!(bs.count_ones(), 0);
    }

    #[test]
    fn test_new_all_set() {
        let bs = BitSet::new_all_set(100);
        assert_eq!(bs.count_ones(), 100);
    }

    #[test]
    fn test_new_all_set_exact_multiple() {
        let bs = BitSet::new_all_set(128);
        assert_eq!(bs.count_ones(), 128);
    }

    #[test]
    fn test_set_clear_test() {
        let mut bs = BitSet::new(200);
        bs.set(0);
        bs.set(63);
        bs.set(64);
        bs.set(127);
        bs.set(199);

        assert!(bs.test(0));
        assert!(bs.test(63));
        assert!(bs.test(64));
        assert!(bs.test(127));
        assert!(bs.test(199));
        assert!(!bs.test(1));
        assert!(!bs.test(128));
        assert_eq!(bs.count_ones(), 5);
    }

    #[test]
    fn test_iter_ones() {
        let mut bs = BitSet::new(200);
        bs.set(0);
        bs.set(63);
        bs.set(64);
        bs.set(127);
        bs.set(199);

        let ones: Vec<usize> = bs.iter_ones().collect();
        assert_eq!(ones, vec![0, 63, 64, 127, 199]);
    }

    #[test]
    fn test_iter_ones_empty() {
        let bs = BitSet::new(100);
        let ones: Vec<usize> = bs.iter_ones().collect();
        assert!(ones.is_empty());
    }

    #[test]
    fn test_all_set_boundary() {
        // Test that all_set doesn't set bits beyond len
        for len in [1, 2, 63, 64, 65, 127, 128, 129] {
            let bs = BitSet::new_all_set(len);
            assert_eq!(bs.count_ones(), len as u32, "failed for len={}", len);
        }
    }
}
