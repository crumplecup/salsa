use salsa::Database;

#[salsa::input]
struct Cell {
    value: u32,
}

#[salsa::tracked(returns(copy))]
fn double(db: &dyn Database, cell: Cell) -> u32 {
    *cell.value(db) * 2
}

#[salsa::tracked]
fn leak(db: &dyn Database, cell: Cell) {
    // What the query read is held for the length of the query, and is not given back with it: the
    // reading is of this query, and what is kept out of it would be used by one that did not read it.
    let kept = salsa::with_query(db, |query| double::in_query(query, query.adopt(cell).unwrap()));
    let _ = kept;
}

fn main() {}
