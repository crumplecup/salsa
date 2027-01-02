# The save stages: verdicts, plans and a tally, as types

Written 2027-01-02 at `d7b8f498`. Design gap 3 of `overhaul.md` § 4 (A3), the last of the three. Read for it: `function/save.rs` (all 974 lines' shapes; `Looking::new`, `look`, `finish`, `tabled` in the part that matters, `TableOf`, `Looked`, `Writer`, `Step`), the driver in `function.rs` (`SerializeIngredient`, the end of its `serialize`, `SaveReport`),
`save.rs` (`SaveContext`), `zalsa.rs` (`take_save_flattener`, `return_save_flattener`). **Not read:** `tabled`'s body between the first 40 lines and `TableOf` (it decides whether the last table is taken), `steps`, `variant_parts`, `write_kept`/`write_held` beyond their signatures, `flatten.rs` (`EdgeFlattener`), and how the interned/tracked/input ingredients save
(they use the same `serialize_map` protocol).

## 1. What is there

The module doc already states the tower: "A stage is a type that is made by the one before, so that a memo is not written before the memos are looked at and put in order." `Looking` → `Looked` → `Tabled` → (`Writer`, `Steps`) → the driver writes. The stages are right. What is wrong is what they carry and how they are made.

**`Looking` is 32 fields of six kinds in one struct:** (1) what it looks with (`zalsa`, `reader`, `name`, `ingredient`), (2) the last state's cut (`plan`, `keeping`), (3) the flattener and its ownership (`shares`, `flattener`, and `flattener.owner`), (4) the per-memo rows (`keys`, `names`, `headers`, `clean`), (5) the sets
being numbered (`numbers`, `restored_count`, `added`, `made_seen`), (6) **a tally** that only a message reads (`tally_kinds`, `counting_use`, `explain`, `by_kind`, `own_edges`, `count`, `looking`, `accumulator_payload_replays`, `accumulator_graph_replays`, `used`, `not_kept`, `counts`, `shown`, `started`, `before`,
`after_restored_sets`). `finish` rebuilds `Looked` by moving **every field by hand** (a 24-line struct literal), and `tabled` destructures `Looked` again into 12 locals, and the driver does the same a third time into about thirty locals to make `SaveReport`, a second struct of 33 fields that only `.say()`s.

**The defects, each a ledger row:**
1. **`clean: Vec<bool>`** is the verdict "this memo's bytes are kept as the last state had them". It is `keeping.is_some() && replay.is_none() && facts.bytes_hold()`, a conjunction of three proofs collapsed into a bool at the one site, and **the reason it is not clean is recomputed next to it as a magic number** (`why = 0..=4` indexing `not_kept: [u64; 5]`):
   no sets to keep numbers by, it replays accumulated values, it was made (not restored), it was flagged out of date, or its bytes were written as of another revision. The verdict and its reason are one fact in two places. `Writer::origin(.., clean: bool)` re-asks it.
2. **`plan: Option<Arc<Vec<PlannedChunk>>>` and `keeping: Option<SavedSets>`, where `keeping = plan.and(restored_sets)`.** `keeping.is_some()` implies `plan.is_some()`: three states (no cut; a cut and no sets; a cut and its sets) in two Options. It is in `Looking`, `Looked`, `Writer` (as `keeping`), `Steps`' argument, and `SaveReport.keeping: bool`.
3. **`table_why: &str`** in `tabled` is a reason as a string literal (`"taken"`, `"the last file did not have this ingredient cut"`, `"the ingredient restored no sets"`, `"the last table had no sets to add to"`, ...): a state named by prose, assigned at each `break 'table None`. `TableOf::Taken { appended: Option<LocalSets> }` is two states.
4. **`Facts::Restored { decoded: bool, bytes_hold: bool }`**: two independent facts, as bools, that `look` reads in different combinations. `bytes_hold` is, exactly, `memo.bytes_hold_at(zalsa)`, the memo-level proof of `revisions.md` M4 / `residue.md` R3, reduced to a bool on its way here.
5. **`shares: bool` + `flattener.owner: Option<IngredientIndex>`**, both set from `is_fingerprint(ingredient)`: the flattener is *shared* across the ingredients of a save (its numbering and its walks are reused) or *owned* by a fingerprint ingredient. Two fields, one fact. **The shared one is passed between ingredients by a `Mutex<Option<EdgeFlattener>>` in `Zalsa`** (`take_save_flattener`
   / `return_save_flattener`), and the driver returns it in the last lines of `serialize`, **after** several `?`s: on an error the flattener is not returned, and the next ingredient makes a fresh one. That save has failed anyway, so it is harmless, and it is the shape of the defect this work keeps finding: a lifetime whose end is not modelled (`no-leak-as-design`).
6. **Three diagnostic `bool`s read from the tracing level at construction** (`tally_kinds`, `counting_use`, `explain`), and a fourth, `shown`, that turns `explain` off by assigning `false` after five messages: a configuration and a counter in the state.
7. `SerializeIngredient.errors: Option<&SaveContext>`: see Q2. `SaveContext.error: parking_lot::Mutex<Option<SaveError>>`: "the lock is acquired only on a codec failure", there to keep serialization views `Send + Sync`, and there because `serde::Serialize::serialize` returns `S::Error`, whose only constructor is `custom(msg)`: a typed error cannot pass through generic serde.

## 2. The machines

**V1. The keep verdict.** `Keep::{Clean, Again(Why)}`, `Why::{NoSets, Replays, Made, OutOfDate, BytesDiffer}` (`u8`, with `Why::COUNT` and `not_kept: [u64; Why::COUNT]` indexed by it). One function makes it, `Keep::of(plan, replay, facts, header)`, and it is the only place that decides: the magic `why` and the conjunction go. `Clean` is made **only from a `BytesHold` proof**
(the token of `revisions.md` M4: `header.encoding_holds(zalsa) -> Option<BytesHold>`), so `Facts::Restored { decoded, bytes_hold: bool }` becomes `Facts::Restored { form: Form::{Bytes, Decoded}, bytes: Bytes::{Hold(BytesHold), Differ} }`, and `Keep::Clean(BytesHold)` cannot be built without it. `Looked.clean: Vec<bool>` → `Vec<Keep>` (one byte), `Writer::origin` takes
`Keep` and matches. *Removes `clean: bool` ×3, `why`, the `Facts` bools.*

**V2. The plan is one enum.** `Plan::{Uncut, Cut(Arc<Vec<PlannedChunk>>), CutWithSets { chunks, sets: SavedSets }}`, built once in `Looking::new` (`zalsa.chunk_plan_of` and `restored_sets`), carried by move, and the methods the stages ask are on it (`keeps() -> Option<SavedSets>`, `chunks() -> Option<&[PlannedChunk]>`). `Writer` holds `Plan` (or the
`SavedSets` of it), `steps` takes `&Plan`. *Removes two Options in five places and `SaveReport.keeping`.*

**V3. The table's reason is a type.** `TableOf::{Made(why: Made, LocalSets), Taken { chunks, memos }, TakenAppended { chunks, memos, appended }}` with `Made::{NotCut, NoSetsRestored, NothingToAppendTo, ...}` (one per `break 'table None`, read off the code when it is written) and a `Display` that says what the strings say now. The diagnostic reads the type; nothing is assigned as prose.
*Removes `table_why: &str` and `appended: Option`, `table.taken()/made()` accessors' Options become matches.*

**V4. The tally is not the state.** `Tally::{Off, On(Box<Counts>)}`, chosen once from the tracing level: `Counts` holds `by_kind`, `used`, `not_kept`, `counts`, the replay counts, the timers, `shown`; `tally_kinds`, `counting_use`, `explain` are read from the `On` variant's own config. The stages carry **one field** `tally` by move, and a stage that adds to it says so with a method
(`tally.looked(&facts, &keep)`), which is a no-op on `Off`. The state that later stages need is then small: `order`, `keys`, `keep`, `numbers`, `added`, `flattener`, `plan`. `SaveReport` is **the product of the tally** (`Tally::report(self, ...) -> Option<Report>`), and the driver's thirty locals go. The per-stage timers that feed the
report (`started`, `after_*`) are `Tally::On` data: when Off they are not read. *Removes the 24-line move in `finish`, the 12-local destructure in `tabled`, the thirty-local one in the driver, `SaveReport` as a separate struct of about 33 fields, 3 config bools and `shown`.*

**V5. The flattener belongs to the save.** `Flattening::{Shared, Owned(IngredientIndex)}` replaces `shares` and `owner`. The shared `EdgeFlattener` is owned by the save as a whole, lent to each ingredient's stages as `&mut` by whoever drives the ingredients, and the lending **ends in a guard** (`Lent<'s>` whose `Drop` puts it back, as the window's guard of
`shift.md`), so an error return gives it back too. Removes `Zalsa.save_flattener: Mutex<Option<..>>`, `take_/return_save_flattener`. **This needs the driver to hold `&mut Saving`, and that is the constraint of Q1.**

## 3. The constraint: `serde::Serialize::serialize(&self)`

The container calls `sink.segment(named, &SerializeIngredient(..))`, which serializes through serde with `&self`. So state that is passed from one ingredient's save to the next (the flattener) or written on a failure (the error) can only be reached through a cell, and that is why `Zalsa` holds a `Mutex` and `SaveContext` holds one. Two ways out, and **I lean to the first and do the second only if the first fails**:

* **(i) A one-shot adapter.** `SerializeIngredient` holds `Cell<Option<&mut Saving>>` and `serialize` takes it exactly once; a second call is a serde error (`custom("serialized twice")`), not a panic. That is **one cell in one adapter, imposed by serde's signature** (class: the same as `rows.decided`, kept for the same reason), instead of a `Mutex` in `Zalsa`, a `Mutex` in `SaveContext`
  and a `Mutex` in `spill`. The save's state is `&mut Saving` everywhere below the adapter. V5 follows from it.
* **(ii) The container stops using serde for ingredient bodies.** A trait `SegmentBody { fn write(&self, w: &mut SegmentWriter, saving: &mut Saving) -> Result<(), SaveError> }`, with serde only for values. The error is then typed all the way (`SaveContext`'s stash, and `errors: Option<&SaveContext>` in a dozen signatures, go). This is the right end state and the largest change: every ingredient's `serialize_map` body, and
  the interned, tracked and input savers, would move. It is a wave of its own and not part of this design.

## 4. Steps and what they remove

| step | change | rows |
|---|---|---|
| 1 | V2 `Plan` | `plan`, `keeping` ×5 places, `SaveReport.keeping` |
| 2 | V3 `TableOf` reasons | `table_why`, `appended`, `table_taken` |
| 3 | V1 `Keep`, `Why`, `Facts` forms (needs `revisions.md` M4's `BytesHold`; before it, `Keep::of` takes the bool and the token lands later) | `clean` ×3, `why`, `not_kept` magic index, `Facts` bools, `Writer::origin(clean)` |
| 4 | V4 `Tally` | `tally_kinds`, `counting_use`, `explain`, `shown`, `SaveReport` (about 33), `Looked`'s thirteen diagnostic fields |
| 5 | V5 + (i) `Saving` and the lent flattener | `shares`, `owner`, `Zalsa.save_flattener`, the `SaveContext` lock's cause, `spill.by_query` lock (to confirm) |

Steps 1 to 4 change no behaviour and no layout of anything stored; the suite is the persistence tests and the save-reuse diagnostics. Step 5 is the one with the constraint; it is last.

## 5. Open questions

* **Q1. (i) or (ii)?** Lean (i). Decided at step 5 by reading the three other savers: if their `serialize` bodies already fit one adapter, (i) is enough for this phase.
* **Q2. Is `SaveContext`'s lock removable under (i)?** The error is written at a failure, from inside nested serde generic code that holds only `&self` views (`Send + Sync` is asked of them). Under (i) the views can hold the adapter's `&mut` no more than `&self` can: so the stash stays until (ii). **I have moved `SaveContext.error` from `remove` to `keep` in the ledger**, reason: serde-imposed, ends with (ii).
* **Q3. `spill.by_query: Mutex`** (ledger): read `spill.rs` before step 5; it may be one more value the save should own.
* **Q4. Is `Tally::Off` a branch in the hot loop?** `look` is called per memo. The branch is on an enum already in a register and `Off` makes every `tally.*` call an early return; measured at the wave end as the plan says.
