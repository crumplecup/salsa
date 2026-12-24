#![cfg(feature = "persistence")]

//! A detached handle that a persisted query keeps in its memo survives a save and a restore: it is saved as the id, and it is the
//! restoring storage's own when it is restored, so a session of the restored storage attaches it.

use std::sync::atomic::{AtomicUsize, Ordering};

use salsa::{Database, Detached, Storage};

/// The struct that `key` names in the storage that was restored: the id is what a saved state keeps, and the storage it is read in is
/// another one than the handle was made in.
fn same_id<'s, 'b, Db, S>(session: &salsa::Session<'s, 'b, Db>, key: S) -> salsa::Branded<'s, 'b, S>
where
    Db: salsa::Database,
    S: salsa::plumbing::InDb<Db> + salsa::plumbing::AsId,
{
    session
        .adopt_id::<S>(salsa::plumbing::AsId::as_id(&key))
        .unwrap()
}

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
    query: &salsa::Query<'db, 'b, impl Needs>,
    number: salsa::Branded<'db, 'b, Number>,
) -> Detached<Number, Db> {
    RUNS.fetch_add(1, Ordering::Relaxed);
    query.detach(number)
}

/// A new number, as the database holds it.
fn number(db: &Db, value: usize) -> Number {
    salsa::with_session(db, |session| {
        session
            .detach(Number::new_in(session, value).key())
            .to_db(db)
            .unwrap()
    })
    .unwrap()
}

#[salsa::db(jars(Number, kept, kept_in_segments))]
#[derive(Clone, Default)]
struct Db {
    storage: Storage<Self>,
}

impl Database for Db {}

#[test]
fn a_detached_handle_in_a_memo_is_the_restored_storages_own() {
    let mut db = Db::default();
    let number = number(&db, 7);
    let before = salsa::with_session(&db, |session| {
        *kept::in_session(session, session.adopt(number).unwrap())
    })
    .unwrap();
    assert_eq!(RUNS.load(Ordering::Relaxed), 1);

    let json = serde_json::to_string(&salsa::PersistenceExt::as_serialize(&mut db)).unwrap();

    // A storage is one for each type of database, so the saved one ends before the one it is restored into begins.
    drop(db);
    let mut restored = Db::default();
    salsa::PersistenceExt::deserialize(
        &mut restored,
        &mut serde_json::Deserializer::from_str(&json),
    )
    .unwrap();

    // The memo was restored, so the query does not run again, and what it gave is the handle of the storage of its type, as it was.
    let after = salsa::with_session(&restored, |session| {
        *kept::in_session(session, same_id(session, number))
    })
    .unwrap();
    assert_eq!(RUNS.load(Ordering::Relaxed), 1, "the memo was restored");
    assert_eq!(after.id(), before.id());
    // It names the same slot, as the storage it is restored into: the handle from before is of the storage that ended.
    assert_ne!(after, before, "the handle is of the restored storage");
    salsa::with_session(&restored, |session| {
        assert_eq!(
            session.attach::<Number>(before).err(),
            Some(salsa::AttachError::OfAnotherStorage)
        );
    })
    .unwrap();
    let value = salsa::with_session(&restored, |session| {
        let slot = session.slotted(session.attach::<Number>(after).unwrap());
        *Number::value_in(slot, session)
    });
    assert_eq!(value.unwrap(), 7);
}

static SEGMENT_RUNS: AtomicUsize = AtomicUsize::new(0);

#[salsa::tracked(persist)]
fn kept_in_segments<'db, 'b>(
    query: &salsa::Query<'db, 'b, impl Needs>,
    number: salsa::Branded<'db, 'b, Number>,
) -> Detached<Number, Db> {
    SEGMENT_RUNS.fetch_add(1, Ordering::Relaxed);
    query.detach(number)
}

/// The same when the state is restored one ingredient at a time.
#[test]
fn a_detached_handle_in_a_memo_is_the_restored_storages_own_when_restored_in_segments() {
    let mut db = Db::default();
    let number = number(&db, 9);
    let before = salsa::with_session(&db, |session| {
        *kept_in_segments::in_session(session, session.adopt(number).unwrap())
    })
    .unwrap();

    let mut header = Vec::new();
    let mut segments = Vec::new();
    salsa::PersistenceExt::save_segments(
        &mut db,
        &mut BytesSink {
            header: &mut header,
            segments: &mut segments,
        },
    )
    .unwrap();

    drop(db);
    let mut restored = Db::default();
    let header: salsa::SegmentHeader = rmp_serde::from_slice(&header).unwrap();
    for (index, bytes) in &segments {
        salsa::PersistenceExt::restore_segment(
            &mut restored,
            &header,
            *index,
            &mut rmp_serde::Deserializer::new(bytes.as_slice()),
        )
        .unwrap();
    }
    salsa::PersistenceExt::finish_segments(&mut restored, header);

    let after = salsa::with_session(&restored, |session| {
        *kept_in_segments::in_session(session, same_id(session, number))
    })
    .unwrap();
    assert_eq!(
        SEGMENT_RUNS.load(Ordering::Relaxed),
        1,
        "the memo was restored"
    );
    assert_eq!(after.id(), before.id());
    assert_ne!(after, before, "the handle is of the restored storage");
    let value = salsa::with_session(&restored, |session| {
        let slot = session.slotted(session.attach::<Number>(after).unwrap());
        *Number::value_in(slot, session)
    });
    assert_eq!(value.unwrap(), 9);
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
