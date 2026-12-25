//! AC-3 constraint propagation with priority queue (smallest domain first).
//! Find which letters a slot still supports, then limit its crossings to them. The
//! crossing slots drop words when their own turn comes.

use crate::constraint::{ConstraintGraph, Link};
use orca_core::bitset::{bits, letters, ALL_LETTERS};
use orca_core::dict::WordList;
use orca_core::grid::{Grid, SlotPos};

use crate::state::{SlotDomain, SolverState, MAX_SLOT_LEN};
use crate::word_lists::WordLists;

/// Propagate arc consistency (AC-3) from the queued slots.
///
/// When a slot's domain shrinks, each of its crossings may allow fewer letters. Find
/// which are still possible, then keep only the neighbor's words that fit them, until
/// nothing changes. Processes the smallest domains first to detect wipeouts early.
/// The order affects only speed: the final domains are the same.
///
/// Returns true if all domains are consistent, false if a domain was wiped out.
pub(crate) fn propagate(
    state: &mut SolverState,
    graph: &ConstraintGraph,
    lists: &WordLists,
) -> bool {
    state
        .prop_witnesses
        .resize_with(graph.num_links(), Default::default);

    while let Some(slot_id) = state.dequeue() {
        let list = lists.get(slot_id);
        if state.domains[slot_id].apply_limits(list) > 0 {
            state.stats.propagations += 1;
        }
        if state.domains[slot_id].is_empty() {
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

/// Resolve supports using restored negative bounds and revalidated positive hints.
#[inline]
fn discover_crossing_letters(
    state: &mut SolverState,
    graph: &ConstraintGraph,
    list: &WordList,
    slot_id: usize,
) -> [u32; MAX_SLOT_LEN] {
    let mut possible_at_pos = state.domains[slot_id].letter_masks;
    if !state.domains[slot_id].values().few_words() {
        for &Link { id, pos, .. } in &graph.links[slot_id] {
            possible_at_pos[pos] = state.prop_witnesses[id].letters(
                state.domains[slot_id].values(),
                list,
                pos,
                possible_at_pos[pos],
            );
        }
    } else {
        let positions = graph.links[slot_id].iter().map(|link| 1u32 << link.pos);
        let positions_needed = positions.fold(0, |all, pos| all | pos);
        batch_compute_possible_letters(
            &state.domains[slot_id],
            list,
            positions_needed,
            &mut possible_at_pos,
        );
    }

    // Refinement alone does not need a new snapshot: if candidates have
    // changed at this decision level, their pre-change domain (including
    // masks) is already saved. Otherwise this refinement is also valid
    // for the unchanged parent domain. Restoring an older, broader mask
    // is safe. Candidate mutations MUST still save the domain first.
    state.domains[slot_id].letter_masks = possible_at_pos;

    possible_at_pos
}

/// Discover letters at all requested crossing positions in one pass over words.
/// Used when a domain has few words.
/// Requested positions are overwritten; other positions retain their bounds.
#[inline]
fn batch_compute_possible_letters(
    domain: &SlotDomain,
    list: &WordList,
    positions_needed: u32,
    out: &mut [u32; MAX_SLOT_LEN],
) {
    // Initialize needed positions to 0 for OR accumulation
    for pos in bits(positions_needed.into()) {
        out[pos] = 0;
    }

    // Single pass: iterate domain once, update all positions per word
    let word_len = list.word_len();
    let word_bytes = &list.word_bytes;
    let mut unsaturated = positions_needed;
    for word_id in domain.iter_candidates() {
        let base = word_id * word_len;
        for pos in bits(unsaturated.into()) {
            out[pos] |= 1u32 << word_bytes[base + pos];
            if out[pos] == ALL_LETTERS {
                unsaturated &= !(1u32 << pos);
            }
        }
        if unsaturated == 0 {
            break;
        }
    }
}

/// How many candidates have each of the letters `among` at a position. Counts of other
/// letters are unspecified.
#[inline]
pub(crate) fn letter_counts_at(
    domain: &SlotDomain,
    list: &WordList,
    pos: usize,
    among: u32,
) -> [u32; 26] {
    let mut counts = [0u32; 26];
    if domain.values().few_words() {
        let word_len = list.word_len();
        let word_bytes = &list.word_bytes;
        // `for_each` walks block by block, without the flattened iterator's
        // per-item bookkeeping.
        domain.iter_candidates().for_each(|word_id| {
            counts[word_bytes[word_id * word_len + pos] as usize] += 1;
        });
    } else {
        for letter in letters(among) {
            counts[letter] = domain.values().count_in(&list.letter_bits[pos][letter]);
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

/// Initial propagation: apply pre-filled letter constraints to all slots.
/// Returns false if any slot has no valid candidates after filtering.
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
        // Propagate from every constrained slot, not just those with a pattern: a
        // domain that is narrow from the start (e.g. a length with a single word)
        // constrains its crossings just as much, and nothing else would enqueue it.
        state.enqueue(slot_id);
        for (pos, &allowed) in slot.pattern.iter().enumerate() {
            if let Some(allowed) = allowed {
                state.limit_letters(lists.get(slot_id), SlotPos { slot_id, pos }, allowed);
            }
        }
    }
    propagate(state, graph, lists)
}

/// Enforce cell-level symmetry: letter(cell_a) ≤ letter(cell_b).
///
/// Fixpoint loop: prune letters from A that exceed max(possible_B),
/// prune letters from B below min(possible_A), then propagate and repeat.
///
/// Returns whether the cells are now tied, both limited to the same single letter,
/// or `None` if some slot has no words left.
pub(crate) fn enforce_cell_symmetry(
    state: &mut SolverState,
    graph: &ConstraintGraph,
    lists: &WordLists,
    cell_a: SlotPos,
    cell_b: SlotPos,
) -> Option<bool> {
    loop {
        let list_a = lists.get(cell_a.slot_id);
        let list_b = lists.get(cell_b.slot_id);

        let possible_a = letters_at(&state.domains[cell_a.slot_id], list_a, cell_a.pos);
        let possible_b = letters_at(&state.domains[cell_b.slot_id], list_b, cell_b.pos);

        if possible_a == 0 || possible_b == 0 {
            return None;
        }

        // max_b = index of highest viable letter in possible_b (0=A, 25=Z)
        let max_b = 31 - possible_b.leading_zeros();
        // min_a = index of lowest viable letter in possible_a (0=A, 25=Z)
        let min_a = possible_a.trailing_zeros();

        // allowed_a: letters ≤ max_b
        let allowed_a = possible_a & ((1u32 << (max_b + 1)) - 1);
        // allowed_b: letters ≥ min_a
        let allowed_b = possible_b & !((1u32 << min_a) - 1);

        if allowed_a == possible_a && allowed_b == possible_b {
            return Some(possible_a == possible_b && possible_a.is_power_of_two());
        }

        state.limit_letters(list_a, cell_a, allowed_a);
        state.limit_letters(list_b, cell_b, allowed_b);
        if !propagate(state, graph, lists) {
            return None;
        }
        // Loop back to re-check: propagation may have further restricted domains
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::constraint::ConstraintGraph;
    use orca_core::grid::Grid;

    use crate::test_utils::{init_state, open_square_dict, test_dict};

    #[test]
    fn test_initial_propagate_no_prefilled() {
        let grid = Grid::parse("1 3\n...\n").unwrap();
        let dict = test_dict();
        let graph = ConstraintGraph::from_grid(&grid);
        let lists = WordLists::new(&grid, &dict);
        let mut state = init_state(&grid, &dict);

        let result = initial_propagate(&mut state, &graph, &lists, &grid);
        assert!(result);
    }

    #[test]
    fn test_initial_propagate_with_prefilled() {
        let grid = Grid::parse("1 3\nC..\n").unwrap();
        let dict = test_dict();
        let graph = ConstraintGraph::from_grid(&grid);
        let lists = WordLists::new(&grid, &dict);
        let mut state = init_state(&grid, &dict);

        let result = initial_propagate(&mut state, &graph, &lists, &grid);
        assert!(result);
        // Only words starting with C should remain: CAR, CAT, COT
        assert_eq!(state.domains[0].count(), 3);
    }

    #[test]
    fn test_propagate_assignment() {
        let grid = Grid::parse("1 3\n...\n").unwrap();
        let dict = test_dict();
        let graph = ConstraintGraph::from_grid(&grid);
        let lists = WordLists::new(&grid, &dict);
        let mut state = init_state(&grid, &dict);

        let slot0_list = dict.word_list(3).unwrap();
        let cat_id = slot0_list.words.iter().position(|w| w == "CAT").unwrap();

        state.push_level();
        state.save_domain(0);
        // Restrict domain to just the one word
        let mut single = orca_core::bitset::BitSet::new(slot0_list.words.len());
        single.set(cat_id);
        state.domains[0].intersect(&single);
        state.enqueue(0);
        let result = propagate(&mut state, &graph, &lists);
        assert!(result);
        assert_eq!(state.domains[0].count(), 1);
    }

    #[test]
    fn test_propagate_wipeout() {
        // Prefilling Z at position 0 should wipe out — no words start with Z in test_dict
        let grid = Grid::parse("1 3\nZ..\n").unwrap();
        let dict = test_dict();
        let graph = ConstraintGraph::from_grid(&grid);
        let lists = WordLists::new(&grid, &dict);
        let mut state = init_state(&grid, &dict);

        let result = initial_propagate(&mut state, &graph, &lists, &grid);
        assert!(!result, "Should detect wipeout: no words start with Z");
    }

    #[test]
    fn test_propagate_from_multiple_slots() {
        // Test several changed slots at once.
        // Use a 1x3 grid (single slot), restrict domain, then propagate from it.
        let grid = Grid::parse("1 3\n...\n").unwrap();
        let dict = test_dict();
        let graph = ConstraintGraph::from_grid(&grid);
        let lists = WordLists::new(&grid, &dict);
        let mut state = init_state(&grid, &dict);

        let list = dict.word_list(3).unwrap();
        // Restrict to just CAT
        let cat_id = list.words.iter().position(|w| w == "CAT").unwrap();
        let mut single = orca_core::bitset::BitSet::new(list.words.len());
        single.set(cat_id);
        state.domains[0].intersect(&single);

        state.enqueue(0);
        let result = propagate(&mut state, &graph, &lists);
        assert!(result);
        assert_eq!(state.domains[0].count(), 1);
    }

    #[test]
    fn test_compute_possible_letters() {
        let dict = test_dict();
        let list = dict.word_list(3).unwrap();
        // Full domain: all 16 words
        let domain = SlotDomain::new(list.all.clone());

        // Position 0: first letters of all words (A, C, D, O, R, T)
        let letters = letters_at(&domain, list, 0);
        assert!(letters & (1 << 0) != 0, "A should be possible at pos 0"); // A (ACE, AGE, ARC, ATE)
        assert!(letters & (1 << 2) != 0, "C should be possible at pos 0"); // C (CAT, CAR, COT)
        assert!(letters & (1 << 3) != 0, "D should be possible at pos 0"); // D (DOG, DOT)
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
        // Sum of all counts at position 0 should equal total words
        let total: u32 = counts.iter().sum();
        assert_eq!(total, 16, "Letter counts at pos 0 should sum to word count");
        // C starts 3 words: CAT, CAR, COT
        assert_eq!(counts[2], 3, "C should start 3 words");
    }

    #[test]
    fn test_enforce_cell_symmetry() {
        let grid = Grid::parse("3 3\n...\n...\n...\n").unwrap();
        let dict = open_square_dict();
        let graph = ConstraintGraph::from_grid(&grid);
        let lists = WordLists::new(&grid, &dict);
        let mut state = init_state(&grid, &dict);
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
}

#[cfg(test)]
mod cached_mask_tests {
    use super::*;
    use orca_core::dict::Dictionary;

    #[test]
    fn prior_masks_match_full_letter_checks_after_shrink_and_reset() {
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
        let dict = Dictionary::parse(&text).unwrap();
        let list = dict.word_list(3).unwrap();
        let mut domain = list.all.clone();
        let mut letters = [ALL_LETTERS; MAX_SLOT_LEN];
        let mut witnesses: [_; 3] = std::array::from_fn(|_| crate::witnesses::Witnesses::default());
        for phase in 0..3 {
            if phase == 1 {
                for word in 0..676 {
                    domain.blocks_mut()[word / 64] &= !(1 << (word % 64));
                }
            } else if phase == 2 {
                domain = list.all.clone();
                letters.fill(ALL_LETTERS); // New propagation call after backtracking.
            }
            let domain = SlotDomain::new(domain.clone());
            assert!(!domain.values().few_words());
            for pos in 0..3 {
                letters[pos] = witnesses[pos].letters(domain.values(), list, pos, letters[pos]);
            }
            for (pos, &mask) in letters.iter().take(3).enumerate() {
                assert_eq!(mask, letters_at(&domain, list, pos));
            }
        }
    }
}

#[cfg(test)]
mod persistent_mask_tests {
    use super::*;
    use orca_core::dict::Dictionary;

    fn dictionary() -> Dictionary {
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
        Dictionary::parse(&text).unwrap()
    }
    fn refresh(state: &mut SolverState, list: &WordList) {
        let d = &mut state.domains[0];
        let mut masks = d.letter_masks;
        assert_eq!(
            d.iter_candidates().collect::<Vec<_>>(),
            d.candidates().iter_ones().collect::<Vec<_>>()
        );
        assert_eq!(d.count(), d.candidates().count_ones());
        batch_compute_possible_letters(d, list, 7, &mut masks);
        for (pos, mask) in masks.iter().take(3).enumerate() {
            assert_eq!(*mask, letters_at(d, list, pos), "a mask omits a letter");
        }
        d.letter_masks = masks;
    }
    #[test]
    fn nested_backtracking_restores_masks_and_candidates_together() {
        let dict = dictionary();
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
        assert_eq!(state.domains[0].candidates(), &b.all);
        refresh(&mut state, b);
        assert_eq!(clone.domains[0].letter_masks[1], 2);
    }
    #[test]
    fn refinement_without_candidate_changes_needs_no_new_snapshot() {
        let dict = dictionary();
        let b = dict.word_list(3).unwrap();
        let mut state = SolverState::new(vec![SlotDomain::new(b.all.clone())]);
        state.push_level();
        refresh(&mut state, b);
        assert!(state.trail.is_empty());
        state.pop_level();
        refresh(&mut state, b);
        // A later candidate change must capture the already-refined parent mask.
        let masks = state.domains[0].letter_masks;
        state.push_level();
        state.save_domain(0);
        state.domains[0].intersect(&b.letter_bits[0][1]);
        refresh(&mut state, b);
        state.pop_level();
        assert_eq!(state.domains[0].letter_masks, masks);
        refresh(&mut state, b);
    }
}

#[cfg(test)]
mod propagation_cache_tests {
    use super::*;
    use crate::test_utils::init_state;
    use orca_core::dict::Dictionary;

    fn assert_matches_words(state: &SolverState, graph: &ConstraintGraph, lists: &WordLists) {
        let sources = graph.links.iter().enumerate();
        let links = sources.flat_map(|(source, links)| links.iter().map(move |l| (source, l)));
        for (source, &Link { pos, neighbor, .. }) in links {
            let list = lists.get(source);
            let domain = &state.domains[source];
            let letters = domain.candidates().iter_ones().fold(0u32, |mask, word| {
                mask | 1 << list.word_bytes[word * list.word_len() + pos]
            });
            assert_eq!(letters & !domain.letter_masks[pos], 0);
            let other = lists.get(neighbor.slot_id);
            for word in state.domains[neighbor.slot_id].candidates().iter_ones() {
                assert_ne!(
                    letters & (1 << other.word_bytes[word * other.word_len() + neighbor.pos]),
                    0
                );
            }
        }
    }

    /// The masks are the whole state: a domain holds exactly the words that fit them.
    #[test]
    fn domains_hold_exactly_the_words_that_fit_their_masks() {
        let dict = crate::test_utils::open_square_dict();
        let grid = Grid::parse("3 3\n...\n...\n...\n").unwrap();
        let graph = ConstraintGraph::from_grid(&grid);
        let lists = WordLists::new(&grid, &dict);
        let mut state = init_state(&grid, &dict);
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
                            let letters = &list.word_bytes[word * 3..][..3];
                            let mut pairs = letters.iter().zip(&domain.letter_masks);
                            pairs.all(|(&l, mask)| mask >> l & 1 != 0)
                        };
                        let fitting = (0..list.words.len()).filter(fits);
                        assert!(domain.iter_candidates().eq(fitting));
                    }
                    assert_matches_words(&state, &graph, &lists);
                }
                state.pop_level();
                for (domain, root) in state.domains.iter().zip(&root) {
                    assert_eq!(domain.candidates(), root.candidates());
                }
                assert_eq!(state.dequeue(), None);
            }
        }
        assert!(outcomes.iter().all(|&n| n > 0), "{outcomes:?}");
    }

    #[test]
    fn propagation_crosses_cutoff_and_restores_sibling_supports() {
        let text: String = (0..729)
            .map(|i| {
                format!(
                    "{}{}{};1\n",
                    (b'A' + (i / 81) as u8) as char,
                    (b'A' + (i / 9 % 9) as u8) as char,
                    (b'A' + (i % 9) as u8) as char
                )
            })
            .collect();
        let dict = Dictionary::parse(&text).unwrap();
        let grid = Grid::parse("3 3\n...\n...\n...\n").unwrap();
        let graph = ConstraintGraph::from_grid(&grid);
        let lists = WordLists::new(&grid, &dict);
        let mut state = init_state(&grid, &dict);
        assert!(initial_propagate(&mut state, &graph, &lists, &grid));
        let root = state.domains.clone();
        let list = dict.word_list(3).unwrap();
        let cutoff = list.all.blocks().len();
        for count in [600, cutoff + 1, cutoff, 1, cutoff, cutoff + 1, 600] {
            state.push_level();
            state.save_domain(0);
            let mut subset = list.all.clone();
            for word in count..729 {
                subset.blocks_mut()[word / 64] &= !(1 << (word % 64));
            }
            state.domains[0].intersect(&subset);
            state.enqueue(0);
            assert!(propagate(&mut state, &graph, &lists));
            assert_matches_words(&state, &graph, &lists);
            // Clear all discovery caches in a clone and ensure the exact same fixpoint.
            let mut fresh = state.clone();
            fresh.prop_witnesses.clear();
            for domain in &mut fresh.domains {
                domain.letter_masks.fill(ALL_LETTERS);
            }
            (0..grid.slots.len()).for_each(|slot_id| fresh.enqueue(slot_id));
            assert!(propagate(&mut fresh, &graph, &lists));
            for (a, b) in state.domains.iter().zip(&fresh.domains) {
                assert_eq!(a.candidates(), b.candidates());
            }
            // Failure must not leave negative knowledge behind after backtracking.
            state.push_level();
            state.save_domain(0);
            state.domains[0].intersect(&orca_core::bitset::BitSet::new(729));
            state.enqueue(0);
            assert!(!propagate(&mut state, &graph, &lists));
            state.pop_level();
            assert_matches_words(&state, &graph, &lists);
            state.pop_level();
            for (a, b) in state.domains.iter().zip(&root) {
                assert_eq!(a.candidates(), b.candidates());
                assert_eq!(a.letter_masks, b.letter_masks);
            }
            (0..grid.slots.len()).for_each(|slot_id| state.enqueue(slot_id));
            assert!(propagate(&mut state, &graph, &lists));
            assert_matches_words(&state, &graph, &lists);
        }
    }
}
