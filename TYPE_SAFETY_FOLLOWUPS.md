# Type safety follow-ups

What is left to remove: `unsafe`, panics, and checks that a type could make impossible to need. An item is closed by a type (a proof token, a
typed container, a trait object that says what it must), not by a better check. Each says where it is and what closes it. Add what is found
when it is found; move it to Done with the commit when it is closed.

`benches/panic_inventory.py` and `benches/safety_census.py` count what is there; run them before and after a change that claims to remove any.

## Open

### Checks that a type should make unnecessary

- [ ] **A layer's kept fields are recovered by downcast, and a mismatch does nothing.** `LayeredIngredient::exchange_kept_fields`
  (`src/tracked_struct.rs`) takes `&mut dyn KeptFieldSet` and does `as_any_mut().downcast_mut::<KeptSet<C>>()`; if it is not one, the swap
  silently leaves the fields. A layer pairs each set with the index of the ingredient that made it, so the type is known by construction.
  Close with: the layer holds, per ingredient, a set that carries its own exchange (a method on `KeptFieldSet` taking the typed capability),
  so there is no recovery of a type at all.
- [ ] **`replace_owned_memo` checks that a memo is of this query.** `src/function.rs` (`FunctionIngredient::replace_owned_memo`): a memo of
  another query is refused at run time with the allocation given back. Close with: layer slots keyed by a token that is only made by the
  ingredient that owns the type, so a memo of another query cannot be offered.
- [ ] **`OwnedMemo::downcast_ref` / `into_shared` assert on type** (`src/function/delete.rs`, "an owned memo is of another type"), and
  `ErasedRetiring::typed` asserts the same. They are reached with the type the vtable was made for, so the assert cannot fire, but the type is
  not the proof. Close with: the vtable functions get the memo through the vtable's own typed entry points, which have no type to check.
- [ ] **`Table::memos` does not compare the generation** (`src/table.rs`). The infallible path relies on its caller holding a live key; the
  fallible `try_memos` (added with the deleted-key fix) is used only by `maybe_changed_after`. Audit the other callers of `memo_table_for` /
  `memo_slot` for a key that can be stale (the `CAN_BE_GONE` kinds) and move them to the fallible path, or give them a live-key token.
- [ ] **`acquire_read_lock` still panics** (`src/tracked_struct.rs`, "write lock taken; value leaked across threads or user functions not
  deterministic") on the infallible path. Close with: the live-key token above, so the infallible path is only reachable for a key that was
  proven live.

### Panics reachable from a collection or a restore

- [ ] **`ExclusiveMemos::exchange_fields` indexes `ingredients_vec[index]` directly** (`src/zalsa/exclusive.rs`); a layer from before a
  restore that changed the ingredients could panic. A layer carries the storage nonce; make the nonce check also prove the ingredient set.
- [ ] **`lookup_ingredient` panics on an index it does not hold** and is used with indices that come from layers and persisted state.
  Close with: an index type that is made by the storage it indexes (the way `Bound` is).
- [ ] Run `benches/panic_inventory.py` over the paths Cordial reaches (restore, verify, collect, session) and list what remains here.

### `unsafe`

- [ ] **`Slot::try_memos` for tracked structs** (`src/tracked_struct.rs`) uses the same `unsafe` as `memos` (`memos_unchecked` after taking the
  read lock). Miri has not been run over the change; run it at the end of the plan, and prove the diff of `unsafe` is only that shape.
- [ ] The `unsafe` in `MemoSlot::new` callers (`memo_slot`, `try_memo_slot`) rests on "memos live until the end of the revision". Close with:
  the lifetime of the slot tied to a revision token, not asserted in a comment.

## Not tested, said where it was claimed

- [ ] **Volatile accounting on a macro-call cache hit** (`crates/hir-expand/src/stable.rs` in the RA fork, `a0cb68a670`): correct by
  construction, no fixture makes a macro call volatile (a file with no path). Add one.
- [ ] **cfg set serialization under a symbol row table** (RA `7d13556d14`): the sort happens before symbols are written, so rows are
  assigned in the sorted order; argued, not tested.
- [ ] **A collector run against the layer roots**: `tests/layer_roots.rs` checks the roots a walk says, not that a sweep keeps them. The RA
  test that collects between context transitions and rereads every restored borrowed result (the issue's last criterion) is not written.

## Open issues from Cordial's `docs/issues` that are not closed in Salsa or RA

- [ ] restored rename loses the callee (root cause unproven; repin Cordial, reproduce at fork level, restore-vs-fresh differential)
- [ ] cfg variant retention is still quadratic in time after the fingerprint pass (`ca9c8636`): a chain of 256 takes ~63 ms in
  release (contributor graph capture 16 ms, snapshot capture 34 ms, the scalar loop 13 ms) against ~2.5 ms for a star; each result walks
  its prefix again. Needs a compositional representation of descendant graphs (a result's graph points at its predecessor's), which changes
  `ContributorLinks` and the saved snapshot; planned in `docs/planning/variant-retention-sharing.md`. Each input is also encoded twice, once for each of its two fields.
- [ ] cfg per-atom cutoff in RA (measure first)
- [ ] `FileContents::get` panics for a restored block's source (only if observed)

## Done

- [x] Keeping the results of a flip encodes a read value once per pass (`KeepPass`): serializations for a chain of 64 went from 8,320 to 128.
- [x] Verifying a memo through the key of a deleted tracked struct reports changed, not a panic (`1350185b`; `Gone`, `try_memos`,
  `SalsaStructInDb::CAN_BE_GONE`).
- [x] `in_session` / `in_query` are callable from another module (`1071bf40`; the signatures write the query's own types).
- [x] Equal `CfgOptions` are written as the same bytes (RA `7d13556d14`).
- [x] The stable hash of a macro call is made once in a walk (RA `a0cb68a670`).
- [x] A held memo layer, a recording, and the kept results are roots of a collection (`7a2bedcf`; a layer's contents trace themselves, so the
  walk has no downcast and no lookup).
