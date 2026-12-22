use salsa::Database as Db;

trait Needs: salsa::Database + Db + salsa::Has<MyInput> + salsa::Has<MyInterned<'static>> + salsa::Has<MyTracked<'static>> + salsa::Has<tracked_fn> {}

#[derive(Clone, Debug, Hash, PartialEq, Eq)]
struct StaticField;

#[derive(Clone, Debug, PartialEq, Eq)]
struct StaticQueryResult;

#[derive(salsa::SalsaValue)]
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
fn tracked_fn(db: &impl Needs, input: MyInput, _field: StaticField) -> StaticQueryResult {
    _ = input.field(db);
    StaticQueryResult
}

fn main() {
    let _ = ContainsStaticField { field: StaticField }.field;
}
