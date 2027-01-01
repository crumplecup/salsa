#![cfg(feature = "persistence")]

//! A value that is loaded is given the evidence of a restore by the reader it is loaded with; there is no other way to load one.

#[path = "common/process.rs"]
mod process;

use salsa::rows::{RowReader, RowWriter};
use salsa::{Database, Persist, Storage};
use serde::Deserialize as _;

trait Needs: salsa::Database + salsa::Has<Keyed<'static>> + salsa::Has<held> {}

impl Needs for Db {}

/// A value that can be loaded only with a reader: its load takes the evidence from it.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct Held(u32);

impl Persist for Held {
    fn held<H: salsa::Holds>(&self, _: &mut H) {}

    fn save<S: serde::Serializer>(
        &self,
        _: &RowWriter<'_>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        serde::Serialize::serialize(&self.0, serializer)
    }

    fn load<'de, D: serde::Deserializer<'de>>(
        rows: &RowReader<'_>,
        deserializer: D,
    ) -> Result<Self, D::Error> {
        let number = u32::deserialize(deserializer)?;
        let _evidence: salsa::Restoring = rows.evidence();
        Ok(Held(number))
    }
}

static RUNS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

#[salsa::tracked(persist, returns(clone))]
fn held<'db, 'b>(
    _query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
) -> Result<Held, salsa::Stopped> {
    RUNS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    Ok(Held(7))
}

#[salsa::db(jars(Keyed<'static>, held))]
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

/// What the query gives, in a session of the database.
fn held_in(outside: &mut salsa::Outside<Db>, db: &Db) -> Held {
    outside
        .session(db, |session| held::in_session(session).unwrap())
        .unwrap()
}

#[test]
fn the_evidence_is_given_by_the_reader_a_memo_is_decoded_with() {
    const TEST: &str = "the_evidence_is_given_by_the_reader_a_memo_is_decoded_with";
    process::across_restart(
        TEST,
        || {
            let (mut db, mut outside) = Db::open();
            assert_eq!(held_in(&mut outside, &db), Held(7));

            serde_json::to_string(&salsa::PersistenceExt::as_serialize(&mut db, &mut outside))
                .unwrap()
        },
        |serialized| {
            let (mut restored, mut outside) = Db::open();
            salsa::PersistenceExt::deserialize(
                &mut restored,
                &mut outside,
                &mut serde_json::Deserializer::from_str(&serialized),
            )
            .unwrap();
            // Decoding is lazy: the first read decodes, and must have been given the evidence, or it is an error.
            assert_eq!(held_in(&mut outside, &restored), Held(7));
            assert_eq!(
                RUNS.load(std::sync::atomic::Ordering::Relaxed),
                0,
                "the memo was decoded, and this process never ran it"
            );
        },
    );
}

/// The same, as a field of an interned value, which is decoded when the database is.
#[salsa::interned(persist)]
struct Keyed<'db> {
    held: Held,
}

#[test]
fn the_evidence_is_given_by_the_reader_the_fields_of_an_interned_value_are_decoded_with() {
    const TEST: &str =
        "the_evidence_is_given_by_the_reader_the_fields_of_an_interned_value_are_decoded_with";
    process::across_restart(
        TEST,
        || {
            let (mut db, mut outside) = Db::open();
            outside
                .session(&db, |session| {
                    Keyed::new_in(session, Held(9));
                })
                .unwrap();

            serde_json::to_string(&salsa::PersistenceExt::as_serialize(&mut db, &mut outside))
                .unwrap()
        },
        |serialized| {
            let (mut restored, mut outside) = Db::open();
            salsa::PersistenceExt::deserialize(
                &mut restored,
                &mut outside,
                &mut serde_json::Deserializer::from_str(&serialized),
            )
            .unwrap();
        },
    );
}
