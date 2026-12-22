use std::marker::PhantomData;

use salsa::Database as Db;

mod diagnostic {}

#[salsa::input]
struct MyInput {}

#[derive(Clone, Debug, PartialEq, Eq)]
struct NotSalsaValue<'db>(PhantomData<fn() -> &'db ()>);

trait Needs: Db + salsa::Has<MyInput> {}

#[salsa::tracked]
fn tracked_fn<'db>(_db: &'db impl Needs, _input: MyInput) -> NotSalsaValue<'db> {
    NotSalsaValue(PhantomData)
}

fn main() {}
