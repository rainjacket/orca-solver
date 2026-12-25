//! The parts of a search that stay fixed while it runs.

use orca_core::dict::Dictionary;
use orca_core::grid::{Grid, SlotPos};

use crate::constraint::ConstraintGraph;
use crate::propagate::{enforce_cell_symmetry, initial_propagate, propagate};
use crate::search::{resolve_cell, SearchConfig};
use crate::state::SolverState;
use crate::word_lists::WordLists;

/// A grid to fill, with everything the search looks up.
pub(crate) struct Problem<'a> {
    pub(crate) grid: &'a Grid,
    pub(crate) config: &'a SearchConfig,
    pub(crate) graph: ConstraintGraph,
    pub(crate) lists: WordLists<'a>,
    /// Cells that break diagonal symmetry. See [`mirrored_cells`].
    symmetry_pairs: Vec<(SlotPos, SlotPos)>,
}

impl<'a> Problem<'a> {
    /// Set up a search and propagate from the given grid. Returns `None` if some slot has
    /// no words left.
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
            symmetry_pairs: mirrored_cells(grid, config),
        };
        let mut state = SolverState::new(problem.lists.domains());
        let consistent = initial_propagate(&mut state, &problem.graph, &problem.lists, grid)
            && problem.enforce_symmetry(&mut state);
        consistent.then_some((problem, state))
    }

    /// Limit a cell to the letters in a mask and follow the consequences. Returns false
    /// if some slot has no words left.
    pub(crate) fn restrict(&self, state: &mut SolverState, cell: SlotPos, mask: u32) -> bool {
        // Limiting one slot is enough: propagation reaches the one that crosses it.
        state.limit_letters(self.lists.get(cell.slot_id), cell, mask);
        propagate(state, &self.graph, &self.lists) && self.enforce_symmetry(state)
    }

    /// Enforce the order of the first pair of mirrored cells that is not tied. Returns
    /// false if some slot has no words left.
    fn enforce_symmetry(&self, state: &mut SolverState) -> bool {
        for &(a, b) in &self.symmetry_pairs {
            match enforce_cell_symmetry(state, &self.graph, &self.lists, a, b) {
                None => return false,
                Some(false) => return true,
                Some(true) => {}
            }
        }
        true
    }
}

/// The configured pair of cells, then the rest of the first one's slot, each with its
/// mirror image. A slot and its mirror image cannot hold the same word, so some pair
/// differs and a fill is never found along with its transpose.
fn mirrored_cells(grid: &Grid, config: &SearchConfig) -> Vec<(SlotPos, SlotPos)> {
    let Some(first) = config.symmetry_break_cells else {
        return Vec::new();
    };
    let slot_id = first.0.slot_id;
    let cells = grid.slots[slot_id].cells.iter().enumerate();
    let rest = cells
        .filter(|&(pos, &(row, col))| pos != first.0.pos && row != col)
        .filter_map(|(pos, &(row, col))| {
            Some((SlotPos { slot_id, pos }, resolve_cell(grid, col, row)?))
        });
    std::iter::once(first).chain(rest).collect()
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;
    use crate::search::solve_grid;
    use crate::test_utils::open_square_dict;

    fn transpose(fill: &str) -> String {
        let rows: Vec<&[u8]> = fill.lines().map(str::as_bytes).collect();
        let column = |c: usize| rows.iter().map(|row| row[c] as char).collect::<String>();
        (0..rows.len()).map(column).collect::<Vec<_>>().join("\n")
    }

    /// Of every fill and its transpose, exactly one is found, even when the chosen
    /// cells hold the same letter.
    #[test]
    fn symmetry_breaking_finds_one_of_each_mirrored_pair() {
        // Ties are common with this few letters.
        let dict = open_square_dict();
        let grid = Grid::parse("3 3\n...\n...\n...\n").unwrap();
        let fills = |symmetry_break_cells| -> HashSet<String> {
            let config = SearchConfig {
                symmetry_break_cells,
                ..SearchConfig::default()
            };
            let (solutions, _) = solve_grid(&grid, &dict, &config);
            solutions.into_iter().map(|s| s.grid_text).collect()
        };
        let all = fills(None);
        for (row, col) in [(0, 1), (0, 2), (1, 2), (2, 0)] {
            let pair = resolve_cell(&grid, row, col).zip(resolve_cell(&grid, col, row));
            let found = fills(Some(pair.unwrap()));
            let tied = |f: &&String| {
                let cell = |r: usize, c: usize| f.lines().nth(r).unwrap().as_bytes()[c];
                cell(row, col) == cell(col, row)
            };
            assert!(found.iter().any(|f| tied(&f)));
            assert_eq!(found.len() * 2, all.len());
            for fill in &all {
                assert_ne!(found.contains(fill), found.contains(&transpose(fill)));
            }
        }
    }
}
