//! Dictionary loading and indexing. Words are grouped by length into
//! [`WordList`]s with precomputed `letter_bits[position][letter]` bitset
//! indexes for O(1) candidate filtering during constraint propagation.

use crate::bitset::BitSet;
use crate::domain::CandidateSet;
use crate::grid::MAX_SLOT_LEN;
use anyhow::{bail, Context, Result};
use std::collections::BTreeSet;
use std::fs;
use std::path::Path;
use std::sync::{Arc, OnceLock};

/// Letters whose unions are precomputed together: every subset of each group.
const UNION_GROUPS: [&[usize]; 6] = [
    &[0, 4, 7, 8, 14, 20],    // AEHIOU
    &[1, 2, 6, 12, 15],       // BCGMP
    &[3, 11, 13, 17, 18, 19], // DLNRST
    &[5, 10, 21, 22, 24],     // FKVWY
    &[9, 23, 25],             // JXZ
    &[16],                    // Q
];

/// Where to find a letter mask's subset of each group in a union table, derived from
/// `UNION_GROUPS` at compile time.
struct UnionLayout {
    /// The mask rearranged so that each group's letters are adjacent, looked up nine
    /// letters at a time.
    regrouped: [[u32; 512]; 3],
    /// Each group's first bit in a rearranged mask.
    shifts: [usize; 6],
    /// Each group's first row in the table, which has a row per subset.
    rows: [usize; 6],
    num_rows: usize,
}

const fn union_layout() -> UnionLayout {
    let mut layout = UnionLayout {
        regrouped: [[0; 512]; 3],
        shifts: [0; 6],
        rows: [0; 6],
        num_rows: 0,
    };
    let mut new_bit = 0;
    let mut group = 0;
    while group < UNION_GROUPS.len() {
        let letters = UNION_GROUPS[group];
        layout.shifts[group] = new_bit;
        layout.rows[group] = layout.num_rows;
        layout.num_rows += 1 << letters.len();
        let mut i = 0;
        while i < letters.len() {
            let mut part = 0;
            while part < 512 {
                if part >> (letters[i] % 9) & 1 != 0 {
                    layout.regrouped[letters[i] / 9][part] |= 1 << new_bit;
                }
                part += 1;
            }
            new_bit += 1;
            i += 1;
        }
        group += 1;
    }
    layout
}
static UNION_LAYOUT: UnionLayout = union_layout();

/// Words are read this many letters at a time.
const READ_WIDTH: usize = 8;

/// Bits in a rounded letter frequency. See [`WordList::letter_weight`].
const WEIGHT_BITS: usize = 4;

/// All words of a given length, with precomputed bitset indexes for fast filtering.
#[derive(Debug, Clone)]
pub struct WordList {
    /// Immutable letter-group union tables, allocated only at positions used by filtering.
    /// Clones and concurrent searches share each position's one-time initialization.
    unions: Arc<[OnceLock<Box<[u64]>>]>,
    /// All words of this length, indexed by word_id.
    pub words: Vec<String>,
    /// `letter_bits[position][letter]` -> bitset of word_ids that have `letter` at `position`.
    /// Position is 0-indexed, letter is 0-25 (A-Z).
    pub letter_bits: Vec<[BitSet; 26]>,
    /// All-ones bitset (starting domain for a slot of this length).
    pub all: BitSet,
    /// The letters (0-25) of every word, each padded to a multiple of `READ_WIDTH`.
    padded_letters: Vec<u8>,
    /// `weight_bits[position][k]`: the letters whose weight has bit `k` set.
    weight_bits: Vec<[u32; WEIGHT_BITS]>,
}

impl WordList {
    /// Index `words`, all of length `len`. Word ids follow their order.
    pub fn new(len: usize, words: Vec<String>) -> Self {
        let num_words = words.len();
        let mut letter_bits: Vec<[BitSet; 26]> = (0..len)
            .map(|_| std::array::from_fn(|_| BitSet::new(num_words)))
            .collect();
        let stride = len.next_multiple_of(READ_WIDTH);
        let mut padded_letters = vec![0; num_words * stride];
        for (word_id, word) in words.iter().enumerate() {
            for (pos, ch) in word.bytes().enumerate() {
                let letter = ch - b'A';
                letter_bits[pos][letter as usize].set(word_id);
                padded_letters[word_id * stride + pos] = letter;
            }
        }
        let weight_bits = letter_bits.iter().map(weight_bits).collect();
        WordList {
            unions: (0..len).map(|_| OnceLock::new()).collect(),
            words,
            letter_bits,
            all: BitSet::new_all_set(num_words),
            padded_letters,
            weight_bits,
        }
    }

    /// A list of only the given words, in the same order but with new ids.
    pub fn subset(&self, word_ids: &BitSet) -> Self {
        let words = word_ids.iter_ones().map(|id| self.words[id].clone());
        WordList::new(self.word_len(), words.collect())
    }

    /// Word length for this list.
    pub fn word_len(&self) -> usize {
        self.letter_bits.len()
    }

    /// The letters (0-25) of a word.
    #[inline]
    pub fn letters(&self, word_id: usize) -> &[u8] {
        let stride = self.word_len().next_multiple_of(READ_WIDTH);
        &self.padded_letters[word_id * stride..][..self.word_len()]
    }

    /// The letters that some words have at each position, as masks. Positions past the
    /// end of the words are unspecified.
    #[inline]
    pub fn letters_used(&self, words: &CandidateSet) -> [u32; MAX_SLOT_LEN] {
        match self.word_len().div_ceil(READ_WIDTH) {
            0 | 1 => self.read_letters::<{ READ_WIDTH }>(words),
            2 => self.read_letters::<{ 2 * READ_WIDTH }>(words),
            3 => self.read_letters::<{ 3 * READ_WIDTH }>(words),
            4 => self.read_letters::<{ 4 * READ_WIDTH }>(words),
            _ => unreachable!("no slot is longer than {MAX_SLOT_LEN}"),
        }
    }

    /// A fixed width lets every word be read with the same few vector instructions.
    fn read_letters<const WIDTH: usize>(&self, words: &CandidateSet) -> [u32; MAX_SLOT_LEN] {
        let mut used = [0; WIDTH];
        words.iter().for_each(|id| {
            let word: &[u8; WIDTH] = self.padded_letters[id * WIDTH..][..WIDTH]
                .try_into()
                .unwrap();
            for (used, letter) in used.iter_mut().zip(word) {
                *used |= 1u32 << (letter & 31);
            }
        });
        let mut masks = [0; MAX_SLOT_LEN];
        masks[..WIDTH].copy_from_slice(&used);
        masks
    }

    /// Keep only the words whose letter at `pos` is in `allowed`.
    #[inline]
    pub fn limit_letters(&self, pos: usize, allowed: u32, domain: &mut CandidateSet) {
        let mut sources = [&[][..]; 6];
        let count = self.letter_sources(pos, allowed, &mut sources);
        domain.intersect_union(&sources, count);
    }

    /// Roughly how common the letters in a mask are at `pos`, for comparing masks at
    /// the same position. Each letter's share of the list is rounded to a few bits,
    /// stored so that adding up any set of letters takes one bit count per bit.
    #[inline]
    pub fn letter_weight(&self, pos: usize, letters: u32) -> u32 {
        let bits = self.weight_bits[pos].iter().enumerate();
        bits.map(|(k, with_bit)| (letters & with_bit).count_ones() << k)
            .sum()
    }

    /// Bitsets whose union is the words with an `allowed` letter at `pos`: at most one
    /// per letter group. Returns how many. A single letter needs no union table.
    #[inline]
    fn letter_sources<'a>(
        &'a self,
        pos: usize,
        allowed: u32,
        sources: &mut [&'a [u64]; 6],
    ) -> usize {
        debug_assert_eq!(allowed >> 26, 0);
        if allowed.is_power_of_two() {
            sources[0] = self.letter_bits[pos][allowed.trailing_zeros() as usize].blocks();
            return 1;
        }
        let width = self.all.blocks().len();
        let table = self.unions[pos].get_or_init(|| self.union_table(pos));
        let [low, middle, high] = &UNION_LAYOUT.regrouped;
        let allowed = allowed as usize;
        let regrouped = low[allowed & 511] | middle[allowed >> 9 & 511] | high[allowed >> 18 & 511];
        let mut count = 0;
        for (group, letters) in UNION_GROUPS.iter().enumerate() {
            let subset =
                regrouped as usize >> UNION_LAYOUT.shifts[group] & ((1 << letters.len()) - 1);
            if subset != 0 {
                sources[count] = &table[(UNION_LAYOUT.rows[group] + subset) * width..][..width];
                count += 1;
            }
        }
        count
    }

    /// For every subset of every letter group, the words with one of its letters at `pos`.
    fn union_table(&self, pos: usize) -> Box<[u64]> {
        let width = self.all.blocks().len();
        let mut table = vec![0; UNION_LAYOUT.num_rows * width];
        for (letters, first_row) in UNION_GROUPS.iter().zip(UNION_LAYOUT.rows) {
            for subset in 1usize..1 << letters.len() {
                // One letter more than a subset that is already done.
                let (done, rest) = table.split_at_mut((first_row + subset) * width);
                let smaller = &done[(first_row + (subset & (subset - 1))) * width..];
                let letter = letters[subset.trailing_zeros() as usize];
                let with_letter = self.letter_bits[pos][letter].blocks();
                for (row, (a, b)) in rest.iter_mut().zip(smaller.iter().zip(with_letter)) {
                    *row = a | b;
                }
            }
        }
        table.into_boxed_slice()
    }

    /// The words that fit a pattern: a mask of allowed letters per position, or `None`
    /// where any letter will do.
    pub fn candidates(&self, pattern: &[Option<u32>]) -> CandidateSet {
        debug_assert_eq!(pattern.len(), self.word_len());
        let mut words = CandidateSet::new(self.all.clone());
        for (pos, allowed) in pattern.iter().enumerate() {
            if let Some(allowed) = *allowed {
                self.limit_letters(pos, allowed, &mut words);
            }
        }
        words
    }
}

/// The bits of each letter's weight at one position: its word count scaled so the most
/// common letter gets the largest weight. No letter gets 0.
fn weight_bits(letter_bits: &[BitSet; 26]) -> [u32; WEIGHT_BITS] {
    const MAX: u32 = (1 << WEIGHT_BITS) - 1;
    let counts = letter_bits.each_ref().map(BitSet::count_ones);
    let most = counts.into_iter().max().unwrap_or(0).max(1);
    let mut bits = [0; WEIGHT_BITS];
    for (letter, count) in counts.into_iter().enumerate() {
        let weight = ((count * MAX + most / 2) / most).max(1);
        for (k, with_bit) in bits.iter_mut().enumerate() {
            *with_bit |= (weight >> k & 1) << letter;
        }
    }
    bits
}

/// Why a dictionary line gives no word.
enum LineIssue {
    /// The line isn't `WORD;SCORE`. The dictionary can't be loaded.
    Malformed(String),
    /// The word can't be used as an entry. Loading skips it.
    Unusable(String),
}

/// Parse each line of a `.dict` file, leaving out blank lines and `#` comments.
fn parse_lines(content: &str) -> impl Iterator<Item = std::result::Result<String, LineIssue>> + '_ {
    let lines = content.lines().map(str::trim).zip(1..);
    lines
        .filter(|(line, _)| !line.is_empty() && !line.starts_with('#'))
        .map(|(line, number)| {
            let Some((word, score)) = line.split_once(';') else {
                return Err(LineIssue::Malformed(format!(
                    "Line {number}: expected WORD;SCORE, got {line:?}"
                )));
            };
            if score.trim().parse::<u32>().is_err() {
                return Err(LineIssue::Malformed(format!(
                    "Line {number}: invalid score {score:?}"
                )));
            }
            let word = word.trim().to_uppercase();
            if !word.bytes().all(|b| b.is_ascii_uppercase()) {
                return Err(LineIssue::Unusable(format!(
                    "Line {number}: word contains non-letter characters: {word:?}"
                )));
            }
            if word.len() < 3 {
                return Err(LineIssue::Unusable(format!(
                    "Line {number}: word shorter than 3 letters (will be skipped): {word:?}"
                )));
            }
            Ok(word)
        })
}

fn read(path: &Path) -> Result<String> {
    fs::read_to_string(path)
        .with_context(|| format!("Failed to read dictionary file: {}", path.display()))
}

/// The complete dictionary, organized by word length.
#[derive(Debug, Clone)]
pub struct Dictionary {
    /// Word lists indexed by word length. `lists[len]` is `Some(list)` if
    /// the dictionary has words of that length, `None` otherwise.
    /// Uses Vec for O(1) lookup (word lengths are small integers, typically 3-21).
    lists: Vec<Option<WordList>>,
}

impl Dictionary {
    /// Load a dictionary from a `.dict` file (format: `WORD;SCORE\n`).
    /// Words are uppercased, deduplicated, and grouped by length.
    pub fn load(path: &Path) -> Result<Self> {
        Self::parse(&read(path)?)
    }

    /// Parse dictionary content from a string.
    ///
    /// Lines are `WORD;SCORE`; `#` comment lines are allowed. Words are
    /// uppercased; entries containing non-letters or shorter than 3 letters
    /// are silently skipped. A missing or malformed score is an error.
    pub fn parse(content: &str) -> Result<Self> {
        let mut words = BTreeSet::new();
        for line in parse_lines(content) {
            match line {
                Ok(word) => _ = words.insert(word),
                Err(LineIssue::Unusable(_)) => {}
                Err(LineIssue::Malformed(message)) => bail!(message),
            }
        }

        // Words arrive in alphabetical order, so each list is sorted too.
        let mut by_length: Vec<Vec<String>> = Vec::new();
        for word in words {
            if by_length.len() <= word.len() {
                by_length.resize_with(word.len() + 1, Vec::new);
            }
            by_length[word.len()].push(word);
        }
        let list = |(len, words): (usize, Vec<String>)| {
            (!words.is_empty()).then(|| WordList::new(len, words))
        };
        Ok(Dictionary {
            lists: by_length.into_iter().enumerate().map(list).collect(),
        })
    }

    /// Get the list for a given word length, if any.
    #[inline]
    pub fn word_list(&self, len: usize) -> Option<&WordList> {
        self.lists.get(len)?.as_ref()
    }

    /// Get all available word lengths.
    pub fn lengths(&self) -> Vec<usize> {
        let has_words = |&len: &usize| self.lists[len].is_some();
        (0..self.lists.len()).filter(has_words).collect()
    }

    /// Total number of unique words in the dictionary.
    pub fn total_words(&self) -> usize {
        self.lists
            .iter()
            .flatten()
            .map(|list| list.words.len())
            .sum()
    }

    /// Validate dictionary format, returning one issue per problem line.
    pub fn validate(path: &Path) -> Result<Vec<String>> {
        let issue = |line: std::result::Result<String, LineIssue>| match line {
            Ok(_) => None,
            Err(LineIssue::Malformed(message) | LineIssue::Unusable(message)) => Some(message),
        };
        Ok(parse_lines(&read(path)?).filter_map(issue).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_dict() -> &'static str {
        "CAT;50\nDOG;40\nCAR;45\nRAT;30\nTAR;35\nARC;25\nFISH;60\nDISH;55\nWISH;50\nHELLO;70\nWORLD;65\n"
    }

    #[test]
    fn subset_reindexes_the_kept_words() {
        let dict = Dictionary::parse(test_dict()).unwrap();
        let full = dict.word_list(3).unwrap(); // ARC CAR CAT DOG RAT TAR
        let subset = full.subset(&full.letter_bits[1][0]); // second letter A
        assert_eq!(subset.words, ["CAR", "CAT", "RAT", "TAR"]);
        assert_eq!(subset.all.count_ones(), 4);
        assert_eq!(
            subset.letter_bits[0][2].iter_ones().collect::<Vec<_>>(),
            [0, 1]
        );
        assert_eq!(subset.letters(1), [2, 0, 19]);
    }

    #[test]
    fn test_load_basic() {
        let dict = Dictionary::parse(test_dict()).unwrap();
        assert!(dict.word_list(3).is_some());
        assert!(dict.word_list(4).is_some());
        assert!(dict.word_list(5).is_some());
        assert!(dict.word_list(2).is_none());
    }

    #[test]
    fn test_word_count() {
        let dict = Dictionary::parse(test_dict()).unwrap();
        assert_eq!(dict.word_list(3).unwrap().words.len(), 6); // CAT, DOG, CAR, RAT, TAR, ARC
        assert_eq!(dict.word_list(4).unwrap().words.len(), 3); // FISH, DISH, WISH
        assert_eq!(dict.word_list(5).unwrap().words.len(), 2); // HELLO, WORLD
    }

    /// Helper to create a single-letter mask from a letter byte.
    fn letter_mask(letter: u8) -> u32 {
        1u32 << (letter - b'A')
    }

    #[test]
    fn test_candidates_no_constraint() {
        let dict = Dictionary::parse(test_dict()).unwrap();
        let list = dict.word_list(3).unwrap();
        let pattern = vec![None, None, None];
        assert_eq!(list.candidates(&pattern).count(), 6);
    }

    #[test]
    fn test_candidates_first_letter() {
        let dict = Dictionary::parse(test_dict()).unwrap();
        let list = dict.word_list(3).unwrap();
        // Words starting with C: CAT, CAR
        let pattern = vec![Some(letter_mask(b'C')), None, None];
        assert_eq!(list.candidates(&pattern).count(), 2);
    }

    #[test]
    fn test_candidates_no_match() {
        let dict = Dictionary::parse(test_dict()).unwrap();
        let list = dict.word_list(3).unwrap();
        // No 3-letter word starts with Z
        let pattern = vec![Some(letter_mask(b'Z')), None, None];
        assert_eq!(list.candidates(&pattern).count(), 0);
    }

    #[test]
    fn test_candidates_full_pattern() {
        let dict = Dictionary::parse(test_dict()).unwrap();
        let list = dict.word_list(3).unwrap();
        // C_T -> CAT
        let pattern = vec![Some(letter_mask(b'C')), None, Some(letter_mask(b'T'))];
        assert_eq!(list.candidates(&pattern).count(), 1);
    }

    #[test]
    fn test_candidates_subset_mask() {
        let dict = Dictionary::parse(test_dict()).unwrap();
        let list = dict.word_list(3).unwrap();
        // First letter C or D: CAT, CAR, DOG
        let mask = letter_mask(b'C') | letter_mask(b'D');
        let pattern = vec![Some(mask), None, None];
        assert_eq!(list.candidates(&pattern).count(), 3);
    }

    #[test]
    fn test_dedup() {
        let content = "CAT;50\ncat;30\nCat;40\n";
        let dict = Dictionary::parse(content).unwrap();
        let list = dict.word_list(3).unwrap();
        assert_eq!(list.words.len(), 1);
        assert_eq!(list.words[0], "CAT");
    }

    #[test]
    fn test_sorted_alphabetically() {
        let dict = Dictionary::parse(test_dict()).unwrap();
        let list = dict.word_list(3).unwrap();
        // Should be sorted alphabetically
        for window in list.words.windows(2) {
            assert!(
                window[0] <= window[1],
                "{} should be before {}",
                window[0],
                window[1]
            );
        }
    }

    #[test]
    fn test_skips_short_words() {
        let content = "AB;50\nA;30\nCAT;40\n";
        let dict = Dictionary::parse(content).unwrap();
        assert!(dict.word_list(1).is_none());
        assert!(dict.word_list(2).is_none());
        assert_eq!(dict.total_words(), 1);
    }

    #[test]
    fn test_parse_rejects_malformed_lines() {
        assert!(Dictionary::parse("CAT\n").is_err()); // no score
        assert!(Dictionary::parse("CAT;abc\n").is_err()); // bad score
    }

    #[test]
    fn test_skips_non_alpha_words() {
        let dict = Dictionary::parse("CAT-DOG;50\nGOOD;50\n").unwrap();
        assert!(dict.word_list(7).is_none(), "CAT-DOG must be skipped");
        assert_eq!(dict.word_list(4).unwrap().words.len(), 1);
    }

    #[test]
    fn letters_used_matches_reading_each_word() {
        // One to four reads per word, with and without padding.
        for len in [3, 7, 8, 9, 16, 17, 24, 31, 32] {
            let letter = |word: usize, pos: usize| (word * 7 + pos * (word % 5 + 1)) % 26;
            let spell = |word| (0..len).map(move |pos| (b'A' + letter(word, pos) as u8) as char);
            let list = WordList::new(len, (0..200).map(|word| spell(word).collect()).collect());
            for step in [1, 30, 200] {
                let mut words = BitSet::new(200);
                let mut expected = vec![0u32; len];
                for word in (0..200).step_by(step) {
                    words.set(word);
                    for (pos, mask) in expected.iter_mut().enumerate() {
                        assert_eq!(list.letters(word)[pos] as usize, letter(word, pos));
                        *mask |= 1 << letter(word, pos);
                    }
                }
                let used = list.letters_used(&CandidateSet::new(words));
                assert_eq!(used[..len], expected);
            }
        }
    }
}

#[cfg(test)]
mod union_tests {
    use super::*;

    fn dictionary() -> Dictionary {
        // Multiple blocks, a partial tail, and all 26 letters represented.
        let text: String = (0..137)
            .map(|i| {
                format!(
                    "{}{}{};50\n",
                    (b'A' + (i / 26) as u8) as char,
                    (b'A' + (i % 26) as u8) as char,
                    (b'A' + ((i * 7) % 26) as u8) as char
                )
            })
            .collect();
        Dictionary::parse(&text).unwrap()
    }

    #[test]
    fn grouped_unions_match_letter_indexes() {
        let dict = dictionary();
        let list = dict.word_list(3).unwrap();
        let all = (1u32 << 26) - 1;
        let mut masks = vec![0, all];
        for letter in 0..26 {
            masks.extend([1 << letter, all ^ (1 << letter)]);
        }
        // Every subset of every group, alone and with Q.
        for letters in UNION_GROUPS {
            for subset in 0..(1usize << letters.len()) {
                let mask = letters.iter().enumerate().fold(0, |mask, (bit, letter)| {
                    mask | (((subset >> bit) & 1) as u32) << letter
                });
                masks.extend([mask, mask | (1 << 16)]);
            }
        }
        let mut random = 42u32;
        for _ in 0..2000 {
            random = random.wrapping_mul(1664525).wrapping_add(1013904223);
            masks.push(random & all);
        }
        for pos in 0..3 {
            for &mask in &masks {
                let mut expected = vec![0; list.all.blocks().len()];
                for letter in 0..26 {
                    if mask & (1 << letter) != 0 {
                        for (dst, src) in expected
                            .iter_mut()
                            .zip(list.letter_bits[pos][letter].blocks())
                        {
                            *dst |= src;
                        }
                    }
                }
                let mut bits = list.all.clone();
                let domain = bits.blocks_mut();
                for (i, block) in domain.iter_mut().enumerate() {
                    *block &= 0x5555555555555555u64.rotate_left(i as u32);
                }
                let reference: Vec<u64> =
                    domain.iter().zip(&expected).map(|(d, f)| d & f).collect();
                let mut domain = CandidateSet::new(bits);
                list.limit_letters(pos, mask, &mut domain);
                let actual = domain.bits().blocks();
                assert_eq!(actual, reference, "position {pos}, mask {mask:#x}");
            }
        }
    }

    #[test]
    fn letter_weights_follow_frequency() {
        // First letters: 8 A, 4 B, 1 C.
        let words = "AAA AAB AAC AAD AAE AAF AAG AAH BAA BAB BAC BAD CAA";
        let words = words.split(' ').map(String::from).collect();
        let list = WordList::new(3, words);
        let [a, b, c, unused] = [1, 2, 4, 8].map(|letter| list.letter_weight(0, letter));
        assert_eq!((a, b, c, unused), (15, 8, 2, 1));
        assert_eq!(list.letter_weight(0, 0b111), a + b + c);
        assert_eq!(list.letter_weight(0, 0), 0);
    }

    #[test]
    fn union_tables_are_lazy_and_shared_between_clones() {
        let dict = dictionary();
        let list = dict.word_list(3).unwrap();
        let clone = list.clone();
        list.limit_letters(0, 1, &mut CandidateSet::new(list.all.clone()));
        assert!(list.unions.iter().all(|cell| cell.get().is_none()));
        std::thread::scope(|scope| {
            for b in [list, &clone] {
                scope.spawn(move || {
                    b.limit_letters(1, 3, &mut CandidateSet::new(b.all.clone()));
                });
            }
        });
        assert!(list.unions[0].get().is_none());
        assert!(list.unions[2].get().is_none());
        assert!(std::ptr::eq(
            list.unions[1].get().unwrap().as_ptr(),
            clone.unions[1].get().unwrap().as_ptr()
        ));
    }
}
