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
| The right to compute or deep-verify a key | the handle that claimed it | the claim is taken once and not released |
| An answer to a request | nobody, in flight | |

## A read

1. The handle's own table: a memo it made or verified in this revision.
2. The index. The durability check is a pure function of the memo and the revision, so each handle makes it for itself and writes
   nothing.
3. A deep verification or a run needs the claim of the key.
4. If another handle has the claim, ask it.

## The claim

One word per key, empty at the start of a revision. A handle exchanges empty for its own name: winning gives it the token that says
the key is its own, losing tells it whom to ask. The word is never written again until the storage has `&mut`. This is the one place
two threads meet over a key. Today it is a word behind a shard mutex that is released when the memo is published.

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

## Not settled

1. **A query cannot await.** Tracked functions are synchronous. An asker inside one can only block its thread, as it does today.
   Awaiting needs async tracked functions, which changes the API that jung and Cordial use.
2. **A handle that drops during a revision** still owns claims and memos that others may ask for. Something that stays must take them
   over, and that hand-over is not designed.
3. **Cycles.** A chain of requests has to replace the dependency graph, and provisional memos have to cross threads.
4. **A long query body has no gate**, so whoever asks its thread waits until it ends.
5. **Cost.** A hit looks in the handle's table before the index. Not measured.
6. **Other shared writes.** Memos are not the only ones: the interned slot's last-interned revision, the tracked struct's read-lock
   stamp, the SIEVE bits, and the outputs that a verification marks are all written during a revision. Each needs its own answer.

## What is there today

- Of the custody states in `wishing_tree.rs`, only `Held` is compiled outside tests. `post`, `InFlight`, `land`, `publish`,
  `Shared`, `reclaim` and `Quiescent` are test-only, and nothing in salsa moves anything between threads through them.
- A blocked thread waits on a condvar under the runtime's dependency graph.
