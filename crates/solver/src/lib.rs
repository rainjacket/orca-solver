//! The Orca search engine: AC-3 constraint propagation with cell-level
//! branching, exhaustive by construction, plus partition generation and
//! shared-queue parallel search. Entry points: [`solve_grid`] and
//! [`solve_parallel`], and their `_streaming` versions for searches with many
//! solutions.

mod constraint;
mod parallel;
mod partition;
mod propagate;
mod search;
mod state;
mod stats;
#[cfg(test)]
mod test_utils;
mod witnesses;
mod word_lists;

pub use parallel::{solve_parallel, solve_parallel_streaming, ParallelProgress, ParallelResult};
pub use partition::{generate_partitions, PartitionSpec, SeedCell, DEFAULT_MAX_PARTITIONS};
pub use search::{
    prepare_search, resolve_cell, solve_grid, solve_grid_streaming, CellSymInfo, PartitionResult,
    PrepareOutcome, PreparedSearch, SearchConfig, Solution, SubPartition,
};
pub use stats::SolverStats;
