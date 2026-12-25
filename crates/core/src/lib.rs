//! Core data structures for the Orca crossword filler: grids, dictionaries, and sets
//! of candidate words.

pub mod bitset;
pub mod dict;
pub mod domain;
pub mod grid;

pub use bitset::BitSet;
pub use dict::Dictionary;
pub use grid::Grid;
