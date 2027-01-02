#![cfg(feature = "persistence")]

//! A restored memo keeps its value as the bytes it was saved as until a query reads it: restoring
//! decodes nothing, and what is saved again without having been read is saved as the bytes it was.

#[path = "common/process.rs"]
mod process;

use std::sync::atomic::{AtomicUsize, Ordering};

use salsa::{Database, Setter, Storage};

trait Needs:
    salsa::Database
    + salsa::Identity<Is = Db>
    + salsa::Has<Source>
    + salsa::Has<Key<'static>>
    + salsa::Has<described>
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

#[salsa::db(jars(Source, Key<'static>, described))]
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

static DECODED: AtomicUsize = AtomicUsize::new(0);
static ENCODED: AtomicUsize = AtomicUsize::new(0);
static EXECUTED: AtomicUsize = AtomicUsize::new(0);

/// A value that says when it is encoded and when it is decoded.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct Counted(String);

impl serde::Serialize for Counted {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        ENCODED.fetch_add(1, Ordering::SeqCst);
        serializer.serialize_str(&self.0)
    }
}

impl<'de> serde::Deserialize<'de> for Counted {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        DECODED.fetch_add(1, Ordering::SeqCst);
        String::deserialize(deserializer).map(Counted)
    }
}

#[salsa::tracked(returns(ref), persist)]
fn described<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    key: salsa::Branded<'db, 'b, Key<'db>>,
) -> Result<Counted, salsa::Stopped> {
    EXECUTED.fetch_add(1, Ordering::SeqCst);
    let value = Source::value_in(Source::get_in(query).unwrap(), query);
    Ok(Counted(format!(
        "{}:{}",
        Key::n_in(query.slotted(key), query),
        value
    )))
}

/// A new source, as the database holds it.
fn new_source(outside: &mut salsa::Outside<Db>, db: &Db, value: usize) {
    outside
        .session(db, |session| {
            Source::new_in(session, value).unwrap();
        })
        .unwrap();
}

const KEYS: usize = 25;

fn read(outside: &mut salsa::Outside<Db>, db: &Db, count: usize) -> Vec<String> {
    (0..count)
        .map(|n| {
            outside
                .session(db, |session| {
                    {
                        let arg = Key::new_in(session, n).key();
                        described::in_session(session, arg)
                    }
                    .unwrap()
                    .0
                    .clone()
                })
                .unwrap()
        })
        .collect()
}

fn save(outside: &mut salsa::Outside<Db>, mut db: Db) -> String {
    let db = &mut db;
    serde_json::to_string(&salsa::PersistenceExt::as_serialize(db, outside))
        .unwrap_or_else(|error| panic!("serializing: {error}"))
}

fn restore(saved: &str) -> (Db, salsa::Outside<Db>) {
    let (mut restored, mut outside) = Db::open();
    salsa::PersistenceExt::deserialize(
        &mut restored,
        &mut outside,
        &mut serde_json::Deserializer::from_str(saved),
    )
    .unwrap_or_else(|error| panic!("deserializing: {error}"));
    (restored, outside)
}

/// Everything a test needs to know of one save, restore, read, save again.
#[derive(serde::Serialize, serde::Deserialize)]
struct Run {
    /// Values decoded by the restore itself.
    decoded_by_restore: usize,
    /// Values decoded after reading `read_count` of them.
    decoded_after_reading: usize,
    /// Values encoded by saving the restored database again.
    encoded_by_second_save: usize,
    /// How many queries ran again.
    executed: usize,
    values: Vec<String>,
    second: String,
    first: String,
}

fn run(test: &str, read_count: usize) -> Run {
    // The first process saves; the second restores that, reads, and saves again.
    process::across_restart(
        test,
        || {
            let (db, mut outside) = Db::open();
            new_source(&mut outside, &db, 1);
            read(&mut outside, &db, KEYS);
            save(&mut outside, db)
        },
        |first: String| {
            let (decoded, executed) = (
                DECODED.load(Ordering::SeqCst),
                EXECUTED.load(Ordering::SeqCst),
            );
            let (restored, mut outside) = restore(&first);
            let decoded_by_restore = DECODED.load(Ordering::SeqCst) - decoded;
            let values = read(&mut outside, &restored, read_count);
            let decoded_after_reading = DECODED.load(Ordering::SeqCst) - decoded;
            let encoded = ENCODED.load(Ordering::SeqCst);
            let second = save(&mut outside, restored);
            Run {
                decoded_by_restore,
                decoded_after_reading,
                encoded_by_second_save: ENCODED.load(Ordering::SeqCst) - encoded,
                executed: EXECUTED.load(Ordering::SeqCst) - executed,
                values,
                second,
                first,
            }
        },
    )
}

/// Restoring decodes no value; a value is decoded when a query reads it, and no query runs again.
/// The one `Source`, as the handle that a write takes.
fn source(outside: &mut salsa::Outside<Db>, db: &Db) -> salsa::Detached<Source, Db> {
    outside
        .session(db, |session| {
            session.detach(Source::get_in(session).unwrap().key())
        })
        .unwrap()
}

#[test]
fn a_restore_decodes_nothing_and_a_read_decodes_what_it_reads() {
    let run = run(
        "a_restore_decodes_nothing_and_a_read_decodes_what_it_reads",
        5,
    );
    assert_eq!(run.decoded_by_restore, 0, "restoring decoded values");
    assert_eq!(run.decoded_after_reading, 5, "only what was read");
    assert_eq!(run.executed, 0, "no query ran again");
    assert_eq!(run.values[3], "3:1");
}

/// A restored value is saved again as the bytes it was, read or not: it cannot have changed, so
/// nothing is encoded, and the same state comes out.
#[test]
fn a_restored_value_is_saved_again_as_the_bytes_it_was() {
    let run = run("a_restored_value_is_saved_again_as_the_bytes_it_was", 5);
    assert_eq!(
        run.encoded_by_second_save, 0,
        "no value is encoded again, those that were read included"
    );
    assert_eq!(run.second, run.first, "and the state is the same");
}

/// An edit reaches a memo whose value was never decoded.
#[test]
fn an_edit_reaches_a_value_that_was_never_decoded() {
    process::across_restart(
        "an_edit_reaches_a_value_that_was_never_decoded",
        || {
            let (db, mut outside) = Db::open();
            new_source(&mut outside, &db, 1);
            read(&mut outside, &db, KEYS);
            save(&mut outside, db)
        },
        |saved: String| {
            let (mut restored, mut outside) = restore(&saved);
            let before = EXECUTED.load(Ordering::SeqCst);
            let hoisted0 = source(&mut outside, &restored);
            Source::set_value(&mut outside, hoisted0, &mut restored)
                .unwrap()
                .to(2);
            assert_eq!(
                read(&mut outside, &restored, 3)[1],
                "1:2",
                "the edit reached the saved memo"
            );
            assert_eq!(
                EXECUTED.load(Ordering::SeqCst) - before,
                3,
                "and only what was read ran"
            );
        },
    );
}

/// Reader-backed map keys do not force lazy memo values to decode or queries to run.
#[test]
fn a_streaming_restore_keeps_values_lazy_and_the_saved_bytes_unchanged() {
    const TEST: &str = "a_streaming_restore_keeps_values_lazy_and_the_saved_bytes_unchanged";
    process::across_restart(
        TEST,
        || {
            let (mut db, mut outside) = Db::open();
            new_source(&mut outside, &db, 1);
            read(&mut outside, &db, KEYS);

            rmp_serde::to_vec(&salsa::PersistenceExt::as_serialize(&mut db, &mut outside))
                .unwrap_or_else(|error| panic!("serializing: {error}"))
        },
        |saved| {
            let decoded = DECODED.load(Ordering::SeqCst);
            let executed = EXECUTED.load(Ordering::SeqCst);
            let encoded = ENCODED.load(Ordering::SeqCst);
            let (mut restored, mut outside) = Db::open();
            let reader = std::io::BufReader::with_capacity(7, saved.as_slice());
            salsa::PersistenceExt::deserialize(
                &mut restored,
                &mut outside,
                &mut rmp_serde::Deserializer::new(reader),
            )
            .unwrap_or_else(|error| panic!("deserializing from reader: {error}"));
            assert_eq!(DECODED.load(Ordering::SeqCst), decoded);
            assert_eq!(EXECUTED.load(Ordering::SeqCst), executed);

            assert_eq!(read(&mut outside, &restored, 5)[3], "3:1");
            assert_eq!(DECODED.load(Ordering::SeqCst) - decoded, 5);
            assert_eq!(EXECUTED.load(Ordering::SeqCst), executed);
            let again = rmp_serde::to_vec(&salsa::PersistenceExt::as_serialize(
                &mut restored,
                &mut outside,
            ))
            .unwrap_or_else(|error| panic!("serializing again: {error}"));
            assert_eq!(ENCODED.load(Ordering::SeqCst), encoded);
            assert_eq!(again, saved);

            let hoisted0 = source(&mut outside, &restored);
            Source::set_value(&mut outside, hoisted0, &mut restored)
                .unwrap()
                .to(2);
            assert_eq!(read(&mut outside, &restored, 3)[1], "1:2");
            assert_eq!(EXECUTED.load(Ordering::SeqCst) - executed, 3);
        },
    );
}
