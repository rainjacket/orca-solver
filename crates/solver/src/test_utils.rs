//! Shared test utilities for the solver crate.

use orca_core::dict::Dictionary;
use orca_core::grid::Grid;

use crate::state::SolverState;
use crate::word_lists::WordLists;

/// 16 three-letter words, enough variety for 3x3 grids.
pub fn test_dict() -> Dictionary {
    let words = "CAT CAR COT DOG DOT ARC RAT TAR OAT ATE TOE ORE ACE AGE ROT OAR";
    let lines: String = words.split(' ').map(|w| format!("{w};1\n")).collect();
    Dictionary::parse(&lines).unwrap()
}

/// Initialize solver state from a grid and dictionary.
pub fn init_state(grid: &Grid, dict: &Dictionary) -> SolverState {
    SolverState::new(WordLists::new(grid, dict).domains())
}
