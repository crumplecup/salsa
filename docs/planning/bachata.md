# Bachata: the type-safety plan, bottom up

Bachata is the name of this fork of salsa (branch `detached-handle`) and of the plan to make it hold its own invariants in types.
`TYPE_SAFETY_FOLLOWUPS.md` is the checklist of open items; this is the order they are done in and why.

## The principle

**Type-safe token exchange.** A guarantee is a type that only the code that establishes it can make; a function that needs the guarantee
takes the token; and code that needs a stronger guarantee exchanges tokens it holds for the one it needs (a borrow for a lease and the
others, a number for an `Index`, an `Index` for a `Held` or an `OtherIndex`). Guarantees compose by holding several tokens at once, and
a token's lifetime ends when its guarantee does, so nothing has to be put back or checked again.

The specific tokens, constructors and exchanges in this document are the current best design and are expected to change as the real
code pushes back. The principle is the part that does not. A step that fakes an absence (a placeholder, a hole, an `Option` that is
always `Some`) instead of exchanging tokens is not accepted.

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
- **What a placeholder would cost** (read, not prototyped): `Ingredient` has 21 required methods, so a placeholder `impl` is 21 stubs, each
  a panic or a made-up value. That is the L2 problem (panicking capability methods) added to fix L0, and it is the wrong trade.
- **What decode actually uses of `Zalsa`** (read from the `persistence` modules of `input`, `interned`, `function`, `tracked_struct`, and
  the shared `persistence::DeserializeIngredient`): `table()`, `chunk_plan_of`, `current_revision`, `has_accumulators`, and
  `return_save_flattener`. The `lookup_ingredient` calls in `function.rs` (2014, 2507, 2564) are `flat_of` and `flatten_memo`, the save
  side. With the probe above, that says decode never needs the registry.

**Correction, from a compile-driven prototype** (local branch `bachata-registry-prototype`, not pushed: decode takes a `DecodeEnv` that
forwards only what decode calls, and the compiler lists the rest). The footprint of decode on `Zalsa` is exactly: `table`, `table_mut`,
`nonce`, `current_revision`, `chunk_plan_of`, `store.restored_dependency_sets`, and `exclusive_memos()`. The first six are plain data. The
last reaches the registry: `restore_memo` (`exclusive.rs:894`) reads **one other ingredient**, the input struct at `input`
(`ingredient_at_position`, then `inspect_slot_matches(id)`), while the function ingredient is out. So the earlier statement that decode
never needs the registry is wrong; the probe only watched for the *taken* ingredient. What decode needs is **the registry minus the one
it holds**, and that is also the only reader that depends on the shift (the arithmetic at `:914`).

**What that does to the options**

- A view *without* the registry (the earlier "option C") does not work: decode reads other ingredients.
- A placeholder needs 21 stubs (L2's problem inside L0's fix): no.
- **Option D: split the registry around the held entry, with `split_at_mut`.** `Others { before, after }` over the same `Vec`, no `remove`
  and no `insert`; `Others::get(index)` is `None` for the held index (typed, and only on this cold path, so the hot `lookup_ingredient` is
  unchanged). The held ingredient is `&mut` from the middle. Positions never move; the arithmetic at `:914` and
  `assert_ingredient_elsewhere` have no reason to exist.
- What D still needs is the storage *without* the registry beside it: `&mut ingredient`, `Others`, and the rest of `Zalsa` at once. That
  is the real size of the change. `zalsa.rs` has 106 methods on `Zalsa`: 25 touch the registry (`lookup_*`, `ingredients`, `insert_jar`,
  `take`/`replace`, `new_revision`, `evict_lru`, ...) and 81 do not. A `Zalsa { registry, rest }` with `rest` carrying the 81 (and
  `Zalsa: Deref<Target = Rest>` so callers do not change) is mechanical but wide, and it moves the layout of the hot struct, so it is
  measured on `wide_queries` and the fetch bench before it is kept.
- D' (smaller): only what decode uses is in a `DecodeEnv` made from disjoint field borrows (`&mut Table`, the plan map, the nonce, the
  revision, the sets, and `Others`). That needs no `Rest` split, because the borrows are of named fields in one function body, but
  `restore_memo` and `Restoring` take what they now take through `ExclusiveMemos<'_>` (a wrapper of `&mut Zalsa`), which would have to
  be given the same fields.

**Next:** write the second repro (a failed decode leaves the registry whole), and prototype D' on the prototype branch: build the
`DecodeEnv` from disjoint fields and see whether `ExclusiveMemos::restore_memo` can run on it. If it can, the change is the size of the
five decoders plus `restore_memo`; if it cannot, D with the `Rest` split is the design and its cost is measured first.

## Step 1 as guarantees: ZSTs issued through private constructors

The method (the user's, for the whole plan): name each guarantee, make it a type that only the code that establishes it can make
(a private constructor, so holding one is the proof), and compose a guarantee by issuing the tokens it needs where it is needed.
Placeholders, holes and put-backs are dropped as concepts: they fake an absence, and the code then has to check it hit the fake. A
borrow split exchanges one borrow for several, and the borrow ending is the return.

| guarantee | type | issued by | what it removes |
|---|---|---|---|
| a number names an entry of this registry | `Index` | `Registry::push`, `Registry::admit` (the cold boundary for a number from outside) | the bare-number lookup |
| the registry only grows, so an `Index` stays valid | no way to shrink it | the type has no `remove` | `take`/`replace`, `assert_ingredient_elsewhere`, the shifted positions |
| this entry is exclusively held | `Lease` | `Registry::split` | the `remove` and `insert`, the put-back |
| the others are reachable, read-only, without the held one | `Others` | `Registry::split` | the arithmetic at `exclusive.rs:914` |
| this index is the held one | `Held` (a ZST, `classify` only) | `Others::classify` | the `None`, `Option` and `Taken` of the first cut |
| this index is not the held one | `OtherIndex<'o>` | `Others::classify` | the fallible lookup of another entry |
| the new entry has the index it was built for | `push` hands the index to the builder | `Registry::push` | the predicted-then-asserted index of `insert_jar` (a check remains until step 2) |

**Prototyped** (`prototypes/registry/registry.rs`, untracked; `rustc --test` into `target/`): the positions test (the step 1 repro:
every other index finds its own ingredient while one is held), the held index as a `match` arm, the registry whole when the borrows
end, and an outside number admitted once or refused. **Compile-fail, checked by hand with `rustc`**: a plain `Index` cannot be looked
up in `Others` (E0308); `Held`, `OtherIndex` and `Index` cannot be forged (E0423); the registry cannot be used while the lease lives
(E0502).

**What the prototype does not settle**, to be answered against the real `Zalsa`:
- The three borrows (lease, `Others`, and the rest of the storage) at once. `Registry::split` is a field-split; the rest of `Zalsa` has
  to be borrowable beside it: D' (disjoint fields in one function) or D (`Zalsa { registry, rest }`).
- `Index` is not branded to a registry: an `Index` of another database indexes out of bounds. That is step 2 (a nonce brand like
  `Bound`'s), and `get` is infallible only after it.
- Real `Ingredient` has no `index()` that a builder can be trusted with; `push` still asserts what the builder returned.

## Found while building step 1 for real (prototype branch, local)

Writing `Registry::split` and a `Decoding` made of disjoint fields went through until `restore_memo`, which has to ask the input struct's
ingredient `inspect_slot_matches(inspection, id)`. The token it demands, `IngredientInspection`, is a `Copy` wrapper of the **whole**
`&Zalsa` (through `MemoInspection`), and its guarantee is "no slot of this storage is reused while this lives". But the `inspect_*`
methods read only `inspection.storage().table()`, and `Value::inspected_id` in `interned.rs` is an `unsafe` whose justification is that
token's documentation. So:

- The guarantee is a property of the **table**, and the token is made of the whole storage, so only a holder of the whole storage can
  have one. A decode that holds disjoint fields cannot, and that is why it fell back to `&mut Zalsa` in the first place.
- The fix is the same exchange as everywhere else: a narrower token, `SlotsStable<'a>` (it holds `&'a Table` and says no slot is reused),
  issued by `MemoInspection` (as now) and by `Decoding` (the restore holds the storage exclusively), and `inspect_*` take it instead of
  the whole inspection. `inspected_id`'s `unsafe` then rests on a type, not a paragraph.
- It generalises: any token that is a whole-`Zalsa` wrapper with a narrow guarantee blocks the field-wise borrows that composition needs.
  Candidates to look for: `ExclusiveMemos`, `MemoInspection`, `CurrentRevision` (already narrow: a `Revision`).

So the order inside step 1 is: (a) the narrow `SlotsStable` token and `inspect_*` taking it; (b) `Registry` with `split`; (c) `Decoding`
from disjoint fields, with `restore_memo` moved onto it; (d) delete `take`/`replace`, the arithmetic and the elsewhere-scan.
Prototype state is on local branch `bachata-registry-prototype` (not pushed; it does not compile yet).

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
