# Variant retention: share what results share

Status: **Planned**. `src/function/keep.rs` and its neighbours. Not started beyond the first step (below).
Issue: `docs/issues/cfg-variant-retention-runtime.md` in Cordial, which found it; the reproduction is `tests/salsa_variant_retention_work.rs`.
Other open type safety and performance items: `TYPE_SAFETY_FOLLOWUPS.md`.

## Where it stands

Keeping the results of a flip ("variant retention") did work in proportion to the square of a chain's length, in two ways:

1. **Encoding.** Each kept result took a number for every value it read, and a number encodes the value. A result that read a prefix
   encoded the prefix again. Fixed: Salsa `ca9c8636` makes one `KeepPass` per pass and a value is encoded once in it. Chain of 64:
   8,320 encodings to 128; the star went from 508 to 128. Test: `tests/salsa_variant_retention_work.rs`.
2. **Walking.** Not fixed. A chain of 256 takes about 63 ms in release against about 2.5 ms for a star of the same size, and doubles
   take about 4x. The three phases that re-walk the prefix for every result, measured by phase timers (since removed):

   | Phase | Chain of 256 | What re-walks |
   | --- | --- | --- |
   | contributor graph (`AccumulatorGraph::capture_current`) | 16 ms | each call starts an empty `links` memo |
   | contribution snapshot (`ContributionSnapshot::capture`) | 34 ms | each result builds a flat `nodes` list of every descendant |
   | scalar loop in `keep_variants` | 13 ms | not yet understood: it should be O(1) per result here |

These are milliseconds from one run. Step 0 replaced them with instruction counts (below).

### Step 0 result (callgrind, release with symbols, chain of 256 and a star of 256, collection on `Database::keep_variants`)

Counts are in `benches/checkpoints/2026-12-20-variant_retention.tsv`, from the binary at `checkpoint-bins/2026-12-20/`.

| | Instructions | Share of the chain |
| --- | --- | --- |
| chain of 256, total | 291,183,209 | 100% |
| snapshot capture (inclusive) | 160,746,980 | 55% |
| contributor graph (inclusive) | 75,360,946 | 26% |
| everything else, mostly the scalar loop | 55,075,283 | 19% |
| star of 256, total | 5,943,653 | 2% |

The same number of results costs 49 times as much in a chain. The scalar loop is the same shape as the other two: `unsaved_reads` is
called 32,640 times for 256 results, which is n(n-1)/2, because a query read by a query is an `Input` edge, which the contributor filter
keeps, so the walk goes through every unsaved query to the bottom for each result. Fingerprints are not the cost any more (98,688 lookups,
3% of the total). A third of what is left is allocation (`malloc`, `realloc`, `free`, vector growth, index-map inserts): the copies the
shared representation does not make.

## What the code does, which is what the design has to preserve

* **Three flat structures per kept result**, with overlapping content: the scalar reads (`Read.values`, key and fingerprint), the contributor
  links (`ContributorLinks`, ordered input edges), and the contribution snapshot (`nodes`, `reads`, `native_keys`). A snapshot's `reads`
  are the fingerprints of its descendants' leaves; its `nodes` are the descendant headers in a list, with child indices.
* **The contributor walk computes more than it returns.** `transparent_inputs_with` calls `self.inputs(...)` on a callee (a full recursion
  to the bottom) before deciding to return only one or two links (the callee's identity), when the callee makes outputs and the traversal
  retains native producers. The result is O(1) per result and the work is O(depth). Its `links` memo is per call, so the next result
  starts again.
* **What is per root and so part of a node's identity**, or else sharing drops it: whether the traversal retains native producers
  (`capture_current` always does; the save path does not), `has_native`, and `bypassed_keys` (the visited keys of queries whose argument
  has no codec). A node has to carry these, or be keyed by them.
* **The memo is only good for a pass.** `current_header` can run `maybe_changed_after` (running nothing) and so can change which memos are
  verified; a node learned in one pass is not a fact about the next. A pass-level table owned by `KeepPass` has the right lifetime.
* **A snapshot can be saved**, so its in-memory shape and its saved shape are one decision. Equality of snapshots (`PartialEq`, by
  `(key, inputs)`) is what lets a kept variant be recognised as the same.

## Design

Make the sharing the representation, so that a prefix cannot be copied by mistake:

* A **node** is immutable and shared: `Arc<Node>`, with its children as `Arc<Node>`, not indices into a per-root list. The pass interns
  nodes by `(key, retain-native mode)`, so every result that reads a callee holds the same node. A node cannot be mutated once shared, and
  cannot outlive the pass's facts because it is made only through the pass.
* The **contributor links** of a result are its direct links plus nodes; `bypassed_keys` and `has_native` are computed once per node and a
  parent takes the union, sharing a child's set when the others are empty (the common case).
* The **snapshot** is a root node. Its saved form writes each node once into a node table and refers to it by number: the file for a
  chain is linear, and reading is the same table. Equality is pointer equality first, then structural.
* The **scalar loop** is looked at after the other two, since sharing may remove most of it.

This is the same move as the earlier fixes: a fact that was checked in one place and relied on in another becomes a type (a node that
carries what it must, a pass that owns what it learned).

## Steps

0. **Measure in instructions** (callgrind, toggle on `Database::keep_variants`). Done: see the result above.
1. **Share the contributor walk.** Done (a pass-level `SharedNodes` table; chain of 256: 291,183,209 to 215,562,025 instructions, the
   star 5,943,653 to 5,539,950; a chain resolves `n - 1` nodes and a star one). Pass-level node table for `transparent_inputs_with`. Test: a counter of nodes computed in a pass
   (hidden, on `KeepPass`) is `n` for a chain of `n`, at 16 to 512, and the same links result as before (compare to the old capture for
   every case in `salsa_accumulator_reuse`).
2. **Share the snapshot in memory.** Done. `Arc<Node>` children with an iterative `Drop` and a pointer-equality fast path in equality; a
   pass-level `SnapshotTable` reads each result's memo once (a chain or star of `n` reads `n` memos, asserted at 16 to 256). Chain of 256:
   215,562,025 to 107,594,013 instructions; star 5,539,950 to 5,571,844 (+0.6%). What remains of the snapshot is the flat `reads`: each
   root takes the union of the leaves of its graph and fingerprints them (about 53M of the chain), so it is still quadratic in time and
   in memory, with a much smaller constant. It goes when the saved form carries the reads on the nodes (step 3), since nothing then
   needs a restored snapshot to arrive with them flat.
3. **Nodes carry what they read; save and restore them.**
   * **3a, done.** A node holds the values its query read (with the number each had), the structs it made and its native identities, and
     the aggregates of what is below it; a snapshot is a root. What a snapshot reads is worked out from its nodes when it is checked, so
     making a snapshot is constant work once its queries have nodes. The saved form of a snapshot is its nodes, each with what it read; the
     old form is not read (there are no saved states to keep working, and a compatibility path would be debt). Chain of 256:
     107,594,013 to 56,794,607 instructions; star 5,571,844 to 4,402,054. Tests unchanged (297). A leaf is numbered when its node is
     read, including a field of a struct made by another node of the graph (which the old code never numbered): one lookup for each
     distinct key in a pass, and it is only a requirement if no node of the graph made the struct. Checking a snapshot walks its graph
     (cheap, but one walk for each result checked), so a second pass over a chain is still quadratic with a small constant.
   * **3b, deferred until a file is measured to be large.** One table of nodes for the whole file, so that a chain's file is linear: each snapshot is saved on its own now, with
     every node below its root, so a chain's file is quadratic in its depth. Every depth measured here is synthetic (256 to 2048); a crate
     graph is tens deep, where that is a few thousand nodes, and a file-wide table has to be installed before the memos that are decoded
     lazily, which is real cost. The sets of edges are shared through registries (`flatten::shared_set`), which is the model for this, and
     the table has to be restored before the memos that refer to it.
4. **The scalar reads.** Done. What a query that is not saved read is a node (`ReadNode`, in `function/scalar_reads.rs`) that the pass
   builds once for each such query (and whether the results read it through contributors, which changes which of its edges they read),
   with its own stack so a deep chain is not as deep as the stack; a kept result holds its own items and shares those nodes. Flat
   lists are made only where something needs them (the search of kept variants, the save): `Read::values` and `Read::native_keys`
   borrow when a result holds its values flat (as a restored one does) and flatten the nodes in the order the old loop visited them
   when it does not. What bypassing contributors skip, and whether something has no number or is gone, is not known by a node, since it
   is the result's: a node says whether anything below it is unchecked, and only a result that has such a node flattens to decide.
   Chain of 256: 56,794,607 to 6,095,906 instructions; chain of 512: 12,168,649 (2.0 times, so linear); star of 256: 4,402,054 to
   4,438,137 (+0.8%). Start of the work: 291,183,209 for the chain of 256. Tests unchanged (297). One thing the build found: equality
   of kept results has to be the flat equality, since a restored one holds its values flat and a kept one as nodes, and a save that
   compared them structurally encoded a result again that it should have left as it was.
5. **Cordial's scenario** (the four-function Cargo fixture), only when asked, as the integration check.

## Acceptance

* Work counters (encodings, nodes, visits) are linear in the chain length at 16 to 512 and not larger for the star. No wall-clock bound.
* The accumulator-reuse tests named in the issue pass unchanged, including that an empty accumulator stream still invalidates when a later
  execution emits.
* A kept result still reads the same values: kept and given-back results are compared, in a differential test, to the code before.
* No process-global cache; nothing outlives its pass.

## Open questions

* Do the three structures share one node type? The snapshot's nodes carry accumulated payloads, the contributor links do not; a single
  type with an optional payload is the guess, to be settled in step 0 and step 2.
* Cycles: `transparent_inputs_with` marks an unfinished node `None` to refuse a cycle. A pass-level table has to keep that meaning for
  a node that another result reaches while it is in progress (only possible with threads, which a pass does not use, but the table must
  not make it possible by accident).
* Whether the saved node table should be per save (one table for the whole save) or per snapshot. Per save is smaller and needs the
  save's flattener to own it, as it already owns the shared-sets table.
