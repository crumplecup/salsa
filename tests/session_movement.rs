//! A movement has one identity for all its players: a key the conductor admitted is accepted by every
//! player, on any thread, and a player that was cancelled is a cancelled movement.

use std::thread;

use salsa::{Cancelled, Database};

trait Needs:
    salsa::Database
    + salsa::Identity<Is = TestDb>
    + salsa::Has<Cell>
    + salsa::Has<Node<'static>>
    + salsa::Has<double>
    + salsa::Has<node_of>
    + salsa::Has<weight_of>
{
}

#[salsa::db(jars(Cell, Node<'static>, double, node_of, weight_of))]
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

/// A new cell, as the database holds it.
fn cell(
    outside: &mut salsa::Outside<TestDb>,
    db: &TestDb,
    value: u32,
) -> salsa::Detached<Cell, TestDb> {
    outside
        .session(db, |session| {
            let made = Cell::new_in(session, value).key();
            session.detach(made)
        })
        .unwrap()
}

#[salsa::tracked(returns(copy))]
fn double<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    cell: salsa::Branded<'db, 'b, Cell>,
) -> Result<u32, salsa::Stopped> {
    Ok(Cell::value_in(query.slotted(cell), query) * 2)
}

#[salsa::tracked]
struct Node<'db> {
    weight: u32,
}

#[salsa::tracked(returns(copy))]
fn node_of<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    cell: salsa::Branded<'db, 'b, Cell>,
) -> Result<salsa::Detached<Node<'static>, TestDb>, salsa::Stopped> {
    let value = Cell::value_in(query.slotted(cell), query);
    Ok({
        let made = Node::new_in(query, value + 100).key();
        query.detach(made)
    })
}

#[salsa::tracked(returns(copy))]
fn weight_of<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    node: salsa::Branded<'db, 'b, Node<'db>>,
) -> Result<u32, salsa::Stopped> {
    Ok(*Node::weight_in(query.slotted(node), query) * 2)
}

#[test]
fn a_key_the_conductor_admitted_is_accepted_by_players_on_other_threads() {
    let (db, mut outside) = TestDb::open();
    let cells: Vec<salsa::Detached<Cell, TestDb>> =
        (1..=4).map(|n| cell(&mut outside, &db, n)).collect();

    let got = salsa::with_movement(&db, |movement| {
        let keys: Vec<_> = cells
            .iter()
            .map(|&cell| movement.attach(cell).unwrap())
            .collect();
        thread::scope(|scope| {
            let players: Vec<_> = keys
                .iter()
                .map(|&key| {
                    // Each player has a handle of its own, as a clone of the database.
                    let handle = db.clone();
                    let mut player_outside = outside.another();
                    scope.spawn(move || {
                        movement
                            .player(&mut player_outside, &handle, |session| {
                                double::in_session(session, key).unwrap()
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
    let (db, mut outside) = TestDb::open();
    let cell = cell(&mut outside, &db, 21);
    let mut first = outside.another();
    let mut second = outside.another();
    let got = salsa::with_movement(&db, |movement| {
        // What a player gives back may be a key of the movement, and another player takes it: each is of a thread of its own.
        let key = movement
            .player(&mut first, &db, |session| session.attach(cell).unwrap())
            .unwrap();
        movement
            .player(&mut second, &db, |session| {
                double::in_session(session, key).unwrap()
            })
            .unwrap()
    });
    assert_eq!(got.unwrap(), 42);
}

#[test]
fn a_tracked_struct_the_conductor_admitted_is_read_by_players() {
    let (db, mut outside) = TestDb::open();
    let cell = cell(&mut outside, &db, 5);
    let node = outside
        .session(&db, |session| {
            node_of::in_session(session, session.attach(cell).unwrap()).unwrap()
        })
        .unwrap();
    let got = salsa::with_movement(&db, |movement| {
        let key = movement.attach_slot(node).unwrap().key();
        let handle = db.clone();
        let mut player_outside = outside.another();
        thread::scope(|scope| {
            scope
                .spawn(move || {
                    movement
                        .player(&mut player_outside, &handle, |session| {
                            let slot = session.slotted(key);
                            (
                                *Node::weight_in(slot, session),
                                weight_of::in_session(session, key).unwrap(),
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
fn a_player_that_was_cancelled_cancels_the_movement_whatever_the_conductor_does() {
    let (db, mut outside) = TestDb::open();
    let cell = cell(&mut outside, &db, 4);
    let got = salsa::with_movement(&db, |movement| {
        let key = movement.attach(cell).unwrap();
        let handle = db.clone();
        let mut player_outside = outside.another();
        // Only this handle is asked to cancel; it runs on another thread, which the conductor's own
        // thread does not see.
        handle.cancellation_token().cancel();
        let player = thread::scope(|scope| {
            scope
                .spawn(move || {
                    movement.player(&mut player_outside, &handle, |session| {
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
    let (db, mut outside) = TestDb::open();
    let cell = cell(&mut outside, &db, 4);
    let got = salsa::with_movement(&db, |movement| {
        let key = movement.attach(cell).unwrap();
        let handle = db.clone();
        let mut player_outside = outside.another();
        thread::scope(|scope| {
            scope
                .spawn(move || {
                    movement
                        .player(&mut player_outside, &handle, |session| {
                            double::in_session(session, key).unwrap()
                        })
                        .unwrap()
                })
                .join()
                .unwrap()
        })
    });
    assert_eq!(got.unwrap(), 8);
}
