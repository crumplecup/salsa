//! Test for a tracked struct where an untracked field has a
//! very poorly chosen hash impl (always returns 0).
//!
//! This demonstrates that tracked struct ids will always change if
//! untracked fields on a struct change values, because although struct
//! ids are based on the *hash* of the untracked fields, ids are generational
//! based on the field values.

use salsa::{Database as Db, Setter};
use test_log::test;

trait Needs:
    salsa::Database
    + salsa::Identity<Is = TestDb>
    + Db
    + salsa::Has<MyInput>
    + salsa::Has<MyTracked<'static>>
    + salsa::Has<the_fn>
    + salsa::Has<create_tracked>
    + salsa::Has<with_tracked>
{
}

#[salsa::db(jars(MyInput, MyTracked<'static>, the_fn, create_tracked, with_tracked))]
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
struct MyInput {
    #[returns(copy)]
    field: u64,
}

#[derive(PartialEq, Eq, PartialOrd, Ord, Debug, Clone)]
struct BadHash {
    field: u64,
}

impl From<u64> for BadHash {
    fn from(value: u64) -> Self {
        Self { field: value }
    }
}

impl std::hash::Hash for BadHash {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        state.write_i16(0);
    }
}

#[salsa::tracked]
struct MyTracked<'db> {
    field: BadHash,
}

#[salsa::tracked(returns(copy))]
fn the_fn<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    input: salsa::Branded<'db, 'b, MyInput>,
) -> Result<(), salsa::Stopped> {
    let field = MyInput::field_in(query.slotted(input), query);
    let tracked0 = MyTracked::new_in(query, BadHash::from(field));
    assert_eq!(MyTracked::field_in(tracked0.slotted(), query).field, field);
    Ok(())
}

#[test]
fn execute() {
    let (mut db, mut outside) = TestDb::open();

    let input = new_input(&mut outside, &db, 1);

    run(&mut outside, &db, input);

    MyInput::set_field(&mut outside, input, &mut db)
        .unwrap()
        .to(0);

    run(&mut outside, &db, input);
}

fn new_input(
    outside: &mut salsa::Outside<TestDb>,
    db: &TestDb,
    field: u64,
) -> salsa::Detached<MyInput, TestDb> {
    outside
        .session(db, |session| {
            let made = MyInput::new_in(session, field).key();
            session.detach(made)
        })
        .unwrap()
}

fn run(outside: &mut salsa::Outside<TestDb>, db: &TestDb, input: salsa::Detached<MyInput, TestDb>) {
    outside
        .session(db, |session| {
            the_fn::in_session(session, session.attach(input).unwrap()).unwrap();
        })
        .unwrap()
}

#[salsa::tracked(returns(copy))]
fn create_tracked<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    input: salsa::Branded<'db, 'b, MyInput>,
) -> Result<salsa::Detached<MyTracked<'static>, TestDb>, salsa::Stopped> {
    let field = MyInput::field_in(query.slotted(input), query);
    Ok({
        let made = MyTracked::new_in(query, BadHash::from(field))
            .slotted()
            .key();
        query.detach(made)
    })
}

#[salsa::tracked(returns(copy))]
fn with_tracked<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    tracked: salsa::Branded<'db, 'b, MyTracked<'db>>,
) -> Result<u64, salsa::Stopped> {
    Ok(MyTracked::field_in(query.slotted(tracked), query).field)
}

#[test]
fn dependent_query() {
    let (mut db, mut outside) = TestDb::open();
    let input = new_input(&mut outside, &db, 1);
    let with = |outside: &mut salsa::Outside<_>, db: &TestDb| {
        outside
            .session(db, |session| {
                let tracked =
                    create_tracked::in_session(session, session.attach(input).unwrap()).unwrap();
                with_tracked::in_session(
                    session,
                    session.attach::<MyTracked<'static>>(tracked).unwrap(),
                )
                .unwrap()
            })
            .unwrap()
    };

    assert_eq!(with(&mut outside, &db), 1);

    MyInput::set_field(&mut outside, input, &mut db)
        .unwrap()
        .to(0);

    // We now re-run the query that creates the tracked struct.
    //
    // Salsa will re-use the `MyTracked` struct from the previous revision,
    // but practically it has been re-created due to generational ids.
    assert_eq!(with(&mut outside, &db), 0);

    MyInput::set_field(&mut outside, input, &mut db)
        .unwrap()
        .to(2);
    assert_eq!(with(&mut outside, &db), 2);
}
