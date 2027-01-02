#![cfg(feature = "persistence")]

//! A database saved after a tracked struct was deleted is restored, and what is made again has the ids it had.
//!
//! A deleted tracked struct stays allocated, to be reused with the next generation. A live one may be in a slot after
//! a deleted one, or in a slot that was reused, so its id has a generation: the state must be restored slot by slot
//! and not as though the live ones were allocated one after the other, or it cannot be restored at all, and a run that
//! flipped a cfg and put it back (which makes and deletes the modules only one cfg has) starts again from nothing.

#[path = "common/process.rs"]
mod process;

use salsa::{Database, Setter, Storage};

trait Needs:
    salsa::Database
    + salsa::Identity<Is = Db>
    + salsa::Has<Source>
    + salsa::Has<Module<'static>>
    + salsa::Has<modules>
{
}

impl Needs for Db {}

#[salsa::input(persist, singleton)]
struct Source {
    #[returns(copy)]
    value: usize,
}

#[salsa::tracked(persist)]
struct Module<'db> {
    #[returns(copy)]
    name: usize,
}

#[salsa::db(jars(Source, Module<'static>, modules))]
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

impl Database for Db {}

/// Not saved. Makes the modules the source says: the second of four is not made when the source is 2.
#[salsa::tracked(returns(ref))]
fn modules<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
) -> Result<Vec<salsa::Detached<Module<'static>, Db>>, salsa::Stopped> {
    let names: &[usize] = if Source::value_in(Source::get_in(query).unwrap(), query) == 2 {
        &[0, 2, 3]
    } else {
        &[0, 1, 2, 3]
    };
    Ok(names
        .iter()
        .map(|name| {
            let made = Module::new_in(query, *name).slotted().key();
            query.detach(made)
        })
        .collect())
}

fn ids(outside: &mut salsa::Outside<Db>, db: &Db) -> Vec<u64> {
    outside
        .session(db, |session| {
            modules::in_session(session)
                .unwrap()
                .iter()
                .map(|module| module.id().as_bits())
                .collect()
        })
        .unwrap()
}

/// A new source, as the database holds it.
fn new_source(
    outside: &mut salsa::Outside<Db>,
    db: &Db,
    value: usize,
) -> salsa::Detached<Source, Db> {
    outside
        .session(db, |session| {
            let made = Source::new_in(session, value).unwrap().key();
            session.detach(made)
        })
        .unwrap()
}

/// The ids `modules` gives in a database whose source goes through `values`, and in one restored from it, which is in a process of its own.
fn saved_and_restored(test: &str, values: &[usize]) -> (Vec<u64>, Vec<u64>) {
    process::across_restart(
        test,
        || {
            let (mut db, mut outside) = Db::open();
            let source = new_source(&mut outside, &db, values[0]);
            ids(&mut outside, &db);
            for value in &values[1..] {
                Source::set_value(&mut outside, source, &mut db)
                    .unwrap()
                    .to(*value);
                ids(&mut outside, &db);
            }
            let before = ids(&mut outside, &db);
            let saved =
                serde_json::to_string(&salsa::PersistenceExt::as_serialize(&mut db, &mut outside))
                    .expect("the database is serialized");
            (before, saved)
        },
        |(before, saved): (Vec<u64>, String)| {
            let (mut restored, mut outside) = Db::open();
            salsa::PersistenceExt::deserialize(
                &mut restored,
                &mut outside,
                &mut serde_json::Deserializer::from_str(&saved),
            )
            .unwrap_or_else(|error| panic!("the saved database is restored: {error}"));
            (before, ids(&mut outside, &restored))
        },
    )
}

#[test]
fn a_database_saved_with_a_deleted_struct_before_a_live_one_is_restored_with_the_ids_it_had() {
    // The module `1` is deleted, and `2` and `3` are in the slots after it.
    let (saved, restored) = saved_and_restored(
        "a_database_saved_with_a_deleted_struct_before_a_live_one_is_restored_with_the_ids_it_had",
        &[1, 2],
    );
    assert_eq!(saved.len(), 3);
    assert_eq!(restored, saved);
}

#[test]
fn a_database_saved_with_a_reused_slot_is_restored_with_the_ids_it_had() {
    // The module `1` is deleted and made again, in the slot it had, with the next generation.
    let (saved, restored) = saved_and_restored(
        "a_database_saved_with_a_reused_slot_is_restored_with_the_ids_it_had",
        &[1, 2, 1],
    );
    assert_eq!(saved.len(), 4);
    assert_eq!(restored, saved);
}

#[test]
fn the_live_structs_of_a_database_are_listed_with_the_ids_they_have() {
    // The module `1` is deleted and made again with the next generation: the list says that id and not the slot's.
    let (mut db, mut outside) = Db::open();
    let source = new_source(&mut outside, &db, 1);
    ids(&mut outside, &db);
    for value in [2, 1] {
        Source::set_value(&mut outside, source, &mut db)
            .unwrap()
            .to(value);
        ids(&mut outside, &db);
    }
    let mut made = ids(&mut outside, &db);
    let mut listed: Vec<u64> = salsa::plumbing::live_struct_ids(&db, "Module")
        .into_iter()
        .map(|id| id.as_bits())
        .collect();
    made.sort_unstable();
    listed.sort_unstable();
    assert_eq!(listed, made);
}
