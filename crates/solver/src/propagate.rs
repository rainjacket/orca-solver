//! Constraint propagation: when a slot loses words, limit the slots that cross it to the
//! letters it still has.

use crate::constraint::{ConstraintGraph, Link};
use orca_core::bitset::{letters, ALL_LETTERS};
use orca_core::dict::WordList;
use orca_core::grid::{Grid, SlotPos};

use crate::state::{SlotDomain, SolverState, MAX_SLOT_LEN};
use crate::word_lists::WordLists;

/// Find a slot's letters by reading its words if it has at most this many. Unlike
/// `few_words`, this ignores the size of the word list, because searching the bitsets for
/// a letter usually stops early.
const MAX_WORDS_TO_READ: u32 = 800;

/// Propagate from the queued slots until nothing changes (AC-3). Returns false if some
/// slot has no words left.
///
/// For each slot, drop the words ruled out by its waiting limits, find the letters it
/// still has at each crossing, and limit the crossing slots to them. Those drop words
/// when their own turn comes.
///
/// Slots expected to have the fewest words go first, to find contradictions early. The
/// order affects only speed, not the result.
pub(crate) fn propagate(
    state: &mut SolverState,
    graph: &ConstraintGraph,
    lists: &WordLists,
) -> bool {
    state
        .prop_witnesses
        .resize_with(graph.num_links, Default::default);

    while let Some(slot_id) = state.dequeue() {
        let list = lists.get(slot_id);
        if state.domains[slot_id].apply_limits(list) > 0 {
            state.stats.propagations += 1;
        }
        if state.domains[slot_id].count() == 0 {
            state.stats.wipeouts += 1;
            state.clear_queue();
            return false;
        }
        let possible_at_pos = discover_crossing_letters(state, graph, list, slot_id);
        for &Link { pos, neighbor, .. } in &graph.links[slot_id] {
            let neighbor_list = lists.get(neighbor.slot_id);
            state.limit_letters(neighbor_list, neighbor, possible_at_pos[pos]);
        }
    }
    true
}

/// Find the letters a slot's candidates have at each crossing, and narrow its masks to
/// them. Returns the masks.
#[inline]
fn discover_crossing_letters(
    state: &mut SolverState,
    graph: &ConstraintGraph,
    list: &WordList,
    slot_id: usize,
) -> [u32; MAX_SLOT_LEN] {
    let domain = &mut state.domains[slot_id];
    let mut masks = domain.letter_masks;
    let candidates = domain.candidates();
    if candidates.count() <= MAX_WORDS_TO_READ {
        let len = list.word_len();
        masks[..len].copy_from_slice(&list.letters_used(candidates)[..len]);
    } else {
        for &Link { id, pos, .. } in &graph.links[slot_id] {
            // If only one letter is allowed, every candidate has it.
            if !masks[pos].is_power_of_two() {
                masks[pos] = state.prop_witnesses[id].letters(candidates, list, pos, masks[pos]);
            }
        }
    }

    // This doesn't require saving the domain. If its candidates have changed at this
    // decision level, it was saved before that, masks included. If not, the narrower masks
    // are also right for the level above.
    domain.letter_masks = masks;
    masks
}

/// How many candidates have each of the letters in `among` at a position. The counts of
/// other letters are unspecified.
#[inline]
pub(crate) fn letter_counts_at(
    domain: &SlotDomain,
    list: &WordList,
    pos: usize,
    among: u32,
) -> [u32; 26] {
    let mut counts = [0u32; 26];
    let candidates = domain.candidates();
    if candidates.few_words() {
        let count = |id| counts[list.letters(id)[pos] as usize] += 1;
        candidates.iter().for_each(count);
    } else {
        for letter in letters(among) {
            counts[letter] = candidates.count_in(&list.letter_bits[pos][letter]);
        }
    }
    counts
}

/// The letters that candidates have at a position, as a mask.
#[inline]
pub(crate) fn letters_at(domain: &SlotDomain, list: &WordList, pos: usize) -> u32 {
    let allowed = domain.letter_masks[pos];
    let counts = letter_counts_at(domain, list, pos, allowed);
    let present = letters(allowed).filter(|&letter| counts[letter] > 0);
    present.fold(0, |mask, letter| mask | 1 << letter)
}

/// Limit every slot to the letters given in the grid, and propagate. Returns false if some
/// slot has no words left.
pub(crate) fn initial_propagate(
    state: &mut SolverState,
    graph: &ConstraintGraph,
    lists: &WordLists,
    grid: &Grid,
) -> bool {
    for (slot_id, slot) in grid.slots.iter().enumerate() {
        if !slot.constrained {
            continue;
        }
        // Slots without given letters matter too. If few words have a slot's length, that
        // alone can limit the slots that cross it.
        state.enqueue(slot_id);
        for (pos, &allowed) in slot.pattern.iter().enumerate() {
            if let Some(allowed) = allowed {
                state.limit_letters(lists.get(slot_id), SlotPos { slot_id, pos }, allowed);
            }
        }
    }
    propagate(state, graph, lists)
}

/// Enforce letter(cell_a) ≤ letter(cell_b), and propagate. Must follow a successful
/// propagation, so that both cells have letters left.
///
/// Returns whether the cells are tied, both limited to the same single letter, or `None`
/// if some slot has no words left.
pub(crate) fn enforce_cell_symmetry(
    state: &mut SolverState,
    graph: &ConstraintGraph,
    lists: &WordLists,
    cell_a: SlotPos,
    cell_b: SlotPos,
) -> Option<bool> {
    let list_a = lists.get(cell_a.slot_id);
    let list_b = lists.get(cell_b.slot_id);
    loop {
        let a = letters_at(&state.domains[cell_a.slot_id], list_a, cell_a.pos);
        let b = letters_at(&state.domains[cell_b.slot_id], list_b, cell_b.pos);
        let up_to_last_b = ALL_LETTERS >> (b.leading_zeros() - ALL_LETTERS.leading_zeros());
        let from_first_a = ALL_LETTERS << a.trailing_zeros() & ALL_LETTERS;
        if a & !up_to_last_b == 0 && b & !from_first_a == 0 {
            return Some(a == b && a.is_power_of_two());
        }
        state.limit_letters(list_a, cell_a, up_to_last_b);
        state.limit_letters(list_b, cell_b, from_first_a);
        if !propagate(state, graph, lists) {
            return None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_utils::{open_square_dict, set_up, test_dict, words_in_order};
    use crate::witnesses::Witnesses;
    use orca_core::bitset::BitSet;

    #[test]
    fn prefilled_letters_filter_words() {
        let dict = test_dict();
        // Words starting with C: CAR, CAT, COT. None start with Z.
        for (text, expected) in [("...", Some(16)), ("C..", Some(3)), ("Z..", None)] {
            let grid = Grid::parse(&format!("1 3\n{text}\n")).unwrap();
            let (graph, lists, mut state) = set_up(&grid, &dict);
            let consistent = initial_propagate(&mut state, &graph, &lists, &grid);
            assert_eq!(consistent.then(|| state.domains[0].count()), expected);
        }
    }

    #[test]
    fn test_compute_possible_letters() {
        let dict = test_dict();
        let list = dict.word_list(3).unwrap();
        let domain = SlotDomain::new(list.all.clone());

        // The words start with A, C, D, O, R or T.
        let letters = letters_at(&domain, list, 0);
        assert!(letters & (1 << 0) != 0, "A should be possible at pos 0");
        assert!(letters & (1 << 2) != 0, "C should be possible at pos 0");
        assert!(letters & (1 << 3) != 0, "D should be possible at pos 0");
        assert!(
            letters & (1 << 25) == 0,
            "Z should not be possible at pos 0"
        );
    }

    #[test]
    fn test_compute_letter_counts() {
        let dict = test_dict();
        let list = dict.word_list(3).unwrap();
        let domain = SlotDomain::new(list.all.clone());

        let counts = letter_counts_at(&domain, list, 0, ALL_LETTERS);
        let total: u32 = counts.iter().sum();
        assert_eq!(total, 16, "Letter counts at pos 0 should sum to word count");
        assert_eq!(counts[2], 3, "C should start 3 words");
    }

    #[test]
    fn letter_counts_match_the_words_on_both_sides_of_the_cutoff() {
        let dict = words_in_order(26, 4097);
        let list = dict.word_list(3).unwrap();
        let cutoff = list.all.blocks().len();
        for count in [1, cutoff, cutoff + 1, 4097] {
            // Spread out, so that every position has several letters.
            let words: Vec<_> = (0..count).map(|i| i * 4097 / count).collect();
            let mut bits = BitSet::new(4097);
            words.iter().for_each(|&word| bits.set(word));
            let domain = SlotDomain::new(bits);
            assert_eq!(domain.candidates().few_words(), count <= cutoff);
            for pos in 0..3 {
                let mut expected = [0; 26];
                for &word in &words {
                    expected[list.letters(word)[pos] as usize] += 1;
                }
                let counts = letter_counts_at(&domain, list, pos, ALL_LETTERS);
                assert_eq!(counts, expected);
            }
        }
    }

    #[test]
    fn test_enforce_cell_symmetry() {
        let grid = Grid::parse("3 3\n...\n...\n...\n").unwrap();
        let dict = open_square_dict();
        let (graph, lists, mut state) = set_up(&grid, &dict);
        assert!(initial_propagate(&mut state, &graph, &lists, &grid));

        let cell_a = SlotPos { slot_id: 0, pos: 0 };
        let cell_b = SlotPos { slot_id: 0, pos: 2 };
        let letters = |state: &SolverState, cell: SlotPos| {
            letters_at(&state.domains[0], lists.get(0), cell.pos)
        };
        assert_eq!(letters(&state, cell_a), 0b11111);

        // B can be at most C, so A can't be D or E.
        state.push_level();
        state.limit_letters(lists.get(0), cell_b, 0b00111);
        assert!(propagate(&mut state, &graph, &lists));
        let result = enforce_cell_symmetry(&mut state, &graph, &lists, cell_a, cell_b);
        assert_eq!(result, Some(false));
        assert_eq!(letters(&state, cell_a), 0b00111);

        // B can only be A, so A must be too.
        state.limit_letters(lists.get(0), cell_b, 0b00001);
        assert!(propagate(&mut state, &graph, &lists));
        let result = enforce_cell_symmetry(&mut state, &graph, &lists, cell_a, cell_b);
        assert_eq!(result, Some(true));
        assert_eq!(letters(&state, cell_a), 0b00001);
    }

    #[test]
    fn witnesses_match_full_letter_checks_after_shrinking_and_resetting() {
        let dict = words_in_order(26, 4097);
        let list = dict.word_list(3).unwrap();
        let mut without_a = list.all.clone();
        for word in 0..676 {
            without_a.blocks_mut()[word / 64] &= !(1 << (word % 64));
        }
        let mut witnesses: [_; 3] = std::array::from_fn(|_| Witnesses::default());
        let mut masks = [ALL_LETTERS; 3];
        for words in [&list.all, &without_a, &list.all] {
            if words == &list.all {
                masks.fill(ALL_LETTERS); // As after backtracking.
            }
            let domain = SlotDomain::new(words.clone());
            for pos in 0..3 {
                masks[pos] = witnesses[pos].letters(domain.candidates(), list, pos, masks[pos]);
                assert_eq!(masks[pos], letters_at(&domain, list, pos));
            }
        }
    }

    /// Narrow the masks to the letters the candidates have, checking that none was missing.
    fn refresh(state: &mut SolverState, list: &WordList) {
        let d = &mut state.domains[0];
        let used = list.letters_used(d.candidates());
        for (pos, &mask) in used.iter().take(3).enumerate() {
            assert_eq!(mask, letters_at(d, list, pos), "a mask omits a letter");
        }
        d.letter_masks[..3].copy_from_slice(&used[..3]);
    }

    #[test]
    fn nested_backtracking_restores_masks_and_candidates_together() {
        let dict = words_in_order(26, 4097);
        let b = dict.word_list(3).unwrap();
        let mut state = SolverState::new(vec![SlotDomain::new(b.all.clone())]);
        refresh(&mut state, b);
        let root_masks = state.domains[0].letter_masks;
        state.push_level();
        state.save_domain(0);
        state.domains[0].intersect(&b.letter_bits[0][0]);
        refresh(&mut state, b);
        let parent_masks = state.domains[0].letter_masks;
        assert_eq!(parent_masks[0], 1);
        state.push_level();
        state.save_domain(0);
        state.domains[0].intersect(&b.letter_bits[1][1]);
        refresh(&mut state, b);
        assert_eq!(state.domains[0].letter_masks[1], 2);
        let clone = state.clone();
        state.pop_level();
        assert_eq!(state.domains[0].letter_masks, parent_masks);
        refresh(&mut state, b);
        state.pop_level();
        assert_eq!(state.domains[0].letter_masks, root_masks);
        assert_eq!(state.domains[0].candidates().bits(), &b.all);
        refresh(&mut state, b);
        assert_eq!(clone.domains[0].letter_masks[1], 2);
    }

    #[test]
    fn refinement_without_candidate_changes_needs_no_new_snapshot() {
        let dict = words_in_order(26, 4097);
        let b = dict.word_list(3).unwrap();
        let mut state = SolverState::new(vec![SlotDomain::new(b.all.clone())]);
        state.push_level();
        refresh(&mut state, b);
        assert!(state.trail.is_empty());
        state.pop_level();
        refresh(&mut state, b);
        // Saving before a later change must include the narrowed masks.
        let masks = state.domains[0].letter_masks;
        state.push_level();
        state.save_domain(0);
        state.domains[0].intersect(&b.letter_bits[0][1]);
        refresh(&mut state, b);
        state.pop_level();
        assert_eq!(state.domains[0].letter_masks, masks);
        refresh(&mut state, b);
    }

    /// Every mask allows the letters its slot has, and every word fits its crossings.
    fn assert_matches_words(state: &SolverState, graph: &ConstraintGraph, lists: &WordLists) {
        let sources = graph.links.iter().enumerate();
        let links = sources.flat_map(|(source, links)| links.iter().map(move |l| (source, l)));
        for (source, &Link { pos, neighbor, .. }) in links {
            let list = lists.get(source);
            let domain = &state.domains[source];
            let letters = domain
                .candidates()
                .iter()
                .fold(0u32, |mask, word| mask | 1 << list.letters(word)[pos]);
            assert_eq!(letters & !domain.letter_masks[pos], 0);
            let other = lists.get(neighbor.slot_id);
            for word in state.domains[neighbor.slot_id].candidates().iter() {
                assert_ne!(letters & (1 << other.letters(word)[neighbor.pos]), 0);
            }
        }
    }

    #[test]
    fn domains_hold_exactly_the_words_that_fit_their_masks() {
        let dict = open_square_dict();
        let grid = Grid::parse("3 3\n...\n...\n...\n").unwrap();
        let (graph, lists, mut state) = set_up(&grid, &dict);
        assert!(initial_propagate(&mut state, &graph, &lists, &grid));
        let root = state.domains.clone();
        let mut outcomes = [0; 2];
        for slot_id in 0..grid.slots.len() {
            for (pos, letter) in (0..3).flat_map(|pos| (0..26).map(move |l| (pos, l))) {
                state.push_level();
                let cell = SlotPos { slot_id, pos };
                state.limit_letters(lists.get(slot_id), cell, 1 << letter);
                let consistent = propagate(&mut state, &graph, &lists);
                outcomes[consistent as usize] += 1;
                if consistent {
                    for (id, domain) in state.domains.iter().enumerate() {
                        let list = lists.get(id);
                        let fits = |word: &usize| {
                            let mut pairs = list.letters(*word).iter().zip(&domain.letter_masks);
                            pairs.all(|(&l, mask)| mask >> l & 1 != 0)
                        };
                        let fitting = (0..list.words.len()).filter(fits);
                        assert!(domain.candidates().iter().eq(fitting));
                    }
                    assert_matches_words(&state, &graph, &lists);
                }
                state.pop_level();
                for (domain, root) in state.domains.iter().zip(&root) {
                    assert_eq!(domain.candidates().bits(), root.candidates().bits());
                }
                assert_eq!(state.dequeue(), None);
            }
        }
        assert!(outcomes.iter().all(|&n| n > 0), "{outcomes:?}");
    }

    #[test]
    fn propagation_crosses_cutoff_and_restores_sibling_supports() {
        let dict = words_in_order(11, 1331);
        let grid = Grid::parse("3 3\n...\n...\n...\n").unwrap();
        let (graph, lists, mut state) = set_up(&grid, &dict);
        assert!(initial_propagate(&mut state, &graph, &lists, &grid));
        let root = state.domains.clone();
        let list = dict.word_list(3).unwrap();
        let cutoff = MAX_WORDS_TO_READ as usize;
        for count in [1200, cutoff + 1, cutoff, 1, cutoff, cutoff + 1, 1200] {
            state.push_level();
            state.save_domain(0);
            let mut subset = list.all.clone();
            for word in count..1331 {
                subset.blocks_mut()[word / 64] &= !(1 << (word % 64));
            }
            state.domains[0].intersect(&subset);
            state.enqueue(0);
            assert!(propagate(&mut state, &graph, &lists));
            assert_matches_words(&state, &graph, &lists);
            // Starting over without masks or witnesses must give the same result.
            let mut fresh = state.clone();
            fresh.prop_witnesses.clear();
            for domain in &mut fresh.domains {
                domain.letter_masks.fill(ALL_LETTERS);
            }
            (0..grid.slots.len()).for_each(|slot_id| fresh.enqueue(slot_id));
            assert!(propagate(&mut fresh, &graph, &lists));
            for (a, b) in state.domains.iter().zip(&fresh.domains) {
                assert_eq!(a.candidates().bits(), b.candidates().bits());
            }
            // A contradiction must leave nothing behind after backtracking.
            state.push_level();
            state.save_domain(0);
            state.domains[0].intersect(&BitSet::new(1331));
            state.enqueue(0);
            assert!(!propagate(&mut state, &graph, &lists));
            state.pop_level();
            assert_matches_words(&state, &graph, &lists);
            state.pop_level();
            for (a, b) in state.domains.iter().zip(&root) {
                assert_eq!(a.candidates().bits(), b.candidates().bits());
                assert_eq!(a.letter_masks, b.letter_masks);
            }
            (0..grid.slots.len()).for_each(|slot_id| state.enqueue(slot_id));
            assert!(propagate(&mut state, &graph, &lists));
            assert_matches_words(&state, &graph, &lists);
        }
    }
}
