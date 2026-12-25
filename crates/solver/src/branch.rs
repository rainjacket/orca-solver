//! Choosing the cell to branch on.

use orca_core::{bitset::letters, grid::SlotPos};

use crate::problem::Problem;
use crate::propagate::{letter_counts_at, letters_at};
use crate::state::SolverState;

/// A cell selected for branching.
pub(crate) struct BranchPoint {
    /// The cell, in the crossing slot with fewer candidates.
    pub(crate) cell: SlotPos,
    /// The letters to try there, as a mask.
    pub(crate) letters: u32,
}

/// Choose a cell to branch on: the best crossing, or if no crossing is open, any
/// open cell. Returns `None` once every slot is filled.
pub(crate) fn select_branch(problem: &Problem, state: &SolverState) -> Option<BranchPoint> {
    find_best_crossing(problem, state).or_else(|| find_any_open_cell(problem, state))
}

/// Look at up to `crossing_scan_limit` open crossings (0 = all) and pick the one with the
/// least estimated work: the sum over its letters of the words each slot has with that
/// letter, multiplied. Ties go to fewer letters.
fn find_best_crossing(problem: &Problem, state: &SolverState) -> Option<BranchPoint> {
    let scan_limit = match problem.config.crossing_scan_limit {
        0 => usize::MAX,
        limit => limit,
    };
    // After propagation both slots support exactly the letters they share.
    let open = problem.graph.crossings.iter().filter_map(|crossing| {
        let [a, b] = [crossing.a, crossing.b].map(|c| state.domains[c.slot_id].letter_masks[c.pos]);
        let shared = a & b;
        (shared.count_ones() > 1).then_some((crossing, shared))
    });

    let mut best_score = (u64::MAX, u32::MAX);
    let mut best = None;
    for (crossing, shared) in open.take(scan_limit) {
        let cells = [crossing.a, crossing.b];
        let [total_a, total_b] = cells.map(|c| state.domains[c.slot_id].count());
        let num_letters = shared.count_ones();
        // Each count is at least 1, so x * y >= x + y - 1. Skip the counting if even
        // that total is too much.
        if (total_a + total_b - num_letters) as u64 > best_score.0 {
            continue;
        }

        let [counts_a, counts_b] = cells.map(|c| {
            let list = problem.lists.get(c.slot_id);
            letter_counts_at(&state.domains[c.slot_id], list, c.pos, shared)
        });
        debug_assert!(
            letters(shared).all(|l| counts_a[l] > 0 && counts_b[l] > 0),
            "masks are not exact"
        );
        let work = letters(shared).map(|l| counts_a[l] as u64 * counts_b[l] as u64);
        let score = (work.sum(), num_letters);
        if score < best_score {
            best_score = score;
            best = Some(BranchPoint {
                cell: if total_a <= total_b {
                    cells[0]
                } else {
                    cells[1]
                },
                letters: shared,
            });
        }
    }
    best
}

/// Pick an open cell in the undecided slot with the fewest candidates. Only needed
/// when every crossing is decided, typically once per solution.
fn find_any_open_cell(problem: &Problem, state: &SolverState) -> Option<BranchPoint> {
    let slots = problem.grid.slots.iter().enumerate();
    let (slot_id, slot) = slots
        .filter(|(i, slot)| slot.is_fill() && state.domains[*i].count() > 1)
        .min_by_key(|(i, _)| state.domains[*i].count())?;

    // Candidates are distinct words, so they differ somewhere. That need not be the
    // first position: always branching there could make no progress.
    let list = problem.lists.get(slot_id);
    let open_cell = (0..slot.len).find_map(|pos| {
        let letters = letters_at(&state.domains[slot_id], list, pos);
        let cell = SlotPos { slot_id, pos };
        (letters.count_ones() > 1).then_some(BranchPoint { cell, letters })
    });
    debug_assert!(open_cell.is_some(), "two candidates are the same word");
    open_cell
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::search::SearchConfig;
    use crate::test_utils::open_square_dict;
    use orca_core::grid::Grid;

    /// The bounded scan must pick what counting every crossing in full would pick.
    #[test]
    fn best_crossing_matches_a_full_count() {
        let dict = open_square_dict();
        let grid = Grid::parse("3 3\n...\n...\n...\n").unwrap();
        for crossing_scan_limit in [0, 1, 4] {
            let config = SearchConfig {
                crossing_scan_limit,
                ..SearchConfig::default()
            };
            let (problem, mut state) = Problem::new(&grid, &dict, &config).unwrap();
            let work = |state: &SolverState, a: SlotPos, b: SlotPos| {
                let words = |cell: SlotPos| {
                    let list = problem.lists.get(cell.slot_id);
                    let ids = state.domains[cell.slot_id].candidates().iter();
                    ids.map(move |id| list.letters(id)[cell.pos])
                };
                words(a)
                    .map(|l| words(b).filter(|&other| other == l).count())
                    .sum::<usize>()
            };
            let mut checked = 0;
            for (slot_id, pos) in (0..6).flat_map(|slot| (0..3).map(move |pos| (slot, pos))) {
                for letter in 0..5 {
                    state.push_level();
                    if problem.restrict(&mut state, SlotPos { slot_id, pos }, 1 << letter) {
                        let letters_of = |cell: SlotPos| {
                            letters_at(
                                &state.domains[cell.slot_id],
                                problem.lists.get(cell.slot_id),
                                cell.pos,
                            )
                        };
                        let open = problem.graph.crossings.iter();
                        let open = open.filter(|c| letters_of(c.a).count_ones() > 1);
                        let limit =
                            [crossing_scan_limit, usize::MAX][(crossing_scan_limit == 0) as usize];
                        let expected = open
                            .take(limit)
                            .min_by_key(|c| (work(&state, c.a, c.b), letters_of(c.a).count_ones()));
                        let found = find_best_crossing(&problem, &state);
                        assert_eq!(found.is_some(), expected.is_some());
                        if let Some((found, expected)) = found.zip(expected) {
                            assert!([expected.a, expected.b].contains(&found.cell));
                            assert_eq!(found.letters, letters_of(expected.a));
                            checked += 1;
                        }
                    }
                    state.pop_level();
                }
            }
            assert!(checked > 0);
        }
    }
}
