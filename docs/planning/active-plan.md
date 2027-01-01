# The active plan

Written 2026-12-29 at `8ecce5d3`, branch `fetch-returns-result` (all local, nothing pushed); step 4 added 2026-12-31 at `f213c3a9`.
**Plan from here.** The other documents in
this directory are history and design notes: `bachata.md` (how the layers were built), `tokens.md` (the census of `unsafe` and panics),
`memo-custody.md` (claims, stealing, cycle rule), `cycle-build.md` (what the cycle steps replaced), `jung-migration.md`.

## The strategy

Type safety by type state, tokens and sidecars. A guarantee is a value, usually zero-sized, that only whoever is entitled can make, and
the operation that needs the guarantee takes it. Misuse is a compile error.

- No new `unsafe`, no locks. No flag, check or refusal standing in for a type.
- Inside the safe boundary (a hit, a walk of dependencies) instructions are neutral or better. At the boundary (admission, a miss, what
  takes `&mut`, restore) they may be spent, to buy guarantees and not runtime checks.
- **Exchange, never discard.** A proof that goes in comes out: either passed along as it is, or aggregated with others into a richer
  proof or set of proofs, which the caller is handed. A function that consumes a proof and returns a bare value or a `bool` is a
  defect (see "Proofs are handed on").
- A breaking change is welcome when it gives the caller a proof to build on.

Before each design, three answers are shown to the user and heard on:

1. What must never happen?
2. What value could only someone entitled to do the thing be holding?
3. Who creates that value, and can anyone else get one from something everybody holds, such as `&db`?

Writing "check", "refuse", "flag", "assert" or "this shouldn't happen", or a workaround that callers have to live with, means a token
is missing. This applies to obstacles met on the way, which is where it has been skipped.

## Done in this line of work

| Commit | What |
|---|---|
| `24b3287c` and before | Claims by age (no dependency graph); a failed read is a `Stopped` token, not a panic; `Unlost` publishes |
| `049e56b6` | An unsettled value is its attempt's alone; poison and abandonment are gone |
| `9bbccd74` | A cycle recovers if any query in it can, whichever is asked first |
| `ba731a5e` | A converged cycle makes every member final (`Converged`, `Published`, `Ending`) |
| `b00359ab` | A read is lent by its reader (session or query), not by the database |
| `1fa6e2bc` | Cycle callbacks are given the `Query`, not the database |
| `9dea95ea` | `Outside`, born with the storage, opens sessions |
| `be4dc84b`, `791f32e9`, `8ecce5d3` | First batches of callers moved to `Outside::session` |
| `7ddd9539`, `1c0dfc64` | K4: what a thread keeps (reasons, lessons, cancellation, pages, the stack, the claims, the unrecorded scope) is plain state written through the exclusive right |
| `f2d0b9be` | A running query's frame is owned by its guard; the frames below are lent as a shared chain (`Link`); no stack, no depth, no push and pop |
| `a7599d37`, `daace36e` | A backtrace reads heads from the frame; an unsettled memo of an earlier lap has its own type (`Held::{Reusable, Earlier}`) |
| `75e0e804`, `f213c3a9` | A head is exchanged for its memo once (`Anchored`); a head with no memo, and a participant with no outer head, are `Reason::Defect`; `merge_stamp` is a join |

Eviction benchmark at `b00359ab` (callgrind, `no_eviction`): `fast_path` 94319, `fill_and_evict` 466747. Full suite last run there:
982 passed, plus doctests. Since then only the tests of each change have run.

## Step 1: a session cannot be opened inside a query

| | |
|---|---|
| Must never happen | A query body opens a session, or otherwise reads through something that does not carry its round (step 2) |
| Token | `salsa::Outside<Db>`, zero-sized. `outside.session(&db, ..)` takes it `&mut` and the database shared, so a `Detached` key stands for the database it names |
| Mint | `Storage::open` (and `open_with`, `open_with_spill`, `DatabaseImpl::open`); more only by `outside.another()` |
| The caller gets | The token itself, to keep in its own types and pass to what must run outside a query |

**The guarantee does not hold yet.** The old doors are all still there.

Left, counted at `54492910` (2026-12-30): **428 calls in 108 files** (tests 70, benches 29, examples 4, `src` unit tests 5), down from
889 in 257. What is in them:

- **Tests that the rewrite tries and fails (about 14):** the two accumulator files (about 220 errors between them), `context_retention`,
  `flatten`, `spill_*`, `container`, `accumulators`, `rows`, `interned-atomic`. Fixtures (`Fixture::new()`), helpers that return a
  database and not the token, a database made inline. By hand, with the compiler.
- **Tests with two or three databases (about 14), a database with its own `Default` (4), and files that are half moved (13):** `cycle`,
  `cycle_tracked`, `interned-structs`, `tracked_method`, `parallel/main.rs` among them. The tool reads one database per file.
- **Benches (29):** the divan benches make the database in the `with_inputs` closure and use it in the bench closure, so the token
  goes in the state tuple and is destructured in the other closure. Not started.
- **Examples (4) and `src` unit tests (5):** not started.

What the tool does (`prototypes/migrate/outside/`: `rewrite.sh`, `gate.sh`, `callbacks.py`, `hoist.py`, `todb.sh`): see the header of each.

**Decided on the way (2026-12-30): a callback that the engine calls is given a session, not a database** (`54492910`). The ownership
resolver and the describer of keys opened a session on the database they were given, from where the engine is, which for the resolver is
the frame of a query: the thing the token forbids. They are given a session that the engine makes for the call, as the cycle callbacks
are given the query.

**Found, not done: the other operations that must not run inside a query are the same guarantee.** `Storage::cancel_others` has
`debug_assert!(stack.is_empty(), "attempted to cancel within query computation, this is a deadlock")`, which is a check where an `Outside`
is the proof. Everything that takes `&mut Db` and cancels or writes (setters, persistence, eviction, `synthetic_write`) is open to a
clone of the database inside a query, since a clone is a handle that a body can make. They should take `&mut Outside<Db>` too. It is
a larger change than step 1 (601 setter calls), so it follows it.

Then, in order (**done 2026-12-30** except 5):

1. `Movement::player` takes `&mut Outside` (`84181ea7`). Each player thread brings the token of its own (`outside.another()`).
   `with_movement` itself takes none: its conductor opens no session, and what runs in the movement is the players.
2. `with_session`, `with_query` and `NoQueryRunning` are deleted (`d849c938`); the db-form tracked functions that used `with_query`
   (`fn f(db: &impl Needs)`) were written in the query form.
3. Every way to a storage that gives no token is deleted (`9258bd3d`): `Default` and `new` of `Storage` and `StorageHandle`, `with_spill`,
   `builder` and `StorageBuilder`, `DatabaseImpl::new` and `Default`, and the test helpers that made a database with the token thrown away.
   `StorageHandle::into_storage` makes a storage the way `clone` does, with no token, and stays: a clone is another handle of a storage.
4. A compile-fail case: a query body can neither make an `Outside` nor default one (`6d4fcdcb`).
5. Book, doc comments and examples. Doc comments and examples are done. **The book is not**: it describes the pre-session API throughout
   (`MyInput::new(&db, ..)`, `tracked_fn(&db, input)`, `MyDatabase::default()`), so a line here and there is not the fix; it needs its own
   rewrite once the API settles.

**Decided with it (2026-12-29): `Detached::to_db` goes.** It checks nothing and drops which database a key is of. Callers keep the
`Detached`, which borrows nothing, and `attach` it, which looks up only whether the struct is still there.

- Done: setters are associated functions, `MyInput::set_field(key, &mut db)`, and take a `Detached`; singletons' `try_get` returns one.
- Done: every caller is off `to_db` (318 calls in 200 files at `05b88693`), and `adopt` is `attach` where the key is detached.
  `attach_slot` was missing and is added. A query generic over its database that attaches a stored key needs
  `salsa::Identity<Is = Db>` in its bound. A salsa struct whose field holds a key names one database, so `tests/cycle.rs` keeps the
  graph of `LoggerDatabase` and the six tests that read executions and validations moved to `tests/cycle_execute_validate.rs`,
  which builds its own graph on `ExecuteValidateLoggerDatabase`.
- Was blocked, now built (`Detached`'s fourth parameter): a supertype key knows its variant by a zero-sized `Is<V>`. `widen`,
  `narrow`, `any`, and `attach_case`, which opens the variant's slot and searches nothing. The derive says `VariantOf` and
  `Detachable`. A key is one id in every state (a model in `prototypes/iterate/exchange.rs`). What the tests built from plain structs,
  `Thing::Cell(plain)`, they now get from `cell.widen::<Thing>()`.
- Done: `to_db` and `SetterKey for S` are deleted. The setter's proof holds: only a `Detached` names the input to set.
- Done (the writers guarantee): every writer takes `&mut Outside<Db>`, so a query body, or anything it holds (a clone of the database),
  can write nothing, evict nothing, cancel nothing, save nothing and restore nothing. `ZalsaDatabase::zalsa_mut`, `zalsa_mut_for_inspection`
  and `zalsa_commit_restore` take the token, so the `debug_assert!(stack.is_empty())` in `cancel_others` is gone: the funnel is typed.
  Methods: `db.synthetic_write(&mut outside, d)`, token after the receiver. Associated functions and free functions: token first,
  `MyInput::set_field(&mut outside, key, &mut db)`, `salsa::save(&mut outside, &mut db, ..)`. `RestoreTransaction` holds the token for
  its life. The setter's return type names its captures (`use<'db, Db, Key>`) so the token's borrow ends with the call.
  Compile-fail: `a_query_body_cannot_write`. Open: `describe_keys` takes the token (`_outside`) but only registers through `&self`.

How a batch is made (tools in `prototypes/migrate/outside/`, untracked):

1. `python3 -I to_outside.py <files>`: for a file with one database, its own or a shared one from `tests/common` or
   `tests/parallel/setup.rs`. It adds `open()`, rewrites construction and sessions, and threads the token through helpers, macros and
   functions that make a database.
2. `cargo check --all-features --tests --keep-going --message-format=json | python3 -I addmut.py`: adds `mut` where the compiler asks.
3. `zsh batch.sh`: puts back the files that do not compile, applies the compiler's warning fixes, runs that batch's tests, lints.
4. Commit the batch. Read the lint output before committing: the script does not stop on it.

What the tool does not do, to be done by hand: two borrows of the token in one call (`f(&mut outside, made(&mut outside))`); helpers
generic over `impl Needs`; threads; files with two databases or a hand-written `Default`.

## Step 2: an unfinished value is its round's

| | |
|---|---|
| Must never happen | A value of a cycle that has not converged is read by anything but that iteration, or outlives it |
| Token | The round itself, owned by the frame that iterates, and lent to what runs under it. Reads borrow from the reader (`b00359ab`) |
| Mint | The run of a query that can recover |
| The caller gets | Proposed, not decided: `cycle_fn` and `cycle_initial` are given the last value as a `Provisional<'round, V>` and not a `&V`, so it says it is unsettled |

Models, both `#![forbid(unsafe_code)]`: `prototypes/iterate/lend.rs` (rounds) and `outside.rs` (step 1).

**Built, not committed** (saved in `prototypes/migrate/round-store/`: `git apply plumbing.patch`, copy `round.rs` to `src/`): a
write-once chain, and a typed cell for every query generated by the database macro, nothing erased. Nothing uses it, so it warns.

The design:

1. Every publication passes through `Claim`'s `insert` (`function/claim.rs`). An unfinished memo goes into the current round; a finished
   one into the slot.
2. A lookup takes the slot's memo if it is final and of this revision, else the newest of the key in the round and its parents, else
   the slot's.
3. When the outermost head converges, the members that pass today's check move into their slots. Anything else is dropped with the round.
4. Each recovering query's run owns a round whose parent is the one it runs under. A nested completion drains into the parent; a
   cycle that converges on its own drains into slots. (This replaces "one round for the outermost query", which would have left a
   nested cycle unable to move its values: the outer round is borrowed while it runs.)

The round has to reach every read: a field of `Session`, and either a field of `Bound` or a parameter (**undecided**). The paths with no
session (`maybe_changed_after`, `provisional_status`, `memo()` of an ingredient) take it as a parameter.

Accepted by the user: a member that the last round did not reach loses its value, so `cycle_initial` is not offered it. The first
assertion of `tests/cycle_initial_previous_dependencies.rs` changes.

Then delete: `verified_final` and its check on the hit path, `ProvisionalStatus`, `validate_provisional`, `validate_same_iteration`, the
attempt numbers, `settle_members`.

**Read of the engine, 2026-12-30 (what the design meets, so the order of work is not guessed again):**

- The hit path already refuses a provisional memo (`verify_header`: `!may_be_provisional()`), so a memo that is not in a slot costs the hot
  path nothing. Everything that reads one goes through the claim: `Tried::Cycle` -> `recover_in_cycle` (the head's value, from its slot),
  `verify_memo` (members, by `validate_provisional` / `validate_same_iteration`), `counts_for` and `previous_iteration` (attempts), and
  `provisional_status` (a dyn call on an ingredient with a key and only the `Zalsa`).
- The head's iteration memos (`publish_and_keep`) and its first value (`InCycle::publish_initial`) are read by the head itself and by
  members on the same thread, under the head's claim. No other thread can read them: it waits on the claim. So the head's memos can be
  the round's first, and members' after.
- A body reaches the engine only through its `Session`/`Query`, which hold `&DbLocal` (59 uses of `DbLocal<`, 15 files, none generic
  over it). The round has to be lent down that path, and `'db` of the reads shortens to the round's borrow (the reads already borrow
  from the reader since `b00359ab`; the engine's own `&'db Memo` do not yet). **Decision, from the reading: the round rides with the
  `DbLocal` borrow, as a `Local<'r, Db>` (the `DbLocal` and the round, `Copy`, `Deref` to the `DbLocal`), not in `Bound`**, because every
  path that needs the round already takes the `DbLocal` (claim, fetch, execute, sync, lesson, keep, specify); `Bound` is made from
  the `Zalsa` alone and has none. `provisional_status` takes a `&Round` as a parameter.
- Order, each stage green: (A) `Local<'r, Db>` and the empty root round in every session, the cells of the database's jars (the saved
  patch); (B) the head's own memos in its round, `recover_in_cycle` and the head's loop read them there, `provisional_status` asks the
  round; (C) members: published into the round, a lookup under the round (round, then parents, then the slot), settled into slots when
  the outermost head converges; (D) delete `verified_final`, `ProvisionalStatus`, `validate_provisional`, `validate_same_iteration`,
  attempts, `settle_members`, and the cycle heads' stamps that only they read. B and C cannot be tested apart from each other
  (members' verification reads the head's provisional status), so B and C land together; A is the only stage that lands alone.
- **Stage A was built and put back (2026-12-30).** `prototypes/migrate/round-store/local-and-round.patch` (`git apply`, with
  `round-v2.rs` copied to `src/round.rs`) is the whole of it: the saved cells plumbing, `Local<'r, Db>` in place of `&DbLocal<Db>` on
  the 59 engine paths, `Round<'p, Db>` with a parent. The library and its tests compile with it; it was not landed because nothing reads
  the round yet, so it warns, and a warning is not left. It confirms the route: only the head's frame can own a round (a round that
  is drained needs `&mut`), so the frame's `'db` is shorter than its claim's, and `execute_maybe_iterate` and the three `try_complete_*`
  take two lifetimes.
- **What stops B and C from being built now: the part marked "Not designed" above.** A member of an unfinished round has made things
  that live in storage and are not memos: tracked structs (and their ids, seeded between iterations: `last_stale_tracked_ids`,
  `seed_tracked_struct_ids`, `delete_of_stale`), `specify` values, accumulated values (`complete_cycle_query` asserts there are none), the
  persistence ownership that `insert` attaches (`ownership.attach`, memo layers `record_memo_layer`, `Retention`), and the flattening of
  a head's edges through the provisional memos it read (`flatten_cycle_dependencies` reads members' memos, which would be in the
  round). Each needs the answer to "where is it while the round is unfinished, and what does settling do": **this is the next piece
  of design, to be done before any of B.** The cases that exercise them: `cycle_initial_tracked_struct`, `cycle_output`,
  `cycle_accumulate`, `cycle_initial_dependencies`, `cycle_recovery_dependencies`, and the persistence tests of a cycle.
- **The design as tokens (2026-12-30; applied again at every blocker).** What must never happen: an output of an unfinished cycle (a
  memo, a tracked struct, a `specify` value) is read by anything but that iteration, or outlives its round. Guarantees, in the order
  they are collected: `Outside` (no query runs) -> `Session`/`Query` -> **`Round<'r>`** (the run of a recovering query is iterating:
  minted only by `execute_maybe_iterate`, lent down inside `Local`, so every producer already holds it through its query) ->
  **`Converged`** (exists: only the outermost completion makes it) -> `round.settle(converged)` consumes the round and gives
  **`Settled`**, which is the only thing storage takes; a nested head's completion gives **`Nested`**, which only the parent round
  absorbs. `MayPublish` is made two ways: by a `Claim` for a memo with no cycle heads, and by `Settled` for a round's memos, so a memo
  with heads has no way into a slot. A round dropped without `Settled` deletes what it made (it holds the `Zalsa`).
  Outputs: tracked structs are in the round's memos' `tracked_struct_ids` and are deleted with an unsettled round, kept by `Settled`;
  `specify` values are round memos of other keys, in the same typed chains; accumulated values: the round has no cell for them, so a
  member that accumulates is not compilable (the assertion in `complete_cycle_query` goes); persistence ownership is attached where
  `Settled` is spent, so no unfinished memo has any; flattening a head's edges takes `&Round`, which is how it finds a member.
  A read of a member looks in the round (current iteration, then parents) before the slot; a read of a head in its own path is the
  round's `previous`, which is the last iteration's, or the initial value; a new iteration rotates `current` into `previous`.
- **Where the guarantees were being dropped (2026-12-30), and the rule for the round.** `MayPublish` was made by `Claim::insert` from
  `&self` while the `Unlost` of every caller was bound to `_unlost`: fixed (`efc3c89d`): a publication's right is spent from the proof of
  its run. What is left of the same kind on this path: `InCycle::publish_initial` makes a `MayPublish` from a bare `Keyed` (the round
  replaces it); `Published._converged` is held and not read (`settle_members` judges members by `validate_provisional`'s run-time
  status, not by what `Converged` says); a member's claim is handed to its head by the flag `keep_for_head` and the list
  `claims().members()`, and the head finds each member again through `ingredient_at_function(..).memo(..)`. **Rule: what a producer
  holds is what it puts in, and what settling needs comes out of what was put in.** An entry of a round is put with `&Claim` in hand
  (only a claim's holder can put), so a member's key and memo travel together, and settling is a walk of the round's own entries,
  never of the claims' list and never a lookup by key. *Lifetime fact found by building it:* a cell the round writes through `&self`
  is invariant in the zalsa lifetime, and every reader under a head has its own shorter `'db`, so the entry cannot hold `Keyed<'db>`
  or the claim; it holds the lifetime-free part the claim proves (the tag) and the memo, and settling opens the slot again from the
  allocator, which says `Gone` (typed) if the struct died, and a member whose struct is gone has no slot to settle into.
- **Built, uncommitted (2026-12-30): B and C, with the old flags still in place.** Provisional memos live in rounds, not in slots. The
  head of a cycle owns a `Round` (owner key, parent) and lends it down inside `Local`; the head's iteration memos, its initial memo
  (`InCycle::put_initial`), and the memos of members and nested heads (`Ended::Unfinished`, `Alone::Unfinished`, `Claim::hand_up`) are
  put there with a `MayPut` that only `Unlost` makes. `Previous::under` and `memo_in` look in the round chain before the slot, so the
  status reads (`provisional_status`, `collect_all_cycle_heads`, flatten, `counts_for`, `validate_*`) see what runs under the round.
  A round that ends without converging hands its entries to its parent (`hand_to_parent`, a typed `Ingredient::absorb`); a head that
  converged carries its round in `Converged`, `publish_cycle` forgets the head's own entries, inserts the head, and `settle_members`
  walks the round's own keys: each ingredient settles the newest entry of each key that the last round reached
  (`validate_provisional`) into its slot through `Published::right`, and drops the rest with the round. `claims().members()` is no
  longer read. Cycle tests: 83/83 with three tests restated (accepted change in `cycle_initial_previous_dependencies`; the two
  `cycle_displaced_memo` tests, whose premise, a provisional memo displacing a slot's memo, can no longer happen).
  **D, built (2026-12-31), committed:** the old machinery is gone, each piece replaced by a token, not a check.
  - *Attempt numbers* (`Attempt`, `counts_for`, `stamp_attempt`): a round dies with the read that owns it, so nothing unfinished outlives an attempt.
  - *The claim-keeping flag* (`keep_for_head`/`give_up_when_done`): only `ClaimGuard::leave_for_head`, which consumes the guard and which
    `Claim::hand_up` calls, leaves a claim for its head; every other end gives it up. (`Kept::Member` in custody is state of the claims a
    task holds off its path, and stays.)
  - *`Unfinished` carries the round* it goes in (`Unfinished<'db, Db>`), made by `Unfinished::of(local)`; `hand_up` puts there.
  - *Reads are given a proof of where the memo was found, never a bare reference*: `Fetched` is `Settled` (only a slot makes one: it holds
    the memo, or is given it to hold) or `Unsettled` (only a round makes one: it puts a memo in, or finds one). Fetch, refresh, execute,
    recover and `Previous` return it; `report_tracked_read`, which asked a flag, is `report_settled_read` and `report_unsettled_read`; a
    lookup under a round says `Found::{Settled, Unsettled}` (flatten uses it).
  - *Laps replace `verified_final`, `ProvisionalStatus`, `validate_provisional`, `validate_same_iteration`, `validate_may_be_provisional`
    and `finalize_cycle_head`.* A round counts its head's iterations; what it holds was put in a lap. A member put in the current lap is
    reusable (`Unsettled::is_current`) and settled when the cycle converges; one put in an earlier lap is made again; one the final lap
    did not put is dropped with the round (also when a nested round is handed up: only its last lap's entries go). The flags bit and, without
    persistence, the field are gone; saved memos keep the field they always had, written as final.
  - A `specify` memo that read what is unsettled is published through the same `Alone` exchange as any run's result.

  **Dropped exchanges on this path: what is done and what is left.** Each is a proof that exists at one step and is thrown away, so the
  next step finds it again by a lookup that can come up empty, and panics (`unreachable!`, `expect`, `panic!`) or falls back when it does.
  A probe that never fires says the tests do not reach the state, not that the types do not allow it.
  1. **Done: where a run is placed** (`Placed`, made from the run's `Local` as it starts): no `Unfinished::of` lookup, no `Option`.
  2. **Done: where a query is.** `Inputs::slot` is a constant of the database and the query (`StoresJar::slot_in`, `Headed::head_slot`);
     a round keeps the slot of each query that put in it (`Round::slots`), and settling and handing to the parent dispatch on it
     (`at_slot`), with no number looked up and no `Absent`.
  3. **Done: cycle heads.** A head is a `HeadKey` (slot and id), made only from a query that says where it is or from another head;
     `CycleHeads<Db>` is typed by the database; the heads of a running frame wait in the handle by the frame's depth (`Waiting`, with
     what it accumulated); the walks (`collect_all_cycle_heads`, the convergence check, the iteration update) dispatch on a head's
     slot (`at_slot::memo_in`). The frame keeps only the heads a backtrace shows. A saved memo has no heads, so no number is read back.
  4. **Done: `Ingredient::enter` is given the reader's `Local`.** It made its own, dropping the rounds lent down from the iterating
     query, so a cycle that closed on a query below it had no round to put its value in and the read was refused
     (`parallel/cycle_nested_deep_panic`). A refused cycle is an event now (`lesson::found`) that says which rounds the reader runs under.
  5. **Done: the head's initial memo** is the `Hit` (item 10): the head's round records that its query was read in cycle, in this lap,
     by a reader that held the memo, and gives the head the proof with that memo. The `unreachable!` and `depends_on_self` are gone.
  6. **Done: `Outer`.** The outer head of a cycle is found in the rounds the run is under (`Placed::outer`: the outermost round whose
     query is one of the run's heads), and what comes of it is the proof (`Outer`, which holds the `Unfinished` the run hands up with).
     The search of the stack and of the claims is gone, and so is `Finish::of_cycle`, which made a participant with no round final.
     **Left of it, and why it waits for the handle's state (the `RefCell` rows below):** the proof is of a head's memo, and it is made
     where a read finds the memo (an `Unsettled`, or a settled one). The frame keeps only the head's name, because the frame's
     sidecar is a `RefCell` in `DbLocal` and cannot hold a reference that lives as long as a round. When a frame owns its heads and
     is lent down, they can be `&'r` headers, and the two panics have no state left to be in. A run with heads that has no hit and no outer head still panics, and the walk `collect_recursive` expects the memo of
     a head on the chain or in a slot (`expect`). Both rest on one fact: the memo of each head a memo names is held by a round on the
     chain (a nested head's, after it was handed up) or by its slot. A head's round is not always on the chain (a nested head's is gone,
     its memos are in its parent's), so the proof is of the memo and not of the round: whichever token is made for it has to be made
     by `absorb`, which is where the memo moves.
  7. **Looked at: `Found` and `MemoRef`.** `MemoRef` is a `&MemoHeader<Db>` and whether it holds a value: the part of a memo
     that does not depend on the query, in one copy for all of them (a measured choice, see `verified`). It is never dispatched by
     a number, and nothing a walk needs is forgotten, so it is not an erasure that a proof is lost in. At most a rename (`MemoHeaderRef`).
     `Found` only says settled or in a round, which is a proof, not an erasure.
  8. **Done: the misuse panics of a fixpoint are returned reasons.** A fixpoint that accumulated, a cycle initializer that made tracked
     structs, and a recovery function that introduced a cycle are `Reason::Unsupported` (`Unmet::Accumulated`, `TrackedInInitial`,
     `RecoveryCycled`), refused at the read that completes the query: a proof-bearing, public result that jung can match on, and not a
     panic. (The earlier idea of removing `accumulate` from cycle-capable queries could not state it: a descendant that is not in
     the cycle accumulates too.) **Left of it:** persistence ownership/layers of an unfinished member have no cells in the round.
  9. **Done: `ErasedMemo` is `MemoRef`**: the reference to a memo's header, which is what it is.
  9a. **Done: the iteration limit is a returned reason** (`Unmet::NoConvergence`). A cycle that has gone round `MAX_ITERATIONS` times
     was a `panic!` at three places; it is `next_iteration`, which refuses with the reason, and `tests/cycle_never_converges.rs` reads it.
  9b. **Done: a round holds `Valued<C>`, not `Memo<C>`.** Every memo that a run makes holds its value, but `Memo<C>` has
     `value: Option<_>` for the memos in slots, which may be spilled. `Valued` is made only from a value (`Valued::new`), is what
     `Ending::publish`, `Round::put` and the cells take, and becomes a `Memo` where a slot is to hold it (`into_memo`). So an
     `Unsettled` gives its value with no `Option` (`provisional()`), and the `expect` of the head's last provisional value is gone.
     `Old` and `Fetched` give `header()`/`value()`/`holds_value()` and not a `&Memo`, since a memo in a round is not one.
  10. **Next: the tokens the invariant needs.** A head in a run's heads is live while the round its query owns is on the run's chain and
     holds its provisional memo. Tokens, each made by whoever is entitled to it:
     - `Held<'r, C>`: the memo of a head that a round holds (made by `Round::put`, `Round::absorb` or a slot), which a `HeadKey` is
       given with, so the walk goes from a head to its memo with no lookup that can miss (the `expect` in `collect_recursive`).
     - **Done: `Hit<'r, C>`.** The round of the head records the lap its query was last read in by one that found it claimed
       (`Round::mark_hit`, which takes the `Unsettled` the reader holds), and `Round::hit` gives the proof, with the memo that was read,
       found where the reader found it (in the rounds the head runs under: a nested head's memo is in its parent's, from the lap before).
       It replaces the walk's `depends_on_self` and the `unreachable!`: head-ness is the hit. The first try wrote the record on the memo's
       entry and failed 20 nested-cycle tests, which is what the open case was: the memo that is read is not always in the head's own round.
     - `Outer`, made from an `Iterating` (the round of the head, which the run is under) and not from the owner's key.

- The oracle is the cycle tests (about 100 files, parallel and shuttle included); their logs assert which queries ran, so a stage
  is green only when none of those logs changed, except the one accepted above.

**Missing tokens (see "Dropped exchanges that remain" above):** the tracked structs and accumulated values that an unfinished round makes
are also in storage and have no cells in it; the recording of persistence layers has not been looked at.

## Step 3: proofs are handed on

The exchange (2026-12-29): every function that takes proofs says which of them its result still carries. None is lost: each is in
the result as itself or as part of a composite that implies it. The review question for a signature is "what went in, and where is each
of those in what came out?"

The criterion: a good breaking change exposes the proof to the caller, so that it can build on the guarantee. A token
dropped before a result is handed back leaves the caller (jung above all) to establish it again. The same holds inside salsa, more so:
a check that returns `bool` has established a fact and thrown it away, and the next layer trusts it or looks again.

The good shape, which the code already has in places: `claim.unlost() -> Option<Unlost>` and `publish(Unlost, ..)`; `Converged` to
`Published` to `settle_members`; `Stopped` to `Session::why`.

Outside, to the caller (**candidates from reading signatures; each to be confirmed before designing**):

| Where the proof is dropped | What is lost | What the caller does instead |
|---|---|---|
| `Detached<S, Db>::to_db(&db)` (deleted) | Which database the key is of: the result was a plain `S<'db>` | Keep the `Detached`; `attach` in a session |
| Cycle callbacks' input arguments | Which database a plain input struct is of | `query.adopt` looks it up again |
| Making a `Supertype` from a variant | Which variant, and which database | Done: `widen`, with the variant in the type (`Is<V>`) |
| A supertype key (`Many`) in the engine | Which variant it is, in every column, claim, edge and eviction list | **Next, below** |
| `Supertype` enums that repeat a variant through a nested supertype | The overlap is found when the database registers | Runtime assertion at `indices()`; a direct repeat is now a compile error |
| Cycle callbacks' `last_provisional_value: &V` | That it is unsettled | **Done:** `salsa::Provisional<'_, V>`, made only from an `Unsettled`, with no `Deref`: `value()` says that the reference is taken (`tests/compile-fail/a_provisional_value_is_made_by_a_round.rs`) |
| The rest of the public surface | **Not audited** | |

Inside (`fn .. -> bool` that establishes a fact):

| Function | The fact dropped |
|---|---|
| `verify_memo`, `memo::verified` | **Done:** `Settled::verified_by(check)` gives `Current`, which is what a read returns (`Fetched::Current`); what a claimed query had before it is `Old` (`Previous`), never a read's result. The header checks stay non-generic (one copy for all queries) and are given this memo's own header |
| `validate_provisional`, `validate_same_iteration` | This value may be used here (both go with step 2) |
| `ClaimGuard::holds`, `Claims::holds` | This claim is still held |
| `Claims::lost_above` | Claims were lost, and none below this depth |

Order: verification first (a verified memo that only verification makes, which reads take), after step 2 has removed what step 2
removes. Then an audit of the public surface. **From now, every step says what proof its caller ends up holding.**

### Next: the engine keeps the case

`Id<Many>` is the engine's key for **every** query, not only supertype ones (`tag.many()` in claims, eviction, `DatabaseKeyIndex`), and the
columns of a supertype query search the variants (`guard`, `try_guard`, `tag_if_a`). The model: the case is in the type of what holds the
key, so a store is `Stored<Super, Is<V>>` per variant (same bytes, a different type), an edge keeps the index of the query and a place in
it, and rerunning picks the typed store by the index and reads a key that already says its case. No byte of a key or an edge grows.

**Code size, measured (2026-12-30, `eviction` bench, release, `nm -S`, at `e7ad2481`).** One query is 19,078 bytes in 42 symbols:
`execute` 3,754 (three instances), `maybe_changed_after` 1,824, `refresh_memo_cold` 1,498, `cycle_found` 710, `enter_heads_of` 481, the
rest smaller. The hit path has no symbol of its own: it is inlined into the caller. So:

- **The case must not parameterize the engine.** If `IngredientImpl<C>`'s methods were generic over it, each variant would cost most of
  19 KB per query: a supertype query of five variants would be about 95 KB, for a library whose point is many queries.
- **The case is exchanged at the door, for what the engine needs.** `attach_case` and the typed store hold `Is<V>`; what they hand to
  the engine is the page directory of that variant (a `&Dir<M>`, chosen by a field of a tuple, with nothing to search). The engine is
  generic over the query and the reference, not over the variant. A supertype's directories become a tuple in the order of its variants,
  `Is<V>` selects by type, and the `Box<[(IngredientIndex, Dir)]>` and its `find` and `not_of_a_struct` panic go.
- **Found by the measurement, and fixed:** the cycle rule cost every query that cannot recover about 1.2 KB, as `cycle_found` and
  `enter_heads_of` were methods of the query's ingredient and used nothing of the query. They are `function/lesson.rs`, written for
  the database: one copy of each, not one for each query. One query 19,078 to 17,850 bytes; the rule is the same; instructions of a hit
  and a miss are unchanged (94,305 and 466,737). The rule: **code that does not use the query's types is not a method of its
  ingredient.**
- More of the same class is a follow-up, below.

Not designed in detail: `TypedSlot` is (column, guard) and would be (directory, position). That is the core of the engine's reads, so it
is its own step, with instruction counts for the hit path before and after.

## Step 4: a cycle's proofs are kept (active, 2026-12-31)

The cycle protocol decides who drives a cycle, whether it converged, and whether the head was read, and it decides them from names and
flags, not from the proofs that its reads held. Each is a proof that was held, dropped, and bought back by a search. **Exchange, never
discard** is the rule this step applies, and its test is that a function that can fail to find a memo has no caller that could have
been handed it.

### What is dropped today (read in the code, 2026-12-31)

| # | Held | Dropped where | Bought back by |
|---|---|---|---|
| 1 | The memo of a head, in the read (`Unsettled`, the reader has `&QueryRevisions`) | `report_unsettled_read` keeps the head's name | `Anchored::resolve`, a lookup by name that can fail (`Failed::defect`) |
| 2 | Whether the memo is a round's or a slot's (`Found::{Unsettled, Settled}`) | `resolve` collapses it with `found.memo().header()` | nothing: `set_iteration` can write a published memo, and `all_converged` is false for a memo with no extra |
| 3 | The memo that the reader read (`Round::mark_hit(_unsettled)`) | the round stores a lap flag (`Read`) | `Round::hit`: `chain().find_map(newest)`, which can be another memo than the one read |
| 4 | Which round holds a head | `Placed::outer` | a filter of `round.chain()` by `heads.contains(owner)`, names against names |
| 5 | The set of heads | the frame's `CycleHeads` (names, stamps), `Anchored` (memos) and `max_iteration` all travel together to `try_complete_cycle_head`, and each is updated apart | three copies of one fact |
| 6 | The head's own previous memo (`last_provisional_memo_opt`, the owner's) | the reader finds it again in `recover_in_cycle` by `round.chain().find_map(newest)` | two routes to one memo; and the reader writes to it through `&` (`remove_all_except`, the `removed` flag) |
| 7 | That a memo of an earlier lap was not reached | `Round::absorb` (`if lap != from_lap { continue }`), and `settle_unfinished` (`passing`) | the same filter, written twice |
| 8 | Which head, which round | `Failed::defect(String)` | text |

And one that is not a drop but a missing type: a settled memo of a cycle member **keeps its heads**, because `settle_members` calls
`into_memo()` and nothing clears them. Seven readers (`was_cycle_participant`: `specify`, `keep`, `maybe_changed_after`,
`accumulator_graph` (3), `contribution_snapshot`) ask whether the heads are non-empty and mean "this memo was made in a cycle": a
flag by emptiness, where the type is the provenance.

### No cells, and where the tags are missing

A cell in the cycle's code is a missing token: it is there because nothing says who may write what, and when. Nothing this step adds is
a `Cell`, `RefCell`, `OnceCell`, `Rc`, `Arc` or atomic that the cycle's code names. Where a reader holds a reference into the round
while a run goes on putting more, a **tag** says who may write which slot, as `wishing_tree.rs` does: a tag is affine (not `Clone`),
made in one place, and written through by its one holder; a slot is lent by reference once written; and a slot is taken back only
against a `Quiescent`, an exclusive borrow of what owns every reader. A cell, if the primitive needs one, is inside it and reachable
only through a tag.

What the round has instead is `Unfinished<T>` (in `round.rs`, not the token `Unfinished<'db, Db>`), a chain of `OnceCell`s that anyone
with `&Round` can push to, and `MayPut`, a right that names no slot. Those are the gap, and 4.0 closes it. The step also removes the other cells that the cycle has: `Round.lap` (`Cell`),
`Round.read` (`Read`, an atomic), `CycleHead.removed` (an `AtomicBool`) and the iteration atomics (`AtomicIterationStamp`).

A proof otherwise moves **up by value** (what a run made is returned with it), is **lent down by borrow** (the frame and the round
lend what they hold to what runs under them), and is written only through `&mut` (the frame by the run in it; the round by its owner,
between laps, which is the `Quiescent`).

### The three answers

1. **Must never happen:** a decision about a cycle (converged? who drives it? was the head read?) made on a head that the deciding
   query cannot show; a number of the cycle's iteration that two holders say differently; a settled memo holding cycle state that is not
   a fact about where it came from.
2. **The value:** an `Anchor`, which a read of a round's memo makes in the reader's frame and which says what that memo depends on; a
   `Hit`, which is the head's own anchor among those its frame collected, with the memo of its lap; an `Iteration`, held by the round
   that drives a cycle and lent to what runs under it.
3. **Who makes it:** a read makes an anchor, only from the memo it read, in its own frame. The head's run (`execute_maybe_iterate`, the
   only holder of its round) adopts its memo and advances its iteration. Nothing that is reached from `&db` makes one.

### The chain

- **A head's memo is the head's by value.** The owner holds its last memo across laps, and the round holds it only for the lap. At the
  start of a lap the owner adopts it into the round, having reseeded it while it holds it by value (the heads of the lap before come
  off it: what `removed` does today by mutation through `&`). When there is no memo to adopt, the first reader puts the head's initial
  one. At the lap boundary the owner holds `&mut Round` and takes the memo out, which is what lets `Lap` be a plain field.
- **Whether the head was read is in the head's own frame.** A read records its proof in the reader's frame, through the `&mut` the
  reader holds. It reaches the head by the way the value does: a participant's completion makes its memo carry its anchors, as plain
  data (the head, whether it converged), and the head's frame collects them when it reads that memo. `Hit` is the head's own anchor
  among them, with the memo of its lap. There is no lap flag and no deposit.
- **A head's state is a fact, and facts go up on returns and are read down the stack.** A head completing makes a fact: `Pending`, or
  `Completed` with whether it converged and what it depended on. The fact is part of what the run returns, the reader's frame collects
  it (`&mut`, as it collects what it read), and a frame that completes hands the union up to its caller, so the frame of the head that
  drives the cycle holds the facts of every head that completed under it in the lap. What runs under a frame is lent that frame shared,
  as the `Link` chain already does, so a query reads the facts that its ancestors hold. Facts about one head join by time (`Pending`
  below `Completed`: what `merge_stamp` does for the number), so a stored snapshot from an earlier read and a fresher fact from the
  stack give the fresher. Heads of heads (`X -> A`, where `A` depends on `B` and `B` completed after `A` did) are read from the
  ancestors' facts, not looked up by name in a store, and no cell, `Rc` or registry is needed. A head that is named and is neither on
  the stack (iterating) nor completed under an ancestor cannot be, if a completion always hands its facts up; that is one function, not
  a table.
- **A frame collects anchors, not names.** The frame's anchors become the memo's `Dependence` at completion, and a re-read of the memo
  gives them to the reader as a snapshot. Names are written at completion, for the backtrace and `Debug`, and are not read to decide.
- **A participant is placed by the round it runs under.** A run that holds an anchor read a round's memo, so it runs under a round
  (`Placed::Under`, which `Local` already knows); it hands what it made up to that round. It is not found by filtering the rounds by
  the names of its heads, which is where `Defect` lives. A *head* is nested or outermost by whether a round above it is one that it
  holds an anchor of (4.4).
- **The iteration is the driving round's and is lent.** `Generation` (the cancellation epoch) is the run's and comes from its claim.
  `Iteration` is the lap's number, held by the round that drives a cycle; only its owner advances it, with `&mut Round`, consuming the
  lap's token (`advance`, which gives the next or a typed `Exhausted`). What runs under the round is lent it through `Outer`, so it
  cannot see a number that is stale: the lend is shared and `advance` needs `&mut`. A head that runs under a round it does not depend
  on drives its own cycle (`Driver::Own`); only completion knows, because that is when `Outer` is made. Checked in the code first: no
  iteration number decides reuse (`validate_same_iteration` appears only in a comment; `Lap` and `Held` decide), so the number names
  a lap.
- **A settled memo has a provenance,** `Plain` or `Cycle`, which the seven readers branch on. The serialized `cycle_heads` field is
  written empty, so the saved format does not change.

### The order, with the tests of each

Reordered 2026-12-31 after reading `Previous::under` and the loop: the owner cannot adopt its previous memo by value when that memo is in
a round it runs under (a nested head re-running in its outer's next lap: the outer round is lent shared). The reseed that `removed`
does is a **view by role** (`Held::Earlier` of the head's own memo gives the reader the head alone, and no stored name), and a view is
possible only when decisions stop reading the heads that a memo stores. So the facts come first, and what they make unnecessary goes
after them.

| | Step | Picks up | Removes | Tests |
|---|---|---|---|---|
| 4.1 | **Facts.** The frame collects facts (a head: `Pending`, or `Completed` with whether it converged and what it depended on), not names. A memo stores the facts of its frame at completion, and a head's entry says its own completion. A read records the entry's own fact and the snapshot it stores; the closure of a head's heads is read from the facts that the ancestor frames hold (`running()`), joined by time. The reseed is a view by role | 1, 2, 5, 8 | `CycleHeads` in the frame, `Anchored::resolve`'s lookup by name (`at_slot::memo_in` for heads), the collapse of `Found`, `CycleHead.removed`, `remove_all_except`, `Failed::defect` in `resolve`; the by-value adoption | `--lib`, `cycle*`, `fallible`, `dataflow`, `backtrace`, `persistence`, `salsa_flatten` |
| 4.2 | `Hit` is the head's own fact in its frame, with the memo of its lap; `&mut Round` at the boundary, `Lap` a plain field | 3, 6 | `Round::read`, `mark_hit`, `Round::hit`'s search, the borrow in `last_provisional_memo_opt`, the chain search in `recover_in_cycle` | the same |
| 4.3 | `Generation` and `Iteration`; the lend through `Outer`; `advance` | the iteration message | `set_iteration`, `store_iteration`, `AtomicIterationStamp`, the stamp in each head, `merge_stamp`, `max_iteration`, the cancellation asserts, the stale comment | the same, and `cycle_never_converges` |
| 4.4 | A participant is placed by the round it runs under; a head is nested by the facts of the rounds above it | 4 | the filter by names in `Placed::outer`, `Defect` in `try_complete_query` if the test says it cannot happen | the same, and `parallel` (cycle tests), shuttle if claim code changes |
| 4.5 | `Provenance`; the heads out of `QueryRevisions` | the flag by emptiness | `was_cycle_participant`'s reading of heads, the head names of settled memos | the same, `persistence`, `salsa_accumulator_persistence`, `salsa_accumulator_reuse`, `backtrace` |
| 4.6 | One derivation of "reached by the last lap" for `absorb` and `settle` | 7 | the two filters | `cycle*` |
| 4.0 | The round's arena by tags: a put is the use of a right that names its key (done: items 7 and 8; the `Quiescent` is the `&mut Round` that the owner's `take`, `forget`, `absorb` and `settle` already need). The cell stays inside `Unfinished` | the put right that names no slot | `Unfinished<T>`, `Round.cells` (`OnceCell`), the chain walk in `push` | `--lib`, `cycle*`, `fallible`, `dataflow`, `persistence`, `salsa_flatten`, and `parallel` (cycle tests); shuttle if the arena is shared across threads |

**Status 2026-12-31, and the order it fixes.** A tower is built from the floor up, and what is above lines up with what is below, so
the order is by what each guarantee stands on, and not by what is nearest to hand. Done, from the floor:

1. **The lap is a scope.** What a lap proves is borrowed from its round for that lap only, and what crosses from one lap to the next
   is owned, by value: `Carried<C>`, the memo that a run made with the right to put it, which `Keyed::carry` makes from the run's
   `Unlost` and the next lap's start puts in the round. So the owner has the round to itself where the iteration turns, `Round.lap`
   is a plain field and `next_lap` takes `&mut` (this commit). It had looked as if `Anchored`, `Hit` and the lend of the iteration
   held the round for the whole loop, and they did not need to: they are made and spent inside a lap. The one borrow that crossed was
   `last_provisional_memo_opt`.
2. **A running head is read as itself alone**, a view by role (`Fetched::Head`, `Round::iterating`), and `removed` is gone (`8be6d347`).
3. **What a lap came to is derived once** (`round::reached`, `d47351ca`).

4. **The iteration is lent** (`1af15177`, `fdf45591`): the round of the head that drives holds the iteration and the heads it found it
   drives, said only at the turn, where it has the round to itself; a head that starts under it asks (`Round::driver_of`). The
   per-head stamps and `set_iteration` are gone.
5. **How a head completed is a fact** (`b6f91c1a`): the entry of a head in a set of heads is `Running` or `Completed` (converged,
   iteration, the heads it depended on), goes up with the memo, is collected by what reads it, and is read down the frames that
   lend. A frame also holds what a run it started told it completed without being read (`Waiting::known`): the verification of a
   query that executes a head is such a run, and it was a dropped exchange that the old by-name lookup had hidden.
   `Anchored::resolve` reads those, looks up no memo, and has no failure: a head named by a memo that is neither running below nor
   known to have completed was a head when the memo was made and ran in this lap as a member, so there is nothing more to learn of
   it. `extra.cycle_converged`, `at_slot::memo_in` and `Found`'s use in the closure are gone.

6. **That a head was read in its own cycle is a fact that came up** (`c7fd324a`): `Round::hit` takes the head's own entry among its
   heads and finds only the memo of the lap. `Read`, its atomic and `mark_hit` are gone. The cycle's code now holds no cell, atomic
   or `RefCell` but the arena (`Unfinished`, `Round.cells`), which is 4.0.

7. **A claim says which cycle it met** (`1d982c96`): reading a key the task has claimed was one outcome (`OnPath`) for three states
   that the handle's own list tells apart. `Cycled` is `OnPath(Taking)` (this handle computes it further down: the claim is in its
   list), `Kept` (a member kept for its head, not to be entered again; only the `Deny` callers meet it, and none of them looks for a
   round), and `Elsewhere` (another handle of the same thread has it: reachable only through a second `Outside` used inside a query,
   which the API does not give a query, and which nothing in the types forbids). `Taking` is the number the handle's own counter gave
   the claim. The round is born under the claim of its owner (`ClaimGuard::taking`), and a reader on the path finds the round made
   under *that* claim (`Round::made_under`), not the round whose owner has the same name.
8. **A memo is put under the key of its run, in the round the claim was found under** (`81764de3`): `MayPut<C>` names its key
   (made from `Unlost` and the opened key, or from the claim that the key is on the path), `Round::put` takes the key from it, and
   `Carried` holds the right. `Iterating<'r, C>`, made only by `InCycle::iterating`, is the round `put_initial` goes in. The kind's
   registration for settling is part of the one write that `put` and `absorb` share.

**Read while doing 4.0, and what it changed in the plan:**

- `Quiescent` is dropped from 4.0: `forget`, `cells_mut` and `next_lap` take `&mut Round` and every reader borrows from `&Round`, so
  the exclusive borrow is it.
- `wishing_tree::Pool` is for small `Copy` cells in a fixed array with an atomic bump; a round holds memos that are dropped and an
  unbounded number of them, so only its protocol is reused (a write right named for its key, written once, lent by `&`).
- The cell cannot go: a query body holds `&Output` into a round memo while later puts go on below it, so the writers cannot be `&mut`.
  It stays inside `Unfinished`, which only a `MayPut<C>` or the round's own `absorb` reaches.
- A key can have several entries in a round (`absorb` pushes a child's newest after the parent's own). "The latest counts" is the
  design: chain position is time, because one thread puts them (`OnceCell` makes a round `!Sync`). A child round borrows its parent,
  so the parent's `next_lap(&mut)` cannot happen while it lives: that is what makes `absorb`'s lap stamp sound.
- What is left of the name match: the chain search for the round made under a claim, whose `None` in a recovering query is
  unrepresentable only by the floor of 4.F below (not by the session brand in `prototypes/brand`, which types the database and not a round).

9. **A query that is entered tells its frame how its heads completed** (`d098a39c`): `enter` (the run that `enter_first` makes of a
   head that a cycle said is to be entered before another) dropped what it came to, so a nested head that was entered that way and
   completed in the lap stayed named as running by the memos made while it ran. It now reports the run's facts to the frame
   (`report_known`), as the verification path does. `Anchored::resolve` returns the heads no fact accounts for (`unknown`) and the
   outermost head, which decides whether the cycle converged, refuses with a defect if there is one; a head that another drives does
   not ask. The alarm is where silence would be unsound, and `cycle_nested_deep_panic` is what showed that the delivery was missing.

10. **What drove a query is kept with the memo it made** (`604272b0`): `hand_up` spent the `Outer` of a run and kept nothing of it, so a
    reader of the memo had only the names in the heads to find the round that drives it, and `Placed::outer` searched the chain for
    one. The arena's entry (`Entry`) now keeps the driver (`Driven`, which only a memo that a round holds makes, `Driven::of` and `Round::put_own`), a read gives
    it to the frame (`Depends`: `Nothing`, `OnItself`, `OnDriven`), and the completion spends it for the `Outer`. A read of a head gives
    the round of the head that `Iterating` found by the claim, not the round that holds its memo (an outer round may hold an earlier
    lap). `Fetched::Unsettled` holds a `Reusable`, so the lap proof reaches the read; the boolean "read something unsettled" is gone
    (`Placed::alone` takes the `Depends`). `Placed::outer`'s search by the names in the heads is gone. A first version of this step
    carried only the holder round, and `Id(1)` reading a memo in its own round that `Id(0)` drives showed that the holder is not the
    driver: the proof had been dropped at `hand_up`.

**What is left of the participant `Defect` in `try_complete_query`:** a query with heads, not read in its own cycle, that read nothing
a round says is driven. By the types that is a query that read only its own head's memo (`OnItself`) and found none of its own in the
round (`Hit` is `None`): the head's own fact in the frame and the memo of its lap are the two sources of 4.2's `Hit`, which agree
because a read of the head makes both. It is named, and is the same alarm as `Hit`'s, not a separate one.

### The floor under the cycle's lookups (4.F: to be designed before anything above it is built)

**What was found by stepping back (2026-12-31).** Every alarm left in the cycle's code is one fact derived again by a name: *this
frame owns this round*. A run's frames are a lent chain (`Link`, since `f2d0b9be`) and its rounds are another (`Round.parent`), and
the two are one fact seen twice (a round is its owner's iteration, and its owner is a frame). They are joined at exactly two lines
(`execute.rs`: `cancelled.local().under(&round)` and `push_query(function_key)`) and from there on only by equality of names: `Round.owner`
against the frame's key, `Taking`, `made_under`, `driver_of`, `iterating`, the old `Placed::outer` search, `driven.head != me`. The
`Depends` and `Driven` of `604272b0` are a second copy of that tie, hung on the frame; `Driven` holds a `FunctionKey` because a name was
the only way left to say it. They are to be replaced by the tie, not shrunk (`bb1d88b0` already took them off what a read returns).

Alarms that stand on it: `Local::round_under`, `InCycle::iterating`, `Round::hit`, the participant `Defect`, `Anchored`'s `unknown` at
the outermost head, `lesson::found`'s "no round".

**The three answers.**

1. What must never happen: a query is told that it read its own cycle when it read another's, or the reverse; a run looks for the round
   it runs under and finds none; a head's memo is put where its own head cannot read it.
2. The value: a zero-sized proof, made once where the frame and the round are joined, that this frame *owns* this round, and the other
   that this frame *runs under* it. A read of what the own round holds is `Mine`; a read of what a round below holds is `Driven`.
   Which of the two a read is told is which door it went through, not a comparison.
3. Who makes it: only the one join (the head's run, where the round is made and its frame begun). A participant's run is given the
   other. Nothing is made from `&db`, and a name never decides.

**Scope, counted at `bb1d88b0`:** `Local<'` is written 196 times in 44 files, `ActiveQueryGuard` 21, `push_query` has 6 callers (3 in
tests/guards), and `.under(` is called once. A role as a type parameter of `Local` is therefore the widest of the carriers, free at run
time, and not to be taken before the others are weighed.

**The choice (decided 2026-12-31, after reading `ActiveQueryGuard`): the frame owns its round, as the doc comment of `Round` says
("The query that iterates owns it, in its frame, and lends it to what runs under it") and as the code does not do.** Today the round
is a local of `execute_maybe_iterate`, outside every frame, and each lap pushes a fresh frame from `Spare`; the guard and the `Local`
hold the round as one `Option<&Round>` that does not say whether it is the frame's own or one it runs under. The alternatives were
weighed against the rule that a flag or a comparison standing in for a type is a missing token: a unit state written by the pusher
and read by two doors is a flag, and a role on the types with two chains kept is the tie and not the removal of what is tied.

The form: the round that the frame on top owns, and the rounds it runs under, are two different things in what the guard lends. The
head's guard is made by the one function that is given the round (`push_query` for a head), and what it lends reads the round it owns
through one door (a read is `Mine`) and the rounds below through another (`Driven`). A participant's guard is made from the head's by
turning the owned round into one that is below, which is a move and not a lookup. One chain, so `Taking`, `made_under`, `driver_of`
by name, `Round.owner` as a key to compare, the participant `Defect`, `Depends` and the key in `Driven` all go.

**How it is carried (decided, user: "ZSTs, we are using the compiler"): a zero-sized role in the types of `ActiveQueryGuard` and
`Local`.** No pointer is added to what is passed everywhere; the compiler chooses the door. The role is `Owns` for the guard of a head
(made by the one function that is given the round) and `Below` for every other, and what a `Local` reads of rounds is a method of
its role: `Owns` has the round it owns and the rounds below it, `Below` has only rounds below. The cost is signatures (196 uses of
`Local<'` in 44 files), to be moved by the compiler's errors, in an order that keeps the tree building at each commit.

Read (2026-12-31):

- **The lap fits.** The head's loop already borrows the round for the lap (`cancelled.local().under(&round)`), and takes `&mut round`
  (`next_lap`) only after the lap's guards are dropped. The owning guard is made from that same `&round`; nothing about lifetimes
  changes, and the compiler already checks it.
- **There is a precedent for the carrier:** `Query<'s, 'b, 'q, Db, M = Anyone>` has a defaulted zero-sized parameter. `Local<'s, 'r, Db,
  R = Below>` is the same: every existing `Local<'_, '_, Db>` keeps meaning `Below`, and what must take either is made generic one
  function at a time, as the compiler's errors say.
- **The role has an associated type for what it holds** (`Owns`: the round, with no `Option`; `Below`: `Option<&Round>`), so an own
  round that is not there cannot be written.
- **Who reads the round of a `Local`: seven places** (`lesson.rs:26`, `sync.rs:182`, `specify.rs:115`, `execute.rs:794`, `memo.rs:188`,
  `claim.rs:329` through `round_under`, `active_query.rs:862` through `round_of`). The rounds also travel as a separate
  `Option<&Round>` argument through `Ingredient` (`maybe_changed_after`, `ingredient.rs:268`/`450`, about ten implementations that
  ignore it): that is the same exchange given twice, and goes when the role does.
- **The cost to measure:** a function generic over the role is compiled twice, and the fetch path's hit is among them. A hit does not
  touch a round, so the hit must be kept to one instance (the role is taken where a round is read, after the hit), or the count of
  `claim_path` says what it cost. Not assumed either way.

Not read yet: what `Query` shows of the role to users (expected: nothing, as `M` is hidden by its default).

**Invalid states that the design above still represents, by the rule that one means a token is missing (user, 2026-12-31):**

1. `Below` holding `Option<&Round>` is two situations in one type: running under a round, and running outside every round
   (`Placed::{Under, Outside}` is the same `Option`). The roles are **three**, each holding exactly what it has: `Free` (no round, and
   no door that reads one), `Under` (the round it runs under, no `Option`), `Owns` (its own round, and those below through its parent).
2. The transitions are the only way between them, as consuming moves: a plain query pushed from `Free` is `Free`, from `Owns` or
   `Under` it is `Under`, and a head's push takes the `&Round` and is `Owns`. No function makes a role from a value.
3. The `Option<&Round>` argument that travels through `Ingredient` repeats what the `Local` holds, so a caller can pass one that
   disagrees with it. It goes with the role: with the round in the role there is nothing to pass.
4. An entry's `Option<Driven>` says "own memo" or "participant" as a value anyone can get wrong. The fact is the door: the head's own
   memo is put through the `Owns` door and a participant's through the `Under` door, so the entry's kind is the type it was put by.

**Not yet unrepresentable, and not to be called floor until it is:** a read that finds a head claimed is given that head's round by
`Local::round_under` (an `Option`, found by `Taking`, a number). With one chain it is still a search through it. It is total only if the
claim's proof carries the position, so that "the head is on my path" and "here is its round" are one value; a plain number cannot,
and the generative brand (`prototypes/brand`, which is for the database and has not been made for a round) is where that comes from.
No design yet.

**Explored (2026-12-31, reading `custody.rs`):**

- `Claims<K>` is a per-handle `Vec<Held<K>>`, the handle's claims in the order taken: the stack of its path. `Held` has `key`, `taking`
  and `kept` (`No | Member | ...`), and `take_up` already tells three states (`No` is `OnPath`, `Member` is `Kept`, none is `Elsewhere`).
  The rounds are the subsequence of that stack whose claims iterate, in the same order. They are one chain seen twice.
- What `Held` lacks is whether a round is open under the claim. It is written by the same exclusive right that writes the rest, so the
  head's guard can do it in the one call that makes the round (`open_round`), and `take_up` can say `Iterating` and `Claimed`
  (on the path, with no round: it does not recover, or has not begun a lap) apart. That removes the conflation of `OnPath`, and
  `Taking` equality as the way to tell "has a round" from "has none".
- The round cannot live in `Held`: it is borrowed by the body while later puts go on (`&Output` into a round memo), so it cannot sit in
  a `Vec` in the `DbLocal` that `Local` borrows `&mut`. The round stays outside the handle's state, lent down.
- **Totality of finding the round is not given by a position.** Positions among rounds are stable (they are the depth at the round's
  birth, and a loss unwinds the head with everything under it), but a bounded masked index still has an `Option` per ancestor to walk
  or a sentinel for an unused place, and a sentinel is an invalid state held as a value. The principled form is that the reader is
  *handed* the round with the proof, and not looking for it: what the reader holds at the moment it meets the claim is its `Local`,
  so the question is what a `Local` must hold for `Iterating` to be a door that gives the round. Open.

**Arrangement (user, 2026-12-31: "if you arranged things properly you don't need an option; you are fighting the type safety pattern"):**
the search returns an `Option` because the round and the claim are two things that something has to pair. They are one thing: **a claim
owns its round from the moment it is taken**, as `Held` owns its key, and a round that nobody puts in is empty (`Unfinished` is empty
until a put; it costs nothing). Then the one lookup that already exists, the key to its `Held` in `take_up` (whose miss is the valid
`Elsewhere`), gives the round with it, and `OnPath` carries the round and not a number to look for it by. There is no "has a round?"
because every claim has one; what a round is *for* is the kind's type (`Recovers<R>` is the only strategy that puts, through `MayPut`),
so the reader of a head of kind `C` knows from `C` whether anything is iterating and does not ask the claim. The guard of the claim
and the owner of the round are the same value, so `Round::of` and `ClaimGuard::taking` disappear, and so does `Mark`'s number being
turned into a name for a round.

What this asks of what is below (to be read, not assumed): the round must be lent shared while the claim list is written exclusively
(loss, keep), so the node that owns the round cannot sit in the `Vec` in `DbLocal` that `Local` borrows `&mut`. It is a stable node,
made with the claim, lent down on `'r`, and the exclusive part of a claim (taking, kept, lost) is what the list keeps of it. Whether
the node's owner is the claim guard (on the stack of the head, lent down as the `Link` chain is) or a per-root arena is the open read.

**Read (2026-12-31, `sync.rs`, `custody.rs`):**

- The guard is per run and holds the `Local` by value, plus `cell: &'r ClaimCell` (the claim's word, in the shared table of the
  ingredient). It is made by `guarded`, which is not generic over the kind; the typed `Claim<C>` wraps it. A round owned by the typed
  claim is `()` for a kind that does not recover and a `Round` for one that does: monomorphic, no erasure.
- **Only members are kept past their guard.** `leave_for_head` forgets the guard and leaves the `Held` with `kept = Member` for the
  head to give up; a head's claim is on the path for its whole run. So the claims that have a round are exactly the ones whose owner
  is still on the stack, and a round can be lent from its guard for as long as its claim is on the path. The list that outlives guards
  (members, loss) holds no round.
- What a reader needs of the head's round is two things: the memo (already found by tag, from the round that the claim names, up the
  chain) and a place for the initial memo (`put_initial`), which must be the head's round and not an inner head's, because it is
  forgotten with the lap of the round that holds it.
- **Residual, sharpened:** for a kind that does not recover, "claimed, on the path, no round" is a valid answer and not a miss. For a
  recovering kind the node exists by construction, and what the types do not yet say is *which* of the iterating heads on the path
  a claim is, when several are of one kind (the same query, other keys, nested). A walk by key among them is an `Option`.

**Direction (user, 2026-12-31: "the type knows what you need to know, just enclose the message in a ZST, it's a signal"; "we can control
priority or ordering through a second ZST, an independent signal"):** the reader does not look for the head's round. It sends a signal
up the path as the result of its read, and what has a round to put into handles it. The fork has the mechanism for a cycle that
nothing recovers (`Learnt(())`, kept in `DbLocal` with the `lessons`, handled only by the read at depth 0 by `start_again`, and
`enter_first` for the order); it is a ZST message and not a lookup. What is new is to give the recovering case the same shape, with
two independent signals: **that a cycle was met** (the reader's, passed up with `?` by every frame that has no round) and **who takes
it** (priority), which today is `min_by_key` over the *names* of the candidate heads (`lesson.rs`) and should be *age*, which the claim
list already guarantees (claims by age: the elder is outer). So the one that takes the signal is the outermost recovering head on the
path, which is a fact of the head's `Local` being made from none (the role `Owns` made from `Free`), not of a key compared.

**WITHDRAWN (user, 2026-12-31: "no unwinding. Panics should be unrepresentable."):** the `Met` signal below unwinds a recovering cycle
to its head and runs the lap again, which throws away what the frames in between did and makes every cycle pay for it. A cycle is
handled where it is met, with nothing discarded and nothing that can panic. What survives of it is that the reader asks the rounds it
runs under for the memo of the key by the key (no round found by a claim). What replaces the signal is below ("Reserve and fill").

**The design on its own terms (2026-12-31, after reading `execute_maybe_iterate`; the user: "the way we were doing it wasn't working"):**

- **The reader of a claimed head asks one question, of what it already holds: is there a memo for this key in the rounds I run
  under?** (`round.chain().find_map(newest::<C>(tag))`, which `fetch` already does after finding the head's round.) Yes: it reads it
  (`Reusable`, or `Earlier` for an earlier lap), and the frame is told (`Mine` or `Driven`, by the role). No: that is a valid state
  and not a miss, and the reader's result is the signal **`Met`**, a ZST, passed up by `?`. There is no `Iterating`, no `round_under`,
  no `made_under`, no `Taking` on a round, no `OnPath(Taking)`: the claim layer says only that the key is claimed on the path, which
  it knows, and the round never has to be found *by* a claim.
- **The outermost recovering head takes `Met`** (priority by age, a type: the role `Owns` made from `Free`). It runs the kind's
  `cycle_initial` for the key that was met, puts that memo in **its own round** through `MayPut`, and runs the lap again. Every other
  frame passes it up. A nested head's provisional memo already lives in the round that drives it between laps (`first_provisional`,
  `driver_of`, `Earlier`), so this is the same place for the first one.
- **What goes**: `Iterating`, `InCycle::iterating`, `Local::round_under`, `Round::made_under`, `Round.claim`/`Taking` on rounds,
  `put_initial` from a reader, `Round::hit`'s second source, the participant `Defect`, `Depends`/`Driven` with a key in it, the
  `Option<&Round>` argument through `Ingredient`, the `Option` of `Local`'s round (the three roles).
- **What a re-run costs**: the first lap's work up to the first met cycle is run again, once per head. The current code does not
  re-run and uses the first lap's value (`hit.unsettled()`); the signal version must reach the same fixpoint, which is what the
  `cycle_*` suite says, and the cost is `cycle_*` benches in instructions. Not decided by this paragraph.

The three answers: (1) what must never happen: a reader puts or reads in a round that is not the one that drives it, or is told it
is the cycle's own when it is another's; (2) the value: a ZST role from the head's own run (`Owns`, outermost or nested) and the ZST
signal `Met`, which only a read that found no memo makes, and which only the outermost `Owns` can spend; (3) who makes it: the
reader makes `Met` from its own `Local` (nothing from `&db`), and a head makes `Owns` only where it makes its round.

To read and measure before building (nothing here is decided): that a recovering cycle then unwinds to its head instead of the reader
putting an initial memo in the round and carrying on, which costs a re-entry on every cycle and not only on a cycle that nothing
recovers; the number is `cycle_*` benches in instructions. Whether an inner head that is entered first, with the outer one's lap
running, keeps its work (the head that another drives does not decide convergence).

Order: **4.F before the merge of the frame's heads and `Depends`** (which removes half of the participant arm alone, and is not worth
doing before the other half has a floor), before **4.5 `Provenance`**, and before the **arena by tags** is called done. The three
answers for 4.F are written when the design is chosen, not before.

Left, in the order of what stands on what (4.F first):

Still named alarms: `Failed::defect` in `try_complete_query` (a participant with no outer head), and `Hit`'s two sources.


- **The iteration is lent** (4.3): held by the round of the driving head, which is now `&mut` at the boundary, and read by the heads
  that run under it. `set_iteration`, `store_iteration`, the stamp in each head, `merge_stamp`, `max_iteration` and the asserts go.
  This is the floor of the next one, because `Anchored` holds memos for that one write.
- **Facts** (4.1): the frame collects them, memos snapshot them, and the closure of a head's heads is read from the frames that are
  lent down. `Anchored::resolve`'s lookup by name, `Found`'s collapse and `Failed::defect` go.
- **`Hit`** (4.2): the head's own fact and the memo of its lap; `Read`, `mark_hit` and `Round::hit`'s search go.
- **Placement** (4.4), **`Provenance`** (4.5; written over the stored heads it is a rename of an emptiness test, so it waits for the
  heads to leave `QueryRevisions`), and **the arena by tags** (4.0).

**Open, to be settled inside the step by reading and by a test, not by a guess:**

- *`Hit` has two sources until 4.3:* the head's anchor in its frame, and the memo of its lap in its round. They agree because a read
  of the head makes both; an arm that says they do not is the one alarm 4.1 leaves, and it is named, not hidden.
- *The arena's items.* `wishing_tree::Pool` stores small `Copy` items, and a round holds memos with values that are dropped (the module
  says such a slot goes back only through `Pool::recycle`, with the pool exclusive). 4.0 is a sibling of the pool with the same
  protocol (affine tag, written once through it, lent by reference, taken back against a `Quiescent`), and I have read the protocol,
  not yet what of `Pool` can be reused for it.
- Whether a participant with no outer head can be provoked. If it can, it gets a state of its own; if it cannot, the `Defect` is
  deleted, and `Reason::Defect` with it.

Each step: the three answers shown first; no `unsafe`; clippy on the four feature sets; the unsafe diff is checked; instructions
measured on `claim_path` (default) once at the end of 4.3, and with `persistence` then.

## Follow-ups (not the active step: return to them, do not start them from inside another)

- **The handle's state is behind `RefCell`s and `Cell`s: each is a guarantee that is hidden from the type system.** Anything that holds the
  shared `Local` can take any of them, and two borrows at once are found by a panic (found 2026-12-30: `if let Some(lost) =
  zalsa_local.claims().lost_above(depth) { start_again(..) }` keeps the `RefMut` alive in the block, and `start_again` borrows the claims
  again: `RefCell already borrowed`, ten `parallel` tests). Each cell, and what it stands in for (about 150 call sites in all):

  | State | The guarantee it hides | The token that would say it |
  |---|---|---|
  | `query_stack` | Only the running computation pushes and pops, in order, and what runs inside adds to the top frame only | The running frame, lent `&mut` to what runs in it |
  | `claims` | The claims that a read took are given up by that read, nested in call order; `Unlost` and `Lost` are already proofs of it | The claim stack, lent `&mut` down the read path and exchanged on the way, as the round is |
  | `staged`, `heads` (`Waiting`) | What a frame accumulated and the heads it depends on are the frame's own | Owned by the frame, deposited into through the frame |
  | `why`, `taught`, `learnt`, `lessons` | The reason a read gave no value belongs to the `Stopped` it returned, and `Learnt` is a proof that was dropped into a cell; it travels out of band because `Stopped` has no size | The reason is exchanged where the `Stopped` is caught (`Session::why` consumes it), and what is learnt is in what goes back |
  | `most_recent_pages` | The right to write a page is this thread's alone (`PageWriter` is already that proof, held in a cell) | Owned by the computation, not found in a map by anyone with a `Local` |
  | `lanes`, `extra_lanes` | The pools' slots dealt to this thread are its own | The same: owned, lent `&mut` to the one that writes |
  | `unrecorded`, `unrecorded_frame`, `unrecorded_durability` | A scope that does not record is nested in the ones around it, and gives back what it changed | The scope owns what it restores (`UnrecordedScope` holds the previous), and what reads under it is told by it |

  The root is one missing guarantee, **that the computation that runs on this thread is the only one that touches the thread's state**, and
  a second, that a refusal carries its reason. The first is a `&mut` that is threaded through reads (`in_query(query)` with a `&mut Query`,
  which Rust reborrows for the nested read, so the borrow checker does what the cells do at run time). What it costs is the reason there
  are cells: **a panic unwinds through the queries** (cancellation is one), and today a `Drop` guard pops each frame with the shared
  access. With `&mut` threaded, nothing under the guard can be borrowed while it exists, so unwinding is repaired where it is caught (the
  session boundary resets the state), not by each guard; and what `with_attached_local` reads for a diagnostic, with no database in hand,
  **Settled (2026-12-30), after the wishing tree was read:** a thread's state is a lane that its handle owns and that is shown to each
  call, and what crosses threads is consumed, never shared. The exclusive owner is `Outside`, which is already the proof that the holder
  is outside every query, and which every persistence root (`save`, `restore`: 56 signatures) already holds. Two kinds of state:
  *per session* (stack, claims, heads, staged, the reason cells, the unrecorded counters) is born with the session and is unique by
  construction, so `Outside` owns it and `session(&'s mut self, ..)` lends it; *across sessions* (pages, lanes, extra lanes) is
  swapped with the handle at open and given back at close, with whatever a concurrent session left released to the pools, so there is no
  failure state and no lock. `Outside` holds no storage handle (a second `Arc` or a `Weak` would make `cancel_others` wait for ever or
  `Arc::get_mut` fail). The database then has no door to the state, and the host-callable `Database::verify_persisted_*` methods take
  `&mut Outside`. An engine callback (`engine_session`) is a root of its own, with a fresh state, which is more correct than sharing
  the stack of the query it was called from. Done on the way: verification, accumulated reads and `keyed` reads take the reader's
  `Local`; `report_untracked_read`, `check_cancelled`, `backtrace` and `current_query_inputs*` are `Session` methods (the database
  and the thread-local no longer read the stack, so nothing aliases a `&mut`); the thread-local is an address and holds no pointer
  (two `unsafe` blocks gone); the cancellation token has its own door (`ZalsaDatabase::cancellation`). The dead-read event of a
  tracked struct lost its backtrace, because the read has no state to take one from. **Done since (2026-12-30):** (K3b) verification, fingerprinting and keeping take the caller's `Local`, so no inner function makes one; (K3c-1) the engine callbacks (describers, ownership resolvers) take the `Local` of the read that calls them; (K3c-2) `Outside` owns the state of a session (`DbLocal`), `Storage` keeps only `Parked` (the token, and the pools a thread has been dealt, which a session is lent and gives back in `Lent::drop` however it ends; a session nested on the same handle is dealt what is new and the second return is released to the pools), `ZalsaDatabase::zalsa_local`/`zalsas` are gone, `Identity::of_is` is the proof that a database is the one its `Outside` is of, and the host's persistence roots (`keep_variants*`, `verify_*`) take `&mut Outside`, so each thread names its own. `Session<'s>` now holds the `Outside` borrowed for `'s` (a helper that names `'s` takes `&'s mut Outside`). **Left:** (K4) the cells of `DbLocal`. They are interior because a query body is given the state shared (`&Query`); making them plain fields means a query body is given it `&mut`, which changes the signature of every tracked function and of `Query` (see the design questions answered in the session for K4), then `ClaimGuard`/`ActiveQueryGuard` give way to the release in `Lent::drop`, and the cycle-head panics become unrepresentable (heads lent `&'r`).
  **Status 2026-12-31: K4 is done** (the frame is owned by its guard, `Local` holds `&mut`, the cells are plain state). What is left of what
  it hid is step 4. The paragraph below is the measurement that planned it.
  **Measured (2026-12-30, a throwaway worktree): making `Local` non-`Copy`, holding
  `&'r mut DbLocal`, is 32 errors in the first wave, not hundreds**: 24 of `zalsa_local` used after it was passed by value (`fetch.rs` 11,
  `execute.rs` 7, `session.rs`, `lesson.rs`, `specify.rs`, `maybe_changed_after.rs`: each is a call that takes it by value and then goes on,
  so becomes a reborrow), and the structural ones, which are the design points: `ClaimGuard` holds a `Local` and hands copies out
  (`sync.rs`), `Session`'s accessors do the same (`session.rs`, three), and `attach.rs` moves one out while it is borrowed. The second wave
  (lifetimes of what is lent out of `self`, the guards) is not counted. So the order is: **(1)** a claim does not hold the handle: a read
  owns the claims above the depth it began at and gives them up where it exits, with the unwinding repaired at the session boundary
  (`session.rs` catches at three places); **(2)** `Local` is `&mut`, the 24 calls reborrow; **(3)** the cells go one row at a time, each
  to the owner the table names. It is a step of its own that reaches every read and every tracked function's signature
  (`&Query` becomes `&mut Query`, a mechanical change in tests and in jung): to be designed from this table, one row at a time.
- **Per-query code that does not use the query's types.** The rule, found with `lesson.rs`: code that does not use a query's types is not
  a method of its ingredient. Measured at `9aa8eae1` (eviction bench, release, `nm -S`; three queries in it): `execute` 9.8 KB in
  all (it uses the value type, so mostly stays), memo drop glue 7.9 KB, `maybe_changed_after` 1.8 KB per query, `refresh_memo_cold`
  1.5 KB, `read_missed` 0.6 KB, `mark_validated_output` 0.5 KB, `provisional_status` 0.4 KB, `claim_word` 0.3 KB. Each is to be read for
  what in it names the value type, and the rest written for the database (or for the memo header, which is already erased). Done
  well it also makes the typed-directory step smaller. Measure with the same command, one commit for each function, instructions of a
  hit and a miss unchanged.
- **The cycle rule's registration check for nested supertypes** (`assert_supertype_no_overlap`) is the one runtime assertion left that
  could be a type: see the table in step 3.

## After these

- Reads by `&mut Query`: removes the `RefCell` list of claims and the stopped mark. Breaks every query signature.
- Tracked functions `async`.
- A memo owned and not a raw pointer (about 11 `unsafe` sites).
- jung and Cordial move over. Full suite and, if the `unsafe` diff is not empty, Miri at plan end.

### What callers have to change so far (for `jung-migration.md`, which does not have it yet)

- A read cannot leave its session or query: copy it, or use it inside. Accumulated values the same.
- `TrackedFn`, `KeyedFn` and tracked-function handles are gone.
- Cycle callbacks take `&salsa::Query` first, not the database.
- A cycle with a query that cannot recover now converges where it used to fail.
- Sessions are opened by an `Outside`, which comes with the storage; `with_query` goes.
- Every write, cancel, save, restore, eviction and memo-layer call takes `&mut Outside`: `set_field(&mut outside, key, &mut db)`;
  `db.synthetic_write(&mut outside, d)`. A closure that writes takes the token as a parameter, as it would hold the borrow otherwise.
- (Step 2) `cycle_initial` is no longer offered the value of a member that left the cycle.
- (K4) A query body is given `&mut Query` (a session, `&mut Session`): tracked functions take it, and so do the getters that read inside
  one; `Queries::pick` takes `self`; the closure of `keyed::unrecorded` takes the session. `Local` is exported in `plumbing` for the
  macros. `Session::backtrace` is not an `Option`.
- (Step 4) `Reason::Defect` was added in step 4 (`f213c3a9`) and is gone again (2026-12-31, `b653d769`): nothing that was released had it.
- From earlier: a `.unwrap()` on a read panics under cancellation; `unwind_if_revision_cancelled` is `check_cancelled()?`;
  `Cancelled::catch` and `try_accumulated_in` are gone.

## Working rules

- Between edits run only the tests of what changed (`--lib`, `--test NAME`). The full suite once, at the end of the whole plan, or when
  a change reaches every test: never at the end of a step (a step is hours, so that is constantly), and never as insurance. Shuttle
  only when claim or waiting code changes.
- Never two cargo runs at once. `CARGO_INCREMENTAL=0`. Gates before commits: run, read the output, then commit.
- Lint the feature sets that compile what changed, and no more (never `cargo hack` unless asked). Changed test files: `--all-targets
  --all-features` and `--all-targets`. Changed `src/` that is gated by a feature, or a module declaration (`mod` lines carry the gates
  of their neighbours: that is how `outside` broke the default build): add `--no-default-features --features macros --lib --tests
  --examples` and `--features persistence --lib --tests`, each as far as the gate touches it. `cargo fmt --check`. Fix every warning;
  no `allow`.
- Instructions by callgrind, per `benches/CHECKPOINTS.md`. Say what was run and what was not.
- Push only the salsa branch and only when useful; never push rust-analyzer; never force. `prototypes/` is never committed.

### Reserve and fill (2026-12-31; to be read against the code before it is built)

A head's own memo is the thing a reader of a claimed head needs. It is the head's, so the head makes the place for it when its round
is born, and a reader that meets the claim **fills the place that is there** (the kind's `cycle_initial`, run by the reader, who is
reading that kind and so knows it), and reads it. Nothing is sent up, nothing is run again, and a reader is never given a round to
look for, because the place is found by the key it is reading, which is its proof of which head. A key that has no such place is a
claimed key that does not recover, and that is a cycle that nothing recovers, which has its own answer (`Failed::cycle`, as today),
not a state that should not be.

What it asks, to be read: the place must cost nothing in a run that meets no cycle (an empty cell inline in a round that is typed by
the kind of its owner, `Round<C>`, so that nothing is made until a fill, as `Unfinished` is today); how a reader of a claimed key
reaches the place of *that* key through a chain of rounds of many kinds without a search that can mean "should not be"; and where
the panic sites of this path are today (`ClaimGuard`'s drop on `thread::panicking`, the `Defect` arms), so that none is left.

**The rule for what is left (user, 2026-12-31): if it is a fallible operation, like a file read, it is a `Result`; if it is an invalid
state, it is designed away.** The engine's own panic and defect sites on the cycle path (claim, guard, round, execute, fetch, memo,
specify, frames), counted outside tests at `8a6ccc0c`, are **eleven**, and each is one of the two:

| Site | What it is | Becomes |
|---|---|---|
| `sync.rs:31` `expect("a thread's number is not zero")` | an invalid state | `ThreadNo` holds a `NonZeroU32`, so there is nothing to expect |
| `execute.rs:1573`, `:1592` `Failed::defect` (the participant, the unknown head) | invalid states | designed away by the floor (the frame owns its round; the head's place is reserved) |
| `specify.rs:113` "struct that is gone" | a fallible read of a struct that was deleted | `Result` (`Gone`) |
| `specify.rs:149` "specify twice for the same key" | the caller's misuse | a once-token that `specify` consumes, so a second call does not compile; if the key is the caller's data, `Result` |
| `active_query.rs:119` `assert!(input_outputs.is_empty())` | an invalid state: `Spare` is the proof that a frame is clean | `Spare` made only by a completion that takes the edges (`mem::take`), so `begin` has nothing to assert |
| `fetched.rs:191-197` | compile-time size locks, evaluated when a kind is compiled | stay: they are compile errors, not panics |
| `specify.rs:137` `debug_assert_eq!` | an invalid state | the key of the running query is the frame's, so it is not passed in twice |

`ClaimGuard::drop`'s `thread::panicking()` is not a site of the engine's: it is a panic of the user's query body passing through, and
what the guard must do for the tasks that wait on the claim. It stays, and it is not a state the engine can be in on its own.

**Reclassified (2026-12-31, by the same rule): finding the round of a claimed key is a fallible question, not an invalid state.** A
key can be claimed on the path and have no round in the chain for three reasons that are all states of the world (it does not
recover; it recovers and has not made a round yet; another handle's claim), and the answer for the last-but-not-least case is
`Failed::cycle`, which is what `lesson::found` gives today. So `Local::round_under` and `InCycle::iterating` returning `Option` are
`Result`-shaped and need no brand; the earlier reading of them as the floor was mine, and the generative brand for a round is not
needed for this. What is an invalid state, and is to be designed away, is the two `Defect`s and the pair "the frame's heads" and "what
it depends on" (two writes that must agree). Order from here, each standing on nothing open:

1. The small sites of the table above (a thread's number is `NonZeroU32` all the way: done; `specify`'s two; `Spare`'s assert).
2. Heads and `Depends` become one value, written by one function that takes the token of the door a read went through.
   **Done (2026-12-31, `dba493e6`):** `Reach` (`Clear | Itself(heads) | Driven(driver, heads) | Both(driver, heads)`) is the frame's one
   state; only the rows of the standing write it, and a row that writes a fact writes the heads it implies (`Driven` and `Round` hold a
   `HeadKey`). Completion takes the fact and the heads together (`into_caught`). One transition is not a read: when a nested head completes
   and its fact says it depends on the query, `Caught::resolved` makes a participant a head too (found by two tests of
   `cycle_recovery_previous_result`, which the first version of `Reach` broke). What is left of the two `Defect`s: (a) a head (`Itself`,
   `Both`, or resolved) whose round holds no memo of it this lap (`Round::hit` is an `Option`); (b) a participant whose placement is
   `Outside` (`Placed`, made from the same `Option<&Round>` that the lookups used, so the two agree by construction and not by type).
   **(b) is gone (2026-12-31):** completion is a match on (`Placed`, `Caught`): under a round, a participant is given its `Outer`
   (`Outer::of(parent, driven)`, so the member's round is the one it runs under and no search is made), and a driven head has one; under
   none, nothing drives the query and what it read of rounds is its own, so the fact's driver is not looked at. The type split of
   `Round` by nesting that I proposed was not needed: the frame's state is untyped (frames are one stack of one type), so a typed `Top`
   would still have had the arms; the match on the placement that is already a value is total, and has no state it cannot give a meaning.
   **(a) is gone too (2026-12-31), and `Reason::Defect` with it.** It was a cross-check of two sources (the frame says it read its own
   round; the round holds the entry) that I first took to need a token that the frame carries, and so the arena. It needed neither: the two
   never decide the same question, because what the lap *started from* says who decides (`Last`). A head that holds the memo that a read of
   it is given as it is (`Last::Adopted`: the memo it carried in, which it holds; or, in the first lap, one that a round above left and that
   names the head, found by the rule that the read asks, `memo::adoptable`, asked of the same round) is a head when the body read it again
   (the frame's fact), and its seed is the memo it holds, so nothing is looked up. A head that holds none (`Last::Unseeded`) has no cycle
   until a reader puts the value to start from in the head's own round, so the round says, by its own entry and not the chain's: what a
   round above holds of the head, whether or not it names the head, is what a lap may start from and is not the round saying that this
   lap made a cycle (`tests/cycle_nested_head_above.rs`: `b` goes round with `c` in the first lap of `a` and not after, its memo is above
   in the laps after, and it runs once in each, as a member of `a`). The arm "a head with no memo"
   is then "not a head", and it is driven (a participant) or not (final). `resolved` is the fact's transition for `Adopted` only.
   **What was left of it, and what was done (2026-12-31):** (1) `Driven` is made only of a memo a round holds: `Driven::of(unsettled, head)`
   for a read of a head that was found (`Head::drives`) and `Round::put_own` for the owner's own writes (`Carried::put_in`,
   `put_initial`). `Round::drives()`, the unconditional mint, is gone. (2) `Reach::Itself` and `Both` hold the head's own `Driven`, so a
   frame's "I read my own round" carries the memo that says so, and `Caught::Head` gives `Placed::alone` its driver from the fact and not
   from the round. (3) `Caught::resolved` is not a separate transition any more: the completion asks once whether the body read the head
   (`is_head`) or the heads that it completed with name it, and gives that to `Last::seed`. (4) `Start` (`Carried | First{reused, above}`)
   is the one value that says what a lap runs from (`runs_from`) and what the reads of it compare with (`last`), where the loop built the
   two in two places from the same three sources. **Not done:** the cell (`Unseeded`, a fact of `Itself`, own round holds no entry) still
   finishes as final with the frame's heads dropped. With (1) and (2) a fact of `Itself` cannot be written with no memo behind it, but
   the entry it names is found again by the round's list, and the type does not say it is still there (the round's lifetime is not in the
   frame); that is the arena's (plan 4.0). `tests/cycle_nested_head_above.rs` does not pin the comparison: with `Start::last` made to
   always answer `Unseeded` it still passes, and `cycle_unchanged_nested`, `cycle_unchanged_nested_intertwined` and
   `cycle_nested_converge_early` fail; those are what pin it.
   *Currency of facts* needs no `admit`: a fact lives in a frame, which is made again for every lap, or in a memo that a read is given only
   if it is `Reusable`, which is the lap in its type, so an earlier lap's completion cannot be read in this one. That rests on those two
   facts, and whoever changes either revisits it. The first version of the slot (the chain's newest entry, any lap) disagreed with the
   body's fact 205 times in the cycle tests and failed 4, all with the entry in a round above and the body not reading the head: I first
   described that as an entry above that does not name the head, which was wrong (a nested head's memo does name it, as completed); it is
   an entry above and a body that did not read the head, and the existing nested tests (`converge_early`, `converges_never`) were what
   caught it, before there was a test that named it.
3. The three roles (`Free`, `Under`, `Owns`) and the doors, with `Driven` a unit.
4. Then the defects have nothing left to be, and `Provenance` (4.5).

The count of the table is of explicit sites (`panic!`, `expect`, `unwrap`, `assert!`, `unreachable!`, `Failed::defect`); an index or
a slice that can be out of range is not in it, and is not yet counted.

**Read for the small sites (2026-12-31):**

- `specify`'s "struct that is gone" was a **dropped proof**, and is kept now (done 2026-12-31): `specify_in` takes the `Made`, which gives
  the `SlotGuard` of its slot, and `specify_made` builds the `Keyed` at that guard (`Keyed::made`) with nothing opened again. The
  tracked-struct layer has panics by the same kind of design (`write_lock_taken`, `tag_names_no_slot`, "tracked struct is deleted,
  replaced, or write-locked"): they are L3's, outside the cycle path, and are to be counted when that layer is.
- `specify`'s "twice for the same key" is gone (done 2026-12-31): `Made` is the right to specify and is spent in specifying (not `Copy`,
  not `Clone`). `specify_in` takes it by value and gives back the `Slotted` of the struct, which is what is read of it after, and the
  callers hold that. The runtime check went with the state it guarded; `tests/compile-fail/a_struct_is_specified_once.rs` is the test.
  What the types do not give yet: a struct specified by two functions needs a second right.
- `active_query.rs:119`: it is in `seed_iteration`, called once, by `execute_query`, before the frame has read anything; the frame is
  from `Spare`, so the edges are empty. The state "seeded after a read" is representable because the guard is one type from push to pop.
  It is designed away by a state in the guard's type (`Fresh`, which seeds and is spent into the guard that runs), which is the same
  change as the role in the guard's type, and is to be done with it, not alone.

**The role and user code (2026-12-31, found reading `Session` and `Query` before building it):** a role as a type parameter of `Local` does
not survive the body of a query. User code is written against `Query<'s, 'b, 'q, Db, M>`, and the engine re-enters through it, so
anything that is to be known statically on the way back in has to be a parameter of `Query`, chosen by the macro. `M` (`Anyone` |
`By<F>`) is that, today, and is a ZST chosen by the macro for the function's signature. Two consequences, which change the plan above:

1. **`Fresh` and `Running` (`125fb520`) were right for the guard, because the guard never crosses user code.** The role is not like
   it.
2. **Whether a run owns the round that it runs under is a fact of its kind, not of the run.** Every run of a recovering kind goes
   through `execute_maybe_iterate`, which makes a round and runs under it, so the innermost round of a recovering kind's body *is its
   own*; a kind that does not recover runs under whatever round it was called under (or none), so the innermost round is never its
   own. So `Owns` is `C: Recovers`, known to the macro, and is the second ZST parameter of `Query` beside `M`. The reader of a head
   reads the innermost round through `Owns`'s door (`Mine`, with no `Option`: a recovering run has its round) and the rounds below
   through the other (`Driven`). In a kind that does not recover, "under a round or under none" is a runtime fact that two valid
   states answer, so its `Option` stays and is a valid state, not an alarm.

Not read yet: how `Queries::pick` and the `Run` the macro makes would carry the second parameter, and whether the engine's own
callbacks (`Cycle`, `cycle_initial`) are given a `Query` of the role of the kind that runs them.

### The exchanges, lined up from the bottom (2026-12-31; user: "if you build the exchanges from the bottom up, there is only one way it will work")

Each is *what is held* → *what is made of it*, by whom, and what it replaces. Have = built; Missing = to build, in this order.

| # | Exchange | Made by | State |
|---|---|---|---|
| 1 | the key's tag → `SlotGuard` (the slot is live) | the table | have; `Made`/`Resolved` must carry it so `specify` is given it and does not open the tag again |
| 2 | a key wanted → `Mark` (held) or `Cycled::{OnPath, Kept, Elsewhere}` | `Claims::take_up` | have; `OnPath`'s `Taking` stops naming a round |
| 3 | `Mark` + `Local` → `ClaimGuard` | `guarded` | have |
| 4 | `Spare` → `Fresh` (seeded) → `Running` | `push_query`, `start` | **done** (`125fb520`) |
| 5 | the kind + its `Local` → the placement: `Owns(&Round)` for a kind that recovers, `Under(&Round)` or `Outside` (valid answers of the call) for one that does not | the macro (the second parameter of `Query` beside `M`) and `execute_maybe_iterate` | **missing** |
| 6 | the placement + the key's tag → `Held::{Reusable, Earlier}`; none is the cycle's first read, answered by the kind's initial memo, put in the head's round (a `Result`: no round of that claim on the path is `Failed::cycle`) | `Round::newest`, `put_initial` | have |
| 7 | `Reusable` (or `Head`) + the door it came through → `Told::{Mine, Driven}`, units | the placement's two doors | **missing** (replaces `Driven{key}`) |
| 8 | the frame's cycle state, one value (heads together with how they were reached), advanced only by consuming a `Told` | `Frame::told` | **missing** (replaces `waiting.cycle_heads` + `Depends`, written in two places that must agree) |
| 9 | the frame's cycle state × the placement → `Final`, `Unfinished` (to put), or a head to settle | the completion | **missing**: a total match; the one combination it still allows is `Driven` with `Outside` (see below) |
| 10 | `MayPut` + the round + the drive (`Told`'s unit, kept as `Own`/`Holder`/`Outer`) → `Reusable` | `Round::put` | partly (`MayPut` have; the entry's `Option<Driven>` is to be the unit) |
| 11 | the heads' facts + the head's own completion → `Again`, `Converged`, `Nested` | `Anchored` | have; its `unknown` arm is the dropped fact of `enter` (fixed in `d098a39c`), and what is left is to be none |
| 12 | `Converged` → every member final | `Published`, `Ending` | have |

**What lining them up shows.** 5, 7, 8, 9 are one chain and each stands on the one before: the door needs the placement, the token
needs the door, the state needs the token, the completion needs the state. `Provenance` (4.5) and the removal of the two `Defect`s
stand on 9. Built from the top they could not be (that is what the stretch since `604272b0` was).

**The one combination 9 still allows**: a frame whose cycle state is `Driven` and whose placement is `Outside`. It cannot arise (a
`Reusable` comes from a round, and a `Local` with none has none to read), but the state and the placement are two fields that the
types do not tie. It is tied by making the *frame's state* come from the placement: an `Outside` run is started in a state that has
no variant that takes a heads, and a run under a round is started in one that does, so `told` exists only on the second; the
placement is chosen once, at the push (`Placed::of`), and the state is built from it there.

**Exchange 5, read (2026-12-31): the role cannot be a type that user code does not write.** `Query` derefs to `Session<'s, 'b, 'q, Db>`,
which holds the `Local` and is also what runs outside every query, and the body of a function is written against `Query<.., M>` with
`M` defaulted. A role parameter would have to be on `Session` and `Query` and reach every function that takes a `Local` (the read path
generic over it, and the hit path with it unless it is cut off where the role matters), and `PickQuery` would have to give a recovering
kind's body a `Query` of a type that the user did not write: either the role is erased at the signature (the lie, which is what makes
`Mine` and `Driven` wrong), or the user writes it. So the choice is the API's, which is the user's:

- (A) a function that recovers from cycles is given a query of its own type (`Query<.., M, Recovering>` or a distinct `Fixpoint` form,
  chosen by the macro from the `cycle_fn`/`cycle_initial` it carries), and `Local` and `Session` are parameterised by the role, which is a
  ZST: no bytes, the compiler chooses the door, and the read path is compiled for each role (to be measured);
- (B) the role is a unit enum in the frame, set by the one function that pushes a head's frame, and read by the door at a read of an
  unsettled memo (cold: only a cycle reads it). No bytes added to anything passed, no API change; the door is a match, not a type.

(A) is the user's own pattern and a breaking change that gives the caller a proof; (B) is a state, which the rule says is a missing
token, but is one that cannot be seen by the compiler through user code without (A).

### The role, narrowed (2026-12-31; user: tokens in the user's types are the goal, and the plain form of a recovering kind is refused)

The door (`Mine` | `Driven`) is chosen at one place only: `Fetched::read`, which only a read that starts in user code reaches
(`fetch`, `fetch_in`, from a `Query`, a `Session` or the plain `&db` form). Everything the engine does on its own (`enter`,
`maybe_changed_after`, `accumulated_*`) goes through `Fetched::learn`, which has no door. So the role is not a parameter of `Local`
(196 uses, and a trait object cannot be generic): it is a parameter of the **reader**, and the reader is a `Query` or the plain form.

- A kind that recovers owns its round, so it is written in the query form and its `Query` is `Query<.., Owns>`: a recovering function
  written plain, or written with the member role, is a compile error from the macro, and `PickQuery` has no impl for it.
- Every other kind, and every plain-form body, is a `Member`: it never owns a round, so the doors it can be told through are the ones
  that say *driven*: its `Reached` has no `Itself` state, and a member with heads has an outer by its type, so the participant `Defect`
  has no arm.
- An `Owns` read of its own round is `Itself` (it is its own head, so it names itself: inserted by the door, not searched for) or
  `Driven` (an entry that an outer head drove). Which of the two is a fact with two valid answers, decided by the claim's `Taking`
  that the entry was put with and the round's, which are tokens and not names.
- Read path generic over `R: Role` as a turbofish (`fetch::<R>`, `read_slot`, `read_missed`, `finish_read`, `Fetched::read`), so each
  role has its own copy of the cold read and the hit path stays one copy (to be measured with `claim_path`).

Order: (1) the role types, `Query`'s parameter, the kind's role, the macro's rejection, the 143 signatures; (2) `Reached<R>` with the
states the role has; (3) the door by role; (4) `Driven` loses its key; (5) the participant `Defect` goes.
