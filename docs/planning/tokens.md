# Tokens: what is left, and what closes it

**Since 2026-12-29 the place to plan from is `active-plan.md`.** What is below is the census and the items as they stood then.

Fresh plan, 2026-12-24, at `2e7e7c2f` on `typed-layout`. It replaces `bachata.md` as the place to plan from; `bachata.md` stays as the log of
how the layers were built. `TYPE_SAFETY_FOLLOWUPS.md` keeps the finished-item ledger.

## The method

Every item below is closed the same way, and an item that cannot be written this way is not an item:

1. **Name the guarantee** the code relies on, in a sentence a reviewer can check ("this slot is locked for writing by me").
2. **Make it a ZST** (or a one-word type whose only job is the guarantee), with a private field so nothing outside its module builds one.
3. **Control the mint.** The one function that may create it is the place where the guarantee is established (a lock taken, a page
   found, a claim won, a scope entered). Give it the narrowest signature that can establish the guarantee.
4. **Carry it as a sidecar** on the data it is about (`Id<K>`, `SlotGuard<Sh>`, `Branded<'s,'b,S>`, `Resolved`, `Locked<'g,..>`), so the
   function that needs the guarantee asks for the type and the check at the use site is not written.
5. **Judge it by where the check went**, not by lines: a check moves from every use to the one mint, never from compile time to run
   time. A new bounds check, `Option` or `expect` introduced to make a token type-check means the token is wrong.

Cost rule: neutral or better on instructions (callgrind, one codegen unit, old and new binaries side by side, per
`benches/CHECKPOINTS.md`). Safe over fast when a safe form exists and measures within noise.

## The census (`benches/safety_census.py src`, test code excluded)

| | count | what it is |
|---|---|---|
| `unsafe` blocks | 56 | |
| `unsafe fn` / `unsafe impl` | 7 / 1 (+6 `Send`/`Sync`) | |
| panics that stay in release | 101 | assert 27, expect 34, explicit 30, unwrap 10 |
| `debug_assert*` | 60 | not release behaviour |

Where the unsafe is (files with five or more): `zalsa_local.rs` 21, `interned.rs` 8, `table/column.rs` 7, `sieve.rs` 6,
`tracked_struct/protected.rs` 6, `runtime/dependency_graph.rs` 5. Everything else is four or fewer.

Reading all 70, they are four kinds, and only the first two are work:

- **A token's cash-in point that is not yet a token.** The guarantee is real, but a runtime protocol carries it (a pointer kept alive "by
  the caller", a CAS that cannot fail). Items 1 to 6 below.
- **Dead or superseded doors.** Items 1 and 2.
- **A token already cashed in at the one leaf that must, and the leaf is safe to call:** `interned.rs` `fields()` behind `Resolved`/`Locked`,
  `protected.rs` contents behind the read-locked stamp and `Claim`, `column.rs` entry deref behind `SlotGuard<Sh>`, `ShardIndex` for the shard
  array. The `unsafe` is the dereference the proof licenses. No work; Miri at the end covers them.
- **Not expressible as a token in safe Rust:** a hand-rolled thin allocation (`zalsa_local.rs`), `libc::clock_gettime`, lifetime
  laundering for a scope (`attach.rs`, `scratch.rs`, `frozen.rs`). The work there is containment (one small module, one audited surface,
  Miri), not removal.

## Candidates, in the order to do them

Each has: the guarantee, the ZST and who mints it, what disappears, the expected cost, and how it is verified. "Read" is what I read to
write the entry; "Confirm" is what must be read before the first edit.

### 1. Delete the doors nothing in salsa or Cordial uses

- `Id::from_index` (`unsafe fn`, `debug_assert`) and `Id::from_bits_unchecked` (`unsafe fn`): no caller in `src`, `components`, `tests`,
  `examples`, `benches`, nor in Cordial. **The RA fork uses `Id::from_index` once** (`span/src/hygiene.rs:94`, `SyntaxContext::id`) and
  `Id::from_bits` four times (`base-db/src/lib.rs`, `input.rs`). So `from_bits_unchecked` goes now, and `from_index` goes with the RA
  step in `jung-migration.md` (stage 3), which replaces it with a handle.
- `Accumulator`'s `IngredientImpl::push(zalsa_local, value)`: a public method that panics "outside of an active tracked function". The
  macro uses `push_in(query, value)`, which is the token form. Nothing calls `push`. Delete it; `accumulate` keeps its `Result` for the
  token path.
- Result: now -1 `unsafe fn`, -1 `unsafe` block (`from_bits_unchecked`) and -1 explicit panic (`push`); with the RA step, -1 `unsafe fn`, -1 block more. Cost: none (dead code). Verified by: the build, `--all-features` and the
  non-default feature sets.
- Read: grep over salsa, Cordial and the RA fork.

### 2. The claim is the proof: `publish` and `give_up` store, they do not compare-and-swap

- `tracked_struct/protected.rs:174-188`. `Claim::publish` and `give_up` do `stamp.compare_exchange(None, ..).expect("the claim holds
  the slot's lock")`. The guarantee is that this thread holds the write claim. The `Claim` already is the token for it (it is made only by
  `Protected::claim`, which wins the CAS that put the stamp at `None`, or by `claim_deleted`, which takes a `ReuseRight`). So the CAS re-checks the proof the type carries, and the `expect` is a panic
  that the type says cannot happen.
- Change: `OptionalAtomicRevision::store(Option<Revision>, Release)` and `publish`/`give_up` call it. `Release` is what the CAS's
  `AcqRel` was giving the next reader.
- Result: -2 `expect`. Cost: a store instead of a `lock cmpxchg` on every tracked-struct write; expect better.
- Verify: the `tracked_struct*` tests and `--lib`; `creation` bench (`tracked_create_many`, `tracked_reuse_*`) old and new.
- Confirm: that nothing else can change the stamp while a `Claim` is alive (`lock_for` and `claim` only CAS from `Some(..)`, so a stamp at `None` is written
  only by the `Claim` that holds it). Shuttle is not needed if so.

### 3. `Revision::load` has no `unsafe`

- `revision.rs:135`: `NonZeroUsize::new_unchecked` on an atomic that "only ever holds a non-zero". The guarantee is the encoding.
  Make it the type: the atomic stores `generation - 1` and `load` is `NonZeroUsize::MIN.saturating_add(x)`, which cannot be zero and
  compiles to an add. (The std has no atomic non-zero.)
- Result: -1 `unsafe` block. Cost: one add on a load; measure on `fetch_path`/`verify_edges`. If it is more than noise, keep the
  `unsafe` and note why; the rule is safe-over-fast only when it measures within noise.
- Read: `revision.rs`, `OptionalAtomicRevision` (which already uses 0 as `None`).

### 4. The condvar an edge waits on lives as long as the edge: no `transmute`

- `runtime/dependency_graph.rs`: `Edge::new` is `unsafe` and transmutes `Pin<&EdgeCondvar>` to `'static`, "the caller keeps it alive until
  the edge is dropped". Guarantee: the condvar outlives the edge. Make that a type: each blocked wait holds an `Arc<EdgeCondvar>` and
  the edge holds a clone, or the per-thread condvar is made once with its thread number and shared.
- Result: -1 `unsafe fn`, -3 blocks (5 sites). Cost: only on a blocked query (contended path), one reference count.
- Confirm: how `EdgeCondvar` is made today (per wait or per thread) and that `Pin` is needed for anything but the transmute. Shuttle
  tests exist for this graph; run them (`just shuttle`) only if the user asks, per the standing rule.

### 5. The first SIEVE state page is installed by a once-cell

- `function/eviction/sieve.rs:482-535`: `StatePageCell` is an `AtomicPtr` with a hand-written install (`Box::into_raw`, CAS, `Box::from_raw`
  on loss, `Drop`). `table/owned.rs` already does the same job with `OnceLock`. 6 sites.
- The obstacle is `MaybeZeroable`: the directory is allocated zeroed, and a null `AtomicPtr` is a valid zero; a `OnceLock` is not
  zeroable. Confirm whether the zeroed allocation is load-bearing (a large directory touched sparsely) or only a convenience.
  If it is load-bearing, leave it: the cell is already the proof, and the unsafe is the dereference it licenses.

### 6. Cycle heads are known to exist

- `function/execute.rs` (913 `unreachable!`, 925, 1537, 1553), `function/maybe_changed_after.rs:924`, `provisional_status(..).expect("cycle
  head memo ...")`. Guarantee: a key in the running query's `cycle_heads` is a head on this thread's stack, so its provisional memo
  exists. Today each use looks the memo up again and asserts it.
- Token: `CycleHead<'q>`, minted only by iterating the running query's head set (the set is the proof the head is on the stack), and
  carrying the `&Memo` or the key's tag, so `provisional_status` takes it and returns non-`Option`. It also saves the second table
  lookup.
- Confirm (large): read `cycle.rs` and the head-set construction to find whether a head can be removed between the mint and the use
  (a head that completes in another iteration). If it can, the token needs the iteration in it. This is the item most likely to need a
  design before code.

### 7. Storage identity, the brand (the large one)

- Sites: `table.rs:451` ("it was not made by this storage"), `lookup_ingredient`/`lookup_function` on a bare `IngredientIndex`,
  `Zalsa::ingredient_index` "uninitialized", `Id::from_bits` as a number door, `Id::of_restored`'s "the saved state's word", and the
  page/type/slot checks `adopt` pays. 23 identity panics in the last classification.
- Today the guarantee is a process fact: one storage per process (`claim_the_process`). That is what made `Id<K>` enough. It is a
  true fact and an untyped one: nothing stops a future second storage, and a number from a state is accepted on trust.
- The designed answer, proven in `prototypes/brand`: a session-scoped brand (an invariant lifetime `'b`) on what a session hands out,
  so a key of another session or storage does not type-check. Port not started.
- Why it is last: it touches every signature that now says `Id`, and the hot path payoff (page/type/slot checks gone from `adopt`) needs
  the instruction table to prove. It is also what lets jung delete its own `Files`/`Id::from_bits` restore plumbing.

### 8. Liveness: `CAN_BE_GONE` as a type

- `tracked_struct.rs:1293` (`read_slot`: "tracked struct is deleted, replaced, or write-locked"), `:1362`, `:1829`
  (`write_lock_taken`); `TYPE_SAFETY_FOLLOWUPS.md` items 5 and the two `Table::memos` bullets. The shape says whether a struct can be
  gone; make the infallible guard exist only for kinds that cannot, so a gone-able key cannot reach the panicking path.
- Confirm: which callers of `memo_slot_tagged`/`read_slot` hold a key that can be gone (the verify path does, and already uses `Gone`).

### 9. Contain, not remove: the thin allocation (`zalsa_local.rs`, 21 sites)

- `allocate_derived_with_header`, `ThinSlice`-like `slice`/`from_raw_parts`, `Drop`, the `Send`/`Sync` for `OriginAndExtra`. One type
  (a header and a slice behind one pointer, so the edge list costs a word) with 21 sites spread through a 2,600-line file.
- Change: move it to its own module with a small safe API (`with_header`, `push`, `as_slice`, drop), no `pub(super)` unsafe, Miri tests
  for the drop-on-panic and zero-length paths. The count of sites does not fall much; the surface that has to be audited does.
  No token removes it: the layout is the point.

## What stays, and why

- **Resource limits** (`u32::try_from(..).expect("fewer than 2^32 ..")` in `flatten`, `rows`, `save`, `sieve`, `zalsa_local`; page table
  "no room"; `nonce` exhausted; thread-number overflow): the check is the limit. Make them typed errors where a caller can act on them
  (`save`), not tokens.
- **Poison** (`sync.rs` three `unwrap`s): a poisoned lock is a panic elsewhere; policy, not typing.
- **The standard library's proof**: `Arc::get_mut(..).unwrap()` after the clones are drained (`storage.rs`); `RetireOnDrop`'s
  `Option::take` in `Drop` (Rust cannot move out of a `Drop` type without `unsafe`/`ManuallyDrop`).
- **A scoped lifetime**: `attach.rs`, `scratch.rs`, `frozen.rs`. The scope is the proof; the `unsafe` is the laundering the scope licenses.
  Revisit only if a closure-passing form measures the same.
- **FFI**: `clock_gettime(CLOCK_THREAD_CPUTIME_ID)`.
- **User misuse that a type cannot see**: singleton made twice, `specify` twice in a query, `NEVER_CHANGE` written, too many cycle
  iterations. These are errors with messages, which is what they should be.
- **serde's shape**: `blob.rs` thread-local for the reading context; a `Deserialize` impl has no place to take a token.
- **`debug_assert*`** (60): not release behaviour, and they document protocols for the tests.

## The protocol for each item

1. Write the test that exercises the guarantee from outside (for the ones where a bad state was reachable) or find the existing one; run
   it before the change.
2. Make the change; targeted tests only (`--test NAME`, `--lib`) between edits.
3. Gates, alone and in this order: `cargo fmt --check`; clippy (`--all-targets --all-features`, and `--no-default-features --features
   macros --lib --tests --examples`); the default-feature `cargo check`. Fix every warning.
4. Census before and after (`benches/safety_census.py src`), quoted in the commit message.
5. A micro-bench of the path the item touches, old binary and new binary, one codegen unit, counts in
   `benches/checkpoints/<date>-<bench>.tsv`, binaries kept in `checkpoint-bins/<date>/` named by commit.
6. Miri once, at the end of the plan, only if the `unsafe` diff is non-empty. Items 1 to 5 only remove `unsafe`, so the diff is
   deletions.

## Not in this plan

Typing the 21 `of_kind` sites of `IngredientAt` dispatch: a `DatabaseKeyIndex` is a pair of an ingredient index and an erased id, and the
ingredient decides what kind the id is. That is the erasure a mixed list of keys needs. Item 7 changes what the pair is proven against
(a session), not that it is a pair.

## Retention as a token (2026-12-25, from jung's carriers)

What jung found, a link to a reused interned slot, is one fact missing from the types: *this slot is retained for this revision*
(it cannot be reused until the revision ends, and the borrow of the database keeps the revision from ending). Settled so far:

- **Where it is proved.** Only at the doors that make a `Branded` (`adopt`, `attach`, `open`, `reopen`, `variant`, fresh interns). Each
  has a guard that asserts retention in release, because the unsafe read of an interned slot's fields depends on it. `attach` tells
  the refusals apart without reading the slot: `Replaced` (another generation), `Unretained` (this generation, not retained: reading
  what made the link retains it). It never waits for a shard lock (`interned-atomic` pins that).
- **Where it is not asked again.** `Slotted` is made from a `Branded`, so it is the proof: `resolve_admitted` asserts in a debug build
  only. This was the same fact checked twice per field read, and removing it takes more than the door costs (`interned_field`
  59.2 to 58.2 against the checkpoint, `held` 69.2 to 63.2, `attached` 120.2 to 111.2, `intern_hit` and `lru_bump` -4 and -8).
- **What retains a link in a query.** The edge of what made it: interning records one, and `Query::attach` now does
  (`retain_for_query`). Verifying a memo retains each slot it has an edge to, in order, before anything that holds the link runs.
- **Not done.** `Query::open` and `Query::reopen` still check at the door in release: they rely on that edge-order argument, which no
  type states yet (`interned_held_link` drives it for 60 revisions with slots reused, in a debug build). A link kept in the field of
  another interned struct is not retained by that struct: it needs the edge followed (fields traced), and until then it is `Loose`.


### Field edge retention: what was tried and why it is not "retain the children when the parent is retained" (2026-12-27)

Wanted: a link in a field of an interned struct (jung's `Path { name: Detached<Name, Is> }`) is `Held` when the parent is.

- **Refusing the link at compile time is wrong.** Tried making `Detached` `!Unpin` for a struct that can be gone, and requiring `Unpin` of
  the fields of an interned struct or an input. It is a real proof, and it rejects exactly what jung and `cycle_tracked_own_input` do
  (an interned struct holding a link to a tracked struct or a reclaimed interned value). Backed out (diff kept outside the repo).
- **Retained parent does not imply live child.** The parent's slot is validated when it is hit, which can be revisions after the child it
  names was last validated: the child's slot may already be another's. So walking the fields at the parent's validation can find a
  child that is gone, and then the parent is no longer a value that can be `Held` at all. A retained-parent token has to be made
  by a step that proves each child under that child's own shard lock, and the parent's lock cannot be held across it (two interned
  structs that hold links to each other's kinds would lock in opposite orders). So the parent's validation becomes: copy the links out,
  release, retain each child, then validate the parent, and treat a failure as a miss. That changes what an intern hit is.
- **Not started.** It needs a link-visiting trait over `Fields` (the `trace_body`/`derive(Immutable)` machinery is the model) and the
  two-step validation above, in `intern_id`, `ValidatedSlot` and `maybe_changed_after`. The cheap alternative (revive a same-generation
  unretained link under the shard lock inside `Query::attach`, with the edge it already records) gives jung the use in queries and
  keeps `Session::attach` refusing; it is a check, not a token.

### Field edge retention, built as a pin (2026-12-27)

The design that works is not "retain the children when the parent is retained" but "the parent holds the child": `Pinned<D, Db>` as a
field type. Where it is:

- **The proof is the construction.** A `Pinned` is made only by `Lookup::into_owned` of a `Pinning`, which is made from a `Slotted` (the
  child is retained now) with `Session::pinning`. The pin (a `u8` count on the child's `Value`, in what was padding) is taken where
  the parent's fields are made, which is once, and not where the parent is found again. A `Pinned` is neither `Clone` nor `Copy`
  (so `InternedData` is no longer `Clone`), so it is read by reference out of a retained parent.
- **A pinned slot is not reused.** The scan for a stale slot passes it over and bumps it; `is_retained` counts it. The pin is given back
  where the parent's fields are dropped from a reused slot (`ReleasesPins<Db, C>`, written by the macro with a `where` clause for each
  field written `Pinned<..>`). A count at `u8::MAX` is never released, which leaks the slot and never reuses it.
- **The read asks nothing.** `Session::open_pinned(&Pinned)` is infallible and its guard (`guard_admitted`) asserts in a debug build only.
  `interned_pinned_link` and `interned_pin_released` each fail with their half removed.
- **Persisting.** A `Pinned` is saved as its id and the count is not saved: a restored `Pinned` notes the slot it names as it is decoded, and
  `Zalsa::restore_pins` (at the end of a database restore, either visitor, and in `finish_segments`) takes one pin per note, once every slot
  is there. The count is exact, the format does not change, and a state with no `Pinned` pays 85 instructions in all (a flag is checked).
  Saving the count with each slot was tried first and cost +6 per slot to save and +15 to restore, which is why it is not that.
- **Not done.** Only interned children are `PINNABLE` (`const` assert in `Pinning::new`); a tracked child's liveness is its
  creator query's. A `Pinned` that is a field of a type the macro does not see through (`Option<Pinned>`, an alias) would keep its pin, so it is refused: `Pinned` is `!Unpin` (a `PhantomPinned`, no size), which every type that holds one is too, and the macro asks of every field not written `Pinned<..>` that it is `Unpinned` (`Unpin`), at the span of its type. Not caught: a `Pinned` behind a pointer (`Box`, `Arc`), which is `Unpin` whatever it points to.
- **Cost.** `struct_path` per op against `260bb7e9`: `intern_hit` 220.2 against 224.2, `lru_bump` 305.2 against 309.2, fetch, field,
  held and attached unchanged or lower; `creation` timed `intern_distinct_many` 253,572 against 255,616 and `intern_same_many` 71,737
  against 73,016. Getting there took three findings worth keeping: (1) the check for a pinned slot in the reuse scan cost +1 on the hit
  path whatever its shape, because the scan was inlined into the same function; (2) splitting slot reuse into its own out-of-line function
  (`intern_id_reuse`, returning the key if there is no stale slot) is what gave the hit path its registers back; (3) `intern_id_cold` must
  keep exactly one call site, or it stops being inlined and every allocation pays about 10.

## Tracked children: a link is a dependency on the struct being there (2026-12-27)

A tracked struct cannot be pinned: it is deleted when its creator runs again and does not make it, which is a statement about the
program's data, not a reclamation to postpone. So for a link to a tracked struct the type says what is true (`Detached` opens to
`Result<_, Gone>`), and the query that opened it has to depend on the answer.

What was found, by a test (`tests/tracked_stale_link.rs`, with the events of the run in its failure message): a query that read a link
kept in an interned field, then read an *untracked* field of the child, recorded no edge at all (`edges=0`, durability `NEVER_CHANGE`),
so it was never run again when the child was deleted. A tracked field was fine: its read is an edge, and a deleted struct fails it.
`retain_for_query` was nothing for a tracked struct on the ground that its field reads are the dependencies; an untracked field, or no
field, is not one. Now `Query::attach` of a tracked struct records an edge on the struct (`IngredientImpl::report_open`), whose
`maybe_changed_after` is "no longer there" (deleted, replaced, or dormant); its `changed_at` is the start revision, so a struct that is
made again unchanged does not make its readers newer than they are. Only the attach of a link costs anything; a tracked field read,
and a struct reached through its creator's memo, are as they were.

### The creator in the type (2026-12-27)

`Query::open` took a link out of any value the query read, on the ground that a verified memo names only structs that the queries it
depends on still make. That was a convention: a query that read a link out of an interned field and gave it back had a verified memo
that named a child nothing it depends on watches (`tests/tracked_open_of_a_kept_link.rs` was the repro: `open` on the dead slot panicked
with a message about locks). Now it is in the types:

- `Detached<D, Db, B = Anyone>`: `B` is `Anyone` (the link says nothing of who made the struct) or `By<f>` (the tracked function `f` made it
  and gave the link in its own result). It is a type and no data, and `attach` takes either.
- `Query<'s, 'b, Db, M = Anyone>`: `M` says which function is running, when the function says so by writing `Query<'db, 'b, impl Db,
  By<f>>`. Only that form has `detach_made(Made)`, which gives a `By<f>` link; `Made` is the proof the running query made the struct, so
  the two together say that `f` made it.
- `Seared<T, R = Anyone>`: `R` is `By<f>` for a value that a read of `f` gave (`f::in_query` and `KeyedFn::read`).
- `Query::open` takes a `Held<S>`: a `Seared` link such that `S: OpensFrom<B, R>`. Inputs and interned structs accept any (as before);
  a tracked struct accepts `By<f>` out of `By<f>` and nothing else. The wrong creator, and a link that says nothing, are compile errors
  (`tests/compile-fail/open_of_a_link_from_another_read.rs`, `open_of_an_unmarked_link.rs`), with the trait diagnostic naming `make` and `pass`.

How a tracked function's body is given its `Query`: `Run::in_query` hands the macro the borrowed parts (`Queries`) and the macro `pick`s the form the signature's type
names (`Anyone` or `By<f>`), building that one and no other, so the signatures users write do not change. The first version built both and relied on
the optimizer to drop the unused one: it left +13 instructions in each execution of a query with several arguments, and building one is exactly
neutral. Cost against the commit before, `wide_queries`: `executed` -412 (8 functions) and
-8,000 (128), `nested` -916 (`benches/CHECKPOINTS.md`).

Interned structs follow the same rule when they can be reclaimed (2026-12-27): `OpensFrom` for one is `By<f>` out of `By<f>`, and `Query::intern_made`
(the `new_made` of the struct, as `new_in` is for a session) gives the `Made` that says the running query interned it, so `detach_made` gives the
`By<f>` link. A struct is taken to be never reclaimed only when it is written `revisions = usize::MAX` (the macro reads the tokens: a type cannot
come from the flag, as a generic struct cannot have its parameters in a const generic), and then it opens from any link, as an input does. A
constant that is `usize::MAX` is taken for reclaimed, which asks more of a link and is the safe side. A tracked method names itself in
`By<..>` as the lifted function is named (`Input_made_by_a_method`), which `tests/tracked_open_of_a_kept_link.rs` has a case for.

## The wishing tree: storage for edge lists with no `unsafe`, no lock and no allocation (2026-12-27)

Item 9 above says the thin allocation of `zalsa_local.rs` can only be contained: the layout is the point, and no token removes it. That holds for
a raw allocation and not for a pool, because a pool's slots have one type and an index into it needs no pointer. `src/wishing_tree.rs` is the
module (test-only until it is wired; `#![forbid(unsafe_code)]`):

- The class (cell type, number of slots, length of a slot) is the type of the `Pool`, of its `Tag`s, `Lane`s and `Stored` lists, so an index is
  below the number of slots by its type (a mask the compiler sees through) and what is read is `take(len)` of a slot of `LEN`: no range check, no
  assert, no panic on a grant, a read or a retire.
- A `Tag` is not `Clone`: owning it is owning the slot. `Lane::grant` moves a tag into a `Grant`, `fill` writes the slot and gives a `Stored`,
  a `Stored` is read by reference (`Pool::items`) and given back by value (`Lane::retire`). The claim, the compare-and-swap and "who frees"
  are the moves.
- A lane (a thread's, with a vector that is made with its capacity and never grows) deals from its own slots. The pool is touched once for a
  batch: a pop of the stack of slots that were given back (a Treiber stack with a version in the head, so a slot popped and pushed again is
  not taken for the one that was read) or one `try_update` of the counter of slots never given out. That is lock-free, and the only place
  threads meet.
- The one failure is `Full`, at the grant. The only panics in the module are two conversions at the pool's construction that cannot fail and a
  const assert on the class.
- The stored words are atomics (two `AtomicU32` for an edge). In a prototype of the verify loop (`prototypes/wishing`, not in git) that was
  +1 instruction an edge against a plain slice, and the tree's index +8 a list; a grant, a write and a retire of 8 edges was about 68
  instructions against about 419 for `collect` into a `Box` and free (the heap figure includes the iterator, so the real gain is smaller).

Custody across threads (so that a list can travel with an async task and a lane stays a thread's): `Held<T>` is what a thread is making or
reading and is `!Send` (a future that holds one over an `.await` does not compile); `post` gives an `InFlight<T>` (`Send`, no accessors),
`land` takes it into the hands of whoever shows a `Lane` (which is `!Send`, so showing one says which thread), `publish` gives a
`Shared<T>` (`Send + Sync`, read by reference), and `reclaim` takes a `Shared` back and needs a `Quiescent`: an exclusive borrow of what
owns every reader (in salsa, the storage at the end of a revision, which is what `Expired` stands for today). The compiler refuses a `Held`
sent over a channel (`*const () cannot be sent between threads safely`), checked by taking the `post` out of the test.

Done since: the cells (`zalsa_local/edge_cells.rs`, `#![forbid(unsafe_code)]`): a word for each field of an edge, with the index kept as one less so
that a load is `NonZeroU32::MIN.saturating_add(raw)` and an empty cell decodes to an edge and not to a panic.

Not done: the extra header (it has `Drop` and is mutated in place, so it is not a slot of words),
the tag of an origin as an enum of typed tags (the constraint is that a memo's revisions are exactly three words, so `OriginAndExtra` must stay
13 bytes: a byte of tag and three `u32`s: the edges' tag, their length, and a tag of the extra), a compile-time gate that swaps the heap implementation for this, and the heap fallback for lists
longer than a slot.

### The extra header: what the code does, and a design that keeps it safe (2026-12-27)

What was traced (every caller of `with_extra`, `extra_mut`, the `set_*` methods and `tracked_struct_ids_mut`): an extra is **written only while
its revisions are unpublished**, held by value or `&mut` by whoever is building them (`completed_query.revisions`; a memo taken out of the
kept list in `adopt_read`; `revisions` before `Box::new` in `insert_memo`), and is **read by any thread after**. A published memo changes only
through atomics (`flags`, the iteration stamp, `verified_at`). So there is no in-place mutation of shared data to protect.

What does not fit: the extra has `Drop`, is large and heterogeneous, so it is not a slot of words; a memo's revisions are exactly three words
and `MemoHeader` has no slack (`verified_at` 8 + revisions 24), so an owned `Box` cannot go in the memo without growing every memo by 8
bytes; and a write-once cell (`OnceLock`) in a shared pool cannot be emptied through `&`, so a slot could not be reused without a lock.

The design that has none of those problems, with the proofs as types:

- **Two phases as a type parameter.** `QueryRevisions<Building>` owns its extra as `Option<Box<Extra>>` and has the `&mut` methods (`set_*`,
  `with_extra`, `tracked_struct_ids_mut`); `QueryRevisions<Published>` is the three words and has only the readers and the atomic setters.
  `publish(self, lane)` moves the extra into a write-once cell of the extras pool and keeps its tag in the origin's 13 bytes. After it, a
  mutation of an extra does not compile.
- **Reuse at the boundary, with the real proof.** A published extra is emptied only with `&mut Pool` (`OnceLock::take`), which is a
  `Quiescent` that no one can forge: the pool then has to live in the storage (which the deferred-free queue already has exclusively at the
  revision boundary) and not in a static. A memo that dies hands its extra's tag to a retire list, and the boundary empties them and deals the
  slots again. The pool cell is lock-free to fill and to read; nothing in it takes a lock.
- **Kept memos** (`adopt_read`) go from Published to Building by the same `&mut Pool` proof.

Cost to know before doing it: 130 mentions of `QueryRevisions` in 11 files and 221 uses of `.revisions`, which is mechanical and led by the
compiler, but is on the fetch, verify and execute paths, so it is measured with `verify_edges`, `wide_queries` and `creation` at each step.


### Giving a slot back: what the types can and cannot say (2026-12-27)

Checked at the revision boundary: an ingredient has `&mut self` there (`reset_for_new_revision` runs `deleted_entries.clear()`, which frees the
retired memos under `Expired`). But a memo also dies elsewhere (`OriginAndExtra::drop`, `SharedBox`, `RetireOnDrop`, the ingredient's own
drop, the table's type-erased drops), and none of those has a pool. So returning an extras slot cannot be left to `Drop`.

Built (`wishing_tree`, tests only so far):

- `Once<T>`: a write-once cell (`OnceLock`) for a value that has a destructor. `Grant::place(value)` fills it, `Pool::get(&Stored)` reads it.
- `Overwrite`: a marker for cells a new list overwrites (the atomic words). `Lane::retire`, which gives a slot back by a shared reference
  and so cannot empty it, requires it: a `Once` slot cannot be retired that way.
- `Pool::recycle(&mut self, Shared<Stored>)`: the only way a `Once` slot comes back. The pool is borrowed exclusively, and what a reader holds
  is borrowed from the pool, so no reader is alive; every lane borrows the pool too, so none is either. The cell is cleared (the value is
  dropped) before the slot is pushed. The state machine is `Held` -> `Shared` (published) -> recycled, or `Held` -> `Lane::retire` for atomics.

What it cannot say: Rust types are affine, not linear. A `Stored` that is dropped without being recycled compiles, and loses its slot (safe,
and counted by the pool being full early). The funnel to close that is on the memo side: the sites that free memos under `Expired`
(`free_all`, `release`, `reclaim`) take `&mut Pool` and hand each memo's `Stored` to `recycle`, and a memo is made only with a `Stored` it
has to give back. That is the next step (`DeletedEntries<T>` gets a trait on `T` for it), after the extras pool lives in the storage.

The pool grows (2026-12-27): `SLOTS` is the most a pool can address; storage is allocated in chunks of 256 slots as `fresh` first reaches
them, so a pool that is sized for the worst case costs nothing until it is used (an ingredient, or a storage, can have one without
preallocating). A tag is made only for a slot whose chunk exists, so a lookup finds it; the one that could not is answered with the pool's
spare cells and link rather than a panic. The one place a thread can wait is the install of a chunk (`OnceLock::set` of a chunk that was
built first), once per 256 slots; grants, retires and reads are lock-free. Not measured yet: `cells` now finds a chunk before the slot.

Brand and the cost of the chunk lookup (2026-12-27): `Pool`, `Tag`, `Stored`, `Lane` and `Grant` carry a brand `B` (`PhantomData<fn() -> B>`): a
tag of one pool is not accepted by another of a different brand, at no cost. In production the brand is the session-scoped one of
`prototypes/brand`. Reading 1024 lists of 8 two-word cells (instructions, difference of 3 passes and 1 pass, halved): plain slice with the
length in hand 54,287 per pass; through `Pool::items` 71,685. So 17 per list (about 2 per edge of 8), of which about 9 is the chunk lookup (the
pool before chunks was +8). The verify loop is 693 per edge, so it is 0.3% of an 8-edge list's verify. The branch that remains is std's
`OnceLock::get`; there is no safe way to say "this chunk is there" to std.

Lane without the pool (2026-12-27): a `Lane` held `&'p Pool`, which cannot live in a thread's handle beside the storage that owns the pool (it would
borrow from its own sibling). A lane is now only its free tags, and `grant`, `retire` and `release` are shown the pool; the brand says it is the pool
of these tags. A lane no longer gives its slots back by `Drop` (it cannot reach the pool): the handle that owns it calls `release` when it is dropped,
which is one place. `recycle(&mut Pool)` is the stronger for it: no lane borrows the pool, so exclusion is of readers alone.

## State of the wishing tree, 2026-12-28

Live: the edges of a derived origin with no extra data and one to eight edges are a `Word` in the 13 bytes of the origin, naming a slot of
the packed pool, or of the wide pool if one edge does not pack. Every other origin is the allocation it was. A list is read as a slice of
cells whether it is in a pool or in an allocation (`SliceWithHeader` holds the same cells, and drops its `Copy` bound for a compile-time
`needs_drop` assertion), so the iterator has the variants it had before pooling and a read costs what it did.

Where a slot goes back:
`Memo::retire` (the memo is replaced or evicted), `OriginAndExtra::replace` (the edges are replaced: an extra header put on, edges cleared,
reads set), a memo taken out of a column (`Column::take` and `replace` give a `Slotted`, whose drop gives its slots back, so nothing that
can unwind holds them bare), and `detach` (a memo goes into a memo layer, which can
outlive the storage, so the layer holds an allocation and no slot). What is dropped at the drop of a storage is not lost: the pools go with it.
There is no count of lost slots: the exchanges that take a memo out hand over a type that gives its slots back, and a debug counter that
said so after the fact (with its `TEARING_DOWN` brackets and `tests/pooled_slots.rs`) was removed when that held.

Not done, and why: the extra header (`QueryRevisionsExtraInner`) and the lists of more than eight edges are still `SliceWithHeader`, which is
where the `unsafe` of `OriginAndExtra` is. The extra is mutated after it is published through `reopen` -> `Building` -> `publish`, which is by
value, and holds no access to a pool; a pooled extra is read by reference and needs exclusive access to the pool to be changed. So the extra
moves into a pool only with either the extra made out of fields that are changed by a shared reference (atomics) or a mutation that holds
`&mut Pools`. A box on every memo is not an option: `QueryRevisions` is three words and the memo header has no room.

## Long lists in the tree, and what the extra needs, 2026-12-28

Live: a list of more than eight edges is one boxed slice of cells, the value of a write-once slot (`Once<Box<[Cell]>>`) in a pool of its own
(`LONG` beside `IN_POOL` in the tag). It is given back by `bury_from` (the owner is shown exclusively and forgets the word; the slot goes to the dead
stack) and the box is dropped by `Pools::sweep`, which `new_revision` and `evict_lru` call because they hold `&mut`. The chunk size of a pool is a
const parameter (`CH`, default 4096, a power of two by assertion): the long pools have chunks of 256 slots and 16,384 slots, so their tables are 64
entries and the first long list does not make an allocation of 4096 boxes (dropping that was 33k instructions). Two reads of the tag were the cost
to chase: a `match` over the 18 variants of the tag byte became bit-mask tests, and a four-way value made of which pool a list is in and then
matched on cost 11 instructions per `verify_memo`. The read of a list of a slot is now chosen by the bits of the byte (`pooled_short`, `wide_bit`,
`untracked_bit`, each tested against the variant it replaces). Counts against the commit before: one round +0.7% (about 5k per database, the two
tables), per round +0.2%, wide queries executed +0.1%, nested +1.3% (eight databases).

The extra, as guarantees. What was found by reading the code, before any of it was written:

1. **Where an extra is changed.** Only through `Building`: every `&mut` method that touches `extra_mut` or `with_extra` is reached from a `Building`
   method, and a published memo is read by reference. So an extra that is being made need not be in a pool: `Building` can hold it as a value
   (no `unsafe`, no allocation until it is published), and `publish` is the one exchange that moves it into a slot (`Held` -> `Shared`).
   `reopen` (persistence only, one caller) is the exchange back: duplicate the slot's value, `bury_from` the slot, hold the duplicate.
   Removing the `Deref` of `Building` to `QueryRevisions` is part of this: a deref would show an origin with no extra in it, which is wrong without
   being a type error.
2. **Two kinds of extra.** `tracked_struct_ids`, `cycle_heads`, `iteration`, `cycle_converged`, `ownership` and `contributors` do not depend on the
   database type. `accumulated` and `contribution_snapshot` do (`AccumulatedMap<Db>` holds the jar's accumulator cells), and accumulators are a
   default feature, so they are not a corner. A pool of `Db`-typed values cannot be in `Pools`, which has none.
3. **Making `Reading` and `Pools` generic over `Db` is the wrong way to carry it.** It was tried (the patch is kept in the scratchpad as
   `generic-reading-attempt.patch`, 1,700 lines, not applied). `ZalsaLocal` owns the lanes and is not generic on purpose (`attach` keeps an erased
   pointer to it), and `Decoding` and `OwnMemo` hold a `Reading`, so the parameter ran through the deserialization seeds, which have nothing to do with
   extras. The `Db`-typed part is read by code that already holds a `Zalsa<Db>`, so it takes a narrower token from the `Zalsa` (a pool in `Store<Db>`,
   granted from the shared stack since these memos are the rare ones) and `Reading` stays `Db`-free.
4. **So the extra is two records**, each a `Once<_>` slot in its own pool: the `Db`-free one in `Pools`, the `Db`-typed one in `Store<Db>`. A derived
   origin has the room for both words: the metadata is the word of the list, and the 8 bytes of payload that it does not use are two words (the
   extra's, the `Db`-typed extra's). An assigned origin with an extra (rare) holds its index in the record.
5. **Serialization** (`QueryRevisionsExtra` is `Serialize`/`Deserialize` and a memo is serialized from its revisions) reads the extra through the
   pool, so the serializer is shown the `Reading` that it already has for the edges.
6. **What stays until growth.** The heap list (`SliceWithHeader`, the union payload, the `Send`/`Sync` impls) is also what a list becomes when a pool has no
   slot to give. It goes when a pool cannot be full (a table of chunks that grows, which is also what makes the table small to make: a directory
   of tables made when first reached, with one more dependent load on the read of a list unless the short pools stay a single level).

Order: `Building` holds its own extra (no pool; the unsafe `with_extra` path goes away for memos being made) -> the `Db`-free record in the tree ->
the `Db`-typed record -> `reopen` by exchange -> growth -> the heap origin and its union removed.

### The extra is a slot of the pool of extras (2026-12-28, built)

Points 3 and 4 above were wrong, and the user said why: keeping `Reading` free of `Db` meant erasing it, and erasure is not a type-safe pattern. The
token that reads the pools now says which database they are of (`Pools<Db>`, `Reading<'z, Db>`; the lists are `Lists`, which has no `Db`), so there is one
`Db`-typed pool of extras beside the lists and not two records. The lanes of the lists stay in `ZalsaLocal`, which is not generic; the lane of the extras is
in `DbLocal<Db>`, which is.

What is built. `Building` holds the extra as a value beside an origin that has none (`Building { revisions, extra }`, no `Deref`), and every method that
changes an extra is on it. `Building::publish(Publishing)` is the one exchange: it grants a slot from the thread's lane of extras, `place`s the value, and
the origin records the word (`SLOT_EXTRA` in the tag; the 8 bytes of payload that a pooled or empty origin does not use hold the word as an `Id`). An
origin with no edges and an extra is `DerivedEmptyEx`. Where there is no slot to give, or the edges are in an allocation (the heap list is not gone yet),
the extra is in the allocation as it always was. The readers take the `Reading` (`extra(reading)` is an inline test of two bits of the tag, and a call
only for an origin that has an extra: without that test the call was not inlined and cost 14k instructions in `verify_edges`).

Given back as the list is: `give_back` buries the slot (`bury_from`, dropped by the sweep). A layer's `detach` takes the value out whole under `&mut`
(`take_value_from`, which the pool offers only to the exclusive borrow), and `reopen` copies the value and buries the slot, because a published memo
is read through a shared reference. A restored memo has its extra in the allocation of its origin (a restore has no lane), and `reopen` moves it out.
`Memo::new` and `MemoHeader::new` take the `Publishing`; a publisher that is not a thread running queries (a restore, a poisoned memo, a kept result
that is adopted) uses `Pools::publishing_once`, which makes a lane and gives it back.

Measured in instructions against `cea00966` (typed1; `benches/checkpoints/2026-12-27-pooled-edges.tsv`): `verify_edges` one round +0.07%, five rounds
-0.25%; wide queries executed -0.35%, nested -0.06%. `creation` (`checkpoint-bins/2026-12-27/creation-typed1.default` against `creation-extras3.default`):
`tracked_create_many` 176,892 -> 177,688 (+796, once per database: the first slot of the pool of extras, a chunk of 256 values), `tracked_reuse_many`
121,971 -> 121,977. A chunk of 64 and a pool of 1<<14 did not change the +796, so it is the grant and not the size.

### Growth (2026-12-28, built)

A pool's table of chunks was one entry per chunk of the whole number space (256 entries for the lists), made and dropped for every database, and it
fixed the capacity. It is now a `Directory`: the first 16 chunks are in the pool itself, and segment `k` is a table of `16 << k` chunks made when its
first chunk is wanted (`c.ilog2() - 4` and a subtraction find it). Every level is a `OnceLock`, so nothing a reader holds moves, and there is no lock on
the read path and no `unsafe`. `LISTS`, `LONGS` and `EXTRAS` are all `1 << 28`, every slot a word can name; creating a pool no longer allocates.

Instructions against `cea00966` (typed1): `verify_edges` one round -0.2%, five rounds -0.47%; wide queries executed -0.17%, nested -0.17%;
`creation` `tracked_create_many` 176,892 -> 178,467 (+0.9%), `tracked_reuse_many` +0.4%. Of the 1,575, 768 is exactly 3 instructions in each
of the 256 calls of `TrackedValue::new_in` (register allocation in the identity hash, which no change of the pool's size or of what is inlined
moved); the rest is the first slot of the pool of extras, once per database. A chunk of 16 extras instead of 256 saved 188 of that, since a chunk
no longer costs a table entry. After that change: `verify_edges` one round -0.31%, five rounds -0.55%; wide queries executed -0.26%, nested -0.2%. Forcing `MemoHeader::new` and `Memo::new` inline was needed: with the larger pool
the compiler stopped inlining `MemoHeader::new`, and the by-value copy of `Building` cost 38 instructions in each of 1,024 executions.

### Layers hold memos that own what they hold (2026-12-28, built)

A layer outlives the storage that made it, so a memo in one cannot name slots of the pools. `detach` used to copy the edges to an allocation of the
origin and leave the memo the type it was. Now there are two types: `QueryRevisions` (in the pools) and `DetachedRevisions` (a slice of edges, an
extra data value, the scalars: plain safe types), and `Memo` and `DetachedMemo` over them. The two exchanges are `into_detached(&Pools)`, which
copies the edges, copies the extra out of its slot and buries the slot, and gives the list's slot back; and `attach(&Pools)`, which deals slots
to the edges and publishes the extra. Both need only a shared borrow of the pools, which is what a layer has where a memo enters it (`take_value_from`,
which needed the exclusive one, is gone). `MemoSlots` entries and the inbox of kept results are `DetachedMemo`; a swap attaches what goes into the
storage and detaches what comes out; `drain_kept` attaches. A memo that a layer does not keep is retired, which it was not before. Test:
`swapping_a_layer_in_and_out_loses_no_slot` (8 lost slots with the `give_back` in `into_detached` removed). Instructions are unchanged
(`detached1`: `verify_edges` 1,116,617 and 1,756,953, wide 3,204,221 and 3,079,213).

Restore is the same: a saved memo deserializes to `DetachedMemo` (a saved origin becomes `DetachedOrigin`, its edges owned) and is attached where it
is installed (`restore_memo`, and `decode_kept` for the kept results of a state; a kept result that is dropped is retired). `Memo::restored` and the
heap-origin constructor for saved origins are gone.

### The heap origin is gone (2026-12-28, built)

With layers and restore holding memos that own what they hold, nothing needs an origin that is an allocation. `OriginAndExtra` is now a tag, a
payload that is an `Id`, and a `u32`: plain words that every bit pattern is a value of, so there is no union to read as the tag says, no
`SliceWithHeader`, no `Send`/`Sync` impl, and no `unsafe` in `zalsa_local.rs`. `src/slice_with_header.rs` is deleted.

- **A pool that has no slot ends the process** (`Lane::deal`). A pool addresses `2^28` slots and grows as slots are dealt, so this is the one way a
  grant can fail, and it was only ever answered by the heap list. `derived_in`, `long_in` and `put_extra` are infallible.
- **The origin of no edges has no allocation**: `DerivedEmpty` and `DerivedUntrackedEmpty` are tags of their own (the dangling pointer of an
  allocation of no size was the payload).
- **An assigned origin with extra data is a slot of a pool of its own** (`AssignedExtras`, `AssignedExtra { key, extra }`): the origin has room
  for the word and not for the key beside it. It has its own brand, lane (`ExtraLanes` holds both) and `Keeps` impl, so the word of one cannot be
  read in the other. Its `forget` leaves an origin of no edges (the key was in the slot): whoever gives the slot back is retiring the origin.
- **The tag is one byte**: 22 origins, each its own variant; `has_extra` is the one bit `SLOT_EXTRA`.
- `QueryCompletion::finish` (the flattened result of a cycle) is dealt slots like any other completion, from the lanes of the thread.

Test: `assigned_origin_with_extra_keeps_the_key`, and the lost-slot counts of the extras and detached tests, which now cover every origin there is.
