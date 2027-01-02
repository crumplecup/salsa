#![cfg(feature = "persistence")]

//! A memo layer puts back, in the slot of each key, the memo that a flip replaced, whether or not the key has been read since.
//!
//! A key that is interned and not read in a revision may have its slot reused by the next, and a query that asks for the key interns it again. Putting a memo in the slot
//! of such a key is not asking for the key: salsa asserts that a slot is interned in the latest revision when a memo is put in it by a query, and the swap of a layer is not a
//! query. Amenable had thousands of such keys after the revisions of its flips, and its first run to the end of the flips stopped on the assertion.

#[path = "common/process.rs"]
mod process;

use salsa::{Database, Setter, Storage};

trait Needs:
    salsa::Database
    + salsa::Identity<Is = Db>
    + salsa::Has<Setting>
    + salsa::Has<PersistedMarker>
    + salsa::Has<Key<'static>>
    + salsa::Has<Cell<'static>>
    + salsa::Has<payload>
    + salsa::Has<outer>
    + salsa::Has<made>
    + salsa::Has<tens>
{
}

impl Needs for Db {}

/// What a query gives, asked from outside any query.
macro_rules! ask {
    ($outside:expr, $db:expr, $query:ident) => {{
        let db: &Db = &*$db;
        $outside
            .session(db, |session| $query::in_session(session).unwrap())
            .unwrap()
    }};
}

/// A new input, as the database holds it.
macro_rules! make {
    ($outside:expr, $db:expr, $input:ident $(, $arg:expr)*) => {{
        let db: &Db = &*$db;
        $outside.session(db, |session| {
            { let made = $input::new_in(session $(, $arg)*).key(); session.detach(made) }
        })
        .unwrap()
    }};
}

/// As `make`, for a singleton, which there is one of.
macro_rules! make_single {
    ($outside:expr, $db:expr, $input:ident $(, $arg:expr)*) => {{
        let db: &Db = &*$db;
        $outside.session(db, |session| {
            { let made = $input::new_in(session $(, $arg)*).unwrap().key(); session.detach(made) }
        })
        .unwrap()
    }};
}

#[salsa::input(singleton)]
struct Setting {
    #[returns(copy)]
    value: usize,
}

#[salsa::input(persist)]
struct PersistedMarker {
    #[returns(copy)]
    value: u32,
}

/// An interned value that is not kept for good: it expires when a revision passes it by, and a reader has to keep it alive.
#[salsa::interned]
struct Key<'db> {
    n: usize,
}

#[salsa::tracked(returns(copy))]
fn payload<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    key: salsa::Branded<'db, 'b, Key<'db>>,
) -> Result<usize, salsa::Stopped> {
    Ok(setting_value(query) + Key::n_in(query.slotted(key), query))
}

/// The setting, read by a query.
fn setting_value(query: &mut salsa::Query<'_, '_, '_, impl Needs>) -> usize {
    Setting::value_in(Setting::get_in(query).unwrap(), query)
}

#[salsa::db(jars(Setting, PersistedMarker, Key<'static>, Cell<'static>, payload, outer, made, tens))]
#[derive(Clone)]
struct Db {
    storage: Storage<Self>,
}

impl Db {
    fn open() -> (Self, salsa::Outside<Self>) {
        let (storage, outside) = salsa::Storage::open();
        (Self { storage }, outside)
    }
}

impl salsa::Database for Db {}

/// A query that interns a key and asks for the payload of it: the key has the durability of what the query read, which is the lowest, and a key of that durability is the one a
/// later revision may reuse.
#[salsa::tracked(returns(copy))]
fn outer<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
) -> Result<usize, salsa::Stopped> {
    // What was read before the key is interned is what its durability is: the lowest, as a key made after reading any input is.
    let _read = setting_value(query);
    let key = Key::new_in(query, 5);
    Ok(*payload::in_query(query, key.key())?)
}

/// What the query says after a layer that was kept across revisions in which nothing asked for the key was put back: what it said before the flip, and what it said in it.
fn after_a_layer_kept_across_revisions_nothing_read_the_key_in() -> (usize, usize, usize) {
    let (mut db, mut outside) = Db::open();
    let setting = make_single!(outside, &db, Setting, 1);
    let before = ask!(outside, &db, outer);
    salsa::Database::record_memo_layer(&mut db, &mut outside);
    // The flip: the payload of the key is made again with another setting, so the memo it had is kept.
    Setting::set_value(&mut outside, setting, &mut db)
        .unwrap()
        .to(2);
    let flipped = ask!(outside, &db, outer);
    // The flip is written back, and revisions pass in which nothing asks for the key.
    Setting::set_value(&mut outside, setting, &mut db)
        .unwrap()
        .to(1);
    Setting::set_value(&mut outside, setting, &mut db)
        .unwrap()
        .to(1);
    Setting::set_value(&mut outside, setting, &mut db)
        .unwrap()
        .to(1);
    let layer = salsa::Database::end_memo_layer(&mut db, &mut outside);
    assert!(
        !layer.is_empty(),
        "not vacuous: the layer holds what the flip replaced"
    );
    let after = ask!(outside, &db, outer);
    (before, flipped, after)
}

#[test]
fn a_layer_puts_back_the_memo_of_a_key_that_nothing_has_read_since() {
    let (before, flipped, after) = after_a_layer_kept_across_revisions_nothing_read_the_key_in();
    assert_eq!(
        flipped,
        before + 1,
        "not vacuous: the flipped state's answer is not the ordinary one"
    );
    assert_eq!(after, before, "the query says what it said before the flip");
}

/// A struct a query makes, with a field that says what the setting says in tens.
#[salsa::tracked]
struct Cell<'db> {
    key: usize,
    #[tracked]
    tens: usize,
}

#[salsa::tracked(returns(copy))]
fn made<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
) -> Result<salsa::Detached<Cell<'static>, Db>, salsa::Stopped> {
    let tens = setting_value(query) / 10;
    let made = Cell::new_in(query, 0, tens).slotted().key();
    Ok(query.detach(made))
}

#[salsa::tracked(returns(copy))]
fn tens<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
) -> Result<usize, salsa::Stopped> {
    let made = *made::in_query(query)?;
    Ok(*Cell::tens_in(
        {
            let made = query.attach::<Cell<'static>>(made).unwrap();
            query.slotted(made)
        },
        query,
    ))
}

/// How many struct makers a flip that sets the setting to `flipped` leaves to be run again, for a layer that is ended after the flip is written back.
fn makers_made_out_of_date_by_a_flip_to(flipped: usize) -> String {
    let (mut db, mut outside) = Db::open();
    let setting = make_single!(outside, &db, Setting, 1);
    assert_eq!(
        ask!(outside, &db, tens),
        0,
        "not vacuous: the struct is made before the flip"
    );
    salsa::Database::record_memo_layer(&mut db, &mut outside);
    Setting::set_value(&mut outside, setting, &mut db)
        .unwrap()
        .to(flipped);
    assert_eq!(
        ask!(outside, &db, tens),
        flipped / 10,
        "not vacuous: the flip runs the maker"
    );
    Setting::set_value(&mut outside, setting, &mut db)
        .unwrap()
        .to(1);
    format!(
        "{:?}",
        salsa::Database::end_memo_layer(&mut db, &mut outside)
    )
}

#[test]
fn a_maker_whose_struct_the_flip_left_as_it_was_is_not_run_again_by_the_swap() {
    let said = makers_made_out_of_date_by_a_flip_to(2);
    assert!(
        said.contains("made_out_of_date: 0"),
        "the flip ran the maker and the struct has the fields it had: {said}"
    );
}

#[test]
fn a_maker_whose_struct_the_flip_changed_a_field_of_is_run_again_by_the_swap() {
    let said = makers_made_out_of_date_by_a_flip_to(20);
    assert!(
        said.contains("made_out_of_date: 1"),
        "the struct has the flip's field: {said}"
    );
}

/// What the marker holds.
fn marker_value(
    outside: &mut salsa::Outside<Db>,
    db: &Db,
    marker: salsa::Detached<PersistedMarker, Db>,
) -> u32 {
    outside
        .session(db, |session| {
            PersistedMarker::value_in(
                {
                    let made = session.attach(marker).unwrap();
                    session.slotted(made)
                },
                session,
            )
        })
        .unwrap()
}

fn recorded_fields(
    outside: &mut salsa::Outside<Db>,
    db: &mut Db,
) -> (salsa::Detached<Setting, Db>, salsa::MemoLayer<Db>) {
    let setting = make_single!(outside, db, Setting, 1);
    salsa::PersistenceExt::keep_fields_over_layers::<Cell<'static>, (usize, usize)>(db, outside);
    assert_eq!(ask!(outside, db, tens), 0);
    assert_eq!(ask!(outside, db, outer), 6);
    db.record_memo_layer(outside);
    Setting::set_value(outside, setting, db).unwrap().to(20);
    assert_eq!(ask!(outside, db, tens), 2);
    assert_eq!(ask!(outside, db, outer), 25);
    Setting::set_value(outside, setting, db).unwrap().to(1);
    let layer = db.end_memo_layer(outside);
    assert_eq!(ask!(outside, db, tens), 0);
    assert_eq!(ask!(outside, db, outer), 6);
    (setting, layer)
}

#[test]
fn shared_handles_keep_the_same_owner_of_a_layer() {
    let (mut owner, mut outside) = Db::open();
    let empty = owner
        .try_swap_memo_layer(&mut outside, salsa::MemoLayer::<Db>::default())
        .unwrap();
    assert!(empty.is_empty());
    let mut clone = owner.clone();
    drop(owner);
    let empty = clone.try_swap_memo_layer(&mut outside, empty).unwrap();
    assert!(empty.is_empty());
}

#[test]
fn restored_storage_rejects_layers_from_its_previous_allocations() {
    process::each(
        "restored_storage_rejects_layers_from_its_previous_allocations",
        &[true, false],
        |&atomic| {
            let (mut owner, mut outside) = Db::open();
            let layer = if atomic {
                recorded_fields(&mut outside, &mut owner).1
            } else {
                owner
                    .try_swap_memo_layer(&mut outside, salsa::MemoLayer::<Db>::default())
                    .unwrap()
            };
            // The legacy decoder requires persisted slots to be empty. Its empty snapshot
            // still invalidates layers because it offers no atomic rollback guarantee.
            let marker = atomic.then(|| make!(outside, &owner, PersistedMarker, 41));
            let bytes = rmp_serde::to_vec(&salsa::PersistenceExt::as_serialize(
                &mut owner,
                &mut outside,
            ))
            .unwrap();
            let mut deserializer = rmp_serde::Deserializer::new(&bytes[..]);
            if atomic {
                salsa::PersistenceExt::try_deserialize(&mut owner, &mut outside, &mut deserializer)
                    .unwrap();
            } else {
                salsa::PersistenceExt::deserialize(&mut owner, &mut outside, &mut deserializer)
                    .unwrap();
            }
            if let Some(marker) = marker {
                assert_eq!(marker_value(&mut outside, &owner, marker), 41);
            }
            assert!(owner.try_swap_memo_layer(&mut outside, layer).is_err());
            if let Some(marker) = marker {
                assert_eq!(marker_value(&mut outside, &owner, marker), 41);
            }
        },
    );
}

#[test]
fn failed_atomic_restore_preserves_layer_ownership() {
    let (mut owner, mut outside) = Db::open();
    let (setting, layer) = recorded_fields(&mut outside, &mut owner);
    assert!(
        salsa::PersistenceExt::try_deserialize(
            &mut owner,
            &mut outside,
            &mut rmp_serde::Deserializer::new(&[0xc1][..]),
        )
        .is_err()
    );
    Setting::set_value(&mut outside, setting, &mut owner)
        .unwrap()
        .to(20);
    owner.try_swap_memo_layer(&mut outside, layer).unwrap();
    assert_eq!(ask!(outside, &owner, tens), 2);
    assert_eq!(ask!(outside, &owner, outer), 25);
}

/// A layer owns what its memos hold: swapping it in and out gives back each slot of the pools that a memo held and deals one to each memo
/// that is put back, and the results are what they were.
#[test]
fn swapping_a_layer_in_and_out_keeps_the_results() {
    let (mut db, mut outside) = Db::open();
    let setting = make_single!(outside, &db, Setting, 1);
    let before_flip = ask!(outside, &db, outer);
    db.record_memo_layer(&mut outside);
    Setting::set_value(&mut outside, setting, &mut db)
        .unwrap()
        .to(2);
    ask!(outside, &db, outer);
    Setting::set_value(&mut outside, setting, &mut db)
        .unwrap()
        .to(1);
    let mut layer = db.end_memo_layer(&mut outside);
    assert!(
        !layer.is_empty(),
        "not vacuous: the layer holds what the flip replaced"
    );
    for _ in 0..4 {
        layer = db.try_swap_memo_layer(&mut outside, layer).unwrap();
        assert!(!layer.is_empty(), "not vacuous: what was put in came out");
    }
    assert_eq!(ask!(outside, &db, outer), before_flip);
}
