//! Test an id field whose `PartialEq` impl is always true.

use salsa::Setter;
use test_log::test;

trait Needs:
    salsa::Database
    + salsa::Identity<Is = TestDb>
    + salsa::Has<MyInput>
    + salsa::Has<MyTracked<'static>>
    + salsa::Has<the_fn>
{
}

#[salsa::db(jars(MyInput, MyTracked<'static>, the_fn))]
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
    field: bool,
}

#[allow(clippy::derived_hash_with_manual_eq)]
#[derive(Eq, Hash, Debug, Clone)]
struct BadEq {
    field: bool,
}

impl PartialEq for BadEq {
    fn eq(&self, _other: &Self) -> bool {
        true
    }
}

impl From<bool> for BadEq {
    fn from(value: bool) -> Self {
        Self { field: value }
    }
}

#[salsa::tracked]
struct MyTracked<'db> {
    field: BadEq,
}

#[salsa::tracked(returns(copy))]
fn the_fn<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    input: salsa::Branded<'db, 'b, MyInput>,
) -> Result<(), salsa::Stopped> {
    let field = MyInput::field_in(query.slotted(input), query);
    let tracked0 = MyTracked::new_in(query, BadEq::from(field));
    assert_eq!(MyTracked::field_in(tracked0.slotted(), query).field, field);
    Ok(())
}

#[test]
fn execute() {
    let (mut db, mut outside) = TestDb::open();

    let input = outside
        .session(&db, |session| {
            let made = MyInput::new_in(session, true).key();
            session.detach(made)
        })
        .unwrap();
    let run = |outside: &mut salsa::Outside<_>, db: &TestDb| {
        outside
            .session(db, |session| {
                the_fn::in_session(session, session.attach(input).unwrap()).unwrap();
            })
            .unwrap()
    };

    run(&mut outside, &db);

    MyInput::set_field(&mut outside, input, &mut db)
        .unwrap()
        .to(false);
    run(&mut outside, &db);
}
