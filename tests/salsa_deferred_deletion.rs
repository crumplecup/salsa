#![cfg(feature = "persistence")]

//! A tracked struct that was read in a revision is deleted in a later one, and nothing panics.
//!
//! Two definition maps of crates that depend on each other read each other's modules, and whichever is made second deletes
//! modules the first has read in the same revision. A struct that was read in a revision cannot be deleted in it (what read
//! it may still hold it), so the deletion is left for a later revision.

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

#[salsa::input(singleton)]
struct Source {
    #[returns(copy)]
    value: usize,
}

#[salsa::tracked]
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

/// Makes the modules the source says: the second of four is not made when the source is 2.
#[salsa::tracked(returns(ref))]
fn modules<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
) -> Result<Vec<salsa::Detached<Module<'static>, Db>>, salsa::Stopped> {
    let source = Source::get_in(query).unwrap();
    let names: &[usize] = if Source::value_in(source, query) == 2 {
        &[0, 2, 3]
    } else {
        &[0, 1, 2, 3]
    };
    Ok(names
        .iter()
        .map(|name| Module::new_in(query, *name))
        .collect::<Vec<_>>()
        .into_iter()
        .map(|made| query.detach(made.slotted().key()))
        .collect())
}

/// Whether the module that is about to be deleted is read in the revision that deletes it.
#[derive(Clone, Copy)]
enum Read {
    /// It is read after the source changes and before `modules` is made again: the maker then deletes a struct that was read.
    SomethingToCatch,
    /// It is not.
    NothingToSee,
}

/// How many modules there are, as the query gives them in a session of the database.
fn count(outside: &mut salsa::Outside<Db>, db: &Db) -> usize {
    outside
        .session(db, |session| modules::in_session(session).unwrap().len())
        .unwrap()
}

/// How many modules there are after the change, and after a further change that makes them all again, with the module
/// that goes read or not in between.
fn modules_after_a_change(read: Read) -> (usize, usize) {
    let (mut db, mut outside) = Db::open();
    let source = outside
        .session(&db, |session| {
            let made = Source::new_in(session, 1).unwrap().key();
            session.detach(made)
        })
        .unwrap();
    let doomed = outside
        .session(&db, |session| modules::in_session(session).unwrap()[1])
        .unwrap();

    Source::set_value(&mut outside, source, &mut db)
        .unwrap()
        .to(2);

    if matches!(read, Read::SomethingToCatch) {
        // Held by something that is not a query, as the snapshot of another map's modules is: it names a struct of the
        // revision before, which is still there.
        outside
            .session(&db, |session| {
                let held = session.slotted(session.attach::<Module<'static>>(doomed).unwrap());
                assert_eq!(Module::name_in(held, session), 1);
            })
            .unwrap();
    }
    let after_the_change = count(&mut outside, &db);

    Source::set_value(&mut outside, source, &mut db)
        .unwrap()
        .to(1);
    (after_the_change, count(&mut outside, &db))
}

#[test]
fn a_module_that_was_read_is_deleted_in_a_later_revision_and_not_in_the_one_that_read_it() {
    const TEST: &str =
        "a_module_that_was_read_is_deleted_in_a_later_revision_and_not_in_the_one_that_read_it";
    let counts = process::each(TEST, &[false, true], |&catch| {
        modules_after_a_change(if catch {
            Read::SomethingToCatch
        } else {
            Read::NothingToSee
        })
    });
    assert_eq!(counts, [(3, 4), (3, 4)]);
}
