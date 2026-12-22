//! Partition generation: splits a search space into balanced sub-problems
//! for distributed or parallel execution. Uses a priority-queue strategy
//! that repeatedly splits the largest estimated partition.

use std::cmp::Ordering as CmpOrdering;
use std::collections::BinaryHeap;
use std::rc::Rc;

use orca_core::dict::Dictionary;
use orca_core::grid::{set_cell_in_grid_text, Grid};

use crate::propagate::{enforce_cell_symmetry, propagate_from_slots};
use crate::search::{
    prepare_search, select_branch, BranchPoint, PrepareOutcome, PreparedSearch, SearchConfig,
};
use crate::state::{PackedDomains, SolverState, Trail};

/// A cell seeded during partition splitting.
#[derive(Debug, Clone)]
pub struct SeedCell {
    pub row: usize,
    pub col: usize,
    pub letter: char,
}

/// A partition specification: a seeded grid text and human-readable description.
pub struct PartitionSpec {
    /// Grid text with seeded letters at crossing cells.
    pub grid_text: String,
    /// Human-readable description of the seeds, e.g. "(0,3)=A (1,2)=B".
    pub seed_desc: String,
    /// Cells seeded during partition splitting.
    pub seed_cells: Vec<SeedCell>,
}

/// Default maximum number of partitions for priority-queue splitting.
pub const DEFAULT_MAX_PARTITIONS: usize = 10_000;

/// Estimate remaining search work as sum of log2(domain_size) over undecided
/// slots. Approximates log of the search tree size. Used only to prioritize
/// which partition to split next (biggest estimated tree = split first).
fn partition_weight(state: &crate::state::SolverState, grid: &Grid) -> f64 {
    grid.slots
        .iter()
        .enumerate()
        .filter(|(i, s)| s.constrained && !s.check_only && state.domains[*i].count() > 1)
        .map(|(i, _)| (state.domains[i].count() as f64).log2())
        .sum()
}

/// A partition candidate in the priority queue, ordered by work estimate (highest first).
struct QueueEntry {
    weight: f64,
    /// The parent's domains, shared by all its children. Most entries are never
    /// split, so each one's own domains are rebuilt from these only when needed.
    parent: Rc<PackedDomains>,
    /// The branch that led from the parent to here. `None` for the root.
    restriction: Option<Restriction>,
    grid_text: String,
    seed_desc: String,
    seed_cells: Vec<SeedCell>,
}

/// A branching cell limited to some letters, in both slots that cross there.
struct Restriction {
    affected: [(usize, usize); 2],
    letters: u32,
}

impl Eq for QueueEntry {}
impl PartialEq for QueueEntry {
    fn eq(&self, other: &Self) -> bool {
        self.weight == other.weight
    }
}
impl PartialOrd for QueueEntry {
    fn partial_cmp(&self, other: &Self) -> Option<CmpOrdering> {
        Some(self.cmp(other))
    }
}
impl Ord for QueueEntry {
    fn cmp(&self, other: &Self) -> CmpOrdering {
        self.weight
            .partial_cmp(&other.weight)
            .unwrap_or(CmpOrdering::Equal)
    }
}

/// Split a search space into partitions using a priority-queue strategy.
///
/// Maintains a max-heap and repeatedly splits the largest partition one level
/// until the partition count reaches `max_partitions` or no more splits are
/// possible.
///
/// This produces much more balanced partitions than fixed-depth splitting:
/// easy branches get split less, hard branches get split more.
///
/// Applies the same symmetry constraint as the search (`config.symmetry_break_cells`),
/// so no partition is spent on a branch that every worker would discard at once.
///
/// If `prepared` is provided, reuses the already-computed search state.
/// Otherwise, parses the grid and runs `prepare_search` internally.
pub fn generate_partitions(
    grid_text: &str,
    dict: &Dictionary,
    config: &SearchConfig,
    disallow_shared_substring: usize,
    max_partitions: usize,
    prepared: Option<PreparedSearch>,
) -> Vec<PartitionSpec> {
    let start = std::time::Instant::now();

    let single = vec![PartitionSpec {
        grid_text: grid_text.to_string(),
        seed_desc: "all".to_string(),
        seed_cells: Vec::new(),
    }];

    let grid = match Grid::parse(grid_text) {
        Ok(g) => g,
        Err(_) => return single,
    };

    let prepared = match prepared {
        Some(p) => p,
        None => match prepare_search(&grid, dict, disallow_shared_substring) {
            PrepareOutcome::Ready(p) => p,
            _ => return single,
        },
    };

    let graph = prepared.graph;
    let mut state = prepared.state;
    // Splitting starts here: nothing before this point is ever undone.
    state.trail = Trail::default();

    let symmetric = |state: &mut SolverState| match &config.symmetry_break_cells {
        Some((a, b)) => enforce_cell_symmetry(state, &graph, dict, &grid, a, b),
        None => true,
    };
    if !symmetric(&mut state) {
        return single;
    }
    let apply = |state: &mut SolverState, r: &Restriction| {
        restrict_cell(state, dict, &grid, r)
            && propagate_from_slots(
                state,
                &graph,
                dict,
                &grid,
                &r.affected.map(|(slot, _)| slot),
            )
            && symmetric(state)
    };

    let mut heap: BinaryHeap<QueueEntry> = BinaryHeap::new();
    let mut finished: Vec<PartitionSpec> = Vec::new();
    let mut splits = 0u64;

    heap.push(QueueEntry {
        weight: partition_weight(&state, &grid),
        parent: Rc::new(PackedDomains::pack(&state.domains, &grid)),
        restriction: None,
        grid_text: grid_text.to_string(),
        seed_desc: String::new(),
        seed_cells: Vec::new(),
    });

    while let Some(entry) = heap.pop() {
        // Splitting replaces this entry with up to `budget` children.
        let budget = max_partitions.saturating_sub(heap.len() + finished.len());
        if budget < 2 {
            emit_finished(&mut finished, entry);
            continue;
        }

        // `state` is shared by all entries; load this one's domains into it.
        entry.parent.unpack(&mut state.domains, &grid);
        if let Some(restriction) = &entry.restriction {
            let viable = apply(&mut state, restriction);
            debug_assert!(viable, "only viable children are queued");
        }
        let Some(branch) = select_branch(&state, &graph, dict, &grid, config.crossing_scan_limit)
        else {
            emit_finished(&mut finished, entry);
            continue;
        };

        splits += 1;
        let domains = Rc::new(PackedDomains::pack(&state.domains, &grid));
        for letters in group_letters(branch.viable_mask, budget) {
            state.push_level();
            let restriction = Restriction {
                affected: branch.affected,
                letters,
            };
            if apply(&mut state, &restriction) {
                let (grid_text, seed_desc, seed_cells) = seed_cell(&entry, &branch, letters);
                heap.push(QueueEntry {
                    weight: partition_weight(&state, &grid),
                    parent: Rc::clone(&domains),
                    restriction: Some(restriction),
                    grid_text,
                    seed_desc,
                    seed_cells,
                });
            }
            state.pop_level();
        }
    }

    if finished.is_empty() {
        finished.push(PartitionSpec {
            grid_text: grid_text.to_string(),
            seed_desc: "all".to_string(),
            seed_cells: Vec::new(),
        });
    }

    let elapsed = start.elapsed();
    eprintln!(
        "[partition] {} partitions in {:.1}s ({} splits)",
        finished.len(),
        elapsed.as_secs_f64(),
        splits,
    );

    finished
}

/// Deal the letters in `mask` into at most `max_groups` groups: normally one letter
/// each, more when the partition budget is nearly used up.
fn group_letters(mask: u32, max_groups: usize) -> Vec<u32> {
    let mut groups = vec![0u32; max_groups.min(mask.count_ones() as usize)];
    let letters = (0..26).map(|l| 1u32 << l).filter(|bit| mask & bit != 0);
    for (i, bit) in letters.enumerate() {
        let group = i % groups.len();
        groups[group] |= bit;
    }
    groups
}

/// Keep only words allowed by `restriction`. Returns false if a slot has none left.
fn restrict_cell(
    state: &mut SolverState,
    dict: &Dictionary,
    grid: &Grid,
    restriction: &Restriction,
) -> bool {
    restriction.affected.iter().all(|&(slot_id, pos)| {
        let Some(bucket) = dict.bucket(grid.slots[slot_id].len) else {
            return false;
        };
        state.save_domain(slot_id);
        state.domains[slot_id].restrict_letters(bucket, pos, restriction.letters);
        !state.domains[slot_id].is_empty()
    })
}

/// The grid text, description and seeds of `parent` with the branching cell limited
/// to `letters`.
fn seed_cell(
    parent: &QueueEntry,
    branch: &BranchPoint,
    letters: u32,
) -> (String, String, Vec<SeedCell>) {
    let (row, col) = (branch.row, branch.col);
    let mut token: String = ('A'..='Z')
        .enumerate()
        .filter(|(i, _)| letters & (1 << i) != 0)
        .map(|(_, letter)| letter)
        .collect();
    let mut seed_cells = parent.seed_cells.clone();
    if letters.count_ones() == 1 {
        let letter = token.chars().next().unwrap();
        seed_cells.push(SeedCell { row, col, letter });
    } else {
        // Not a fixed assignment, so not a seed cell.
        token = format!("[{token}]");
    }
    let grid_text = set_cell_in_grid_text(&parent.grid_text, row, col, &token);
    let sep = if parent.seed_desc.is_empty() { "" } else { " " };
    let desc = format!("{}{sep}({row},{col})={token}", parent.seed_desc);
    (grid_text, desc, seed_cells)
}

fn emit_finished(finished: &mut Vec<PartitionSpec>, entry: QueueEntry) {
    finished.push(PartitionSpec {
        grid_text: entry.grid_text,
        seed_desc: if entry.seed_desc.is_empty() {
            "all".to_string()
        } else {
            entry.seed_desc
        },
        seed_cells: entry.seed_cells,
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::search::{resolve_cell, solve_grid};
    use crate::test_utils::test_dict;

    #[test]
    fn test_generate_partitions_groups_when_budget_exceeded() {
        let dict = test_dict();
        let grid_str = "3 3\n...\n...\n...\n";

        let uncapped =
            generate_partitions(grid_str, &dict, &SearchConfig::default(), 0, 1000, None);
        if uncapped.len() <= 2 {
            return;
        }

        let specs = generate_partitions(grid_str, &dict, &SearchConfig::default(), 0, 2, None);
        assert!(
            specs.len() >= 2,
            "max_partitions=2 should produce at least 2 partitions (uncapped={}), got {}",
            uncapped.len(),
            specs.len()
        );
        assert!(
            specs.len() <= 2,
            "max_partitions=2 should produce at most 2 partitions, got {}",
            specs.len()
        );
    }

    #[test]
    fn groups_cover_every_letter_once() {
        let mask = 0b1011_0110_0001;
        for max_groups in 2..10 {
            let groups = group_letters(mask, max_groups);
            assert_eq!(groups.len(), max_groups.min(6));
            assert!(groups.iter().all(|&g| g != 0));
            assert_eq!(groups.iter().sum::<u32>(), mask);
        }
    }

    /// Every partition must be searchable, and together they must give exactly the
    /// fills of the undivided search.
    #[test]
    fn symmetry_breaking_leaves_no_dead_partitions() {
        // A third of all three-letter words over A-E.
        let words = (0..125).filter(|i| i % 3 == 0);
        let letter = |i: usize| (b'A' + (i % 5) as u8) as char;
        let text: String = words
            .map(|i| format!("{}{}{};50\n", letter(i / 25), letter(i / 5), letter(i)))
            .collect();
        let dict = Dictionary::parse(&text).unwrap();
        let grid_text = "3 3\n...\n...\n...\n";
        let grid = Grid::parse(grid_text).unwrap();
        let config = SearchConfig {
            progress_interval: 0,
            symmetry_break_cells: resolve_cell(&grid, 0, 1).zip(resolve_cell(&grid, 1, 0)),
            ..SearchConfig::default()
        };
        assert!(config.symmetry_break_cells.is_some());
        let solve = |text: &str| {
            let grid = Grid::parse(text).unwrap();
            let result = solve_grid(&grid, &dict, &config, 0, None);
            let fills: Vec<_> = result.solutions.into_iter().map(|s| s.grid_text).collect();
            (fills, result.stats.nodes)
        };
        let (mut expected, _) = solve(grid_text);
        for max_partitions in [2, 5, 1000] {
            let specs = generate_partitions(grid_text, &dict, &config, 0, max_partitions, None);
            assert!(specs.len() > 1 && specs.len() <= max_partitions);
            let mut found = Vec::new();
            for spec in &specs {
                let (fills, nodes) = solve(&spec.grid_text);
                assert!(nodes > 0, "dead on arrival: {}", spec.seed_desc);
                found.extend(fills);
            }
            expected.sort();
            found.sort();
            assert_eq!(found, expected);
        }
    }
}
