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
    salsa::with_movement(&a, |movement_a| {
        let cell = movement_a.attach::<Cell>(cell).unwrap();
        // A key that one movement admitted is not accepted by the players of another.
        salsa::with_movement(&b, |movement_b| {
            movement_b
                .player(&mut outside_b, &b, |session| {
                    double::in_session(session, cell).unwrap();
                })
                .unwrap();
        })
        .unwrap();
    })
    .unwrap();
}
