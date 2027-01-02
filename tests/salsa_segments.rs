#![cfg(feature = "persistence")]

//! A state saved as segments, a header and one serialization per ingredient, restores to the same
//! database as one saved whole, and a state saved again from the restore is the same bytes: what a
//! save writes about an ingredient depends on the ingredient and not on the others.

#[path = "common/process.rs"]
mod process;

use std::sync::atomic::{AtomicUsize, Ordering};

use salsa::{Database, Setter, Storage};

trait Needs:
    salsa::Database
    + salsa::Identity<Is = Db>
    + salsa::Has<Source>
    + salsa::Has<Key<'static>>
    + salsa::Has<derived>
    + salsa::Has<keys>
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

#[salsa::db(jars(Source, Key<'static>, derived, keys))]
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
fn derived<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    key: salsa::Branded<'db, 'b, Key<'db>>,
) -> Result<String, salsa::Stopped> {
    EXECUTED.fetch_add(1, Ordering::SeqCst);
    let source = Source::get_in(query).unwrap();
    Ok(format!(
        "{}:{}",
        Key::n_in(query.slotted(key), query),
        Source::value_in(source, query)
    ))
}

#[salsa::tracked(returns(ref))]
fn keys<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
) -> Result<Vec<salsa::Detached<Key<'static>, Db>>, salsa::Stopped> {
    Ok((0..5)
        .map(|n| Key::new_in(query, n))
        .collect::<Vec<_>>()
        .into_iter()
        .map(|made| query.detach(made.key()))
        .collect())
}

fn populate(outside: &mut salsa::Outside<Db>, db: &Db) {
    outside
        .session(db, |session| {
            for key in keys::in_session(session).unwrap() {
                derived::in_session(session, session.attach::<Key<'static>>(*key).unwrap())
                    .unwrap();
            }
        })
        .unwrap();
}

/// What `derived` gives for the key that `keys` has at the position.
fn derived_of(outside: &mut salsa::Outside<Db>, db: &Db, position: usize) -> String {
    outside
        .session(db, |session| {
            let key = keys::in_session(session).unwrap()[position];
            derived::in_session(session, session.attach::<Key<'static>>(key).unwrap())
                .unwrap()
                .clone()
        })
        .unwrap()
}

/// A database with the source, and what is derived of the keys.
fn populated() -> (Db, salsa::Outside<Db>) {
    let (db, mut outside) = Db::open();
    outside
        .session(&db, |session| {
            Source::new_in(session, 1).unwrap();
        })
        .unwrap();
    populate(&mut outside, &db);
    (db, outside)
}

/// The header and each ingredient, as the bytes a file would hold.
#[derive(serde::Serialize, serde::Deserialize)]
struct Saved {
    header: Vec<u8>,
    segments: Vec<(u32, String, Vec<u8>)>,
}

fn save(outside: &mut salsa::Outside<Db>, mut db: Db) -> Saved {
    let db = &mut db;
    salsa::PersistenceExt::verify_persisted_memos(db, outside);
    let mut header = Vec::new();
    let mut segments = Vec::new();
    salsa::PersistenceExt::save_segments(
        db,
        outside,
        &mut NamedSink {
            header: &mut header,
            segments: &mut segments,
        },
    )
    .expect("a save to memory");
    Saved { header, segments }
}

fn restore(saved: &Saved) -> (Db, salsa::Outside<Db>) {
    let (mut db, mut outside) = Db::open();
    let header: salsa::SegmentHeader =
        rmp_serde::from_slice(&saved.header).expect("a header reads back");
    for (index, name, bytes) in &saved.segments {
        salsa::PersistenceExt::restore_segment(
            &mut db,
            &mut outside,
            &header,
            *index,
            &mut rmp_serde::Deserializer::new(bytes.as_slice()),
        )
        .unwrap_or_else(|error| panic!("restoring {name}: {error}"));
    }
    salsa::PersistenceExt::finish_segments(&mut db, &mut outside, header);
    (db, outside)
}

#[test]
fn a_state_restored_from_segments_reuses_what_it_saved() {
    process::across_restart(
        "a_state_restored_from_segments_reuses_what_it_saved",
        || {
            let (db, mut outside) = populated();
            save(&mut outside, db)
        },
        |saved: Saved| {
            assert!(
                saved.segments.len() >= 3,
                "the input, the interned keys and the memos are each a segment: {:?}",
                saved.segments.iter().map(|s| &s.1).collect::<Vec<_>>()
            );

            let (restored, mut outside) = restore(&saved);
            let executed = EXECUTED.load(Ordering::SeqCst);
            populate(&mut outside, &restored);
            assert_eq!(
                EXECUTED.load(Ordering::SeqCst),
                executed,
                "every memo came from the segments"
            );
            assert_eq!(derived_of(&mut outside, &restored, 3), "3:1");
        },
    );
}

#[test]
fn a_state_saved_again_from_a_restore_is_the_same_bytes() {
    process::across_restart(
        "a_state_saved_again_from_a_restore_is_the_same_bytes",
        || {
            let (db, mut outside) = populated();
            save(&mut outside, db)
        },
        |first: Saved| {
            let (restored, mut outside) = restore(&first);
            populate(&mut outside, &restored);
            let second = save(&mut outside, restored);

            assert_eq!(first.header, second.header, "the runtime is the same");
            let names = |saved: &Saved| -> Vec<_> {
                saved.segments.iter().map(|s| (s.0, s.1.clone())).collect()
            };
            assert_eq!(names(&first), names(&second), "the same segments, in order");
            for (before, after) in first.segments.iter().zip(&second.segments) {
                assert_eq!(before.2, after.2, "the segment of {} is the same", before.1);
            }
        },
    );
}

#[test]
fn a_change_after_a_segmented_restore_finds_what_depends_on_it_out_of_date() {
    process::across_restart(
        "a_change_after_a_segmented_restore_finds_what_depends_on_it_out_of_date",
        || {
            let (db, mut outside) = populated();
            save(&mut outside, db)
        },
        |saved: Saved| {
            let (mut restored, mut outside) = restore(&saved);
            let source = outside
                .session(&restored, |session| {
                    session.detach(Source::get_in(session).unwrap().key())
                })
                .unwrap();
            Source::set_value(&mut outside, source, &mut restored)
                .unwrap()
                .to(2);
            let executed = EXECUTED.load(Ordering::SeqCst);
            assert_eq!(derived_of(&mut outside, &restored, 3), "3:2");
            assert!(EXECUTED.load(Ordering::SeqCst) > executed, "it ran again");
        },
    );
}

/// Collects the header and each ingredient as the bytes MessagePack writes, with its name.
struct NamedSink<'a> {
    header: &'a mut Vec<u8>,
    segments: &'a mut Vec<(u32, String, Vec<u8>)>,
}

impl salsa::SegmentSink for NamedSink<'_> {
    type Error = rmp_serde::encode::Error;

    fn header<T: serde::Serialize>(&mut self, part: &T) -> Result<(), Self::Error> {
        rmp_serde::encode::write(self.header, part)
    }

    fn segment<T: serde::Serialize>(
        &mut self,
        segment: salsa::Segment,
        part: &T,
    ) -> Result<(), Self::Error> {
        let mut bytes = Vec::new();
        rmp_serde::encode::write(&mut bytes, part)?;
        self.segments
            .push((segment.index, segment.name.to_string(), bytes));
        Ok(())
    }
}
