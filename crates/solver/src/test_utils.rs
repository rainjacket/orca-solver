//! Dictionaries and setup shared by tests.

use orca_core::dict::Dictionary;
use orca_core::grid::Grid;

use crate::constraint::ConstraintGraph;
use crate::state::SolverState;
use crate::word_lists::WordLists;

/// 16 three-letter words. Too few to fill an open 3x3 grid.
pub fn test_dict() -> Dictionary {
    let words = "CAT CAR COT DOG DOT ARC RAT TAR OAT ATE TOE ORE ACE AGE ROT OAR";
    let lines: String = words.split(' ').map(|w| format!("{w};1\n")).collect();
    Dictionary::parse(&lines).unwrap()
}

/// The first `count` three-letter words, in alphabetical order, over the first `letters`
/// letters.
pub fn words_in_order(letters: usize, count: usize) -> Dictionary {
    dictionary_of(letters, 0..count)
}

/// A third of all three-letter words over A-E: plenty of fills for an open 3x3 grid.
pub fn open_square_dict() -> Dictionary {
    dictionary_of(5, (0..125).step_by(3))
}

/// The three-letter words with the given positions in alphabetical order, over the first
/// `letters` letters.
fn dictionary_of(letters: usize, numbers: impl Iterator<Item = usize>) -> Dictionary {
    let letter = |i: usize| (b'A' + (i % letters) as u8) as char;
    let word = |i| [i / letters / letters, i / letters, i].map(letter);
    let lines = numbers.map(|i| format!("{};1\n", String::from_iter(word(i))));
    Dictionary::parse(&lines.collect::<String>()).unwrap()
}

/// The fixed parts of a search, and its state before any propagation.
pub fn set_up<'d>(
    grid: &Grid,
    dict: &'d Dictionary,
) -> (ConstraintGraph, WordLists<'d>, SolverState) {
    let lists = WordLists::new(grid, dict);
    let state = SolverState::new(lists.domains());
    (ConstraintGraph::from_grid(grid), lists, state)
}
