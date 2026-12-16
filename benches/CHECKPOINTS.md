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

## 2026-12-16: the rust-analyzer fork's cost benches

The fork's own benches (`crates/hir-ide/src/tests/*_cost.rs`), their script, counts and binaries are in that repository,
by the same layout as here: `../rust-analyzer/benches/CHECKPOINTS.md`, `benches/checkpoint_hir_ide.sh`,
`benches/checkpoints/` and `checkpoint-bins/`. It was taken at fork commit `33470bee9b` with this repository at `52245c5e`.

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
