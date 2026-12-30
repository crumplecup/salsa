use salsa::Detached;

#[salsa::db(jars(Cell))]
#[derive(Clone)]
struct DbA {
    storage: salsa::Storage<Self>,
}

impl salsa::Database for DbA {}

#[salsa::db(jars(Cell))]
#[derive(Clone)]
struct DbB {
    storage: salsa::Storage<Self>,
}

impl salsa::Database for DbB {}

#[salsa::input]
struct Cell {
    value: u32,
}

/// What a handle of one database names is a fact of its type: the other database does not take it.
fn attach_in_the_other(outside: &mut salsa::Outside<DbB>, kept: Detached<Cell, DbA>, b: &DbB) {
    let _ = outside.session(b, |session| session.attach::<Cell>(kept));
}

fn main() {}
