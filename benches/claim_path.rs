//! What claiming and releasing a query costs, with an execution that does nothing.
//!
//! A plain `main`, so that callgrind sees only the re-runs: `rerun` is the function to `--toggle-collect`, and the
//! difference between two numbers of `ROUNDS` (the first argument, default 1) is the cost of the re-runs in the
//! difference. Each round changes the input that every query reads, so each query is verified, claimed, executed (one
//! addition) and released again: the claim table is on the path of each, and the rest is the same for any claim table.

use std::hint::black_box;

use salsa::Setter;

trait Needs:
    salsa::Database
    + salsa::Identity<Is = TestDb>
    + salsa::Has<Round>
    + salsa::Has<Cell>
    + salsa::Has<root>
{
}

#[salsa::db(jars(Round, Cell, root))]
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

const ROOTS: usize = 256;

#[salsa::input]
struct Round {
    #[returns(copy)]
    value: usize,
}

#[salsa::input]
struct Cell {
    #[returns(copy)]
    value: usize,
}

#[salsa::tracked(returns(copy))]
#[inline(never)]
fn root<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    round: salsa::Branded<'db, 'b, Round>,
    input: salsa::Branded<'db, 'b, Cell>,
) -> Result<usize, salsa::Stopped> {
    Ok(Round::value_in(query.slotted(round), query) + Cell::value_in(query.slotted(input), query))
}

#[inline(never)]
fn rerun(
    outside: &mut salsa::Outside<TestDb>,
    db: &mut TestDb,
    round: salsa::Detached<Round, TestDb>,
    cells: &[salsa::Detached<Cell, TestDb>],
    rounds: usize,
) -> usize {
    let mut sum = 0;
    for r in 0..rounds {
        Round::set_value(outside, round, db).unwrap().to(r + 1);
        sum += outside
            .session(&*db, |session| {
                let round = session.attach(round).unwrap();
                let mut sum = 0;
                for &cell in cells {
                    sum +=
                        root::in_session(session, round, session.attach(black_box(cell)).unwrap())
                            .unwrap();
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
    let (round, cells) = outside
        .session(&db, |session| {
            let made = Round::new_in(session, 0).key();
            let round = session.detach(made);
            let cells: Vec<salsa::Detached<Cell, TestDb>> = (0..ROOTS)
                .map(|i| {
                    let made = Cell::new_in(session, i).key();
                    session.detach(made)
                })
                .collect();
            (round, cells)
        })
        .unwrap();
    outside
        .session(&db, |session| {
            let round = session.attach(round).unwrap();
            for &cell in &cells {
                root::in_session(session, round, session.attach(cell).unwrap()).unwrap();
            }
        })
        .unwrap();
    black_box(rerun(&mut outside, &mut db, round, &cells, rounds));
}
