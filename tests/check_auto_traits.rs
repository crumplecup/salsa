//! Test that auto trait impls exist as expected.

use std::panic::UnwindSafe;

use salsa::plumbing::HasStorage;
use test_log::test;

trait Needs:
    salsa::Database
    + salsa::Identity<Is = TestDb>
    + salsa::Has<MyInput>
    + salsa::Has<MyTracked<'static>>
    + salsa::Has<MyInterned<'static>>
    + salsa::Has<test>
{
}

#[salsa::db(jars(MyInput, MyTracked<'static>, MyInterned<'static>, test))]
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

#[salsa::input]
struct MyInput {
    field: String,
}

#[salsa::tracked]
struct MyTracked<'db> {
    #[returns(copy)]
    field: salsa::Detached<MyInterned<'static>, TestDb>,
}

#[salsa::interned]
struct MyInterned<'db> {
    field: String,
}

#[salsa::tracked(returns(copy))]
fn test<'db, 'b>(
    query: &salsa::Query<'db, 'b, impl Needs>,
    input: salsa::Branded<'db, 'b, MyInput>,
) -> Result<(), salsa::Stopped> {
    let input = is_send(is_sync(input.keyed()));
    let field = MyInput::field_in(query.slotted(query.reopen::<MyInput>(input)), query).clone();
    let interned = is_send(is_sync(MyInterned::new_in(query, field)));
    let kept = is_send(is_sync(query.detach(interned.key())));
    let _tracked_struct = is_send(is_sync(MyTracked::new_in(query, kept)));
    Ok(())
}

fn is_send<T: Send>(t: T) -> T {
    t
}

fn is_sync<T: Send>(t: T) -> T {
    t
}

fn is_unwind_safe<T: UnwindSafe>(t: T) -> T {
    t
}

#[test]
fn execute() {
    let (db, mut outside) = TestDb::open();
    let db = is_send(db);
    let _handle = is_send(is_sync(is_unwind_safe(
        db.storage().clone().into_zalsa_handle(),
    )));

    outside
        .session(&db, |session| {
            let input = MyInput::new_in(session, "Hello".to_string()).key();
            test::in_session(session, input).unwrap();
        })
        .unwrap();
}
