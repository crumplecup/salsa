use salsa::{Database, Query, Seared};

trait Needs: salsa::Database + salsa::Has<Cell> + salsa::Has<double> {}

#[salsa::db(jars(Cell, double))]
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
fn double<'db, 'b>(
    query: &mut Query<'db, 'b, '_, impl Needs>,
    cell: salsa::Branded<'db, 'b, Cell>,
) -> Result<u32, salsa::Stopped> {
    Ok(*Cell::value_in(query.slotted(cell), query) * 2)
}

/// A function that asks for what the query it is in read.
fn uses<'s, 'b, 'q, Db: Database, R>(
    _query: &mut Query<'s, 'b, 'q, Db>,
    value: Seared<'q, 'b, u32, R>,
) -> u32 {
    *value
}

fn mixed<'s, 'q, 'b1, 'b2, Db: Needs>(first: &mut Query<'s, 'b1, 'q, Db>, second: &mut Query<'s, 'b2, 'q, Db>, cell: Cell) {
    let read = double::in_query(first, first.adopt(cell).unwrap()).unwrap();
    // It was read by the first query, which is not this one.
    uses(second, read);
}

fn main() {}
