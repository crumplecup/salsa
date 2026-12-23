#![cfg(feature = "persistence")]

//! A state restores whichever serializers saved it and deserializers read it.
//!
//! The format number a state is saved with says how its entries are saved (as their fields, or as bytes of their own), and a
//! restore does what it says: not what its deserializer says of itself. A caller that cuts a state into chunks as it saves
//! it has a serializer of its own, which is easy to leave saying something else than what reads the chunks back.

use std::sync::atomic::{AtomicUsize, Ordering};

use salsa::{Database, Storage};

trait Needs:
    salsa::Database
    + salsa::Identity<Is = Db>
    + salsa::Has<Source>
    + salsa::Has<Key<'static>>
    + salsa::Has<shout>
{
}

impl Needs for Db {}

#[salsa::input(persist, singleton)]
struct Source {
    #[returns(ref)]
    text: String,
}

#[salsa::interned(persist)]
struct Key<'db> {
    n: usize,
}

#[salsa::db(jars(Source, Key<'static>, shout))]
#[derive(Clone, Default)]
struct Db {
    storage: Storage<Self>,
}

impl Database for Db {}

static EXECUTED: AtomicUsize = AtomicUsize::new(0);

#[salsa::tracked(returns(ref), persist)]
fn shout(db: &impl Needs, source: Source, key: salsa::Detached<Key<'static>, Db>) -> String {
    let key = key.to_db(db);

    EXECUTED.fetch_add(1, Ordering::SeqCst);
    format!("{}{}", source.text(db).to_uppercase(), key.n(db))
}

/// A database that has computed `shout` of three keys.
fn populated() -> (Db, Source) {
    let db = Db::default();
    let source = Source::new(&db, "hi".to_owned());
    for n in 0..3 {
        shout(
            &db,
            source,
            salsa::with_session(&db, |session| {
                session.detach(session.adopt(Key::new(&db, n)).unwrap())
            })
            .unwrap(),
        );
    }
    (db, source)
}

/// How a serializer or deserializer describes itself.
#[derive(Clone, Copy, Debug)]
enum Readable {
    No,
    Yes,
}

/// `value` as MessagePack, by a serializer that says it is for people to read or not.
fn write<T: serde::Serialize + ?Sized>(
    value: &T,
    readable: Readable,
) -> Result<Vec<u8>, rmp_serde::encode::Error> {
    let mut bytes = Vec::new();
    match readable {
        Readable::No => value.serialize(&mut rmp_serde::Serializer::new(&mut bytes))?,
        Readable::Yes => {
            value.serialize(&mut rmp_serde::Serializer::new(&mut bytes).with_human_readable())?
        }
    }
    Ok(bytes)
}

/// Runs `$body` with `$de` a deserializer of `$bytes` that says it is for people to read or not.
macro_rules! read_as {
    ($bytes:expr, $readable:expr, |$de:ident| $body:expr) => {
        match $readable {
            Readable::No => {
                let mut $de = rmp_serde::Deserializer::from_read_ref($bytes);
                $body
            }
            Readable::Yes => {
                let mut $de = rmp_serde::Deserializer::from_read_ref($bytes).with_human_readable();
                $body
            }
        }
    };
}

/// What a restored database does when it is asked for the three keys again: nothing ran if its memos were restored.
fn executions_after(restored: &Db) -> usize {
    let source = Source::get(restored);
    let before = EXECUTED.load(Ordering::SeqCst);
    for n in 0..3 {
        assert_eq!(
            shout(
                restored,
                source,
                salsa::with_session(restored, |session| session
                    .detach(session.adopt(Key::new(restored, n)).unwrap()))
                .unwrap()
            ),
            &format!("HI{n}")
        );
    }
    EXECUTED.load(Ordering::SeqCst) - before
}

/// A single serializer saves the whole state; a deserializer, as readable or not as it likes, restores it.
#[test]
fn a_state_restores_through_a_deserializer_of_either_kind() {
    for saved_as in [Readable::No, Readable::Yes] {
        for read_as in [Readable::No, Readable::Yes] {
            let (mut db, _) = populated();
            let bytes = write(&salsa::PersistenceExt::as_serialize(&mut db), saved_as)
                .expect("the state is saved");

            drop(db);
            let mut restored = Db::default();
            read_as!(
                &bytes[..],
                read_as,
                |de| salsa::PersistenceExt::deserialize(&mut restored, &mut de)
            )
            .unwrap_or_else(|error| panic!("saved as {saved_as:?}, read as {read_as:?}: {error}"));
            assert_eq!(
                executions_after(&restored),
                0,
                "saved as {saved_as:?}, read as {read_as:?}"
            );
        }
    }
}

/// The header says how the ingredients are saved, whichever serializers the segments are given.
#[test]
fn segments_saved_by_other_serializers_than_the_header_restore_as_the_header_says() {
    for header_as in [Readable::No, Readable::Yes] {
        for segments_as in [Readable::No, Readable::Yes] {
            for read_as in [Readable::No, Readable::Yes] {
                let (mut db, _) = populated();
                let mut header = Vec::new();
                let mut segments = Vec::new();
                salsa::PersistenceExt::save_segments(
                    &mut db,
                    &mut FormatSink {
                        header: &mut header,
                        segments: &mut segments,
                        header_as,
                        segments_as,
                    },
                )
                .expect("the state is saved");

                drop(db);
                let mut restored = Db::default();
                let header: salsa::SegmentHeader =
                    rmp_serde::from_slice(&header).expect("the header restores");
                for (index, bytes) in &segments {
                    read_as!(&bytes[..], read_as, |de| salsa::PersistenceExt::restore_segment(
                        &mut restored,
                        &header,
                        *index,
                        &mut de,
                    ))
                    .unwrap_or_else(|error| {
                        panic!("header {header_as:?}, segments {segments_as:?}, read as {read_as:?}: {error}")
                    });
                }
                salsa::PersistenceExt::finish_segments(&mut restored, header);
                assert_eq!(
                    executions_after(&restored),
                    0,
                    "header {header_as:?}, segments {segments_as:?}, read as {read_as:?}"
                );
            }
        }
    }
}

/// Writes the header and the ingredients with serializers that are, or are not, for people to read.
struct FormatSink<'a> {
    header: &'a mut Vec<u8>,
    segments: &'a mut Vec<(u32, Vec<u8>)>,
    header_as: Readable,
    segments_as: Readable,
}

impl salsa::SegmentSink for FormatSink<'_> {
    type Error = rmp_serde::encode::Error;

    fn header<T: serde::Serialize>(&mut self, part: &T) -> Result<(), Self::Error> {
        *self.header = write(part, self.header_as)?;
        Ok(())
    }

    fn segment<T: serde::Serialize>(
        &mut self,
        segment: salsa::Segment,
        part: &T,
    ) -> Result<(), Self::Error> {
        self.segments
            .push((segment.index, write(part, self.segments_as)?));
        Ok(())
    }
}
