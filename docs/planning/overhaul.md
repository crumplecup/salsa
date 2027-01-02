# The overhaul: four clusters of one antipattern, with every site accounted for

Written 2027-01-02 at `f15b3b6f`. Part of the tower (`tower.md`). The user's reading of the tree, after the shift and interned designs: the antipatterns are not scattered, they are **clusters of one mistake**,
**state kept in a value that cannot say what state it is in**. Mutexes where a phase split would do, `Option`s and `bool`s where a state type would do, process-wide statics where a value the operation returns
or the storage owns would do. `CLAUDE.md` names the remedy for each (Lock Semantics, Typestate as Fields, Operational Semantics, Interior mutability); the tower assigned them to floors. This document takes them as
clusters, gives **every site a disposition**, and reorders the work by the result. It decides G1 on its merits: this tree, with no reference to a consumer.

The ledger is `docs/planning/overhaul-ledger.tsv` (272 rows), made by `benches/overhaul_ledger.py` (run from the repository root: `--summary`, `--tsv`, `--unassigned`). The tool finds the sites by reading `src` with test modules left out, and a
site with no rule is printed by `--unassigned`: a new `Option` field that nobody has placed fails the check, which is how the ledger stays true while the tree changes.

## 1. The ledger

| Cluster | remove | state | token | latch | config | move | data | keep | total |
|---|---|---|---|---|---|---|---|---|---|
| mutex / rwlock | 25 | 8 |  | 2 |  |  |  | 3 | **38** |
| `OnceLock` / `Cell` / `UnsafeCell` | 2 | 8 |  |  | 1 |  |  | 7 | **18** |
| `AtomicBool` (a flag in disguise) | 6 | 6 |  | 6 |  |  |  |  | **18** |
| numeric / optional atomic | 7 | 5 |  |  |  |  |  | 19 | **31** |
| `bool` field | 2 | 41 | 5 | 1 | 6 |  | 10 | 1 | **66** |
| `Option` field | 1 | 52 | 1 |  |  |  | 21 | 8 | **83** |
| `bool` in an enum variant |  | 5 |  |  |  |  |  |  | **5** |
| `Option` in an enum variant |  | 5 |  |  |  |  |  |  | **5** |
| process-wide static | 3 |  |  |  |  | 4 |  | 1 | **8** |
| **all** | **46** | **130** | **6** | **9** | **7** | **4** | **31** | **39** | **272** |

What the dispositions mean: **remove**, the field goes with a redesign and nothing replaces it; **state**, it becomes a state enum or a type parameter of its owner (`Option` and `bool` fields that were a phase); **token**, a check made once at the boundary
gives a proof that the code above carries (`converged`, `trusted`, `valid_by_durability`, `learnt`: six rows; an earlier, broader rule called 16 rows tokens, and reading the fetch path (`fetch.md`) showed nine of them are small local states); **latch**, a one-way dirty flag (`changed`, `touched`, `restored`), held by one *residue* state per
ingredient; **config**, an options value and not a field of the state; **move**, a counter that belongs to the storage; **data**, honestly optional or an aggregate, reviewed; **keep**, kept with the reason in the note.

**Where the sites go, by machine** (the design that covers it): save 25 + 2, shift 17 + 6 + 4 + 3, revisions cluster 14, record machine 11, fetch/execute 10, residue 9, claim 7, rows 7, container 6, pass caches 6, typed ops 6, pool 6, round 5, eviction 5,
spill 5, identity 4, certify 4, interned 4, statistics 4, and the other 61 in smaller groups (subtree aggregates 16, diagnostics 12, armed-until-dropped 5, list ends 3, and one- or two-site machines). **Every row names its machine in the TSV.** Three machines are not yet designed and carry 25 + 14 + 9 rows: **save** (S3: the stages still carry `Option`s between them), **the revisions cluster**
(`QueryRevisionsExtraInner`, `MappedQueryRevisions`, `SavedRevisions`: `Option`s that stand for *which kind of revisions this is*), and **the residue** (one enum per ingredient for "what is saved of this is what the state it was restored from holds"). Those three are the next
design passes, ahead of any code, because they hold a third of the ledger.

**The honest limits of the count.** 39 `keep` and 30 `data` are 69 sites (25%) that I judged to stay, each with a stated reason (the armed-until-dropped idiom, a list's end, a diagnostic, an aggregate); that judgement is the part to dispute, and the tool makes it one line to change.
**The second pass is done and is in the 272, and the fetch-path rows were reclassified after reading them (`fetch.md`):** the tool now also reads numeric atomics (31 declarations, found by reading declarations and not the constructors that repeat them) and the fields of enum variants (10). Of the 41, **15 are states**: five atomics (the tracked slot's stamp, which is `Free`, `Held` or `Live(revision)` in one word; the cancellation counts of the runtime and of the session; the revisions flag byte; the interned pin count) and ten variant fields (four of the save's `Facts` and `TableOf`, the fetch outcome's `outer`, `Start`'s two optionals, the origin's `untracked` twice and `Decoded.extra`);
**7 go with designs** (three pass-cache counters, three spill counters, the LRU's stamp); **19 stay as data** (the cursors of the wait-free allocator, the wrapper words of `AtomicRevision`, an edge's key in words, the issuer's counter, a value or a finished result in an atomic), each with its reason in the note. The 11 enum-variant fields I estimated from a looser count are 10 by declaration. Erasure (`dyn`, `TypeId`), `unsafe` and panics are other clusters with their own census (`tower.md` §2).

## 2. The recipes (what the same move is, each time)

1. **A phase enum replaces a flag and the `Option`s it guards.** `{ held: Option<..>, saved: Option<..>, idle_since: Option<..>, used: bool }` is a state and an age; `Kept::{Saved, Held, Both}` with `Age` says so, and the code above it matches once. (Done for `Residence`, `Facts`, `TableOf`, `restore::Table`;
   shift K, save stages, the residue and the revisions cluster are the rest.)
2. **Check at the cold boundary; the proof above.** A `bool` that the hot code re-asks (`converged`, `valid_by_durability`) is asked once where the fact is made, and it becomes a token or the variant the caller matches. The six rows marked `token` are this; most of what first looked like it is a *state* of a small type (`fetch.md`), which is the more common case.
3. **A lock whose data is a machine's state is a phase split.** Two processes, one that appends while shared and one that mutates while exclusive, need no lock: the appends are a lock-free log or a per-session batch, the mutations are `&mut` at the boundary. (the 25 `remove` locks are covered by `shift.md`, `interned.md`, and the pass-cache, save, record and table designs; the three that remain are the inherent waits, `Coordinate.clones` and the claim's `Bed`, confined to one module each, and the serde-imposed stash of `SaveContext`.)
4. **A flag that mirrors a collection's emptiness is the collection's phase.** `has_pending_variants`, `has_held`, `has_variants`, `has_deferred`, `has_restored` each say "the map next to me is not empty, so skip the lock": with the lock gone the flag goes, and the collection is `Option<Box<Map>>` only where it
   is created once by a `&mut` (a phase of the storage), never by a query.
5. **A static is an identity issuer, a value the operation returns, or a counter of a storage.** Of 8: one issuer stays (`NONCE`), two become the report a save or restore returns, four become counters owned by the storage and read through it, and one, the process claim, is decided below.

## 3. G1, decided on its merits

The process claim (`CLAIMED`, `claim_the_process`, `Exclusive::sole`, `Sole`) is a stand-in for a brand. It makes one statement true for the whole tree by banning the alternative: "a handle names its storage by there being only one". It does so with a process-global mutex, a
panic, a `claim: bool` that the restore's staged storage passes to opt out (two types, `Staged` and `Live`, in one flag), and a set of process-wide counters that are right only while the storage is the only one. It costs every test: one storage per process **ever**, so the suite runs under nextest and a
second `Db` in a test binary panics. **Nothing in the library consumes `Sole`**; it was made for a process-global store outside the tree, and within this tree it proves nothing that anything uses.

**Decision: remove the singleton; identity is carried by values.**
* A storage is issued an identity at construction (`NONCE`, the one static that stays: a monotone counter is what makes "unique" a fact; exhaustion is a `Result` at the grant, G3).
* **Inside a session** a handle is checked by the compiler: the brand is a generative lifetime, so a handle of one session does not type-check against another. `Branded<'s,'b,S>` and `Reading<'_, Db>` exist; `reading.rs` says of its brand "for now the brand is one type, `Edges`, for every storage; the generative brand is to replace it", and the
  brand was proved in the `prototypes/brand` of `02f86875`. **That port is the unstarted piece and the largest.**
* **At a door** (a `Detached` handle re-admitted, an `Id` from bits) the check is a runtime compare with the storage's identity, and a mismatch is a typed `Foreign`, a value and not a panic. `Detached` carries the identity (8 bytes per handle; sizes are not counted in this phase).
* `Sole`, `Exclusive::sole` and `tests/sole.rs` are removed with the claim. This is the one place a **proof is dropped** (`CLAUDE.md`: dropping proofs is the bad kind of break), and the reason is that the proof was true only by ban and nobody here takes it; a holder of an external singleton proves its own singleton. **Overrule this if
  you want the proof kept**: the alternative is `Process`, a token made once in `main`, which types the ban and keeps it.
* The interim is the claim as it is. No `Process` token detour: it would change the 234 call sites of `Storage::open` twice.

## 4. The order this gives (bottom-up, replacing tower.md §7's Wave A)

**A1. Counters and reports** (no dependencies): the six statics that are neither the claim nor the issuer become storage counters and returned reports; the two locks of `generation.rs` (`first`, `written`), which I have not read, are looked at with them. **A2. Ground values**: `Id::from_bits` out of production, resources as `Results` (G2, G3).
**A3. The three undesigned machines** (save stages, the revisions cluster, the residue): design, with the existing tests as the acceptance set; a third of the ledger. **The fetch path is designed: `fetch.md`** (small local types, and one cross-frame signal, the stop, that must stay a runtime value: what is typed is the exchange that abandons a refused frame). **The revisions cluster is designed: `revisions.md`** (five machines, six steps). **The residue is designed: `residue.md`** (one `Latch`, a `Baseline` the storage holds, levels derived at the save's visit; it finds a missing guarantee: the save copies from a `last` file that nothing ties to the state the ingredients were armed against). **The save stages are designed: `save.md`** (a `Keep` verdict with its reason, one `Plan` enum, typed table reasons, a `Tally` apart from the state, and the save owning its flattener; it names the serde constraint that keeps one cell and one lock until ingredient bodies stop going through serde). All three undesigned machines now have designs. **A4. Identity**: the generative brand port, then the claim, `claim: bool`, `Sole` and `tests/sole.rs` out, and plain `cargo test` works (the 13 tests that need nextest
are the proof). Then the tower's waves as they were: allocation (B), records with R3 (C), engine with the shift (D), persistence (E), the watershed (F), the API (G).

**The gate, per cluster, at the end** (each wave moves the ledger; none may move it up; a new site without a rule fails `--unassigned`): statics 1; locks 3 (`Coordinate.clones`, the claim's `Bed`, and `SaveContext.error` until ingredient bodies leave serde: `save.md` Q1); `Option`/`bool` fields that stand for a phase 0 (`state`, `token`, `latch`, `config` rows all resolved; `keep` and `data`
remain as reviewed); cells only as pool cells. The second pass is in the tool already.
