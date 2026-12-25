//! Search statistics.

use std::fmt;
use std::time::Instant;

/// Counters for what a search did.
#[derive(Debug, Clone, Default)]
pub struct SolverStats {
    /// States visited, each of which is a cell to branch on or a complete fill.
    pub nodes: u64,
    /// Letters tried that left some slot without words.
    pub backtracks: u64,
    /// Times a slot lost words during propagation.
    pub propagations: u64,
    /// Times propagation left a slot without words.
    pub wipeouts: u64,
    /// Valid fills found.
    pub solutions: u64,
    /// Complete fills rejected for a repeated word or a shared substring.
    pub rejected: u64,
    pub start_time: Option<Instant>,
}

impl SolverStats {
    pub fn start(&mut self) {
        self.start_time = Some(Instant::now());
    }

    pub fn elapsed_secs(&self) -> f64 {
        self.start_time
            .map(|t| t.elapsed().as_secs_f64())
            .unwrap_or(0.0)
    }

    /// Add the counters of another search. Leaves `start_time` alone.
    pub fn merge(&mut self, other: &SolverStats) {
        self.nodes += other.nodes;
        self.backtracks += other.backtracks;
        self.propagations += other.propagations;
        self.wipeouts += other.wipeouts;
        self.solutions += other.solutions;
        self.rejected += other.rejected;
    }

    pub fn nodes_per_sec(&self) -> f64 {
        let elapsed = self.elapsed_secs();
        if elapsed > 0.0 {
            self.nodes as f64 / elapsed
        } else {
            0.0
        }
    }
}

impl fmt::Display for SolverStats {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "nodes={} bt={} prop={} wipe={} dupe={} sol={} {:.1}s ({:.0} n/s)",
            self.nodes,
            self.backtracks,
            self.propagations,
            self.wipeouts,
            self.rejected,
            self.solutions,
            self.elapsed_secs(),
            self.nodes_per_sec(),
        )
    }
}
