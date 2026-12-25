# Propagation and backtracking

Orca branches on letters at crossing cells, but AC-3 domains remain sets of whole
words. A guess limits a cell to one letter, then a smallest-domain-first queue
propagates the consequences until a fixpoint or an empty domain. These
optimizations preserve branch selection, search order and exhaustive results.

## Letter masks and waiting limits

Each domain keeps a mask of allowed letters per position. Its words are exactly the
ones that fit those masks, except while limits are waiting to be applied.

Limiting a cell, whether from a guess, a crossing, the grid's own letters or
symmetry breaking, only narrows the mask, marks the position as waiting and queues
the slot. If the mask already has no other letters, there is nothing to do. When the
slot is dequeued, all its waiting positions are applied to its words together:

- Positions with the fewest letters go first.
- While at least 25% of blocks are nonempty, positions are applied one at a time.
- After that, up to four positions share a pass over the nonempty blocks, which
  leaves each block as soon as it is empty.

The queue takes the slot expected to have the fewest words. For a slot with waiting
limits that is an estimate: its last count, times the share of letters kept at each
waiting position. Letters are weighted by how common they are at that position in
the slot's list, rounded to 4 bits. The weights are stored as four letter masks, so
adding up any set of letters takes four bit counts. A poor estimate costs time but
cannot change the result, since every order reaches the same fixpoint.

## Discover letters

For each dequeued slot, apply its waiting limits, then discover the viable letters
at its crossing positions and limit the crossing slots to them:

- **At most 2 candidates per block of the slot's list:** iterate the remaining word IDs once, accumulating
  letter masks for all crossing positions. The iterator visits indexed nonempty
  64-bit blocks, then enumerates their set bits. This path
  refreshes the stored masks but does not update witnesses.
- **More than that:** check only letters in the position's mask. For each
  letter, first check the block where a supporting word was last found.
  If it has none now, scan the domain AND the position/letter index until finding a
  supporting word, or exhaust the intersection and remove that letter from the result.

The result is exact on either path. Moving across the cutoff is safe: masks stay
valid and every reused witness is checked, including after small-domain work.
The separate standalone letter-discovery and exact SoCDP letter-count functions
use **4 candidates per block**. Witnesses establish existence, not counts;
they do not replace the exact counts needed by the branching heuristic.

## Letter-group filter tables

Filter construction uses the fixed groups **AEHIOU / BCGMP / DLNRST / FKVWY /
JXZ / Q**. Each touched group contributes one precomputed bitset; Q reuses its
existing letter index. Select these sources once, then OR their words and
intersect each domain word immediately, counting removed candidates in the
same pass. This avoids writing and rereading a temporary filter. Kernels are
specialized for one through six sources. Zero and singleton masks bypass the tables.

The five non-singleton groups have 6, 5, 6, 5 and 3 letters, requiring
64 + 32 + 64 + 32 + 8 = **200 subset rows**, including empty subsets.
Each position's flat table is initialized lazily through `OnceLock` and shared
across word-list clones and concurrent searches through `Arc`. Tables are immutable
and are not copied into search states or backtracking snapshots.

Payload per initialized position is `200 * ceil(word_count / 64) * 8` bytes,
where `word_count` is the number of dictionary words of that slot length.
The grouping was selected using observed filter masks to reduce the number of
source bitsets read; it is fixed, with no runtime tuning or policy switch.

Tests compare grouped filters with independent per-letter unions, including
every subset of each group with and without Q, singleton and complement masks,
random cross-group masks, partial tail blocks, and shared lazy initialization.

## Domain storage and two independent choices

`CandidateSet` owns a private bitset, cached count, and sorted nonempty-block
index. Every mutation maintains all three; a snapshot restores them together.
`SlotDomain` adds the snapshot-backed letter bounds. Propagation handles snapshot
timing and scheduling, without choosing intersection kernels or updating indexes.

| Operation | Choice |
|---|---|
| Discover crossing letters | At most 2 words per block: iterate candidates through the nonempty-block index. Otherwise: witnesses and bitset support searches. |
| Apply limits | Below 25% nonempty blocks: indexed intersection. At or above 25%: dense intersection. |

The 25% switch applies **only to filter application**. Small-domain iteration
always skips empty blocks. Replacement-witness searches and exact heuristic
counts retain their existing dense-bitset implementations. Both filtering paths
fuse source unions, AND, and bit counting. Dense filtering refreshes the
index after a change; indexed filtering maintains it during traversal. Plain
bitset intersection shares this kernel.

Negative letter bounds are facts about a domain state and must be restored.
Witnesses are hints checked before reuse and need not be trailed. Saved-level
markers are not used; existing per-level snapshot deduplication is unchanged.

## Two kinds of cached information

| Cache | Meaning | Lifetime and backtracking |
|---|---|---|
| Per-domain position mask | Allowed letters, an upper bound on the viable ones; exact at crossings after discovery | Persists across propagation calls; saved and restored with its domain |
| Per-directed-arc witnesses | The block to check first for each letter | Persists across calls and backtracks; checked against the current domain on every use |

Witnesses carry only positive support. Absence is stored in the domain's mask,
not as a persistent failure in the witness cache. No epochs, separate negative
witness state, or witness trail are needed. A cache belongs to one fixed graph
and dictionary; new searches initialize it, while state clones copy it.

## Snapshot semantics

`push_level` records a trail boundary; it does not clone all domains. Before a slot
is first limited at that decision level, `save_domain` saves its nonempty candidate
blocks, cached count and letter masks. Later limits of that slot at the same level
do not add another snapshot. Restoring a domain also drops its waiting limits. `pop_level` restores all saved domains. Forced moves share their enclosing decision's trail.

Saved blocks go onto one stack shared by all levels, so a snapshot copies only the
blocks still in use and does not allocate once the stack has grown. Candidates are
only removed between a save and its restore, so writing the saved blocks back is a
complete restore. Debug builds assert this.

Refining a letter mask alone requires no new snapshot. If the slot's candidates
changed at this level, the pre-change snapshot already preserves its parent
mask. If they did not change, the refinement is valid for the parent domain too.
Restoring a broader mask can cost extra discovery work but cannot remove a valid
letter. Limits must still save the domain before narrowing its mask.

The masks occupy an inline `[u32; 32]`: **128 additional bytes per current domain
and saved domain**, without another heap allocation per snapshot. This matches
the existing 32-position batch-propagation limit. Witnesses use **104 bytes per
directed arc**, allocated in a reusable vector per solver state, not per snapshot.

## Implementation and validation

- `crates/solver/src/propagate.rs`: the propagation loop, discovery and cutoff.
- `crates/solver/src/witnesses.rs`: positive support lookup and revalidation.
- `crates/solver/src/state.rs`: domain masks, waiting limits, the queue and trail restoration.

These are unconditional production paths: no experimental features, runtime
policy switches or alternate cache implementations. Tests cover nested restores,
mask refinement without candidate changes, cloned state, stale witnesses,
propagation failure and sibling branches, and transitions across the cutoff.
