# Building claims that move by age, then iterations that own their values

The design and its models are in `memo-custody.md` ("Stealing", "A cycle rule that does not depend on the asker"). This is what
each step replaces, so that the deletions are known before anything is written. Surveyed 2026-12-29 at `6eeb193b`.

Each step ends with the tests passing and a commit.

## Step A: claims move from a waiting task to an elder one

A task waits or takes, and no circle of waiting can form. Nothing has to be found out about who waits on whom.

| Goes | Where | Instead |
|---|---|---|
| The dependency graph of threads, and its search for a circle | `runtime/dependency_graph.rs` (all) | ages: an elder takes from a waiting task, a younger waits |
| Blocking on a transferred claim, unblocking, transferring | `runtime.rs` | one place a task parks, and one record of what it holds |
| Transfer of a claim to a cycle head: `TRANSFER_TARGET`, `CLAIMED_TWICE`, `mark_as_transfer_target`, `try_claim_transferred`, `peek_claim_transferred`, `transfer`, `give_up_transfer`, `ReleaseMode`, `Reentrancy` | `function/sync.rs`, and through `ingredient.rs` and `ingredient_at.rs` | the task keeps the claims of a cycle's members until its head is done |
| `ClaimResult::Cycle` across threads | `function/sync.rs`, `function/claim.rs` | a key is in a cycle only if it is on this task's own path |

**Built 2026-12-29.** `function/custody.rs` is the claims and the waiting, and knows nothing of queries; `function/sync.rs` ties
it to a storage. What the engine asked of it that the table above did not say:

- A task is a thread, and a thread's number is its age. A clone of a handle on the same thread must see the claim as its own.
- A claim kept for a cycle's head is told from one on the path, or every re-read of a member would be a cycle.
- A handle lists its claims by key, and looks a key's word up only for a claim that is not the one at hand.
- A panic reaches the threads that wait for the claims it gives up.

Four mistakes that tests found, each with what guards it now:

- A waiter must see that a release would still wake it: the same owner *and* the word still marked. The word can be given up and
  claimed again by the same task before it looks. Under shuttle
  (`RUSTFLAGS="--cfg shuttle" cargo nextest run --lib custody --target-dir target/shuttle`) three of four scenarios deadlock
  without it.
- `bool::then_some` makes its value whether or not it is used, and the value here gave up every claim when dropped.
- A run that lost its claim must not abandon what is in the slot: it is the work of the task that took the claim.
- The record that claims were lost stands until the read that acts on it: the frames that unwind to it give up what they hold.

What a miss pays was cut by moving checks into types. Publishing takes an `Unlost`, which has no size: a run that handed in a
value with no read refused has lost nothing, and only a wait with no run to speak for it, after verifying a memo, has to look.
Leftover claims are released where a loss is acted on, not guarded against on every miss. What is left over the lock's cost is
the handle's list behind a `RefCell`: exclusive access to it needs reads that take `&mut Query`.

Three more, which came of checking before the first sleep, and were facts left unsaid:

- That a release will wake a waiter is now the type of what it sleeps with (`sleeping::Marked`): the lock guard itself, made only
  where the word is seen marked and its holder's. Nothing else reaches the condition variable.
- A wait asks whether claims were taken in it, not whether a loss is on record from before.
- A panicking release tells those who wait and frees the words under one lock (`Freeing`), so none is found free untold.

The last two are still run-time facts, each with a test that fails without it. `prototypes/iterate/guarantees.rs` (not
committed) says step B's in types: a run that ends early saves nothing, a walk starts over only on something new, only settled
values can be saved.

**Step B, first part.** A value that is not final is its attempt's alone: a read from outside every query takes a number, a memo of
a cycle is stamped with it where it is published, and only that attempt goes on from it, or a later one once the attempt has
come to an end (a head it names is final and bears its number). So the poison of a panic and the abandonment of a stopped run are
gone, and a later read computes afresh instead of being thrown at. Unsettled values are still in the slots. What kept them there was that a read
gave a value borrowed for as long as the database was, so anything a query read could be held for the revision.

**Reads are lent by their reader**, built. A session or a query lends what it reads for as long as it is itself borrowed. An
unsettled value can now be the round's that made it: the compiler says no borrow of it is left when the round is over, and what
converges is moved into its slot with the publishing that there is, from an owned value. `prototypes/iterate/lend.rs` (not
committed) is the model, with `unsafe` forbidden. Next: the round holds what it computes, a slot takes only what converged, and
the provisional flag, the lazy promotion and the attempts go. Not designed: the tracked structs, the specified values and the
accumulated values that an unfinished round makes, which are in storage too.

**The rule that does not depend on the asker**, built. A cycle that closes on a query that cannot recover, with one on the path
that can, is a lesson: enter that one first. The read from outside every query begins a new attempt that keeps the lesson, which
it can only do with the proof that one was learnt, so it ends. An attempt being its own, nothing has to be undone first. A hit and
a recovering query pay nothing; a miss of another pays a flag.

**A cycle is published as a whole**, built. When the outermost head converges, every member whose claim its task holds is made
final, not only those that something reads again: so they are saved, can be evicted, and are verified in the next revision where
they were run again. The order is in types: `Converged` is made by the head's completion, `Published` by putting that head in its
slot, and it borrows the head's claim, which the members' go with. Which way a run is published is in the query's type
(`Ending`). A value specified within a cycle is claimed for no longer than it takes to write, so it is still made final by
whoever reads it.

The integration tests do not run under shuttle on this branch: each schedule makes a storage, and a process has one
(`83e15bda`).

`cycle_transfer_owner_panic` tested the handing of a claim to a head, which is gone. It now sets up what it was for directly: one
thread computes the cycle and the other waits for a member of it. Which query heads a cycle can now depend on which thread is
elder, and only a head compares its result with the old one.

Stays: every claimer (`fetch`, `maybe_changed_after`, `specify`, restore in `keep.rs`, the variant search, `outputs.rs`), the
claim word per key, and publishing as what gives a claim up.

New:

- **An age for each task, fixed for the revision.** A count taken when a handle first claims in a revision.
- **A record of what a task holds, in the order taken,** which an elder may read and cut while the task is parked.
- **A claim can be lost.** A task that wakes to find one taken passes `Stopped` up to the read that took that claim, which asks the
  new owner. The frames between are dropped, and publish nothing even if a body swallows the `Stopped`: they are marked as any
  stopped frame is. A loss is not a reason a session ever sees.
- **A task about to park first gives** what an elder is already waiting for.

## Step B: an iteration owns what it has not settled

After step A one task holds a whole cycle, so a provisional value is only ever read by the task that made it. It need not be in
a slot at all.

| Goes | Where |
|---|---|
| Provisional memos, `verified_final`, `Poisoned` and `Abandoned`, `ProvisionalStatus` | `cycle.rs`, `function/memo.rs`, `zalsa_local.rs`, `function.rs` |
| Poisoning on unwind and abandonment on a stop | `function/execute.rs` (`PoisonProvisionalIfPanicking`) |
| `validate_may_be_provisional`, `validate_provisional`, `validate_same_iteration` | `function/maybe_changed_after.rs` |
| `outer_cycle`, `collect_all_cycle_heads`, participant and head completion | `function/execute.rs` |
| Cycle heads and iteration stamps on a memo | `cycle.rs`, `zalsa_local.rs`, the saved format |
| Local cancellation held off during iteration | `function/execute.rs`: a stopped iteration is dropped whole |

With it comes the rule that every cycle needs a query that can recover, entered first.

## Not settled

- What a task that loses claims repeats, which no model measures.
- Whether a persisted memo needs any of the cycle heads it carries today.
- The models have no hand-over in flight together with an iteration, and no task that leaves in the middle of one.
