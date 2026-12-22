// A bare reference tied to the database lifetime cannot be traced. The derive allows it only for a
// `'static` lifetime, so a query cannot return the type for the database's own.
#[derive(PartialEq, Eq, salsa::Retained)]
struct Bad<'db> {
    field: &'db u32,
}

#[salsa::tracked]
fn returns_bad<'db>(_db: &'db impl salsa::Database) -> Bad<'db> {
    Bad { field: &0 }
}

fn main() {}
