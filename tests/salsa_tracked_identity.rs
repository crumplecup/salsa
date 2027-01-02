#![cfg(feature = "persistence")]

//! A tracked struct made by a query that was not saved has the id it had in the process that saved
//! the database, when that query runs again in a process that restored it.
//!
//! Otherwise an id that a saved memo holds (rust-analyzer's module ids are tracked structs, and
//! every impl's id holds one) would name something else once the query that makes the structs was
//! run again, which it must be whenever its memo is not saved.

#[path = "common/process.rs"]
mod process;

use salsa::{Database, Storage};

trait Needs:
    salsa::Database
    + salsa::Identity<Is = Db>
    + salsa::Has<Source>
    + salsa::Has<Module<'static>>
    + salsa::Has<modules>
    + salsa::Has<the_same_modules>
    + salsa::Has<renamed_modules>
    + salsa::Has<mentions>
{
}

impl Needs for Db {}

#[salsa::input(persist, singleton)]
struct Source {
    #[returns(copy)]
    value: usize,
}

/// What the creating query makes: identified by its name, the way a module is.
#[salsa::tracked(persist)]
struct Module<'db> {
    #[returns(copy)]
    name: usize,
    #[tracked]
    #[returns(copy)]
    size: usize,
}

#[salsa::db(jars(Source, Module<'static>, modules, the_same_modules, renamed_modules, mentions))]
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

/// How the creating query names what it makes.
#[derive(Clone, Copy, Debug)]
enum Naming {
    /// As it did before the save: the same identities.
    AsBefore,
    /// Differently: not the identities that were saved.
    Renamed,
    /// Another query makes them first, under the same identities, and takes what was saved.
    TakenByAnother,
}

const MODULES: usize = 8;

/// Not saved. Makes the modules, in a query of its own, as a definition map makes its modules.
#[salsa::tracked(returns(ref))]
fn modules<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
) -> Result<Vec<salsa::Detached<Module<'static>, Db>>, salsa::Stopped> {
    let source = Source::value_in(Source::get_in(query).unwrap(), query);
    Ok((0..MODULES)
        .map(|n| {
            let made = Module::new_in(query, n, source + n).slotted().key();
            query.detach(made)
        })
        .collect())
}

/// Not saved, and makes the modules the same query makes, under the same identities.
#[salsa::tracked(returns(ref))]
fn the_same_modules<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
) -> Result<Vec<salsa::Detached<Module<'static>, Db>>, salsa::Stopped> {
    let source = Source::value_in(Source::get_in(query).unwrap(), query);
    Ok((0..MODULES)
        .map(|n| {
            let made = Module::new_in(query, n, source + n).slotted().key();
            query.detach(made)
        })
        .collect())
}

/// Not saved either, and makes modules under other names: other identities.
#[salsa::tracked(returns(ref))]
fn renamed_modules<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
) -> Result<Vec<salsa::Detached<Module<'static>, Db>>, salsa::Stopped> {
    let source = Source::value_in(Source::get_in(query).unwrap(), query);
    Ok((0..MODULES)
        .map(|n| {
            let made = Module::new_in(query, n + 1000, source + n).slotted().key();
            query.detach(made)
        })
        .collect())
}

/// Saved, and holds the id of one of the modules, as an index of impls holds a module's.
#[salsa::tracked(persist, returns(copy))]
fn mentions<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
) -> Result<salsa::Detached<Module<'static>, Db>, salsa::Stopped> {
    Ok(modules::in_query(query)?[3])
}

/// What one of these queries gives, asked of the database.
macro_rules! asked {
    ($outside:expr, $db:expr, $query:ident) => {
        $outside
            .session($db, |session| $query::in_session(session).unwrap().clone())
            .unwrap()
    };
}

/// A new source, as the database holds it.
fn new_source(outside: &mut salsa::Outside<Db>, db: &Db, value: usize) {
    outside
        .session(db, |session| {
            Source::new_in(session, value).unwrap();
        })
        .unwrap();
}

/// The size of a module, as the database holds it.
fn size_of_module(
    outside: &mut salsa::Outside<Db>,
    db: &Db,
    module: salsa::Detached<Module<'static>, Db>,
) -> usize {
    outside
        .session(db, |session| {
            let module = session.attach::<Module<'static>>(module).unwrap();
            Module::size_in(session.slotted(module), session)
        })
        .unwrap()
}

/// What `mentions` gives, asked of the database.
fn mentions_of(outside: &mut salsa::Outside<Db>, db: &Db) -> salsa::Detached<Module<'static>, Db> {
    outside
        .session(db, |session| mentions::in_session(session).unwrap())
        .unwrap()
}

/// What a query that was not saved makes when it runs again in the process that restored the
/// database, against what the saved memo holds.
fn after_a_restore(test: &str, naming: Naming) -> (bool, bool) {
    process::across_restart(
        test,
        || {
            let (mut db, mut outside) = Db::open();
            new_source(&mut outside, &db, 5);
            mentions_of(&mut outside, &db);
            serde_json::to_string(&salsa::PersistenceExt::as_serialize(&mut db, &mut outside))
                .unwrap_or_else(|error| panic!("serializing: {error}"))
        },
        |saved: String| {
            let (mut restored, mut outside) = Db::open();
            salsa::PersistenceExt::deserialize(
                &mut restored,
                &mut outside,
                &mut serde_json::Deserializer::from_str(&saved),
            )
            .unwrap_or_else(|error| panic!("deserializing: {error}"));
            // The saved memo, as it was.
            let kept = mentions_of(&mut outside, &restored);
            if matches!(naming, Naming::TakenByAnother) {
                asked!(outside, &restored, the_same_modules);
            }
            // A query that was not saved, run with no earlier memo.
            let again = match naming {
                Naming::AsBefore | Naming::TakenByAnother => asked!(outside, &restored, modules)[3],
                Naming::Renamed => asked!(outside, &restored, renamed_modules)[3],
            };
            (
                kept == again,
                size_of_module(&mut outside, &restored, kept)
                    == size_of_module(&mut outside, &restored, again),
            )
        },
    )
}

#[test]
fn a_struct_a_query_makes_again_is_the_one_the_saved_memo_holds() {
    let (same_id, same_fields) = after_a_restore(
        "a_struct_a_query_makes_again_is_the_one_the_saved_memo_holds",
        Naming::AsBefore,
    );
    assert!(
        same_id,
        "the module the restored memo holds is the module the query makes again"
    );
    assert!(same_fields);
}

#[test]
fn it_is_the_identity_that_finds_it_and_not_the_order_things_were_made_in() {
    // Made under other identities, nothing saved is taken: a new struct, with a new id.
    let (same_id, _) = after_a_restore(
        "it_is_the_identity_that_finds_it_and_not_the_order_things_were_made_in",
        Naming::Renamed,
    );
    assert!(
        !same_id,
        "a module with another name is not the saved module"
    );
}

#[test]
fn what_was_saved_is_taken_once() {
    // The first query to make a struct under a saved identity has the saved id; one that makes it
    // after has a new one, which is what a query with an earlier memo of its own would have found
    // had it made them first.
    let (same_id, _) = after_a_restore("what_was_saved_is_taken_once", Naming::TakenByAnother);
    assert!(
        !same_id,
        "the saved module was taken by the query that made it first"
    );
}

/// Where the size of a saved database is, by ingredient: what is saved is measured, and what a
/// larger ingredient holds shows as a larger share.
#[test]
fn the_size_of_a_saved_database_is_told_by_ingredient() {
    let (mut db, mut outside) = Db::open();
    new_source(&mut outside, &db, 5);
    mentions_of(&mut outside, &db);
    let sizes = salsa::PersistenceExt::ingredient_sizes(&mut db, &mut outside, &JsonSize);
    let size_of = |name: &str| {
        sizes
            .iter()
            .find(|(ingredient, _)| ingredient.contains(name))
            .map(|(_, bytes)| *bytes)
    };
    let modules = size_of("Module").expect("the modules are saved");
    let query = size_of("mentions").expect("the persisted query is saved");
    assert!(
        modules > query,
        "eight modules are more than the one id a query holds"
    );
    assert!(
        sizes.iter().all(|(_, bytes)| *bytes > 0),
        "everything saved has a size"
    );
}

/// A value's size as JSON.
struct JsonSize;

impl salsa::Measure for JsonSize {
    fn size<T: serde::Serialize>(&self, part: &T) -> usize {
        serde_json::to_vec(part).map_or(0, |encoded| encoded.len())
    }
}
