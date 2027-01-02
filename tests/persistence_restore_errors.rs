#![cfg(feature = "persistence")]

#[path = "common/process.rs"]
mod process;
#[path = "common/transaction.rs"]
mod transaction;

use salsa::{
    Database, DependencyRestoreError as Invalid, RestoreError, RestoreErrorKind,
    RestoreStateError as State, Setter, Storage,
};

/// The struct that `key` names in the storage that was restored: the id is what a saved state keeps, and the storage it is read in is
/// another one than the handle was made in.
fn same_id<'s, 'b, Db, S>(
    session: &salsa::Session<'s, 'b, '_, Db, salsa::Outer>,
    key: salsa::Detached<S, Db>,
) -> salsa::Branded<'s, 'b, S>
where
    Db: salsa::Database,
    S: salsa::plumbing::SalsaStructInDb + salsa::plumbing::InDb<Db>,
{
    session.adopt_id::<S>(key.id()).unwrap()
}
use serde::ser::{SerializeMap, SerializeTuple};
use serde_json::{Value, json};
use std::error::Error;
use std::io::{self, Read};

trait Needs:
    salsa::Database
    + salsa::Has<Setting>
    + salsa::Has<Droppable>
    + salsa::Has<Entry>
    + salsa::Has<Token<'static>>
    + salsa::Has<Node<'static>>
    + salsa::Has<intermediate>
    + salsa::Has<read>
    + salsa::Has<node>
    + salsa::Has<lru_value>
{
    fn calls_of(&self) -> &std::sync::Arc<Calls>;
    fn lru_calls_of(&self) -> &std::sync::Arc<LruCalls>;
}

impl Needs for Db {
    fn calls_of(&self) -> &std::sync::Arc<Calls> {
        &self.calls
    }
    fn lru_calls_of(&self) -> &std::sync::Arc<LruCalls> {
        &self.lru_calls
    }
}

/// How many times `intermediate` ran, shared by every handle of the database.
fn calls_of(db: &impl Needs) -> std::sync::Arc<Calls> {
    db.calls_of().clone()
}

/// How many times `lru_value` ran, shared by every handle of the database.
fn lru_calls_of(db: &impl Needs) -> std::sync::Arc<LruCalls> {
    db.lru_calls_of().clone()
}

#[salsa::input(persist, singleton)]
struct Setting {
    #[returns(copy)]
    value: u32,
}

#[salsa::tracked]
fn intermediate<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
) -> Result<u32, salsa::Stopped> {
    calls_of(query.db())
        .0
        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    Ok(Setting::value_in(Setting::get_in(query).unwrap(), query))
}

#[salsa::tracked(persist, returns(copy))]
fn read<'db, 'b>(query: &mut salsa::Query<'db, 'b, '_, impl Needs>) -> Result<u32, salsa::Stopped> {
    Ok(*intermediate::in_query(query)? + 1)
}

/// What `read` gives, asked of a database.
macro_rules! read {
    ($outside:expr, $db:expr) => {
        $outside
            .session($db, |session| read::in_session(session).unwrap())
            .unwrap()
    };
}

/// A new struct in a database, whose handle is not wanted.
macro_rules! make {
    ($outside:expr, $db:expr, $Struct:ident $(, $arg:expr)*) => {
        $outside.session($db, |session| {
            $Struct::new_in(session $(, $arg)*);
        })
        .unwrap()
    };
}

/// As `make`, for a singleton, which there is one of.
macro_rules! make_single {
    ($outside:expr, $db:expr, $Struct:ident $(, $arg:expr)*) => {
        $outside.session($db, |session| {
            $Struct::new_in(session $(, $arg)*).unwrap();
        })
        .unwrap()
    };
}

/// A new input of a database, as the database holds it.
macro_rules! make_entry {
    ($outside:expr, $db:expr, $value:expr) => {{
        let db = &*$db;
        $outside
            .session(db, |session| {
                let made = Entry::new_in(session, $value).key();
                session.detach(made)
            })
            .unwrap()
    }};
}

/// What the tracked struct that `node` made for an entry holds.
macro_rules! node_value {
    ($outside:expr, $db:expr, $entry:expr) => {{
        let entry = $entry;
        $outside
            .session($db, |session| {
                let id = node::in_session(session, same_id(session, entry)).unwrap();
                Node::value_in(
                    session.slotted(session.adopt_id::<Node>(id).unwrap()),
                    session,
                )
            })
            .unwrap()
    }};
}

#[salsa::db(jars(Setting, Droppable, Entry, Token<'static>, Node<'static>, intermediate, read, node, lru_value))]
#[derive(Clone)]
struct Db {
    storage: Storage<Self>,
    calls: std::sync::Arc<Calls>,
    lru_calls: std::sync::Arc<LruCalls>,
}

impl Db {
    fn open() -> (Self, salsa::Outside<Self>) {
        let (storage, outside) = salsa::Storage::open();
        (
            Self {
                storage,
                calls: Default::default(),
                lru_calls: Default::default(),
            },
            outside,
        )
    }
}

impl Database for Db {}

#[derive(Default)]
struct Calls(std::sync::atomic::AtomicUsize);

// Keep wire order and allow duplicate fields; serde_json::Value sorts object keys.
#[derive(Clone)]
struct Ingredient(Vec<(String, Value)>);

impl serde::Serialize for Ingredient {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_map(self.0.iter().map(|(key, value)| (key, value)))
    }
}

impl Ingredient {
    fn field(&mut self, name: &str) -> &mut Value {
        &mut self.0.iter_mut().find(|(key, _)| key == name).unwrap().1
    }

    fn origin(&mut self) -> &mut Value {
        &mut self
            .0
            .iter_mut()
            .find(|(key, _)| key.contains(':'))
            .unwrap()
            .1["revisions"]["origin"]
    }
}

#[derive(Clone)]
struct Snapshot {
    header: Value,
    segments: Vec<(u32, Ingredient)>,
    query: u32,
}

impl serde::Serialize for Snapshot {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        struct Ingredients<'a>(&'a [(u32, Ingredient)]);
        impl serde::Serialize for Ingredients<'_> {
            fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                let mut map = serializer.serialize_map(Some(self.0.len()))?;
                for (index, ingredient) in self.0 {
                    map.serialize_entry(index, ingredient)?;
                }
                map.end()
            }
        }
        let mut tuple = serializer.serialize_tuple(4)?;
        tuple.serialize_element(&self.header["format"])?;
        tuple.serialize_element(&self.header["runtime"])?;
        tuple.serialize_element(&self.header["pages"])?;
        tuple.serialize_element(&Ingredients(&self.segments))?;
        tuple.end()
    }
}

/// What a process that saved a snapshot tells the one that restores it. An ingredient keeps its fields as a list, for their order.
#[derive(serde::Serialize, serde::Deserialize)]
struct Carried {
    header: Value,
    segments: Vec<(u32, Vec<(String, Value)>)>,
    query: u32,
}

impl Carried {
    fn of(snapshot: &Snapshot) -> Self {
        Self {
            header: snapshot.header.clone(),
            segments: snapshot
                .segments
                .iter()
                .map(|(index, ingredient)| (*index, ingredient.0.clone()))
                .collect(),
            query: snapshot.query,
        }
    }

    fn snapshot(self) -> Snapshot {
        Snapshot {
            header: self.header,
            segments: self
                .segments
                .into_iter()
                .map(|(index, fields)| (index, Ingredient(fields)))
                .collect(),
            query: self.query,
        }
    }
}

/// Runs `restore` in a process of its own with the snapshot that another process made of a database it populated: a process has one
/// storage ever, so the one that saves is not the one that restores.
fn restoring(test: &str, restore: impl FnOnce(Snapshot)) {
    process::across_restart(
        test,
        || Carried::of(&Snapshot::new()),
        |carried: Carried| restore(carried.snapshot()),
    );
}

impl Snapshot {
    fn new() -> Self {
        let (mut db, mut outside) = Db::open();
        make_single!(outside, &db, Setting, 41);
        assert_eq!(read!(outside, &db), 42);
        let mut header = Value::Null;
        let mut segments = Vec::new();
        let mut query = None;
        salsa::PersistenceExt::save_segments(
            &mut db,
            &mut outside,
            &mut OrderedSink {
                header: &mut header,
                segments: &mut segments,
                query: &mut query,
            },
        )
        .unwrap();
        Self {
            header,
            segments,
            query: query.unwrap(),
        }
    }

    fn query(&mut self) -> &mut Ingredient {
        &mut self
            .segments
            .iter_mut()
            .find(|(index, _)| *index == self.query)
            .unwrap()
            .1
    }

    #[track_caller]
    fn restore(&self, outside: &mut salsa::Outside<Db>, db: &mut Db) -> Result<(), RestoreError> {
        let text = serde_json::to_string(self).unwrap();
        salsa::PersistenceExt::try_deserialize(
            db,
            outside,
            &mut serde_json::Deserializer::from_str(&text),
        )
        .map(|_| ())
    }
}

#[test]
fn malformed_memo_keys_fail_before_publication_with_typed_details() {
    const TEST: &str = "malformed_memo_keys_fail_before_publication_with_typed_details";
    process::each(TEST, &[0, 1, 2, 3, 4], |&case| {
        restoring(TEST, |pristine| {
            let mut snapshot = pristine.clone();
            let query = snapshot.query;
            let (key, _) = snapshot
                .query()
                .0
                .iter_mut()
                .find(|(key, _)| key.contains(':'))
                .unwrap();
            let (input, bits) = key.split_once(':').unwrap();
            let mut input: u32 = input.parse().unwrap();
            let mut bits: u64 = bits.parse().unwrap();
            match case {
                0 => input = u32::MAX,
                1 => input = query,
                2 => bits = u64::MAX,
                3 => bits += 1, // This page exists, but this slot has never been initialized.
                4 => bits += 1_u64 << 32, // Same slot, stale generation.
                _ => unreachable!(),
            }
            *key = format!("{input}:{bits}");
            let expected = salsa::RestoreStateError::InvalidMemoKey {
                query,
                input,
                key: salsa::Id::from_bits(bits),
            };
            let (mut db, mut outside) = populated(7);
            let line = line!() + 1;
            let error = snapshot.restore(&mut outside, &mut db).unwrap_err();
            assert_eq!(error.kind(), RestoreErrorKind::State(expected));
            assert_eq!(
                error
                    .source()
                    .unwrap()
                    .downcast_ref::<salsa::RestoreStateError>(),
                Some(&expected)
            );
            assert_eq!(error.location().file(), file!());
            assert_eq!(error.location().line(), line);
            assert_eq!(
                read!(outside, &db),
                8,
                "a rejected memo must not replace live state"
            );
            pristine.restore(&mut outside, &mut db).unwrap();
            assert_eq!(read!(outside, &db), 42);
        });
    });
}

#[test]
fn zero_memo_ids_return_decode_errors_without_disturbing_live_state() {
    const TEST: &str = "zero_memo_ids_return_decode_errors_without_disturbing_live_state";
    process::each(TEST, &[None, Some("held:"), Some("kept:")], |&prefix| {
        restoring(TEST, |pristine| {
            let mut snapshot = pristine.clone();
            if let Some(prefix) = prefix {
                snapshot.query().0.push((format!("{prefix}0"), json!([])));
            } else {
                let (key, _) = snapshot
                    .query()
                    .0
                    .iter_mut()
                    .find(|(key, _)| key.contains(':'))
                    .unwrap();
                let input = key.split_once(':').unwrap().0;
                *key = format!("{input}:0");
            }
            let (mut db, mut outside) = populated(7);
            let error = snapshot.restore(&mut outside, &mut db).unwrap_err();
            assert_eq!(error.kind(), RestoreErrorKind::Deserialize);
            assert!(error.source().unwrap().is::<serde_json::Error>());
            assert_eq!(read!(outside, &db), 8);
        });
    });
}

#[test]
fn malformed_ranges_fail_during_restore_and_keep_typed_details() {
    const TEST: &str = "malformed_ranges_fail_during_restore_and_keep_typed_details";
    process::each(
        TEST,
        &[(0, 2), (2, 0), (u32::MAX, 1)],
        |&(start, length)| {
            restoring(TEST, |pristine| {
                let mut snapshot = pristine.clone();
                assert_eq!(
                    snapshot.query().field("universe").as_array().unwrap().len(),
                    1
                );
                *snapshot.query().field("sets") = json!([[[start, length]]]);
                let (mut db, mut outside) = populated(41);
                let line = line!() + 1;
                let error = snapshot.restore(&mut outside, &mut db).unwrap_err();
                let expected = Invalid::InvalidRange {
                    set: 0,
                    run: 0,
                    start,
                    length,
                    universe: 1,
                };
                assert_eq!(error.kind(), RestoreErrorKind::Dependency(expected));
                assert_eq!(
                    error.source().unwrap().downcast_ref::<Invalid>(),
                    Some(&expected)
                );
                assert_eq!(error.location().file(), file!());
                assert_eq!(error.location().line(), line);
                assert!(
                    format!("{:?}", eyre::Report::new(error)).contains("dependency set 0, run 0")
                );
                // Returning an error must not leave the ingredient removed from its database.
                assert!(
                    salsa::PersistenceExt::ingredient_layout(&mut db, &mut outside)
                        .iter()
                        .any(|(index, _, _)| *index == snapshot.query)
                );
                assert_eq!(read!(outside, &db), 42);
            });
        },
    );
}

#[cfg(feature = "accumulator")]
#[test]
fn contributor_headers_reject_output_and_summary_edges_with_typed_details() {
    const TEST: &str = "contributor_headers_reject_output_and_summary_edges_with_typed_details";
    process::each(TEST, &[0x8000_0000_u32, 0x7fff_ffff], |&ingredient| {
        restoring(TEST, |pristine| {
            let mut snapshot = pristine.clone();
            let memo = &mut snapshot
                .query()
                .0
                .iter_mut()
                .find(|(key, _)| key.contains(':'))
                .unwrap()
                .1;
            memo["revisions"]["contributors"] = json!([[1, ingredient]]);
            let (mut empty, mut outside) = Db::open();
            let line = line!() + 1;
            let error = snapshot.restore(&mut outside, &mut empty).unwrap_err();
            let expected = Invalid::InvalidContributorEdge { index: 0 };
            assert_eq!(error.kind(), RestoreErrorKind::Dependency(expected));
            assert_eq!(
                error.source().unwrap().downcast_ref::<Invalid>(),
                Some(&expected)
            );
            assert_eq!(error.location().file(), file!());
            assert_eq!(error.location().line(), line);
        });
    });
}

#[test]
fn overlapping_and_unordered_runs_are_rejected() {
    const TEST: &str = "overlapping_and_unordered_runs_are_rejected";
    process::each(
        TEST,
        &[json!([[0, 1], [0, 1]]), json!([[1, 0], [0, 1]])],
        |runs| {
            restoring(TEST, |pristine| {
                let mut snapshot = pristine.clone();
                *snapshot.query().field("sets") = json!([runs]);
                let (mut empty, mut outside) = Db::open();
                assert_eq!(
                    snapshot
                        .restore(&mut outside, &mut empty)
                        .unwrap_err()
                        .kind(),
                    RestoreErrorKind::Dependency(Invalid::UnorderedRuns { set: 0, run: 1 })
                );
            });
        },
    );
}

#[test]
fn local_references_cannot_escape_into_another_restored_table() {
    const TEST: &str = "local_references_cannot_escape_into_another_restored_table";
    let mut cases = Vec::new();
    for origin in ["SharedDerived", "SharedDerivedUntracked"] {
        for set in [1, u32::MAX] {
            cases.push((origin, set));
        }
    }
    process::each(TEST, &cases, |&(origin, set)| {
        restoring(TEST, |pristine| {
            let mut snapshot = pristine.clone();
            *snapshot.query().origin() = json!({origin: [[set], []]});
            let (mut empty, mut outside) = Db::open();
            assert_eq!(
                snapshot
                    .restore(&mut outside, &mut empty)
                    .unwrap_err()
                    .kind(),
                RestoreErrorKind::Dependency(Invalid::InvalidReference { set, count: 1 })
            );
        });
    });
}

#[test]
fn ingredient_scope_does_not_leak_after_success_or_error() {
    const TEST: &str = "ingredient_scope_does_not_leak_after_success_or_error";
    restoring(TEST, |pristine| {
        // Reuse one thread after a successful restore, then omit this table entirely.
        let (mut db, mut outside) = Db::open();
        pristine.restore(&mut outside, &mut db).unwrap();
        let mut snapshot = pristine.clone();
        snapshot.query().0.retain(|(name, _)| name != "sets");
        for _ in 0..2 {
            assert_eq!(
                snapshot.restore(&mut outside, &mut db).unwrap_err().kind(),
                RestoreErrorKind::Dependency(Invalid::MissingSets)
            );
        }
    });
}

#[test]
fn duplicate_and_late_tables_are_rejected() {
    const TEST: &str = "duplicate_and_late_tables_are_rejected";
    process::each(TEST, &["universe", "sets"], |&field| {
        restoring(TEST, |pristine| {
            let mut snapshot = pristine.clone();
            let duplicate = snapshot.query().field(field).clone();
            snapshot.query().0.push((field.to_owned(), duplicate));
            let (mut empty, mut outside) = Db::open();
            assert_eq!(
                snapshot
                    .restore(&mut outside, &mut empty)
                    .unwrap_err()
                    .kind(),
                RestoreErrorKind::Dependency(Invalid::InvalidFieldOrder { field })
            );
        });
    });
}

#[test]
fn raw_set_edges_cannot_bypass_reference_validation() {
    const TEST: &str = "raw_set_edges_cannot_bypass_reference_validation";
    process::each(TEST, &[0x7fff_fffe_u32, 0xffff_fffe], |&ingredient| {
        restoring(TEST, |pristine| {
            let mut snapshot = pristine.clone();
            *snapshot.query().origin() = json!({"Derived": [[1, ingredient]]});
            let (mut empty, mut outside) = Db::open();
            assert_eq!(
                snapshot
                    .restore(&mut outside, &mut empty)
                    .unwrap_err()
                    .kind(),
                RestoreErrorKind::Dependency(Invalid::EncodedSetEdge)
            );
        });
    });
}

#[test]
fn segmented_restore_has_the_same_validation_and_call_site() {
    const TEST: &str = "segmented_restore_has_the_same_validation_and_call_site";
    restoring(TEST, |pristine| {
        let mut snapshot = pristine.clone();
        *snapshot.query().field("sets") = json!([[[0, 2]]]);
        let header = serde_json::from_value(snapshot.header.clone()).unwrap();
        let (mut db, mut outside) = Db::open();
        for (index, ingredient) in &snapshot.segments {
            let bytes = serde_json::to_vec(ingredient).unwrap();
            let line = line!() + 1;
            let result = salsa::PersistenceExt::try_restore_segment(
                &mut db,
                &mut outside,
                &header,
                *index,
                &mut serde_json::Deserializer::from_slice(&bytes),
            );
            if *index == snapshot.query {
                let error = result.unwrap_err();
                assert!(matches!(
                    error.kind(),
                    RestoreErrorKind::Dependency(Invalid::InvalidRange { .. })
                ));
                assert_eq!(error.location().line(), line);
                return;
            }
            result.unwrap();
        }
        panic!("query segment was not tested");
    });
}

#[derive(Debug)]
struct ForeignCause;
impl std::fmt::Display for ForeignCause {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("foreign read failed")
    }
}
impl Error for ForeignCause {}
#[derive(Debug)]
struct ForeignFailure;
impl std::fmt::Display for ForeignFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("foreign I/O operation failed")
    }
}
impl Error for ForeignFailure {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        Some(&ForeignCause)
    }
}
struct BrokenReader;
impl Read for BrokenReader {
    fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
        Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            ForeignFailure,
        ))
    }
}

#[test]
fn foreign_deserializer_sources_survive_tracked_helpers_and_reporting() {
    #[track_caller]
    fn inner(outside: &mut salsa::Outside<Db>, db: &mut Db) -> Result<(), RestoreError> {
        salsa::PersistenceExt::try_deserialize(
            db,
            outside,
            &mut rmp_serde::Deserializer::new(BrokenReader),
        )
        .map(|_| ())
    }
    #[track_caller]
    fn outer(outside: &mut salsa::Outside<Db>, db: &mut Db) -> Result<(), RestoreError> {
        inner(outside, db)
    }
    let (mut empty, mut outside) = Db::open();
    let line = line!() + 1;
    let error = outer(&mut outside, &mut empty).unwrap_err();
    assert_eq!(error.kind(), RestoreErrorKind::Deserialize);
    assert_eq!(error.location().file(), file!());
    assert_eq!(error.location().line(), line);
    assert!(error.source().unwrap().is::<rmp_serde::decode::Error>());
    let report = eyre::Report::new(error);
    let io = report
        .chain()
        .find_map(|cause| cause.downcast_ref::<io::Error>())
        .unwrap();
    assert!(io.get_ref().unwrap().is::<ForeignFailure>());
    assert!(report.chain().any(|cause| cause.is::<ForeignCause>()));
}

#[test]
fn a_damaged_memo_in_a_binary_snapshot_fails_with_the_error_of_the_format() {
    const TEST: &str = "a_damaged_memo_in_a_binary_snapshot_fails_with_the_error_of_the_format";
    process::across_restart(
        TEST,
        || {
            let (mut db, mut outside) = populated(7);
            let mut bytes =
                rmp_serde::to_vec(&salsa::PersistenceExt::as_serialize(&mut db, &mut outside))
                    .unwrap();
            // A memo is saved as a binary value of its own, keyed by "ingredient:id", that starts with its
            // three fields as an array. Make that a byte MessagePack does not use.
            let starts: Vec<usize> = (0..bytes.len() - 4)
                .filter(|&at| (0xa0..=0xbf).contains(&bytes[at]))
                .filter_map(|at| {
                    let key = &bytes[at + 1..at + 1 + (bytes[at] & 0x1f) as usize];
                    let after = at + 1 + key.len();
                    (key.contains(&b':') && bytes[after] == 0xc4 && bytes[after + 2] == 0x93)
                        .then_some(after + 2)
                })
                .collect();
            let [start] = starts[..] else {
                panic!("one memo is saved, found {} starts of a memo", starts.len());
            };
            bytes[start] = 0xc1;

            bytes
        },
        |bytes| {
            let (mut restored, mut outside) = Db::open();
            let error = salsa::PersistenceExt::try_deserialize(
                &mut restored,
                &mut outside,
                &mut rmp_serde::Deserializer::from_read_ref(bytes.as_slice()),
            )
            .unwrap_err();
            assert_eq!(error.kind(), RestoreErrorKind::Deserialize);
            assert!(error.source().unwrap().is::<rmp_serde::decode::Error>());
        },
    );
}

fn populated(value: u32) -> (Db, salsa::Outside<Db>) {
    let (db, mut outside) = Db::open();
    make_single!(outside, &db, Setting, value);
    assert_eq!(read!(outside, &db), value + 1);
    (db, outside)
}

fn assert_unchanged(
    outside: &mut salsa::Outside<Db>,
    db: &Db,
    revision: salsa::Revision,
    calls: &std::sync::Arc<Calls>,
) {
    assert_eq!(salsa::plumbing::current_revision(db), revision);
    assert!(std::sync::Arc::ptr_eq(calls, &calls_of(db)));
    assert_eq!(read!(outside, db), 8);
    assert_eq!(calls.0.load(std::sync::atomic::Ordering::Relaxed), 1);
}

#[test]
fn full_restore_replaces_populated_state_only_after_success() {
    const TEST: &str = "full_restore_replaces_populated_state_only_after_success";
    restoring(TEST, |pristine| {
        let (mut db, mut outside) = populated(7);
        let calls = calls_of(&db);
        let revision = salsa::plumbing::current_revision(&db);
        let mut snapshot = pristine.clone();
        *snapshot.query().field("sets") = json!([[[0, 2]]]);
        for _ in 0..2 {
            snapshot.restore(&mut outside, &mut db).unwrap_err();
            assert_unchanged(&mut outside, &db, revision, &calls);
        }
        pristine.restore(&mut outside, &mut db).unwrap();
        assert_eq!(read!(outside, &db), 42);
        assert!(std::sync::Arc::ptr_eq(&calls, &calls_of(&db)));
        // New writes and allocations use the replacement's storage and local page caches.
        let setting = outside
            .session(&db, |session| {
                session.detach(Setting::get_in(session).unwrap().key())
            })
            .unwrap();
        Setting::set_value(&mut outside, setting, &mut db)
            .unwrap()
            .to(100);
        assert_eq!(read!(outside, &db), 101);
        pristine.restore(&mut outside, &mut db).unwrap();
        assert_eq!(read!(outside, &db), 42);
    });
}

#[test]
fn segmented_transactions_commit_or_discard_the_entire_snapshot() {
    const TEST: &str = "segmented_transactions_commit_or_discard_the_entire_snapshot";
    restoring(TEST, |pristine| {
        let snapshot = pristine.clone();
        let (mut db, mut outside) = populated(7);
        let calls = calls_of(&db);
        let revision = salsa::plumbing::current_revision(&db);
        // Abandon a partially successful restore.
        {
            let txn = salsa::PersistenceExt::begin_restore(
                &mut db,
                &mut outside,
                serde_json::from_value(snapshot.header.clone()).unwrap(),
            )
            .unwrap();
            let salsa::RestoreStep::Segment(expected) = txn.step() else {
                panic!("the manifest has segments");
            };
            let (index, segment) = &snapshot.segments[0];
            assert_eq!(expected.index(), *index);
            let bytes = serde_json::to_vec(segment).unwrap();
            let txn = expected
                .restore(&mut serde_json::Deserializer::from_slice(&bytes))
                .unwrap();
            drop(txn);
        }
        assert_unchanged(&mut outside, &db, revision, &calls);
        // Fail late, after the input segment has succeeded: a failed segment leaves no transaction to commit.
        let mut bad = pristine.clone();
        *bad.query().field("sets") = json!([[[0, 2]]]);
        {
            let txn = salsa::PersistenceExt::begin_restore(
                &mut db,
                &mut outside,
                serde_json::from_value(bad.header.clone()).unwrap(),
            )
            .unwrap();
            let failed = transaction::drive(txn, |expected| {
                let (_, segment) = bad
                    .segments
                    .iter()
                    .find(|(index, _)| *index == expected.index())
                    .unwrap();
                let bytes = serde_json::to_vec(segment).unwrap();
                expected.restore(&mut serde_json::Deserializer::from_slice(&bytes))
            });
            assert!(failed.is_err());
        }
        assert_unchanged(&mut outside, &db, revision, &calls);
        let txn = salsa::PersistenceExt::begin_restore(
            &mut db,
            &mut outside,
            serde_json::from_value(snapshot.header.clone()).unwrap(),
        )
        .unwrap();
        let restoration = transaction::drive(txn, |expected| {
            let (_, segment) = snapshot
                .segments
                .iter()
                .find(|(index, _)| *index == expected.index())
                .unwrap();
            let bytes = serde_json::to_vec(segment).unwrap();
            expected.restore(&mut serde_json::Deserializer::from_slice(&bytes))
        })
        .unwrap();
        assert_eq!(read!(outside, &db), 42);
        // What the restore says is what the storage is: the revision that the state was saved at.
        assert_eq!(
            restoration.saved_at(),
            salsa::plumbing::current_revision(&db)
        );
    });
}

#[test]
fn transaction_state_errors_preserve_the_requesting_caller() {
    const TEST: &str = "transaction_state_errors_preserve_the_requesting_caller";
    restoring(TEST, |pristine| {
        use salsa::RestoreStateError as State;
        let snapshot = pristine.clone();
        let (mut db, mut outside) = populated(7);
        let mut legacy = snapshot.header.clone();
        legacy.as_object_mut().unwrap().remove("ingredients");
        let line = line!() + 1;
        let error = salsa::PersistenceExt::begin_restore(
            &mut db,
            &mut outside,
            serde_json::from_value(legacy).unwrap(),
        )
        .err()
        .unwrap();
        assert_eq!(
            error.kind(),
            RestoreErrorKind::State(State::MissingManifest)
        );
        assert_eq!(error.location().line(), line);
    });
}

/// The manifest says which segment is next, and when none is: the caller is given the right to restore that one and no other, so a segment
/// out of order, one too many and a commit with one missing are not things a caller can write.
#[test]
fn a_transaction_gives_the_segments_in_the_order_of_its_manifest_and_then_the_right_to_commit() {
    const TEST: &str = "a_transaction_gives_the_segments_in_the_order_of_its_manifest_and_then_the_right_to_commit";
    restoring(TEST, |pristine| {
        let snapshot = pristine.clone();
        let (mut db, mut outside) = populated(7);
        let calls = calls_of(&db);
        let revision = salsa::plumbing::current_revision(&db);
        let txn = salsa::PersistenceExt::begin_restore(
            &mut db,
            &mut outside,
            serde_json::from_value(snapshot.header.clone()).unwrap(),
        )
        .unwrap();
        let mut given = Vec::new();
        let mut step = txn.step();
        let complete = loop {
            match step {
                salsa::RestoreStep::Segment(expected) => {
                    given.push(expected.index());
                    let (_, segment) = snapshot
                        .segments
                        .iter()
                        .find(|(index, _)| *index == expected.index())
                        .unwrap();
                    let bytes = serde_json::to_vec(segment).unwrap();
                    step = expected
                        .restore(&mut serde_json::Deserializer::from_slice(&bytes))
                        .unwrap()
                        .step();
                }
                salsa::RestoreStep::Complete(complete) => break complete,
            }
        };
        let saved: Vec<u32> = snapshot.segments.iter().map(|(index, _)| *index).collect();
        assert_eq!(given, saved);
        // Every segment is restored and nothing is published until the right to commit is used: it may be given up.
        drop(complete);
        assert_unchanged(&mut outside, &db, revision, &calls);
    });
}

struct FailsAfter<'a>(&'a [u8]);
impl Read for FailsAfter<'_> {
    fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
        if self.0.is_empty() {
            return BrokenReader.read(output);
        }
        self.0.read(output)
    }
}

#[track_caller]
fn assert_foreign_chain(error: RestoreError, line: u32) {
    assert_eq!(error.kind(), RestoreErrorKind::Deserialize);
    assert_eq!(error.location().file(), file!());
    assert_eq!(error.location().line(), line);
    assert!(error.source().unwrap().is::<rmp_serde::decode::Error>());
    let report = eyre::Report::new(error);
    assert!(
        report.chain().any(|cause| cause.is::<ForeignCause>()),
        "{report:?}"
    );
    let io = report
        .chain()
        .find_map(|cause| cause.downcast_ref::<io::Error>())
        .unwrap();
    assert!(io.get_ref().unwrap().is::<ForeignFailure>());
}

#[derive(serde::Serialize, serde::Deserialize)]
struct BinarySnapshot {
    bytes: Vec<u8>,
    header: Value,
    segments: Vec<(u32, Vec<u8>)>,
}

fn binary_snapshot() -> BinarySnapshot {
    let (mut db, mut outside) = populated(41);
    let bytes =
        rmp_serde::to_vec(&salsa::PersistenceExt::as_serialize(&mut db, &mut outside)).unwrap();
    let mut header = Value::Null;
    let mut segments = Vec::new();
    salsa::PersistenceExt::save_segments(
        &mut db,
        &mut outside,
        &mut BinarySink {
            header: &mut header,
            segments: &mut segments,
        },
    )
    .unwrap();
    BinarySnapshot {
        bytes,
        header,
        segments,
    }
}

/// Runs `restore` in a process of its own with the binary snapshot that another process made.
fn restoring_binary(test: &str, restore: impl FnOnce(BinarySnapshot)) {
    process::across_restart(test, binary_snapshot, restore);
}

#[test]
fn io_failures_at_every_snapshot_byte_retain_sources_and_existing_memos() {
    const TEST: &str = "io_failures_at_every_snapshot_byte_retain_sources_and_existing_memos";
    restoring_binary(TEST, |binary| {
        let BinarySnapshot {
            bytes,
            header,
            segments,
        } = binary;
        let (mut db, mut outside) = populated(7);
        let calls = calls_of(&db);
        let revision = salsa::plumbing::current_revision(&db);
        for end in 0..bytes.len() {
            let mut decoder = rmp_serde::Deserializer::new(FailsAfter(&bytes[..end]));
            let line = line!() + 2;
            let result =
                salsa::PersistenceExt::try_deserialize(&mut db, &mut outside, &mut decoder);
            assert_foreign_chain(result.unwrap_err(), line);
            assert_unchanged(&mut outside, &db, revision, &calls);
        }
        for (position, (index, bytes)) in segments.iter().enumerate() {
            for end in 0..bytes.len() {
                let txn = salsa::PersistenceExt::begin_restore(
                    &mut db,
                    &mut outside,
                    serde_json::from_value(header.clone()).unwrap(),
                )
                .unwrap();
                let mut step = txn.step();
                for (_, bytes) in &segments[..position] {
                    let salsa::RestoreStep::Segment(expected) = step else {
                        panic!("the manifest has a segment here");
                    };
                    step = expected
                        .restore(&mut rmp_serde::Deserializer::new(&bytes[..]))
                        .unwrap()
                        .step();
                }
                let salsa::RestoreStep::Segment(expected) = step else {
                    panic!("the manifest has the segment that fails");
                };
                assert_eq!(expected.index(), *index);
                let mut decoder = rmp_serde::Deserializer::new(FailsAfter(&bytes[..end]));
                let line = line!() + 1;
                let result = expected.restore(&mut decoder);
                assert_foreign_chain(result.err().unwrap(), line);
                assert_unchanged(&mut outside, &db, revision, &calls);
            }
        }
    });
}

struct PanicsAfter<'a>(&'a [u8]);
impl Read for PanicsAfter<'_> {
    fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
        if self.0.is_empty() {
            std::panic::panic_any(ForeignCause);
        }
        self.0.read(output)
    }
}

#[test]
fn unwinding_discards_staged_state_and_a_caught_panic_aborts_the_transaction() {
    const TEST: &str = "unwinding_discards_staged_state_and_a_caught_panic_aborts_the_transaction";
    restoring_binary(TEST, |binary| {
        let BinarySnapshot {
            bytes,
            header,
            segments,
        } = binary;
        let (mut db, mut outside) = populated(7);
        let calls = calls_of(&db);
        let revision = salsa::plumbing::current_revision(&db);
        let panic = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            salsa::PersistenceExt::try_deserialize(
                &mut db,
                &mut outside,
                &mut rmp_serde::Deserializer::new(PanicsAfter(&bytes[..bytes.len() - 1])),
            )
            .unwrap();
        }))
        .unwrap_err();
        assert!(panic.is::<ForeignCause>());
        assert_unchanged(&mut outside, &db, revision, &calls);
        let txn = salsa::PersistenceExt::begin_restore(
            &mut db,
            &mut outside,
            serde_json::from_value(header).unwrap(),
        )
        .unwrap();
        let mut step = txn.step();
        for (_, bytes) in &segments[..segments.len() - 1] {
            let salsa::RestoreStep::Segment(expected) = step else {
                panic!("the manifest has a segment here");
            };
            step = expected
                .restore(&mut rmp_serde::Deserializer::new(&bytes[..]))
                .unwrap()
                .step();
        }
        let salsa::RestoreStep::Segment(expected) = step else {
            panic!("the manifest has the last segment");
        };
        let (index, bytes) = segments.last().unwrap();
        assert_eq!(expected.index(), *index);
        // The segment takes the transaction with it: a panic in it leaves nothing that could be committed.
        let panic = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
            expected
                .restore(&mut rmp_serde::Deserializer::new(PanicsAfter(
                    &bytes[..bytes.len() - 1],
                )))
                .err()
                .unwrap();
        }))
        .unwrap_err();
        assert!(panic.is::<ForeignCause>());
        assert_unchanged(&mut outside, &db, revision, &calls);
    });
}

#[test]
fn invalid_manifests_and_full_snapshot_layouts_are_typed_and_atomic() {
    use salsa::RestoreStateError as State;
    const TEST: &str = "invalid_manifests_and_full_snapshot_layouts_are_typed_and_atomic";
    // An ingredient that is named twice, one that no database has, and a struct segment behind the memos that can refer to it.
    process::each(TEST, &[0, 1, 2], |&case| {
        restoring(TEST, |pristine| {
            let (mut db, mut outside) = populated(7);
            let calls = calls_of(&db);
            let revision = salsa::plumbing::current_revision(&db);
            let mut snapshot = pristine.clone();
            if case < 2 {
                let duplicate = case == 1;
                let index = if duplicate {
                    snapshot.segments[0].0
                } else {
                    u32::MAX
                };
                let expected = if duplicate {
                    State::DuplicateIngredient { index }
                } else {
                    State::InvalidIngredient {
                        index,
                        count: salsa::PersistenceExt::ingredient_layout(&mut db, &mut outside)
                            .len(),
                    }
                };
                snapshot.segments.push((index, Ingredient(Vec::new())));
                snapshot.header["ingredients"]
                    .as_array_mut()
                    .unwrap()
                    .push(json!(index));
                assert_eq!(
                    snapshot.restore(&mut outside, &mut db).unwrap_err().kind(),
                    RestoreErrorKind::State(expected)
                );
                assert_unchanged(&mut outside, &db, revision, &calls);
                let error = salsa::PersistenceExt::begin_restore(
                    &mut db,
                    &mut outside,
                    serde_json::from_value(snapshot.header).unwrap(),
                )
                .err()
                .unwrap();
                assert_eq!(error.kind(), RestoreErrorKind::State(expected));
                assert_unchanged(&mut outside, &db, revision, &calls);
                return;
            }

            // Move a struct segment behind the memos that can refer to it.
            let segment = snapshot.segments.remove(0);
            let index = segment.0;
            snapshot.segments.push(segment);
            let manifest = snapshot.header["ingredients"].as_array_mut().unwrap();
            let first = manifest.remove(0);
            manifest.push(first);
            assert_eq!(
                snapshot.restore(&mut outside, &mut db).unwrap_err().kind(),
                RestoreErrorKind::State(State::IngredientOrder { index })
            );
            let error = salsa::PersistenceExt::begin_restore(
                &mut db,
                &mut outside,
                serde_json::from_value(snapshot.header).unwrap(),
            )
            .err()
            .unwrap();
            assert_eq!(
                error.kind(),
                RestoreErrorKind::State(State::IngredientOrder { index })
            );
            assert_unchanged(&mut outside, &db, revision, &calls);
        });
    });
}

#[derive(Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
struct DropBomb {
    #[serde(skip)]
    armed: bool,
}

impl Drop for DropBomb {
    fn drop(&mut self) {
        if self.armed {
            panic!("old restored value destructor");
        }
    }
}

#[salsa::input(persist)]
struct Droppable {
    #[returns(ref)]
    bomb: DropBomb,
}

#[test]
fn a_panicking_old_value_destructor_cannot_leave_old_allocation_caches() {
    const TEST: &str = "a_panicking_old_value_destructor_cannot_leave_old_allocation_caches";
    restoring(TEST, |pristine| {
        let snapshot = pristine.clone();
        let text = serde_json::to_string(&snapshot).unwrap();
        let (mut db, mut outside) = populated(7);
        make!(outside, &db, Droppable, DropBomb { armed: true });
        let old = make_entry!(outside, &db, 100);
        assert_eq!(node_value!(outside, &db, old), 100);
        let panic = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            salsa::PersistenceExt::try_deserialize(
                &mut db,
                &mut outside,
                &mut serde_json::Deserializer::from_str(&text),
            )
            .unwrap();
        }))
        .unwrap_err();
        assert_eq!(
            panic.downcast_ref::<&str>(),
            Some(&"old restored value destructor")
        );
        // Publication has succeeded: the old destructor unwound during cleanup.
        assert_eq!(read!(outside, &db), 42);
        for value in 0..32 {
            let input = make_entry!(outside, &db, value);
            assert_eq!(node_value!(outside, &db, input), value);
        }
    });
}

#[salsa::input(persist)]
struct Entry {
    #[returns(copy)]
    value: u32,
}
#[salsa::interned(persist)]
struct Token<'db> {
    text: String,
}
#[salsa::tracked(persist)]
struct Node<'db> {
    #[returns(copy)]
    value: u32,
}
#[salsa::tracked(persist, returns(copy))]
fn node<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    entry: salsa::Branded<'db, 'b, Entry>,
) -> Result<salsa::Id, salsa::Stopped> {
    let value = Entry::value_in(query.slotted(entry), query);
    Ok({
        let made = Node::new_in(query, value).slotted().key();
        query.detach(made)
    }
    .id())
}
#[derive(Default)]
struct LruCalls(std::sync::atomic::AtomicUsize);
#[salsa::tracked(lru = 8, returns(clone))]
fn lru_value<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    entry: salsa::Branded<'db, 'b, Entry>,
) -> Result<String, salsa::Stopped> {
    lru_calls_of(query.db())
        .0
        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    Ok(Entry::value_in(query.slotted(entry), query).to_string())
}

/// What `lru_value` gives for an entry, asked of a database.
macro_rules! lru_of {
    ($outside:expr, $db:expr, $entry:expr) => {{
        let entry = $entry;
        $outside
            .session($db, |session| {
                lru_value::in_session(session, same_id(session, entry)).unwrap()
            })
            .unwrap()
    }};
}

#[test]
fn replacement_retains_host_eviction_policy_and_rebuilds_allocation_caches() {
    const TEST: &str = "replacement_retains_host_eviction_policy_and_rebuilds_allocation_caches";
    process::across_restart(
        TEST,
        || {
            let (mut source, mut outside) = Db::open();
            let first = make_entry!(outside, &source, 41);
            assert_eq!(node_value!(outside, &source, first), 41);
            make!(outside, &source, Token, "incoming".to_owned());
            let bytes = rmp_serde::to_vec(&salsa::PersistenceExt::as_serialize(
                &mut source,
                &mut outside,
            ))
            .unwrap();
            (first.id().as_bits(), bytes)
        },
        |(first, bytes): (u64, Vec<u8>)| {
            let (mut db, mut outside) = Db::open();
            // Populate both the old input and interned per-thread page caches.
            let old = make_entry!(outside, &db, 7);
            assert_eq!(node_value!(outside, &db, old), 7);
            make!(outside, &db, Token, "old".to_owned());
            lru_value::set_lru_capacity(&mut outside, &mut db, 0); // unlimited, overriding the declaration's eight
            salsa::PersistenceExt::try_deserialize(
                &mut db,
                &mut outside,
                &mut rmp_serde::Deserializer::new(&bytes[..]),
            )
            .unwrap();
            // A handle is not what a saved state keeps: its number is, and names the same struct in the restored storage.
            let first = outside
                .session(&db, |session| {
                    let key = session
                        .adopt_id::<Entry>(salsa::Id::from_bits(first))
                        .unwrap();
                    session.detach(key)
                })
                .unwrap();
            assert_eq!(node_value!(outside, &db, first), 41);
            outside
                .session(&db, |session| {
                    let token = Token::new_in(session, "incoming".to_owned());
                    assert_eq!(Token::text_in(token, session), "incoming");
                })
                .unwrap();
            let entries: Vec<_> = (0..32)
                .map(|value| make_entry!(outside, &db, value))
                .collect();
            for (value, &entry) in entries.iter().enumerate() {
                outside
                    .session(&db, |session| {
                        let slot = session.attach_slot(entry).unwrap();
                        assert_eq!(Entry::value_in(slot, session), value as u32);
                    })
                    .unwrap();
                assert_eq!(node_value!(outside, &db, entry), value as u32);
                assert_eq!(lru_of!(outside, &db, entry), value.to_string());
                make!(outside, &db, Token, value.to_string());
            }
            // Capacity zero must survive restore: a revision change must retain all 32 payloads.
            db.synthetic_write(&mut outside, salsa::Changeable::HIGH);
            for (value, &entry) in entries.iter().enumerate() {
                assert_eq!(lru_of!(outside, &db, entry), value.to_string());
            }
            assert_eq!(
                lru_calls_of(&db)
                    .0
                    .load(std::sync::atomic::Ordering::Relaxed),
                32
            );
            outside
                .session(&db, |session| {
                    let slot = session.slotted(same_id(session, first));
                    assert_eq!(Entry::value_in(slot, session), 41);
                })
                .unwrap();
        },
    );
}

impl Snapshot {
    /// The segment of the ingredient at `index` in the header's order of ingredients.
    fn segment(&mut self, position: usize) -> &mut Ingredient {
        let index = self.header["ingredients"][position].as_u64().unwrap() as u32;
        &mut self
            .segments
            .iter_mut()
            .find(|(i, _)| *i == index)
            .unwrap()
            .1
    }

    /// The singleton input (the first ingredient), and the first interned struct (the second).
    fn input(&mut self) -> &mut Ingredient {
        self.segment(0)
    }

    fn interned(&mut self) -> &mut Ingredient {
        self.segment(1)
    }
}

/// A snapshot that the restore refuses with `expected`, and which leaves the live database as it was.
#[track_caller]
fn refused_with(
    outside: &mut salsa::Outside<Db>,
    db: &mut Db,
    snapshot: &Snapshot,
    expected: State,
) {
    let error = snapshot.restore(outside, db).unwrap_err();
    assert_eq!(error.kind(), RestoreErrorKind::State(expected));
    assert_eq!(
        error.source().unwrap().downcast_ref::<State>(),
        Some(&expected),
        "{error:?}"
    );
    // The cause is on the chain, which is what a report prints.
    let report = format!("{:?}", eyre::Report::new(error));
    assert!(report.contains(&expected.to_string()), "{report}");
    assert_eq!(read!(outside, db), 8);
}

#[test]
fn a_saved_id_with_no_index_is_an_error_and_not_a_panic() {
    const TEST: &str = "a_saved_id_with_no_index_is_an_error_and_not_a_panic";
    restoring(TEST, |pristine| {
        let (mut db, mut outside) = populated(7);
        let mut snapshot = pristine.clone();
        snapshot.input().0[0].0 = "0".into();
        refused_with(
            &mut outside,
            &mut db,
            &snapshot,
            State::InvalidId { bits: 0 },
        );

        let mut snapshot = pristine.clone();
        snapshot.interned().0[0].0 = "0".into();
        refused_with(
            &mut outside,
            &mut db,
            &snapshot,
            State::InvalidId { bits: 0 },
        );
    });
}

#[test]
fn a_saved_durability_that_is_none_of_the_four_is_an_error_and_not_a_panic() {
    const TEST: &str = "a_saved_durability_that_is_none_of_the_four_is_an_error_and_not_a_panic";
    restoring(TEST, |pristine| {
        let (mut db, mut outside) = populated(7);
        let mut snapshot = pristine.clone();
        snapshot.input().0[0].1["durabilities"] = json!([9]);
        refused_with(
            &mut outside,
            &mut db,
            &snapshot,
            State::InvalidDurability { value: 9 },
        );

        let mut snapshot = pristine.clone();
        snapshot.interned().0[0].1["durability"] = json!(4);
        refused_with(
            &mut outside,
            &mut db,
            &snapshot,
            State::InvalidDurability { value: 4 },
        );
    });
}

#[test]
fn a_second_saved_slot_of_a_singleton_input_is_an_error_and_not_a_panic() {
    const TEST: &str = "a_second_saved_slot_of_a_singleton_input_is_an_error_and_not_a_panic";
    restoring(TEST, |pristine| {
        let (mut db, mut outside) = populated(7);
        let mut snapshot = pristine.clone();
        let entry = snapshot.input().0[0].1.clone();
        snapshot.input().0.push(("2".into(), entry));
        refused_with(
            &mut outside,
            &mut db,
            &snapshot,
            State::DuplicateSingleton {
                id: salsa::Id::from_bits(2),
            },
        );
    });
}

#[test]
fn saved_slots_that_are_not_in_the_order_of_allocation_are_errors_and_not_panics() {
    const TEST: &str =
        "saved_slots_that_are_not_in_the_order_of_allocation_are_errors_and_not_panics";
    restoring(TEST, |pristine| {
        let (mut db, mut outside) = populated(7);
        // The first slot of a page is allocated at the first index, whichever one the file says.
        let mut snapshot = pristine.clone();
        snapshot.input().0[0].0 = "3".into();
        refused_with(
            &mut outside,
            &mut db,
            &snapshot,
            State::SlotOutOfOrder {
                id: salsa::Id::from_bits(3),
                allocated: salsa::Id::from_bits(1),
            },
        );

        let mut snapshot = pristine.clone();
        let saved = snapshot.interned().0[0].0.clone();
        let next = (saved.parse::<u64>().unwrap() + 1).to_string();
        snapshot.interned().0[0].0 = next.clone();
        refused_with(
            &mut outside,
            &mut db,
            &snapshot,
            State::SlotOutOfOrder {
                id: salsa::Id::from_bits(next.parse().unwrap()),
                allocated: salsa::Id::from_bits(saved.parse().unwrap()),
            },
        );
    });
}

/// Collects the header as a JSON value and each ingredient with its fields in the order a restore needs.
struct OrderedSink<'a> {
    header: &'a mut Value,
    segments: &'a mut Vec<(u32, Ingredient)>,
    query: &'a mut Option<u32>,
}

impl salsa::SegmentSink for OrderedSink<'_> {
    type Error = serde_json::Error;

    fn header<T: serde::Serialize>(&mut self, value: &T) -> Result<(), Self::Error> {
        *self.header = serde_json::to_value(value)?;
        Ok(())
    }

    fn segment<T: serde::Serialize>(
        &mut self,
        segment: salsa::Segment,
        value: &T,
    ) -> Result<(), Self::Error> {
        let Value::Object(mut fields) = serde_json::to_value(value)? else {
            unreachable!()
        };
        let mut ordered = Vec::new();
        for name in ["universe", "sets"] {
            if let Some(value) = fields.remove(name) {
                ordered.push((name.to_owned(), value));
            }
        }
        ordered.extend(fields);
        if segment.name == "read" {
            *self.query = Some(segment.index);
        }
        self.segments.push((segment.index, Ingredient(ordered)));
        Ok(())
    }
}

/// Collects the header as a JSON value and each ingredient as MessagePack.
struct BinarySink<'a> {
    header: &'a mut Value,
    segments: &'a mut Vec<(u32, Vec<u8>)>,
}

impl salsa::SegmentSink for BinarySink<'_> {
    type Error = rmp_serde::encode::Error;

    fn header<T: serde::Serialize>(&mut self, value: &T) -> Result<(), Self::Error> {
        *self.header = serde_json::to_value(value).unwrap();
        Ok(())
    }

    fn segment<T: serde::Serialize>(
        &mut self,
        segment: salsa::Segment,
        value: &T,
    ) -> Result<(), Self::Error> {
        self.segments
            .push((segment.index, rmp_serde::to_vec(value)?));
        Ok(())
    }
}
