use salsa::{Database, Query, Seared};

trait Needs: salsa::Database + salsa::Has<Cell> + salsa::Has<double> + salsa::Has<mixed> {}

#[salsa::db(jars(Cell, double, mixed))]
#[derive(Default)]
struct TestDb {
    storage: salsa::Storage<Self>,
}

impl Database for TestDb {}

impl Needs for TestDb {}

#[salsa::input]
struct Cell {
    value: u32,
}

#[salsa::tracked(returns(copy))]
fn double(db: &impl Needs, cell: Cell) -> u32 {
    *cell.value(db) * 2
}

/// A function that asks for what the query it is in read.
fn uses<'s, 'b, Db: Database>(_query: &Query<'s, 'b, Db>, value: Seared<'s, 'b, u32>) -> u32 {
    *value
}

#[salsa::tracked]
fn mixed(db: &impl Needs, cell: Cell) {
    salsa::with_query(db, |first| {
        let read = double::in_query(first, first.adopt(cell).unwrap());
        salsa::with_query(db, |second| {
            // It was read by the first query, which is not this one.
            uses(second, read);
        });
    });
}

fn main() {}
