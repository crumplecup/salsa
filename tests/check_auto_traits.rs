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
fn test(db: &impl Needs, input: MyInput) {
    let input = is_send(is_sync(input));
    let interned = is_send(is_sync(MyInterned::new(db, input.field(db).clone())));
    let kept = salsa::with_session(db, |session| {
        session.detach(session.adopt(interned).unwrap())
    })
    .unwrap();
    let _tracked_struct = is_send(is_sync(MyTracked::new(db, kept)));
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
    let db = is_send(TestDb::default());
    let _handle = is_send(is_sync(is_unwind_safe(
        db.storage().clone().into_zalsa_handle(),
    )));
    let input = MyInput::new(&db, "Hello".to_string());
    test(&db, input);
}
