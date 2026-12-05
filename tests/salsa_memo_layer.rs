#![cfg(all(feature = "persistence", feature = "inventory"))]

//! A memo layer puts back, in the slot of each key, the memo that a flip replaced, whether or not the key has been read since.
//!
//! A key that is interned and not read in a revision may have its slot reused by the next, and a query that asks for the key interns it again. Putting a memo in the slot
//! of such a key is not asking for the key: salsa asserts that a slot is interned in the latest revision when a memo is put in it by a query, and the swap of a layer is not a
//! query. Amenable had thousands of such keys after the revisions of its flips, and its first run to the end of the flips stopped on the assertion.

use salsa::{Database, Setter, Storage};

#[salsa::input(singleton)]
struct Setting {
    #[returns(copy)]
    value: usize,
}

/// An interned value that is not kept for good: it expires when a revision passes it by, and a reader has to keep it alive.
#[salsa::interned]
struct Key<'db> {
    n: usize,
}

#[salsa::tracked(returns(copy))]
fn payload<'db>(db: &'db dyn Database, key: Key<'db>) -> usize {
    Setting::get(db).value(db) + key.n(db)
}

#[salsa::db]
#[derive(Clone, Default)]
struct Db {
    storage: Storage<Self>,
}

#[salsa::db]
impl salsa::Database for Db {}

/// A query that interns a key and asks for the payload of it: the key has the durability of what the query read, which is the lowest, and a key of that durability is the one a
/// later revision may reuse.
#[salsa::tracked(returns(copy))]
fn outer(db: &dyn Database) -> usize {
    // What was read before the key is interned is what its durability is: the lowest, as a key made after reading any input is.
    let _read = Setting::get(db).value(db);
    let key = Key::new(db, 5);
    payload(db, key)
}

/// What the query says after a layer that was kept across revisions in which nothing asked for the key was put back: what it said before the flip, and what it said in it.
fn after_a_layer_kept_across_revisions_nothing_read_the_key_in() -> (usize, usize, usize) {
    let mut db = Db::default();
    let setting = Setting::new(&db, 1);
    let before = outer(&db);
    <dyn Database>::record_memo_layer(&mut db);
    // The flip: the payload of the key is made again with another setting, so the memo it had is kept.
    setting.set_value(&mut db).to(2);
    let flipped = outer(&db);
    // The flip is written back, and revisions pass in which nothing asks for the key.
    setting.set_value(&mut db).to(1);
    setting.set_value(&mut db).to(1);
    setting.set_value(&mut db).to(1);
    let layer = <dyn Database>::end_memo_layer(&mut db);
    assert!(
        !layer.is_empty(),
        "not vacuous: the layer holds what the flip replaced"
    );
    let after = outer(&db);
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
fn made(db: &dyn Database) -> Cell<'_> {
    Cell::new(db, 0, Setting::get(db).value(db) / 10)
}

#[salsa::tracked(returns(copy))]
fn tens(db: &dyn Database) -> usize {
    *made(db).tens(db)
}

/// How many struct makers a flip that sets the setting to `flipped` leaves to be run again, for a layer that is ended after the flip is written back.
fn makers_made_out_of_date_by_a_flip_to(flipped: usize) -> String {
    let mut db = Db::default();
    let setting = Setting::new(&db, 1);
    assert_eq!(
        tens(&db),
        0,
        "not vacuous: the struct is made before the flip"
    );
    <dyn Database>::record_memo_layer(&mut db);
    setting.set_value(&mut db).to(flipped);
    assert_eq!(
        tens(&db),
        flipped / 10,
        "not vacuous: the flip runs the maker"
    );
    setting.set_value(&mut db).to(1);
    format!("{:?}", <dyn Database>::end_memo_layer(&mut db))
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
