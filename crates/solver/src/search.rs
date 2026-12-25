//! Branching search with explicit stack and mid-search splitting.

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Instant;

use orca_core::bitset::letters;
use orca_core::dict::Dictionary;
use orca_core::grid::{Grid, SlotPos};

use crate::branch::select_branch;
use crate::partition::PartitionSpec;
use crate::problem::Problem;
use crate::state::SolverState;
use crate::stats::SolverStats;

/// Search configuration for the solver.
#[derive(Clone, Debug)]
pub struct SearchConfig {
    /// Maximum number of solutions to find (0 = unlimited).
    pub max_solutions: u64,
    /// Report progress every N nodes (0 = no progress reporting).
    pub progress_interval: u64,
    /// Symmetry breaking: enforce letter(cell_a) ≤ letter(cell_b) during propagation.
    /// If they are equal, the next cell of cell_a's slot and its mirror image decide.
    ///
    /// Sound only when the two cells are a diagonal mirror pair on a grid whose
    /// transpose is fill-equivalent (see `Grid::has_diagonal_symmetry`); with
    /// arbitrary cells this prunes valid solutions.
    pub symmetry_break_cells: Option<(SlotPos, SlotPos)>,
    /// Reject fills in which two entries share a substring of this length or longer
    /// (0 = allow). Repeated words are always rejected.
    pub disallow_shared_substring: usize,
    /// Split timeout in seconds (0 = disabled). When exceeded, remaining work
    /// at ALL stack frames is split into sub-partitions.
    pub split_timeout_secs: u64,
    /// Split after this many search nodes (0 = disabled). A deterministic
    /// alternative to `split_timeout_secs`, used by tests.
    pub split_after_nodes: u64,
    /// Maximum crossings to evaluate when choosing where to branch (0 = no limit).
    pub crossing_scan_limit: usize,
    /// Set from another thread to stop the search at the next node. The result is
    /// then reported as not exhausted.
    pub cancel: Option<Arc<AtomicBool>>,
}

impl SearchConfig {
    pub(crate) fn cancelled(&self) -> bool {
        self.cancel
            .as_ref()
            .is_some_and(|c| c.load(Ordering::Relaxed))
    }
}

impl Default for SearchConfig {
    fn default() -> Self {
        SearchConfig {
            max_solutions: 0,
            progress_interval: 10_000,
            symmetry_break_cells: None,
            disallow_shared_substring: 0,
            split_timeout_secs: 0,
            split_after_nodes: 0,
            crossing_scan_limit: 15,
            cancel: None,
        }
    }
}

/// Resolve a (row, col) cell to its first constrained, non-check-only slot.
pub fn resolve_cell(grid: &Grid, row: usize, col: usize) -> Option<SlotPos> {
    let mut fills = grid.slots.iter().enumerate().filter(|(_, s)| s.is_fill());
    fills.find_map(|(slot_id, slot)| {
        let pos = slot.cells.iter().position(|&cell| cell == (row, col))?;
        Some(SlotPos { slot_id, pos })
    })
}

/// Validate a fill: build assignments from singleton domains, check for
/// duplicate words and shared substrings. Returns `Some(assignments)` if
/// valid, `None` if a duplicate word or shared substring violation is found.
///
/// Check-only slots are included when forced: a tendril narrowed to a single
/// candidate is validated (and rendered) like any assigned word, while an
/// ambiguous one is skipped. See `Slot::check_only`.
fn validate_fill<'a>(problem: &'a Problem, state: &SolverState) -> Option<Vec<Option<&'a str>>> {
    let Problem { grid, lists, .. } = problem;
    let mut assignments: Vec<Option<&str>> = vec![None; grid.slots.len()];
    let mut used_words = HashSet::new();
    let mut all_substrings: HashSet<&str> = HashSet::new();

    for (slot_idx, slot) in grid.slots.iter().enumerate() {
        if !slot.constrained {
            continue;
        }
        let domain = &state.domains[slot_idx];
        let Some(word_id) = domain.candidates().single() else {
            continue;
        };

        let word_text = &lists.get(slot_idx).words[word_id];
        assignments[slot_idx] = Some(word_text.as_str());

        // Compare the words themselves: equal ids in two lists can be different words.
        if !used_words.insert(word_text.as_str()) {
            return None;
        }

        // A shared substring longer than k contains a shared k-letter one, so only
        // length k needs checking. Dedupe within the word first: the rule is between
        // entries, and TWENTYTWENTY must not collide with itself.
        let k = problem.config.disallow_shared_substring;
        if k > 0 && word_text.len() >= k {
            let starts = 0..=word_text.len() - k;
            let own: HashSet<&str> = starts.map(|start| &word_text[start..start + k]).collect();
            if !own.into_iter().all(|sub| all_substrings.insert(sub)) {
                return None;
            }
        }
    }

    // With arc consistency established at the root and maintained after every
    // domain change, crossing letters must agree at a leaf. Verify in debug
    // builds; a failure here means a propagation bug upstream.
    debug_assert!(
        grid.crossings.iter().all(|c| {
            match (assignments[c.a.slot_id], assignments[c.b.slot_id]) {
                (Some(a), Some(b)) => a.as_bytes()[c.a.pos] == b.as_bytes()[c.b.pos],
                _ => true,
            }
        }),
        "leaf fill has disagreeing crossing letters (propagation bug)"
    );

    Some(assignments)
}

/// One complete fill.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Solution {
    /// The filled grid, one line per row.
    pub grid_text: String,
    /// The entries in slot order.
    pub words: Vec<String>,
}

fn format_solution(grid: &Grid, assignments: &[Option<&str>]) -> Solution {
    Solution {
        grid_text: grid.format_filled(assignments),
        words: assignments
            .iter()
            .flatten()
            .map(|s| s.to_string())
            .collect(),
    }
}

/// Check whether all constrained non-check-only slots have a single candidate.
fn all_slots_assigned(state: &SolverState, grid: &Grid) -> bool {
    grid.slots
        .iter()
        .enumerate()
        .filter(|(_, s)| s.is_fill())
        .all(|(i, _)| state.domains[i].count() <= 1)
}

/// A search that is set up but not started. See [`prepare_search`].
pub struct PreparedSearch<'a> {
    pub(crate) problem: Problem<'a>,
    pub(crate) state: SolverState,
}

/// Outcome of `prepare_search`.
pub enum PrepareOutcome<'a> {
    /// Normal case: search tree has a real choice point to split on.
    Ready(PreparedSearch<'a>),
    /// The grid was solved trivially (all slots had exactly 1 candidate after propagation).
    TrivialSolution(Solution),
    /// No solutions exist (contradiction during initial propagation).
    NoSolutions,
}

/// How the search of a single grid went.
#[derive(Default)]
pub struct PartitionResult {
    pub stats: SolverStats,
    /// Whether this partition's own search ran to completion. Note that
    /// `exhausted: true` with non-empty `sub_partitions` means work remains:
    /// the split shed the rest of the tree into those sub-partitions.
    pub exhausted: bool,
    /// Sub-partitions created by mid-search splitting (empty if no split occurred).
    pub sub_partitions: Vec<PartitionSpec>,
}

/// Prepare a search up to its first real choice point.
pub fn prepare_search<'a>(
    grid: &'a Grid,
    dict: &'a Dictionary,
    config: &'a SearchConfig,
) -> PrepareOutcome<'a> {
    let Some((problem, state)) = Problem::new(grid, dict, config) else {
        return PrepareOutcome::NoSolutions;
    };
    if !all_slots_assigned(&state, grid) {
        return PrepareOutcome::Ready(PreparedSearch { problem, state });
    }
    match validate_fill(&problem, &state) {
        Some(words) => PrepareOutcome::TrivialSolution(format_solution(grid, &words)),
        None => PrepareOutcome::NoSolutions,
    }
}

/// Find every fill of a grid.
///
/// Self-contained: builds the constraint graph, propagates and searches. If
/// `config` sets a split limit, a search that exceeds it returns the rest of its
/// work as sub-partitions.
pub fn solve_grid(
    grid: &Grid,
    dict: &Dictionary,
    config: &SearchConfig,
) -> (Vec<Solution>, PartitionResult) {
    let mut solutions = Vec::new();
    let result = solve_grid_streaming(grid, dict, config, &mut |s| solutions.push(s));
    (solutions, result)
}

/// Like [`solve_grid`], but passes each solution to `on_solution` as it is found.
pub fn solve_grid_streaming(
    grid: &Grid,
    dict: &Dictionary,
    config: &SearchConfig,
    on_solution: &mut dyn FnMut(Solution),
) -> PartitionResult {
    let Some((mut problem, mut state)) = Problem::new(grid, dict, config) else {
        return PartitionResult {
            exhausted: true,
            ..Default::default()
        };
    };
    state.stats.start();
    // Nothing above this point is ever undone, so slots may drop words for good.
    problem.lists.compact(&mut state);

    let mut search = Search {
        problem: &problem,
        state,
        stack: Vec::new(),
        started: Instant::now(),
        sub_partitions: Vec::new(),
        on_solution,
    };
    let exhausted = search.run();
    PartitionResult {
        stats: search.state.stats,
        exhausted,
        sub_partitions: search.sub_partitions,
    }
}

/// A cell the search has branched on.
struct SearchFrame {
    cell: SlotPos,
    /// Letters not yet tried.
    remaining: u32,
    /// The letter whose subtree is being explored.
    chosen: Option<u8>,
    /// Whether that letter has a trail level to undo.
    has_level: bool,
}

impl SearchFrame {
    fn next_letter(&mut self) -> Option<u8> {
        let letter = letters(self.remaining).next()?;
        self.remaining &= self.remaining - 1;
        Some(letter as u8)
    }
}

/// A depth-first search in progress.
struct Search<'a> {
    problem: &'a Problem<'a>,
    state: SolverState,
    /// The path from the root to the current node.
    stack: Vec<SearchFrame>,
    started: Instant,
    /// Work handed off by splitting.
    sub_partitions: Vec<PartitionSpec>,
    on_solution: &'a mut dyn FnMut(Solution),
}

impl Search<'_> {
    /// Search until no work remains here. Returns false if stopped before that.
    fn run(&mut self) -> bool {
        let config = self.problem.config;
        loop {
            if config.cancelled() {
                return false;
            }
            self.state.stats.nodes += 1;
            if config.progress_interval > 0
                && self.state.stats.nodes % config.progress_interval == 0
            {
                eprintln!("[progress] {}", self.state.stats);
            }

            match select_branch(self.problem, &self.state) {
                Some(branch) => self.stack.push(SearchFrame {
                    cell: branch.cell,
                    remaining: branch.letters,
                    chosen: None,
                    has_level: false,
                }),
                None => {
                    self.report_solution();
                    if config.max_solutions > 0
                        && self.state.stats.solutions >= config.max_solutions
                    {
                        return false;
                    }
                }
            }
            if self.split_is_due() {
                self.sub_partitions = split(&mut self.stack, self.problem.grid);
            }
            if !self.advance() {
                return true;
            }
        }
    }

    /// Move to the next node: the first untried letter that propagates, at the deepest
    /// frame that has one. Returns false once nothing is left to try.
    fn advance(&mut self) -> bool {
        while let Some(frame) = self.stack.last_mut() {
            if std::mem::take(&mut frame.has_level) {
                self.state.pop_level();
            }
            while let Some(letter) = frame.next_letter() {
                // After a cell's last letter the search leaves the cell, and undoes the
                // level above. So that letter needs no level of its own.
                let has_level = frame.remaining != 0;
                if has_level {
                    self.state.push_level();
                }
                if self
                    .problem
                    .restrict(&mut self.state, frame.cell, 1 << letter)
                {
                    frame.chosen = Some(letter);
                    frame.has_level = has_level;
                    return true;
                }
                self.state.stats.backtracks += 1;
                if has_level {
                    self.state.pop_level();
                }
            }
            self.stack.pop();
        }
        false
    }

    /// Report the fill at a leaf, where every slot has one candidate, if it is valid.
    fn report_solution(&mut self) {
        match validate_fill(self.problem, &self.state) {
            Some(words) => {
                self.state.stats.solutions += 1;
                (self.on_solution)(format_solution(self.problem.grid, &words));
            }
            None => self.state.stats.rejected += 1,
        }
    }

    fn split_is_due(&self) -> bool {
        let config = self.problem.config;
        let nodes = self.state.stats.nodes;
        (config.split_after_nodes > 0 && nodes >= config.split_after_nodes)
            || (config.split_timeout_secs > 0
                && nodes % 1_000 == 0
                && self.started.elapsed().as_secs() >= config.split_timeout_secs)
    }
}

/// Take every untried letter off the stack and make each a partition of its own. The
/// search then ends as soon as it has unwound.
fn split(stack: &mut [SearchFrame], grid: &Grid) -> Vec<PartitionSpec> {
    let mut partitions = Vec::new();
    let mut path = PartitionSpec::root(grid);
    for frame in stack {
        let cell = grid.coords(frame.cell);
        let untried = letters(std::mem::take(&mut frame.remaining));
        partitions.extend(untried.map(|letter| path.seed(cell, 1 << letter)));
        if let Some(letter) = frame.chosen {
            path = path.seed(cell, 1 << letter);
        }
    }
    partitions
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::test_utils::test_dict;

    /// Reject entries sharing `length` letters.
    fn no_shared(length: usize) -> SearchConfig {
        SearchConfig {
            disallow_shared_substring: length,
            ..SearchConfig::default()
        }
    }

    #[test]
    fn test_solve_grid_exhaustive() {
        let dict = test_dict();
        let grid_str = "3 3\n...\n...\n...\n";
        let grid = Grid::parse(grid_str).unwrap();
        let config = SearchConfig::default();

        let (solutions, result) = solve_grid(&grid, &dict, &config);
        assert!(result.exhausted, "Should exhaust the search space");
        // Every solution should have no duplicate words
        for solution in &solutions {
            let words = &solution.words;
            let unique: HashSet<&str> = words.iter().map(|s| s.as_str()).collect();
            assert_eq!(
                unique.len(),
                words.len(),
                "Found a solution with duplicate words: {:?}",
                words,
            );
        }
    }

    #[test]
    fn splitting_hands_off_every_untried_letter() {
        let grid = Grid::parse("3 3\n...\n...\n...\n").unwrap();
        let frame = |pos, remaining, chosen| SearchFrame {
            cell: SlotPos { slot_id: 0, pos },
            remaining,
            chosen,
            has_level: chosen.is_some(),
        };
        // Exploring A then E, with B and C untried at the first cell, nothing at the
        // second, and D and F at the third.
        let mut stack = [
            frame(0, 0b110, Some(0)),
            frame(1, 0, Some(4)),
            frame(2, 0b101000, None),
        ];
        let partitions = split(&mut stack, &grid);
        let first_rows: Vec<&str> = partitions
            .iter()
            .map(|p| p.grid_text.lines().nth(1).unwrap())
            .collect();
        assert_eq!(first_rows, ["B..", "C..", "AED", "AEF"]);
        assert_eq!(partitions[2].seed_desc, "(0,0)=A (0,1)=E (0,2)=D");
        assert!(stack.iter().all(|frame| frame.remaining == 0));
        assert!(split(&mut stack, &grid).is_empty());
    }

    #[test]
    fn an_unused_split_timeout_changes_nothing() {
        let dict = test_dict();
        let grid = Grid::parse("3 3\n...\n...\n...\n").unwrap();
        let (expected, baseline) = solve_grid(&grid, &dict, &SearchConfig::default());

        let config = SearchConfig {
            split_timeout_secs: 600,
            ..SearchConfig::default()
        };
        let (solutions, result) = solve_grid(&grid, &dict, &config);
        assert!(result.sub_partitions.is_empty());
        assert_eq!(solutions, expected);
        assert_eq!(result.exhausted, baseline.exhausted);
    }

    #[test]
    fn test_singleton_root_domains_are_propagated() {
        // Regression: a slot whose domain is a singleton from initialization
        // alone (a length list holding one word) must still constrain its
        // crossings. ABC and XXXX disagree at the shared corner cell, so this
        // grid has no valid fill; the bug reported one invalid "solution".
        let dict = Dictionary::parse("ABC;50\nXXXX;50\n").unwrap();
        let grid = Grid::parse("4 3\n...\n.##\n.##\n.##\n").unwrap();
        let (solutions, result) = solve_grid(&grid, &dict, &SearchConfig::default());
        assert!(result.exhausted);
        assert!(
            solutions.is_empty(),
            "conflicting singleton domains must yield no solutions, got {:?}",
            solutions,
        );
    }

    #[test]
    fn test_word_repeating_its_own_substring_is_not_rejected() {
        // Regression: TWENTYTWENTY contains its own 6-gram twice; the shared-
        // substring rule constrains distinct entries, not a word against
        // itself, so a single-slot grid must still fill.
        let dict = Dictionary::parse("TWENTYTWENTY;50\n").unwrap();
        let grid = Grid::parse("1 12\n............\n").unwrap();
        let (solutions, result) = solve_grid(&grid, &dict, &no_shared(6));
        assert!(result.exhausted);
        assert_eq!(solutions.len(), 1);
    }

    #[test]
    fn test_shared_substring_between_entries_rejected() {
        // Two distinct entries sharing a 6-gram (ABCDEF) must be rejected
        // when the rule is on, and accepted when it is off.
        let dict = Dictionary::parse("ABCDEFG;50\nABCDEFH;50\n").unwrap();
        let grid = Grid::parse("2 7\n.......\n.......\n").unwrap();
        let (solutions, result) = solve_grid(&grid, &dict, &no_shared(6));
        assert!(result.exhausted);
        assert!(solutions.is_empty());
        let (solutions, _) = solve_grid(&grid, &dict, &no_shared(0));
        assert_eq!(solutions.len(), 2);
    }

    #[test]
    fn minimum_window_matches_shared_substring_boundary() {
        let dict = Dictionary::parse("ABCDEFG;1\nBCDEFGH;1\n").unwrap();
        let grid = Grid::parse("2 7\n.......\n.......\n").unwrap();
        for minimum in 0..=9 {
            let (solutions, result) = solve_grid(&grid, &dict, &no_shared(minimum));
            assert!(result.exhausted);
            let expected = if (1..=6).contains(&minimum) { 0 } else { 2 };
            assert_eq!(solutions.len(), expected, "minimum {minimum}");
        }
    }
}
