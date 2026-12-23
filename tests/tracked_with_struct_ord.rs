//! Test that `PartialOrd` and `Ord` can be derived for tracked structs

use salsa::Database;
use test_log::test;

trait Needs:
    salsa::Database + salsa::Has<Input> + salsa::Has<MyTracked<'static>> + salsa::Has<create_tracked>
{
}

#[salsa::db(jars(Input, MyTracked<'static>, create_tracked))]
#[derive(Default, Clone)]
struct TestDb {
    storage: salsa::Storage<Self>,
}

impl salsa::Database for TestDb {}

impl Needs for TestDb {}

#[salsa::input]
#[derive(PartialOrd, Ord)]
struct Input {
    #[returns(copy)]
    value: usize,
}

#[salsa::tracked(debug)]
#[derive(Ord, PartialOrd)]
struct MyTracked<'db> {
    #[returns(copy)]
    value: usize,
}

#[salsa::tracked(returns(copy))]
fn create_tracked(db: &impl Needs, input: Input) -> salsa::Detached<MyTracked<'static>, _> {
    salsa::with_query(db, |query| {
        query.detach(
            query
                .adopt({ MyTracked::new(db, input.value(db)) })
                .unwrap(),
        )
    })
    .unwrap()
}

#[test]
fn execute() {
    TestDb::default().attach(|db| {
        let input1 = Input::new(db, 20);
        let input2 = Input::new(db, 10);

        // Compares by ID and not by value.
        assert!(input1 <= input2);

        let t0: MyTracked = create_tracked(db, input1).to_db(db);
        let t1: MyTracked = create_tracked(db, input2).to_db(db);

        assert!(t0 <= t1);
    })
}
