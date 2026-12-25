# How Orca Works

Orca is a constraint-satisfaction solver specialized for crossword grid filling. It performs exhaustive search -- finding all valid fills -- using constraint propagation and backtracking search.

## Overview

The solver works in three phases:

1. **Setup**: Parse the grid, build a constraint graph of crossing slots, initialize candidate word domains from the dictionary.
2. **Propagation**: Use arc consistency (AC-3) to eliminate impossible candidates.
3. **Search**: Branch on cells, propagate after each choice, backtrack on contradictions.

## Constraint propagation (AC-3)

Each slot has a **domain** -- the set of dictionary words that could still fit. When a slot's domain shrinks, Orca re-examines every crossing neighbor: for each crossing position, it computes which letters are still possible in the updated slot, then filters the neighbor's domain to only words compatible with those letters. This process repeats until no more reductions are possible (fixpoint) or a domain becomes empty (contradiction).

Orca processes slots in **priority queue order**, always propagating from the slot expected to have the fewest words left first.

### Key optimizations

- **Domain storage**: A private bitset, cached count, and nonempty-block index are maintained together. Snapshots restore all three.
- **Compact word lists**: After initial propagation, a slot that keeps at most a third of its list gets a list of only the surviving words, so later filters are narrower. The search visits the same nodes.
- **Precomputed letter_bits**: For each (slot_length, position, letter), a bitset marks which words have that letter at that position. Filtering a domain to "words with letter L at position P" is a single bitwise AND.
- **Incremental counting**: Domain sizes are maintained incrementally (tracking removed bits) rather than recomputed from scratch.
- **Small-domain discovery**: With at most 3 candidates per 64-word block of the slot's list, discover viable letters at all crossing positions in one pass through surviving words, skipping empty 64-bit blocks. Larger domains use persistent masks and witnesses: the block where each letter was last supported.
- **Persistent discovery caches**: Skip letters already ruled out, and cells down to one letter; check the block that last supported a letter before searching the rest. Letter masks are restored with domain snapshots; witnesses are revalidated on every use.
- **Waiting limits**: A crossing only narrows the neighbor's letter mask, or does nothing if the mask already fits. When the neighbor's turn comes, all its waiting limits are applied to its words. Until then its size is estimated from how common the remaining letters are.
- **Grouped filter tables**: Once viable letters are known, combine at most six precomputed bitsets from the groups AEHIOU / BCGMP / DLNRST / FKVWY / JXZ / Q and fuse their union with the domain intersection, avoiding a temporary filter.
- **Hybrid bitset scans**: Filter and count only at the nonempty blocks when they are fewer than half, otherwise at every block, which vectorizes.
- **Exact heuristic counts**: SoCDP counts supporting words for each letter both slots still allow, reading the words of small domains and using bitset intersection counts for larger ones. Crossings whose candidate counts alone rule them out are not counted. This is separate from propagation's existence tests.

See [Propagation and backtracking](propagation.md) for cache lifetimes, snapshot rules, memory costs and implementation details.

## Cell-level branching

Traditional crossword solvers branch at the **slot level**: pick a slot, try each word. Orca instead branches at the **cell level**: pick a single cell at a crossing, try each viable letter. This decomposes each word choice into independent per-position letter choices, sharing propagation work across all words that agree at each position.

In the MRV benchmark comparison, cell-level branching took longer than slot-level branching despite fewer backtracks: cheaper decisions do not necessarily make the whole search cheaper. Orca uses a crossing-aware heuristic to make cell-level search effective:

## Branch selection heuristic (SoCDP)

At each search node, Orca evaluates up to 15 crossings (pre-sorted by slot length sum, descending) and selects the one minimizing:

```
score = sum over each letter L of: count_across[L] * count_down[L]
```

where `count_across[L]` is the number of across-slot candidates with letter L at the crossing position, and likewise for `count_down[L]`. This **sum of crossing domain products** (SoCDP) estimates the total sub-tree size across all branches at that crossing.

Crossings between longer slots are evaluated first (via a static sort by length sum), since these tend to be more constraining. The bounded scan of 15 crossings balances evaluation cost against selection quality.

### Scan-order tiers

The static crossing sort can be biased per cell. If grid cells are tagged with scan-order tier digits (`0`-`9`; see the grid format), the sort key becomes `(cell tier ascending, length sum descending)`, so all of one tier's crossings are considered before the next tier's. This lets a grid steer the solver to complete one region before another. With no tier digits, every cell is untiered and the order is the plain length-sum sort above (unchanged).

## Iterative search

The search uses an explicit stack rather than recursion, avoiding stack overflow on deep search trees. Forced single-letter moves are applied inline, sharing the enclosing decision's trail. Before a slot is first limited at a decision level, its domain and letter masks are saved together; later limits at that level reuse that snapshot. Backtracking restores the saved domains.

## Duplicate and substring constraints

At leaf nodes (all domains are singletons), Orca validates the fill:

- **No duplicate words**: No word may appear twice in the same grid.
- **Shared substring constraint**: By default, no two entries may share a 6+ letter substring. This is configurable via `--disallow-shared-substring`.

These checks are deferred to leaf nodes rather than maintained during search, since the overhead of incremental tracking outweighs the pruning benefit.

Slots that span wild (`*`) cells -- tendrils into unconstrained corners -- are *check-only*: they propagate like normal slots (a corner that cannot be extended kills the branch) but are never assigned a word. If a fill forces a tendril down to a single remaining candidate, that word is deliberately treated as part of the fill: it participates in the duplicate and substring checks, and its letters appear in the wild cells of the output. An ambiguous tendril is left out of validation and its wild cells print as `*`.

## Parallel search

Multi-threaded search works by partitioning the search tree. The root state is split at the best crossing cell: each viable letter becomes a separate partition. Partitions with the highest estimated work (sum of log2 domain sizes) are split further until the desired partition count is reached. Threads pull partitions from a shared work queue.

Within each thread, a **mid-search split** mechanism handles load imbalance: if a partition runs longer than a timeout (default 3 seconds), all remaining untried letters at every stack frame are extracted as new sub-partitions and fed back into the queue. The current thread finishes only its single remaining leaf path.

## Symmetry breaking

Grids with diagonal symmetry (where transposing rows and columns produces an equivalent grid) can yield pairs of transpose-equivalent fills. Orca prunes these by enforcing `letter(cell_a) <= letter(cell_b)` for a pair of diagonally-mirrored cells, roughly halving the search space. If the two letters are equal, the same rule applies to the next cell of the first cell's slot and its mirror image, and so on. This is integrated into the AC-3 fixpoint loop.
