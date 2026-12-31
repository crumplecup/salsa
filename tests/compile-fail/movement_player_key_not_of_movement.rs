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
    let (db, mut outside) = TestDb::open();
    let mut player_outside = outside.another();
    let cell = outside
        .session(&db, |session| {
            { let made = Cell::new_in(session, 1).key(); session.detach(made) }
        })
        .unwrap();
    // A key admitted by a plain session is of that session, and a player of a movement does not take it.
    outside
        .session(&db, |session| {
            let key = session.attach::<Cell>(cell).unwrap();
            salsa::with_movement(&db, |movement| {
                movement
                    .player(&mut player_outside, &db, |player| {
                        double::in_session(player, key).unwrap();
                    })
                    .unwrap();
            })
            .unwrap();
        })
        .unwrap();
}
