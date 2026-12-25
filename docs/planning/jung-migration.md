# Migrating jung to the typed bachata API, to capitalize and not only to compile

For the rust-analyzer fork (`jung`, branch `persistence`, local commits, `cargo +nightly`). Written 2026-12-24 from bachata `typed-layout`
at `2e7e7c2f`. Nothing here has been compiled against jung: the facts about jung are from reading its tree (counts below), and every
"confirm" is a thing to read first.

## Where jung is

- Pinned to `crumplecup/salsa` branch `detached-handle` at `757c9e03`, i.e. before the session API, typed memo columns, the closed-world
  database, and most of the guarantees below.
- Queries are upstream-shaped: `#[salsa::tracked] fn f(db: &dyn SourceDatabase, ..)`, layered by `#[salsa::db] trait` objects across crates.
  181 `#[salsa::tracked]`, 23 interned/input structs, about 110 `dyn ..Db`/`attach_db` sites, 178 files that mention `&dyn`.
- The session API is touched once: `ide/src/lib.rs:983` opens `with_session(&self.db, |_session| f(&self.db))` and drops the session. The
  session exists at the one place every request goes through, and nothing is threaded from it.
- It rebuilds handles from numbers: `Id::from_bits` (4 sites, `base-db/src/lib.rs`, `input.rs`: `Files::restore`), and
  `Id::from_index` once (`span/src/hygiene.rs:94`, behind `SyntaxContext::from_u32`, an `unsafe fn` whose precondition is "the number is a
  valid context").
- The safety census over `crates/` (`benches/safety_census.py ../rust-analyzer/crates`): 216 unsafe (131 blocks, 46 fns), 2,328
  panic sites. The salsa-facing part is small; the census is what to quote before and after each stage.

## What bachata guarantees now (the capital)

Each row is a guarantee that is a type in bachata, and so a thing jung may stop writing a check, a comment or an `unsafe` for.

| Guarantee | Carried by | What jung can delete once it uses it |
|---|---|---|
| This number is a slot of this struct, in this process's storage | `Id<K>` (`One<T>`, `Many`), `Detached<S, Db>` | `Id::from_bits` re-wrapping in `Files::restore`; the `FilesDump` of raw bits |
| A query is running, and this is it | `&Query<'s,'b,Db>` (`running()`) | "outside a tracked function" panics for `new_in`, `accumulate`, `specify`; `attach_db` around a query body |
| This struct was adopted or made in this session | `Branded<'s,'b,S>`, `Made`, `Slotted` | per-read validation in loops; `.unwrap()` on a key that cannot be gone |
| This struct's slot is locked for reads | `Slotted::resolved()`, `Cell::value_in(slot, session)` | repeated lookups of the same struct in a walk |
| A restored value is being decoded | `Restoring` evidence, `Id::of_restored` | any `Id` built from a number outside a decoder |
| This database can run this query | `Needs` bounds (`Has<Jar>`) on the query function | the `&dyn SourceDatabase` upcast chain; layering by convention |
| This storage is the only one in the process | `claim_the_process` (a panic on the second) | "which database is this handle of?" questions |
| This ingredient index is of this kind | `IngredientIndex<Function>` and friends | `ingredient_at(..).as_function()`-style downcasts |

Two things worth stating about the last two rows, because they change how jung is organized:

- **One storage per process, alive or not.** A second `Storage::new` in a process panics ("a second storage was made in this process"),
  even after the first dropped. A handle names its storage by there being only one. The consequences for jung are in stage 1.
- **The database names its jars.** `#[salsa::db(jars(A, B, ..))]` on one concrete struct, and a query takes `&Query<.., impl Needs>` with
  `Needs: Has<Jar>..`. There is no `&dyn Db` in a typed query. Layering becomes bounds.

## Stage 0: pin and compile, no design

Bump the pin (push the bachata branch, `cargo update -p salsa` in jung; never a path override, per the pinning rule) and fix only what the
compiler says. Expect: the `#[salsa::db]` trait objects and `attach_db` need the closed-world form (stage 3), so stage 0 may not build
whole; do it crate by crate from `base-db` upward and keep each crate's tests running. The exit is a build, not a change in behaviour.
Record the census and the instruction counts of the existing benches (`benches/CHECKPOINTS.md`) here, so every later stage has a
baseline taken from the same binary shape.

## Stage 1: the test and bench harness (decide this first)

jung's tests and benches build many databases per process (`cargo test` threads, divan samples). Under one storage per process they
panic. This is the largest practical change and it is not a type change.

- Tests: run under `cargo nextest` (a process per test), as bachata's own suite does (`tests/common/process.rs` has `each` and
  `across_restarts` for a test that needs several storages: this binary again, told which part it is, with a file between).
- Benches: one case to a process with a case argument, as bachata's were converted (`benches/persistence_gain.rs` is the model:
  `snapshot`, `restore_*` modes; whole-process counts under callgrind with `--toggle-collect`).
- A restore is "a saved state into the storage of a process that has just started". Jung's save-then-restore tests become `across_restarts`.
- Confirm: how many of jung's tests build two databases (a restore test, a rename-after-restore test): those need `across_restarts`.

## Stage 2: handles at the boundary, not numbers

This is the first stage that capitalizes on the guarantee and not only compiles.

- `base-db`'s `Files` keeps `DashMap<FileId, FileText>`, and `restore` rebuilds them from `FilesDump` bits with `from_id(Id::from_bits)`. The
  token form: store the plain handles (they are `Copy`, and `Detached<S, Db>` is the storage-checked form), and make the restore the
  saved state's own work (`SavedFile::restore`, which gives back the typed handles it decoded). Then `FilesDump` and `Id::from_bits` go,
  and with them the one place a wrong number could name the wrong struct.
- `span::SyntaxContext(NonZeroU32)` with `unsafe fn from_u32` and `Id::from_index(self.0.get() - 1)`: the guarantee is "this number is a
  valid context", kept by a comment. Make `SyntaxContext` an enum of the root editions and a handle (`SyntaxContextImpl` as the interned
  struct), serializing through the interned id inside a decoder (`Id::of_restored` under `Restoring`). `from_u32`, `into_u32`,
  `MAX_ROOT_ID` arithmetic and the `unsafe` go. Cost to measure: the `is_root` test is on the hot path of hygiene; an enum
  discriminant is not slower than a range compare, but count it (`hir-expand` benches).
- Anywhere jung keeps an `Id` or `NonZeroU32` that stands for a salsa struct (grep `salsa::Id`, `FromId`: 55 sites) the answer is the
  same: a handle, not a number.

## Stage 3: queries take `Query`, not `&dyn Db` (the big one, bottom up)

This is where most of the guarantees are gained, and where most of the work is. Do it in crate order, bottom first: `base-db`, `span`,
`hir-expand`, `hir-def`, `hir-ty`, `ide-db`, `ide`. A crate is done when it has no `&dyn` of a salsa database and its tests pass.

What a query becomes (the shape bachata's benches use):

```rust
// before (upstream form, jung today)
#[salsa::tracked(returns(ref), persist)]
fn file_item_tree_query(db: &dyn SourceDatabase, file_id: HirFileId, krate: Crate) -> Option<Box<ItemTree>> { .. }

// after
#[salsa::tracked(returns(ref), persist)]
fn file_item_tree_query<'db, 'b>(
    query: &salsa::Query<'db, 'b, impl SourceNeeds>,
    file_id: salsa::Branded<'db, 'b, HirFileId>,
    krate: salsa::Branded<'db, 'b, Crate>,
) -> Option<Box<ItemTree>> { .. }
```

where `SourceNeeds` is a trait in `base-db` with `Has<Jar>` supertraits for the jars that layer reads, and each higher layer's `Needs`
extends the lower one (`HirDefNeeds: SourceNeeds + Has<..>`). The concrete `RootDatabase` (in `ide-db`) names every jar once.

How to do it so it capitalizes:

1. **Make layering a bound.** `hir-def`'s `Needs` lists only what `hir-def` may read. A query in `hir-def` that reaches for a `hir-ty`
   ingredient stops compiling. Today that rule is a review comment. This is the main structural gain, and it costs nothing at runtime:
   the query is monomorphized over the one production database.
2. **Thread the token, do not recreate it.** The helper functions that a query calls take `&Query` (or the `Slotted`/`Branded` it
   produced), not `db`. Do not take `query.db()` and hand a plain database down: that is the old shape with a new name, and it throws away
   `running()`, so `accumulate`, `new_in` and `specify` lose their proof.
3. **Adopt once, read from the slot.** In a hot walk (item tree, def map, body lowering) call `session.adopt(handle)` or take the `Branded`
   once and read fields with `Cell::value_in(slot, session)`; do not re-adopt per read. Bachata's `wide_queries` `field_reads` vs
   `adopt_cells` is the measured difference; do the same for jung's top few walks and take the number.
4. **Do not `unwrap()` the adopt.** `adopt` is the one checked entry. Return `Gone`/`None` to the caller, or keep the `Branded` that
   proves it, as jung does today for `Option<Crate>`. An `.unwrap()` here is a new panic site where the type was meant to remove one.
5. **Do not rebuild `dyn`.** `Box<dyn Any>`/`&dyn Db` around `Needs` brings the erasure back and the guarantees with it. If a crate cannot
   name its database (a generic helper in `stdx`), it takes the token (`&Query`) or the plain data, never the database.

Confirm before starting a crate: how many of its `#[salsa::db]` traits have default methods that call tracked functions (those become
free functions over `Query` or inherent methods on a `Session` extension trait), and whether a crate's `test_db.rs` lists jars the same way.

## Stage 4: one session per request, threaded

`Analysis::with_db` already opens the session and ignores it (`_session`). Thread it: `Semantics`, `Analysis` methods and the IDE entry
points take or hold the session, so a request's reads are adopted once and the `Branded` handles flow down. This is what turns stage 3's
type safety into the instruction win; without it each call re-pays the entry check.

- Cancellation: the session says `Ok` only if no cancellation was raised while `f` ran (the comment at `ide/src/lib.rs:980`); keep that
  contract and do not catch `Cancelled` inside a session without re-raising.
- Measure with the whole-RA metrics only when asked; per change, use a small bench (`benches/` in jung, instruction counts).

## Stage 5: persistence through the container, with tokens in decoders

- Save and restore through `salsa::container` (`save`, `SavedFile::open`/`restore`) and `PersistenceExt`, not through jung's own dumps.
- A hand-written `Deserialize` for a type that holds a salsa struct is where `Id::of_restored` is allowed, under `Restoring`, and
  nowhere else. grep `from_id`/`from_bits` after the stage: any hit outside a decoder is a defect.
- The `rows` context (`salsa::rows`) is threaded, not thread-local, since bachata removed the thread-local (Rows Stage C): `set_writing`
  callers in `hir-ide` tests change accordingly. Confirm the call sites (41 mentions of `salsa::rows` in jung).
- `frozen` (`hir-ty/next_solver.rs`, 44 mentions): check that `Immutable`/`NoInteriorMutability` bounds still say what the types need.

## Stage 6: remove what the types now say

Run `benches/safety_census.py` over `crates/` and list what the stages made dead:

- the `unsafe fn from_u32` and `Id::from_index` block in `span`;
- `FilesDump` and `Id::from_bits` in `base-db`;
- every "outside of a tracked function" `expect`, every `unwrap()` on an adopt that stage 3 turned into a `Branded`;
- comments that say "INVARIANT: our precondition" for a number that is a handle now.

Do not delete a check that guards a limit (a `u32::try_from`), user input, or poison; those stay (see `tokens.md`, "What stays").

## What not to do

- **Compile by erasing.** `.erase()`, `Id::from_bits`, `of_kind`, `transmute`, `&dyn` to make a signature fit. Each is a door that the
  guarantee had closed; if one is needed, the token is missing a carrier and the right move is to ask for it in bachata.
- **Check at the use, again.** If a function takes a `Branded` and then re-checks it is live, the check is wrong, or the token is.
- **Port everything and then measure.** Each stage is judged alone, in instructions, old binary and new binary built the same way. A stage
  that is slower is not done.
- **Push or merge across the repos by default.** jung stays as local commits; bachata is pinned by pushing its branch and updating the
  jung lock pin, never by a path override.

## Order and exit criteria

| Stage | Exit |
|---|---|
| 0 pin | builds crate by crate; census and bench baselines recorded with the binary kept |
| 1 harness | the whole suite passes under a process per test; every bench is a case per process |
| 2 handles | no `Id::from_bits`/`from_index` outside a decoder; `SyntaxContext` has no `unsafe` |
| 3 queries | no `&dyn` salsa database in a crate; each crate's `Needs` lists only what it reads |
| 4 session | the IDE entry threads the session; the top walks adopt once; instruction table per walk |
| 5 persistence | one save path, one restore path; decoders are the only `of_restored` |
| 6 sweep | census delta quoted; every removed check justified by a type |

## Identity carriers and reclaimed interned values (2026-12-25)

Jung's `bachata-carriers.md` found two things; both are in bachata now.

- **Interned structs may be generic over a static identity** (`Path<'db, Is: 'static>` holding `Detached<Name<'static>, Is>`), so a lower
  crate can store links without naming the application's database. The macros keep the type parameters through storage, keys, handles,
  persistence and single-key query wiring; a `DbA` link cannot build a `Path<DbB>`. Not done: several-key query interners, and
  checking inputs and tracked structs with type parameters.
- **An interned kind is not immortal unless `revisions = usize::MAX`.** A link (`Detached`) to a reclaimable interned value is one of
  three things when it is attached, and `attach` says which without panicking and without waiting for a lock:
  `Ok` if the slot is retained in this revision (it was interned or verified in it); `Err(Replaced)` if the slot was reused for
  another value; `Err(Unretained)` if it still holds the value but nothing has retained it in this revision, so it could be reused
  while read. A link is retained by reading what made it: the query that interned the value (verifying its memo retains the slot, or
  finds it reused and runs the query again). So jung must not keep a link across revisions and attach it blind: read through the query
  that produced it, or handle `Unretained`.
- **`Query::attach` records a dependency on the slot** (as interning does), so what a query makes from an attached link is verified by
  retaining the slot again and is made again if the slot was reused. Before, a memo made from an attached link kept answering about a
  value that was gone (`tests/interned_query_attach.rs`, which fails without it).
- **Still open:** a multi-argument query reopens an interned argument from its key without a check, and a link stored in the field of
  another interned struct is not retained by that struct being; both need the retaining to follow the edge (see `tokens.md`).
- **Cost:** the check is +2 to +6 instructions per attached interned read (`struct_path` `interned_field` 59.2 to 61.2,
  `interned_fetch` 136.2 to 142.2); nothing else moved.
