#![cfg(feature = "persistence")]

//! Query-value eviction preserves other caches and persisted state. These small Salsa
//! fixtures check cache behavior; memo counts are not measurements of heap ownership.

#[path = "common/process.rs"]
mod process;

use std::sync::atomic::{AtomicUsize, Ordering};

use salsa::{Database, Storage};

trait Needs:
    salsa::Database
    + salsa::Identity<Is = Db>
    + salsa::Has<Source>
    + salsa::Has<Key<'static>>
    + salsa::Has<described>
    + salsa::Has<plain>
{
}

impl Needs for Db {}

#[salsa::input(persist, singleton)]
struct Source {
    #[returns(copy)]
    value: usize,
}

#[salsa::interned(persist)]
struct Key<'db> {
    n: usize,
}

#[salsa::db(jars(Source, Key<'static>, described, plain))]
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

// Counter assertions must not observe another fixture running concurrently.
static FIXTURE: std::sync::Mutex<()> = std::sync::Mutex::new(());

static DESCRIBED: AtomicUsize = AtomicUsize::new(0);
static PLAIN: AtomicUsize = AtomicUsize::new(0);
static DECODED: AtomicUsize = AtomicUsize::new(0);

/// A value that says when it is decoded.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct Counted(String);

impl serde::Serialize for Counted {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.0)
    }
}

impl<'de> serde::Deserialize<'de> for Counted {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        DECODED.fetch_add(1, Ordering::SeqCst);
        String::deserialize(deserializer).map(Counted)
    }
}

/// A persisted query.
#[salsa::tracked(returns(ref), persist)]
fn described<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    key: salsa::Branded<'db, 'b, Key<'db>>,
) -> Result<Counted, salsa::Stopped> {
    DESCRIBED.fetch_add(1, Ordering::SeqCst);
    let value = Source::value_in(Source::get_in(query).unwrap(), query);
    Ok(Counted(format!(
        "{}:{}",
        Key::n_in(query.slotted(key), query),
        value
    )))
}

/// A query that is not persisted.
#[salsa::tracked(returns(copy))]
fn plain<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    key: salsa::Branded<'db, 'b, Key<'db>>,
) -> Result<usize, salsa::Stopped> {
    PLAIN.fetch_add(1, Ordering::SeqCst);
    Ok(*Key::n_in(query.slotted(key), query)
        + Source::value_in(Source::get_in(query).unwrap(), query))
}

/// A new source, as the database holds it.
fn new_source(outside: &mut salsa::Outside<Db>, db: &Db, value: usize) {
    outside
        .session(db, |session| {
            Source::new_in(session, value).unwrap();
        })
        .unwrap();
}

/// What `described` gives for the key of the number, which is interned if it is not.
fn described_of(outside: &mut salsa::Outside<Db>, db: &Db, n: usize) {
    outside
        .session(db, |session| {
            let _ = {
                let arg = Key::new_in(session, n).key();
                described::in_session(session, arg)
            }
            .unwrap();
        })
        .unwrap();
}

/// What `plain` gives for the key of the number, which is interned if it is not.
fn plain_of(outside: &mut salsa::Outside<Db>, db: &Db, n: usize) {
    outside
        .session(db, |session| {
            let _ = {
                let arg = Key::new_in(session, n).key();
                plain::in_session(session, arg)
            }
            .unwrap();
        })
        .unwrap();
}

const DESCRIBED_KEYS: usize = 10;
const PLAIN_KEYS: usize = 7;

fn read(outside: &mut salsa::Outside<Db>, db: &Db) {
    for n in 0..DESCRIBED_KEYS {
        described_of(outside, db, n);
    }
    for n in 0..PLAIN_KEYS {
        plain_of(outside, db, 100 + n);
    }
}

/// How many memos of each query hold a value in memory, and the drop of the queries `only` names.
fn held(
    outside: &mut salsa::Outside<Db>,
    db: &mut Db,
    drop: bool,
    only: &[&str],
) -> Vec<(&'static str, u64)> {
    let mut found = Vec::new();
    db.values_in_memory(outside, drop, true, only, &mut |query, count| {
        found.push((query, count))
    });
    found
}

fn count(found: &[(&str, u64)], query: &str) -> u64 {
    found
        .iter()
        .find(|(name, _)| *name == query)
        .map_or(0, |(_, count)| *count)
}

/// Inspecting cache contents drops nothing.
#[test]
fn what_is_held_is_counted_by_query() {
    let _fixture = FIXTURE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let (mut db, mut outside) = Db::open();
    new_source(&mut outside, &db, 1);
    read(&mut outside, &db);
    let found = held(&mut outside, &mut db, false, &[]);
    assert_eq!(count(&found, "described"), DESCRIBED_KEYS as u64);
    assert_eq!(count(&found, "plain"), PLAIN_KEYS as u64);
    let again = held(&mut outside, &mut db, false, &[]);
    assert_eq!(found, again, "counting is not dropping");
}

/// Dropping one query's values leaves the others, and the dropped are computed again on a read.
#[test]
fn one_query_is_dropped_at_a_time_and_computed_again_when_read() {
    let _fixture = FIXTURE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let (mut db, mut outside) = Db::open();
    new_source(&mut outside, &db, 1);
    read(&mut outside, &db);

    let dropped = held(&mut outside, &mut db, true, &["described"]);
    assert_eq!(dropped, vec![("described", DESCRIBED_KEYS as u64)]);
    let left = held(&mut outside, &mut db, false, &[]);
    assert_eq!(count(&left, "described"), 0, "its values are gone");
    assert_eq!(
        count(&left, "plain"),
        PLAIN_KEYS as u64,
        "and the other query's are not"
    );

    let (described_before, plain_before) = (
        DESCRIBED.load(Ordering::SeqCst),
        PLAIN.load(Ordering::SeqCst),
    );
    read(&mut outside, &db);
    assert_eq!(
        DESCRIBED.load(Ordering::SeqCst) - described_before,
        DESCRIBED_KEYS,
        "what was dropped is computed again"
    );
    assert_eq!(
        PLAIN.load(Ordering::SeqCst) - plain_before,
        0,
        "and what was not is not"
    );
}

/// What a restored memo holds as a value is what was decoded: dropping it decodes it again, and
/// computes nothing, since the bytes are still held.
#[test]
fn a_restored_memo_decodes_again_after_a_drop_and_computes_nothing() {
    const TEST: &str = "a_restored_memo_decodes_again_after_a_drop_and_computes_nothing";
    process::across_restart(
        TEST,
        || {
            let _fixture = FIXTURE
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let (mut db, mut outside) = Db::open();
            new_source(&mut outside, &db, 1);
            read(&mut outside, &db);

            serde_json::to_string(&salsa::PersistenceExt::as_serialize(&mut db, &mut outside))
                .unwrap_or_else(|error| panic!("serializing: {error}"))
        },
        |saved| {
            let (mut restored, mut outside) = Db::open();
            salsa::PersistenceExt::deserialize(
                &mut restored,
                &mut outside,
                &mut serde_json::Deserializer::from_str(&saved),
            )
            .unwrap_or_else(|error| panic!("deserializing: {error}"));

            assert_eq!(
                count(&held(&mut outside, &mut restored, false, &[]), "described"),
                0,
                "nothing restored has been decoded"
            );
            let (described_before, decoded_before) = (
                DESCRIBED.load(Ordering::SeqCst),
                DECODED.load(Ordering::SeqCst),
            );
            read(&mut outside, &restored);
            assert_eq!(
                DECODED.load(Ordering::SeqCst) - decoded_before,
                DESCRIBED_KEYS
            );
            assert_eq!(
                count(&held(&mut outside, &mut restored, false, &[]), "described"),
                DESCRIBED_KEYS as u64
            );

            held(&mut outside, &mut restored, true, &["described"]);
            assert_eq!(
                count(&held(&mut outside, &mut restored, false, &[]), "described"),
                0
            );
            read(&mut outside, &restored);
            assert_eq!(
                DECODED.load(Ordering::SeqCst) - decoded_before,
                2 * DESCRIBED_KEYS,
                "decoded again"
            );
            assert_eq!(
                DESCRIBED.load(Ordering::SeqCst) - described_before,
                0,
                "and nothing was computed"
            );
        },
    );
}

/// What is dropped between phases of a run is what a query computes again and a saved state does
/// not hold: a persisted memo with no value would be missing from the state the run saves.
#[test]
fn the_regenerable_values_are_dropped_and_the_persisted_ones_are_kept_for_the_saved_state() {
    const TEST: &str =
        "the_regenerable_values_are_dropped_and_the_persisted_ones_are_kept_for_the_saved_state";
    process::across_restart(
        TEST,
        || {
            let _fixture = FIXTURE
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let (mut db, mut outside) = Db::open();
            new_source(&mut outside, &db, 1);
            read(&mut outside, &db);

            assert_eq!(
                db.drop_regenerable_values(&mut outside),
                PLAIN_KEYS as u64,
                "only the query that is not persisted was dropped"
            );
            let left = held(&mut outside, &mut db, false, &[]);
            assert_eq!(count(&left, "plain"), 0);
            assert_eq!(
                count(&left, "described"),
                DESCRIBED_KEYS as u64,
                "the persisted values stay"
            );

            // The state saved now has every persisted memo, and a restore computes none of them again.

            serde_json::to_string(&salsa::PersistenceExt::as_serialize(&mut db, &mut outside))
                .unwrap_or_else(|error| panic!("serializing: {error}"))
        },
        |saved| {
            let (mut restored, mut outside) = Db::open();
            salsa::PersistenceExt::deserialize(
                &mut restored,
                &mut outside,
                &mut serde_json::Deserializer::from_str(&saved),
            )
            .unwrap_or_else(|error| panic!("deserializing: {error}"));
            let before = DESCRIBED.load(Ordering::SeqCst);
            for n in 0..DESCRIBED_KEYS {
                described_of(&mut outside, &restored, n);
            }
            assert_eq!(
                DESCRIBED.load(Ordering::SeqCst) - before,
                0,
                "the persisted memos were in the state"
            );
        },
    );
}
