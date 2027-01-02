# The fetch path: searches, seeds, outcomes and stops, as types

Written 2027-01-02 at `07efc9e3`. Covers the `E4 fetch` rows of the ledger (and the two `stops` rows). Read for it: `function/execute.rs` (`KeptView`, `Search`, `Searched`, `search_kept` in full, `PreviousIteration`, `previous_iteration`, `QueryExecutionOutcome`), `function/memo.rs` (`MemoRef`), `failed.rs` (`Stopped`, `Failed`, `Reason`),
`zalsa_local.rs` (`mark_stopped`, `take_stopped`, `why`, the write at :619), and the callers of the stop functions. **Not read:** the body of `execute` after the search (how the outcomes are produced), `cycle.rs`, `claim.rs` around :291.

**A correction first.** The ledger's first classification of these rows was one broad rule ("derivable from Residence/Kept: read once at the boundary", `token`). Reading the code, that was wrong for half of them: they are small local types, and one (`stopped`) is a signal that must stay a runtime value. The rules are split below, and the ledger is regenerated from them.

## 1. What is there, and what each is

| site | what it is | disposition |
|---|---|---|
| `KeptView.holds_value` | the kept result has a value and not only contribution headers: the *form* of a `Kept` (`shift.md` K: `Saved`/`Held`/`Both`) read through a view | **state**, of K: `KeptView { read, header, form }`; the search asks the form |
| `KeptView.reclaimable` | "a displaced memo can still have readers in this revision": the read-claim state of the slot the memo is in | **state**, of the record machine (R2 `Claim`): `Reclaim::{Free, Borrowed}` made where the claim is looked at |
| `KeptView.has_saved` | read **only** in a `WARN` message (`saved = view.has_saved`) | **remove**: the message asks the `Kept` |
| `Search.persist`, `Search.needs_value` | used in one condition: `needs_value && (!persist \|\| !view.holds_value)` rejects. `persist` is `C::PERSIST`, a constant of the query, passed as a runtime bool because the search is compiled once for all queries (the module's stated reason) | **state**: `Need::{Value, Metadata}`, and `Need::Value` exists only for a persisting query: `Need::of::<C>(wants_value) -> Need` returns `Metadata` for a query that does not persist, so the condition is `need == Value && !view.form.holds_value()` and `persist` is gone |
| `Search.old_has_outputs` | a fact about the memo being replaced, read in one condition | **state**: `Prior::{Bare, Made}` (it made tracked outputs or did not) |
| `Searched { index: Option<usize>, accumulated_inputs, matched_snapshot: Option<Arc<..>> }` | `matched_snapshot` is `Some` only if `index` is, and is set on the one path that returns `true` through the snapshot; `accumulated_inputs` is the running value of the reads | **state**: `Searched::{Missing, ByReads { index, accumulated_inputs }, BySnapshot { index, snapshot }}` |
| `PreviousIteration.reuse_as_provisional` | "only use the last provisional memo if it was a cycle head in the last iteration: to force at least two executions" | **state**: `Previous::{AsProvisional(IterationStamp), Rerun(IterationStamp)}` (the name of what the next lap does) |
| `previous_iteration(.., has_value: bool, ..)` | the caller passes the fact it already read from the `MemoRef` | **token**: takes the `MemoRef`'s valued form; `None` if it is not valued |
| `MemoRef.has_value`, `TracingDebug.has_value` | "whether the memo holds a value, as it did when the handle was made": a snapshot of a fact, docked as a field; `MemoRef::held` builds it with `true` | **state**: `MemoRef::{Valued(header), Valueless(header)}` (same size), made by `of` and `held`; `has_current_value` matches |
| `QueryExecutionOutcome::CycleHead.outer: Option<Outer>` (`Participant` has `outer: Outer`) | a head with no outer cycle, or one that is nested | **state**: two variants, `CycleHead` (outermost) and `NestedHead { outer }` |
| `ActiveQuery.stopped: bool`, `mark_stopped`, `take_stopped` | see § 2: a **cross-frame signal**, not a phase of the frame | **state** as an enum with the completion's exchange, § 2 |
| `ZalsaLocal.why: Option<Failed>` | "why this handle was last stopped": **history**, kept after the frame is gone, asked by `session.why()` | **data**, kept: a handle that never stopped has none; it is not a phase of the handle (it can be stopped again) |

## 2. The stop: why it is a runtime signal, and what type it can have

`Stopped` is already a ZST proof (`failed.rs`: "a read gave no value"), and a read that is refused returns it. The frame is *also* marked (`mark_stopped`, nine call sites in `fetch`, `accumulated`, `specify`, `session`) and the completion asks (`take_stopped`: `claim.rs:291`, `fetch.rs:632`, `execute.rs:1050`, `execute.rs:1150`), because **user code can swallow the `Stopped`**
(`.ok()`, `unwrap_or`): the query then returns a value computed from a refused read, and only the frame's mark stops it being published ("A frame that was stopped is dropped, not completed"). The callee marks its caller's frame through the handle; the caller's guard is held by the running query, so the mark cannot change the guard's *type*.
So the signal stays at runtime, and what is typed is the exchange at the end: `Standing::{Running, Refused}` in the frame (an enum, so the third state can be added, and `take` becomes `refused() -> Option<Refusal>`), where `Refusal` is a token that `ActiveQueryGuard::abandon` takes and that `complete` does not accept: **a refused frame cannot be completed** is then a
compile error and not a branch at four sites. `why` (the reason) is written at :619 from the `Failed` that the read carries; it stays the handle's history.

## 3. Steps

1. `MemoRef` valued/valueless, `TracingDebug`, `previous_iteration`'s parameter (mechanical; the fetch hot path: instruction-neutral by design, measured at the wave end).
2. `Previous`, `Searched`, `Need`, `Prior` (the search is cold: `#[cold] #[inline(never)]`).
3. `KeptView.form` after `shift.md` K; `KeptView.reclaimable` after R2; `has_saved` goes with step 2.
4. The outcome's variants (after reading `execute`'s production of them).
5. `Standing` and `Refusal` at the frame's completion.

## 4. Open questions

* **Q1. Can the valued/valueless form be read once for both `MemoRef` and the search's `KeptView`?** They are two views of the same fact (a value in memory) over two structures (a memo; a kept result). If `shift.md` K's form is a `Residence`-like enum the two share a type.
* **Q2. What is the second stop the first ledger note called "retry"?** I wrote "a stop that says retry" in the first classification, from the name; I found nothing in `failed.rs` or the stop functions that retries. Until it is found, there is one stop with a reason (`Failed`) and one signal (`Stopped`).
* **Q3. `Outer` in `CycleHead`.** Whether `outer: Option<Outer>` can be `None` for a reason that is not "outermost" (read `execute`'s production of it) decides between two variants and a named third.
