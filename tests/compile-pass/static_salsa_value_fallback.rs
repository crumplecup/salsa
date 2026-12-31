use salsa::Database as Db;

trait Needs: salsa::Database + Db + salsa::Has<MyInput> + salsa::Has<MyInterned<'static>> + salsa::Has<MyTracked<'static>> + salsa::Has<tracked_fn> {}

#[derive(Clone, Debug, Hash, PartialEq, Eq)]
struct StaticField;

#[derive(Clone, Debug, PartialEq, Eq)]
struct StaticQueryResult;

struct ContainsStaticField {
    field: StaticField,
}

#[salsa::input]
struct MyInput {
    field: StaticField,
}

#[salsa::interned]
struct MyInterned<'db> {
    field: StaticField,
}

#[salsa::tracked]
struct MyTracked<'db> {
    field: StaticField,
}

#[salsa::tracked]
fn tracked_fn<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    input: salsa::Branded<'db, 'b, MyInput>,
    _field: StaticField,
) -> Result<StaticQueryResult, salsa::Stopped> {
    _ = MyInput::field_in(query.slotted(input), query);
    Ok(StaticQueryResult)
}

fn main() {
    let _ = ContainsStaticField { field: StaticField }.field;
}
