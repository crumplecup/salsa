# Type safety follow-ups

What is left to remove: `unsafe`, panics, and checks that a type could make impossible to need. An item is closed by a type (a proof token, a
typed container, a trait object that says what it must), not by a better check. Each says where it is and what closes it. Add what is found
when it is found; move it to Done with the commit when it is closed.

`benches/panic_inventory.py` and `benches/safety_census.py` count what is there; run them before and after a change that claims to remove any.

## The pillars

The order they are done in, bottom of the stack first, is in `docs/planning/bachata.md`.

Each open item is a place where one of these is not yet carried by a type. Rust cannot go from a `dyn` back to a concrete type without `Any`
or `unsafe`, so the rule behind all of them is that the typed side starts the operation, and what is erased either carries its behavior (it
traces, exchanges, installs itself) or carries typed handles that the typed side minted when it built it.

The trade that every pillar makes is the same, and it is not a count of lines: **a check is paid once, at the cold boundary where a thing
is made or adopted, and the hot path is given a type that says it was paid.** `Session::adopt` pays the page, type and lock checks once and
hands `fetch_in` a guard; `SlotGuard<Sh>` says which struct a slot is of, so a column does not compare it. A change is judged by where its
checks went (instructions and cache misses on the hot path, panics and `unsafe` in the census), not by the number of lines it adds.

Status after typed memo columns (`f3287306`..`8b6bacd1`) and typed guards (`d08cb240`); the panic classes are those of
`benches/panic_inventory.py` over `src` and `components` (196 sites: 29 keep:misuse, 23 identity, 20 keep:internal, 19 protocol token,
16 external, 15 unclassified, 15 keep:limit, 14 keep:poison, 14 ingredient capability, 9 ownership once, 8 query origin shape, 5 build, and
11 smaller type classes).

1. **Storage identity** (23 panic sites): an ingredient, key or layer is of this storage (the nonce, `Bound`, the layer's `storage`).
   Open: `lookup_ingredient` and `lookup_function` take a bare `IngredientIndex`; `Zalsa::ingredient_index`'s "uninitialized" panics.
   Closes with an index minted by the storage it indexes.
2. **Typed positions in erased containers**: closed for memos. A column is the type it holds (`Column<M, Sh>`), `SlotGuard<Sh>` is the
   position, `MemoIndex`, `take_typed`, `replace_owned_memo`, `keep_taken` and the `TypeId` asserts of the queue are gone. What is left of
   the pillar: `Column::replace` and the `Many` match panic when a guard names a struct the query is not of (the supertype case:
   a typed variant index would turn the match into an index), and `column.rs`'s four `unsafe` sites (the entry deref and three
   `Box::from_raw`), which a typed container cannot remove without a once-cell per memo.
3. **Erased objects that act for themselves**: `KeptFieldSet::exchange`, `Memo::trace_value`, `ErasedColumn`. Open: the **ingredient
   capability** panics (14 sites: `Ingredient`'s default methods that panic for a kind that lacks the capability, "nothing should ever
   depend on an input struct directly"). Closes with capability sub-traits that the caller reaches through the typed accessor
   (`as_function` is the model), so the call cannot be made.
4. **Capabilities for exclusivity and time**: `MemoMutation`, `SlotGuardMut`, `Expired`, the exclusive guards. The `MemoSlot::new` lifetime
   item is closed by the guard's borrow of `'db`. Open: **protocol tokens** (19 sites: claim, blocked-on edge, "cancelled" flows).
5. **Liveness of keys**: the generation. `SlotGuard` is the token that a slot was locked or validated, but `Table::guard` (infallible)
   and `try_guard` are still two functions the caller picks between; `acquire_read_lock` panics on the infallible path. Closes with the
   shape saying whether a struct can be gone (`CAN_BE_GONE` as a type, so the infallible guard exists only for kinds that cannot).
6. **External data becomes typed values once**: restore validates and builds (16 external sites are typed errors). Open:
   `flatten::shared_set` (a registry lookup by number that panics when the set is gone).
7. **Boundary proofs for the hot path** (new, from the columns): checks that remain on a plain fetch because nothing upstream proves them:
   the `TypeId` compare of `assert_type` (5 instructions), the `slot < allocated` bound, the page's presence flags in the directory, the
   null entry. Each closes by an id or handle that carries what the boundary established (a `Branded` key already does for sessions).
   This is where instructions are won, and the plain fetch is +9 over the old table in the persistence build until it is done.
8. **Shapes of data** (8 sites: query origin kind, "belongs to function memos"): a typed origin instead of an expectation about which
   variant it is.

## Open

### Checks that a type should make unnecessary

- [ ] **`Table::memos` does not compare the generation** (`src/table.rs`). The infallible path relies on its caller holding a live key; the
  fallible `try_memos` (added with the deleted-key fix) is used only by `maybe_changed_after`. Audit the other callers of `memo_table_for` /
  `memo_slot` for a key that can be stale (the `CAN_BE_GONE` kinds) and move them to the fallible path, or give them a live-key token.
- [ ] **`acquire_read_lock` still panics** (`src/tracked_struct.rs`, "write lock taken; value leaked across threads or user functions not
  deterministic") on the infallible path. Close with: the live-key token above, so the infallible path is only reachable for a key that was
  proven live.

### Panics reachable from a collection or a restore

- [ ] **`lookup_ingredient` panics on an index it does not hold** and is used with indices that come from layers and persisted state.
  Close with: an index type that is made by the storage it indexes (the way `Bound` is).
- [ ] Run `benches/panic_inventory.py` over the paths Cordial reaches (restore, verify, collect, session) and list what remains here.

### `unsafe`

- [ ] **`Slot::try_memos` for tracked structs** (`src/tracked_struct.rs`) uses the same `unsafe` as `memos` (`memos_unchecked` after taking the
  read lock). Miri has not been run over the change; run it at the end of the plan, and prove the diff of `unsafe` is only that shape.
- [ ] **Miri over `column.rs` and the guards** at the end of the plan: the four `unsafe` sites of the column (entry deref, `Box::from_raw` of a
  displaced, dropped and replaced memo) rest on "a memo is freed only under exclusive access"; prove the diff of `unsafe` is only that shape.

## Not tested, said where it was claimed

- [ ] **Volatile accounting on a macro-call cache hit** (`crates/hir-expand/src/stable.rs` in the RA fork, `a0cb68a670`): correct by
  construction, no fixture makes a macro call volatile (a file with no path). Add one.
- [ ] **cfg set serialization under a symbol row table** (RA `7d13556d14`): the sort happens before symbols are written, so rows are
  assigned in the sorted order; argued, not tested.
- [ ] **A collector run against the layer roots**: `tests/layer_roots.rs` checks the roots a walk says, not that a sweep keeps them. The RA
  test that collects between context transitions and rereads every restored borrowed result (the issue's last criterion) is not written.

## Open issues from Cordial's `docs/issues` that are not closed in Salsa or RA

- [ ] restored rename loses the callee: not reproduced anywhere in the fork. RA `hir-ide` tests (`a_rename_after_a_restore_gives_the_call_...`,
  `renaming_and_renaming_back_across_saves_...`: rename, rename back and three save/restore rounds, with the source map and scopes asked) and
  the `ide` test `a_rename_after_a_restore_goes_to_the_function_a_cold_host_goes_to` (a saved and restored `RootDatabase`, go to definition
  through `Semantics`) all give the callee a cold database finds. What is left is what the fork's tests do not have: Cordial's restore
  sequence (a project database restored over a shared sysroot base), and Cordial's own queries over the restored ones. Next, when Cordial
  is repinned: the issue's own test with the fork's pin and `RUST_LOG` as it lists, to see which native query Cordial's `direct` reads
  that the fork's tests do not.
- [ ] cfg per-atom cutoff in RA (measure first)
- [ ] `FileContents::get` panics for a restored block's source (only if observed)

## Done

- [x] Memos are typed columns (`f3287306`..`f2ef3f4c`, plan and prototype numbers in `docs/planning/typed-memo-columns.md`): each query owns
  a `Column<Memo<C>>`, found by the position a `SlotGuard` (the read-lock proof) or `SlotGuardMut` (the exclusive proof) carries, so a memo is
  never recovered by type. Gone: `MemoTableWithTypes`, `MemoEntryType`, the `TypeId` compare on every get and insert, `DummyMemo`,
  `from_dummy`/`to_dyn_fn`, `MemoIndex`, `MemoIngredientIndex`, `take_typed` and its `unsafe`, `type_assert_failed`, `ErasedMemo`'s
  `TypeId`-free downcast is now a safe `Any` upcast. Census (`2026-12-20-safety_census.tsv`, `3c288f41` to `f3287306`): `unsafe_block`
  170 to 135, `unsafe_fn` 50 to 35, `panic_explicit` 66 to 62, `panic_assert` 57 to 50, `panic_expect` 57 to 56, `panic_unwrap` 33 to 28.
  What remains of unsafe is `table/column.rs` (a published entry's deref, `Box::from_raw` of a displaced or dropped memo).
  Cost (`benches/checkpoints/2026-12-20-fetch_path.tsv`, instructions per cached fetch): default 179.03 to 180.03 (+0.6%), persistence
  233.03 to 242.03 (+3.9%) once the guard says its struct as a type (`SlotGuard<Sh>`, `Column<M, Sh>`: no ingredient compare on the hit) and
  after the machine-code pass below. Inlining `guard_for` in the persistence build (`benches/checkpoints/2026-12-20-guard_for_inline.tsv`, `wide_queries` `cached`): instructions
  -3.2% but I1 misses +19% (6.34M to 7.56M) and `.text` +155 KB, so it stays out of line (queries share the struct's copy) after reading the machine code of the hit (a slot kept in memory for a miss: 5 stores; a guard of three words
  returned through memory: ~8); `creation` and `memo_layers` are neutral (+0.005%, -0.4%, -0.25%). A slot of a struct that has no query is 40
  bytes smaller (interned 48 to 40), and `ErasedMemo` is 24 bytes, not 32. **Open: the fetch hit is not neutral.** The extra is the second
  directory lookup (boxcar, about 10 instructions) and a few for the guard's position; the prototype's flat model hid both. Not yet measured
  on real patterns: cache misses with several queries per struct, sparse memos (the column page is allocated where one slot has a memo), and the
  accounting of column pages (`size_of_metadata` no longer includes any memo table, so the pages of a column are in no report).
- [x] A layer holds typed sets of memos that put themselves back (`23fc19c1`, after `c2ae79b0` and `ee27d79c`): the ingredient makes a
  `MemoSlots<C>` whose entries carry the `MemoIndex<Memo<C>>` of their slot, and the set swaps, traces and diverts its memos itself. Gone:
  `replace_owned_memo` (and its two rejection tests: a memo of another query cannot be given to a set), `keep_taken` (which dropped a
  mismatch silently; the results to keep go through an inbox of the ingredient that each of its sets holds), the erased `take_replaced*`,
  `LayerSlots` and `OwnedMemo`. Census over the three commits (`benches/checkpoints/2026-12-20-safety_census.tsv`, before `f1d831c8`):
  `unsafe_block` 169 to 170 (`MemoTableWithTypesMut::take_typed`, one block in a safe function that relies on the index and not on a
  check), `panic_assert` 61 to 57, the rest unchanged. Mutation probes: with `divert_kept` dropping what it takes, five `salsa_variants`
  tests fail; with `swap` not installing, `layer_roots` and `salsa_memo_layer` tests fail.

- [x] An owned memo is never asserted to be of its type (`c2ae79b0` and the one before it): the vtable's functions are only given their own owner's
  allocation, the log of recorded memos is a field of the queue it retires into (only the typed `DeletedEntries<T>` puts a memo in), and
  `publish_typed` gives the shared `publish_memo` a `Retention` typed by the memo type, so what is displaced comes back as `OwnedAs<Memo<C>>`.
  The `TypeId` of the queue and of the vtable are gone. `query_fetch`'s `cold_execute`: 96,335,530 to 96,335,989 instructions
  (`benches/checkpoints/2026-12-20-query_fetch.tsv`). Left of that plan: `replace_owned_memo` and `keep_taken`
  (`docs/planning/typed-layer-memos.md`, steps 2 and 3).

- [x] A layer's kept fields put themselves back: `KeptSet<C>` carries its ingredient's index and `touched` mark and implements
  `KeptFieldSet::exchange`, so there is no `as_any_mut`, no downcast that silently did nothing, no `ingredients_vec[index]` indexing and no
  `table_for` assert (`TrackedFieldMutation` is the table of the exclusively borrowed storage, and nothing else). Soundness of the one
  `unsafe` that moved with it rests on the layer's storage nonce, as a layer is only put back into the storage that made it.
  The `Arc` that `touched` now sits behind costs nothing measurable: `creation`'s `tracked_create_many`, whole process, is 92,682,670 instructions
  before and 92,680,570 after (`benches/checkpoints/2026-12-20-creation.tsv`).
- [x] Keeping the results of a chain of queries is linear in the chain (`02ea734f`, `96254b51`, `1133ddcd`; plan and numbers in
  `docs/planning/variant-retention-sharing.md`): the contributor graph, the snapshot nodes and what results read of queries that are not
  saved are each built once for a pass and shared. Chain of 256: 291M to 6.1M instructions. The saved file of a chain is still quadratic
  in its depth (3b, deferred until measured).
- [x] Keeping the results of a flip encodes a read value once per pass (`KeepPass`): serializations for a chain of 64 went from 8,320 to 128.
- [x] Verifying a memo through the key of a deleted tracked struct reports changed, not a panic (`1350185b`; `Gone`, `try_memos`,
  `SalsaStructInDb::CAN_BE_GONE`).
- [x] `in_session` / `in_query` are callable from another module (`1071bf40`; the signatures write the query's own types).
- [x] Equal `CfgOptions` are written as the same bytes (RA `7d13556d14`).
- [x] The stable hash of a macro call is made once in a walk (RA `a0cb68a670`).
- [x] A held memo layer, a recording, and the kept results are roots of a collection (`7a2bedcf`; a layer's contents trace themselves, so the
  walk has no downcast and no lookup).
