# Typed memo columns

Status: built (`f3287306`, `f2ef3f4c`; results in the section at the end). Written after `take_typed` added one `unsafe` block (`23fc19c1`) and the direction was set to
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

## Prototype results (2026-12-20, two rounds)

`prototypes/columns/column_proto.rs` (a local file, not in git; built with the `rustc` line in its header), a std-only model of both stores
behind the same slot protocol (page type check, slot read lock, then the memo lookup). A is the erased table as it is now (one word per
slot, inline memo or array promoted on the second query, `TypeId` list per page, compared on get and insert). B is typed columns addressed by
a `SlotGuard`. It is a model, not salsa: it measures the part this change touches, not a whole fetch. Page length 128 as in `table.rs`.

**Round 1 was misleading.** It used a flat directory indexed by global page, which cannot exist (every column would carry a pointer per page
of every struct, and the table is unbounded). Its result, 30% fewer instructions per fetch, is withdrawn. Round 2 uses what a column has to
be: a directory per struct ingredient keyed by the page's number among that ingredient's pages, two levels (top, chunk of 64 pages, column
page). 262,144 slots, 4 queries registered, `benches/checkpoints/2026-12-20-column_proto.tsv` holds round 1 only.

Instructions per fetch (sequential sweep, 4.19M fetches, toggle-collect): A 49 (one query) and 48 (four); B 47 either way. Insert of all slots
with four queries: A 305.2M, B 220.2M (0.72). Teardown of all slots with four queries: A 277.7M, B 194.5M (0.70). A directory keyed by global
page (variant C: a fixed top level, which an unbounded table cannot have) gives 42 per fetch; it is the target if the directory can be
made cheap, not a result.

Cache behaviour is what decides this, not instructions: the sweep above is the friendliest pattern for both. Random order over all slots
(two passes, 524,288 fetches), callgrind `--cache-sim=yes`, data cache misses (D1 = L1 read misses, LL = last-level read misses):

| | D1 misses A | D1 misses B | LL misses A | LL misses B |
|---|---|---|---|---|
| one query (A inline) | 2.36M | 2.88M (+22%) | 631K | 593K (-6%) |
| four queries | 2.88M | 2.88M (=) | 1.23M | 679K (-45%) |

- With several queries per struct, B misses the last-level cache about half as often: the erased table's promoted array is a separate cold
  line per slot, while a column's entry is contiguous with its neighbours.
- With one query, B takes about one more L1 miss per random fetch than A, which keeps its inline memo word in the slot beside the lock
  (the column entry is a second line). It misses LL slightly less. A cost to be measured on real workloads, since most structs in a
  real database have more than one query.

Bytes per struct slot (slot plus memo storage, memos themselves excluded; A's slot carries its 8-byte word, B's does not):

```
slots=262144 memo=64B other=8B
k=0 A=16.00 bytes/slot  B=8.00 bytes/slot
k=1 A=16.00 bytes/slot  B=16.07 bytes/slot
k=2 A=48.00 bytes/slot  B=24.13 bytes/slot
k=3 A=48.00 bytes/slot  B=32.19 bytes/slot
k=4 A=48.00 bytes/slot  B=40.25 bytes/slot
sparse 1/64, k=1: A=16.00 B=16.07 bytes/slot
sparse 1/64, k=4: A=16.50 B=40.25 bytes/slot
```

- Dense: B equals A at one query, is smaller from two, and saves 8 bytes on a slot with no memos.
- Sparse: with one slot in 64 holding four queries, spread over every page, B is 40 bytes per slot and A 16.5, because a column page is
  allocated wherever one slot has a memo. This is the case needing special handling (smaller column chunks, or a threshold) and the real
  distribution on RA (how many queries per struct, how clustered) needs measuring first.

Not covered by the model: the real lock protocol of tracked structs, interned and input slots, enums of structs, retire and `deleted_entries`
interplay, persistence and accounting walks, and the real cost of an unbounded directory.

## Order

1. Prototype `Column<M>` and `SlotGuard` standalone (a bench in `prototypes/`, not `src`): fetch hit and cold path instructions against
   the current table, bytes per memo, teardown cost. Decide on 1-3 and 6.
2. Typed column for function memos behind the existing `MemoTable` API (guard, get, publish, take), tests for lock/generation cases.
3. Move teardown, layers (`MemoSlots<C>` takes `Box<Memo<C>>` straight from the column), persistence, accounting.
4. Delete the table, `MemoEntryType`, `MemoIndex`, `take_typed`, `replace_typed`'s cast, `DummyMemo`; census.

Fallback if (1) regresses past what is acceptable: keep the table and make `replace` and `take_typed` share one audited site.

## Built (2026-12-20)

The order above was followed in one step (the table and the column cannot both be the store). What differs from the prototype:

- A struct's pages are found by `SlotGuard`, which only `Table` makes, and the column reads and publishes through it; a guard of a struct the
  query is not of panics (`Column::not_of_a_struct`), as an index of another struct did before. That remains a panic to remove with a typed
  struct ingredient.
- The directory holds its pages without a once-cell (a page is made with the ones before it); this took 4 instructions per fetch.
- `StructColumns` replaces `MemoTableTypes`: it is what a struct ingredient keeps to tear down, trace and account for the memos of a slot
  without a memo type (`ErasedColumn`).

Measured (instructions per cached fetch, callgrind, one codegen unit, `benches/checkpoints/2026-12-20-fetch_path.tsv`): default 179.03 to
191.03, persistence 233.03 to 252.03. The model said 47 against 49 for the whole of a fetch; the real path has the table's page lookup and the
column's directory lookup, both `boxcar`, and the guard carries four words of position. `creation` and `memo_layers` do not move. The fetch
is the one place the change is not neutral, and the next thing to do about it is to measure it on a real workload (RA), with the cache
effects the instruction count cannot show (the model says last-level misses halve with four queries per struct and rise 22% in L1 with one).
