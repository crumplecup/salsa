# The revisions cluster: what a memo's revisions are, as states

Written 2027-01-02 at `aa429f72`. Design gap 1 of `overhaul.md` § 4 (A3). Read for it: `zalsa_local.rs` (`QueryRevisions`, `QueryRevisionsExtra(Inner)`, `Building`, `DetachedRevisions`, `OriginAndExtra`, `Decoded`, `MappedQueryRevisions`,
`SavedRevisions`), `active_query.rs` (`ActiveQuery`, `QueryCompletion`), and the writers and readers of the flag byte in `function/memo.rs`, `function.rs`, `function/maybe_changed_after.rs`. **Not read** (so not designed here): the tracked-struct side of `ActiveQuery`
(`tracked_struct_ids`, stale ids), cycle completion (`CycleHeads` and `IterationStamp` beyond their `is_default`), `zalsa_local/edge_cells.rs`, who calls `set_contributors` (so whether `Contributors` without `Snapshot` occurs is open, Q2).

## 1. What is there, by what it says

`QueryRevisions` is `{ changed_at, durability, origin_and_extra, accumulated_inputs, flags: AtomicU8 }`. It is already a *staged* value: `ActiveQuery` (running) → `QueryCompletion` → `Building` (revisions + their extra beside them) → `Pending` → published `QueryRevisions` → `DetachedRevisions`
(owns everything; what a layer holds) → `MappedQueryRevisions` (save view) / `SavedRevisions` (restore view, refers to sets by number) → `resolve` back to `DetachedRevisions`. The stages are the good part; the defects are inside them.

**The flag byte is four facts of three different machines.** Values as the code uses them (the doc comment says bits 1-4 and is off by one: the values are 2, 4, 8, 16):

| value | name | set by | phase of the set | read by | what it says |
|---|---|---|---|---|---|
| 2 | out of date | `invalidate` (`memo.rs:684`, from `function.rs:1382` under `&mut self.column`, and `exclusive.rs`); restore (`set_out_of_date(out_of_date)` from the saved memo) | exclusive / restore | about eleven sites: `is_verified_at`, execute, keep, maybe_changed_after, accumulator_graph ×2, contribution_snapshot, `bytes_hold_at`, save | "this memo may not be taken as verified, whatever its stamp says" |
| 4 | summary changed | `accumulator_summary_now_differs`, `invalidate_contribution_snapshot` | **shared** (verification) | `bytes_hold_at` only (save) | "the bytes this memo was restored as no longer describe it" |
| 8 | snapshot stale | `invalidate_contribution_snapshot` (with 4) | **shared** (`maybe_changed_after:443`) | `contribution_snapshot()`, so every verification of a memo that has accumulator state | "the snapshot in my extra is there but is not to be used" (cleared by `set_contribution_snapshot`) |
| 16 | has accumulator state | `note_accumulator_state` after either setter | exclusive / building | `update_accumulated_inputs`, maybe_changed_after:443 | a **mirror**: `contributors.is_some() \|\| snapshot.is_some()`, kept so the hot path need not follow the extra pointer; the doc says it "is not false when it has either", which is a promise a reader must trust |

What they really are:
* **2 is the memo's standing**, and it is half of a fact whose other half is `verified_at`: `is_verified_at` is `verified_at.is(rev) && !out_of_date`. Invalidation *also* resets the stamp to `Revision::start()`; the flag exists because verification may re-stamp and must not revive it. One fact in two words.
* **4 is the standing of the restored bytes**, and together with `Spilled.from_state`, `Spilled.saved_as_current` (two `bool`s in the ledger) and bit 2 it decides `bytes_hold_at`. It is *also* raised at the ingredient (`touched.touch()`): **the pairing "raise the memo's latch, and touch the ingredient's" is a convention**, visible in the three sites that do both (`accumulator_summary_now_differs`, `invalidate_contribution_snapshot`, `invalidate_memo`) and nowhere enforced. If a site raised 4 and forgot the touch, the ingredient's table would be reused with a stale memo in it.
* **8 and 16 are the accumulator side**, and 16 is derived.

The other defects of the cluster, each a ledger row:
* `verified_final: bool` in both wire forms (`MappedQueryRevisions` writes `true`; `SavedRevisions` reads it `#[allow(dead_code)]`): a proof kept as a bool, never looked at. Nothing is saved that is not final; restore does not check.
* `accumulated_inputs: bool` on the wire, where `InputAccumulatedValues::{Empty, Any}` is the two-state enum the memo holds.
* `QueryCompletion.untracked_read` / `ActiveQuery.untracked_read` → `OriginAndExtra::derived_in(edges, untracked: bool, ..)`, `Decoded::{Pooled, EmptyEx, Empty}{ untracked: bool }`, `DetachedOrigin::Derived { untracked: bool, .. }`: the kind of origin (`Derived` / `DerivedUntracked`, an enum the code *has*: `QueryOriginKind`, `QueryOriginRef`) decided by a bool that is passed
  around, in four places, and re-derived into the enum at the end.
* `force_extra: bool` (`QueryRevisionsExtra::new`, `active_query.rs:343..432`, `zalsa_local.rs:4166`): "keep an extra even if empty", so that cycle heads can be restored without rebuilding the origin. It *is* a state, `Decoded::EmptyEx`.
* `QueryRevisionsExtra(Option<Inner>)` and inside `Inner` three more optionals that arrive one at a time (`ownership`, `contributors`, `contribution_snapshot`), each written by a separate setter that must afterwards call `note_accumulator_state`.
* `ActiveQuery.ownership: Option<Box<MemoOwnership>>` (persistence): not read in depth; tied to the ownership machine (E9).

## 2. The machines

**M1. Origin kind, one enum, everywhere.** `Origin::{Assigned, Derived, Untracked}` (the existing `QueryOriginKind` without the layout bit, which stays a packing detail of `OriginAndExtraTag`). `ActiveQuery` holds `Reads::{Tracked, Untracked}` with one transition `untracked(&mut self)` (a one-way phase of a value that has `&mut`, so
a plain enum and not a flag). `QueryCompletion` carries the `Reads`; `derived_in` takes it; `Decoded::{Pooled, EmptyEx, Empty}` carry the kind and not a bool; `DetachedOrigin` has three variants. *Removes* `untracked_read` ×2, the three `untracked` fields and the parameter. The byte layout is unchanged.

**M2. Extra is a value with parts, built once.** Today the extra is an `Option<Inner>` that is created empty and then mutated by setters. The parts arrive in two sets and at two times: the *execution* parts (`tracked_struct_ids`, `cycle_heads`, `iteration`, `accumulated`) when the query completes, and the *persistence* parts (`ownership`, `contributors`, `snapshot`) when a memo is
restored or kept. So two types: `Extra` (execution, what `QueryRevisionsExtra::new` builds) and `Standing`-side `Contributions` (below), joined in the published revisions; `force_extra` becomes `Extra::reserved()`, a named constructor for the state that `Decoded::EmptyEx` already is. The Option of the whole stays where it is a tag
(`Decoded::Direct`/`Empty` vs `Pooled`), because that *is* the packed "no extra" state. **Not** an Option of a Box anywhere a reader has to ask.

**M3. Contributions, the accumulator side.** `Contributions::{Absent, Listed(Arc<[QueryEdge]>), Snapshotted { edges, snapshot }}` (Q2 decides whether `Listed` and `Snapshotted` are one with an optional). Bit 16 is then derived: it is `!matches!(c, Absent)`, stored **in the tag of the origin** if the hot path needs it without the pointer
(the extra's presence is already in the tag, `Decoded::{Direct, Empty}` against `Pooled`; whether a bit is free there is Q5). The two setters become one exchange `Contributions -> Contributions` that rebuilds the tag, and `note_accumulator_state` disappears because the mirror is no longer a separate field. *Removes bit 16, `note_accumulator_state`, two of the three `Option`s of `Inner`.*

**M4. Standing: the one fact of 2, 4 and 8.** Two levels, because two phases write.
* *Exclusive-phase facts* are set under `&mut`. **Bit 2 is one of them.** It moves into the stamp: `verified_at` becomes `Stamp::{At(Revision), Invalidated}` in one atomic (a reserved value, as `OptionalAtomicRevision` already does for absence). `is_verified_at` is one load; verification's re-stamp is
  `stamp.verify(rev)`, a compare that leaves `Invalidated` alone (invalidation runs only in the exclusive phase: `function.rs:1382` is `invalidate_memo(&mut self, ..)`, `exclusive.rs:1492` is `&mut self`, and `memo.rs:2069` is a test; so a re-stamp races only with another shared-phase re-stamp). *Removes bit 2 and the second read at about eleven sites.*
* *Shared-phase facts* (4 and 8) are raised by verification through `&self`. They are one-way latches in a shared phase, and there the honest type is a **monotone cell** `Latch<Kind>` with `raise(&self) -> Raised<Kind>`, `is_raised(&self)`, and `clear(&mut self)` (the only clearing is a `&mut`, at a boundary: `set_contribution_snapshot`).
  That is a wrapper, and by itself it is the weak form. **The strong form removes the pairing**: the memo-level latch 4 exists only so that the ingredient can be touched; make the ingredient's fact *derived* from a record of the memos that raised: verification appends the memo's id to the ingredient's **residue log**
  (append-only, lock-free: the same machine as the window's, `shift.md` Q1), `touched` is `!log.is_empty()`, `bytes_hold_at` asks "is this id in the log" at save, in the exclusive phase. Then there is one fact in one place and no convention to forget. Bit 4 goes; bit 8 stays as a `Latch` on the memo, because the hot path needs it
  without a lookup, and raising it appends to the same log (one call, `Raised` cannot be obtained without it).

**M5. The wire.** `verified_final` becomes `Final`, a unit type that serializes as `true` and refuses to deserialize anything else (a typed restore error), so the file format is unchanged and a restore that meets a non-final memo says so instead of ignoring it. `accumulated_inputs` is written and read as the `InputAccumulatedValues` it is (serde
encodes a two-variant enum as a bool only with a custom impl: a `#[serde(with)]` that keeps the bytes).

## 3. What each step removes, in ledger rows

| step | change | rows |
|---|---|---|
| 1 | M1 origin kind | `active_query untracked_read`, `QueryCompletion.untracked_read`, `Decoded` ×3, `DetachedOrigin.untracked` (6) |
| 2 | M5 wire | `verified_final` ×2, `accumulated_inputs` ×2 (4) |
| 3 | M2 extra | `force_extra` ×3 params, `QueryRevisionsExtra.0`, `ActiveQuery.ownership` (separated from the extra, E9) |
| 4 | M3 contributions | `note_accumulator_state`, 16, `contributors`, `contribution_snapshot` options (3) |
| 5 | M4 standing, exclusive half | bit 2, `Spilled.saved_as_current`/`from_state` folded with the stamp (Origin in S4) |
| 6 | M4 shared half + residue log | bit 4, ingredient `touched` (joins the residue design, § 4) |

The first two steps change no behaviour and no layout; they are the safe bottom floor and are done first. 3 to 6 change layout inside `zalsa_local.rs` and touch the packed tag; their gate is the layout tests (`size_is!`) and the persistence suite.

## 4. What this leaves for the residue design

M4's shared half **is** the residue machine at memo level. The ingredient level (`Touched.touched`, `Dirty.restored`, `keyed.changed_since_restore`, `tracked_struct` `changed`/`dormant` ×3, `interned.Value.changed`, `IngredientImpl.has_restored`) has the same shape: a one-way "what I hold no longer matches what I was restored as", raised by a shared-phase
write and read at the boundary. Designing them as one (a per-ingredient residue log that the save reads, with the memo's own stamp carrying the exclusive half) is the next document; it is why this document stops at M4 and does not invent the ingredient half.

## 5. Open questions, with the lean

* **Q1. Is the stamp's `Invalidated` a reserved value, or the third state of a small enum in a second word?** Lean: the reserved value (one word, as `OptionalAtomicRevision`). The test is `maybe_changed_after`'s and `keep`'s behaviour after a swap; `salsa_memo_layer` and `salsa_variants` cover it.
* **Q1b. Who else stores to the stamp?** `validity_tests` says "bulk marking or a stale saved stamp is not permission to clear explicit invalidation", so there are plain stores (`stamp_silently`, restore's `verified_at`). Each must go through `verify` or M4's exclusive half is a rename. Read them first.
* **Q2. Do `contributors` without a snapshot occur?** Read `set_contributors`'s callers (`keep`, `variants`, restore) before M3; the wire allows both independently. If it does, `Contributions` has three variants; if not, two.
* **Q3. Is the "no extra" fast path worth a second type?** Every ordinary query has no extra, and `Decoded::{Direct, Empty}` make it free. M2 must not add a word or a branch to that path. Measured at the wave end, not per step.
* **Q5. Is a bit free in `OriginAndExtraTag`?** `size_is!(OriginAndExtraTag, 1)` pins it to one byte; the layout bit and kind take 3. Five bits remain by arithmetic, unread.
* **Q4. `ActiveQuery.ownership`**: moves with E9 (ownership), not here.
