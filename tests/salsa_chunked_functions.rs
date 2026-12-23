#![cfg(feature = "persistence")]

//! A tracked function's memos that were read after a restore, and did not change, are saved as the chunk the last state had.
//!
//! An incremental run reads nearly every memo it restored (the verification asks, and the queries that use them), and a one-token
//! edit changes a few. The record of that run showed 9,423 of 59,900 chunks taken from the last state without encoding them, and
//! the rest encoded again and found to be the bytes the last state had: about 14 s of the save. A memo that was only read is the
//! one the state held; the chunk it is in is not encoded again.

use salsa::{Database, Setter, Storage};

trait Needs:
    salsa::Database
    + salsa::Has<Source>
    + salsa::Has<Key<'static>>
    + salsa::Has<derived>
    + salsa::Has<keys>
{
}

impl Needs for Db {}

const KEYS: usize = 100;
const CHUNK: usize = 10;
/// The key whose memo reads the source, so that the change below runs this memo again and no other.
const CHANGING: usize = 7;

#[salsa::input(persist, singleton)]
struct Source {
    #[returns(copy)]
    value: usize,
}

#[salsa::interned(persist)]
struct Key<'db> {
    n: usize,
}

#[salsa::db(jars(Source, Key<'static>, derived, keys))]
#[derive(Clone, Default)]
struct Db {
    storage: Storage<Self>,
}

impl Database for Db {}

#[salsa::tracked(returns(ref), persist)]
fn derived<'db>(db: &'db impl Needs, key: Key<'db>) -> String {
    let n = *key.n(db);
    if n == CHANGING {
        format!("{n}:{}", Source::get(db).value(db))
    } else {
        format!("{n}:fixed")
    }
}

#[salsa::tracked(returns(ref))]
fn keys(db: &impl Needs) -> Vec<salsa::Detached<Key<'static>, _>> {
    salsa::with_query(db, |query| {
        { (0..KEYS).map(|n| Key::new(db, n)).collect::<Vec<_>>() }
            .into_iter()
            .map(|made| query.detach(query.adopt(made).unwrap()))
            .collect()
    })
    .unwrap()
}

/// Every memo asked for, as the queries of a run that uses what it restored do.
fn read_all(db: &Db) {
    for key in keys(db) {
        derived(db, key.to_db(db));
    }
}

/// The entries of a map in the order they were written: what a chunk is cut from.
struct Ordered(Vec<(String, serde_json::Value)>);

impl<'de> serde::Deserialize<'de> for Ordered {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Entries;
        impl<'de> serde::de::Visitor<'de> for Entries {
            type Value = Ordered;
            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("a map")
            }
            fn visit_map<M: serde::de::MapAccess<'de>>(
                self,
                mut map: M,
            ) -> Result<Ordered, M::Error> {
                let mut entries = Vec::new();
                while let Some(entry) = map.next_entry::<String, serde_json::Value>()? {
                    entries.push(entry);
                }
                Ok(Ordered(entries))
            }
        }
        deserializer.deserialize_map(Entries)
    }
}

struct Saved {
    header: String,
    segments: Vec<(salsa::Segment, String)>,
}

fn save(mut db: Db) -> Saved {
    let db = &mut db;
    salsa::PersistenceExt::verify_persisted_memos(db);
    let mut header = String::new();
    let mut segments = Vec::new();
    salsa::PersistenceExt::save_segments(
        db,
        &mut JsonSink {
            header: &mut header,
            segments: &mut segments,
            key: |segment| segment,
        },
    )
    .expect("the database is saved");
    Saved { header, segments }
}

fn restore(saved: &Saved) -> Db {
    let mut db = Db::default();
    let header: salsa::SegmentHeader =
        serde_json::from_str(&saved.header).expect("the header reads back");
    for (segment, text) in &saved.segments {
        salsa::PersistenceExt::restore_segment(
            &mut db,
            &header,
            segment.index,
            &mut serde_json::Deserializer::from_str(text),
        )
        .expect("the ingredient is restored");
    }
    salsa::PersistenceExt::finish_segments(&mut db, header);
    db
}

fn plan_of(entries: &Ordered) -> Vec<salsa::PlannedChunk> {
    entries
        .0
        .chunks(CHUNK)
        .map(|chunk| salsa::PlannedChunk {
            first_key: chunk[0].0.clone(),
            entries: chunk.len() as u64,
            keys: salsa::key_digest(chunk.iter().map(|(key, _)| key.as_str())),
        })
        .collect()
}

/// How the entries of `derived` were saved: how many are markers for a chunk of the last state, and how many are encoded.
fn markers_and_written(saved: &Saved) -> (usize, usize) {
    let (_, text) = saved
        .segments
        .iter()
        .find(|(segment, _)| segment.name.contains("derived"))
        .expect("the memos are saved");
    let entries: Ordered = serde_json::from_str(text).expect("the entries read back");
    let markers = entries
        .0
        .iter()
        .filter(|(key, _)| key.starts_with(salsa::REUSED_PREFIX))
        .count();
    (markers, entries.0.len() - markers - 2)
}

#[test]
fn memos_that_were_read_after_a_restore_and_did_not_change_are_not_encoded_again() {
    let db = Db::default();
    Source::new(&db, 1);
    read_all(&db);
    let first = save(db);
    let (segment, text) = first
        .segments
        .iter()
        .find(|(segment, _)| segment.name.contains("derived"))
        .expect("the memos are saved");
    let entries: Ordered = serde_json::from_str(text).expect("the entries read back");
    // Two entries of an ingredient are not memos: the edges the memos refer to, and the sets of them.
    assert_eq!(
        entries.0.len() - 2,
        KEYS,
        "not vacuous: every key has a memo"
    );
    let (index, plan) = (
        segment.index,
        plan_of(&Ordered(entries.0.into_iter().skip(2).collect())),
    );

    // Restored, the source written, and every memo asked for: the one that reads the source runs again, and the rest are verified.
    let mut restored = restore(&first);
    Source::get(&restored).set_value(&mut restored).to(2);
    read_all(&restored);
    salsa::PersistenceExt::set_chunk_plan(&mut restored, vec![(index, plan)]);
    let second = save(restored);

    assert_eq!(
        markers_and_written(&second),
        (KEYS / CHUNK - 1, CHUNK),
        "the nine chunks none of whose memos changed are markers, and the chunk with the memo that ran again is encoded"
    );
}

/// What the flatten says of the memos a save did not take as they were: 84% of the chunks of an incremental run of cordial were encoded
/// again and found to be the bytes the last state had. A memo that ran again holds its value in memory, and a memo only read does not.
#[test]
fn the_flatten_says_how_many_memos_were_not_as_the_state_had_them_and_why() {
    use std::sync::{Arc, Mutex};
    use tracing_subscriber::layer::SubscriberExt as _;

    #[derive(Default, Clone)]
    struct Counts(Arc<Mutex<std::collections::HashMap<String, u64>>>);
    impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for Counts {
        fn on_event(
            &self,
            event: &tracing::Event<'_>,
            _: tracing_subscriber::layer::Context<'_, S>,
        ) {
            if event.metadata().target() != "salsa::persistence" {
                return;
            }
            struct Fields(Vec<(&'static str, u64)>, bool);
            impl tracing::field::Visit for Fields {
                fn record_u64(&mut self, field: &tracing::field::Field, value: u64) {
                    self.0.push((field.name(), value));
                }
                fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
                    if field.name() == "ingredient" && value == "derived" {
                        self.1 = true;
                    }
                }
                fn record_debug(&mut self, _: &tracing::field::Field, _: &dyn std::fmt::Debug) {}
            }
            let mut fields = Fields(Vec::new(), false);
            event.record(&mut fields);
            if fields.1
                && let Ok(mut all) = self.0.lock()
            {
                for (name, value) in fields.0 {
                    all.insert(name.to_owned(), value);
                }
            }
        }
    }

    let counts = Counts::default();
    let subscriber = tracing_subscriber::registry().with(counts.clone());
    tracing::subscriber::with_default(subscriber, || {
        let db = Db::default();
        Source::new(&db, 1);
        read_all(&db);
        let first = save(db);
        let (segment, text) = first
            .segments
            .iter()
            .find(|(segment, _)| segment.name.contains("derived"))
            .expect("the memos are saved");
        let entries: Ordered = serde_json::from_str(text).expect("the entries read back");
        let plan = plan_of(&Ordered(entries.0.into_iter().skip(2).collect()));
        let index = segment.index;
        let mut restored = restore(&first);
        Source::get(&restored).set_value(&mut restored).to(2);
        read_all(&restored);
        salsa::PersistenceExt::set_chunk_plan(&mut restored, vec![(index, plan)]);
        save(restored);
    });
    let seen = counts.0.lock().expect("a lock").clone();
    assert_eq!(seen.get("memos").copied(), Some(KEYS as u64), "{seen:?}");
    assert_eq!(
        seen.get("clean_memos").copied(),
        Some(KEYS as u64 - 1),
        "all but the one that ran again are as the state had them: {seen:?}"
    );
    assert_eq!(
        seen.get("not_clean_in_memory").copied(),
        Some(1),
        "the one that ran again holds its value: {seen:?}"
    );
    assert_eq!(seen.get("not_clean_other").copied(), Some(0), "{seen:?}");
}

/// Collects the header and each ingredient as JSON text.
struct JsonSink<'a, K> {
    header: &'a mut String,
    segments: &'a mut Vec<(K, String)>,
    key: fn(salsa::Segment) -> K,
}

impl<K> salsa::SegmentSink for JsonSink<'_, K> {
    type Error = serde_json::Error;

    fn header<T: serde::Serialize>(&mut self, part: &T) -> Result<(), Self::Error> {
        *self.header = serde_json::to_string(part)?;
        Ok(())
    }

    fn segment<T: serde::Serialize>(
        &mut self,
        segment: salsa::Segment,
        part: &T,
    ) -> Result<(), Self::Error> {
        self.segments
            .push(((self.key)(segment), serde_json::to_string(part)?));
        Ok(())
    }
}
