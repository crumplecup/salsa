use salsa::{Database, Query, Seared};

#[salsa::input]
struct Cell {
    value: u32,
}

#[salsa::tracked(returns(copy))]
fn double(db: &dyn Database, cell: Cell) -> u32 {
    *cell.value(db) * 2
}

/// A function that asks for what the query it is in read.
fn uses<'s, 'b>(_query: &Query<'s, 'b, dyn Database>, value: Seared<'s, 'b, u32>) -> u32 {
    *value
}

#[salsa::tracked]
fn mixed(db: &dyn Database, cell: Cell) {
    salsa::with_query(db, |first| {
        let read = double::in_query(first, first.adopt(cell).unwrap());
        salsa::with_query(db, |second| {
            // It was read by the first query, which is not this one.
            uses(second, read);
        });
    });
}

fn main() {}
