//! Shared test utilities for the solver crate.

use orca_core::dict::Dictionary;
use orca_core::grid::Grid;

use crate::state::SolverState;
use crate::word_lists::WordLists;

/// 16 three-letter words. Too few to fill an open 3x3 grid.
pub fn test_dict() -> Dictionary {
    let words = "CAT CAR COT DOG DOT ARC RAT TAR OAT ATE TOE ORE ACE AGE ROT OAR";
    let lines: String = words.split(' ').map(|w| format!("{w};1\n")).collect();
    Dictionary::parse(&lines).unwrap()
}

/// A third of all three-letter words over A-E: plenty of fills for an open 3x3 grid.
pub fn open_square_dict() -> Dictionary {
    let letter = |i: usize| (b'A' + (i % 5) as u8) as char;
    let words = (0..125).step_by(3);
    let lines: String = words
        .map(|i| format!("{}{}{};1\n", letter(i / 25), letter(i / 5), letter(i)))
        .collect();
    Dictionary::parse(&lines).unwrap()
}

/// Initialize solver state from a grid and dictionary.
pub fn init_state(grid: &Grid, dict: &Dictionary) -> SolverState {
    SolverState::new(WordLists::new(grid, dict).domains())
}
