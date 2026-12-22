
//! A movement has one identity for all its players: a key the conductor admitted is accepted by every
//! player, on any thread, and a player that was cancelled is a cancelled movement.

use std::thread;

use salsa::{Cancelled, Database};

trait Needs: salsa::Database + salsa::Has<Cell> + salsa::Has<Node<'static>> + salsa::Has<double> + salsa::Has<node_of> + salsa::Has<weight_of> {}

#[salsa::db(jars(Cell, Node<'static>, double, node_of, weight_of))]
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
fn double(db: &impl Needs, cell: Cell) -> u32 {
    cell.value(db) * 2
}

#[salsa::tracked]
struct Node<'db> {
    weight: u32,
}

#[salsa::tracked(returns(copy))]
fn node_of<'db>(db: &'db impl Needs, cell: Cell) -> Node<'db> {
    Node::new(db, cell.value(db) + 100)
}

#[salsa::tracked(returns(copy))]
fn weight_of<'db>(db: &'db impl Needs, node: Node<'db>) -> u32 {
    node.weight(db) * 2
}

#[test]
fn a_key_the_conductor_admitted_is_accepted_by_players_on_other_threads() {
    let db = TestDb::default();
    let cells: Vec<Cell> = (1..=4).map(|n| Cell::new(&db, n)).collect();

    let got = salsa::with_movement(&db as &impl Needs, |movement| {
        let keys: Vec<_> = cells
            .iter()
            .map(|&cell| movement.adopt(cell).unwrap())
            .collect();
        thread::scope(|scope| {
            let players: Vec<_> = keys
                .iter()
                .map(|&key| {
                    // Each player has a handle of its own, as a clone of the database.
                    let handle = db.clone();
                    scope.spawn(move || {
                        movement
                            .player(&handle as &impl Needs, |session| {
                                double::in_session(session, key)
                            })
                            .unwrap()
                    })
                })
                .collect();
            players
                .into_iter()
                .map(|player| player.join().unwrap())
                .collect::<Vec<_>>()
        })
    });
    assert_eq!(got.unwrap(), vec![2, 4, 6, 8]);
}

#[test]
fn a_key_goes_from_one_player_of_the_movement_to_the_next() {
    let db = TestDb::default();
    let cell = Cell::new(&db, 21);
    let got = salsa::with_movement(&db as &impl Needs, |movement| {
        // What a player gives back may be a key of the movement, and another player takes it.
        let key = movement
            .player(&db as &impl Needs, |session| session.adopt(cell).unwrap())
            .unwrap();
        movement
            .player(&db as &impl Needs, |session| {
                double::in_session(session, key)
            })
            .unwrap()
    });
    assert_eq!(got.unwrap(), 42);
}

#[test]
fn a_tracked_struct_the_conductor_admitted_is_read_by_players() {
    let db = TestDb::default();
    let cell = Cell::new(&db, 5);
    let node = node_of(&db, cell);
    let got = salsa::with_movement(&db as &impl Needs, |movement| {
        let key = movement.adopt_slot(node).unwrap().key();
        let handle = db.clone();
        thread::scope(|scope| {
            scope
                .spawn(move || {
                    movement
                        .player(&handle as &impl Needs, |session| {
                            let slot = session.slotted(key);
                            (
                                *Node::weight_in(slot, session),
                                weight_of::in_session(session, key),
                            )
                        })
                        .unwrap()
                })
                .join()
                .unwrap()
        })
    });
    assert_eq!(got.unwrap(), (105, 210));
}

#[test]
#[should_panic(expected = "not of the storage of its movement")]
fn a_player_of_another_storage_is_not_let_in() {
    let db = TestDb::default();
    let other = TestDb::default();
    let _ = salsa::with_movement(&db as &impl Needs, |movement| {
        let _ = movement.player(&other as &impl Needs, |_session| ());
    });
}

#[test]
fn a_player_that_was_cancelled_cancels_the_movement_whatever_the_conductor_does() {
    let db = TestDb::default();
    let cell = Cell::new(&db, 4);
    let got = salsa::with_movement(&db as &impl Needs, |movement| {
        let key = movement.adopt(cell).unwrap();
        let handle = db.clone();
        // Only this handle is asked to cancel; it runs on another thread, which the conductor's own
        // thread does not see.
        handle.cancellation_token().cancel();
        let player = thread::scope(|scope| {
            scope
                .spawn(move || {
                    movement.player(&handle as &impl Needs, |session| {
                        double::in_session(session, key)
                    })
                })
                .join()
                .unwrap()
        });
        // The conductor looks at nothing of it.
        let _ = player;
        "the conductor finished as if nothing happened"
    });
    assert!(matches!(got, Err(Cancelled::Local)), "{got:?}");
}

#[test]
fn a_movement_none_of_whose_players_was_cancelled_is_ok() {
    let db = TestDb::default();
    let cell = Cell::new(&db, 4);
    let got = salsa::with_movement(&db as &impl Needs, |movement| {
        let key = movement.adopt(cell).unwrap();
        let handle = db.clone();
        thread::scope(|scope| {
            scope
                .spawn(move || {
                    movement
                        .player(&handle as &impl Needs, |session| {
                            double::in_session(session, key)
                        })
                        .unwrap()
                })
                .join()
                .unwrap()
        })
    });
    assert_eq!(got.unwrap(), 8);
}
