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

**Built so far:** `function/custody.rs`, the claims and the waiting, compiled for tests only. Nothing claims with it yet. A task
keeps its list of claims itself and moves it to the shared state only while it waits, so a running task has nothing that could be
taken. A free word is claimed without a lock. Threads found what the models could not, as they take a claim in one step: a waiter
that wakes must see that a release would still wake it (the same owner *and* the word still marked), since the word can be given
up and claimed again by the same task before it looks. Under shuttle
(`RUSTFLAGS="--cfg shuttle" cargo nextest run --lib custody --target-dir target/shuttle`) four scenarios at 40,000 schedules
each pass, and with that fix taken out three of them deadlock.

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
