# The active plan (now the log: the plan is `tower.md`)

**2027-01-02: the plan is `tower.md`.** This file is the log of how the tree got here, with its dated notes kept as they were written; its status
table, counts and order were read against the code on that date and several no longer hold (`tower.md` §9 lists them). Read it for the reasoning
behind a decision, not for where the work stands.

Written 2026-12-29 at `8ecce5d3`, branch `fetch-returns-result` (all local, nothing pushed); step 4 added 2026-12-31 at `f213c3a9`.
**Plan from here.** The other documents in
this directory are history and design notes: `bachata.md` (how the layers were built), `tokens.md` (the census of `unsafe` and panics),
`memo-custody.md` (claims, stealing, cycle rule), `cycle-build.md` (what the cycle steps replaced), `jung-migration.md`.

## The strategy

Type safety by type state, tokens and sidecars. A guarantee is a value, usually zero-sized, that only whoever is entitled can make, and
the operation that needs the guarantee takes it. Misuse is a compile error.

- No new `unsafe`, no locks. No flag, check or refusal standing in for a type.
- Inside the safe boundary (a hit, a walk of dependencies) instructions are neutral or better. At the boundary (admission, a miss, what
  takes `&mut`, restore) they may be spent, to buy guarantees and not runtime checks.
- **Exchange, never discard.** A proof that goes in comes out: either passed along as it is, or aggregated with others into a richer
  proof or set of proofs, which the caller is handed. A function that consumes a proof and returns a bare value or a `bool` is a
  defect (see "Proofs are handed on").
- A breaking change is welcome when it gives the caller a proof to build on.

Before each design, three answers are shown to the user and heard on:

1. What must never happen?
2. What value could only someone entitled to do the thing be holding?
3. Who creates that value, and can anyone else get one from something everybody holds, such as `&db`?

Writing "check", "refuse", "flag", "assert" or "this shouldn't happen", or a workaround that callers have to live with, means a token
is missing. This applies to obstacles met on the way, which is where it has been skipped.

## Done in this line of work

| Commit | What |
|---|---|
| `24b3287c` and before | Claims by age (no dependency graph); a failed read is a `Stopped` token, not a panic; `Unlost` publishes |
| `049e56b6` | An unsettled value is its attempt's alone; poison and abandonment are gone |
| `9bbccd74` | A cycle recovers if any query in it can, whichever is asked first |
| `ba731a5e` | A converged cycle makes every member final (`Converged`, `Published`, `Ending`) |
| `b00359ab` | A read is lent by its reader (session or query), not by the database |
| `1fa6e2bc` | Cycle callbacks are given the `Query`, not the database |
| `9dea95ea` | `Outside`, born with the storage, opens sessions |
| `be4dc84b`, `791f32e9`, `8ecce5d3` | First batches of callers moved to `Outside::session` |
| `7ddd9539`, `1c0dfc64` | K4: what a thread keeps (reasons, lessons, cancellation, pages, the stack, the claims, the unrecorded scope) is plain state written through the exclusive right |
| `f2d0b9be` | A running query's frame is owned by its guard; the frames below are lent as a shared chain (`Link`); no stack, no depth, no push and pop |
| `a7599d37`, `daace36e` | A backtrace reads heads from the frame; an unsettled memo of an earlier lap has its own type (`Held::{Reusable, Earlier}`) |
| `75e0e804`, `f213c3a9` | A head is exchanged for its memo once (`Anchored`); a head with no memo, and a participant with no outer head, are `Reason::Defect`; `merge_stamp` is a join |

Eviction benchmark at `b00359ab` (callgrind, `no_eviction`): `fast_path` 94319, `fill_and_evict` 466747. Full suite last run there:
982 passed, plus doctests. Since then only the tests of each change have run.

## Where it stands, and what is left (2026-12-31, at `4cc19ef4`)

This section is the order. It is changed by a dated note under an item, and the items are not rewritten: what went wrong in step 4 was
that the step was appended to and restated until it could not be followed. An item is done when its gates are green. The work under each
row is in "The work from here, researched against the code", which follows, with the code copied from the tree.

| # | Item | State | Where |
|---|---|---|---|
| 1 | Step 1, the session token | Done in code: the old doors are deleted (`with_query(`: 0 uses), every writer takes `&mut Outside`. **Left:** the book, and the uses of the public `salsa::attach` (11) | W8 |
| 2 | Step 2, an unfinished value is its round's | Built. **Open, not researched:** the tracked structs, accumulated values and persistence layers of a round | W8 |
| 0 | **The floor, as a safe allocator** (table, ids, the claim, the memo slot, interned's slots) | Read as exchanges: 5 gaps, F1 to F5, which are mostly one allocator missing pillars (growth, allocation, reclamation, index). **Done first, in the order of "The allocator".** The allocator is specified (2027-01-01: hung tags, one keeper, one machine, two kinds of names) and the memo path is read; the struct slot's allocator is read (2027-01-01: two `UnsafeCell`s in the crate, both the in-place rewrite; a proof ledger of the types that name without proof); **next: read `update_fields`, the identity map, the save and restore of the three kinds, and who has only an id; then design the struct slot as a cell** | F1 to F5, the allocator section |
| 3 | Step 4, a cycle's proofs | Built, with A (a driver is a position). **Held by an invariant, not a type:** the cell of the census (step 4, "B"). **Left:** the small sites, the frame as a type, provenance | W1, W2, W3, W4, W5 |
| 4 | Step 3, proofs are handed on | `holds` and `lost_above` are done (they are `Unlost` and `Lost`). **Left:** the typed engine (`Many` searches and panics), typed edges, the audit of the public surface **Watershed plank P5 (2027-01-01):** `maybe_changed_after` gives a `Verified` proof and not a bare `VerifyResult::Unchanged` (the proof is dropped at the caller today; `Certified` exists in `certify.rs` only), so the mouth of the watershed and certification share one proof. | W7, W2b |
| 5 | After these | A memo owned and not a raw pointer (38 `unsafe` lines in 15 files; **no longer blocked: a cell of the query's pool, in the allocator section's order (step 5)**, W6); `async`; jung and Cordial notes; the book | W6, W8 |
| 6 | At the end of the whole plan, once | The full suite and `cargo test --all-features --doc`; shuttle; Miri if the `unsafe` diff is not empty; `cargo clippy --features persistence --bench wide_queries`; `claim_path` in instructions, default and `persistence`, including the size of `Fetched`, `Reusable`, `Head`, `Reach` and the cold read per role | |
| 7 | **The watershed** (`watershed.md`): a write pushes its change down to the levels below it, and the mouth reads what arrived | Designed 2027-01-01, **not built and not to be built in parts**. It stands on six planks, found by reading each guarantee it needs down the stack (ledger G1-G12 in `watershed.md` §8): P1 the restore as a machine (**buildable now**), P2 typed keys, P3 typed words and per-ingredient set tables, P4 the record machine's writes, P5 `maybe_changed_after` gives a proof, P6 certification and the mouth share `Certified`. It is the last plank, after all of them | `watershed.md` §8-§9 |

What I will not do again: build above a floor that the plan says is missing, and call a guarantee closed when it is held by how the
functions happen to be called. Where that is all that can be had, the item says so, once, with the invariant.

## The floor: exchanges from the bottom of the call stack (2026-12-31, at `1a7f108b`)

Added after the user said to start at the bottom of the call stack and to find each gap as a missing exchange, not as a panic to
patch. **This is the order of the work: F1 to F5 come before W1 to W5 below** (which are upper floors), and F3 and F4 replace W7 and W6.
The census at this commit (`python3 -I benches/safety_census.py src`): **28 unsafe sites** (24 blocks, 4 `Send`/`Sync` impls), **116 panic
sites** (81 in release: 26 `assert!`, 27 `expect`, 19 explicit, 9 `unwrap`; 35 `debug_assert!`). The floor (`id`, `table`, `table/column`,
`table/owned`, `wishing_tree`, `nonce`, `revision`, `sync`) has 9 of the unsafe (7 in `column.rs`) and 17 of the panic sites.

### The exchanges as they are

| # | Exchange | Have → gives | What makes the proof | Status |
|---|---|---|---|---|
| 1 | process → storage | `Storage::open()` → `(Storage, Outside)` | `claim_the_process::<Db>()`, a `static Mutex<Option<&str>>` that panics on a second | **Gap F1** |
| 2 | storage → `Outside` | `Outside::born()` is `pub(crate)`; only `open` and `another(&mut self)` call it | private constructor | closed |
| 3 | `Outside` + `&Db` → session | `lend` → `attach_query`, which panics "Cannot change database mid-query" | a thread-local identity | **F5, not decided** |
| 4 | page → slot → `Id<One<T>>` | `PageWriter` (made only by `push_writer`, not `Clone`, `&mut` to allocate) → `allocate_owned` → `(Id<One<T>>, &T)` | token, `OnceCell` slots, no `unsafe` | closed |
| 5 | `Id` + table → `SlotGuard` | `owned_guard_if_of`, `get_guarded` → `Option` (a stale id is a real case) | the table, after the slot's protocol | closed for typed ids; **Gap F2** at the untrusted edge |
| 6 | guard + column → `&'db M` | `SlotPage::get` | the guard's `'db` | by an `unsafe` deref: **F4** |
| 7 | publish, displace, free | `publish` → `(&M, Option<Displaced>)` → `DeletedEntries` → `Expired` (needs `&mut`) → `Box` freed | `Displaced`, `Retiring`, `Expired` | tokens, closed; the `unsafe` is in 6 and the `Box::from_raw` |
| 8 | exclusive slot | `SlotExclusion` (made after a lock protocol) or `&mut Table` → `SlotGuardMut` → `take`, `replace`, `map` | `SlotGuardMut::new` is private to the table | closed |
| 9 | `One<T>` guard → `Many` guard → `Dir` | `many(guard)` drops which variant; `typed_dir` searches by number | none | **Gap F3** |
| 10 | restore | a staged `Zalsa` with no claim is swapped in by `commit_restore` (one `Store`) | the swap | closed; the one place the claim is bypassed, by design |

### F1. The claim of the process is global state and a panic, not a value (exchange 1)

**Three answers.** (1) A second storage in a process, so that a `Detached` or an `Id` names the wrong storage. (2) A value that says
"this process's storage is this one", which only the one that took it holds. (3) `Storage::open`; nothing else, and a `&db` gives none.

*Code now:*

```rust
// src/database.rs:2032
static CLAIMED: std::sync::Mutex<Option<&'static str>> = std::sync::Mutex::new(None);
pub(crate) fn claim_the_process<Db: 'static>() {
    let mut claimed = CLAIMED.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(first) = *claimed {
        panic!("a second storage was made in this process (`{}`, after `{first}`): a handle names its storage by there being only one", ...);
    }
    *claimed = Some(std::any::type_name::<Db>());
}
// src/zalsa.rs:588: taken in with_jars, except for a restore's staged storage and the test-only new_unleased
        if claim { crate::database::claim_the_process::<Db>(); }
// src/database.rs:2063: a proof that costs nothing, because of it
    pub fn sole(&self) -> Sole<'_> { Sole { _borrow: std::marker::PhantomData } }
```

*What rests on it* (each says "a process has one storage" in its comment): `Table::page_of` (a page that is not there was "made up",
`table.rs:209`), `foreign_handle` (`:431`), `Exclusive::sole` (`database.rs:2059`), `Database::existence` (`:228`), `Detached`'s doc
("the lease taken where a storage is made", `session.rs:155`: the word "lease" is in no code), the statics of `restoring.rs` (`ANY_PINNED`,
`DECODING`, `PINNED`), `variants.rs:734`, `Expired::of_own_log` (`delete.rs:173`: "there is no other storage to give, and nothing to
compare"). **A cost it has today, found by the probe (2026-12-31, deleted):** two storages in one process, of the same type or not,
panic at the second `open`; so the tests run one to a process (nextest), and `cargo test` and the justfile's Miri lines that run
several tests in a process (`--test-threads=1`) cannot pass. I have not run the Miri lines.

*The missing exchange.* "Taking the process" is a fallible step that happens once, and after it everything is typed. The shape that
the code already uses for the same thing (`PageWriter`, `Outside::born`, `Unlost`): the fallible step is the only `Result`, and what it
gives is consumed:

```rust
/// The storage of this process, made once: what every id and every handle is of. Not `Clone`.
pub(crate) struct Process(());                       // in the Storage's handle; `Sole` is made from `&Process`, not from nothing
static TAKEN: AtomicBool = AtomicBool::new(false);
impl Process { fn take() -> Result<Process, SecondStorage> { if TAKEN.swap(true, AcqRel) { Err(SecondStorage) } else { Ok(Process(())) } } }
impl<Db: HasStorage> Storage<Db> { pub fn open() -> Result<(Self, Outside<Db>), SecondStorage> { let p = Process::take()?; ... } }
```

**No lock (user, 2026-12-31): the claim is one atomic swap, as above; the `Mutex<Option<&str>>` goes.** What that costs is the name of
the first database in the message: a lock-free claim cannot keep a string without a second cell, and `SecondStorage` says what it is
without it.

`Storage::open` has 234 call sites in 223 files (`tests`, `benches`, `examples`, `components`, the book); the rust-analyzer fork has
none yet. A test helper `open()` that `unwrap`s is the mechanical change. The restore's staged storage takes no `Process` (it becomes
the storage's contents): `with_events(None, .., false)` at `zalsa.rs:644` stays a private door, as now, and `new_unleased` (test
only) goes when a test can hold a second `Process`-less storage by the same private door. **The decision for the user:** the signature
of `Storage::open`, a `Result`. **Gate:** `--lib`, `--test salsa_*`, compile-fail; the 234 call sites by the tool of step 1.
**Known:** the whole chain, the 234 count. **Not known:** whether shuttle runs reach `claim` (the claim has no `cfg(shuttle)`).
**Code understood: 85%.**

### F2. Untrusted bits reach an `Id` by a door that panics (exchange 5)

**Three answers.** (1) A saved file, or a caller's number, that makes the process panic. (2) `Option<Id>` from `try_from_bits`, then
the table's `Option` guard: two fallible exchanges, which exist. (3) `try_from_bits` is `pub(crate)` and used by `restore.rs:382`,
`function/restore.rs:43,125`, `keep.rs:463`, `lru.rs:38`, `singleton.rs:59`, `zalsa_local.rs:3911`: the untrusted boundary is already
fallible. **Two production callers of the panicking `from_bits` are not:**

```rust
// src/id.rs:321: a serde Deserialize of an Id, for whatever saved data holds one
        serde::Deserialize::deserialize(deserializer).map(Self::from_bits)     // from_bits: try_from_bits(bits).expect("attempted to create invalid `Id`")
// src/tracked_struct.rs:2894: the keys of a tracked struct's saved map
                let id = Id::from_bits(id.parse::<u64>().map_err(|error| { de::Error::custom(...) })?);   // the parse is a Result; the next step is not
```

A key whose low 32 bits are zero (`"0"`, `"4294967296"`) panics the process on restore. By reading, not run: no test in
`persistence_restore_errors.rs` covers a tracked struct's key (the four tests there are memo keys, zero memo ids, ranges, manifests).
*What it becomes:* both use `try_from_bits(..).ok_or_else(|| de::Error::custom(..))`, and `from_bits` is deleted from non-test code
(every other caller of it is in a test). The public `#[doc(hidden)] Id::from_bits` is then test-only. **Gate:** a new test per
site (a saved state with the key `"0"`), `--test persistence_restore_errors`.

*The other half of this gap, and the reason it is an exchange and not a check:* `Id::of_kind::<K>()` is a free promotion of a bare id to
a typed one (47 uses in `src` and `components`), and `Table::page_of` is the door that then panics when it was "made up". With F1 the
claim "an id this storage made always names a page" is true of ids the table made, and only of those. The missing exchange is a
typed id made by the table and nothing else (`Id<One<T>>` is: `of_owned(page)` takes the page, exchange 4); `Id<Many>` and `Id<Erased>`
are made by `of_kind`, `many`, `of_guard`. **Not known:** which of the 47 `of_kind` sites take an id that came from outside the table
(the method: read each for where its id came from; the restore ones are validated by `initialized_owner`, `zalsa.rs:418`).
*Also at this gap, small and certain:* `foreign_handle`'s `wanted: Option<..>` parameter is `None` at its only call (`table.rs:215`), so
its two branches are dead; `inspected_guard`'s `unreachable!("an inspected slot is an initialized one")` (`table.rs:350`) is `checked_pos`
returning `None` for an id that an inspection gave, which the inspection should only ever give as a guard. **Code understood: 70%.**

### F3. The `Many` guard drops the variant and a search finds it again (exchange 9)

**Three answers.** (1) A supertype's query reading a slot through the wrong variant's directory, found by a search that can come up
empty and panics. (2) A guard that says which variant in its type. (3) The variant's own `guard_if_of` (`session.rs:1603`, and the
macro's per-variant code), which has the variant in hand.

*Code now:*

```rust
// src/table/column.rs:153: a typed guard becomes a Many guard: the variant is dropped
    fn many(guard: SlotGuard<'_, Self>) -> SlotGuard<'_, Many> { SlotGuard::new(guard.pos) }
// src/table/column.rs:177: and is found again, by a search over the variants by number, with a panic
    type Dirs<M> = Box<[(IngredientIndex, Dir<M>)]>;
    fn dir<M>(dirs: &Self::Dirs<M>, pos: SlotPos) -> Option<&Dir<M>> { dirs.iter().find(|(s, _)| s.as_u32() == pos.ingredient_number()).map(|(_, dir)| dir) }
    fn typed_dir<M>(dirs: &Self::Dirs<M>, pos: SlotPos) -> &Dir<M> { match Self::dir(dirs, pos) { Some(dir) => dir, None => not_of_a_struct(pos) } }
// src/table/column.rs:156: the same for a query of one struct, at the other end
    fn dirs<M>(structs: &[IngredientIndex]) -> OneDir<M> { let [ingredient] = *structs else { panic!("a query of the slots of one type is of one struct ingredient, not {structs:?}") }; ... }
// components/salsa-macros/src/supertype.rs:196-200 (and :206, :216): a Many tag is turned into a variant's by a chain of tests, the last assumed
    if let Some(tag) = zalsa.tag_if_a::<#init_types>(tag.erase()) { return ...::many(...guard(zalsa, tag)); }
    <#last_type>::many(<#last_type as InDb<__SalsaDb>>::guard(zalsa, zalsa.tag_of_the_rest::<#last_type>(tag)))   // tag_of_the_rest: a debug_assert only
```

*The missing exchange:* the `Many` guard has the page's ingredient number (data: `pos`) and not the variant (type). The directories of
a supertype's column are one for each variant, in the order of the variants; a guard that carries the ordinal (a zero-sized `Is<V>`, as
`Detached` already does: `Is<V>` from `widen`) selects the directory by type and not by search, and the two panics (`not_of_a_struct`,
`One::dirs`'s) have nothing to refuse. **The constraint stands from the measurement** (step 3, "Next: the engine keeps the case"): the
engine must not be generic over the case (19 KB of code a query); the case is exchanged at the door, and the engine is given the
directory. **Not compiled yet; the first step is a standalone file that selects a directory of a tuple by `Is<V>` with one `impl` per
variant written by the macro** (so no overlap), as W3's was. 21 places name the searching doors. **Code understood: 45%.**

### F4. The memo slot's deref: the one place the floor is `unsafe` for a reason (exchange 6)

`column.rs` has 7 of the floor's 9 `unsafe` sites, and they are one fact: a memo is a leaked `Box<M>` in an `AtomicPtr`, so that a
reader holds `&'db M` while a writer swaps the word.

```rust
// src/table/column.rs:403
    pub(crate) fn get(&self) -> Option<&'db M> {
        let memo = self.page.entry(self.slot).load(Ordering::Acquire);
        // SAFETY: A non-null entry is a `Box<M>` leaked by `publish`. A memo is freed only under exclusive access to the storage ...
        unsafe { memo.as_ref() }
    }
// :548, the way out by value, under SlotGuardMut: the persistence layers take a memo out of a slot owned
        let old = page.entry(guard.pos.slot).swap(std::ptr::null_mut(), Ordering::AcqRel);
        (!old.is_null()).then(|| Slotted::taken(unsafe { Box::from_raw(old) }, pools))
```

What is typed already (exchange 7): a displaced memo goes to `DeletedEntries` and is freed only with an `Expired`, which needs `&mut`.
So the deferral is a token chain. What is not: the borrow out of the word. It would be safe if a publication never overwrote what a
reader can hold, which is **an append-only cell for each publication** (as `Unfinished<T>` is: `push(&self) -> &T`, drained by `&mut`),
with the slot's word naming the current cell. The one requirement that breaks it is the way out by value: `take` and `replace` hand the
memo to a layer owned, under `SlotGuardMut`, with only `&Column`. Append-only cells cannot give a cell's content out by value under
`&self` without an atomic or a lock on the cell. **So this is not a missing exchange but a question about what the slot is**, and it is
the one to talk about, not to design: what does `SlotGuardMut` give, a `&mut` to the slot's cells (then the cells can be
`Option<Box<M>>` and `take` is safe), or only a promise? `exclusive_guard(&'a self, &'a mut impl SlotExclusion)` borrows the table
shared, so today it is a promise. **Code understood: 40%.**

**Answered 2027-01-01 (the allocator section; the memo path read).** What the slot is: a name in the column's entry, for one cell of
a pool that the ingredient owns. `take` needs no memo by value (it reads `&M` and drops; the layers take `DetachedMemo<C>`, which is
owned data), and the `&mut` the evictor needs is `&mut` of the ingredient's pool, held at `reset_for_new_revision` and (once
those methods take `&mut self`) under `OwnMemo`. So `SlotGuardMut` is not the proof that gives `&mut` to a cell; the exclusive borrow of
the pool's owner is, and `SlotGuardMut` says only which slot. **Code understood: about 70% of the memo path; the struct slot's
allocator is not read.**

### F5. The thread's attachment is a second check on a fact the types might carry (exchange 3)

`attach_query` panics "Cannot change database mid-query" if the thread is attached to another handle (`attach.rs`, `attach_unattached`), and resets the
cancellation token when the outermost attachment ends. `Attached` holds only an identity (`Cell<Option<usize>>`): no pointer, nothing
is read through it. The public `salsa::attach(db, op)` and `attach_allow_change` set it and give no `Local`, so they give no read; they
are used by 11 lines in `tests/cancellation_token.rs`, and by the rust-analyzer fork in 6 lines (its global-database cache is built
on them: `interner.rs:2375`, `:2381`), so removing them is a migration item of jung. **Not known:** whether the panic is reachable
without a second `Outside` on the same thread opening a nested session (a query body has none). If it is not, the exchange that
replaces it is "one session at a time on a thread", and the proof would be the `&mut Outside` itself, plus that `another()` tokens
are on other threads, which `another(&mut self) -> Self` does not say. **Not researched beyond this. 30%.**

### Small and certain, at the floor

| Site | Code | Fix |
|---|---|---|
| `wishing_tree.rs:253,257` | `cells.into_boxed_slice().try_into().unwrap_or_else(\|_\| unreachable!("there are CH of them"))` | build the array with `std::array::from_fn`: no `Vec`, no conversion, no panic |
| `nonce.rs:43` | `Nonce(NonZeroU32::new(value).unwrap(), ..)` after `value` started at 1 and only grows | the counter's loaded value is non-zero by construction: keep it as a `NonZeroU32` |
| `revision.rs:37` | `Revision::from(g: usize)` does `NonZeroUsize::new(g).unwrap()`; `from_opt` exists | take a `NonZeroUsize`, or have callers use `from_opt` |
| `sync.rs:122` | `panic!("more threads run at once than a thread number can name")` | a resource limit: a `Result` at thread registration if anything can be done; otherwise stays |
| `table.rs:126,175` | `assert!(idx < MAX_PAGES)`, `assert!(idx < PAGE_LEN)` | resource limits at the cold allocation: stay, said once |

### The order

F1 (the claim as an exchange) → F2 (two `from_bits` sites and their tests; the `of_kind` reading) → F3 (compile the selection first) →
the small table, each one line → **talk about F4 and F5** → then W1 to W5. Each item: three answers heard, targeted tests, clippy ×4, no
`unsafe` added.


## The four antipatterns, and the unsafe as tokens (user, 2026-12-31; read at `4c2ce540`)

### U. The four remedies, and the unsafe as tokens (user, 2026-12-31)

The four rules, as given, and how they sort what the floor has:

- **Locks: the wishing-tree pattern.** Lock-free by forethought and pre-allocation: tags are hung out, a holder of one is the only one
  who can use its slot, and when there are none the grant says `Full` (its only failure, at the grant, where a caller can do something).
  Candidates seen in the code: `Table.non_full_pages: Mutex<FxHashMap<IngredientIndex, Vec<PageWriter>>>` (a pile of writers that a
  thread takes and gives back: a tag pool), `Coordinate.clones: Mutex<usize>` with a `Condvar` (`cancel_others` waits for every other
  handle), the interned shards. **Not decided, to talk about at length:** interned's key lookup, because a tag is a slot and a lookup by
  key is a map; the shape of "no tag, no child" for a map is a fixed set of cells that a key hashes to.
- **Erasure: generics and monomorphization**, so that the value and proof combinations are a closed set that can be enumerated. Seen:
  the table's pages (different slot types in one `boxcar::Vec<Page>`, re-typed by a `TypeId` compare in `owned_guard_if_of`); `ErasedQueue`
  (`AtomicPtr<()>`, then `Box::from_raw(ptr.cast::<T>())`); `Many`'s search. **Measured against it:** the queue was erased so that one
  `push` stays warm and the entries stay a pointer; the closed set here is the memo types of the queries (`DeletedEntries<T>` is
  already typed and wraps the erased queue), so the test is the checkpoint method, one bench, before and after.
- **Panics: a `Result` if the operation is irreducibly fallible, otherwise no state to occupy.** At the floor the irreducible ones are
  all one thing, **a resource that is spent**, and the wishing tree's answer is that it is a `Result` at the grant (`Full`): `PageIndex::pushed`
  (`assert!(idx < MAX_PAGES)`), `SlotIndex::new`, `Nonce` (`expect("storage nonce exhausted")`), the thread number (`sync.rs:122`), and
  F1's second storage. The rest (`from_bits`, `foreign_handle`, `inspected_guard`, the `NonZero` unwraps, `wishing_tree`'s array
  conversion, `not_of_a_struct`) are states that should not exist: F2, F3 and the small table.
- **Unsafe: each cluster is its own case, and the beginning is to turn each `SAFETY` comment into a zero-sized type that an exchange can
  name.**

#### Every `unsafe` in `src`, and the fact its comment states

(Production code, at `8caedf21`: 24 blocks and 4 `Send`/`Sync` impls. "Token" is what already exists in the tree; "missing" is a ZST
or a newtype that would have to be made. The pattern in the last column is the same throughout: the `unsafe` goes **inside one type**
that takes the token as an argument, and every caller is safe code.)

| Site (file:line) | The comment says | Token that exists | Missing | Island |
|---|---|---|---|---|
| `column.rs:340` Drop of a page | a non-null entry is a `Box<M>` leaked when published; drop needs `&mut`, so no reader | `&mut` | "the word is a leaked `Box<M>`": `Entry<M>` | **Entry** |
| `column.rs:404` `get` | as above, and a memo is freed only under exclusive access, which the guard's `'db` excludes | `SlotGuard<'db, Sh>` | `Entry<M>` | Entry |
| `column.rs:523` `publish` | the column owns the allocation from here on | `SlotGuard` | `Entry<M>` | Entry |
| `column.rs:549`, `:574` `replace`, `take` | a non-null entry is a `Box<M>`; the guard says no reader has a reference | `SlotGuardMut<'_>` | `Entry<M>` | Entry |
| `column.rs:559` `get_checked` | "as in `get`" | `SlotGuard<'db, Erased>` | `Entry<M>` | Entry |
| `column.rs:586` `map` | a `Box<M>`, and no other reference is live | `SlotGuardMut` | `Entry<M>` | Entry |
| `delete.rs:139` `Expired::reclaim` | `Retiring` is the allocation of a `Box<T>` handed over by its only owner; `self` is the proof that no alias is alive | `Retiring<T>`, `Expired` | none: the comment is the two tokens | **Retire** |
| `delete.rs:513` `Owned::as_ref` | the owner keeps the allocation alive and exposes shared access only | `Owned<T>` | none | Retire |
| `delete.rs:431,433` `Send`/`Sync` for `Owned<T>` | as `Box<T>` | the type | none | Retire |
| `interned.rs:161` `Sync for Value` | five facts: the shard is immutable; ids are under the lock; revision and durability are atomic; fields are mutated only under the lock on a stale slot; fields are read under the lock or after validation | `Locked`, `Stale`, `Resolved` | the writer's tag (see 2 below) | **Interned fields** |
| `interned.rs:205` `Resolved::fields` | only `resolve` makes a `Resolved`, which validates in the current revision, so not reused while read | `Resolved` | | Interned fields |
| `interned.rs:398` `internal_fields` | an `Inspected` is made with an inspection | `Inspected`, `Quiescent` | | Interned fields |
| `interned.rs:1174`, `:1200` | the lock of the shard is held, since `self` (`Locked`) is it | `Locked<'g,'db,C>` | | Interned fields |
| `interned.rs:1388` `replace_fields` | a stale value has no references, and none can be made under the lock | `Stale` + `&mut Locked` | | Interned fields |
| `interned.rs:2326` | an `Inspected` holds the storage's exclusive guard | `Quiescent` | | Interned fields |
| `interned.rs:487` `get_unchecked` | a `ShardIndex` is made only by `shard`, below the number of shards | `ShardIndex` | the range, by type: an array of a fixed length, indexed by a masked number | none: no `unsafe` |
| `protected.rs:26` `Sync` | a shared reference only while the stamp is current, an exclusive one only by the holder of the stamp's none | the stamp | | **Protected** |
| `protected.rs:74` `read` | the stamp is `current`: a read lock that nothing writes until the revision is over | `CurrentRevision` | | Interned fields |
| `protected.rs:131` `peek` | `Quiescent`: nothing writes any slot | `Quiescent` | | Interned fields |
| `protected.rs:141` `exclusive` | `Exclusive`: the table is borrowed exclusively | `Exclusive` | | Interned fields |
| `protected.rs:164`, `:170` `contents`, `contents_mut` | the stamp is none because of this claim, the only one | the claim guard | | Interned fields |
| `frozen.rs:252` `shrink` | `F::At<'l>` and `F::At<'d>` are one type but for lifetimes, neither can be written through `&`, and `'l: 'd` | `NoInteriorMutability<T>`, `'l: 'd` | none | **Shrink** |
| `scratch.rs:84` `with` | `At<'static>` and `At<'db>` are one type; the value was made in the epoch of the database, which ends when the database is reached by `&mut`, and `'db` excludes that while `f` runs; the cell is empty while `f` runs | `'db` (a borrow) | **the epoch, which is a plain `u64` argument**: `Epoch<'db>`, made only from `&'db Zalsa` | **Scratch** |
| `execute.rs:1436` `clock_gettime` | `time` is a `timespec` that the call writes | none (FFI) | none: an external call | FFI |

**What the table says.** In the rows above, the comment of every site but the memo word (`column.rs`) and the scratch's epoch names a token that exists in the tree (a guard, `Quiescent`, `Exclusive`, `Expired`, `CurrentRevision`): the comment is the token restated, in prose. The missing ZSTs are
three: **`Entry<M>`** (the memo word as a leaked `Box<M>`, which only `publish` and `replace` write), **`Epoch<'db>`** (the scratch's
epoch, a number today), and the **range of a shard index** (by an array type). The islands are seven: **Entry**, **Retire**, **Protected** (tracked structs, 6 sites, already one module), **Interned fields** (8 sites, not yet one),
**Shrink**, **Scratch**, **FFI**, and the work is to make each a module whose public surface takes the token and returns a reference.

1. **`Entry<M>`** (`column.rs`, 7 sites → one type; **2027-01-01: this island is not built. The memo as a cell of a pool has no
   `unsafe` at all, so the seven sites dissolve and none is wrapped; see F4 and the allocator section**):
   `Entry::read(&self, &SlotGuard<'db,_>) -> Option<&'db M>`,
   `publish(&self, Box<M>, &SlotGuard<'db,_>) -> (&'db M, Option<Displaced<M>>)`, `take(&self, &mut SlotGuardMut) -> Option<Box<M>>`,
   `map`, and the `Drop`. `Column`'s code above it holds no `unsafe`. The one fact that is not a token today is that the words of
   a page are all written by these functions, which a private field says.
2. **Interned's fields: read 2026-12-31, and it is not `Protected` as it stands.** `Protected`'s stamp is an `OptionalAtomicRevision`
   (current = read lock, none = write lock, older = free), and a writer takes it by a swap to none: the stamp is the whole lock.
   Interned's stamp is `last_interned_at: AtomicRevision` (`interned.rs:279`), with no none state; a reader holds a value by it being
   `>= current` (`assert_validated`, `:1802`), and **a writer is excluded by the shard's `Mutex`** (`with_shard`, `:487`), which is also
   what guards the key map and the LRU list. So the 8 sites are one protocol, the same three states, but with the third (writer) held by
   a lock that also does two other jobs. The wishing-tree question for interned is therefore not "use `Protected`" but **what the
   writer's tag is**: reuse of a stale slot needs (a) the slot to be claimed (a stamp swap: `Protected`'s `claim`), (b) the key map
   entry removed and the new one added, (c) the LRU links moved. (a) is a tag; (b) and (c) are the map and the list, which are the
   lock's other two jobs. **To discuss, not to design.**
3. **`Retire`** stays: two tokens already name it. It loses its `unsafe` only when the queue is typed (erasure, above).
4. **`Epoch<'db>`** makes `scratch.with` take a token and not a number: `fn with(&self, epoch: Epoch<'db>, ..)`.
5. **Shard range by type:** `shards: [Mutex<..>; SHARDS]`, index `& (SHARDS - 1)`.

**Not known:** whether `Entry<M>` can hold its `unsafe` in fewer than five blocks (`read`, `publish`, `take`, `map`, `Drop`; `get_checked`
is `read` of another guard shape), which would be 5 of the floor's 7, and the gain would be that every caller is checked by the compiler
against the token. That is the honest size of what islands buy: **not fewer `unsafe` keywords at the core, but no `unsafe` above it and
a token for every one that is left.** The count to keep is the number of islands (7 with the interned fields counted separately from `Protected`) and the number of sites outside them (0).


## The allocator: four pillars, each with its own tokens (user, 2026-12-31 and 2027-01-01; rewritten 2027-01-01 at `73e76b91`)

**The decision.** What the floor and the unsafe census have been finding is one thing: **we are writing a safe allocator.** The locks
(`Table.non_full_pages`, the interned shards), the erasure (the table's pages re-typed by `TypeId`, `ErasedQueue`), the `unsafe`
(`Entry`, `Retire`, interned's fields) and the panics (`from_bits`, `foreign_handle`, the pool's `spare_cells` fallback) are each a
place where an allocator's guarantee is kept in a comment or a check and not in a token. `std::alloc::Allocator` is stable here
(compiled on `rustc 1.100.1`, 2026-12-31); its `unsafe fn deallocate(ptr, layout)` is the promise that our tag replaces: **the fork's
`Lane::retire(Stored)` is `deallocate` with the proof as an argument.** Without this bottom nothing above it can be safe, because a
layer can only be as safe as what it allocates from, and each one re-proves what the bottom does not give.

Each operation is an exchange: **what is turned in → what is given**. A triangle is three valid points turned in; a reuse of a slot
is a `Stale` proof and the old key's cell turned in, for a `Tag` and a `Vacancy`.

### What each layer builds for itself, because the bottom does not give it

| Layer | What it builds | What it stands in for |
|---|---|---|
| column (`table/column.rs`) | pages that mirror the table's (`StructColumns::next_local`), `Shape`/`One`/`Many`/`Erased`, `holds_slot_type(TypeId)`, `typed_dir`, `not_of_a_struct` | a name that says which struct a slot is of |
| deferral (`function/delete.rs`) | `ErasedQueue`, `SharedBox` (nonce and revision), `Expired`'s four proofs, `Owned`'s `unsafe impl Send/Sync`, `LEAKED_PUBLICATIONS` | a Dead state and a sweep |
| `SlotGuard`, `SlotGuardMut` | proofs that are "a promise"; `Column::map`'s `as_mut` | liveness and exclusivity issued by the allocator |
| interned, tracked structs | their own stamps, the shard `Mutex`, generation compares | cell states, and the name of record |
| `ownership.rs` | `OwnerIndex(Mutex<..>)`, a publication-token compare in `remove` | an index entry tied to its cell |
| the pool (`wishing_tree.rs`) | racing `OnceLock` growth, `spare_cells`, a `deal` that aborts | hung tags, and a `Full` that is a result |

### The discipline: tags are hung, not grabbed

Two roles, and only one of them allocates memory.
- **The dealer takes hung tags.** It pops the free stack, or advances a counter over a range that is already hung. With none hung it
  returns `Full`. It never builds, never waits, never races another dealer for memory.
- **The keeper hangs them.** It builds buckets, extends the hung range and sweeps the dead. There is one, so no two builders meet. The
  keeper is `&mut Pool`: unique by the borrow rules, and it excludes every reader. Its one exchange is **`tend`**: sweep what is dead,
  then hang tags up to the provision asked for. It runs at the exclusive points (`reset_for_new_revision(&mut self, &mut Table,
  &mut Pools)` already has `&mut` on the ingredient and the pools) and when the storage is opened (a capacity hint).
- **No consumer grows anything.** The directory changes only under `&mut`, so in the shared phase it is plain data and a read of it
  has nothing to wait on. `OnceLock` stays only as a *cell*: a cell has one initializer (the holder of its `Tag`), so its `set` cannot
  wait (my reading of std, not checked in its source). A dealer that runs low adds to a demand tally, which is data the keeper reads
  at the next `tend`; the dealer touches no memory.
- **`Full` is live.** A phase's stock is what was hung. Each class names what its caller holds when none was: a struct slot, an error
  to the query; a memo, a computed value that is in no slot (the fetch needs a state for it: **not designed**); an edge list, one of
  those, by caller. The provision is the forethought: the open's hint, then `tend` sizing each class from its tally. A cold first
  revision is the hard case.

### One machine for every class

The states are on the handles. The memory is shared and does not change type; the handle does.

| State | Handle | Guarantee |
|---|---|---|
| Vacant | none | on the free stack, or in the hung range |
| Granted | `Tag`, then `Grant` | one holder; the slot is hung (its bucket is built) |
| Written | `Held` | one holder; the cell was filled |
| Named | a name, in one owner | readable while the pool is borrowed |
| Dead | `Dead`, which carries the pool | nothing names it; a reader may still hold it |
| Swept | none | Vacant again, under `&mut` |

### Tokens: each an aggregate of guarantees from different needs

- `Tag` = unique index ∧ hung bucket ∧ index below capacity.
- `Word` = hung ∧ written ∧ of this pool. Only a `Held` that was filled makes one. The numbers are private to the module: no `bits`,
  no `from_bits`, not `Copy` (restore keeps words as numbers in saved files, and is where a number has to come back: **not read**).
- `Live<'db>` (for a shared name) = of this pool ∧ generation matches ∧ not swept while borrowed. It is what `SlotGuard` should be,
  issued by the allocator's validation and not by the table.
- `Dead` = the sole right to bury a slot nothing names; its `Drop` buries it (`Slotted` and `RetireOnDrop` do this today).
- `Lease` = a lane's tags. The release at a thread's end is the exchange (`zalsa_local.rs:948` releases the lanes; *the function around
  it, and whether a drop calls it, not read*).
- a retire right for a shared name = the protocol's own proof (`WriteSlot`, `Stale`), which turns a Named cell into Dead.

### Two kinds of names

**Revised 2027-01-01 by "The struct slot as two machines" (below): a shared name names a *record*, and only a record has a generation; a
cell has none.** A cell is named by an affine word; a record is named by an `Id`. Where the text below says that the sweep that makes a
slot Vacant bumps the generation, read: a record's generation is issued by `reuse`, `renew` and `leak`, and a cell's reuse is a sweep
with no generation.

- **Unique names** are affine words in one owner: a memo, an edge list, an extra. Liveness is ownership. A read needs no check; the
  only failure is `Full` at the deal. Displacing one is a swap, which gives a `Dead`.
- **Shared names** are `Id`s: `Copy`, held by users and by memos' edges, so they outlive cells. Liveness is a generation in the name;
  the sweep that makes a slot Vacant again bumps it, and the next `Tag` carries it into the new name. Validating an `Id` is an
  irreducible fact about data, `Gone`, and it yields `Live<'db>`, after which reads are total.

### The exchanges

| Exchange | Takes | Gives |
|---|---|---|
| `tend` | `&mut Pool`, a provision | the dead swept (each class's closure gives back what the cell owned), tags hung |
| `deal` | a dealer, the pool | `Result<Grant, Full>` |
| `write` | `Grant`, a value | `Held`, and the `&T` written |
| `name` | `Held`, and the owner's right to publish | a name in the owner; the displaced name as `Dead` |
| `read` | the owner's entry, the pool borrowed | `Option<&T>`: `None` means the entry names nothing |
| `bury` | `Dead` | the slot waits for the sweep |
| `validate` | an `Id`, the pool borrowed | `Result<Live<'db>, Gone>` |
| `retire` | the protocol's proof, for a shared name | `Dead` |
| `unindex` | an index entry | the retire right of the cell it names |
| `release` | a lane, the pool | its tags back to the stack |
| abandon (`Drop`) | `Grant`, `Held`, `Dead` | cancel, overwrite and vacate, bury |

**Dealers are a trait with two implementations.** `Lane` batches, for the classes that are a closed set per database (they are
concrete fields of `ZalsaLocal`: `Lanes` and `ExtraLanes<Db>`). `Direct` is a ZST that takes per call, for the classes that are one per
query, which `ZalsaLocal` cannot hold typed lanes of without erasure.

### What the types do carry

- **Publication.** A name is stored with Release after its cell was set and loaded with Acquire. That pairing is the proof of
  placement. The API type is `Option<&T>` where `None` is an entry that names nothing (data); a name over a vacant cell cannot occur
  and folds into the same defined answer.
- **Ledger.** Handles are affine, so none is duplicated; each handle's `Drop` is the exchange for abandoning it, so none is lost but by
  `mem::forget`. A test that counts dealt against live, dead and free is the guard for that case alone.

### The four pillars, as this gives them

| Pillar | Spatial semantics (data: where, how big, what alignment) | Operational semantics (states and transitions) | Gives |
|---|---|---|---|
| **Growth** | the class: cell type (size and alignment by type), capacity a bounded `Index` type, buckets geometric (the column's `boxcar` is the existence proof of the shape, read in `buckets.rs`); index to bucket by arithmetic | Unbuilt → Built, only by `tend` under `&mut`; never moved; freed with the pool | hung tags |
| **Allocation** | which slot: an index below capacity, by type | Vacant → Granted → Written → Named, and back | `Tag`, `Grant`, `Held` |
| **Reclamation** | none: it decides *when*, and changes nothing about *where* | Named → Dead → Swept → Vacant; a unique name by swap, a shared name by the protocol's proof | `Dead` |
| **Index** | a key's cell: the key, the name it holds | Empty → Claimed → Full → Dead; insertion a CAS, removal marks Dead, compaction and growth under `&mut` | `Found(name)` or `Vacancy` |

**Concurrent insert-if-absent and the removal of a key are not researched.** (A chained, append-only shape looks right: push a node,
scan for an earlier equal key, the deepest equal key wins; deletion and the rehash are not worked out.)

### What exists, read side by side (2026-12-31)

| Where | Growth | Allocation | Reclamation | Index | Read |
|---|---|---|---|---|---|
| `wishing_tree::Pool` | `fresh(n)` → `Segment`; `ensure` builds a chunk by one store, in a `Directory` of `OnceLock`s (16 inline, then 20 doubling segment tables) | `pop` (a versioned CAS stack) / `Segment` → `Tag`; `Grant` → `Held` → `Shared` | `bury` (dead stack), `sweep(&mut)` | none | fully: lines 120-344, 740-850 and earlier |
| `table/owned.rs` `OwnedPages<T>` | `page_or_insert` into a two-level `Level`/`Leaf`, `OnceCell` slots | `allocate_owned(&mut PageWriter)`: a bump of the page; **never freed** (interned reuses its slot in place) | none | none | the list of fns only |
| `table.rs` `Table` (pages of the memo columns) | `boxcar` push (`PageIndex::pushed`, an assert at the limit) | `PageWriter` from `push_writer`, or from `non_full_pages: Mutex<FxHashMap<..>>`: **a lock** | none | none | earlier reading |
| `table/column.rs` (the memo word) | `boxcar::Vec<Box<ColumnPage<M>>>` per struct ingredient, pages numbered by `StructColumns::next_local` | **the global allocator** (`Box::new` leaked into an `AtomicPtr`) | `Displaced` → `DeletedEntries` → `Expired` | none | in full |
| `interned.rs` | `OwnedPages` (above) | the LRU list under the shard `Mutex`: reuse of a stale slot in place | `is_stale` (revision queue), `is_retained`, pins, generation leak | `KeyMap` (a hash table) under the same `Mutex` | `oldest_stale`, `is_retained`, `assert_validated` |
| `ownership.rs` | `FxHashMap` under `OwnerIndex`'s `Mutex` | memberships inserted by `attach` | `detach` / `remove` (matches a publication token) | root → keys | in full |

### What makes the pool "halfway" (each is in the code, and each is a missing token or a missing exchange)

| Site | What is there | What is missing |
|---|---|---|
| `Directory::ensure`, `Chunk` set (`wishing_tree.rs:145-260`) | growth by racing `OnceLock::set`: a second builder waits | growth is the keeper's alone: the directory is plain data under `&mut` (`tend`) |
| `:267,316,331,340,350` | a lookup of a chunk that is not there "is answered with the pool's spare cells, so that nothing here can panic" | a state said "not reachable" is given a value: a hung tag is the proof that its bucket is built |
| `take_back(index: u32)`, `bury(index: u32)` | `Keeps::kept()` gives a typed `Word`, which `take_from`/`bury_from` turn into a number; a tag is made from it after `Index::new` and `chunk(at).is_some()` checks | two pools of one brand type could be shown each other's word, and the chunk check is what catches it (*not checked whether that can happen*); `Reading<'z, Db>` is the per-storage proof, and `reading.rs:9-10` says the one-type brand `Edges` is to be replaced |
| `Word::bits()`, `Word::from_bits()` (`pub const`), `Word: Copy` | a number can be made into a word by anyone, and a word duplicated | private numbers, not `Copy`; restore is where a number has to come back |
| `Once<T>`'s word | `get_at`, `value_of_dead`, `peek_dead` answer `Option` for a cell that a word names only after `place` | the publication semantic: a placed word reads, `None` is an entry naming nothing |
| `Grant` (`:851-854`) | "a grant that is dropped ... loses the slot" | `Drop` is the exchange: cancel |
| `Lane::deal` (`:800-808`) | aborts on `Full` | a result at every caller, each class naming its answer |
| `Lane::new` (`:766`) | allocates a `Vec` of 32 tags | a lane per (class, thread) is a lease; what holds it is the open question of the dealers |
| `refill` (`:823`) | pops one tag per CAS; the module doc says a batch is taken "with one atomic operation" | the doc or the code |
| `Directory`'s `try_into().unwrap_or_else(unreachable!)` (`:253`) | a `Vec` made into `[_; CH]` | `std::array::from_fn` |
| `const SLOTS` | capacity is a type parameter, at most 2^31, and `Full` is the grant's answer | growth past it is not a state; *not read for a memo or an interned value* |
| `Quiescent<'o>` (`:735`), `Shared`, `InFlight`, `recycle` | a struct of the module, and items that are `#[cfg(test)]` in `src`: production reclamation is `bury` and `sweep` only | `table::Quiescent` and `table::Exclusive` are traits for the same fact: one proof, not three types |
| `sweep` / `Cell::clear(&mut self)` | empties a cell with no context | a cell's give-back runs in the sweep: a memo gives back its edge and extra slots (`Memo::give_back`, `Retire::retire(self, &mut Pools)`, run by `DeletedEntries::clear(&mut, pools)` today); a sweep that hands each dead value to its class's function (`sweep_with`) loses none |
| reclamation policy | the pool takes `bury` and `sweep` calls | *when* is the caller's (interned's LRU, the revision queue, `Expired`), with no type that says "stale" |
| index | absent | the fourth pillar |

### The memo path, as the reading established it (facts, not design)

| What | Where it is in the code |
|---|---|
| **The memo.** `Memo<C>` is `MemoHeader<Db>` (not generic over the query: `verified_at`, and `QueryRevisions` with `changed_at`, `durability`, `origin_and_extra`, flags) and `value: Option<C::Output>` and, with persistence, `spilled: Option<Box<Spilled<C>>>`. `MemoRef` is `&MemoHeader` and `has_value`: not erased (the doc of `Memo` about a base-address pointer is stale) | `function/memo.rs:234-249`, `:283-287`, `:507-514` |
| **What a memo holds in pools.** Its revisions hold words into `Pools<Db>`: edge lists (`Lists`: packed, wide, and two long pools, brand `Edges`), extras, assigned extras. `Retire::retire(self: Box<Self>, &mut Pools)` gives them back | `reading.rs`, `function/memo.rs:736` |
| **The column.** `Dir<M>` is a `boxcar::Vec<Box<ColumnPage<M>>>` per struct ingredient; a page has `entries: [AtomicPtr<M>; PAGE_LEN]`, `claims`, `visits`; the claim word is written under the shard lock | `table/column.rs:285-412` |
| **Publish is four things in a sequence, and the two forms differ.** With persistence (`publish_typed`): owner `attach`, the swap, `SharedBox::displaced`, `touched`, `RetireOnDrop`, `supersede` of the old, then the layers decision (`Replaced::Retired` or `ToLayers`). Without (`insert_memo_into_table_for`): the swap first, and `attach` after | `function/memo.rs:328-368`, `:27-61` |
| **The rights.** `Claim`, `Unlost` → `MayPublish` (made in `claim.rs` only, spent in the making), `MayPut`, `Carried`, `Valued<C>` (a memo a run made: always has a value) | `function/claim.rs` |
| **The exclusive point.** `reset_for_new_revision(&mut self, &mut Table, &mut Pools)` evicts the LRU victims through `Column::map` and then `deleted_entries.clear(pools)`. The other mutators are `&self` methods given an `OwnMemo`: `drop_value_in_memory`, `retire_owned_value`, `commit_spill`, `invalidate_memo`, which reach the memo by `Column::map`. `ExclusiveMemos::mutation` destructures `Zalsa` into separate fields and takes `ingredients_vec` shared | `function.rs:1705-1742`, `:1320-1430`; `zalsa/exclusive.rs:696-896`, `:1053-1080` |
| **Eviction eligibility** is `can_evict_value`: the origin is `Derived`. Its doc records why: evicting a provisional memo makes its reader unwind | `function/memo.rs:632-641` |
| **The value's states.** In memory; or `Spilled { from_state, saved_as_current, at: Held(bytes) \| Stored(key), restored: OnceLock }`. Every move is under `&mut Memo` except the lazy decode (`decoded`: `get_or_init(restore)`), and a failed read calls `error.throw()`; `prepare_spill` returns a `Result` | `function/memo.rs:248-275`, `:939-1220` |
| **Layers: two paths.** The recording `Log` (`Mutex`es) keeps a displaced memo as it was, in the same storage, and `Logged::reclaim(OwnReclamation)` frees it. `MemoSlots` swaps memos through `DetachedMemo<C>` (`detach` copies the edges and the extras out and gives the slots back; `attach` deals new ones), because a layer can outlive its storage | `function/delete.rs:38-102`, `function/layer_slots.rs`, `function/memo.rs:744-798` |
| **Ownership.** `OwnerIndex(Mutex<IndexState>)`; per memo `MemoOwnership { membership: Mutex<Option<..>>, superseded: AtomicBool }`; `attach`, `supersede`, `detach`; `remove` removes an entry only if its publication token matches. `retire_owned_values` (`&mut db`, `Outside`) is what drives the eviction of owned payloads | `ownership.rs` |
| **Deferral.** `DeletedEntries<T>` (`ErasedQueue` of `AtomicPtr<()>`, `Log`, `Holds<T>`); `SharedBox<T>` with `publication: Option<(Nonce, Revision)>`; `Expired` has four proofs: `of(&mut queue)`, `of_own_log(OwnReclamation)`, `by_revision` (a compare), `by_never_published` | `function/delete.rs` |
| **Exclusive tokens that exist.** `ExclusiveMemos` (`&mut Zalsa`), `MemoInspection` (`Quiescent`), `MemoReclamation`, `OwnReclamation`, `MemoMutation`, `OwnMemo` | `zalsa/exclusive.rs` |

### The struct slot's allocator, as read (2027-01-01; the second reading, after the memo path)

**Read:** `table/owned.rs` (all), `table.rs` (all), `id.rs` (all), `interned.rs` 98-1437 and 1771-1925 (the type, the intern paths, the key map, the
shard lock, the LRU scan, retention, the revision queue), `interned/slot.rs`, `interned/lru.rs`, `tracked_struct.rs` 196-280, 537-700, 778-1227
(the ingredient, the slot, make, allocate, update, deferral, delete), `tracked_struct/slot.rs` and `protected.rs` (all), `existence.rs`,
`ingredient_cache.rs` 1-115, `input.rs` 170-240, `zalsa_local.rs` 133-190 (`allocate`), `zalsa.rs` 335-360 (`CurrentRevision`).
**Not read:** the `Ingredient` impls of the three kinds (interned 1437-1770; tracked 1419-1860) and their save and restore; `IdentityMap` and
`TrackedStructEntry` (tracked_struct 400-536: the tracked struct's index); `Configuration::update_fields` (macro-generated); where a `Local`
gives its pages back on drop; input's mutators after `set_field`'s head; who calls `Table::ingredient_index(id)` with nothing but an id.

#### What is there, by kind

| | Input | Tracked struct | Interned |
|---|---|---|---|
| **Growth** | the same for all three: a page header is pushed on `Table.pages` (`boxcar`) by **whichever thread needs a page** (`fetch_or_push_owned_writer`, cold); the body is made by `OwnedPages::page_or_insert` in a three-level tree of `OnceLock`s (1024 flat cells, then levels of 512) that **writers of different pages race to fill** | | |
| **Allocation** | a thread's `PageWriter` per ingredient (`Local::most_recent_pages`); a bump of `header.allocated` (Release) after the slot is set; a full page is replaced by a new one; an unfilled page goes back to `non_full_pages: Mutex<FxHashMap>` | first `pop_free` of `free_list: SegQueue<RetiredSlot>` (lock-free), else as input | as input, but once the revision queue is primed, under the shard `Mutex`, the oldest stale slot is **rewritten in place** first |
| **Reclamation** | none: a slot is never freed (input ids have generation 0, `input.rs:468`) | `WriteSlot::retire`: clear the memos, push the id on the free list; `FreeSlot::reuse` makes the next generation; a struct that was read in this revision is not deleted: `deferred_deletions: Mutex<Vec>` holds it for a later one | stale = not interned in the last R revisions (`RevisionQueue`, a `Mutex` to record); `clear_memos`, `replace_fields`, `set_id`; a slot at generation `u32::MAX` or a pin count of `u8::MAX` is leaked |
| **Index** | none: the id is the name | the creating query's identity map (not read) | `KeyMap` (`hashbrown::HashTable<KeyEntry{hash, slot: Id}>`) per shard, under the shard lock; an LRU list whose links are ids in the values |
| **Who may read** | `&self` reads; a write is `set_field(&mut self, ..)`: the borrow excludes readers | the **revision stamp** (`Protected.stamp`, an atomic `Option<Revision>`): a reader CASes it to the current revision (`ReadSlot`), a writer CASes it to none (`Claim`) and is refused if it is the current revision | `last_interned_at >= current revision`, or a durability that is never reused, or a pin (`is_retained`); made under the shard lock (`ValidatedSlot`) or by the intern itself |
| **Generation** | none | `Value.generation: AtomicU32` (and in the id) | in `LruEntry.id: AtomicId` |
| **`unsafe` here** | none | `protected.rs`: 1 `impl Sync` + 5 derefs of `UnsafeCell` | `interned.rs`: 1 `impl Sync`, derefs at 205, 398, 1174, 1200, a `mem::replace` at 1388, `get_unchecked` at 487 |

#### What the reading changes in the allocator specification

1. **The slot allocator already has the shape, and the differences are the two that the specification names.** A `PageWriter` is a lane that
   holds a hung range (a segment of 128); `pop_free` on the tracked free list is a dealer taking a hung tag; retire is bury. What the
   code does that the specification does not: **consumers grow** (the header push, and `page_or_insert`'s racing `OnceLock`s on the levels and
   leaves, which are shared by 512 pages), and **an unfilled page is returned through a `Mutex`**. Under the specification the keeper
   hangs pages ahead (`tend`), and a writer whose page is full takes the next hung page or gets `Full`: today a full table is
   `PageIndex::pushed`'s `assert!` (`table.rs:126`), a panic at about 2^32 slots, which is `Full` as a crash.
2. **There are two ways to know that no one holds a cell, and the specification names one.** "Swept under `&mut Pool`" is the global one. The
   tracked struct and the interned value **reuse slots during a revision, with no exclusive point**, on the slot's own stamp: a reader
   registers by stamping the current revision (tracked: a CAS; interned: a store under the lock), and a writer is refused if the stamp is the
   current revision, so a slot that is not stamped now has no reader, and none can come that is not stamped first. Derived correction: **Dead →
   Vacant (or the in-place rewrite) needs a `Quiet` proof, and a `Quiet` has two issuers**: `&mut Pool` (the sweep) and the slot's own claim of
   a stamp that is older than the current revision. The reader's side is `CurrentRevision` with the borrow of the storage: the revision cannot
   end while `'db` is held, because ending one takes the storage exclusively. (So the keeper's `tend` does not have to be the only reclaimer:
   the free list is a dealer's stock, filled by the claim.)
3. **`Live<'db>` exists twice, and it is a trait.** `ReadSlot` (tracked: a generation check, the stamp, and the generation check again, giving
   `Result<_, Gone>` by way of `Option` in `ReadSlot::new` and `Gone` in `Protected::read`) and `Resolved` with `ValidatedSlot` (interned:
   `retain` gives `Option`). `Gone` already has the four answers the specification gives `validate` (`Deleted`, `Replaced`, `Unretained`,
   `Absent`). What is missing is one trait, `retain(Id, CurrentRevision) -> Result<Live<'db>, Gone>`, and that `Live` cannot be made from a bare
   `&Value`: `Resolved::retained(&'db Value)` takes no proof, and `resolve` checks the generation only in `debug_assert_eq!` (`interned.rs:994`)
   and `assert_validated` panics (`:1829`). The proof that does hold today is the **`'db` lifetime of the user's handle** (`Foo<'db>`), which
   is a sidecar proof that the struct was retained in a revision that has not ended; the internal tag `Id<One<Value<C>>>` carries none.
4. **Where a cell is rewritten in place is the whole reason for the `UnsafeCell`.** Two sites: the tracked `update` (`C::update_fields(.., data.fields: &mut ..)`
   under a `Claim`) and the interned reuse (`replace_fields`). Safe std has no cell that is read shared for a span and then mutated without a
   lock, except through `&mut` of its owner, which a query does not have. **Derived direction: a rewrite is a publication.** Grant a new cell
   for the fields, write it, name it by an atomic word in the slot, and the old cell is Dead and is swept at the next exclusive point (readers
   of the old one are gone: the revision that could read it has ended, and none that reads in this one can be present at the claim). What
   stays in the slot is what is already atomic (generation, stamp, durability, per-field revisions, flags) plus one word. Gone: `Protected`'s
   `UnsafeCell`, its `unsafe impl Sync`, `Claim::contents_mut`, and interned's `fields` cell. **Not verified, and the edit is not safe to
   claim until it is:** `update_fields` is macro-generated and takes the old fields by `&mut` and the new by value; the published form
   needs it to take the old by `&` and say keep or install. What it costs (a cell per changed update, one more load per field read) is parked.
5. **The table's header is there because an `Id` carries nothing.** `Table.pages[n]` holds `ingredient`, `allocated`, `meta` (a `TypeId`),
   `columns`, `local`, because an `Id` names a page by number and nothing in it says whose. `foreign_handle` (`table.rs:440`),
   `initialized_*`, `owned_guard_if_of`, `OtherType` are the checks that this costs. An id that names a word of its own ingredient's pool
   needs none of them for its own ingredient. `owned.rs`'s header says the header exists so that "what has only an id (the memos of a slot, a
   save) still finds the owner": **which callers have only an id is not read**, and it decides whether the header goes or becomes the pool's
   directory of classes.
6. **The stamp is two states in one encoding.** `None` is both "deleted" and "write-locked" (`protected.rs:5`), which is why `claim_deleted`
   needs a `ReuseRight` to tell them apart and then checks anyway. They are states of the machine (Dead; Granted or Written) and get
   two encodings.

7. **`UnsafeCell` is an antipattern and goes (user, 2027-01-01).** There are exactly two in the crate (`grep UnsafeCell src`): interned's
   `Value.fields` (`interned.rs:251`) and `Protected.contents` (`protected.rs:21`), with the 13 `unsafe` sites of the census below between
   them, and each exists for the in-place rewrite of item 4. So **the rewrite is a publication is not one option among several: it is what
   removes the last `UnsafeCell`**, and a design that keeps a cell that is written while shared fails this criterion. What remains is
   atomics of `Copy` data and `OnceLock`-style cells that are set once.
8. **The test of the foundation (user, 2027-01-01: the ice).** A state machine that was designed correctly should lock onto the allocator
   with no adaptation; where one has to be bent, the machine or the foundation is wrong, and that is a finding and not a cost. Against
   this reading: the memo's machine (Made, Published, Dead, Free) and the tracked slot's (Idle, Read, Write, Deleted, with a generation
   issued at reuse) map onto Vacant, Granted, Written, Named, Dead one for one, with the stamp as the per-slot `Quiet` issuer. **These lock
   in.** The ones that do not: the interned slot's reuse in place (a slot is Named and Vacant at once, under a lock: it needs the
   Dead state it skips), the stamp's `None` (Dead and Granted in one encoding), and the table header (a second record of what the pool
   knows). Those are the defects this layer has, and each is a missing state or a missing exchange, not a shape to keep.

#### The proof ledger: types that name something and do not carry the proof (the red flags)

| Type | What it names | What it carries | What it does not, and where that shows |
|---|---|---|---|
| `Id` (erased) | an index and a generation | nothing | made from any number: `from_bits` (pub; `expect` on a zero index, `id.rs:97`) and **`Deserialize` calls it (`:326`), so a saved file with a zero index panics**; `from_index`, `with_generation`, `next_generation`, `as_bits` are pub |
| `Id<One<T>>` (the tag) | a slot that was once a `T` | the slot's type, by `of_owned(&OwnedPage<T>)` at allocation | generation currency, storage, liveness. It is made by `of_kind`, `of_guard`, `of_restored`, `in_generation_of` from any `Id`. Read by `pages.at`, whose miss is `tag_names_no_slot`'s `unreachable!` (`owned.rs:47`); `resolve` checks the generation in debug only |
| `PageIndex(usize)`, `SlotIndex(usize)` | a position | a bound, by the constructor that was used (`pushed` asserts, `existing` debug-asserts, `masked` masks, `restored` checks) | `split_id` makes both from any `Id`, including one no page has |
| `PageWriter { page }` | the right to write a page | uniqueness (not `Clone`) | which table: the doc says "for that table". `allocate_owned(&Table, &OwnedPages<T>, &mut PageWriter)` takes three values that nothing ties together; `Err(value)` if the header is missing |
| `OwnedMeta { slot_type_id: TypeId, .. }` | a page's slot type | a runtime `TypeId` | erasure as data: every `owned_guard_if_of`, `OtherType`, `foreign_handle` compares it |
| `SlotPos`, `SlotGuard`, `SlotGuardMut` | a slot by numbers, for its memos | numbers, and a promise (`SlotGuardMut` says "the holder holds the claim") | `SlotGuard::new(pos)` is `pub(crate)` from any `pos`; `inspected_guard` ends in `unreachable!` (`table.rs:350`) |
| `Link::To(Id)`, `KeyEntry.slot: Id` | a member of a shard | an index, **with an old generation by design** (`lru.rs:17`) | found by `pages.get(id)?`; a miss is taken as "not a member" without saying so; `forget` asserts it is there (`interned.rs:1371`) |
| `Resolved<'db, C>` | a retained interned value | the lifetime | `Resolved::retained(&Value)` asks for no proof; `resolve` panics on an unretained slot |
| `Value.shard: u16` | the shard that holds the value | a raw number | indexes `ingredient.shards[value.shard as usize]` (`slot.rs:66`); `ShardIndex` is the checked type, not what the value stores |
| `RetiredSlot { id }`, `FreeSlot` | a deleted slot, and the right to reuse it | `FreeSlot` holds a `Bound` (real) and `ReuseRight` (a ZST from the pop) | `reuse` still checks `matches` and `updated_at`, and `allocate` ends in `expect("a deleted slot of the free list is free to be reused")` (`tracked_struct.rs:931`): the pop does not carry "it is Dead at this generation" |
| `Protected.stamp`, `Claim` | a slot's reader or writer | the CAS | two states in one encoding (6 above); `Claim::publish` and `give_up` end in `expect("the claim holds the slot's lock")`: the claim holds the value, so it is a `store` |
| `deferred_deletions: Vec<(Id, Revision)>`, `KeptFields.generation`, `restored_pins: Vec<Id>`, `restored: FxHashMap<Identity, Id>` | ids held across time | nothing | shared names kept in a lock; each use re-validates by comparing a generation |

**What does carry its proof, and is the pattern to extend:** `Bound` (this ingredient is in this storage), `CurrentRevision` (private field; only
the storage makes one), `Member<'g,'db>` and `Stale<'g,'db>` (branded by the lifetime of one shard lock, so one lock's member cannot be used with
another's), `ReuseRight`, `Existence` and `Gone` (answers as data), `Reading<'z, Db>`, `SlotExclusion`.

#### Census of this layer, at this commit

- `unsafe`: `protected.rs` 6 (26, 74, 131, 141, 164, 170); `interned.rs` 8 (161, 205, 398, 487, 1174, 1200, 1388, and 2326 in its persistence
  module, which the first count missed). 13 of the 14 are sites of the two `UnsafeCell`s; the fourteenth is `get_unchecked` (`:487`). None in
  `owned.rs`, `table.rs`, `id.rs`, `slot.rs`, `lru.rs`, `tracked_struct.rs` or `input.rs`.
- Locks: `table.rs:66` `non_full_pages`; `interned.rs:119` the shard, `:133` `restored_pins`, `:1840` the revision queue; `tracked_struct.rs:221`
  `deferred_deletions`, `:240` `restored`, `:255` `kept`. A `SegQueue` (`:217`, lock-free, with its own allocation inside crossbeam). Racing
  `OnceLock`s: `owned.rs` levels, leaves, pages.
- Panics and asserts outside tests: `table.rs:126, 175, 350, 460`; `owned.rs:47`; `id.rs:97`; `protected.rs:178, 186`; `interned.rs:1329, 1371, 1400, 1829`;
  `tracked_struct.rs:931, 1060, 1312, 1381, 1893` (and `:514, :528, :531`, seen in a grep, the code around them not read).

#### What the last reads settled (2027-01-01)

- **`update_fields` (read, `setup_tracked_struct.rs:180`, `tracked_struct.rs:118`).** It is a compare and a replace, field by field:
  `update_field(&mut old, new, eq)` keeps `old` if `eq(&old, &new)` and otherwise stores `new`, and stamps the field's revision. The
  comparison needs only `&old` and `&new`, so **the publication of item 4 is possible**: compare by reference, and if nothing changed drop
  `new`; if anything changed, publish `new` as the whole cell. One real difference, to decide and not to hide: a field that is `eq` but
  not identical (a user `eq` weaker than the value, say case-insensitive) today keeps the *old* value; a whole-tuple publication takes the
  *new*. Exactness needs a cell per field (N words in the slot, one atomic each, and the tuple becomes a tuple of cells), which is the
  same machine N times. The macro's `update_fields` becomes a `changed(&old, &new) -> what changed` that does not store.
- **The tracked struct's index is not shared (read, `tracked_struct.rs:336-533`).** `IdentityMap` is a plain `FxHashMap` owned by the running
  query (`with_tracked_struct_ids`), seeded from the `(Identity, Id)` pairs of the query's previous memo and drained into active and stale at
  the end of the run. No lock, no concurrency. So **the index pillar is interned's alone**, and a tracked struct's name is *held by its
  creating query's memo*: the stale list of `drain` is the proof that authorizes `delete_entity` (`delete_stale_struct`), the retire right for
  a shared name that the specification asked for. What is unrepresented: `reserve` and `insert` end in `expect(".. outside of a tracked
  function")` (`:514, :531`), so `Local` without an active query is a representable state that `make_struct` cannot take; it wants the
  `Query` session type that the rest of the crate already uses.
- **Who has only an id (read, 17 callers by grep):** `zalsa.rs` 422, 801, 854, 984, 1035, 1442, 1688; `tracked_struct.rs` 302, 1527, 1816;
  `function/accumulator_graph.rs` 170, `keep.rs` 252, `outputs.rs` 54, `execute.rs` 335; `zalsa/exclusive.rs` 563, 590, 1157, 1482. They are of two
  kinds: *whose is this id* (`initialized_ingredient_index(id) != Some(self.ingredient_index)`, "is it mine"), and *find the owner's columns*
  for a function keyed by a struct's id (`DatabaseKeyIndex` is the function's index and the struct's `Id`, and nothing in it names the
  struct's ingredient). **So the table header is the directory of owners, and stays until the key names its owner**; it does not go
  because the pool is typed. What can go is its other fields (`allocated` becomes the pool's hung count, `meta`'s `TypeId` comes out
  when the owner's pool type carries the slot type).
- **Restore (read for interned, `interned.rs:2191-2465`; tracked's and input's not read).** Slots come back **in order, at their saved
  index, under `&mut Table`** (`allocate_restored_owned`), and a slot that lands elsewhere is `OutOfOrder`; a deleted tracked slot is
  pushed on the free list with its saved generation. In the specification's terms that is a **deal of a named index under `&mut`**, which
  the counter allows only for the next hung index: the pool needs `deal_at(&mut Pool, Index) -> Result<Grant, OutOfOrder>` beside
  `deal`, and the error is the state-file's (it is a `Result` already: `restored_id` refuses a zero index where `Id`'s own `Deserialize`
  panics). Interned's key map and LRU are rebuilt by inserting each value (`locked.insert`), so recency order is slot order, not saved
  order. Restore holds a third construction of the `UnsafeCell` (`:2431`) and a deref (`:2326`).

#### Decisions taken and questions restated (user, 2027-01-01)

**Breaking changes are on the table**, so nothing is kept because it is the current shape. Consequences already visible: `DatabaseKeyIndex`
changes to name its owner (below), and `Id`'s doors from numbers (`from_bits`, `from_index`, `with_generation`, `next_generation`,
`of_kind`, `of_guard`) are closed or become exchanges instead of being preserved for callers.

**`DatabaseKeyIndex` (read: `key.rs:16`; 44 files, 434 mentions).** It is `{ key_index: Id, ingredient_index }`. For a struct's own key
the pair names its owner. For a *function* key the ingredient is the function and the `Id` is the argument's, so the argument's owner is in
neither: that is why 17 callers ask the table's header who owns an id. **Decided (user, 2027-01-01): the key is typed by its owner, by
generics and monomorphization, and there is no `AnyKind`: no erasure of any kind.** A tag on the key at run time (a third field, or the
owner inside the `Id`) is the wrong tool where the type should say it, and so is an index that "says nothing of the kind of its
ingredient" (`zalsa.rs:115`), which is what `AnyKind` is and what both `DatabaseKeyIndex<K = AnyKind>` and `IngredientIndex<K = AnyKind>`
default to: **every unparameterized mention of either type (353 of `IngredientIndex`, 434 of `DatabaseKeyIndex`) is the forgotten form and is
to be typed.** The kinds that exist are two (`AnyKind`, `Function`), and `Function` is a marker, not the function's own type.

**What the typed form already is (read: `storage_layout.rs:123-225`, `ingredient_at.rs:1-60`).** The database's ingredients are a closed set:
`IngredientSet::Slot` is a generated sum, "one variant for each ingredient of the set", `Copy`, composed by the jar list; `admit(local:
u32) -> Option<Slot>` is the one door from a number; `dispatch(slot, visitor)` hands the ingredient to the visitor **as its own type**,
monomorphized (`Dispatch::ingredient<I: Ingredient<Db>>`); and `ingredient_at.rs` is every `Ingredient` method as an exhaustive `match` on
the slot (generated by `tools/gen_at.py`). There is no `dyn Ingredient`. So the typed index is the `Slot`, and the number
(`IngredientIndex`) is what exists only outside the database: in a saved state, in a deserialized key. **Direction: a key holds a `Slot`
(or a function's own type where the argument fixes it), and a number becomes a `Slot` only through `admit`, which is a `Result` where a
number comes from outside.** That answers who owns an id without the header: the key's slot is the owner.

**Holding keys of several kinds (user, 2027-01-01): a newtype per key, and a trait that homogenizes them.** Yes, and the crate already does
it twice. *In generic code* the trait is the uniform interface and dispatch is monomorphized (`Dispatch::ingredient<I: Ingredient<Db>>`);
a trait object would be erasure and is not used. *To store* keys of several kinds a trait alone is not enough, because a container needs
one element type, so there are two storable forms, and which one depends on whether order matters: (1) **a container in the shape of the
set**, a tuple of per-kind lists, which is how `Kept`, `Accumulated`, `Slots` and `Unfinished` are already held (`storage_layout.rs:132-146`:
"that of each ingredient, in the shape of the set"); it gives up the order across kinds; (2) **a sum whose variants are the keys'
newtypes**, composed like `Slot` is: `Pair<A, B>` gives `Either<A::Slot, B::Slot>` (`storage_layout.rs:307-352`, leaves `()`), and the
keyed version is `Either<A::Key, B::Key>` with the ingredient's own key newtype at the leaf (`Ingredient` already has `type Key`, as
`Id<Self::Key>` in `maybe_changed_after` shows). Edges are ordered by the order of the reads (an edge list is verified in order and stops
at the first change), so an edge is the sum form (2); a set of created ids or a layer's kept fields is the shape form (1). The sum gives
each variant its own typed `Id<One<T>>`, so the id carries its owner's proof and no lookup recovers it. **Not verified:** the layout of
a nested `Either` of payloads (its tags may add up with depth, against `QueryEdge`'s 12 bytes, `zalsa_local.rs:3205`), which may need the
sum to be generated flat; cost is parked, shape is not. **Not read, so not claimed:** how the cycle graph and the accumulator graph hold
keys of several kinds; what `as_id` of a supertype (an enum of structs;
`FromTagIn` at `id.rs:373` finds "which variant the slot is of" through the header today) does. A supertype is the one argument with no
static owner, and its variant has to be part of its key by its type.

**How a struct's fields are published when they change: what the reading shows (decided: (A) below).** A read of a tracked field reports `revisions[i]` (that
field's stamp) as its dependency and hands back the whole tuple (`read_tracked_field`, `tracked_struct.rs:1230`); a read of an identity
(untracked) field reports nothing at all, on the ground that a change to those is a new generation (`:1294`). So the invariant everything
rests on is **I: a field's content changes only when its stamp changes** (and an identity field's, only when the generation does). Today
I holds because `update_field` keeps the old value when `eq` says equal. Example: `label: Ident { text, span }` with `eq` on `text`
only. Revision 2 recreates the struct with the same text and a new span, and another field changed. Today the label keeps the old span and
its stamp, so a memo that read it and a query that reads it now agree. Under a whole-tuple publication the label takes the new span and
keeps its stamp: the memo holds the old span, the fresh reader gets the new one, both valid. For an identity field it is worse: no stamp,
no dependency, no generation change, and nothing can notice.
- **(A) A cell per tracked field**, each named by a word beside its stamp, and the identity fields in one cell published once per
  generation. Keeps I exactly. A struct of N tracked fields is N+1 cells; an update publishes only the fields that changed (cheaper than
  a tuple on update, dearer on creation). The pools are per field type, a closed set the macro already knows (the `Fields` tuple).
- **(B) One cell for the tuple.** Breaks I as above, and still needs the identity fields split out, so it is two cells and a weaker
  guarantee, not one cell.
- **(C) Keep the cell and guard it with a lock.** Not an option: it is the pattern being removed.
**Decided (user, 2027-01-01): (A).** It was never a choice of semantics: a value that has not changed keeps its stamp, and (B) would be a
bug. A field is a stamp and the content the stamp stands for, as one unit; that is what the code already has in
`revisions: [AtomicRevision; N]`, with the content beside it and not in another structure. Cost is parked; what (A) changes in the
macro is `update_fields` into a per-field `changed(&old, &new)`, and `Fields` from a tuple into a tuple of cells.

#### Dropping the header (user, 2027-01-01: "a real win"), what it takes

What the header holds, field by field (`table.rs:77`), and where each goes:

| Header field | Why it is there | Where it goes |
|---|---|---|
| `allocated: AtomicU32` | readers count the initialized slots of a page | the pool's own written count (Publication: Release store after the cell is set) |
| `meta` (`TypeId`, `type_name`, `id_struct_type_id`) | a page's slot type, found from a number: erasure as data | nothing: the owner's pool has the slot type as a type parameter; `owned_guard_if_of`, `OtherType`, `foreign_handle`'s type branch go |
| `columns`, `local` | the memo columns mirror the table's pages (`StructColumns::next_local`): the wall | nothing: the memo word is in the slot (step 5) |
| `ingredient` | who owns a bare `Id` | **the one thing left**: goes when a key names its owner (`DatabaseKeyIndex` above) |
| `Table.non_full_pages: Mutex` | unfilled pages go back to a list | the pool's free segments, taken by dealers (no lock) |
| `PageIndex::pushed`'s `assert!` | a full table is a crash | `Full`, a result |

What goes with it: a `Mutex`, five panics (`table.rs:126, 175, 350, 460`, `owned.rs:47`), the `TypeId` comparison, the mirror, and the
global page numbering. The last is the consequence to check: with the owner in the key, an `Id`'s index can be **dense within its
ingredient** (its own pool's index, with geometric buckets), where today it is a table-wide page number, which is what lets the header
answer "whose". That also makes restore's in-order re-deal the trivial case (`deal_at` of the next index).
**What must be read before this is claimed:** whether any map is keyed by an `Id` alone across ingredients. By grep most are one
ingredient's (`created`, `inputs`, `keyed.rs`'s maps, `kept`), but `ownership.rs:145` `roots: FxHashMap<Id, Root>`, `variants::said_id`,
`dirty.mark(id.as_bits())` and the 64 other `as_bits()` uses are not read for this.

#### What this leaves open

Interned's key map with concurrent insert-if-absent and removal (the index pillar, now the only one); the tracked struct's and input's
save and restore; the `Ingredient` impls of the three kinds (the rest of tracked 1419-1660, 1860+); the whole-tuple against per-field
publication (decided: (A)); what `Id`'s 32-bit generation does across restore (`in_generation_of`). **Not
decided:** the header as the directory of owners, with its other fields going, until `DatabaseKeyIndex` names its owner.

### The struct slot as two machines, and what names what (design, 2027-01-01; from the reading above, not yet compiled or measured)

**The cut that makes the rest cohere: shared names name records, and unique names name cells.** The two kinds of names of the allocator
section are not only two kinds of handle; they name two different kinds of thing, and each has its own machine.

- A **cell** (`Once`-discipline: written once, then only read) holds content that is *replaced* by publishing another cell: a field, the
  identity part, a memo, an edge list, an index entry. It is named by a **word**, which is affine: one owner, liveness is ownership, the
  only failure is `Full` at the deal. It has no generation. It is reused only after the sweep, under `&mut Pool`, because a `&'db T`
  into it may exist until the revision ends, and the revision ends only at the exclusive point.
- A **record** is permanent and holds only atomics and words: the generation, the state word, the per-field stamps, the durability, the
  flags, and the words of its cells. It is named by an **`Id`**, which is `Copy`, held by users and by memos, and outlives any
  incarnation, so it carries a generation. A record is never overwritten in a way a reference can see (an atomic stored to is not
  an aliasing violation), so its reuse needs no sweep: it needs the record's own proof that no one is registered as reading it.

That is why the code has **two routes to "no one holds it"** (tracked and interned reuse slots during a revision on their stamp; the memo
and the column are freed at `reset_for_new_revision` under `&mut`): they are the two machines. It is also why there is no `UnsafeCell`:
everything that is rewritten in place is a record (atomics), and everything that holds content is a cell (immutable once written).

#### The record machine (tracked structs, interned values, inputs)

States, held in one typed state word (atomic, `Copy` data; each state is a newtype, unified by a trait; the two encodings that
`Protected.stamp`'s `None` merged are apart):

| State | Meaning | Today's code |
|---|---|---|
| `Free(g)` | on the free stack, or in the hung range: no incarnation | `RetiredSlot` in `free_list`; a page slot not yet allocated |
| `Held(g)` | one holder, writing; no reader can register | `stamp == None` with a `Claim` |
| `Idle(g, r)` | named, last read in a revision `r` before the current one | `stamp == Some(older)`; interned: `last_interned_at < current` |
| `Read(g)` | retained for the current revision: the revision cannot end while a `'db` is held | `stamp == Some(current)`; interned: `is_retained` |
| `Deleted(g)` | incarnation over, memos and cells buried, waiting for reuse | `stamp == None`, in the free list |
| `Leaked` | the generation is exhausted: no further transitions | `next_generation() == None`; interned's saturated pin count (`u8::MAX`) is the same fact by another route: never reused, and the record stays `Idle` or `Read` |

Tokens, each an aggregate of guarantees (no token for a single operation):
- `Tag` = the index is unique ∧ hung ∧ below capacity ∧ **the generation it is for**. Made by `deal`; from the free stack it carries
  `g + 1` and the `ReuseRight` of the pop (today's `ReuseRight(())` made by `ReuseRight::of(&FreeSlot)`).
- `Held` = exclusive right to write the record and to name its cells ∧ no reader is registered. It *is* the `Quiet` proof of the
  record. Made by `claim` (a CAS from `Idle`, refused from `Read(current)`), by `init` (from a `Tag`), or by `reuse`.
- `Live<'db, R>` = this record, at this generation, is `Read` for a revision that cannot end while `'db` is held ∧ of this ingredient
  (`Bound`). Made only by `retain`. It is what `ReadSlot`, `Resolved` and `SlotGuard` are, as one type; its reads of the record's cells are
  total (below).
- `Retired` = a `Deleted` record whose children are buried, with the right to put it on the free stack.
- the existing proofs that are already right and stay: `CurrentRevision`, `Bound`, `Gone`.

Exchanges (what is turned in → what is given):

| Exchange | Takes | Gives | Today |
|---|---|---|---|
| `deal` | a dealer, the pool | `Result<Tag, Full>` | `pop_free` then `zalsa_local.allocate` |
| `init` | `Tag`, the first cells (each a `Held` cell written), revisions, durability | `Held` | `allocate` with the value closure |
| `publish` | `Held`, `CurrentRevision` | `Id` (typed) and the state `Read(g)` | `Claim::publish`, `WriteSlot::publish` |
| `retain` | `Id`, `CurrentRevision` | `Result<Live<'db, R>, Gone>` | `ReadSlot::new`, `ValidatedSlot::new`, `try_guard` |
| `claim` | `Id`, `CurrentRevision` | `Result<Held, Refused>` (`ReadThisRevision`, `Held`, `Deleted`, `Replaced`) | `WriteSlot::new` |

A reader that meets a `Held` record is told `Gone::Deleted` today (`lock_for`: `None => Err(Gone::Deleted)`), because the stamp has one encoding for
both; with two, `retain` says `Gone::Held`, a variant `Gone` does not have, and a caller that treated the two alike says so.
| `name` | `Held`, a new cell (`Held` of the cell pool) | the displaced cell, `Dead` | `update_fields` in place: **this is what replaces the `UnsafeCell`** |
| `renew` | `Held` | `Held` at `g + 1`; every old cell `Dead`; the memos discarded; the key unindexed | `clear_memos` then `advance_generation`; interned `intern_id_reuse` |
| `retire` | `Held` | `Retired`, pushed on the free stack; every cell `Dead`; the memos discarded | `WriteSlot::retire` |
| `reuse` | `Tag` from the free stack | `Held` at `g + 1` | `FreeSlot::reuse` |
| `give_up` | `Held` | the state it had (`Idle`) | `Claim::give_up` |
| `leak` | `Held` at the last generation | `Leaked` | `slot.publish(); return Err(fields)` at `u32::MAX` |

What this removes from the code: the `Protected` cell and its `unsafe impl Sync`, `Claim::contents_mut`, interned's `fields` cell and
`replace_fields`, `ReuseSlotError`, the `expect`s on `publish` and `give_up` (a claim holds the value, so it is a store), the
`expect("a deleted slot of the free list is free to be reused")` (the pop's `Tag` says it), `assert_validated`'s panic (`retain` is a
`Result`), and `resolve`'s debug-only generation check (`Live` is the proof).

**A record's cells.** A tracked struct has one cell per tracked field, each named by a word beside that field's stamp, and one cell for
the identity part, written at `init` and at `renew` and never otherwise (decided, user 2027-01-01: a value that has not changed keeps its
stamp; content and stamp are one unit). `update` is then: `claim`; for each field, compare `&old` with `&new` (the macro's `update_fields`
becomes `changed(&old, &new)`); a field that changed gets `name`d a new cell and its stamp stored; one that did not keeps its cell and
its stamp; `publish`. The word of a field is **born full and has no empty state** (`FullWord<T>`: `load` is total, `swap` takes a
`Word` and gives a `Dead`), as a memo's entry can be empty (`MaybeWord<T>`): two newtypes for two states, one trait for the operations.
So `Live::field::<i>() -> &'db T` is total. An input is the same machine with no `retire`, `claim` or `renew`: its write is
`set_field(&mut self, ..)`, under the exclusive borrow of the pool, and its generation is 0 for ever.

**Interned is the same record machine, and the differences are policy and index.** A value is `Read` when interned in this revision,
`Idle` afterwards, and *stale* when `last_interned_at` is older than the oldest revision of the queue: a stale `Idle` record is
claimed by the interner, which then `renew`s it with the new fields. What is today the shard `Mutex` does four things (the key map, the LRU
links, the id and fields rewrite, the retention stamp); the machine takes over the last two (`claim` and `renew`), the LRU links are
atomic words of the record (`Link` is `Copy` data already, `AtomicLink`), and the key map is the index machine below. The retention
clause "or a durability that is never reused, or pinned" is part of what `claim` refuses. **Not read:** the `Ingredient` impl of interned
(1437-1770) and what else takes the shard lock.

**A tracked struct's deletion is driven by its creating query's memo.** The memo holds the `(Identity, Id)` pairs of what it made; the
identity map of the running query is local and unshared (read), and `drain`'s stale list is the proof that authorizes `retire`. The right
to retire is then **`Stale<'memo>`: made only by draining the query's own previous list**. The deferral when a struct was read this
revision (`ReadThisRevision` from `claim`) is not settled: today it is a `Mutex<Vec<(Id, Revision)>>` on the ingredient, drained lazily at
the next `delete_entity` of a *later* revision. Moving it to `tend` (eager, at the exclusive point) is simpler and lock-free, and **changes
what happens in that later revision**: a struct that its creator no longer makes but that is read before the lazy deletion is readable
today (and re-locks, so its deletion is deferred again), and would be `Gone` after an eager one. That is a semantic, not a cost, and
the tests of `slot_lifecycle_tests` (`tracked_struct.rs:2046`, not read) are where it shows; it is the next thing to read for this item.

#### The cell machine, as the allocator section gives it, with what the records add

`Vacant → Granted → Written → Named → Dead → Swept → Vacant`, generation-free, words affine. What the struct slot adds:
- **A record's `Dead` children are swept at `tend`** (`reset_for_new_revision`, `&mut Pool`), with each class's give-back as the closure
  (`Retire`, `give_back`): a memo gives back its edge and extra words; a field cell drops its value. The record pool itself needs no sweep.
- **`deal_at(&mut Pool, Index) -> Result<Tag, OutOfOrder>`** for restore: in-order re-deal at the saved index (interned and tracked restore
  do exactly this under `&mut Table` today), and a deleted tracked record is restored `Free(g)` with its saved generation.
- **Growth** is `tend`'s alone; a record pool's segment is today's `PageWriter`'s page (128). `non_full_pages` is the set of unfinished
  segments, taken by dealers as they take tags.

#### Keys, ids and the directory

A shared name is a typed `Id<R>`. A key of the database is a sum whose variants are the ingredients' key newtypes (see "Holding keys of
several kinds"), so **the key's variant is the owner** and the table's header has nothing left to say: `admit(number)` is the door
from a number. The header's `allocated` is the pool's written count, its `TypeId` is the pool's type parameter, its mirror of columns
is the record's children. `DatabaseKeyIndex<Slot>` replaces the defaulted `AnyKind`.

#### The index machine (interned's key map), a sketch

Entries follow the same cell machine (`Vacant → Granted → Written → Named → Dead`), in a chain per bucket that is append-only
in the shared phase: **insert** is `deal` an entry, write `(hash, Id)`, prepend by CAS, then scan the entries behind it for an equal
key: the first in chain order wins, so two racing interners agree, and the one that lost `retire`s the record it had claimed (an
exchange that exists). **Lookup** yields an `Id`, which `retain` turns into a `Live` or into `Gone::Replaced`/`Deleted`, and a
`Gone` is a miss: that is what `member_of`'s `None` means today, said as a type. **Remove** is `unindex(Held)` at `renew` or `retire`,
marking the entry `Dead`; dead entries are unlinked and swept at `tend`, and a bucket array grows there too. **Not researched and not
claimed:** the memory-ordering proof of the prepend and scan, the cost of chains against a hash table, and that the winner rule
holds against a renewal racing an insert. It is a sketch to test in a prototype that uses the real `Value`, not a result.

#### What each old proof becomes

| Today | Becomes |
|---|---|
| `Id<One<T>>` a tag that claims "was a `T`" | `Id<R>` a shared name; `Tag` for the right to initialize; `Live<'db, R>` for the right to read |
| `SlotGuard` / `SlotGuardMut`, "a promise" | `Live<'db, R>` and `Held`, issued by `retain` and `claim` |
| `Resolved::retained(&Value)` with no argument | `retain(Id, CurrentRevision)` only |
| `ReadSlot`, `WriteSlot`, `FreeSlot`, `ReuseRight`, `Claim` | `Live`, `Held`, `Tag`: the same facts, one family |
| `Gone`, `Existence` | the error of `retain` and `claim`; `Existence` is its projection |
| `PageWriter` | a lane: `Lane` holds a segment of tags |
| table header, `OwnedMeta`, `StructColumns` mirror | the typed key and the record's children |
| shard `Mutex` | `claim`/`renew` on the record, atomic links, the index machine |
| `deferred_deletions`, `kept`, `restored` (`Mutex`es) | `Deferred` in the `Stale` token; the layer's kept set as cells of a pool; restore's map as `deal_at` |

**What is not settled by this design, and is the next reading or prototype:** where a record's *memo* words live without erasure (the
queries of a struct are known when the storage is made, the struct is defined before them); whether `Live<'db>` can hold the field words
without a lookup per read; the memory ordering of `retain`'s CAS against `claim`'s (the code's `lock_for` loop and `claim`'s CAS are the
model, and shuttle is the test); the index sketch; the graphs' keys and the supertype's `as_id`.

### The table, laid out as guarantees, states and exchanges (design, 2027-01-01; user asked for it; read: `table.rs`, `table/owned.rs`, `protected.rs`, `id.rs`; not compiled)

**What the table is, today and then.** Today: a list of page headers (`ingredient`, `allocated`, `meta: TypeId`, `columns`, `local`), a
`Mutex<HashMap<IngredientIndex, Vec<PageWriter>>>` of non-full pages, ids in one index space shared by every ingredient (a page belongs to
one), and the slots themselves in each ingredient's `OwnedPages<T>` (`OnceLock` slots). Every fact the header holds is a fact the types
could hold: who owns an index (`TypeId` compare, `foreign_handle` panic), whether it was written (`allocated`), which pool deals it (the
mutex). Then: **a `Table` is a set of typed record pools, one per struct ingredient, `Records<R>`, with no header.** An index space per
`R`; `Id<R>` is `(index, generation)` and its type is its owner. A key of the database is a sum whose variant is the ingredient, so no
number is ever asked whose it is. The mutex is a `Lane` per thread holding a segment of tags. `PageIndex`, `SlotIndex`, `PageWriter`,
`OwnedMeta`, `non_full_pages`, `StructColumns`' mirror and `foreign_handle` are not translated; they have no counterpart.

**Program invariants (each is a sentence that a token or a state carries, and none is checked at a use).**
1. *Ownership by type*: an `Id<R>` names a record of `Records<R>` or of nothing; there is no `Id` whose owner is asked.
2. *Hung*: a record that an `Id` or a `Tag` names has a chunk behind it, and its index is below the capacity of the pool.
3. *One writer*: at most one `Rec<Held>` of a record exists, and while it does no `Live` of the record can be made.
4. *Frozen for the revision*: a `Live<'db>` of a record exists only while the record is `Stamped(current)`, and a stamped record is not claimed,
   renewed or retired until the revision ends, which needs the table exclusively, which `'db` forbids.
5. *Generation only under the writer*: a record's generation is stored only by its `Held`, and is compared only after the record is frozen,
   so a number that names an older incarnation is `Gone::Replaced` and the freeze it took is harmless (today's behaviour: `lock_for`
   then the generation check). There is no ABA, because the generation is not part of what the CAS compares and is not read unfrozen.
6. *A cell is written once and replaced by naming another*: a field, the identity part, a memo, an edge list. The displaced cell is
   `Dead`, is read by no one after the revision that displaced it, and is swept under `&mut` at `tend`. So there is no `UnsafeCell`:
   what is rewritten in place is a record's atomics, and what holds content is a cell.
7. *Capacity is a value*: the last index, and a generation that cannot advance, are `Full` and `Leaked`, not a panic and not a wrap.
8. *A number from outside is not an `Id`*: it becomes one only by `admit`, which checks it against the pool's hung count.

**The states, in two layers that the exchanges join.** The word (shared memory, one atomic per record) and the handle (custody in one thread's
hands, a type).

| Word state | Meaning | Today |
|---|---|---|
| `Vacant` | no incarnation: on the free stack, or in the hung range, or dealt and not yet initialised | a deleted slot (`stamp: None`, in the free list); a page slot not yet allocated |
| `Held` | one writer; no reader can freeze it | `stamp: None` with a `Claim` |
| `Stamped(r)` | an incarnation, last read in revision `r`. `r == current`: **read** (frozen). `r < current`: **idle** (claimable) | `stamp: Some(r)` |
| `Leaked` | generation exhausted: no transition leaves it | `next_generation() == None` |

`Idle` and `Read` are not two words: they are `Stamped(r)` seen against a `CurrentRevision`, which is a proof that already exists. The
stamp's `None` had two meanings (deleted, and being written); here they are `Vacant` and `Held`, and `retain` says `Gone::Held` for one and
`Gone::Deleted` for the other. The word is 64 bits (2 kind bits, 62 of revision), so it is one `AtomicU64`; the generation is a second word.

| Handle | What the hand has | Made by | Consumed by |
|---|---|---|---|
| `Tag<R>` | the right to initialise index `i` at generation `g`: unique, hung, below capacity (the pool's `Tag`, which carries `g`) | `deal`, `deal_at` | `init` |
| `Rec<Held<How>>` | the exclusive right to write the record and to name its cells; `How` is `Fresh`, `Claimed(was)` or `Renewing(was)`, which is what `give_up` and `retire` need | `init`, `claim`, `&mut Table` (no CAS) | `publish`, `give_up`, `name` (keeps), `renew`, `retire` |
| `Live<'db, R>` | frozen for a revision that `'db` keeps open, and the incarnation is the one the `Id` names; its reads of cells are total | `retain` | dropped (a lifetime) |
| `Retired<R>` | a `Vacant` record whose children are all `Dead` and buried, with the right to go on the free stack | `retire` | `free` |
| `Stale<'memo>` | the authority to retire: a struct that a query's previous run made and this run did not | draining the query's previous list | `retire` |

**The ZSTs, as they are named (each a guarantee, docked by a newtype with `PhantomData`, none carrying data):**
`Of<R>` (the class brand: whose pool, and so whose tags), `Hung` (the chunk is there), `Fresh` / `Claimed` / `Renewing` (how a writer came to
be: the variant of `Held`), `Frozen<'db>` (stamped current, revision held open), `Quiet` (nothing reads this record's cells: the issuers are
`&mut Table` and a `Rec<Held>`, as the plan already said), `Incarnation` (the generation matched, proved once by `retain`), `Buried`
(a child cell that is `Dead` and pushed), and the existing `CurrentRevision`, `Bound`, `Gone`. A data-carrying token (a `Tag` has an
index and a generation; a `Word` has a slot and a length) is a newtype around the data with one of these docked; the ZST is not the
number.

**The exchanges: what goes in, what comes out, and what happens to the word.**

| Exchange | In | Word | Out |
|---|---|---|---|
| `deal` | a lane, the pool | none (pop a stack, or take a fresh index) | `Result<Tag<R>, Full>` |
| `init` | `Tag`, first cells (written), durability | store generation, then `Vacant -> Held` (release) | `Rec<Held<Fresh>>` |
| `publish` | `Rec<Held<_>>`, `CurrentRevision` | `Held -> Stamped(current)` (release) | `Id<R>` and the record is read for the revision |
| `retain` | `Id<R>`, `CurrentRevision` | load; `Stamped(r<cur) -> Stamped(cur)` by CAS, or already `cur`; then compare generation | `Result<Live<'db,R>, Gone>`; `Gone::{Held, Deleted, Replaced}` |
| `claim` | `Id<R>`, `CurrentRevision` | `Stamped(r<cur) -> Held` by CAS | `Result<Rec<Held<Claimed>>, Refused>`; `Refused::{ReadThisRevision, Held, Deleted, Replaced}` |
| `name` | `Rec<Held<_>>`, a new cell (written, `Held` of the cell pool) | none: the record's word for the cell is swapped (a store; the writer is alone) | the displaced cell as `Dead`; the new cell is named and readable after `publish` |
| `renew` | `Rec<Held<Claimed>>` | generation + 1 (a store), or `Leaked` | `Rec<Held<Renewing>>` or `Leaked`; every old cell `Dead`, memos discarded, key unindexed |
| `give_up` | `Rec<Held<Claimed>>` | `Held -> Stamped(was)` | nothing: the record is as it was |
| `retire` | `Rec<Held<Claimed>>`, `Stale<'memo>`, every child's `Dead` | `Held -> Vacant` | `Retired<R>` |
| `free` | `Retired<R>` | none | the index is on the free stack; the next `deal` of it carries `g + 1` |
| `sweep` | `&mut Records<R>`, a give-back per class | none | every `Dead` cell emptied and dealt again; the record pool needs none |
| `admit` | a number, the pool | none | `Result<Id<R>, NotOf>`: below the hung count, at a generation no greater than the record's |
| `deal_at` | `&mut Records<R>`, an index | none | `Result<Tag<R>, OutOfOrder>`: restore writes in order, as today |
| `set` (inputs) | `&mut Records<R>`, a field, a value | none (`&mut` is `Quiet`: no `Held` needed) | the displaced cell as `Dead` |

**Reads.** `Live::field::<I>() -> &'db T` is total: the cell word of field `I` is born full, so it is one load, a chunk lookup that the
`Hung` proof makes total, and a reference that `'db` bounds. A tracked field's stamp (changed-at) is a second atomic beside the word, in
the same record; a field that did not change keeps its cell and its stamp.

**What this takes out:** `Protected`'s `UnsafeCell` and `unsafe impl Sync`, `Claim::contents_mut`, the page header and its `TypeId`
compare, `foreign_handle`, the `Mutex` of `non_full_pages`, `expect`s on `publish` and `give_up`, `assert_validated`, `PageIndex::pushed`'s
assert. **What it does not yet answer** (not claimed): (a) where a record's memo words live without erasure (per query, in the struct's
record, typed by the queries known when the storage is made); (b) the shape of a record as a type when a tracked struct has many fields
(one cell pool per field is a class each; whether that is a tuple of pools or one pool of records with a word per field); (c) the memory
order of `retain`'s CAS against `claim`'s, which is the code's `lock_for` loop and is the test for shuttle; (d) `Table` as a set of
pools built with the storage and reached from an `Ingredient` without a lookup: the macro knows the jar, so `Inputs`' typed access
(`ingredient_in_mut`) is the model; (e) interned's index, and its stale reuse, which is `claim` with a policy and a key map that is the
index machine, left to M3; (f) **the order of work**: inputs first (`Vacant -> Held -> Stamped`, `set` under `&mut`, no claim, no renew, no
retire, generation 0), because they exercise the table, the record, the cell and `admit` with none of the reuse.

#### Right of way: thread semantics as types (user, 2027-01-01: "foil, not epee or sabre"; the table above is amended by this)

**The flaw, named.** The layout above kept three things that arbitrate by *who arrives first*, which is a lock with a different spelling:
(1) the record's `Held` word state and `claim`'s CAS refusals (`Refused::Held`, `ReadThisRevision`): a try-lock that a writer holds
for a duration and a reader bounces off; `Stamped(current)` is a read lock held to the end of the revision; (2) the shared free stack
and the `fresh` counter, which every thread's lane CASes; (3) the other `Mutex`es of the struct layer (`deferred_deletions`, `restored`,
`kept`, interned's shards, `staged_slots`), which are the same thing unclassified. In foil the right to attack is *decided by a rule* and
the referee's rule is the same for both fencers; here the rule has to be a token that a thread holds, so that no thread ever competes for it.

**Each conflict has a rule, and the rule is what the token is.** Read in this order; the first four need no arbitration at all.
1. **Phase outranks everything.** The exclusive phase (`&mut Zalsa`: `tend`, restore, layer swap) has right of way over every lane, cell
   and record, and the shared phase (`&Zalsa`) has none over another thread's custody. Both are types already. Growth, the sweep,
   `deal_at`, redistribution of free slots and the giving back of `Dead` cells happen **only** in the exclusive phase.
2. **Dealing is custody, not contention.** A lane owns its tags outright (a `Lane` is not `Sync`). In the shared phase a thread deals from
   its own lane and **gives back into its own lane** (a retired record goes on the lane's return list, reusable by the thread that
   retired it, with the generation it carries). Nothing is shared: there is no free stack, no `fresh` CAS, no batch steal. At `tend` the
   owner collects every lane's returns and deals batches out again; a lane that runs dry is `Starved`, a value that travels as `Full`
   does, and its provision is sized from a tally (the plan's open question on growth, now the only growth path). The shared pool has
   no atomic the threads meet at.
3. **A record is written by the right derived from the query's claim, not from the record.** `Rec<Held>` is exchanged for
   `(Claim<Q>, Owned<Q, R>)`: the claim says no other thread runs `Q`, and the identity map says only `Q` writes records of `R` for that
   key. Two writers cannot exist, so there is no writer-against-writer arbitration to do, and `claim` does not need a CAS for it. A
   memo's publish already works this way (`Claim::publish` is the single writer of its key's entry; `Entry::name` is a swap with no contender).
4. **Publication is one store by the one writer.** A fresh record is in a `Tag` holder's custody, invisible: it is not `Held` in shared
   memory, it is not in shared memory at all until `publish` stores `Stamped(current)` with release. So `Held` is **not a word
   state**: the word is `Vacant | Stamped(r) | Leaked`, and the writer's window is in the hand as a type, not in the record.
5. **The one true race, and its rule.** A reader and the creator re-executing can meet at a record in one revision (the comment on
   `update`: "validation of a later dependency may have caused the creator to execute again after another query borrowed those fields").
   The code's rule is **the reader outranks the writer within a revision**: a struct that was read keeps its old fields for the
   revision (`ReadLocked` returns the old tag). That is a priority rule and it is right; what is wrong is expressing it as a held lock.
   As types: the writer does not take the record, it **offers** a prepared version: `offer(Prepared<R>) -> Result<Accepted, Declined<Prepared<R>>>`,
   and the reader's freeze is the act that fixes the version for the revision (`Open(r < cur) -> Fixed(cur)`, one-way, no unlock). The
   loser receives a typed verdict, not a refusal string: `Declined` hands back the prepared cells (they become `Dead`), and the creator
   continues with the old `Id`. There is no duration for which anyone holds anything, so no reader ever meets a `Held` record and gets
   `Gone::Deleted` for it (today's `lock_for` says exactly that). **Open, and the next thing to design:** the offer must install the
   new fields and fix the version *atomically*; the record's fields are several words, so either the version is one cell that names
   them all (a copy of the tuple per update, one CAS on one word) or there is a version word beside the field words that readers check
   (a seqlock, which is the lock again). The first is the type-shaped answer and costs an allocation per changed update; that cost is
   not counted and not claimed. The revision's width in the word (62 bits for the stamp if the version word is separate, fewer if not) is
   the same question.
6. **Interned has no creator, so its rule is an order.** Two threads that intern the same key each deal a record from their own lane
   (rule 2), each publishes an entry in the bucket's chain by one CAS prepend (an exchange, not a lock), and each then scans behind its own
   entry: **the earliest in chain order wins**. The scan gives a token, `Earliest<'chain>` (winner) or `Behind` (loser, which retires its
   own record into its own lane). Priority is a rule of position that every thread computes the same, which is foil. Not researched:
   the memory-ordering proof, and a renewal of a stale record racing an insert.
7. **The remaining `Mutex`es are each assigned a custody or a phase, in the order they are touched:** `deferred_deletions` (a struct read
   this revision is deleted at the next exclusive point: a list in the owner's hand at `tend`, not a shared vector); `restored` and
   `kept` (restore and layers run in the exclusive phase: `&mut`); `staged_slots` (exclusive); the function ingredient's `variants` and
   `kept_inbox` (the inbox is filled at a swap, exclusive). None is translated until read.

**What the earlier table's rows become.** `claim` is gone as a record operation: its two halves are rule 3 (`Rec<Held>` from the claim) and
rule 5 (`offer`). `Refused` becomes `Declined` (and is the writer's, not a lock's). `retain` keeps one CAS (the reader's one-way fix of
the version) and no longer reports `Gone::Held`. `init` and `deal` touch no shared word. `free` goes onto the lane's return list, and
`sweep` at `tend` redistributes. `Held` stays as a **handle** type (custody in the hand), and is not a word state.

**What this may break, to read before building:** `update`'s `ReadLocked` path (above) and the `preverify`/`leaked-data` tests it cites;
cycle iteration (`Round`, `Driven`: members re-run in one revision, and a struct made in iteration `k` is read by other members and
updated in `k + 1`: is that writer's offer declined by right, or accepted because the reader is a member of the same round?);
`specify`; `maybe_changed_after` on a field edge, which reads a struct's stamp without the creator having settled; the eager deletion
at `tend`, which changes what a struct that its creator no longer makes does in a *later* revision (already noted).

**Correction, same day (user: "the secret is authoritarianism, top down control": the intersection with no stoplights, a control unit in each
vehicle, the C&C issuing stop, go, speed up, slow down).** Every item above is one problem: a right that is discovered at the moment of
access by contention (a stoplight that each driver obeys on their own) instead of issued before it (a plan the vehicle carries). The
token is the in-vehicle unit: it does not let a thread *ask*, it holds what the thread was *told*. Read against the code, this changes
rule 5, which I over-read:
- **`test_leaked_inputs_ignored` is not a race.** In revision 2, `function` *verifies* its dependencies in order: `field1` (unchanged),
  then `counter_field` (its memo is validated, which read-locks the struct's `counter` stamp), then `field2` (changed), and only then
  *executes*, and its `update` finds the struct read-locked and keeps the old fields, so the cached `0` that `counter_field` returned
  still agrees with the struct. The reader and the writer are **one principal (the creator's claim) at two points of its own life**,
  verifying and then executing. The pin is an observation made under the creator's claim, before its own write.
- **Across threads the order is already the plan.** A query that holds an `Id` of a struct read it from the result of the struct's creator,
  so the creator is an earlier edge of the reader's own dependency list (the comment on `collect_minimum_serialized_edges`: "the link was
  read from it"). Verifying the reader verifies the creator first, in the order of the edges, and a thread that finds the creator's
  claim held by another thread is stopped on that claim and goes when it settles. So the edge list is the timetable, the claim is the
  control unit, and the wait is the order "stop". There is no cross-thread moment at which a reader and the creator's write meet.
- **So the stamp stops being a lock.** The pins of a claim's verification are **claim-local data** (a set of the structs that this
  claim's descendants pinned, on its own thread, no atomic), and the claim has two typed phases, `Verifying` (may pin) and `Executing`
  (`update` reads the pins: a pinned struct keeps its cells). The record's word has nothing to arbitrate: a reader makes **no write
  at all** (`retain` is a load and a generation compare), a writer needs no `Held` and no `offer`, and the version cell's CAS, the
  seqlock and `Declined` are not needed. The record's stamps are then only data (changed-at per field, the revision of last use for
  eviction), written with relaxed stores. The memory-safety reason for "keep the old fields" (an `&mut` over an `&`) is gone with
  in-place rewriting: an old cell stays valid as `Dead` until the sweep.
- **Not yet verified, and each decides whether this holds:** that every path to a struct's id passes through its creator's settled memo in
  that revision (`report_open`, the links that are "opened outside what its creator governs", are the exception that the code names, and
  `specify`); cycle iteration (`Round`), where members of one round re-run in one revision and a creator is its own reader across
  iterations; whether deletion needs the deferral at all once a cell is never freed under a reader (`deferred_deletions` was a read-lock
  workaround); and `retain` on an id whose creator re-executed and deleted it (`Gone::Deleted` is then the right answer, but the
  dependents of that struct must have been invalidated, which the edge order says and a test should say).
- **The top-down items above stand and are the same idea:** the exclusive phase issues lanes and batches (no shared stack, no `fresh`
  CAS), the claim issues the write, publication is a store, and the chain order issues interned's winner. What the controller issues
  is small, as the analogy says: a lane (go), `Starved` (stop, until the next plan), a bigger or smaller batch at `tend` (speed up,
  slow down), a claim phase (verify, then execute).

#### The allocator has no step that waits for another thread (user, 2027-01-01: "you keep putting lock structures back in; without a lock-free allocation system we cannot build the rest of our design, we remain blocked")

**What I put back, in the text above.** (1) `Starved` as an order to *stop until the next plan*: a thread that is refused an allocation and
waits for the exclusive phase is blocked on the allocator for the rest of the revision, which is a lock with a longer hold. An allocating thread
is **never** stopped: it is given a slot by a step that cannot fail because of another thread, and the only refusal is `Full`, which is
the pool's capacity, a value. (2) "a thread that finds the creator's claim held is stopped on that claim": that is the query runtime's
existing block-on-claim, which I leaned on as if it were the control. It is a wait, and it is not the allocator's; nothing in the table
or the allocator may depend on it, and it is its own problem, later. The top-down picture stands (phase, lane, claim phases); the
waiting does not belong in it.

**Audit of `wishing_tree.rs` as it is, by what a stalled thread can do to the others** (read 2027-01-01; the code above):

| Step | Class today | Why |
|---|---|---|
| grant from the lane's `held` | thread-local | no shared word |
| `pop` of the free stack | lock-free, CAS loop; ABA held off by a 32-bit version that wraps | retries under contention |
| `push_on` (free stack and the dead stack, from `Lane::keep`, `bury`, `Grant::drop`) | lock-free, CAS loop | retries |
| `fresh` | lock-free, a `try_update` CAS loop (not a `fetch_add`) | retries |
| `ensure` of a chunk, `OnceLock::set` | **blocking**: racing callers wait in std's `Once` while one initialises; two lanes whose `BATCH` ranges fall in one chunk race here | a preempted initialiser stalls the others |
| the second-level table, `segment.set` | **blocking**, the same | the same |
| `Once<T>` cell `set` by the grant's holder | never contended: one publisher; readers `get` and do not wait | none |
| `sweep` | exclusive | none |

**The shape that has no waiting step** (a design, not yet built; the parts that are measured are named):
- **Growth is an append, not a publication.** The chunks are a `boxcar::Vec<Chunk>` (already a dependency: `Table.pages`; its source has no
  mutex, spin, park or yield, its `get` and `push` are lock-free and constant time, addresses are stable, and a `get` of an entry not yet
  written answers `None` rather than waiting). A lane that needs slots **pushes a whole new chunk**, and the chunk's number is the
  index the push returns. So the chunk has exactly one owner from its birth, no two lanes share one, and there is no `fresh` counter, no
  `Directory`, no `OnceLock` chunk cell, no `ensure`, no second-level table. `Full` is `arena.count() == SLOTS / CH` checked before the push
  (a few racing lanes may overshoot by one chunk each; those chunks' indexes fail `Index::new` and are never dealt; bounded, and only at exhaustion).
- **A free slot never crosses threads in the shared phase.** A freed slot goes on the freeing lane's own list (custody). What a lane
  cannot hold (its cap) and what a finished lane holds go into `returns: boxcar::Vec<Vec<Tag>>`, one append. A buried (`Dead`) slot
  is one append to `dead: boxcar::Vec<Index>`. Both are drained **only under `&mut`** (the sweep, `tend`). So `head`, `links`, the
  version, `pop`, `push_on`, `take_back`'s push, and the whole ABA question are gone: there is no shared stack to pop.
- **Reuse is a cursor over a slice that no one writes.** At `tend` the owner builds `reserve: Vec<Index>` (the returns and the swept dead)
  and sets `cursor = 0`. In the shared phase a lane that is empty takes `fetch_add(BATCH)` on the cursor (**wait-free**: one instruction,
  no loop, no retry) and reads its batch out of the immutable slice; a cursor past the end means the reserve is spent, and the lane
  pushes a new chunk. Two threads can never be given the same index: their `fetch_add` ranges are disjoint.
- **What is left that is shared, and its class:** `reserve`'s cursor (wait-free), `arena.push` (lock-free, constant time),
  `returns.push` and `dead.push` (the same), and `arena.get` (a load). No step waits for another thread to make progress.
- **The top-down orders are then advisory and cannot block anything:** `BATCH` is sized from last revision's tally (speed up, slow down),
  and a wrong size costs memory or an extra push, never a stop.

**Not known, and what would show it:** the cost of `boxcar`'s `get` on the read path against the current direct array for the first
chunks (its entry has an `active` flag and a bucket computation); the memory a chunk per active lane costs for a pool with a large
`CH` (so `CH` wants to be small, and the chunk is the unit of a lane's ownership); `boxcar`'s contention behaviour when many lanes push at
once (it is lock-free by its own account, not wait-free); that `boxcar::Vec::get_mut`, `into_iter` and a take under `&mut` do what the
sweep needs. Each of these is a micro-bench or a read, and comes after the shape compiles, per the standing rule.

**Built (2027-01-01): the pool has no step that waits for another thread.** `wishing_tree.rs` is on `boxcar::Vec` chunks, with no
shared stack, no links, no version, no `fresh` counter, no `Directory`, no `OnceLock` chunks. The shape differs from the sketch above in one
way that matters, and it was found by the memo column: a lane-less `grant` (the memo pool's, whose cell type is per query, so no `Local` can
hold a lane of it) has nowhere to keep the rest of a chunk that it made. So the chunk is not a lane's; it is the **open chunk**:
- `deal(n)`: the lane's own tags first; then the *reserve* (a slice written only under `&mut`, taken by `fetch_add` on a cursor); then the
  *open* chunk (`fetch_add` on its offset); then, when the offset ran off the end, the thread **makes a chunk of its own** (an append), takes
  what it wants from the front, and offers the rest as the open chunk with one `try_update` that is retried only when the open chunk changed
  under it. A chunk that lost the offer gives its slots to `returned`. Nothing is waited for; a racing thread that finds the chunk count
  at its limit while another is mid-offer is told `Full`, which is the same rule as for a slot in another lane: *Full means nothing is
  available to this thread, and custody is why*.
- A slot given back by a thread that does not deal it again (lane overflow, a dropped `Grant`, `take_from`, a released lane) is one append to
  `returned`; a buried slot is one append to `dead`. Both are read only by `sweep_each` under `&mut`, which empties the dead, folds both
  into the reserve, and resets the cursor. **So `Lists::sweep` now sweeps the word pools too** (`packed`, `wide`): without it their returned
  slots would never be dealt again.
- A chunk's limit is `min(CH, SLOTS)`, so a pool with fewer slots than a chunk has counts its one chunk as spent at `SLOTS`.
- Not measured: the waste when several threads reach the end of a chunk together (each makes one; the losers' rest waits for the sweep); the
  `boxcar::get` read path against the directory; memory held by returned slots between sweeps in a revision with heavy list churn.
- Tests that waited for another thread to give back (`lists_made_on_many_threads…`) were rewritten to the new rule: each thread deals from its
  own lane, and what they gave back is dealt again, once, after the sweep. Checked: 21 pool tests (three runs), 230 default and 419
  all-features lib and integration tests, clippy both sets, fmt. Not run (plan end): shuttle, full suite, doc tests.
- **`Once<T>` (a `std::sync::OnceLock`) does not wait, by construction:** `OnceLock::get` never blocks, and the one call that can, `get_or_init`,
  blocks only a *second* initialiser of the same cell. A cell is initialised by `Grant::place`, which consumes the grant, and a grant is the
  only right to its slot (a tag is not `Clone`, and a slot is dealt once), so there is no second initialiser to wait. The `OnceLock`s that
  remain elsewhere (the table's `OwnedPages` levels, `Table` pages) are the table's to replace when it is rebuilt as typed record pools.

#### The life of a slot, as states (user, 2027-01-01: "you treat a single value in different states as the same type, regardless of the operational semantics, and this conflation means you can't disentangle your objectives")

**The finding.** The pool already has a type for each *custody* of a slot (`Tag`, `Grant`, `Held<Stored>`, `Word`, `Dead`), and none for the *condition
of what is in it*. That condition is carried by one type, the cell (`Once<T>`, the atomic cells), and by *where an index sits* (a `Vec` of them).
Each of these is a state that is a comment, a runtime `Option`, or a location:

| Where | What is conflated | How it is carried today |
|---|---|---|
| `Cell` (`Once<T>`, atomic cells) | empty, being written, published, dead (still read), emptied | `OnceLock`'s own three runtime states; a doc comment on `place`: "the slot is vacant: it was never used, or it was recycled, which empties it" |
| `Index<SLOTS>` | vacant and empty, vacant and *not yet empty* (dead), in a run that a lane holds, in the reserve | which `Vec` it is in (`reserve`, `returned`, `dead`): `sweep_each` treats an index by the vector it came out of |
| `Pool` | the running phase (shared: deal, give back, bury, read) and the tending phase (exclusive: sweep, reclaim, `get_mut`) | `&self` against `&mut self` on each method; the fields are the same |
| `cells_at(word)`, `get_at`, `list_at` | a slot that is published and a number that names nothing | `Option` at every read, and a `masking` of the index |
| `Entry` (a `u32`) | names nothing, names a slot | `0` against `slot + 1`, checked at each read |

What this entangles, which is what the user means by "disentangle your objectives": four separate things are one mechanism. (1) *Allocation* needs to
know only that a slot is vacant. (2) *Memory safety of a read* needs to know only that the value is published and will not change. (3) *Reclamation* needs
to know only that a dead value is no longer read, which is the exclusive phase. (4) *Write-once* needs to know only that the holder of the grant is
the single writer. Because the cell is one type, each of these is argued from all the others: `OnceLock` is there to make (4) safe against (1) and (2)
at runtime, and it has nothing to do (the uniqueness of the grant already said it) but still decides the representation of every pool.

**The states of one slot, and what proves each** (one type per state; a value of a type is a proof of the state; the only constructor of each is the exchange below):

| State | Type (proof held) | Who holds it, and what they can do |
|---|---|---|
| `Vacant` | `Tag<Vacant>`, carrying `Emptied` | the dealer owns it: can be granted; no value exists |
| `Granted` | `Grant<'g>`: the right to write, and the cells | one thread; writes once; dropping it is the exchange back to `Vacant` (nothing was written, so `Emptied` still holds) |
| `Drafted` | `Draft<T>` / `[Item; LEN]` in the hand | the value is plain data owned by the writer (no atomic, no lock: nothing else can see it) |
| `Published` | `Word` + `&'p T` from the pool | shared, immutable, any thread; the transition `Drafted → Published` is **the only one that writes shared memory** |
| `Dead` | `Dead<..>` (affine) | unnamed; readers that had a `&T` before may still have it; stays readable until the tend |
| `Emptied` | issued by `sweep` under `&mut Pool` when `C::clear` ran | the value was dropped or handed to its class; the slot becomes `Tag<Vacant>` again |

Transitions as exchanges (always a token given and a token got): `deal: (&Pool | Lane) → Tag<Vacant>`; `grant: Tag<Vacant> → Grant`; `draft: Grant → (Draft, Grant)` (the
value is in the hand and the right to write is still held); `publish: (Draft, Grant) → (Held<Published>, &'p T)` (the one shared write); `name: Held<Published>
→ Word` (the gate that leaves the thread); `unname: (Word-holder, &mut place) → Dead`; `bury: Dead → ()` into the dead append; `tend: (&mut Pool, Dead) → (Emptied, Tag<Vacant>)`.

**What follows once they are types, and what is still open:**
- The doc comment "the slot is vacant" becomes `Tag<Vacant>`, whose only constructors are `Chunk::new` (every cell empty), `Grant`'s drop (nothing was written), and
  the tend (after `clear`). `place` cannot be called on a slot that is not empty, so nothing is checked where it is called.
- `Index` gets a state parameter, so `reserve` is `Vec<Index<Vacant>>`, `returned` is `Vec<Index<Vacant>>` for a never-written or overwritable slot and the
  dead append is `Vec<Index<Dead>>`: `sweep_each` is then total by its types, and a dead index cannot be dealt before the tend because it is not the type that `deal` takes.
- `Pool` splits into the shared view (`deal`, `give_back`, `bury`, reads) and a `Tending<'p>` that only `&mut Pool` makes (`sweep`, `reclaim`, `get_mut`): what needs
  exclusivity is a method of the token that proves it, not a `&mut self` that a reader of the code has to notice.
- A read by a word says `Published` in its type (`Word` is issued only by `name`), so the `Option` of `cells_at` and the mask at each read are for *a number that
  did not come from a word*, which is a different function (the restore of a saved word), not the common path.
- **Open, and it is the real question:** the `Drafted → Published` exchange must write shared memory once, with no lock and no `unsafe`. For the atomic-item pools
  (edge lists) the published form *is* atomic words and the draft is a plain array: two types, the store loop is the same as today's. For a pool of values (`Box<Memo>`,
  extras, long lists) the published form needs a write-once place, and safe Rust has two: `OnceLock` (a lock in its vocabulary and in its own runtime state) or an append into
  an append-only arena (`boxcar`, whose entry has a runtime flag of its own). Neither is the state machine above; both are a *primitive at the boundary*, and what the types
  above decide is that the boundary is **one function** (the `publish` exchange), called only with `(Draft, Grant)`, and nothing else in the pool knows which primitive it is.
  The append-arena choice makes a published value's place its *index* (no vacant cell to clear, no `Once`), and its reclamation a compaction at the tend with an exchange that
  renumbers every `Word` (who holds words: memo entries, edge-list words in memos, extras): not read yet, and not decided.

**Built (2027-01-01): the conditions of a slot are types, and the tend is a token.** In `wishing_tree.rs`: `Index<SLOTS, S>` and `Tag<.., S>` carry
the condition of the slot, `Vacant` (the default: what a deal gives), `Written` (what a grant makes: `Stored` holds one), `Buried` (what a dead token
holds). `reserve` and `returned` are vectors of vacant indices and `dead` of buried ones, so a buried slot cannot be dealt: it is not the type a deal gives.
The exchanges are the only constructors: `Grant::into_tag` (`Vacant → Written`), `Tag::vacated` (`Written → Vacant`, only for `Overwrite` cells, whose
next write overwrites), `bury` (`Written → Buried`), and **`Tending::empty_slot` is the one function from `Buried` to `Vacant`, and it runs the emptying of the
cells in the same step**, so the comment "the slot is vacant: it was recycled, which empties it" is now a property of the type. `Pool::tend(&mut self)`
makes `Tending`, and `sweep`, `sweep_each`, `sweep_with`, `reclaim_with`, `into_cells_at_mut` and `into_mut_at` are its methods and no longer
the pool's; callers write `pool.tend().sweep()`. Checked: 230 default and 419 all-features lib and integration tests, clippy both sets, fmt,
`--no-default-features` and `--features persistence` checks.
**Not yet done from the state list:** reads by word still return `Option` and mask the index (`Word` is `Copy` and can be made from bits, as restore needs);
`Entry`'s `0`/`slot+1` is still checked at each read; `Stored`'s own drop; and the `publish` boundary (`Drafted → Published`), which is the primitive question above.

#### Reading for the first table slab (2027-01-01): what an id's owner is, and what the lanes must be

Read before building, because the first slab ("inputs: no claim, no retire") turned out not to be independent of two things.

**1. Typed lanes are the layout's, and there is a pattern for them.** A pool of records or memos per ingredient has a value type per ingredient, so a thread's
lane of it cannot live in a map by ingredient index (that is the `PageWriter` map today, which works only because a page writer holds no `T`). The layout
already carries typed per-thread sets as associated types, one per ingredient, composed by `Pair` and projected by the macro: `Unfinished` (`IngredientSet::Unfinished`, `Jars::Unfinished`, `Inputs::unfinished(cells)`,
`HasJar::unfinished_in`). A `Lane` is the same shape: `Ingredient::Lane: Default`, `type Lane = ()` for the ingredients that have no pool, composed by `Pair`,
projected by the macro beside `unfinished_in`, held in `Pooled<Db>` beside `lanes` and `extra_lanes`, and given back by a typed recursion over the set
(`release_lanes(&self, &mut Lane)`), which `Storage::drop` and `Parked::take_back` can call because the storage holds the `Zalsa`. Until then a deal with no lane is
the shared `fetch_add` of the pool: correct, not yet the cheapest. **Nothing erased is needed.**

**2. The header is also how an id names its owner, and `Many` relies on it.** `Table::ingredient_index(id)` reads the id's page header. Where a key is `One<T>` the
owner is the type (a `OneDir` carries the ingredient), so nothing is looked up. But `Many` is the general key of the engine (`Id<Many>` is `DatabaseKeyIndex::slot`, and
what eviction, `written`, cycles, `zalsa.owner_of_key` and every supertype use, about two dozen places), and an `Id<Many>` is **self-describing only because the id space is
the table's one space of pages**. A per-ingredient index space (the plan's "`Id<R>` = index, generation; type = owner") keeps `One<T>` exact and leaves `Many` with nothing to say
which ingredient an index is of.

*Recommendation:* keep exactly one thing of the page header, and make it a type, not a header: **the owner of a page**, written once when the page is made and never changed,
in a dense append-only vector (`boxcar::Vec<IngredientIndex>`, so a read is a load and there is nothing to lock), issued by the same exchange that hands the pool its chunk
(`Tag<Vacant>` for the chunk and the `Owner` that names it are one move). The id's index then names a *page*, as today, and the page names its ingredient. What goes is everything else of the header (`Page`, the counters, `OwnedMeta`, the
`non_full_pages` mutex, `PageWriter` state, the columns mirror, `foreign_handle`). **This brings back one piece of what the user liked dropping**, so it is a decision to veto and not a
fait accompli. The alternative (supertypes carry their variant: a `Many` value is `(variant, Id<One<_>>)`, 16 bytes instead of 8 for the supertypes only) removes even this, and
breaks `AsId` for supertypes, the generated `FromId`, and every `Id<Many>` above. It is the better end state and the larger slab; the page owner is the smaller step that leaves it open.

**3. So the first slab is not inputs alone.** What is independent and wired: (a) `Ingredient::Lane` and the typed projection, proven on the memo column (its lane-less `grant()` becomes a lane
deal, with the release at handle end), which exercises the whole mechanism on a pool that exists; then (b) records for inputs on `Pool<Once<Value<C>>>` with the page-owner vector, which
is where `OwnedPages` (three levels of `OnceLock`), `OwnedPage`, `PageWriter` for inputs and `allocate_owned` go. (a) first.

**Decision (user, 2027-01-01): "a supertype is not an excuse for erasure, it's an enclosure, so it shouldn't be locking proofs out of the system."** The page-owner vector
above is withdrawn. What it would have kept alive is the idea that an id names its owner *by where it is in a shared space*, which is the erasure: an `Id` that means something
only through a table lookup. The rule that replaces it:
- **Index spaces are per ingredient, and an `Id<One<T>>` needs no owner: the type is it.**
- **A supertype is a sum of typed ids.** Its value is `(variant, Id<One<_>>)` in the type it already is (the user's enum), and a generated conversion gives the *located* form
  (below); the supertype has no `AsId`, and `FromId` disappears (nothing is recovered from a number any more).
- **Where the engine needs "a slot of any struct" (`Id<Many>` today), the proof is docked to the value:** a `Located` (the owning struct ingredient, with its id), a pair whose parts
  are issued together by the exchange that makes the slot or converts the supertype. `DatabaseKeyIndex` is already this for queries. A bare `Id` with no owner beside it is a red flag
  wherever it is stored.
- **Consequences to take in order:** (1) the pool and records stand without `Page`, `PageIndex`, `PageWriter`, `OwnedMeta`, `non_full_pages`, `foreign_handle`, and with no owner vector; (2) the `Many`
  sites (`DatabaseKeyIndex::slot`, `eviction`, `written`, cycles, `owner_of_key`, `initialized_slot`, `pos_of`, the session entry points for supertypes) take `Located` instead of
  `Id<Many>`; (3) the supertype macro and the `SalsaStructInDb<Shape = Many>` bound move to the sum form; (4) `Erased` guards (`accumulator`, `keyed`, `rows`) name their owner
  where they are made. This is the breaking change the user allowed; it is the larger slab, and it is what makes the table header unnecessary, not merely smaller.
- **Order stays:** the typed lane first (independent of all of the above), then input records on the pool, with `Located` introduced where an input's id meets the engine.

**Built (2027-01-01): a thread's lane of each ingredient's pool is typed by the layout, and the memo column deals from it.** `Ingredient::Lane` (`()` unless the ingredient has a
pool), `IngredientSet::Lane`/`Jars::Lane` (a tuple in the shape of the jars, composed by `Pair`), `StoresJar::lane_in_mut` (generated beside `unfinished_in_mut`), and `Inputs::lane_mut`
(the macro's, `.0` when the jar also holds an interner) give a query its place in what a thread holds with no lookup. `DbLocal`/`Pooled` hold `ingredient_lanes`, lent with the
session and given back with it; `release_lanes(jars, ..)` gives every slot back when the handle is done (`Lent::drop`, `Storage::drop` and `take_back` now carry the jars). `Column::publish`
takes the lane, so the memo pool is dealt from a thread's own slots (`Claim::put_in_slot(&mut self)`, and `Published` holds the claim's `Local` so that the members of a cycle settle
from the same lane). The lane-less `Pool::grant()` remains for `Column::replace` (the restore, under exclusive access) and for tests. Checked: 230 default and 419 all-features tests, clippy
both sets, fmt, `--no-default-features` and `--features persistence`, and a test that the jars give a dealt lane back. **For plan end:** trybuild output of the macros (a new method in the generated `StoresJar` impl).

**Reading (2027-01-01) of what `Located` has to be, before the table rebuild: one fork, and the answer the enclosure rule gives.** `Many` is already a typed shape (the engine is generic over
`C::StructShape`, and `Id<C::StructShape>` is the tag everywhere), so it is not erasure by itself. What is erased is how a `Many` tag is *read back*: `FromTagIn::from_tag` for a supertype asks each variant
`zalsa.tag_if_a::<V>(tag)`, a runtime type test against the table's page header, and `DatabaseKeyIndex<Function>` keeps only `(Id, function ingredient)`, so the variant of a supertype query is recovered by
the table from where the id is in the one shared id space. Every per-ingredient id space removes that, and something has to say the variant in its place:
- *(A) Widen the key.* The owner is docked in the key (`QueryEdge` is asserted at 12 bytes and would be 16; every edge of every memo pays it, for the few queries that are of a supertype), or packed into spare bits of the
  function's ingredient field (an `Arm` number that each of the ~100 `ingredient_at(key.ingredient_index())` sites must mask). Both dock a proof to a number.
- *(B) A query of a supertype is a sum of queries of its variants.* The function is one body and one ingredient per variant (`Arm<F, V>`, generic over the function's configuration and the variant, monomorphized;
  the list of variants is the supertype's, as a type-level list that composes like `Pair`). Each arm is `One<V>`-shaped, so **the variant is the ingredient index of the key, and nothing is recovered from a number**; the generated
  `match` on the user's enum is the only place that chooses an arm. `Many`, `Dirs` for many, `tag_if_a`, `tag_of_the_rest`, `guard_if_of` on supertypes and the eviction queues of many go; what stays of a supertype is its value,
  which is the enum it already is. The cost is in the surface: `set_lru_capacity`, `memory_usage`, durability and `debug_name` are per arm, which must be applied to each arm from the one call that the user makes; and
  the supertype's jar must compose its arms.
**(B) is the design; (A) is what it is compared against.** The order it implies: (1) arms (so that nothing needs an owner from an id), (2) per-ingredient id spaces and input records on the pool (so that the header and `OwnedPages` go),
(3) restore, which validates a saved `(ingredient, id)` against the ingredient's own pool. `Located` is then needed only by the few engine paths that hold a slot of a *struct kind that is not fixed by type*, of which none was found in
this reading (`keep`, `eviction`, `written`, `cycle`, `round` are all `C::StructShape` and become `One<V>` of an arm). **Not started:** this is the reading; the next step builds `Arm` for one supertype query and deletes `Many` from `Column`.

**Built (2027-01-01): a tag of a supertype says which leaf it is of, and the variant is read from the tag.** This is the ground for (1) above, in the smaller form that the reading allowed: not a
function per variant, but an `Arm` in the tag. `Arm` is a token (`MAX_ARMS` = 32, the high 5 bits of the index word of an `Id`); it is made only by `Id::enclosed(first)` (the tag of a variant as a tag of
its supertype, after the leaves before it, so that a variant that is itself a supertype keeps which of its own leaves it is) and read only by `Id::arm()` / `Id::opened(first)` (the tag of the variant that the arm
names). The derive numbers the leaves (`__SALSA_FIRST_i`, the leaves before variant *i*, so nested supertypes flatten), `VariantOf<S>::FIRST` carries the number to `widen`/`narrow`/`attach_case`, `as_id` of a
supertype is its arm-bearing tag, and `from_tag`, `guard`, `retain_for_query`, `try_guard` and `split` decode by the arm: **no `tag_if_a` / `tag_of_the_rest` table type-tests remain in the decode** (`session.variant`,
`variant_of_the_rest` and `tag_of_the_rest` are gone; `variant_at` is total). A number from outside is checked where it enters (`is_slot_type_at(arm, slot)`, `guard_if_of`): an arm that names no leaf, or a leaf of another
type than the slot, is refused with `UnknownStruct`, not decoded. A supertype with more leaves than arms is an error of the build. Consequences taken: the space of slots is 2^27 minus a margin until the
per-ingredient id spaces (`Id::MAX_U32` is that now; the table and sieve find slots by `Id::slot_index()`, the arm left out); **a variant's number is no longer a supertype's tag** (`adopt_id::<Supertype>` of a variant's id is the
number-to-sum recovery the design removes, so a test that did it now detaches, widens and attaches); and the origin payload, which kept 32-bit words in the index of an `Id` through `clamped`, was
clamped by the smaller space (caught by the persistence tests), so it holds its word with `Id::holding`, which is the same weakness the origin-layer item names: words as bare bits in an `Id`. Checked: 250 default and 463+ all-features
tests, the trybuild cases, clippy both sets, fmt, `--no-default-features`, `--features persistence`; new `tests/supertype_arms.rs` (every leaf of a nested supertype found from its own tag; a forged arm refused).
**Not yet:** `Many` dirs are still found by the owner in the guard; eviction (`sieve`) reconstructs a slot id without its arm (it finds memos by physical slot, which the global space allows); both go with the per-ingredient id spaces.

**Finding (2027-01-01) that orders what follows the arms: the global id space is load-bearing for persistence, not only for `Many`.** A persisted value writes each struct handle it holds as a
bare `Id` (`Serialize for Id`, which says the id to a thread-local, `variants::said_id`); `ids_written` then asks the *table* which ingredient owns each one (`zalsa.ingredient_index(id)`, `keep.rs`), and a
restore routes a saved id to its owner the same way (`initialized_owner`, `initialized_ingredient_index`). So per-ingredient id spaces cannot come before **a handle is written with its owner**: the
serialized form of a handle of a struct (and the `written` ids that `keep` reads) must carry `(ingredient, id)`, which is a change of the save format, of the derive of each struct's `Serialize`/`Deserialize`
(the type knows which ingredient only through the database it is saved in, so the door is the serializer's context, a typed one and not the thread-local), and of the restore's validation. Until then the
header stays for exactly that, and nothing else needs it: **what the header is still asked for, and by whom, is the list to remove, in this order:** (1) ~~`owner_of_key` of a function (now `struct_indices[arm]`, no table)~~ **done 2027-01-01** (also the owner of an input field and a tracked field is the struct they are of, its jar's head: no table is asked; `Shape::owner` says the struct of a tag);
(2) ~~the three `initialized_ingredient_index(id) != Some(self.ingredient_index)` checks of a tracked struct (its own pages say whether an id is its slot)~~ **done 2027-01-01** (and the same check in `ClaimedOutputs::get`, and `KeptSet` lost the ingredient index it only compared; what still asks the table for an owner is `restore_pins`, `validate_key` and the kept-result check, which read a number from outside: (4)); (3) `id_struct_type_id`, `initialized_slot_type`, `pos_of`,
`ingredient_and_guard_mut` for a key that carries its arm; (4) the persistence pair above, with the handle's owner written. Only (4) needs the format to change.

#### Ground floor (2027-01-01, user): a shared or ambient mutable value conflates states and purposes; discriminate by type, before anything that stands on it

**Correction of the order.** The arms and the per-ingredient id spaces were being built on a floor that is itself one of the defects: persisted values write handles as bare `Id`s and say
them to a thread-local (`variants::said_id`), and the restore recovers owners from the table. That is not a constraint of the design; it is the same defect as a lock, and it is the
ground floor. **A `thread_local!`, a `Mutex`, a `OnceLock`, a process-global atomic and a `Cell<bool>` are one antipattern: one mutable place that holds several states and serves several purposes,
reachable by anything that can name it, with no token saying who may write it or in which state.** The remedy is the same for all of them: name each state as a type, name each transition as an
exchange, and pass the proof as a value (a parameter, a field of the value that is being worked on, a sidecar), never as ambience.

**Census of the ambient and global cells (read 2027-01-01; "not read" means the site was listed, not yet understood).** What each conflates, and what replaces it:
- *Persistence side channels (the serde ones).* `restoring::DECODING: Cell<bool>` (not decoding / decoding a memo's value / decoding an interned value's fields: three states as one bool; `Restoring` is its proof
  token, made from the flag); `restoring::PINNED: RefCell<Vec<Id>>` with the process-global `ANY_PINNED: AtomicBool` mirroring "PINNED is non-empty" (one fact kept twice, in two places of two lifetimes, which
  can disagree); `restore::FAILURE: RefCell<Option<Option<Kind>>>` and `restore::DECODING: RefCell<Option<Option<Box<dyn Error>>>>` (not restoring / restoring with no failure / failed: two levels of `Option`
  standing for three states, kept per thread because serde's error type takes only `Display`); `stamps::RESTORED: Cell<Option<usize>>` (the revision a restore gives stamps); `blob::{ENTRY, VALUE, WRITING,
  READING}` (two scratch buffers taken and put back with `Cell<Vec<u8>>`, and two `Option<bool>` that say whether blobs are written or read); `flatten::SAVED_SETS: Cell<Option<SavedSets>>` (the table of one
  ingredient's sets, installed by `RestoringSets::enter`); `variants::WRITTEN: RefCell<Option<Vec<Id>>>` (a capture of every id a serializer writes, turned on and off); `keyed::DESCRIBING: Cell<u32>` (a
  depth that says a describer is running) with `DESCRIBER_EXECUTIONS`, a process-global counter. All of these exist for one reason: **`Serialize`/`Deserialize` take no context, so every caller that
  needed a context put it in the thread**. The typed answer is not a better thread-local. It is that the encoding of a state is **a traversal that salsa owns and that carries its context as an argument**
  (a `Persist`-style trait with the typed context, implemented for the std types and derived for structs and enums, with serde remaining the *format*, not the *traversal*), so a handle is written as
  `(owner, id)` from the value it is in, a capture of ids is the return of a visit and not a side effect of writing bytes, and "restoring a memo's value" is a parameter of the decode that only the restore can
  construct. This is a change of the user's value types (they derive `Persist` or salsa's derive instead of, or beside, `Serialize`/`Deserialize`); the breaking change is allowed.
- *Engine state.* `attach::ATTACHED` (which database a thread has attached: two declarations, one for the loom/shuttle builds), `cancelled`, `sync::{ID, NO}` (the thread id and its numbered lease),
  `execute::CHILDREN_NANOS` (timing of the children of the running query, a counter kept by side effect), `execute.rs:1874` (not read), `statistics::CALLED_FROM` (the call site of the next read, for a
  diagnostic), `maybe_changed_after::RUNS_NOTHING: Cell<bool>` (an ambient flag that changes what a verification does: a mode that should be the type of the verifier). Not read in depth yet; each is to be
  assigned a custody (a field of the `Local`, a token, or removed) as the locks are.
- *Locks and one-shot cells, by the same rule.* `Mutex` 97, `RwLock` 20, `OnceLock` 35, `Condvar` 11, `parking_lot` (counts as of 2026-12): each to be assigned the states it conflates and the custody that replaces it.

**Order, restated bottom-up.** (1) The persistence traversal with an explicit typed context (handles written with their owner; pins, failure, stamps, blob choice, saved sets, written ids and the describer flag
become values that the traversal carries); this is what lets a handle name its owner and unblocks the id spaces. (2) The engine-state cells and the lock census, each by states-as-types. (3) Then
per-ingredient id spaces, the table header and `OwnedPages`. The arm commit (`e1abcb07`) stands; what was built on top of it in the working tree (owners of keys from `struct_indices[arm]`) waits.

**Floor 1, read (2027-01-01): `Persist` already is the typed traversal; the gap is what still goes through plain serde and ambience.** `src/persist.rs`: `Persist::save(&self, &RowWriter, S)` / `load(&RowReader, D)` is "serde's two traits with the context in the call",
with `Saving`/`Loading` carrying it through containers and `Serde<T>` as the fallback for types that name no rows; the output of a persisted query is `Persist` (the macros choose `SaveByPersist`/`SaveBySerde`). What is **not** on it: (a) the *handles* (the macros
emit `impl Serialize for $Struct` that writes `AsId::as_id(self)` and `impl Deserialize` that reads an `Id` and asks `Restoring::current()`); (b) the fields of the salsa-owned formats (`SerializeFields`/`DeserializeFields` of input, tracked and interned
structs), which are plain serde over the user's field types; (c) the salsa-owned wire types (stamps, sets, errors, blobs). Each ambient cell by **who reads it**, which says how it becomes a value:
- *Between salsa's own types only (these become fields or seeds of salsa's own serializers, no user type is involved):* `stamps::RESTORED` (set in four restore entries of `database.rs`; read by the interned `DeserializeFields` and `function/memo.rs`: carry the
  save's revision in the restore's context value); `blob::{WRITING, READING}` (set in `database.rs`/`blob.rs`, read inside `blob.rs`: the choice is a field of the entry writer/reader, and a two-state type `Blobs`/`Inline`, not `Option<bool>`); `blob::{ENTRY, VALUE}` (reused
  scratch buffers: owned by the writer context as a buffer it lends, not taken and put back from a cell); `flatten::SAVED_SETS` (installed per ingredient, read while the memo values of that ingredient are decoded: the decoding context of the ingredient);
  `keyed::DESCRIBING` + `DESCRIBER_EXECUTIONS` (a describer running is the type of the verifier the query runs under, so the execute path is told and there is nothing to ask); `restore::{FAILURE, DECODING}` (the typed restore failure that serde's
  `Display`-only error cannot carry: the restore's `Deserializer` is salsa's adapter over the format's, so its error type carries the kind, and the context is the adapter).
- *Across user code (the handles in user values and fields):* `variants::WRITTEN` (ids said by `Serialize for Id`), `restoring::DECODING` (the evidence `Restoring`), `restoring::{PINNED, ANY_PINNED}` (pinned links noted by `Pinned`'s `Deserialize`). These cannot be fixed
  by a field, because a user's derived serde passes nothing down. They become the methods of `Persist` that a handle implements: `save` writes `(owner, id)` with the owner that the writer context knows, `load` reads it with the `RowReader` that **is** the evidence
  that a restore is running (so `Restoring` is a borrow of the reader, not a thread fact), and a value **reports the handles it holds** by a typed visit (`Persist::held(&self, &mut impl Holds)`), so `ids_written` is a return and not a capture of bytes; a load that meets
  a pinned link returns it in the value's `Loaded` report and the restore takes the pins from that, so `PINNED` and `ANY_PINNED` are not kept. The fields of a struct are `Persist` like outputs (the `SaveByPersist`/`SaveBySerde` choice already exists for outputs).
- *Order inside floor 1:* first the salsa-owned ones (each is small and closes a cell for good, and none needs a user type to change); then the handle `Persist` with the visit; last the `Serialize for Id` and `Restoring::current` are deleted, which is the test that no ambient path is left.
  **Forbidden at the end:** `thread_local!` and process-global atomics under `src/persist*`, `restore*`, `restoring*`, `stamps*`, `blob*`, `variants*`, `flatten*`, `keyed*`; checked by a grep that the plan end runs.

**Requirement (user, 2027-01-01): where the API is exposed to the user, it includes the proofs.** Internally every state transition is already an exchange in theory (tokens given, tokens taken); the
requirement is that the exchange does not stop at the crate edge. For persistence: a save returns the proof of what it saved (which ingredients, at which revision, in which `Form`), not `()`; a restore returns a
`Restored` proof that carries the frame it ran under (the revision it restored to, the form, the pins it took) and is what the caller passes to anything that is only valid after a restore; a handle that a restore made is
a `Restored<Handle>` (the value and the evidence together), and a handle read from a live session is the session's `Branded` key, so a function that takes a handle says which of the two it needs, in its type; the
context types of the traversal (`Persist`'s writer and reader) are public, documented, and are what a user's own `Persist` impl receives, so a user composes guarantees the way the engine does and does not revalidate.
A public function that returns a bare value where it could return a value with its proof is a defect to list in the API audit at plan end. This also settles the handle encoding: `Persist::load` for a handle **returns the
handle with its evidence**, so `Restoring::current()` (which returned `Option<evidence>` from a thread) has no replacement that is not a parameter.

**Floor 1, slice A built (2027-01-01).** `stamps::RESTORED` and `blob::{WRITING, READING}` are gone. A restore runs under a `restore::Frame { saved_at, form }` made from the header of the state and given to each ingredient in
`zalsa::Decoding` (`frame()`); a save gives each ingredient the `blob::Form` (`Blobs` | `Fields`, a type and not an `Option<bool>`) as an argument of `Ingredient::serialize`/`serialize_with_errors` (public, exported in
`plumbing`). The memo decode is a seed (`SavedMemo`) that is told the revision a memo saved as current is current as of: the state's for a restore, the first revision for a kept result decoded when it is looked at (which
the cell answered `None` for, so nothing changes). The reads that panicked (`blob::reading()`'s `expect`) are gone with the cell. Still ambient in the blob module: the two scratch buffers (`ENTRY`, `VALUE`).

**Floor 1, slice A2 built (2027-01-01).** The scratch buffers (`ENTRY`, `VALUE`) belong to the save: `blob::Writer` (form and entry buffer) is made by each ingredient's save, and a memo is written in two steps (`MappedMemo::encode`
lends the save's scratch and gives an `EncodedMemo`, the only memo that is serialized). `flatten::SAVED_SETS` is gone: the revisions of a saved memo are `SavedRevisions`, and `resolve(table)` takes the `Option<SavedSets>` the ingredient
installed. **Left on the salsa-owned side, each needing a design and not a move:** `keyed::DESCRIBING` + `DESCRIBER_EXECUTIONS` (a describer gets a `Session` and the check counts the queries it runs; the type-level answer is a describer
session that cannot run a query, which changes `describe_keys`' public signature: to be designed with the session roles) and `restore::{FAILURE, DECODING}` (typed failures cross serde's `Display`-only `Error::custom`; the answer is
the adapter's own error type carrying the kind, with the salsa-owned visitors bounded by it; the plain `Deserialize` impls of salsa's wire types (`Durability`, the contribution snapshot) have to become seeds for it).

**Handles through `Persist` (design, 2027-01-01; built in steps, serde for handles removed last).** `Persist` gains `held(&self, &mut impl Holds)`, a required method (a default would silently miss handles), where `Holds` says `handle(id)` and `pinned(id)`:
containers forward, primitives hold nothing, `Serde<T>` holds nothing (a serde type cannot hold a handle once handles have no serde impls, which the compiler then enforces), `derive(Persist)` visits each field that is not `#[persist(serde)]`.
A handle (`$Struct` of input/tracked/interned, a supertype, `Detached`, `Keyed`, `Pinned`) is `Persist`: `save` writes the id as today (the format does not change at this step), `held` says it, `load` takes the evidence from the reader
(`RowReader::evidence()`), which replaces `Restoring::current()`. `variants::ids_written` becomes a visit of the value by a collector (no capture of what serialize writes), and the pins an interned value's fields hold are found by a visit of the loaded
fields and kept by the ingredient, so `PINNED`/`ANY_PINNED` go. The fields of salsa structs and the arguments of a query are written by the same dispatch as outputs (per field: `Persist` where it is, serde where it is not), so a field that holds a
handle through a user struct needs `derive(Persist)` on that struct. Steps: (1) `Holds`, `held`, the derive, the dispatch and `RowReader::evidence`, additive; (2) `Persist` for the handles; (3) fields and arguments by dispatch, the `persist(serialize = .., deserialize = ..)`
functions take the rows; (4) the collector and the pins by visit; (5) migrate the types in tests that hold handles through serde, then delete `Serialize`/`Deserialize` for handles, `said_id`, `Restoring::current`, the three cells. The evidence a
reader gives is a value of the reader, so it is not a thread fact; that a reader made outside a restore (`RowReader::of_table`, for tests of a value's own round trip) gives it too is to be narrowed to the type (`Persist::load` over a reader that
says which) after the cells are gone.

**Status 2027-01-01: steps 1 to 5 are done.** The fields of an input, tracked or interned struct and the interned arguments of a query are written as the tuple of the parts, each part by its mode (`Persist` where its type is, serde's where it is not), through the
reader and writer the ingredient makes (a struct names no rows: the writer and the reader are of none). The value of an entry is a seed (`persist::saved_value!`) that reads both the array and the map forms. The slots a value holds are found by `Persist::held`: `variants::Written`
replaces the write-side cell, and the pins of an interned value are found by a visit of its loaded fields (`Pins`). `said_id`, `restoring::{DECODING, PINNED, ANY_PINNED}`, `Restoring::current`, and the serde impls of every handle are deleted; the three test types that held a handle through
serde derive `Persist` (`#[persist(serde)]` on the parts that name no rows). A custom `persist(serialize = .., deserialize = ..)` function takes the rows (`persist_options` compile-fail cases use shaped functions). What is left of floor 1: the describer cells.

**Status 2027-01-01 (later): restore failures are values.** `restore::{FAILURE, DECODING}` are deleted. What a state refuses (a saved slot in no page, a second singleton, a durability that is none, a dependency table that is malformed) is a `Refusal` (one boxed pointer, held in `error_sizes`), and the reads of a restore return `Restored<T> = Result<T, Refusal>` as the value of the visitor or seed, inside serde's own `Result` whose `Err` is only the format failing: a refusal crosses the deserializer it is read through as what it is, and not as text. A visitor that refuses leaves the entries that are left of its map or sequence for the format to skip (`draining_map`, `draining_seq`), as a format checks that it read a map to its end. A plain `Deserialize` that validated (`Durability`, `QueryEdge`, `ContributionSnapshot`) is the type of what a state says, and the value that is checked is made where the value that holds it is made: `SavedDurability::restore`, `QueryEdge::check_saved` (in `DetachedOrigin::from_saved` and `SavedSets::install`), `SavedSnapshot::restore`; the input's durabilities are `DurabilitiesOfAState`. The legacy `PersistenceExt::{deserialize, restore_segment}` say a refusal as text (`Refusal::into_error`); the typed `try_*` keep it. The context of a restore (`RestoreContext`) is its call site and nothing else.
**Status 2027-01-01 (last of the cells): the describer runs nothing, by its type.** `keyed::{DESCRIBING, DESCRIBER_EXECUTIONS}`, `said_if_describing` and `salsa::describer_executions` are deleted. `describe_keys` gives its function a `Session<.., Reading>`, a third role beside `Owns` and `Member` whose `Standing` is `Beneath`; asking for a query (`in_session` of a tracked function) is bounded by the sealed trait `Asks`, which `Owns` and `Member` have and `Reading` does not, so a describer that asks is a compile error (`tests/compile-fail/a_describer_asks_for_no_query`), where it had been a counter that was read after the fact. Field reads and `unrecorded` are generic over the role and work as before.
**Status 2027-01-01 (floor 1 closed): the format's error is carried by type.** The adapter that kept a format's concrete error (so that a reader's `io::Error` and its source survive the visitors) kept it in a `RefCell` per boundary and put a placeholder message in its place. It now gives the code that reads a state a `Captured<E>` error: `Format(E)` (the format's own error, a value) or `Said(String)` (what the reader said with `Error::custom`); it goes back to `E` at each edge, whole if it was the format's. Code that passes an error on with `?` keeps it as it was; code that turns one into text (`map_err(Error::custom)`) has made it text, which the cell had hidden (`Fields::deserialize` of the persisted structs did, for no reason, and does not). **Floor 1 is closed: no `thread_local!`, process-global atomic or cell is left under the persistence modules except the diagnostic counters (`variants::{DECODED, ENCODED, MARKED}`, `keyed::{READS, TOUCHES}`), `flatten::SHARED_SETS`, `set_table::PACKING`, `rows::WRITING_ENABLED` and `rows::NONE`, which are floor 2's census.**

**Floor 2, first cell (2027-01-01): `maybe_changed_after::RUNS_NOTHING` is a value of the `Local`.** Whether a verification takes what it could only show current by running a query as changed (a save's walk of restored memos, the comparison that keeps variants) was a thread-local flag, set around a closure by a guard and read deep in the verification, which applied to any database handle on the thread and was left set by an unwind only if the guard was skipped. It is `Walk` (`Runs` | `Reads`), a field of `Local` and of the frame guard, copied by every way a `Local` is lent or made from another and changed only by `Local::reborrow_reading`, which lends the same state for less and reading. The walk of a handle is not the walk of another, and a walk that ends leaves nothing behind. It was a value and not yet a type: making the verifier generic over it duplicates the verification code per mode (the `.text` the cold-code split won back). It became a type the same day, for the guarantee, and the code-size cost is the measurement at plan end (see the audit, item 1).
**Floor 2, cells two and three (2027-01-01): the timing of children and the flatten scratch are fields of the handle's state.** `execute::{CHILDREN_NANOS, CHILDREN_CPU_NANOS, CHILDREN_RUN}` (three cells, one fact: what the queries started by the running one have taken) are `Children`, a field of `DbLocal` that `TimedRun::begin` takes and `say` exchanges for the parent's total; `execute::FLATTEN_MAPS` (a per-thread pool of two sets) is `FlattenScratch`, a field of `DbLocal` that `ActiveQueryGuard::take_flatten_scratch` lends to the flattening and `DetachedQuery::complete` gives back, emptied. Both are exclusive state passed by the `Local`, not cells any code on the thread can name.
**Floor 2, cell four (2027-01-01): the sets a restore shares are the storage's own.** `flatten::SHARED_SETS` (a process-global `RwLock` of weak references, numbering every restored set of every database of the process in one sequence, read by six places that panicked if a set was gone) duplicated `Zalsa::restored_dependency_sets`, the list that owns them. A set is now named by its place in that list: `SavedSets::install` numbers from the list's length, `Zalsa::restored_set(id)` is the one read (an `Option`: a storage that does not have a set says nothing of it, and what read it is changed or unseen, where it panicked), and `Zalsa::sets_of(table)` is the slice a table installed. A number of one storage names nothing of another, there is no lock, and a process that restores many times does not run out of set numbers. `Known`'s and the answers' keys stay as they were, being per storage already.
**Floor 2, cell five (2027-01-01): a writer with no table has none.** `rows::NONE` (a process-global `OnceLock` holding an empty table so that a `RowWriter` always had one, beside an `enabled` flag that said whether it was used) is gone: `RowWriter` holds `Option<&RowTable>`, which is `None` for a save with no table and for one that turned rows off, and the three operations that need a table ask for it.
**Floor 2, what is left after these (read 2027-01-01, not started).** Measurement switches that are process-global atomics and belong to the options of a save when the public save is redone with its proofs: `rows::set_writing` (`WRITING_ENABLED`; a save with no table is already a save that writes in full, so it is the save's choice of table), `set_table::set_packing` (`PACKING`; used by `benches/restore_sets.rs` and only to compare encodings of one state), and the diagnostic counters `variants::{DECODED, ENCODED, MARKED}`, `keyed::{READS, TOUCHES}`. Interior mutability on a value that is lent shared: `RowWriter::decided: RefCell<Decisions>`, which serde imposes: a value is written by `Serialize::serialize(&self, ..)`, and what a wrapper that carries the writer through a serde traversal is given is `&self`, so a writer that is exclusive cannot go through it. The typed answer is a traversal that salsa owns end to end (a `Persist::save` that is given a salsa sink and not serde's `Serializer`), which is a design of its own and not a change of this trait. Locks: the census above.
**The cluster that stays, to be designed together: thread identity.** `attach::ATTACHED` (which storage the thread runs), `cancelled::LATCH` (cancellations raised on the thread, so that a session learns that a session nested inside it, opened with another `Outside` on the same thread, was cancelled: `a_cancelled_session_inside_a_session_cancels_the_one_around_it`), and `sync::{ID, NO}` with the global `THREAD_NUMBERS` mutex (a task is a thread, and a claim held by the same thread is a cycle, not a wait) all stand for one fact: *which thread is running, and which sessions are open on it*. Moving any one into the state of a handle changes what nesting means (two handles on one thread would be two tasks, and a nested session that waits on its outer's claim would block on itself instead of being told of a cycle), so the answer is a typed thread token that opening a session takes from the one that is open, and nesting made explicit in the type; that is a design of the session API and is not started. `statistics` (per-site and per-reader counters, global atomics, a `Mutex`) is a diagnostic subsystem behind its feature and is to be made a value of the storage as a piece of its own.

#### Type-safety audit (2027-01-01, asked by the user: where are proofs dropped, guarantees missing, what are the states, what are the red flags)

**Rule for this list: nothing here is done until it is struck through with the commit that did it. A cell that is moved from a thread-local to a field and keeps its "set here, read there" shape is not done; it is a cell in a better place.** (Correction of my own practice, same day: I removed thread-locals that were easy, labelled the ones that needed a design "a cluster to design", and wrote the label into the plan as if it were a conclusion. The goal was to remove every thread-local; it is restated here and is not finished while `thread_local!` is in `src/`.)

*Proofs dropped (each is a token that is made, then thrown away, and later re-asked as a check):*
1. ~~`Walk` (`Runs`|`Reads`) is a value on `Local`, read by `if runs_nothing`.~~ **Done 2027-01-01.** `Local` has a parameter `W: Walks` (`Runs` | `Reads`, default `Runs`), `Walking<W>`/`Survey` are the lent forms, and the `Reading` session role carries `Walk = Reads` while `Asks` (the roles that may ask for a query: `Owns`, `Member`) implies `Walk = Runs`, so `Query` and the running operations (`fetch`, `in_session`, `specify`, `push_query`) are bounded on `Asks` and a reading walk cannot reach them. The two exchanges that cross are `Walks::running_claim` (a `Claim<Reads>` gives no `Claim<Runs>`, so a walk that reads cannot execute: the verifier takes the memo as changed at that point) and `Walks::running` (the give-back into an empty slot). Read and note helpers (`field_in`, `intern_id`, `report_open`, `retain_for_query`, `current_query_inputs`, `Backtrace::capture`, `ClaimedOutputs`) are generic over the walk, and output reads hold a `Held` (the proof that a claim is held, with no walk in it). Describers and the persistence keep/verify paths take a `Survey`. *Cost to measure at plan end:* the verification chain (`maybe_changed_after`, `verify`, `deep_verify_*`) is now monomorphized over `W`, which the flag avoided; compare `.text` and the verify-hot instruction counts with the cold-code split numbers before calling it settled.
2. `RestoredSetId` is a bare number inside `QueryEdge`. `SavedSets::install` proves the ranges, then `Zalsa::restored_set(id) -> Option` re-asks at six readers and `sets_of` falls back to `unwrap_or_default`. The proof is the id being of this storage and in range: brand the id to its storage, or have the edge carry the set, and delete the `Option`s.
3. `QueryEdge` is a tagged integer whose kind is recovered by `.kind()` at each reader (set, watermark, summary, input, output). The variants exist by convention; they should be types (or one enum with its payload) so that a reader that handles sets is given sets.
4. A restore returns `Restored<T> = Result<T, Refusal>` with nothing that says what was restored (revision, `Form`, pins, which ingredients); a save returns stats. **Plank P1 of the watershed (2027-01-01, buildable now):** the restore is a machine, not `Option<Zalsa>` and a `usize` of segments done: `Staged → Decoded → Sealed`, with the river (which the header says before the first segment) installed first, `check_decoded_memos` (today `Result<(), _>`, which drops the proof that every decoded memo's input was checked) giving the `Sealed`, and both doors (`try_deserialize`, `RestoreTransaction::commit`) reaching `commit_restore` through it; what was restored is handed to the caller as the proof this item asks for. The universes of the watershed are mapped at the seal. **P1, step 1 done (2027-01-01), and it found a defect:** a restore was finished by hand at each of its doors (`deserialize`, `try_deserialize`, `finish_segments`, `RestoreTransaction::commit`), each with its own subset of {install the runtime's revisions, take the pins, mark the ingredients restored}, and `RestoreTransaction::commit` took **no pins**: a pinned slot of a transactionally restored state could be reused (the debug assertion `a pinned slot of `Child` is not retained` fired in `a_pin_is_restored_in_a_transaction`, the repro written first; in release the slot is silently reusable). Now `zalsa::Decoded<Z>` (every segment decoded; made by each door where it knows its state is over) is turned into `zalsa::Sealed<Z>` by the one `Decoded::seal(runtime)`, which installs the runtime, takes the pins and marks the ingredients, in that order; `commit_restore` takes only a `Sealed`, and the decode of a whole state (`DeserializeDatabase`) gives the runtime it read to the door instead of applying it. One change of behaviour: the in-place `deserialize` now marks the ingredients restored, as every other door did. **P1, step 2 done (2027-01-01, the tower rule: CLAUDE.md "Tower Analogy", user: the user, jung included, is the top floor, so every floor passes along every proof it has, used or not).** My step 1 dropped the seal's result with `let _ =` at the two in-place doors and every door still returned `()`. Now `Decoded::seal` gives `(Sealed, Restoration)` and every door (`deserialize`, `try_deserialize`, `finish_segments`, `RestoreTransaction::commit`) gives the `Restoration` (`salsa::Restoration`: the revision the state was saved at, the pins taken, the sets restored; only `seal` makes one). A test asserts that all six doors of `tests/salsa_accumulator_reuse.rs` say the revision the storage is at. **Rule for user-facing API changes (user, 2027-01-01): a change is good when it hands the caller a proof or passes along what the floor learned, even if it breaks source (a breaking change that gives a proof is welcome); bad when it consumes a proof and returns `()`, a `bool`, an `Option` or a bare number, even if it is compatible.** RA/Cordial at the next pin: callers that end a function with one of these doors need `.map(|_| ())` or to keep the `Restoration`. **P4, inputs first, done (2027-01-02): an input's write is an exchange that gives back what it raised.** The setter is obtained as `Result<impl Setter, NeverChanges>`: `IngredientImpl::writable(tag, field)` reads the field's durability once and gives `Writable` (the ingredient held exclusively, the tag, the field, and a `Changeable`: a durability that is not `NEVER_CHANGE`, made only by `Durability::changeable`, with `Changeable::{LOW, MEDIUM, HIGH}`). `Writable::write(runtime, now: CurrentRevision, durability, f)` replaces `set_field`, stores `now.revision()` in the field's stamp (no bare `runtime.current_revision()`), raises the river through `Runtime::report_tracked_write(Changeable, CurrentRevision) -> Raised`, and gives `Written<T>` (`previous()`, `into_previous()`, `revision()`, `durability()`, `raised()`). `Setter::to` returns `Written<FieldTy>`; the value it used to return is `into_previous()`. `CurrentRevision` for a write is given by the exchange that begins the revision (`Zalsa::jar_and_runtime_mut` now returns it with the ingredients and the runtime, and the macro's `ingredient_mut` passes it on): a first try minted it before that call and every write stamped the previous revision, which `durable_to_less_durable` caught. `Database::synthetic_write` takes a `Changeable` and returns `Raised`. Two panics are gone (`set_field`'s assert and `report_tracked_write`'s "never-changing inputs cannot be mutated"): a write that is refused is `NeverChanges` (a unit, in `error_sizes.rs`), at the door, before the value is moved. The LOW skip (`if != MIN`) is gone too: the fill of levels `1..=0` is empty. Tests: `tests/salsa_written.rs` (new: previous value and revision, which levels a write raised is the old durability not the new, frozen is refused and nothing is written, synthetic write says what it raised); `never_change_input_cannot_be_mutated` asserts the refusal; 737 call sites gained `.unwrap()` (the compiler's spans drove it), 52 `synthetic_write` callers take `Changeable`. Two trybuild outputs were blessed for a type path that prints as `salsa::Made` (drift of the toolchain, not of this change). **For RA and Cordial at the next pin:** every `X::set_f(..)` is `Result<impl Setter, NeverChanges>` (propagate or unwrap); `.to(v)` gives `Written` (use `.into_previous()` for the old value); `synthetic_write` takes `salsa::Changeable::LOW` and the like. **Left of P4:** tracked fields' `publish` (the same exchange under the claim), and the crests (they arrive with the landscape, which takes this exchange's `Raised` as its argument).

**P5, first piece (2027-01-02): verifying a memo gives the proof, not a bool.** `memo::Verified<'h, Db>` is the proof that a header is current in this revision: made only by `MemoHeader::stamp` (which now gives it, and is still the one way a check's `Shown` becomes a stamp) and by `MemoHeader::verified_now` (stamped already; the constructor checks). `ShallowUpdate::Verified` holds it, and `ShallowUpdate::into_verified(zalsa, key)` is the exchange from a shallow check (it stamps a `HigherDurability`, and answers `None` for `No`, which is the deep check's). `Unchanged::stamp`, `shallow_verify_final_memo`, `verify_header`, `verified`, `verified_and_read`, `verify_memo` and `deep_verify_memo` give `Option<Verified<'h>>` where they gave `bool`/`VerifyResult`, and `Settled::verified_by` takes `impl for<'h> FnOnce(&'h MemoHeader) -> Option<Verified<'h>>`: a check made of a header it was not given cannot return a proof for the one it was (a fixed borrow is not any `'h`), so `Current` is made from the proof of the memo's own header, not from a bool. `maybe_changed_after` reads `changed_at` from the proof's header. Removed plain values: 6 `bool`s that stood for "verified" (`shallow_verify_final_memo`, `verify_header`, `verified`, `verified_and_read`, `verify_memo`, `ShallowUpdate::yes`). **Left of P5:** the edge-level `VerifyResult::Unchanged { accumulated }` of the `Ingredient` trait (what a reader of an edge gets), which has the keys and revisions of many kinds of ingredient and not a header; it is the boundary `Certified` shares in P6, and is designed with the mouth. 366 targeted tests pass.

**Watershed W0, the first two failing tests (2027-01-02):** in `tests/salsa_overlapping_sets.rs`, on its RA-shaped fixture (60 groups of sets sharing 150 edges, restored in a new process): `a_write_that_no_set_holds_is_answered_without_a_scan` (a write that no set holds scans no position) and `a_write_of_a_member_is_found_without_a_scan` (a write of an edge every set holds is found by the summary: today 60 positions are scanned, one walk per group). Both are `#[ignore]` with the reason, and are run with `--run-ignored all`; they fail on their assertions, for the right reason. `tests/common/process.rs` re-runs the test in the child with `--include-ignored` so an ignored test can be run through the restart harness. The other four of the design (an absent leaf is moved; a restore replaces the landscape; an input that changed stops verification before a query leaf is verified; a write of the river alone moves the watermark and no crest) need the landscape's API to be stated, and wait for it.

**Panics of the public API, first piece (2027-01-02): a second singleton is refused, not a panic.** `SingletonChoice` has `type Made<T>`: `T` for a struct that may be made any number of times, `Result<T, SingletonMade>` for a singleton, with `made(..)` to carry the refusal through a map. `new_input_slot`, `Session::create_input`, the builder's `new_in` and the struct's `new_in` give `Made<Slotted>`, so for a singleton the caller has the refusal to handle (the type does not let it be dropped: `Result` is must-use) and for any other input nothing changes. `SingletonMade` is exported, is a unit error (0 bytes in `error_sizes.rs`), and the `twice` test asserts it and that the first is still what `get_in` finds. Census before this: 14 `panic!`, 26 `expect`, 81 `unwrap`, 7 `unreachable!` outside tests in the library; now 12 `panic!`. **RA/Cordial at next pin:** a singleton's `new_in` is `Result<_, SingletonMade>`. Note left: when two sessions race, the loser has allocated its slot before the index says it lost (as it had before, when it panicked there); the slot is left. **Remaining public panics:** `Accumulator::push` outside a query (a `Query` proof exists, `push_in`; the untyped `push` takes `Local` directly), the tracked-struct `expect`s of identity reservation (claims, F1), `IdMap`/`Id::from_bits`, `table.rs:460` foreign id.

**Panics of the public API, second piece (2027-01-02):** the untyped `accumulator::IngredientImpl::push` (which panicked outside a query, and had no caller: the macro uses `push_in`, which the `Query` proof is the door of) is removed, and `Local::accumulate` is private and answers `Option`, not a `Result<(), ()>`. What is left under it is the fact that a `Local` does not say in its type that a frame is on top (`top: Option<&mut Frame>`), which is the same floor as F1: a `Local` that is a running query's should hold the frame, so `accumulate_by`'s `debug_assert` and the `with_tracked_struct_ids` `expect`s in `tracked_struct.rs` become a field access. Design that with the record machine under claims, not before.

**P2, second piece (2027-01-02): a query is a type where it is enumerated.** The page-owner question is split: `Zalsa::is_field_of_tracked_struct` is now `key_is_of_tracked_struct` (true for a field and for a query whose argument is a tracked struct, which `execute.rs` means), and the two contribution-snapshot sites, whose keys are never queries, ask `class_of(..).is_tracked()`. The directory gives the typed index: `Zalsa::functions()` and `function_at(number) -> Option<IngredientIndex<Function>>` (the door: the ingredient said it was a function). The columns of a struct hold `IngredientIndex<Function>` (`Wired::register_column`, `freeze`, `queries()`, `has_query`, and `query_at(number) -> Option<typed>` for a key that arrives untyped), so what follows is typed: `MemoReclamation::function` is total (its `Option` and `is_function()` are gone), as are `for_each_memo`, `for_each_certify_view`, `keys`, `keys_matching`, `record_replaced`, `layer_slots`, `empty_slots`, `take_created`, `invalidate`, `made_structs_changed_after`, `drop/count_values_in_memory`, `divert_kept`, the layer's `stale` list and the pending reads. Runtime `is_function()` checks removed: 6 (`Inspected::is_function` itself, `MemoReclamation::function`, `memo_slot_of`, `for_each_memo`, `forget_memos_for_inputs`, certify's and `functions()`'s filters); what is left is the keys that arrive from edges (`DatabaseKeyIndex` untyped). `ingredient_at`, `DatabaseKeyIndex::new`, `ingredient`, `dispatch_mut` and `debug_name` take any kind. **Left of P2:** typed keys of the other classes (`InputField`, `TrackedField`), `DatabaseKeyIndex<Function>` from an edge through one door (so `get`, `certify_view`, the set check need no `is_function`), `field_changed_at` as a method of the classes that have a field, the kind-typed `admit`. 446 targeted tests pass.

**P2, first piece (2027-01-02): what an ingredient is, said once.** Each ingredient says its `Class` (`Ingredient::class`, required: `Query`, `InputField`, `TrackedField`, `TrackedStruct`, `Interned`, `Keyed`, `Other`), and the storage holds them by index in a `Directory` made when it is (`Zalsa::class_of(index)`, which answers `Class::Absent` for a number that names none: absent is its own class, never a revision, L5). It is a field of `Zalsa` and not of `Store`: a restore replaces what the ingredients hold and not which there are. Consumers that asked the ingredient at every check (`is_function()`, a visit; `is_field_of_tracked_struct(key)`, a look at the page owner of the key) ask the table: the set check's pass classification (`flatten.rs`, which had both per edge per pass), `certify`'s `kind_of` (its own cache is gone), the unchanged-edge probe, the scalar-reads `is_query`, and the contribution snapshot's query/read split. **Not converted, on purpose:** `is_field_of_tracked_struct` is true for a *query keyed on a tracked struct* too (the owner of the page of its key), so `execute.rs`'s scalar-key check and `contribution_snapshot`'s owned-field skips keep it until their meaning is split into two questions (is it a field / is its key a tracked struct's). **Left of P2:** typed indices per class (`IngredientIndex<InputField>` etc., which the door would give), `field_changed_at` as a method of the classes that have a field (it is an `Option` on every ingredient), the kind-typed `admit` for a number from a file, and the `is_function()` sites that also need `is_persistable()` (they keep `ingredient_at`). Test: `leaf::tests::the_directory_has_what_each_ingredient_says_at_the_index_it_has`; 437 targeted tests pass.

**P4, tracked fields, first piece (2027-01-02): updating a tracked struct says what it did.** `Configuration::update_fields` returned a `bool` (identity changed), and the caller then learned whether the saved state changed by counting the stamps that equal `changed_at` before and after (`stamped_at`, two loops over the fields, for a fact the update had when it stored each stamp). It returns `Updated` now (`identity_changed()`, `stamps_moved()`), built by `Updated::stamp(&AtomicRevision, to)`, which is the only place a tracked field's stamp is stored by an update and counts it when it is not what it was; the caller's lower-durability restamp goes through it too. `stamped_at` is gone. Behaviour is the same (330 tests over tracked structs, saves and restores), and a unit test holds the counting. **Left of the tracked half of P4:** `Claim::publish` (an `expect` on the stamp's exchange, and `UnsafeCell` under `Protected`) and `advance_generation().expect(..)` are the claim's and wait for the record machine under claims (F1), where `publish` gives what it raised.

**P1, step 3 done (2027-01-01): the transaction is a chain of exchanges.** `RestoreTransaction::step(self)` gives `RestoreStep::Segment(ExpectedSegment)` (the right to restore the segment the manifest says is next, whose `index()` the caller uses to find the bytes; `restore(self, de)` gives the transaction back, and a failure or a panic drops it, so nothing is left to commit) or `RestoreStep::Complete(CompleteRestore)` (the manifest is exhausted; `commit(self) -> Restoration`, which cannot fail). `Option<Zalsa>` and `next: usize` are gone, and with them the four errors that stood for states the types now cannot be in: `RestoreStateError::{UnexpectedSegment, ExtraSegment, MissingSegment, Aborted}` (breaking, and it gives callers proofs). The container's `restore` walks the manifest and returns `(RestoreStats, Restoration)`; a file with a segment the manifest does not name, or without one it does, is a `ContainerError::Format`. **For RA and Cordial at the next pin:** `begin_restore` callers change from `restore_segment(index, ..)`/`commit()` to the `step` loop (`tests/common/transaction.rs::drive` is the shape); `SavedFile::restore` gives a pair; `deserialize`/`try_deserialize`/`finish_segments` give a `Restoration` (tail-position callers need `.map(|_| ())`); `keyed::counts()` etc. as before. **P1 left:** `check_decoded_memos` gives a proof (today `Result<(), _>`); the restore returns what it restored (this item's own ask); the transaction's `Option<Zalsa>` and `next: usize` as states; the `Universe<Saved> → Checked` split of `SavedSets::install`; the in-place doors (`deserialize`, `restore_segment`) are not atomic and are kept for the callers that use them; and the universes of the watershed are mapped in `seal`, after the runtime. Restored handles carry `RowReader::evidence()` that any reader can make (`of_table`), which is not evidence of a restore. API audit: save returns a proof of what was saved; restore returns the frame it ran under.
5. `set_writing`, `set_packing`, `rows::set_writing`: process-global toggles that change what a save writes; they should be options of the save, carried in its `Form`/context.
6. Ids: `Id` carries a shape (`Id<K>`) but a `DatabaseKeyIndex` is (ingredient number, key) and is checked at the ingredient (`admit_ingredient`, `Keyed::find`); the table header still answers owner questions that the key should carry (floor 3).
7. `Captured::Said(String)`, `Refusal::read(Box<dyn Error>)`: strings and boxed errors at the parse boundary are acceptable only there; check that none reaches the user as the only information.

*Guarantees missing:*
1. ~~**Which task runs** is held by `attach::ATTACHED` panicking mid-query, `cancelled::LATCH` (a thread-local counter) and `sync::{ID, NO}` with the global `THREAD_NUMBERS` mutex.~~ **Done 2027-01-01** (two commits): the task is a lease the storage gives a root session (`src/task.rs`) and a `Task` the `Local` carries; the cancellation latch is `DbLocal.raised` (`cancelled::Raised`, read with a `Mark`); a root session ends the request to cancel (`cancelled::Ends`); `Session::nested(&mut self, &mut Outside, job)` is the exchange that opens a session inside another: it runs as the outer's task and gives what it raised to the outer. `attach`, `attach_allow_change`, `Database::attach` and `attach.rs` are deleted; the test that asserted "Cannot change database mid-query" is gone with the panic.
2. **What is left dynamic, stated.** A session opened on an `Outside` with `Outside::session` inside a running session is a root: a task of its own, whatever thread it is on. It cannot see a claim that the session around it holds, so if it asks for a query that the outer session's *query* has claimed and not released, its thread waits for itself. A job is not inside a query (it holds no claim between its asks), and a query is not given an `Outside`, so this takes a deliberate smuggling of an `Outside` into a query body (a `Mutex<Outside>` in the database). The typed answer is `nested`; the OS thread cannot be made part of the types, so nothing rejects the smuggled case. Nothing in the engine checks for it any more (it used to by panicking on a second handle and by treating one thread as one task).
3. ~~Statistics are process-global: one storage's counters are another's.~~ **Done 2027-01-01 (all but the two save-side notes, below).** `Statistics` is a field of `DbLocal` (plain numbers: the state is exclusive), counted by `Local::note_fetch_hit`/`statistics_mut()` at the fetch, execute, deep-verify, read, stale and set-check sites, read with `Outside::statistics()` and added across handles with `+=`; what is counted under the exclusive access that changes a storage (revisions started, input writes, the last forget, the edges a decode gave) is `statistics::Exclusive`, a field of `Runtime` written through `&mut`, read with `revisions_started(&db)`, `input_writes(&db)`, `last_forgotten(&db)`, `edges_expanded(&db)`. The `NAMES` registry, ~25 atomics, the 4M-slot reader table and six `Mutex`/`LazyLock` maps are gone; the counts by ingredient are named at the reading from the storage's own jars. `add_read*` return a `Recorded` that the `Local` counts. *Left:* `LAST_BREADTH` and `LAST_SAVE_PHASES` (two `Mutex<Vec>` read by `flatten_breadth` and `save_phases`) are process-global diagnostics of a save, and exist only with `statistics` + `persistence` now (`save_phases` is no longer in every persistence build); they leave with the save returning a report (API audit, item 7), since a save is `&self` serialization and has no exclusive place to count in. *RA at the next pin:* `fetches_by_ingredient`, `hits_by_reader`, `reads_by_ingredient`, `hits_by_site` (analysis_stats.rs) are now `outside.statistics().<reading>(&db)`, and `save_phases` (saved_database.rs) needs `salsa-statistics` on. *Original design, for the record:* counters are plain fields of the state a session runs on (no atomics, no locks: the state is exclusive), read with `Outside::statistics()` and summed by the host (`AddAssign`); counts by ingredient are named at the reading by the storage's own ingredient list (no `NAMES` registry); the `last_*` results (`last_forgotten`, `flatten_breadth`, `save_phases`) are returned by the operation that made them; `revisions_started` is the revision number; input writes are counted under the exclusive access that writes. `save_phases` is not even behind the `statistics` feature: it is a global `Mutex<Vec>` in every persistence build.
4. Restore validation of the page/slot header (floor 3): owners are recovered from the table header rather than written.

*States and exchanges of the attachment (the machine):*
```
Outside (idle)
  --Outside::session / root-->  Root session    holds Lease(Task), the cancel epoch, Local (right to run)
  --Session::nested(&mut outer, &mut other)-->   Nested session  borrows the outer's Task; its raised cancellations are given to the outer when it ends
Root session --end--> idle     gives the Lease back, resets the token (only the root does)
Local --reborrow_reading--> Local<Reading>        cannot ask for a query (`Asks`)
Query (Owns|Member)                                       the roles that run
```
Exchanges: a claim is taken with the `Task` of the `Local` it is taken on (no `this_task()`); the latch is the epoch of the root and is passed up by `nested`; `attach`, `attach_allow_change` and `Database::attach` are deleted (the `Local` is the proof of attachment; debug prints already say indices without a database).

*Antipattern census (read 2027-01-01, `src/`, counts include in-file unit tests):* ~~`thread_local!` 6~~ **0** (2027-01-01: attach, cancelled, sync and statistics `CALLED_FROM` are gone; the call site a tracked function was called from is `DbLocal.called_from`, said by `Session::note_site`); `Mutex` 74; `RwLock` 10; `OnceLock`/`LazyLock` 45; `Condvar` 13; process-global atomics 31 (about 25 in `statistics`); `RefCell` 3; `unsafe` 23 (interned 8, tracked_struct/protected 6); `unwrap`/`expect` 352; panic-family 60 (zalsa_local 15, tracked_struct 12, table/column 7, table 5); `dyn` 28. Process-global mutable statics besides statistics: `EVICTION_LABEL` (Mutex, lib.rs), `CLAIMED` (`Mutex<Option<&str>>`, database.rs, not read yet), LRU `CAPACITY_CAP`/`LIFTED`, `tracked_struct::DEAD_READS`, `keyed::{READS, TOUCHES}`, `variants::{DECODED, ENCODED, MARKED}`, `MAX_PARALLELISM` (OnceLock).
*Other globals (item 5, 2027-01-01, first part).* How a storage saves and what its LRUs keep are values of the storage, changed only with the exclusive access to it, as the statistics are. `SaveShape` (`Packing`: `Packed` | `Lists`; `Rows`: `Made` | `InFull`) is a field of the store read by the save (`set_packing(&mut outside, &mut db, ..)`, `set_rows(..)`; the switches `set_packing(bool)` and `rows::set_writing` are gone, and the packing test, which switched a process and restored it, is a storage saved three ways). `function::Limits` (`cap`, `lifted`, `label`) is a field of the store, given to `EvictionPolicy::evicted` by the reset of each revision (`cap_lru_capacities`, `lift_lru_capacities`, `set_eviction_label` take `&mut Outside` and `&mut Db`); the three statics and the `Mutex<String>` are gone. Keyed touches are counted in the table of the keyed ingredient under the lock it already took (`keyed::touches(&db)`), keyed reads by the handle that made them (`Statistics::keyed_reads`); `keyed::counts()` is gone. The parallelism a table is sized by is asked of the machine where the table is made, not cached in a `OnceLock`. *RA / Cordial at the next pin:* `keyed::counts()` (cordial `segment.rs`) is `keyed::touches(&db)` and `outside.statistics().keyed_reads()` (needs `statistics`); the LRU and label setters take the handle. *Left in item 5:* `variants::DECODED`/`ENCODED`/`MARKED` (decode under `&mut` can count in `Exclusive`; the encode is a save, so it waits for the save report, item 7; `age_kept_results(&self)` returns what it marked), `tracked_struct::DEAD_READS` (counted on the read path of a slot with no session at hand: the dormant read should be a typed refusal, not a count), and `NONCE`/`CLAIMED` (storage identity: the registry of one storage per database type is a lock by design, judged with the locks in item 6).

*Locks of `zalsa.rs` read (item 6, first three, 2027-01-01).* `cutoffs: RwLock<Vec>`, `describers: RwLock<FxHashMap<Arc<dyn Fn>>>` and `chunk_plan: Mutex<FxHashMap>` were written under `&mut` (or at setup) and read by `&self`: the lock stood for nothing. They are plain fields of `Zalsa`, chosen with the exclusive access (`register_cutoff` now takes `&mut self` and the `Outside`, as `describe_keys` already did; the describer is a `Box` and not an `Arc`). **Correction of my own commit `570fb287`:** `SaveShape` and `Limits` were put in `Store`, which `commit_restore` swaps with the staged one, so a restore that replaced the state also replaced what the host had chosen (found by a test that saves after a restore: `how_a_storage_saves_is_kept_when_a_restore_replaces_its_state`); they are fields of `Zalsa` beside `cutoffs`. `spill::Swappable` (an `Arc<RwLock<Option<Arc<S>>>>` a host could set and unset while databases ran) had no user in this crate, its tests, RA or Cordial, and is deleted: a spill store is named by the database at its creation, and a host that wants another makes another storage. *Read and judged, not changed:* `set_answers: Mutex<SetAnswers>` (a cache of verdicts shared by the verifiers of one storage and replaced with the runtime on a restore: a per-handle cache must be cleared by every restore, and its `Known` bitsets are shared across the re-entrant set checks; it goes with the set ids, item 4), `save_flattener: Mutex<Option<EdgeFlattener>>` (the state of one save, kept from ingredient to ingredient: it is the save's, item 7), `SaveContext.error` (the one channel for a typed error through serde's `Display`-only `Error::custom`; leaves when a save does not go through serde's error, item 7), `describers` still holds `Box<dyn Fn>` because `Zalsa<Db: HasJars>` cannot name `Session<Db: Database>`: an associated type of the database (`HasJars::Describers`) removes it. *Item 4 is blocked on a brand:* the registry of restored sets is append-only and never shrinks, but an id is a bare number that nothing ties to its storage; the readers' `Option` is the range proof that a brand of the storage would give (the generative brand, floor 3).

*Items 2 and 3 of the proofs dropped, reasoned out (2027-01-01, at the user's request: tokens, states, exchanges, conflations).* **Conflations found.** (a) `QueryEdge` is one word for five things: an input, an output, the watermark, a set, and (in the flattener) a summary; the last three are the sentinel ingredients `MAX_INDEX` and `MAX_INDEX - 1`, so `key()` of a set or watermark returns a key that is nobody's, and every reader had to ask `is_watermark`, then `restored_set`, then go on. (b) `RestoredSetId` is a local number in a file, then a registry index in range (the proof `SavedSets::resolve` makes), then a bare number again: the proof is dropped at the door and re-asked by `Zalsa::restored_set -> Option` at six readers, each with its own fallback (`met_no_memo`, `?`, "taken as changed"). (c) `set_answers` holds two state machines in one `Mutex`: a registry that only grows, and a verdict cache that lives for one revision keyed by registry index. (d) The `Option` treats an impossible state as an answer. **What I got wrong first:** I called item 4 "blocked on the generative brand". The brand is not the proof of range (the registry only grows and only `install` mints ids; that is the range proof, by construction), and there is no at-rest storage brand anywhere in the tree to reuse: `reading.rs` says its brand is one type (`Edges`) for every storage, and the session brands of `prototypes/brand` are scoped and cannot sit in a memo. Ids at rest enter through one checked door (the nonce, `Bound::checked`). **Done:** the first exchange, `QueryEdge::dependency() -> Dependency::{Read(edge), Watermark, Set(id)}` (`flatten.rs`): the readers that branched (verification `deep_verify_edges`, certify's `blocker` and `change_of`, `flatten_memo`, the flattener's walk, `kept_origin`, the contribution/scalar reads, the exclusive `look`, the replay check) now match, and have a key only in the arm that is a read. **Left, in order:** (i) the remaining sentinel questions (`is_summary`, `is_set`, `is_watermark` at about twenty sites: flattener numbering, save names, statistics); (ii) the six `restored_set(id) -> Option` become one door (`Zalsa::set_of`), with the one fallback ("unknown: taken as changed") said once, and the store invariant (every set edge in a store's memos is below that store's registry length, which is append-only and moves with the memos in `commit_restore`) written at it; a total `get` needs either the memo to own its sets (an `Arc` per restored memo: a second pool word or an extra, which costs memory on every restored memo) or the generative brand of the pools (G5), and neither is done; (iii) ~~`set_answers` becomes a scratch of the handle valid for one `scratch_epoch`~~ **done 2027-01-01**: `SetVerdicts` is a field of the handle's `DbLocal`, in the epoch it was found in (`in_epoch`), and `Known` is a plain bitset that a set check takes out while it walks the set (`RestoredSet::next_unknown` holds nothing of it between edges) and gives back joined with what a nested check found; `Store.set_answers` (a `Mutex`) and the atomics of `Known` are gone, and `commit_restore` now ends the scratch epoch, which it did not (the scratch of the other handles of a storage was not ended by a restore; this handle's was cleared by `zalsa_commit_restore`); (iv) `SavedSets::install` returns the sets and the proof, and `sets_of` loses its `unwrap_or_default`.

*Item 4, the missing dynamic: push, not pull (2027-01-01, from the user's water image).* Everything above treats a set as something a memo *asks for* by number, and the answer as something a reader *works out* (`set_changed_after` walks, and caches what it found). The durability watermark is the counterexample already in the tree: `Runtime::report_tracked_write(&mut self, durability)` fills `revisions[1..=d]` at the write, under exclusive access, so the reader (`last_changed_revision(&self)`) has a plain, total, lock-free read and no registry, no `Option`, no cache. The water came down to the mouth before anyone asked. Sets are the same kind of thing still being done the other way: a set's input leaves could have their revision pushed at the write, and a set check over inputs would be a comparison. Reading of the design, not yet built: (a) the headwater is `SavedSets::install`, which sees every set and every leaf once, at restore, with `&mut`: it is where a reverse map (input key → positions in the lists of edges) is made, and where the id is minted by pushing the set (a typed index that only a push produces); (b) a write of an input (`&mut`) pushes its revision into the positions it is at, so a set's change over its input leaves is a max over positions that nobody walks; `Known`, `SetVerdicts` and the three passes for inputs go; (c) the leaves that are queries stay a pull, and need to: what a query says of itself is already pushed up when it is verified (its own `verified_at`/`changed_at`), and that is what the set check for them reads. Unsettled: the fan-out of a write (an input that is in the list of every function's set), the cost of the reverse map at restore, and whether the id still needs a door (the id is only ever the index of a push into this store's registry, so the nonce door at the edge of the store is the whole of it). **Designed in full in `docs/planning/watershed.md`** (2027-01-01): the strata (spring, rill, stream, river, mouth), five machines (universe headwater, the write as one exchange `Flowed`, the monotone `Crest`, the check as `Verdict` with the passes as types, restore as `Staged → Decoded → Sealed`), the tokens, the laws, and (§8, §9) the ledger of what it stands on and where it sits in this roadmap. **It is not staged above missing floor** (user, 2027-01-01: blocked elements mean it belongs in the roadmap, so that nothing is compromised): see the row 7 below and the obligations under items 0, 3 and 4.

*Not audited yet (each must be read before it is judged):* locks in `zalsa.rs` (12), `rows` shards (RwLock), `keyed` `RwLock<Table>`, `interned` (7), `function/layers` (5), `storage` (5), `spill`, `ownership`, `sieve`; the blocking wait in `custody` (Mutex + Condvar) is the one place a blocking primitive is inherent, and is to be judged as such; the 60 panic sites; the 23 `unsafe` (user: no new unsafe; audit done 2026-12-10, not redone since the floor-1 changes).

*Found by the walk change's targeted run (2027-01-01), bisected to `8296606e` (the memo column is a pool):* `salsa_owner_lifecycle::slot_reuse_detaches_old_generations_before_indexing_new_memos` compared the payloads alive with what the boundary released. Since the pool, a memo that a slot's reuse discards is buried and dropped at the next exclusive boundary (it is a write-once cell, taken out only with the pool exclusive), so its payload is alive until `retire_owned_values` drains it (`deferred_released`). The test says that now. What it leaves: between the reuse and the boundary a discarded memo's payload is held with its owner membership, as a replaced memo's always was.

*Order:* (1) the attachment machine (in progress; **done 2027-01-01:** the task lease (`src/task.rs`: lock-free numbers, `Lent` holds its task by type (`Lease` or `Task`), `Local` carries the `Task`, claims take it, `ThreadNo`, `sync::{ID, NO}` and `THREAD_NUMBERS` are gone, `WillBlockOn` says `other_task`); the latch in `DbLocal.raised`, `Session::nested`, `attach` deleted); (2) ~~`statistics` as a value of the storage~~ (done 2027-01-01; the two save-side notes wait for item 7); (3) ~~`Walk` as a role~~ (done 2027-01-01); (4) `RestoredSetId` brand and `QueryEdge` kinds; (5) the other globals (**in progress 2027-01-01**: `PACKING`, `WRITING_ENABLED`, the LRU `CAPACITY_CAP`/`LIFTED`, `EVICTION_LABEL`, keyed `READS`/`TOUCHES` and the `MAX_PARALLELISM` cache are gone, see the note after this list; left: `DECODED`/`ENCODED`/`MARKED`, `DEAD_READS`, `NONCE` and `CLAIMED`); (6) locks and panics, read one file at a time; (7) API audit (proofs in save/restore). Each is done when its cells are struck from the census above.

### The work done before the bottom was specified

The four sections that follow (the callers as evidence, the memo from the guarantees, the prototype, and its result) were done on
the way here, and they are kept: each carries a dated status that says what stands, what changed, and what was withdrawn and by
which reading. The prototype is a toy (one concrete `Memo` with a `u64` value, one query, no threads, stand-ins for the claim and
the exclusive guard), so what it shows is about the pool; nothing in it is evidence about the real types.

### The memo word as a slot of a pool: the callers as evidence, not as the spec (2026-12-31, at `eefa823e`)

**Status (2027-01-01), item by item, after the memo path was read in full (see "The memo path, as the reading established it").**
- *The callers table:* stands as evidence. Its last row (`map`, the eviction) is answered in E below.
- *A* (a memo gives its slots back explicitly, so the sweep needs a closure): **stands**, and is stronger than it was written: the
  closure exists in production as `Retire::retire(self: Box<Self>, &mut Pools)`, run by `DeletedEntries::clear(&mut, pools)` at
  `reset_for_new_revision`. The pool's sweep takes a class's give-back as that closure.
- *B* (`Expired`'s four proofs): **stands.** The first two are `&mut` of the pool and of the log's reclamation. The third
  (`by_revision`, a compare) and `SharedBox`'s `publication` go with the deferral queue, which the pool's dead stack replaces. The
  fourth is a memo that never had a name.
- *C* (`Full` is a result): **stands**, and is sharpened: `Full` is live, because growth is the keeper's alone (see "The discipline").
  What a publisher holds when none was hung is not designed.
- *D* (the entry shrinks to a word): **stands**, unmeasured. Cost is parked (user, 2027-01-01).
- *E* (eviction, the split): **(i) the split is withdrawn; (iii) is the design.** Its note is under E.

**Correction (user, 2026-12-31): the current code is not the right measure.** The table below is what today's callers do, and each
row is a place where the current design conflates two things or keeps a guarantee in a check (an in-place edit where a state
transition is meant; a memo handed around with a `Drop` that returns slots; a nonce compare where a brand is meant). It is evidence
of what the states are, **not a requirement to reproduce**: the callers change to the exchanges, and the exchanges come from the
guarantees (the section after this table). Read the table for what it shows, then the section.

What each caller of the column does today is in the left column, copied from the code; the pool's answer is on the right. It corrects two things I said before: **`take` never needs the memo by value** (it reads `&M` and drops), and **the hard
site is `map`** (an edit in place), not `take`.

| Exchange | Callers (file:line) | What it needs today | In a pool of `Once<M>` |
|---|---|---|---|
| read (the hit) | everywhere through `SlotPage::get` | `Option<&'db M>` | `word = entry.load(Acquire)`, `pool.get_at(word)`: safe; **one more dependent load than a `Box` deref, to be measured** |
| publish | `function/memo.rs:40`, `:344`, `table/memo.rs:192` | `(&'db M, Option<Displaced<M>>)`; then `SharedBox::displaced` → `RetireOnDrop` (queues on unwind too) → `ownership.supersede()`, which **reads the displaced memo's header** | `grant` → `place(memo)` → `into_word` → `entry.swap(word)` → the old word is `bury`ed; it stays readable until `sweep(&mut)`, so the read of its header works |
| take (`SlotGuardMut`) | `function.rs:1170` `take_memo_outputs` (`memo.header.stale_outputs`), `:1181` `discard_memo` (`memo.header.remove_outputs`); guards from `exclusive_guard(&Stale/WriteSlot)` (`interned.rs:806`, `tracked_struct/slot.rs:272`) and from `ingredient_and_guard_mut(&mut table)` (`function.rs:1719`, `zalsa.rs:433`, `zalsa/exclusive.rs:1071`) | a `Slotted` (the memo, its edge slots given back on drop), **used through `&M` only** | `entry.swap(0)`, `bury(word)`: read `&M` through the dead word, and the drop is the sweep |
| replace (restore) | `zalsa.rs:439`: `drop(column.replace(&mut guard, memo.into_box(), pools))` | displaced memo dropped at once | publish, then `bury` |
| **map (evict)** | `function/memo.rs:150` `evict_value_from_memo_for`, called under `ingredient_and_guard_mut(&mut table)` at `function.rs:1719` | **`&mut Memo<C>`**: `can_evict_value`, `take_spilled`, `value.take()`, `detach_if_no_ram_payload`. Its doc says it replaces the memo "with an equivalent memo that has no value": the code edits in place | **`&mut` to a `OnceLock` is `&mut Pool`, and the ingredient is borrowed shared there: see E** |

**States of a memo word (operational):** `Empty` → `Published(w)` → (`swap`) → `Published(w')` with `w` **Dead** → (`sweep(&mut pool)`) →
`Free`. `take` is `Published(w)` → `Empty`, with `w` Dead. A slot's pool cell is `Vacant` → `Granted(tag)` → `Placed` (a `Held<Stored>`)
→ `Shared` (its word is in a column) → `Dead` → `Vacant`. Those are the pool's own, already in `wishing_tree.rs`; **the word's states are
the only new ones**, and they are an `AtomicU32` whose writes all go through these exchanges.

**Five things the code says that the plan did not have:**

A. **A memo gives its edge slots back explicitly** (`Memo::give_back(pools)`, run by `Slotted`'s `Drop`), not in its own `Drop`. A pool
   whose `sweep` empties a `Once<M>` by `clear()` (`drop(self.0.take())`) drops `M` and **loses the slots its edges hold**. The sweep
   needs a form that hands each dead value to a function: `sweep_with(&mut self, f: impl FnMut(&mut T))`, and the function calls `give_back`.
   `Cell::clear(&mut self)` has no context to do it with (a second "halfway" item for the pool).

B. **`Expired` has four proofs, not one** (`delete.rs:127-180`): `of(&mut queue)` (the end of readers is an exclusive borrow),
   `of_own_log(OwnReclamation)` (the same, for what a layer logged), `by_revision(published, zalsa)` (a **compare**: `storage ==
   zalsa.nonce() && revision < zalsa.current_revision()`), and `by_never_published`. A pool's `bury` and `sweep(&mut)` is the first two.
   **The third is a check standing for a brand**: the pool's brand per storage makes the nonce compare unnecessary; *not read: what
   `Published` is stored with, or who calls `by_revision`*. The fourth is a memo that never got a word: it never is in the pool.

C. **`Full` is a `Result`**, as `Lane::grant` already has it, where `Lane::deal` aborts. A publication that cannot get a slot returns
   `Full`, and the query returns an error. The branch is `fetch-returns-result`: *not read: the error type `fetch` returns, or whether a
   memo's publication can propagate*. A `Word` names `2^28` slots (`LEN_SHIFT`, *layout not read*), which is the bound per query.

D. **The entry shrinks** from a pointer (8 bytes) to a word (4), so a page's memo array halves. *Not measured.*

E. **Eviction is the hard site, and it is a missing split.** A memo is a header (what the query verified, its edges, its revisions),
   which is always there, and a value, which is evictable. Today they are one `Box`, so evicting is `&mut` into the box. In a pool it is
   two cells: **the value is a slot of its own pool of `Once<V>` and the header names it by a word**; eviction is
   `Present(w)` → `Evicted` (swap the header's word to 0, `bury(w)`), a shared-reference operation, and re-execution publishes a new
   memo. Three ways, and none is free: (i) the split above (an extra load on the hit path, which reads the value); (ii) replace by
   an equivalent memo without the value, as the doc says (a copy of the header, with new slots for the edges); (iii) eviction under
   `&mut` to the ingredient (the policy is then run at a quiescent point, if it is not already: *not read*). **The hit path decides:
   measure (i) against a `Box` deref before choosing, with the callgrind toggle, in a bench of its own.**

   **Note (2027-01-01, after the memo path was read): (iii) is the design, (i) is withdrawn, and the hit path does not decide the
   shape at this stage (user: cost is counted after the shape is right).** What was read: the only evictors run at exclusive points
   (`reset_for_new_revision(&mut self, &mut Table, &mut Pools)` and the `OwnMemo` methods under `ExclusiveMemos`, which holds
   `&mut Zalsa`), so the "not read" in (iii) is answered: the policy is already run at a quiescent point. And the published unit is one
   pointer today (`Memo<C>`: the non-generic header and `Option<C::Output>`), so (i) makes a state the code does not have, a new header
   over an old value. What (iii) needs is `&mut` to the ingredient's pool at that point. `ExclusiveMemos::mutation` destructures
   `Zalsa` into separate fields and takes `ingredients_vec` shared; that `&mut` would be accepted is read off the destructure, **not
   compiled**. The `&self` methods that take an `OwnMemo` (`drop_value_in_memory`, `retire_owned_value`, `commit_spill`) would take
   `&mut self`. (ii) stays as the control: a grant and a copy of the edges.

### The memo from the guarantees (derived, 2026-12-31; what is read and what is not is said in each line)

**Status (2027-01-01).** G1 to G5 and the lifecycle table **stand**, and the allocator section's machine is their generalisation (the
lifecycle's `Made`, `Published`, `Dead`, `Free` are its Granted/Written, Named, Dead, Vacant). Two things in the text below changed
with the reading: the decision (b) is no longer narrowed by the split (the split is withdrawn, see E), and the value is not its own
cell. The `MayPublish` that G1 marks "not read" was read: it is made in `function/claim.rs` only (`Unlost::right`, the proof that the
claim is still held, spent in the making; and `Published::right`); the module's doc says a `Claim` and an `InCycle` make one too, and
the code of those after line 330 is *not read*. So the claim **is** G1's proof, as written.

**What must never happen** (the guarantees, each a token): (G1) two writers of one slot's word; (G2) a reader holding `&M` (or `&V`, the
value) of something that changes or is freed while the borrow lives; (G3) a memo's edge slots lost; (G4) a word naming a cell that
another memo holds; (G5) a memo published by one storage reclaimed by another.

**The lifecycle, as states** (one value per state, each transition consumes the state it leaves):

| State | Holder / proof | Readers | Transition out, and what it needs |
|---|---|---|---|
| `Made` | the execution that made it, with a `Tag` of a cell | none | `publish`: needs the **claim** (`Unlost`, `MayPublish`: *exist; not read*) and the `Tag`; gives a `Word` in the slot |
| `Published(rev)` | the slot's word | any, for `'db` | `supersede` (a newer `publish`) or `discard` (the struct's slot is being rewritten: needs the slot's exclusion, `SlotExclusion`) |
| `Dead(w)` | the dead stack | those that borrowed it before; none new (no place names it) | `sweep`: needs `&mut` to the owner of the cells |
| `Free` | the pool's stack | none | `grant` → `Made` |
| value `Present` | the header | as the memo | `evict`: **the value is immutable while readers can hold `&V` (G2), so `Present → Evicted` is a transition that can only happen with the proof that there are none**: an exclusive point, as `sweep` is |

G1: the claim **is** the proof that one execution writes a slot's word at a time, which is why `publish` takes it today (`claim.rs:221`,
`function/memo.rs:40`). A publish is then two proofs turned in for a third, the claim and the tag for a word (the triangle of three
points), and the word's write is a store that publishes, not a contended swap. *Not read: `MayPublish`.*

**The finding in the table above, read this way.** `map` (the eviction) needs `&mut M`, and the proof it has is `&mut Table` (`function.rs:1719`
via `ingredient_and_guard_mut`). **The proof and the data are owned in two places**: readers' `'db` borrows the table (so `&mut Table` excludes
them), but the memo's cells are owned by the ingredient's column, reached through `&self`. That mismatch is the `unsafe` in `column.rs`,
and `SlotGuardMut` being "a promise" is the same thing. The exchange is complete only if **the exclusivity proof is a borrow of the owner
of the cells**. **Decided (user's correction, 2026-12-31: the current code is not the measure, and a timing that changes is the point of rewriting it): (b), and it stands (2027-01-01). The narrowing that the prototype gave it the same day, "under the split value only the free is deferred", is withdrawn with the split: eviction and discard are carried out at the exclusive point, as `reset_for_new_revision` and `OwnMemo` already do.**
Eviction and discard are **requests carried out where `Expired` is made today**, the exclusive reclamation, where `&mut` to the ingredient's pool
is the proof: `Present → EvictRequested → Evicted`. (a), typed pools inside a table that erases its pages by `TypeId`, is the erasure we are
removing, so it is out. What changes is *when* an eviction happens, which is a semantic the new states define; a test that depends on the old
timing is rewritten to the new one when it fails, and is not a reason to keep the old one.

**What is not derived and is open:** whether `Evicted` keeps the header (a fetch that finds it re-executes) and what `verified_at` does then
(*not read*); whether the value is its own cell or part of the memo's cell, which is the split of E above and follows from G2; the third
`Expired` (`by_revision`) is G5, which a brand per storage states and a nonce compare checks.

*Answered 2027-01-01:* the value is part of the memo's cell (the published unit is one pointer, and a split makes a header over an
old value). G5 is stated by `Reading<'z, Db>`, the per-storage proof of the pools, whose one-type brand `Edges` is to become a
generative one (`reading.rs:9-10`); the nonce compare goes with `SharedBox`. *Still open:* whether `Evicted` keeps the header and
what `verified_at` does then: `can_evict_value` says only `Derived` origins are evicted, and a fetch that finds no value re-executes,
but the code of that fetch is *not read*.

### The prototype (`prototypes/memo/`, untracked, a copy of `wishing_tree.rs`: it holds no `crate::` path)

**Status (2027-01-01):** criteria 1 to 4 and 6 were met, as tests of the pool on a toy memo. Criterion 5's (i) is withdrawn (see E).
The exit criteria were the right ones for the question asked; the question was too small: the prototype had one concrete memo and no
threads, and the reading of the real types is what answered what it could not.

Three answers. (1) **Never:** a reader holds `&M` of a cell that was swept or reused; two words name one cell; a dead memo's edge slots
are lost. (2) **Entitled values:** `Tag` (from `Lane::grant`, to write), `Word` (from a `Stored`, to name), `&mut Pool` (to sweep and to
give back), `Expired`. (3) **Who makes them:** the lane makes tags; only a `Stored` makes a word; a `&mut Pool` comes from the exclusive
reclamation and not from `&db`.

**Exit criteria, fixed before writing it:**
1. `#![forbid(unsafe_code)]` over the whole prototype, the column page as an `AtomicU32` array.
2. The reader is whatever the states give; the callers are changed to the exchanges (**not** kept as they are).
3. publish, take, replace are exchanges with the **typed** proof at each end (`Tag` in, `Word` out; `Word` in, dead word out).
4. `sweep_with` hands each dead memo to a function, and a test counts that the edge slots come back (A).
5. Eviction, with (i) and (ii) both written against the same test (E), and the one line that says what each costs.
6. Where it cannot be done without `unsafe`, a lock, a panic or erasure: **the finding, stated, not worked around.**
The bar on the hit path is the project's (instruction counts neutral or better, by the callgrind toggle), measured once the shape is
fixed by the states, and it does not choose the shape. If 5 has no answer that satisfies the states, the work goes back to this plan.

### The prototype's result (2026-12-31; `prototypes/memo/`, untracked: `lib.rs`, a copy of `wishing_tree.rs` with five additions; run: 24 tests pass, 7 of them the memo's)

`rustc --edition 2024 --test prototypes/memo/lib.rs --out-dir target/proto-memo`, `#![forbid(unsafe_code)]` over both files, no warnings.

**Status (2027-01-01).** What held, held for the pool: `AtomicWord`, `Dead`, `sweep_with` and `place_ref` compose in safe code, and the
control shows a sweep without the give-back loses slots. 17 of the 24 tests are the pool's own, copied in, and the 7 memo tests use a
memo with a `u64` value; nothing here is evidence that the real `Memo<C>` fits. Rows 1 to 4 **stand** for the four additions. The
eviction paragraph is **withdrawn**. The pool findings below **stand** and are in the "halfway" table. The six "not solved" items each
have a status under them.

**What holds, in safe code** (the exit criteria, one by one):

| # | Criterion | Result |
|---|---|---|
| 1 | no `unsafe` | met: the column's entry is an `AtomicWord` (an `AtomicU32` that keeps a `Word`, shows no number) and every read is `Pool::get_at` |
| 2 | callers change to the exchanges | done in the test `World`: `publish(&MayPublish, &mut Lane, &Pool, slot, memo) -> Result<(&M, Option<Dead>), Full>`, `take(&Excluded, slot) -> Option<Dead>`, and a replace is a publish |
| 3 | a typed proof at each end | claim + grant in, word out; the swap gives the displaced `Dead` to one caller; `bury_dead(Dead)` consumes it. `Dead` is not `Copy` and has no constructor but the swap |
| 4 | `sweep_with` gives back the edge slots (A) | met, and the control is met: 100 publish/sweep cycles through a 16-slot edge pool pass with `give_back`, and the pool is spent without it (`a_sweep_that_only_empties_loses_the_edge_slots…`) |
| 5 | eviction both ways (E) | both written; see below |
| 6 | where it cannot be done | see "Not solved" |

**Withdrawn 2027-01-01 (see the note under E): eviction under the split (i) changes the decision above.** `evict(&self, &ValuePool)` is a swap and a `bury_dead`: **a shared-reference
operation, with no exclusive point and no request.** A reader that holds the value keeps it until the sweep (the test holds `&V` across
an eviction, and the sweep's `&mut` is refused by the borrow until the reader is done); a new reader finds none. That is the same exchange
as superseding a memo, so **what is deferred to the exclusive point is the free, never the eviction**: the "requests carried out where
`Expired` is made" of (b) are not needed for the value. (b) stands for the sweep only. And **`map`'s `&mut M` is gone**: a published memo is
immutable but for atomics (`verified_at`, the value's word). Eviction by replacement (ii) works (`without_value`) and costs a grant and a
copy of the edges (new slots, so the old memo's are given back on their own); **(i) is the design, (ii) is the control.**

**What the prototype found in the pool** (add to "what makes the pool halfway"):
- `Once<T>`'s word does not say the cell is placed: `get_at`, `value_of_dead` and `peek_dead` answer `Option` for a cell that a word names only
  after `place`. `place_ref` fixed the write side (it returns the `&T` it wrote, so `publish` has no `Option`); **the read side still has a
  state the type does not carry.** A word of a `Once` should be a placed word.
- `Word::bits()` and `Word::from_bits()` are `pub const`, and `Word` is `Copy`: a number can be made into a word by anyone, and a word duplicated
  (G4). `AtomicWord` keeps the numbers inside, which is what the column needs; the doors should be private to the module, and restore (which
  keeps words as numbers in saved files) is where the number has to come back: **not read**.
- `#[must_use]` on `Dead` only warns; a `Dead` that is dropped leaves its slot out of the pool for good (safe, and a state that should not be
  reachable: it is the alarm for a drop that a type should settle).
- `Shared`, `Quiescent`, `InFlight`, `Pool::recycle` are `#[cfg(test)]` in `src`: production reclamation is `bury` and `sweep` only, and the plan's
  "allocator" table, which names `Shared::reclaim(&Quiescent)` as reclamation, is corrected here.

**Not solved, and not modeled:**
1. **A lane per query per thread.** A pool is a class and a class is a type, so each query's memos have their own pool and `publish` needs a
   `&mut Lane` of it: a `Vec` of up to 32 tags for each (query, thread). For an application with thousands of queries that is a cost in memory and
   a lookup on the publish path (a miss: cold). *Not measured.* The std allocator's answer is a class of a size and an alignment, which is
   erasure by layout and the exact thing the monomorphized closed set was to avoid; **the question is whether classes are per query or per
   (size, align) bucket with a typed wrapper**, and it is the next thing to discuss.
   **Status 2027-01-01: answered by the reading.** A (size, align) bucket is erasure and is out. `MemoHeader<Db>` is already one class per
   database, so its lane is a concrete field of `ZalsaLocal` like `Lanes`; the per-query class is the cell `Memo<C>`, in a pool owned by
   the ingredient, and it is dealt by `Direct`, a dealer with no lane (a publish is a miss). The claim about the cost of 32 tags per
   (query, thread) was right (`Lane::new` allocates `Vec::with_capacity(32)`), and it is why the per-query class has no lane.
2. **The hit path.** `AtomicWord::get` is a load, `list_at` (mask, chunk lookup, a slice, `first`), and `OnceLock::get`: several `Option` steps
   where a `Box` deref is one load. *Not compiled to assembly, not counted.* The bar stays the project's (instruction counts, neutral or better).
   **Status 2027-01-01: parked by the user** ("now is not the time to fret over instruction counts, because we are changing the
   paradigm"): the shape is made right first and counted after. Two facts read meanwhile, for when it is counted: a hit today is the
   column's `boxcar` bucket lookup, the entry's pointer, and the deref (`Dir::page`, `SlotPage::get`); the pool's directory is 16
   inline chunks and then 20 doubling tables, so past chunk 16 a lookup is three or four dependent loads. The growth pillar's
   geometric buckets are chosen from principle (non-moving, append-only, small start), and the column's `boxcar` has the same shape.
3. **The brand is a type, not a pool.** Two `MemoPool`s of one brand accept each other's words and nothing in the types says otherwise (G5);
   the nonce compare of `Expired::by_revision` is what stands for it today. It is F1's brand question.
   **Status 2027-01-01: narrowed, not closed.** `Reading<'z, Db>` is the per-storage proof that a storage's pools are readable, and
   `reading.rs:9-10` says the one-type brand `Edges` is to be replaced by a generative brand (`prototypes/brand`). With the column and
   its pool in one owner (the ingredient), a word meets only its own pool by construction; the brand question remains for the pools of
   a storage that several owners share.
4. **Layers.** A memo kept by a layer's log is a `Dead` held and buried later, which fits, but `Logged`, `by_revision` and the replay are not
   modeled.
   **Status 2027-01-01: read, and there are two states, not one.** The recording `Log` keeps a displaced memo as it was, in the same
   storage (that is the `Dead` held and buried later, and `Logged::reclaim(OwnReclamation)` is its exchange). `MemoSlots` swaps memos
   through `DetachedMemo<C>`: `detach` copies the edges and extras out and gives the slots back, `attach` deals new ones, because a
   layer can outlive its storage. Both are states in the memo's machine (Kept; Detached). The replay is *not read*.
5. **The exclusive point.** The test owns its pools, so `sweep_with(&mut)` is free there; in the fork the pool is in the ingredient, and `&mut`
   of it is `OwnReclamation`'s, where `Expired` is made. That the two coincide is read, not built.
   **Status 2027-01-01: read further.** The exclusive point is `reset_for_new_revision(&mut self, &mut Table, &mut Pools)`: it holds
   `&mut` on the ingredient and on the pools, which is what `sweep` and `tend` need. The `OwnMemo` path is different: the ingredient
   is shared there (`Placed::new(&*ingredients_vec, ..)`), and its methods take `&self`; they would take `&mut self`, which the
   destructure in `ExclusiveMemos::mutation` looks to allow (**not compiled**).
6. **Persistence** (a memo's words in saved files, restore) and **concurrency** (no thread ever runs in the prototype: the publish/swap/bury
   orderings are those of the pool's tests and `AcqRel`, and no shuttle or Miri run covers `AtomicWord`).
   **Status 2027-01-01: persistence read in part, concurrency still not.** The value's states under persistence are
   `Spilled { from_state, saved_as_current, at: Held(bytes) | Stored(key), restored: OnceLock }`; every move is under `&mut Memo`
   except the lazy decode, and a failed read calls `error.throw()` where this branch (`fetch-returns-result`) wants a `Result`. How
   restore keeps words as numbers in saved files is *not read*. No shuttle or Miri run covers the new exchanges; none exists yet.

### Not read, and so not claimed

(The struct slot's allocator, the interned key map, `Id` and the tracked slot were read on 2027-01-01: see the section above; what of it is not read is listed there.) What remains from the memo path: `function/claim.rs` after line 330; `function.rs` 600-900 (publish for `specify`);
`function/memo.rs` after 1474; `OriginAndExtra`'s extras methods; how `OwnMemo` is made for every caller. That `&mut` on the
ingredient would be accepted by the borrow checker in `ExclusiveMemos::mutation` is read off the destructure and **not compiled**.

### The order (bottom up; each is read before it is designed)

Cost is not a constraint on the shape at this stage (user, 2027-01-01): the shape is made right first, and counted after.

1. **Read the struct slot's allocator. Done 2027-01-01** (section above): `OwnedPages`, `Table`, `Id`, the interned key map, LRU and
   retention, the tracked slot and its stamp. **Still to read before step 4 is designed:** `update_fields` (macro), the tracked
   struct's identity map, the three kinds' save and restore, who has only an id, and the `Ingredient` impls. **Done since, same day:**
   `update_fields`, the identity map, who has only an id, interned's restore. **Left:** tracked's and input's save and restore, the
   `Ingredient` impls, interned's key map concurrency.
2. **Write the allocator as a trait whose associated types are the tokens** (class, `Tag`, `Grant`, `Held`, `Dead`, `Full`, the name
   kinds), so the implementations are a closed set and dispatch is monomorphized. This is the exchange semantics written once, which
   forces every user to take the same route. Two things the slot reading added to it: a `Quiet` proof with **two issuers** (`&mut Pool`
   and a slot's own claim of an older stamp), and `retain(Id, CurrentRevision) -> Result<Live<'db>, Gone>` as one trait for the tracked
   and the interned slot.
3. **Close the pool to this section**: `tend` as the only growth, handles whose `Drop` is their exchange, no doors, no spare cells, a
   `Result` from every deal, the sweep's closure, one `Quiescent`.
   **Poured so far (2027-01-01, in `src/wishing_tree.rs` and its callers; each with its targeted set green):** (a) no spare cells and
   no spare link: a lookup of a slot whose chunk is not there answers `None`, and a grant finds its cells where it is dealt
   (`f945d45c`); (b) a `Grant`'s `Drop` is its abandonment, with a test that failed before (`f945d45c`); (c) **a `Result` from every
   deal**: `Lane::deal` (which ended the process) is gone, and `Full` travels as `Reason::Exhausted`/`Stopped` to a running query, as
   `RestoreStateError::PoolFull` to a restore, and as a memo the layer does not have to a layer swap; where two slots are wanted the
   first is given back, and where an old extra is buried the new one is dealt first (`73b3a789`); (d) the sweep has one walk,
   `sweep_each`, and `sweep_with` hands each dead value to its class's function once (`adaceec8`; the memo pool is its caller, so it is
   `cfg(test)` until then). **Still open in step 3:** growth by `tend` (the dealer still builds chunks in `fresh`, and what provision
   a cold first revision gets is the hard case: a `Full` now has a live answer, so the provision can be sized from a tally, but the
   tally and the open's hint are not designed); the `Stored` handle's own `Drop` (needs the handle to carry the pool, so a `'g`, and the
   test-only `Shared`/`InFlight`/`recycle` scaffolding goes with it: production reclaims by `bury` and `sweep`); the `Word`'s numbers
   and `Copy` (the origin keeps a word as a `u32` in a packed struct: the origin has to hold typed words, which is a layout question);
   the generative brand; one `Quiescent`.
   **Since (2027-01-01, `8296606e`, `e027c1bb`):** the memo pool is `sweep_with`'s caller (no longer `cfg(test)`); the test-only custody gates
   (`Held::post`/`publish`, `InFlight`, `Shared`, `Quiescent`, `Pool::recycle`) are removed, because production leaves the hand only through
   `Held::into_word` and `Entry::name`, and reclaims only by `bury_dead` and a sweep under `&mut Pool` (which is the one quiescence proof
   there is). What `Stored`'s own `Drop` still needs is the handle carrying the pool (`Grant` already does), which `into_word` and
   `Entry::name` would have to consume.
4. **The struct slot as a cell of a pool**: the tracked struct's `Protected` states and the interned states as states over the one
   machine; the two kinds of names decide how each is read; interned's index is the hard one and is researched last. **Criteria (user,
   2027-01-01): no `UnsafeCell`** (both go: a rewrite in place is a publication), **and the machines that were already built lock in
   without adaptation**; what has to be bent is a defect and is recorded as one (the interned reuse in place, the stamp's `None`, the
   table header).
5. **The memo in the slot**: one cell per query in the ingredient's pool, its word in the column entry or the slot (which one is
   decided by step 4); what a publisher holds on `Full`; the layers' two states; the owner index as an index with its cell; the spill
   read as a `Result`. This is F4, and `Entry<M>`, the 7 `unsafe` sites of `column.rs`, and `delete.rs:139` dissolve into it.
   **Read and worked out (2027-01-01, from the code, before any of it is written).** The pool side is built and tested: `Entry`
   (an `AtomicU32` naming a word, one more than it so that zero names nothing; `name` gives the displaced list as a `Dead`, `take`
   likewise, `get` reads through the pool), `Dead` (an affine token like `Tag`, **with no reference to the pool**, because the queue
   that would hold it sits beside the pool in the same ingredient; the pool is shown at `bury_dead`, or exclusively at
   `reclaim_with`), a lane-less `Pool::grant`, and `cells_of_dead` to read a dead value. What the column conversion needs that the
   pool does not give: (1) **owned extraction of a memo is `&mut Pool` and nothing less** (a write-once cell cannot give up its value
   under a shared reference in safe code), and the layer swap, the restore's `replace`, the eviction's `map`, `take_memo_outputs` and
   `layer_slots` all move a memo out or change one in place, at exclusive points; (2) **the column is reached today by
   `Arc<Column>`** (the ingredient's, and a clone in each `MemoSlots` so that a set can put memos back with no type to find), so it
   can never be `&mut`; (3) the typed way to a `&mut IngredientImpl<C>` exists in pieces: `StoresJar<J>::jar_in_mut`, `Zalsa::jar_mut`,
   `Headed::head_mut`, and the macro knows the jar of each function (`StoresJar<$fn_name>` is in the bounds of `Inputs for
   $FnConfiguration<$DB>`), so `Inputs` can carry `fn ingredient_mut(&mut Zalsa<Db>) -> &mut IngredientImpl<Self>`, which a `MemoSlots`
   calls from `swap` instead of holding the column; (4) the deferral queue is the pool's dead stack (a displaced memo is `bury_dead`,
   freed by `sweep_with(retire)` at the boundary), `SharedBox`'s revision stamp and `can_reclaim`/`try_into_box` exist only because
   a box was handed around, and a kept variant is a `Dead` (slot intact, unnamed) that **revives** into an entry with no reclamation;
   (5) layers hold owned `DetachedMemo`s because a layer outlives its storage, so detaching stays a move out at `&mut`. **Order:**
   M1-0 the column a plain field, exclusive operations through `Inputs::ingredient_mut` and `&mut Column` (no pool change; removes
   `Arc<Column>` and the `SlotGuardMut` unsafe paths' reason to exist); M1-1 the pool-backed column (`Entry` per page cell, `publish`
   returns `Result` for `Full`, `Displaced`, `SharedBox` and the `DeletedEntries` queue replaced by `Dead` + `bury_dead` +
   `sweep_with`); M1-2 kept variants as `Dead`, `revive`. The pool-side slab (`Entry`, `Dead`, `grant`, `reclaim_with`) is **not
   committed until M1-1 is its caller**: it would be dead code, and gating it to pass a lint is not a use.
   **Done (2027-01-01): M1-0 and M1-1 together, with the callers.** The memo column is a pool of `Once<Box<Memo>>` cells with an
   `Entry` per page cell; `publish` returns `Result` (`Full` is a refusal that travels `Claim::insert` -> `Stopped`, `settle_unfinished`
   drops it, `publish_and_keep` says no reuse); a displaced memo is a `Dead` that a `BuryOnDrop` guard buries on every way out
   (unwinding included), and `sweep_deleted` gives each buried memo to `Retire` at the boundary (`drain_deferred_memos`, eviction
   `reset`). `SharedBox`, `Expired`, `Retiring`, `ForgetOnDrop`, `ErasedQueue`, `LEAKED_PUBLICATIONS`, `RetireOnDrop` and the raw
   `Displaced` are gone: `column.rs` 8 `unsafe` lines -> 0, `delete.rs` 10 -> 0, none added. The column is a `Box` field, not an
   `Arc` (a by-value `Column` in the ingredient overflowed the 2 MiB test stack building the layout, found by the persistence
   tests), and no `MemoSlots` holds one. **Exclusive operations hold the ingredient exclusively:** `drop_value_in_memory`,
   `retire_owned_value`, `invalidate_memo`, `commit_spill`, `stop_recording_replaced_memos` and `layer_slots` are `&mut self`,
   dispatched with `DispatchMut` from the jars, borrowed in disjoint pieces from the pools and the table; the layer swap takes its
   ingredient as `TypedMutation<C>` through the new `Inputs::ingredient_in_mut`, and a restore takes `&mut IngredientImpl`. What
   `layer_slots` read from the whole storage (`put_back`) is its own shared step first, `judge_replaced_makers`, whose
   `MakerVerdict`s the exclusive step applies, because `&mut` to one ingredient and `&Zalsa` cannot both be held. Kept variants
   are `Retained::Owned | Parked`; a parked one is settled into an owned box at the next keeper pass (`settle_kept`), and only an
   owned one is adopted by `find_matching_variant`. Checks: lib 202 + integration 218 (all features), lib + integration 231
   (default); clippy all-targets clean on default and all features; `--no-default-features` and `--features persistence` check
   clean. Open: `Column::peek/reclaim` still answer a missing chunk with `None` (an unreachable state the Word doors are to remove),
   and the extra indirection (entry -> word -> chunk -> cell -> box) is not counted yet.
6. **F1** (the process claim) once the brand question is settled; **F2**, **F3** and the small table as they are.

**Obligations of the watershed on these steps (2027-01-01; what each must deliver so that nothing above is rebuilt).**
- *Step 4, inputs first (P4):* an input's write is the record machine's write exchange, and it **takes a `CurrentRevision` and gives back what it raised** (the
  field's stamp, the river, and the positions of the leaf in the universes that hold it), so that no caller of the write can raise one and not the others. The
  crest of a leaf is a word of the record machine's kind: a permanent atomic, raised by the holder of the right to write. Tracked structs (same step):
  `publish` of a field is the same exchange under the claim; the field's stamp and its crests are raised together.
- *Step 4, "Keys, ids and the directory" (P2):* a key read back from a file is **kind-typed by the one door**, and the door gives a *leaf* (an input field, a
  tracked field, a query, the watermark), so that the classification the set check makes by `is_function()` and `is_field_of_tracked_struct` at every check is
  made once. `field_changed_at` becomes a method of the kinds that have a field, not an `Option`.
- *Step 3, "the `Word`'s numbers and `Copy`" (P3):* the origin holds typed words. An edge of a memo is stored as what it is (a read, the watermark, a set of the
  memo's own ingredient, by local number), so that `Dependency` is not recomputed from the sentinels at every read and a set number is not a bare `u32`.
  Decide there, with a measure, between a set number and a `Span` edge (the runs in the word).

**Not known, and said so:** whether one trait can serve a fixed-capacity pool and a growing page vector; whether a lock-free index
with removal has the shape of the pool (I have not read one in the tree); where a struct's memo words live without erasure (the
queries of a struct are known when the storage is made, and the struct's type is defined before them); the width of a generation.

### The shelf-stable gate and the MVP cut (user, 2027-01-01: flexible on order to reach an MVP; the goal is shelf-stable salsa, the safe type)

**The gate is a census at zero, and every milestone moves it down and none moves it up.** Rough counts at `bd99f78c` (by grep, not
classified: the `expect`/`panic` count includes test modules, and `dyn` includes `dyn Fn` and `dyn Any` uses that are not yet sorted into
erasure and not):

| Antipattern | Count now | Known sites |
|---|---|---|
| `unsafe` (lines, comments and SAFETY text excluded) | 36 (the plan's earlier census said 38) | `column.rs` 9, `delete.rs` 9, `protected.rs` 6, `interned.rs` 8, the rest small |
| `UnsafeCell` (types) | 2 | interned `fields`, `Protected.contents` |
| locks (`Mutex<`, `RwLock<`), files | 31 | the table's `non_full_pages`, interned's shard and revision queue, tracked's three, ownership's, layers' |
| panics, `expect`, `unreachable!` (rough) | 87 | the struct-slot layer lists 20 of them by line |
| erasure: `AnyKind`, `TypeId`, `dyn`, `ErasedQueue`, `Erased` shapes | `AnyKind` in 353 + 434 mentions; `TypeId` in 11 files; `dyn` 41 lines | |
| raw-number doors to an `Id`, an index, a word | `Id`'s 10, the pool's `bits`/`from_bits` | |

**The cut, proposed (not yet agreed), in three milestones, each a state the fork can stand in:**
- **M1. The allocator and the memo in a pool.** The allocator as a trait (step 2), the pool closed to the specification (step 3), and the
  memo as a cell of a pool that the function ingredient owns, named by a word in the column's entry (step 5 without step 4): the entry
  changes from `AtomicPtr<M>` to a word, and the page structure stays. Eviction and the free happen at the exclusive point, the
  deferral queue is the pool's dead stack. **Takes out:** `column.rs`'s 9 and `delete.rs`'s 9 `unsafe` (half of the 36), `ErasedQueue`,
  `SharedBox`, `Expired`'s nonce compare, `Retire`, `LEAKED_PUBLICATIONS`. **Leaves:** the struct slots (13 cell sites), the header, the
  column's mirror of the table's pages, `AnyKind`.
- **M2. The struct slots as cells.** Inputs first (no reclamation, no index, generation 0, a write is `&mut`), then tracked structs (the
  stamp machine with its two states apart, a cell per field), with the typed key (`AnyKind` goes, the header goes). **Takes out:** the two
  `UnsafeCell`s, the header's lock and panics, the column mirror, the `TypeId` checks.
- **M3. Interned and the index.** The key map without the shard lock, stale reuse as a publication, the revision queue's lock.

**Why this order, and not step 4 first.** (1) The memo path is read in full; the struct slot has items unread (below). (2) It is the
largest concentration of `unsafe` (18 of 36). (3) It puts the pool on the real `Memo<C>`, `Retire`, the layers' two paths and the
persistence states, which the toy prototype did not. (4) The struct slots need the typed key, which touches 787 mentions; the memo does
not, so M1 does not wait on it. **What M1 costs:** the column's page structure is rewritten again in M2, so M1 changes only the entry's
type and keeps the page shape, to keep the throwaway small. **What is unread and must be before M1 is built:** how `StructColumns` holds
the typed `Dir<M>` and how a function ingredient reaches its struct's column while owning its own pool (`column.rs` was read, but not for
this question); `function/claim.rs` after line 330; `function.rs` 600-900 (`specify`'s publish). **Before any of it is coded:** a failing
test that captures the issue, and the targeted test set of the standing rules.

## The work from here, researched against the code (2026-12-31, at `4cc19ef4`)

How this section was made: each item was read in the tree, the code below is copied from it, and the one design that was not certain
(W3) was compiled as a standalone file. Each item ends with **Known** (read, counted or compiled) and **Not known**, and a percent for
how far the code is understood. The items are in the order they are to be done. The table above is the status; this is the work.

### What the reading corrected in this plan

| The plan said | The code says |
|---|---|
| Step 1: "The guarantee does not hold yet. The old doors are all still there", "428 calls in 108 files" | Not so since the list under it was done: `with_query(` has 0 occurrences in `src`, `tests`, `benches`, `examples`, `components`; `Storage::new`, `DatabaseImpl::new` and `::default()` have 0; 258 files name `Outside`. Left: the book, and `salsa::attach(db, op)` (`lib.rs:479`), which is public, sets the thread's database and gives no `Local`, so it gives no read (see W8) |
| Step 3 inside: `ClaimGuard::holds` and `Claims::lost_above` drop a fact | Both are already the token: `Claim::unlost() -> Option<Unlost>` and `Claims::lost_above -> Option<Lost>` (below). Done |
| Small sites: `active_query.rs` `assert!` in `seed_iteration` | There is none: the function has a comment that says the frame is fresh. The two `debug_assert!`s are in `reset_for` (W1) |
| 4.5: "seven readers" of `was_cycle_participant` | Six call it, and two more read the same emptiness (`CertifyView::new`, `counts_as_current`): **eight readers of a settled memo**, and every one asks only whether the heads are empty (W4) |
| "A memo owned and not a raw pointer (about eleven `unsafe` sites)" | 38 lines of `unsafe` in 15 files (W6) |

Step 3's two rows, as they are in the tree:

```rust
// src/function/claim.rs:541
impl<'s, 'db, C: Inputs> Claim<'s, 'db, C> {
    /// Looks whether the claim is still held: see [`Unlost`].
    pub(super) fn unlost(&self) -> Option<Unlost> {
        self.guard.holds().then_some(Unlost(()))
    }
// src/function/custody.rs:269
    pub(crate) fn lost_above(&mut self, depth: usize) -> Option<Lost> {
        match self.lost_from {
            Some(from) if from >= depth => { self.lost_from = None; Some(Lost(())) }
            _ => None,
        }
    }
```

`Claims::holds(&Mark) -> bool` is called by `ClaimGuard::holds`, which only `Claim::unlost` calls: the `bool` is made into the token in
the one place where the fact is found, which is where it belongs. Nothing to do; the two rows are marked done.

### W1. What a frame is when it is started, and the pool of the flatten

**Three answers.** (1) A frame that starts with what an earlier query left in it; the flatten's sets that start with edges in them.
(2) A `Spare`, which only a completion makes, and a pair of sets that only the end of a flatten gives back. (3) `Spare(self)` is written
in two places, both in `active_query.rs`, and the field is private; `FLATTEN_MAPS` is a thread-local that one function reads and writes.

*Code now.* The two asserts are a second statement of what `Spare` says:

```rust
// src/active_query.rs:459 (in reset_for, which Spare::begin calls)
        debug_assert!(input_outputs.is_empty(), "the completion of the query that ran in the frame should have left it empty");
        debug_assert!(tracked_struct_ids.is_empty(), "the completion of the query that ran in the frame should have left it empty");
// the only two makers of a Spare (src/active_query.rs:311, :327):
        let completed = completion.finish_edges(self.query.input_outputs.drain(), dealing);   // Vec::drain empties the range when dropped
        (completed, Spare(self))
        ...
        reusable_frame_input_outputs.clear();
        self.query.input_outputs = reusable_frame_input_outputs;
        (completion, Spare(self))
// and both go through prepare_completion, whose `tracked_struct_ids.drain()` is `self.table.drain()` (tracked_struct.rs:455)
```

*What it becomes.* The two `debug_assert!`s are deleted, and `Spare`'s doc says which two functions make it and what each leaves. This
is a deletion of a check that the type already makes; no code is added, so no cost.

*The pool.* `complete_cycle_query` (`execute.rs:1855`) asserts that what the thread-local gave is empty:

```rust
    let (mut flattened, mut seen) = FLATTEN_MAPS.take().unwrap_or_default();
    debug_assert!(flattened.is_empty());
    debug_assert!(seen.is_empty());
    ...
    seen.clear();
    let completed_query = detached_query.complete(iteration, true, &mut flattened, &zalsa.store.pools);  // finish() clears `flattened`
    FLATTEN_MAPS.set(Some((flattened, seen)));
```

becomes a type that only the end of a walk can give back, so that what `take` gives is clean because nothing else is put:

```rust
/// The sets a flatten uses, clean: only `Walked::give_back` puts a pair in the pool.
struct Sets { flattened: FxIndexSet<QueryEdge>, seen: FxHashSet<DatabaseKeyIndex> }
thread_local! { static FLATTEN_MAPS: Cell<Option<Sets>> = const { Cell::new(None) }; }
impl Sets {
    fn take() -> Self { FLATTEN_MAPS.take().unwrap_or_default() }
    fn give_back(mut self) { self.seen.clear(); self.flattened.clear(); FLATTEN_MAPS.set(Some(self)); }
}
```

Two `clear()`s of sets that are already empty, on the completion of a head of a cycle: cold; counted in the end-of-plan `claim_path`
only if `complete_cycle_query` is on it, which it is not. **Gate:** `--test 'cycle*'`, `--test dataflow`, `--lib`.
**Known:** both makers, the drain, `finish` clears its set. **Not known:** whether `FxIndexSet::clear` on an empty set is free (it is not
on the hit path, so it does not matter). **Code understood: 95%.**

### W2. The flatten is a walk: it owns what it is given, and `memo_in` is not a method of every ingredient

**Three answers.** (1) An ingredient that cannot be looked up in a round is given a round to look in, and ignores it. (2) The walk, which
holds the round, the sets and the database. (3) `flatten_cycle_dependencies` (`execute.rs`) makes it, from the round the head runs
under; nothing else can.

*Code now.* One trait method carries four arguments that six of its seven overrides ignore (the default, for the accumulator and the input struct, ignores them too), and one more trait method exists for it:

```rust
// src/ingredient.rs:447 (the default says "no", and nine implementations say "yes" with the same body)
    fn flatten_cycle_head_dependencies(&self, _zalsa: &Zalsa<Db>, _round: Option<&Round<'_, Db>>, _id: Id<Self::Key>,
        _flattened_input_outputs: &mut FxIndexSet<QueryEdge>, _seen: &mut FxHashSet<DatabaseKeyIndex>) -> bool { false }
// src/ingredient.rs:265, used by one function: src/function.rs:2060, inside the function ingredient's own walk
    fn memo_in<'db>(&'db self, zalsa: &'db Zalsa<Db>, _round: Option<&'db Round<'db, Db>>, input: Id<Self::Key>)
        -> Option<Found<'db, Db>> { self.memo(zalsa, input).map(Found::Settled) }
// the six kinds that are not queries (input_field.rs:99, interned.rs:1507, keyed.rs:375, rows.rs:746, tracked_field.rs:104, tracked_struct.rs:1581) all do:
        self.flatten_cycle_head(zalsa, id, flattened_input_outputs, seen);   // which is: flattened.insert(QueryEdge::input(key))
        true
```

*What it becomes.*

```rust
/// A walk over the dependencies of a head: where to look for what a round holds, and what is collected.
pub(crate) struct Flatten<'w, 'r, Db: Database> {
    zalsa: &'w Zalsa<Db>,
    round: Option<&'r Round<'r, Db>>,
    flattened: &'w mut FxIndexSet<QueryEdge>,
    seen: &'w mut FxHashSet<DatabaseKeyIndex>,
}
impl<Db: Database> Flatten<'_, '_, Db> {
    /// What every kind that is not a query does: it is a dependency of the head, and nothing is under it.
    pub(crate) fn depends_on(&mut self, key: DatabaseKeyIndex) { self.flattened.insert(QueryEdge::input(key)); }
}
// trait (one method, two arguments):
    fn flatten_cycle_head_dependencies(&self, walk: &mut Flatten<'_, '_, Db>, id: Id<Self::Key>) -> bool { false }
// the six kinds that are not queries: { walk.depends_on(self.database_key_index(id)); true }
// the function ingredient (the only one that reads the round): `memo_in` is an inherent method of IngredientImpl<C>, not of the trait
```

What goes: `memo_in` from the trait (one default body, one implementation, one caller), `round` and `seen` and `flattened` and `zalsa`
from eight signatures (the trait's, six kinds', and `ingredient_at.rs:328` with its `Op` struct that carries five fields of them). What stays: the `-> bool`. The
`debug_assert!(flattened, "an edge to {ingredient:?} that nothing can depend on")` at `execute.rs:1930` and `function.rs:2102` is a
fact that is dropped: **the default `false` is the accumulator and the input struct, which no input edge names, and nothing says so in
the type**. Closing it is typed edges (`QueryEdge::input` of a `DatabaseKeyIndex` of a class that can be depended on), which changes
what every reader records (`add_read`, 4 call sites of kinds) and is in the persisted edge. It is its own item, **W2b, not researched
beyond this**: size of `QueryEdge` and the persisted format are the two things to read first. **Gate:** `--lib`, `--test 'cycle*'`,
`--test persistence`, `--test salsa_flatten`; clippy ×4. **Known:** every definition (10: the trait's default, six kinds, the function's, the dispatcher in `ingredient_at.rs`, and the free function in `function.rs:2051`) and every caller (3). **Not
known:** nothing for W2 itself. **Code understood: 90% (W2), 15% (W2b).**

### W3. A query has a frame: `Idle` and `Running`, not an `Option`

**Three answers.** (1) `accumulate_by` and `running_context` called on a query with no frame; both have a `debug_assert!` for it, and
`Session::accumulate` returns `Result<(), ()>` whose error is not an error. (2) A `Local` that is of a running query: `Local<.., Running>`.
(3) `ActiveQueryGuard`, which owns the frame, makes it; `Outside::session` makes `Idle`; nothing else can, and a `&db` gives neither.

*Code now.* A `Local` holds `top: Option<&mut Frame>`, and five functions test it:

```rust
// src/zalsa_local.rs:259
pub struct Local<'s, 'r, Db: HasJars, S = Beneath<'r, Db>> {
    local: &'s mut DbLocal<Db>,
    top: Option<&'s mut Frame<Db>>,
    below: Option<&'s Link<'s, Db>>,
    round: S,
    _round: PhantomData<&'r ()>,
}
// the five that test it (zalsa_local.rs:545, 701, 720, 731, 779), e.g.:
        let Some(frame) = self.running_mut() else { return; };
// and the two that assert that the test cannot fail:
                debug_assert!(false, "the proof of a running query is held, but {running:?} is not running");   // :755
        debug_assert!(accumulated, "{running:?} accumulated with no query on the stack");                        // :794
```

*The design, compiled* (`/tmp/claude-1000/s/815386682035/scratchpad/frames/proto.rs`, `rustc --edition 2024 --emit=metadata`: clean). The
frame is a generic associated type of a trait, with three implementations, and the current behaviour is the default:

```rust
pub trait Frames: Sized {
    type Top<'a>;
    fn top_mut<'b, 'a>(top: &'b mut Self::Top<'a>) -> Option<&'b mut Frame>;
    fn reborrow<'b, 'a>(top: &'b mut Self::Top<'a>) -> Self::Top<'b>;
}
pub struct Maybe;   type Top<'a> = Option<&'a mut Frame>;   // today's behaviour: the default, so the 234 mentions of `Local<` compile
pub struct Idle;    type Top<'a> = ();                        // top_mut is `None`: the test is removed by the compiler
pub struct Running; type Top<'a> = &'a mut Frame;             // top_mut is `Some`: the test is removed by the compiler
pub struct Local<'s, F: Frames = Maybe> { local: &'s mut DbLocal, top: F::Top<'s> }
impl<'s> Local<'s, Running> {
    pub fn running_context(&mut self) -> u32 { self.top.reads }   // no option, no assert
    pub fn accumulate(&mut self) { self.top.reads += 1 }          // cannot fail: no Result
}
```

**The obstacle, found by reading and not compiled:** `Local` is held by the public `Session<'s,'b,'q,Db,P>`, and `Query` derefs to it
(`session.rs:597`). For `Query` to hold `Running`, `Session` takes the parameter too, with `Query: Deref<Target = Session<.., Running>>`
and `Outside::session` giving `Session<.., Idle>`. Then a helper that a user wrote as `fn f(s: &mut Session<'_,'_,'_,Db>)` and calls
with a `&mut Query` (it coerces by deref today) must be written generic (`impl Frames`), **52 mentions of `Session<` in `tests`,
`benches` and `examples` and 31 in `src` and `components`.** The gain on the way is that the five `let Some(frame) = .. else return`
tests are not compiled in a query's reads (`report_unsettled_read`, `report_head_read`, `report_known` are on the read path). That is a
break of the public types, of the kind the plan already accepts (K4 changed `&Query` to `&mut Query`), so it is to be heard, and it is
not to be done before the counts are taken by trying: **the first step is `cargo check` with the parameter added to `Local` only, with
the default, to count what breaks inside `src`** (as K4's 32 errors were counted), and revert. **Gate:** `--lib`, `--test parallel`,
`--test accumulator*`, compile-fail with `--all-features`. **Known:** the shape compiles, the five sites, the public path that
decides the cost. **Not known:** the error count of the first wave, whether `Frames` can stay `pub(crate)`. **Code understood: 70%.**

**Small removals (2027-01-02):** `container.rs` takes the trailer apart by `split_first_chunk` (two `expect`s gone) and reads a block with `take` + `read_to_end` (the `usize::try_from(..).expect` gone); the interned shard lock is taken by a checked index (the `get_unchecked`, 1 `unsafe`, gone; the index is below the length by construction, so the check does not fail: **measure at plan end** with the interned micro-bench, the rule being to keep it safe and report the cost). **A failing test found by running the binary of a change, not by the suite:** `interned-atomic::panic_during_memo_cleanup_leaves_slot_reusable` failed at `HEAD` before this change and is not caused by it: since the memo column became a pool (`8296606e`), the memos that a slot's reuse buries are dropped at the next exclusive boundary and not at the reuse. **That is a change of behaviour that the user can see, and not a stale assertion:** the payload's `Drop` (an `Arc`, a handle, anything with a side effect) runs at the next exclusive operation after the reuse, so what it holds is retained for every read in between. The guarantee the test protects (a panic in one memo's cleanup leaks none of the rest) holds: after a write the count is 0. The test now asks after a write, the boundary. **Open, for the user:** whether deferred `Drop` of discarded memo values is acceptable, or the reuse must drop them at once (which the pool's readers forbid while any `MemoRef` can be held: only an exclusive boundary proves there is none). Other tests of the pool's deferral may say the same: the full run at plan end is where they are found.

**W3 built (2027-01-02): a `Local` says in its type whether a frame is held.** What counting by trying showed (the GAT is invariant in `'s`) decided the form: `Local<'s, 'r, Db, S, W, T>` carries the top as a type `T: Top<Db>`, which is `()` (no query runs) or `&'s mut Frame<Db>` (one does), and there is **no `Option` form**: the defaults of `S` and `W` are gone so that no site can say nothing of it. **Tokens:** `()` and `&mut Frame` as the two states; `Outer` (a session opened from outside every query), `Member` and `Owns` (a query) and `Reading` (a survey) as the roles that pick between them, through `Role::Frame`; `Running: Asks` (sealed: `Member`, `Owns`) as the proof that a query runs, which `Query` and `Queries` are bound by. **Exchanges:** `ActiveQueryGuard<Running>::local()` mints `&mut Frame`; `Running::hold` gives it as the role's `Frame`; `Running::lent` gives a lent session back as a `Framed` local (`Query::running_state`); `Local::of` and `Outside` mint `()`; `reborrow`/`beneath`/`under`/`reborrow_reading` carry `T` (lent for less: `T::Lent<'a>`); `Local::unframed` is the one exchange that gives a frame up, and only a survey (`keyed`'s describers) uses it, as a describer is documented to read without being depended on. **What it removed:** `with_tracked_struct_ids`'s `Option` and the two `.expect`s of tracked-struct creation (`reserve`/`insert` take a `Framed` local), `accumulate`'s `Option` and `accumulate_by`'s `debug_assert`, `running_context`'s `debug_assert` and its dummy stamp; a tracked struct, an accumulation and a `specify` can no longer be asked of a session that is in no query (`Session<.., Outer>` is not `Running`), which is a compile error and was a panic. **What it did not remove:** the generic read path (`report_tracked_read` and the others) still asks `Top::held_mut()` for an `Option`, because fetch and verification are generic over `T` and the same code serves both; for `T = ()` it is `None` by type and folds away, but the `Option` is still what the trait says. **What it needed that was not there:** `ManuallyDrop` around the top (a lent `T::Lent<'_>` has unknown drop glue, so each reborrow kept its borrow to the end of the scope; every `T` is a reference or nothing, so there is nothing to drop), `Framed` and `Asking` aliases (the two lifetimes of `&'s mut Frame` in `Local<'s, ..>` must be the same one), and the `Lent` GAT (so a generic function that reborrows names `T::Lent<'_>`, not `T`). **Public break:** `Session<'_, '_, '_, Db>` (which is `Member`) is no longer what `Outside::session` gives, that is `Session<.., Outer>`; a helper that takes a session and is called from both a query and outside is written with `impl Asks`; a function that takes a `Query` is bound by `Running`; `Local` gained `T`. The ownership resolver is concrete (`Framed`): it is only ever run in a query. **Not measured:** the fetch and verify paths are now generic over `T` as well as over the standing and the walk, so they are instantiated for `()` and `&mut Frame`: the code-size and instruction measurement is at plan end, with the others. Tests: 363 targeted, 12 compile-fail snapshots re-blessed (each diff read: the printed type `Session<.., Outer>`, `Asks`→`Running` in a note, one new note that `Outer` implements `Asks`; no case stopped failing).

**The check moves to the boundary (2027-01-02, user's point).** Once the state is a type, the `Option` and its test disappear from the inner code, and the cost goes with them: the test is paid once where the value is picked up (the cold outer boundary: where a session is opened, a guard mints its frame), and every floor above is the owning version with nothing to validate. `Top` showed it half way: `held()`/`held_mut()` returned `Option<&Frame>`, so every read-recording site still tested for a frame. They are replaced by `Top::with(none, some)`, `with_mut` and `frames`: the type of the top chooses the closure (`()` returns `none` and never builds the write, `&mut Frame` runs `some`), so `with_active_query_mut`, `scope`, `report_unsettled_read`, `report_head_read`, `report_known` no longer branch on a frame that the type already settles. What remains is the callers that still take the `Option` that `with_active_query_mut` returns (`add_output`, `take_stopped`, `report_tracked_read_revision`): they fold under monomorphization, and go when the reads are made methods of the frame-holding `Local` (the `&mut Frame` impl) and the frameless one answers with its own constants. Each item of the census above is to be done the same way: the test is made once at the constructor that picks the state up, and nothing after it looks.

**States that are fields (census, 2027-01-02): `Option` and `bool` fields that stand for a state.** 98 struct fields are `Option<_>` and 25 structs hold two bools or a bool beside an `Option`. Most `Option`s are absent-or-present *data* (`Lru.capacity`, `SpillErrorInner.source`, the nil of a chain: `Link.up`, `Round.parent`, `Local.below`) and stay. The ones below say *which step a value is at*, as `Guard { on_duty, armed, awake }` does, and the invalid combinations of their fields are representable today. Ordered bottom-up, each with the type that says it:
1. **Where a memo's value lives.** *Memo and DetachedMemo done (2027-01-02): `Residence { Unkept, Valued(Output), Spilled(Box<Spilled>) }`, so both-set is gone, `take_spilled` and its cfg twin are gone, and the restore no longer builds a `Spilled` and then edits two of its fields. Left: the bool vectors that read this state (`Facts`, `KeptView`, `Spilled`'s two flags) and `variants::Kept`.*  `Memo.value: Option<Output>` with `Memo.spilled: Option<Box<Spilled>>` (and `DetachedMemo`) is one state: *valued*, *spilled* (no value, read back when asked), or *unkept*; both `Some` or neither is not a state of the memo, and is representable. The same state is read back as a bool vector: `save::Facts { from_state, holds_decoded, bytes_hold, in_memory }` (16 combinations), `execute::KeptView { holds_value, reclaimable, has_saved }`, `memo::Spilled { from_state, saved_as_current }`. And as a second `Option` pair in `variants::Kept { held: Option<(Read, M)>, saved: Option<Arc<[u8]>> }`, whose own comment says "as it is saved, as it is read, or both": three states, and *neither* representable. **One `Residence` type** (enum of what is held, with the saved bytes and the decoded value as the payloads of the states that have them) would replace the three views; it is the lowest floor, since the save and restore machines and the LRU read it.
2. **A claim that is held or is done.** *Read, and kept (2027-01-02).* `ClaimGuard.mark: Option<Mark>` is `Some` for as long as the guard can be reached: `done` and `leave_for_head` take `self` and `forget` it after `end`, so the `None` is only seen by `Drop`'s own `end`. It is the armed-until-dropped idiom of `BuryOnDrop.dead`: `Mark` is a linear proof (`keep` and `release` consume it), and a `Drop` cannot move a field out without `Option` or `ManuallyDrop::take` (`unsafe`). It stays until there is a safe shape for consuming a proof in `Drop`.
3. **A tracked identity's steps.** *Read, and mostly not a masquerade (2027-01-02).* `TrackedEntry { id: Option<Id>, active: bool }` is a true 2x2 (seeded, reserved without an ID, reserved with the previous ID, made): all four occur, and `drain` reads each differently. What is mixed in it is the counter (`next_disambiguator`, "stored only in entry zero"): two roles in one entry, a single-token mindset, which a separate counter map would fix at the price of a second lookup per `identify`; that price is for the cost pass. `Parts.changed`/`dormant` are the flags of atomics in the slot (interior mutability, M2), and `protected::Claim.held` belongs with F1.
*Done (2027-01-02), from 1 and 4:* `save::Facts` is `Made { in_memory }` or `Restored { decoded, bytes_hold }` (16 bool combinations to the 4 that occur: `bytes_hold` implies a restored memo, and a restored memo's value is in memory only if it was decoded), and `Tabled`'s three `Option`s (`table_taken`, `appended`, `table`: eight combinations, of which "neither" and "both" could not occur) are `TableOf::Made(sets)` or `TableOf::Taken { chunks, memos, appended }`, which `write_table`, `steps` and the report take as one. `restore::Restoring` (three `Option`s and a `saw_memo` bool) is `Table { Unread, Universe, Sets, Both, Installed(SavedSets), Closed }`, and each table key says in its arm which states it is in order in (the old code said it as four conditions on the fields); `saw_memo` is `Closed`, and was redundant once a table was installed. `IngredientImpl.restored_sets` is the same `Installed` read from outside and is next. *Read, and kept as products:* `execute::KeptView { holds_value, reclaimable, has_saved }` and `Search { persist, needs_value, old_has_outputs }` are independent facts of a kept result and independent arguments of a search, not steps.
4. **Save and restore stages that carry their next stage's fields as `Option`.** `Looking { plan, keeping: Option }` → `Looked { plan, keeping: Option }` → `Tabled { table_taken, appended, table: Option }` → `Writer { keeping: Option }`: the stages exist as types, and each field that is known from a stage on is still an `Option` in the stages after it; `Tabled`'s three `Option`s are two alternatives (*the last file's table taken as it is*, with what was appended to it, or *made again*), eight combinations for two states. `restore::Restoring { restored_sets, universe, sets: Option, saw_memo: bool }` is a machine with a bool for a step: *reading the table*, *table installed* (`universe` and `sets` are both `Some` or both `None`); `IngredientImpl.restored_sets: Option<SavedSets>` is the same step read from the outside.
5. **What kind of memo a `Read` or a revision record is.** `variants::Read { bypassed, contributors, contribution_snapshot, outputs: Option }`, `QueryRevisionsExtraInner`, `MappedQueryRevisions`, `SavedRevisions` (each with `verified_final` and `accumulated_inputs` bools): 16 combinations for the few kinds that occur (plain, accumulating, tracked-output-bearing); `contributors` and `contribution_snapshot` are the accumulator graph's and come together.
6. **Smaller ones.** *`ZalsaLocal.taught: bool` was a mirror of `!lessons.is_empty()` (one writer, one clearer) and is gone (2027-01-02).* *`Session::why(stopped) -> Option<Failed>` read, and the `Option` is the truth today (corrected the same day):* `Stopped` is zero-sized on purpose (a fetch is its value or this), and it is made in nine places, of which only `exhausted` and `refused` write a `Failed` first; the others (`claim.rs`, `execute.rs` x3, `fetch.rs` x3) stop without a reason (a lost claim, a walk that says go back), so the answer is absent for them. Making it total is two kinds of stop as two types: a stop that has a reason (carries the boxed `Failed`, which a `Result` pays for in size) and a stop that says retry (zero-sized), and the fetch's error being the sum of them. That is a change to the size of `Result<T, Stopped>` on the hot path, so it is costed first (the `error_sizes` lock says what it may be), and it is not started.  `ZalsaLocal.why: Option<Failed>` (the local has run, or has been stopped and says why: `Stopped` is the token that already exists for it), `SetterImpl.durability: Option` (builder not yet told), `SpillTransaction { batch, failure: Option }`, `Zalsa { has_accumulators, layer_recording: bool }`.
**Kept as `Option`, and why:** `BuryOnDrop.dead`, `Returned.value`, `Freeing.telling` are the armed-until-dropped idiom (`Drop` takes `&mut self`); turning them into a type needs `ManuallyDrop::take`, which is `unsafe`, so they stay unless a safe shape for taking in `Drop` is found. **Order:** 1 first (it is what 4 and the LRU read), then 2 and 3 (small, local), then 4 (the save and restore machines, where P1 already built the restore transaction), then 5. Nothing started; W3's `Top` is the pattern (the state is a type parameter, the operations are trait methods, the roles pick).


### W4. 4.5 `Provenance`: what it is, found by reading who reads a settled memo's heads

**Three answers.** (1) A settled memo that names heads it no longer depends on, read as if they meant something. (2) `Provenance::Plain |
Cycle`, chosen where the memo settles. (3) `settle` (`at_slot.rs:68` → `IngredientImpl::settle`, `maybe_changed_after.rs:698`
`settle_members`), which inserts the memo as it is: today nothing is chosen, the heads that the last lap gave it stay.

*Code now.* Every read of `cycle_heads` in the tree, by what kind of memo it reads:

```
settled memo, asks only "are there heads?" (eight):
  memo.rs:645  was_cycle_participant  -> !self.revisions.cycle_heads(reading).is_empty()
      called by accumulator_graph.rs:143, :238, :397   maybe_changed_after.rs:517   contribution_snapshot.rs:253   keep.rs:120
  function.rs:329   CertifyView::new:   let settled = header.revisions.cycle_heads(zalsa.reading()).is_empty();
  memo.rs:1939      counts_as_current:  .cycle_heads(zalsa.reading()).is_empty() && ...
a completion being built (two): backdate.rs:59 `revisions.cycle_heads().is_empty()`; zalsa_local.rs:1805 `!self.cycle_heads().is_empty()`
an unsettled memo (the machine, four): zalsa_local.rs:698 report_unsettled_read; fetched.rs:288 report_known (guarded by is_unsettled());
      execute.rs:1571 `.cycle_heads(reading).contains(&database_key_index)` (reuse_as_provisional); memo.rs:890 `.head_of(me)` (verified_head)
```

So a settled memo's heads are used as a flag and nothing else, in eight places, and the heads are stored as a `ThinVec<CycleHead<Db>>`
on every memo that took part in a cycle (`QueryRevisionsExtraInner.cycle_heads`, `zalsa_local.rs:1371`, which is serialized, and written
empty for what is saved because `can_save_producer` refuses a participant).

*What it becomes.* `Provenance` is read from the memo (`header.provenance(reading) -> Provenance`), the eight readers `match` it, and
a settled memo holds one of two values and not a list of heads: the heads of a memo are the machine's (the four), and the machine reads
only an unsettled memo, whose type (`Unsettled`) is already not a settled one. Memory: a settled participant memo drops its heads.
**Not known, and the reason this is last of W1 to W4: where the bit lives.** `QueryRevisions` has an optional `extra`
(`OriginAndExtra::extra(reading)`), and a memo with no extra cannot hold a value there without making one, which is an allocation per
memo; `flags: AtomicU8` exists under `persistence` only. The layout of `OriginAndExtra` and the size assertions (`SIZE_IS_FIXED`) are
what to read next. **Gate:** `--test 'cycle*'`, `--test persistence`, accumulator tests; the saved format is unchanged (the field is
written as it is). **Code understood: 55%.**

### W5. The small sites that are left on the cycle path

Each read, each with its answer; none stands on anything open.

| Site | The code | The answer |
|---|---|---|
| `specify.rs:138` `debug_assert_eq!(owner, active_query_key)` | `let QueryOriginRef::Assigned(owner) = old_header.origin(..) else { return; }; debug_assert_eq!(owner, active_query_key);` A memo that is assigned, and verified this revision, was assigned by the query that made the struct | "A struct specified by two different functions" is the open case the plan names: two functions' queries of one struct have two memos (one each), so `owner` here is this function's own query's. It needs no second right; the assert is the claim that a struct's memo for this function is assigned only by the running query, which **is what `specify_made` takes from `Made`**. Needs a test that specifies one struct by two functions (none exists: `grep tests/ specify` to confirm) before the assert goes. **80%** |
| `zalsa_local.rs:755`, `:794` | `debug_assert!` that a query has a frame | W3 |
| `execute.rs:1832` `debug_assert!(completed_query.revisions.cycle_heads().is_empty())` | in the iterate-again branch, before `set_cycle_heads(cycle_heads, iteration)` | `completed_query` comes from `active_query.pop(..)` of a frame whose `reach` was taken by `take_reach()` at `:1126`; the heads are put only here. It asserts that completion puts none. The completion is `prepare_completion`, which takes `reach.into_heads()`: **it does put them** if `reach` was not taken. The assert is the proof that `take_reach` ran. A token: `take_reach` returns `Reach` and the completion of a head takes a `Reaching` that only `take_reach` makes. **60%: read `:1100-1130` and `:1810-1840` again before designing** |
| `fetched.rs` size locks | compile-time | stay |
| `ClaimGuard::drop` `thread::panicking()` | the user's panic passing | stays |

### W6. A memo owned and not a raw pointer: the census, and the design that is blocked

**Superseded by F4 (2026-12-31): read F4 first; what follows is the first reading.** **And by the allocator section (2027-01-01):** the
design that "is not blocked" here (an `Arc<M>` handed to a layer) is not needed: a layer's memo is `DetachedMemo<C>` (owned data with
no words), a displaced memo is a `Dead` that the pool's sweep frees, and a memo is a cell of a pool, so none of the seven `Box::from_raw`
and `as_ref` sites is left. The census below still counts the `unsafe` that goes.

`unsafe` in `src`, counted at `4cc19ef4` (lines, without comments, tests apart): `column.rs` 9 (`AtomicPtr<M>` slots: `get`, `publish`, `replace`,
`take`, `map`, drop), `delete.rs` 9 (the queue of displaced memos, `Box::from_raw` of an erased allocation), `interned.rs` 7
(`UnsafeCell` fields), `protected.rs` 5 (`UnsafeCell` of a tracked struct's contents), `frozen.rs` 1 (`transmute` of a lifetime),
`scratch.rs` 1 (pointer cast), `execute.rs` 1 (`libc::clock_gettime`), four `unsafe impl Send/Sync`.

```rust
// src/table/column.rs:403 — the memo is a leaked Box, read by the guard's borrow of the storage
    pub(crate) fn get(&self) -> Option<&'db M> {
        let memo = self.page.entry(self.slot).load(Ordering::Acquire);
        // SAFETY: A non-null entry is a `Box<M>` leaked by `publish`. A memo is freed only under exclusive access ...
        unsafe { memo.as_ref() }
    }
// :548 — ownership goes out of the slot by value (persistence layers swap memos in and out):
        let old = page.entry(guard.pos.slot).swap(std::ptr::null_mut(), Ordering::AcqRel);
        (!old.is_null()).then(|| Slotted::taken(unsafe { Box::from_raw(old) }, pools))
```

**What was found.** The safe lists in this crate (`Unfinished<T>`, `wishing_tree`) are append-only: they lend `&T` while more is pushed
and give ownership back only under `&mut`. A memo slot is not append-only: it is *swapped* (`publish` returns the displaced memo) and
*taken* (`take`, `replace` hand the memo out **owned**, to a layer). An arena that never shrinks (`boxcar::Vec<M>`, already a
dependency, used by `ErasedQueue`) with the slot as an index gives `&M` safely but cannot give a memo out by value. So the design that
is not blocked is the one that changes what is handed out: a layer takes an `Arc<M>` (clone) and not the memo. **Not researched: the
cost (an `Arc` count on publish; an index and a bucket lookup on a hit), and what `Slotted::taken`'s callers do with ownership.** **Code
understood: 35%.** This item is after the cycle work and before the book; it is not started until W1 to W5 are done and the
measurement of `claim_path` says what a hit costs.

### W7. Step 3's typed engine: what is built, what is not

**Superseded by F3 (2026-12-31): read F3 first; what follows is the first reading.**

`Shape` is already the typed directory for a query of one struct kind (`One<T>`: no search, `typed_dir` returns the one `Dir`) and the
search for a supertype (`Many`), which has the last panic of the family:

```rust
// src/table/column.rs:177
impl Shape for Many {
    type Dirs<M> = Box<[(IngredientIndex, Dir<M>)]>;
    fn dir<M>(dirs: &Self::Dirs<M>, pos: SlotPos) -> Option<&Dir<M>> {
        dirs.iter().find(|(s, _)| s.as_u32() == pos.ingredient_number()).map(|(_, dir)| dir)
    }
    fn typed_dir<M>(dirs: &Self::Dirs<M>, pos: SlotPos) -> &Dir<M> {
        match Self::dir(dirs, pos) { Some(dir) => dir, None => not_of_a_struct(pos) }   // panic!("a query has no memos in the struct ..")
    }
}
// src/table/column.rs:156, the other panic: `One::dirs` says `panic!("a query of the slots of one type is of one struct ingredient, not {structs:?}")`
```

21 places name `.many()`, `tag_if_a`, `tag_of_the_rest` or `not_of_a_struct`. The design in "Next: the engine keeps the case" (a tuple of
directories in the order of the variants, selected by `Is<V>`) is sound in outline, and the **measured constraint stands: the engine
must not be generic over the case** (19 KB a query). What is not known is the form of the tuple and its selection: a per-variant `impl
Select<Is<A>> for (DirA, DirB)` that the supertype macro writes (concrete types, so no overlap) is the likely form. **Not started. Code
understood: 40%.** Its first step is a standalone compile of that selection, as W3's, before anything in `src` is touched.

### W8. The rest, and what is not researched

- **The book** (Step 1's last item): `book/src/` names the old API in 11 files found by grep; not read. **Not researched: 5%.**
- **`salsa::attach(db, op)`** (`lib.rs:479`, `attach.rs:126`): public, sets the thread's database, takes no token. It gives no `Local`, so
  no read; what it allows is a second database attached under the first (`attach_allow_change`). Uses of `salsa::attach(` and `attach_allow_change(` in `src`, `tests`, `benches`, `examples` and `components`: 11 (the 398 hits of `.attach(` are `Detached::attach`, another function). Whether they are needed is to be read. **10%.**
- **`async` tracked functions**, **the jung/Cordial notes**, **step 2's missing tokens** (tracked structs, accumulated values and layers
  of a round): **not researched.** Each needs a reading of its own before it has an order.

### The order, and the three places where this plan can be wrong

1. W1, W2 (no design left open); 2. W5's `specify` and `:1832` after the reading they say; 3. W3's first wave counted by `cargo check`
and reverted, and heard; 4. W4 after its layout is read; 5. W7's selection compiled, then W6.

Where it can still fall apart, said before it does: **W3** if the first wave is in the hundreds (the parameter on `Session` is then a
step of its own, like K4), **W4** if the bit has no place without an allocation, **W6** if a layer needs the memo by value and an `Arc`
costs a hit. For W1 and W2 nothing in the reading points at a surprise.


## Step 1: a session cannot be opened inside a query

| | |
|---|---|
| Must never happen | A query body opens a session, or otherwise reads through something that does not carry its round (step 2) |
| Token | `salsa::Outside<Db>`, zero-sized. `outside.session(&db, ..)` takes it `&mut` and the database shared, so a `Detached` key stands for the database it names |
| Mint | `Storage::open` (and `open_with`, `open_with_spill`, `DatabaseImpl::open`); more only by `outside.another()` |
| The caller gets | The token itself, to keep in its own types and pass to what must run outside a query |

**Note 2026-12-31: what follows in this step up to "Then, in order" is from 2026-12-30 and is out of date: the doors are deleted (see the list after it) and the counts below are from before. Read "The work from here" for what is true.**

**The guarantee does not hold yet.** The old doors are all still there.

Left, counted at `54492910` (2026-12-30): **428 calls in 108 files** (tests 70, benches 29, examples 4, `src` unit tests 5), down from
889 in 257. What is in them:

- **Tests that the rewrite tries and fails (about 14):** the two accumulator files (about 220 errors between them), `context_retention`,
  `flatten`, `spill_*`, `container`, `accumulators`, `rows`, `interned-atomic`. Fixtures (`Fixture::new()`), helpers that return a
  database and not the token, a database made inline. By hand, with the compiler.
- **Tests with two or three databases (about 14), a database with its own `Default` (4), and files that are half moved (13):** `cycle`,
  `cycle_tracked`, `interned-structs`, `tracked_method`, `parallel/main.rs` among them. The tool reads one database per file.
- **Benches (29):** the divan benches make the database in the `with_inputs` closure and use it in the bench closure, so the token
  goes in the state tuple and is destructured in the other closure. Not started.
- **Examples (4) and `src` unit tests (5):** not started.

What the tool does (`prototypes/migrate/outside/`: `rewrite.sh`, `gate.sh`, `callbacks.py`, `hoist.py`, `todb.sh`): see the header of each.

**Decided on the way (2026-12-30): a callback that the engine calls is given a session, not a database** (`54492910`). The ownership
resolver and the describer of keys opened a session on the database they were given, from where the engine is, which for the resolver is
the frame of a query: the thing the token forbids. They are given a session that the engine makes for the call, as the cycle callbacks
are given the query.

**Found, not done: the other operations that must not run inside a query are the same guarantee.** `Storage::cancel_others` has
`debug_assert!(stack.is_empty(), "attempted to cancel within query computation, this is a deadlock")`, which is a check where an `Outside`
is the proof. Everything that takes `&mut Db` and cancels or writes (setters, persistence, eviction, `synthetic_write`) is open to a
clone of the database inside a query, since a clone is a handle that a body can make. They should take `&mut Outside<Db>` too. It is
a larger change than step 1 (601 setter calls), so it follows it.

Then, in order (**done 2026-12-30** except 5):

1. `Movement::player` takes `&mut Outside` (`84181ea7`). Each player thread brings the token of its own (`outside.another()`).
   `with_movement` itself takes none: its conductor opens no session, and what runs in the movement is the players.
2. `with_session`, `with_query` and `NoQueryRunning` are deleted (`d849c938`); the db-form tracked functions that used `with_query`
   (`fn f(db: &impl Needs)`) were written in the query form.
3. Every way to a storage that gives no token is deleted (`9258bd3d`): `Default` and `new` of `Storage` and `StorageHandle`, `with_spill`,
   `builder` and `StorageBuilder`, `DatabaseImpl::new` and `Default`, and the test helpers that made a database with the token thrown away.
   `StorageHandle::into_storage` makes a storage the way `clone` does, with no token, and stays: a clone is another handle of a storage.
4. A compile-fail case: a query body can neither make an `Outside` nor default one (`6d4fcdcb`).
5. Book, doc comments and examples. Doc comments and examples are done. **The book is not**: it describes the pre-session API throughout
   (`MyInput::new(&db, ..)`, `tracked_fn(&db, input)`, `MyDatabase::default()`), so a line here and there is not the fix; it needs its own
   rewrite once the API settles.

**Decided with it (2026-12-29): `Detached::to_db` goes.** It checks nothing and drops which database a key is of. Callers keep the
`Detached`, which borrows nothing, and `attach` it, which looks up only whether the struct is still there.

- Done: setters are associated functions, `MyInput::set_field(key, &mut db)`, and take a `Detached`; singletons' `try_get` returns one.
- Done: every caller is off `to_db` (318 calls in 200 files at `05b88693`), and `adopt` is `attach` where the key is detached.
  `attach_slot` was missing and is added. A query generic over its database that attaches a stored key needs
  `salsa::Identity<Is = Db>` in its bound. A salsa struct whose field holds a key names one database, so `tests/cycle.rs` keeps the
  graph of `LoggerDatabase` and the six tests that read executions and validations moved to `tests/cycle_execute_validate.rs`,
  which builds its own graph on `ExecuteValidateLoggerDatabase`.
- Was blocked, now built (`Detached`'s fourth parameter): a supertype key knows its variant by a zero-sized `Is<V>`. `widen`,
  `narrow`, `any`, and `attach_case`, which opens the variant's slot and searches nothing. The derive says `VariantOf` and
  `Detachable`. A key is one id in every state (a model in `prototypes/iterate/exchange.rs`). What the tests built from plain structs,
  `Thing::Cell(plain)`, they now get from `cell.widen::<Thing>()`.
- Done: `to_db` and `SetterKey for S` are deleted. The setter's proof holds: only a `Detached` names the input to set.
- Done (the writers guarantee): every writer takes `&mut Outside<Db>`, so a query body, or anything it holds (a clone of the database),
  can write nothing, evict nothing, cancel nothing, save nothing and restore nothing. `ZalsaDatabase::zalsa_mut`, `zalsa_mut_for_inspection`
  and `zalsa_commit_restore` take the token, so the `debug_assert!(stack.is_empty())` in `cancel_others` is gone: the funnel is typed.
  Methods: `db.synthetic_write(&mut outside, d)`, token after the receiver. Associated functions and free functions: token first,
  `MyInput::set_field(&mut outside, key, &mut db)`, `salsa::save(&mut outside, &mut db, ..)`. `RestoreTransaction` holds the token for
  its life. The setter's return type names its captures (`use<'db, Db, Key>`) so the token's borrow ends with the call.
  Compile-fail: `a_query_body_cannot_write`. Open: `describe_keys` takes the token (`_outside`) but only registers through `&self`.

How a batch is made (tools in `prototypes/migrate/outside/`, untracked):

1. `python3 -I to_outside.py <files>`: for a file with one database, its own or a shared one from `tests/common` or
   `tests/parallel/setup.rs`. It adds `open()`, rewrites construction and sessions, and threads the token through helpers, macros and
   functions that make a database.
2. `cargo check --all-features --tests --keep-going --message-format=json | python3 -I addmut.py`: adds `mut` where the compiler asks.
3. `zsh batch.sh`: puts back the files that do not compile, applies the compiler's warning fixes, runs that batch's tests, lints.
4. Commit the batch. Read the lint output before committing: the script does not stop on it.

What the tool does not do, to be done by hand: two borrows of the token in one call (`f(&mut outside, made(&mut outside))`); helpers
generic over `impl Needs`; threads; files with two databases or a hand-written `Default`.

## Step 2: an unfinished value is its round's

| | |
|---|---|
| Must never happen | A value of a cycle that has not converged is read by anything but that iteration, or outlives it |
| Token | The round itself, owned by the frame that iterates, and lent to what runs under it. Reads borrow from the reader (`b00359ab`) |
| Mint | The run of a query that can recover |
| The caller gets | Proposed, not decided: `cycle_fn` and `cycle_initial` are given the last value as a `Provisional<'round, V>` and not a `&V`, so it says it is unsettled |

Models, both `#![forbid(unsafe_code)]`: `prototypes/iterate/lend.rs` (rounds) and `outside.rs` (step 1).

**Built, not committed** (saved in `prototypes/migrate/round-store/`: `git apply plumbing.patch`, copy `round.rs` to `src/`): a
write-once chain, and a typed cell for every query generated by the database macro, nothing erased. Nothing uses it, so it warns.

The design:

1. Every publication passes through `Claim`'s `insert` (`function/claim.rs`). An unfinished memo goes into the current round; a finished
   one into the slot.
2. A lookup takes the slot's memo if it is final and of this revision, else the newest of the key in the round and its parents, else
   the slot's.
3. When the outermost head converges, the members that pass today's check move into their slots. Anything else is dropped with the round.
4. Each recovering query's run owns a round whose parent is the one it runs under. A nested completion drains into the parent; a
   cycle that converges on its own drains into slots. (This replaces "one round for the outermost query", which would have left a
   nested cycle unable to move its values: the outer round is borrowed while it runs.)

The round has to reach every read: a field of `Session`, and either a field of `Bound` or a parameter (**undecided**). The paths with no
session (`maybe_changed_after`, `provisional_status`, `memo()` of an ingredient) take it as a parameter.

Accepted by the user: a member that the last round did not reach loses its value, so `cycle_initial` is not offered it. The first
assertion of `tests/cycle_initial_previous_dependencies.rs` changes.

Then delete: `verified_final` and its check on the hit path, `ProvisionalStatus`, `validate_provisional`, `validate_same_iteration`, the
attempt numbers, `settle_members`.

**Read of the engine, 2026-12-30 (what the design meets, so the order of work is not guessed again):**

- The hit path already refuses a provisional memo (`verify_header`: `!may_be_provisional()`), so a memo that is not in a slot costs the hot
  path nothing. Everything that reads one goes through the claim: `Tried::Cycle` -> `recover_in_cycle` (the head's value, from its slot),
  `verify_memo` (members, by `validate_provisional` / `validate_same_iteration`), `counts_for` and `previous_iteration` (attempts), and
  `provisional_status` (a dyn call on an ingredient with a key and only the `Zalsa`).
- The head's iteration memos (`publish_and_keep`) and its first value (`InCycle::publish_initial`) are read by the head itself and by
  members on the same thread, under the head's claim. No other thread can read them: it waits on the claim. So the head's memos can be
  the round's first, and members' after.
- A body reaches the engine only through its `Session`/`Query`, which hold `&DbLocal` (59 uses of `DbLocal<`, 15 files, none generic
  over it). The round has to be lent down that path, and `'db` of the reads shortens to the round's borrow (the reads already borrow
  from the reader since `b00359ab`; the engine's own `&'db Memo` do not yet). **Decision, from the reading: the round rides with the
  `DbLocal` borrow, as a `Local<'r, Db>` (the `DbLocal` and the round, `Copy`, `Deref` to the `DbLocal`), not in `Bound`**, because every
  path that needs the round already takes the `DbLocal` (claim, fetch, execute, sync, lesson, keep, specify); `Bound` is made from
  the `Zalsa` alone and has none. `provisional_status` takes a `&Round` as a parameter.
- Order, each stage green: (A) `Local<'r, Db>` and the empty root round in every session, the cells of the database's jars (the saved
  patch); (B) the head's own memos in its round, `recover_in_cycle` and the head's loop read them there, `provisional_status` asks the
  round; (C) members: published into the round, a lookup under the round (round, then parents, then the slot), settled into slots when
  the outermost head converges; (D) delete `verified_final`, `ProvisionalStatus`, `validate_provisional`, `validate_same_iteration`,
  attempts, `settle_members`, and the cycle heads' stamps that only they read. B and C cannot be tested apart from each other
  (members' verification reads the head's provisional status), so B and C land together; A is the only stage that lands alone.
- **Stage A was built and put back (2026-12-30).** `prototypes/migrate/round-store/local-and-round.patch` (`git apply`, with
  `round-v2.rs` copied to `src/round.rs`) is the whole of it: the saved cells plumbing, `Local<'r, Db>` in place of `&DbLocal<Db>` on
  the 59 engine paths, `Round<'p, Db>` with a parent. The library and its tests compile with it; it was not landed because nothing reads
  the round yet, so it warns, and a warning is not left. It confirms the route: only the head's frame can own a round (a round that
  is drained needs `&mut`), so the frame's `'db` is shorter than its claim's, and `execute_maybe_iterate` and the three `try_complete_*`
  take two lifetimes.
- **What stops B and C from being built now: the part marked "Not designed" above.** A member of an unfinished round has made things
  that live in storage and are not memos: tracked structs (and their ids, seeded between iterations: `last_stale_tracked_ids`,
  `seed_tracked_struct_ids`, `delete_of_stale`), `specify` values, accumulated values (`complete_cycle_query` asserts there are none), the
  persistence ownership that `insert` attaches (`ownership.attach`, memo layers `record_memo_layer`, `Retention`), and the flattening of
  a head's edges through the provisional memos it read (`flatten_cycle_dependencies` reads members' memos, which would be in the
  round). Each needs the answer to "where is it while the round is unfinished, and what does settling do": **this is the next piece
  of design, to be done before any of B.** The cases that exercise them: `cycle_initial_tracked_struct`, `cycle_output`,
  `cycle_accumulate`, `cycle_initial_dependencies`, `cycle_recovery_dependencies`, and the persistence tests of a cycle.
- **The design as tokens (2026-12-30; applied again at every blocker).** What must never happen: an output of an unfinished cycle (a
  memo, a tracked struct, a `specify` value) is read by anything but that iteration, or outlives its round. Guarantees, in the order
  they are collected: `Outside` (no query runs) -> `Session`/`Query` -> **`Round<'r>`** (the run of a recovering query is iterating:
  minted only by `execute_maybe_iterate`, lent down inside `Local`, so every producer already holds it through its query) ->
  **`Converged`** (exists: only the outermost completion makes it) -> `round.settle(converged)` consumes the round and gives
  **`Settled`**, which is the only thing storage takes; a nested head's completion gives **`Nested`**, which only the parent round
  absorbs. `MayPublish` is made two ways: by a `Claim` for a memo with no cycle heads, and by `Settled` for a round's memos, so a memo
  with heads has no way into a slot. A round dropped without `Settled` deletes what it made (it holds the `Zalsa`).
  Outputs: tracked structs are in the round's memos' `tracked_struct_ids` and are deleted with an unsettled round, kept by `Settled`;
  `specify` values are round memos of other keys, in the same typed chains; accumulated values: the round has no cell for them, so a
  member that accumulates is not compilable (the assertion in `complete_cycle_query` goes); persistence ownership is attached where
  `Settled` is spent, so no unfinished memo has any; flattening a head's edges takes `&Round`, which is how it finds a member.
  A read of a member looks in the round (current iteration, then parents) before the slot; a read of a head in its own path is the
  round's `previous`, which is the last iteration's, or the initial value; a new iteration rotates `current` into `previous`.
- **Where the guarantees were being dropped (2026-12-30), and the rule for the round.** `MayPublish` was made by `Claim::insert` from
  `&self` while the `Unlost` of every caller was bound to `_unlost`: fixed (`efc3c89d`): a publication's right is spent from the proof of
  its run. What is left of the same kind on this path: `InCycle::publish_initial` makes a `MayPublish` from a bare `Keyed` (the round
  replaces it); `Published._converged` is held and not read (`settle_members` judges members by `validate_provisional`'s run-time
  status, not by what `Converged` says); a member's claim is handed to its head by the flag `keep_for_head` and the list
  `claims().members()`, and the head finds each member again through `ingredient_at_function(..).memo(..)`. **Rule: what a producer
  holds is what it puts in, and what settling needs comes out of what was put in.** An entry of a round is put with `&Claim` in hand
  (only a claim's holder can put), so a member's key and memo travel together, and settling is a walk of the round's own entries,
  never of the claims' list and never a lookup by key. *Lifetime fact found by building it:* a cell the round writes through `&self`
  is invariant in the zalsa lifetime, and every reader under a head has its own shorter `'db`, so the entry cannot hold `Keyed<'db>`
  or the claim; it holds the lifetime-free part the claim proves (the tag) and the memo, and settling opens the slot again from the
  allocator, which says `Gone` (typed) if the struct died, and a member whose struct is gone has no slot to settle into.
- **Built, uncommitted (2026-12-30): B and C, with the old flags still in place.** Provisional memos live in rounds, not in slots. The
  head of a cycle owns a `Round` (owner key, parent) and lends it down inside `Local`; the head's iteration memos, its initial memo
  (`InCycle::put_initial`), and the memos of members and nested heads (`Ended::Unfinished`, `Alone::Unfinished`, `Claim::hand_up`) are
  put there with a `MayPut` that only `Unlost` makes. `Previous::under` and `memo_in` look in the round chain before the slot, so the
  status reads (`provisional_status`, `collect_all_cycle_heads`, flatten, `counts_for`, `validate_*`) see what runs under the round.
  A round that ends without converging hands its entries to its parent (`hand_to_parent`, a typed `Ingredient::absorb`); a head that
  converged carries its round in `Converged`, `publish_cycle` forgets the head's own entries, inserts the head, and `settle_members`
  walks the round's own keys: each ingredient settles the newest entry of each key that the last round reached
  (`validate_provisional`) into its slot through `Published::right`, and drops the rest with the round. `claims().members()` is no
  longer read. Cycle tests: 83/83 with three tests restated (accepted change in `cycle_initial_previous_dependencies`; the two
  `cycle_displaced_memo` tests, whose premise, a provisional memo displacing a slot's memo, can no longer happen).
  **D, built (2026-12-31), committed:** the old machinery is gone, each piece replaced by a token, not a check.
  - *Attempt numbers* (`Attempt`, `counts_for`, `stamp_attempt`): a round dies with the read that owns it, so nothing unfinished outlives an attempt.
  - *The claim-keeping flag* (`keep_for_head`/`give_up_when_done`): only `ClaimGuard::leave_for_head`, which consumes the guard and which
    `Claim::hand_up` calls, leaves a claim for its head; every other end gives it up. (`Kept::Member` in custody is state of the claims a
    task holds off its path, and stays.)
  - *`Unfinished` carries the round* it goes in (`Unfinished<'db, Db>`), made by `Unfinished::of(local)`; `hand_up` puts there.
  - *Reads are given a proof of where the memo was found, never a bare reference*: `Fetched` is `Settled` (only a slot makes one: it holds
    the memo, or is given it to hold) or `Unsettled` (only a round makes one: it puts a memo in, or finds one). Fetch, refresh, execute,
    recover and `Previous` return it; `report_tracked_read`, which asked a flag, is `report_settled_read` and `report_unsettled_read`; a
    lookup under a round says `Found::{Settled, Unsettled}` (flatten uses it).
  - *Laps replace `verified_final`, `ProvisionalStatus`, `validate_provisional`, `validate_same_iteration`, `validate_may_be_provisional`
    and `finalize_cycle_head`.* A round counts its head's iterations; what it holds was put in a lap. A member put in the current lap is
    reusable (`Unsettled::is_current`) and settled when the cycle converges; one put in an earlier lap is made again; one the final lap
    did not put is dropped with the round (also when a nested round is handed up: only its last lap's entries go). The flags bit and, without
    persistence, the field are gone; saved memos keep the field they always had, written as final.
  - A `specify` memo that read what is unsettled is published through the same `Alone` exchange as any run's result.

  **Dropped exchanges on this path: what is done and what is left.** Each is a proof that exists at one step and is thrown away, so the
  next step finds it again by a lookup that can come up empty, and panics (`unreachable!`, `expect`, `panic!`) or falls back when it does.
  A probe that never fires says the tests do not reach the state, not that the types do not allow it.
  1. **Done: where a run is placed** (`Placed`, made from the run's `Local` as it starts): no `Unfinished::of` lookup, no `Option`.
  2. **Done: where a query is.** `Inputs::slot` is a constant of the database and the query (`StoresJar::slot_in`, `Headed::head_slot`);
     a round keeps the slot of each query that put in it (`Round::slots`), and settling and handing to the parent dispatch on it
     (`at_slot`), with no number looked up and no `Absent`.
  3. **Done: cycle heads.** A head is a `HeadKey` (slot and id), made only from a query that says where it is or from another head;
     `CycleHeads<Db>` is typed by the database; the heads of a running frame wait in the handle by the frame's depth (`Waiting`, with
     what it accumulated); the walks (`collect_all_cycle_heads`, the convergence check, the iteration update) dispatch on a head's
     slot (`at_slot::memo_in`). The frame keeps only the heads a backtrace shows. A saved memo has no heads, so no number is read back.
  4. **Done: `Ingredient::enter` is given the reader's `Local`.** It made its own, dropping the rounds lent down from the iterating
     query, so a cycle that closed on a query below it had no round to put its value in and the read was refused
     (`parallel/cycle_nested_deep_panic`). A refused cycle is an event now (`lesson::found`) that says which rounds the reader runs under.
  5. **Done: the head's initial memo** is the `Hit` (item 10): the head's round records that its query was read in cycle, in this lap,
     by a reader that held the memo, and gives the head the proof with that memo. The `unreachable!` and `depends_on_self` are gone.
  6. **Done: `Outer`.** The outer head of a cycle is found in the rounds the run is under (`Placed::outer`: the outermost round whose
     query is one of the run's heads), and what comes of it is the proof (`Outer`, which holds the `Unfinished` the run hands up with).
     The search of the stack and of the claims is gone, and so is `Finish::of_cycle`, which made a participant with no round final.
     **Left of it, and why it waits for the handle's state (the `RefCell` rows below):** the proof is of a head's memo, and it is made
     where a read finds the memo (an `Unsettled`, or a settled one). The frame keeps only the head's name, because the frame's
     sidecar is a `RefCell` in `DbLocal` and cannot hold a reference that lives as long as a round. When a frame owns its heads and
     is lent down, they can be `&'r` headers, and the two panics have no state left to be in. A run with heads that has no hit and no outer head still panics, and the walk `collect_recursive` expects the memo of
     a head on the chain or in a slot (`expect`). Both rest on one fact: the memo of each head a memo names is held by a round on the
     chain (a nested head's, after it was handed up) or by its slot. A head's round is not always on the chain (a nested head's is gone,
     its memos are in its parent's), so the proof is of the memo and not of the round: whichever token is made for it has to be made
     by `absorb`, which is where the memo moves.
  7. **Looked at: `Found` and `MemoRef`.** `MemoRef` is a `&MemoHeader<Db>` and whether it holds a value: the part of a memo
     that does not depend on the query, in one copy for all of them (a measured choice, see `verified`). It is never dispatched by
     a number, and nothing a walk needs is forgotten, so it is not an erasure that a proof is lost in. At most a rename (`MemoHeaderRef`).
     `Found` only says settled or in a round, which is a proof, not an erasure.
  8. **Done: the misuse panics of a fixpoint are returned reasons.** A fixpoint that accumulated, a cycle initializer that made tracked
     structs, and a recovery function that introduced a cycle are `Reason::Unsupported` (`Unmet::Accumulated`, `TrackedInInitial`,
     `RecoveryCycled`), refused at the read that completes the query: a proof-bearing, public result that jung can match on, and not a
     panic. (The earlier idea of removing `accumulate` from cycle-capable queries could not state it: a descendant that is not in
     the cycle accumulates too.) **Left of it:** persistence ownership/layers of an unfinished member have no cells in the round.
  9. **Done: `ErasedMemo` is `MemoRef`**: the reference to a memo's header, which is what it is.
  9a. **Done: the iteration limit is a returned reason** (`Unmet::NoConvergence`). A cycle that has gone round `MAX_ITERATIONS` times
     was a `panic!` at three places; it is `next_iteration`, which refuses with the reason, and `tests/cycle_never_converges.rs` reads it.
  9b. **Done: a round holds `Valued<C>`, not `Memo<C>`.** Every memo that a run makes holds its value, but `Memo<C>` has
     `value: Option<_>` for the memos in slots, which may be spilled. `Valued` is made only from a value (`Valued::new`), is what
     `Ending::publish`, `Round::put` and the cells take, and becomes a `Memo` where a slot is to hold it (`into_memo`). So an
     `Unsettled` gives its value with no `Option` (`provisional()`), and the `expect` of the head's last provisional value is gone.
     `Old` and `Fetched` give `header()`/`value()`/`holds_value()` and not a `&Memo`, since a memo in a round is not one.
  10. **Next: the tokens the invariant needs.** A head in a run's heads is live while the round its query owns is on the run's chain and
     holds its provisional memo. Tokens, each made by whoever is entitled to it:
     - `Held<'r, C>`: the memo of a head that a round holds (made by `Round::put`, `Round::absorb` or a slot), which a `HeadKey` is
       given with, so the walk goes from a head to its memo with no lookup that can miss (the `expect` in `collect_recursive`).
     - **Done: `Hit<'r, C>`.** The round of the head records the lap its query was last read in by one that found it claimed
       (`Round::mark_hit`, which takes the `Unsettled` the reader holds), and `Round::hit` gives the proof, with the memo that was read,
       found where the reader found it (in the rounds the head runs under: a nested head's memo is in its parent's, from the lap before).
       It replaces the walk's `depends_on_self` and the `unreachable!`: head-ness is the hit. The first try wrote the record on the memo's
       entry and failed 20 nested-cycle tests, which is what the open case was: the memo that is read is not always in the head's own round.
     - `Outer`, made from an `Iterating` (the round of the head, which the run is under) and not from the owner's key.

- The oracle is the cycle tests (about 100 files, parallel and shuttle included); their logs assert which queries ran, so a stage
  is green only when none of those logs changed, except the one accepted above.

**Missing tokens (see "Dropped exchanges that remain" above):** the tracked structs and accumulated values that an unfinished round makes
are also in storage and have no cells in it; the recording of persistence layers has not been looked at.

## Step 3: proofs are handed on

The exchange (2026-12-29): every function that takes proofs says which of them its result still carries. None is lost: each is in
the result as itself or as part of a composite that implies it. The review question for a signature is "what went in, and where is each
of those in what came out?"

The criterion: a good breaking change exposes the proof to the caller, so that it can build on the guarantee. A token
dropped before a result is handed back leaves the caller (jung above all) to establish it again. The same holds inside salsa, more so:
a check that returns `bool` has established a fact and thrown it away, and the next layer trusts it or looks again.

The good shape, which the code already has in places: `claim.unlost() -> Option<Unlost>` and `publish(Unlost, ..)`; `Converged` to
`Published` to `settle_members`; `Stopped` to `Session::why`.

Outside, to the caller (**candidates from reading signatures; each to be confirmed before designing**):

| Where the proof is dropped | What is lost | What the caller does instead |
|---|---|---|
| `Detached<S, Db>::to_db(&db)` (deleted) | Which database the key is of: the result was a plain `S<'db>` | Keep the `Detached`; `attach` in a session |
| Cycle callbacks' input arguments | Which database a plain input struct is of | `query.adopt` looks it up again |
| Making a `Supertype` from a variant | Which variant, and which database | Done: `widen`, with the variant in the type (`Is<V>`) |
| A supertype key (`Many`) in the engine | Which variant it is, in every column, claim, edge and eviction list | **Next, below** |
| `Supertype` enums that repeat a variant through a nested supertype | The overlap is found when the database registers | Runtime assertion at `indices()`; a direct repeat is now a compile error |
| Cycle callbacks' `last_provisional_value: &V` | That it is unsettled | **Done:** `salsa::Provisional<'_, V>`, made only from an `Unsettled`, with no `Deref`: `value()` says that the reference is taken (`tests/compile-fail/a_provisional_value_is_made_by_a_round.rs`) |
| The rest of the public surface | **Not audited** | |

Inside (`fn .. -> bool` that establishes a fact):

| Function | The fact dropped |
|---|---|
| `verify_memo`, `memo::verified` | **Done:** `Settled::verified_by(check)` gives `Current`, which is what a read returns (`Fetched::Current`); what a claimed query had before it is `Old` (`Previous`), never a read's result. The header checks stay non-generic (one copy for all queries) and are given this memo's own header |
| `validate_provisional`, `validate_same_iteration` | This value may be used here (both go with step 2) |
| `ClaimGuard::holds`, `Claims::holds` | **Done (found 2026-12-31):** `Claim::unlost() -> Option<Unlost>` makes the token from the `bool`, in the one place that finds it |
| `Claims::lost_above` | **Done (found 2026-12-31):** returns `Option<Lost>` |

Order: verification first (a verified memo that only verification makes, which reads take), after step 2 has removed what step 2
removes. Then an audit of the public surface. **From now, every step says what proof its caller ends up holding.**

### Next: the engine keeps the case

`Id<Many>` is the engine's key for **every** query, not only supertype ones (`tag.many()` in claims, eviction, `DatabaseKeyIndex`), and the
columns of a supertype query search the variants (`guard`, `try_guard`, `tag_if_a`). The model: the case is in the type of what holds the
key, so a store is `Stored<Super, Is<V>>` per variant (same bytes, a different type), an edge keeps the index of the query and a place in
it, and rerunning picks the typed store by the index and reads a key that already says its case. No byte of a key or an edge grows.

**Code size, measured (2026-12-30, `eviction` bench, release, `nm -S`, at `e7ad2481`).** One query is 19,078 bytes in 42 symbols:
`execute` 3,754 (three instances), `maybe_changed_after` 1,824, `refresh_memo_cold` 1,498, `cycle_found` 710, `enter_heads_of` 481, the
rest smaller. The hit path has no symbol of its own: it is inlined into the caller. So:

- **The case must not parameterize the engine.** If `IngredientImpl<C>`'s methods were generic over it, each variant would cost most of
  19 KB per query: a supertype query of five variants would be about 95 KB, for a library whose point is many queries.
- **The case is exchanged at the door, for what the engine needs.** `attach_case` and the typed store hold `Is<V>`; what they hand to
  the engine is the page directory of that variant (a `&Dir<M>`, chosen by a field of a tuple, with nothing to search). The engine is
  generic over the query and the reference, not over the variant. A supertype's directories become a tuple in the order of its variants,
  `Is<V>` selects by type, and the `Box<[(IngredientIndex, Dir)]>` and its `find` and `not_of_a_struct` panic go.
- **Found by the measurement, and fixed:** the cycle rule cost every query that cannot recover about 1.2 KB, as `cycle_found` and
  `enter_heads_of` were methods of the query's ingredient and used nothing of the query. They are `function/lesson.rs`, written for
  the database: one copy of each, not one for each query. One query 19,078 to 17,850 bytes; the rule is the same; instructions of a hit
  and a miss are unchanged (94,305 and 466,737). The rule: **code that does not use the query's types is not a method of its
  ingredient.**
- More of the same class is a follow-up, below.

Not designed in detail: `TypedSlot` is (column, guard) and would be (directory, position). That is the core of the engine's reads, so it
is its own step, with instruction counts for the hit path before and after.

## Step 4: a cycle's proofs are kept (active; rewritten 2026-12-31 from the whole plan read against the code at `044ac327`)

The cycle protocol decides who drives a cycle, whether it converged, and whether the head was read, and it used to decide them from
names and flags, not from the proofs that its reads held. Each was a proof that was held, dropped, and bought back by a search.
**Exchange, never discard** is the rule this step applies, and its test is that a function that can fail to find a memo has no caller
that could have been handed it. Rule for what is left (user): a fallible operation is a `Result`; an invalid state is designed away.

### What was dropped, and where it stands

| # | Held, then dropped | State |
|---|---|---|
| 1 | The memo of a head, in the read | Done: `Anchored::resolve` reads facts, looks up no memo, has no failure (`b6f91c1a`, `d098a39c`) |
| 2 | Whether the memo is a round's or a slot's | Done: `Found` is not collapsed |
| 3 | The memo the reader read (`mark_hit`, `Round::hit`) | Done and replaced: `Read`, `mark_hit`, `Round::hit` are gone; a head's start says whether it is read (`Last`, `Start`, see below) |
| 4 | Which round holds a head (`Placed::outer`) | Done: the entry keeps what drove it; completion is a match on (`Placed`, `Caught`) and a participant is given `Outer::of(parent, driven)` |
| 5 | The heads: three copies | Done for the frame (`Reach` is one value, `00d53dd5`, `dba493e6`). `Anchored` and `max_iteration` are the turn's data and were not re-examined |
| 6 | The head's own previous memo | Done: `Carried` crosses a lap by value; `removed` is gone; `Start` says what a lap runs from and compares with |
| 7 | "Not reached by the last lap", written twice | Done: `round::reached` |
| 8 | Which head, which round: `Failed::defect(String)` | Done: no `Defect` in `src`, and `Reason::Defect` is gone |
| 9 | A settled memo keeps the heads it was made with | **Open: 4.5.** `was_cycle_participant` reads "are the heads non-empty" in seven places; the type is the provenance |

Cells: `Round.lap` is a plain field, the iteration is lent (`1af15177`), `Read` and `CycleHead.removed` and `AtomicIterationStamp` are
gone. What is left is the arena's `OnceCell` inside `Unfinished` (4.0, done as far as it goes: a put is the use of a right that names
its key; the cell stays because a body holds `&Output` into a round memo while later puts go on).

### The state machine, as it is and as it must be

The parts, read in the code:

- **The round of a head**, one run of the head (`Round<'p, Db>`: head, claim, parent, a lazily made box of per-kind lists, lap,
  iteration). It is not typed by kind. The head's loop is (`execute_maybe_iterate::<C>`).
- **An entry** of a kind's list in a round: tag, lap, the memo, and what drove it (`Driven`, which is a `HeadKey`: a name).
- **The frame** of a running query holds `Waiting { reach: Reach<Db>, known }`. It has no lifetime, so it cannot hold a reference into
  a round.
- **The reader** is `Query<.., Owns>` or `Anyone`, and its standing is `Heading(&Round)` or `Beneath(Option<&Round>)`. A read of a
  claimed head goes through `recover_in_cycle`, which is handed `Iterating`, the round of *that head*, found by the claim: it finds the
  head's entry in that round's chain by `verified_head` and `adoptable` (one rule for the reader and the head), or runs `cycle_initial`
  and puts the entry in that round (`put_initial`). A read of any other unsettled memo finds it in the reader's own chain by
  `newest`.

| # | Exchange | State |
|---|---|---|
| 1 | a key → claim `Mark` or `Cycled::{OnPath, Kept, Elsewhere}` | have |
| 2 | the kind → the reader's role (`Owns` in `Query`) and its standing (`Heading`, `Beneath`) | have (`cf065d77`, `a2ce2321`, `de7aff44`) |
| 3 | `Iterating` (the head's round) + the key → `Head` (the entry adopted) or `Reusable` (the entry put) | have; the round is found by the claim (`Result`-shaped, see below) |
| 4 | an entry + the standing → what the frame is told (`Reach`) | have, **but the row decides own or outer by comparing keys** (`driver.head() == self.0.owner()`) |
| 5 | the frame's `Reach` × the placement → `Final`, `Participant`, or a head | have: `try_complete_query`, **one cell of it is not a state** (below) |
| 6 | what a lap starts from → what it runs from and compares with | have (`Start`, `Last`), **two owners of head-ness** (below) |
| 7 | `MayPut` + round → an entry | have; `put_own` makes the `Driven` of the round's owner as it writes |
| 8 | the turn → `Again`, `Converged`, `Nested` | have |
| 9 | `Converged` → members final | have |

### What is still representable and invalid (the census, 2026-12-31)

1. **A head is a head by two owners.** For a head that starts with a memo it holds (`Last::Adopted`), the frame's fact says so (the
   body read the head). For one that starts with none (`Last::Unseeded`), the round's own entry says so. `Start` picks which, so the
   two cannot disagree *in the cases it separates*, but the frame still holds `Itself` for an unseeded head, which nothing reads.
2. **The cell:** an `Unseeded` head whose frame holds `Itself` and whose own round holds no entry of it this lap finishes as final
   with the frame's heads dropped (`try_complete_query`: `seed` is `None`, `outer` is `None`, so `complete_without_cycle`). I traced
   whether it is reachable (an entry handed up to a parent keeps its driver, becomes `Earlier` there, and only `Reusable` ones are read)
   and found no route; nothing has run to confirm it. It is representable and given a meaning, which is the wrong way round.
3. **The rows compare keys** to decide whether a read is of the reader's own round or of an outer one (`Standing for Heading`). The
   entry does not say: it holds a `Driven`, which is a name. The comparison stands for a type.
4. **`Driven` is a name** (`HeadKey`), not the identity of a run: an earlier run of the same head cannot be told from this one by it.
   Currency rests on two facts (below) and not on the type.
5. **The completion finds its own entry again** (`Last::seed`, `Unseeded`: `round.newest::<C>(tag)`), which is an `Option` that the head
   has no way to have been handed.
6. The doc comment of `Heading::unsettled` described an arm (a memo that names the head makes the reader a head) that was moved into
   the completion (`read = caught.is_head() || heads.head_of(me)`) in `044ac327`; it is corrected with this revision.

What is *not* an invalid state, by the rule: the lookups of the round by name (`Local::round_under`, `InCycle::iterating`,
`Round::made_under`, `driver_of`, `iterating`, and `Taking`). A key can be claimed on the path and have no round (it does not recover,
it has not made one yet, or another handle has the claim), and the answer is `Failed::cycle` (`lesson::found`). They are `Result`-shaped
and stay. So does `Beneath(Option<&Round>)` for a kind that does not recover: running under a round or under none is a fact of the call.

### What was done out of order, and what it depends on

From `dba493e6` to `044ac327` I built `Reach`, `Caught`, `Last`, `Start` and `Driven::of` above a floor that is not there: the entry
does not say whether it is its round's own or an outer head's (census 3), so the frame's fact (`Itself`) is a second copy of what the
entry should say. They are correct by their tests (421 targeted, 5 skipped, passed) and none of them was wrong to have; but each of
`Itself`, `Both`, `Last::seed` and `Start::last` stands on a comparison and is expected to shrink or go when the floor below is built.
The plan's earlier statement that the cell "is the arena's (4.0)" was wrong: 4.0 is how the round's cells are written, and is done.

### The floor, and the order from it

**The three answers.**

1. *Must never happen:* a head's completion decides "I am a head" from something other than what was read through its own round, or
   a read is told that it read its own round when it read an outer head's (or the reverse), or a head's fact exists with no entry behind
   it.
2. *The value:* an entry that says, by the door it was put through, whether it is its round's own (`Own`) or driven from outside
   (`Outer(Driven)`); and a proof that a read went through an entry of the head's own round this lap (`Heard`), which only a read that
   holds the entry issues.
3. *Who makes it:* `put_own` makes `Own`; `Outer::of` and `Round::absorb` make `Outer`, and the round converts `Own` to `Outer(its
   head)` when it hands entries to its parent. `Heard` is made only by the row of a `Heading` standing, from the entry it was given.
   Nothing is made from `&db`.

**The machine (decided 2026-12-31).** One head `H`, one run, one lap. The only thing that says whether `H` is a head in this lap is
the **seat**: `H`'s own memo of the lap, and whether a read went through it. The frame says nothing of it.

| Seat | What it is | Made by |
|---|---|---|
| `Bare` | `H` starts with no memo it holds and nobody has read it | the start: `Start::First { above: None }` |
| `Held(e)` | `H` holds the memo `e` (its own, carried in; or one a round above left that names it) and nothing has read it | the start: `Start::Carried(e)` (`put_in`), `Start::First { above: Some(e) }` |
| `Read(e)` | a read went through `e` this lap: `H` is the head of a cycle, and `e` is what it compares with | `enter` from `Bare`, `hear` from `Held` |

The frame has two states: `Clear`, and `Driven(d, heads)` for a read of what an outer head drives. Its heads are data, a set of
names that grows with every read; they decide nothing.

| Transition | Exchange: what is held → what is made |
|---|---|
| `open` | the lap's `Start` (consumed) → a seat: `Carried(e)` is put in the round (`put_in`) and is `Held`; `First` is `Held` or `Bare` |
| `enter` | a reader of a claimed `H` with `Bare`, its `Iterating` and the kind's initial value → the entry, put as the seat of `H`'s round, and the proof `Heard` of it: the only way out of `Bare` |
| `hear` | a reader with `Head` (the entry adopted) of a `Held` seat → the proof `Heard`, recorded in `H`'s round for the lap |
| `tell` | a `Fetched` + the reader's standing → the frame: `Driven(d, heads)` for an outer head's entry, and heads only for one that `H` drives. **The entry says which** (`Driver::Own` or `Outer(d)`), as it was put, so no row compares keys |
| `complete` | the frame × the seat → four results: (`Clear`, not read) final; (`Driven`, not read) participant; (`Clear`, `Read(e)`) the outermost head, with `e`; (`Driven`, `Read(e)`) a head that another drives, with `e` |
| `turn` | `Read(e)` + the outcome → `Again` (`e`'s memo is carried, and the next lap opens `Carried`), `Converged`, or `Nested` (the round is handed up, and its `Own` entries become `Outer(H)`) |

All six cells of the seat × the frame exist and have one meaning each; a frame with heads and no driver is a read of `H`'s own
entries, and it is the seat that says so.

**How the machine is carried: a newtype for each state, unified by a trait, so the truth table is the set of impls (user: "newtypes
for states, unified through a trait"; "it is like making a truth table").** No state is a variant that a `match` takes apart inside
the engine; each is a type, and what differs between them is an associated type or a method that only that type has.

| Family | Newtypes | The trait, and what each fixes |
|---|---|---|
| The seat | `Bare`, `Held<'r, C>`, `Read<'r, C>` | `Landing`: `type Frame` is the frame state that can complete with it, and `fn complete(self, frame) -> Outcome`. `enter` is a method of `Bare` only and gives `Read`; `hear` is a method of `Held` only and gives `Read`; `Read` has no method that returns a seat that is not read |
| The frame of a head | `Clear`, `Driven<Db>` | `Reached`: `fn tell(self, entry, door) -> Self`, the frame after a read; a frame of a `Beneath` standing is only ever one of these two, and has no type for "read its own round" |
| What an entry says | `Own`, `Outer<Db>` | `Says<S: Standing>`: one impl for each pair, so `Own` read by `Heading` is `hear`, `Own` read by `Beneath` is `Outer(the head of the round it was found in)`, `Outer(d)` read by either is `Driven(d)`. Four impls, no key compared |
| The door | `Here`, `Above` | the find reports which; it is the position in the chain, known where the entry is found, and it picks the impl |

The completion is then `impl Complete<Clear> for Bare`, `Complete<Driven> for Bare`, and the same for `Held` and `Read`: six impls,
four meanings (`Bare` and `Held` complete alike, as not read, and share one body through the trait's default), and a seat and a
frame that have no impl together do not compile. The one place the states are a runtime value is where the world gives one: the lap
ends and the run says which seat it landed in (`Landed`: `Bare | Held | Read`), and the entry read says which it is (`Own | Outer`);
each is matched **once**, at that boundary, into the monomorphic code above, and nothing after it matches again.

**The entry carries its state (user, 2026-12-31: "the newtype pattern works for any stateful or ordered series of transitions, so your
own entry can carry as much type level information as you care to give it; you have to make the semantics explicit").** The tie that
this section first called unchecked was a lifetime I had no storage for; the entry does not need one, because what has to be known is
*how it came to be in the round*, and that is a type.

- **The entry is `Entry<C, Role>`, and each role is a list of its own in the round's cells for the kind.**
  - `Seat`: the head's own memo of the lap. Only a kind that recovers has a list of seats (the kind says so by an associated type,
    `C::Seats`, which is `()` for one that does not, so the others pay nothing). Made by `enter` (a reader, from `Bare`) or by `put_in`
    (the carried memo, from `Held`).
  - `Member<Own>`: the memo of a run that was driven by the round's own head. Written only by spending a `Heard`.
  - `Member<Outer>`: the memo of a run driven by an outer head `d`. Written only by spending that `Driven`.
- **Two tokens, both zero-sized or names, both born and spent inside one lap of one run.** `Heard` is issued by `enter` or `hear`, each
  of which holds a seat entry; it goes into the reader's frame (`Reach::Own`), and the frame is made again for each lap; the completion
  of that reader spends it, with the `&Round` that its `Local` holds, to write a `Member<Own>`. So a `Member<Own>` in the round means a
  `Heard`, which means a seat entry was held by a reader of this round: by the flow of the token, and no lookup, the seat is there.
  `Outer` holds the `Driven` (a name, as the heads are) of the head found above, and is read by other laps and runs because it says
  nothing of *this* round.
- **What a find returns is the role and the lap, as types.** `Here<Reusable<Member<Own>>>` is a read of what this round's head drives,
  and the row for it on a `Heading` standing is `hear`; the same on a `Beneath` standing is `Outer(the head of the round it was found
  in)`. `Above<..>` is never `Own` to the reader: the entry is `Outer` to it, converted by the round that hands it up.
- **The life of an entry is an ordered series, so each step is an exchange that changes its type:** put (`Fresh`, by role) → read (a
  `Heard`, or a `Driven` in the reader's frame) → carried to the next lap (the seat's memo by value, `Carried`) or handed up (`absorb`:
  `Member<Own>` becomes `Member<Outer>` of the round's head, in the parent's list) → settled into a slot, or dropped with the round.
- **What the completion holds:** `Held(e)`: the loop has `e` in hand (carried, or adopted from above), and whether it was read is the
  round's record of a `hear` for the lap, which is a lifetime-free write made by a reader that held `e`. `Bare`: whether a seat entry
  was written (the list has an entry, or none), which is a valid state of the list and needs nothing in the frame to agree with. In
  neither does the frame's heads decide anything.

**The record of a `hear`, and why nothing is left over.** The record is a field of the head's own round, a write-once chain written
through `&Round` like the entries, so it is of this run by ownership: another run has another round value, and a record cannot be in a
round that is not its run's. It is of this lap by `next_lap(&mut self)`, which the owner alone calls between laps and which empties it
(it already rewrites `lap`, `iteration` and `driving` there), so it carries no stamp and nothing compares laps. An adopted entry of a
round above is never written to: the head's record says it was read, and the head holds the entry in its `Start`.

**A. Done (2026-12-31): a driver is a position, and the rows compare nothing.** Found by reading, and not in the design above: whether a
driver is "the round's own" is relative to who is looking, and it changes when a memo is handed up. A nested head's completed round is
absorbed into its parent, and the head that drove what it made is then *below* the holder and not on the chain at all; a nested head's
own memo, handed to its parent, is driven by the head that was one round up and is now the parent's own. So the entry holds
`Up::{Own, Above(n), Below}`, relative to the round that holds it; a find reports `Depth` (the rounds between the reader's round and the
one it looked in: `Round::find`, `Round::made_under`, `Iterating::at`); `Reusable` and `Head` carry it, `Driven::of` and
`Reusable::driver` tell it as the reader sees it, the rows of a `Heading` standing are a match on it (`Own` is itself; `Above` is
driven by a head one round nearer the parent, which is where what it makes is put; `Below` is driven as it is), the rows of a
`Beneath` standing are one arm, and `absorb` hands an entry up by `handed_up`. `Driven` keeps the head's name for the heads, and no
row compares a name. 421 targeted tests passed (5 skipped), `cycle_nested_deep_panic` 5 of 5, the default-feature cycle tests 121,
clippy clean on four feature sets, no `unsafe`. **Not done, and B's:** `Entry<C, Role>` in separate lists by role, the `Heard` token,
the seat, and the completion's `head_of(me)`; what `Up` does not say is whether a read went through the head's seat. `Fetched`'s
size grew by the `Depth` (`Reusable` and `Head` are a word wider); `claim_path` is not measured.

**B. The seat: read against the code (2026-12-31), and not built as designed.** Two facts found by reading, each of which the design above
did not have:

1. *The frame's heads are data that eight places read*, and the own-round ones are among them: every completion (`ActiveQuery::complete`,
   `reach.into_heads()`), `specify` (`reach.caught()`, `into_caught()`), the backtrace capture (`reach.heads()`), the verification of a
   head's closure (`Anchored::resolve` reads the heads of every running frame through `local.running()`), `has_cycle_heads` (the early
   return of a first lap that read nothing), `take_reach().into_heads()` after a recovery function, and the two matches of
   `try_complete_query` and `Placed::alone`. Moving a head's own-round heads from the frame to a record in the round, so that the frame
   can have no `Itself`, means every one of them reads both, and the cell of the census is then a record with no entry instead of a
   fact with no entry: the same state in another place.
2. *A brand cannot tie the seat to the frame.* A brand is a lifetime made fresh for one round, and a round is the head of a chain of
   rounds (`parent`), each with its own, so what a reader holds of the chain is of different brands at every step: a chain of different
   types needs an existential, which is erasure. The head's own guard could hold a branded seat, and a reader in another kind's frame,
   through the claim, cannot be given it without one.

So the cell stays representable, and what holds it is stated here as one invariant, with the three functions that carry it: **an entry
that says `Up::Own` of a round is in that round only if the seat of that round's head was entered in the lap**. A `Driven` with
`up == Own` is made only by `Driven::of` from a head's memo that a round holds and by `Reusable::driver`, which is an entry in hand
(`round.rs`); an entry with `Own` is written only by `put_own` (the seat) or by `put` with a `Driven` a read made, into the round that
the reader runs under, which is the round that the read was `Own` of (`Placed::Under(round)`, the reader's innermost); and `absorb`
turns `Own` into `Below` and `Above(1)` into `Own` when a round is handed up, so an `Own` entry in a round is from a lap of that round's
own head. What the completion does in the cell (`seed` is `None` for an `Unseeded` head whose frame says `Itself`) is to finish as
final; it has no test that reaches it, and none was found by reasoning, which is the weakest claim in step 4 and is said so.

What is built from the design of B and is kept: the machine is the semantics (the seat's three states, the frame's two facts, the
exchanges); `Start` and `Last` are the seat's start; `Up` is A. What is not built: the `Heard` record in the round, the roles as lists,
and `Reach` reduced to `Clear | Driven`. Cost and benefit, since the benefit is not the cell: a smaller frame and one owner of
head-ness, at the price of changing eight readers of the heads; not taken.

**C. `Driven` loses its key** where the door says which (`Own` needs no name). The heads set keeps names, as it is a record for the
backtrace and for facts; only what decides stops reading them.

**D. 4.5, `Provenance`** (`Plain | Cycle` on a settled memo, for the seven readers; the serialized field stays written empty, so the
saved format does not change).

**E. The small sites** (below), each standing on nothing open.

Each of A to E: the three answers are shown and heard first; the tests named; no `unsafe`; clippy on four feature sets; the unsafe
diff checked. Tests for A and B: `--lib`, `cycle*`, `fallible`, `dataflow`, `backtrace`, `persistence`, `salsa_flatten`, `parallel`
(cycle tests), shuttle if claim code changes. What pins the comparison of a lap is three tests that fail when `Start::last` is made to
answer `Unseeded` (`cycle_unchanged_nested`, `cycle_unchanged_nested_intertwined`, `cycle_nested_converge_early`);
`cycle_nested_head_above` pins that a nested head whose cycle is gone is a member and does not iterate, and not the comparison. No
test can reach the cell of census 2, if the trace is right, so its removal is shown by the type and by no longer compiling.

*Currency of facts* needs no `admit` today: a fact lives in a frame, which is made again for every lap, or in a memo that a read is
given only if it is `Reusable`, which is the lap in its type. That rests on those two facts; whoever changes either revisits it.

### The small sites on the cycle path

Counted at `8a6ccc0c` (explicit `panic!`, `expect`, `unwrap`, `assert!`, `unreachable!`, `Failed::defect`; an index that can be out of
range is not counted). Done: a thread's number is `NonZeroU32`; `specify` is given the `SlotGuard` of the struct the query made and the
right to specify is spent in specifying (`059d1920`, `e582df99`; a struct specified by two different functions needs a second right);
the two `Defect`s are gone. Left:

- (Note 2026-12-31: `seed_iteration` has no assert now; the two are in `reset_for`: see W1.) `active_query.rs` `assert!(input_outputs.is_empty())` in `seed_iteration`: the frame is from `Spare`, so it is empty; it is a state of
  the guard (`Fresh`), done in `125fb520` for the seeding and to be read again for this assert.
- `fetched.rs` size locks are compile-time and stay.
- `ClaimGuard::drop`'s `thread::panicking()` is the user's panic passing through, not the engine's, and stays.

### What stays as decided, and what is withdrawn

- Decided: a recovering kind is written in the query form and says `Owns` in its `Query` (the user's API choice); the frame owns the
  round it iterates and lends it; no unwinding (a cycle is handled where it is met; the `Met` signal is **withdrawn**); a round is
  lent down and written through `&mut` only by its owner between laps.
- Not decided, and not needed by A to E: that a claim owns its round from birth ("no option"). The plan reclassified finding a round
  by claim as a `Result`, so it is not built.
- The `Option<&Round>` argument through `Ingredient` (about ten implementations ignore it) repeats what the `Local` holds and goes when
  the role does; it is not started.

Measured at the end of 4.3 and not since: `claim_path` instructions. Measure once when A and B are done, default and `persistence`,
including `Fetched`'s size and the duplication of the cold read per role.

## Follow-ups (not the active step: return to them, do not start them from inside another)

- **The handle's state is behind `RefCell`s and `Cell`s: each is a guarantee that is hidden from the type system.** Anything that holds the
  shared `Local` can take any of them, and two borrows at once are found by a panic (found 2026-12-30: `if let Some(lost) =
  zalsa_local.claims().lost_above(depth) { start_again(..) }` keeps the `RefMut` alive in the block, and `start_again` borrows the claims
  again: `RefCell already borrowed`, ten `parallel` tests). Each cell, and what it stands in for (about 150 call sites in all):

  | State | The guarantee it hides | The token that would say it |
  |---|---|---|
  | `query_stack` | Only the running computation pushes and pops, in order, and what runs inside adds to the top frame only | The running frame, lent `&mut` to what runs in it |
  | `claims` | The claims that a read took are given up by that read, nested in call order; `Unlost` and `Lost` are already proofs of it | The claim stack, lent `&mut` down the read path and exchanged on the way, as the round is |
  | `staged`, `heads` (`Waiting`) | What a frame accumulated and the heads it depends on are the frame's own | Owned by the frame, deposited into through the frame |
  | `why`, `taught`, `learnt`, `lessons` | The reason a read gave no value belongs to the `Stopped` it returned, and `Learnt` is a proof that was dropped into a cell; it travels out of band because `Stopped` has no size | The reason is exchanged where the `Stopped` is caught (`Session::why` consumes it), and what is learnt is in what goes back |
  | `most_recent_pages` | The right to write a page is this thread's alone (`PageWriter` is already that proof, held in a cell) | Owned by the computation, not found in a map by anyone with a `Local` |
  | `lanes`, `extra_lanes` | The pools' slots dealt to this thread are its own | The same: owned, lent `&mut` to the one that writes |
  | `unrecorded`, `unrecorded_frame`, `unrecorded_durability` | A scope that does not record is nested in the ones around it, and gives back what it changed | The scope owns what it restores (`UnrecordedScope` holds the previous), and what reads under it is told by it |

  The root is one missing guarantee, **that the computation that runs on this thread is the only one that touches the thread's state**, and
  a second, that a refusal carries its reason. The first is a `&mut` that is threaded through reads (`in_query(query)` with a `&mut Query`,
  which Rust reborrows for the nested read, so the borrow checker does what the cells do at run time). What it costs is the reason there
  are cells: **a panic unwinds through the queries** (cancellation is one), and today a `Drop` guard pops each frame with the shared
  access. With `&mut` threaded, nothing under the guard can be borrowed while it exists, so unwinding is repaired where it is caught (the
  session boundary resets the state), not by each guard; and what `with_attached_local` reads for a diagnostic, with no database in hand,
  **Settled (2026-12-30), after the wishing tree was read:** a thread's state is a lane that its handle owns and that is shown to each
  call, and what crosses threads is consumed, never shared. The exclusive owner is `Outside`, which is already the proof that the holder
  is outside every query, and which every persistence root (`save`, `restore`: 56 signatures) already holds. Two kinds of state:
  *per session* (stack, claims, heads, staged, the reason cells, the unrecorded counters) is born with the session and is unique by
  construction, so `Outside` owns it and `session(&'s mut self, ..)` lends it; *across sessions* (pages, lanes, extra lanes) is
  swapped with the handle at open and given back at close, with whatever a concurrent session left released to the pools, so there is no
  failure state and no lock. `Outside` holds no storage handle (a second `Arc` or a `Weak` would make `cancel_others` wait for ever or
  `Arc::get_mut` fail). The database then has no door to the state, and the host-callable `Database::verify_persisted_*` methods take
  `&mut Outside`. An engine callback (`engine_session`) is a root of its own, with a fresh state, which is more correct than sharing
  the stack of the query it was called from. Done on the way: verification, accumulated reads and `keyed` reads take the reader's
  `Local`; `report_untracked_read`, `check_cancelled`, `backtrace` and `current_query_inputs*` are `Session` methods (the database
  and the thread-local no longer read the stack, so nothing aliases a `&mut`); the thread-local is an address and holds no pointer
  (two `unsafe` blocks gone); the cancellation token has its own door (`ZalsaDatabase::cancellation`). The dead-read event of a
  tracked struct lost its backtrace, because the read has no state to take one from. **Done since (2026-12-30):** (K3b) verification, fingerprinting and keeping take the caller's `Local`, so no inner function makes one; (K3c-1) the engine callbacks (describers, ownership resolvers) take the `Local` of the read that calls them; (K3c-2) `Outside` owns the state of a session (`DbLocal`), `Storage` keeps only `Parked` (the token, and the pools a thread has been dealt, which a session is lent and gives back in `Lent::drop` however it ends; a session nested on the same handle is dealt what is new and the second return is released to the pools), `ZalsaDatabase::zalsa_local`/`zalsas` are gone, `Identity::of_is` is the proof that a database is the one its `Outside` is of, and the host's persistence roots (`keep_variants*`, `verify_*`) take `&mut Outside`, so each thread names its own. `Session<'s>` now holds the `Outside` borrowed for `'s` (a helper that names `'s` takes `&'s mut Outside`). **Left:** (K4) the cells of `DbLocal`. They are interior because a query body is given the state shared (`&Query`); making them plain fields means a query body is given it `&mut`, which changes the signature of every tracked function and of `Query` (see the design questions answered in the session for K4), then `ClaimGuard`/`ActiveQueryGuard` give way to the release in `Lent::drop`, and the cycle-head panics become unrepresentable (heads lent `&'r`).
  **Status 2026-12-31: K4 is done** (the frame is owned by its guard, `Local` holds `&mut`, the cells are plain state). What is left of what
  it hid is step 4. The paragraph below is the measurement that planned it.
  **Measured (2026-12-30, a throwaway worktree): making `Local` non-`Copy`, holding
  `&'r mut DbLocal`, is 32 errors in the first wave, not hundreds**: 24 of `zalsa_local` used after it was passed by value (`fetch.rs` 11,
  `execute.rs` 7, `session.rs`, `lesson.rs`, `specify.rs`, `maybe_changed_after.rs`: each is a call that takes it by value and then goes on,
  so becomes a reborrow), and the structural ones, which are the design points: `ClaimGuard` holds a `Local` and hands copies out
  (`sync.rs`), `Session`'s accessors do the same (`session.rs`, three), and `attach.rs` moves one out while it is borrowed. The second wave
  (lifetimes of what is lent out of `self`, the guards) is not counted. So the order is: **(1)** a claim does not hold the handle: a read
  owns the claims above the depth it began at and gives them up where it exits, with the unwinding repaired at the session boundary
  (`session.rs` catches at three places); **(2)** `Local` is `&mut`, the 24 calls reborrow; **(3)** the cells go one row at a time, each
  to the owner the table names. It is a step of its own that reaches every read and every tracked function's signature
  (`&Query` becomes `&mut Query`, a mechanical change in tests and in jung): to be designed from this table, one row at a time.
- **Per-query code that does not use the query's types.** The rule, found with `lesson.rs`: code that does not use a query's types is not
  a method of its ingredient. Measured at `9aa8eae1` (eviction bench, release, `nm -S`; three queries in it): `execute` 9.8 KB in
  all (it uses the value type, so mostly stays), memo drop glue 7.9 KB, `maybe_changed_after` 1.8 KB per query, `refresh_memo_cold`
  1.5 KB, `read_missed` 0.6 KB, `mark_validated_output` 0.5 KB, `provisional_status` 0.4 KB, `claim_word` 0.3 KB. Each is to be read for
  what in it names the value type, and the rest written for the database (or for the memo header, which is already erased). Done
  well it also makes the typed-directory step smaller. Measure with the same command, one commit for each function, instructions of a
  hit and a miss unchanged.
- **The cycle rule's registration check for nested supertypes** (`assert_supertype_no_overlap`) is the one runtime assertion left that
  could be a type: see the table in step 3.

## After these

- Reads by `&mut Query`: removes the `RefCell` list of claims and the stopped mark. Breaks every query signature.
- Tracked functions `async`.
- A memo owned and not a raw pointer (about 11 `unsafe` sites).
- jung and Cordial move over. Full suite and, if the `unsafe` diff is not empty, Miri at plan end.

### What callers have to change so far (for `jung-migration.md`, which does not have it yet)

- A read cannot leave its session or query: copy it, or use it inside. Accumulated values the same.
- `TrackedFn`, `KeyedFn` and tracked-function handles are gone.
- Cycle callbacks take `&salsa::Query` first, not the database.
- A cycle with a query that cannot recover now converges where it used to fail.
- Sessions are opened by an `Outside`, which comes with the storage; `with_query` goes.
- Every write, cancel, save, restore, eviction and memo-layer call takes `&mut Outside`: `set_field(&mut outside, key, &mut db)`;
  `db.synthetic_write(&mut outside, d)`. A closure that writes takes the token as a parameter, as it would hold the borrow otherwise.
- (Step 2) `cycle_initial` is no longer offered the value of a member that left the cycle.
- (K4) A query body is given `&mut Query` (a session, `&mut Session`): tracked functions take it, and so do the getters that read inside
  one; `Queries::pick` takes `self`; the closure of `keyed::unrecorded` takes the session. `Local` is exported in `plumbing` for the
  macros. `Session::backtrace` is not an `Option`.
- (Step 4) `Reason::Defect` was added in step 4 (`f213c3a9`) and is gone again (2026-12-31, `b653d769`): nothing that was released had it.
- From earlier: a `.unwrap()` on a read panics under cancellation; `unwind_if_revision_cancelled` is `check_cancelled()?`;
  `Cancelled::catch` and `try_accumulated_in` are gone.

## Working rules

- Between edits run only the tests of what changed (`--lib`, `--test NAME`). The full suite once, at the end of the whole plan, or when
  a change reaches every test: never at the end of a step (a step is hours, so that is constantly), and never as insurance. Shuttle
  only when claim or waiting code changes.
- Never two cargo runs at once. `CARGO_INCREMENTAL=0`. Gates before commits: run, read the output, then commit.
- Lint the feature sets that compile what changed, and no more (never `cargo hack` unless asked). Changed test files: `--all-targets
  --all-features` and `--all-targets`. Changed `src/` that is gated by a feature, or a module declaration (`mod` lines carry the gates
  of their neighbours: that is how `outside` broke the default build): add `--no-default-features --features macros --lib --tests
  --examples` and `--features persistence --lib --tests`, each as far as the gate touches it. `cargo fmt --check`. Fix every warning;
  no `allow`.
- Instructions by callgrind, per `benches/CHECKPOINTS.md`. Say what was run and what was not.
- Push only the salsa branch and only when useful; never push rust-analyzer; never force. `prototypes/` is never committed.
