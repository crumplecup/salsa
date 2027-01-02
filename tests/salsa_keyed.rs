#![cfg(feature = "persistence")]

//! A reader of one key of a scope depends on that key and on no other, a key that is not there included.
//!
//! A tracked field is one dependency however much it holds, so a reader of one name of a module's scope runs again
//! when any other name of the scope changes. A keyed dependency is on one name: whoever makes the scope says which
//! names changed (`salsa::keyed::touch`), and a reader says which it read (`salsa::keyed::read`).

#[path = "common/process.rs"]
mod process;

use std::cell::RefCell;
use std::collections::BTreeMap;

use salsa::{Database, Durability, Setter, Storage};

trait Needs:
    salsa::Database
    + salsa::Identity<Is = Db>
    + salsa::Has<Name<'static>>
    + salsa::Has<Held>
    + salsa::Has<SavedName<'static>>
    + salsa::Has<lookup>
    + salsa::Has<contains>
    + salsa::Has<unrecorded_durability>
    + salsa::Has<saved_lookup>
    + salsa::Has<unsaved_far_lookup>
    + salsa::Has<saved_far_lookup>
{
}

impl Needs for Db {}

/// A name, as a module's scope has them.
#[salsa::interned(revisions = usize::MAX)]
struct Name<'db> {
    text: String,
}

thread_local! {
    /// What the scope holds, outside the database: it is read without a dependency on all of it.
    static SCOPE: RefCell<BTreeMap<String, u32>> = const { RefCell::new(BTreeMap::new()) };
    /// The names a reader ran for.
    static RAN: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
}

#[salsa::db(jars(Name<'static>, Held, SavedName<'static>, lookup, contains, unrecorded_durability, saved_lookup, unsaved_far_lookup, saved_far_lookup))]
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

/// What the scope holds for a name: a reader of exactly that name.
#[salsa::tracked]
fn lookup<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    name: salsa::Branded<'db, 'b, Name<'db>>,
) -> Result<Option<u32>, salsa::Stopped> {
    let text = Name::text_in(query.slotted(name), query);
    {
        let arg = scope_of(query, text);
        salsa::keyed::read(query, arg, name.id(), Durability::LOW)
    };
    RAN.with(|ran| ran.borrow_mut().push(text.clone()));
    Ok(SCOPE.with(|scope| scope.borrow().get(text.as_str()).copied()))
}

/// The scope of a name: those that begin with `b.` are of one, as the names of one crate are, and the rest of another.
fn scope_of(query: &mut salsa::Query<'_, '_, '_, impl Needs>, text: &str) -> salsa::Id {
    Name::new_in(
        query,
        if text.starts_with("b.") { "<b>" } else { "<a>" }.to_owned(),
    )
    .key()
    .id()
}

/// The scope of a name, as it is outside a query.
fn scope_id(outside: &mut salsa::Outside<Db>, db: &Db, text: &str) -> salsa::Id {
    outside
        .session(db, |session| {
            Name::new_in(
                session,
                if text.starts_with("b.") { "<b>" } else { "<a>" }.to_owned(),
            )
            .key()
            .id()
        })
        .unwrap()
}

/// The id of a name that the database has, made if it has none.
fn name_id(outside: &mut salsa::Outside<Db>, db: &Db, text: &str) -> salsa::Id {
    outside
        .session(db, |session| {
            Name::new_in(session, text.to_owned()).key().id()
        })
        .unwrap()
}

impl Db {
    /// The scope changes: `then` is what it holds from the next revision on, and the names the maker says
    /// changed are touched in it.
    fn change(&mut self, outside: &mut salsa::Outside<Db>, then: &[(&str, u32)], touched: &[&str]) {
        SCOPE.with(|scope| {
            *scope.borrow_mut() = then
                .iter()
                .map(|(name, value)| ((*name).to_owned(), *value))
                .collect();
        });
        self.synthetic_write(outside, salsa::Changeable::LOW);
        for text in touched {
            salsa::keyed::touch(&*self, name_id(outside, self, text));
        }
    }

    fn read(&self, outside: &mut salsa::Outside<Db>, text: &str) -> Option<u32> {
        outside
            .session(self, |session| {
                let name = Name::new_in(session, text.to_owned());
                *lookup::in_session(session, name.key()).unwrap()
            })
            .unwrap()
    }

    fn ran(&self) -> Vec<String> {
        RAN.with(|ran| std::mem::take(&mut *ran.borrow_mut()))
    }
}

/// What the maker says changed when `mod tests` is added to a scope of `twice` and `plain`.
enum Touches {
    /// The name that was added.
    TheName,
    /// A name nobody added, as a maker that touched the wrong thing would.
    Another,
}

fn names_run_again_after_adding_tests(touches: Touches) -> Vec<String> {
    let (mut db, mut outside) = Db::open();
    SCOPE.with(|scope| {
        *scope.borrow_mut() = [("twice".to_owned(), 1), ("plain".to_owned(), 2)].into()
    });
    assert_eq!(db.read(&mut outside, "twice"), Some(1));
    assert_eq!(db.read(&mut outside, "plain"), Some(2));
    assert_eq!(
        db.read(&mut outside, "tests"),
        None,
        "a name that is not there is read as not there"
    );
    let _ = db.ran();

    let touched = match touches {
        Touches::TheName => "tests",
        Touches::Another => "twice",
    };
    db.change(
        &mut outside,
        &[("twice", 1), ("plain", 2), ("tests", 3)],
        &[touched],
    );
    let _ = (
        db.read(&mut outside, "twice"),
        db.read(&mut outside, "plain"),
        db.read(&mut outside, "tests"),
    );
    let mut ran = db.ran();
    ran.sort();
    ran
}

#[test]
fn adding_a_name_runs_the_reader_of_that_name_and_of_no_other() {
    assert_eq!(
        names_run_again_after_adding_tests(Touches::TheName),
        ["tests"]
    );
}

#[test]
fn a_reader_of_a_name_that_was_not_there_finds_it_when_it_is_added() {
    let (mut db, mut outside) = Db::open();
    assert_eq!(db.read(&mut outside, "tests"), None);
    db.change(&mut outside, &[("tests", 3)], &["tests"]);
    assert_eq!(db.read(&mut outside, "tests"), Some(3));
}

#[test]
fn the_test_can_fail_when_the_wrong_name_is_touched() {
    // The reader of `twice` runs again and the one of `tests` does not: the keyed dependency is what decides.
    assert_eq!(
        names_run_again_after_adding_tests(Touches::Another),
        ["twice"]
    );
}

/// A scope that is a field of the database, as a module's is: reading it as a whole is a dependency on all of it.
#[salsa::input]
struct Held {
    #[returns(clone)]
    names: Vec<String>,
}

/// A reader that says which name it read and takes the field without depending on it, or depends on all of it.
#[salsa::tracked]
fn contains<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    held: salsa::Branded<'db, 'b, Held>,
    name: salsa::Detached<Name<'static>, Db>,
    whole: bool,
) -> Result<bool, salsa::Stopped> {
    let made = query.attach::<Name<'static>>(name).unwrap();
    let name = query.slotted(made);
    let text = Name::text_in(name, query);
    RAN.with(|ran| ran.borrow_mut().push(text.clone()));
    let held = query.slotted(held);
    if whole {
        return Ok(Held::names_in(held, query).contains(text));
    }
    let (found, durability) = {
        let arg = |query: &mut _| Held::names_in(held, query).contains(text);
        salsa::keyed::unrecorded(query, arg)
    };
    {
        let arg = scope_of(query, text);
        salsa::keyed::read(query, arg, name.key().id(), durability)
    };
    Ok(found)
}

/// The durability of what a read without a dependency read of the input.
#[salsa::tracked(returns(copy))]
fn unrecorded_durability<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    held: salsa::Branded<'db, 'b, Held>,
) -> Result<Durability, salsa::Stopped> {
    let held = query.slotted(held);
    Ok({
        let arg = |query: &mut _| Held::names_in(held, query);
        salsa::keyed::unrecorded(query, arg)
    }
    .1)
}

/// A new input of the names.
fn new_held(
    outside: &mut salsa::Outside<Db>,
    db: &Db,
    names: Vec<String>,
) -> salsa::Detached<Held, Db> {
    outside
        .session(db, |session| {
            let made = Held::new_in(session, names).key();
            session.detach(made)
        })
        .unwrap()
}

/// What `contains` gives for the name.
fn contains_of(
    outside: &mut salsa::Outside<Db>,
    db: &Db,
    held: salsa::Detached<Held, Db>,
    text: &str,
    whole: bool,
) -> bool {
    outside
        .session(db, |session| {
            let made = Name::new_in(session, text.to_owned()).key();
            let name = session.detach(made);
            *{
                let arg = session.attach(held).unwrap();
                contains::in_session(session, arg, name, whole)
            }
            .unwrap()
        })
        .unwrap()
}

/// What runs again for a reader of `twice` when `tests` is added to the field and only `tests` is touched.
fn reader_of_twice_after_adding_tests(whole: bool) -> Vec<String> {
    let (mut db, mut outside) = Db::open();
    let held = new_held(&mut outside, &db, vec!["twice".to_owned()]);
    assert!(contains_of(&mut outside, &db, held, "twice", whole));
    let _ = RAN.with(|ran| std::mem::take(&mut *ran.borrow_mut()));

    Held::set_names(&mut outside, held, &mut db)
        .unwrap()
        .to(vec!["twice".to_owned(), "tests".to_owned()]);
    salsa::keyed::touch(&db, name_id(&mut outside, &db, "tests"));
    assert!(contains_of(&mut outside, &db, held, "twice", whole));
    RAN.with(|ran| std::mem::take(&mut *ran.borrow_mut()))
}

#[test]
fn a_field_read_without_a_dependency_does_not_run_its_reader_when_another_name_is_added() {
    assert_eq!(
        reader_of_twice_after_adding_tests(false),
        Vec::<String>::new()
    );
}

#[test]
fn the_same_field_read_as_a_whole_does_run_it() {
    assert_eq!(reader_of_twice_after_adding_tests(true), ["twice"]);
}

#[test]
fn when_what_changed_is_not_known_every_reader_runs_again() {
    let (mut db, mut outside) = Db::open();
    SCOPE.with(|scope| *scope.borrow_mut() = [("twice".to_owned(), 1)].into());
    assert_eq!(db.read(&mut outside, "twice"), Some(1));
    assert_eq!(db.read(&mut outside, "plain"), None);
    let _ = db.ran();
    db.synthetic_write(&mut outside, salsa::Changeable::LOW);
    salsa::keyed::touch_all(&db, scope_id(&mut outside, &db, "twice"));
    let _ = (
        db.read(&mut outside, "twice"),
        db.read(&mut outside, "plain"),
    );
    let mut ran = db.ran();
    ran.sort();
    assert_eq!(ran, ["plain", "twice"]);
}

#[test]
fn when_what_changed_is_not_known_in_one_scope_only_the_readers_of_that_scope_run_again() {
    let (mut db, mut outside) = Db::open();
    SCOPE.with(|scope| {
        *scope.borrow_mut() = [("twice".to_owned(), 1), ("b.twice".to_owned(), 2)].into()
    });
    assert_eq!(db.read(&mut outside, "twice"), Some(1));
    assert_eq!(db.read(&mut outside, "b.twice"), Some(2));
    let _ = db.ran();
    // A scope is made for the first time, in a later revision.
    db.synthetic_write(&mut outside, salsa::Changeable::LOW);
    salsa::keyed::touch_all(&db, scope_id(&mut outside, &db, "b.twice"));
    let _ = (
        db.read(&mut outside, "twice"),
        db.read(&mut outside, "b.twice"),
    );
    assert_eq!(
        db.ran(),
        ["b.twice"],
        "the reader of the other scope does not run again"
    );
}

#[test]
fn what_is_read_without_a_dependency_says_the_durability_of_what_it_read() {
    let (mut db, mut outside) = Db::open();
    let held = new_held(&mut outside, &db, vec![]);
    Held::set_names(&mut outside, held, &mut db)
        .unwrap()
        .with_durability(Durability::HIGH)
        .to(vec!["a".to_owned()]);
    let durability_of =
        |outside: &mut salsa::Outside<Db>, db: &Db, held: salsa::Detached<Held, Db>| {
            outside
                .session(db, |session| {
                    {
                        let arg = session.attach(held).unwrap();
                        unrecorded_durability::in_session(session, arg)
                    }
                    .unwrap()
                })
                .unwrap()
        };
    assert_eq!(durability_of(&mut outside, &db, held), Durability::HIGH);

    let low = new_held(&mut outside, &db, vec![]);
    assert_eq!(durability_of(&mut outside, &db, low), Durability::LOW);
}

/// A name, as a module's scope has them, in a database that is saved.
#[salsa::interned(persist, revisions = usize::MAX)]
struct SavedName<'db> {
    text: String,
}

/// A reader of one name that is saved with the database.
#[salsa::tracked(persist)]
fn saved_lookup<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    name: salsa::Branded<'db, 'b, SavedName<'db>>,
) -> Result<Option<u32>, salsa::Stopped> {
    let text = SavedName::text_in(query.slotted(name), query);
    {
        let arg = scope_of(query, text);
        salsa::keyed::read(query, arg, name.id(), Durability::LOW)
    };
    RAN.with(|ran| ran.borrow_mut().push(text.clone()));
    Ok(SCOPE.with(|scope| scope.borrow().get(text.as_str()).copied()))
}

fn read_saved(outside: &mut salsa::Outside<Db>, db: &Db, text: &str) -> Option<u32> {
    outside
        .session(db, |session| {
            let name = SavedName::new_in(session, text.to_owned());
            *saved_lookup::in_session(session, name.key()).unwrap()
        })
        .unwrap()
}

/// The id of a saved name that the database has, made if it has none.
fn saved_name_id(outside: &mut salsa::Outside<Db>, db: &Db, text: &str) -> salsa::Id {
    outside
        .session(db, |session| {
            SavedName::new_in(session, text.to_owned()).key().id()
        })
        .unwrap()
}

fn save(outside: &mut salsa::Outside<Db>, mut db: Db) -> String {
    let db = &mut db;
    serde_json::to_string(&salsa::PersistenceExt::as_serialize(db, outside)).unwrap()
}

fn restore(saved: &str) -> (Db, salsa::Outside<Db>) {
    let (mut db, mut outside) = Db::open();
    salsa::PersistenceExt::deserialize(
        &mut db,
        &mut outside,
        &mut serde_json::Deserializer::from_str(saved),
    )
    .unwrap();
    (db, outside)
}

#[test]
fn a_reader_of_a_key_that_was_saved_is_not_run_again_when_nothing_touched_the_key() {
    let scope = || {
        SCOPE.with(|scope| {
            *scope.borrow_mut() = [("twice".to_owned(), 1), ("plain".to_owned(), 2)].into()
        });
    };
    process::across_restart(
        "a_reader_of_a_key_that_was_saved_is_not_run_again_when_nothing_touched_the_key",
        || {
            let (db, mut outside) = Db::open();
            scope();
            assert_eq!(read_saved(&mut outside, &db, "twice"), Some(1));
            assert_eq!(read_saved(&mut outside, &db, "plain"), Some(2));
            assert_eq!(read_saved(&mut outside, &db, "tests"), None);
            save(&mut outside, db)
        },
        |saved: String| {
            let (restored, mut outside) = restore(&saved);
            scope();
            assert_eq!(read_saved(&mut outside, &restored, "twice"), Some(1));
            assert_eq!(read_saved(&mut outside, &restored, "plain"), Some(2));
            assert_eq!(read_saved(&mut outside, &restored, "tests"), None);
            assert_eq!(
                restored.ran(),
                Vec::<String>::new(),
                "what was saved is read from what was saved"
            );
        },
    );
}

#[test]
fn a_key_touched_after_a_restore_runs_its_reader_and_no_other() {
    process::across_restart(
        "a_key_touched_after_a_restore_runs_its_reader_and_no_other",
        || {
            let (db, mut outside) = Db::open();
            SCOPE.with(|scope| {
                *scope.borrow_mut() = [("twice".to_owned(), 1), ("plain".to_owned(), 2)].into()
            });
            for name in ["twice", "plain", "tests"] {
                let _ = read_saved(&mut outside, &db, name);
            }
            save(&mut outside, db)
        },
        |saved: String| {
            let (mut restored, mut outside) = restore(&saved);
            SCOPE.with(|scope| {
                *scope.borrow_mut() = [("twice".to_owned(), 1), ("plain".to_owned(), 2)].into()
            });
            let _ = restored.ran();

            SCOPE.with(|scope| scope.borrow_mut().insert("tests".to_owned(), 3));
            restored.synthetic_write(&mut outside, salsa::Changeable::LOW);
            salsa::keyed::touch(&restored, saved_name_id(&mut outside, &restored, "tests"));
            let found: Vec<_> = ["twice", "plain", "tests"]
                .iter()
                .map(|name| read_saved(&mut outside, &restored, name))
                .collect();
            assert_eq!(found, [Some(1), Some(2), Some(3)]);
            assert_eq!(
                restored.ran(),
                ["tests"],
                "only the reader of the key that was touched runs"
            );
        },
    );
}

#[test]
fn a_reader_that_was_stale_when_the_state_was_saved_is_not_taken_as_current_after_the_restore() {
    process::across_restart(
        "a_reader_that_was_stale_when_the_state_was_saved_is_not_taken_as_current_after_the_restore",
        || {
            let (mut db, mut outside) = Db::open();
            SCOPE.with(|scope| *scope.borrow_mut() = [("twice".to_owned(), 1)].into());
            assert_eq!(read_saved(&mut outside, &db, "twice"), Some(1));
            assert_eq!(read_saved(&mut outside, &db, "tests"), None);

            // `tests` is added and its key touched, and nothing reads it before the state is saved.
            SCOPE.with(|scope| scope.borrow_mut().insert("tests".to_owned(), 3));
            db.synthetic_write(&mut outside, salsa::Changeable::LOW);
            salsa::keyed::touch(&db, saved_name_id(&mut outside, &db, "tests"));
            save(&mut outside, db)
        },
        |saved: String| {
            let (restored, mut outside) = restore(&saved);
            SCOPE.with(|scope| {
                *scope.borrow_mut() = [("twice".to_owned(), 1), ("tests".to_owned(), 3)].into()
            });
            assert_eq!(
                read_saved(&mut outside, &restored, "tests"),
                Some(3),
                "the reader of the key that changed does not answer from before"
            );
        },
    );
}

/// The key of a number: not a slot of anything, as the key of a kind that stands for something outside the database is
/// (a hash of it, say). This one's index is far past the last slot of the table.
fn far_key(n: u32) -> salsa::Id {
    salsa::Id::from_bits(1_500_000_001 + u64::from(n))
}

/// A reader of a key that is no slot, which is not saved: what reads it through is saved with the key as an edge of a set of
/// the edges it reaches.
#[salsa::tracked]
fn unsaved_far_lookup<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    name: salsa::Branded<'db, 'b, SavedName<'db>>,
) -> Result<Option<u32>, salsa::Stopped> {
    let text = SavedName::text_in(query.slotted(name), query);
    {
        let arg = scope_of(query, text);
        salsa::keyed::read(query, arg, far_key(0), Durability::LOW)
    };
    Ok(SCOPE.with(|scope| scope.borrow().get(text.as_str()).copied()))
}

#[salsa::tracked(persist)]
fn saved_far_lookup<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    name: salsa::Branded<'db, 'b, SavedName<'db>>,
) -> Result<Option<u32>, salsa::Stopped> {
    let text = SavedName::text_in(query.slotted(name), query);
    RAN.with(|ran| ran.borrow_mut().push(text.clone()));
    Ok(*unsaved_far_lookup::in_query(query, name)?)
}

/// What `saved_far_lookup` gives for the name.
fn far_lookup_of(outside: &mut salsa::Outside<Db>, db: &Db, text: &str) -> Option<u32> {
    outside
        .session(db, |session| {
            let name = SavedName::new_in(session, text.to_owned());
            *saved_far_lookup::in_session(session, name.key()).unwrap()
        })
        .unwrap()
}

/// Verifying what was saved checks each edge it reaches, one of them a key that is not a slot of any struct: it is checked by
/// what it holds, and what was verified is not run again.
#[test]
fn a_reader_of_a_key_that_is_no_slot_is_verified_after_a_restore_by_the_key_and_not_run_again() {
    process::across_restart(
        "a_reader_of_a_key_that_is_no_slot_is_verified_after_a_restore_by_the_key_and_not_run_again",
        || {
            let (db, mut outside) = Db::open();
            SCOPE.with(|scope| *scope.borrow_mut() = [("twice".to_owned(), 1)].into());
            assert_eq!(far_lookup_of(&mut outside, &db, "twice"), Some(1));
            save(&mut outside, db)
        },
        |saved: String| {
            let (mut restored, mut outside) = restore(&saved);
            SCOPE.with(|scope| *scope.borrow_mut() = [("twice".to_owned(), 1)].into());
            let _ = restored.ran();

            restored.synthetic_write(&mut outside, salsa::Changeable::LOW);
            assert_eq!(far_lookup_of(&mut outside, &restored, "twice"), Some(1));
            assert_eq!(restored.ran(), Vec::<String>::new());
        },
    );
}
