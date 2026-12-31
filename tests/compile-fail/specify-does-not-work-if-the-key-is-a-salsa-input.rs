//! Test that `specify` does not work if the key is a `salsa::input`
//! compilation fails
#![allow(warnings)]

trait Needs: salsa::Database + salsa::Has<MyInput> + salsa::Has<MyTracked<'static>> + salsa::Identity<Is = TestDb> {}

#[salsa::db(jars(MyInput, MyTracked<'static>))]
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
    field: u32,
}

#[salsa::tracked]
struct MyTracked<'db> {
    field: u32,
}

#[salsa::tracked(specify)]
fn tracked_fn<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    input: salsa::Branded<'db, 'b, MyInput>,
) -> Result<salsa::Detached<MyTracked<'static>, TestDb>, salsa::Stopped> {
    let doubled = *MyInput::field_in(query.slotted(input), query) * 2;
    Ok({ let made = MyTracked::new_in(query, doubled).key(); query.detach(made) })
}

fn main() {}
