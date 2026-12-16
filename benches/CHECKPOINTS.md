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

## Where the binaries are

The binaries a checkpoint was measured with are kept in `checkpoint-bins/<date>/` (not in git: the folder is ignored),
named by the commit they were built from, so the next checkpoint can be run against them without building the old
commit again. A bench binary is the file `cargo bench --no-run` names; the rust-analyzer ones are release builds of the fork.
Nothing is kept in `target/`: `cargo clean` in either workspace takes only what can be built again.

| folder | what is in it |
|---|---|
| `2026-12-13/` | `workload-ra`, the copy of rust-analyzer that `cargo xtask bench-persist` is run on, and `ra-scripts/`, the callgrind and persist scripts of that day (they name files of a `target/` that is gone: a start for new ones) |
| `2026-12-14/` | `persistence_gain-*`, `wide_queries-*` and the two `rust-analyzer-*` builds of the first checkpoint below |
| `2026-12-15/` | `fetch_path-0b199cbe.{default,persistence}` (see `fetch_path.BASELINE.txt`) and `adhoc/`, the before and after binaries of single changes (accumulator, create_many, fetch with an index) |
| `2026-12-16/` | `hir_ide-*`, the hir-ide test binaries of the fork for `checkpoint_ra.sh`: the second checkpoint below |

## 2026-12-16: the fork's cost benches, before and after the types hold borrowed handles

    CARGO_PROFILE_RELEASE_DEBUG=1 cargo test --release -p hir-ide --no-run --message-format=json   # in the fork
    benches/checkpoint_ra.sh <hir-ide test binary> <label> [bench...] > benches/checkpoints/<date>-hir_ide.tsv

The binary is the `executable` that cargo names for the `hir-ide` unit tests (the newest file of `target/release/deps` is
not always it: check that `<binary> --list` has the benches). The benches are the tests of `crates/hir-ide/src/tests/*_cost.rs`;
each asks for a result of a few dozen items once (`cold`: making it, and keeping it) and again (`hit`), and the script counts
only the loop of each in one run of valgrind. `DRY=1` runs them without valgrind, to see that a binary has them. Two
binaries are compared with `join -j1 <(cut -f2,3 a.tsv) <(cut -f2,3 b.tsv)`. A binary that does not have a bench is left out of
its file, and the numbers are per item: the same bench has the same items in every commit that has it.

The binaries kept in `checkpoint-bins/2026-12-16/`, and what the file `checkpoints/2026-12-16-hir_ide.tsv` has of each:

| file | rust-analyzer | salsa | has |
|---|---|---|---|
| `hir_ide-e433ab71fd-salsa-4aa3f14e` | `e433ab71fd`, a const's declared type held as a count | `4aa3f14e` | declared type |
| `hir_ide-364fd23572-salsa-4aa3f14e` | `364fd23572`, all the lowering queries migrated | `4aa3f14e` | lowering |
| `hir_ide-364fd23572+infer_cost-salsa-4aa3f14e` | the same with the inference bench file added | `4aa3f14e` | inference |
| `hir_ide-6254210e9d-salsa-7d7e9bd5` | `6254210e9d`, inference holds handles | `7d7e9bd5` | inference |
| `hir_ide-33470bee9b-salsa-52245c5e` | `33470bee9b`, no counted twin of a type is left | `52245c5e` | all four |

The first four have symbols (`CARGO_PROFILE_RELEASE_DEBUG=1`, 502 MB); the last has none (95 MB), which does not change a
count. Measured as a pair against the same kind of build, a release with the same flags:

| bench | | before | after | |
|---|---|---:|---:|---:|
| declared type (`e433ab71fd`) | hit | 289.11 | 289.11 | 0.0% |
| | cold | 17,969 | 17,720 | -1.4% |
| lowering queries (`364fd23572`) | hit | 323.90 | 323.90 | 0.0% |
| | cold | 17,087 | 17,081 | 0.0% |
| inference results (`364fd23572`) | hit | 935.39 | 881.20 | -5.8% |
| | cold | 551,065 | 558,503 | +1.3% |
| MIR bodies (`364fd23572`, a debug build of each) | hit | 13,083 | 12,580 | -3.8% |
| | cold | 3,619,698 | 3,535,977 | -2.3% |

`6254210e9d` measures 881.17 hit and 547,436 cold, so the +1.3% of cold inference came after it. It was looked into and not
explained: the number of calls of every function of the solver is the same in both, and what differs is that
`RawVec::finish_grow` is a call in one and inlined in the other. It was accepted as it is; if it shows up as a cost, start from
those two binaries (`valgrind --toggle-collect='*cold_loop*'` on `benchmark_inference_results` and compare the calls). The
MIR bench is measured in debug builds, which are not kept: its first release count is the one of the file of the last binary above.

Two ways to measure that this checkpoint tells of not to use: counts of a debug build against a release build differ
by a factor of twenty and mean nothing; and `ls -t` on `target/release/deps` picked a binary that did not have the bench
that was being measured.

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
