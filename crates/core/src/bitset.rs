//! Bitsets and letter masks.

use std::fmt;

/// A fixed-size set of bits, stored in 64-bit blocks.
///
/// Any bits of the last block past `num_bits` must stay zero: counting, iteration and
/// equality rely on it.
#[derive(Clone, PartialEq, Eq)]
pub struct BitSet {
    blocks: Vec<u64>,
    num_bits: usize,
}

impl BitSet {
    /// A bitset with no bits set.
    pub fn new(num_bits: usize) -> Self {
        let num_blocks = num_bits.div_ceil(64);
        BitSet {
            blocks: vec![0u64; num_blocks],
            num_bits,
        }
    }

    /// A bitset with all bits set.
    pub fn new_all_set(num_bits: usize) -> Self {
        let num_blocks = num_bits.div_ceil(64);
        let mut blocks = vec![!0u64; num_blocks];
        let excess = num_blocks * 64 - num_bits;
        if excess > 0 {
            let last = blocks.len() - 1;
            blocks[last] >>= excess;
        }
        BitSet { blocks, num_bits }
    }

    pub fn set(&mut self, idx: usize) {
        debug_assert!(idx < self.num_bits);
        self.blocks[idx / 64] |= 1u64 << (idx % 64);
    }

    /// Whether a bit is set.
    pub fn test(&self, idx: usize) -> bool {
        debug_assert!(idx < self.num_bits);
        (self.blocks[idx / 64] & (1u64 << (idx % 64))) != 0
    }

    pub fn count_ones(&self) -> u32 {
        self.blocks.iter().map(|b| b.count_ones()).sum()
    }

    /// Indices of the set bits, lowest first.
    #[inline]
    pub fn iter_ones(&self) -> impl Iterator<Item = usize> + '_ {
        self.blocks
            .iter()
            .enumerate()
            .flat_map(|(i, &block)| bits(block).map(move |bit| i * 64 + bit))
    }

    pub fn blocks(&self) -> &[u64] {
        &self.blocks
    }

    /// The caller must not set any bits past the end.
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

/// The letters (0-25) in a mask, in alphabetical order.
#[inline]
pub fn letters(mask: u32) -> impl Iterator<Item = usize> {
    bits(mask.into())
}

/// A mask of all 26 letters. In every letter mask, bit 0 is A and bit 25 is Z.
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
        for len in [1, 2, 63, 64, 65, 127, 128, 129] {
            let bs = BitSet::new_all_set(len);
            assert_eq!(bs.count_ones(), len as u32, "failed for len={}", len);
        }
    }
}
