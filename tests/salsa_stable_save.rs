#![cfg(feature = "persistence")]

//! A state saved again after an unrelated change is the same, entry for entry, where nothing
//! changed. What a save writes about a memo, a slot or an input includes the revision it was last
//! verified, interned or changed at, which moves on with every revision: unless those are written
//! so that they do not, every save differs from the one before in every entry, and a save cannot
//! tell what changed (or write only that).

#[path = "common/process.rs"]
mod process;

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};

use salsa::{Database, Setter, Storage};

trait Needs:
    salsa::Database
    + salsa::Identity<Is = Db>
    + salsa::Has<Left>
    + salsa::Has<Right>
    + salsa::Has<Key<'static>>
    + salsa::Has<Part<'static>>
    + salsa::Has<from_left>
    + salsa::Has<from_right>
    + salsa::Has<parts>
    + salsa::Has<sized>
    + salsa::Has<keys>
{
}

impl Needs for Db {}

#[salsa::input(persist, singleton)]
struct Left {
    #[returns(copy)]
    value: usize,
}

#[salsa::input(persist, singleton)]
struct Right {
    #[returns(copy)]
    value: usize,
}

#[salsa::interned(persist)]
struct Key<'db> {
    n: usize,
}

/// Made by a query that is not saved, as a module is.
#[salsa::tracked(persist)]
struct Part<'db> {
    #[returns(copy)]
    name: usize,
    #[tracked]
    #[returns(copy)]
    size: usize,
}

#[salsa::db(jars(Left, Right, Key<'static>, Part<'static>, from_left, from_right, parts, sized, keys))]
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

static EXECUTED: AtomicUsize = AtomicUsize::new(0);

#[salsa::tracked(returns(ref), persist)]
fn from_left<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    key: salsa::Branded<'db, 'b, Key<'db>>,
) -> Result<String, salsa::Stopped> {
    EXECUTED.fetch_add(1, Ordering::SeqCst);
    Ok(format!(
        "{}:{}",
        Key::n_in(query.slotted(key), query),
        Left::value_in(Left::get_in(query).unwrap(), query)
    ))
}

#[salsa::tracked(returns(ref), persist)]
fn from_right<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    key: salsa::Branded<'db, 'b, Key<'db>>,
) -> Result<String, salsa::Stopped> {
    EXECUTED.fetch_add(1, Ordering::SeqCst);
    Ok(format!(
        "{}:{}",
        Key::n_in(query.slotted(key), query),
        Right::value_in(Right::get_in(query).unwrap(), query)
    ))
}

/// Not saved: makes the parts, reading only the left input.
#[salsa::tracked(returns(ref))]
fn parts<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
) -> Result<Vec<salsa::Detached<Part<'static>, Db>>, salsa::Stopped> {
    let left = Left::value_in(Left::get_in(query).unwrap(), query);
    Ok((0..4)
        .map(|n| {
            let made = Part::new_in(query, n, left + n).slotted().key();
            query.detach(made)
        })
        .collect())
}

/// Saved: reads a part's field, so it depends on the left input through a tracked struct.
#[salsa::tracked(persist, returns(copy))]
fn sized<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
) -> Result<usize, salsa::Stopped> {
    Ok(parts::in_query(query)?
        .iter()
        .map(|&part| {
            let part = query.attach::<Part<'static>>(part).unwrap();
            Part::size_in(query.slotted(part), query)
        })
        .sum())
}

const KEYS: usize = 10;

/// Not saved: interns the keys inside a query, as a query of rust-analyzer interns the ids it makes.
/// A value interned outside a query is immortal, so it is not what a run's interning looks like. The
/// query has no memo in a process that restored the state, so it runs again there and interns again.
#[salsa::tracked(returns(ref))]
fn keys<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
) -> Result<Vec<salsa::Detached<Key<'static>, Db>>, salsa::Stopped> {
    Ok((0..KEYS)
        .map(|n| {
            let made = Key::new_in(query, n).key();
            query.detach(made)
        })
        .collect())
}

/// What a query that takes no key gives, asked of a database.
macro_rules! ask {
    ($outside:expr, $db:expr, $query:ident) => {
        $outside
            .session($db, |session| $query::in_session(session).unwrap())
            .unwrap()
    };
}

/// A new singleton input, as the database holds it.
macro_rules! make {
    ($outside:expr, $db:expr, $input:ident, $value:expr) => {
        $outside
            .session($db, |session| {
                $input::new_in(session, $value).unwrap();
            })
            .unwrap()
    };
}

/// What `from_left` (or `from_right`) gives for the key at the place `keys` has it.
macro_rules! from_key {
    ($outside:expr, $db:expr, $query:ident, $at:expr) => {
        $outside
            .session($db, |session| {
                let detached = keys::in_session(session).unwrap()[$at];
                let key = session.attach::<Key<'static>>(detached).unwrap();
                $query::in_session(session, key).unwrap().clone()
            })
            .unwrap()
    };
}

fn populate(outside: &mut salsa::Outside<Db>, db: &Db) {
    outside
        .session(db, |session| {
            for &key in keys::in_session(session).unwrap() {
                let key = session.attach::<Key<'static>>(key).unwrap();
                from_left::in_session(session, key).unwrap();
                from_right::in_session(session, key).unwrap();
            }
            sized::in_session(session).unwrap();
        })
        .unwrap();
}

/// The state as text, for a restore, and as entries, for a comparison.
fn saved(
    outside: &mut salsa::Outside<Db>,
    db: &mut Db,
) -> (
    String,
    BTreeMap<String, BTreeMap<String, serde_json::Value>>,
) {
    salsa::PersistenceExt::verify_persisted_memos(db, outside);
    let text = serde_json::to_string(&salsa::PersistenceExt::as_serialize(db, outside))
        .expect("serializing");
    let entries = entries_of(&text);
    (text, entries)
}

fn entries_of(text: &str) -> BTreeMap<String, BTreeMap<String, serde_json::Value>> {
    let state: serde_json::Value = serde_json::from_str(text).expect("a state is json");
    let ingredients = match &state {
        serde_json::Value::Object(object) => object["ingredients"].clone(),
        serde_json::Value::Array(array) => array[2].clone(),
        other => panic!("a state is an object or an array: {other}"),
    };
    let serde_json::Value::Object(ingredients) = ingredients else {
        panic!("ingredients are a map");
    };
    ingredients
        .into_iter()
        .map(|(index, entries)| {
            let serde_json::Value::Object(entries) = entries else {
                panic!("an ingredient is a map");
            };
            (index, entries.into_iter().collect())
        })
        .collect()
}

fn restore_text(text: &str) -> (Db, salsa::Outside<Db>) {
    let (mut restored, mut outside) = Db::open();
    salsa::PersistenceExt::deserialize(
        &mut restored,
        &mut outside,
        &mut serde_json::Deserializer::from_str(text),
    )
    .unwrap_or_else(|error| panic!("deserializing: {error}"));
    (restored, outside)
}

/// The entries that differ between two saves, by ingredient and key.
fn differing(
    before: &BTreeMap<String, BTreeMap<String, serde_json::Value>>,
    after: &BTreeMap<String, BTreeMap<String, serde_json::Value>>,
) -> Vec<(String, String)> {
    let mut found = Vec::new();
    for (index, entries) in after {
        let old = before.get(index);
        for (key, value) in entries {
            if old.and_then(|old| old.get(key)) != Some(value) {
                found.push((index.clone(), key.clone()));
            }
        }
    }
    for (index, entries) in before {
        for key in entries.keys() {
            if after.get(index).and_then(|after| after.get(key)).is_none() {
                found.push((index.clone(), key.clone()));
            }
        }
    }
    found.sort();
    found
}

/// Writing the right input and reading everything again changes what depends on it: the input, and
/// the memos of the queries that read it. Every other entry, of every kind, is saved as it was.
/// The one `Right`, as the handle that a write takes.
fn right_of(outside: &mut salsa::Outside<Db>, db: &Db) -> salsa::Detached<Right, Db> {
    outside
        .session(db, |session| {
            session.detach(Right::get_in(session).unwrap().key())
        })
        .unwrap()
}

/// The one `Left`, as the handle that a write takes.
fn left_of(outside: &mut salsa::Outside<Db>, db: &Db) -> salsa::Detached<Left, Db> {
    outside
        .session(db, |session| {
            session.detach(Left::get_in(session).unwrap().key())
        })
        .unwrap()
}

#[test]
fn a_save_after_an_unrelated_write_differs_only_where_something_changed() {
    const TEST: &str = "a_save_after_an_unrelated_write_differs_only_where_something_changed";
    process::across_restart(
        TEST,
        || {
            let (mut db, mut outside) = Db::open();
            make!(outside, &db, Left, 1);
            make!(outside, &db, Right, 1);
            populate(&mut outside, &db);
            let (first_text, first) = saved(&mut outside, &mut db);

            (first_text, first)
        },
        |(first_text, first)| {
            let (mut restored, mut outside) = restore_text(&first_text);
            let hoisted0 = right_of(&mut outside, &restored);
            Right::set_value(&mut outside, hoisted0, &mut restored)
                .unwrap()
                .to(2);
            populate(&mut outside, &restored);
            let (_, second) = saved(&mut outside, &mut restored);

            // The right input's slot, and the memo of each `from_right`: nothing else.
            let changed = differing(&first, &second);
            assert_eq!(
                changed.len(),
                1 + KEYS,
                "only the right input and what read it differ: {changed:?}"
            );
        },
    );
}

/// A state saved without verifying its memos still says that they were not valid: a memo that an
/// input changed under is not taken to be current by the run that restores it.
#[test]
fn a_memo_that_was_not_verified_before_the_save_is_not_trusted_after_it() {
    const TEST: &str = "a_memo_that_was_not_verified_before_the_save_is_not_trusted_after_it";
    // Three processes: one saves; one restores that, changes an input, and saves without verifying; one restores that.
    process::across_restarts::<String>(TEST, 3, |stage, carried| match stage {
        0 => {
            let (mut db, mut outside) = Db::open();
            make!(outside, &db, Left, 1);
            make!(outside, &db, Right, 1);
            populate(&mut outside, &db);
            saved(&mut outside, &mut db).0
        }
        1 => {
            let (mut restored, mut outside) = restore_text(&carried.unwrap());
            let hoisted0 = left_of(&mut outside, &restored);
            Left::set_value(&mut outside, hoisted0, &mut restored)
                .unwrap()
                .to(2);
            // Saved without verifying: the memos that read the left input are out of date.
            serde_json::to_string(&salsa::PersistenceExt::as_serialize(
                &mut restored,
                &mut outside,
            ))
            .expect("serializing")
        }
        _ => {
            let stale_text = carried.unwrap();
            let (again, mut outside) = restore_text(&stale_text);
            let executed = EXECUTED.load(Ordering::SeqCst);
            let value = from_key!(outside, &again, from_left, 3);
            assert_eq!(value, "3:2", "the memo is out of date, and runs again");
            assert!(
                EXECUTED.load(Ordering::SeqCst) > executed,
                "it ran again, and was not taken as it was saved"
            );
            stale_text
        }
    });
}

/// A restored state is as sensitive to a change as the database it was saved from:
/// what read the input directly, through an interned key and through a tracked struct's field is
/// found out of date by the run that restored it, and runs again.
#[test]
fn a_change_after_a_restore_finds_what_depends_on_it_out_of_date() {
    const TEST: &str = "a_change_after_a_restore_finds_what_depends_on_it_out_of_date";
    process::across_restart(
        TEST,
        || {
            let (mut db, mut outside) = Db::open();
            make!(outside, &db, Left, 1);
            make!(outside, &db, Right, 1);
            populate(&mut outside, &db);
            let expected_before = ask!(outside, &db, sized);
            let (text, _) = saved(&mut outside, &mut db);

            (expected_before, text)
        },
        |(expected_before, text)| {
            let (mut restored, mut outside) = restore_text(&text);
            let hoisted0 = left_of(&mut outside, &restored);
            Left::set_value(&mut outside, hoisted0, &mut restored)
                .unwrap()
                .to(2);
            let executed = EXECUTED.load(Ordering::SeqCst);
            assert_eq!(
                from_key!(outside, &restored, from_left, 3),
                "3:2",
                "read through the input directly and an interned key"
            );
            assert!(
                EXECUTED.load(Ordering::SeqCst) > executed,
                "the memo was found out of date and ran again"
            );
            assert_eq!(
                from_key!(outside, &restored, from_right, 3),
                "3:1",
                "what did not read the left input is as it was"
            );
            // Through a tracked struct's field: the parts are made again from the new left input.
            assert_eq!(
                ask!(outside, &restored, sized),
                expected_before + 4,
                "read through a field of a tracked struct that the query made again"
            );
        },
    );
}
