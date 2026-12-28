# Performance checkpoints

A checkpoint is a set of instruction counts, taken at a named commit, that a later commit can be measured
against. Instructions are the same from one run to the next, so a difference of any size is a change of the
code and not of the machine; time is not, and is kept only beside them. If something is slower, the counts
say which part of the code and which commit moved: run the same scripts at the commits in between.

A count is compared only with one taken at one codegen unit (`CARGO_PROFILE_BENCH_CODEGEN_UNITS=1`). With
more, the partitioning of the code moves counts by several percent with no change to what runs.

## How to take one

    CARGO_PROFILE_BENCH_CODEGEN_UNITS=1 cargo bench --features persistence --bench persistence_gain --no-run
    CARGO_PROFILE_BENCH_CODEGEN_UNITS=1 cargo bench --features persistence --bench wide_queries --no-run
    benches/checkpoint.sh      <persistence_gain binary> <label> > benches/checkpoints/<date>-persistence_gain.tsv
    benches/checkpoint_wide.sh <wide_queries binary>     <label> > benches/checkpoints/<date>-wide_queries.tsv

The binaries are the files `cargo bench --no-run` names. To measure an earlier commit, build with its `src/` and
`components/` (the macros generate code that the library has to match) and the bench files of the commit measured
against, then put the tree back.

`persistence_gain` counts the timed part of each case only (set-up is not counted). `wide_queries` counts the whole
process, so only the difference of a plain case and its session case (`X` and `X_in`) says what a read costs.

## The census of unsafe and panic sites

The type-safety work (proof tokens in place of `unsafe` and of checks that panic) is measured by a count of sites, and
each change says what it did to it, beside its cost in instructions. It is a count of text, taken the same way each time,
and not a measure of risk.

    benches/checkpoint_safety.sh <repo> <rev> <area>=<dir>[,<dir>...] ...  >> benches/checkpoints/<date>-safety_census.tsv

e.g. `benches/checkpoint_safety.sh . HEAD salsa=src,components`, and for the fork
`benches/checkpoint_safety.sh ../rust-analyzer HEAD hir-ty=crates/hir-ty/src intern=crates/intern/src`. It counts what the
commit holds (it archives it), so the working tree is not read. `benches/safety_census.py DIR... --files` lists the files, which is
how to find where the sites are. Not counted: comments, strings, `#[cfg(test)]` code, `tests/`, `benches/`, `examples/`, and
`mod _memory_usage` and `mod _static_assertions` (compile-time size checks over a dummy that never runs).

Metrics: `unsafe_block`, `unsafe_fn`, `unsafe_trait`, `unsafe_impl` (`Send`/`Sync` and others), `unsafe_marker` (an impl of
`Retained` or `SalsaValue`: one per type, structural, and not a debt: the container impls of `trace.rs` are 30 of them), and
`panic_explicit` (`panic!`, `unreachable!`, `unimplemented!`, `todo!`), `panic_assert` (kept in release), `panic_debug`
(`debug_assert*`), `panic_expect`, `panic_unwrap`. The *capability* count of unsafe is everything but the markers.

## Where the binaries are

The binaries a checkpoint was measured with are kept in `checkpoint-bins/<date>/` (not in git: the folder is ignored),
named by the commit they were built from, so the next checkpoint can be run against them without building the old
commit again. A bench binary is the file `cargo bench --no-run` names; the rust-analyzer ones are release builds of the fork.
Nothing is kept in `target/`: `cargo clean` takes what can be built again, and every other file with it. The fork has the same
folder, document and scripts (`../rust-analyzer/benches/CHECKPOINTS.md`), for what is measured there.

| folder | what is in it |
|---|---|
| `2026-12-14/` | `persistence_gain-*`, `wide_queries-*` and the two `rust-analyzer-*` builds of the first checkpoint below |
| `2026-12-15/` | `fetch_path-0b199cbe.{default,persistence}` (see `fetch_path.BASELINE.txt`) and `adhoc/`, the before and after binaries of single changes (accumulator, create_many, fetch with an index) |

## 2026-12-24: every bench at `48d5587d` (typed-layout)

All 31 benches, one case to a process (a storage is one to a process), instructions under callgrind at one codegen unit, binaries
`<bench>-48d5587d` in `checkpoint-bins/2026-12-24/` (`.default` for the path benches built without `persistence`). Counts are in
`checkpoints/2026-12-24-<bench>.tsv`. Cases are `--toggle-collect` on `timed*` (set-up not counted) unless the bench has its own function
(`rerun`, `verify_rounds`, `fetch_cached`, `accumulate_rerun`, `adopt_all`, `field_*`/`fetch_*`/`intern_hit`, `run_*`, `read_all`,
`timed_restored`); `wide_queries` is the whole process. The path benches are two rounds counts (1 and 5): per op is the difference over 4.

**Which features: this is a trap.** The same `fetch_path` binary source counts **39,251** built by default, **46,421** with
`--features persistence`, and **218,181** with `--all-features` (which turns on `statistics` and `detailed-trace`). `claim_path`
484,926 / 569,728 / 769,349. Build the path benches (`claim_path`, `verify_edges`, `fetch_path`, `query_body`, `struct_path`,
`slot_lookup`, `door`) by default, and everything that needs it with `--features persistence`; never `--all-features` for a count.

### Against the last counts of the same bench (same features, same method)

| bench | before | `48d5587d` | change |
|---|---|---|---:|
| `fetch_path` 1 / 5 rounds | 39,251 / 196,127 (`426e9670`) | 39,251 / 196,127 | 0.00% |
| `verify_edges` 1 / 5 | 160,346 / 801,530 (`426e9670`) | 160,859 / 804,095 | +0.32% (the layout residue of `93f07fe1`) |
| `claim_path` 1 / 5 | 483,902 / 2,752,403 (`426e9670`) | 484,926 / 2,757,854 | +0.21% |
| `edge_walk` restore (persistence) | 81,457,130 (`426e9670`) | 81,151,136 | -0.38% |
| `accumulate_path` 1 / 5 (persistence) | 790,369 / 4,807,789 (`9d4908a7`) | 790,369 / 4,807,789 | 0.00% |
| `persistence_gain`, every case | `562ffb6d` | within 150 instructions of it | 0.00% |
| `struct_path` `tracked_fetch` / `interned_fetch` / `intern_hit` / `lru_bump` (per op) | 145.2 / 136.2 / 228.2 / 314.0 (`426e9670`) | same | 0.00% |
| `struct_path` `tracked_field` / `rerun` (per op) | 87.2 / 2,503.6 (`426e9670`) | 88.2 / 2,498.6 | +1.1% / -0.2% |

Nothing the type-safety work did since `426e9670` (typed keys, no fallible doors, typed memo lookups) is slower than a rounding of
the layout, and `rerun` is 5 instructions better.

### Against the last full checkpoint (`5d8162c3`, 2026-12-17), `persistence_gain`

| case | 5d8162c3 | 48d5587d | change |
|---|---:|---:|---:|
| scratch, work 0 | 35,572,573 | 37,083,652 | **+4.25%** |
| scratch, work 1000 | 147,634,043 | 149,147,616 | +1.03% |
| scratch, work 20000 | 2,275,636,409 | 2,277,147,652 | +0.07% |
| restore unchanged | 92,505,791 | 81,151,306 | -12.27% |
| save | 150,127,113 | 143,623,031 | -4.33% |
| restore then edit 1%, work 0 | 108,913,043 | 97,106,498 | -10.84% |
| restore then edit 10%, work 1000 | 133,349,454 | 118,597,067 | -11.06% |
| restore then edit 100%, work 1000 | 261,684,648 | 243,084,353 | -7.11% |
| live incremental 1%, work 0 | 16,233,839 | 16,014,174 | -1.35% |
| live incremental 100%, work 1000 | 162,557,989 | 158,554,422 | -2.46% |

The restore paths are 7-12% cheaper; **a start from nothing is +1.5M instructions (a fixed cost, the same at every `work`), which is
not looked at** (it is at the scale of 208,000 inserts: +7 each). `rows_restore` read 90,006,102 to 86,509,329 (-3.9%), cached
8,348,790 to 4,853,730 (-41.9%).

### Found while taking it: `interned_field` is 59 instructions a read, was 34

Same method on the old binaries: `struct_path interned_field` per op is 51 (`24143cba`, 12-22 06:34), 34 from `e-flat` (12-22 10:38) to
`spilltoken3` (12-22 17:40), and **59.2 at `426e9670` and at `48d5587d`** (+25, +74%). `tracked_field` 118 to 110 (-5%) and
`tracked_fetch` (one round) 39,974 to 37,207 (-6.9%) over the same span, so it is the interned field read alone. The window is 12-23: the bench was
rewritten on the session forms (`7c6f2c6c`), so the workload changed with the code, and the plain-handle proofs (`47b71a8a`) are in
it. Not bisected. **Open; first thing to do with this checkpoint**: build `struct_path` at `7c6f2c6c^` with its own bench file and at
`7c6f2c6c`, to say whether it is the bench or the code.

### What each family says (per case counts are in the tsv files)

- `wide_queries` (whole process, 64 rows x 64 passes): `cached` 29.6M / 112.0M / 441.6M at 8 / 32 / 128 types (about 3.4M per type),
  `verified` 3.4M / 7.8M / 25.4M, `executed` 4.8M / 12.6M / 44.0M, `nested` 4.0M / 8.9M / 28.5M, `incremental` 5.4M / 13.8M / 47.2M;
  the session forms of the reads: `field_reads` 49.7M, `tracked_reads` 25.8M, `interned_reads` 17.2M, `adopt_cells` 29.6M against
  `attach_cells` 29.1M. These are a new baseline: the bench was converted to one case per process, and its old counts (2026-12-17) are
  not of this workload.
- `restore_cheap`: restoring and reading with the leaves saved is 152.1M, with them left out 69.2M, against 65.3M from scratch
  (`restore_read_left` is within 6% of computing); at 10% of trees edited, saved 174.3M, left out 96.7M. Restoring the leaves costs 82.9M more than leaving
  them out, and the work of a leaf adds 22.7M at 100 rounds and 225.9M at 1,000 (`scratch_work`), so a leaf is worth saving above about
  400 rounds of work.
- `restore_shape`/`restore_chunks`: restoring is 157.5M whatever is read for `wide` (reading 0% to 100% moves it by 0.1%): the restore
  decodes everything, and `restore_chunks` shows the chunked form decoding 48.6M for 1% read and 182.4M for all.
- `restore_sets`: restore 484.0M (525.4M from unpacked sets, +8.5%), resave unchanged 49.4M, after one edit 224.0M, `save_members`
  3.83G (4.02G unpacked, +5.0%): packing the sets is worth 5% of a save and 8% of a restore.
- `persistence` at 256 / 2,048 cells: save 2.59M / 17.6M, restore 1.46M / 10.7M, first read after restore 196k / 1.56M, verify after
  edit 622k / 4.26M, verify by closure 1.16M / 8.14M.
- `eviction`: a cached hit costs 140,364 with no eviction, 220,236 with LRU and 181,323 with SIEVE (a 1,024-entry read: 137 / 215 / 177
  per hit); disabling it at runtime leaves 143,436 (LRU) and 145,483 (SIEVE). `eviction_walltime` is counted with the timed function
  only; its `parallel_fast_path` is not counted (threads), and `scratch`, `rows_threads`, `mixed_reads` and `accumulator` (divan, wall
  time) were not part of this checkpoint.
- `creation`: `tracked_create_many` 195,005, `input_create_many` 282 per input at 10,240; `intern_same_many` 83,429 against 269,546
  distinct. `dataflow`: `infer_cycle` 85.7M, `verify_cycle` 53.0M. `query_fetch`: `cold_execute` 2.63M, `deep_verify_memo` 1.23M.
  These benches were converted this day, so they have no earlier counts of the same workload (the 2026-12-20 counts are of the divan
  form); this is their baseline.
- Safety census (`checkpoints/2026-12-24-safety_census.tsv`, `48d5587dc4`, `salsa=src,components`): 56 unsafe blocks, 7 `unsafe fn`, 7
  `unsafe impl`, 33 explicit panics, 27 asserts, 60 debug asserts, 34 expects, 13 unwraps.

## 2026-12-16: the rust-analyzer fork's cost benches

The fork's own benches (`crates/hir-ide/src/tests/*_cost.rs`), their script, counts and binaries are in that repository,
by the same layout as here: `../rust-analyzer/benches/CHECKPOINTS.md`, `benches/checkpoint_hir_ide.sh`,
`benches/checkpoints/` and `checkpoint-bins/`. It was taken at fork commit `33470bee9b` with this repository at `52245c5e`.

## 2026-12-17: the full benchmark, at `5d8162c3`, against `9d1b1e32`

Both scripts as in "How to take one" (one codegen unit); counts in `checkpoints/2026-12-17-persistence_gain.tsv` and
`2026-12-17-wide_queries.tsv`, binaries `persistence_gain-b65b7f7e`, `-5d8162c3` and `wide_queries-*` in `checkpoint-bins/2026-12-17/`.
`b65b7f7e` is the commit before the fix of the restore below. 119 commits lie between `9d1b1e32` and it.

### Save, restore and edit (`persistence_gain`, instructions)

| case | 9d1b1e32 | b65b7f7e | 5d8162c3 | 5d8162c3 vs 9d1b1e32 |
|---|---:|---:|---:|---:|
| scratch, work 0 | 35,197,994 | 35,572,669 | 35,572,573 | +1.06% |
| scratch, work 1000 | 147,259,898 | 147,634,061 | 147,634,043 | +0.25% |
| scratch, work 20000 | 2,275,262,209 | 2,275,636,505 | 2,275,636,409 | +0.02% |
| restore, unchanged, work 0 | 92,768,187 | 93,999,851 | 92,505,791 | -0.28% |
| restore, unchanged, work 1000 | 92,732,156 | 94,234,861 | 92,740,801 | +0.01% |
| restore, unchanged, work 20000 | 92,733,022 | 94,235,723 | 92,741,663 | +0.01% |
| save, work 0 / 1000 / 20000 | 150,123,395 / 150,205,986 / 149,809,125 | 150,127,191 / 150,159,843 / 150,159,891 | 150,127,113 / 150,159,767 / 150,159,812 | 0.00% / -0.03% / +0.23% |
| restore then edit 1%, work 0 / 1000 | 108,961,328 / 110,067,148 | 110,407,149 / 111,915,568 | 108,913,043 / 110,421,586 | -0.04% / +0.32% |
| restore then edit 10%, work 1000 | 132,764,837 | 134,843,499 | 133,349,454 | +0.44% |
| restore then edit 100%, work 1000 | 261,251,328 | 263,184,636 | 261,684,648 | +0.17% |
| live incremental 1%, work 0 / 1000 | 16,233,519 / 17,354,138 | 16,561,402 / 17,682,026 | same as b65b7f7e | +2.02% / +1.89% |
| live incremental 10%, work 1000 | 35,372,366 | 35,696,601 | same | +0.92% |
| live incremental 100%, work 1000 | 162,557,989 | 162,803,999 | same | +0.15% |

**The restore went up, and was found and fixed.** `restore_unchanged` rose 1.3-1.6% by two steps, found by building each commit with
`benches/persistence_gain.rs` of `b65b7f7e` and counting that case, then by profiling the commit before and after each
(`valgrind --toggle-collect='*persistence_gain::timed_*'`; build with `CARGO_PROFILE_BENCH_DEBUG=1 CARGO_PROFILE_BENCH_STRIP=none`, or
there are no function names, and the thread's data is the `.out.N` file whose total is the count):

- `1ace99af` (a saved durability that is none of the four is an error, not a panic): +0.47 M. The error was built inside the decode of
  each of 36,000 memos, so `next_element::<Durability>` was no longer inlined: +13 instructions a memo.
- `ac03338b` (an ingredient is inspected through the inspection made for it): +0.71 M. `restore_memo` read an ingredient out of the
  storage's own vector and `adopt` proved it was the storage's again (`assert_ingredient`, on the slow path while a restore has the
  vector shifted): 28 instructions a slot over 18,000 slots, and 7 more for a forwarder that was not inlined.

`5d8162c3` fixes both (the error is out of line and cold; `ingredient_at_position` reads the ingredient as an `Inspected` and `adopt`
is gone, so an ingredient of another storage cannot be made one). **The drift of `live_incremental` and `scratch` is one function.** Profiling `live_incremental::work 0 changed 1%` at `9d1b1e32` and
`b65b7f7e` (the same method) puts +349,600 of its +327,883 in `IngredientImpl<render>::maybe_changed_after` (410,400 to 760,000);
no other function differs by more than 12,000. It is the entry that verifies the edge from a query to a query. `b1a20bfd` (the view of
the database that verifying an edge needs is asked of the proof) replaced the caster that each ingredient kept after the first
use (one load and a branch) with `DbAndStorage::view`, which finds the cast of the view by comparing the `TypeId` of each registered
cast until one is the type (`Views::downcaster_for`), on every edge. The cache cannot come back as it was: it was sound only by a
`debug_assert` that the ingredient is of the storage of the proof (the pin ledger's "recoverable only with L5").
`benches/verify_edges.rs` is the repro, in two short runs: `top` reads 256 `middle` queries, an input that neither read is set, and
`top` is fetched, so 256 edges are verified and nothing runs: **694.80 instructions an edge at `9d1b1e32`, 717.81 at `5d8162c3`
(+23.0, +3.3%)** (`callgrind --toggle-collect='*verify_rounds*'` at 10 and 110 rounds, the difference over 100 x 256). **Fixed in `9ae67dc9` by a proof, not a check.** `DbAndStorage::ingredient` finds the ingredient in the storage of the database and
returns it as a `Located`; the ingredient is given a `Resident`, which only `Located` makes, for the ingredient it holds; `Resident::view`
reads the cast from the cache the ingredient passes and fills it from that storage when it is empty. Nothing is asserted, and a
`Resident` of one storage cannot reach an ingredient of another. `verify_edges`: **692.81 an edge** (694.80 at `9d1b1e32`, 717.81
before). `live_incremental::work 0 changed 1%`, counted the same way on the binary in `target/` (so 320 above the script's numbers):
16,233,839 at `9d1b1e32`, 16,561,722 at `b65b7f7e`, **16,196,622** at `9ae67dc9`; `work 1000 changed 10%` is 35,466,217 against
35,696,601 before, which is +0.27% over `9d1b1e32` (35,372,366 by the script), so a part of that case is not this. The count of
unsafe blocks is that of `9d1b1e32` for this path (the unchecked downcast, now in `Resident::view`, with one more kept in
`DbAndStorage::view`, which `accumulated` still uses: that is the pinned cost, and is now `accumulator` only).
**`scratch` at work 0 (+1.06%) is two things, and one is fixed.** All of its calls are the same in both builds (208,000 inserts into
`QueryEdgeSet`, 72,000 `complete`s), so it is cost per call. Counting `scratch::0` over the commits: 35,197,994 at `9d1b1e32`;
35,332,911 at `b94cefe9^` (+134,917, from commits before it, mostly in the inlined allocation of inputs in the timed function:
+121,861 there, not looked at); **35,591,032 at `b94cefe9`** (+258,121 in that one commit, a query edge keeps the word an `Id` keeps its
index in: `QueryEdgeSet::insert` +176,121 and `ActiveQueryGuard::complete` +104,000). The edge commit made the index a `NonZeroU32`,
and LLVM then compared the generation of two edges before their index in the derived `==` (found by counting the executions of each
instruction of `insert` in the two builds: a second `cmp`+`jne` ran about 96,000 times that had run none): the generation is the same
for nearly every edge, so a scan of the edges of a query paid for both on each edge it passed. Hashing the old value instead
changed nothing (35,611,044), and `#[repr(C)]` changed nothing (the layout was in declaration order already). `a8fe781a` compares the
index and the generation as one word and then the ingredient: **35,365,525** (-0.58%), which is +0.48% over `9d1b1e32`. What is
left is the +134,917 before the edge commit and +50,071 of the edge commit that this did not recover. The +50,071 is `complete` +104,000
(offset by -54,000 in `field`, `record_read` and others): the loop that packs the edges of a finished query runs 52,000 times and
has two more instructions per edge, a load-and-test of the index word (`test`/`je` out of the loop). It is the `None` of the
`Option<QueryEdge>` that `vec::Drain::next` returns: with a non-zero index word `None` is the zero word, and each edge read is tested
for it besides the compare of the end of the slice. Two attempts failed and were reverted: `PackedQueryEdge::new` returning
`Result<Self, QueryEdge>` (-1,056, the test is not there), and copying from `edges.iter().copied()` then `clear()`, as `finish` does
(+574,944 and +600,944 with `#[inline(always)]` on `new_derived_with_kind`: the loop is gone from `complete` but costs more in the
instance for the slice iterator, which `finish` shares). Not solved.

Probe for it (`probe_edge_packing` in `src/zalsa_local.rs`, `#[ignore]`, run under callgrind with `--toggle-collect='*tests::timed_*'` and
`EDGE_VARIANT`, `EDGE_COUNT`): instructions per call at 16 edges, and per edge, of the loop alone. `Drain` 532 (25.9 per edge); `iter().copied()`
523 (26.3); a fill of the builder's unfilled slots zipped with the iterator 586 by `&mut` (29.1) and 578 by value (28.2); a test of the bits of
ingredient and generation as one mask 565 (28.0); **a borrowed `&[QueryEdge]` read in place 435 (22.8, and 70 against 117 of fixed cost)**. The
borrowed slice drops the zero test (19 instructions per edge in `complete` against 21), but taking the 64-byte `QueryCompletion` by value into a
closure copied it (+198,000), and with the copy gone (`finish_edges` generic over the source of the edges) `scratch::0` is 35,354,469, -11,056
(-0.03%) from `a8fe781a`: the loop is a small part of `complete` once it is inlined there. Not kept: a trait for the source of edges and a wider
`QueryEdgeLayout` for 0.03%. In `scratch::0` the largest self costs are `_int_malloc` 10.7%, `complete` 9.3%, `QueryEdgeSet::insert` 8.4%.

One last attempt, the reusable buffer: `QueryEdgeSet` kept a `Vec<PackedQueryEdge>` packed as each edge was recorded (with an unfit flag, and a
`Prepacked` proof that every edge fits as the only way to ask for them), and `complete` copied it into the allocation with one `memcpy` and one
bounds check. **35,745,908 (+380,383 against `a8fe781a`)**: the push to a second vector at each insert costs more than the loop it saves in
`complete`. Not kept. That is the end of the effort to recover `scratch::0`: it stands at 35,365,525 (+0.48% over `9d1b1e32`), of which
about +135,000 is before the edge commit (inlined allocation of inputs in the timed function) and +50,000 is `complete`. Optimization for its
own sake is for a later phase.

### Reads through a session (`wide_queries`, instructions, whole process)

| case | 9d1b1e32 | 5d8162c3 | |
|---|---:|---:|---:|
| `field_reads` / `_in` | 164,886,599 / 134,680,400 | 161,751,037 / 134,430,143 | -1.90% / -0.19% |
| `tracked_reads` / `_in` | 166,650,229 / 123,091,842 | 166,659,077 / 123,102,173 | +0.01% / +0.01% |
| `interned_reads` / `_in` | 141,371,159 / 117,205,692 | 139,545,677 / 117,477,180 | -1.29% / +0.23% |
| `cached` / `cached_in` | 306,918,871 / 244,173,822 | 306,964,884 / 244,273,409 | +0.01% / +0.04% |
| `adopt_cells` / `attach_cells` | 100,220,601 / 100,206,343 | 100,231,647 / 100,216,384 | +0.01% / +0.01% |
| `players_sessions` / `_movement` | 134,885,932 / 131,937,204 | 134,898,402 / 131,947,936 | +0.01% / +0.01% |

### A bug found by the whole-RA run, fixed in `757c9e03`

`analysis-stats --restore` of the new build ended with exit code 101 and no message after its last phase. `Database::trace_handles` (the
walk of a collection) called `value()` of each memo, which decodes a restored memo that nothing had read, and the decode of a type
needs a database attached to the thread, which a collection has not: the failure was thrown as `SpillError` by `resume_unwind`, which
does not run the panic hook, past the collection. A memo that is only bytes holds no handle, so the walk now looks only at a value in
memory (`value_in_memory`). `f92a368f` fixed it by giving the walk the table of rows to decode with, which was the wrong fix (the next
type failed in the same way): `757c9e03` replaces it. The test counts decodes (`the_walk_of_the_handles_does_not_decode_a_memo_that_nothing_has_read`).

## 2026-12-14: after sessions, movements, detached handles, queries and the statistics counters

Measured at salsa `9d1b1e32` (branch `detached-handle`), against `7476412c`, the commit before that work.

### Save, restore and edit (`persistence_gain`, instructions)

Identical to the instruction, apart from a few in a hundred and fifty million in a save:

| case | 7476412c | 9d1b1e32 |
|---|---:|---:|
| scratch, work 0 | 35,198,326 | 35,198,326 |
| scratch, work 1000 | 147,259,722 | 147,259,722 |
| restore, unchanged (any work) | 92.7 M | 92.7 M |
| save, work 1000 | 149,809,138 | 149,809,091 |
| restore then edit 1%, work 1000 | 110,071,056 | 110,071,056 |
| restore then edit 10%, work 1000 | 132,759,262 | 132,759,262 |
| live incremental 10%, work 1000 | 35,372,453 | 35,372,453 |

The rest are in `checkpoints/2026-12-14-persistence_gain.tsv`.

### Reads through a session (`wide_queries`, instructions, whole process)

| plain | session | session less plain |
|---|---:|---:|
| `field_reads` 164,890,142 | `field_reads_in` 134,681,718 | -18.3% |
| `tracked_reads` 166,654,542 | `tracked_reads_in` 123,092,112 | -26.1% |
| `interned_reads` 141,372,181 | `interned_reads_in` 117,206,294 | -17.1% |
| `cached` 306,909,543 | `cached_in` 244,168,463 | -20.4% |

`adopt_cells` 100,220,575 and `attach_cells` 100,205,947: attaching what was detached costs no more than adopting.
`players_sessions` 134,887,744 against `players_movement` 131,938,054: one movement for the players is -2.2%.

With the `statistics` feature off, the counters change none of these by more than 0.003%: the same cases built at `75e7666e`, before the reader and read-edge counters, differ from these by at most +0.0022%.

### rust-analyzer (the fork's `analysis-stats` on the rust-analyzer repository, release)

A is rust-analyzer `856384fcae` with salsa `7476412c`; B is `persistence` at the time with salsa `9d1b1e32`.

| | A | B |
|---|---:|---:|
| cold: instructions | 263.069 G | 263.070 G |
| cold: save time | 12.45 s | 12.44 s |
| saved size | 309 MB (1014 chunks) | 309 MB (1014 chunks) |
| warm: instructions | 44.383 G | 44.422 G |
| warm: restore time | 2.68 s | 2.48 s |

Times are one run each, and the difference between them is within what a run varies by. The counts are what to compare.

### What the fetches of a cold run were (rust-analyzer, with `--features salsa-statistics`)

34.7 M hits and 1.59 M runs. 72% of the reads that running queries made were repeats of one they had made, and
72.6% of all hits were made by `InferenceResult::for_body`. The per-query breakdown is printed by `analysis-stats` as
`METRIC:` lines. A build with that feature is not for comparing instruction counts: the counters take locks.

## 2026-12-27: the pin, against `260bb7e9` (typed-layout)

`struct_path` and `creation` built at `CARGO_PROFILE_BENCH_CODEGEN_UNITS=1` from `260bb7e9` (worktree, removed) and from the tree with the
pin; binaries in `checkpoint-bins/2026-12-27/`. `struct_path` counts are `struct_path` rows labeled `pinned` in
`checkpoints/2026-12-24-struct_path.tsv`; `creation` counts (`--toggle-collect='*timed*'`) are in `checkpoints/2026-12-27-creation.tsv`.
Per op: `intern_hit` 220.2 (224.2), `lru_bump` 305.2 (309.2), `interned_fetch` 142.2 and `interned_field` 58.2 (both unchanged).
`intern_distinct_many` 253,572 (255,616), `intern_same_many` 71,737 (73,016). The way a +1 per op on the hit path was found: the executed
instructions grouped by mnemonic (callgrind `--dump-instr=yes`, parsed against `objdump`) showed one more `mov` and a `lea` for an `add`: a
register allocation change in the function that the hit path is inlined into, not work.

`interned_persist` (new, `--features persistence`; `save <n> <file>` writes the state, `restore <n> <file>` reads it in a process of its own;
`--toggle-collect='*timed*'`) against `06bc157e`, the tree before the pins were saved and restored: `restore` of 200, 2,000 and 4,000
interned values is +87, +83 and +85 (a flat cost, not per slot), `save` of 2,000 is -2 and writes the same bytes. Counts in
`checkpoints/2026-12-27-interned_persist.tsv`. Two things that did not work are worth keeping: writing the count of pins with each slot
(+6 per slot to save and +15 to restore, because every slot is read), and a count of `u16` (its zero-initialisation was one store more per
restored slot; as a `u8` it merges with the store of `changed`).

`wide_queries` (default features, one codegen unit, the whole process counted) against `8e42b5b3`, the tree before the body of a tracked
function was given its `Query` as one of a pair (`Queries`, picked by the type its signature names) and links and reads were typed by who made
what they hold: `executed` of 8 functions -412, of 128 -8,000 (about 62 instructions a function), `nested` of 8 -916. The pair is built from
the same borrowed parts and the form that is not picked is not there once the body is compiled. Counts in `checkpoints/2026-12-27-wide_queries.tsv`;
binaries in `checkpoint-bins/2026-12-27/wide_queries-{8e42b5b3,marker}.default`.

`struct_path` `held` and `attached` (`--toggle-collect='*held_rounds*'`, default features, one codegen unit) with the body's `Query` built only in the form
its signature names (`Queries::pick`), against `8e42b5b3`, the commit before links and reads said who made what they hold: identical (held 18,959 and 83,754
at 1 and 5 rounds, attached 145,194 at 5). The first version built both forms and left them to the optimizer: +30 over five rounds in the execution of a query
with several arguments (+13 each). Against `06bc157e` all three are +8, +48 and +48, and are already so at `8e42b5b3`: they came with an earlier commit and
are 0.06% of a round. Counts in `checkpoints/2026-12-27-struct_path.tsv`; binaries in `checkpoint-bins/2026-12-27/struct_path-{8e42b5b3,marker-lazy}.default`.

The +48 that `struct_path` `held` has over `06bc157e` (83,706 to 83,754 over five rounds) is +44 from `5ac33631` (the pin count as a `u8`) and +4 from
`06b2d6b7` (the edge to a tracked struct). Putting the count back to `u16` at the head gives 83,710 in `held`, but costs one instruction per restored slot
(`interned_persist` restore of 2,000: 3,462,074 as `u8`, 3,464,074 as `u16`; save is the same), and `creation` is identical in both widths
(`intern_distinct_many` 253,572, `intern_same_many` 71,737). So the 44 is an inlining and layout effect in the body of one query, not a cost per intern
or per open, and the `u8` stays. Counts in `checkpoints/2026-12-27-pin-count-width.tsv` and `2026-12-27-struct_path.tsv`.


The allocation primitive of the edge lists (`SliceWithHeader` and its builder) moved from `zalsa_local.rs` to `slice_with_header.rs` with no change in behaviour: `verify_edges` 5 rounds minus 1 round is 643,236 before and after (the whole process differs by a flat +108), `wide_queries` `executed 8` -444 and `nested 8` -964 (layout). Default features, one codegen unit; counts in `checkpoints/2026-12-27-slice_with_header.tsv`, binaries in `checkpoint-bins/2026-12-27/{verify_edges,wide_queries}-slice-{head,work}.default`.
