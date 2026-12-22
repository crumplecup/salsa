//! `specify` with the proof of a running query and of the struct it made: neither is looked for, and a struct that
//! the query did not make is not accepted (`compile-fail/specify_of_a_struct_not_made_here.rs`).

use salsa::{Detached, Setter};

trait Needs:
    salsa::Database
    + salsa::Has<MyInput>
    + salsa::Has<MyTracked<'static>>
    + salsa::Has<tracked_fn>
    + salsa::Has<extra>
{
}

#[salsa::db(jars(MyInput, MyTracked<'static>, tracked_fn, extra))]
#[derive(Default, Clone)]
struct TestDb {
    storage: salsa::Storage<Self>,
}

impl salsa::Database for TestDb {}

impl Needs for TestDb {}

#[salsa::input]
struct MyInput {
    #[returns(copy)]
    field: u32,
}

#[salsa::tracked]
struct MyTracked<'db> {
    #[returns(copy)]
    field: u32,
}

/// Makes the struct in a query and specifies `extra` of it, in the one way that needs no look.
#[salsa::tracked(returns(copy))]
fn tracked_fn(db: &impl Needs, input: MyInput) -> Detached<MyTracked<'static>> {
    salsa::with_query(db, |query| {
        let made = MyTracked::new_in(query, input.field(db) * 2);
        if input.field(db) != 0 {
            extra::specify_in(query, made, 2222);
        }
        query.detach(made.key())
    })
    .unwrap()
}

#[salsa::tracked(returns(copy), specify)]
fn extra<'db>(_db: &'db impl Needs, _input: MyTracked<'db>) -> u32 {
    0
}

#[test]
fn a_struct_the_query_made_is_specified_with_its_proof() {
    let db = TestDb::default();
    let input = MyInput::new(&db, 22);
    let tracked = tracked_fn(&db, input).to_db(&db).unwrap();
    assert_eq!(tracked.field(&db), 44);
    assert_eq!(extra(&db, tracked), 2222);
}

#[test]
fn a_struct_that_is_not_specified_has_the_function_to_run() {
    let db = TestDb::default();
    let input = MyInput::new(&db, 0);
    let tracked = tracked_fn(&db, input).to_db(&db).unwrap();
    assert_eq!(tracked.field(&db), 0);
    assert_eq!(extra(&db, tracked), 0);
}

#[test]
fn a_specified_value_follows_the_input_across_revisions() {
    let mut db = TestDb::default();
    let input = MyInput::new(&db, 5);
    let first = tracked_fn(&db, input).to_db(&db).unwrap();
    assert_eq!(extra(&db, first), 2222);

    input.set_field(&mut db).to(0);
    let second = tracked_fn(&db, input).to_db(&db).unwrap();
    assert_eq!(second.field(&db), 0);
    assert_eq!(extra(&db, second), 0);

    input.set_field(&mut db).to(9);
    let third = tracked_fn(&db, input).to_db(&db).unwrap();
    assert_eq!(third.field(&db), 18);
    assert_eq!(extra(&db, third), 2222);
}
