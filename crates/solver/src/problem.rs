//! The parts of a search that stay fixed while it runs.

use orca_core::dict::Dictionary;
use orca_core::grid::{Grid, SlotPos};

use crate::constraint::ConstraintGraph;
use crate::propagate::{enforce_cell_symmetry, initial_propagate, propagate};
use crate::search::SearchConfig;
use crate::state::SolverState;
use crate::word_lists::WordLists;

pub(crate) struct Problem<'a> {
    pub(crate) grid: &'a Grid,
    pub(crate) config: &'a SearchConfig,
    pub(crate) graph: ConstraintGraph,
    pub(crate) lists: WordLists<'a>,
}

impl<'a> Problem<'a> {
    /// Set up a search and rule out what the grid alone excludes. Returns `None` if
    /// that leaves no solutions.
    pub(crate) fn new(
        grid: &'a Grid,
        dict: &'a Dictionary,
        config: &'a SearchConfig,
    ) -> Option<(Self, SolverState)> {
        let problem = Problem {
            grid,
            config,
            graph: ConstraintGraph::from_grid(grid),
            lists: WordLists::new(grid, dict),
        };
        let mut state = SolverState::new(problem.lists.domains());
        let consistent = initial_propagate(&mut state, &problem.graph, &problem.lists, grid)
            && problem.enforce_symmetry(&mut state);
        consistent.then_some((problem, state))
    }

    /// Limit `cells` to the letters in a mask and follow the consequences. Returns
    /// false if some slot has no words left.
    pub(crate) fn restrict(&self, state: &mut SolverState, cells: &[SlotPos], mask: u32) -> bool {
        for &SlotPos { slot_id, pos } in cells {
            state.save_domain(slot_id);
            state.domains[slot_id].restrict_letters(self.lists.get(slot_id), pos, mask);
            if state.domains[slot_id].is_empty() {
                return false;
            }
        }
        let changed = cells.iter().map(|cell| cell.slot_id);
        propagate(state, &self.graph, &self.lists, changed) && self.enforce_symmetry(state)
    }

    fn enforce_symmetry(&self, state: &mut SolverState) -> bool {
        self.config
            .symmetry_break_cells
            .is_none_or(|(a, b)| enforce_cell_symmetry(state, &self.graph, &self.lists, a, b))
    }
}
