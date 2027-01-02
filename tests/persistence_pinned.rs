#![cfg(feature = "persistence")]

//! A pin survives a save and a restore: the count is saved with the slot it is on, and a restored `Pinned` takes none of its own, so the
//! child of a restored parent is not reused however much is interned around it, and a pin that is given back after the restore is the one
//! that was saved.

use salsa::{Database, Setter, Storage};

#[path = "common/process.rs"]
mod process;
#[path = "common/transaction.rs"]
mod transaction;

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
struct SameShard(u32);
impl std::hash::Hash for SameShard {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        state.write_u8(0);
    }
}

trait Needs:
    salsa::Database
    + salsa::Identity<Is = Db>
    + salsa::Has<Input>
    + salsa::Has<Child<'static>>
    + salsa::Has<Parent<'static>>
    + salsa::Has<make>
    + salsa::Has<churn>
{
}

impl Needs for Db {}

#[salsa::input(persist)]
struct Input {
    #[returns(copy)]
    value: u32,
}

#[salsa::interned(persist, revisions = 1)]
struct Child<'db> {
    value: SameShard,
}

#[salsa::interned(persist, revisions = usize::MAX)]
struct Parent<'db> {
    child: salsa::Pinned<Child<'static>, Db>,
}

#[salsa::tracked(returns(copy))]
fn make<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    input: salsa::Branded<'db, 'b, Input>,
) -> Result<salsa::Detached<Parent<'static>, Db>, salsa::Stopped> {
    let value = Input::value_in(query.slotted(input), query);
    let child = Child::new_in(query, SameShard(value));
    Ok({
        let made = {
            let arg = query.pinning(child);
            Parent::new_in(query, arg)
        }
        .key();
        query.detach(made)
    })
}

#[salsa::tracked(returns(copy))]
fn churn<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    input: salsa::Branded<'db, 'b, Input>,
) -> Result<u32, salsa::Stopped> {
    let value = Input::value_in(query.slotted(input), query);
    Child::new_in(query, SameShard(1_000 + value));
    Ok(value)
}

#[salsa::db(jars(Input, Child<'static>, Parent<'static>, make, churn))]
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

/// Children are interned around the restored one for many revisions: it is not reused, and is read through its parent.
fn churn_and_read(outside: &mut salsa::Outside<Db>, db: &mut Db, parent: u64, other: u64) {
    let (parent, other) = outside
        .session(db, |session| {
            (
                session.detach(
                    session
                        .adopt_id::<Parent<'static>>(salsa::Id::from_bits(parent))
                        .unwrap(),
                ),
                session.detach(
                    session
                        .adopt_id::<Input>(salsa::Id::from_bits(other))
                        .unwrap(),
                ),
            )
        })
        .unwrap();
    for step in 1..40u32 {
        Input::set_value(outside, other, db).unwrap().to(step);
        outside
            .session(db, |session| {
                {
                    let arg = session.attach(other).unwrap();
                    churn::in_session(session, arg)
                }
                .unwrap();
            })
            .unwrap();
        if step % 4 != 0 {
            continue;
        }
        outside
            .session(db, |session| {
                let parent = session.slotted(session.attach::<Parent<'static>>(parent).unwrap());
                let child = session.slotted(
                    session.open_pinned::<Child<'static>>(Parent::child_in(parent, session)),
                );
                assert_eq!(Child::value_in(child, session).0, 7, "step {step}");
            })
            .unwrap();
    }
}

/// A database with a parent that pins a child, made in a query.
fn made() -> (Db, salsa::Outside<Db>, u64, u64) {
    let (db, mut outside) = Db::open();
    let (input, other) = outside
        .session(&db, |session| {
            (
                {
                    let made = Input::new_in(session, 7).key();
                    session.detach(made)
                },
                {
                    let made = Input::new_in(session, 0).key();
                    session.detach(made)
                },
            )
        })
        .unwrap();
    let parent = outside
        .session(&db, |session| {
            {
                let arg = session.attach(input).unwrap();
                make::in_session(session, arg)
            }
            .unwrap()
        })
        .unwrap();
    (db, outside, parent.id().as_bits(), other.id().as_bits())
}

#[test]
fn a_pin_is_restored_with_the_slot_it_is_on() {
    process::across_restart(
        "a_pin_is_restored_with_the_slot_it_is_on",
        || {
            let (mut db, mut outside, parent, other) = made();
            let json =
                serde_json::to_string(&salsa::PersistenceExt::as_serialize(&mut db, &mut outside))
                    .unwrap();
            (json, parent, other)
        },
        |(json, parent, other): (String, u64, u64)| {
            let (mut db, mut outside) = Db::open();
            salsa::PersistenceExt::deserialize(
                &mut db,
                &mut outside,
                &mut serde_json::Deserializer::from_str(&json),
            )
            .unwrap();
            churn_and_read(&mut outside, &mut db, parent, other);
        },
    );
}

/// The same in a format that writes a value as a sequence, where the count of pins is a field that a value with none leaves out.
#[test]
fn a_pin_is_restored_in_a_format_of_sequences() {
    process::across_restart(
        "a_pin_is_restored_in_a_format_of_sequences",
        || {
            let (mut db, mut outside, parent, other) = made();
            let bytes =
                rmp_serde::to_vec(&salsa::PersistenceExt::as_serialize(&mut db, &mut outside))
                    .unwrap();
            (bytes, parent, other)
        },
        |(bytes, parent, other): (Vec<u8>, u64, u64)| {
            let (mut db, mut outside) = Db::open();
            salsa::PersistenceExt::deserialize(
                &mut db,
                &mut outside,
                &mut rmp_serde::Deserializer::new(bytes.as_slice()),
            )
            .unwrap();
            churn_and_read(&mut outside, &mut db, parent, other);
        },
    );
}

/// An ingredient's number, and what it saved.
type Segment = (u32, Vec<u8>);

/// Collects the header and each ingredient as the bytes MessagePack writes.
struct BytesSink<'a> {
    header: &'a mut Vec<u8>,
    segments: &'a mut Vec<Segment>,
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

/// The same restored a segment at a time: the pins are taken once the last is, when what each names is restored.
#[test]
fn a_pin_is_restored_in_segments() {
    process::across_restart(
        "a_pin_is_restored_in_segments",
        || {
            let (mut db, mut outside, parent, other) = made();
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
            (header, segments, parent, other)
        },
        |(header, segments, parent, other): (Vec<u8>, Vec<Segment>, u64, u64)| {
            let (mut db, mut outside) = Db::open();
            let header: salsa::SegmentHeader = rmp_serde::from_slice(&header).unwrap();
            // The parent's segment first, and the child's after: the pin is taken at the end, not as the parent is read.
            for (index, bytes) in segments.iter().rev() {
                salsa::PersistenceExt::restore_segment(
                    &mut db,
                    &mut outside,
                    &header,
                    *index,
                    &mut rmp_serde::Deserializer::new(bytes.as_slice()),
                )
                .unwrap();
            }
            salsa::PersistenceExt::finish_segments(&mut db, &mut outside, header);
            churn_and_read(&mut outside, &mut db, parent, other);
        },
    );
}

/// The same restored as a transaction, which publishes what was staged: the pins are taken before that, once the last segment is restored,
/// as they are by the other ways to restore.
#[test]
fn a_pin_is_restored_in_a_transaction() {
    process::across_restart(
        "a_pin_is_restored_in_a_transaction",
        || {
            let (mut db, mut outside, parent, other) = made();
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
            (header, segments, parent, other)
        },
        |(header, segments, parent, other): (Vec<u8>, Vec<Segment>, u64, u64)| {
            let (mut db, mut outside) = Db::open();
            let header: salsa::SegmentHeader = rmp_serde::from_slice(&header).unwrap();
            let transaction =
                salsa::PersistenceExt::begin_restore(&mut db, &mut outside, header).unwrap();
            transaction::drive(transaction, |expected| {
                let (_, bytes) = segments
                    .iter()
                    .find(|(index, _)| *index == expected.index())
                    .unwrap();
                expected.restore(&mut rmp_serde::Deserializer::new(bytes.as_slice()))
            })
            .unwrap();
            churn_and_read(&mut outside, &mut db, parent, other);
        },
    );
}
