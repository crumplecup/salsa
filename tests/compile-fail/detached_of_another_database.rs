use salsa::Detached;

#[salsa::db(jars(Cell))]
#[derive(Default, Clone)]
struct DbA {
    storage: salsa::Storage<Self>,
}

impl salsa::Database for DbA {}

#[salsa::db(jars(Cell))]
#[derive(Default, Clone)]
struct DbB {
    storage: salsa::Storage<Self>,
}

impl salsa::Database for DbB {}

#[salsa::input]
struct Cell {
    value: u32,
}

/// What a handle of one database names is a fact of its type: the other database does not take it.
fn attach_in_the_other(kept: Detached<Cell, DbA>, b: &DbB) {
    let _ = salsa::with_session(b, |session| session.attach::<Cell>(kept));
}

fn main() {}
