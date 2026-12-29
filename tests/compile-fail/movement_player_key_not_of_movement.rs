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
    let db = TestDb::default();
    let cell = salsa::with_session(&db, |session| {
        session.detach(Cell::new_in(session, 1).key()).to_db(&db)
    })
    .unwrap();
    // A key admitted by a plain session is of that session, and a player of a movement does not take it.
    salsa::with_session(&db, |session| {
        let key = session.adopt(cell).unwrap();
        salsa::with_movement(&db, |movement| {
            movement
                .player(&db, |player| {
                    double::in_session(player, key).unwrap();
                })
                .unwrap();
        })
        .unwrap();
    })
    .unwrap();
}
