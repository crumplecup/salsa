trait Needs: salsa::Database + salsa::Has<Cell> + salsa::Has<double> {}

#[salsa::input]
struct Cell {
    value: u32,
}

#[salsa::tracked(returns(copy))]
fn double<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    cell: salsa::Branded<'db, 'b, Cell>,
) -> Result<u32, salsa::Stopped> {
    Ok(*Cell::value_in(query.slotted(cell), query) * 2)
}

fn leak<'db, 'b>(query: &mut salsa::Query<'db, 'b, '_, impl Needs>, cell: Cell) {
    // What the query read is held for the length of the query, and is not kept past it: the
    // reading is of this query, and what is kept out of it would be used by one that did not read it.
    let read = { let arg = query.adopt(cell).unwrap(); double::in_query(query, arg) }.unwrap();
    let kept: Box<dyn std::any::Any> = Box::new(read);
    let _ = kept;
}

fn main() {}
