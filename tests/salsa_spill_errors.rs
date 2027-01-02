#![cfg(feature = "persistence")]

mod common;
#[path = "common/process.rs"]
mod process;

use salsa::{Database, SaveError, SaveErrorKind, SpillError, SpillErrorKind, SpillKey, SpillStore};
use std::collections::HashMap;
use std::error::Error;
use std::io;
use std::panic::AssertUnwindSafe;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

trait Needs:
    salsa::Database
    + salsa::Identity<Is = Db>
    + salsa::Has<Setting>
    + salsa::Has<memo>
    + salsa::Has<outer>
{
}

impl Needs for Db {}

#[salsa::input(persist, singleton)]
struct Setting {
    #[returns(copy)]
    value: u32,
}

static EXECUTED: AtomicUsize = AtomicUsize::new(0);

#[salsa::tracked(persist, returns(ref))]
fn memo<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
) -> Result<String, salsa::Stopped> {
    EXECUTED.fetch_add(1, Ordering::SeqCst);
    Ok(format!(
        "answer {}",
        Setting::value_in(Setting::get_in(query).unwrap(), query)
    ))
}

#[salsa::tracked]
fn outer<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
) -> Result<String, salsa::Stopped> {
    Ok((*memo::in_query(query)?).clone())
}

/// What `memo` gives, asked of the database.
fn memo_of(outside: &mut salsa::Outside<Db>, db: &Db) -> String {
    outside
        .session(db, |session| memo::in_session(session).unwrap().clone())
        .unwrap()
}

/// What `outer` gives, asked of the database.
fn outer_of(outside: &mut salsa::Outside<Db>, db: &Db) -> String {
    outside
        .session(db, |session| outer::in_session(session).unwrap().clone())
        .unwrap()
}

#[salsa::db(jars(Setting, memo, outer), spill(common::GlobalSpill))]
#[derive(Clone)]
struct Db {
    storage: salsa::Storage<Self>,
}

impl Db {
    fn open() -> (Self, salsa::Outside<Self>) {
        let (storage, outside) = salsa::Storage::open();
        (Self { storage }, outside)
    }
}

impl Database for Db {}

#[derive(Clone, Copy)]
enum Mode {
    Normal,
    Missing,
    Io,
    WrappedIo,
    Corrupt,
    Truncated,
    IoOnce,
}

#[derive(Debug)]
struct StoreFailure(io::Error);

impl std::fmt::Display for StoreFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("foreign store failure")
    }
}

impl Error for StoreFailure {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        Some(&self.0)
    }
}

struct Store {
    values: Mutex<HashMap<SpillKey, Vec<u8>>>,
    mode: Mutex<Mode>,
    reads: AtomicUsize,
}

impl SpillStore for Store {
    fn put(&self, key: SpillKey, bytes: &[u8]) {
        self.values.lock().unwrap().insert(key, bytes.to_vec());
    }

    fn get(&self, _: SpillKey) -> Option<Vec<u8>> {
        panic!("Salsa must use the fallible read hook")
    }

    fn try_get(&self, key: SpillKey) -> Result<Option<Vec<u8>>, Box<dyn Error + Send + Sync>> {
        self.reads.fetch_add(1, Ordering::SeqCst);
        let mode = {
            let mut mode = self.mode.lock().unwrap();
            let result = *mode;
            if matches!(result, Mode::IoOnce) {
                *mode = Mode::Normal;
            }
            result
        };
        match mode {
            Mode::Normal => Ok(self.values.lock().unwrap().get(&key).cloned()),
            Mode::Missing => Ok(None),
            Mode::Io | Mode::IoOnce => Err(Box::new(io::Error::from_raw_os_error(13))),
            Mode::WrappedIo => Err(Box::new(StoreFailure(io::Error::from_raw_os_error(13)))),
            Mode::Corrupt => Ok(Some(vec![0xc1])),
            Mode::Truncated => Ok(Some(vec![0xd9, 5, b'a'])),
        }
    }
}

// The installed store is process-global. Restore it even if an assertion fails,
// and keep these tests independent of the harness's thread count.
static SERIAL: Mutex<()> = Mutex::new(());

struct Fixture {
    db: Db,
    outside: salsa::Outside<Db>,
    store: Arc<Store>,
    _guard: MutexGuard<'static, ()>,
}

impl Fixture {
    fn new() -> Self {
        let guard = SERIAL.lock().unwrap_or_else(|error| error.into_inner());
        let store = Arc::new(Store {
            values: Mutex::new(HashMap::new()),
            mode: Mutex::new(Mode::Normal),
            reads: AtomicUsize::new(0),
        });
        common::set_spill_store(Some(store.clone()));
        EXECUTED.store(0, Ordering::SeqCst);
        let (mut db, mut outside) = Db::open();
        outside
            .session(&db, |session| {
                Setting::new_in(session, 42).unwrap();
            })
            .unwrap();
        assert_eq!(memo_of(&mut outside, &db), "answer 42");
        assert_eq!(db.spill_persisted(&mut outside).written, 1);
        Self {
            db,
            outside,
            store,
            _guard: guard,
        }
    }

    fn mode(&self, mode: Mode) {
        *self.store.mode.lock().unwrap() = mode;
    }

    fn key(&self) -> SpillKey {
        *self.store.values.lock().unwrap().keys().next().unwrap()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        common::set_spill_store(None);
    }
}

#[track_caller]
fn read(outside: &mut salsa::Outside<Db>, db: &Db) -> Result<String, SpillError> {
    SpillError::catch(AssertUnwindSafe(|| memo_of(outside, db)))
}

#[test]
fn unset_store_and_absent_value_are_distinct_and_retriable() {
    let mut fixture = Fixture::new();
    common::set_spill_store(None);
    let absent = read(&mut fixture.outside, &fixture.db).unwrap_err();
    // The database's store is a place that can be unset, and a read of it then fails as a read of any store does.
    assert_eq!(absent.kind(), SpillErrorKind::Read);
    assert_eq!(absent.key(), Some(fixture.key()));
    assert_eq!(absent.query(), "memo");
    assert!(absent.source().is_some());

    common::set_spill_store(Some(fixture.store.clone()));
    fixture.mode(Mode::Missing);
    let missing = read(&mut fixture.outside, &fixture.db).unwrap_err();
    assert_eq!(missing.kind(), SpillErrorKind::MissingValue);
    assert_eq!(missing.key(), absent.key());
    assert!(missing.source().is_none());

    fixture.mode(Mode::Normal);
    assert_eq!(
        read(&mut fixture.outside, &fixture.db).unwrap(),
        "answer 42"
    );
    assert_eq!(EXECUTED.load(Ordering::SeqCst), 1);
    // Successful restoration is cached; the store is no longer read.
    fixture.mode(Mode::Io);
    assert_eq!(
        read(&mut fixture.outside, &fixture.db).unwrap(),
        "answer 42"
    );
}

#[test]
fn foreign_errors_keep_their_types_and_full_source_chains() {
    let mut fixture = Fixture::new();
    for mode in [Mode::Io, Mode::WrappedIo] {
        fixture.mode(mode);
        let error = read(&mut fixture.outside, &fixture.db).unwrap_err();
        assert_eq!(error.kind(), SpillErrorKind::Read);
        assert_eq!(error.key(), Some(fixture.key()));
        if matches!(mode, Mode::Io) {
            assert!(error.source().unwrap().is::<io::Error>());
        } else {
            assert!(error.source().unwrap().is::<StoreFailure>());
        }
        let report = eyre::Report::new(error);
        let io = report
            .chain()
            .find_map(|error| error.downcast_ref::<io::Error>())
            .unwrap();
        assert_eq!(io.raw_os_error(), Some(13));
    }
    fixture.mode(Mode::Normal);
    assert_eq!(
        read(&mut fixture.outside, &fixture.db).unwrap(),
        "answer 42"
    );
    assert_eq!(EXECUTED.load(Ordering::SeqCst), 1);
}

#[test]
fn tracked_helpers_forward_the_boundary_caller_before_boxing_and_mapping() {
    #[track_caller]
    fn helper(outside: &mut salsa::Outside<Db>, db: &Db) -> Result<(), eyre::Report> {
        read(outside, db).map(|_| ()).map_err(eyre::Report::new)
    }

    fn untracked(outside: &mut salsa::Outside<Db>, db: &Db) -> (eyre::Report, u32) {
        let line = line!() + 1;
        let error = helper(outside, db).unwrap_err();
        (error, line)
    }

    let mut fixture = Fixture::new();
    fixture.mode(Mode::Io);
    let direct_line = line!() + 1;
    let direct = SpillError::catch(AssertUnwindSafe(|| {
        memo_of(&mut fixture.outside, &fixture.db)
    }))
    .unwrap_err();
    let helper_line = line!() + 1;
    let forwarded = helper(&mut fixture.outside, &fixture.db).unwrap_err();
    let (bounded, bounded_line) = untracked(&mut fixture.outside, &fixture.db);
    for (report, line) in [
        (eyre::Report::new(direct), direct_line),
        (forwarded, helper_line),
        (bounded, bounded_line),
    ] {
        let error = report.downcast_ref::<SpillError>().unwrap();
        assert_eq!(error.location().file(), file!());
        assert_eq!(error.location().line(), line);
        assert!(format!("{report:?}").contains(&format!("{}:{line}:", file!())));
        assert!(report.chain().any(|error| error.is::<io::Error>()));
    }
}

#[test]
fn a_nested_query_can_be_retried_after_a_read_failure() {
    let mut fixture = Fixture::new();
    fixture.mode(Mode::Io);
    let line = line!() + 1;
    let error = SpillError::catch(AssertUnwindSafe(|| {
        outer_of(&mut fixture.outside, &fixture.db)
    }))
    .unwrap_err();
    assert_eq!(error.kind(), SpillErrorKind::Read);
    assert_eq!(error.location().line(), line);
    assert_eq!(error.query(), "memo");
    fixture.mode(Mode::Normal);
    assert_eq!(outer_of(&mut fixture.outside, &fixture.db), "answer 42");
    assert_eq!(EXECUTED.load(Ordering::SeqCst), 1);
}

#[test]
fn invalid_store_encoding_retains_the_codec_error_and_allows_repair() {
    let mut fixture = Fixture::new();
    fixture.mode(Mode::Corrupt);
    let error = read(&mut fixture.outside, &fixture.db).unwrap_err();
    assert_eq!(error.kind(), SpillErrorKind::Decode);
    assert_eq!(error.key(), Some(fixture.key()));
    assert!(error.source().unwrap().is::<rmp_serde::decode::Error>());
    fixture.mode(Mode::Normal);
    assert_eq!(
        read(&mut fixture.outside, &fixture.db).unwrap(),
        "answer 42"
    );
    assert_eq!(EXECUTED.load(Ordering::SeqCst), 1);
}

#[test]
fn foreign_errors_inside_the_decoder_keep_their_source_chain() {
    let mut fixture = Fixture::new();
    fixture.mode(Mode::Truncated);
    let error = read(&mut fixture.outside, &fixture.db).unwrap_err();
    assert_eq!(error.kind(), SpillErrorKind::Decode);
    assert!(error.source().unwrap().is::<rmp_serde::decode::Error>());
    let report = eyre::Report::new(error);
    let io = report
        .chain()
        .find_map(|source| source.downcast_ref::<io::Error>())
        .unwrap();
    assert_eq!(io.kind(), io::ErrorKind::UnexpectedEof);
    fixture.mode(Mode::Normal);
    assert_eq!(
        read(&mut fixture.outside, &fixture.db).unwrap(),
        "answer 42"
    );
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
fn lazy_snapshot_decode_failures_are_typed_without_a_store() {
    const TEST: &str = "lazy_snapshot_decode_failures_are_typed_without_a_store";
    process::across_restart(
        TEST,
        || {
            let mut fixture = Fixture::new();
            let text =
                String::from_utf8(save(&mut fixture.outside, &mut fixture.db).unwrap()).unwrap();
            let encoded = serde_json::to_string(&rmp_serde::to_vec("answer 42").unwrap()).unwrap();
            let payload = format!("\"value\":{encoded}");
            assert!(text.contains(&payload));

            text.replacen(&payload, "\"value\":[193]", 1)
        },
        |corrupt| {
            let (mut db, mut outside) = Db::open();
            salsa::PersistenceExt::try_deserialize(
                &mut db,
                &mut outside,
                &mut serde_json::Deserializer::from_str(&corrupt),
            )
            .unwrap();
            common::set_spill_store(None);
            let error = read(&mut outside, &db).unwrap_err();
            assert_eq!(error.kind(), SpillErrorKind::Decode);
            assert_eq!(error.query(), "memo");
            assert_eq!(error.key(), None);
            assert!(error.source().unwrap().is::<rmp_serde::decode::Error>());
        },
    );
}

#[test]
fn simultaneous_initializers_retry_after_one_foreign_failure() {
    let mut fixture = Fixture::new();
    fixture.mode(Mode::IoOnce);
    let results = std::thread::scope(|scope| {
        let mut workers = Vec::new();
        for _ in 0..2 {
            let db = fixture.db.clone();
            let mut outside = fixture.outside.another();
            workers.push(scope.spawn(move || read(&mut outside, &db)));
        }
        workers
            .into_iter()
            .map(|worker| worker.join().unwrap())
            .collect::<Vec<_>>()
    });
    assert_eq!(results.iter().filter(|result| result.is_ok()).count(), 1);
    assert_eq!(
        results
            .iter()
            .filter(|result| matches!(result, Err(error) if error.kind() == SpillErrorKind::Read))
            .count(),
        1
    );
    assert_eq!(fixture.store.reads.load(Ordering::SeqCst), 2);
    assert_eq!(
        read(&mut fixture.outside, &fixture.db).unwrap(),
        "answer 42"
    );
    assert_eq!(EXECUTED.load(Ordering::SeqCst), 1);
}

#[test]
fn saving_spilled_memos_retains_store_sources_and_the_save_caller() {
    let mut fixture = Fixture::new();
    let expected = save(&mut fixture.outside, &mut fixture.db).unwrap();
    for mode in [Mode::Missing, Mode::WrappedIo] {
        fixture.mode(mode);
        let line = line!() + 1;
        let error = save(&mut fixture.outside, &mut fixture.db).unwrap_err();
        assert_eq!(error.kind(), SaveErrorKind::Spill { query: "memo" });
        assert_eq!(error.location().file(), file!());
        assert_eq!(error.location().line(), line);
        let spill = error
            .source()
            .unwrap()
            .downcast_ref::<SpillError>()
            .unwrap();
        assert_eq!(spill.location(), error.location());
        assert_eq!(spill.key(), Some(fixture.key()));
        if matches!(mode, Mode::WrappedIo) {
            let report = eyre::Report::new(error);
            assert!(report.chain().any(|error| error.is::<StoreFailure>()));
            assert_eq!(
                report
                    .chain()
                    .find_map(|error| error.downcast_ref::<io::Error>())
                    .unwrap()
                    .raw_os_error(),
                Some(13)
            );
        } else {
            assert_eq!(spill.kind(), SpillErrorKind::MissingValue);
        }
    }
    fixture.mode(Mode::Normal);
    assert_eq!(
        save(&mut fixture.outside, &mut fixture.db).unwrap(),
        expected
    );
    assert_eq!(EXECUTED.load(Ordering::SeqCst), 1);
}

#[test]
fn segment_callbacks_cannot_swallow_a_retained_spill_failure() {
    let mut fixture = Fixture::new();
    fixture.mode(Mode::WrappedIo);
    let db = &mut fixture.db;
    let line = line!() + 1;
    let error = salsa::PersistenceExt::try_save_segments(db, &mut fixture.outside, &mut Discard)
        .unwrap_err();
    assert_eq!(error.kind(), SaveErrorKind::Spill { query: "memo" });
    assert_eq!(error.location().line(), line);
    let report = eyre::Report::new(error);
    assert!(report.chain().any(|error| error.is::<StoreFailure>()));
    assert!(report.chain().any(|error| error.is::<io::Error>()));
    fixture.mode(Mode::Normal);
    assert!(save(&mut fixture.outside, &mut fixture.db).is_ok());
}

/// Serializes each ingredient and throws what it makes away, ignoring any failure.
struct Discard;

impl salsa::SegmentSink for Discard {
    type Error = io::Error;

    fn header<T: serde::Serialize>(&mut self, _: &T) -> Result<(), Self::Error> {
        Ok(())
    }

    fn segment<T: serde::Serialize>(
        &mut self,
        _: salsa::Segment,
        value: &T,
    ) -> Result<(), Self::Error> {
        let _ = serde_json::to_vec(value);
        Ok(())
    }
}
