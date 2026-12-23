//! What a cached fetch of a query keyed by a tracked or interned struct costs, and what a field read of one costs.
//!
//! A plain `main`, as `fetch_path` is, for callgrind: the mode is the first argument (`tracked_fetch`, `tracked_field`,
//! `interned_fetch`, `interned_field`, `intern_hit`, `lru_bump`) and the number of rounds is the second (default 1); the difference between two numbers of
//! rounds is the cost of the rounds in the difference. `fetch_*`, `field_*` and `intern_hit` are the functions to `--toggle-collect`.

use std::hint::black_box;

use salsa::{Accumulator, Setter};

const COUNT: usize = 256;

/// How many values the far modes intern first: more than the first 1024 pages of an ingredient hold (131072), so that the last of them are
/// found through the tree and not in the flat first level.
const BIG: usize = 300_000;

trait Needs:
    salsa::Database
    + salsa::Has<Seed>
    + salsa::Has<Made<'static>>
    + salsa::Has<Name<'static>>
    + salsa::Has<make>
    + salsa::Has<make_names>
    + salsa::Has<make_some>
    + salsa::Has<read_made>
    + salsa::Has<read_name>
    + salsa::Has<Note>
    + salsa::Has<noting>
{
}

#[salsa::db(jars(Seed, Made<'static>, Name<'static>, make, make_names, make_some, read_made, read_name, Note, noting), scratch(Kept))]
#[derive(Default, Clone)]
struct TestDb {
    storage: salsa::Storage<Self>,
}

impl salsa::Database for TestDb {}

impl Needs for TestDb {}

#[salsa::input]
struct Seed {
    #[returns(copy)]
    value: usize,
}

#[salsa::tracked]
struct Made<'db> {
    #[tracked]
    #[returns(copy)]
    value: usize,
}

/// What a query that accumulates pushes, and pops: the cost of a query that runs again and has accumulated values.
#[salsa::accumulator]
struct Note(#[allow(dead_code)] usize);

#[salsa::tracked]
#[inline(never)]
fn noting(db: &impl Needs, seed: Seed, index: usize) -> usize {
    let value = seed.value(db) + index;
    Note(value).accumulate(db);
    Note(value + 1).accumulate(db);
    value
}

#[salsa::interned]
struct Name<'db> {
    #[returns(copy)]
    value: usize,
}

#[salsa::tracked(returns(clone))]
#[inline(never)]
fn make<'db>(db: &'db impl Needs, seed: Seed) -> Vec<Made<'db>> {
    (0..COUNT)
        .map(|i| Made::new(db, seed.value(db) + i))
        .collect()
}

/// As many structs as the seed says: when it says fewer, the rest are deleted with the memos that are in their slots.
#[salsa::tracked(returns(clone))]
#[inline(never)]
fn make_some<'db>(db: &'db impl Needs, seed: Seed) -> Vec<Made<'db>> {
    (0..seed.value(db)).map(|i| Made::new(db, i)).collect()
}

/// Interns the same values from a query: each is a value that can be reused, which is in the LRU list.
#[salsa::tracked(returns(clone))]
#[inline(never)]
fn make_names<'db>(db: &'db impl Needs, seed: Seed) -> Vec<Name<'db>> {
    let _ = seed.value(db);
    (0..COUNT).map(|i| Name::new(db, i)).collect()
}

#[salsa::tracked(returns(copy))]
#[inline(never)]
fn read_made<'db>(db: &'db impl Needs, made: Made<'db>) -> usize {
    made.value(db) + 1
}

#[salsa::tracked(returns(copy))]
#[inline(never)]
fn read_name<'db>(db: &'db impl Needs, name: Name<'db>) -> usize {
    name.value(db) + 1
}

#[inline(never)]
fn fetch_tracked(db: &TestDb, made: &[Made<'_>], rounds: usize) -> usize {
    let mut sum = 0;
    for _ in 0..rounds {
        for &m in made {
            sum += read_made(black_box(db), black_box(m));
        }
    }
    sum
}

#[inline(never)]
fn field_tracked(db: &TestDb, made: &[Made<'_>], rounds: usize) -> usize {
    let mut sum = 0;
    for _ in 0..rounds {
        for &m in made {
            sum += black_box(m).value(black_box(db));
        }
    }
    sum
}

#[inline(never)]
fn fetch_interned(db: &TestDb, names: &[Name<'_>], rounds: usize) -> usize {
    let mut sum = 0;
    for _ in 0..rounds {
        for &n in names {
            sum += read_name(black_box(db), black_box(n));
        }
    }
    sum
}

#[inline(never)]
fn field_interned(db: &TestDb, names: &[Name<'_>], rounds: usize) -> usize {
    let mut sum = 0;
    for _ in 0..rounds {
        for &n in names {
            sum += black_box(n).value(black_box(db));
        }
    }
    sum
}

/// Interns values that are already interned: the lookup in the shard's key map, and the validation of what it finds.
#[inline(never)]
fn intern_hit(db: &TestDb, rounds: usize) -> usize {
    let mut sum = 0;
    for _ in 0..rounds {
        for i in 0..COUNT {
            sum += black_box(Name::new(black_box(db), black_box(i))).value(db) + 1;
        }
    }
    sum
}

/// As `field_interned`, for values that are past the flat first level of the pages.
#[inline(never)]
fn field_interned_far(db: &TestDb, names: &[Name<'_>], rounds: usize) -> usize {
    let mut sum = 0;
    for _ in 0..rounds {
        for &n in names {
            sum += black_box(n).value(black_box(db));
        }
    }
    sum
}

/// As `intern_hit`, for the last values of `BIG`.
#[inline(never)]
fn intern_hit_far(db: &TestDb, rounds: usize) -> usize {
    let mut sum = 0;
    for _ in 0..rounds {
        for i in BIG - COUNT..BIG {
            sum += black_box(Name::new(black_box(db), black_box(i))).value(db) + 1;
        }
    }
    sum
}

/// Each round is a new revision in which the query interns its values again: every one is found, and (the first time in the
/// revision) moved to the front of the LRU list.
#[inline(never)]
fn lru_bump(db: &mut TestDb, seed: Seed, rounds: usize) -> usize {
    let mut sum = 0;
    for round in 0..rounds {
        seed.set_value(db).to(round + 1);
        for name in make_names(&*db, seed) {
            sum += name.value(&*db) + 1;
        }
    }
    sum
}

/// Each round deletes every struct that has a memo (the seed says none) and makes them again, each with its memo: the deletion is in the
/// revision that reads the empty list, so the rounds are what is counted, in `discard`, the function to `--toggle-collect`.
#[inline(never)]
fn discard(db: &mut TestDb, seed: Seed, rounds: usize) -> usize {
    let mut sum = 0;
    for _ in 0..rounds {
        seed.set_value(db).to(0);
        sum += make_some(&*db, seed).len();
        seed.set_value(db).to(COUNT);
        for made in make_some(&*db, seed) {
            sum += read_made(&*db, made);
        }
    }
    sum
}

/// Each round writes the seed, so that the structs that `make` returns have a new field and every query of them runs again, and its memo
/// displaces the one before: what a query that is run again ends with is in `rerun`, the function to `--toggle-collect`.
#[inline(never)]
fn rerun(db: &mut TestDb, seed: Seed, rounds: usize) -> usize {
    let mut sum = 0;
    for round in 0..rounds {
        seed.set_value(db).to(round + 1);
        for made in make(&*db, seed) {
            sum += read_made(&*db, made);
        }
    }
    sum
}

/// Each round writes the seed, so that every `noting` runs again and pushes two values: `accumulate_rerun` is the function to `--toggle-collect`.
#[inline(never)]
fn accumulate_rerun(db: &mut TestDb, seed: Seed, rounds: usize) -> usize {
    let mut sum = 0;
    for round in 0..rounds {
        seed.set_value(db).to(round + 1);
        for index in 0..COUNT {
            sum += noting(&*db, seed, index);
        }
    }
    sum
}

struct Kept;

impl salsa::Scratch for Kept {
    type At<'db> = Vec<usize>;
}

/// What a handle's scratch costs to reach, when it is there: the solver's cache is reached by this once per query.
#[inline(never)]
fn scratch_reach(db: &TestDb, rounds: usize) -> usize {
    use salsa::ScratchExt;
    let mut sum = 0;
    for _ in 0..rounds {
        for _ in 0..COUNT {
            sum += black_box(db).with_scratch::<Kept, _>(|kept| {
                kept.push(1);
                kept.len().min(1)
            });
        }
    }
    sum
}

fn main() {
    let mut args = std::env::args().skip(1);
    let mode = args.next().unwrap_or_else(|| "tracked_fetch".into());
    let rounds: usize = args.next().and_then(|it| it.parse().ok()).unwrap_or(1);
    let mut db = TestDb::default();
    let seed = Seed::new(&db, 0);
    let made = make(&db, seed);
    let names: Vec<Name<'_>> = (0..COUNT).map(|i| Name::new(&db, i)).collect();
    // The memos are made once, so that every fetch that is counted is of a memo.
    let warm: usize = made.iter().map(|&m| read_made(&db, m)).sum();
    let warm_names: usize = names.iter().map(|&n| read_name(&db, n)).sum();
    let expected: usize = (0..COUNT).map(|i| i + 1).sum();
    assert_eq!(warm, expected);
    assert_eq!(warm_names, expected);
    let mut expected_sum = None;
    let sum = match mode.as_str() {
        "tracked_fetch" => fetch_tracked(&db, &made, rounds),
        "tracked_field" => field_tracked(&db, &made, rounds) + rounds * COUNT,
        "interned_fetch" => fetch_interned(&db, &names, rounds),
        "interned_field" => field_interned(&db, &names, rounds) + rounds * COUNT,
        "intern_hit" => intern_hit(&db, rounds),
        "scratch" => scratch_reach(&db, rounds),
        "rerun" => {
            drop(names);
            drop(made);
            // The memos are made once, so that every round displaces some.
            let _ = make(&db, seed)
                .iter()
                .map(|&m| read_made(&db, m))
                .sum::<usize>();
            let once: usize = (0..COUNT).map(|i| i + 1).sum();
            expected_sum = Some(once * rounds + (1..=rounds).map(|r| r * COUNT).sum::<usize>());
            rerun(&mut db, seed, rounds)
        }
        "discard" => {
            drop(made);
            drop(names);
            expected_sum = Some(rounds * expected);
            discard(&mut db, seed, rounds)
        }
        "accumulate_rerun" => {
            drop(made);
            drop(names);
            // `noting` is `seed + index` each round, which is `round + 1 + index` after the write: the sum is not the default's.
            expected_sum = Some(
                (1..=rounds)
                    .map(|r| (0..COUNT).map(|i| r + i).sum::<usize>())
                    .sum(),
            );
            accumulate_rerun(&mut db, seed, rounds)
        }
        "lru_bump" => {
            drop(made);
            drop(names);
            lru_bump(&mut db, seed, rounds)
        }
        "field_far" | "intern_hit_far" => {
            let far: Vec<Name<'_>> = (0..BIG).map(|i| Name::new(&db, i)).collect();
            let last = &far[BIG - COUNT..];
            let once: usize = (BIG - COUNT..BIG).sum();
            if mode == "field_far" {
                expected_sum = Some(once * rounds);
                field_interned_far(&db, last, rounds)
            } else {
                expected_sum = Some((once + COUNT) * rounds);
                intern_hit_far(&db, rounds)
            }
        }
        other => panic!("unknown mode {other}"),
    };
    assert_eq!(black_box(sum), expected_sum.unwrap_or(expected * rounds));
}
