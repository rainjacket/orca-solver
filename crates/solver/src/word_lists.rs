//! The word list each slot's candidates are drawn from.
//!
//! Search starts with every slot sharing the dictionary's list for its length.
//! A seeded grid leaves many slots with a small fraction of that list, yet every
//! filter still walks the full width. `compact` gives such slots their own list
//! holding only the surviving words. Candidates never grow back past the point
//! where it is called, so the search visits the same nodes either way.

use std::borrow::Cow;

use orca_core::dict::{Dictionary, WordList};
use orca_core::grid::Grid;

use crate::state::{SlotDomain, SolverState};

/// Compact a slot once at most 1/3 of its list survives. On partitions of an empty
/// 15x15 grid, 2 to 4 are equally fast (about 30% faster than never compacting);
/// lower values cost memory and setup time, higher ones leave speed unused.
const MIN_SHRINK: usize = 3;

pub(crate) struct WordLists<'d>(Vec<Cow<'d, WordList>>);

impl<'d> WordLists<'d> {
    /// Every slot uses the dictionary's list for its length, if there is one.
    pub(crate) fn new(grid: &Grid, dict: &'d Dictionary) -> Self {
        let list = |len| match dict.word_list(len) {
            Some(list) => Cow::Borrowed(list),
            None => Cow::Owned(WordList::new(len, Vec::new())),
        };
        WordLists(grid.slots.iter().map(|slot| list(slot.len)).collect())
    }

    #[inline]
    pub(crate) fn get(&self, slot_id: usize) -> &WordList {
        &self.0[slot_id]
    }

    /// For each slot, a domain holding its whole list.
    pub(crate) fn domains(&self) -> Vec<SlotDomain> {
        let full = |list: &Cow<WordList>| SlotDomain::new(list.all.clone());
        self.0.iter().map(full).collect()
    }

    /// Give each slot that has lost most of its list a list of its own.
    ///
    /// This changes word ids, so it must run before the search saves any domain.
    pub(crate) fn compact(&mut self, state: &mut SolverState) {
        debug_assert!(state.trail.is_empty(), "saved domains use the old ids");
        for (list, domain) in self.0.iter_mut().zip(&mut state.domains) {
            if domain.count() as usize * MIN_SHRINK > list.words.len() {
                continue;
            }
            let new = list.subset(domain.candidates());
            domain.renumber(&new);
            *list = Cow::Owned(new);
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
            let list = lists.get(slot);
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
            let len = lists.get(slot).words.len();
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
        let (solutions, _) = solve_grid(&grid, &dict, &SearchConfig::default());
        assert_eq!(solutions.len(), 3 * 16 - 3);
        assert!(solutions.iter().all(|s| s.words[0] != s.words[1]));
    }
}
