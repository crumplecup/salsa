trait Needs: salsa::Database + salsa::Has<Cell> + salsa::Has<double> + salsa::Identity<Is = TestDb> {}

#[salsa::db(jars(Cell, double))]
#[derive(Clone)]
struct TestDb {
    storage: salsa::Storage<Self>,
}

impl TestDb {
    fn open() -> (Self, salsa::Outside<Self>) {
        let (storage, outside) = salsa::Storage::open();
        (Self { storage }, outside)
    }
}

impl salsa::Database for TestDb {}

impl Needs for TestDb {}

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

fn main() {
    let (a, mut outside_a) = TestDb::open();
    let (b, mut outside_b) = TestDb::open();
    let cell = outside_a
        .session(&a, |session| {
            { let made = Cell::new_in(session, 1).key(); session.detach(made) }
        })
        .unwrap();
    outside_a
        .session(&a, |session_a| {
            let cell = session_a.attach::<Cell>(cell).unwrap();
            // A key adopted by one session is not accepted by another.
            outside_b.session(&b, |session_b| {
                double::in_session(session_b, cell).unwrap();
            });
        })
        .unwrap();
}
