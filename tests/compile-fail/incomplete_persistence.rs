#[salsa::tracked(persist)]
struct Persistable<'db> {
    field: salsa::Detached<NotPersistable<'static>, ()>,
}

#[salsa::tracked]
struct NotPersistable<'db> {
    field: usize,
}

trait Needs: salsa::Database + salsa::Has<NotPersistable<'static>> {}

#[salsa::tracked(persist)]
fn query(_db: &impl Needs, _input: NotPersistable<'_>) -> Result<(), salsa::Stopped> {
Ok(())}

fn main() {}
