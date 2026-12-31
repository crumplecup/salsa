//! Test that `PartialOrd` and `Ord` can be derived for tracked structs

use salsa::{Branded, Detached, Query};
use test_log::test;

trait Needs:
    salsa::Database
    + salsa::Identity<Is = TestDb>
    + salsa::Has<Input>
    + salsa::Has<MyTracked<'static>>
    + salsa::Has<create_tracked>
{
}

#[salsa::db(jars(Input, MyTracked<'static>, create_tracked))]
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
fn create_tracked<'db, 'b>(
    query: &mut Query<'db, 'b, '_, impl Needs>,
    input: Branded<'db, 'b, Input>,
) -> Result<Detached<MyTracked<'static>, TestDb>, salsa::Stopped> {
    let made = {
        let arg = Input::value_in(query.slotted(input), query);
        MyTracked::new_in(query, arg)
    };
    Ok(query.detach(made.key()))
}

#[test]
fn execute() {
    let (db, mut outside) = TestDb::open();
    outside
        .session(&db, |session| {
            let input1 = Input::new_in(session, 20);
            let input2 = Input::new_in(session, 10);
            create_tracked::in_session(session, input1.key()).unwrap();
            create_tracked::in_session(session, input2.key()).unwrap();
        })
        .unwrap();

    // The structs the database lists, in the order they were made: the first has the greater value.
    let inputs: Vec<Input> = Input::ingredient(&db)
        .entries()
        .map(|entry| entry.as_struct())
        .collect();
    let [input1, input2] = inputs[..] else {
        panic!("two inputs were made")
    };

    // Compares by ID and not by value.
    assert!(input1 <= input2);

    let tracked = salsa::plumbing::tracked_struct::IngredientImpl::entries(
        MyTracked::ingredient_bound(salsa::plumbing::ZalsaDatabase::zalsa(&db)),
    )
    .collect::<Vec<_>>();
    assert_eq!(tracked.len(), 2);
    assert!(tracked[0].as_struct() <= tracked[1].as_struct());
}
