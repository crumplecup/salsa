#![cfg(feature = "persistence")]

#[path = "common/process.rs"]
mod process;

use salsa::{Database, SaveError, SaveErrorKind, Setter, Storage};
use std::cell::Cell;
use std::error::Error;
use std::io::{self, Write};

trait Needs:
    salsa::Database + salsa::Identity<Is = Db> + salsa::Has<Setting> + salsa::Has<read>
{
}

impl Needs for Db {}

#[salsa::input(persist, singleton)]
struct Setting {
    #[returns(copy)]
    value: u32,
}

thread_local! {
    static REJECT: Cell<Option<u32>> = const { Cell::new(None) };
}

#[derive(Clone, PartialEq, Eq, serde::Deserialize)]
struct Value(u32);

impl serde::Serialize for Value {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        if REJECT.get() == Some(self.0) {
            return Err(serde::ser::Error::custom(
                "test memo codec refused to encode",
            ));
        }
        self.0.serialize(serializer)
    }
}

#[salsa::tracked(persist, returns(clone))]
fn read<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
) -> Result<Value, salsa::Stopped> {
    Ok(Value(Setting::value_in(
        Setting::get_in(query).unwrap(),
        query,
    )))
}

/// What `read` gives, asked of the database.
fn read_of(outside: &mut salsa::Outside<Db>, db: &Db) -> Value {
    outside
        .session(db, |session| read::in_session(session).unwrap())
        .unwrap()
}

/// The setting, as the database holds it.
fn setting(outside: &mut salsa::Outside<Db>, db: &Db) -> salsa::Detached<Setting, Db> {
    outside
        .session(db, |session| {
            session.detach(Setting::get_in(session).unwrap().key())
        })
        .unwrap()
}

#[salsa::db(jars(Setting, read))]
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

fn new_db() -> (Db, salsa::Outside<Db>) {
    let (db, mut outside) = Db::open();
    outside
        .session(&db, |session| {
            Setting::new_in(session, 1).unwrap();
        })
        .unwrap();
    read_of(&mut outside, &db);
    (db, outside)
}

#[track_caller]
fn save(outside: &mut salsa::Outside<Db>, db: &mut Db) -> Result<Vec<u8>, SaveError> {
    let mut bytes = Vec::new();
    salsa::PersistenceExt::try_serialize(
        db,
        outside,
        &mut serde_json::Serializer::new(&mut bytes),
    )?;
    Ok(bytes)
}

#[test]
fn memo_codec_errors_preserve_the_source_and_requesting_caller() {
    #[track_caller]
    fn helper(outside: &mut salsa::Outside<Db>, db: &mut Db) -> SaveError {
        save(outside, db).unwrap_err()
    }

    fn untracked(outside: &mut salsa::Outside<Db>, db: &mut Db) -> (SaveError, u32) {
        let line = line!() + 1;
        let error = helper(outside, db);
        (error, line)
    }

    let (mut db, mut outside) = new_db();
    let expected = save(&mut outside, &mut db).unwrap();
    REJECT.set(Some(1));
    let direct_line = line!() + 1;
    let direct = save(&mut outside, &mut db).unwrap_err();
    let forwarded_line = line!() + 1;
    let forwarded = helper(&mut outside, &mut db);
    let (bounded, bounded_line) = untracked(&mut outside, &mut db);
    REJECT.set(None);

    for (error, line) in [
        (direct, direct_line),
        (forwarded, forwarded_line),
        (bounded, bounded_line),
    ] {
        assert_eq!(error.kind(), SaveErrorKind::Memo { query: "read" });
        assert_eq!(error.location().file(), file!());
        assert_eq!(error.location().line(), line);
        assert!(error.source().unwrap().is::<rmp_serde::encode::Error>());
        let report = eyre::Report::new(error);
        let rendered = format!("{report:?}");
        assert!(rendered.contains("test memo codec refused to encode"));
        assert!(rendered.contains(&format!("{}:{line}:", file!())));
    }
    assert_eq!(save(&mut outside, &mut db).unwrap(), expected);
    assert_eq!(read_of(&mut outside, &db).0, 1);
}

#[test]
fn retained_variant_errors_keep_the_inner_memo_error() {
    const TEST: &str = "retained_variant_errors_keep_the_inner_memo_error";
    process::across_restart(
        TEST,
        || {
            let (mut db, mut outside) = new_db();
            salsa::Database::record_memo_layer(&mut db, &mut outside);
            let hoisted0 = setting(&mut outside, &db);
            Setting::set_value(&mut outside, hoisted0, &mut db)
                .unwrap()
                .to(2);
            read_of(&mut outside, &db);
            salsa::PersistenceExt::keep_variants(&db, &mut outside);
            let hoisted0 = setting(&mut outside, &db);
            Setting::set_value(&mut outside, hoisted0, &mut db)
                .unwrap()
                .to(1);
            let _layer = salsa::Database::end_memo_layer(&mut db, &mut outside);
            read_of(&mut outside, &db);

            REJECT.set(Some(2));
            let line = line!() + 1;
            let error = save(&mut outside, &mut db).unwrap_err();
            REJECT.set(None);
            assert_eq!(error.kind(), SaveErrorKind::Memo { query: "read" });
            assert_eq!(error.location().line(), line);
            assert!(error.source().unwrap().is::<rmp_serde::encode::Error>());
            assert!(
                format!("{:?}", eyre::Report::new(error))
                    .contains("test memo codec refused to encode")
            );
            // A failed variant encoding must be retriable, without changing the live result.

            save(&mut outside, &mut db).unwrap()
        },
        |saved| {
            let (mut restored, mut outside) = Db::open();
            salsa::PersistenceExt::deserialize(
                &mut restored,
                &mut outside,
                &mut serde_json::Deserializer::from_slice(&saved),
            )
            .unwrap();
            let hoisted0 = setting(&mut outside, &restored);
            Setting::set_value(&mut outside, hoisted0, &mut restored)
                .unwrap()
                .to(2);
            assert_eq!(read_of(&mut outside, &restored).0, 2);
        },
    );
}

struct BrokenWriter {
    remaining: usize,
}

#[derive(Debug)]
struct ForeignFailure(io::Error);

impl std::fmt::Display for ForeignFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("foreign writer failed")
    }
}

impl Error for ForeignFailure {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        Some(&self.0)
    }
}

impl Write for BrokenWriter {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if self.remaining == 0 {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                ForeignFailure(io::Error::from_raw_os_error(13)),
            ));
        }
        let written = self.remaining.min(bytes.len());
        self.remaining -= written;
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[test]
fn output_errors_keep_the_original_io_source_through_the_codec() {
    let (mut db, mut outside) = new_db();
    let expected = save(&mut outside, &mut db).unwrap();
    // Fail both in the header and deep in an ingredient, beyond erased Serde.
    for remaining in [0, expected.len() - 5] {
        let mut serializer = serde_json::Serializer::new(BrokenWriter { remaining });
        let line = line!() + 1;
        let error = salsa::PersistenceExt::try_serialize(&mut db, &mut outside, &mut serializer)
            .unwrap_err();
        assert_eq!(error.kind(), SaveErrorKind::Serialize);
        assert_eq!(error.location().file(), file!());
        assert_eq!(error.location().line(), line);
        let json = error
            .source()
            .unwrap()
            .downcast_ref::<serde_json::Error>()
            .unwrap();
        assert_eq!(json.io_error_kind(), Some(io::ErrorKind::PermissionDenied));
        // serde_json skips its owned io::Error in source(), exposing the I/O
        // error's own source instead. Preserve that original behavior and cause.
        let report = eyre::Report::new(error);
        let io = report
            .chain()
            .find_map(|error| error.downcast_ref::<io::Error>())
            .unwrap();
        assert_eq!(io.raw_os_error(), Some(13));
    }
    let bytes =
        rmp_serde::to_vec(&salsa::PersistenceExt::as_serialize(&mut db, &mut outside)).unwrap();
    let mut serializer = rmp_serde::Serializer::new(BrokenWriter {
        remaining: bytes.len() - 5,
    });
    let error =
        salsa::PersistenceExt::try_serialize(&mut db, &mut outside, &mut serializer).unwrap_err();
    assert!(error.source().unwrap().is::<rmp_serde::encode::Error>());
    let report = eyre::Report::new(error);
    let io = report
        .chain()
        .find_map(|error| error.downcast_ref::<io::Error>())
        .unwrap();
    assert_eq!(io.kind(), io::ErrorKind::PermissionDenied);
    assert!(io.get_ref().unwrap().is::<ForeignFailure>());
    assert!(
        report
            .chain()
            .filter_map(|error| error.downcast_ref::<io::Error>())
            .any(|io| io.raw_os_error() == Some(13))
    );
    assert_eq!(save(&mut outside, &mut db).unwrap(), expected);
}

#[test]
fn segmented_callback_errors_preserve_foreign_sources_and_caller() {
    #[track_caller]
    fn helper(outside: &mut salsa::Outside<Db>, db: &mut Db, header_fails: bool) -> SaveError {
        salsa::PersistenceExt::try_save_segments(db, outside, &mut Failing { header_fails })
            .unwrap_err()
    }

    let (mut db, mut outside) = new_db();
    for (header_fails, code) in [(true, 13), (false, 28)] {
        let line = line!() + 1;
        let error = helper(&mut outside, &mut db, header_fails);
        assert_eq!(error.kind(), SaveErrorKind::Serialize);
        assert_eq!(error.location().file(), file!());
        assert_eq!(error.location().line(), line);
        let io = error.source().unwrap().downcast_ref::<io::Error>().unwrap();
        assert_eq!(io.raw_os_error(), Some(code));
    }
    assert!(save(&mut outside, &mut db).is_ok());
}

#[test]
fn segmented_callbacks_accept_boxed_errors_and_reports() {
    let (mut db, mut outside) = new_db();
    let source: Box<dyn Error + Send + Sync> = Box::new(io::Error::from_raw_os_error(13));
    let line = line!() + 1;
    let error = salsa::PersistenceExt::try_save_segments(
        &mut db,
        &mut outside,
        &mut HeaderFails(Some(source)),
    )
    .unwrap_err();
    assert_eq!(error.location().line(), line);
    let source = error.source().unwrap().downcast_ref::<io::Error>().unwrap();
    assert_eq!(source.raw_os_error(), Some(13));

    let source = eyre::Report::new(io::Error::from_raw_os_error(28)).wrap_err("writing snapshot");
    let error = salsa::PersistenceExt::try_save_segments(
        &mut db,
        &mut outside,
        &mut HeaderFails::<eyre::Report>(Some(source)),
    );
    let report = eyre::Report::new(error.unwrap_err());
    assert!(format!("{report:?}").contains("writing snapshot"));
    assert!(
        report
            .chain()
            .filter_map(|error| error.downcast_ref::<io::Error>())
            .any(|io| io.raw_os_error() == Some(28))
    );
}

#[test]
fn successful_typed_saves_match_legacy_encodings() {
    fn assert_send_sync<T: Send + Sync>(_: &T) {}

    let (mut db, mut outside) = new_db();
    assert_send_sync(&salsa::PersistenceExt::as_serialize(&mut db, &mut outside));
    let json =
        serde_json::to_vec(&salsa::PersistenceExt::as_serialize(&mut db, &mut outside)).unwrap();
    assert_eq!(save(&mut outside, &mut db).unwrap(), json);
    let msgpack =
        rmp_serde::to_vec(&salsa::PersistenceExt::as_serialize(&mut db, &mut outside)).unwrap();
    let mut bytes = Vec::new();
    salsa::PersistenceExt::try_serialize(
        &mut db,
        &mut outside,
        &mut rmp_serde::Serializer::new(&mut bytes),
    )
    .unwrap();
    assert_eq!(bytes, msgpack);

    let mut legacy = Vec::new();
    let mut legacy_segments = Vec::new();
    salsa::PersistenceExt::save_segments(
        &mut db,
        &mut outside,
        &mut Collect {
            headers: &mut legacy,
            parts: &mut legacy_segments,
        },
    )
    .unwrap();
    let mut typed = Vec::new();
    let mut segments = Vec::new();
    salsa::PersistenceExt::try_save_segments(
        &mut db,
        &mut outside,
        &mut Collect {
            headers: &mut typed,
            parts: &mut segments,
        },
    )
    .unwrap();
    assert_eq!(typed, legacy);
    assert_eq!(legacy_segments, segments);
}

/// Fails with the header or with the first ingredient, as it is told to.
struct Failing {
    header_fails: bool,
}

impl salsa::SegmentSink for Failing {
    type Error = io::Error;

    fn header<T: serde::Serialize>(&mut self, _: &T) -> Result<(), Self::Error> {
        if self.header_fails {
            Err(io::Error::from_raw_os_error(13))
        } else {
            Ok(())
        }
    }

    fn segment<T: serde::Serialize>(
        &mut self,
        _: salsa::Segment,
        _: &T,
    ) -> Result<(), Self::Error> {
        Err(io::Error::from_raw_os_error(28))
    }
}

/// Fails with its error when it is given the header.
struct HeaderFails<E>(Option<E>);

impl<E> salsa::SegmentSink for HeaderFails<E> {
    type Error = E;

    fn header<T: serde::Serialize>(&mut self, _: &T) -> Result<(), Self::Error> {
        self.0.take().map_or(Ok(()), Err)
    }

    fn segment<T: serde::Serialize>(
        &mut self,
        _: salsa::Segment,
        _: &T,
    ) -> Result<(), Self::Error> {
        Ok(())
    }
}

/// Collects the header and each ingredient as MessagePack.
struct Collect<'a> {
    headers: &'a mut Vec<Vec<u8>>,
    parts: &'a mut Vec<Vec<u8>>,
}

impl salsa::SegmentSink for Collect<'_> {
    type Error = rmp_serde::encode::Error;

    fn header<T: serde::Serialize>(&mut self, header: &T) -> Result<(), Self::Error> {
        self.headers.push(rmp_serde::to_vec(header)?);
        Ok(())
    }

    fn segment<T: serde::Serialize>(
        &mut self,
        _: salsa::Segment,
        part: &T,
    ) -> Result<(), Self::Error> {
        self.parts.push(rmp_serde::to_vec(part)?);
        Ok(())
    }
}
