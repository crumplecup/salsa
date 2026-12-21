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

## Step 1: an ingredient index that the storage minted (L0)

Today a `Bound<I>` says an ingredient is of a storage, but the index that finds it is a number anyone can make (`IngredientIndex::new` is
`pub(crate)`, and indices come out of keys, layers and saved state). Candidates, to be settled by reading the 103 call sites and not
before:

- **A.** `IngredientIndex<S>` branded by the storage like `Bound`, so only the storage's registry makes one, and `lookup_ingredient`
  becomes infallible for it. Persisted and layer-held indices are then the cold boundary: they are checked into the brand once, with a
  typed error (`try_lookup_ingredient` is that boundary today).
- **B.** A typed index per kind, `FunctionIndex`, `StructIndex<T>`, minted by the registrant that knows the kind, so `lookup_function`'s
  `expect` and `assert_type` disappear together. This is the deeper one: it is what pillar 7's `TypeId` compare closes with.
- The two compose: A says which storage, B says which kind.

Before building: what the `Id` and the `DatabaseKeyIndex` hold, since they are the long-lived carriers and a brand on them is a lifetime
or a nonce; what a restore does with an index it reads; and the size of `IngredientIndex` in the hot structures (it is a `u32` and must
stay one).

Gate: a repro test for each panic the step removes (an index from another storage, an index of the wrong kind); the census counts before
and after; the fetch micro-benchmark and `wide_queries` instruction counts, default and persistence; `.text` and I1 misses beside the
instructions (a saving that costs I1 misses is not a saving, see `benches/checkpoints/2026-12-20-guard_for_inline.tsv`).

## Then, in order

2. L1: liveness as a type, so the infallible guard exists only for kinds that cannot be gone, and the boundary proofs of a plain fetch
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
