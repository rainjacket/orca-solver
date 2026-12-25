//! Dividing a search into partitions that can run separately.

use std::cmp::Ordering as CmpOrdering;
use std::collections::BinaryHeap;
use std::rc::Rc;

use orca_core::bitset::letters;
use orca_core::dict::Dictionary;
use orca_core::grid::{set_cell_in_grid_text, Grid, SlotPos};

use crate::branch::select_branch;
use crate::search::{prepare_search, PrepareOutcome, PreparedSearch, SearchConfig};
use crate::state::{PackedDomains, SolverState};

/// Part of a search: the grid with some more cells limited, called its seeds.
pub struct PartitionSpec {
    /// The grid with the seeds applied.
    pub grid_text: String,
    /// The seeds, such as `(0,3)=A (1,2)=[BC]`, or `all` if there are none.
    pub seed_desc: String,
}

impl PartitionSpec {
    /// The whole grid, for adding seeds to.
    pub(crate) fn root(grid: &Grid) -> Self {
        PartitionSpec {
            grid_text: grid.text.clone(),
            seed_desc: String::new(),
        }
    }

    /// The whole grid, as the only partition.
    fn whole(grid: &Grid) -> Self {
        PartitionSpec {
            seed_desc: "all".to_string(),
            ..Self::root(grid)
        }
    }

    /// This partition with one more cell limited to the letters in a mask.
    pub(crate) fn seed(&self, (row, col): (usize, usize), mask: u32) -> Self {
        let mut token: String = letters(mask).map(|l| (b'A' + l as u8) as char).collect();
        if token.len() > 1 {
            token = format!("[{token}]");
        }
        let sep = if self.seed_desc.is_empty() { "" } else { " " };
        PartitionSpec {
            grid_text: set_cell_in_grid_text(&self.grid_text, row, col, &token),
            seed_desc: format!("{}{sep}({row},{col})={token}", self.seed_desc),
        }
    }
}

/// A suggested maximum for [`generate_partitions`].
pub const DEFAULT_MAX_PARTITIONS: usize = 10_000;

/// Estimate the work in a partition, on a log scale: the sum of log2(candidates) over the
/// undecided slots.
fn partition_weight(state: &SolverState, grid: &Grid) -> f64 {
    grid.slots
        .iter()
        .enumerate()
        .filter(|(i, s)| s.is_fill() && state.domains[*i].count() > 1)
        .map(|(i, _)| (state.domains[i].count() as f64).log2())
        .sum()
}

/// A partition that may be split further. Those with the most estimated work come first.
struct QueueEntry {
    weight: f64,
    /// The domains of the partition this was split from, shared by all its children. Most
    /// entries are never split, so their own domains are only worked out when needed.
    parent: Rc<PackedDomains>,
    /// What sets this apart from its parent. `None` for the whole grid.
    restriction: Option<Restriction>,
    spec: PartitionSpec,
}

/// A cell limited to some letters.
struct Restriction {
    cell: SlotPos,
    letters: u32,
}

impl Eq for QueueEntry {}
impl PartialEq for QueueEntry {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other).is_eq()
    }
}

impl PartialOrd for QueueEntry {
    fn partial_cmp(&self, other: &Self) -> Option<CmpOrdering> {
        Some(self.cmp(other))
    }
}

impl Ord for QueueEntry {
    fn cmp(&self, other: &Self) -> CmpOrdering {
        self.weight.total_cmp(&other.weight)
    }
}

/// Divide a search into at most `max_partitions` partitions. Returns the whole grid as one
/// partition if there is nothing to split.
///
/// Repeatedly splits the partition with the most estimated work, by branching on a cell as
/// the search would. This balances them better than splitting all equally often.
///
/// Leaves out what `config.symmetry_break_cells` rules out, so the partitions must be
/// searched with the same cells.
pub fn generate_partitions(
    grid: &Grid,
    dict: &Dictionary,
    config: &SearchConfig,
    max_partitions: usize,
) -> Vec<PartitionSpec> {
    match prepare_search(grid, dict, config) {
        PrepareOutcome::Ready(prepared) => prepared.partition(max_partitions),
        _ => vec![PartitionSpec::whole(grid)],
    }
}

impl PreparedSearch<'_> {
    /// [`generate_partitions`] for a search that is already prepared.
    pub fn partition(self, max_partitions: usize) -> Vec<PartitionSpec> {
        let start = std::time::Instant::now();
        let PreparedSearch { problem, mut state } = self;
        let grid = problem.grid;
        let restrict =
            |state: &mut SolverState, r: &Restriction| problem.restrict(state, r.cell, r.letters);

        let mut heap: BinaryHeap<QueueEntry> = BinaryHeap::new();
        let mut finished: Vec<PartitionSpec> = Vec::new();
        let mut splits = 0u64;

        heap.push(QueueEntry {
            weight: partition_weight(&state, grid),
            parent: Rc::new(PackedDomains::pack(&state.domains, grid)),
            restriction: None,
            spec: PartitionSpec::root(grid),
        });

        while let Some(entry) = heap.pop() {
            // How many partitions this one may be replaced with.
            let budget = max_partitions.saturating_sub(heap.len() + finished.len());
            if budget < 2 {
                finished.push(entry.spec);
                continue;
            }

            entry.parent.unpack(&mut state.domains, grid);
            if let Some(restriction) = &entry.restriction {
                let viable = restrict(&mut state, restriction);
                debug_assert!(viable, "only viable children are queued");
            }
            let Some(branch) = select_branch(&problem, &state) else {
                finished.push(entry.spec);
                continue;
            };

            splits += 1;
            let domains = Rc::new(PackedDomains::pack(&state.domains, grid));
            for letters in group_letters(branch.letters, budget) {
                state.push_level();
                let cell = branch.cell;
                let restriction = Restriction { cell, letters };
                if restrict(&mut state, &restriction) {
                    heap.push(QueueEntry {
                        weight: partition_weight(&state, grid),
                        parent: Rc::clone(&domains),
                        restriction: Some(restriction),
                        spec: entry.spec.seed(grid.coords(cell), letters),
                    });
                }
                state.pop_level();
            }
        }

        if splits == 0 || finished.is_empty() {
            finished = vec![PartitionSpec::whole(grid)];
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
}

/// Deal the letters in a mask into groups of one, or larger ones if there would be more
/// than `max_groups`.
fn group_letters(mask: u32, max_groups: usize) -> Vec<u32> {
    let mut groups = vec![0u32; max_groups.min(mask.count_ones() as usize)];
    for (i, letter) in letters(mask).enumerate() {
        let group = i % groups.len();
        groups[group] |= 1 << letter;
    }
    groups
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::search::{resolve_cell, solve_grid};
    use crate::test_utils::{open_square_dict, test_dict};

    #[test]
    fn test_generate_partitions_groups_when_budget_exceeded() {
        let dict = test_dict();
        let grid = Grid::parse("3 3\n...\n...\n...\n").unwrap();

        let uncapped = generate_partitions(&grid, &dict, &SearchConfig::default(), 1000);
        if uncapped.len() <= 2 {
            return;
        }

        let specs = generate_partitions(&grid, &dict, &SearchConfig::default(), 2);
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
        let dict = open_square_dict();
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
            let (solutions, result) = solve_grid(&grid, &dict, &config);
            let fills: Vec<_> = solutions.into_iter().map(|s| s.grid_text).collect();
            (fills, result.stats.nodes)
        };
        let (mut expected, _) = solve(grid_text);
        for max_partitions in [2, 5, 1000] {
            let specs = generate_partitions(&grid, &dict, &config, max_partitions);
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
