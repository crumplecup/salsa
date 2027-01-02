# The watershed: change flows down when it happens, and the mouth reads what arrived

Designed 2027-01-01, from the user's water image, after `72ded5fe` (`Dependency`) and `a8a77ee7` (verdicts per handle). Nothing here is built. It is the
design for item 4 of the proofs-dropped list in `active-plan.md` and for what makes a memo's answer to "did my inputs change" *responsive*: the answer is
there when someone asks, because it was put there when the change happened.

## 1. The pattern

A pull asks at the mouth and walks uphill to find out. A watershed does the work where the rain falls: the event (a write) is the only thing that
moves, it moves **downhill, once, under exclusive access**, and it leaves a summary at every level below it. The reader at the mouth reads the
coarsest summary that can answer, and goes finer only when the coarse one cannot.

The tree already has one: `Runtime::report_tracked_write(&mut self, durability)` fills `revisions[1..=d]` at the write, and `last_changed_revision(&self)`
is a plain, total, lock-free read. There is no registry behind it, no `Option`, no cache, and no lock, because the write is `&mut` and every read is
`&`: Rust's own borrow rule is the proof that nobody reads while it flows. Restored sets are the same kind of question (did anything of these inputs
change after the revision the memo was verified at?) and are answered the other way: by number from a registry that can miss, by a walk over the
members, with a cache of what the walk found (`SetVerdicts`, `Known`). Every fallback and cache of the set check compensates for a pull.

| stratum | what it is | exists |
|---|---|---|
| **spring** | a write of an input field (`&mut`), the only event that moves | `Input::set_field`, `Database::synthetic_write` |
| **rill** | the change of one input leaf of a universe: a `Crest` at a position | new |
| **stream** | what any leaf of one universe last changed at: `latest` | new |
| **river** | what any input of a durability last changed at | `Runtime::revisions` |
| **mouth** | the check of a memo: `maybe_changed_after(since)` | `deep_verify_edges`, `set_changed_after` |

A **universe** is the list of edges an ingredient saved and that its sets are runs of positions in (`RestoredSet::universe`). A **leaf** is an
edge of the universe; it is an input field, a query, a field of a tracked struct, or the watermark (which is the river, named as an edge).

**Scope.** Only what is written under `&mut` can be pushed lock-free today: an input field. A query's answer and a tracked field's stamp change when a
query *runs*, under a claim, with `&self` and concurrent readers; pushing those is the same pattern at the claim holder's slot, and waits for floor 3
(slots owned by the claim holder). So the leaves of a set are of two kinds, and the design says so in a type: **pushed** (input field, watermark) and
**pulled** (query, tracked field).

## 2. What the current shape conflates

1. **What is known and how it is known.** `set_changed_after` answers for inputs by asking each input's own page (`maybe_changed_after` of the field), one
   leaf at a time, and keeps what it found in a cache that is valid for an epoch. The fact ("this leaf changed at revision r") is in the page from the
   moment of the write; the cache re-derives it at the mouth, per handle, per epoch.
2. **Order as a loop counter.** `for pass in 0..3` with `continue` on `edge_pass != pass` is a state machine written as an integer: inputs, then queries,
   then tracked fields. The comment says why (an input that changed must stop verification before a consumer locks an old tracked output). The
   classification (`is_function`, `is_field_of_tracked_struct`) is redone for every leaf of every check.
3. **Absent and changed.** An input leaf whose key names no input of this storage is `changed` (`VerifyResult::changed()` in `input_field.rs`): a
   *condition of the universe*, found again at every check.
4. **Three index spaces in one number.** `RestoredSetId` is one number over the sets of every ingredient (`base` per table), so a reader that holds the
   memo of ingredient A can ask for a set of ingredient B, and the door (`Zalsa::restored_set -> Option`) is where that would be caught. This is the
   per-ingredient id space of floor 3, in the registry.
5. **Restore is not a machine.** `stage_restore`/`commit_restore` take and give `Zalsa`, so a staged storage that is half decoded and one that is
   whole are the same type.

## 3. The machines

The processes are orthogonal, so each is its own machine with its own tokens (single-token mindset is the conflation above). For each: the value
semantics (what the thing is), the operational semantics (what may be done to it, and when), the states, and the exchanges.

### M1. The universe, from the file to the landscape (the headwater)

Value: the list of edges and the runs of each set. Operation: checked, then mapped, then only read.

States, as a type parameter of one value `Universe<S>`:

- `Saved`: as read from the file. Untrusted.
- `Checked`: `QueryEdge::check_saved` passed, and every run of every set is in range and ordered. *Mint:* `Universe<Saved>::check`. (Today
  this is the first half of `SavedSets::install`.)
- `Mapped`: in a registry, with its leaves classified and its crests made. *Mint:* `Universe<Checked>::map`, which takes the proof that the
  inputs of this storage are decoded (`Decoded<Inputs>`, below) because the crest of an input leaf is the revision that the input has *now*.

Exchanges:

| give | get |
|---|---|
| `Universe<Saved>` | `Universe<Checked>` (or the refusal, which is the typed error that exists) |
| `Universe<Checked>` + `&mut Landscape` + `Decoded<Inputs>` | `Mapped`: the `SavedSets` range (ids of its sets, as now), the `UniverseIx`, and the classification |

The classification is made once, here, and is a type: `Leaf::{Input(Crest-slot), Watermark, Query, Field, Absent}`.
`Absent` is an input leaf whose key names no input of the storage: permanently moved, and not a revision, so it is its own variant and not a crest
that is large. `Query` and `Field` are the pulled leaves, in the pass they belong to. The per-check `is_function`/`is_field_of_tracked_struct`
disappear, and with them the integer pass.

### M2. The spring: a write (the only event)

Value: the new revision and the field. Operation: one exchange that moves the change down every level it belongs to, before any reader exists.

- **Token `Exclusive`** (exists: `Database::zalsa_mut(&mut Outside)`): nobody reads. It is what licenses plain writes to every level below.
- **Token `CurrentRevision`** (exists, `zalsa.rs`: made only by `Zalsa::current_revision_of_storage`): the current revision of the storage that made
  it, consumed by every raise. A crest can only be raised to the present, never to a revision someone chose. (An earlier draft of this file
  named a new token `Now`. It was the same guarantee as `CurrentRevision`, found by reading down the stack; one token, not two.)
- **Token `Flowed`** (ZST): every level of this write was raised. *Mint:* `Landscape::write`, the only function that can produce it.

One function takes the level structures together, so a write that raises one and not another cannot be written:

```
Landscape::write(&mut self, key: LeafKey<Input>, durability: Durability, now: CurrentRevision) -> Flowed
    river:  revisions[1..=durability] := now            (as report_tracked_write)
    stream: for (universe, position) in by_key[key]:    universe.latest := now
    rill:   for (universe, position) in by_key[key]:    universe.crests[position].raise(now)
```

`Input::set_field` takes the `Landscape` (it takes `&mut Runtime` today), and returns `Flowed` along with what it returns now. That is the
exchange for the internal transition; for the user, the setter reports what it did (see §6).

`by_key` is one map from the key of an input field to its places in the universes (`(UniverseIx, position)` pairs). It is built in M1 and is the
**tributary**: the only thing a write looks up, once, whatever the number of universes. It is of the storage, so it is replaced with it.

### M3. The crest: a value that only rises

Value: a revision (and the position, for the event that names the edge). Operation: `raise(&mut self, now: Now)`, the only mutation. There is
no setter, no `max` that a caller can pass a revision to, and no way to lower one. This is a newtype with a private field, in the module that
owns `Landscape`. `Standing` is what a position holds: `Standing::{Raised(Crest), Absent}`.

Laws (by construction, each stated where it is made true):

- **L1, no half-flowed write.** `Landscape::write` is the only raiser, and `set_field` cannot be written without it.
- **L2, monotone.** `Crest` has `raise` only.
- **L3, coarse agrees with fine.** `universe.latest` is raised in the same function as a crest of the universe, and is never set otherwise, so
  `latest` is at least every crest. A reader that finds `latest <= since` may conclude for every position without looking at one.
- **L4, of one storage.** The landscape is a field of `Store` with the memos, the registry and the ingredients (they are facts about the data). It
  is swapped by `commit_restore` with them, in one `mem::swap`. A host choice (save shape, limits) is not, as found in `5b26b4cb`.
- **L5, absence is not a revision.** `Absent` is answered `Moved`, always, and is never raised or lowered.
- **L6, only inputs are pushed.** A `Crest` exists for input leaves and the classification has no way to make one for a query or a field.

### M4. The mouth: a check of a set, as a machine

Value: the set (runs in a universe) and `since`. Operation: coarse to fine, and the order of the pulled passes.

The answer is a type and not an `Option<QueryEdge>`:

```
enum Verdict<'v> { Unchanged(Certified<'v>), Moved(QueryEdge), Undecided(Pull) }
```

`Unchanged` carries `Certified` (exists, `certify.rs`: "the proof that everything a memo read was shown unchanged since it was verified, which only the
walk here makes"), so the watershed's unchanged verdict is the same proof the bulk certification gives, and a reader that is given one may treat it as the
other. `Undecided` is what the pushed levels cannot say: there are pulled leaves in the set, and `Pull` is the iterator over them, in pass order. Its type
moves through the passes, so the order is a fact of the types and no loop counter holds it:

- `Check<Pushed>`: river, then stream, then rill. No query is asked. *Exchange:* `Check<Pushed>` gives `Moved(edge)` (done: the input that changed stops
  verification before any consumer touches an old tracked output, which is the reason for the order) or `Check<Queries>`.
- `Check<Queries>`: the leaf queries of the set, each verified through its own memo (what a query says of itself is pushed up when it is verified,
  in its own `verified_at`/`changed_at`; the mouth reads that). It gives `Moved(edge)` or `Check<Fields>`.
- `Check<Fields>`: the tracked-field leaves, after the queries that may have re-created them. It gives `Moved(edge)` or `Unchanged`.

Coarse to fine inside `Check<Pushed>`: the watermark edge compares the river; `stream.latest <= since` ends the pushed check as `Unchanged`; otherwise
each run `[first, first+length)` of the set asks `crests.range(first..first+length)`, a `BTreeMap` of the positions that have a standing (an entry
is made at the headwater for a position whose input was written or is absent, and at a write for the rest), and the first standing above
`since`, or any `Absent`, is the moved edge `universe[position]`. The event for staleness (`stale_event`) gets the edge as now.

What goes: `SetVerdicts`, `Known`, `take_known`/`give_back`, the three-pass loop, the per-check classification, the per-handle epoch for sets. What stays:
the answer for pulled leaves, which is a walk, as it must be.

### M5. Restore as a machine, and the transfer

Value: a storage. The staged storage is today `Zalsa` in every state. The states:

- `Staged`: `stage_restore`'s result; ingredients copied, empty.
- `Decoded`: every ingredient has decoded its memos and inputs. The token is `Decoded<Inputs>` once the inputs are in, and `Decoded<All>` after the rest.
- `Sealed`: universes mapped (M1 `Mapped`), landscape whole, every decoded memo's input checked. *Mint:* the seal, which is what `Zalsa::check_decoded_memos`
  already is in everything but its return: it drains the `DecodedMemo` obligations (a `Vec` of what each decoded memo says of the input it reads) and
  returns `Result<(), RestoreStateError>`, so the proof that they were all checked is dropped at the door it was made at.

`commit_restore` accepts only `Sealed`. The order "inputs before the universes that name them" is then a type, and not a property of the order
ingredients happen to be listed in the file. (To read before this is built: whether the jars put inputs first in every database; if they do,
`seal` is a formality that the type still states, and if they do not, `seal` is where the mapping has to happen.)

The exchange gives the old storage back (as it does), with the scratch epoch ended (done in `a8a77ee7`).

## 4. The tokens, together

| token | guarantee | mint | carried by | what goes |
|---|---|---|---|---|
| `Exclusive` | nobody reads | `zalsa_mut(&mut Outside)` | the write call | nothing (exists) |
| `CurrentRevision` (exists) | the revision to raise to is the present | `Zalsa::current_revision_of_storage` | `Landscape::write`, `set_field` | callers choosing a revision, and a bare `Revision` stored in a record |
| `Crest` | only rises | `Landscape` | positions | `max` at call sites |
| `Flowed` | every level of this write was raised | `Landscape::write` | return of `set_field` | a write that raised some levels |
| `Universe<Checked>` | edges valid, runs in range and ordered | `Universe<Saved>::check` | install | re-checks |
| `Universe<Mapped>`/`UniverseIx` | leaves classified, crests made, `by_key` filled | `map` | registry | per-check classification |
| `Standing` | a leaf is raised or absent | `map`, `write` | positions | the conflation of absent with a large revision |
| `Check<Pushed/Queries/Fields>` | the passes before this one are done | each pass | the check | `for pass in 0..3` |
| `Verdict` (`Certified` inside) | unchanged (certified), moved at this edge, or the pulled leaves that remain | the mouth | verification | `Option<QueryEdge>` and the cache |
| `Decoded<Inputs>`, `Sealed` | inputs are in; the landscape is whole | restore | `commit_restore` | order by convention |

## 5. Totality, and what it does not give

The **answer** is total: a check of a set is `Verdict`, never a set that is not there. The pushed levels are read by a key the headwater made, and a
set edge's own runs are positions in a universe that the registry holds.

What the push does **not** do by itself is make `Zalsa::restored_set(id)` total. A set number in a memo is still a number at rest. What closes it is
what the conflation list says: the registry is **per ingredient**. The memo of ingredient `I` reads its set through `I`'s own table (`Bound<I>`,
which proves which), the table is immutable after the install that made it (a restore replaces ingredient and memos together, L4), and the only
way a number gets into a memo is `refer_to_saved`, which checks it against that table's count. The number is then a *local* index into a table that is
the memo's ingredient's, and the one door that decodes it (`Dependency::Set`) answers a number outside as `Verdict::Moved(Unresolvable)`, a variant
of the answer, in one place, so the six private fallbacks of the readers (`met_no_memo`, `?`, "taken as changed") go. The readers that need the
*members* (accumulator graph, contribution snapshot, scalar reads, the flattener) are save-side and accumulator-side; they ask the same door for
`Members`, and keep their conservative answer for `Unresolvable`.

What is not closed in the type: the local number in the edge word is still a number. A proof that survives the word needs the word to carry it (a
`Span` edge, `(first, length)` in the 12 bytes, with the universe being the ingredient's, has no registry and no number, and costs a memo as many words
as it has runs where it costs one now). That is a memory decision, to be measured at the RA-shaped restore, not decided here.

## 6. What the user sees

- **Setters report the write.** A setter finishes with `Written { revision, durability }`: the revision at which the write took effect and the levels it
  raised, which is what `Flowed` says, in values. Programs that schedule work on a write (an editor deciding what to re-check) get what the runtime knows.
- **`Verdict`'s `Moved(edge)` in the statistics event** says which input moved a restored memo, as `stale_event` does now, without the walk.
- **Restore reports the landscape**: the universes mapped, the input leaves that are `Absent` (an input the file's memos read and the file did not
  have), which today are found at the first check that reads them.

## 7. Measures the change should move

Census (per `tokens.md`): `Mutex` in `Store` 0 (done in `a8a77ee7`), `SetVerdicts` field of the handle gone, the `pass` loop gone, `Option` of `restored_set` in
the verification path gone, `expect`/`unwrap_or_default` in `sets_of` gone. Cost, later, and by one small bench and not the whole of RA: write cost
(one hash lookup), restore cost (one pass over the universes of the leaves), and the check of a set after one write (the crests' range query against
the walk that `set_position_scanned` counts).

## 8. What it stands on: the ledger, from the guarantee above to where it must come from below

(User, 2027-01-01: "the type safety pattern builds from the bottom up. Look at what guarantees we need above. Where do they come from below? What tokens
get dropped? Where do we pass plain values instead of proof exchanges? Those are our missing floor planks and support beams.") Each row was read in
the code; the evidence is the file it names.

| # | Guarantee the watershed needs | Where it must come from | What is there, and what is dropped | Plank |
|---|---|---|---|---|
| G1 | A write raised every level (field stamp, river, stream, rill) | the write exchange of the input record | `Input::set_field(&mut self, runtime: &mut Runtime, ..)` (`input.rs`) stores the field's revision, then calls `report_tracked_write` only `if durability != MIN`, by hand; `synthetic_write` is a second caller (`database.rs`). No token says all were done. | **P4**: the record machine's write for an input (M2, inputs first) returns the proof |
| G2 | The revision written is the present | `CurrentRevision` | `set_field` reads `runtime.current_revision()` as a bare `Revision` and stores it in `data.revisions[field]`; the token exists and is not asked for | **P4** (small; takes the existing token) |
| G3 | A leaf is, by its type, an input field, a tracked field, a query or the watermark, of this storage | the typed key, read back from the file through one door | `IngredientIndex<K>` is saved as a number and read back as `AnyKind` ("a kind is said of it by a check, once"); `admit_ingredient(number) -> Option<IngredientIndex>` is untyped; kind is recovered per check by `is_function()` and `is_field_of_tracked_struct`; an input key that names nothing is answered `changed` by an `Option` in `input_field.rs` | **P2**: typed keys and a kind-typed `admit` (M2, "keys, ids and the directory") |
| G4 | A set edge of a memo names a set of this ingredient, in range | the install, carried in the word | `SavedSets` (base, count) proves the range; `QueryEdge::set` puts a bare number in a sentinel ingredient; `Zalsa::restored_set(id) -> Option` re-asks at six readers | **P3**: typed words in the origin, and per-ingredient set tables (step 3's "the origin has to hold typed words"; per-ingredient id spaces) |
| G5 | An edge is read as what it is | the word | `Dependency` (`72ded5fe`) is computed from the sentinels `MAX_INDEX`/`MAX_INDEX - 1` at every read | **P3** (same) |
| G6 | The landscape is of the same storage as the memos and the registry | `Store` | `Store` bundles ingredients, runtime, pools, nonce, registry (`zalsa.rs`); `Decoding<'z>` holds `restored_dependency_sets: &mut Vec<..>` as a plain borrow | none: the landscape is one more field of `Store` and of `Decoding` |
| G7 | Every input is decoded and the river is known before a universe is mapped | the restore as a machine | `RestoreTransaction` holds `staged: Option<Zalsa>` (`None` is "aborted") and `next: usize` against `header.ingredients`: two states and a progress counter as plain values; the runtime's revisions are installed at `commit` (`deserialize_from`) **after** the segments, though `Frame::new(header.runtime.current_revision(), ..)` knows them before each; `check_decoded_memos` returns `Result<(), _>`; two doors (`try_deserialize`, `commit`) both end in `zalsa_commit_restore` | **P1**: the restore machine (audit item 4) |
| G8 | A leaf's change revision is a fact read from its record | the record | `Ingredient::field_changed_at(&self, zalsa, id) -> Option<Revision>` answers `None` for kinds that have no field: a capability by `Option` (the L2 problem); used by `certify` and the exclusive look | **P2** (a `Leaf<Input>` that has one) |
| G9 | A query leaf is verified at the current revision | verification's result | `VerifyResult::Unchanged { accumulated }` is a bare enum: the proof that the memo is now verified is dropped, and the next reader re-reads `verified_at`. `Certified`/`Shown` exist, in `certify.rs` only | **P5**: step 3 of the plan ("proofs are handed on", the typed engine, W7): `maybe_changed_after` gives a `Verified` |
| G10 | A tracked field's stamp is raised by the holder of its creator's claim | the record's publish | `slot.revisions[i]` is an atomic (`tracked_struct.rs`), stored in `update_fields` under the `WriteSlot` of `Protected`, which is an `UnsafeCell` | **P4** for tracked structs (M2): `publish` raises the field's crest as an atomic maximum, a word of the record |
| G11 | The unchanged verdict of a set is `Certified` | `certify` | `certify(&mut Zalsa) -> CertifyReport` runs at the exclusive point, bottom-up, and already answers `Dependency::Set` by `set_change`: the watershed's nearest relative, and the pull that the push makes cheap | **P6**, after P5 |
| G12 | Only someone with exclusive access pushes | the borrow | `zalsa_mut(&mut Outside)` gives `&mut Zalsa`; `Database::exclusive` gives an `Exclusive<'_>` ZST that the write does not take | none: `&mut` is the proof, and the write needs no second one |

**The tokens that are dropped, in the order the flow meets them** (the user's second question): `Frame`'s revision (known before the segments, installed after);
`check_decoded_memos`'s `()`; `SavedSets`'s range proof at the word; `IngredientIndex<K>`'s kind at the file; `CurrentRevision` at `set_field`;
`VerifyResult::Unchanged`'s verification at the caller; the exclusive right, which is consumed at `zalsa_mut` into a plain `&mut`.
**The plain values that stand for exchanges:** a bare `Revision` in a record; `&mut Runtime` in the write; `Option<Revision>` for "this leaf has a
field"; `Option<&Arc<RestoredSet>>` for "this number is a set"; `usize` for "how many segments of the file have been restored"; `Option<Zalsa>` for
"restoring or aborted".

## 9. Where it sits in the roadmap

The planks, bottom to top. The watershed is the last of them, and it is not built in parts above a plank that is missing: a stage built on the current
`set_field` or the current word would be rewritten when P2 to P4 land, and the partial it leaves (inputs pushed, the rest pulled, a stream with no
way to be mapped) is the compromise that the roadmap is there to avoid.

| Plank | What it is | Roadmap item it belongs to | Can be built now without rework |
|---|---|---|---|
| **P1** | The restore as a machine: `Staged → Decoded → Sealed`; the river installed first (it is in the header); `check_decoded_memos` gives `Sealed`; both doors reach `commit_restore` through the seal; what is restored is returned as a proof (audit item 4); `Universe<Saved> → Checked` split out of `SavedSets::install` | the ground floor, floor 1 (the restore) and audit item 4 | **yes**: it stands on the floor that is built (`restore::Frame`, `Persist`), and the watershed only adds a slot to the seal |
| **P2** | Typed keys: a key read back from the file is kind-typed by one door; a leaf is a type | M2, "Keys, ids and the directory"; floor 3 step (3) | no |
| **P3** | Typed words in the origin; per-ingredient set tables with local numbers | M1's "the origin holds typed words"; floor 3 per-ingredient id spaces | no |
| **P4** | The record machine's writes: an input's `set_field` and a tracked field's `publish` are exchanges that return what they raised | M2, inputs first, then tracked structs | no |
| **P5** | `maybe_changed_after` gives a proof, not a bare `VerifyResult` | step 3, W7 (the typed engine) | no (its own reading) |
| **P6** | Certification and the mouth share `Certified` | after P5 | no |
| **the watershed** | `Landscape`, `Universe<S>`, `Crest`, `Flowed`, `Verdict`, the passes | after P2 to P6 | no |

What can be done with no regard to the order, because it tests the behaviour and not the structure: **the failing tests of the design** (`tests/salsa_watershed.rs`:
a write of one input of a set answers `Moved` with that edge and no position scanned; a write outside the set leaves it unchanged with none scanned; an
absent leaf is moved; a restore replaces the landscape; an input that changed stops verification before a query leaf is verified; a write of the
river alone moves the watermark and no crest). They fail today for the right reason and state what every plank above is for.

## 10. To read before the planks that are not yet read

1. P1: the whole of `database.rs` restore (`try_deserialize`, `RestoreTransaction`, `DeserializeDatabase`), `Zalsa::decode_ingredient`, what the header carries
   (`runtime`, `pages`, `ingredients`), and why `deserialize_from(&mut header.runtime)` is at commit.
2. P2 to P4: `input/setter.rs` (the one caller of `set_field`), `tracked_struct.rs` `update_fields` and `Protected`, and the record machine's inputs-first cell.
3. The size of the fan-out of a write and the memory of `by_key` and the crests on the RA-shaped restore tests, when the planks are up.
4. Whether a tracked struct's field is ever written under `&mut` (the design says it is written under a claim).
