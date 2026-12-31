//! Test that a `tracked` fn on a `salsa::input`
//! compiles and executes successfully.
#![allow(warnings)]

trait Needs:
    salsa::Database
    + salsa::Identity<Is = TestDb>
    + salsa::Has<MyInput>
    + salsa::Has<MyTracked<'static>>
    + salsa::Has<tracked_fn>
    + salsa::Has<tracked_fn_extra>
{
}

#[salsa::db(jars(MyInput, MyTracked<'static>, tracked_fn, tracked_fn_extra))]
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
    field: u32,
}

#[salsa::tracked]
struct MyTracked<'db> {
    #[returns(copy)]
    field: u32,
}

#[salsa::tracked(returns(copy))]
fn tracked_fn<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    input: salsa::Branded<'db, 'b, MyInput>,
) -> Result<salsa::Detached<MyTracked<'static>, TestDb>, salsa::Stopped> {
    let field = MyInput::field_in(query.slotted(input), query);
    let t = MyTracked::new_in(query, field * 2);
    let slotted = t.slotted();
    if field != 0 {
        tracked_fn_extra::specify_in(query, t, 2222);
    }
    Ok(query.detach(slotted.key()))
}

#[salsa::tracked(returns(copy), specify)]
fn tracked_fn_extra<'db, 'b>(
    _query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    _input: salsa::Branded<'db, 'b, MyTracked<'db>>,
) -> Result<u32, salsa::Stopped> {
    Ok(0)
}

/// What the function made for an input with the field, and what is specified of it.
fn run(field: u32) -> (u32, u32) {
    let (db, mut outside) = TestDb::open();
    outside
        .session(&db, |session| {
            let input = MyInput::new_in(session, field).key();
            let detached = tracked_fn::in_session(session, input).unwrap();
            let tracked = session.attach::<MyTracked<'static>>(detached).unwrap();
            (
                MyTracked::field_in(session.slotted(tracked), session),
                tracked_fn_extra::in_session(session, tracked).unwrap(),
            )
        })
        .unwrap()
}

#[test]
fn execute_when_specified() {
    assert_eq!(run(22), (44, 2222));
}

#[test]
fn execute_when_not_specified() {
    assert_eq!(run(0), (0, 0));
}
