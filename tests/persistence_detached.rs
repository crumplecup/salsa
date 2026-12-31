#![cfg(feature = "persistence")]

//! A detached handle that a persisted query keeps in its memo survives a save and a restore: it is saved as the id, and it is the
//! restoring storage's own when it is restored, so a session of the restored storage attaches it.

use std::sync::atomic::{AtomicUsize, Ordering};

use salsa::{Database, Detached, Storage};

#[path = "common/process.rs"]
mod process;

trait Needs:
    salsa::Database
    + salsa::Identity<Is = Db>
    + salsa::Has<Number>
    + salsa::Has<kept>
    + salsa::Has<kept_in_segments>
{
}

impl Needs for Db {}

#[salsa::input(persist)]
struct Number {
    value: usize,
}

static RUNS: AtomicUsize = AtomicUsize::new(0);

#[salsa::tracked(persist)]
fn kept<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    number: salsa::Branded<'db, 'b, Number>,
) -> Result<Detached<Number, Db>, salsa::Stopped> {
    RUNS.fetch_add(1, Ordering::Relaxed);
    Ok(query.detach(number))
}

/// A new number, as the database holds it.
fn number(outside: &mut salsa::Outside<Db>, db: &Db, value: usize) -> salsa::Detached<Number, Db> {
    outside
        .session(db, |session| {
            let made = Number::new_in(session, value).key();
            session.detach(made)
        })
        .unwrap()
}

#[salsa::db(jars(Number, kept, kept_in_segments))]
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

/// An ingredient's number, and what it saved.
type Segment = (u32, Vec<u8>);

#[test]
fn a_detached_handle_in_a_memo_is_the_restored_storages_own() {
    // A storage is one for each process: the state is restored into the storage of a process that has just started.
    process::across_restart(
        "a_detached_handle_in_a_memo_is_the_restored_storages_own",
        || {
            let (mut db, mut outside) = Db::open();
            let number = number(&mut outside, &db, 7);
            let before = outside
                .session(&db, |session| {
                    *kept::in_session(session, session.attach(number).unwrap()).unwrap()
                })
                .unwrap();
            assert_eq!(RUNS.load(Ordering::Relaxed), 1);
            let json =
                serde_json::to_string(&salsa::PersistenceExt::as_serialize(&mut db, &mut outside))
                    .unwrap();
            (json, before.id().as_bits())
        },
        |(json, before): (String, u64)| {
            let (mut restored, mut outside) = Db::open();
            salsa::PersistenceExt::deserialize(
                &mut restored,
                &mut outside,
                &mut serde_json::Deserializer::from_str(&json),
            )
            .unwrap();
            let number = outside
                .session(&restored, |session| {
                    let number = session
                        .adopt_id::<Number>(salsa::Id::from_bits(before))
                        .unwrap();
                    session.detach(number)
                })
                .unwrap();
            // The memo was restored, so the query does not run again, and what it gave is the handle it was.
            let after = outside
                .session(&restored, |session| {
                    *kept::in_session(session, session.attach(number).unwrap()).unwrap()
                })
                .unwrap();
            assert_eq!(RUNS.load(Ordering::Relaxed), 0, "the memo was restored");
            assert_eq!(after.id().as_bits(), before);
            let value = outside.session(&restored, |session| {
                let slot = session.slotted(session.attach::<Number>(after).unwrap());
                *Number::value_in(slot, session)
            });
            assert_eq!(value.unwrap(), 7);
        },
    );
}

static SEGMENT_RUNS: AtomicUsize = AtomicUsize::new(0);

#[salsa::tracked(persist)]
fn kept_in_segments<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    number: salsa::Branded<'db, 'b, Number>,
) -> Result<Detached<Number, Db>, salsa::Stopped> {
    SEGMENT_RUNS.fetch_add(1, Ordering::Relaxed);
    Ok(query.detach(number))
}

/// The same when the state is restored one ingredient at a time.
#[test]
fn a_detached_handle_in_a_memo_is_the_restored_storages_own_when_restored_in_segments() {
    process::across_restart(
        "a_detached_handle_in_a_memo_is_the_restored_storages_own_when_restored_in_segments",
        || {
            let (mut db, mut outside) = Db::open();
            let number = number(&mut outside, &db, 9);
            let before = outside
                .session(&db, |session| {
                    *kept_in_segments::in_session(session, session.attach(number).unwrap()).unwrap()
                })
                .unwrap();
            let mut header = Vec::new();
            let mut segments = Vec::new();
            salsa::PersistenceExt::save_segments(
                &mut db,
                &mut outside,
                &mut BytesSink {
                    header: &mut header,
                    segments: &mut segments,
                },
            )
            .unwrap();
            (before.id().as_bits(), header, segments)
        },
        |(before, header, segments): (u64, Vec<u8>, Vec<Segment>)| {
            let (mut restored, mut outside) = Db::open();
            let header: salsa::SegmentHeader = rmp_serde::from_slice(&header).unwrap();
            for (index, bytes) in &segments {
                salsa::PersistenceExt::restore_segment(
                    &mut restored,
                    &mut outside,
                    &header,
                    *index,
                    &mut rmp_serde::Deserializer::new(bytes.as_slice()),
                )
                .unwrap();
            }
            salsa::PersistenceExt::finish_segments(&mut restored, &mut outside, header);
            let number = outside
                .session(&restored, |session| {
                    let number = session
                        .adopt_id::<Number>(salsa::Id::from_bits(before))
                        .unwrap();
                    session.detach(number)
                })
                .unwrap();
            let after = outside
                .session(&restored, |session| {
                    *kept_in_segments::in_session(session, session.attach(number).unwrap()).unwrap()
                })
                .unwrap();
            assert_eq!(
                SEGMENT_RUNS.load(Ordering::Relaxed),
                0,
                "the memo was restored"
            );
            assert_eq!(after.id().as_bits(), before);
            let value = outside.session(&restored, |session| {
                let slot = session.slotted(session.attach::<Number>(after).unwrap());
                *Number::value_in(slot, session)
            });
            assert_eq!(value.unwrap(), 9);
        },
    );
}

/// A handle is of a storage, and is read only where there is one: from bytes with no state restored and no database attached it is
/// an error, not a handle of nowhere.
#[test]
fn a_detached_handle_is_read_as_its_id_with_no_storage_to_say() {
    // Which storage a handle is of is its type, but that its id names a slot is the state's word, which only a restore has.
    assert!(serde_json::from_str::<Detached<Number, Db>>("1").is_err());
}

/// Collects the header and each ingredient as the bytes MessagePack writes.
struct BytesSink<'a> {
    header: &'a mut Vec<u8>,
    segments: &'a mut Vec<(u32, Vec<u8>)>,
}

impl salsa::SegmentSink for BytesSink<'_> {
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
        self.segments.push((segment.index, bytes));
        Ok(())
    }
}
