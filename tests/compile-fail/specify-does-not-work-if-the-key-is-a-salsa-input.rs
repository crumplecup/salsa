//! Test that `specify` does not work if the key is a `salsa::input`
//! compilation fails
#![allow(warnings)]

trait Needs: salsa::Database + salsa::Has<MyInput> + salsa::Has<MyTracked<'static>> {}


#[salsa::input]
struct MyInput {
    field: u32,
}

#[salsa::tracked]
struct MyTracked<'db> {
    field: u32,
}

#[salsa::tracked(specify)]
fn tracked_fn(db: &impl Needs, input: MyInput) -> salsa::Detached<MyTracked<'static>, _> {
    salsa::with_query(db, |query| {
        query.detach(query.adopt(MyTracked::new(db, input.field(db) * 2)).unwrap())
    })
    .unwrap()
}

fn main() {}
