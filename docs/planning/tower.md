# The tower: bachata's type safety design

Written 2027-01-02 at `1a6c78b5`. This is **the plan**. `active-plan.md` is the log of how the tree got here (2,800 lines of dated notes, some of them
superseded by the code: it is history, and its numbers are not to be trusted without the checks in §9). `watershed.md` is the design of the top
floor and is still current. `bachata.md`, `tokens.md`, `memo-custody.md`, `cycle-build.md`, `jung-migration.md` are history and notes. **`overhaul.md`** sorts every `Option`, `bool`, lock, cell and static in `src` (272 sites, `overhaul-ledger.tsv`) into the machine that replaces it.

**The prototypes are gone (2027-01-02).** `prototypes/` was removed from the tree. The eight that were committed (`brand`, `columns`, `dst`, `idkind`, `jarset`, `pages`, `pages2`,
`registry`) are in history: `git show 02f86875:prototypes/<name>/...`. The eight that never were (`asynccost`, `boundary`, `frames`, `iterate`, `memo`, `migrate`, `record`, `steal`) are deleted and
cannot be recovered; what they showed is in the notes that cite them (`memo-custody.md`, `cycle-build.md`, `active-plan.md`), and those paths are history, not files.

The standard is `CLAUDE.md` (the user's type safety patterns): proof tokens by construction, exchanges, state machines whose states are types,
and the antipatterns **erasure, unsafe, locks, interior mutability, panicking API, single token mindset**. This document asks of every floor of
the code the questions that file asks, and records what the code answers.

**The ruling of this revision (user, 2027-01-02).** The design is in mid-revision: walls are coming down, APIs break, commits are not spliced.
**No instruction counts and no size limits while the design is finished** (`error_sizes` stays as a tripwire that is re-blessed on purpose,
never silently). Do not knowingly introduce a regression, but the priority is the design; every cost question is listed in §8 and paid once, after.
Gates per change stay (fmt, clippy on the feature sets that compile what changed, the targeted tests); the full suite, doc tests, shuttle, Miri
(if the `unsafe` diff is not empty) and benches are at the end of a wave, not of a change.

## 1. How to read a floor

A floor is a set of modules. The floor above may rely on a guarantee of the floor below only if it is a **value it was handed**, and not a
property of the order things are called in. So for every floor this document gives:

1. **Tokens**: what exists (and who mints it), what is missing, and which plain values stand in for a token (the dropped proofs).
2. **Machines**: each is a value with states, and a state is a type (a type parameter, an enum whose variants carry what the state owns, or a
   newtype). Where a state is a flag, an `Option`, an atomic number or a lock, it is marked, because the compiler cannot help there.
3. **Exchanges**: every transition as *give → get*. A transition that consumes a proof and returns `()`, `bool`, `Option` or a bare number is a
   defect. Where the proof is not needed by the caller it is still passed up: the user (jung) is the top floor.
4. **The boundary recipe.** The test is made once, at the cold boundary where the value is picked up; the state is then a type, and everything
   above is the owning version, with nothing to validate. Done for a frame (`Top::with(none, some)`), a memo's value (`Residence`), a saved table
   (`TableOf`), a restore's table (`Table`). A `None` that means "not yet" is almost always a second type.

Status marks: **✔** the state is a type and the exchange exists; **◐** partly (what is missing is said); **✘** the state is a flag, `Option`,
number or lock; **○** not designed.

## 2. The census at this commit (and where it was)

By the repository's census tool and by a count over non-test code (unit-test modules stripped; 56,072 code lines in `src`):

| Antipattern | 2026-12-31 (`1a7f108b`) | now | Where it is |
|---|---|---|---|
| `unsafe` | 28 (24 blocks, 4 impls) | **16** (14 blocks, 2 `Send`/`Sync` impls) | `interned.rs` 7 (6 `UnsafeCell` reads, one `Sync` impl), `protected.rs` 6 (5 + `Sync`), `frozen.rs` 1 (`transmute`), `scratch.rs` 1 (pointer cast), `execute.rs` 1 (`clock_gettime`). `column.rs`, `delete.rs`, `table` have none: the memo as a pool cell is done |
| panics (release) | 81 | **66** (26 `assert`, 18 `expect`, 13 explicit, 9 `unwrap`; plus 32 `debug_assert`) | the count includes 9 `unimplemented!()` in the size-assertion dummies (`_memory_usage`, `interned.rs`'s `DummyConfiguration`), which are compiled and never run, so production is about 57; the rest are the slot protocols (`tracked_struct.rs`, `interned.rs`) and resource limits (page, nonce, task number) |
| `Mutex` / `RwLock` | 74 / 10 (with tests) | **59 / 3** sites, about 44 lock fields | §5 sorts them: 2 are inherent blocking, about 20 are a machine's state kept in a lock |
| `OnceLock`/`OnceCell` | 45 | 16 | `table/owned.rs` 6 (page cells), `round.rs` 2, `rows.rs` 2 |
| `thread_local!` | 6 | **0** | done |
| `Cell`/`RefCell`/`UnsafeCell` | | 9 sites | `scratch.rs`, `interned.rs`, `protected.rs`, `rows.rs` (`decided`, serde-imposed) |
| atomics (`Atomic*`) | | 153 | words of the allocator and claims (legitimate), flags (about a dozen, each a hidden state), counters |
| `dyn` | 41 | **33**, of which 26 are `dyn Error` at the parse boundary | 7 are not: `dyn Fn` ×5 (`keyed` 1, `ownership` 1, `container` 1, `database` 2) and `dyn Any` ×1 (`rows::Made`) |
| erasure by `TypeId`/`AnyKind`/`Erased`/`Many` | | `TypeId` 44 lines, `AnyKind` 6, `Erased` 16, `Many` 55 | `table/owned.rs` re-types a page by `TypeId` compare; `Many` is the supertype's column |
| `Option` fields / `bool` fields | | **180 / 122** | about 16 converted on 2027-01-02 (§4.6), the rest sorted by whether they are data or a phase |
| the macros (`components/`) | | 0 `unsafe`, 8 panics | but they **offer the user two `unsafe` opt-outs** (§6, U2) |

The gate at the end is this table at its floor: see §8.

## 3. The floors, and what each stands on

```
L7  consumers      jung (rust-analyzer fork), Cordial
L6  public API     Setter/Written, Session, Query, Detached/Branded, save/restore doors, macros, Persist derive
L5  watershed      Landscape, Universe<S>, Crest, Flowed, Verdict, Check<Pushed|Queries|Fields>            ○ (designed, watershed.md)
L4  persistence    save, restore, flatten, spill, container, chunks, blob, kept variants, rows
L3  engine         Local<S,W,T>, Session roles, Frame, Round, fetch, verify, execute, specify, accumulate, layers, ownership, eviction
L2  records        input, tracked struct (Protected), interned, the claim on a memo slot, the memo header
L1  allocation     wishing_tree (pool), table (pages), column (memo pool cells), OwnedPages, PageWriter
L0  ground         process claim, Id, IngredientIndex, nonce, revision, Runtime, task, sync
```

### L0. Ground

| Item | State now | Gap |
|---|---|---|
| **G1** the process: one storage | ✘ `static CLAIMED: Mutex<Option<&str>>` + a panic + `claim: bool` + `Sole` (made from nothing; nothing in the tree takes it) | **`overhaul.md` § 3, decided: remove the singleton.** Identity is carried by values: the one issuer (`NONCE`), a generative brand inside a session (the port is the unstarted piece), a typed `Foreign` at the doors; `Sole` goes with it. The claim stays until the brand lands |
| **G2** an `Id` from untrusted bits | ◐ `Id::try_from_bits` is the door and has 10 callers; `from_bits` still `expect`s and has **one production caller**: the tracked struct's saved key (`tracked_struct.rs`), which panics the process on a saved key `"0"` | one door to delete |
| **G2b** a typed id from a bare one | ◐ `Id::of_kind::<K>` is a free promotion (3 production callers); `Arm` (`id.rs`) makes a supertype tag from a variant's, the only way an arm gets in ✔ | the 3 callers are read-for-where-their-id-came-from |
| **G3** a resource that is spent | ◐ the pool says `Full` at the grant ✔; `PageIndex::pushed` `assert!`s, `Nonce` `expect`s on exhaustion, `task.rs` panics past the task number, `Revision::from(usize)` `unwrap`s a `NonZero` | each is a `Result` at the grant, or a `NonZero` carried so there is nothing to check |
| **G4** the revision clock | ✔ `Runtime` is read `&` and written `&mut`; `CurrentRevision` is the only present; `Changeable`, `Raised`, `Written` ✔ | cancellation is `AtomicBool` + `AtomicU8` + a session `AtomicU8` latch: a machine in three words (§4, E7) |
| **G5** blocking | ✘ `Storage::cancel_others` waits on `clones: Mutex<usize>` + `Condvar` for every other handle; the claim wait is `Mutex` + `Condvar` in `custody.rs` | the two places where waiting is the semantics: confine each to one module whose surface takes a token (`Marked` does it for the claim) |

**Tokens that exist:** `Id<K>` (`One<T>`, `Many`, `Erased`), `Arm`, `IngredientIndex<K>`, `Nonce<T>`, `CurrentRevision`, `Changeable`, `Raised`,
`Written<T>`, `NeverChanges`, `Exclusive`, `Restoration`. `Sole` goes with the claim (`overhaul.md` § 3). **Missing:** the storage's identity as a value at the doors and a generative brand inside a session (G1), a kind-typed `admit` for a number from a file (P2).

### L1. Allocation

The allocator is specified in `active-plan.md` ("The allocator: four pillars"). What is built and what is not, read from the code:

| Item | State now | Gap |
|---|---|---|
| **A1** the pool cell: `Vacant → Written → Buried → (tend) Vacant` | ✔ `wishing_tree`: `Tag<.., S>`, `Vacant`, `Written`, `Buried`, `Full`, `Held`, `Dead`; no step waits | 1 `OnceLock`, and the lanes the table hands out |
| **A2** the memo column is a pool | ✔ (`8296606e`) `Memo`'s `Residence { Unkept, Valued, Spilled }`, a displaced memo is buried, swept at the exclusive boundary, bounded by a test | none at the column; the page structure (below) is still the table's |
| **A3** the table: pages of slots | ◐ `Table { pages: boxcar::Vec<Page>, non_full_pages: Mutex<FxHashMap<IngredientIndex, Vec<PageWriter>>> }`; a `Page` has a header (`ingredient`, `allocated`, `meta: OwnedMeta` with `slot_type_id`); `OwnedPages` re-types by `TypeId` compare; ids are one global space | **the table slab** (per-ingredient id spaces; the header dropped; lanes owned by the writer, not found in a locked map) needs the **format to name an id's owner** (the handle's `Persist` already writes the id; it must write `(owner, id)`) |
| **A4** the column of a supertype | ◐ `Shape` (`One<T>`, `Many`, `Erased`), `Dirs<M>`; `not_of_a_struct` and `One::dirs` still panic; `typed_dir` searches by number | a guard that carries the variant (`Is<V>`) selects by type; F3 of the log |

**Tokens that exist:** `PageWriter`, `SlotGuard<'db, Sh>`, `SlotGuardMut`, `Slotted`, `Tag`, `Held`, `Dead`, `Vacant/Written/Buried`, `Displaced`.
**Dropped proofs:** `many(guard)` drops the variant; `foreign_handle(.., wanted: Option<..>)` is `None` at its only call; `inspected_guard` `unreachable!`s on
an id the inspection gave. **Order:** the table slab is the largest single floor item; it also removes `AnyKind`, `TypeId` re-typing, `Many`'s search,
`non_full_pages`' lock and the header.

### L2. Records

| Item | State now | Gap |
|---|---|---|
| **R1** input: `Writable → Written` | ✔ `Result<impl Setter, NeverChanges>`, `Writable::write(.., CurrentRevision, ..) -> Written`, `Raised`; a second singleton is `SingletonMade` | singleton index is an `AtomicU64` word |
| **R2** tracked struct slot: `Free(older) → ReadLocked(current)`; `Free → Held → Free`; `Deleted → Held` by `ReuseRight` | ✘ **the states are numbers**: `Protected<T> { stamp: OptionalAtomicRevision, contents: UnsafeCell<T> }`, stamp `None` is both "write-locked" and "deleted"; 5 `unsafe` + `unsafe impl Sync`; `Claim { held: Option<Revision> }`; `changed`, `dormant`: `AtomicBool`; generation `AtomicU32`; `deferred_deletions: Mutex<Vec>` + a flag that says whether it is empty; `restored`, `kept`: `Mutex<Map>`; `advance_generation().expect`, `expect("a deleted slot of the free list is free to be reused")`, `panic!("tracked struct is deleted, replaced, or write-locked")` | the record machine under claims (§4, R2); the slot as a cell with its two states apart, a cell per field |
| **R3** interned slot: `Vacant → Live → Vacant` or `Immortal` or `Exhausted` | ✘ 6 `UnsafeCell` reads + `Sync` impl (all 7 of `interned.rs`'s `unsafe`); one shard `Mutex` doing five jobs; `pins: AtomicU8` and a spent generation that "leak the slot"; `RevisionQueue { lock }`, `restored_pins: Mutex` | **`interned.md`**: the lock is one real job (insert-if-absent) and four symptoms of reusing a slot mid-revision; reuse moves to the exclusive boundary, the index is insert-only while shared, the LRU list becomes per-revision logs |
| **R4** the claim on a memo slot | ◐ see C1 | |
| **R5** the memo header: `VerifiedAt` | ◐ `VerifiedAt(AtomicRevision)`, `Verified<'h, Db>` proof ✔ | `was_cycle_participant` is asked of a settled memo's heads by 8 readers, each asking only "empty?" (W4 of the log, `Provenance`, not built) |

**Tokens that exist:** `Protected` (private), `ReuseRight`, `Claim<'_, T>` of a slot, `Locked`, `Stale`, `Resolved`, `Inspected`, `Quiescent`, `Exclusive`, `Updated`.
**Missing:** the slot's states as types (`Free`, `ReadLocked`, `Held`, `Deleted`), `Entry` for interned's fields, the writer's tag for reuse.

### L3. Engine

| Item | State now | Gap |
|---|---|---|
| **E1** the session | ✔ `Outside → Session<Owns | Member | Outer | Reading>`; `Local<'s,'r,Db,S,W,T>` with `S` = Beneath/Heading (the round), `W` = Runs/Reads (the right to run), `T` = `()`/`&mut Frame` (whether a query runs); `Asks` and `Running`; `Session::nested` | the `Option` that `Top::held` folded is gone; remaining `Option`s are data |
| **E2** the frame | ✔ `ActiveQueryGuard<Fresh | Running>` mints `&mut Frame` | |
| **E3** the round | ✔ `Round`, `Heading`, `Driven`, `Reach`, `Held::{Reusable, Earlier}`, `Anchored`, `Converged`, `Published`, `Ending` | provenance ✘ (`Provenance` is 0 in the tree) |
| **E4** fetch and execute | ◐ `Fetched`, `Found`, `Head`, `Old`; `Turn`, `Halt`, `Finish`, `QueryExecutionOutcome` enums; `Stopped` is zero-sized and `Session::why(&Stopped) -> Option<Failed>` is an `Option` because 7 of its 9 makers write no reason | a stop **with** a reason and a stop that **says retry** are two types (the fetch's error is their sum); costs the size of `Result<T, Stopped>`, which is now allowed |
| **E5** verification | ◐ `Walks` (`Runs`, `Reads`), `Verified<'h>` at the memo; the edge level is `VerifyResult` (42 uses), a bare enum that drops the proof | P5: `maybe_changed_after` gives `Verified` (P5), shared with `Certified` (P6) |
| **E6** specify, outputs, accumulate | ◐ `MayPublish`, `ClaimedOutputs`, `Query`-only push ✔ | tracked `publish` under the claim (F1 of the log) |
| **E7** cancellation | ✘ `Runtime { revision_cancelled: AtomicBool, cancellation_count: AtomicU8 }`, a `Raised`/`Mark` in the session, a lent `AtomicU8`; `cancel_others` counts handles under a `Mutex` | one machine: `Running → Requested → Draining → Exclusive`, tokens for each |
| **E8** the regime shift (Cordial's "flip"; the memo layers) | ✘ **the largest subsystem with no types**, and not one machine: five lifetimes (window, across shifts, across processes, a pass, one swap) share `Layers`, ~15 `Mutex` sites, 4 flags and `Kept`'s 3 `Option`s | **`shift.md`**: seven machines (Window, Fate, Kept result, Shelf, Custody, FieldShelf, Partition) plus Forget, each with states and exchanges |
| **E9** ownership | ✘ `OwnerIndex(Mutex<IndexState>)`, `Membership` in a `Mutex<Option<..>>`, `superseded: AtomicBool`, a publication number compared in `remove`; `Arc<dyn Fn>` resolver | `Unowned → Member(publication) → Retired` as a machine; resolver as a generic |
| **E10** eviction | ✘ `Lru { set: Mutex<linked hash set> }`, `Sieve { state: CachePadded<Mutex<State>> }` + lock-free hit pages | a policy is a machine over `Resident / Visited / Evicted`; the lock serializes admission |
| **E11** pass caches | ✘ `accumulator_graph::nodes`, `scalar_reads::nodes`, `contribution_snapshot::nodes`, `variants::fingerprints`, `generation::written`: each is a `Mutex<Map>` shared by the threads of one pass and dropped with it | a pass cache is owned by the pass (`&mut`), or split per thread and joined |

**The typed engine is what the user sees.** Everything in L3 the caller holds a proof of is already an exchange; the gaps are E4, E5, E6 (proofs dropped at the top of a
read), and E7–E11 (machines with no types).

### L4. Persistence

| Item | State now | Gap |
|---|---|---|
| **S1** `Persist` traversal | ✔ handles are `Persist`; no `thread_local!`, no ambient cell; `Restored<T> = Result<T, Refusal>` | `RowWriter.decided` (`RefCell`/`RwLock`, imposed by serde's `&self`): a traversal salsa owns end to end |
| **S2** restore | ✔ `Staged → Decoded → Sealed`; `Restoration`; `RestoreTransaction::step` chain; `restore::Table { Unread, Universe, Sets, Both, Installed, Closed }` | `Universe<Saved → Checked → Mapped>` (P1 left); `check_decoded_memos` gives no proof; `RestoredSetId` is a bare number (P3) |
| **S3** save | ◐ stages as types `Looking → Looked → Tabled → Writer`; `Facts`, `TableOf` are enums | `Looking`/`Looked`/`Writer` still carry `plan`, `keeping: Option` into the stage after; `save_flattener: Mutex<Option<EdgeFlattener>>` and `SaveContext.error: Mutex` are the save's and go with **a save that returns a report** (its proof: what was saved, at which revision, in which `Form`) |
| **S4** spill | ◐ `SpillBatch`, `PreparedSpill`, `FlushedSpills` are the exchanges; `Residence::Spilled(Spilled { at: Stored | Held })` ✔ | `by_query: Mutex<BTreeMap>` counters (diagnostic) |
| **S5** kept variants (`variants::Kept`) | ✘ `held: Option<(Read, M)>`, `saved: Option<Arc<[u8]>>`, `idle_since: Option<u64>`, `used: bool`: "as it is saved, as it is read, or both": 3 states, **neither** representable | `Kept::{Saved, Read, Both}` and `Idle{since}` |
| **S6** the table of sets | ◐ `QueryEdge::dependency() -> Dependency::{Read, Watermark, Set}` ✔; the word is still a tagged integer | P3 typed words and per-ingredient set tables |
| **S7** the container | ○ not read by this revision (`container.rs`, `chunks.rs`: `file: Mutex<File>`, `ContainerSink { last: Option }`) | read before the wave |

### L5. Watershed

Designed in full in `watershed.md` (M1 universe, M2 spring `Landscape::write -> Flowed`, M3 `Crest`, M4 mouth `Verdict` with `Check<Pushed | Queries | Fields>`,
M5 restore `Staged → Decoded → Sealed`), with the ledger of what it stands on. **Nothing in the tree is named `Landscape`, `Crest` or `Flowed`.** Planks, each verified against the code on
2027-01-02: **P1** restore machine (mostly ✔: the seal and `Restoration` exist; `Universe` split and the `check_decoded_memos` proof are left), **P2** typed keys (◐: `Class`
directory and typed function columns ✔; `InputField`/`TrackedField` typed indices, `DatabaseKeyIndex<Function>` from an edge, kind-typed `admit` left), **P3** typed words (✘), **P4** the
record machine's writes (inputs ✔; tracked `publish` ✘), **P5** verify gives a proof (memo ✔, edge ✘), **P6** `Certified` shared (✘; `certify.rs` 5 uses). Two failing tests exist
(`tests/salsa_overlapping_sets.rs`, `#[ignore]`d, run with `--run-ignored all`).

### L6. Public API

| Item | State now | Gap |
|---|---|---|
| **U1** proofs out | ✔ setters give `Written`, restore doors give `Restoration`, a singleton refusal is a value, `Session::why` takes the stop | 51 public functions answer `Option` or `bool` (listed by grep, §9); each is read: most are honest data (`tag_if_a`, `next_generation`, `is_empty`); the ones that consume a proof are the defects (`Session::why`, `identity_changed`, `is_owner_root`, `get_singleton_input`) |
| **U2** `unsafe` the user writes | ✘ `unsafe(no_lifetime)` (a handle with no database lifetime: "bypasses the compile-time guarantee that an interned handle cannot outlive its database"), `#[salsa_value(unsafe(prove(..)))]`, `#[salsa_value(unsafe(prove_safe_to_retain_manually))]` (suppresses the retention check); about nine test files use them | `Detached<S, Db>` and `Branded` are the lifetime-free handles and exist; `no_lifetime` becomes `Detached`. The retention check becomes a trait the derive proves, and a hand proof is a token type the user's `impl` constructs, not a suppressed check |
| **U3** macros | ✔ no `unsafe`; 8 panics (compile-time diagnostics) | |
| **U4** the book | ✘ `book/src` (plumbing, tutorial, reference) was not read this revision | read and rewritten last |
| **U5** `dyn Fn` the user registers | ◐ cutoffs, describers, ownership resolvers, `keyed` describers | generic over a type the database names (`HasJars::Describers`, in the log) |

### L7. Consumers

jung (the rust-analyzer fork, branch `persistence`, local commits, never pushed, `cargo +nightly`) and Cordial. Breaking them is no longer a reason to hold back. Their list (from the log,
extended): `Outside::session` gives `Session<.., Outer>`; helpers used from both contexts take `impl Asks`; functions that take a `Query` are bounded by `Running`; `Local` has a fourth
type parameter; restore doors give a `Restoration`; `begin_restore` callers use the `step` loop; `SavedFile::restore` gives a pair; `X::set_f(..)` is `Result<impl Setter, NeverChanges>` and
`.to(v)` gives `Written`; `synthetic_write` takes `Changeable`; a singleton `new_in` is `Result<_, SingletonMade>`; `keyed::counts()` is `keyed::touches(&db)`; LRU and label setters take the
handle; `register_cutoff` takes `&mut` and `Outside`; the statistics API moved; `Session::why` will change with E4. **Pin by pushing the branch and updating the lock, never a path override.**

## 4. The machines, with transitions as exchanges

Only the machines that are not yet types are designed here; the built ones are in §3. Each is *(state: what it owns)* and *(give → get)*.

### G1. The process: removed, not typed
The first draft made the claim a `Process` token (`Process::take() -> Result<Process, SecondStorage>`). That typed the ban and kept it, and the ban is the defect: one storage per process forever, a global mutex and a panic at the root, a `claim: bool`
for the restore's staged storage, and six process-wide counters that are right only by it. **Decided (`overhaul.md` § 3):** identity is carried by values (the issuer `NONCE`, a generative brand inside a session, a typed `Foreign` at the doors), and `Sole` goes.
Until the brand port lands the claim stays as it is; nothing is changed twice.

### G2. An id at the edge
`Bits → Id<Erased>` by `try_from_bits` only; `Id<Erased> → Id<K>` by the table (`of_owned(page)`) or by `tag_if_a`. `from_bits` and the free `of_kind` are deleted from non-test code; the
tracked struct's saved key uses `try_from_bits(..).ok_or_else(de::Error::custom)` and a test writes the key `"0"` first.

### R2. The tracked slot, apart by states
```
            read(CurrentRevision)                 claim(CurrentRevision)
 Free(r) ─────────────────────► ReadLocked(now)     Free(r) ────────────► Held(r)
                                                    ReadLocked ─────────► refused: ReadLocked(now)
 Held(r) ── publish(Updated, CurrentRevision) ──► Free(now)             (the claim's guard gives what it raised)
 Held(r) ── drop ─────────────────────────────► Free(r)                  (no publish)
 Free(r) ── delete ───────────────────────────► Deleted(gen+1)          Deleted ── ReuseRight ──► Held(none)
```
Types: `Slot<Free>`, `Slot<ReadLocked>`, `Slot<Held>`, `Slot<Deleted>` are handles over one cell; the cell's memory does not change type, the handle does (the allocator's rule). A read of
`Free` gives `&Fields` for `'db` (the revision cannot end while the borrow of the storage lives); `Held` gives `&mut Fields` and is the only way to one; `publish` consumes the `Held` and gives
`Published { what it raised }` and a `Free`. The stamp stays an atomic **word** (it is the wait-free synchronization); what goes is the `UnsafeCell` around the contents, by making the contents
cells of the pool (one per field, append-only while shared, replaced under the claim), which is the pool's `Written → Buried` for the old value. `changed` and `dormant` are states of the slot, not
bools beside it. This is the design the allocator section gives as "the struct slot as two machines"; it is **read and not built**, and it waits for the table slab (A3) only for the typed key.

### R3. The interned slot and its index
Designed in **`interned.md`** (read from the code on 2027-01-02). The first draft here called it "the one machine where the lock-free answer is open": that was a statement that the bodies had not been read. They have: the shard lock does five jobs, and four of them (removing the victim's key, the recency list, excluding the fields while a stale slot is overwritten, stamping a
validation) are one fact seen four times, **a slot is reused while the revision is running**. Move reuse to `reset_for_new_revision` (exclusive) and only one job is left, insert-if-absent, which is a safe insert-only table with a CAS at the head of a chain. The cost is a semantic change the design names: reuse happens one revision after the miss, and *as many slots are reclaimed as there were misses*
(so unneeded stale slots keep their ids).

### C1. The claim
States of a word: `Free`, `Taken(task)`, `Taken(task)+Waited`. A handle's `Claims` list is its own. Exchanges: `claim(word, Task) -> Claimed::{Taken(Mark), Again(Mark), Cycle(Cycled)}`; `ClaimGuard::done`, `leave_for_head`;
`Claims::keep(Mark)`; `Claim::unlost() -> Option<Unlost>` (the proof that a claim is still held); `lost_above -> Option<Lost>`. Blocking is confined to `custody::sleeping::Bed`, which takes the `Marked` token: a
sleep by one who has just seen that it will be woken. `mark: Option<Mark>` stays (the armed-until-dropped idiom: a `Drop` cannot move a linear proof out without `ManuallyDrop::take`, which is `unsafe`). **Left:** tracked
`publish` under the claim (R2), and the `Condvar` count of `cancel_others` (E7) is the same kind of wait and moves with it.

### E7. Cancellation
`Running → Requested(CancellationToken) → Draining(handles = n) → Exclusive(&mut Zalsa)`. Exchanges: `request(&Runtime) -> Requested`; a session that sees it `check_cancelled()? -> Stopped`; `cancel_others(&mut Outside) ->
Draining` waits for the count of handles (the inherent wait) and gives `Exclusive`; the latch a nested session raises is `Raised`/`Mark`, passed up by `Session::nested`. The `AtomicBool`/`AtomicU8` words stay as the
*request* (cross-thread, wait-free) and are private to one module; `revision_cancelled`, `cancellation_count` and `raised` are read through that module only.

### E8. The regime shift
Designed in **`shift.md`** (read the code and its tests on 2027-01-02, with the user's account of the phenomenon: a configuration change is a Venn diagram against the last, where some of the program stays, some goes and some is added, and the
same diagram returns when state is persisted). The machines are separated by **scope** (window, across shifts, across processes), **object** (memo, struct, field) and **key** (by slot: the shelf, this process; by value: the kept result, across processes).
The correction to this section's first draft: the window and the shelf are independent (a swap is legal inside an open window, and `keep_variants` runs inside one after a swap), so `record`/`end`/`swap` are not a bracket but three exchanges on two machines; and
the locks are not one machine's state but five lifetimes sharing a struct.

### E9, E10, E11
- **Ownership** (E9): `Unowned → Member(Publication) → Retired`; `OwnerIndex` is written at publish under the claim and read at retire under `&mut`; the publication number is the token (`Publication`, minted at publish, compared by type).
- **Eviction** (E10): a policy's state is `Resident | Visited | Evicted` per slot, in the column page's `PageVisits` (already lock-free hit state for Sieve); admission and eviction run at the exclusive boundary
  (`reset_for_new_revision(&mut)`), where `&mut` replaces the `Mutex<State>`. To read before: what `Lru` does between revisions.
- **Pass caches** (E11): one owner per pass, or one per thread and merged at the pass's end.

### S5. A kept variant
`Kept::Saved(bytes) → Kept::Both(read, memo, bytes)` by decode; `Kept::Read(read, memo) → Kept::Both` by save; `Idle { since }` is a field of the variant that is being aged, not an `Option` on every kept result.

### 4.6. Done on 2027-01-02, the recipe shown
`Top` (frame total accessors), `Residence`, `Facts`, `TableOf`, `restore::Table`, the `taught` flag removed. Read and **kept as data or as honest products** (so the next reader does not redo the reading): `ClaimGuard.mark`, `TrackedEntry { id, active }`
(a true 2×2; what is mixed in it is the counter of entry zero), `execute::KeptView`, `Search`.

## 5. The locks, sorted (every lock field, by the state it holds)

| Class | Fields | Remedy |
|---|---|---|
| **Inherent waiting** (2) | `custody` `parked: Mutex<Vec>` + `Bed`'s `Condvar`; `storage` `clones: Mutex<usize>` + `Condvar` | Confined to one module each with a token at the surface; never a machine's state |
| **A machine's state held in a lock** (about 20) | `table.non_full_pages`; interned `shards`, `RevisionQueue.lock`, `restored_pins`; tracked `deferred_deletions`, `restored`, `kept`; `Layers` ×4, `staged_slots`, `variants`, `delete::{recorded, stale}`, `zalsa.held_layers` (`Arc<Mutex<LayerBody>>`); `ownership` ×2; `lru.set`, `sieve.state`; `keyed.table: RwLock`; `rows.{inner, decided}: RwLock` | The machine it stands for (R2, R3, E8, E9, E10, A3; `keyed` and `rows` are unread) |
| **A pass's cache** (5) | `accumulator_graph`, `scalar_reads`, `contribution_snapshot` nodes; `variants::fingerprints`; `generation::{first, written}` | Owned by the pass |
| **The save's** (6) | `save_flattener`, `SaveContext.error`, `spill.by_query`, `container.file`, `accumulated_map.decode_lock`, `storage_layout.pending` | A save that returns a report, owns its flattener, and carries its typed error (S3); `pending` is a setup cell |
| **Process global** (3) | `CLAIMED`; statistics `LAST_BREADTH`, `LAST_SAVE_PHASES` | G1 (removed, `overhaul.md` § 3); the save report |
| **Infrastructure** (1) | `sync.rs`'s shuttle wrapper | stays |

## 6. Upper floors: what is left, read against the code

1. **The engine's lost proofs (E4 to E6).** Two stops; `maybe_changed_after` gives `Verified` (P5), which `Certified` (P6) then shares; tracked `publish` under a claim gives what it raised (P4 second half).
2. **Provenance (W4 of the log).** 8 readers of a settled memo's heads ask only "empty?"; the value is a type (`Provenance`) that the settled memo carries, so the readers are given an answer and not a set. 0 in the tree.
3. **The layers machine (E8).** The one subsystem (Cordial's flip) whose state is bools, flags and locks across six files. Designed above from the code; read first: `function/delete.rs` `recorded`, `function.rs` `layer_slots`, `variants.rs`.
4. **The watershed (L5)** once P2–P6 stand. Restate its failing tests as the acceptance test of the planks.
5. **Persistence's API (S3).** A save returns a report. The two process-global `Mutex<Vec>` of diagnostics leave with it.
6. **U2, the user's `unsafe`.** A compile-fail test per opt-out before the change; the retention proof as a token.
7. **Async** (the log's "After these"): tracked functions `async`. Not designed; the claim's `Bed` is the place it meets the type system. Park until L3 is done.
8. **The book** last.

## 7. The order (bottom-up; each wave is a state the tree can stand in)

**Wave A: ground** (reordered by `overhaul.md` § 4). A1 the six statics become storage counters and returned reports; A2 `from_bits` out of production and resource limits as `Result`s (G2, G3; `Revision::from` takes a `NonZero`); A3 design the three machines that hold a third of the ledger (save stages, the revisions cluster, the residue); A4 identity: the brand port, then the claim and `Sole` out. **G1 is not a `Process` token any more.** Failing tests first: a second storage is a value; a saved tracked key `"0"` is a refusal.
**Wave B: allocation.** A4 (`Is<V>` selection, no `Many` search), then A3 the table slab with the owner written in the format; lanes owned, `non_full_pages` gone. *Read first:* `table/owned.rs`, `StructColumns`, the container's handling of ids.
**Wave C: records.** R1 residue (singleton word), R2 tracked slot states and the claim's publish, R3 interned (last). *Read first:* `update_fields`, the identity map, `slot.rs`, the save and restore of the three kinds.
**Wave D: engine.** E8 the shift (nine steps in `shift.md` § 4), E9 ownership, E10 eviction, E11 pass caches, E7 cancellation, E4 two stops, provenance, P5/P6. Each is independent of the others in the wave; E8 and E4 first because they change public API.
**Wave E: persistence.** S5, S3 (stages without `Option`s; the save report), S2's `Universe` states, P3 typed words and per-ingredient set tables.
**Wave F: watershed.** The planks are up; build `Landscape`, `Universe<S>`, `Crest`, `Flowed`, `Verdict`.
**Wave G: API and consumers.** The 51 `Option`/`bool` answers read, U2, macros, U5, jung and Cordial at a pin, the book.

Waves A to E may be interleaved where they do not touch the same files; F and G wait. **Each item:** the three answers first (what must never happen; what value only one entitled could hold; who mints it and can anyone
get one from `&db`), a failing test that states the guarantee, the change, the gates, a dated note here (not a rewrite of an item).

## 8. The end gate, and the costs deferred

**The census at its floor** (each wave moves it down, none moves it up): `unsafe` 0 except the thread-CPU clock (`clock_gettime`: replace with a safe clock or keep as the one FFI island, said once); `thread_local!` 0;
`Mutex`/`RwLock` only the two inherent waits; `OnceLock` only as a pool cell; `Cell`/`UnsafeCell` 0 in `src` outside serde-imposed `rows::decided` (until the traversal is salsa's); process-global mutable 0; production panics only for a
spent resource said at the grant; `dyn` only `dyn Error` at the parse boundary; `Option`/`bool` fields that stand for a phase 0; the user's `unsafe` opt-outs gone.

**Costs deferred until the design is finished** (listed so none is forgotten, none measured now): `claim_path` in instructions (default and `persistence`), including the sizes of `Fetched`, `Reusable`, `Head`, `Reach` and the cold read per role; `.text` size
of the verification chain now monomorphized over `W` and of fetch over `T`; the interned bounds check; the save-time `Tabled`/`Facts` change; the write's fan-out and `by_key`'s memory on the RA-shaped restore (watershed); the size of `Result<T, Stopped>` with a reason-carrying stop; `wide_queries` bench clippy. Method when paid: `benches/CHECKPOINTS.md`,
toggle-collect, one small purpose-built bench per question, before and after from one binary shape.
**End-of-plan checks:** full suite (`cargo nextest run --all-features`), `cargo test --all-features --doc`, shuttle (`RUSTFLAGS="--cfg shuttle" cargo nextest run --test parallel --target-dir target/shuttle`), Miri if the `unsafe` diff is not empty, `cargo hack` if asked.

## 9. Read against the code, 2027-01-02: what the old plan said that is not so, and what is not read

**Corrections.** (1) The plan's status table says 28 `unsafe` and 116 panics: 16 and 98 (66 release). (2) It lists the memo as "a raw pointer in an `AtomicPtr`" (F4, M1, W6): **done** (`8296606e`); `column.rs` and `delete.rs` have no `unsafe`. (3) `thread_local!` is 0. (4) F1/F2/F3 are
all open (`CLAIMED` exists; one production `from_bits`; `not_of_a_struct` panics). (5) "Step 1's uses of `salsa::attach`": `attach` is deleted (`e4258b19`). (6) W3 (the frame as a type) is **built**, with the parameter on `Local` and not a GAT (invariance). (7) The W-items W1, W2, W4, W5
are still open (`Provenance` 0; `fn memo_in` 2; `was_cycle_participant` 7). (8) The watershed has no code. (9) Numbers of `Mutex` in the log (74/97) included tests.

**Not read this revision, and so not designed here** (each is read before its wave): `container.rs`, `chunks.rs`, `spill.rs` internals; `keyed.rs` and `rows.rs` machines; `function/eviction/*` beyond the fields; `interned.rs`'s index in depth; `ingredient_at.rs` (3,300 lines of per-op dispatch: the
typed engine's surface); the supertype macro; the book; `cycle_strategy.rs`; `function/outputs.rs`. **How far the design is, honestly:** L0 90%, L1 85% (the slab is specified in the log, its format dependency is the open item), L2 70% (R2 read and specified, R3 sketched), L3 75% (E8 designed here, E7 and E9–E11 are
designed from the fields and not from their bodies), L4 70%, L5 90% (watershed.md), L6 60% (U2 and the 51 answers are to be read one by one), L7 as the list.

**Open decisions, with the default I will take** (discussed, not asked): `Storage::open` stays infallible (the singleton is removed, not typed); a stop with a reason is a boxed `Failed` and the retry stop is zero-sized; the flip's `MemoLayer` has no `Default`; interned's design is in `interned.md` (reuse moves to the exclusive boundary), built after the record machines; `clock_gettime` stays as the one FFI island unless a safe thread-CPU clock is in `std`.
