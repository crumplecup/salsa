#![cfg(feature = "persistence")]

//! A pass that leaves a memo says why, at the memo that cannot be shown valid and not at everything above it.
//!
//! An incremental run of cordial on itself left 2.6 M memos after each flip, and named a reason for 1.5 M of them: the rest were left by
//! a memo that could not be shown valid by what it read, and said nothing of why. A memo that read something untracked is the root of
//! such a chain, and the memos that read it are left for it, not for the same reason: the first is what to fix.

use salsa::{Database, Durability, Setter, Storage};

trait Needs:
    salsa::Database
    + salsa::Identity<Is = Db>
    + salsa::Has<Cell>
    + salsa::Has<reads_untracked>
    + salsa::Has<reads_that>
    + salsa::Has<reads_only_the_cell>
{
}

impl Needs for Db {}

#[salsa::input]
struct Cell {
    #[returns(copy)]
    value: usize,
}

#[salsa::tracked(returns(copy))]
fn reads_untracked<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    cell: salsa::Branded<'db, 'b, Cell>,
) -> Result<usize, salsa::Stopped> {
    query.report_untracked_read();
    Ok(Cell::value_in(query.slotted(cell), query))
}

#[salsa::tracked(returns(copy))]
fn reads_that<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    cell: salsa::Branded<'db, 'b, Cell>,
) -> Result<usize, salsa::Stopped> {
    Ok(*reads_untracked::in_query(query, cell)? + 1)
}

#[salsa::tracked(returns(copy))]
fn reads_only_the_cell<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    cell: salsa::Branded<'db, 'b, Cell>,
) -> Result<usize, salsa::Stopped> {
    Ok(Cell::value_in(query.slotted(cell), query) + 1)
}

#[salsa::db(jars(Cell, reads_untracked, reads_that, reads_only_the_cell))]
#[derive(Clone)]
struct Db {
    storage: Storage<Self>,
}

impl Db {
    fn open() -> (Self, salsa::Outside<Self>) {
        let (storage, outside) = salsa::Storage::open();
        (Self { storage }, outside)
    }
}

impl Database for Db {}

/// A cell of the durability, with the value.
fn new_cell(
    outside: &mut salsa::Outside<Db>,
    db: &Db,
    value: usize,
    durability: Durability,
) -> salsa::Detached<Cell, Db> {
    outside
        .session(db, |session| {
            let cell = Cell::builder(value).durability(durability).new_in(session);
            session.detach(cell.key())
        })
        .unwrap()
}

fn reads_that_of(
    outside: &mut salsa::Outside<Db>,
    db: &Db,
    cell: salsa::Detached<Cell, Db>,
) -> usize {
    outside
        .session(db, |session| {
            reads_that::in_session(session, session.attach(cell).unwrap()).unwrap()
        })
        .unwrap()
}

fn reads_only_the_cell_of(
    outside: &mut salsa::Outside<Db>,
    db: &Db,
    cell: salsa::Detached<Cell, Db>,
) -> usize {
    outside
        .session(db, |session| {
            reads_only_the_cell::in_session(session, session.attach(cell).unwrap()).unwrap()
        })
        .unwrap()
}

#[test]
fn the_memo_that_read_something_untracked_is_named_and_what_read_it_is_left_for_it() {
    let (mut db, mut outside) = Db::open();
    let cell = new_cell(&mut outside, &db, 1, Durability::LOW);
    let other = new_cell(&mut outside, &db, 1, Durability::LOW);
    assert_eq!(reads_that_of(&mut outside, &db, cell), 2);
    assert_eq!(reads_only_the_cell_of(&mut outside, &db, other), 2);

    // A write nothing read: every memo is out of date by durability, and none by what it read.
    let hoisted0 = new_cell(&mut outside, &db, 0, Durability::LOW);
    Cell::set_value(&mut outside, hoisted0, &mut db)
        .unwrap()
        .to(9);
    let report = salsa::Database::certify_unchanged_memos(&mut db, &mut outside);

    let said = |what: &str| {
        report
            .left_for
            .iter()
            .find(|(name, _)| name.contains(what))
            .map(|(_, count)| *count)
    };
    assert_eq!(
        said("reads_untracked: itself read something untracked"),
        Some(1),
        "the root names itself: {report:?}"
    );
    assert_eq!(
        said("reads_that: reads_untracked not shown"),
        Some(1),
        "what read it names it: {report:?}"
    );
    assert!(
        report.certified >= 1,
        "what read neither is shown valid: {report:?}"
    );
    assert_eq!(report.left, 2, "and nothing else is left: {report:?}");
}

/// A memo that no input of its durability has changed since it was verified is valid as a shallow verification finds it: the pass leaves it
/// to that, and neither reads what it read nor marks it. What a write of a low durability costs the rest of the world is this, and no more.
#[test]
fn a_memo_that_nothing_of_its_durability_reaches_is_left_to_durability_and_not_walked() {
    let (mut db, mut outside) = Db::open();
    let steady = new_cell(&mut outside, &db, 1, Durability::HIGH);
    let moving = new_cell(&mut outside, &db, 1, Durability::LOW);
    assert_eq!(reads_only_the_cell_of(&mut outside, &db, steady), 2);
    assert_eq!(reads_only_the_cell_of(&mut outside, &db, moving), 2);

    // A write of the lowest durability: what read the high one cannot have been reached by it.
    Cell::set_value(&mut outside, moving, &mut db)
        .unwrap()
        .to(5);
    let report = salsa::Database::certify_unchanged_memos(&mut db, &mut outside);

    assert_eq!(
        report.valid_by_durability, 1,
        "the memo that read the high input is left to durability: {report:?}"
    );
    assert_eq!(
        report.certified, 0,
        "and is not walked or marked: {report:?}"
    );
    // The one that read the low input changed, and is not shown valid.
    assert_eq!(report.left, 1, "{report:?}");
}
