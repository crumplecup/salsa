# The regime shift: reusing what two configurations share

Written 2027-01-02 at `0e1002ea`, from the code and from the user's account of the phenomenon. Part of the tower plan (`tower.md`, machine E8, which this
document replaces and corrects). Read it with `CLAUDE.md`: every machine below is asked for its states, its tokens and its exchanges.

## 0. What a "flip" is, and what to call it

Cordial calls it a *flip*: a `cfg` flag (or a set of them) is turned on or off, and the program the analyzer sees is a different program. The flags do not
only add: some change a function for another architecture, so each setting is a Venn diagram against the last, **some of the code stays, some goes, and some is
added**. Salsa's default answer to a change of inputs is right in the small (anything that read a changed input is out of date) and ruinous in the large: a flag
that is turned and turned back makes every result that read it look changed, though the values are the ones it had. And the same diagram comes back when the
state is **persisted**: the next process starts from a file, and most of what the file holds is still the answer.

This is a Salsa phenomenon and not Cordial's, so the repository needs its own word. Proposed, and not yet used in the code (a rename is the user's call, and
`flip` stays in comments until then):

* a **regime**: the values of the inputs in force (for Cordial, one setting of the flags);
* a **shift**: the inputs are written to another regime's values, queries run, and they are written back (or stay);
* **Home** and **Away**: the regime before a shift and the one shifted to; a shelf is symmetric, so after a swap the names trade places.

(`variant` is taken: it means an enum arm of a supertype, and a kept result. `Configuration` is taken: it is the query trait.)

### The diagram

Between two regimes A and B every memo falls in one region:

| Region | What it is | Where it is when A is in force | When B is |
|---|---|---|---|
| **Shared** | read nothing the shift changed, or read only what it changed and back | the slot | the same slot |
| **A-only** | a result for A's values (the memo a query replaced when it ran for B) | the slot | the shelf |
| **B-only** | a result for B's values, or a key that only B makes | the shelf | the slot |
| **Doubtful** | an A-only result whose query made tracked structs: what it made may have had its fields changed by B | A-only if the fields came back as they were, else out of date | |
| (**Gone**) | a key whose owner no longer exists in either (a module a flag removed) | forgotten, not shelved | |

A **shelf** is the difference between the regimes (A-only on one side, B-only on the other) and never the whole state; a **swap** exchanges the shelf with the
slots' differing part and is its own inverse. What stays put is never touched. That is the reuse: the cost of a shift is the size of the diagram's crescents.

### Two ways to recognise a result, and why both

Revisions cannot say what is reusable, since a shift writes values back and the revision still moves. So reuse is recognised two ways:

* **by slot** (the shelf): exact, cheap, and **this process only**: a shelf holds allocations of this storage;
* **by value** (a kept result): the result is stored with a number for what each of its dependencies held when it ran (`Read`: fingerprints), and is **given
  back** when its query would otherwise run and every one holds that still. It survives into a later shift in this process and, saved, into the next process.

They answer different questions (which allocation, and which answer), have different lifetimes, and must not share a struct. They do today.

## 1. The state today, sorted by how long it lives

The one struct `Layers` (`function/layers.rs`) holds five lifetimes, and every one of its locks and flags is there to protect a boundary between them that the
types do not draw. Counts are from the code at this commit.

| State | Where | Type today | Lives | Defect |
|---|---|---|---|---|
| a window is open | `Zalsa.layer_recording`, `layer_started` | `bool` + `Revision` | record to end | one state in two fields; `layer_started` is stale when closed; a second `record` is silently the first |
| a window is open, per query | `Layers.recording` | `AtomicBool` ×N, a mirror | record to end | a flag copied into every function ingredient so that a query takes no lock when closed |
| memos replaced in the window | `delete::Log.recorded`, `.stale` | `Mutex<Option<Vec>>`, `Mutex<Vec>` | window | the `Option` *is* open/closed, a third copy; `stale` is the Doubtful region as a second vector |
| keys first made in the window | `Layers.recorded_created` | `Mutex<Vec>` | window | |
| what a result read, said while in force | `Layers.pending_variants` (+ `has_pending_variants`) | `Mutex<Map<Slot, Read>>` + `AtomicBool` | keep pass to the memo's displacement | a property of the memo kept in a map beside it, with a flag that says the map is non-empty |
| kept results | `IngredientImpl.variants` (+ `has_variants`) | `Mutex<Map<Slot, Vec<Kept>>>` | process, and saved | `Kept { held: Option, saved: Option, idle_since: Option, used: bool }`: three states and an age in four fields (S5 of the tower) |
| what a restored state holds of a kept result | `Layers.given_back` | `Mutex<Map<Slot, (Read, bytes)>>` | restore to the first match | the `Saved` state of a kept result in a second map |
| results diverted out of slots by a swap | `IngredientImpl.kept_inbox` | `Arc<Mutex<Vec<(Id, Read, DetachedMemo)>>>` | one swap | an out-parameter: a return value carried through a lock shared with every set |
| sets staged for the swap | `IngredientImpl.staged_slots` | `Mutex<Vec<MemoSlots<C>>>` | one `end` | an out-parameter of `layer_slots`, read back by `take_slots` |
| tracked structs a key's memo stopped making | `Layers.held` (+ `has_held`), slot `dormant` | `Mutex<Map<Slot, Vec<(Identity, Id)>>>`, `AtomicBool` on the slot | process, and saved | the slot's state (`Live`/`Dormant`) is a flag on the slot and an index beside it; **nothing ends custody**, only a filter at read for structs that are gone |
| fields a tracked struct had | tracked struct `kept`, `record_kept_fields`, `keep_fields_with(cloner)` | `Mutex`, `Option<cloner>` registered at run time | window, and swap | the opt-in is a value set by a call on the database and not a fact about the struct's type |
| a shelf | `MemoLayer { storage: Option<Nonce>, body: Arc<Mutex<LayerBody>> }` + `Zalsa.held_layers: Vec<Weak<Mutex<LayerBody>>>` | | until dropped | `None` storage = "an empty default layer"; the `Arc<Mutex>` exists so the root walk (`&Zalsa`) can see a body the host holds; a wrong-storage shelf is a runtime `Err`/`panic_any` |
| what one keep pass learned | `KeepPass { fingerprints: Mutex, nodes, reads, snapshots }` | | one pass | pass-owned caches shared by the pass's threads (E11) |

About 15 `Mutex` sites (4 in `Cold`, 2 in `delete::Log`, `Inbox`, `variants`, `staged_slots`, the shelf's body, the struct's, the pass's), 4 flag `AtomicBool`s and the slot's `dormant`, and `Kept`'s 3 `Option`s for one feature, in 9 files (`zalsa.rs`, `function.rs`, `function/{layers,delete,layer_slots,keep}.rs`,
`variants.rs`, `tracked_struct.rs`, `function/scalar_reads.rs`).

**The test that pins the behaviour** is `tests/salsa_memo_layer.rs` (a layer puts back the memo of a key nothing has read since; a maker whose struct the shift
left as it was is not run again by the swap, and one whose struct changed a field is; a foreign shelf is refused and handed back; swapping in and out keeps the
results), `tests/salsa_variants.rs` (given back across shifts and processes, by what was read), `tests/layered_interned.rs`, and
`tests/salsa_variant_lifetimes.rs`. They are the acceptance tests of every step below.

## 2. The separation: seven machines on three axes

The conflation is of **three axes**. *Scope* (window, regime, process, pass), *object* (memo, struct, field) and *key* (by slot, by value). A machine is one cell of
that grid with its own states. Each has one owner and is closed: what it needs from another arrives as a token, and it gives one back.

```
                         window            across shifts (process)       across processes
 memo, by slot           W Window +        S Shelf
                         D Fate
 memo, by value          (Said)            K Kept result                 K Kept::Saved / restore
 struct                                    C Custody                     C (the identity map is saved)
 field                   F FieldShelf      (exchanged with S)
 the diagram itself      P Partition (a pure function at `end`)
 the owners that left    X Forget (a separate `&mut` operation)
```

### W. The window (storage; `&mut` transitions only)

```
Closed ──record(&mut)──► Open{began} ──end(&mut, Recording)──► Closed        ; end gives a Shelf
```

*What the tests show of the host's use (read, not guessed).* The window is **not** a bracket around everything: `tests/salsa_variants.rs::a_restored_result_can_be_captured_as_a_variant` opens a
window, **swaps a shelf in while it is open**, rewinds the inputs, calls `keep_variants` **inside the window after the swap**, and only then ends it. And `restore` closes a window
(`zalsa.rs:801`, `layer_recording = false`). So the transitions are these, and the window and the shelf are **independent machines**, composed only at `end`:

| | `record` | `end` | `swap` | `keep_variants` | `restore` |
|---|---|---|---|---|---|
| **Closed** | Open | *a defect today* (no `began`: it takes whatever `layer_started` held last); **unwritable** in the design | legal | outside any window: not seen in the tests read | Closed |
| **Open** | no-op today; **unwritable** in the design | Closed, gives a Shelf | legal; the log is not touched | legal, and the usual place | discards the capture today; **unwritable** in the design |

*Tokens.* `Recording` (minted only by `record`, carries `began: Revision` and the storage's brand, consumed by `end`). *Today* the same fact is `layer_recording`, `layer_started`, N
`recording` flags and the `Option` of each log. *Design.* The phase is one enum field of `Zalsa` (`Window::Closed | Window::Open { began }`), written only under `&mut` and read by
queries under `&`: the hand-off from `&mut` to `&` is the synchronization, so **no atomic and no mirror**. A query asks `zalsa.window()` once and is given either nothing to do or a
`&Capture`. `record` while open is impossible to write (below), where today it is silently a no-op, which is a dropped proof.

*The token is a guard, so it cannot be lost.* The first draft of this section said a `Recording` dropped without `end` leaves the window open for good because a `Drop` has no `&mut Zalsa`: that was
giving up. A `Drop` has what it is *given*. `Recording<'a, Db>` **owns the two `&'a mut` that `record` took** (`&mut Db` and `&mut Outside<Db>`), so while the window is open nothing else can use
the database mutably, and everything legal in a window is a method of the guard: `.db()` (`&Db`, to ask and to clone handles for threads), `.parts()` (`(&mut Db, &mut Outside)`, to write inputs),
`.swap(shelf)`, `.keep_variants(..)`, `.end() -> Shelf`. Its `Drop` is the **abandon** transition, `Open → Closed(abandoned)`: it takes the exclusive boundary the way `end` does (cancelling and waiting for
other handles, the contract every write has), retires what was captured, and closes the window. Abandoning is *correct* (the captured memos were replaced in the ordinary way and are recomputed
on demand), only wasteful, so a host that forgets or unwinds through a panic loses reuse and nothing else. Three things follow by construction and are not checks: `end` on a closed window
cannot be written (no guard), a second `record` cannot be written (the first guard holds the `&mut`), and **a `restore` inside a window cannot be written** (it needs the `&mut Db` the guard
holds), which answers Q6 and removes a transition. Cost to the host: its code that runs inside a window goes through the guard. Whether Cordial's flow can is its list (§ 5, Q7).

### D. The fate of a displaced memo (a pure function, routing)

`retain_replaced_in_layers` decides, from two atomics and a map lookup, where a memo goes when a newer one replaces it. That is a value, and it is decided once:

```
Fate::of(&Window, Said?, makes_structs) ─►  Retire               (the memo is buried in the pool, swept at the exclusive boundary)
                                            Record(Plain)         (A-only: a result for the regime being left)
                                            Record(Doubtful)      (made structs: kept to be judged at `end`)
                                            Keep(Said(read))      (it was said while in force: a kept result)
```
*Exchange.* `(Displaced<M>, Fate) → Retired | Recorded | Kept`: consumed exactly once by construction; the comment "each branch consumes the memo once; no copied slot and flag
can accidentally give it to two retention paths" becomes the type. `Said` is taken from the memo's **sidecar cell** (below); a key first made in the window is the
`Fate::Created` arm (no displaced memo, recorded for the diagram).

### K. The kept result (by value; per key, across shifts and processes)

```
Said(read)  ──(the memo is displaced)──►  Held{read, memo}  ──save──►  Both{read, memo, bytes}
   ▲                                          │   ▲                         │
 keep_variants (in force)          age        ▼   │ decode                  ▼
                                          Idle{since}      Saved{bytes} ◄── restore
            Held | Both ──match(reads now)──► Given(memo)   (the memo goes back into its slot; the kept result is kept again as it is)
```
*Tokens.* `Said<'pass>` (minted only by a `KeepPass` that fingerprinted with the values in force; a fingerprint cannot be used outside its pass: **already true**, and
kept). `Kept` becomes **one enum**: `Saved | Held | Both`, with `Age::{Fresh, Idle{since}}` replacing `used` and `idle_since`. `given_back` (the `Saved`-only state in a second map) and
`pending_variants` (the `Said` state in a third) are phases of the same record, not separate tables. *The sidecar:* `Said` belongs to the memo in force, which readers hold by `&`, so
it cannot be written into the memo; it is a **second column over the same slots** whose cell goes `Vacant → Written(read) → Taken`, which is the wishing tree's pool cell (already
built, lock-free, no flag). `take_pending_read(id)` is a cell `take`. The `Mutex<Map>` for `variants` remains only if a key can hold several results (it can: "of_key: Vec<Kept>", one
per distinct read); that is a per-key small vector appended under the key's claim, read at the claim of the same key, so it is an **owned-by-the-claim** structure, not a shared one.

### S. The shelf (storage; `&mut` transitions only)

```
                 end(Recording) ─────────────────────► Shelf(B-only, stale, fields)   [host holds it]
 Shelf ──swap(&mut Zalsa)──► Shelf'        (slots and shelf exchange their differing parts; `swap ∘ swap = id`)
 Shelf ──swap(&mut Zalsa of another storage)──► Err(Foreign(Shelf))          ; today: a runtime check on `Option<Nonce>`
```
*Tokens.* `Shelf<Brand>`: its brand is the storage it came from, so **a foreign shelf is not representable** once the brand is generative (the session-scoped brand is proven in
`prototypes/brand` of commit `02f86875`; until then the runtime `Nonce` compare stays, and the `Option<Nonce>` does not: an empty shelf is `Option<Shelf>` on the host's side, and `Default` goes). The
`Partition` summary (§ P) is a field of the shelf, so the host is given how many memos moved.
*Custody of the body.* **There is nothing to share, and the first draft's ticket was a solution to a problem that no longer exists.** The body is an `Arc<Mutex<LayerBody>>` and the storage keeps `held_layers: Vec<Weak<..>>` so that "the root walk"
sees what the host holds (`zalsa.rs`'s and `MemoLayer`'s doc comments). **That walk was removed** in `1278e932` (`remove SalsaValue, Retained, Trace, Marker and the collection walk`): `held_layers` is only written and pruned
(`zalsa.rs:1569`, `:1571`), nothing reads it, and `Zalsa::trace_handles` named in the comment does not exist. Without a reader the shelf has one owner, the host, and it is a plain value: `MemoLayer { body: LayerBody }`, moved into `swap` and a new one moved out,
`into_body` a move and not a `mem::take` behind a lock. Nothing leaks and nothing is registered: a dropped shelf frees its memos, as any value does. **If a walk is ever restored** (the traced-memos idea in the log), the exchange is a
method on the shelf the *walker is handed* (`Shelf::trace(&self, &mut Tracer)`), and a host that holds a shelf passes it, which is a proof the host gives and not a registry the storage keeps: a shelf is held by someone, and whoever holds it says so.

### C. Custody of tracked structs (by key; across shifts and processes)

A struct a key's memo made under one regime and does not make under the other must keep its **identity** (same `Id`) the next time the first regime is in force, in this process or a later one.

```
 Live ──hold(key)──► Dormant{key, identity} ──reseed(run of key makes it again)──► Live
 Dormant ──(the struct is deleted elsewhere)──► Gone        (today: a filter at read, `held_of_key`, and the entry stays)
```
*Tokens.* `Slot<Live>`, `Slot<Dormant>` handles over the same cell (R2 of the tower: the slot's states are types and not the `dormant` flag), and a `Reseed` right like `ReuseRight` minted by the
identity's owner. The `held` map (key to identities) is the **key-side index** of the dormant slots and goes with the claim of that key (as K's vector does). **Found:** there is no
transition that ends custody: `hold` only adds, and a struct that no longer exists is filtered at read (`held_of_key`) while its entry stays. That is a missing transition, and the design supplies it: **custody ends with the
struct**. `Dormant` carries the key that holds it (`Dormant{key, identity}`), so the deletion of a dormant slot (the one place that knows it is being deleted and what state it was in) removes that entry from the key's index in the
same step, and the filter at read goes, because an entry can no longer outlive its struct. Two things end a dormant struct and both are transitions: a run of the key makes it again (`reseed`: back to `Live`, entry removed), or it is
deleted (`Gone`: entry removed). What is left to read (Q4) is only whether the existing deletion path can reach the key's index without a lock (it is under the key's claim, or at the exclusive boundary), not whether an ending exists.

### F. The field shelf (tracked-struct ingredient; window, and swap)

A struct's fields written during the window are kept in a shelf with the revision each was last written, and the fields the struct held before are put back, so a struct the shift did not change reads as
unchanged. `Off → Recording → Taken(fields) ⇄ Exchanged`, mirroring S. **Its opt-in is a value**: `keep_fields_over_layers::<S, F>()` on the database stores a `fn(&F) -> F` in the ingredient at run time. The
decision is a fact about the struct's **type** (a struct is layered or it is not), so it belongs to its `Configuration` (`type Shelved = Keeps<F> | Doesnt`), chosen in the macro attribute, and the `Option` and the
registration call go: the check moves to the cold boundary, the compile, and what runs is the version that owns the cloner. *Exchange.* `F` gives the `FieldVerdict` for each struct a maker made (`Unchanged | Changed`),
which P uses.

### P. The partition (a pure function at `end`)

`(Capture, began, FieldVerdicts, dependency facts) → { shared (untouched), shelved (B-only), doubtful resolved, emptied (B-only created keys) }`. Today this is the body of `end_memo_layer` (about 50 lines in `zalsa.rs`, `layer_slots`
on each ingredient, `made_structs_changed_after`, `depends_on_a_change_after` with a `tainted` cache that is pass-scoped and stays a local `&mut`). The exchange that matters is **Doubtful resolved by `FieldVerdict`**: a maker
the field shelf says is unchanged is A-only (put back); one it says changed is made out of date (`make_layer_stale`), which today is a `Vec` of `(index, ids)` carried in the body. The result is the only input to `Shelf`. Because it
is pure, it is the best-tested part: the cases of `tests/salsa_memo_layer.rs` are its table.

### X. Forget (separate `&mut` operations)

`forget_memos_for_inputs(ids)` and `forget_memos_changed_after(revision)` handle the fifth region and a regime that was flipped and flipped back: memos whose owner is gone, or whose value changed after a revision. They
return a count (`u64`). They are independent of the shelf and stay separate; the change is that they return a `Forgotten` value with the counts, for the host to report, and that they take the storage `&mut` like the rest.

## 3. The shift as a sequence of exchanges

```
 slots = Shared ∪ Home-only                                   storage: Closed
 record(&mut db, &mut outside)            ──────────►  Recording               storage: Open{began}
   write inputs to Away's values                          (Revision moves)
   queries run; each displaced memo  ──Fate──►  Recorded | Kept | Retired       (concurrent appends only; the one shared mutation)
   keep_variants(&db, &Recording, &pass)  ──►  Said cells written        (also legal after a swap in the window, as the restored-capture test does), Kept::Held made as memos are displaced
   write inputs back to Home's values
 end(&mut db, &mut outside, Recording)    ──────────►  Shelf(Away-only)        storage: Closed; slots = Shared ∪ Home-only
 swap(&mut db, &mut outside, Shelf)       ──────────►  Shelf(Home-only)        slots = Shared ∪ Away-only
 forget_…(&mut db, ..)                    ──────────►  Forgotten
 save / restore: Kept::{Both, Saved} and the Custody identity map cross; a Shelf does not
```
The host's three calls, `record`, `end`, `swap`, each **give a token and get one**: `record` gives nothing and gets `Recording`; `end` gives `Recording` and gets `Shelf`; `swap` gives `Shelf` and gets `Shelf`. Neither `end` without a `record` nor a `swap` of nothing is
writable, which today is a runtime `panic`/`Err` on a `Nonce` and a defaulted layer.

**Who is allowed (Lock Semantics).** The window's transitions are `&mut`: all other handles are cancelled and gone (`zalsa_mut`). During the window the only shared mutation is a **concurrent append** by queries that displace memos.
Everything else the locks guard is either a value returned through a lock (`staged_slots`, `kept_inbox`: returned instead), a phase mirrored into N places (the flags: one enum), or a map keyed by something the claim already
serializes (`variants`, `held`). The append is the one open choice (Q1): a lock-free append-only log in the ingredient (`boxcar`, a dependency already), or a per-session capture pushed once at the session's end (the cold boundary, so no
atomic in the query at all). Both remove every `Mutex` on the query path.

## 4. What this removes, and the order

Removed when done: `Layers` (all of it), `Cold` (4 `Mutex`es), `delete::Log`'s two `Mutex`es, `staged_slots`, `kept_inbox`, `variants`' lock (owned by the claim), `held_layers` and the `Arc<Mutex<LayerBody>>` (dead already), `layer_recording`,
`layer_started`, `MemoLayer.storage: Option<Nonce>`, the four `has_*` flags, `Kept`'s three `Option`s and `used`, the `cloner` `Option`, the `dormant` flag, and `swap_memo_layer`'s `panic_any`. Added: `Recording`, `Window`, `Fate`,
`Said` cell column, `Kept` enum, `Shelf<Brand>` (and the ticket), `Forgotten`, `FieldVerdict`.

Steps, each its own change with the tests above as its gate and one new test that states the guarantee first (the repro-first rule):

0. **The dead registry.** Delete `held_layers`, make `MemoLayer`'s body a plain value (no `Arc`, no `Mutex`, `into_body` a move), remove the two doc comments that describe a walk that is gone. Independent of everything below; the shelf tests are its gate.
1. **K: the `Kept` enum and `Age`** (no dependencies; S5 of the tower). Test: a kept result cannot be `Both` without bytes and a memo (type), a restored one decodes once.
2. **D: `Fate`** as the value `retain_replaced_in_layers` computes, with the three flags still its inputs. Test: each displaced memo reaches exactly one destination (counted over the shift tests).
3. **W: `Window` and the `Recording` guard**: one enum in `Zalsa`; `record` gives the guard that owns the two `&mut`, with `end`, `swap`, `keep_variants`, `db`, `parts` as its methods and abandon as its `Drop`. The per-ingredient `recording` flags become a read of the storage's window. Tests: `end` without `record`, a second `record`, and `restore` in a window do not compile (compile-fail); a guard dropped in the middle of a window (and by a panic) leaves a closed window and the results still right.
4. **Said as a sidecar column**, then `pending_variants` and `has_pending_variants` go. Test: the memo's read is taken once and a key with none is free of a lock.
5. **The capture** (Q1) replaces `recorded`, `stale`, `recorded_created`: one append-only log, the `Doubtful` arm inside it. `Layers`' remaining four flags go with it.
6. **S and P: `Shelf`** from `Partition`; `staged_slots` and `kept_inbox` become return values. (Step 0 has already made the body a plain value.)
7. **F: `Shelved` on the struct's `Configuration`** (macro attribute) and `FieldVerdict`.
8. **C: custody as slot states**, with the release question (Q4) answered first.
9. **The brand** on `Shelf`, when the generative brand is ported; `MemoLayerSwapError` goes.

Renames, if the user wants them (`MemoLayer` to `Shelf`, `record_memo_layer` to `begin_shift`, the module `layers` to `shift`), come last, as one change, with RA and Cordial in the same pin.

## 5. Open questions, and what was not read

* **Q1** the window's append: lock-free log in the ingredient, or a per-session capture merged at the session's end. Read first: the publish path (`publish_typed`, `Replaced::ToLayers`) to see whether `&mut Local` is in hand at the displacement.
* **Q2** *(resolved)* the shelf's body needs no sharing: the walk that wanted it is gone (step 0).
* **Q3** whether `keep_variants` takes `&Recording`. In every test read it runs inside a window (after a swap in the restored-capture test), so requiring the token is plausible, and then `Said` is minted from `&Recording` and a `KeepPass` together. It is not proven that no host calls it closed: grep the hosts before making it a requirement.
* **Q6** *(resolved by construction)* `restore` inside a window cannot be written once the window is a guard that holds the `&mut Db`. A shelf taken before a restore is still refused with `Foreign` (its brand changes), as `restored_storage_rejects_layers_from_its_previous_allocations` tests today on the nonce.
* **Q7** whether Cordial's flow can run inside a guard that owns its `&mut Db` and `&mut Outside` for the window. If it holds its database where two borrows are not available (behind a lock, in a struct that is also used meanwhile), the guard's methods are the seam to widen, not the guard to drop: the alternative that keeps the same guarantee is the closure form, `db.shifted(&mut outside, |shift| ..) -> (R, Shelf)`. Ask for the shape of the host's loop before building step 3.
* **Q4** *(the transition is designed, the access is to be read)* custody ends with the struct (§ C). Read first: the deletion path of a tracked struct (`deferred_deletions`, `delete` in `tracked_struct.rs`) for whether it holds the key's claim or runs at the exclusive boundary, so the index is reached without a lock.
* **Q5** the names (§ 0).
* **Not read this revision:** `take_replaced_struct_makers`, `depends_on_a_change_after`, `made_structs_changed_after`; `MemoSlotSet::swap`/`divert_kept` bodies; `keep_fields_with`'s and `exchange_fields`' bodies; `tests/layered_interned.rs` (interned keys' slots reused by a later revision: a lifetime interaction with R3 of the tower); how restore fills `given_back`; the save format of kept results. Each is read before its step; the design above is from the fields, the call sites, the doc comments and the tests, not from those bodies.
