#![cfg(feature = "persistence")]

//! A tracked struct that was read in a revision is deleted in a later one, and nothing panics.
//!
//! Two definition maps of crates that depend on each other read each other's modules, and whichever is made second deletes
//! modules the first has read in the same revision. A struct that was read in a revision cannot be deleted in it (what read
//! it may still hold it), so the deletion is left for a later revision.

use salsa::plumbing::FromId;
use salsa::{Database, Setter, Storage};

trait Needs:
    salsa::Database + salsa::Has<Source> + salsa::Has<Module<'static>> + salsa::Has<modules>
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
#[derive(Clone, Default)]
struct Db {
    storage: Storage<Self>,
}

impl Database for Db {}

/// Makes the modules the source says: the second of four is not made when the source is 2.
#[salsa::tracked(returns(ref))]
fn modules(db: &impl Needs) -> Vec<salsa::Detached<Module<'static>, _>> {
    salsa::with_query(db, |query| {
        {
            let names: &[usize] = if Source::get(db).value(db) == 2 {
                &[0, 2, 3]
            } else {
                &[0, 1, 2, 3]
            };
            names
                .iter()
                .map(|name| Module::new(db, *name))
                .collect::<Vec<_>>()
        }
        .into_iter()
        .map(|made| query.detach(query.adopt(made).unwrap()))
        .collect()
    })
    .unwrap()
}

/// Whether the module that is about to be deleted is read in the revision that deletes it.
#[derive(Clone, Copy)]
enum Read {
    /// It is read after the source changes and before `modules` is made again: the maker then deletes a struct that was read.
    SomethingToCatch,
    /// It is not.
    NothingToSee,
}

/// How many modules there are after the change, and after a further change that makes them all again, with the module
/// that goes read or not in between.
fn modules_after_a_change(read: Read) -> (usize, usize) {
    let mut db = Db::default();
    let source = Source::new(&db, 1);
    let doomed = modules(&db)[1].id();
    source.set_value(&mut db).to(2);
    if matches!(read, Read::SomethingToCatch) {
        // Held by something that is not a query, as the snapshot of another map's modules is: it names a struct of the
        // revision before, which is still there.
        let held: Module<'_> = Module::from_id(doomed);
        assert_eq!(held.name(&db), 1);
    }
    let after_the_change = modules(&db).len();
    source.set_value(&mut db).to(1);
    (after_the_change, modules(&db).len())
}

#[test]
fn a_module_that_was_read_is_deleted_in_a_later_revision_and_not_in_the_one_that_read_it() {
    assert_eq!(modules_after_a_change(Read::NothingToSee), (3, 4));
    assert_eq!(modules_after_a_change(Read::SomethingToCatch), (3, 4));
}
