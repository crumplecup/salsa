//! The type that a layer puts back is the type of the fields of the struct: another is refused when the code is built.

use salsa::PersistenceExt;

#[salsa::input]
struct Seed {
    value: usize,
}

#[salsa::tracked]
struct Made<'db> {
    #[tracked]
    value: usize,
}

#[salsa::db(jars(Seed, Made<'static>))]
#[derive(Default, Clone)]
struct Db {
    storage: salsa::Storage<Self>,
}

impl salsa::Database for Db {}

fn main() {
    let mut db = Db::default();
    // The fields of `Made` are `(usize,)`, not `(String,)`.
    db.keep_fields_over_layers::<Made<'static>, (String,)>();
}
