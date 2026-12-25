//! Which slots cross where.

use std::cmp::Reverse;

use orca_core::grid::{Crossing, Grid, SlotPos};

/// A crossing as seen from one of its slots.
#[derive(Debug, Clone, Copy)]
pub struct Link {
    /// Unique among all links, counting from 0. Indexes per-link caches.
    pub id: usize,
    /// The crossing's position in the slot that owns this link.
    pub pos: usize,
    /// The same cell in the other slot.
    pub neighbor: SlotPos,
}

/// The crossings between slots, as a list to branch on and as per-slot adjacency lists.
#[derive(Debug, Clone)]
pub struct ConstraintGraph {
    /// Crossings of two slots that both need a word, in the order to consider them.
    pub crossings: Vec<Crossing>,
    /// `links[slot_id]`: the crossings of each slot.
    pub links: Vec<Vec<Link>>,
    /// How many links there are across all slots.
    pub num_links: usize,
}

impl ConstraintGraph {
    /// Build a constraint graph from a parsed grid.
    pub fn from_grid(grid: &Grid) -> Self {
        let mut links = vec![Vec::new(); grid.slots.len()];
        let directed = grid.crossings.iter().flat_map(|c| [(c.a, c.b), (c.b, c.a)]);
        for (id, (own, neighbor)) in directed.enumerate() {
            links[own.slot_id].push(Link {
                id,
                pos: own.pos,
                neighbor,
            });
        }

        // Lower tiers first, and longer slots within a tier: branching looks at a
        // limited number of crossings from the start of this list.
        let slot = |cell: SlotPos| &grid.slots[cell.slot_id];
        let mut crossings = grid.crossings.clone();
        crossings.retain(|c| slot(c.a).is_fill() && slot(c.b).is_fill());
        crossings.sort_by_key(|c| {
            let (row, col) = grid.coords(c.a);
            let total_len = slot(c.a).len + slot(c.b).len;
            (grid.scan_tier[row][col], Reverse(total_len))
        });

        ConstraintGraph {
            crossings,
            links,
            num_links: grid.crossings.len() * 2,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use orca_core::grid::Grid;

    #[test]
    fn test_constraint_graph_3x3() {
        let grid_str = "3 3\n...\n...\n...\n";
        let grid = Grid::parse(grid_str).unwrap();
        let cg = ConstraintGraph::from_grid(&grid);

        assert_eq!(cg.links.len(), 6); // 3 across + 3 down
        assert_eq!(cg.crossings.len(), 9); // 9 crossing cells

        // Each slot crosses 3 others (3 across × 3 down)
        for slot_id in 0..6 {
            assert_eq!(cg.links[slot_id].len(), 3);
        }
    }

    #[test]
    fn links_join_the_same_cell_from_both_sides() {
        let grid = Grid::parse("3 3\n...\n...\n...\n").unwrap();
        let graph = ConstraintGraph::from_grid(&grid);
        let mut ids = Vec::new();
        for (slot_id, links) in graph.links.iter().enumerate() {
            for link in links {
                let own = SlotPos {
                    slot_id,
                    pos: link.pos,
                };
                assert_ne!(slot_id, link.neighbor.slot_id);
                assert_eq!(grid.coords(own), grid.coords(link.neighbor));
                ids.push(link.id);
            }
        }
        ids.sort();
        assert_eq!(ids, (0..graph.num_links).collect::<Vec<_>>());
    }
}
