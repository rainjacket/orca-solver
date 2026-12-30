//! Parallel search: threads work through a shared queue of partitions, splitting those that
//! take long.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Condvar, Mutex, MutexGuard};

use orca_core::dict::Dictionary;
use orca_core::grid::Grid;

use crate::partition::{generate_partitions, PartitionSpec};
use crate::search::{solve_grid_streaming, SearchConfig, Solution};
use crate::stats::SolverStats;

/// How a parallel search went.
pub struct ParallelResult {
    /// The combined counters of all partitions.
    pub stats: SolverStats,
    /// Whether the search finished instead of being stopped.
    pub exhausted: bool,
}

/// The progress of a parallel search, for another thread to watch.
pub struct ParallelProgress {
    /// The seeds of each thread's current partition, or empty when it has none.
    pub thread_descriptions: Vec<Mutex<String>>,
    pub completed_partitions: AtomicU64,
    /// Grows when a partition splits.
    pub total_partitions: AtomicU64,
    /// Nodes visited in completed partitions.
    pub total_nodes: AtomicU64,
    pub total_solutions: AtomicU64,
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
    /// A stack: searching what a split handed off before anything older keeps this from
    /// growing for as long as the search runs.
    waiting: Vec<PartitionSpec>,
    active: usize,
}

impl WorkQueue {
    fn new(specs: Vec<PartitionSpec>) -> Self {
        WorkQueue {
            state: Mutex::new(QueueState {
                waiting: specs,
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
            if let Some(spec) = state.waiting.pop() {
                state.active += 1;
                return Some((spec, ActiveGuard(self)));
            }
            if state.active == 0 {
                return None;
            }
            state = self.changed.wait(state).unwrap_or_else(|e| e.into_inner());
        }
    }

    /// Queue the partitions that a split handed off.
    fn add(&self, specs: Vec<PartitionSpec>) {
        self.lock().waiting.extend(specs);
        self.changed.notify_all();
    }
}

/// Counts a partition as active until dropped, even if its thread panics.
struct ActiveGuard<'a>(&'a WorkQueue);

impl Drop for ActiveGuard<'_> {
    fn drop(&mut self) {
        let mut state = self.0.lock();
        state.active -= 1;
        if std::thread::panicking() {
            // The panic reaches the caller only once the other threads stop, so don't let
            // them start anything new.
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

/// Find every fill of a grid, using `num_threads` threads.
pub fn solve_parallel(
    grid: &Grid,
    dict: &Dictionary,
    config: &SearchConfig,
    num_threads: usize,
) -> (Vec<Solution>, ParallelResult) {
    let solutions = Mutex::new(Vec::new());
    let result = solve_parallel_streaming(grid, dict, config, num_threads, None, &|solution| {
        solutions.lock().unwrap().push(solution)
    });
    (solutions.into_inner().unwrap(), result)
}

/// Like [`solve_parallel`], but passes each solution to `on_solution` as it is found.
/// `on_solution` is called from the search threads, possibly at the same time.
/// `progress` can be watched from another thread.
pub fn solve_parallel_streaming(
    grid: &Grid,
    dict: &Dictionary,
    config: &SearchConfig,
    num_threads: usize,
    progress: Option<&ParallelProgress>,
    on_solution: &(dyn Fn(Solution) + Sync),
) -> ParallelResult {
    let _finish = progress.map(FinishGuard);
    let mut stats = SolverStats::default();
    stats.start();

    // Enough partitions to keep the threads evenly busy, but not so many that generating
    // them takes long.
    let specs = generate_partitions(grid, dict, config, num_threads * 16);
    if let Some(p) = progress {
        p.total_partitions
            .store(specs.len() as u64, Ordering::Relaxed);
    }

    let queue = WorkQueue::new(specs);
    let found = AtomicU64::new(0);
    // Set when a partition is stopped or never started, or a solution past the cap is
    // discarded.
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
            let part_grid = Grid::parse(&spec.grid_text).expect("a partition is a valid grid");
            describe(thread, &spec.seed_desc);

            let result = solve_grid_streaming(&part_grid, dict, &config, &mut |solution| {
                // Each partition applies the cap to itself only.
                if found.fetch_add(1, Ordering::Relaxed) >= cap {
                    incomplete.store(true, Ordering::Relaxed);
                    return;
                }
                if let Some(p) = progress {
                    p.total_solutions.fetch_add(1, Ordering::Relaxed);
                }
                on_solution(solution);
            });

            if let Some(p) = progress {
                p.total_partitions
                    .fetch_add(result.sub_partitions.len() as u64, Ordering::Relaxed);
                p.completed_partitions.fetch_add(1, Ordering::Relaxed);
                p.total_nodes
                    .fetch_add(result.stats.nodes, Ordering::Relaxed);
            }
            queue.add(result.sub_partitions);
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

    /// Has two solutions: TIN/ACE/PET and its transpose, TAP/ICE/NET.
    fn fixture() -> (Grid, Dictionary) {
        let grid = Grid::parse("3 3\n...\n...\n...\n").unwrap();
        let dict = Dictionary::parse("TIN;50\nACE;50\nPET;50\nTAP;50\nICE;50\nNET;50\n").unwrap();
        (grid, dict)
    }

    fn quiet_config() -> SearchConfig {
        SearchConfig {
            progress_interval: 0,
            ..SearchConfig::default()
        }
    }

    #[test]
    fn test_parallel_matches_sequential() {
        let (grid, dict) = fixture();
        let (seq_solutions, seq) = solve_grid(&grid, &dict, &quiet_config());
        assert!(seq.exhausted);
        assert!(seq_solutions.len() >= 2, "fixture must have solutions");

        let (par_solutions, par) = solve_parallel(&grid, &dict, &quiet_config(), 2);
        assert!(par.exhausted);
        let seq_set: HashSet<&str> = seq_solutions.iter().map(|s| s.grid_text.as_str()).collect();
        let par_set: HashSet<&str> = par_solutions.iter().map(|s| s.grid_text.as_str()).collect();
        assert_eq!(seq_set, par_set);
    }

    #[test]
    fn split_partitions_are_searched_before_older_ones() {
        let spec = |name: &str| PartitionSpec {
            grid_text: String::new(),
            seed_desc: name.to_string(),
        };
        let queue = WorkQueue::new(vec![spec("original")]);
        queue.add(vec![spec("shallow child"), spec("deep child")]);
        let next = || queue.next().unwrap().0.seed_desc;
        assert_eq!(
            [next(), next(), next()],
            ["deep child", "shallow child", "original"]
        );
        assert!(queue.next().is_none());
    }

    #[test]
    fn test_parallel_solution_cap_is_exact_and_not_exhausted() {
        let (grid, dict) = fixture();
        let config = SearchConfig {
            max_solutions: 1,
            ..quiet_config()
        };
        let (par_solutions, par) = solve_parallel(&grid, &dict, &config, 2);
        assert_eq!(par_solutions.len(), 1);
        assert!(!par.exhausted);
    }

    #[test]
    #[should_panic(expected = "a scoped thread panicked")]
    fn a_panicking_thread_does_not_hang_the_others() {
        let (grid, dict) = fixture();
        let progress = ParallelProgress::new(3);
        std::thread::scope(|scope| {
            scope.spawn(|| {
                while progress.running.load(Ordering::SeqCst) {
                    std::thread::yield_now();
                }
            });
            let config = quiet_config();
            solve_parallel_streaming(&grid, &dict, &config, 3, Some(&progress), &|_| {
                panic!("callback failed")
            });
        });
    }

    #[test]
    fn cancelled_searches_stop_and_are_not_exhausted() {
        let (grid, dict) = fixture();
        let config = SearchConfig {
            cancel: Some(Arc::new(AtomicBool::new(true))),
            ..quiet_config()
        };
        let (par_solutions, par) = solve_parallel(&grid, &dict, &config, 2);
        assert!(!par.exhausted && par_solutions.is_empty());
        let (seq_solutions, seq) = solve_grid(&grid, &dict, &config);
        assert!(!seq.exhausted && seq_solutions.is_empty());
        assert_eq!(seq.stats.nodes, 0);
    }
}
