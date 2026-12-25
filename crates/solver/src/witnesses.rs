//! Positive-only witnesses; snapshot-backed masks carry negative knowledge.
use orca_core::bitset::letters;
use orca_core::dict::WordList;
use orca_core::domain::CandidateSet;

/// For one crossing of one slot, a block of the word list to check first for each
/// letter: the one that last held a word supporting it. Not trailed: it is only a hint,
/// checked against the current domain every time.
#[derive(Clone, Default)]
pub(crate) struct Witnesses([u32; 26]);

impl Witnesses {
    /// Return exact support among `allowed`, a conservative viable-letter bound.
    /// Missing support is recorded in the caller's mask, never persisted here.
    #[inline]
    pub(crate) fn letters(
        &mut self,
        domain: &CandidateSet,
        list: &WordList,
        pos: usize,
        allowed: u32,
    ) -> u32 {
        let mut result = 0;
        for letter in letters(allowed) {
            let witness = &mut self.0[letter];
            if let Some(block) = domain.find_block_in(&list.letter_bits[pos][letter], *witness) {
                *witness = block;
                result |= 1 << letter;
            }
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use orca_core::{bitset::BitSet, dict::Dictionary};
    fn letters(
        w: &mut Witnesses,
        words: &BitSet,
        list: &WordList,
        pos: usize,
        allowed: u32,
    ) -> u32 {
        w.letters(&CandidateSet::new(words.clone()), list, pos, allowed)
    }
    #[test]
    fn restored_masks_rediscover_letters_with_stale_witnesses() {
        let dict = Dictionary::parse("AAA;1\nAAB;1\nBAA;1\n").unwrap();
        let b = dict.word_list(3).unwrap();
        let mut w = Witnesses::default();
        let mut d = b.all.clone();
        assert_eq!(letters(&mut w, &d, b, 0, 3), 3);
        d.blocks_mut()[0] &= !1;
        assert_eq!(letters(&mut w, &d, b, 0, 3), 3);
        d.blocks_mut()[0] &= !2;
        assert_eq!(letters(&mut w, &d, b, 0, 3), 2);
        // Restored masks allow A again; its previous failed search isn't reused.
        assert_eq!(letters(&mut w, &b.all, b, 0, 3), 3);
        // A positive witness eliminated in a sibling branch must be replaced.
        let mut sibling = b.all.clone();
        sibling.blocks_mut()[0] &= !1;
        assert_eq!(letters(&mut w, &sibling, b, 0, 3), 3);
    }
    #[test]
    fn a_block_stays_a_witness_while_any_of_its_words_remains() {
        // 100 words: block 0 holds AAA to ACL, block 1 the rest. All start with A.
        let letter = |i: usize| (b'A' + i as u8) as char;
        let words = (0..100).map(|i| format!("A{}{};1\n", letter(i / 26), letter(i % 26)));
        let dict = Dictionary::parse(&words.collect::<String>()).unwrap();
        let list = dict.word_list(3).unwrap();
        let mut w = Witnesses::default();
        let mut d = list.all.clone();
        d.blocks_mut()[0] = 0;
        assert_eq!(letters(&mut w, &d, list, 0, 1), 1);
        assert_eq!(w.0[0], 1);
        // Block 0 has words again, but block 1 still works and is kept.
        d = list.all.clone();
        d.blocks_mut()[1] = 1 << 35;
        assert_eq!(letters(&mut w, &d, list, 0, 1), 1);
        assert_eq!(w.0[0], 1);
        d.blocks_mut()[1] = 0;
        assert_eq!(letters(&mut w, &d, list, 0, 1), 1);
        assert_eq!(w.0[0], 0);
        d.blocks_mut()[0] = 0;
        assert_eq!(letters(&mut w, &d, list, 0, 1), 0);
    }
}
