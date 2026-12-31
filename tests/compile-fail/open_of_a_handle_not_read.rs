use salsa::Detached;

#[salsa::db(jars(Cell))]
#[derive(Clone)]
struct Db {
    storage: salsa::Storage<Self>,
}

impl salsa::Database for Db {}

#[salsa::input]
struct Cell {
    value: u32,
}

/// What opens with no check is a handle in a value that the running query read; a handle that was kept from before is not that, and
/// the door for it is the one that looks.
fn open_a_kept_handle<'db, 'b>(query: &mut salsa::Query<'db, 'b, '_, Db>, kept: Detached<Cell, Db>) {
    let _ = query.open::<Cell>(kept);
}

fn main() {}
