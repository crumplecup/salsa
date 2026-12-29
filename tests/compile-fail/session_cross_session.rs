trait Needs: salsa::Database + salsa::Has<Cell> + salsa::Has<double> + salsa::Identity<Is = TestDb> {}

#[salsa::db(jars(Cell, double))]
#[derive(Default, Clone)]
struct TestDb {
    storage: salsa::Storage<Self>,
}

impl salsa::Database for TestDb {}

impl Needs for TestDb {}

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

fn main() {
    let a = TestDb::default();
    let b = TestDb::default();
    let cell = salsa::with_session(&a, |session| {
        session.detach(Cell::new_in(session, 1).key()).to_db(&a)
    })
    .unwrap();
    salsa::with_session(&a, |session_a| {
        let cell = session_a.adopt(cell).unwrap();
        // A key adopted by one session is not accepted by another.
        salsa::with_session(&b, |session_b| {
            double::in_session(session_b, cell).unwrap();
        });
    })
    .unwrap();
}
