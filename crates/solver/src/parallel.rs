//! Shared-queue parallel search: generates partitions, then a fixed set of threads
//! works through them, with mid-search splitting for load balancing.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Condvar, Mutex, MutexGuard};

use orca_core::dict::Dictionary;
use orca_core::grid::Grid;

use crate::partition::{generate_partitions, PartitionSpec};
use crate::search::{solve_grid_streaming, SearchConfig, Solution};
use crate::stats::SolverStats;

/// Parallel search result containing solutions and merged stats.
pub struct ParallelResult {
    pub solutions: Vec<Solution>,
    /// Merged stats from all threads.
    pub stats: SolverStats,
    /// Whether search was exhaustive or stopped early.
    pub exhausted: bool,
}

/// Shared progress state for multi-threaded search, readable by a display thread.
pub struct ParallelProgress {
    /// Per-thread description of the current partition (indexed by thread).
    pub thread_descriptions: Vec<Mutex<String>>,
    /// Number of partitions completed so far.
    pub completed_partitions: AtomicU64,
    /// Total partitions (increases when splits create sub-partitions).
    pub total_partitions: AtomicU64,
    /// Cumulative nodes across all completed partitions.
    pub total_nodes: AtomicU64,
    /// Cumulative solutions found.
    pub total_solutions: AtomicU64,
    /// Whether the search is still running.
    pub running: AtomicBool,
}

impl ParallelProgress {
    pub fn new(num_threads: usize) -> Self {
        ParallelProgress {
            thread_descriptions: (0..num_threads)
                .map(|_| Mutex::new(String::new()))
                .collect(),
            completed_partitions: AtomicU64::new(0),
            total_partitions: AtomicU64::new(0),
            total_nodes: AtomicU64::new(0),
            total_solutions: AtomicU64::new(0),
            running: AtomicBool::new(true),
        }
    }
}

/// Partitions waiting to be searched, and how many are being searched right now.
/// A running partition may add more, so the work is only done when both are zero.
struct WorkQueue {
    state: Mutex<QueueState>,
    changed: Condvar,
}

struct QueueState {
    waiting: VecDeque<PartitionSpec>,
    active: usize,
}

impl WorkQueue {
    fn new(specs: Vec<PartitionSpec>) -> Self {
        WorkQueue {
            state: Mutex::new(QueueState {
                waiting: specs.into(),
                active: 0,
            }),
            changed: Condvar::new(),
        }
    }

    fn lock(&self) -> MutexGuard<'_, QueueState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Wait for a partition. Returns `None` once there will be no more. The partition
    /// counts as active until the returned guard is dropped.
    fn next(&self) -> Option<(PartitionSpec, ActiveGuard<'_>)> {
        let mut state = self.lock();
        loop {
            if let Some(spec) = state.waiting.pop_front() {
                state.active += 1;
                return Some((spec, ActiveGuard(self)));
            }
            if state.active == 0 {
                return None;
            }
            state = self.changed.wait(state).unwrap_or_else(|e| e.into_inner());
        }
    }

    fn add(&self, specs: impl Iterator<Item = PartitionSpec>) {
        self.lock().waiting.extend(specs);
        self.changed.notify_all();
    }
}

struct ActiveGuard<'a>(&'a WorkQueue);

impl Drop for ActiveGuard<'_> {
    fn drop(&mut self) {
        let mut state = self.0.lock();
        state.active -= 1;
        if std::thread::panicking() {
            // The panic will reach the caller once the other threads stop, so
            // don't let them start anything new.
            state.waiting.clear();
        }
        drop(state);
        self.0.changed.notify_all();
    }
}

/// Tells watchers the search is over, however it ends.
struct FinishGuard<'a>(&'a ParallelProgress);

impl Drop for FinishGuard<'_> {
    fn drop(&mut self) {
        self.0.running.store(false, Ordering::SeqCst);
    }
}

/// Run parallel search with partition splitting.
///
/// Self-contained: parses the grid, generates partitions, then searches
/// them on `num_threads` threads.
pub fn solve_parallel(
    grid_text: &str,
    dict: &Dictionary,
    config: &SearchConfig,
    num_threads: usize,
    disallow_shared_substring: usize,
) -> ParallelResult {
    let solutions = Mutex::new(Vec::new());
    let result = solve_parallel_streaming(
        grid_text,
        dict,
        config,
        num_threads,
        disallow_shared_substring,
        None,
        &|solution| solutions.lock().unwrap().push(solution),
    );
    ParallelResult {
        solutions: solutions.into_inner().unwrap(),
        ..result
    }
}

/// Like [`solve_parallel`], but passes each solution to `on_solution` as it is found
/// instead of returning them all in `ParallelResult::solutions`. `on_solution` is
/// called from the search threads, possibly at the same time. `progress` can be
/// watched from another thread.
pub fn solve_parallel_streaming(
    grid_text: &str,
    dict: &Dictionary,
    config: &SearchConfig,
    num_threads: usize,
    disallow_shared_substring: usize,
    progress: Option<&ParallelProgress>,
    on_solution: &(dyn Fn(Solution) + Sync),
) -> ParallelResult {
    let _finish = progress.map(FinishGuard);
    let mut stats = SolverStats::default();
    stats.start();

    if let Err(e) = Grid::parse(grid_text) {
        eprintln!("[parallel] Failed to parse grid: {}", e);
        return ParallelResult {
            solutions: vec![],
            stats,
            // Nothing was searched; claiming exhaustion here would be false.
            exhausted: false,
        };
    }

    // For local parallel, cap at ~16x threads: enough for good load balancing
    // without excessive partition generation overhead.
    let specs = generate_partitions(
        grid_text,
        dict,
        config,
        disallow_shared_substring,
        num_threads * 16,
        None,
    );
    if let Some(p) = progress {
        p.total_partitions
            .store(specs.len() as u64, Ordering::Relaxed);
    }

    let queue = WorkQueue::new(specs);
    let found = AtomicU64::new(0);
    // Set when any part of the space is left unexplored: a partition stopped early
    // or was never started, or a solution beyond the cap was discarded.
    let incomplete = AtomicBool::new(false);
    let merged_stats = Mutex::new(SolverStats::default());
    let config = SearchConfig {
        progress_interval: 0,
        split_after_nodes: 0,
        ..config.clone()
    };
    let cap = match config.max_solutions {
        0 => u64::MAX,
        n => n,
    };
    let describe = |thread: usize, text: &str| {
        if let Some(slot) = progress.and_then(|p| p.thread_descriptions.get(thread)) {
            *slot.lock().unwrap() = text.to_string();
        }
    };

    let work = |thread: usize| {
        while let Some((spec, _active)) = queue.next() {
            if config.cancelled() || found.load(Ordering::Relaxed) >= cap {
                incomplete.store(true, Ordering::Relaxed);
                continue;
            }
            let part_grid = match Grid::parse(&spec.grid_text) {
                Ok(g) => g,
                Err(e) => {
                    eprintln!("[parallel] Failed to parse partition: {}", e);
                    incomplete.store(true, Ordering::Relaxed);
                    continue;
                }
            };
            describe(thread, &spec.seed_desc);

            let result = solve_grid_streaming(
                &part_grid,
                dict,
                &config,
                disallow_shared_substring,
                (config.split_timeout_secs > 0).then_some(spec.grid_text.as_str()),
                &mut |solution| {
                    // Each partition applies the cap to itself only.
                    if found.fetch_add(1, Ordering::Relaxed) >= cap {
                        incomplete.store(true, Ordering::Relaxed);
                        return;
                    }
                    if let Some(p) = progress {
                        p.total_solutions.fetch_add(1, Ordering::Relaxed);
                    }
                    on_solution(solution);
                },
            );

            if let Some(p) = progress {
                p.total_partitions
                    .fetch_add(result.sub_partitions.len() as u64, Ordering::Relaxed);
                p.completed_partitions.fetch_add(1, Ordering::Relaxed);
                p.total_nodes
                    .fetch_add(result.stats.nodes, Ordering::Relaxed);
            }
            queue.add(result.sub_partitions.into_iter().map(|sub| PartitionSpec {
                grid_text: sub.grid_text,
                seed_desc: sub.seed_desc,
                seed_cells: vec![],
            }));
            if !result.exhausted {
                incomplete.store(true, Ordering::Relaxed);
            }
            merged_stats.lock().unwrap().merge(&result.stats);
        }
        describe(thread, "");
    };
    std::thread::scope(|scope| {
        for thread in 0..num_threads {
            let work = &work;
            scope.spawn(move || work(thread));
        }
    });

    let mut merged = merged_stats.into_inner().unwrap();
    merged.start_time = stats.start_time;
    merged.solutions = found.into_inner().min(cap);
    ParallelResult {
        solutions: Vec::new(),
        stats: merged,
        exhausted: !incomplete.into_inner(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::search::solve_grid;
    use std::collections::HashSet;
    use std::sync::Arc;

    /// 3x3 fixture with known solutions: TIN/ACE/PET (columns TAP/ICE/NET)
    /// and its transpose. All six words are distinct, so both fills pass the
    /// duplicate check.
    fn fixture() -> (&'static str, Dictionary) {
        let grid_text = "3 3\n...\n...\n...\n";
        let dict = Dictionary::parse("TIN;50\nACE;50\nPET;50\nTAP;50\nICE;50\nNET;50\n").unwrap();
        (grid_text, dict)
    }

    fn quiet_config() -> SearchConfig {
        SearchConfig {
            progress_interval: 0,
            ..SearchConfig::default()
        }
    }

    #[test]
    fn test_parallel_matches_sequential() {
        let (grid_text, dict) = fixture();
        let grid = Grid::parse(grid_text).unwrap();
        let seq = solve_grid(&grid, &dict, &quiet_config(), 0, None);
        assert!(seq.exhausted);
        assert!(seq.solutions.len() >= 2, "fixture must have solutions");

        let par = solve_parallel(grid_text, &dict, &quiet_config(), 2, 0);
        assert!(par.exhausted);
        let seq_set: HashSet<&str> = seq.solutions.iter().map(|s| s.grid_text.as_str()).collect();
        let par_set: HashSet<&str> = par.solutions.iter().map(|s| s.grid_text.as_str()).collect();
        assert_eq!(seq_set, par_set);
    }

    #[test]
    fn test_parallel_solution_cap_is_exact_and_not_exhausted() {
        let (grid_text, dict) = fixture();
        // The fixture has at least two solutions; capping at one must return
        // exactly one and must not claim the space was exhausted.
        let config = SearchConfig {
            max_solutions: 1,
            ..quiet_config()
        };
        let par = solve_parallel(grid_text, &dict, &config, 2, 0);
        assert_eq!(par.solutions.len(), 1);
        assert!(!par.exhausted);
    }

    #[test]
    #[should_panic(expected = "a scoped thread panicked")]
    fn a_panicking_thread_does_not_hang_the_others() {
        let (grid_text, dict) = fixture();
        let progress = ParallelProgress::new(3);
        std::thread::scope(|scope| {
            scope.spawn(|| {
                while progress.running.load(Ordering::SeqCst) {
                    std::thread::yield_now();
                }
            });
            let config = quiet_config();
            solve_parallel_streaming(grid_text, &dict, &config, 3, 0, Some(&progress), &|_| {
                panic!("callback failed")
            });
        });
    }

    #[test]
    fn cancelled_searches_stop_and_are_not_exhausted() {
        let (grid_text, dict) = fixture();
        let config = SearchConfig {
            cancel: Some(Arc::new(AtomicBool::new(true))),
            ..quiet_config()
        };
        let par = solve_parallel(grid_text, &dict, &config, 2, 0);
        assert!(!par.exhausted && par.solutions.is_empty());
        let grid = Grid::parse(grid_text).unwrap();
        let seq = solve_grid(&grid, &dict, &config, 0, None);
        assert!(!seq.exhausted && seq.solutions.is_empty());
        assert_eq!(seq.stats.nodes, 0);
    }
}
