# The interned slot: what the shard lock is for, and the machines that replace it

Written 2027-01-02 at `e442963a`, from `src/interned.rs` (the intern, reuse and validation paths, `Locked`/`Member`/`Stale`, `RevisionQueue`, `KeyMap`, the LRU links),
`src/interned/slot.rs` (`ValidatedSlot`) and the tests that pin reuse. Part of the tower (`tower.md`, R3). The first draft called this "the one machine where the lock-free
answer is open" and "sketched": that was a statement that I had not read the bodies. Having read them, the lock is not one thing and the answer is not open.

## 1. What the shard lock protects: five jobs, three of them not what a lock is for

Every intern (a hit included) takes `shards[i].lock()`. What it holds, by job:

| # | Job | Where | What it really is |
|---|---|---|---|
| 1 | **insert-if-absent** of a key | `find` then `insert` (`intern_id`, `intern_id_cold`) | a real atomicity need: two threads interning the same new fields must get one slot |
| 2 | **remove the victim's old key**, insert the new one | `forget`/`remember` in `intern_id_reuse` | the same table, mutated at the wrong time (mid-revision, under readers) |
| 3 | **the recency order** | `lru::Ends` in the shard, `prev`/`next` `AtomicLink`s in every value, `bump`, `unlink`, `link_front`, `oldest_stale` | a *policy* (which stale slot goes first), kept as a linked list because it is needed at reuse |
| 4 | **exclusion of the fields** while a stale slot is overwritten | `replace_fields`, `set_id`; `fields: UnsafeCell<C::Fields>`; `unsafe impl Sync for Value` | a *phase* problem: reuse mutates a slot that readers may hold, so it relies on "stale means nobody holds it" |
| 5 | **stamping a validation** | `ValidatedSlot::retain_value` takes the lock only to read the generation and `store(max(stamp, revision))` | a monotone word (`fetch_max`) plus a generation check: no lock needed if the generation cannot change under it |

Jobs 2, 3, 4 and 5 are one fact seen four times: **a slot is reused while the revision is running**, so readers, the index and the order must all be protected from a
mutation that can happen at any moment. Move the mutation to the place where nothing else runs (`&mut Zalsa`, the boundary between revisions, where
`Ingredient::reset_for_new_revision` is already called) and the reasons for 2, 3, 4 and 5 go. Only job 1 is left, and it is an insert-only problem.

The lock also forces the rest of the file's shape, which is why `interned.rs` holds **all 7 of its `unsafe`**: the six `UnsafeCell` reads of the fields under the lock, and the `Sync` impl that says so
(`// SAFETY: ... fields is mutated only while holding that lock after stale-slot reuse guarantees no references remain`), and the `Locked<'g>`/`Member`/`Stale` brand scheme that is the compiler's attempt to
check that a lock is held. Three leaks and two panics are its by-products: a pin count that saturates at 255 and "leaks the slot rather than reusing it"; a generation at its maximum that "leaks the slot"; the
`assert!` that "interned value in LRU so must be in key_map"; the `assert!(last_interned_at < current_revision)` in `oldest_stale`; `assert_validated`'s `panic_unvalidated`.

## 2. The processes, each on its own (Lock Semantics)

There are two competing processes, and they do not need to overlap:

* **Interning** (concurrent, many threads, *during* a revision): look a key up, make a slot if there is none, stamp a slot as used. Everything it does is **monotone**: slots and index entries are added, stamps only go up.
* **Collecting** (one, *between* revisions, `&mut`): take slots that nobody has used for long enough out of the index and hand them back to the allocator.

The lock serializes what the phases would separate. Separated, each process is a machine with nothing shared.

### The slot (a word and a generation; the pool cell of the allocator)

```
            grant (wait-free, a pool lane)            validate(now): fetch_max(stamp)           sweep: Exclusive, derived Stale
 Vacant(gen) ─────────────────────────► Live(rev) ─────────────────────────► Live(now) ─ ─ ─ ─ ─ ─ ─ ─► Vacant(gen+1)
   ▲                                          │                                                        └► Exhausted     (gen spent: named, counted, terminal)
   └──── the pool's tend ◄────────────────────┴── durability raised (monotone) ─► Immortal (terminal; never swept)
```
*States.* `Vacant(gen)` → `Live(stamp)` → back to `Vacant(gen+1)`, or `Immortal`, or `Exhausted`. **`Stale` is not a stored state**: it is *derived* (`stamp` outside the window, durability `LOW`, unpinned), and the only maker of a `Stale<'x>` is the sweep, which holds `Exclusive`. So "no one holds this slot" is a
type (`Stale` cannot exist while any `&'db` does, as `&mut Zalsa` and `'db` cannot overlap), not a comment and a lock.
*Tokens.* `Validated<'db>` (today's `Resolved`: the proof that the slot is `Live(now)`, minted only by intern and by validation, and carried by every read, so `assert_validated` and its panic have nothing to check); `Granted` (the writer's right to write the fields of a `Vacant` cell: the pool's `Written` transition);
`Stale<'x>` (sweep only); `Immortal` (exists); `Pinned` count as below.
*The fields* stop being `UnsafeCell<C::Fields>` and become the **pool's cell**: `Vacant → Written(fields) → Buried → Vacant`. They are written once by the granting thread before the slot is published (by the index insert, which is a release) and are immutable until the sweep, so
a read is `&Fields` from a `Written` cell: safe, no lock, no `unsafe`. The `Sync` impl goes with the cell.
*Pins.* A `Pinned` link holds a slot against reuse. The count is `AtomicU8` that saturates and leaks; it becomes a `u32` whose overflow is **refused at the pin** (`Err(PinsFull)`, a value), and a pin is given back where the pinning value is swept (`release_pins` is already called there), so the count is
never stuck. A sweep that meets a pinned slot treats it as used now.
*Exhaustion.* A slot whose generation is spent (`next_generation` is `None`) is the terminal state `Exhausted`: it stays allocated, is counted and reported, and is never offered. That is a resource spent and *said*, like `Nonce`'s and the page index's, not an unbounded leak: bounded by slots, one per 2^gen-bits reuses.

### The index (a key to a slot): `Index<Shared>` and `Index<Exclusive>`

*Shared phase: insert-only, lock-free, safe.* Buckets are `AtomicU32` heads; chain nodes `(hash, slot, next)` are cells of an append-only pool and are never freed while the phase lasts (so there is no ABA and no reclamation problem). **Insert-if-absent**, job 1:
probe the chain comparing `hash` and then the fields (`Eq` on the immutable `Written` cell, and *outside any lock*, so a user `Eq` or `Hash` that panics or re-enters cannot poison or deadlock a shard: today it runs under the mutex); if absent, grant a slot and write the fields, make a node whose `next` is the head
that was seen, and `compare_exchange` the head; **on failure rescan only the nodes added since**, and if an equal key is there, bury the slot just granted (it was never published; the granting lane owns it) and return the winner. No lock; no `unsafe`; the linearization point is the CAS.
*Exclusive phase.* `remove(slot)` and `grow` are plain `&mut` operations (`AtomicU32::get_mut`), so the sweep needs no CAS and the table resizes between revisions; a chain that got long within a revision is a cost and not a fault.
*Exchange.* `intern(key) → Interned::{Hit(Validated), Made(Validated)}`. The hit path is a bucket load, a chain walk, an `Eq`, and a `fetch_max` on the stamp.

### The recency order: per-revision logs, not a linked list

What the LRU list is *for* is finding the stale slots without a scan. A slot is appended **once per revision** to the log of the revision it was first used in (the winner of the stamp's `fetch_max` from an older revision appends: one append per slot per revision, the same frequency as today's `bump`). The window keeps the logs of the last N
active revisions. At the boundary the log of the revision that leaves the window lists the only candidates: each is stale if its stamp is still that revision (it was not used since), mortal, and unpinned; a pinned one is appended to the current log. **The order is the logs' order.** `lru::Ends`, `lru::AtomicLink`, `LruEntry::{prev, next}`, `bump`, `unlink`, `link_front`,
`oldest_stale` and `passed_over_if_pinned` go, as do 16 bytes of every value.

### The window (`RevisionQueue`): a ring, advanced at the boundary

"Recent revisions in which interned values were read; revisions may be created in bursts" is a ring of N revisions, today a `SmallVec<[AtomicRevision]>` shifted under `lock: Mutex<()>` by the first intern of each revision, with `is_primed` (a `bool`) and `is_stale`. It is advanced at the boundary, under `&mut`, by `reset_for_new_revision`,
and **a revision is active if its log is not empty** (an intern or a validation happened), which is the queue's own definition. `Filling(k) → Primed` is a state: `Primed` is a token (a ZST) that the sweep needs and that `intern` no longer tests for.

### The sweep (`reset_for_new_revision`, exclusive)

`(Exclusive, the logs that left the window, the misses of the revision) → reclaimed slots`: for each candidate: remove its key from the index, release its pins, bury its fields (the pool's `Buried`), clear its memos (`clear_memos` already takes a slot exclusion; here it takes `Stale`), bump the generation, and `Vacant` or `Exhausted`.
**How many to reclaim is the one semantic decision** (below).

## 3. The decision that was not mechanical: reuse is no longer immediate (**decided 2027-01-02, by the user**)

**Decided:** option 3 below. Reuse waits for the next revision, and the user's reasons are the design's: it is a **correctness** matter before it is a cost (a slot mutated while its revision is running is what made a lock, `unsafe` and a recency list necessary, and every invariant in the file is a defence against it), and the lock it would keep is not faster or cheaper in any case. The risks and the timing tests below stand; the alternatives stay for the record.

Today a miss reuses a stale slot **at once**, in the same revision, and *only as many as the misses need*; stale slots that no miss asks for stay in the index and a later intern of the same key still **hits them with the same `Id`**, so memos that depend on that id stay valid. Mutation at the boundary cannot see future misses. Three ways, and the one to take:

1. *Sweep every stale slot.* Simple and deterministic, but it changes a behaviour: a value unused for N revisions is gone, and re-interning it makes a new id that invalidates whatever read the old one. Rejected.
2. *Keep the lock for the reuse only.* Brings back jobs 2 to 4. Rejected.
3. **Reclaim as many as were needed** (chosen): a miss in the shared phase always grants a fresh slot (from the vacant list if the last sweep left any, else a new one) and increments the revision's **debt**; at the boundary the sweep reclaims that many of the oldest candidates, so the set of reclaimed slots is the one lazy reuse would have chosen, one revision later. Unneeded stale slots stay findable with stable ids. The cost is bounded: one revision of fresh interns held at once (the memory bound rises by that much), and the table is not "full" at the moment of a reuse.

**What this changes that tests will say:** a value is reused in the revision *after* the one in which the miss happened, not the same one, and `DidReuseInternedValue` is emitted when a vacant slot with a spent generation is granted. The tests that name the reuse event or depend on when a slot is reused are `interned-revisions`, `interned-atomic`, `lru_reused_slot`, `salsa_stale_ids`, `salsa_certify`, `layered_interned`, `persistence_pinned`, and the pin family (`interned_pinned_link`, `interned_pin_released`, `interned_held_link`, `interned_stale_attach`, `interned_unvalidated_attach`, `interned_query_attach`); each is read before step 6 and any expected revision moved by one **on purpose**, in the same change, with the reason in the test. This is a breaking change that adds guarantees and the design phase allows it.

## 4. What goes, what comes

**Goes:** `shards: Box<[CachePadded<Mutex<IngredientShard>>]>`, `IngredientShard`, `KeyMap` under a lock, `lru::Ends` and `lru::AtomicLink`, `LruEntry::{prev, next}`, `Locked`, `Member`, `Stale` (the brand scheme), `RevisionQueue.lock`, `restored_pins: Mutex<Vec<Id>>` (the restore's `Restoration` carries it to the seal), the `shard: u16` in every value, `fields: UnsafeCell`,
`unsafe impl Sync`, **all 7 `unsafe`**, the saturating pin and generation leaks, and the asserts named above. **Comes:** `Index<Shared|Exclusive>`, the revision logs, `Validated`, `Stale<'x>`, `Exhausted`, `PinsFull`, `Primed`, a typed sweep. Two of the tower's census numbers move: `unsafe` 16 → 9 (all of `interned.rs`'s), and 3 lock fields (`shards`, `RevisionQueue.lock`, `restored_pins`).

## 5. Steps (each with the existing tests as its gate, and one test that states the guarantee first)

1. **Pins and generations as values.** `PinsFull`; `Exhausted` as a named state and counted. Test: the 256th pin is refused, a slot at its last generation is reported and not offered.
2. **The window as a ring advanced at the boundary**; `Primed`. Test: the queue records each revision once (`revision_queue_records_each_revision_once` exists) and a burst of writes with no intern does not age values.
3. **`Validated` everywhere a field is read**; `assert_validated` and `panic_unvalidated` go. Read first: the doors that take a bare `Id` (`guard`, `fields_by_id`, `data`): they need a validating form that gives `Validated` or a typed refusal.
4. **The fields as a pool cell**; the `UnsafeCell` and `unsafe impl Sync` go (the largest step: `Value`'s layout changes, and `SIZE_IS_PACKED` is retired while sizes are not counted).
5. **The index: insert-only shared phase and exclusive phase**, the `Locked` brand scheme out; stamping by `fetch_max`. Test: two threads interning one new key get one slot (shuttle, `tests/parallel`), and a panic in `Eq` or `Hash` leaves the table usable.
6. **The logs and the sweep with debt**, the LRU list out; the three timing tests updated on purpose. Test: unneeded stale slots keep their ids.
7. **Restore**: `restored_pins` into the restore's token; the key map is rebuilt at the seal (`reset` already clears it).

## 6. Not read, and risks

* `restore`/`save` of interned values (`entries`, chunk writing, `changed`) and how the key map is rebuilt: step 7 reads them first.
* The read doors that take a bare `Id` (step 3), and `entries`'s use of `ValidatedSlot::current` (a scan that validates while it selects).
* Whether `reset_for_new_revision` is called for an ingredient that interned in a revision that had no write (the log must be swept even if no `&mut` came between: `zalsa_mut` is the only exclusive entry, and a long run of reads has no boundary, so the window advances at the *next* write, which is the same as today's "revisions created in bursts").
* The performance of an insert-only chain table against a `hashbrown` table under a shard mutex has not been measured; the design phase does not count instructions, and the measurement is listed with the deferred costs in `tower.md` §8. The hit path loses a mutex acquire and gains a chain walk.
* The interaction with `layered_interned.rs` (a swap of a shelf into slots of interned keys whose slots a later revision reused): the shelf's entries name slots by id, and a sweep between two swaps can make a shelved id stale. The shift's `Shelf` must be told which ids it holds (`shift.md` Q-series), or the sweep must skip a slot a shelf refers to (a `Pinned`-like hold that the shelf takes and gives back: the same pin, not a new mechanism).
