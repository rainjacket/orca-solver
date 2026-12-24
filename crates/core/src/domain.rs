//! Candidate storage. Mutations keep bits, count, and nonempty-block index together.
use crate::bitset::{bits, BitSet};

/// Bitsets to OR together, and how many of them are used.
pub(crate) type Union<'a> = ([&'a [u64]; 6], usize);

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

    /// Always skip empty blocks when enumerating candidates. The density switch
    /// below applies only to filtering, not to this iterator.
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
    /// Whether at least 25% of blocks are nonempty, so that visiting all of them in
    /// order is faster than going through the index.
    pub(crate) fn is_dense(&self) -> bool {
        self.active.len() >= self.bits.blocks().len().div_ceil(4)
    }
    /// Intersect with several unions in one pass over the nonempty blocks, leaving
    /// each block as soon as it is empty.
    pub(crate) fn intersect_unions(&mut self, unions: &[Union]) {
        let blocks = self.bits.blocks_mut();
        let mut count = 0;
        self.active.retain(|&i| {
            let i = i as usize;
            let mut word = blocks[i];
            for (sources, used) in unions {
                word &= sources[..*used].iter().fold(0, |acc, s| acc | s[i]);
                if word == 0 {
                    break;
                }
            }
            blocks[i] = word;
            count += word.count_ones();
            word != 0
        });
        self.count = count;
    }
    /// Keep source count static so dense loops can be unrolled/vectorized.
    #[inline]
    fn intersect_sources<const N: usize>(&mut self, sources: &[&[u64]; 6]) -> u32 {
        let dense = self.is_dense();
        let blocks = self.bits.blocks_mut();
        let mut removed = 0;
        if dense {
            for (i, word) in blocks.iter_mut().enumerate() {
                let filter = union_at::<N>(sources, i);
                removed += (*word & !filter).count_ones();
                *word &= filter;
            }
            if removed != 0 {
                self.active.retain(|&i| blocks[i as usize] != 0);
            }
        } else {
            self.active.retain(|&i| {
                let i = i as usize;
                let filter = union_at::<N>(sources, i);
                removed += (blocks[i] & !filter).count_ones();
                blocks[i] &= filter;
                blocks[i] != 0
            });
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
            // Include the exact 25% boundary and sparse/dense cases on either side.
            for stride in [1, 2, 4, 5, 64, 1000] {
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
