//! Test that a setting a field on a `#[salsa::input]`
//! overwrites and returns the old value.

use salsa::Database;
use test_log::test;

trait Needs:
    salsa::Database
    + salsa::Identity<Is = TestDb>
    + salsa::Has<MyInput>
    + salsa::Has<MyTracked<'static>>
    + salsa::Has<create_tracked_list>
{
}

#[salsa::db(jars(MyInput, MyTracked<'static>, create_tracked_list))]
#[derive(Default, Clone)]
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

#[salsa::input(debug)]
struct MyInput {
    field: String,
}

#[salsa::tracked(debug)]
struct MyTracked<'db> {
    #[tracked]
    #[returns(copy)]
    data: MyInput,
    #[tracked]
    next: MyList,
}

#[derive(PartialEq, Eq, Clone, Debug)]
enum MyList {
    None,
    Next(salsa::Detached<MyTracked<'static>, TestDb>),
}

#[salsa::tracked(returns(copy))]
fn create_tracked_list<'db, 'b>(
    query: &salsa::Query<'db, 'b, impl Needs>,
    input: salsa::Branded<'db, 'b, MyInput>,
) -> Result<salsa::Detached<MyTracked<'static>, TestDb>, salsa::Stopped> {
    let input = query.detach(input).to_db(query.db());
    let t0 = MyTracked::new_in(query, input, MyList::None);
    let t1 = MyTracked::new_in(query, input, MyList::Next(query.detach(t0.slotted().key())));
    Ok(query.detach(t1.slotted().key()))
}

#[test]
fn execute() {
    let (db, mut outside) = TestDb::open();
    let (t0, t1) = outside
        .session(&db, |session| {
            let input = MyInput::new_in(session, "foo".to_string()).key();
            let t0 = create_tracked_list::in_session(session, input).unwrap();
            let t1 = create_tracked_list::in_session(session, input).unwrap();
            (t0.to_db(&db), t1.to_db(&db))
        })
        .unwrap();
    // Printing needs the database attached.
    db.attach(|_| {
        expect_test::expect![[r#"
            MyTracked {
                [salsa id]: Id(81),
            }
        "#]]
        .assert_debug_eq(&t0);
    });
    assert_eq!(t0, t1);
}
