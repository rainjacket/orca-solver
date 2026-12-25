//! The Orca solver: finds every fill of a grid by trying letters one cell at a time and
//! propagating the consequences.
//!
//! Start with [`solve_grid`] or [`solve_parallel`], or their `_streaming` versions if
//! there may be many solutions. [`generate_partitions`] divides a search into parts that
//! can run separately.

mod branch;
mod constraint;
mod parallel;
mod partition;
mod problem;
mod propagate;
mod search;
mod state;
mod stats;
#[cfg(test)]
mod test_utils;
mod witnesses;
mod word_lists;

pub use parallel::{solve_parallel, solve_parallel_streaming, ParallelProgress, ParallelResult};
pub use partition::{generate_partitions, PartitionSpec, DEFAULT_MAX_PARTITIONS};
pub use search::{
    prepare_search, resolve_cell, solve_grid, solve_grid_streaming, PartitionResult,
    PrepareOutcome, PreparedSearch, SearchConfig, Solution,
};
pub use stats::SolverStats;
