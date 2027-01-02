//! What a cached fetch of a query keyed by a tracked or interned struct costs, and what a field read of one costs.
//!
//! A plain `main`, as `fetch_path` is, for callgrind: the mode is the first argument (`tracked_fetch`, `tracked_field`,
//! `interned_fetch`, `interned_field`, `intern_hit`, `lru_bump`, `held`, `attached`) and the number of rounds is the second (default 1); the difference between two numbers of
//! rounds is the cost of the rounds in the difference. `fetch_*`, `field_*`, `intern_hit` and `held_rounds` are the functions to `--toggle-collect`.

use std::hint::black_box;

use salsa::Setter;

const COUNT: usize = 256;

/// How many values the far modes intern first: more than the first 1024 pages of an ingredient hold (131072), so that the last of them are
/// found through the tree and not in the flat first level.
const BIG: usize = 300_000;

trait Needs:
    salsa::Database
    + salsa::Identity<Is = TestDb>
    + salsa::Has<Seed>
    + salsa::Has<Made<'static>>
    + salsa::Has<Name<'static>>
    + salsa::Has<make>
    + salsa::Has<make_names>
    + salsa::Has<make_some>
    + salsa::Has<read_made>
    + salsa::Has<read_name>
    + salsa::Has<read_links>
{
}

#[salsa::db(jars(Seed, Made<'static>, Name<'static>, make, make_names, make_some, read_made, read_name, read_links), scratch(Kept))]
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

#[salsa::tracked]
struct Made<'db> {
    #[tracked]
    #[returns(copy)]
    value: usize,
}

#[salsa::interned]
struct Name<'db> {
    #[returns(copy)]
    value: usize,
}

type MadeKey = salsa::Detached<Made<'static>, TestDb>;
type NameKey = salsa::Detached<Name<'static>, TestDb>;

#[salsa::tracked(returns(clone))]
#[inline(never)]
fn make<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    seed: salsa::Branded<'db, 'b, Seed>,
) -> Result<Vec<salsa::Detached<Made<'static>, TestDb>>, salsa::Stopped> {
    let value = Seed::value_in(query.slotted(seed), query);
    Ok((0..COUNT)
        .map(|i| {
            let made = Made::new_in(query, value + i).key();
            query.detach(made)
        })
        .collect())
}

/// As many structs as the seed says: when it says fewer, the rest are deleted with the memos that are in their slots.
#[salsa::tracked(returns(clone))]
#[inline(never)]
fn make_some<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    seed: salsa::Branded<'db, 'b, Seed>,
) -> Result<Vec<salsa::Detached<Made<'static>, TestDb>>, salsa::Stopped> {
    Ok((0..Seed::value_in(query.slotted(seed), query))
        .map(|i| {
            let made = Made::new_in(query, i).key();
            query.detach(made)
        })
        .collect())
}

/// Interns the same values from a query: each is a value that can be reused, which is in the LRU list.
#[salsa::tracked(returns(clone))]
#[inline(never)]
fn make_names<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs, salsa::By<make_names>>,
    seed: salsa::Branded<'db, 'b, Seed>,
) -> Result<Vec<salsa::Detached<Name<'static>, TestDb, salsa::By<make_names>>>, salsa::Stopped> {
    let _ = Seed::value_in(query.slotted(seed), query);
    Ok((0..COUNT)
        .map(|i| {
            let made = Name::new_made(query, i);
            query.detach_made(&made)
        })
        .collect())
}

#[salsa::tracked(returns(copy))]
#[inline(never)]
fn read_made<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    made: salsa::Branded<'db, 'b, Made<'db>>,
) -> Result<usize, salsa::Stopped> {
    Ok(Made::value_in(query.slotted(made), query) + 1)
}

#[salsa::tracked(returns(copy))]
#[inline(never)]
fn read_name<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    name: salsa::Branded<'db, 'b, Name<'db>>,
) -> Result<usize, salsa::Stopped> {
    Ok(Name::value_in(query.slotted(name), query) + 1)
}

/// What a query does with the links that another gave it: opens each by the proof of having read them (`held`), or attaches each, which
/// is the door for a link that was kept (`attached`), and reads the value. It runs again each round, since the trigger is written; the
/// links are of a memo that is verified and not made again.
#[salsa::tracked(returns(copy))]
#[inline(never)]
fn read_links<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    trigger: salsa::Branded<'db, 'b, Seed>,
    seed: salsa::Branded<'db, 'b, Seed>,
    held: bool,
) -> Result<usize, salsa::Stopped> {
    let _ = Seed::value_in(query.slotted(trigger), query);
    let links = make_names::in_query(query, seed)?;
    let mut sum = 0;
    for i in 0..links.len() {
        let link = links.project(|links| &links[i]);
        let name = if held {
            query.open::<Name<'_>>(link)
        } else {
            query.attach::<Name<'_>>(*link).unwrap()
        };
        sum += Name::value_in(query.slotted(name), query);
    }
    Ok(sum)
}

/// The seed as the plain handle that the modes keep.
fn plain_seed(
    outside: &mut salsa::Outside<TestDb>,
    db: &TestDb,
    value: usize,
) -> salsa::Detached<Seed, TestDb> {
    outside
        .session(db, |session| {
            let made = Seed::new_in(session, value).key();
            session.detach(made)
        })
        .unwrap()
}

#[inline(never)]
fn fetch_tracked(
    outside: &mut salsa::Outside<TestDb>,
    db: &TestDb,
    made: &[MadeKey],
    rounds: usize,
) -> usize {
    let mut sum = 0;
    for _ in 0..rounds {
        sum += outside
            .session(black_box(db), |session| {
                let mut sum = 0;
                for &m in made {
                    let m = session.attach::<Made<'static>>(black_box(m)).unwrap();
                    sum += read_made::in_session(session, m).unwrap();
                }
                sum
            })
            .unwrap();
    }
    sum
}

#[inline(never)]
fn field_tracked(
    outside: &mut salsa::Outside<TestDb>,
    db: &TestDb,
    made: &[MadeKey],
    rounds: usize,
) -> usize {
    let mut sum = 0;
    for _ in 0..rounds {
        sum += outside
            .session(black_box(db), |session| {
                let mut sum = 0;
                for &m in made {
                    let m = session.attach::<Made<'static>>(black_box(m)).unwrap();
                    sum += Made::value_in(session.slotted(m), session);
                }
                sum
            })
            .unwrap();
    }
    sum
}

#[inline(never)]
fn fetch_interned(
    outside: &mut salsa::Outside<TestDb>,
    db: &TestDb,
    names: &[NameKey],
    rounds: usize,
) -> usize {
    let mut sum = 0;
    for _ in 0..rounds {
        sum += outside
            .session(black_box(db), |session| {
                let mut sum = 0;
                for &n in names {
                    let n = session.attach::<Name<'static>>(black_box(n)).unwrap();
                    sum += read_name::in_session(session, n).unwrap();
                }
                sum
            })
            .unwrap();
    }
    sum
}

#[inline(never)]
fn field_interned(
    outside: &mut salsa::Outside<TestDb>,
    db: &TestDb,
    names: &[NameKey],
    rounds: usize,
) -> usize {
    let mut sum = 0;
    for _ in 0..rounds {
        sum += outside
            .session(black_box(db), |session| {
                let mut sum = 0;
                for &n in names {
                    let n = session.attach::<Name<'static>>(black_box(n)).unwrap();
                    sum += Name::value_in(session.slotted(n), session);
                }
                sum
            })
            .unwrap();
    }
    sum
}

/// Interns values that are already interned: the lookup in the shard's key map, and the validation of what it finds.
#[inline(never)]
fn intern_hit(outside: &mut salsa::Outside<TestDb>, db: &TestDb, rounds: usize) -> usize {
    let mut sum = 0;
    for _ in 0..rounds {
        sum += outside
            .session(black_box(db), |session| {
                let mut sum = 0;
                for i in 0..COUNT {
                    let name = Name::new_in(session, black_box(i));
                    sum += Name::value_in(name, session) + 1;
                }
                sum
            })
            .unwrap();
    }
    sum
}

/// As `field_interned`, for values that are past the flat first level of the pages.
#[inline(never)]
fn field_interned_far(
    outside: &mut salsa::Outside<TestDb>,
    db: &TestDb,
    names: &[NameKey],
    rounds: usize,
) -> usize {
    field_interned(outside, db, names, rounds)
}

/// As `intern_hit`, for the last values of `BIG`.
#[inline(never)]
fn intern_hit_far(outside: &mut salsa::Outside<TestDb>, db: &TestDb, rounds: usize) -> usize {
    let mut sum = 0;
    for _ in 0..rounds {
        sum += outside
            .session(black_box(db), |session| {
                let mut sum = 0;
                for i in BIG - COUNT..BIG {
                    let name = Name::new_in(session, black_box(i));
                    sum += Name::value_in(name, session) + 1;
                }
                sum
            })
            .unwrap();
    }
    sum
}

/// Each round is a new revision in which the query interns its values again: every one is found, and (the first time in the
/// revision) moved to the front of the LRU list.
#[inline(never)]
fn lru_bump(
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
                let mut sum = 0;
                for name in {
                    let arg = session.attach(seed).unwrap();
                    make_names::in_session(session, arg)
                }
                .unwrap()
                {
                    let name = session.attach::<Name<'static>>(name).unwrap();
                    sum += Name::value_in(session.slotted(name), session) + 1;
                }
                sum
            })
            .unwrap();
    }
    sum
}

/// Each round writes the trigger, so that a query runs again that opens (`held`) or attaches the links of a memo that does not: the
/// function to `--toggle-collect` is this one.
#[inline(never)]
fn held_rounds(
    outside: &mut salsa::Outside<TestDb>,
    db: &mut TestDb,
    trigger: salsa::Detached<Seed, TestDb>,
    seed: salsa::Detached<Seed, TestDb>,
    held: bool,
    rounds: usize,
) -> usize {
    let mut sum = 0;
    for round in 0..rounds {
        Seed::set_value(outside, trigger, db).unwrap().to(round + 1);
        sum += outside
            .session(&*db, |session| {
                {
                    let arg0 = session.attach(trigger).unwrap();
                    let arg1 = session.attach(seed).unwrap();
                    read_links::in_session(session, arg0, arg1, held)
                }
                .unwrap()
            })
            .unwrap();
    }
    sum
}

/// Each round deletes every struct that has a memo (the seed says none) and makes them again, each with its memo: the deletion is in the
/// revision that reads the empty list, so the rounds are what is counted, in `discard`, the function to `--toggle-collect`.
#[inline(never)]
fn discard(
    outside: &mut salsa::Outside<TestDb>,
    db: &mut TestDb,
    seed: salsa::Detached<Seed, TestDb>,
    rounds: usize,
) -> usize {
    let mut sum = 0;
    for _ in 0..rounds {
        Seed::set_value(outside, seed, db).unwrap().to(0);
        sum += outside
            .session(&*db, |session| {
                {
                    let arg = session.attach(seed).unwrap();
                    make_some::in_session(session, arg)
                }
                .unwrap()
                .len()
            })
            .unwrap();
        Seed::set_value(outside, seed, db).unwrap().to(COUNT);
        sum += outside
            .session(&*db, |session| {
                let mut sum = 0;
                for made in {
                    let arg = session.attach(seed).unwrap();
                    make_some::in_session(session, arg)
                }
                .unwrap()
                {
                    sum += {
                        let arg = session.attach::<Made<'static>>(made).unwrap();
                        read_made::in_session(session, arg)
                    }
                    .unwrap();
                }
                sum
            })
            .unwrap();
    }
    sum
}

/// Each round writes the seed, so that the structs that `make` returns have a new field and every query of them runs again, and its memo
/// displaces the one before: what a query that is run again ends with is in `rerun`, the function to `--toggle-collect`.
#[inline(never)]
fn rerun(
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
                let mut sum = 0;
                for made in {
                    let arg = session.attach(seed).unwrap();
                    make::in_session(session, arg)
                }
                .unwrap()
                {
                    sum += {
                        let arg = session.attach::<Made<'static>>(made).unwrap();
                        read_made::in_session(session, arg)
                    }
                    .unwrap();
                }
                sum
            })
            .unwrap();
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
    let (mut db, mut outside) = TestDb::open();
    let seed = plain_seed(&mut outside, &db, 0);
    let (made, names, warm, warm_names): (Vec<MadeKey>, Vec<NameKey>, usize, usize) = outside
        .session(&db, |session| {
            let made = {
                let arg = session.attach(seed).unwrap();
                make::in_session(session, arg)
            }
            .unwrap();
            let names: Vec<NameKey> = (0..COUNT)
                .map(|i| {
                    let made = Name::new_in(session, i).key();
                    session.detach(made)
                })
                .collect();
            // The memos are made once, so that every fetch that is counted is of a memo.
            let warm: usize = made
                .iter()
                .map(|&m| {
                    {
                        let arg = session.attach(m).unwrap();
                        read_made::in_session(session, arg)
                    }
                    .unwrap()
                })
                .sum();
            let warm_names: usize = names
                .iter()
                .map(|&n| {
                    {
                        let arg = session.attach(n).unwrap();
                        read_name::in_session(session, arg)
                    }
                    .unwrap()
                })
                .sum();
            (made, names, warm, warm_names)
        })
        .unwrap();
    let expected: usize = (0..COUNT).map(|i| i + 1).sum();
    assert_eq!(warm, expected);
    assert_eq!(warm_names, expected);
    let mut expected_sum = None;
    let sum = match mode.as_str() {
        "tracked_fetch" => fetch_tracked(&mut outside, &db, &made, rounds),
        "tracked_field" => field_tracked(&mut outside, &db, &made, rounds) + rounds * COUNT,
        "interned_fetch" => fetch_interned(&mut outside, &db, &names, rounds),
        "interned_field" => field_interned(&mut outside, &db, &names, rounds) + rounds * COUNT,
        "intern_hit" => intern_hit(&mut outside, &db, rounds),
        "scratch" => {
            expected_sum = Some(rounds * COUNT);
            scratch_reach(&db, rounds)
        }
        "rerun" => {
            drop(names);
            drop(made);
            // The memos are made once, so that every round displaces some.
            let _ = outside
                .session(&db, |session| {
                    {
                        let arg = session.attach(seed).unwrap();
                        make::in_session(session, arg)
                    }
                    .unwrap()
                    .iter()
                    .map(|&m| {
                        {
                            let arg = session.attach(m).unwrap();
                            read_made::in_session(session, arg)
                        }
                        .unwrap()
                    })
                    .sum::<usize>()
                })
                .unwrap();
            let once: usize = (0..COUNT).map(|i| i + 1).sum();
            expected_sum = Some(once * rounds + (1..=rounds).map(|r| r * COUNT).sum::<usize>());
            rerun(&mut outside, &mut db, seed, rounds)
        }
        "discard" => {
            drop(made);
            drop(names);
            expected_sum = Some(rounds * expected);
            discard(&mut outside, &mut db, seed, rounds)
        }
        "held" | "attached" => {
            drop(made);
            drop(names);
            let trigger = plain_seed(&mut outside, &db, 0);
            // The links are made once, so that what a round runs again is the query that opens them.
            outside
                .session(&db, |session| {
                    {
                        let arg = session.attach(seed).unwrap();
                        make_names::in_session(session, arg)
                    }
                    .unwrap()
                    .len()
                })
                .unwrap();
            expected_sum = Some(rounds * (0..COUNT).sum::<usize>());
            held_rounds(&mut outside, &mut db, trigger, seed, mode == "held", rounds)
        }
        "lru_bump" => {
            drop(made);
            drop(names);
            lru_bump(&mut outside, &mut db, seed, rounds)
        }
        "field_far" | "intern_hit_far" => {
            let far: Vec<NameKey> = outside
                .session(&db, |session| {
                    (0..BIG)
                        .map(|i| {
                            let made = Name::new_in(session, i).key();
                            session.detach(made)
                        })
                        .collect()
                })
                .unwrap();
            let last = &far[BIG - COUNT..];
            let once: usize = (BIG - COUNT..BIG).sum();
            if mode == "field_far" {
                expected_sum = Some(once * rounds);
                field_interned_far(&mut outside, &db, last, rounds)
            } else {
                expected_sum = Some((once + COUNT) * rounds);
                intern_hit_far(&mut outside, &db, rounds)
            }
        }
        other => panic!("unknown mode {other}"),
    };
    assert_eq!(black_box(sum), expected_sum.unwrap_or(expected * rounds));
}
