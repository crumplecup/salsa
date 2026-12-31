//! Test that `specify` does not work if the key is a `salsa::interned`
//! compilation fails
#![allow(warnings)]

trait Needs: salsa::Database + salsa::Has<MyInterned<'static>> + salsa::Has<MyTracked<'static>> + salsa::Identity<Is = TestDb> {}

#[salsa::db(jars(MyInterned<'static>, MyTracked<'static>))]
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

#[salsa::interned]
struct MyInterned<'db> {
    field: u32,
}

#[salsa::tracked]
struct MyTracked<'db> {
    field: u32,
}

#[salsa::tracked(specify)]
fn tracked_fn<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    input: salsa::Branded<'db, 'b, MyInterned<'db>>,
) -> Result<salsa::Detached<MyTracked<'static>, TestDb>, salsa::Stopped> {
    let doubled = *MyInterned::field_in(query.slotted(input), query) * 2;
    Ok({ let made = MyTracked::new_in(query, doubled).key(); query.detach(made) })
}

fn main() {}
