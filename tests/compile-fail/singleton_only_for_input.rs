//! Compile Singleton struct test:
//!
//! Singleton flags are only allowed for input structs. If applied on any other Salsa struct compilation must fail

trait Needs: salsa::Database + salsa::Has<MyInput> + salsa::Has<MyTracked<'static>> + salsa::Has<MyInterned<'static>> {}


#[salsa::input(singleton)]
struct MyInput {
    #[returns(copy)]
    field: u32,
}

#[salsa::tracked(singleton)]
struct MyTracked<'db> {
    field: &'db str,
}

#[salsa::interned(singleton)]
struct MyInterned<'db> {
    field: &'db str,
}

#[salsa::tracked(singleton)]
fn tracked_fn<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    input: salsa::Branded<'db, 'b, MyInput>,
) -> Result<u32, salsa::Stopped> {
    Ok(MyInput::field_in(query.slotted(input), query))
}

#[salsa::accumulator(singleton)]
struct Integers(u32);

fn main() {}
