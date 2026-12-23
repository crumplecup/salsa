//! Test that `specify` does not work if the key is a `salsa::interned`
//! compilation fails
#![allow(warnings)]

trait Needs: salsa::Database + salsa::Has<MyInterned<'static>> + salsa::Has<MyTracked<'static>> {}


#[salsa::interned]
struct MyInterned<'db> {
    field: u32,
}

#[salsa::tracked]
struct MyTracked<'db> {
    field: u32,
}

#[salsa::tracked(specify)]
fn tracked_fn<'db>(
    db: &'db impl Needs,
    input: MyInterned<'db>,
) -> salsa::Detached<MyTracked<'static>, _> {
    salsa::with_query(db, |query| {
        query.detach(query.adopt(MyTracked::new(db, input.field(db) * 2)).unwrap())
    })
    .unwrap()
}

fn main() {}
