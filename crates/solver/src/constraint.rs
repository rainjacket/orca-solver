//! Constraint graph: per-slot adjacency lists built from grid crossings.
//! Crossings are sorted by cell scan-tier then length-sum for the bounded
//! crossing scan in the solver's branching heuristic.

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

/// The constraint graph: crossings between slots and per-slot adjacency lists.
#[derive(Debug, Clone)]
pub struct ConstraintGraph {
    /// All crossing pairs.
    pub crossings: Vec<Crossing>,
    /// `links[slot_id]`: the crossings of each slot.
    pub links: Vec<Vec<Link>>,
}

impl ConstraintGraph {
    /// Build a constraint graph from a parsed grid.
    pub fn from_grid(grid: &Grid) -> Self {
        let mut crossings = grid.crossings.clone();

        // Sort crossings by cell scan-tier (ascending), then length-sum
        // (descending) -- the sum of both slots' lengths. The bounded scan in
        // find_best_crossing() thus visits lower tiers, and longer slots within a
        // tier, first.
        let slot_len = grid.slots.iter().map(|s| s.len).collect::<Vec<_>>();
        crossings.sort_by(|a, b| {
            let len = |x: &Crossing| slot_len[x.a.slot_id] + slot_len[x.b.slot_id];
            let tier = |x: &Crossing| {
                let (row, col) = grid.coords(x.a);
                grid.scan_tier[row][col]
            };
            tier(a).cmp(&tier(b)).then_with(|| len(b).cmp(&len(a)))
        });

        let mut links = vec![Vec::new(); grid.slots.len()];
        let directed = crossings.iter().flat_map(|c| [(c.a, c.b), (c.b, c.a)]);
        for (id, (own, neighbor)) in directed.enumerate() {
            links[own.slot_id].push(Link {
                id,
                pos: own.pos,
                neighbor,
            });
        }

        ConstraintGraph { crossings, links }
    }

    /// The number of links across all slots.
    pub fn num_links(&self) -> usize {
        self.crossings.len() * 2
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
        assert_eq!(ids, (0..graph.num_links()).collect::<Vec<_>>());
    }
}
