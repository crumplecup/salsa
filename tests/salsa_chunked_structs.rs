#![cfg(feature = "persistence")]

//! A tracked struct that nothing changed since a restore is saved as the chunk the last state had, and not encoded again.
//!
//! The saved state cuts an ingredient into chunks, and says how (`set_chunk_plan`). A run of entries that is exactly a chunk, with
//! every struct in it as the restore left it, is one marker entry (`REUSED_PREFIX`), and the tool takes the chunk from the
//! last state. A tracked function does this; a tracked struct was encoded whole whenever any one of its values changed, which is
//! every module cell of every crate when a flip changes one.

use salsa::{Database, Setter, Storage};

trait Needs:
    salsa::Database + salsa::Has<Source> + salsa::Has<Cell<'static>> + salsa::Has<cells>
{
}

impl Needs for Db {}

const STRUCTS: usize = 100;
const CHUNK: usize = 10;
/// The struct whose field depends on the source, so that the change below changes this one and no other.
const CHANGING: usize = 7;

#[salsa::input(persist, singleton)]
struct Source {
    #[returns(copy)]
    value: usize,
}

#[salsa::tracked(persist)]
struct Cell<'db> {
    #[returns(copy)]
    name: usize,
    #[tracked]
    #[returns(copy)]
    size: usize,
}

#[salsa::db(jars(Source, Cell<'static>, cells))]
#[derive(Clone, Default)]
struct Db {
    storage: Storage<Self>,
}

impl Database for Db {}

#[salsa::tracked(returns(ref))]
fn cells(db: &impl Needs) -> Vec<salsa::Detached<Cell<'static>, _>> {
    salsa::with_query(db, |query| {
        {
            let source = Source::get(db).value(db);
            (0..STRUCTS)
                .map(|name| Cell::new(db, name, if name == CHANGING { source } else { 0 }))
                .collect::<Vec<_>>()
        }
        .into_iter()
        .map(|made| query.detach(query.adopt(made).unwrap()))
        .collect()
    })
    .unwrap()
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

/// A save, as the tool sees it: the header, and each ingredient's entries as text, in order.
struct Saved {
    header: String,
    segments: Vec<(salsa::Segment, String)>,
}

fn save(mut db: Db) -> Saved {
    let db = &mut db;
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

/// How the last state cut the ingredient: chunks of `CHUNK` entries, as the tool cuts them.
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

#[test]
fn a_run_of_structs_that_is_a_chunk_of_the_last_state_and_unchanged_is_not_encoded_again() {
    let db = Db::default();
    Source::new(&db, 1);
    cells(&db);
    let first = save(db);
    let (segment, text) = first
        .segments
        .iter()
        .find(|(segment, _)| segment.name == "Cell")
        .expect("the structs are saved");
    let entries: Ordered = serde_json::from_str(text).expect("the entries read back");
    assert_eq!(
        entries.0.len(),
        STRUCTS,
        "not vacuous: every struct is an entry"
    );
    let (index, plan) = (segment.index, plan_of(&entries));

    // Restored, and one struct changed: the source it reads is written, and what makes the structs runs again.
    let mut restored = restore(&first);
    Source::get(&restored).set_value(&mut restored).to(2);
    cells(&restored);
    salsa::PersistenceExt::set_chunk_plan(&mut restored, vec![(index, plan.clone())]);
    let second = save(restored);
    let (_, text) = second
        .segments
        .iter()
        .find(|(segment, _)| segment.name == "Cell")
        .expect("the structs are saved again");
    let entries: Ordered = serde_json::from_str(text).expect("the entries read back");

    let reused = entries
        .0
        .iter()
        .filter(|(key, _)| key.starts_with(salsa::REUSED_PREFIX))
        .count();
    let written = entries.0.len() - reused;
    assert_eq!(
        (reused, written),
        (STRUCTS / CHUNK - 1, CHUNK),
        "the nine chunks no struct of which changed are markers, and the one that has the changed struct is encoded: {:?}",
        entries
            .0
            .iter()
            .map(|(key, _)| key.as_str())
            .collect::<Vec<_>>()
    );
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
