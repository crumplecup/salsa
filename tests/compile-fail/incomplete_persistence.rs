#[salsa::tracked(persist)]
struct Persistable<'db> {
    field: NotPersistable<'db>,
}

#[salsa::tracked]
struct NotPersistable<'db> {
    field: usize,
}

trait Needs: salsa::Database + salsa::Has<NotPersistable<'static>> {}

#[salsa::tracked(persist)]
fn query(_db: &impl Needs, _input: NotPersistable<'_>) {}

fn main() {}
