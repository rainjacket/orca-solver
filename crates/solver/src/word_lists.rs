//! The word list each slot's candidates are drawn from.
//!
//! Search starts with every slot sharing the dictionary's list for its length.
//! A seeded grid leaves many slots with a small fraction of that list, yet every
//! filter still walks the full width. `compact` gives such slots their own list
//! holding only the surviving words. Candidates never grow back past the point
//! where it is called, so the search visits the same nodes either way.

use std::borrow::Cow;

use orca_core::dict::{Dictionary, LengthBucket};
use orca_core::grid::Grid;

use crate::state::SolverState;

/// Compact a slot once at most 1/3 of its list survives. On partitions of an empty
/// 15x15 grid, 2 to 4 are equally fast (about 30% faster than never compacting);
/// lower values cost memory and setup time, higher ones leave speed unused.
const MIN_SHRINK: usize = 3;

pub(crate) struct WordLists<'d>(Vec<Option<Cow<'d, LengthBucket>>>);

impl<'d> WordLists<'d> {
    /// Every slot uses the dictionary's list for its length.
    pub(crate) fn new(grid: &Grid, dict: &'d Dictionary) -> Self {
        let list = |len| dict.bucket(len).map(Cow::Borrowed);
        WordLists(grid.slots.iter().map(|slot| list(slot.len)).collect())
    }

    /// The list for a slot, or `None` if no word has its length.
    #[inline]
    pub(crate) fn get(&self, slot_id: usize) -> Option<&LengthBucket> {
        self.0[slot_id].as_deref()
    }

    /// Give each slot that has lost most of its list a list of its own.
    ///
    /// This changes word ids, so it must run before the search saves any domain.
    pub(crate) fn compact(&mut self, state: &mut SolverState) {
        debug_assert!(state.trail.is_empty(), "saved domains use the old ids");
        for (list, domain) in self.0.iter_mut().zip(&mut state.domains) {
            let Some(old) = list else { continue };
            if domain.count() as usize * MIN_SHRINK > old.words.len() {
                continue;
            }
            let new = old.subset(domain.candidates());
            domain.renumber(&new);
            *list = Some(Cow::Owned(new));
        }
        // Cached supporting words are ids in the old lists.
        state.prop_witnesses.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::constraint::ConstraintGraph;
    use crate::propagate::initial_propagate;
    use crate::search::{solve_grid, SearchConfig};
    use crate::test_utils::{init_state, test_dict};

    fn words(lists: &WordLists, state: &SolverState) -> Vec<Vec<String>> {
        let slot_words = |(slot, domain): (usize, &crate::state::SlotDomain)| {
            let list = lists.get(slot).unwrap();
            let ids = domain.iter_candidates();
            ids.map(|id| list.words[id].clone()).collect()
        };
        state.domains.iter().enumerate().map(slot_words).collect()
    }

    #[test]
    fn compacting_keeps_every_candidate() {
        let dict = test_dict();
        let grid = Grid::parse("5 3\nC..\n.#.\n...\n###\n...\n").unwrap();
        let graph = ConstraintGraph::from_grid(&grid);
        let mut lists = WordLists::new(&grid, &dict);
        let mut state = init_state(&grid, &dict);
        assert!(initial_propagate(&mut state, &graph, &lists, &grid));

        let before = words(&lists, &state);
        lists.compact(&mut state);
        assert_eq!(words(&lists, &state), before);

        let mut compacted = 0;
        for (slot, kept) in before.iter().enumerate() {
            let len = lists.get(slot).unwrap().words.len();
            if kept.len() * MIN_SHRINK <= 16 {
                assert_eq!(len, kept.len());
                compacted += 1;
            } else {
                assert_eq!(len, 16);
            }
        }
        assert!(compacted > 0 && compacted < grid.slots.len());
    }

    #[test]
    fn duplicate_words_are_found_across_different_lists() {
        // The first row keeps 3 of 16 words and gets its own list; the last row
        // keeps the shared one. Only the 3 fills that repeat a word are invalid.
        let dict = test_dict();
        let grid = Grid::parse("3 3\nC..\n###\n...\n").unwrap();
        let result = solve_grid(&grid, &dict, &SearchConfig::default(), 0, None);
        assert_eq!(result.solutions.len(), 3 * 16 - 3);
        assert!(result.solutions.iter().all(|s| s.words[0] != s.words[1]));
    }
}
