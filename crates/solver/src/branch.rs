//! Choosing the cell to branch on.

use orca_core::{bitset::letters, grid::SlotPos};

use crate::problem::Problem;
use crate::propagate::{letter_counts_at, letters_at};
use crate::state::SolverState;

/// A cell selected for branching.
pub(crate) struct BranchPoint {
    /// The cell, in the slot to restrict (the one with fewer candidates).
    pub(crate) cell: SlotPos,
    /// Bitmask of viable letters (bit i = letter i is viable, A=0).
    pub(crate) viable_mask: u32,
    /// The cell in both slots that cross there. Both entries are the
    /// same if only one slot is open.
    pub(crate) affected: [SlotPos; 2],
}

/// Choose a cell to branch on: the best crossing, or if no crossing is open, any
/// open cell. Returns `None` once every slot is filled.
pub(crate) fn select_branch(problem: &Problem, state: &SolverState) -> Option<BranchPoint> {
    find_best_crossing(problem, state).or_else(|| find_any_open_cell(problem, state))
}

/// Scan up to `crossing_scan_limit` open crossings (0 = all) and pick the one with the
/// least estimated work: Σ_l count_a[l] * count_b[l], ties going to fewer letters.
/// `ConstraintGraph::from_grid` sorts crossings by scan tier, then longest slots, so
/// those are the ones a limited scan sees.
fn find_best_crossing(problem: &Problem, state: &SolverState) -> Option<BranchPoint> {
    let Problem { grid, lists, .. } = problem;
    let scan_limit = problem.config.crossing_scan_limit;
    let mut best_score = (u64::MAX, u64::MAX);
    let mut best_choice: Option<BranchPoint> = None;
    let mut evaluated = 0usize;

    for crossing in &problem.graph.crossings {
        let (a, b) = (crossing.a, crossing.b);
        let (domain_a, domain_b) = (&state.domains[a.slot_id], &state.domains[b.slot_id]);
        let (count_a, count_b) = (domain_a.count(), domain_b.count());

        if count_a <= 1 || count_b <= 1 {
            continue;
        }
        if !grid.slots[a.slot_id].is_fill() || !grid.slots[b.slot_id].is_fill() {
            continue;
        }

        // The masks never omit a viable letter, so at most one shared letter means
        // this cell is already decided and cannot be a branch point.
        let shared_letters = domain_a.letter_masks[a.pos] & domain_b.letter_masks[b.pos];
        if shared_letters.count_ones() <= 1 {
            continue;
        }

        let counts_a = letter_counts_at(domain_a, lists.get(a.slot_id), a.pos, shared_letters);
        let counts_b = letter_counts_at(domain_b, lists.get(b.slot_id), b.pos, shared_letters);

        // For each viable letter, the product of the counts estimates the size of its
        // subtree. The sum estimates the total work of branching here.
        let mut viable_mask = 0u32;
        let mut work_sum = 0u64;
        for letter in letters(shared_letters) {
            if counts_a[letter] > 0 && counts_b[letter] > 0 {
                viable_mask |= 1u32 << letter;
                work_sum += counts_a[letter] as u64 * counts_b[letter] as u64;
            }
        }
        let viable_count = viable_mask.count_ones() as u64;

        if viable_count <= 1 {
            continue;
        }

        evaluated += 1;

        let score = (work_sum, viable_count);

        if score < best_score {
            best_score = score;
            best_choice = Some(BranchPoint {
                cell: if count_a <= count_b { a } else { b },
                viable_mask,
                affected: [a, b],
            });
        }

        if scan_limit > 0 && evaluated >= scan_limit {
            break;
        }
    }

    best_choice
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
        let viable_mask = letters_at(&state.domains[slot_id], list, pos);
        let cell = SlotPos { slot_id, pos };
        (viable_mask.count_ones() > 1).then_some(BranchPoint {
            cell,
            viable_mask,
            affected: [cell, cell],
        })
    });
    debug_assert!(open_cell.is_some(), "two candidates are the same word");
    open_cell
}
