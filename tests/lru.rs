//! Test that a `tracked` fn with lru options
//! compiles and executes successfully.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

mod common;
use common::LogDatabase;

use salsa::Database as _;
use test_log::test;

trait Needs:
    salsa::Database
    + LogDatabase
    + salsa::Has<MyInput>
    + salsa::Has<get_hot_potato>
    + salsa::Has<get_hot_potato2>
{
}

common::logger_database!(jars(MyInput, get_hot_potato, get_hot_potato2));

impl Needs for LoggerDatabase {}

#[derive(Debug, PartialEq, Eq)]
struct HotPotato(u32);

thread_local! {
    static N_POTATOES: AtomicUsize = const { AtomicUsize::new(0) }
}

impl HotPotato {
    fn new(id: u32) -> HotPotato {
        N_POTATOES.with(|n| n.fetch_add(1, Ordering::SeqCst));
        HotPotato(id)
    }
}

impl Drop for HotPotato {
    fn drop(&mut self) {
        N_POTATOES.with(|n| n.fetch_sub(1, Ordering::SeqCst));
    }
}

#[salsa::input]
struct MyInput {
    #[returns(copy)]
    field: u32,
}

#[salsa::tracked(returns(clone), lru = 8)]
fn get_hot_potato<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    input: salsa::Branded<'db, 'b, MyInput>,
) -> Result<Arc<HotPotato>, salsa::Stopped> {
    let field = MyInput::field_in(query.slotted(input), query);
    query.db().push_log(format!("get_hot_potato({field:?})"));
    Ok(Arc::new(HotPotato::new(field)))
}

#[salsa::tracked(returns(copy))]
fn get_hot_potato2<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    input: salsa::Branded<'db, 'b, MyInput>,
) -> Result<u32, salsa::Stopped> {
    let field = MyInput::field_in(query.slotted(input), query);
    query.db().push_log(format!("get_hot_potato2({field:?})"));
    Ok(get_hot_potato::in_query(query, input)?.0)
}

fn load_n_potatoes() -> usize {
    N_POTATOES.with(|n| n.load(Ordering::SeqCst))
}

fn new_input(
    outside: &mut salsa::Outside<LoggerDatabase>,
    db: &LoggerDatabase,
    field: u32,
) -> salsa::Detached<MyInput, LoggerDatabase> {
    outside
        .session(db, |session| {
            let made = MyInput::new_in(session, field).key();
            session.detach(made)
        })
        .unwrap()
}

/// The id of the potato that the input has.
fn potato(
    outside: &mut salsa::Outside<LoggerDatabase>,
    db: &LoggerDatabase,
    input: salsa::Detached<MyInput, LoggerDatabase>,
) -> u32 {
    outside
        .session(db, |session| {
            get_hot_potato::in_session(session, session.attach(input).unwrap())
                .unwrap()
                .0
        })
        .unwrap()
}

fn potato2(
    outside: &mut salsa::Outside<LoggerDatabase>,
    db: &LoggerDatabase,
    input: salsa::Detached<MyInput, LoggerDatabase>,
) -> u32 {
    outside
        .session(db, |session| {
            get_hot_potato2::in_session(session, session.attach(input).unwrap()).unwrap()
        })
        .unwrap()
}

#[test]
fn lru_works() {
    let (mut db, mut outside) = LoggerDatabase::open();
    assert_eq!(load_n_potatoes(), 0);
    for i in 0..32u32 {
        let input = new_input(&mut outside, &db, i);
        assert_eq!(potato(&mut outside, &db, input), i);
    }
    assert_eq!(load_n_potatoes(), 32);
    // trigger the GC
    db.synthetic_write(&mut outside, salsa::Durability::HIGH);
    assert_eq!(load_n_potatoes(), 8);
}

#[test]
fn lru_can_be_changed_at_runtime() {
    let (mut db, mut outside) = LoggerDatabase::open();
    assert_eq!(load_n_potatoes(), 0);
    let inputs: Vec<(u32, salsa::Detached<MyInput, LoggerDatabase>)> = (0..32)
        .map(|i| (i, new_input(&mut outside, &db, i)))
        .collect();
    for &(i, input) in inputs.iter() {
        assert_eq!(potato(&mut outside, &db, input), i);
    }
    assert_eq!(load_n_potatoes(), 32);

    // trigger the GC
    db.synthetic_write(&mut outside, salsa::Durability::HIGH);
    assert_eq!(load_n_potatoes(), 8);

    get_hot_potato::set_lru_capacity(&mut outside, &mut db, 16);
    assert_eq!(load_n_potatoes(), 8);

    for &(i, input) in inputs.iter() {
        assert_eq!(potato(&mut outside, &db, input), i);
    }
    assert_eq!(load_n_potatoes(), 32);

    // trigger the GC
    db.synthetic_write(&mut outside, salsa::Durability::HIGH);
    assert_eq!(load_n_potatoes(), 16);

    // Special case: setting capacity to zero disables LRU
    get_hot_potato::set_lru_capacity(&mut outside, &mut db, 0);
    assert_eq!(load_n_potatoes(), 16);

    for &(i, input) in inputs.iter() {
        assert_eq!(potato(&mut outside, &db, input), i);
    }
    assert_eq!(load_n_potatoes(), 32);

    // trigger the GC
    db.synthetic_write(&mut outside, salsa::Durability::HIGH);
    assert_eq!(load_n_potatoes(), 32);

    drop(db);
    assert_eq!(load_n_potatoes(), 0);
}

/// What the LRUs of a storage keep is a value of the storage, which its host changes with the exclusive access to it: a cap holds fewer than the
/// queries are marked with, a lift holds every value, and each is taken back by saying so.
#[test]
fn what_the_lrus_keep_is_chosen_by_the_host_of_the_storage() {
    let (mut db, mut outside) = LoggerDatabase::open();
    let inputs: Vec<_> = (0..32).map(|i| new_input(&mut outside, &db, i)).collect();
    for (i, &input) in inputs.iter().enumerate() {
        assert_eq!(potato(&mut outside, &db, input), i as u32);
    }
    assert_eq!(load_n_potatoes(), 32);

    // A cap below the mark: fewer are kept, at the next eviction.
    salsa::cap_lru_capacities(&mut outside, &mut db, 4);
    db.synthetic_write(&mut outside, salsa::Durability::HIGH);
    assert_eq!(load_n_potatoes(), 4);

    // Lifted, everything that is asked for again is kept whatever the cap says.
    salsa::lift_lru_capacities(&mut outside, &mut db, true);
    for (i, &input) in inputs.iter().enumerate() {
        assert_eq!(potato(&mut outside, &db, input), i as u32);
    }
    db.synthetic_write(&mut outside, salsa::Durability::HIGH);
    assert_eq!(load_n_potatoes(), 32);

    // Not lifted and with no cap, what each is marked with is kept.
    salsa::lift_lru_capacities(&mut outside, &mut db, false);
    salsa::cap_lru_capacities(&mut outside, &mut db, 0);
    db.synthetic_write(&mut outside, salsa::Durability::HIGH);
    assert_eq!(load_n_potatoes(), 8);

    salsa::set_eviction_label(&mut outside, &mut db, "a label");
}

#[test]
fn lru_keeps_dependency_info() {
    let (mut db, mut outside) = LoggerDatabase::open();
    let capacity = 8;

    // Invoke `get_hot_potato2` 33 times. This will (in turn) invoke
    // `get_hot_potato`, which will trigger LRU after 8 executions.
    let inputs: Vec<salsa::Detached<MyInput, LoggerDatabase>> = (0..(capacity + 1))
        .map(|i| new_input(&mut outside, &db, i as u32))
        .collect();

    for (i, input) in inputs.iter().enumerate() {
        assert_eq!(potato2(&mut outside, &db, *input) as usize, i);
    }

    db.synthetic_write(&mut outside, salsa::Durability::HIGH);

    // We want to test that calls to `get_hot_potato2` are still considered
    // clean. Check that no new executions occur as we go here.
    db.assert_logs_len((capacity + 1) * 2);

    // calling `get_hot_potato2(0)` has to check that `get_hot_potato(0)` is still valid;
    // even though we've evicted it (LRU), we find that it is still good
    assert_eq!(potato2(&mut outside, &db, *inputs.first().unwrap()), 0);
    db.assert_logs_len(0);
}

#[test]
fn eviction_defaults_to_lru() {
    trait LocalNeeds: Needs + salsa::Has<read> {}

    #[salsa::tracked(returns(copy), eviction(capacity = 1))]
    fn read<'db, 'b>(
        query: &mut salsa::Query<'db, 'b, '_, impl LocalNeeds>,
        input: salsa::Branded<'db, 'b, MyInput>,
    ) -> Result<u32, salsa::Stopped> {
        let field = MyInput::field_in(query.slotted(input), query);
        query.db().push_log(format!("read({field})"));
        Ok(field)
    }

    // The query is local to the test, so the database that runs it is too.
    common::logger_database!(jars(MyInput, get_hot_potato, get_hot_potato2, read));
    impl Needs for LoggerDatabase {}
    impl LocalNeeds for LoggerDatabase {}

    let (mut db, mut outside) = LoggerDatabase::open();
    let [a, b, c] = outside
        .session(&db, |session| {
            [0, 1, 2].map(|field| {
                let made = MyInput::new_in(session, field).key();
                session.detach(made)
            })
        })
        .unwrap();
    let read_of = |outside: &mut salsa::Outside<_>,
                   db: &LoggerDatabase,
                   input: salsa::Detached<MyInput, LoggerDatabase>| {
        outside
            .session(db, |session| {
                read::in_session(session, session.attach(input).unwrap()).unwrap()
            })
            .unwrap()
    };
    read::set_eviction_capacity(&mut outside, &mut db, 2);

    read_of(&mut outside, &db, a);
    read_of(&mut outside, &db, b);
    read_of(&mut outside, &db, b);
    read_of(&mut outside, &db, a);
    read_of(&mut outside, &db, c);
    db.assert_logs_len(3);

    // Both A and B were revisited. LRU keeps A because it was read last.
    db.trigger_lru_eviction(&mut outside);
    read_of(&mut outside, &db, a);
    db.assert_logs_len(0);
    read_of(&mut outside, &db, b);
    db.assert_logs_len(1);
}
