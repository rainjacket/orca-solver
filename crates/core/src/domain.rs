//! Candidate storage. Mutations keep bits, count, and nonempty-block index together.
//!
//! Two rules pick the fastest way to go through a domain:
//! - `few_words`: read the words themselves instead of combining bitsets.
//! - `few_blocks`: combine bitsets only at the nonempty blocks instead of at all of
//!   them. Visiting all is wasteful but simple enough to vectorize.
use crate::bitset::{bits, BitSet};

/// A word domain with an exact index of its nonzero 64-bit blocks.
/// Cloning restores all derived metadata together with the candidate bits.
#[derive(Debug, Clone)]
pub struct CandidateSet {
    bits: BitSet,
    count: u32,
    active: Vec<u32>,
}

/// Stack of saved nonempty blocks, shared by all snapshots of a search so that
/// saving a domain does not allocate once the stack has grown.
#[derive(Debug, Clone, Default)]
pub struct BlockStack {
    index: Vec<u32>,
    words: Vec<u64>,
}

/// Handle to one `CandidateSet` saved on a `BlockStack`.
#[derive(Debug, Clone)]
pub struct Snapshot {
    start: usize,
    blocks: u32,
    count: u32,
}

impl BlockStack {
    /// Drop spare capacity, for a stack that will be kept but not grown.
    pub fn shrink_to_fit(&mut self) {
        self.index.shrink_to_fit();
        self.words.shrink_to_fit();
    }
}

impl CandidateSet {
    pub fn new(bits: BitSet) -> Self {
        let count = bits.count_ones();
        let active = bits
            .blocks()
            .iter()
            .enumerate()
            .filter_map(|(i, &b)| (b != 0).then_some(i as u32))
            .collect();
        Self {
            bits,
            count,
            active,
        }
    }
    pub fn bits(&self) -> &BitSet {
        &self.bits
    }
    pub fn count(&self) -> u32 {
        self.count
    }

    /// At most one word per block on average, counting empty blocks.
    #[inline]
    pub fn few_words(&self) -> bool {
        self.count as usize <= self.bits.blocks().len()
    }
    /// Fewer than half of the blocks are nonempty.
    #[inline]
    fn few_blocks(&self) -> bool {
        self.active.len() * 2 < self.bits.blocks().len()
    }
    /// How many candidates are in `other`.
    #[inline]
    pub fn count_in(&self, other: &BitSet) -> u32 {
        let (ours, theirs) = (self.bits.blocks(), other.blocks());
        if self.few_blocks() {
            let shared = |&i: &u32| (ours[i as usize] & theirs[i as usize]).count_ones();
            self.active.iter().map(shared).sum()
        } else {
            let pairs = ours.iter().zip(theirs);
            pairs.map(|(a, b)| (a & b).count_ones()).sum()
        }
    }
    /// A block with a candidate that is in `other`, trying block `hint` first.
    /// A search that can stop early gains nothing from visiting all blocks.
    #[inline]
    pub fn find_block_in(&self, other: &BitSet, hint: u32) -> Option<u32> {
        let (ours, theirs) = (self.bits.blocks(), other.blocks());
        let shares = |i: u32| ours[i as usize] & theirs[i as usize] != 0;
        if shares(hint) {
            return Some(hint);
        }
        self.active.iter().copied().find(|&i| shares(i))
    }

    /// Enumerate the candidates in order.
    pub fn iter(&self) -> impl Iterator<Item = usize> + '_ {
        self.active.iter().flat_map(|&i| {
            let i = i as usize;
            bits(self.bits.blocks()[i]).map(move |bit| i * 64 + bit)
        })
    }
    /// Push the nonempty blocks onto `stack`.
    #[inline]
    pub fn save(&self, stack: &mut BlockStack) -> Snapshot {
        let blocks = self.bits.blocks();
        let start = stack.index.len();
        stack.index.extend_from_slice(&self.active);
        stack
            .words
            .extend(self.active.iter().map(|&i| blocks[i as usize]));
        Snapshot {
            start,
            blocks: self.active.len() as u32,
            count: self.count,
        }
    }
    /// Become the saved set, whatever this set holds now. Unlike `restore`, the
    /// snapshot stays on `stack`, so it can be loaded again.
    pub fn load(&mut self, stack: &BlockStack, snapshot: &Snapshot) {
        let range = snapshot.start..snapshot.start + snapshot.blocks as usize;
        let blocks = self.bits.blocks_mut();
        for &i in &self.active {
            blocks[i as usize] = 0;
        }
        self.active.clear();
        self.active.extend_from_slice(&stack.index[range.clone()]);
        for (&i, &word) in self.active.iter().zip(&stack.words[range]) {
            blocks[i as usize] = word;
        }
        self.count = snapshot.count;
    }
    /// Pop the most recent snapshot off `stack` and return to it.
    ///
    /// Candidates are only ever removed after a save, so every block that is
    /// nonempty now was also saved. Writing back the saved blocks is therefore
    /// a full restore; blocks outside the snapshot are already zero.
    #[inline]
    pub fn restore(&mut self, stack: &mut BlockStack, snapshot: Snapshot) {
        let index = &stack.index[snapshot.start..];
        let words = &stack.words[snapshot.start..];
        debug_assert!(
            self.active.iter().all(|i| index.binary_search(i).is_ok()),
            "domain gained blocks after it was saved"
        );
        let blocks = self.bits.blocks_mut();
        for (&i, &word) in index.iter().zip(words) {
            debug_assert_eq!(blocks[i as usize] & !word, 0, "domain gained candidates");
            blocks[i as usize] = word;
        }
        self.active.clear();
        self.active.extend_from_slice(index);
        self.count = snapshot.count;
        stack.index.truncate(snapshot.start);
        stack.words.truncate(snapshot.start);
    }
    /// Intersect with a single bitset using the same kernel as letter filtering.
    #[inline]
    pub fn intersect(&mut self, filter: &[u64]) -> u32 {
        debug_assert_eq!(filter.len(), self.bits.blocks().len());
        self.intersect_sources::<1>(&[filter; 6])
    }
    #[inline]
    pub(crate) fn intersect_union(&mut self, sources: &[&[u64]; 6], count: usize) -> u32 {
        match count {
            0 => {
                let removed = self.count;
                self.bits.blocks_mut().fill(0);
                self.active.clear();
                self.count = 0;
                removed
            }
            1 => self.intersect_sources::<1>(sources),
            2 => self.intersect_sources::<2>(sources),
            3 => self.intersect_sources::<3>(sources),
            4 => self.intersect_sources::<4>(sources),
            5 => self.intersect_sources::<5>(sources),
            6 => self.intersect_sources::<6>(sources),
            _ => unreachable!(),
        }
    }
    /// Keep source count static so dense loops can be unrolled/vectorized.
    #[inline]
    fn intersect_sources<const N: usize>(&mut self, sources: &[&[u64]; 6]) -> u32 {
        let few_blocks = self.few_blocks();
        let blocks = self.bits.blocks_mut();
        let mut removed = 0;
        if few_blocks {
            self.active.retain(|&i| {
                let i = i as usize;
                let filter = union_at::<N>(sources, i);
                removed += (blocks[i] & !filter).count_ones();
                blocks[i] &= filter;
                blocks[i] != 0
            });
        } else {
            for (i, word) in blocks.iter_mut().enumerate() {
                let filter = union_at::<N>(sources, i);
                removed += (*word & !filter).count_ones();
                *word &= filter;
            }
            if removed != 0 {
                self.active.retain(|&i| blocks[i as usize] != 0);
            }
        }
        self.count -= removed;
        removed
    }
}

#[inline]
fn union_at<const N: usize>(sources: &[&[u64]; 6], i: usize) -> u64 {
    let mut filter = 0;
    for source in sources.iter().take(N) {
        filter |= source[i];
    }
    filter
}

#[cfg(test)]
mod tests {
    use super::*;
    fn check(d: &CandidateSet) {
        let expected: Vec<_> = d
            .bits
            .blocks()
            .iter()
            .enumerate()
            .filter_map(|(i, &b)| (b != 0).then_some(i as u32))
            .collect();
        assert_eq!(d.active, expected);
        assert_eq!(d.count, d.bits.count_ones());
        assert_eq!(
            d.iter().collect::<Vec<_>>(),
            d.bits.iter_ones().collect::<Vec<_>>()
        );
    }
    #[test]
    fn dense_sparse_and_tail_blocks_match_reference() {
        for len in [0, 1, 63, 64, 65, 255, 256, 257, 4097] {
            // Strides 127 to 129 straddle the point where half of the blocks are nonempty.
            for stride in [1, 5, 64, 127, 128, 129, 1000] {
                let mut initial = BitSet::new(len);
                for i in (0..len).step_by(stride) {
                    initial.set(i);
                }
                let mut d = CandidateSet::new(initial.clone());
                let mut reference = initial;
                let root = d.clone();
                let mut random = 123u64;
                for _ in 0..8 {
                    let mut filter = BitSet::new_all_set(len);
                    for b in filter.blocks_mut() {
                        random = random.wrapping_mul(6364136223846793005).wrapping_add(1);
                        *b &= random;
                    }
                    let before = reference.count_ones();
                    let shared: Vec<_> = d.iter().filter(|&i| filter.test(i)).collect();
                    assert_eq!(d.count_in(&filter) as usize, shared.len());
                    for hint in 0..filter.blocks().len() as u32 {
                        let found = d.find_block_in(&filter, hint);
                        let mut blocks = shared.iter().map(|&i| i as u32 / 64);
                        let first = blocks.clone().next();
                        let expected = blocks.find(|&i| i == hint).or(first);
                        assert_eq!(found, expected);
                    }
                    reference.and_with(&filter);
                    assert_eq!(
                        d.intersect(filter.blocks()),
                        before - reference.count_ones()
                    );
                    assert_eq!(d.bits(), &reference);
                    check(&d);
                }
                d = root;
                check(&d);
                d.intersect(BitSet::new(len).blocks());
                check(&d);
                assert_eq!(d.count(), 0);
            }
        }
    }
    #[test]
    fn nested_snapshots_restore_bits_count_and_index() {
        for len in [0, 1, 64, 65, 4097] {
            let mut d = CandidateSet::new(BitSet::new_all_set(len));
            let mut stack = BlockStack::default();
            let mut saved = Vec::new();
            // Dense, sparse, and finally empty.
            for stride in [2, 3, 64, 1000, usize::MAX] {
                saved.push((d.bits.clone(), d.save(&mut stack)));
                let mut filter = BitSet::new(len);
                if stride != usize::MAX {
                    (0..len).step_by(stride).for_each(|i| filter.set(i));
                }
                d.intersect(filter.blocks());
            }
            assert_eq!(d.count(), 0);
            while let Some((bits, snapshot)) = saved.pop() {
                d.restore(&mut stack, snapshot);
                assert_eq!(d.bits, bits);
                check(&d);
            }
            assert!(stack.index.is_empty() && stack.words.is_empty());
        }
    }
    #[test]
    fn load_replaces_unrelated_contents() {
        let every = |stride| {
            let mut bits = BitSet::new(4097);
            (0..4097).step_by(stride).for_each(|i| bits.set(i));
            CandidateSet::new(bits)
        };
        let mut stack = BlockStack::default();
        let sets = [every(1), every(1000), every(65), every(4097)];
        let saved: Vec<_> = sets.iter().map(|s| s.save(&mut stack)).collect();
        stack.shrink_to_fit();
        let mut d = every(3);
        for i in [2, 0, 3, 1, 1] {
            d.load(&stack, &saved[i]);
            assert_eq!(d.bits, sets[i].bits);
            check(&d);
        }
    }
    #[test]
    fn grouped_filters_match_independent_letter_unions() {
        let text: String = (0..4097)
            .map(|i| {
                format!(
                    "{}{}{};1\n",
                    (b'A' + (i / 676) as u8) as char,
                    (b'A' + (i / 26 % 26) as u8) as char,
                    (b'A' + (i % 26) as u8) as char
                )
            })
            .collect();
        let dict = crate::dict::Dictionary::parse(&text).unwrap();
        let b = dict.word_list(3).unwrap();
        let mut random = 123u32;
        for stride in [1, 2, 64, 256, 1000] {
            for case in 0..200 {
                random = random.wrapping_mul(1664525).wrapping_add(1013904223);
                let mask = match case {
                    0 => 0,
                    1 => (1 << 26) - 1,
                    _ => random & ((1 << 26) - 1),
                };
                let mut initial = BitSet::new(b.words.len());
                for i in (0..b.words.len()).step_by(stride) {
                    initial.set(i);
                }
                let mut d = CandidateSet::new(initial.clone());
                let before = d.count();
                let expected: Vec<u64> = initial
                    .blocks()
                    .iter()
                    .enumerate()
                    .map(|(i, word)| {
                        let filter = (0..26)
                            .filter(|l| mask & (1 << l) != 0)
                            .fold(0, |acc, l| acc | b.letter_bits[1][l].blocks()[i]);
                        word & filter
                    })
                    .collect();
                let removed = b.intersect_letter_union(1, mask, &mut d);
                check(&d);
                assert_eq!(d.bits().blocks(), expected);
                assert_eq!(removed, before - d.count());
                assert_eq!(b.intersect_letter_union(1, mask, &mut d), 0);
            }
        }
    }
}
