# Bachata: the type-safety plan, bottom up

Bachata is the name of this fork of salsa (branch `detached-handle`) and of the plan to make it hold its own invariants in types.
`TYPE_SAFETY_FOLLOWUPS.md` is the checklist of open items; this is the order they are done in and why.

## The principle

**Type-safe token exchange.** A guarantee is a type that only the code that establishes it can make; a function that needs the guarantee
takes the token; and code that needs a stronger guarantee exchanges tokens it holds for the one it needs (a borrow for a lease and the
others, a number for an `Index`, an `Index` for a `Held` or an `OtherIndex`). Guarantees compose by holding several tokens at once, and
a token's lifetime ends when its guarantee does, so nothing has to be put back or checked again.

The specific tokens, constructors and exchanges in this document are the current best design and are expected to change as the real
code pushes back. The principle is the part that does not. A step that fakes an absence (a placeholder, a hole, an `Option` that is
always `Some`) instead of exchanging tokens is not accepted.

## The rule of the order

The most useful guarantee is the lowest one that can be given, because every layer above reads through it: a check that the bottom
answers once is a check that nothing above has to repeat, and a panic that the bottom makes unrepresentable is one that every caller
stops being able to reach. So the work goes from the bottom of the stack up, and an item is judged by what it lets the layer above delete.

The trade that every step makes: **a check is paid once, at the cold boundary where a thing is made or adopted, and the hot path is given
a type that says it was paid.** A step is measured by where its checks went (instructions and cache misses on the hot path, and the
`benches/safety_census.py` and `benches/panic_inventory.py` counts), not by how many lines it adds. No step adds `unsafe` to save
instructions, and none is accepted that is slower on a path that is hot in a real program.

## The layers

| layer | what is there | state | what a type here lets the layer above delete |
|---|---|---|---|
| L0 identity | `IngredientIndex`, `Id`, `Bound`, the storage nonce | bare numbers; `lookup_ingredient` indexes a vec and panics (103 call sites), `lookup_function` expects | `lookup_*` panics, `assert_type`, `TypeId` compares, the "uninitialized" and "belongs to a different database" panics (23 sites of class identity) |
| L1 tables and slots | `Table`, pages, `SlotGuard<Sh>`, liveness (`CAN_BE_GONE`) | guards typed (`d08cb240`); `Table::guard` and `try_guard` still chosen by the caller | `Table::memos` without a generation, `acquire_read_lock` panic, the bound and presence checks of a plain fetch |
| L2 ingredient capabilities | `Ingredient` and its default-panic methods | 14 sites panic for a kind that lacks the capability | the panics, by sub-traits reached through typed accessors (`as_function` is the model) |
| L3 memos and columns | `Column<M, Sh>`, `Memo`, `ErasedColumn` | done (`f3287306`..`d08cb240`): the erased memo table is gone | what is left: the `Many` match panic, and the `unsafe` of `column.rs` (Miri at plan end) |
| L4 protocol | claim, blocked-on edge, query origin shape, ownership once | 19 + 8 + 9 panic sites | the claim and edge panics, by tokens that only the protocol mints |
| L5 sessions and boundaries | `Session`, `Branded`, restore, flatten | sessions typed; restore errors typed; `flatten::shared_set` panics | what is left at the edges |

## How a step is designed

No step is built from a speculative design. Each starts from evidence that exists before the design does:

1. **A repro**: an (ignored, failing) unit test that shows the defect on the current code. The design is the one that makes it pass.
2. **Reading the callers**: every site that the change touches is read and listed here, with what it assumes.
3. **A prototype** where a question is still open: in `prototypes/` (untracked, never committed), measured or compiled against the real
   types, until the open question has an answer. The answer goes into this document; the prototype stays out of git.
4. **Then the change**, with the repro passing and the census and instruction counts taken.

## Step 1: a registry that does not move, and a token for taking an ingredient out (L0)

**Found by reading** (`src/zalsa.rs`, `src/database.rs`, `src/zalsa/exclusive.rs`, `src/tracked_struct.rs`):

- Restore decodes an ingredient with `&mut dyn Ingredient` and `&mut Zalsa` at once, and the ingredient lives in the `Zalsa`, so it is
  taken out of `ingredients_vec` (`Vec::remove`) and put back (`Vec::insert`). It is a borrow-splitting workaround. There are four
  production sites (`database.rs` 959, 1262 and 1556; the exclusive restore) and several tests.
- While one is out, every ingredient after it is one position to the left. `lookup_ingredient` does not panic for those indices; it
  returns the neighbour. `assert_ingredient_elsewhere` (persistence only, a linear scan) and the hand-made arithmetic at
  `exclusive.rs:912` (`input - (input > query)`) exist to live with this.
- `replace_ingredient(index, ingredient)` takes the two apart: nothing says the ingredient is the one taken from that index, and
  nothing makes the put-back happen on an early return.
- A new ingredient's index is predicted before it exists (`insert_jar` passes `len` to `create_ingredients`) and asserted afterwards.

**The change to be tested, not yet built:**

- `take` leaves a placeholder (a zero-sized `Box<dyn Ingredient>`, which does not allocate) so that no position moves, and the hot
  `lookup_ingredient` stays a plain index with no `Option`.
- `take_ingredient` returns a `#[must_use]` `Taken` that carries its index, and `replace` takes only the `Taken`: an ingredient cannot
  be put back anywhere else, and the index is not an argument to get wrong.
- With positions fixed, the arithmetic at `exclusive.rs:912` and the scan in `assert_ingredient_elsewhere` have no reason to exist, and
  `assert_ingredient` is one address compare.

**Repros to write first** (each fails on the current code):

1. During a take, `lookup_ingredient` of an index above the taken one returns the ingredient of that index.
2. `replace` of an ingredient at the wrong index is not expressible.
3. A restore that fails while an ingredient is out leaves the registry whole (the ingredient is back, or the failure says it is not).

**Open questions, to be answered by reading and a prototype before the change:**

- ~~Does any caller, inside the window, look up the ingredient it holds (through `zalsa`)?~~ **Answered by a probe** (`prototypes/registry/
  probe-taken-lookup.patch`, untracked: a static that `take_ingredient` sets and `lookup_ingredient`, `lookup_ingredient_mut` and
  `try_lookup_ingredient` assert against): no. Across 178 tests (`--lib`, `persistence`, `persistence_restoring`, `memory-usage`,
  `layer_roots`) nothing asks for the taken ingredient while it is out. The sites that index `ingredients_vec` directly (`new_revision`,
  `evict_lru`) run outside the window. The one reader that does depend on the shift is `inspection.ingredient_at_position` with the hand
  arithmetic at `exclusive.rs:912`: with a hole it needs no arithmetic and finds the placeholder only for the taken index itself, which it
  compares by index and rejects. So reaching the placeholder is a bug in the caller, and the placeholder can say so.
- **What a placeholder would cost** (read, not prototyped): `Ingredient` has 21 required methods, so a placeholder `impl` is 21 stubs, each
  a panic or a made-up value. That is the L2 problem (panicking capability methods) added to fix L0, and it is the wrong trade.
- **What decode actually uses of `Zalsa`** (read from the `persistence` modules of `input`, `interned`, `function`, `tracked_struct`, and
  the shared `persistence::DeserializeIngredient`): `table()`, `chunk_plan_of`, `current_revision`, `has_accumulators`, and
  `return_save_flattener`. The `lookup_ingredient` calls in `function.rs` (2014, 2507, 2564) are `flat_of` and `flatten_memo`, the save
  side. With the probe above, that says decode never needs the registry.

**Correction, from a compile-driven prototype** (local branch `bachata-registry-prototype`, not pushed: decode takes a `DecodeEnv` that
forwards only what decode calls, and the compiler lists the rest). The footprint of decode on `Zalsa` is exactly: `table`, `table_mut`,
`nonce`, `current_revision`, `chunk_plan_of`, `store.restored_dependency_sets`, and `exclusive_memos()`. The first six are plain data. The
last reaches the registry: `restore_memo` (`exclusive.rs:894`) reads **one other ingredient**, the input struct at `input`
(`ingredient_at_position`, then `inspect_slot_matches(id)`), while the function ingredient is out. So the earlier statement that decode
never needs the registry is wrong; the probe only watched for the *taken* ingredient. What decode needs is **the registry minus the one
it holds**, and that is also the only reader that depends on the shift (the arithmetic at `:914`).

**What that does to the options**

- A view *without* the registry (the earlier "option C") does not work: decode reads other ingredients.
- A placeholder needs 21 stubs (L2's problem inside L0's fix): no.
- **Option D: split the registry around the held entry, with `split_at_mut`.** `Others { before, after }` over the same `Vec`, no `remove`
  and no `insert`; `Others::get(index)` is `None` for the held index (typed, and only on this cold path, so the hot `lookup_ingredient` is
  unchanged). The held ingredient is `&mut` from the middle. Positions never move; the arithmetic at `:914` and
  `assert_ingredient_elsewhere` have no reason to exist.
- What D still needs is the storage *without* the registry beside it: `&mut ingredient`, `Others`, and the rest of `Zalsa` at once. That
  is the real size of the change. `zalsa.rs` has 106 methods on `Zalsa`: 25 touch the registry (`lookup_*`, `ingredients`, `insert_jar`,
  `take`/`replace`, `new_revision`, `evict_lru`, ...) and 81 do not. A `Zalsa { registry, rest }` with `rest` carrying the 81 (and
  `Zalsa: Deref<Target = Rest>` so callers do not change) is mechanical but wide, and it moves the layout of the hot struct, so it is
  measured on `wide_queries` and the fetch bench before it is kept.
- D' (smaller): only what decode uses is in a `DecodeEnv` made from disjoint field borrows (`&mut Table`, the plan map, the nonce, the
  revision, the sets, and `Others`). That needs no `Rest` split, because the borrows are of named fields in one function body, but
  `restore_memo` and `Restoring` take what they now take through `ExclusiveMemos<'_>` (a wrapper of `&mut Zalsa`), which would have to
  be given the same fields.

**Next:** write the second repro (a failed decode leaves the registry whole), and prototype D' on the prototype branch: build the
`DecodeEnv` from disjoint fields and see whether `ExclusiveMemos::restore_memo` can run on it. If it can, the change is the size of the
five decoders plus `restore_memo`; if it cannot, D with the `Rest` split is the design and its cost is measured first.

## Step 1 as guarantees: ZSTs issued through private constructors

The method (the user's, for the whole plan): name each guarantee, make it a type that only the code that establishes it can make
(a private constructor, so holding one is the proof), and compose a guarantee by issuing the tokens it needs where it is needed.
Placeholders, holes and put-backs are dropped as concepts: they fake an absence, and the code then has to check it hit the fake. A
borrow split exchanges one borrow for several, and the borrow ending is the return.

| guarantee | type | issued by | what it removes |
|---|---|---|---|
| a number names an entry of this registry | `Index` | `Registry::push`, `Registry::admit` (the cold boundary for a number from outside) | the bare-number lookup |
| the registry only grows, so an `Index` stays valid | no way to shrink it | the type has no `remove` | `take`/`replace`, `assert_ingredient_elsewhere`, the shifted positions |
| this entry is exclusively held | `Lease` | `Registry::split` | the `remove` and `insert`, the put-back |
| the others are reachable, read-only, without the held one | `Others` | `Registry::split` | the arithmetic at `exclusive.rs:914` |
| this index is the held one | `Held` (a ZST, `classify` only) | `Others::classify` | the `None`, `Option` and `Taken` of the first cut |
| this index is not the held one | `OtherIndex<'o>` | `Others::classify` | the fallible lookup of another entry |
| the new entry has the index it was built for | `push` hands the index to the builder | `Registry::push` | the predicted-then-asserted index of `insert_jar` (a check remains until step 2) |

**Prototyped** (`prototypes/registry/registry.rs`, untracked; `rustc --test` into `target/`): the positions test (the step 1 repro:
every other index finds its own ingredient while one is held), the held index as a `match` arm, the registry whole when the borrows
end, and an outside number admitted once or refused. **Compile-fail, checked by hand with `rustc`**: a plain `Index` cannot be looked
up in `Others` (E0308); `Held`, `OtherIndex` and `Index` cannot be forged (E0423); the registry cannot be used while the lease lives
(E0502).

**What the prototype does not settle**, to be answered against the real `Zalsa`:
- The three borrows (lease, `Others`, and the rest of the storage) at once. `Registry::split` is a field-split; the rest of `Zalsa` has
  to be borrowable beside it: D' (disjoint fields in one function) or D (`Zalsa { registry, rest }`).
- `Index` is not branded to a registry: an `Index` of another database indexes out of bounds. That is step 2 (a nonce brand like
  `Bound`'s), and `get` is infallible only after it.
- Real `Ingredient` has no `index()` that a builder can be trusted with; `push` still asserts what the builder returned.

## Found while building step 1 for real (prototype branch, local)

Writing `Registry::split` and a `Decoding` made of disjoint fields went through until `restore_memo`, which has to ask the input struct's
ingredient `inspect_slot_matches(inspection, id)`. The token it demands, `IngredientInspection`, is a `Copy` wrapper of the **whole**
`&Zalsa` (through `MemoInspection`), and its guarantee is "no slot of this storage is reused while this lives". But the `inspect_*`
methods read only `inspection.storage().table()`, and `Value::inspected_id` in `interned.rs` is an `unsafe` whose justification is that
token's documentation. So:

- The guarantee is a property of the **table**, and the token is made of the whole storage, so only a holder of the whole storage can
  have one. A decode that holds disjoint fields cannot, and that is why it fell back to `&mut Zalsa` in the first place.
- The fix is the same exchange as everywhere else: a narrower token, `SlotsStable<'a>` (it holds `&'a Table` and says no slot is reused),
  issued by `MemoInspection` (as now) and by `Decoding` (the restore holds the storage exclusively), and `inspect_*` take it instead of
  the whole inspection. `inspected_id`'s `unsafe` then rests on a type, not a paragraph.
- It generalises: any token that is a whole-`Zalsa` wrapper with a narrow guarantee blocks the field-wise borrows that composition needs.
  Candidates to look for: `ExclusiveMemos`, `MemoInspection`, `CurrentRevision` (already narrow: a `Revision`).

So the order inside step 1 is: (a) the narrow `SlotsStable` token and `inspect_*` taking it; (b) `Registry` with `split`; (c) `Decoding`
from disjoint fields, with `restore_memo` moved onto it; (d) delete `take`/`replace`, the arithmetic and the elsewhere-scan.
Prototype state is on local branch `bachata-registry-prototype` (not pushed; it does not compile yet).

**Step 1 is done** (`b30daf05`: `SlotsStable`; `722c45b5`: `Registry`, `Lease`, `Others`, `Decoding`; the shifted-lookup repro passes, the
cached fetch is unchanged at 180.03 / 242.03 instructions, no new `unsafe`, panic inventory +1: the `expect` in `Registry::split`).

## Step 2: what an index is guaranteed to be (L0), re-aimed by reading

**Found by reading** (every `IngredientIndex::new` in `src`, and the seven `lookup_function` callers):

- **Where bare numbers come from.** `insert_jar` (the registry's own count), the table's pages (the owning ingredient stamped its index when
  it allocated the page), and the **restore and inspection boundaries**: `restore_memo`, `restore_ingredient_index`, the edge decoder in
  `zalsa_local.rs`, the exclusive inspections. Everything else copies an index an ingredient already held. So the bare-number problem is a
  cold-boundary problem, and the cold boundaries already check (`restore_ingredient_index`, `try_lookup_ingredient`): the work is making
  the result of the check a type, not adding checks.
- **A storage brand buys little in practice.** Databases of one schema register the same jars in the same order, so an index of one is the
  same kind of ingredient in another; confusion across storages needs different schemas. What an index can be wrong about is **its kind**,
  not its storage. This reorders the candidates: the kind comes first, the storage brand later and only if something needs it.
- **The kind is where the panics are.** `lookup_function` has seven callers (`maybe_changed_after.rs:890`, `execute.rs` 1403, 1458, 1628,
  1650, 1690, and `sync.rs:457`), all fed the index of a **cycle head** or a **lock owner**. Those are made where a function query runs,
  so the kind is known at the place of making; it is lost by being a plain `DatabaseKeyIndex` afterwards, and `expect`ed back at the use.
- **But cycle heads are persisted.** `CycleHeads` is a field of `QueryRevisions`, which is serialized and deserialized. A head restored
  from a state is a bare key again, so a typed `FunctionKey` has to be made at the restore boundary by checking the kind there.

**The composition this suggests** (not yet built): `FunctionKey` is a `DatabaseKeyIndex` that is known to be of a function ingredient. It
is made by the function ingredient (`database_key_index(id)`, authoritative) and by restore, where `Decoding` already knows what is
needed: the held ingredient is a function by construction, and any other index is `Others::get(..)` plus `as_function()`. `lookup_function`
then takes a `FunctionKey` and cannot fail, its `expect` is gone, and the seven callers are given the kind by the type they already hold.

**Open, to be answered before any design** (repro first):
1. Does a restored state whose memo has a cycle head naming a non-function ingredient get rejected at restore, or does it panic later at
   verify or execute? (Write the test that restores it; if it panics, that is the repro, and it is an *external data* panic, pillar 6.)
2. Are provisional memos with heads ever saved, or only final ones? If heads are only ever empty in a saved memo, the persisted field is
   dead weight and the typed key is needed only in memory, which is a smaller change.
3. `CycleHead` derives `Serialize`/`Deserialize` with no context, while the kind check needs the registry: a raw persisted head and a
   typed head, converted in `restore_memo` where `Decoding` is held, or a `DeserializeSeed` that carries the check. Which one costs less
   of the memo's format?

### Step 2, redone at the level of the guarantees (prototype `prototypes/registry/kinds.rs`)

The questions above chased individual panics. The design question is which guarantees at L0 compose upward, so here they are, and the
three open questions become "which boundary mints it":

| guarantee | type | issued by |
|---|---|---|
| a number names an entry | `Index<Any>` | `Registry::admit`, cold, for a number from outside |
| the entry is of kind K | `Index<K>` (`K` sealed: `Function`, `Struct`, ...) | the registrant of K (it knows), or `Registry::narrow::<K>`, cold |
| a key of a function | `Key<Function>` (an `Index<Function>` and an `Id`) | `Index<Function>::key(id)` |
| a function ingredient, no kind check | `&dyn FunctionLike` | `Registry::function(Index<Function>)` |

`Index<K>` is a `u32` with a `PhantomData<fn() -> K>`: the same four bytes, `Copy`, `erase()` is free, and the way back is one cold
check. Hot code that holds an `Index<Function>` or a `Key<Function>` (cycle heads, lock owners, the seven `lookup_function` callers) does
no kind check and has no `expect`.

**Checked in the prototype:** a function key finds its function without a check; sizes are as today's (`Index` 4 bytes); a number from
outside is admitted, then narrowed once, and the wrong kind is `None`. **Must not compile, and does not:** a struct index as a function
index; an erased index where a function index is needed; forging an `Index`; making a function key from a struct index; a function key as
a struct key.

**What it does not yet remove.** `Registry::function` still has a `match` whose other arm is `unreachable!`: no value of the type can
reach it, but it is a written panic and a branch. Removing it takes typed storage per kind (the function ingredients in a vector of their
own, indexed by their local number), which is the same move the typed memo columns made, and changes the hot lookup, so it is measured
before it is chosen. Until then the arm is the honest cost, and it is no worse than today's `as_function()` returning `Option`.

**Performance:** neutral by construction for the types (no size or layout change). The lookup keeps its bounds check; the kind check
moves from every use to the boundary that mints the index.

**Where it composes upward:** L1 (a page stamps an `Index<Struct>`, so `Table::guard` can drop the `TypeId` assert of pillar 7), L2
(capabilities are reached through the kind: `Index<Function>` has memo methods, `Index<Struct>` does not, so the default panicking
methods of `Ingredient` are not reachable), L4 (a cycle head is a `Key<Function>`).

**Done** (`7e64a9a9`, one commit instead of two: the typed key could not be built without the typed index). `IngredientIndex<K>` and
`DatabaseKeyIndex<K>` carry a sealed kind (`AnyKind`, `Function`) and are the same size as before; the erased form stays where any
ingredient is held. The only mint of `IngredientIndex<Function>` is the function ingredient's constructor. `CycleHead`, `CycleHeads`,
`ActiveQuery`, `push_query`, the sync table, lock transfer and `lookup_function` take function keys. Open question 2 is answered: a saved
memo is final and a final memo has no heads, so saved heads are an empty sequence (bytes unchanged) and a non-empty one is a typed error.
Fetch hit instructions unchanged (180.03 default, 242.03 persistence); no new unsafe; focused tests, 7 clippy sets and fmt pass.

**Left from step 2:** `lookup_function` still has one `expect` (an index that is a function but whose slot is not). Removing it needs
per-kind storage in the registry, which is a layout change to measure before choosing.

## L1, L2 and L4 read after step 2 (no code changed)

Read before designing, as the rule of the order asks. What the callers say:

- **Liveness (L1).** The infallible guard (`Zalsa::guard_for`) is called from `memo_slot` by about 25 sites; the stale-aware one
  (`try_guard_for`) by exactly one, `maybe_changed_after`, behind `KEY_CAN_BE_STALE`. Every other caller holds a key that is live by a
  proof that is not a value in salsa's types: the `'db` of the tracked struct handle the user passed (a struct is deleted only under
  `&mut`), or the key of the query that is running. So the missing contract is real, but its proof is made at the macro boundary
  (`setup_tracked_fn` hands `fetch` a bare `Id`), and a token for it means `fetch` takes a typed struct id instead of `Id`. That is the
  `Id<S>` question of step 2's "where it composes upward", not a change to the guard. The session path already has the typed form
  (`fetch_in` takes the guard the session found). Note what a typed struct id would *not* prove: an id of a handle of database X
  used in database Y names Y's page at that position, whose slot type can differ, so `assert_type` is what keeps that sound today. Removing
  it needs the id branded by its storage, the brand step 2's reading judged to buy little elsewhere; here it would buy a check and an `unsafe`
  obligation's worth of soundness, so it is a deliberate trade, not a free one.
- **Capabilities (L2).** The 14 default-panic methods are reached through `lookup_ingredient(..).as_function()` or an output edge. A
  sub-trait moves the panic to an `Option` that is then unwrapped, unless the index is itself the proof, and step 2 made it so only for
  function keys. What remains is the `expect` in `lookup_function`: it is true by the mint (only the function constructor makes an
  `IngredientIndex<Function>`, the registry checks the index, `insert_jar`). Removing it needs a function-only storage with its own ordinal,
  which changes the layout of every key; not worth it for 7 cold call sites. It stays, documented.
- **Protocol (L4).** The claim panics are `find_mut(hash, key == self.key_index).expect("claimed once")`: a lookup that must succeed because
  the `ClaimGuard` exists. A type removes it only if the guard holds a stable handle to its entry (a slab slot instead of a hash probe),
  which is a data-structure change with its own measurement, not a token. The dependency-graph `unwrap`s are the same shape.

### Correction: every one of these is a token exchange; what differs is what the token must carry

The paragraph above reasoned about sites. The design is token passing, so the question for each is what the token has to *carry* so that
the check has nothing left to do:

- **Claim (L4).** `ClaimGuard` is the token, but it carries the *key*, so every use re-finds its entry by hash probe and `expect`s it. A
  token that carries the entry removes the probe and the five `expect`s together. Entries cannot be held by reference while they live in a
  `HashTable` behind a mutex, and a slab with a hash index only moves the fallible probe to the index removal. What does carry an entry is a
  *cell at the slot of the struct*: the claim state of `(query, struct)` stored beside the memo pointer in the column, which is already
  address-stable, already touched by the fetch that is about to claim, and already addressed by the `TypedSlot` in hand. Then `try_claim`
  takes the cell, the guard holds `&ClaimCell`, release and transfer touch it with no lookup, and nothing can be "claimed twice" in a way
  that needs a panic. Costs to measure first: +8 bytes per memo slot (storage, which is cheap), the cell's generation check for a stale
  tracked-struct key (the cell stores the full key, since slot reuse changes the generation), and the shard mutex that still couples a
  state change to the dependency graph's edge. Repro first: a micro-bench of cold claim/release in callgrind, hash table against cell.
- **Liveness (L1).** The token is `Live<'db, S>`: minted from the `'db` handle, from `try_guard_for` succeeding, and from the running
  query's frame; consumed by the infallible guard, which then exists only on that token. The read lock stays (it is synchronization, not a
  check), but the *caller's claim* that the id is live becomes a value.
- **Capability and function index (L2).** The token is the typed index, which exists; what it cannot carry is that the registry slot holds
  that kind, which needs the kind in the storage (an entry enum per kind), cheap on the cold paths that use it.

## Step 3: liveness and claims as tokens (L1, L4), done

The pattern applied twice, each time starting from what a caller *has* and making the check take it as an argument.

**Liveness** (`671ad9a8`, then `ec579a3d`). The missing contract was "this id names a slot that is not gone", which every caller of a memo
read assumed. The proof already existed as a value: a `SlotGuard` is made only by the slot's own protocol (the read lock, the validation),
so holding one says the struct is live. What was missing was gating its mint. `SalsaStructInDb::Fate` (`Immortal` for inputs and interned
values, `Mortal` for tracked structs, joined for a supertype) says whether an id of the kind can be stale; `Fate::open` gives the guard
for a kind that is never gone and the checked one for a kind that can be; `Zalsa::guard_of_live` (the infallible mint) is named for what
it trusts and is reached only from `fetch` (the handle is the proof) and the session door. Everything that writes a memo (`insert_memo`,
`matching_variant`, the poison guard) takes the `TypedSlot` of the running query. A key from a dependency, an output or a cycle head
that names a gone struct now reads as no memo, where it panicked. No flag is branched on any more (`KEY_CAN_BE_STALE` is gone).

**Claims** (`87d7e98`). The missing contract was "an entry exists for this claim while its guard does". The guard carried the key, so
every release re-found the entry by probe and `expect`ed it. It now carries the *cell*: the claim state is a word in the column page
beside the memo pointer, readable only through `SyncGuard` (the lock of the shard of its key), so the guard is the proof that cells are
not raced. A cell exists only for a key whose slot could be opened, so a gone struct cannot reach a claim: the liveness token composes
into the claim token. Threads are named by `ThreadNo` because a cell holds a number.

| | before | after |
|---|---|---|
| `claim_path`, default | 2503.9 | 2385.8 (-4.7%) |
| `claim_path`, persistence | 2826.3 | 2742.2 (-3.0%) |
| `fetch_path` hit, default / persistence | 180.03 / 242.03 | 180.03 / 242.03 |
| unsafe (block, fn, trait, impl) | 136, 35, 5, 24 | 136, 35, 5, 24 |
| `expect` / explicit panic / `debug_assert` | 57 / 62 / 44 | 53 / 64 / 48 |

Costs: a column page doubles (8 bytes of claim per slot, 16 KiB for 1024 slots), which is storage and not on the fetch path; the column
pages are not yet in memory accounting. The two added explicit panics are cold and named (`too_many_threads`, a detached handle of a gone
struct); the five `claimed once` expects are `debug_assert`s on what the guard's own cell holds.

**What this composes into next.** `Live` is now what a claim, a memo write and an output validation all take, so the same guard can
carry the *dependency graph's* proof (the 14 `unwrap`s of `dependency_graph.rs` are map lookups for a blocked thread and a transferred
query, which a `Blocked` token minted by `block` and consumed by unblock would carry), and the `Mortal` fate is the place where a
fetch of a tracked-struct query would take a `Handle` instead of a bare `Id`.

## Step 3, continued: panics that a caller can reach are typed errors

The rule that came out of review: a panic is either reachable from caller state (then it is a typed error at the cold door), or it is
salsa's own protocol (then a token makes it unrepresentable, and what is left is a `debug_assert`), or it is neither (then it is a named
cold failure of a design that cannot run out). Done: `attach` and `to_db` return `AttachError` / `OtherStorage` (one byte, in
`error_sizes.rs`); `ThreadNo` is given back when its thread ends, so there is no counter to exhaust; the dependency graph has no
`unwrap`/`expect` (its map mirrors say so once, in `forget_dependent`, and `transfer_lock` returns `NewOwnerNotBlocked`, which the
claim guard turns into one cold give-up because it runs in a drop).

**`adopt` (done).** The missing contract was "this id is a slot of this kind in this storage". The kind says which slot types are its
own (`Shape::holds_slot_type`; a supertype's `is_slot_type` is any of its variants'), the table answers for the id without trusting it,
and `adopt` returns `UnknownStruct` at the door; a struct that a macro has just made goes through `adopt_made_slot`, which needs no
look. Checking and then asking for the guard looked at the page twice and cost +18 instructions per adopt (`benches/door.rs`: 46.0 -> 64.0 with
`detach`). The missing token was the page itself: `Table::guard_if_of` looks once and mints the guard from what it found, through the
same `lock_checked` as the panicking guard, which brings it to 44.5 (-3.3% against the door that panicked). A type-safety change that
costs instructions has a token missing; the cost is the measure of where.

## Step 4: what is left after the cheap tier (census at `ec579a3d`..HEAD)

Unsafe is unchanged (136 blocks, 35 fns, 5 traits, 24 impls; the lock block moved into `lock_checked`). Panic census from `807cb9ca`:
`unwrap` 28 -> 21, `expect` 57 -> 51, `assert` 50 -> 48, `debug_assert` 44 -> 51, explicit 62 -> 62. Also done: `Resettable` view
replaces the `requires_reset`/`reset` pair that panicked if they disagreed.

What remains, and what each needs (none is a one-site token; each is a decision):

- **Plain `fetch` trusts a handle** (`guard_of_live`, and the page-type assert in `Table::guard` on every fetch). Removing both needs the
  struct id branded by its storage, or the handle carrying its guard; the session path already does the latter (`fetch_in`).
- **Output hooks** (`mark_validated_output`, `remove_stale_output`) panic for a kind without outputs. The edge would carry the kind of its
  target (`DatabaseKeyIndex<OutputKind>`, minted by the tracked-struct and `specify` constructors, validated when a saved edge is
  restored), which changes the packed edge.
- **`ErasedMemo::downcast`** (done). The column an ingredient reads is its own, so its memo is read as `&Memo<C>` (`memo_of`,
  `memo_at`, `MemoReader::get_of`; the cold re-execute re-reads the typed slot it holds under the claim). Persistence_gain: -0.18% to
  +0.01%, save +7 instructions of 149 M.
- **Setters** panic on a frozen (`NEVER_CHANGE`) field: reachable from user code, and typed only by changing the `to` / `set_x` API, which
  every consumer of the fork calls. That is a decision about the public surface, not a refactor.
- **`specify`** panics for misuse outside a tracked function or on a struct not created by it: the typed form is a `specify` that takes the
  `Query` of the running function.

## The plan: pillars, waves, exit criteria (census at `78b34b53`)

Census now: 142 `unsafe {` blocks and 64 `unsafe impl`; 159 panic sites, none unclassified (wave 0 done): 26 storage brand, 24
`keep:misuse`, 21 `keep:internal`, 16 external (file formats), 15 `keep:limit`, 14 `keep:poison` (const asserts), 9 once, 8 typed
ingredient index, 8 origin shape, 6 claim, 4 liveness, 3 typed map, 2 persist capability, 2 ingredient capability, 1 shard.
Unsafe by file: `interned` 37, `table` 34, `trace` 32, `zalsa_local` 30,
`salsa_value` 19, `views` 11, `function/delete` 11, `tracked_struct` 9, `zalsa` 8, `column` 8.

Every item below is one missing contract, one ZST that proves it, one gate that is the only way to make the ZST, and the checks and
panics that the ZST lets us delete from the inner path. Cost rule: instructions neutral or better; a regression means a token is missing.

### Pillars

| # | Pillar | Missing contract | Token (gate) | Removes | Needs | State |
|---|--------|------------------|--------------|---------|-------|-------|
| 1 | Identity | this id, handle, memo or ingredient is of *this* storage | storage brand `'b` on `Id<S>` and handles (minted by `Storage`, session-scoped; `prototypes/brand`) | 22 brand panics (`zalsa`, `exclusive`, `function`, `views`, `ownership`), the page-type assert in plain `fetch`, `guard_of_live` trust | L0 (done) | session path done; plain path not started |
| 2 | Liveness | the slot is live in the current revision | a current-revision token is the only way to lock (`Slot::lock`, `assert_validated`) | `Gone` results for kinds that cannot be gone; `table` asserts; 5 unclassified `table` sites | 1 | session reads carry it; plain path not |
| 3 | Type | the value has the type the column says | guard-borrowed constructors; `Storage<Db>` mints the db caster (`views.rs`) | `views` 11 unsafe + 3 expects; marker impls shrink by derivation (`trace` 32, `salsa_value` 19) | 1 | interned erasure done; `views`, markers not |
| 4 | Protocol | this edge, claim or output is legal here | `Query` (done), `Made` (done), claim/blocked-edge token (done), typed output edge | 4 claim panics (done), `specify` panics, `type:query origin shape` 6 | 5 for origin | `Query`, `Made`, views for dependable/deletable/function done; typed output edge not |
| 5 | Layout | the packed bytes are the variant that the tag says | one decoded `Origin<'a>` view, one unsafe for all variants | `zalsa_local` 30 -> about 6; 6 origin-shape panics | none | not started; packed layout is there for size, measure first |
| 6 | Reclamation | nothing reads what is being freed | `Reader<'e>` epoch token; `Once` for single-owner slots | 9 once panics, `function/delete` 11 unsafe (some stays) | 1 | `Once` partly; `Reader` not |
| 7 | Boundary | a caller cannot reach a panic | typed error at the cold door, or a type that has no such call | 24 `keep:misuse`; setters on frozen fields (`input_field.rs:126`), `accumulate` outside a query (`accumulator.rs:144`), `attach` | 4 | typed errors for query-less `with_query`, specify, persistence; the three above not |
| 0 | Classification | every panic site has a class | a class in `panic_inventory.py` for each | the 26 unclassified; each becomes a pillar item or a named `keep:` | none | not started |

### Waves (bottom up; each wave's exit is a census and an instruction table)

- **Wave 0, classify. Done.** All 26 unclassified sites read and classified by message text (`benches/panic_inventory.py`; list in `benches/checkpoints/2026-12-21-panic_inventory.tsv`).
- **Wave 1, the keystone: storage brand on the plain path. In progress.** Port the brand so `Id<S>` and handles carry it and
  `Storage` is the only mint. Steps: (a) `Id<K>` carries the slot shape (`One<T>`), minted by the page that allocates the slot (so no lookup, and no erased id is re-checked); `allocate` returns it, and erasure remains only where an id comes from outside (restore, `Detached`, `adopt`) — done for allocation, next is the handles holding it, (b) the handle carries the brand, (c) plain `fetch` takes the
  branded handle and drops the page assert, (d) memo records and the view cast use the brand. This is done for its type safety: the
  panic and the check are removed by a type, whatever the instruction count says. Done so far by tokens, on the way: 5 asserts that
  compared an erased ingredient to the one called (`OwnMemo`, `OwnOutput`), 2 expects and a second type compare on the cold view
  cast (`OwnDatabase` holds the `Resident` proof), the `event` unwrap. Measured for reference only (`a79ec049`, `fetch_path`, default
  features): a cached plain fetch is 180 instructions, the page type compare 5 and the slot bound 3 of them; the page-directory
  walk is not the brand's to remove. Since then (all pushed, `64da6c7b`..`2c263097`): the free slot and the logged memo are reclaimed through proofs (no storage nonce compare, 3 panics), registering ownership takes a `TrackedFnJar` by type and returns a typed error, and no ingredient method is called with a storage it is not told is its own: `OwnZalsa`/`OwnDatabase`/`Resident`/`IngredientInspection`/`Bound` are the proofs and `assert_ingredient` is deleted. What is left in the class is the dynamic registry (jar lookups, `lookup_ingredient_mut`, the view caster in `views.rs`, `IngredientIndex::new`'s limit, the plain door `foreign_handle`, `function.rs` `view_unregistered`), which a compile-time proof cannot cover because jars and views register at run time: those are cold doors that say what is wrong, and are the next design question, not a gap in the pattern. Brand-class sites 26 -> 18 after the tokens, 11 now; the plain door's three `table.rs` panics are
  classified `type:identity (storage brand)` again.
- **Wave 2, liveness, view and reclamation tokens (pillars 2, 3, 6).** Liveness token for `Slot::lock`/`assert_validated` (2); db caster minted by
  `Storage<Db>` removes `views.rs` casts (3); `Reader<'e>` for `delete.rs` (6).
- **Wave 3, layout and edges (pillars 5, 4).** `Origin<'a>` decode view; then typed output edge, which changes the packed edge, so it
  is measured on verify-heavy benches (`persistence_gain` restore/live, `wide_queries`) before it is kept.
- **Wave 4, the boundary (pillar 7).** Frozen-field setters: a setter exists only for fields that can change (macro, public API), so the panic is a type error.
  `accumulate` outside a query takes a `Query` (`accumulate_in`) as `specify_in` does. `attach` misuse becomes a typed error at the door.
- **Wave 5, composition upward.** Port one RA hot path to session reads and push/repin to see the guarantee compose; local RA commits only.

### What stays, by name

`keep:limit` (14, id and edge-count limits), `keep:poison` (13, const asserts), external (16, file formats, which are typed errors at the
loader), `keep:internal` (18, `debug_assert` candidates), and the unsafe that is the layout itself (`OriginAndExtra`, page memory).
Each is a named floor, not a gap.

### Per-step protocol

Repro or unit test first (a prototype in `prototypes/`, never committed, when the design is new) -> change -> spot-check named tests ->
small bench in instructions against the old binary -> fmt + clippy in 7 feature sets + shuttle cfg -> one commit with the census delta
and no new unsafe -> push. Whole suite and Miri at the end of a wave only if unsafe changed.

### The registry as a wishing tree

Settled by measurement (`prototypes/registry/capacity.rs`, untracked): capacity in the type removes the range check of a registry lookup
and leaves the occupancy test, so a lookup by number keeps exactly one check in safe Rust, whatever the layout. A growing structure can
only be read for free through a borrow. The design therefore moves proof to where it is free and prices the one check that is left.

1. **The typed borrow (hot).** `Bound<'z, I>` holds the ingredient. It is minted at a cold door (`IngredientCache`, `insert_jar`);
   nothing downstream looks anything up. The `assert_type` sites that mint it are one `TypeId` comparison each, and stay.
2. **The tag (erased walks).** `IngredientIndex<K>` is the tag: only the registry makes one. `insert_jar` hangs one per filled slot,
   `jar_map` stores tags, and a storage's own keys, edges and origins descend from them, so `lookup_ingredient(tag)` has no panic path
   for a tag of its own tree: its one test fails into a typed `ForeignIndex`, not an index panic. Walks over mixed dependencies stay
   virtual calls (the set of kinds is open); only a callee that must be a function is narrowed (`lookup_function`).
3. **Admit (boundary).** `Registry::admit(u32) -> Result<Tag, ForeignIndex>` is the one door for a number from outside (a restored file,
   the plain handle, a packed cache word). Registering past capacity is a typed `RegistryFull`, which replaces the
   `IngredientIndex::new` assert.

What stays priced: a tag of storage A used on storage B is the plain door's `foreign_handle` question, unchanged until plain handles
carry a nonce (about 5 of 180 instructions a cached fetch). Steps: gate the constructors (`new`, `from_stored`, `successor`) so only the
registry mints; `jar_map` of tags; the typed `ForeignIndex`; `RegistryFull`. Each measured with `fetch_path` at one codegen unit
(reference 967,859 over 21 rounds).

#### The registrar (the tree's construction phase)

Facts that shaped it: `insert_jar` has one caller (the loop in `Zalsa::with_views`), so nothing registers after construction; only the
tracked-function jar uses the `&mut Zalsa` that `Jar::create_ingredients` is given (to find its struct's index, which "cannot panic"
because `jars.sort_by(kind)` puts structs first, and to `register_column` into two per-struct `Vec<Vec<_>>` that `resize_with`); the
readers of those tables (restore decode, `memo_key_input`, `forget_memos_for_inputs`, `keys`, `is_memo_slot`) all take a struct index
from a page or a snapshot and `.get(n)` it. Proved in `prototypes/registry/deps.rs` (untracked): a function jar added before its
struct still gets the struct at the lower index, adding twice is a no-op, and the row is there when the column is registered.

- `Registrar` owns the registry, `jar_map`, the id-struct map, `ingredients_requiring_reset`, the persistence jar list and the two
  per-struct tables; it is built and sealed before `Zalsa` exists, and the sealed form has no growth API.
- `Jar` has `type Kind`, `type Deps`, `dependencies(&mut Registrar) -> Deps` (adds what the jar needs, idempotently, before the jar takes
  its first index) and `create(&mut Registrar, first: IngredientIndex<Kind>, Deps)`. A function jar's `Deps` are its structs' tags, so
  there is no ordering to rely on and no missing struct. `IngredientIndex<Struct>` is a third sealed kind next to `AnyKind` and
  `Function`, made by the registrar; `of_function_made_with` and its assert in `insert_jar` go.
- `SalsaStructInDb::lookup_ingredient_index(&Zalsa)` splits: `register(&mut Registrar) -> IngredientIndices` (construction, infallible)
  and the run-time read at `database.rs:587` (a boundary door, typed error).
- A page records an `IngredientIndex<Struct>`, so the readers index the per-struct tables with the page's own tag; only a snapshot's
  number goes through admit. The jar list is still sorted structs first, so indices of existing databases do not move.

#### Registrar: done, and what stopped the struct kind (2026-12-21)

Pushed: the registrar and its sealing (`1870cd27`), jars bring their dependencies (`ba5263bd`: a function alone on a database without
`inventory` works, which panicked before), and a struct is made with the cell its columns are given to (`19332415`: `PageOwner`,
`as_page_owner_mut`, one expect and one assert are gone; census 137 -> 135). `fetch_path` 967,859 throughout.

Stopped, with the reason: the struct kind of index on a page (`IngredientIndex<Struct>`, so `memo_ingredient_indices`, `functions_for_input`,
`memo_key_input` and `lookup_page_type_id` take a page's own tag instead of `.get(n)` / `.expect`). A page of the table cannot say its owner
for free, because restore fills the holes of the page vector with dummy pages (`push_uninit_page`, `DummySlot`, owner index 0) until the page
it wants, and `force_page` replaces them: a hole is a page whose owner is not known yet, and a typed owner has no honest value for it. An
`Option` owner is a check on the hot `ingredient_index(id)` path; index 0 is the placeholder this plan rejects. The fix is in restore, not in
the table: the snapshot has to say the owner of each page before pages are allocated, so that no hole is made. That is a persistence format
and decode change (no compatibility path is needed), and it is the next item for the page owner, the page-typed readers and
`lookup_page_type_id`.

Restore makes no holes (2026-12-21, next commit): the snapshot header says the owner of each page, in page order (`pages`, between
`runtime` and `ingredients`, in the whole and the segmented formats; format numbers 4 and 5), and a restore makes every page first
(`Zalsa::restore_pages`: the owner of the page is asked, through the `PageOwner` view that only the input, interned and tracked-struct
ingredients answer, to push an empty page of its own slots). `allocate_restored` now only finds the page it is told of; `force_page`,
`push_uninit_page` and `DummySlot` are gone, and a saved slot in a page the header did not list is a typed error
(`SlotOutOfRange`), as are an owner that is not a page owner (`NotPageOwner`), an index that is not an ingredient, a page whose owner
differs from the one already there (`PageOwnerMismatch`) and more pages than a table can have (`TooManyPages`). A page now always has its
true owner, so the next step (`IngredientIndex<Struct>` on `Page`, and the `.get(n)` readers) has no hole left to stand in the way. Test:
`tests/persistence_pages.rs` interleaves two struct ingredients' pages (an input on pages 0 and 2, a name on page 1), restores both
formats, saves again to the same bytes, and creates new structs where they would have been without a restore. Census 135 -> 134 (the
`DummySlot::lock` `unreachable!`); `fetch_path` 967,859.

`memo_ingredient_indices` is retired (same day): it was the list of queries per struct, registered in the same loop as the struct's
columns, so it was the columns' own `ingredient()` kept a second time and read with `.get(n)`. The readers (`memo_key_input`, the memo-key
check of a restore, `forget_memos_for_inputs`, `functions_for_input`, `is_memo_slot`) now ask the page of the key for its columns
(`Table::initialized_owner`, `Table::columns_of`), and the scans of a query's keys go over the ingredients that own pages
(`Zalsa::struct_owners`, through `PageOwner::columns`). No vector, no registrar field, no `register_function_of`, no `Decoding` field.

`lookup_page_type_id` no longer looks anything up (same day): the type of the id struct is a fact of the slot (`Slot::id_struct_type_id`,
carried in the page's vtable, so a page answers it), not of a map from ingredient indices to types that could lack one. The map, the
registrar's copy of it and `Jar::id_struct_type_id` (six implementations) are gone, and so is the `expect`. Census 134 -> 133; `fetch_path`
967,859. What is left of the struct kind on pages is the typed owner (`IngredientIndex<Struct>` on `Page`), which no reader needs any more
for totality: every reader of a page's owner now either gets it from the page (total) or checks a number from outside (`initialized_*`).

`IngredientIndex::new` (the `MAX_INDEX` assert) is test-only now (same day): a number from outside is admitted once, by
`IngredientIndex::admit` (within what an index can be) and `Zalsa::admit_ingredient` (and the storage has an ingredient there), at the
six places that checked it by hand and then asserted it again; a number the storage stored itself is `from_stored` (masked, total); the
registrar counts with `from_stored`, and an overflow past 2^31 ingredients is held by the check that an ingredient has the index it was
given. Census 133 -> 132; `fetch_path` 967,859.

Views, built (1) (same day, census 132 -> 131): `ViewsOf<'_, Db>` is the registry of casts for the database type `Db`, minted only by
`Storage<Db>::views_of` (a storage is made for its `Db`) and handed out by `ZalsaDatabase::views_of`; `#[salsa::db]` registers with
`views(self).add::<dyn Trait>(|db| db)`, so `Views::add` is private, has no `Concrete` parameter, and the `assert_eq` of the source type is
a type equation. `Views` no longer stores its source `TypeId`. (The two trybuild snapshots of `specify` that named
`IngredientImpl<C>` were stale since `Bound` and are blessed.) (2) is built too (census 131 -> 130): the typed caster is made where the cast is (`ViewCaster::new` returns both), and `add` and
`zalsa_register_downcaster` give it by value (it is `Copy`, two words, and every caller dereferenced it), so nothing is found again by
its type after it was pushed and the `expect` and the second `unsafe` it would have needed are not there. What remains, (3) below, is
one problem: the registry of
casts from the concrete database to `dyn View` is keyed by a runtime type and filled by the first query that takes the view. (1) The
`assert_eq` of the source type in `Views::add` is the proof that `Concrete` is the type the storage was made for: a `Views<Db>` minted
by `Storage<Db>` (a `repr(transparent)` over the untyped one), handed out by a `ViewsOf<Db>` door that `#[salsa::db]` calls with `Self`, so
the assertion is a type equation. It needs the macro to be able to name the storage's type, which `Storage<Self>` in the struct says.
(2) The `expect` after `push` is the proof that the cast just pushed is of the view: it needs a second `unsafe` call of `typed` to remove,
which the no-new-unsafe rule refuses, so it waits for (1) to make the registry generic. (3) `downcaster_for`'s panic and
`view_unregistered` are the same missing token, "this view is registered": the typed caster is the proof, and the persisted-memo paths
(`accumulated_in`, `accumulated_revisions`) take the ingredient's cached caster as an `Option`; the token to thread is a
`ViewReady<View>` minted by `init_view_casters` (which then returns the functions whose view no query has registered, as a typed error
instead of leaving the first read to panic).

Not touched by the registrar, and why: the views (`views.rs`, `function.rs` `view_unregistered`) are registered lazily at run time by the
first query that takes them (`init_view_casters`, `zalsa_register_downcaster`), so they are a second dynamic registry with its own
construction phase, not part of the jars'; a struct used on a database that was not given its jar (`Struct::new(&db)` with no `inventory`)
still reaches `jar_not_registered`, because the constructors are infallible. A database that names its jars in its type is the way to close
that one.

Where Wave 1 stands after this stretch (2026-12-21): the registry is built by a registrar and sealed; jars bring their dependencies;
restore makes no holes; the per-struct query list and the id-type map are gone (the page answers both); a number from outside is admitted
once; views register through a storage-minted `ViewsOf<Db>`. Four brand-class rows are left, and what each needs:

- `table.rs` `foreign_handle` (x2): an id of another storage reaching this table. The plain door cannot know without a brand on the id or a
  nonce on the handle (about 5 of 180 instructions per fetch measured); the typed doors (`Resident`, `Bound`) already do not have it. Needs a
  decision on the nonce, or on monomorphizing the plain door over the database type so the brand is a type.
- `zalsa.rs` `jar_not_registered`: `Struct::new(&db, ..)` on a database that was not given the struct's jar (only possible without
  `inventory`, or with a builder that left it out). Two ways to close it, and both change the public shape: `Storage<Db>` names its jar set in
  its type, so `Struct::new` requires `Db: Has<Jar>` (compile error instead of panic, no cost), or the constructors return a typed
  error (a cost in every caller). The first is the type-state design this plan asks for; it needs the builder (`Storage::builder().ingredient::<I>()`)
  to produce a `Storage` whose type lists what it was given, which `#[salsa::db]` then has to name.
- `views.rs` `downcaster_for` and `function.rs` `view_unregistered` (the persistence + accumulator paths): "this view is registered" is a
  protocol between the application (it registers the trait's cast, by calling a query that takes it or `zalsa_register_downcaster`) and
  salsa. The typed form is a `ViewReady<View>` that only `init_view_casters` (returning the functions whose view is missing, as an error) mints,
  taken by the persisted-accumulator reads. That moves an obligation from a panic message into the signature of those reads.

#### The typed storage (decided 2026-12-21): no erasure, the database type names its jars

Prototypes in `prototypes/jarset/` (not committed). The design, as agreed: the storage holds its ingredients as a typed list built from the
database's jar set, and finding the ingredient of a jar is a field projection.

- Membership is a trait on the database, `impl HasJar<J> for Db` (written by `#[salsa::db(jars(..))]`; under `inventory` one blanket over a
  marker, which Rust accepts across crates). A constructor or query says what it needs in a bound; a query bundles its own jar and what it needs
  in one supertrait, so callers name one bound. A database that lacks a jar fails to compile at the call that needs it. This closes
  `jar_not_registered`, and with generic queries (`Db: View`, no `dyn`) the whole views registry: a cast is the identity.
- The projection costs 2 instructions per lookup against 34 for today's static cache + registry + downcast in the same harness (about 32 of
  the 180 per fetch), and a 600-element list compiles in 3.3 s at opt-level 3 (0.8 s debug) with `recursion_limit` raised.
- Why the statics must go: a `static` in a generic function is shared by every instantiation, so a generic query cannot keep an
  `IngredientCache` in one. The projection is what replaces it, not a workaround for it.
- Walks over all ingredients (edge verification, persistence, reset) become a generic visitor folded over the list, not `dyn Ingredient`.

Stages, in order, each measured on `fetch_path` at one codegen unit (expect 967,859 or less) and kept green:
1. The typed list and `HasJar` projection for the struct ingredients (input, interned, tracked), the user-facing field-read path.
2. Tracked functions: generic over `Db`, the cache static replaced by the projection; views retired.
3. The walks as visitors; `IngredientIndex` stays only as the persisted number of a jar's position, a deliberate format decision.
4. The bare-`Id` door: a brand on handles (the session brand of `prototypes/brand`), which the typed storage makes possible.

Typed storage: what was found while starting it (2026-12-21), which changes the staging above.

- Built: `Jar::Ingredients` / `IngredientSet` (`b8a23361`): each jar says its concrete ingredient types and only the registrar erases them.
- `inventory` is the linker's registry, and rust-analyzer uses it: under it the jar set is not a type, so the typed list and its 2-instruction
  projection exist only for a database that names its jars. Decided: RA is reworked to name them (a generated `type RaJars = (..)`
  from `xtask codegen`, a flat tuple with const indices, not a recursive list; measure at RA's size before committing), and a missing jar is
  a compile error at its first use because the `HasJar`-style bound is real, so a stale list cannot hide. `inventory` stays as the dynamic
  path for databases that do not name them; the bounds are the same under both (a blanket impl over an `Inventory` marker).
- The door for the proof is the session: constructors already have `new_in(&Session<'s, 'b, Db>)`, a typed door whose type names the storage, so
  jar membership (`Db: StoresJar<J>`, proof `Registered<J>`) is added there first, and the `&Db` / `&dyn Database` constructors follow when
  `dyn` leaves the signatures. Until then a blanket impl for `Db: ?Sized` does today's lookup behind the token, and narrowing it is the step that
  turns `jar_not_registered` into a compile error.
- The guarantee RA needs is the point, not the speedup: with the proof in the type, the lookups behind it have no failure to handle, and the
  panics and `unsafe` that stand in for "the ingredient is there" (`lookup_jar_*`, `assert_type`, `downcast`) have nothing left to guard.

Typed storage, the ingredient cache (2026-12-21): the cache's `shown_to_be::<I>` is the only runtime evidence under the `unsafe`
`assert_type_unchecked::<I>()` ("the ingredient at `first_index + OFFSET` of jar `J` is an `I`"). `Jar::Ingredients` now names those types, so
the fact is a type equation (`JarIngredient<OFFSET>: Jar { type Ingredient }`, offset 0 for every jar, offset 1 the interner of a tracked
function), but the equation does not by itself say the registry holds an `I` at that index: that link is the registrar pushing in
`IngredientSet` order, checked today only at run time. Removing the check on the strength of the type alone would trade evidence for
argument, which is the wrong direction. The shape that closes it: the registrar mints, for each ingredient it pushes, a placement
(`Placed<J, OFFSET>`, carrying the index) from the same `IngredientSet` that names the type, and the cache and its `Bound` hold that. Then
`shown_to_be` and the `unsafe` downcast have nothing left to check or to trust. Needs: `IngredientSet::into_registry_order` returning the
placements with the boxes; `Registered<'b, J>` (built) yielding `Placed` for the jar's ingredients; the cache taking `Placed` in place of its two
`lookup_jar_by_type` sites. The brand is the session's, as `Registered`'s is.

Typed storage, what a placement proof can and cannot do on today's registry (2026-12-21): two things found while building `IngredientAt<K>`
(the type at position `K` of what a jar makes, derived from `Jar::Ingredients`, so position and type are written once).
- The registry is `Vec<Box<dyn Ingredient>>`, so turning an index into `&I` is a downcast whatever proves the index: with the proof it is still
  `unsafe` (the same one, moved), without it it is a `TypeId` check. A proof removes the check only if the storage is typed. So the placement
  proof and the typed list are one change, not two: the proof's job is to be the key into the list.
- A session constructor that finds its ingredient through `Registered` instead of the static `IngredientCache` pays a hash lookup per call
  where the cache pays one atomic load. That is a cost, so it is not done on the erased registry. Through a typed list the projection is a field
  offset (prototype: 2 instructions against 34), and then the cache has nothing left to do.
So the next step is the typed list itself at the lowest layer (`Store`), with `Registered` the key into it; `IngredientAt` waits in the tree
(uncommitted: it has no consumer yet, and dead code is not committed) until then.

Typed storage, where the erasure actually is (2026-12-21, counted): 103 sites read `Zalsa::lookup_ingredient*`. Six know the type they want
(the three in `ingredient_cache.rs`, `rows.rs`, `keyed.rs`, `accumulator.rs`: `assert_type::<Self>` or the unchecked downcast): the typed list's
projection removes those and the `unsafe` under them. The other ~97 find the ingredient from data: the `ingredient_index()` of a dependency
edge, a memo key, a cycle head, an output (`flatten.rs`, `function/*`, `certify.rs`, `exclusive.rs`, `statistics.rs`, `database.rs`). That is where
`dyn Ingredient` and its `Option`/`expect` kind checks live (`as_function().expect("the key of a memo is of a function ingredient")`,
`as_layered`, `as_page_owner`, `is_tracked_struct`), and a typed list does not touch it by itself: a heterogeneous edge list is erased until the key
says what it is. So the design for those is closed-world dispatch: with the jar set a type, a key's ingredient is one of a known list, dispatch is a
generated `match` over it (no vtable, no `Box`), and each arm knows its concrete kind, so the kind checks have nothing to check and the
panics behind them go. Inventory cannot do this (the set is the linker's), so the engine is generic over the list, with the linked registry as
one implementation and a named tuple as the other. Order: the six static sites first (they own the `unsafe`), then the kinds as arms (functions,
structs, accumulators) so `as_function` and friends become arm facts, then the walks.

Typed storage, the storage boundary too (2026-12-21, the user's question): the erasure is not only in how an ingredient is found but in what it
stores. `table.rs` has 45 `unsafe` and 32 `TypeId` mentions (pages of different types in one table, checked and cast on every access),
`table/column.rs` 13 `dyn` and 8 `unsafe` (columns of memos without their type), and the memo tables hold `dyn` memos per slot. With the ingredient
types known, the list owns typed pages: each struct ingredient holds its own `Pages<T>`, an `Id` finds its owner by the page-owner map that restore
already made first-class (`page_owners`), and under closed-world dispatch the owner is an arm, so `get::<T>(id)` is typed by the arm with no `TypeId`
compare and no cast. A function's own memo for a struct is likewise typed where the function body reads it. The bare-`Id` door is the one place the
owner arrives as data from outside, which is why it needs the brand. So storage and dispatch are one change: the arm is what knows the type that
the page and the memo hold.

Typed storage, the 13 checked slot fetches by where their `Id` comes from (2026-12-21): `Table::get`/`get_raw`/`get_raw_of` do a page lookup,
a `TypeId` compare (`view_as`) and, on a foreign id, `foreign_handle`. Their ids: (a) from the user's handle, `MyInput(Id)` read with a
`&Db` (`input::field`, `interned::resolve`, `ReadSlot::new`): the bare-`Id` door, closed only by the brand; (b) from the ingredient's own
enumeration of its pages (`trace_values`, `inspect_slot_matches`, `entries`, the tracked-struct `value()` of an entry): ids it made itself, so a
proof is an `Entry` token made by `entries()` and carried by what walks them; (c) from a key (`ReadSlot` from a memo key, `get_raw_of` at restore):
a key is data, so it is typed by closed-world dispatch, or checked once where it is made (restore already does, with `columns.is_same`).
Order inside the storage step: (b) first, since it needs nothing from outside the ingredient; then (c) with the arms; (a) with the brand.

Typed pages, prototype 5 (`prototypes/pages/pages.rs`, uncommitted; instructions per read, same build, loop overhead included, 100k reads,
callgrind): erased page with `TypeId` check and cast (today) 38.7; typed pages owned by the ingredient behind a page-to-local map, owner
proven by a typed id 37.7 (-1); typed pages with the owner checked, which is what a bare `Id` costs 45.7 (+7); typed pages where the id's page
is already the owner's local page 34.7 (-4). So the proof is what makes typed pages cost neutral or better: with a bare `Id` they are worse than
today, with the owner proven by the type they are better, and best when the `Id` carries the owner-local page. Consequences for the design:
the owner-proving id and the typed page are one change (as found), and the `Id` layout should carry the owner-local page index, with the
global page to owner map kept for the erased walks only.

Typed storage, the first vertical slice: input structs own their slots (2026-12-21). Why inputs: their `Slot::lock` is a no-op (never reused
or deleted), so no erased lock/drop is needed, and the one `unsafe` in `input.rs`, `set_field`'s `&mut *data_raw` ("we hold `&mut` on the runtime, so no
`&` is active"), is a borrow argument that typed ownership turns into a borrow the compiler checks: `set_field(&mut self, ..)` on storage the
ingredient owns yields `&mut Value<C>` with no pointer. Design decisions made on the numbers (prototype 5) and the 22 owner-from-id sites:
(1) the global `Id` layout stays (an id names its owner; neutral cost); (2) the ingredient owns its typed pages (one owner, no pointer in the
table); the table keeps a header per page (owner, columns, local number) so owner-from-id, the page-owner map for restore, and the
columns' positions are unchanged; (3) reads from an owner-proven id go header -> local index -> typed page, no `TypeId`, no cast. Sequence:
page headers without data in `Table`; `Pages<T>` for inputs; allocation, reads, `entries`, restore (`push_restored_page`), setters; then the erased
walks that touch input pages through the header only (`dyn_guard` on an input has nothing to lock). Gate: `set_field`'s `unsafe` and the input half of
`table.rs` `view_as` use gone, and the field-read bench within noise.

Typed storage, what the input slice needs first (2026-12-21): worked through, not built. (1) `set_field`'s `unsafe` cannot become a safe `&mut`
on the shared table: the page memory is `MaybeUninit` behind a raw pointer, so a `Table::get_mut` only moves the `unsafe` into the table
(still a gain in proof: `&mut Table` is a borrow, not an argument, but not a removal). Removing it takes ingredient-owned pages whose slots are
`OnceLock<Value<C>>` (safe to write once under the page writer, safe to read, `get_mut` under `&mut self`). (2) Those pages are only cost neutral
when the id's owner is proven (prototype 5: +7 instructions per read to check it). A read with a bare `Id` must check, and a missing check turns a
foreign id from a panic into a wrong-but-valid slot of the right type: not acceptable. So the proof has to exist before the pages move, and it
exists: `Branded`/`Slotted`/`Resolved`/`field_in` are the session door, which checks once at `adopt`/`attach`. Decision: every internal read takes the
proof (`Resolved`, `Branded`, an entry token); the bare `&Db` getter becomes a thin wrapper that attaches once and then reads through the proof
(the check it has today, no more), and is removed when its users (tests, examples, RA) have moved to the session door. Typed pages then sit
under proof-taking reads only. Order: (a) make the proof-taking reads the only implementation of the getters (the wrapper calls them); (b) typed
`OnceLock` pages for inputs under them; (c) `set_field` on `&mut` owned pages; (d) the same for interned and tracked structs, whose locks (the
revision read lock, validation) become methods of the owner's typed page; (e) delete the wrapper door as users move.

Typed storage, the input slice as built (2026-12-21, `656e9b4c`, `787b843e`; order 3, 2, 1 as agreed):
- Built (3): an input's slots are `OwnedPages<Value<C>>` in the ingredient (`src/table/owned.rs`): three levels of 512 `OnceLock`s down to a typed page
  of `OnceLock<Value<C>>`, found by the table's global page number. The table keeps the page header only (`Store::Owned`: owner, columns, allocated
  count); a guard is made from the header (type check as today, no ingredient lookup). `set_field` is a safe `get_mut` on `&mut self`. Allocation
  is generic over where the slots are (`Placement`: `InTable`, `&OwnedPages`), so tracked structs and interned values move onto the same path next.
- Why a radix and not a header lookup plus a typed-page vector (prototype `prototypes/pages2`, real `boxcar`, callgrind per 100k reads): today
  8.22M; header-then-typed-page 10.22M (+20 per read: two `boxcar` hops, so a proven owner is not enough); per-ingredient radix 7.82M (-4). Absence
  of a page answers "not mine", so there is no owner compare and no type check on the read. A safe `dyn Any` page is +20 as well.
- Measured on the real tree (`field_access`, the per-query function, 256 reads, `inventory` on, one codegen unit): input +2,984 on 260,572
  (+11.7 per bare-door read, 1.1%); interned and tracked unchanged. The extra is the hop from a bare `Zalsa` to the ingredient that now owns the
  pages (cached index + `lookup_ingredient_unchecked`); it is the 34-instruction cost the typed list removes (2). Accepted as a temporary
  regression of the bare door. The session door adopts at +1 per adoption (`door`, 512 adoptions per round, +515), and reads of a `Slotted` input
  have no lookup. Not measured: `maybe_changed_after` of an input field, which now reaches the struct ingredient through the sibling field
  ingredient (`lookup_ingredient` + `assert_type`).
- Built (2): `Registered<'s, 'b, J>` holds the jar's first ingredient as its type (`IngredientSet::First`), found by the one checked downcast
  that minting it needs; `Session::create_input` takes it in place of a function pointer. The session reads of `Slotted` already did no lookup.
- Next (1): the typed list. The two things it must carry are the ones this slice leans on: the ingredient behind a `Registered` found without
  `assert_type` (a projection), and the sibling field ingredients reaching the struct ingredient's pages (they hold a reference, or are one
  value with the struct ingredient). Stage 1 of the staging above (struct ingredients, the user-facing read path) is the first stage that removes the
  +11.7, and tracked structs and interned values then take `Placement` for their pages.
- Found on the way, and fixed (`9326856a`): `repr(C)` on the interned value kept the written order and grew every value by 24 bytes (memory-usage
  metadata 120 -> 144); the compile-time size check was of a configuration with no fields. The assert that holds the entry's offset now holds the size
  for every configuration that is made.

Typed storage, who owns the ingredients (2026-12-21, prototype `prototypes/dst`, not committed): the question that the typed list turns on is
how the storage owns typed ingredients while the engine still reaches them by `IngredientIndex`. The design: `Zalsa<L: ?Sized + IngredientList = dyn
IngredientList>`, the list its last field. A database that names its jars has `L` = the typed list (a flat struct of `J::Ingredients`, a generated
`match` on the index for `get`/`get_mut`); a database on `inventory` has `L` = `Registry` (the runtime `Vec`); `&Zalsa<L>` coerces to `&Zalsa`
(the default type parameter, so the thousands of existing signatures do not change) by the built-in unsizing, with no `unsafe`, no registry copy
and no shared ownership. Measured (callgrind, 100k lookups of one ingredient and a call of it, 64 ingredient types): today's `Vec<Box<dyn>>`
4.41M; trait-object list backed by the same `Vec` 4.41M; trait-object list that is a `match` on 64 fields 4.58M against 4.58M for the `Vec`; typed
field projection 1 instruction less than either (the 34 -> 2 is the cache, the registry index and the downcast that the projection replaces, not the
index). So the dynamic view costs nothing and is a migration shim, not a requirement: it goes when the walks are visitors folded over the list.
Constraints found in the code: `Store` declares the registry first so the ingredients drop before the table they point into, and the unsized
field must be last, so the drop order has to be restored explicitly (the ingredients are cleared in `Drop for Zalsa`); a restore swaps `Store`, which
becomes `Store<L>` with the same `L` on both sides; `Registry`'s `split`/`Lease`/`Others` are the exclusive-hold protocol and become methods of
`IngredientList`.

Typed storage, the plan (2026-12-21; supersedes the "view over the registrar" lean, which kept the runtime registrar as the source of truth and so
moved a check to run time). The index of an ingredient is a type-level fact for a database that names its jars; the dynamic registrar is for `inventory` only.
- Stage 0, scale (done, `prototypes/jarset/deep.rs`, 600 jars): a nested `Cons` list compiles in 14 s wall but needs `recursion_limit = 2048` in
  the *user's* crate (default 128 overflows at ~128 jars; RA is past that), which a library cannot ask. So the list is a flat struct the macro
  writes, one `impl HasJar<J> for Jars` per jar (no recursion), the position a const beside the field.
- Stage 1, the list as a type: `jars(..)` is the declared order and an index is the position; a jar's `Needs` are bounds (`Jars: HasJar<Dep>`),
  so a missing dependency is a compile error (today's "jar not registered" panic) and no dedup or sort exists. With `Vec<I>` known at compile time
  (working assumption) a jar's count is a const and offsets are sums. Only the list mints `Placed<J>`, so `shown_to_be`, `assert_type_unchecked` and the
  registrar's index `assert_eq!` have nothing to check.
- Stage 2, typed storage: `Storage<Db>` owns a sized list of the jars' ingredients, built in order with const indices; `Zalsa<L>` is generic
  (thin pointers, no `dyn` view as the foundation); generated `get(i)`/`get_mut(i)`/visitor serve the data-keyed sites (verify, reset, persistence,
  cycles); restore's exclusive hold is a generated `match` arm. Open: the registrar's side channels (requiring-reset becomes a const flag per
  ingredient type; struct columns: the function jar is built after its struct jar and is given it).
- Stage 3, consumers: `Registered` from `HasJar`, the input field `owner()` a field projection; measure `field_access` (target: the +11.7 gone),
  `door`, input `maybe_changed_after`.
- Stage 4, generic over the database: tracked fns and struct constructors/getters take `Db: HasJar<..>` (macro-written); the view and upcast
  machinery goes. Stage 5: `inventory` keeps the dynamic registrar through the blanket impl; RA names `type RaJars`; then the registrar and
  `IngredientCache` are deleted. Stage 6: tracked/interned onto typed pages, tokens carry guards, `table.rs` unsafe (45) goes, Miri once at the end.

Typed storage, decision (2026-12-21, user): no type erasure of ingredients in any form. No `dyn Ingredient`, no `dyn Ingredient<L>`, no `Registry` of
boxes, no default layout while converting, and `inventory` is not kept as a dynamic path: every database names its jars (`#[salsa::db(jars(..))]`),
the layout is a generated struct of typed ingredients, `Zalsa<L>` and `Ingredient<L>` are generic with `L` a trait parameter (static calls, no
object safety needed), and index-keyed access is a generated `match`. RA names its jars (`type RaJars`); tests and benches get generated jar lists, and a
missing jar is a compile error. The sweep is one branch; gates run where it is whole.

Typed layout, the erasure inventory (2026-12-21, branch `typed-layout`): the `Ingredient` trait erases twice, as a trait object and as capabilities handed
out as `Option<&dyn X>`. Capabilities and call sites: `as_persist` 28 (always `Some`: a supertrait bound), `as_function` 39, `as_dependable` 4,
`as_resettable_mut` 3, `as_page_owner` 2, `as_deletable` 1, `as_layered` (tracked struct and function only). Ten ingredient types implement it
(accumulator, keyed, rows, input, input field, interned, function, tracked struct, tracked field). Each capability becomes a type-level fact (an
associated type that is either the unit "none" or the implementation) and a per-capability visitor of the generated layout that calls only the
ingredients that have it, so there is no `Option` and no unreachable `None` branch. 185 lookup call sites (`lookup_ingredient`, `lookup_jar_by_type`,
`IngredientCache`, `ingredient_`) become projections or the generated `match`; 17 `inventory` cfg sites and 29 `dyn Ingredient` are deleted;
180 `#[salsa::db]` uses in 75 files get generated `jars(..)` lists.

Typed layout, state of the sweep (2026-12-21, branch `typed-layout`, WIP, does not compile): done: `Zalsa<L: Jars>`/`Store<L>`; `HasStorage` and
`ZalsaDatabase` carry `type Jars`; `Storage<Db>` has no `L`; `DbAndStorage`/`Located`/`Resident` and `views.rs` deleted; capability views folded into
`Ingredient` as defaulted methods (reset, delete_stale, collect_minimum_serialized_edges/flatten_cycle_head_dependencies which say whether they did,
the memo-layer set) and `as_persist` is a supertrait. Left: `as_page_owner` (2 call sites, input/interned/tracked struct) and `as_function` (39 call
sites), the registry and `dyn Ingredient`, `attach.rs` (a thread-local `NonNull<dyn Database>` for `Debug`: Debug takes the database explicitly),
`Jars` generated by `#[salsa::db(jars(..))]`, the macros (`Fn<DB>` jars; `&dyn Db` -> `&impl Db`; reject `dyn` databases), 258 test files.
Dispatch by an index that is data: `Jars::Slot` (generated enum, one variant per ingredient, admitted once from a raw index) and
`Jars::visit(slot, Visitor)`. Rust has no closures generic over the ingredient type, so each of the ~30 distinct operations the engine runs on an
ingredient found by index is a small `Visitor` type, written with one macro; operations that every ingredient has (defaulted `Ingredient` methods)
need only the kind-independent body. Vec/array ingredient sets (fields) get a per-struct slot enum from the struct macro.

Typed layout, the Jar redesign (2026-12-21, in progress on `typed-layout`): `src/storage_layout.rs` now holds the whole closed-world API: `HasJars`
(`Db::Jars`), `Jars` (generated per database: `Slot` enum, `admit`, `index_of`, `visit`/`visit_mut`/`visit_each[_mut]`), `IngredientSet<Db>` (a single
ingredient, or `Pair<A, B>` nested: `Slot` = `()` or `Either`, `COUNT` a const, `first()`), and `Visitor<Db>`/`VisitorMut<Db>` (one method each: a
capability is a defaulted `Ingredient` method, so no kinds). The old `IngredientSet` (boxing into a registry) and `Vec<I>` sets are deleted:
field ingredients become a nested tuple the struct macro writes (`FieldIngredientImpl<C, const N: usize>`), since the macro knows the count.
Still to write: `Jar<Db>` (generic over the database, because a function ingredient is only an `Ingredient<C::DbView>`) with `type Ingredients:
IngredientSet<Db>` and `create_ingredients(first_index, needs)` where `needs` are the typed ingredients of the jars it depends on, borrowed from the
layout's earlier fields (a GAT `Needs<'a>`): this replaces `Registrar::columns_for/register_column`, `dependencies(registrar)`, `jar_map` and
`lookup_jar_by_type`; requiring-reset is a loop over `visit_each_mut` with a defaulted no-op; `stage_restore` builds a fresh layout of the same
type. Then `#[salsa::db(jars(..))]` generates the layout struct, `Jars`, `HasJars` and `HasStorage`; `DatabaseKeyIndex::maybe_changed_after` becomes
`admit` + `visit`. The registrar, registry, `ErasedJar`, `inventory` and `attach` are deleted when this lands.

The rip-out list (2026-12-21, direction from the user: the type-safe architecture replaces the erasure solutions built on the unsafe core,
it does not wrap them). Counted lines mentioning `unsafe` / `dyn` / `TypeId`, and what replaces each:
- `table.rs` 45 / 0 / 32 (`Page` as `NonNull<()>` + `SlotVTable` of function pointers + `view_as`): ingredient-owned typed pages (`OnceLock` slots),
  headers in the table for owner-from-id; the vtable and the casts go.
- `interned.rs` 37 / 10 / 2 (the largest: the LRU and the value slots as raw pointers): the slot lifecycle as typed states under the owner's
  `&mut`/shard lock; to be read and designed on its own, it is the biggest single block of `unsafe` left.
- `views.rs` 11 / 14 / 9 and `zalsa.rs` downcasters: queries generic over `Db: View`; the registry of casters goes (`ViewsOf` retires).
- `registry.rs` 0 / 8 and `ingredient.rs` 5 / 27 / 9 and `function.rs` 0 / 19 (`Vec<Box<dyn Ingredient>>`, `as_function` / `as_layered` kind
  checks): the typed list and closed-world dispatch; the kinds become arms.
- `ingredient_cache.rs` 2 / 0 / 8 (static caches keyed by `TypeId`, `assert_type_unchecked`): the `HasJar` projection; the caches go.
- `table/column.rs` 8 / 13 / 4 (memo columns without their type): typed columns owned by the function ingredient and read through its arm.
- `restore.rs` (ingredient deserialization is "type-erased" by its own comment): restoring through the typed list, one arm per ingredient.
- `Detached` has no serde, so a kept handle cannot be persisted: it saves as the id, and the restore context (`RestoreContext::enter` in
  `restore.rs`, today carrying error state only) is extended to carry the restoring storage's nonce to re-stamp it; the repro test comes first.
Each item is removed, not wrapped: a replacement lands only with its erased predecessor deleted in the same step, so the `unsafe` count
falls with every commit instead of a second mechanism growing beside the first.

Interned, read (2026-12-21): 37 `unsafe` lines, of three kinds. (1) Erased pointers: `ValueKey(NonNull<()>)` cast back to `Value<C>`, the
intrusive LRU (`UnsafeRef<LruEntry>` + `offset_of` to get from the entry to its value), `unsafe impl Send/Sync`. (2) Protocol facts that
no type states: `fields: UnsafeCell<..>` is written only under the shard lock "after stale-slot reuse guarantees no references remain"
and read "while holding the lock or after `assert_validated` prevents reuse"; `to_internal_data` extends `'db` to `'static`. (3) Slot
access: `Slot::lock` -> `assert_validated`. The erasure in (1) is deliberate: the comments say the non-generic shard, `insert_unique_erased`
and the type-erased `LruEntry` keep the machinery from being monomorphized per configuration, which is part of the `.text` 14.92 -> 11.28 MB split;
making the shard generic in `C` would undo that. The pointers exist because there is no safe path from an id to a `&Value<C>` except the table's
lookup, so the way to remove them without the `.text` cost is ids, not pointers: the key map holds `Id`s (or slot indices) and the LRU links by
slot index, the core stays non-generic over `&dyn Fn(Id)`, and the slot is reached through the typed owned pages. So interned depends on typed pages:
order is inputs (typed pages, `set_field`), then interned (ids in the key map, index-linked LRU, the reuse protocol as a typed state: a
`Validated<'db>` token for "not reusable while held", issued by `assert_validated`, and a `Reusable` token the reuse path needs before it writes
`fields`), then tracked structs. The cost to measure there is the extra slot lookup per key-map probe against the pointer it replaces.
Already done in this stretch: `Detached` persists (commit `b446a05a`): the handle held in a memo is the restoring storage's own.

#### The closed-world typed layout, built (branch `typed-layout`, 2026-12-22)

What the staging above became, once "no more type erasure" made the choice for every stage at once. The registrar, the registry of
boxed ingredients, the views/downcaster machinery, `dyn Ingredient`, `&dyn Database` in user signatures and the `inventory` feature are
gone, and so are the tests of manual registration (`manual_registration`, `registration_dependencies`, `persistence_manual_restore`): a
database's jar list is its registration, and a jar that is missing is a compile error where it is used.

- **The database names its jars.** `#[salsa::db(jars(A, B, ..))]` writes `HasStorage`, `HasJars` (`type Jars: Jars<Self>`) and a `StoresJar<J>`
  impl per jar. A jar may carry `#[cfg(..)]`: one layout is generated for each combination of the distinct conditions. `Zalsa<Db: HasJars>`
  holds the layout, `Layout<N>` over a `Pair` nest, built by `Construct`; `Universal` (two ingredients every database has, index 0 and 1) comes
  first, then the jars. `IngredientIndex::at` / `at_offset` are how a number is made, and the number is a position in the layout.
- **User code is generic, not dyn.** A query is `fn q(db: &impl Needs, ..)`; `Needs` is the user's trait with `salsa::Has<X>` supertraits for
  every struct, function and accumulator the query touches, implemented once per database. A tracked method is a module-level jar fn
  `{Type}_{method}` (`{Type}_{Trait}_{method}`) with a `handle()`. The proof that the database has the jar is the bound; there is no lookup.
- **One closed dispatch.** `ingredient_at` is a generated (`gen_at.py`, kept out of the tree) `IngredientAt<'z, Db>` handle: a match over the
  layout position that calls the concrete ingredient's method, through `Dispatch`/`Absent` where a position does not have the method. It is
  the only walker over "every ingredient": edge verification, persistence, reset and the statistics all go through it. Methods that nothing
  calls were removed from `Ingredient` rather than carried (`is_accumulator`, `owned_columns`, `fmt_index`), and persistence-only ones are `cfg`'d.
- **Events and backtraces name their keys through the `Zalsa`.** The event callback is `EventCallback<Db> = Box<dyn Fn(&Zalsa<Db>, Event)>`;
  `EventKind::debug(zalsa)` prints `name(Id(n))`; `Backtrace::capture(zalsa)` stores names; `DatabaseKeyIndex::named(zalsa)` does it for the
  tracing sites of execute and verify. The runtime and dependency-graph tracing still print the index.
- **Persistence and memory accounting are extension traits** (`PersistenceExt`, `MemoryUsageExt`, `ScratchExt`): import the trait.
- **Debug of a salsa struct prints only its id**; use `.debug(db)`. A salsa struct nested in a plain struct prints as its id (a regression
  against before, visible in the `calc` snapshots).
- **Wart:** a database of about 30 jars needs `#![recursion_limit = "512"]` (2048 at 144 jars) because dispatch recurses by the depth of the
  `Pair` nest. Balancing the nest removes it.
- **Ingredient numbering changed** (the universals take 0 and 1, jars follow in listed order), so saved snapshots and the snapshots of
  `persistence`, `cycle_output` and `memory-usage` were re-blessed; there is no reader for the old numbering.

State at the end of this stretch: lib, tests, benches and examples are warning-free in the eight feature sets (`--all-features`,
`persistence`, default, `macros`, `macros,persistence`, `macros,accumulator`, `macros,persistence,accumulator`, `salsa_unstable`) and under
`--cfg shuttle`; nextest passes under `--all-features`, default and `macros`. Not yet done: the old-vs-new instruction comparison
(`field_access`, `door`, creation, input `maybe_changed_after`), the panic census, Miri if the `unsafe` diff is more than moves, and the RA port.

### Next on the typed layout: the table's erased pages (2026-12-22)

Built: a tracked struct slot is `Protected<State>` (`tracked_struct/protected.rs`): the revision stamp and the fields are one value, and
the ways to the fields are a read lock, a write claim (or the reuse right for a deleted slot), and the tokens `Quiescent` and
`Exclusive`. The raw-pointer projections are gone; the slot is the same size (88 bytes in the probe).

What is left of erasure in the table is the `Erased` page store (`SlotVTable`, `Slot::lock` through a vtable, `PageView`'s casts): only
tracked structs and interned values still use it; inputs are on `OwnedPages`. The way off it:

1. A concrete struct kind reaches its own pages through its jar, by type: `InDb<Db>` (already implemented per struct, bounded by the
   jars it needs) gets `guard`, `try_guard`, `guard_if_of` and `open`, so the lock is made by the ingredient that owns the slots and the
   table never calls `lock`. The function ingredient is already `Bound` to a typed `DbView`, so its `memo_slot` has the `Db`.
2. A supertype (`Shape = Many`) finds the variant by the ingredient index in the page header and calls that variant's `InDb`, instead of a
   vtable.
3. `Placement` switches tracked structs and interned values to `&OwnedPages<Value<C>>`; `Store::Erased`, `SlotVTable`, `PageView`,
   `Slot::lock/try_lock` and the table's casts are deleted in the same step.
4. Interned: the lookup set holds `ValueKey(NonNull<Value<C>>)`; it moves to ids (or typed references into the owned pages) with an
   instruction count taken before and after, since the set is on the hot path of interning.

Each step is measured in instructions with a small bench (a tracked-field read, an interned lookup), because the cached fetch of a
query over a struct is where a lock is taken.

**All four steps are done (2026-12-22).** The table keeps only page headers; tracked, interned and input slots are each the ingredient's
`OwnedPages`; `Store::Erased`, `SlotVTable`, `PageView`, `Placement`, `Slot::lock/try_lock` and the lock protocol through a vtable are
deleted, and `Slot` is a safe trait. A function that interns its arguments reaches its interner through `function::Inputs` (the jar bound
cannot sit on `Jar`/`HasJar`: `Has<S>` is defined through them and cycles). A supertype asks each variant (`names_a`) and widens the guard
with `Shape::many`. The interned key map holds `(hash, id)` and finds a value through the pages. Instructions per op (`struct_path`,
callgrind, one codegen unit): tracked fetch 158 -> 164, tracked field 87 -> 89, interned fetch 153 -> 157, interned field 51 -> 50, intern
of an existing value 186 -> 226. The rise is the three-level page walk that replaces a pointer; it is cost moved from an unsafe cast to a
lookup, and is accepted as such.

The interned LRU list is linked by id (no intrusive collections), and `Scratch` is a closed list on the database (`scratch(..)` next to
`jars(..)`): each kind is a typed field of the handle's storage, reached through `HasScratch<S>`; the one unsafe left is the lifetime
shortening in `ScratchCell::with` (a 33.8-instruction reach against 37.8 for the erased table).

Still erased: the proc-macros (unaudited). The persistence codec is concrete: `Ingredient::serialize`/`deserialize` take the caller's serializer or deserializer (no `erased_serde`, no `restore/deserializer.rs`), and `save_segments` takes a `SegmentSink` (`ingredient_sizes` a `Measure`). Typed now: the event sink (`events(Sink)`), `KeptFieldSet`, `keep_fields_with`, layer memo slots (a nest of the jars), the keep and save passes, struct columns (by query index; each query takes its own memo), the tracer (a generic parameter), the replaced-memo log and publication (`SharedBox<T>` in the query's own queue; `OwnedMemo` and its vtable are gone), and `ErasedMemo` (a header and a flag). The ingredient nest is balanced. Gone since: the storage extension map (`TypeId` to `Arc<dyn Any>`), the `dyn ErasedSlot` of the cold `maybe_changed_after`, the boxed ownership resolver (a `fn` pointer now). Left on purpose, each with its reason: `rows.rs` keeps a table and scratch by `TypeId` in a thread-local, because the derived `Serialize`/`Deserialize` of a value is given no database to hold them (serde has no channel for one but a thread-local); the accumulated map is not left on purpose: it is next (see "The accumulated map" below); `SpillStore` is not left on purpose: it is wave 4 (see "The spill store" below), and the rows thread-local is a named floor with a stated trigger (see "The rows context" below).

### The accumulated map (2026-12-22): pillar 3, the last erased per-memo store

Today a memo's accumulated values are `HashMap<IngredientIndex, Box<dyn AnyAccumulated>>` inside `QueryRevisionsExtra`, and every read is
a hash lookup and a `downcast().unwrap()` (the three "typed map" panics of the census), with a `SavedAccumulated` downcast special case for
a restored map that is not yet read. The type is known at every access (`accumulate::<A>`, `values::<A>`), so this is pillar 3 ("the value
has the type the column says") for the one store the column work did not reach.

The design is a token, not a slot per accumulator in every memo (that reading was wrong): each ingredient says what it contributes to a
memo as an associated type, `()` for everything but an accumulator, whose cell is `Option<Box<Accumulated<A>>>` (live values, or saved
bytes until read). The jar nest combines them as `Slots` does, so a non-accumulator is zero bytes, an accumulator is 8 bytes, and only in the
memos that already pay for the boxed `QueryRevisionsExtra`. A read or write projects to the cell through the `StoresJar` path that `Has<A>`
already proves, as a field offset. Saving walks the nest in jar order, which is ascending ingredient index.

Done (2026-12-22, `59c365fb`). The cell is an `AccCell<A>`, the map is `AccumulatedMap<Db>`, a nest of cells in the shape of the jars, reached by
`StoresJar::accumulated_in`; a restored cell stays bytes until read and decodes into its cell. What the running queries have accumulated waits in
`DbLocal<Db>` (a wrapper of the database-free `ZalsaLocal` that derefs to it), keyed by frame depth: `ActiveQuery`, the query stack and `attach.rs`
stay non-generic, so the diagnostics path has no database in hand and no new `unsafe` was needed; a frame that accumulates nothing has no entry.
`Db` is a parameter of `QueryRevisions`, `MemoHeader`, `ErasedMemo`, the guards, the contribution snapshot, `KeepPass` and `Read`; that was the
large part of the work and every later pillar-5 edit starts from it. Measured (cgu=1): `accumulate_rerun` (`benches/accumulate_path.rs`) 3267 -> 3012
instructions per query, plain `rerun` and `tracked_fetch` inside the layout noise. A memo's extra revisions are the same size for every database
with persistence (the map is behind an `Arc`); without it the cells are inline, a word for each accumulator.

### The spill store (2026-12-22): wave 4, with the `Held` proof

Today the store is `static STORE: RwLock<Option<Arc<dyn SpillStore>>>`, shared by every database of the process, set at run time by
`set_spill_store`. A memo that was spilled holds `SpilledAt::Stored(key)`, so the store can be swapped or unset under live memos; `SpillKey`
carries a process-wide `storage: u32` only to keep databases apart in the shared store; `StoreUnavailable` is an error that exists only
because the global can be `None`; and every cold read takes the `RwLock` and clones the `Arc`.

The design is the events design: `spill(Store)` next to `jars(..)` and `events(..)`, `HasJars::Spill: SpillStore` (default `NoSpill`),
owned by the storage like the sink. A read takes the store as a token: `Memo::value(&self, spill: &S)` with `S = <C::DbView as HasJars>::Spill`
(`Memo<C>` gets no new parameter: `C` names its database view). Every caller has a `Zalsa` or a `Bound` (fetch has `zalsa` at the
`value().unwrap_unchecked()`), and the in-memory branch never touches the argument. `SpillBatch<'a, S>` takes `&Db::Spill` from the zalsa, so
`Ingredient::spill_persisted` names it through `Db`. For `NoSpill` the stored location is `Infallible`: a database that does not spill cannot
hold a stored memo, so `StoreUnavailable` and the read path are unrepresentable for it. `SpillKey::storage` goes: the store is the database's.

`value()` splits into the no-token accessor for a value that is in memory and the token-taking one that loads it. The first is the proof
that removes the `unwrap_unchecked` at `fetch.rs:118`, so `fetch.rs` is edited once for both.

What it does not remove: a real store can fail to read, and `value()` reports that as a typed `SpillError` thrown at the cold door (making
`fetch` return a `Result` is a far larger public change); and decoding still enters `rows::Scope::reading_attached()`, which is the rows
item below. Cost: neutral on the hot path (confirm with `struct_path` tracked fetch, 146); the cold read loses a lock and an `Arc` clone.
API: `set_spill_store(Some(arc))` becomes `spill(Store)` and a store that is set and unset at run time holds its own `RwLock<Option<_>>`
(cordial; port item). Not a blocker for anything above: nothing waits on the store, and RA does not spill.

Done in part (2026-12-22): `spill(Store)` on the database, `HasJars::Spill: SpillStore + Clone` (`NoSpill` if none, `Swappable<S>` for a store that
is set and unset at run time; both typed, no `dyn`), owned by the `Zalsa` and cloned into the staged storage of a restore. `Memo::value`, `encoded`
and `KeptMemo::written` take the store as a token (`zalsa.spill()`), so `SpillStore` is no longer a global, `SpillKey::storage`,
`SPILL_STORAGES`, `StoreUnavailable` and `set_spill_store` are gone, and a memory-usage report no longer decodes a spilled value to size it. The
`unwrap_unchecked` at `fetch.rs` is gone without a `Held` type: the producers of a refreshed memo (execute, cycle initial, specify, hot hit) each
build it with `Memo::new(Some(value))`, but a `&Memo` does not remember that, so a proof would need the memo table to return the value it was
given, a change to the table's insert. The fetch asks the memo for its value once (`value(spill)`), and a memo with none (which the producers do
not make) is fetched again from a cold, out-of-line function; the hot path pays one branch (`tracked_fetch` 240 -> 243, 1.25%, persistence).
Still open: `Held` proper (the table returns the stored value).

Rows Stage A done (2026-12-22): `Memo::value` and `KeptMemo::written` take the `Zalsa` (which holds the store and the rows ingredient) instead of the store, and a decode enters its rows `Scope` from `RowsIngredient::table_of(zalsa)`. `Scope::reading_attached`, `attach::attached_rows` and the `ATTACHED_ROWS` thread-local (an `Arc` clone and a swap at every attach) are gone, so a decode no longer depends on `attach`. `tracked_fetch` (persistence, cgu=1) 243 -> 216 instructions, because the attach no longer makes the clone. Underneath, the rows context is still the thread-local `Scope`; B and C remove it.


### The rows context: a named floor, and what promotes it (2026-12-22)

`rows.rs` is a thread-local `Context { table, writing, scratch }`, entered by a `Scope` (a save, a restore, or the decode of a memo value,
where the table is the attached database's: `Scope::reading_attached`), and reached by free functions (`intern`, `read`, `cached`, `shared`,
`known`/`remember`, `with_scratch`) that return `None` when there is no scope. Rust-analyzer uses it: `next_solver/saved.rs` writes a type as
a row from inside its `Serialize`, and `hir-ide` toggles `set_writing`. It is cold (save and restore only), has no `unsafe`, no panic a caller
can reach (four `expect`s on limits and internals), and is covered by `rows_threads` and `salsa_rows`.

Why it is a thread-local: a `Serialize` impl is given a serializer and nothing else. serde has no channel for a database, so the value's own
code has no way to be handed the table. And a `thread_local!` cannot hold a `Db`-typed value, so the typed parts (`shared<T>`,
`with_scratch<T>` by `TypeId`, the address-keyed `known`) are erased by necessity, not by choice.

Pragmatic concession, and what it costs today: (1) a `RowId` is a bare number, so a row of one state read in the scope of another reads
the wrong bytes, which then fail to decode: an identity gap of pillar 1 that no check closes; (2) a decode of a memo value depends on the
attached database, so `attach` (wave 4: "attach misuse becomes a typed error") cannot be removed while a value can be decoded; (3) `known`
keys by address and `TypeId`, correct only because what RA asks about is interned and outlives the save epoch.

Moved into the principled-win column (decided 2026-12-22): the context is passed through the codec call instead of found, in three stages.

- **A. One decode capability, with the spill token (wave 4).** The token that `Memo::value` takes for the store (above) is the capability to
  decode: it carries the store and the table of rows, both reached through the typed jars (the table is an ingredient of the database). A
  decode enters its `Scope` from the token, so `reading_attached` and the dependence of a decode on `attach` go; the write side already has
  the inspection. Underneath it is still a thread-local, so no user code changes. Measured on `persistence` restore.
- **B. A codec that is given the context.** The macros already take `serialize = path, deserialize = path` for a persisted output, with
  the signature `(value, serializer)`. A codec form takes the context as well: `save(&self, ctx: &RowWriter<'_, Db>, serializer)` and
  `load(ctx: &RowReader<'_, Db>, deserializer)`, with a blanket adapter for any `Serialize + Deserialize` output (no rows, no change). The hard
  part is a row-using type inside a serde-derived container: a derive cannot pass a context, so a `salsa::Persist` derive (the serde shape,
  with the context threaded to each field) is needed for those containers, and RA's row-using types (`next_solver/saved.rs`, `intern`) move to
  it. That is the effort; it is an RA port, which we own.
- **C. Delete the thread-local.** With the context in the call, `RowId` is branded by the table (`RowId<'t>`, so a row of another state does
  not type-check), `known` is a field of the writer rather than an address map in a thread-local, and `shared<T>` and `with_scratch<T>` become
  typed lists declared on the database as `scratch(..)` is, with no `TypeId`. `CONTEXT`, `Scope` and `LOCAL` are deleted.

Order: A with the spill store; B and C after the accumulated map and wave 3, since B is a macro and port change that wants the layers below it
settled. Containment until C: nothing new in salsa depends on the thread-local, and each stage is measured in instructions on `persistence`
and `rows_threads` before it is kept.

### Rows Stage B: sizing the port, and a second route (2026-12-22)

What RA does with rows is small and sits in leaf types: `Symbol` (`intern/symbol.rs`), `Interned<T>` (`intern/intern.rs`) and `Ty`
(`hir-ty/next_solver/saved.rs`) call `known`, `intern`, `remember` and `cached` from inside their own `Serialize`/`Deserialize`, and
`set_writing` is toggled by two tests; 32 call sites in all. Those leaves are held by serde-derived containers all through the persisted types
(every struct and enum with a `Symbol`, a `Name`, or a `Ty` in it).

- **Route 1, the plan's (a `salsa::Persist` derive that threads `&RowWriter<'_, Db>` to each field).** Typed all the way: `RowId<'t>` is branded, `known`
  is a field of the writer, no `TypeId` for scratch. The port is every persisted container in RA, not the three leaves: each derive of
  `Serialize`/`Deserialize` over a type that reaches a leaf becomes `Persist`, and each hand impl is rewritten. That is the effort the plan names;
  it is hundreds of types, and every one of them gains a database parameter.
- **Route 2 (serde does have a channel: the serializer).** `salsa` serializes a memo through a forwarding `Serializer` (and `Deserializer`) that it
  owns and that holds the writer (reader). A leaf asks it by a helper, `rows::write(serializer, key, bytes)`, which is a call on a plain serializer
  that writes the bytes in full, and on the forwarding one writes the row's number; the read side is the same with the table. Containers are
  untouched, because serde passes the same serializer down through `serialize_element`/`serialize_field`. The thread-local, `Scope` and `CONTEXT`
  go; `known` is state of the forwarding serializer. What it costs: the forwarding layers (about 30 methods and seven compound types for the
  serializer, and visitor and seed wrappers for the deserializer; mechanical, monomorphized, no `dyn`), and the row number is not a branded
  `RowId<'t>` where it crosses a serde format (the brand holds inside the writer and reader and not across the bytes, which no type carries
  in either route). The leaf calls are `Symbol`, `Interned`, `Ty`: three files.

Route 1 closes pillar 1 for the row number in the type of every container and is the larger port by two orders; route 2 closes the same
hole at the serializer, and keeps serde's derives. Neither is started: they differ in what RA becomes, so this is decided before the first line.

### Rows Stage B, route 1 chosen; first stage built (2026-12-22)

Decided: route 1. The point of the plan is guarantees that salsa passes up to RA, and a serializer that smuggles the context (route 2) leaves
the client's types as unguarded as they were. Argument for it beyond taste: only a context in the call can carry a lifetime brand (RA builds
a row's type with `Ty::leak` to `'static` and `alive` back, because nothing says the database is the same), and a context in the call is what
removes the thread-local's lookups from a restore.

Built, with the thread-local still underneath so that nothing in RA breaks until it is ported:

- `rows::RowWriter<'t>` and `rows::RowReader<'t>`: the capabilities of a save and of a read (`intern`, `known`, `remember`; `read`, `cached`).
  The writer holds what its save decided of the things it met, so that is a field of the context and not an address map on the thread.
- `salsa::Persist`: `save(&self, &RowWriter, serializer)` and `load(&RowReader, deserializer)`, with `Saving` and `Loading` as what a serde
  container is given in place of a part, impls for the std containers (`Option`, `Vec`, `Box`, `Arc`, tuples, the primitives, `String`) and `Serde<T>`
  for a part that names no rows.
- `#[derive(Persist)]` (structs of every shape, enums of every variant shape, generics): every field is `Persist` (a bound, so a field that is not
  is an error and never a part silently written without rows), or `#[persist(serde)]`. Read back from the fields in order, as `rmp_serde` writes them.
- `function::Configuration::serialize`/`deserialize` take the context, and the macro picks `Persist` for an output that has it and serde for one
  that does not (an `&self` method on the value is found before an `&&self` one), so a persisted query whose output has no serde at all works.
  The six call sites pass a writer (with the table where the save has one, `into_nothing` for a spill or a comparison) or a reader of the database's table.

`tests/salsa_persist.rs`: a query whose output has no `Serialize`, whose leaf `Tree` writes rows through the writer it is given, is saved at
under a third of its size in full and restores, including after an edit and a second save. Done after it: Stage C (below), which deleted `CONTEXT`, `Scope`, `LOCAL` and the free functions. Open: the RA port of `Symbol`, `Interned` and `Ty`.

### The proc-macro audit (2026-12-22)

Scope: `components/salsa-macros` and `components/salsa-macro-rules`: what the code they generate holds of `unsafe`, panics a caller can reach, and
erasure. Nothing in the macro crates themselves is unsafe (the `unsafe` in `lib.rs` and `options.rs` is the user-facing `unsafe(..)` option syntax).

Generated `unsafe`, by kind:
- **Markers, structural, kept:** `unsafe impl Retained` and `SalsaValue` for input, interned and tracked structs and for the derives (`retained.rs`,
  `salsa_value.rs`). One per type, and each is a statement about the type's own fields, which the derive checks; they are the census's `unsafe_marker`.
- **Opt-in by the user, kept and named:** `Erasure::unchecked()` under `unsafe(non_salsa_values)` and `prove_safe_to_retain_manually`
  (`salsa_value.rs`, `tracked_fn.rs`). The user writes `unsafe`; the macro only forwards it.
- **Removed:** `unsafe impl Send` and `Sync` for every interned struct. The struct is an id and `PhantomData<fn() -> &'db ()>`, which are both
  already, so the impls added nothing and could only have made a wrong one possible.
- **Removed (2026-12-23):** `unsafe` on `HasStorage` and `ZalsaDatabase`, with its three impls (`db.rs`, `DatabaseImpl`, the blanket). See the
  audit below: no `unsafe` block relies on it.

Generated panics a caller can reach:
- **`unexpected_cycle_initial!`: `panic!("no cycle initial value")`.** Unreachable by the strategy invariant (a query with no `cycle_initial` has the
  `Panic` strategy, and its cycle is reported before `cycle_initial` is asked), but not by type: three call sites (`fetch.rs`, two in `execute.rs`)
  call `C::cycle_initial` and rely on the strategy const. The typed form: the strategy is an associated type that carries the recovery functions
  (`Panic`, `Fixpoint<initial, recover>`, `FallbackImmediate<initial>`), and only the last two have an `initial`. That touches `Configuration` and every
  `CYCLE_STRATEGY` read; it is its own item (the cycle subsystem, not the plan's wave 3), measured by the cycle tests and `struct_path` rerun.
- **`supertype` `from_id`: `.expect("invalid enum variant")`.** An id that is none of the variants. The page's type id is looked up at run time
  (`lookup_page_type_id`) and matched against `TypeId`s (`LEAF_TYPE_IDS`, `cast`), the same for each struct kind. This is the one erased identity left in
  the macros: an `Id` is a bare number. It is the identity pillar's last item (ids that carry the ingredient they were made by), and cannot be closed
  inside the macros.
- **`get().unwrap()` for a singleton input:** the documented panicking form of `try_get`; the user chooses it. Kept.
- Macro-time panics (`xform.rs` parse, `tracked_fn.rs` `unreachable!`, `debug.rs` rustfmt pipe, `REVISIONS` const `NonZero`): they fail the build of the
  user's crate with a span or at const evaluation, not a running program. Kept.

Erasure: only `TypeId` as above, and `&dyn Fn` closures inside the macro crate's own code generation (not generated). No `Any`, no `dyn` in
generated code.

### Wave 3, step 1: `Decoded`, the origin read once (2026-12-22)

`OriginAndExtra` is a packed tag, an 8-byte union payload and a `u32` (13 bytes), so that `QueryRevisions` is three words. A safe enum of owning
pointers needs its own discriminant: 16 bytes, so `QueryRevisions` grows to four words (+33% on every memo). That is a size cost and not a cost in
instructions, and it is not paid. Instead the tag's meaning is read in one place: `decode()` returns `Decoded` (`Direct`, `Assigned`, `Edges` with the
header if any), and `origin()` and `extra()` are safe matches on it. `unsafe` blocks in the origin read: 4 -> 1 (`zalsa_local.rs` 24 -> 21 sites).
`struct_path` rerun, tracked_fetch and discard are unchanged (2879.5 -> 2881.5, 216, 2917.6). The typed output edge (step 2) is next; it changes
`PackedQueryEdge` and so is measured on `persistence_gain` and `wide_queries` before it is kept.

### Wave 3, step 2: the origin's panics made total, the output edge's token (2026-12-22)

The pattern here is a ZST that says what the code that holds it already knows, not a wider representation: no discriminant is added and no bits are
packed. Three panics in the origin code had no fact to hold, only a shape that the caller could not state, and are gone:

- `get_or_insert_extra().unwrap()` became `with_extra(f)`: when there is no header, `f` runs on the new header before it is installed, so nothing
  looks the header up afterwards.
- `clear_edges`'s `panic!("assigned query origins have no edges")` returns: an assigned origin has no edges, so clearing them is done.
- `validate_specified_value`'s `assert_eq!`/`panic!` on the origin shape: the memo at an output key is a shared slot, so its owner is data and no
  type can state it. The function is total: only a memo that `executor` assigned is verified by it; any other is left for its own origin to verify.

The output edge's kind is not made a token, and the reason is the file: a saved edge names its ingredient by a number that restore checks only
against the index range (`QueryEdge::saved`), so no proof that it is a function exists at restore without a registry pass over every edge, a cost
paid on every restore to remove one check on a cold path. `mark_validated_output` keeps its `is_function` test, and its `debug_assert!(false)` is
gone: a saved state could reach it, and a wrong state is not a bug here. `QueryEdge::output` taking a `DatabaseKeyIndex<Function>` (outputs are
only made by `specify`) is the producer half and is cheap, but without the consumer half it is a type that says nothing to the reader.

### The cycle strategy is a type (2026-12-22)

`Configuration` lost `CYCLE_STRATEGY` as a thing the macro writes, and `cycle_initial` / `recover_from_cycle`: it has `type Cycle: CycleStrategy<Self>`
(`CYCLE_STRATEGY` is now its provided value, so every read of it is as it was). A query that cannot recover has `NoRecovery`, which has no functions
to call; one that can has `Recovers<R>` where `R: Recovery<C>` (`initial`, `recover`, `IMMEDIATE`), which the macro implements on the configuration only
for a function that has `cycle_fn`/`cycle_initial`/`cycle_result`. `unexpected_cycle_initial!` and its `panic!("no cycle initial value")` are gone,
along with its identity-valued twin's use. What differs by strategy is two bodies, run through a sealed `Dispatch` of the strategy: `run` (the query
once, or to a fixpoint) and `read_in_cycle` (the panic of a query that cannot recover from a cycle that its readers made, which is the contract and not
a missing case, or the initial memo). `ClaimGuard`, `TypedSlot` and `CompletedQuery` became nominally `pub` (in private modules, so not nameable) because
the sealed trait names them. `struct_path` persistence, cgu=1: `tracked_fetch` 216 -> 216, `rerun` 2884.4 -> 2885.4.

### Rows Stage C: the thread-local is gone (2026-12-22)

`CONTEXT`, `Scope`, `LOCAL` (`src/rows/local.rs`) and the free functions (`intern`, `read`, `cached`, `shared`, `known`, `remember`,
`with_scratch`, `writing`) are deleted. What they kept per thread now lives where the type says:

- A save's decisions (`known`/`remember`) are in the table, in 64 shards, with the writer's own map in front of them (the writer is
  one save's, so a hit is a lookup in a map no other thread writes). `forget_decided` clears the shards.
- What a reader made of a row (`RowReader::cached`) is in the row's page, in a `OnceLock` per row, set once and read by every thread
  with no lock. The reader holds the table's list of pages as of when it was made (`Arc<Vec<Arc<Page>>>`), so finding the page is a
  binary search in memory nothing writes. A row that no file has yet (pending) is read through the table and is not kept: a restored
  table has only pages, which is the case that matters.
- `set_writing` is one process-wide flag (it only ever switched rows off to measure them); `with_scratch` and `shared` had no user
  left once the writer owned its state.

Measured (`benches/rows_restore.rs`, callgrind, 2000 memos, total instructions in `read_all`; `benches/checkpoints/2026-12-22-rows_restore.tsv`):

| | thread-local | context in the call (stage B) | stage C |
|---|---|---|---|
| read, each row built where it is named | 98,876,426 | 97,614,474 (-1.3%) | 90,006,102 (-9.0%) |
| `cached`, a row built once and cloned | 12,564,034 | 12,666,411 (+0.8%) | 8,348,790 (-33.6%) |

The stage B +0.8% was the missing per-thread made-cache: the first typed `cached` took a table lock on every hit. With the made-value in
the page it is below the thread-local, not level with it. `benches/rows_threads.rs` (time, ratios only) for `cached` on 1/4/8 threads:
2.4 / 2.5 / 4.7 ms, flat where the same work was 3.7 / 10 / 17 ms through the locked map. `known` of a thing that was decided is 1.9 / 2.1 / 4.2 ms on 1/4/8 threads. The other
`rows_threads` benches have no thread-local baseline taken in this session (the old API is gone), so they are recorded, not compared.

What RA must change to build: `Symbol`, `Interned<T>`, `Ty` and the two tests that call `set_writing` use the free functions and the
scope; they move to `RowWriter`/`RowReader` in the RA port.

**The brand `RowId<'t>` is not built, and the reason is the census rule, not time.** A row number is read from bytes (`RowId::new(number)` in a
decoder), so whether the table has the row is a question the bytes answer, and it stays a run-time `Option` with or without a brand; a brand
would only add that a number made by one table is not read in another, which no caller does and which `None` already answers. Moving the
check from `read` to a validating constructor is a move and not a removal (the rule: a check that moves is the pattern applied wrong). What
the typed context did remove: the thread-local, three erased maps (`shared`, scratch, `local`), and the `unwrap`s of "a scope was given".

### Where the salsa work stands at the wrap-up (2026-12-22, `HEAD`)

Census (`benches/checkpoints/2026-12-22-safety_census.tsv`, `src` and `components`), against the first count of this work (`3c35489e48`,
`2026-12-16-safety_census.tsv`): `unsafe` blocks 179 -> 64, `unsafe impl` 25 -> 13, explicit panics 92 -> 36, `assert` 59 -> 28, `expect`
63 -> 36, `unwrap` 42 -> 14. The step commits carry their own instruction tables (all neutral or better: see the `.tsv` files by date).

Done: identity of ingredients (registry, typed index); claims and blocked edges as tokens; typed memo reads; `Query`/`Made`; capability views;
the origin read once (`Decoded`) and its panics made total; the cycle strategy as a type; the accumulated map and the spill store typed;
`Persist` and the rows context in the call, with the thread-local deleted; error sizes locked; shuttle as `--cfg`; the proc-macro audit.

Closed after the wrap-up (2026-12-22):
- **Supertype `from_id` and the `TypeId` cast.** `SalsaStructInDb::cast` is deleted from the trait and its five impls; a supertype asks each
  variant whether the slot is its own (`names_a`) and builds the one that says yes. Its `expect("invalid enum variant")` and a test struct's
  `unimplemented!()` are gone; an id of no variant goes to `foreign_struct`, the one door for an id of another storage.
- **Typed output edge.** Nothing is left to type: `mark_validated_output` is total (a state that names a non-function as an output vouches
  for nothing), no panic and no `unsafe`; a kind in the edge would be a discriminant in a packed layout that was sized to not have one.

What `HasStorage`'s `unsafe` guards (audited, not assumed): not that `storage()` and `storage_mut()` are one field (a mismatch makes mutations
invisible, which is a logic bug: `Storage` is `!Sync` and `cancel_others` enforces uniqueness at run time), and not ownership. It is
**stability**: two calls of `zalsa()` on one `&Db` return the same `Zalsa`, because a handle or id made from the first is used with the second.
That is the same contract as the plain door's `foreign_handle`. **Superseded (2026-12-23):** it is not a *soundness* contract either. Every
`unsafe` block that mentions the database rests on one of three things, none of which the trait provides: the borrow (a read is of the `&self` it was
asked of, and a `&mut` write cannot overlap a live `&'db`), the `Arc` count (`cancel_others` waits for every other handle of the runtime, so
`&mut Zalsa` is exclusive whatever `storage_mut` returned), and the thread-local attach pointer, which is derived from a borrow that lives for
the whole scope. A wrong impl makes writes invisible to reads, or an id of one storage meet another, which the table answers with the typed
`foreign_handle` panic. So `unsafe trait HasStorage`/`ZalsaDatabase` were a promise nothing used, and are plain traits now (3 `unsafe impl`
fewer, one `allow(undocumented_unsafe_blocks)` fewer). What remains of the plain door is the panic, not the unsafe. The session path already has the shape (`Session` makes one `zalsa()` call and everything downstream derives from it, with
`'b`); the plain path calls `db.zalsa()` at every use.

Prototype of the proof riding (2026-12-22, `benches/query_body.rs`, persistence, cgu=1, callgrind on `rerun` only): a parent query that reads 256
cached children, written with the plain `&Db` and with `with_query` (the proof found once, each cell adopted once, each read `in_query`):
239,173 against 231,277 instructions per round, -3.3% of a whole rerun (about 31 per child read, adopt included). Top-level reads through a
session were already 17-26% cheaper than plain (`wide_queries`, `2026-12-17`). A proof that rides is cost-neutral or better in every
measurement; what is not measured is the macro form that gives a body its `Query` and its inputs already branded (the fetch that ran the
body already holds the guards of its inputs, so the adopt is the one cost that form may remove).

The door's fixed cost bounds what the macro form can remove: the same parent with ONE child costs 3,850 (plain) and 3,858 (`with_query`,
door + one adopt + one `in_query`) instructions per round, so `attach_query`, the `active_query` lookup and the body's own adopt together are
8 instructions net of the cheaper read. The macro form therefore changes the API (what a body is handed), not the cost: a proof that rides
is neutral at one read and 3.3% better at 256.

**The macro form, built (2026-12-23).** A tracked fn whose first argument is `&Query<'db, 'b, impl Db>` and whose key is `Branded<'db, 'b, S>`
is a query written for the proof (`tests/query_form.rs`): the macro derives the ordinary function from the signature (the database and the
struct) for everything but the body, and the body runs through `Run::in_query`. `Configuration::execute` now takes a `Run` (database, key,
the guard of the key's slot, the running query): the fetch that runs the query has the slot, so the key is branded with nothing looked up and
no `Result` to handle, and the `with_query` door (attach, `active_query`) is not entered. Limit for now: one salsa-struct input (no interned
tuples, no unit input). Measured in one binary (`nested_*_256`, instructions per round): plain 235,019, `with_query` 234,547, Query form 234,419.
The 3.3% of the first prototype did not survive a rebuild (plain got cheaper, `with_query` dearer between binaries): a proof that rides is
**neutral** at this size, and what it buys is type safety (no `zalsa()` call, no `Result` on the key), not instructions.

**Lifetime-free handles in memos (2026-12-23, exploring replacing `Retained`/`SalsaValue` and the `Erasure` transmutes).** A handle kept with no
lifetime (`Detached`) is `'static`, so a memo that holds only those needs no marker and no transmute: `Erasure::lifetime_free()` is checked by
the compiler. What the `'db` of a handle never gave was *which storage* (two storages of one type share a region; that is the plain door's
`foreign_handle` panic); what it does give is *not stale*, which matters for mortal kinds (tracked structs) and not for immortal ones (inputs,
interned: `Fate::open` is total). Cost of reading such a handle through the checked door (`Query::attach`: storage nonce, then the slot) against
the branded key (`nested_kept_256` vs `nested_proof_256`, same binary): 244,254 vs 240,414 per round, +15 instructions per handle (+1.6%). That
check is the one a token from the fetch would remove (a handle read out of a memo of this storage is of this storage), which needs the
storage to be a type-level fact and not a nonce: the open design question.
Measured (the compare removed in a scratch edit, reverted): `nested_kept_256` 243,485 per round against 244,254 with it, so **the identity check is
3 of the 15 instructions** and the other 12 are not identity: `Zalsa::open_for` is `inline(never)` with persistence, so each attach is an
out-of-line call. A type-level identity therefore buys the compare and, more, the unsafe (no marker, no transmute); the instructions come from
inlining the immortal-kind open. Design consequence for the macros: a handle that a memo holds names its `Db` (`Detached<D, Db>`), and a tracked fn
is generic over its database, so the macro writes the `Db` where the user wrote `_` (as it already writes `'db` for an elided lifetime).
One live storage per `Db` type (a lease taken where the storage is made, not by the staged storage of a restore) is what makes the type an identity.

**Built (2026-12-23): storage identity as a type.** `Detached<D, Db>` names its database by type and holds only the id (8 bytes, was 12); the
storage nonce is gone from it, and with it `OtherStorage`, `AttachError::OtherStorage`, `to_db`'s `Result`, the `INTO` thread-local of a
restore, the attach nonce and `attached_nonce`, and the assert in `Movement::player` that a player's handle is of the movement's storage.
What makes the type an identity is a `Lease<Db>` taken where a storage is made (`Zalsa::new`; the storage a restore stages takes none): one
cold check, at the one place, replaces every per-use comparison, and a second live storage of one `Db` type is a panic at its creation that
says to give it a type of its own. A tracked fn that returns a handle writes `_` for its database (`-> Detached<Node<'static>, _>`) and the
macro writes the `Db` there, as it writes `'db` for an elided lifetime. Misuse that was a runtime `Err` is a type error
(`tests/compile-fail/detached_of_another_database.rs`); the tests that built a second database of one type to see that error now use a type
of their own, or are gone where the case cannot be built. Open: a struct field that names a handle names the concrete database, and a query
generic over `impl Needs` cannot read it (E0308), so a query that reads such a field is written over the one database it is of; the
`SharedBox` publication check (`delete.rs`) still compares a nonce and can become a type the same way; the interned kind's fields and
memos holding lifetime-free handles, which is what removes `Retained`/`SalsaValue`, is next.

**The generic-database tension, closed (2026-12-23).** `salsa::Identity { type Is }` is made by `#[salsa::db]` (`Is` is the database's own type) and
is a supertrait of `Database`, so a trait of yours can pin it: `trait Needs: salsa::Database + salsa::Identity<Is = MyDb>`. A field that holds
`Detached<Cell, MyDb>` is then the handle a query generic over `impl Needs` reads and attaches (`Detached<_, <DB as Identity>::Is>`, which is
what the macro writes for `_`), with no change to how the query is written. Measured (`nested_kept_256` against `nested_proof_256`, same
binary, instructions per round): **240,410 for both**: a stored lifetime-free handle, attached, costs the same as the branded key. The
15 instructions of the first measurement were the nonce compare (3) and an out-of-line `open_for` (12; attach calls the kind's own inline
`open`, which is total for the immortal kinds and so for interned and input structs).

What cannot ride in a plain `&Db` is a generative brand: `'b` has to be fresh per door, which is a closure (`with_session`, `with_query`) and
not a value, so a plain `&Db` can only be turned into a proof at an entry, never carry one. What that leaves for the plain door is the
`foreign_handle`/`foreign_struct` panic, which goes with the last plain door (a read that takes `&Db`), and not an `unsafe`.

Still open, by name:
- **`Held` proper** (the spill table returns the stored value): internal.
- **The storage brand on the plain path (pillar 1)**, with `HasStorage`, `foreign_handle`, `foreign_struct` and `jar_not_registered` behind it;
  then liveness on the plain path (2), `views`/markers (3), `Reader<'e>` (6), frozen-field setters and `attach` (7). Pillar 1 changes what
  every client call takes (a session or branded handle, where `&Db` is today), so it is the one the RA port must wait for.
- **Overlapping variants of a supertype** are found by a registration-time `assert_supertype_no_overlap` over `LEAF_TYPE_IDS`: a compile-time
  check needs equality of `TypeId` in a `const`, which stable does not have.

## Measuring in rust-analyzer

The RA fork pins this branch; measure there by pushing the branch and updating the pin in `Cargo.lock`, never by a path override, and
only when asked for. The first comparison (RA `ea51bbb84f`, salsa `3c288f41` against `c205fc7a`) is in `../rust-analyzer/benches/`:
hir-ide hits +0.5% to +2.8% per item, colds -1.4% to +1.0%, `.text` +1.6%; the whole-program `bench-persist` is the next number.

## Standing rules

- A type closes an item, not a better check. "A checked variant" is not a step.
- No new `unsafe`; if a step needs one it is stopped and discussed. Panics and checks count in the census as much as `unsafe`.
- Focused tests per step (`--lib`, `--test NAME`); the whole suite and Miri at the end of the plan.
- Each step is committed with its census and instruction numbers; checkpoints are tagged only when asked.


## The sweep that removes `SalsaValue`/`Retained` for salsa's own handles (2026-12-23)

Measured by removing the six macro-generated impls (inputs, interned, tracked): **93 test/bench/example targets** (95 files; 401 errors, 211 of them
"can't be kept across revisions", 188 "higher-ranked lifetime error") stop compiling, and 6 of those files are already session-based. What breaks
is a tracked fn whose output is a salsa struct (~170 fns) and a struct field that holds another struct's handle (~40). The unchecked impls on the
macro-generated structs are not the claim to remove (an id-only newtype is what a macro can state); what goes is what lets a `'db` handle be
*stored*: the derives, the 45 container impls, and the dispatch arm `Erasure::retained` for salsa's own handles. Stored, a handle is
`Detached<S<'static>, Is>` (`'static`, so the compiler proves the memo holds no borrow) and is opened by the query that read it with its `Seared`
(`Query::open`, built, tested against a maker that stops making the struct), or by the checked `attach`.

This is the same sweep as removing the plain doors: the call sites that change are the same ones. So each file is ported once, to the session
or query form, with its stored handles `Detached`, and the impls are deleted in the last commit of the sweep. A tracked fn in the crate's own unit
tests cannot take the query form (`Session` in its signature makes a variance cycle in the crate that defines it): it is written in the ordinary
form with `with_query` inside, as `tests/session_query.rs::make_node` is. Ported: `function/outputs.rs`.

**Done (2026-12-23, `529159d6`).** The six impls are gone and every test, bench and example compiles and passes without them (the targets are
ported to the ordinary form with `with_query`/`with_session` inside and `Detached` in the signatures and fields, not yet to the query form: that is
the plain-door sweep). Shapes that were not mechanical, for the next ports:

- A handle field names the database, so a file whose tests share one `Needs` across several database types must split: the field's database
  type is in `Needs` as `Identity<Is = Db>` (`cycle_tracked`), or the struct moves into the one test whose database it names (`interned-revisions`'
  `NestedInterned`), or the shared trait's output stops being a handle (`tracked_assoc_fn`: two database types, so a `u32`).
- A cycle initializer or recovery function is generic over the database (`fn initial<D: Needs>(db: &D, ..) -> Detached<S, <D as Identity>::Is>`):
  a closure cannot return a type that borrows its argument's type parameter, and `_` is only understood in the tracked fn's own signature (not in
  a method of a `#[salsa::tracked] impl`: there the concrete database is named, and must be at least as visible as the method).
- `Detached` is serialised only for a struct that is serialised itself (`D: Serialize`, `D: Deserialize`): a file never holds a handle of a
  struct it does not hold. This keeps `incomplete_persistence` a compile error for a stored handle.
- `Debug` of a `Detached` is `Detached(Id(..))`: the syntax-tree dumps in `examples/calc` lost the struct names (the ids are the same).

Lesson from the lease commit (`76671090`): it was pushed after a targeted subset and 148 tests in 21 persistence targets failed with the
lease panic ("give each database that is alive together its own type"). A change that is global in effect (a process-wide rule, an impl removed)
needs the targets that exercise that rule, named by what they do (persistence tests keep two databases of one type alive), not by the files the
change touched; fixed in `87fb98b5`.

Left: the derives, the 45 container impls and `Erasure::retained` stay for handles into foreign collections (RA's `Symbol`/`Interned<T>`); the
plain doors; the diagnostic for an output or field that lacks the lifetime-free proof is still "higher-ranked lifetime error".

**Done (2026-12-23): the marker and tracing machinery is gone** (decision: RA, "jung", is refactored to be salsa-native, so no escape hatch is kept
for it). Deleted: `SalsaValue`, `Retained`, `Trace`, `Tracer`, `Handle`, `Marker`, `Uncollected`, `pinned` (`Pinned`/`Shared`/`retain`), the ~50
container/tuple/primitive impls, every `trace_*` hook (ingredient, ingredient_at, function, memo, layer_slots, column, input, interned,
tracked_struct, database, zalsa, `Exclusive`'s walker), `Erasure::retained`/`unchecked` and the erasure dispatch, the two derives and the
`#[salsa_value]`/`unsafe(non_salsa_values)` options, the macro-generated assertions, and the `rustc_type_ir`, `rayon`, `ordermap` features (`rayon`
is a dev-dependency now). `Exclusive` is the borrow proof and nothing more. Every stored output and field takes `Erasure::lifetime_free()`, so
the compiler is the check: a `'db` in a stored type is a compile error. `unsafe impl` 56 → 7 (what is left is not marker traits).

Ports that were not mechanical: `compile-pass/tracked-methods.rs` outputs are `Things<'static>`; persistence tests that restore while the saving
database is alive now `drop(db)` first (`salsa_rows`, `session_cancellation`: the lease rule, same lesson as above).

**Done (2026-12-23, erasure): `Erasure` and its four transmutes are gone.** `Configuration::Output` (function) and `Fields` (interned,
tracked) are plain `'static` associated types, not GATs: nothing is erased or restored, `fields_erasure`/`output_erasure`, `to_internal_data`
and `from_internal_data` are deleted, and so are the macro-generated families. `Family` lives in `frozen.rs` (its only user besides `scratch`,
which has its own `At`). A `'db` in a stored type is now "use of undeclared lifetime" at the user's own type
(`tests/compile-fail/tracked_fn_return_ref.stderr`), which closes the diagnostic item. `transmute` in src: 6 → 2 (`frozen::shrink`, one more).
A tracked fn in a trait impl cannot return `Self::Output` when the trait is generic over `'db` (`tracked_assoc_fn` returns `u32`).

Lease fallout, again: 19 tests in `salsa_container`, `salsa_container_sets`, `salsa_persist`, `salsa_owner_index`, `salsa_spill_errors` (and
`salsa_rows`, `session_cancellation`) kept two databases of one type alive; fixed with `drop(db)`. The full suite (917 tests, all features) passes.

Left: the plain doors; `frozen::shrink` and `scratch` casts; `Detached` Debug naming the struct.

## Plain-door sweep: triage and ports (2026-12-23)

Rule for every test file: ask whether it still tests something that can go wrong. Delete what tested an invalid state we made
unrepresentable (`plain_door.rs`: a forged or foreign handle read through `&Db`; it goes with the door); turn "this misuse is
refused" into a trybuild case; merge files that are one test in several spellings; port the rest to the session/query form
(`with_session`, `Query`-form tracked fns with `Branded` keys, `_in` getters, `Detached` + `to_db` only where a setter needs a plain
handle). Added `Input::new_in(session, ..)` (the session form of the constructor) so a port reads like the original.

Batch 1 (ported): `tracked_fn_on_input`, `tracked_fn_on_interned`, `tracked_fn_on_tracked`, `tracked_fn_constant` (the
`tracked_custom_db` fn was a duplicate of `tracked_fn`: merged), `tracked_fn_return_ref`, `input_default`, `mutate_in_place`,
`input_setter_preserves_durability`, `session_names_with_trailing_underscore`.

Batch 2 (ported): `input_field_durability`, `tracked_fn_high_durability_dependency`, `tracked_fn_no_eq` (Query form), `durability`
(db form, session entry `run`).

**Design gap found while porting.** The Query form takes the query and at most one `Branded` struct, and there is no `in_query` for a
query whose several arguments are interned. So a multi-argument query stays in the `db` form, and a body that calls another query
(`add(db, a, b)`) is calling the same free fn that is the plain door from outside. Callers from outside can all go to
`with_session` + `in_session` now (they intern the arguments in the session); the free fn itself cannot be deleted until a query body
can call a multi-argument query without a `&Db` (an `in_query` that interns its arguments, or a query form for several keys).
That is the decision to make before the doors are removed from the macros.

**Gap closed (2026-12-23).** A multi-argument query now has `in_query(query, args..)`: the arguments are interned in the query's own
storage and the value comes back `Seared`, the same proof as the single-key form. A `db`-form body reaches it with `with_query`
(`durability.rs`), so a body no longer needs the free fn to call another query. What is left before the plain call door can leave the
macros is porting the remaining callers.

Batch 3 (ported): `synthetic_write`, `tracked_fn_on_input_with_high_durability`, `tracked_fn_interned_lifetime`,
`tracked_method_inherent_return_ref`/`_deref` (a method is read through `Input_test::handle().fetch(session, key)`),
`tracked_with_struct_ord`. `tracked_struct_db1_lt` tests only that the types compile and needs no port.

**What still pins the plain getters.** A multi-argument query is defined in the `db` form (the Query form takes one `Branded` key), and its
body reads its arguments with the plain getters. The plain getters, and so the `foreign_handle` panics behind them, cannot leave the
macros until a multi-argument query has a Query form: its arguments are `Detached` (they are interned, so they are `'static`), opened in the
body by `query.attach`, which is total for the immortal kinds. That is the next macro change (`query_view` in `tracked_fn.rs` accepts
only one `Branded` argument; `Run::in_query_keyless` is the body runner to extend).

**Multi-key Query form built (2026-12-23).** `fn f<'db,'b>(query: &Query<..>, a: Branded<'db,'b,S>, .., n: u32)`: the macro's view of the
function keeps each salsa-struct argument in the interned key as `Detached<S::Static, ()>` (made by `Branded::keyed`; `()` because the
key's interner is the storage's own and the jar of a function is generic over the database), and the body is given each `Branded` again by
`Query::reopen`, which looks nothing up but the slot (`S::guard`) and is bounded to immortal kinds (inputs, interned): a tracked struct can
be gone when a key naming it is run again, so tracked arguments stay in the `db` form. `in_session`/`in_query` of such a function take the
arguments `Branded`. Test: `tests/query_form_keys.rs`. Not yet measured in instructions against the `db`-form call.

**Multi-key measured (`benches/multi_key.rs`, since deleted with the database form it compared; callgrind, 1024 cold pairs, toggle-collect on the run fns):** db form 2,366,884 instructions,
Query form 2,304,468 (-2.6%, 2250 vs 2311 per pair), including the two adopts per call that the Query form needs. Cost neutral or better.

**Sweep, 2026-12-23 (batches 4 on).** Added `get_in` (singleton input in a session), `accumulated_in`/`try_accumulated_in` (read accumulated
values in a session or query; arguments as `in_session` takes them), multi-key Query form, `Branded::id`/`keyed`. Ported: the whole `cycle_*`
family (callbacks that are given plain keys open them with `with_query` + `query.adopt`), the `accumulate*` family, `salsa_accumulators`,
singleton, hash_collision, database-drop-panic and others. Triage outcomes: `panic-when-creating-tracked-struct-outside-of-tracked-fn`
became a compile-fail (`tracked_struct_new_outside_a_query`: `new_in` needs a `Query`); `cycle_specify` can no longer re-specify the kept
item of the previous iteration (specify needs the `Made` proof), so it converges on the value read through the specified item instead; the
exact-id event logs of the cycle tests were unchanged by the port. Still on the plain doors: ~130 test files, the large persistence/
accumulator-reuse/spill files, benches and examples. A `sub()` that silently misses (a replace with no assert) leaves the plain call in a test;
the compiler will find those when the plain doors are deleted.

**Open, found in the sweep:** a tracked struct among several arguments cannot use the multi-key Query form: `Query::reopen` is bounded to
immortal kinds, and a tracked struct can be gone when a key that names it is run again. `tracked_struct_with_interned_query::join` stays in
the `db` form (it was the test for a freed tracked id reused by a new struct). The way to close it is an `open` that returns `Gone` at the
runner plus a rule for what a dead key means to the runner (the single-key path already treats a gone key as changed in
`maybe_changed_after`).

**Tracked methods in the Query form (2026-12-23).** A method whose first argument is a `Query` and that has no receiver is lifted by
`#[salsa::tracked] impl` to a function of the module named as the jar of a method is (`Type_method`, `Type_Trait_method`), and the tracked
fn macro takes it from there, so every option, key shape and return mode of a free fn works on it. It leaves the impl (a trait that the impl
is of cannot require it), declares its own lifetimes, and `Self` in its body is the type written out. Methods with `self` are the db form
and go with the plain doors; the tests that had them are ported to this form.
