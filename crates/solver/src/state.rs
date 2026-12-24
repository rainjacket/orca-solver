//! Solver state: per-slot candidate domains with trail-based backtracking.

use orca_core::bitset::{bits, BitSet, ALL_LETTERS};
use orca_core::dict::WordList;
use orca_core::domain::{BlockStack, CandidateSet, Snapshot};
use orca_core::grid::{Grid, SlotPos};

use crate::stats::SolverStats;

pub(crate) use orca_core::grid::MAX_SLOT_LEN;

/// Domain for a single slot: the letters each position may have, and the words that fit.
///
/// Limiting a position only narrows its mask. The words it rules out are dropped later,
/// for all waiting positions at once, by `apply_limits`.
#[derive(Debug, Clone)]
pub struct SlotDomain {
    values: CandidateSet,
    /// The letters allowed at each position. May include letters no candidate has, but
    /// never omits one that a candidate has. Inline storage avoids an extra allocation
    /// per saved domain.
    pub(crate) letter_masks: [u32; MAX_SLOT_LEN],
    /// Positions whose mask has not been applied to the candidates yet.
    waiting: u32,
    /// Estimated number of candidates once the waiting masks are applied. Equal to
    /// `count()` when none are.
    expected_count: f32,
}

impl SlotDomain {
    pub fn new(candidates: BitSet) -> Self {
        let values = CandidateSet::new(candidates);
        Self {
            expected_count: values.count() as f32,
            values,
            letter_masks: [ALL_LETTERS; MAX_SLOT_LEN],
            waiting: 0,
        }
    }
    pub fn candidates(&self) -> &BitSet {
        debug_assert_eq!(self.waiting, 0, "limits not applied yet");
        self.values.bits()
    }
    pub fn count(&self) -> u32 {
        debug_assert_eq!(self.waiting, 0, "limits not applied yet");
        self.values.count()
    }
    /// Enumerate only nonempty blocks, independent of the filtering threshold.
    pub fn iter_candidates(&self) -> impl Iterator<Item = usize> + '_ {
        self.values.iter()
    }
    /// Remove words without going through the letter masks.
    #[cfg(test)]
    pub(crate) fn intersect(&mut self, other: &BitSet) {
        self.values.intersect(other.blocks());
        self.forget_limits();
    }
    /// Allow only some letters at a position from now on.
    fn limit_letters(&mut self, list: &WordList, pos: usize, allowed: u32) {
        let before = self.letter_masks[pos];
        let after = before & allowed;
        self.letter_masks[pos] = after;
        self.waiting |= 1 << pos;
        self.expected_count *=
            list.letter_weight(pos, after) as f32 / list.letter_weight(pos, before) as f32;
    }
    /// Drop the words ruled out by the waiting limits. Returns how many there were.
    pub(crate) fn apply_limits(&mut self, list: &WordList) -> u32 {
        let before = self.values.count();
        let mut limits = [(0, 0); MAX_SLOT_LEN];
        let mut len = 0;
        for pos in bits(self.waiting.into()) {
            limits[len] = (pos, self.letter_masks[pos]);
            len += 1;
        }
        limits[..len].sort_unstable_by_key(|(_, allowed)| allowed.count_ones());
        list.intersect_letter_unions(&limits[..len], &mut self.values);
        self.forget_limits();
        before - self.count()
    }
    /// Mark the candidates as up to date with the masks.
    fn forget_limits(&mut self) {
        self.waiting = 0;
        self.expected_count = self.values.count() as f32;
    }
    pub fn is_empty(&self) -> bool {
        self.count() == 0
    }
    /// Switch to the ids of `list`, which holds exactly this domain's words.
    pub(crate) fn renumber(&mut self, list: &WordList) {
        debug_assert_eq!(self.count() as usize, list.words.len());
        self.values = CandidateSet::new(list.all.clone());
    }
}

/// One slot's domain as it was at the start of a decision level.
#[derive(Clone)]
struct SavedDomain {
    slot_id: usize,
    candidates: Snapshot,
    letter_masks: [u32; MAX_SLOT_LEN],
}

/// Saved domains across all decision levels, most recent last.
#[derive(Clone, Default)]
pub(crate) struct Trail {
    saved: Vec<SavedDomain>,
    /// Start index in `saved` for each decision level.
    levels: Vec<usize>,
    /// Candidate blocks belonging to `saved`.
    blocks: BlockStack,
}

/// The domains of every slot, storing only nonempty candidate blocks. Partition
/// generation keeps thousands of these queued at once.
pub(crate) struct PackedDomains {
    blocks: BlockStack,
    candidates: Box<[Snapshot]>,
    /// Letter masks of all slots end to end, without the unused tail positions.
    letter_masks: Box<[u32]>,
}

impl PackedDomains {
    pub(crate) fn pack(domains: &[SlotDomain], grid: &Grid) -> Self {
        let mut blocks = BlockStack::default();
        let candidates = domains.iter().map(|d| d.values.save(&mut blocks)).collect();
        blocks.shrink_to_fit();
        let letter_masks = domains
            .iter()
            .zip(&grid.slots)
            .flat_map(|(d, slot)| &d.letter_masks[..slot.len])
            .copied()
            .collect();
        PackedDomains {
            blocks,
            candidates,
            letter_masks,
        }
    }

    /// Overwrite `domains`, which must belong to the same grid and dictionary.
    pub(crate) fn unpack(&self, domains: &mut [SlotDomain], grid: &Grid) {
        let mut masks = &self.letter_masks[..];
        for ((domain, slot), saved) in domains.iter_mut().zip(&grid.slots).zip(&self.candidates) {
            domain.values.load(&self.blocks, saved);
            let (own, rest) = masks.split_at(slot.len);
            domain.letter_masks[..slot.len].copy_from_slice(own);
            domain.forget_limits();
            masks = rest;
        }
    }
}

/// The complete state of the solver during search.
#[derive(Clone)]
pub struct SolverState {
    /// Per-slot candidate domains.
    pub domains: Vec<SlotDomain>,
    /// Saved domains to restore on backtrack.
    pub(crate) trail: Trail,
    /// Performance counters.
    pub stats: SolverStats,
    /// Slots to propagate from, as a bitset. Empty between propagation calls.
    queue: Vec<u64>,
    /// Positive witnesses are revalidated against the current domain, not trailed.
    pub(crate) prop_witnesses: Vec<crate::witnesses::Witnesses>,
}

impl SolverState {
    pub fn new(domains: Vec<SlotDomain>) -> Self {
        SolverState {
            queue: vec![0; domains.len().div_ceil(64)],
            domains,
            trail: Trail::default(),
            stats: SolverStats::default(),
            prop_witnesses: Vec::new(),
        }
    }

    /// Allow only some letters in a cell of a slot, whose words come from `list`.
    /// Takes effect at the next propagation. Does nothing if the slot is already
    /// known to have no other letters there.
    #[inline]
    pub(crate) fn limit_letters(&mut self, list: &WordList, cell: SlotPos, allowed: u32) {
        let SlotPos { slot_id, pos } = cell;
        if self.domains[slot_id].letter_masks[pos] & !allowed == 0 {
            return;
        }
        self.save_domain(slot_id);
        self.domains[slot_id].limit_letters(list, pos, allowed);
        self.enqueue(slot_id);
    }

    /// Propagate from a slot at the next propagation.
    pub(crate) fn enqueue(&mut self, slot_id: usize) {
        self.queue[slot_id / 64] |= 1 << (slot_id % 64);
    }

    /// Take the queued slot expected to have the fewest candidates.
    pub(crate) fn dequeue(&mut self) -> Option<usize> {
        let blocks = self.queue.iter().enumerate();
        let queued = blocks.flat_map(|(i, &block)| bits(block).map(move |bit| i * 64 + bit));
        let expected = |slot_id: &usize| self.domains[*slot_id].expected_count;
        let slot_id = queued.min_by(|a, b| expected(a).total_cmp(&expected(b)))?;
        self.queue[slot_id / 64] &= !(1 << (slot_id % 64));
        Some(slot_id)
    }

    pub(crate) fn clear_queue(&mut self) {
        self.queue.fill(0);
    }

    /// Save the current domain of a slot (for later restoration on backtrack).
    /// Call this BEFORE modifying the domain during propagation.
    pub fn save_domain(&mut self, slot_id: usize) {
        let trail = &mut self.trail;
        let Some(&level_start) = trail.levels.last() else {
            return;
        };
        if trail.saved[level_start..]
            .iter()
            .any(|saved| saved.slot_id == slot_id)
        {
            return;
        }
        let domain = &self.domains[slot_id];
        trail.saved.push(SavedDomain {
            slot_id,
            candidates: domain.values.save(&mut trail.blocks),
            letter_masks: domain.letter_masks,
        });
    }

    /// Push a new decision level onto the trail.
    pub fn push_level(&mut self) {
        self.trail.levels.push(self.trail.saved.len());
    }

    /// Undo the most recent decision level: restore saved domains.
    pub fn pop_level(&mut self) {
        let trail = &mut self.trail;
        let Some(level_start) = trail.levels.pop() else {
            return;
        };
        for saved in trail.saved.drain(level_start..).rev() {
            let domain = &mut self.domains[saved.slot_id];
            domain.values.restore(&mut trail.blocks, saved.candidates);
            domain.letter_masks = saved.letter_masks;
            domain.forget_limits();
        }
    }
}

impl Trail {
    pub(crate) fn is_empty(&self) -> bool {
        self.saved.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_utils::test_dict;
    use crate::word_lists::WordLists;
    fn trim(domain: &mut SlotDomain, count: usize) {
        let mut filter = domain.candidates().clone();
        let ids: Vec<_> = filter.iter_ones().skip(count).collect();
        for i in ids {
            filter.blocks_mut()[i / 64] &= !(1 << (i % 64));
        }
        domain.intersect(&filter);
    }
    use orca_core::grid::Grid;

    #[test]
    fn test_push_pop_roundtrip() {
        let grid = Grid::parse("3 3\n...\n...\n...\n").unwrap();
        let dict = test_dict();
        let domains = WordLists::new(&grid, &dict).domains();
        let mut state = SolverState::new(domains);

        let original_count = state.domains[0].count();
        assert!(original_count > 0);

        // Push level, modify domain, pop level — should restore
        state.push_level();
        state.save_domain(0);
        trim(&mut state.domains[0], 1);
        state.pop_level();

        assert_eq!(state.domains[0].count(), original_count);
    }

    #[test]
    fn test_save_domain_dedup() {
        let grid = Grid::parse("3 3\n...\n...\n...\n").unwrap();
        let dict = test_dict();
        let domains = WordLists::new(&grid, &dict).domains();
        let mut state = SolverState::new(domains);

        let original_count = state.domains[0].count();

        state.push_level();
        state.save_domain(0);
        // Modify domain
        trim(&mut state.domains[0], 5);
        // Save again — should NOT overwrite the first save
        state.save_domain(0);
        // Modify again
        trim(&mut state.domains[0], 1);

        state.pop_level();
        // Should restore to original, not to 5
        assert_eq!(state.domains[0].count(), original_count);
    }

    #[test]
    fn test_nested_levels() {
        let grid = Grid::parse("3 3\n...\n...\n...\n").unwrap();
        let dict = test_dict();
        let domains = WordLists::new(&grid, &dict).domains();
        let mut state = SolverState::new(domains);

        let count_0 = state.domains[0].count();
        let count_1 = state.domains[1].count();

        // Level 1: modify slot 0
        state.push_level();
        state.save_domain(0);
        trim(&mut state.domains[0], 5);

        // Level 2: modify slot 1
        state.push_level();
        state.save_domain(1);
        trim(&mut state.domains[1], 3);

        // Pop level 2: slot 1 restored, slot 0 still modified
        state.pop_level();
        assert_eq!(state.domains[0].count(), 5);
        assert_eq!(state.domains[1].count(), count_1);

        // Pop level 1: slot 0 restored
        state.pop_level();
        assert_eq!(state.domains[0].count(), count_0);
    }

    #[test]
    fn limits_wait_then_apply_together() {
        let dict = test_dict();
        let list = dict.word_list(3).unwrap();
        let mut state = SolverState::new(vec![SlotDomain::new(list.all.clone())]);
        let cell = |pos| SlotPos { slot_id: 0, pos };
        let (c, t) = (1 << 2, 1 << 19);
        state.push_level();
        state.limit_letters(list, cell(0), c);
        state.limit_letters(list, cell(2), t);
        let domain = &mut state.domains[0];
        assert!(domain.expected_count < list.words.len() as f32);
        // C?T: CAT and COT.
        assert_eq!(domain.apply_limits(list), list.words.len() as u32 - 2);
        assert_eq!((domain.count(), domain.expected_count), (2, 2.0));
        assert_eq!(state.dequeue(), Some(0));

        // Already limited to these letters, so there is nothing to do.
        state.limit_letters(list, cell(0), c | t);
        assert_eq!(state.dequeue(), None);

        // Backtracking also undoes limits that were never applied.
        state.push_level();
        state.limit_letters(list, cell(1), 1);
        state.pop_level();
        assert_eq!(state.domains[0].count(), 2);
        state.pop_level();
        assert_eq!(state.domains[0].candidates(), &list.all);
        assert_eq!(state.domains[0].letter_masks, [ALL_LETTERS; MAX_SLOT_LEN]);
    }
    #[test]
    fn nested_sibling_wipeout_restores_candidate_iteration() {
        let root = BitSet::new_all_set(4097);
        let mut state = SolverState::new(vec![SlotDomain::new(root.clone())]);
        for stride in [2, 64, 1000, 4098] {
            state.push_level();
            state.save_domain(0);
            let mut filter = BitSet::new(4097);
            for i in (0..4097).step_by(stride) {
                filter.set(i);
            }
            state.domains[0].intersect(&filter);
            let parent = state.domains[0].candidates().clone();
            state.push_level();
            state.save_domain(0);
            state.domains[0].intersect(&BitSet::new(4097));
            assert_eq!(state.clone().domains[0].iter_candidates().count(), 0);
            state.pop_level();
            assert_eq!(
                state.domains[0].iter_candidates().collect::<Vec<_>>(),
                parent.iter_ones().collect::<Vec<_>>()
            );
            state.save_domain(0);
            state.pop_level();
            assert_eq!(state.domains[0].candidates(), &root);
            assert_eq!(state.domains[0].iter_candidates().count(), 4097);
            assert_eq!(state.domains[0].count(), 4097);
        }
    }
}
