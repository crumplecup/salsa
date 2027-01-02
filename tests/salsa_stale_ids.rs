#![cfg(feature = "persistence")]

//! An id that a restored memo lists, of a struct that has since been deleted and whose slot another query's struct has,
//! is not taken over when the query makes the struct again.
//!
//! A saved memo lists the ids of the structs it made. If one of them is deleted (the query that took it from the saved
//! state stops making it) and a struct of another query is made in its slot, with the next generation, the memo's id
//! names a slot that is another struct's now. Making it again used to update that slot as if it were the old struct: the
//! other query's struct was overwritten, and what held its id read a struct that was gone.

#[path = "common/process.rs"]
mod process;

use salsa::{Database, Setter, Storage};

trait Needs:
    salsa::Database
    + salsa::Identity<Is = Db>
    + salsa::Has<Source>
    + salsa::Has<Module<'static>>
    + salsa::Has<owner>
    + salsa::Has<thief>
    + salsa::Has<other>
{
}

impl Needs for Db {}

#[salsa::input(persist, singleton)]
struct Source {
    #[returns(copy)]
    value: usize,
}

/// Identified by its name, as a module is.
#[salsa::tracked(persist)]
struct Module<'db> {
    #[returns(copy)]
    name: usize,
    #[tracked]
    #[returns(copy)]
    size: usize,
}

#[salsa::db(jars(Source, Module<'static>, owner, thief, other))]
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

/// Saved: its memo lists the module `1`, and runs again whenever the source changes.
#[salsa::tracked(persist, returns(ref))]
fn owner<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
) -> Result<Vec<salsa::Detached<Module<'static>, Db>>, salsa::Stopped> {
    let value = Source::value_in(Source::get_in(query).unwrap(), query);
    Ok(vec![{
        let made = Module::new_in(query, 1, value).slotted().key();
        query.detach(made)
    }])
}

/// Not saved. Makes the module `1` while the source is 1: the first to make it in the restored process takes what the
/// saved state gave it, and when it stops making it the module is deleted.
#[salsa::tracked(returns(ref))]
fn thief<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
) -> Result<Vec<salsa::Detached<Module<'static>, Db>>, salsa::Stopped> {
    Ok(
        if Source::value_in(Source::get_in(query).unwrap(), query) == 1 {
            vec![{
                let made = Module::new_in(query, 1, 0).slotted().key();
                query.detach(made)
            }]
        } else {
            Vec::new()
        },
    )
}

/// Not saved. Makes another module, which takes the slot the deleted one left.
#[salsa::tracked(returns(ref))]
fn other<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
) -> Result<Vec<salsa::Detached<Module<'static>, Db>>, salsa::Stopped> {
    let _ = Source::value_in(Source::get_in(query).unwrap(), query);
    Ok(vec![{
        let made = Module::new_in(query, 99, 7).slotted().key();
        query.detach(made)
    }])
}

/// What one of these queries gives, asked of the database.
macro_rules! modules {
    ($outside:expr, $db:expr, $query:ident) => {
        $outside
            .session($db, |session| $query::in_session(session).unwrap().clone())
            .unwrap()
    };
}

/// The size of a module, as the database holds it.
fn size_of(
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

/// Whether the slot the saved memo lists is taken by another query's struct before the owner makes its module again.
#[derive(Clone, Copy, Debug)]
enum Slot {
    /// It is: the owner's memo lists an id of an earlier generation of a slot that holds `other`'s module.
    ReusedByAnother,
    /// It is not: nothing makes a struct in the slot the deleted module left.
    Free,
}

/// What `other`'s module holds after the owner made its module again, what the owner's module holds, and whether the two
/// are in one slot.
fn after(test: &str, slot: Slot) -> (Option<usize>, usize, bool) {
    // The first process saves; the second restores that.
    process::across_restart(test, save, |saved: String| restored_after(slot, &saved))
}

fn save() -> String {
    let (mut db, mut outside) = Db::open();
    outside
        .session(&db, |session| {
            Source::new_in(session, 1).unwrap();
        })
        .unwrap();
    modules!(outside, &db, owner);
    serde_json::to_string(&salsa::PersistenceExt::as_serialize(&mut db, &mut outside))
        .expect("the database is saved")
}

fn restored_after(slot: Slot, saved: &str) -> (Option<usize>, usize, bool) {
    let (mut restored, mut outside) = Db::open();
    salsa::PersistenceExt::deserialize(
        &mut restored,
        &mut outside,
        &mut serde_json::Deserializer::from_str(saved),
    )
    .unwrap_or_else(|error| panic!("the saved database is restored: {error}"));

    // The module `1` is taken from the saved state by `thief`, then deleted when `thief` does not make it.
    let listed = modules!(outside, &restored, thief)[0].id();
    let source = outside
        .session(&restored, |session| {
            session.detach(Source::get_in(session).unwrap().key())
        })
        .unwrap();
    Source::set_value(&mut outside, source, &mut restored)
        .unwrap()
        .to(2);
    assert!(modules!(outside, &restored, thief).is_empty());
    let others = matches!(slot, Slot::ReusedByAnother).then(|| {
        let taken = modules!(outside, &restored, other)[0].id();
        assert_eq!(
            taken.index(),
            listed.index(),
            "the deleted module's slot is the one `other` makes its module in"
        );
        assert_ne!(taken.generation(), listed.generation());
        taken
    });
    // The owner's memo is of the revision before: it runs again and makes the module `1` again.
    let mine = modules!(outside, &restored, owner)[0];
    let others_size = others.map(|_| {
        let other = modules!(outside, &restored, other)[0];
        size_of(&mut outside, &restored, other)
    });
    (
        others_size,
        size_of(&mut outside, &restored, mine),
        others.is_some_and(|taken| taken.index() == mine.id().index()),
    )
}

#[test]
fn a_slot_another_query_has_is_not_taken_over_by_a_memo_that_lists_the_struct_that_was_in_it() {
    let (others_size, mine_size, in_one_slot) = after(
        "a_slot_another_query_has_is_not_taken_over_by_a_memo_that_lists_the_struct_that_was_in_it",
        Slot::ReusedByAnother,
    );
    assert_eq!(
        others_size,
        Some(7),
        "the module of the other query is as it was made"
    );
    assert_eq!(
        mine_size, 2,
        "the owner's module is made with what the owner read"
    );
    assert!(
        !in_one_slot,
        "the owner's module is a new one, not the slot of another query's"
    );
}

#[test]
fn a_slot_nobody_took_is_made_again_for_the_memo_that_lists_the_struct_that_was_in_it() {
    let (others_size, mine_size, in_one_slot) = after(
        "a_slot_nobody_took_is_made_again_for_the_memo_that_lists_the_struct_that_was_in_it",
        Slot::Free,
    );
    assert_eq!(others_size, None);
    assert_eq!(
        mine_size, 2,
        "the owner's module is made with what the owner read"
    );
    assert!(!in_one_slot);
}
