//! Crossword grids: parsing `.grid` files, and finding the slots and where they cross.

use anyhow::{bail, Context, Result};
use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::path::Path;

use crate::bitset::letters;

/// A cell of a grid.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cell {
    Black,
    /// Takes any letter.
    Fill,
    /// Needs no letter. Slots that cross here don't constrain each other.
    Wild,
    /// Filled in from the start with a letter (0-25).
    Letter(u8),
    /// Takes only the letters in a mask.
    Subset(u32),
}

impl Cell {
    pub fn is_open(&self) -> bool {
        !matches!(self, Cell::Black)
    }

    /// The character for this cell in a grid. Subsets have none, so they show as `.`.
    fn to_char(self) -> char {
        match self {
            Cell::Black => '#',
            Cell::Fill | Cell::Subset(_) => '.',
            Cell::Wild => '*',
            Cell::Letter(l) => (b'A' + l) as char,
        }
    }

    /// Whether this cell needs a letter.
    pub fn is_constrained(&self) -> bool {
        matches!(self, Cell::Fill | Cell::Letter(_) | Cell::Subset(_))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Direction {
    Across,
    Down,
}

impl fmt::Display for Direction {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Direction::Across => write!(f, "Across"),
            Direction::Down => write!(f, "Down"),
        }
    }
}

/// A run of 3 or more cells between black squares, across or down. Shorter runs are
/// neither filled nor checked. A slot's id is its index in `Grid::slots`.
#[derive(Debug, Clone)]
pub struct Slot {
    pub direction: Direction,
    /// The (row, col) of the first cell.
    pub start: (usize, usize),
    pub len: usize,
    /// The (row, col) of every cell.
    pub cells: Vec<(usize, usize)>,
    /// Whether any cell needs a letter.
    pub constrained: bool,
    /// Whether some cells need a letter and others are wild. Some word must still fit
    /// such a slot, but the search doesn't pick which.
    ///
    /// If a fill leaves only one word that fits, that word counts as part of the fill:
    /// it is checked for repeats and shared substrings, and shown in the wild cells. If
    /// several fit, the wild cells stay `*`.
    pub check_only: bool,
    /// A mask of the letters allowed in each cell, or `None` if the grid allows any.
    pub pattern: Vec<Option<u32>>,
}

impl Slot {
    fn new(grid: &[Vec<Cell>], direction: Direction, cells: &[(usize, usize)]) -> Self {
        let kinds = || cells.iter().map(|&(r, c)| grid[r][c]);
        let constrained = kinds().any(|cell| cell.is_constrained());
        Slot {
            direction,
            start: cells[0],
            len: cells.len(),
            cells: cells.to_vec(),
            constrained,
            check_only: constrained && kinds().any(|cell| cell == Cell::Wild),
            pattern: kinds()
                .map(|cell| match cell {
                    Cell::Letter(l) => Some(1 << l),
                    Cell::Subset(mask) => Some(mask),
                    _ => None,
                })
                .collect(),
        }
    }

    /// Whether the search must assign this slot a word.
    pub fn is_fill(&self) -> bool {
        self.constrained && !self.check_only
    }
}

/// The longest slot allowed. Grids may be larger if black squares keep every slot within
/// this.
pub const MAX_SLOT_LEN: usize = 32;

/// One cell of a slot, by its position along the slot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SlotPos {
    pub slot_id: usize,
    pub pos: usize,
}

/// A cell shared by two slots.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Crossing {
    pub a: SlotPos,
    pub b: SlotPos,
}

/// Whether a line is a comment. This only applies before the dimensions line: after it,
/// `#` is a black square.
fn is_comment_line(line: &str) -> bool {
    line.starts_with("# ") || line == "#"
}

/// The scan tier of a cell without a digit, which comes after all others.
pub const UNTIERED: u8 = u8::MAX;

/// Parse a row into its cells and their scan tiers. `[AEI]` is a cell that takes only
/// those letters, and a digit is an open cell with that scan tier.
fn parse_grid_row(line: &str) -> Result<(Vec<Cell>, Vec<u8>)> {
    let mut cells = Vec::new();
    let mut tiers = Vec::new();
    let mut chars = line.chars().peekable();
    while let Some(&ch) = chars.peek() {
        if ch == '[' {
            chars.next();
            let mut mask = 0u32;
            loop {
                match chars.next() {
                    Some(']') => break,
                    Some(c) if c.is_ascii_uppercase() => {
                        mask |= 1u32 << (c as u8 - b'A');
                    }
                    Some(c) => bail!("Invalid character '{}' in bracket notation", c),
                    None => bail!("Unclosed bracket notation"),
                }
            }
            // Count the mask, not the characters: [AA] is a single letter.
            let count = mask.count_ones();
            if count == 0 {
                bail!("Empty bracket notation");
            } else if count == 1 {
                let letter = mask.trailing_zeros() as u8;
                cells.push(Cell::Letter(letter));
            } else if count == 26 {
                cells.push(Cell::Fill);
            } else {
                cells.push(Cell::Subset(mask));
            }
            tiers.push(UNTIERED);
        } else {
            chars.next();
            cells.push(match ch {
                '#' => Cell::Black,
                '.' => Cell::Fill,
                '*' => Cell::Wild,
                'A'..='Z' => Cell::Letter(ch as u8 - b'A'),
                '0'..='9' => Cell::Fill,
                _ => bail!("Invalid grid character: '{}'", ch),
            });
            tiers.push(if ch.is_ascii_digit() {
                ch as u8 - b'0'
            } else {
                UNTIERED
            });
        }
    }
    Ok((cells, tiers))
}

/// The byte range of each cell in a row of grid text: one character, or a whole `[...]`.
pub fn cell_ranges(line: &str) -> Vec<(usize, usize)> {
    let mut ranges = Vec::new();
    let bytes = line.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'[' {
            let start = i;
            i += 1;
            while i < bytes.len() && bytes[i] != b']' {
                i += 1;
            }
            if i < bytes.len() {
                i += 1;
            }
            ranges.push((start, i));
        } else {
            ranges.push((i, i + 1));
            i += 1;
        }
    }
    ranges
}

/// Find the slots in one direction, going through `outer_len` lines of `inner_len` cells.
/// `to_rc` turns a line and a position in it into (row, col).
fn find_slots(
    cells: &[Vec<Cell>],
    direction: Direction,
    outer_len: usize,
    inner_len: usize,
    to_rc: fn(usize, usize) -> (usize, usize),
) -> Vec<Slot> {
    let mut slots = Vec::new();
    for outer in 0..outer_len {
        let line: Vec<_> = (0..inner_len).map(|inner| to_rc(outer, inner)).collect();
        for run in line.split(|&(r, c)| !cells[r][c].is_open()) {
            if run.len() >= 3 {
                slots.push(Slot::new(cells, direction, run));
            }
        }
    }
    slots
}

/// Find the cells shared by two slots, row by row. Leaves out wild cells, where crossing
/// slots don't constrain each other.
fn find_crossings(cells: &[Vec<Cell>], slots: &[Slot]) -> Vec<Crossing> {
    let mut by_cell: BTreeMap<(usize, usize), Vec<SlotPos>> = BTreeMap::new();
    for (slot_id, slot) in slots.iter().enumerate() {
        for (pos, &cell) in slot.cells.iter().enumerate() {
            by_cell
                .entry(cell)
                .or_default()
                .push(SlotPos { slot_id, pos });
        }
    }
    let mut crossings = Vec::new();
    for ((r, c), members) in by_cell {
        if let [a, b] = members[..] {
            if cells[r][c] != Cell::Wild {
                crossings.push(Crossing { a, b });
            }
        }
    }
    crossings
}

/// A parsed grid.
#[derive(Debug, Clone)]
pub struct Grid {
    /// The text this grid was parsed from.
    pub text: String,
    pub rows: usize,
    pub cols: usize,
    pub cells: Vec<Vec<Cell>>,
    /// The scan tier of each cell: its digit, or `UNTIERED`. The search considers lower
    /// tiers first when choosing where to branch.
    pub scan_tier: Vec<Vec<u8>>,
    pub slots: Vec<Slot>,
    pub crossings: Vec<Crossing>,
}

impl Grid {
    /// Load a `.grid` file.
    pub fn load(path: &Path) -> Result<Self> {
        let content = fs::read_to_string(path)
            .with_context(|| format!("Failed to read grid file: {}", path.display()))?;
        Self::parse(&content)
    }

    /// Parse the text of a `.grid` file.
    pub fn parse(content: &str) -> Result<Self> {
        let mut all_lines = content.lines().map(|l| l.trim()).filter(|l| !l.is_empty());

        let dims_line = loop {
            match all_lines.next() {
                Some(line) if is_comment_line(line) => continue,
                Some(line) => break line,
                None => bail!("Empty grid file"),
            }
        };

        let dims: Vec<usize> = dims_line
            .split_whitespace()
            .map(|s| s.parse::<usize>())
            .collect::<std::result::Result<Vec<_>, _>>()
            .context("Failed to parse grid dimensions")?;

        if dims.len() != 2 {
            bail!("Expected 2 dimensions (rows cols), got {}", dims.len());
        }

        let rows = dims[0];
        let cols = dims[1];

        let lines: Vec<&str> = all_lines.collect();

        if lines.len() != rows {
            bail!("Expected {} rows of grid data, got {}", rows, lines.len());
        }

        let mut cells = Vec::with_capacity(rows);
        let mut scan_tier = Vec::with_capacity(rows);
        for (r, line) in lines.iter().enumerate() {
            let (row, tier_row) = parse_grid_row(line).with_context(|| format!("Row {}", r))?;
            if row.len() != cols {
                bail!("Row {} has {} columns, expected {}", r, row.len(), cols);
            }
            cells.push(row);
            scan_tier.push(tier_row);
        }

        let mut slots = find_slots(&cells, Direction::Across, rows, cols, |r, c| (r, c));
        slots.extend(find_slots(&cells, Direction::Down, cols, rows, |c, r| {
            (r, c)
        }));
        if let Some(slot) = slots.iter().find(|slot| slot.len > MAX_SLOT_LEN) {
            bail!(
                "{} entry at ({}, {}) has length {}; maximum supported entry length is {}",
                slot.direction,
                slot.start.0,
                slot.start.1,
                slot.len,
                MAX_SLOT_LEN
            );
        }
        let crossings = find_crossings(&cells, &slots);

        Ok(Grid {
            text: content.to_string(),
            rows,
            cols,
            cells,
            scan_tier,
            slots,
            crossings,
        })
    }

    /// The (row, col) of a slot's cell.
    pub fn coords(&self, cell: SlotPos) -> (usize, usize) {
        self.slots[cell.slot_id].cells[cell.pos]
    }

    /// The grid as text, one line per row, with the assigned words filled in.
    /// `assignments` has an entry for each slot.
    pub fn format_filled(&self, assignments: &[Option<&str>]) -> String {
        let mut display: Vec<Vec<char>> = self
            .cells
            .iter()
            .map(|row| row.iter().map(|cell| cell.to_char()).collect())
            .collect();

        for (slot_id, slot) in self.slots.iter().enumerate() {
            if let Some(Some(word)) = assignments.get(slot_id) {
                for (pos, &(r, c)) in slot.cells.iter().enumerate() {
                    if let Some(ch) = word.as_bytes().get(pos) {
                        display[r][c] = *ch as char;
                    }
                }
            }
        }

        display
            .iter()
            .map(|row| row.iter().collect::<String>())
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// Whether the grid is its own mirror image across the main diagonal, so that every
    /// fill has a mirrored one. Mirrored cells must match exactly: if they allowed
    /// different letters, some fills would have no mirror image, and symmetry breaking
    /// could lose them.
    pub fn has_diagonal_symmetry(&self) -> bool {
        self.rows == self.cols
            && (0..self.rows)
                .all(|r| (r + 1..self.cols).all(|c| self.cells[r][c] == self.cells[c][r]))
    }
}

/// The index of the first row in the lines of a grid, after any comments and the
/// dimensions.
fn find_data_start<'a>(mut lines: impl Iterator<Item = &'a str>) -> usize {
    let is_dimensions = |line: &str| !line.trim().is_empty() && !is_comment_line(line.trim());
    lines.position(is_dimensions).map_or(0, |i| i + 1)
}

/// The lines of grid text that hold its rows.
pub fn grid_data_lines(text: &str) -> Vec<&str> {
    text.lines().skip(find_data_start(text.lines())).collect()
}

/// Replace one cell in a row of grid text. Does nothing if there is no such column.
fn replace_cell_in_line(line: &str, col: usize, replacement: &str) -> String {
    let ranges = cell_ranges(line);
    if col >= ranges.len() {
        return line.to_string();
    }
    let (start, end) = ranges[col];
    let mut result = String::with_capacity(line.len());
    result.push_str(&line[..start]);
    result.push_str(replacement);
    result.push_str(&line[end..]);
    result
}

/// Replace one cell in grid text with `token`, such as `A` or `[AEI]`. Does nothing if
/// there is no such cell.
pub fn set_cell_in_grid_text(grid_text: &str, row: usize, col: usize, token: &str) -> String {
    let mut lines: Vec<String> = grid_text.lines().map(|l| l.to_string()).collect();
    let data_start = find_data_start(grid_text.lines());

    let line_idx = data_start + row;
    if line_idx < lines.len() {
        lines[line_idx] = replace_cell_in_line(&lines[line_idx], col, token);
    }

    lines.join("\n")
}

impl fmt::Display for Grid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for row in &self.cells {
            for cell in row {
                match cell {
                    Cell::Subset(mask) => {
                        let letters: String =
                            letters(*mask).map(|l| (b'A' + l as u8) as char).collect();
                        write!(f, "[{letters}]")?;
                    }
                    _ => write!(f, "{}", cell.to_char())?,
                }
            }
            writeln!(f)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fill_word_in_grid_text(grid_text: &str, cells: &[(usize, usize)], word: &str) -> String {
        let letters = cells.iter().zip(word.chars());
        letters.fold(grid_text.to_string(), |text, (&(row, col), letter)| {
            set_cell_in_grid_text(&text, row, col, &letter.to_string())
        })
    }

    #[test]
    fn test_parse_simple() {
        let grid_str = "5 5\n.....\n.....\n.....\n.....\n.....\n";
        let grid = Grid::parse(grid_str).unwrap();
        assert_eq!(grid.rows, 5);
        assert_eq!(grid.cols, 5);
        assert_eq!(grid.slots.len(), 10); // 5 across + 5 down
    }

    #[test]
    fn test_parse_with_blacks() {
        let grid_str = "5 5\n..#..\n.....\n#...#\n.....\n..#..\n";
        let grid = Grid::parse(grid_str).unwrap();
        assert_eq!(grid.rows, 5);
        assert_eq!(grid.cols, 5);
        // Rows and columns 1 to 3. The outer ones have only 2-cell runs.
        assert_eq!(grid.slots.len(), 6);
        for slot in &grid.slots {
            assert!(slot.len >= 3);
        }
    }

    #[test]
    fn test_slot_extraction() {
        let grid_str = "3 3\n...\n...\n...\n";
        let grid = Grid::parse(grid_str).unwrap();
        assert_eq!(grid.slots.len(), 6); // 3 across + 3 down
        for slot in &grid.slots {
            assert_eq!(slot.len, 3);
        }
    }

    #[test]
    fn test_slot_too_short() {
        let grid_str = "3 3\n..#\n..#\n###\n";
        let grid = Grid::parse(grid_str).unwrap();
        assert_eq!(grid.slots.len(), 0);
    }

    #[test]
    fn test_crossings() {
        let grid_str = "3 3\n...\n...\n...\n";
        let grid = Grid::parse(grid_str).unwrap();
        assert_eq!(grid.crossings.len(), 9);
    }

    #[test]
    fn test_wild_cells() {
        let grid_str = "3 5\n*...*\n.....\n*...*\n";
        let grid = Grid::parse(grid_str).unwrap();
        assert_eq!(grid.cells[0][0], Cell::Wild);
        assert_eq!(grid.cells[0][4], Cell::Wild);
        for crossing in &grid.crossings {
            let (r, c) = grid.coords(crossing.a);
            assert_ne!(grid.cells[r][c], Cell::Wild);
        }
    }

    #[test]
    fn test_prefilled_letters() {
        let grid_str = "3 3\nA..\n...\n..C\n";
        let grid = Grid::parse(grid_str).unwrap();
        assert_eq!(grid.cells[0][0], Cell::Letter(0)); // A
        assert_eq!(grid.cells[2][2], Cell::Letter(2)); // C
    }

    #[test]
    fn test_scan_tier_digits() {
        let grid = Grid::parse("1 5\n0.9.#\n").unwrap();
        assert_eq!(grid.cells[0][0], Cell::Fill);
        assert_eq!(grid.cells[0][2], Cell::Fill);
        assert_eq!(grid.scan_tier[0][0], 0);
        assert_eq!(grid.scan_tier[0][1], UNTIERED);
        assert_eq!(grid.scan_tier[0][2], 9);
        assert_eq!(grid.scan_tier[0][3], UNTIERED);
        assert_eq!(grid.scan_tier[0][4], UNTIERED);
        let g2 = Grid::parse("1 3\n0.1\n").unwrap();
        assert!(g2.slots[0].constrained);
        let g3 = Grid::parse("1 3\n...\n").unwrap();
        assert!(g3.scan_tier[0].iter().all(|&t| t == UNTIERED));
    }

    #[test]
    fn test_constrained_slot() {
        let grid_str = "1 5\n*...*\n";
        let grid = Grid::parse(grid_str).unwrap();
        assert_eq!(grid.slots.len(), 1);
        assert!(grid.slots[0].constrained);
    }

    #[test]
    fn test_all_wild_slot() {
        let grid_str = "1 5\n*****\n";
        let grid = Grid::parse(grid_str).unwrap();
        assert_eq!(grid.slots.len(), 1);
        assert!(!grid.slots[0].constrained);
    }

    #[test]
    fn test_comments_ignored() {
        let grid_str = "# This is a comment\n# Another comment\n3 3\n...\n...\n...\n";
        let grid = Grid::parse(grid_str).unwrap();
        assert_eq!(grid.rows, 3);
        assert_eq!(grid.cols, 3);
    }

    #[test]
    fn test_fill_word_in_grid_text() {
        let grid_str = "3 3\n...\n...\n...\n";
        let grid = Grid::parse(grid_str).unwrap();
        let cells = &grid.slots[0].cells;
        let filled = fill_word_in_grid_text(grid_str, cells, "CAT");
        let parsed = Grid::parse(&filled).unwrap();
        assert_eq!(parsed.cells[0][0], Cell::Letter(2)); // C
        assert_eq!(parsed.cells[0][1], Cell::Letter(0)); // A
        assert_eq!(parsed.cells[0][2], Cell::Letter(19)); // T
        assert_eq!(parsed.cells[1][0], Cell::Fill); // unchanged
    }

    #[test]
    fn test_fill_word_in_grid_text_with_comments() {
        let grid_str = "# A comment\n3 3\n...\n...\n...\n";
        let grid = Grid::parse(grid_str).unwrap();
        let cells = &grid.slots[0].cells;
        let filled = fill_word_in_grid_text(grid_str, cells, "DOG");
        let parsed = Grid::parse(&filled).unwrap();
        assert_eq!(parsed.cells[0][0], Cell::Letter(3)); // D
        assert_eq!(parsed.cells[0][1], Cell::Letter(14)); // O
        assert_eq!(parsed.cells[0][2], Cell::Letter(6)); // G
    }

    #[test]
    fn test_set_cell_in_grid_text() {
        let grid_str = "3 3\n...\n...\n...\n";
        let filled = set_cell_in_grid_text(grid_str, 1, 1, "X");
        let parsed = Grid::parse(&filled).unwrap();
        assert_eq!(parsed.cells[1][1], Cell::Letter(23)); // X
        assert_eq!(parsed.cells[0][0], Cell::Fill); // unchanged
    }

    #[test]
    fn test_format_filled() {
        let grid_str = "3 3\n...\n...\n...\n";
        let grid = Grid::parse(grid_str).unwrap();
        // Across slots come first.
        let mut assignments: Vec<Option<&str>> = vec![None; grid.slots.len()];
        assignments[0] = Some("CAT");
        assignments[1] = Some("DOG");
        assignments[2] = Some("RAT");
        let filled = grid.format_filled(&assignments);
        let lines: Vec<&str> = filled.lines().collect();
        assert_eq!(lines[0], "CAT");
        assert_eq!(lines[1], "DOG");
        assert_eq!(lines[2], "RAT");
    }

    #[test]
    fn test_diagonal_symmetry_square() {
        let grid_str = "3 3\n..#\n...\n#..\n";
        let grid = Grid::parse(grid_str).unwrap();
        assert!(grid.has_diagonal_symmetry());
    }

    #[test]
    fn test_diagonal_symmetry_all_open() {
        let grid_str = "3 3\n...\n...\n...\n";
        let grid = Grid::parse(grid_str).unwrap();
        assert!(grid.has_diagonal_symmetry());
    }

    #[test]
    fn test_diagonal_symmetry_asymmetric() {
        let grid_str = "3 3\n..#\n...\n...\n";
        let grid = Grid::parse(grid_str).unwrap();
        assert!(!grid.has_diagonal_symmetry());
    }

    #[test]
    fn test_diagonal_symmetry_nonsquare() {
        let grid_str = "3 4\n....\n....\n....\n";
        let grid = Grid::parse(grid_str).unwrap();
        assert!(!grid.has_diagonal_symmetry());
    }

    #[test]
    fn test_diagonal_symmetry_matching_seeds() {
        let grid_str = "3 3\n.A.\nA..\n...\n";
        let grid = Grid::parse(grid_str).unwrap();
        assert!(grid.has_diagonal_symmetry());
    }

    #[test]
    fn test_diagonal_symmetry_mismatched_seeds() {
        let grid_str = "3 3\n.A.\nB..\n...\n";
        let grid = Grid::parse(grid_str).unwrap();
        assert!(!grid.has_diagonal_symmetry());
    }

    #[test]
    fn test_diagonal_symmetry_seed_vs_open() {
        let grid_str = "3 3\n..A\n...\n...\n";
        let grid = Grid::parse(grid_str).unwrap();
        assert!(!grid.has_diagonal_symmetry());
    }

    #[test]
    fn test_diagonal_symmetry_subset_masks_must_match() {
        let grid = Grid::parse("3 3\n.[AB].\n[CD]..\n...\n").unwrap();
        assert!(!grid.has_diagonal_symmetry());
        let grid = Grid::parse("3 3\n.[AB].\n[AB]..\n...\n").unwrap();
        assert!(grid.has_diagonal_symmetry());
    }

    #[test]
    fn test_diagonal_symmetry_wild_vs_fill_incompatible() {
        let grid = Grid::parse("3 3\n..*\n...\n...\n").unwrap();
        assert!(!grid.has_diagonal_symmetry());
    }

    #[test]
    fn test_bracket_subset_parsing() {
        let grid = Grid::parse("1 3\n[AE]..\n").unwrap();
        let mask = (1 << 0) | (1 << 4); // A and E
        assert_eq!(grid.cells[0][0], Cell::Subset(mask));
        let slot = &grid.slots[0];
        assert!(slot.constrained && !slot.check_only);
        assert_eq!(slot.pattern[0], Some(mask));
        assert_eq!(slot.pattern[1], None);
    }

    #[test]
    fn test_bracket_normalization() {
        let grid = Grid::parse("1 3\n[A]..\n").unwrap();
        assert_eq!(grid.cells[0][0], Cell::Letter(0));
        let grid = Grid::parse("1 3\n[AA]..\n").unwrap();
        assert_eq!(grid.cells[0][0], Cell::Letter(0));
        let all: String = ('A'..='Z').collect();
        let grid = Grid::parse(&format!("1 3\n[{}]..\n", all)).unwrap();
        assert_eq!(grid.cells[0][0], Cell::Fill);
    }

    #[test]
    fn test_bracket_errors() {
        assert!(Grid::parse("1 3\n[]..\n").is_err()); // empty
        assert!(Grid::parse("1 3\n[AE\n").is_err()); // unclosed
        assert!(Grid::parse("1 3\n[ae]..\n").is_err()); // lowercase
    }

    #[test]
    fn test_parse_errors() {
        assert!(Grid::parse("").is_err()); // no dimensions
        assert!(Grid::parse("x y\n...\n").is_err()); // bad dimensions
        assert!(Grid::parse("2 3\n...\n").is_err()); // missing row
        assert!(Grid::parse("1 3\n....\n").is_err()); // too many columns
        assert!(Grid::parse("1 3\n..?\n").is_err()); // invalid character
    }

    #[test]
    fn test_check_only_slot() {
        let grid = Grid::parse("1 5\n**...\n").unwrap();
        let slot = &grid.slots[0];
        assert_eq!(slot.len, 5);
        assert!(slot.constrained);
        assert!(slot.check_only);
        let grid = Grid::parse("1 3\n...\n").unwrap();
        assert!(grid.slots[0].constrained && !grid.slots[0].check_only);
    }
}

#[cfg(test)]
mod slot_length_tests {
    use super::*;

    #[test]
    fn entry_length_boundary_and_large_blocked_grids() {
        assert!(Grid::parse(&format!("1 32\n{}\n", ".".repeat(32))).is_ok());
        let error =
            Grid::parse(&format!("3 33\n{}", (".".repeat(33) + "\n").repeat(3))).unwrap_err();
        assert!(error
            .to_string()
            .contains("maximum supported entry length is 32"));
        assert!(Grid::parse(&format!("1 33\n*{}\n", ".".repeat(32))).is_err());
        assert!(Grid::parse(&format!("1 65\n{}#{}\n", ".".repeat(32), ".".repeat(32))).is_ok());
    }
}
