# Typed memo columns

Status: exploration. Nothing here is built. Written after `take_typed` added one `unsafe` block (`23fc19c1`) and the direction was set to
remove unsafe rather than add it.

## Why

A memo is stored today as a thin `AtomicPtr<DummyMemo>` in the memo table of the struct slot it is about. What it points to is a `Box<M>`
whose `M` is known only through a per-page list of `MemoEntryType { type_id, to_dyn_fn }`. Every crossing back to a type is therefore a
promise the compiler cannot see:

- `MemoTableWithTypes::get` and `insert` compare `TypeId` on every call (`type_assert_failed` is a panic on the fetch path), and then
  `from_dummy` casts, with a SAFETY comment resting on the comparison.
- `take_memo` / `take_memos` rebuild `Box<dyn Memo>` through `to_dyn_fn`; `take_typed` rebuilds `Box<M>` from that.
- `MemoIndex<M>` says which type sits at an index, but only as a number in a table the index does not name. It is a proof about the
  registration, not about the table it is used with.

Census of what this is: `src/table/memo.rs` 18 and `src/table/memo/storage.rs` 9 mentions of `unsafe`, and 34 mentions of
`TypeId`/`type_assert_failed`/`DummyMemo` in the two files.

The reason the storage is erased is real: a struct's table cannot be generic over its queries, because the queries are defined elsewhere
(`#[salsa::tracked] fn f(db, s: S)`), so there is no compile-time list of the memo types of `S`.

## Idea: the type lives in the column, not in the table

Each function ingredient owns a `Column<M>` (`M = Memo<C>`): a paged array of `AtomicPtr<M>` addressed by the position of a struct slot.
The ingredient holds it as the concrete type it is, so everything typed is typed, with nothing recovered:

- fetch, insert, replace, take and the layer's put-back are statically `M`. `TypeId`, `DummyMemo`, `from_dummy`, `to_dyn_fn`,
  `type_assert_failed`, `take_typed`, `replace_typed`'s cast: gone. The layer's `MemoSlots<C>` stores `Box<Memo<C>>` it took from
  `Column<Memo<C>>`; no index to mint, and no `MemoIndex` identity problem (the column is the token and the ingredient owns it).
- What must act on every column of a struct without knowing `M` is an erased trait that each column implements for itself (pillar 3):
  `clear(slot)`, `trace`, `memory_usage`, `save`. No downcast, because it never needs `M` back.

### The guard is the proof that the slot is live

Today `T::memos(slot, current_revision)` takes the read lock of the struct slot (a tracked struct's `updated_at`; the generation is
compared in `try_memos`) and hands out a raw `*const MemoTable`; deletion (`Slot::clear_memos`, under the write lock) and reuse are
excluded by that lock. A column entry is protected by exactly the same lock, so the design keeps it and names it:

    table.guard(id)  -> Result<SlotGuard<'db>, Gone>      // takes the read lock; carries (page, slot), checked once
    column.get(&guard) -> Option<&'db M>                 // addresses by what the guard holds, not by `id`
    column.publish(&guard, Box<M>) -> (&'db M, Option<Displaced<M>>)

`SlotGuard` is the capability of pillar 4; `Column` takes position from it, so a column cannot be indexed with an unlocked or stale
position. The write side is `SlotGuardMut` (what `clear_memos` holds today): `column.take(&mut guard)`.

### What stays unsafe

Publication is lock-free: a reader holds `&'db M` while a writer swaps the pointer, and the displaced box is freed only at the next
exclusive access (`Displaced`, `deleted_entries`). The dereference of an `AtomicPtr<M>` stays one `unsafe` site, with the revision/guard
proof. That is the inherent size of the problem. What goes is the part that was about types.

## What it changes

| now | column |
|---|---|
| `MemoTable` = one pointer in each struct slot (inline memo / array promoted) | nothing in the struct slot; one `AtomicPtr<M>` per column page slot |
| per-page `MemoTableTypes` list cloned from the struct ingredient's registered types | per-struct-ingredient list of `Arc<dyn ErasedColumn>`, registered where `next_memo_ingredient_index` is |
| `MemoIngredientIndex` / `MemoIndex<M>` / `MemoIngredientMap` | gone (the ingredient finds its column; enums of structs: still one column keyed by global page) |
| struct retire drops the slot's table | struct retire calls `clear(slot)` on each registered column |

## Open questions to settle before building

1. **Hot path.** `query_fetch` (cold_execute 96.3M, and the hot hit path): today split id, `assert_type` (TypeId), lock, inline/array
   branch, `TypeId` compare. Column: split id, lock, page, slot. Likely fewer instructions; measure.
2. **Memory.** Today a slot with at most one memo costs 8 bytes (inline) and more than one promotes to an array sized to all registered
   types of the page. A column costs 8 bytes per slot of each column page that exists. A query that ran for one slot of a page allocates
   that page of its column. Measure bytes per memo, sparse and dense, with `memory_usage`.
3. **Page addressing.** Ids are global page + slot. A column keyed by global page index is sparse; it needs an append-only,
   lock-free directory (as `Table`'s pages are). Prototype it before choosing.
4. **Teardown.** Interned structs free memos in `clear_memos(zalsa, stale)`; tracked structs in `Slot::clear_memos` and at slot reuse;
   `reset` for everything. Each needs the per-struct column list. The order against readers is the lock above; check `stale`/retire paths
   (`deleted_entries`) move with the memos and nothing outlives its revision.
5. **Persistence and accounting** walk memos per struct slot today (`Entries::iter`, `Slot::try_memos`); by column they would walk per
   ingredient, which is how save already thinks. Check `memory_usage` and the layer roots (`trace`).
6. **Enums of structs**: a function over a supertype is one ingredient with ids from several struct ingredients; one column covers them
   (global page), but teardown must find it from each struct ingredient's list.

## Order

1. Prototype `Column<M>` and `SlotGuard` standalone (a bench in `prototypes/`, not `src`): fetch hit and cold path instructions against
   the current table, bytes per memo, teardown cost. Decide on 1-3 and 6.
2. Typed column for function memos behind the existing `MemoTable` API (guard, get, publish, take), tests for lock/generation cases.
3. Move teardown, layers (`MemoSlots<C>` takes `Box<Memo<C>>` straight from the column), persistence, accounting.
4. Delete the table, `MemoEntryType`, `MemoIndex`, `take_typed`, `replace_typed`'s cast, `DummyMemo`; census.

Fallback if (1) regresses past what is acceptable: keep the table and make `replace` and `take_typed` share one audited site.
