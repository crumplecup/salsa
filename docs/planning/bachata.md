# Bachata: the type-safety plan, bottom up

Bachata is the name of this fork of salsa (branch `detached-handle`) and of the plan to make it hold its own invariants in types.
`TYPE_SAFETY_FOLLOWUPS.md` is the checklist of open items; this is the order they are done in and why.

## The rule of the order

The most useful guarantee is the lowest one that can be given, because every layer above reads through it: a check that the bottom
answers once is a check that nothing above has to repeat, and a panic that the bottom makes unrepresentable is one that every caller
stops being able to reach. So the work goes from the bottom of the stack up, and an item is judged by what it lets the layer above delete.

The trade that every step makes: **a check is paid once, at the cold boundary where a thing is made or adopted, and the hot path is given
a type that says it was paid.** A step is measured by where its checks went (instructions and cache misses on the hot path, and the
`benches/safety_census.py` and `benches/panic_inventory.py` counts), not by how many lines it adds. No step adds `unsafe` to save
instructions, and none is accepted that is slower on a path that is hot in a real program.

## The layers

| layer | what is there | state | what a type here lets the layer above delete |
|---|---|---|---|
| L0 identity | `IngredientIndex`, `Id`, `Bound`, the storage nonce | bare numbers; `lookup_ingredient` indexes a vec and panics (103 call sites), `lookup_function` expects | `lookup_*` panics, `assert_type`, `TypeId` compares, the "uninitialized" and "belongs to a different database" panics (23 sites of class identity) |
| L1 tables and slots | `Table`, pages, `SlotGuard<Sh>`, liveness (`CAN_BE_GONE`) | guards typed (`d08cb240`); `Table::guard` and `try_guard` still chosen by the caller | `Table::memos` without a generation, `acquire_read_lock` panic, the bound and presence checks of a plain fetch |
| L2 ingredient capabilities | `Ingredient` and its default-panic methods | 14 sites panic for a kind that lacks the capability | the panics, by sub-traits reached through typed accessors (`as_function` is the model) |
| L3 memos and columns | `Column<M, Sh>`, `Memo`, `ErasedColumn` | done (`f3287306`..`d08cb240`): the erased memo table is gone | what is left: the `Many` match panic, and the `unsafe` of `column.rs` (Miri at plan end) |
| L4 protocol | claim, blocked-on edge, query origin shape, ownership once | 19 + 8 + 9 panic sites | the claim and edge panics, by tokens that only the protocol mints |
| L5 sessions and boundaries | `Session`, `Branded`, restore, flatten | sessions typed; restore errors typed; `flatten::shared_set` panics | what is left at the edges |

## How a step is designed

No step is built from a speculative design. Each starts from evidence that exists before the design does:

1. **A repro**: an (ignored, failing) unit test that shows the defect on the current code. The design is the one that makes it pass.
2. **Reading the callers**: every site that the change touches is read and listed here, with what it assumes.
3. **A prototype** where a question is still open: in `prototypes/` (untracked, never committed), measured or compiled against the real
   types, until the open question has an answer. The answer goes into this document; the prototype stays out of git.
4. **Then the change**, with the repro passing and the census and instruction counts taken.

## Step 1: a registry that does not move, and a token for taking an ingredient out (L0)

**Found by reading** (`src/zalsa.rs`, `src/database.rs`, `src/zalsa/exclusive.rs`, `src/tracked_struct.rs`):

- Restore decodes an ingredient with `&mut dyn Ingredient` and `&mut Zalsa` at once, and the ingredient lives in the `Zalsa`, so it is
  taken out of `ingredients_vec` (`Vec::remove`) and put back (`Vec::insert`). It is a borrow-splitting workaround. There are four
  production sites (`database.rs` 959, 1262 and 1556; the exclusive restore) and several tests.
- While one is out, every ingredient after it is one position to the left. `lookup_ingredient` does not panic for those indices; it
  returns the neighbour. `assert_ingredient_elsewhere` (persistence only, a linear scan) and the hand-made arithmetic at
  `exclusive.rs:912` (`input - (input > query)`) exist to live with this.
- `replace_ingredient(index, ingredient)` takes the two apart: nothing says the ingredient is the one taken from that index, and
  nothing makes the put-back happen on an early return.
- A new ingredient's index is predicted before it exists (`insert_jar` passes `len` to `create_ingredients`) and asserted afterwards.

**The change to be tested, not yet built:**

- `take` leaves a placeholder (a zero-sized `Box<dyn Ingredient>`, which does not allocate) so that no position moves, and the hot
  `lookup_ingredient` stays a plain index with no `Option`.
- `take_ingredient` returns a `#[must_use]` `Taken` that carries its index, and `replace` takes only the `Taken`: an ingredient cannot
  be put back anywhere else, and the index is not an argument to get wrong.
- With positions fixed, the arithmetic at `exclusive.rs:912` and the scan in `assert_ingredient_elsewhere` have no reason to exist, and
  `assert_ingredient` is one address compare.

**Repros to write first** (each fails on the current code):

1. During a take, `lookup_ingredient` of an index above the taken one returns the ingredient of that index.
2. `replace` of an ingredient at the wrong index is not expressible.
3. A restore that fails while an ingredient is out leaves the registry whole (the ingredient is back, or the failure says it is not).

**Open questions, to be answered by reading and a prototype before the change:**

- ~~Does any caller, inside the window, look up the ingredient it holds (through `zalsa`)?~~ **Answered by a probe** (`prototypes/registry/
  probe-taken-lookup.patch`, untracked: a static that `take_ingredient` sets and `lookup_ingredient`, `lookup_ingredient_mut` and
  `try_lookup_ingredient` assert against): no. Across 178 tests (`--lib`, `persistence`, `persistence_restoring`, `memory-usage`,
  `layer_roots`) nothing asks for the taken ingredient while it is out. The sites that index `ingredients_vec` directly (`new_revision`,
  `evict_lru`) run outside the window. The one reader that does depend on the shift is `inspection.ingredient_at_position` with the hand
  arithmetic at `exclusive.rs:912`: with a hole it needs no arithmetic and finds the placeholder only for the taken index itself, which it
  compares by index and rejects. So reaching the placeholder is a bug in the caller, and the placeholder can say so.
- Is a placeholder `Box<dyn Ingredient>` of a ZST really free (no allocation, no cost in `assert_ingredient`'s compare)?
- Can the placeholder be a real `Ingredient` impl without adding a method that is not meant to be called (the capability panics of L2
  are the very thing this plan removes)? If not, the window is better modelled as `Option` on the cold paths only, with the hot path
  reading through an unchecked proof that is established at the boundary: a prototype of both, compared in instructions and `.text`.

## Step 2: an index that the registry minted (L0)

On top of step 1: `Bound<I>` already says an ingredient is of a storage, but the index that finds it is a number anyone can make
(`IngredientIndex::new` is `pub(crate)`, and indices come from keys, layers and saved state).

- **A.** `IngredientIndex<S>` branded by the storage like `Bound`, so only the registry makes one, and `lookup_ingredient` is infallible
  for it. Persisted and layer-held indices are checked into the brand once, at the cold boundary, with a typed error
  (`try_lookup_ingredient` is that boundary today).
- **B.** A typed index per kind, `FunctionIndex`, `StructIndex<T>`, minted by the registrant that knows the kind, so `lookup_function`'s
  `expect` and `assert_type` disappear together. This is what pillar 7's `TypeId` compare closes with.

Before building: what `Id` and `DatabaseKeyIndex` hold (they are the long-lived carriers, so a lifetime brand is out and a nonce is
the question); what a restore does with an index it reads; and that `IngredientIndex` stays a `u32` in the hot structures. Its design
comes from step 1's findings and from a prototype, not before.

Gate for both steps: the repros pass; the census counts before and after; the fetch micro-benchmark and `wide_queries` instruction
counts, default and persistence; `.text` and I1 misses beside the instructions (a saving that costs I1 misses is not a saving, see
`benches/checkpoints/2026-12-20-guard_for_inline.tsv`).

## Then, in order

2. L1 (after step 2): liveness as a type, so the infallible guard exists only for kinds that cannot be gone, and the boundary proofs of a plain fetch
   (what is left of the +9 instructions on the persistence fetch) come from the typed index of step 1.
3. L2: capability sub-traits, which step 1's per-kind index makes reachable without a runtime check.
4. L4: protocol tokens.
5. L3 leftovers and L5 edges; Miri over the `unsafe` diff at the end of the plan.

## Measuring in rust-analyzer

The RA fork pins this branch; measure there by pushing the branch and updating the pin in `Cargo.lock`, never by a path override, and
only when asked for. The first comparison (RA `ea51bbb84f`, salsa `3c288f41` against `c205fc7a`) is in `../rust-analyzer/benches/`:
hir-ide hits +0.5% to +2.8% per item, colds -1.4% to +1.0%, `.text` +1.6%; the whole-program `bench-persist` is the next number.

## Standing rules

- A type closes an item, not a better check. "A checked variant" is not a step.
- No new `unsafe`; if a step needs one it is stopped and discussed. Panics and checks count in the census as much as `unsafe`.
- Focused tests per step (`--lib`, `--test NAME`); the whole suite and Miri at the end of the plan.
- Each step is committed with its census and instruction numbers; checkpoints are tagged only when asked.
