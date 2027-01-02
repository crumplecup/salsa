//! What a query that runs again and pushes accumulated values costs: the push, and the memo that holds the values after.
//!
//! A plain `main`, as `struct_path` is, for callgrind: the number of rounds is the first argument (default 1), and the difference between two
//! numbers of rounds is the cost of the rounds in the difference. `accumulate_rerun` is the function to `--toggle-collect`.

use std::hint::black_box;

use salsa::{Accumulator, Setter};

const COUNT: usize = 256;

trait Needs:
    salsa::Database
    + salsa::Identity<Is = TestDb>
    + salsa::Has<Seed>
    + salsa::Has<Note>
    + salsa::Has<noting>
{
}

#[salsa::db(jars(Seed, Note, noting))]
#[derive(Clone)]
struct TestDb {
    storage: salsa::Storage<Self>,
}

impl TestDb {
    fn open() -> (Self, salsa::Outside<Self>) {
        let (storage, outside) = salsa::Storage::open();
        (Self { storage }, outside)
    }
}

impl salsa::Database for TestDb {}

impl Needs for TestDb {}

#[salsa::input]
struct Seed {
    #[returns(copy)]
    value: usize,
}

#[salsa::accumulator]
struct Note(#[allow(dead_code)] usize);

/// Pushes two values, so that each run of it makes the cells a memo holds.
#[salsa::tracked]
#[inline(never)]
fn noting<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    seed: salsa::Branded<'db, 'b, Seed>,
    index: usize,
) -> Result<usize, salsa::Stopped> {
    let value = Seed::value_in(query.slotted(seed), query) + index;
    Note(value).accumulate_in(query);
    Note(value + 1).accumulate_in(query);
    Ok(value)
}

/// Each round writes the seed, so that every `noting` runs again and pushes two values.
#[inline(never)]
fn accumulate_rerun(
    outside: &mut salsa::Outside<TestDb>,
    db: &mut TestDb,
    seed: salsa::Detached<Seed, TestDb>,
    rounds: usize,
) -> usize {
    let mut sum = 0;
    for round in 0..rounds {
        Seed::set_value(outside, seed, db).unwrap().to(round + 1);
        sum += outside
            .session(&*db, |session| {
                let seed = session.attach(seed).unwrap();
                let mut sum = 0;
                for index in 0..COUNT {
                    sum += *noting::in_session(session, seed, index).unwrap();
                }
                sum
            })
            .unwrap();
    }
    sum
}

fn main() {
    let rounds: usize = std::env::args()
        .nth(1)
        .and_then(|it| it.parse().ok())
        .unwrap_or(1);
    let (mut db, mut outside) = TestDb::open();
    let seed = outside
        .session(&db, |session| {
            let made = Seed::new_in(session, 0).key();
            session.detach(made)
        })
        .unwrap();
    // Every `noting` is run once first, so that the rounds that are counted run again a memo that holds values.
    outside
        .session(&db, |session| {
            let seed = session.attach(seed).unwrap();
            for index in 0..COUNT {
                black_box(noting::in_session(session, seed, index).unwrap());
            }
        })
        .unwrap();
    let sum = accumulate_rerun(&mut outside, &mut db, seed, rounds);
    // `noting` is `seed + index`, and the seed is `round + 1` after the write.
    let expected: usize = (1..=rounds)
        .map(|round| (0..COUNT).map(|index| round + index).sum::<usize>())
        .sum();
    assert_eq!(black_box(sum), expected);
}
