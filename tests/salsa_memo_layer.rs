#![cfg(feature = "persistence")]

//! A memo layer puts back, in the slot of each key, the memo that a flip replaced, whether or not the key has been read since.
//!
//! A key that is interned and not read in a revision may have its slot reused by the next, and a query that asks for the key interns it again. Putting a memo in the slot
//! of such a key is not asking for the key: salsa asserts that a slot is interned in the latest revision when a memo is put in it by a query, and the swap of a layer is not a
//! query. Amenable had thousands of such keys after the revisions of its flips, and its first run to the end of the flips stopped on the assertion.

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
    ($db:expr, $query:ident) => {{
        let db: &Db = &*$db;
        salsa::with_session(db, |session| $query::in_session(session)).unwrap()
    }};
}

/// A new input, as the database holds it.
macro_rules! make {
    ($db:expr, $input:ident $(, $arg:expr)*) => {{
        let db: &Db = &*$db;
        salsa::with_session(db, |session| {
            session.detach($input::new_in(session $(, $arg)*).key()).to_db(db).unwrap()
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
    query: &salsa::Query<'db, 'b, impl Needs>,
    key: salsa::Branded<'db, 'b, Key<'db>>,
) -> usize {
    setting_value(query) + Key::n_in(query.slotted(key), query)
}

/// The setting, read by a query.
fn setting_value(query: &salsa::Query<'_, '_, impl Needs>) -> usize {
    Setting::value_in(Setting::get_in(query).unwrap(), query)
}

#[salsa::db(jars(Setting, PersistedMarker, Key<'static>, Cell<'static>, payload, outer, made, tens))]
#[derive(Clone, Default)]
struct Db {
    storage: Storage<Self>,
}

impl salsa::Database for Db {}

/// A query that interns a key and asks for the payload of it: the key has the durability of what the query read, which is the lowest, and a key of that durability is the one a
/// later revision may reuse.
#[salsa::tracked(returns(copy))]
fn outer<'db, 'b>(query: &salsa::Query<'db, 'b, impl Needs>) -> usize {
    // What was read before the key is interned is what its durability is: the lowest, as a key made after reading any input is.
    let _read = setting_value(query);
    let key = Key::new_in(query, 5);
    *payload::in_query(query, key.key())
}

/// What the query says after a layer that was kept across revisions in which nothing asked for the key was put back: what it said before the flip, and what it said in it.
fn after_a_layer_kept_across_revisions_nothing_read_the_key_in() -> (usize, usize, usize) {
    let mut db = Db::default();
    let setting = make!(&db, Setting, 1);
    let before = ask!(&db, outer);
    salsa::Database::record_memo_layer(&mut db);
    // The flip: the payload of the key is made again with another setting, so the memo it had is kept.
    setting.set_value(&mut db).to(2);
    let flipped = ask!(&db, outer);
    // The flip is written back, and revisions pass in which nothing asks for the key.
    setting.set_value(&mut db).to(1);
    setting.set_value(&mut db).to(1);
    setting.set_value(&mut db).to(1);
    let layer = salsa::Database::end_memo_layer(&mut db);
    assert!(
        !layer.is_empty(),
        "not vacuous: the layer holds what the flip replaced"
    );
    let after = ask!(&db, outer);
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
fn made<'db, 'b>(query: &salsa::Query<'db, 'b, impl Needs>) -> salsa::Detached<Cell<'static>, Db> {
    query.detach(
        Cell::new_in(query, 0, setting_value(query) / 10)
            .slotted()
            .key(),
    )
}

#[salsa::tracked(returns(copy))]
fn tens<'db, 'b>(query: &salsa::Query<'db, 'b, impl Needs>) -> usize {
    let made = *made::in_query(query);
    *Cell::tens_in(
        query.slotted(query.attach::<Cell<'static>>(made).unwrap()),
        query,
    )
}

/// How many struct makers a flip that sets the setting to `flipped` leaves to be run again, for a layer that is ended after the flip is written back.
fn makers_made_out_of_date_by_a_flip_to(flipped: usize) -> String {
    let mut db = Db::default();
    let setting = make!(&db, Setting, 1);
    assert_eq!(
        ask!(&db, tens),
        0,
        "not vacuous: the struct is made before the flip"
    );
    salsa::Database::record_memo_layer(&mut db);
    setting.set_value(&mut db).to(flipped);
    assert_eq!(
        ask!(&db, tens),
        flipped / 10,
        "not vacuous: the flip runs the maker"
    );
    setting.set_value(&mut db).to(1);
    format!("{:?}", salsa::Database::end_memo_layer(&mut db))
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
fn marker_value(db: &Db, marker: PersistedMarker) -> u32 {
    salsa::with_session(db, |session| {
        PersistedMarker::value_in(session.slotted(session.adopt(marker).unwrap()), session)
    })
    .unwrap()
}

fn recorded_fields(db: &mut Db) -> (Setting, salsa::MemoLayer<Db>) {
    let setting = make!(db, Setting, 1);
    salsa::PersistenceExt::keep_fields_over_layers::<Cell<'static>, (usize, usize)>(db);
    assert_eq!(ask!(db, tens), 0);
    assert_eq!(ask!(db, outer), 6);
    db.record_memo_layer();
    setting.set_value(db).to(20);
    assert_eq!(ask!(db, tens), 2);
    assert_eq!(ask!(db, outer), 25);
    setting.set_value(db).to(1);
    let layer = db.end_memo_layer();
    assert_eq!(ask!(db, tens), 0);
    assert_eq!(ask!(db, outer), 6);
    (setting, layer)
}

#[track_caller]
fn try_swap_through_helper<Db: Needs>(
    db: &mut Db,
    layer: salsa::MemoLayer<Db>,
) -> Result<salsa::MemoLayer<Db>, salsa::MemoLayerSwapError<Db>> {
    db.try_swap_memo_layer(layer)
}

#[test]
fn a_layer_of_a_storage_that_ended_is_rejected_before_mutation() {
    let mut owner = Db::default();
    let (_, layer) = recorded_fields(&mut owner);
    // One storage of a type is alive at a time, so the layer's storage is gone when another is made.
    drop(owner);
    let mut foreign = Db::default();
    make!(&foreign, Setting, 77);
    assert_eq!(ask!(&foreign, tens), 7);
    assert_eq!(ask!(&foreign, outer), 82);
    let caller = line!() + 1;
    let error = try_swap_through_helper(&mut foreign, layer).unwrap_err();
    assert_eq!(error.location().file(), file!());
    assert_eq!(error.location().line(), caller);
    assert!(error.to_string().contains("different database storage"));
    assert!(std::error::Error::source(&error).is_none());
    assert_eq!(ask!(&foreign, tens), 7);
    assert_eq!(ask!(&foreign, outer), 82);
    assert!(
        !error.into_layer().is_empty(),
        "the rejected layer is given back whole"
    );
}

#[test]
fn infallible_layer_swap_preserves_the_typed_error_and_call_site() {
    let mut owner = Db::default();
    let (_, layer) = recorded_fields(&mut owner);
    drop(owner);
    let mut foreign = Db::default();
    let mut caller = 0;
    let panic = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        caller = line!() + 1;
        foreign.swap_memo_layer(layer);
    }))
    .unwrap_err();
    let error = panic.downcast::<salsa::MemoLayerSwapError<Db>>().unwrap();
    assert_eq!(error.location().file(), file!());
    assert_eq!(error.location().line(), caller);
    assert!(!error.into_layer().is_empty());
}

#[test]
fn default_layers_bind_to_storage_and_shared_handles_keep_the_same_owner() {
    let mut owner = Db::default();
    let empty = owner
        .try_swap_memo_layer(salsa::MemoLayer::<Db>::default())
        .unwrap();
    assert!(empty.is_empty());
    let mut clone = owner.clone();
    drop(owner);
    let empty = clone.try_swap_memo_layer(empty).unwrap();
    drop(clone);
    let mut foreign = Db::default();
    assert!(foreign.try_swap_memo_layer(empty).is_err());
}

#[test]
fn restored_storage_rejects_layers_from_its_previous_allocations() {
    for atomic in [true, false] {
        let mut owner = Db::default();
        let layer = if atomic {
            recorded_fields(&mut owner).1
        } else {
            owner
                .try_swap_memo_layer(salsa::MemoLayer::<Db>::default())
                .unwrap()
        };
        // The legacy decoder requires persisted slots to be empty. Its empty snapshot
        // still invalidates layers because it offers no atomic rollback guarantee.
        let marker = atomic.then(|| make!(&owner, PersistedMarker, 41));
        let bytes = rmp_serde::to_vec(&salsa::PersistenceExt::as_serialize(&mut owner)).unwrap();
        let mut deserializer = rmp_serde::Deserializer::new(&bytes[..]);
        if atomic {
            salsa::PersistenceExt::try_deserialize(&mut owner, &mut deserializer).unwrap();
        } else {
            salsa::PersistenceExt::deserialize(&mut owner, &mut deserializer).unwrap();
        }
        if let Some(marker) = marker {
            assert_eq!(marker_value(&owner, marker), 41);
        }
        assert!(owner.try_swap_memo_layer(layer).is_err());
        if let Some(marker) = marker {
            assert_eq!(marker_value(&owner, marker), 41);
        }
    }
}

#[test]
fn failed_atomic_restore_preserves_layer_ownership() {
    let mut owner = Db::default();
    let (setting, layer) = recorded_fields(&mut owner);
    assert!(
        salsa::PersistenceExt::try_deserialize(
            &mut owner,
            &mut rmp_serde::Deserializer::new(&[0xc1][..]),
        )
        .is_err()
    );
    setting.set_value(&mut owner).to(20);
    owner.try_swap_memo_layer(layer).unwrap();
    assert_eq!(ask!(&owner, tens), 2);
    assert_eq!(ask!(&owner, outer), 25);
}
