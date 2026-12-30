//! `specify` with the proof of a running query and of the struct it made: neither is looked for, and a struct that
//! the query did not make is not accepted (`compile-fail/specify_of_a_struct_not_made_here.rs`).

use salsa::{Detached, Setter};

trait Needs:
    salsa::Database
    + salsa::Identity<Is = TestDb>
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
fn tracked_fn<'db, 'b>(
    query: &salsa::Query<'db, 'b, impl Needs>,
    input: salsa::Branded<'db, 'b, MyInput>,
) -> Result<Detached<MyTracked<'static>, TestDb>, salsa::Stopped> {
    let field = MyInput::field_in(query.slotted(input), query);
    let made = MyTracked::new_in(query, field * 2);
    if field != 0 {
        extra::specify_in(query, made, 2222);
    }
    Ok(query.detach(made.key()))
}

#[salsa::tracked(returns(copy), specify)]
fn extra<'db, 'b>(
    _query: &salsa::Query<'db, 'b, impl Needs>,
    _input: salsa::Branded<'db, 'b, MyTracked<'db>>,
) -> Result<u32, salsa::Stopped> {
    Ok(0)
}

/// A new input, as the database holds it.
fn input(db: &TestDb, field: u32) -> salsa::Detached<MyInput, TestDb> {
    salsa::with_session(db, |session| {
        session.detach(MyInput::new_in(session, field).key())
    })
    .unwrap()
}

/// What `tracked_fn` makes for the input.
fn made(
    db: &TestDb,
    input: salsa::Detached<MyInput, TestDb>,
) -> Detached<MyTracked<'static>, TestDb> {
    salsa::with_session(db, |session| {
        tracked_fn::in_session(session, session.attach(input).unwrap()).unwrap()
    })
    .unwrap()
}

/// The field of what `tracked_fn` made, and what `extra` gives for it.
fn field_and_extra(db: &TestDb, tracked: Detached<MyTracked<'static>, TestDb>) -> (u32, u32) {
    salsa::with_session(db, |session| {
        let key = session.attach::<MyTracked<'static>>(tracked).unwrap();
        (
            MyTracked::field_in(session.slotted(key), session),
            extra::in_session(session, key).unwrap(),
        )
    })
    .unwrap()
}

#[test]
fn a_struct_the_query_made_is_specified_with_its_proof() {
    let db = TestDb::default();
    let input = input(&db, 22);
    assert_eq!(field_and_extra(&db, made(&db, input)), (44, 2222));
}

#[test]
fn a_struct_that_is_not_specified_has_the_function_to_run() {
    let db = TestDb::default();
    let input = input(&db, 0);
    assert_eq!(field_and_extra(&db, made(&db, input)), (0, 0));
}

#[test]
fn a_specified_value_follows_the_input_across_revisions() {
    let mut db = TestDb::default();
    let input = input(&db, 5);
    assert_eq!(field_and_extra(&db, made(&db, input)).1, 2222);

    MyInput::set_field(input, &mut db).to(0);
    assert_eq!(field_and_extra(&db, made(&db, input)), (0, 0));

    MyInput::set_field(input, &mut db).to(9);
    assert_eq!(field_and_extra(&db, made(&db, input)), (18, 2222));
}
