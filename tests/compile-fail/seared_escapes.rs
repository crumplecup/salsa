trait Needs: salsa::Database + salsa::Has<Cell> + salsa::Has<double> {}

#[salsa::input]
struct Cell {
    value: u32,
}

#[salsa::tracked(returns(copy))]
fn double<'db, 'b>(
    query: &salsa::Query<'db, 'b, impl Needs>,
    cell: salsa::Branded<'db, 'b, Cell>,
) -> Result<u32, salsa::Stopped> {
    Ok(*Cell::value_in(query.slotted(cell), query) * 2)
}

fn leak(db: &impl Needs, cell: Cell) {
    // What the query read is held for the length of the query, and is not given back with it: the
    // reading is of this query, and what is kept out of it would be used by one that did not read it.
    let kept = salsa::with_query(db, |query| double::in_query(query, query.adopt(cell).unwrap()).unwrap());
    let _ = kept;
}

fn main() {}
