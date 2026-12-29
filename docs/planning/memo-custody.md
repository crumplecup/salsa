# Memo custody

A design, not built. 2026-12-29, at `cecef4e5` on `typed-memo-cells`. It replaces the idea in `tokens.md` of a memo slot that
threads share and rewrite.

## Why

1. Allocation is the largest cluster of `unsafe` left.
2. A lookup that must take a lock or check an `Option` is not total.
3. Threads are there to make asynchronous work possible, and what crosses between them must keep its chain of custody.

## Rules

- Memory is writable by one owner or readable by many. It goes from the first to the second once, by giving up the right to write,
  and does not go back within a revision. A type cannot promise anything about a value that someone else may change.
- A task stays on its thread. Something moves only at a gate that the code passes through. What a task holds is `!Send`, so a future
  that holds it can run on its thread's executor and cannot be given to one that steals work.

## Who holds what

| What | Holder | During a revision |
|---|---|---|
| Memos of earlier revisions, and the index of them by key | storage | read by all, written by none |
| A memo made in this revision | the handle that made it | written while unshared, then immutable |
| "This memo is current" | the handle that showed it | a token in that handle, not a mark on the memo |
| The right to compute or deep-verify a key | the handle that claimed it | the claim is taken once, and moves only to an elder task |
| An answer to a request | nobody, in flight | |

## A read

1. The handle's own table: a memo it made or verified in this revision.
2. The index. The durability check is a pure function of the memo and the revision, so each handle makes it for itself and writes
   nothing.
3. A deep verification or a run needs the claim of the key.
4. If another handle has the claim, ask it.

## The claim

One word per key, empty at the start of a revision. A task exchanges empty for its own name: winning gives it the `Claim`, losing
tells it whom to ask. The claim is not `Clone`, and publishing a value gives it up. This is the one place two threads meet over a
key. Today it is a word behind a shard mutex that is released when the memo is published.

## Stealing

We say when work moves, so there is no deadlock to detect. Each task has an age, fixed for the revision.

- What moves is the right to compute a key, with the rights taken above it. Never a running future or a provisional value.
- It moves only from a task that is waiting, and only to a task elder than it.
- The loser's computations that owned those claims are dropped to get them. It asks the new owner for what it lost.

So an elder never waits on a task that is waiting, and no circle of waiting can form, whether or not the queries have a cycle; a
cycle's members end up with one task, which finds them as a single task does. The word moves only towards elder tasks.

`prototypes/steal/tokens.rs` (not committed): the right is a `Claim`, a computation owns its claim, and the only thing that can give
is a `Yielding`, made once from a task seen to be waiting and an asker compared as elder. Forging a claim or a `Yielding`, giving
twice, stepping a blocked task or the same one twice, and touching the world while a yield is pending do not compile. Ages and
keys are enums and not numbers, and the module that holds the tokens is under clippy lints that refuse indexing, `unwrap`,
`expect`, `panic!` and `unreachable!`, so a place that could panic is a build error. A claim is made
only by the table of slots, one for each key when the table is made, and carries a brand of that table, so neither a second claim
nor one from another table compiles. A world cannot be copied: the checker rebuilds one by replaying the order of its steps. A
claim can still be dropped, which Rust cannot forbid; the checker looks for that. A checker ran every interleaving of two and of three tasks
over every graph on three keys (146,448 and 1,555,002 states) using only those operations: nothing was stuck, nothing went round, no
claim was lost, doubled or left over. Without the rule the same model deadlocks. That model hands over at once.

`prototypes/steal/messages.rs` puts the hand-over in flight: a request and its answer are tokens, delivered in any order and as late
as may be. An answer holds the request it answers, so a request is answered once and to the one that asked. An owner keeps a
request until it can answer: it gives only while waiting, only to an elder, and only a claim that has reached it; otherwise it says
to look again once the key is no longer its own. A loser asks the new owner for what it lost. A claim that reaches a task that no
longer wants it goes back when that task ends. Two tasks (274,788 states) and three (15,240,162) over every graph on three keys:
nothing stuck, nothing round, no claim lost or left over. The checker was checked by breaking the protocol: a loser that does not
ask, a waiting task that does not give and an owner that does not answer after letting go each leave some world stuck, and
answering before the claim has arrived goes round for ever. How much work a loser does again is not modelled.

### A task that goes away

`prototypes/steal/departs.rs`. Cancelled or panicking, a task is only dropped. Dropping a `Claim` frees its slot, and dropping a
`Request` tells the asker to look again; the task's inbox goes with it, so what was on the way to it is dropped the same way. There
is no cleanup to write or forget, and a claim can no longer be lost. A hand-over keeps the request it answers until it arrives, and
a task wakes on the claim it waits for however that reaches it: the checker found both, as a loop and a deadlock. With one task
leaving at any point: two tasks over every graph on three keys (846,492 states), and three over a sample of 378 of the 13,824
worlds (16,405,597 states), nothing stuck, round or lost. Disabling either drop is caught. The order of fields that frees a task's
claims before it answers is not tested, as the model drops a task in one step.

## Failures

Decided 2026-12-29: what a read cannot give is returned, not thrown, and it is not a value of any query.

- **A read gives its value or `Stopped`.** `Stopped` has no size. A tracked function returns `Result<T, salsa::Stopped>` and its
  memo holds `T`. A query's own failure is part of `T`, as in `Result<Result<T, E>, Stopped>`, and is published as any value is.
- **Why a read was stopped** (a cycle with no recovery, a cancellation) is kept by the handle where it arises, on the cold path,
  and asked of the session with the `Stopped` it gave (`Session::why`).
- **Nothing computed without a value is published.** The read marks the frame that read, so a body that swallows the error
  publishes nothing either. Whoever asks again is computed for.
- **A panic** is a bug. salsa does not catch it or turn it into data.

Two earlier forms were taken out. A panic was caught and published as the query's error: it ran on unwinding and told failures
apart by the payload's message. Then every value was a `Result` whose error was made of the failure: a second tag on every hit,
and an error that had to be lent because no memo could hold it.

`prototypes/steal/outcomes.rs` checks an older form, in which a failure was published and cycle members shared its fate.

### Built

On `fetch-returns-result`. A cycle met by a run or by the verification of a memo (which takes it as changed, and lets the run meet
it) stops the read. So does a cancellation: `with_session` still gives the job back as cancelled, and a query that polls has
`check_cancelled()`. A fixpoint iteration that is stopped leaves a memo that says it was abandoned: whoever finds it starts over.

Still unwinding: salsa's own spill and restore errors, and the propagation of a panic to the threads that wait.

Instructions per hit on the eviction benchmark (callgrind, accessors inlined): 97 before fetches returned anything but the value,
101 with the lent error, 94 with `Stopped`.

### Open

- **A cycle whose head is stopped while another task takes part.** The abandonment does not give the participants' provisional
  memos the protection the poison of a panic gives them. `cycle_nested_deep_panic` failed once in a full run. The design that
  removes the case is provisional values that only the iteration holds (`prototypes/iterate/`).
- **A mixed cycle depends on who is asked first**, upstream and here. See the rule below, which is modelled and not built.

## A cycle rule that does not depend on the asker

Modelled 2026-12-29, not built. Today the query a cycle closes on must be able to recover. Instead: **every cycle must have a
query that can recover in it**. An iteration holds the provisional values itself and publishes them all at once. When a cycle
closes on a query that cannot start, and the path back holds one that can, the iteration starts over and enters that one first.
A path with none stops the read.

It needs no check of the whole cycle: a depth-first walk meets every cycle at an edge back to a key on the path, so a walk that
ends with every such edge on a key that can start has one in every cycle. Entering the head first changes the walk; seeding its
value alone does not, and the model finds that it never ends.

`prototypes/iterate/rules.rs` (not committed): one task, keys that read others and may stop after the first, every order of
asking. The outcome is compared with the graph's own (the least fixed point, stopped where a key reaches a cycle with no key
that can recover).

| Graphs | Depend on the order, today's rule | The new rule |
|---|---|---|
| all 262,144 on three keys | 33,424 | 0 |
| 2,000,000 drawn on four | 296,117 | 0 |
| 300,000 drawn on five | 36,643 | 0 |

`prototypes/iterate/two.rs` (not committed) runs the rule in two tasks under the stealing rule: claims move from a waiting task
to an elder one with those taken after, and the loser drops what it had computed. Every interleaving, every graph on three keys,
every pair of keys asked: 129,644,989 states and 1,071,504 hand-overs, with nothing stuck, nothing going round and no wrong
outcome or published value. Never handing over leaves states stuck, and publishing a value before it is settled gives wrong
outcomes, so the check sees both.

Not modelled: more than two tasks, a task that leaves in the middle of an iteration, a hand-over in flight, and what starting
over costs. Behaviour that would change: cycles that fail today
only because of who asked, as `two_mixed_panic` does, would converge.

## Recording a read

Not built in salsa. Today a read is recorded by finding the running query again: the stack of frames is borrowed through a
`RefCell`, its last frame taken if there is one, and the edge pushed into a list. `Query` is already the proof that a query runs.

- A query's frame is a local of the call that runs it, and `Query` holds it by `&mut`. There is no stack of frames to keep: who
  asked for a query is a chain of borrowed links, which the cycle check walks.
- `Query` alone records. Reading takes `&mut Query`, so a query has one read in flight and its reads have an order. A value read
  is lent by the database, not by the query, so it is held while the query reads on.
- A session takes `&mut` of the handle, and a query has the handle shared, so no session can be opened inside a query. That is a
  proof where today there is a look at the stack.
- The list of reads grows by linked chunks: it takes memory and has nothing that unwinds.

`prototypes/record/main.rs` (not committed): two reads in flight, a read as the argument of a read, and a session inside a query
do not compile, and the read of a hit has no panic call. Not closed, as today: a body that clones the handle reads through the
clone unrecorded. Still to move into the frame: the tracked structs a query makes, what it accumulates and specifies, and a read
said to be untracked.

## Asking

The asker sends the key and a way to answer to the owner's inbox. The owner answers at a gate: when it finishes a query, when it
misses, and while it waits for an answer itself (or two handles asking each other would deadlock).

What is sent is a read of a memo that will not change. The owner writes the memo while it alone holds it, then shares it
(`Arc::new`, then a clone for each asker). The count is touched when a memo is handed over and not on a hit. The owner's table holds
it for as long as the handle lives, and must accept new memos while earlier ones are lent out, so it is an append-only container of one
thread: the `unsafe` is in the dependency, and there is no atomic on the read.

## The revision boundary

`cancel_others` already waits until every other handle is dropped, and a dropped handle already gives its lanes back. It would give its
table and tokens back the same way. The storage then has `&mut`: it stamps memos, builds the index for the next revision and empties
the claims, all as plain writes.

## Async

Decided 2026-12-29: tracked functions are async. An asker awaits its answer. Where a caller cannot await, such as jung inside
`rustc_type_ir`'s synchronous `Interner`, it blocks on the future, which is one more gate: it answers its inbox while it waits.

A query that reaches itself through other queries needs one indirection in the future. A std-only sketch of the shape (two queries, a
closed `match` for dispatch, generic over the database trait) compiles with `Box::pin` on the miss path and nothing else: no `dyn`, no
`unsafe`, no box on a hit, and user functions write no box of their own. So a miss costs one allocation more than it does today, which
breaks the cost rule unless the miss saves as much. A verification walk written as a loop with its own stack would need no box;
running a user function still would.

Measured in a std-only sketch (`prototypes/asynccost/`, not committed; rustc 1.99, one codegen unit, callgrind, unwinding on), whose
hit finds a memo, compares its revision and records the read. Instructions a fetch:

| | plain call | `await` on a miss only | plain function returning ready or a boxed future | `async fn` |
|---|---|---|---|---|
| hit that can panic, in a loop | 28 | 30 | 33 | 65 |
| hit with no panic path, in a loop | 24 | 24 | 25 | 25 |
| hit with no panic path, in a body that fetches 16 values | 29 | 29 | 32 | 35 |
| miss with no panic path | 248 | | | 322 |

The cost of a hit as a future is mostly the paths that unwind: what is live across an `await` has to be kept in the future for them.
The sketch's hit had three (an index, a `RefCell` borrow and a `push`); removed by types, the plain call drops from 28 to 24 and the
futures come to within an instruction of it in a loop. salsa's hit records a read through a `RefCell` into a set that can grow, so it
has such paths today, and the sketch's replacement (a ring of fixed size) is not one salsa can use. A query body that can itself panic
was not measured. A miss still costs about 74 instructions more, of which the box is an allocation.

## Cost rule

Set 2026-12-29. Cost may be spent at a boundary when it buys a proof that the inside uses. The boundary is where something is
admitted from outside, a miss, the `&mut` point between revisions, and restore. The inside is a hit and the dependency walk: no check,
no panic path, no lock, and neutral or better in instructions. Where a miss belongs is this note's reading, not a measurement.

A std-only sketch of the handoff (`prototypes/boundary/`, not committed): numbers are checked once at the door, and nodes are laid
out with edges that name earlier slots only, in an array whose capacity is a type. The walk inside has no panic call in its assembly,
and for 4096 nodes runs 1,071,192 instructions against 1,299,099 for the same graph with checked indexes and edges in their own
vectors (the two differ in layout and in checks, and the sketch does not separate them). An answer without the walk's proof, a key of
another storage, and admitting while inside are compile errors.

### Replacement: rank

`prototypes/boundary/replace.rs`. Edges that name earlier slots do not survive a memo being computed again, which can read something
admitted after it. A memo carries a rank instead, one more than the highest rank it read, set when it is computed. The walk steps only
to a strictly lower rank, so it ends however memos were replaced, with no cycle detection inside. An edge that does not go down goes to
the door, which may pay: it keeps what it is inside of, so it finds a cycle, and it works out the ranks, which are written at the next
`&mut`. In the sketch, a memo that came to read something deeper sends its reader to the door once and inside afterwards, and a stored
cycle is caught at the door. The walk has no panic call. The comparison costs about 4.4 instructions an edge (1,355,881 against
1,213,408 for 4096 nodes); salsa's deep verification today takes a claim for each memo it walks, which the sketch does not compare.

Rank is used rather than the order of verification because the durability shortcut marks a memo verified without walking what it read.
Not done: growth past the capacity.

### Fixpoint cycles: published as one memo

`prototypes/boundary/cycle.rs`, with the walk of `replace.rs` unchanged. What a running fixpoint holds is in an `Iterating`, which
is `!Send` and which the storage does not take. Only a round that changes nothing turns it into a `Settled`, which the storage does.
So no provisional value is ever in storage, and the inside has no provisional flag to check.

Publishing makes one memo for the cycle, holding the reads from outside it, and makes each member read that memo and nothing else.
There is no edge between members, so the walk never meets the cycle, and the outside reads are walked once however many members
there are. salsa already does this for the head of a cycle, whose reads it rewrites to name only what is outside. In the sketch,
a changed input puts every member and their reader out of date; the same result backdates them and the reader stands; a member
that has left a cycle does not pass for current. An unfinished fixpoint cannot be published.

Not done: finding the members (the sketch is told them) and a user's recovery function. A cycle whose members two tasks have
claimed is settled by stealing, above: only claims move, so no unfinished fixpoint has to cross threads.

## Not settled

1. **A handle that drops during a revision** still owns claims and memos that others may ask for. Something that stays must take them
   over, and that hand-over is not designed.
2. **Failures still to do.** A query with cycle recovery is not caught. A failed memo is not yet dropped between revisions: it counts as having read something untracked, so it is run again.
3. **A long query body has no gate**, so whoever asks its thread waits until it ends.
4. **Cost.** A hit looks in the handle's table before the index. Not measured.
5. **Other shared writes.** Memos are not the only ones: the interned slot's last-interned revision, the tracked struct's read-lock
   stamp, the SIEVE bits, and the outputs that a verification marks are all written during a revision. Each needs its own answer.

## What is there today

- Of the custody states in `wishing_tree.rs`, only `Held` is compiled outside tests. `post`, `InFlight`, `land`, `publish`,
  `Shared`, `reclaim` and `Quiescent` are test-only, and nothing in salsa moves anything between threads through them.
- A blocked thread waits on a condvar under the runtime's dependency graph.
