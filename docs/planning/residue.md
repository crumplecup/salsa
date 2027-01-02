# The residue: "is what I would save what the state holds?", as one machine with a baseline

Written 2027-01-02 at `5e8fd30c`. Design gap 2 of `overhaul.md` § 4 (A3); the ingredient-level half of `revisions.md` M4. Read for it: `generation.rs` (whole), the 12 `touch` sites of `function*`, `keyed.rs` (`changed_since_restore`), `interned.rs`/`tracked_struct.rs`/`tracked_struct/slot.rs`
(`changed`), `database.rs` (the save's use, ~870-930; `seal`'s neighbour `mark_saved`), `zalsa.rs` (`seal`), `container.rs` (the copy of an unchanged segment, `SavedFile`), `ingredient.rs` (the trait methods). **Not read:** `input.rs` in depth (its per-key `Dirty`), `container.rs`'s
chunk-level reuse beyond the seam, `certify_unchanged_memos` (`container.rs:859`), who the callers are of a save with a `last` file.

## 1. What is there

One fact, "what a save would write of this is not what the state it was restored from (or the last save wrote) holds", at three levels, in seven representations:

| level | representation | raised by | read by |
|---|---|---|---|
| ingredient | `generation::Touched { touched: AtomicBool, first: Mutex<Option<String>> }`, in function, input, tracked_struct, interned (+ `input.durability_changed: Touched`) | `touch()` at 22 sites, `#[track_caller]`; the first one formats `file:line` and, if `SALSA_TRACE_TOUCH` is set in the environment, a backtrace | `unchanged_since_restore`, `touched_by` (trait methods), the save's `Segment.unchanged` |
| ingredient | `keyed.changed_since_restore: AtomicBool` | `touch`, `raise_floor`, `read_of` | the same trait method |
| key (input) | `generation::Dirty { restored: AtomicBool, written: Mutex<FxHashSet<u64>> }` | `mark(key)` on write | `is_as_restored(key)` at `input.rs:848` (chunk reuse) |
| slot | `changed: AtomicBool` in the interned `Value`, the tracked `Value`, the tracked `SlotMetadata` | `mark_changed`, update, allocation | the save's `unchanged` closure (chunk reuse), the chunk plan |
| memo | bits 2, 4, 8 of the flag byte | `revisions.md` | `bytes_hold_at`, `all_verified_now` |

**The arming**, by the same `Ingredient::mark_restored` (`&self`, through the erased trait), in exactly two places, each a loop over every ingredient: `Decoded::seal` (a restore finished) and `Database::mark_saved` ("what the ingredients hold is what a save wrote"). **The consumer**: the save, which for an ingredient
that is `unchanged && verified && durable` copies the segment from `last: Option<&SavedFile>` byte for byte (`container.rs:957`), and otherwise writes it again, a run of unchanged slots at a time.

### Defects

1. **The baseline is implicit, and nothing ties the flag to the file it is copied from.** `unchanged` says "equal to the state it was armed against". The copy reads `last`, which the caller passes. I searched `container.rs`, `database.rs`, `zalsa.rs`, `restore.rs` for anything that relates the two (`baseline`, `restored_from`, a check of `last` against what was restored or
   saved) and found nothing. So `unchanged` is a proof of something the save never looks at, and a `last` that is not the armed file is copied from in silence. Whether a caller can do it is the callers' contract (`SavedFile`'s doc says only "A file that a database was saved to"). **A missing guarantee, and the largest of the three:** a proof that would cost nothing to carry.
2. **Seven representations of one fact, three of which hold locks.** `Touched.first: Mutex<Option<String>>` (a diagnostic), `Dirty.written: Mutex<FxHashSet>` (a set of written keys), and `Touched`'s first touch reads the process environment (a hidden input of the process, in a library, at a cold path but an input all the same).
3. **Never-restored and as-restored are one state** (`touched == false`): an ingredient of a storage that was never restored and never written says "unchanged". The save survives it only because `last.segment(..)` is `None` then. It is right by accident of the other side.
4. **The memo-to-ingredient pairing is a convention** (`revisions.md` § 1): raise the memo's latch, and touch the ingredient's, at three sites by hand. The save *already visits every memo* of an ingredient it might copy (`all_verified_now`, `function.rs:2097`), so the pairing is redundant wherever the visit can see the fact.
5. **`mark_restored` is `&self` through the erased trait and is called on every ingredient by two loops.** Arming is exclusive, and the type does not say so.
6. `durability_changed: Touched` on inputs is a *different* fact riding the same type: "a write changed the durability of an input, so no function ingredient is copied whole" (`database.rs:873`). It is an ingredient-level raise whose *reader is a different ingredient kind*, and the bool `durabilities_held` is the proof the function ingredients check.

## 2. The machines

**R1. The baseline is a value, and the storage has one.** `Baseline` is the identity of a file state: the hash of its index, which `SavedFile::open` already computes to recognise a whole trailer (`hash_of`), and which a save knows of the file it wrote. The storage holds `Rebased::{Never, Onto(Baseline)}` (a
*phase* of the storage, not an option on the side). **One exchange arms everything:** `Zalsa::rebase(&mut self, baseline: Baseline)` arms every ingredient's latch and records the baseline, and it is the only way either changes; `seal` and `mark_saved` become two callers of it, each presenting the baseline
of the file they hold. The latch carries no baseline of its own (all ingredients are armed together, by the one function, so one baseline per storage is the whole fact: this is the sidecar at the granularity where it is true).
**The proof the save takes:** `Copyable<'f>`, made from `(&Standing, &'f SavedFile)` only if the standing is `Armed` and `file.baseline() == the storage's`. `Segment.unchanged: bool` becomes `Segment.copy: Option<Copyable<'f>>`, carrying the file it may copy from, so
`writer.copy(file, chunk)` takes the proof's file and not the caller's `last`. Where they differ the segment is written again (safe, wasteful), and that is a behaviour the suites can pin. *This adds a guarantee and drops none.*

**R2. One latch.** `Latch` in `generation.rs`: one byte, `Standing::{Unarmed, Armed, Changed(Cause)}`. `raise(&self, Cause)` is a load of the byte and, only if it is `Armed`, a compare-exchange to `Changed(cause)` (first wins): the publish path's cost stays one relaxed load and one branch, as `touch` is now.
`arm(&mut self)` is exclusive, so a latch cannot be armed while a query runs. `standing(&self) -> Standing` is an acquire load. `Cause` is a `u8` enum, one variant per reason, **named by the caller** where today `#[track_caller]` captured a line: the causes I read are memo published, memo dropped (eviction), memo retired, spilled, kept
results changed (marked idle, installed, held), invalidated, input written, input durability changed, slot allocated/updated/deleted, key read, floor raised, struct made/changed; the final list is the one the compiler asks for, at the sites. `touched_by() -> Option<String>` becomes `standing().cause()`, which is better for the diagnostic
(`"ingredient X saved whole: no"`, `cause = MemoPublished`), and loses the line number. **The `Mutex<Option<String>>`, the formatting, the `SALSA_TRACE_TOUCH` read and the backtrace go.** (If the line is missed, a feature-gated `#[track_caller]` diagnostic can return; it must not be a field of the state.)
Replaces: `Touched` (4 ingredient kinds + `durability_changed`), `keyed.changed_since_restore`, the three `changed` of slots, `Dirty.restored`.

**R3. Levels derived, not paired.** The function ingredient's latch is raised only by **structural** changes of its memo set (published, dropped, retired, spilled, kept results changed): things the visit cannot see, because a memo that is gone or new is not in a state. **Facts of a memo that remains** (out of date, summary changed, snapshot stale:
`revisions.md` bits 2, 4, 8) are not raised at the ingredient at all: the visit `all_verified_now` already makes asks, for each memo that is serialised, `encoding_holds()` (not flagged) together with what it asks now. That removes the three pairing sites and `accumulator_summary_changed` from the `Ingredient` trait (and `touch_memos`'s
memo-level calls). Caveat, exact: the visit is made only "when the rest says the ingredient may be copied", which is when it is needed, and it must check the memo latches in the same pass, not in a second.

**R4. Keys.** `Dirty` (a flag plus a locked set of written keys) becomes a `Latch` in each input slot, if inputs have a slot to hold one (unread: § 5 Q1), and then `is_as_restored(key)` is `slot.latch.standing().is_armed()`. If an input has no slot the fallback is a per-ingredient `Latch` and no per-key reuse, which is a regression in reuse that I would measure before taking.

**R5. The durability proof.** `durabilities_held: bool` (`database.rs:873`) becomes the token `DurabilitiesHeld<'z>`, made by one fold over the input ingredients' latches (cause `Durability`), and required by the function ingredient's `Copyable`. One fact, one place, and a function ingredient cannot be copied whole without it.

## 3. Steps (each ends with fmt, clippy on the feature sets, the targeted tests)

| step | change | ledger rows | tests that pin it |
|---|---|---|---|
| 1 | R2 `Latch` replaces `Touched`, `keyed`, slot `changed`, `Dirty.restored` (behaviour identical, causes named) | `Touched.touched/first`, `Dirty.restored`, `keyed.changed_since_restore`, 3 × `changed`, `has_restored` (latch part) | persistence suites that assert save reuse (`persistence_*`, `interned_*`), `save_reuse` diag |
| 2 | R1 `Baseline`, `rebase`, `Copyable` (adds the guarantee) | `Segment.unchanged`, `Writer.onto_last`, `IngredientSave.copied` | new: save with a `last` that is not the restored file writes again |
| 3 | R3 derive memo-level | `accumulator_summary_changed`, `touch_memos` memo calls | `salsa_memo_layer`, `salsa_variants`, accumulator persistence tests |
| 4 | R5 `DurabilitiesHeld` | `durabilities_held`, `durability_changed` | durability-change persistence tests |
| 5 | R4 keys | `Dirty.written` | input persistence tests |

## 4. What it costs and what is measured

Step 1 is instruction-neutral in the query path (publish raises with one relaxed load as now); step 3 adds work in a visit that already happens. Measured at the wave end as the plan says, not per step; the micro-bench is a restore-then-query-then-save of a database with N memos, counting the save's phase timers
that already exist (`SavePhases`) and the segments copied against rewritten, which must not drop.

## 5. Open questions

* **Q1. Do inputs have a slot for a latch?** (`input.rs` unread for this.) Decides R4's form.
* **Q2. Is a save with a `last` that is not the armed file a use anyone has** (the tests, the benches)? If a test does it on purpose, R1 changes what it sees (it writes again) and the test is updated on purpose, as for the interned timing tests.
* **Q3. What is the baseline of a storage restored from a file and then saved to a different one?** By R1, `mark_saved` rebases onto the file it wrote, so the next save copies from that one, which is what the doc of `mark_saved` says it is for.
* **Q4. Where is `Rebased` read besides the save?** `certify_unchanged_memos` (`container.rs:859`) makes memos "as a verification would have" of what is shown unchanged: it is a consumer of the same fact and must take the same proof. Unread.
