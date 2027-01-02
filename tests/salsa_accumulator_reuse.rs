#![recursion_limit = "512"]
#![cfg(feature = "persistence")]

//! Run this graph both with and without `accumulator`: observing a persisted
//! computation must not increase scalar query execution over its uninstrumented build.

#[cfg(feature = "accumulator")]
use salsa::Accumulator;
use salsa::{Database, Setter, Storage};
use std::sync::{Arc, Mutex};

#[path = "common/process.rs"]
mod process;
#[path = "common/transaction.rs"]
mod transaction;

#[cfg(feature = "accumulator")]
trait Needs:
    salsa::Database
    + salsa::Identity<Is = Db>
    + TestDb
    + salsa::Has<State>
    + salsa::Has<Order>
    + salsa::Has<Key<'static>>
    + salsa::Has<TransientKey<'static>>
    + salsa::Has<Diagnostic>
    + salsa::Has<TransientDiagnostic>
    + salsa::Has<Scratch<'static>>
    + salsa::Has<SavedScratch<'static>>
    + salsa::Has<HistoricalOutput<'static>>
    + salsa::Has<transient_key>
    + salsa::Has<leaf>
    + salsa::Has<output_leaf>
    + salsa::Has<specified>
    + salsa::Has<forwarding>
    + salsa::Has<root>
    + salsa::Has<native_producer>
    + salsa::Has<native_constant>
    + salsa::Has<native_left>
    + salsa::Has<native_right>
    + salsa::Has<native_root>
    + salsa::Has<native_changing_root>
    + salsa::Has<native_fingerprint>
    + salsa::Has<native_cutoff_root>
    + salsa::Has<native_output>
    + salsa::Has<native_output_root>
    + salsa::Has<native_output_consumer>
    + salsa::Has<persisted_output_root>
    + salsa::Has<native_output_variant_root>
    + salsa::Has<transient_producer>
    + salsa::Has<transient_root>
    + salsa::Has<transient_key_producer>
    + salsa::Has<transient_key_root>
    + salsa::Has<native_output_only>
    + salsa::Has<native_output_only_root>
    + salsa::Has<native_output_with_reader>
    + salsa::Has<native_output_with_reader_root>
    + salsa::Has<historical_shared>
    + salsa::Has<historical_left>
    + salsa::Has<historical_right>
    + salsa::Has<historical_creator>
    + salsa::Has<historical_root>
    + salsa::Has<historical_wrapper>
    + salsa::Has<historical_value_child>
    + salsa::Has<historical_value_parent>
    + salsa::Has<historical_transient>
    + salsa::Has<historical_transient_root>
{
}

#[cfg(not(feature = "accumulator"))]
trait Needs:
    salsa::Database
    + salsa::Identity<Is = Db>
    + TestDb
    + salsa::Has<State>
    + salsa::Has<Order>
    + salsa::Has<Key<'static>>
    + salsa::Has<TransientKey<'static>>
    + salsa::Has<Scratch<'static>>
    + salsa::Has<SavedScratch<'static>>
    + salsa::Has<HistoricalOutput<'static>>
    + salsa::Has<transient_key>
    + salsa::Has<leaf>
    + salsa::Has<output_leaf>
    + salsa::Has<specified>
    + salsa::Has<forwarding>
    + salsa::Has<root>
    + salsa::Has<native_producer>
    + salsa::Has<native_constant>
    + salsa::Has<native_left>
    + salsa::Has<native_right>
    + salsa::Has<native_root>
    + salsa::Has<native_changing_root>
    + salsa::Has<native_fingerprint>
    + salsa::Has<native_cutoff_root>
    + salsa::Has<native_output>
    + salsa::Has<native_output_root>
    + salsa::Has<native_output_consumer>
    + salsa::Has<persisted_output_root>
    + salsa::Has<native_output_variant_root>
    + salsa::Has<transient_producer>
    + salsa::Has<transient_root>
    + salsa::Has<transient_key_producer>
    + salsa::Has<transient_key_root>
    + salsa::Has<native_output_only>
    + salsa::Has<native_output_only_root>
    + salsa::Has<native_output_with_reader>
    + salsa::Has<native_output_with_reader_root>
    + salsa::Has<historical_shared>
    + salsa::Has<historical_left>
    + salsa::Has<historical_right>
    + salsa::Has<historical_creator>
    + salsa::Has<historical_root>
    + salsa::Has<historical_wrapper>
    + salsa::Has<historical_value_child>
    + salsa::Has<historical_value_parent>
    + salsa::Has<historical_transient>
    + salsa::Has<historical_transient_root>
{
}

impl Needs for Db {}

#[salsa::input(persist, singleton)]
struct State {
    bits: u32,
}

#[salsa::input(persist, singleton)]
struct Order {
    reversed: bool,
}

#[salsa::interned(persist)]
struct Key<'db> {
    #[returns(copy)]
    n: u32,
}

#[salsa::interned(revisions = 1)]
struct TransientKey<'db> {
    #[returns(copy)]
    n: SameShard,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct SameShard(u32);

impl std::hash::Hash for SameShard {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        // Make slot reuse deterministic in the native identity guard test.
        state.write_u8(0);
    }
}

#[salsa::tracked(returns(copy))]
fn transient_key<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    state: salsa::Branded<'db, 'b, State>,
    n: u32,
) -> Result<salsa::Detached<TransientKey<'static>, Db>, salsa::Stopped> {
    let _ = State::bits_in(query.slotted(state), query);
    Ok({
        let made = TransientKey::new_in(query, SameShard(n)).key();
        query.detach(made)
    })
}

#[cfg(feature = "accumulator")]
#[salsa::accumulator(persist)]
#[derive(Clone, serde::Serialize, serde::Deserialize)]
struct Diagnostic(u32);

#[cfg(feature = "accumulator")]
#[salsa::accumulator]
#[derive(Clone)]
struct TransientDiagnostic(u32);

trait TestDb: Database {
    fn record(&self, name: &'static str);
}

#[salsa::db(jars(State, Order, Key<'static>, TransientKey<'static>, #[cfg(feature = "accumulator")] Diagnostic, #[cfg(feature = "accumulator")] TransientDiagnostic, Scratch<'static>, SavedScratch<'static>, HistoricalOutput<'static>, transient_key, leaf, output_leaf, specified, forwarding, root, native_producer, native_constant, native_left, native_right, native_root, native_changing_root, native_fingerprint, native_cutoff_root, native_output, native_output_root, native_output_consumer, persisted_output_root, native_output_variant_root, transient_producer, transient_root, transient_key_producer, transient_key_root, native_output_only, native_output_only_root, native_output_with_reader, native_output_with_reader_root, historical_shared, historical_left, historical_right, historical_creator, historical_root, historical_wrapper, historical_value_child, historical_value_parent, historical_transient, historical_transient_root))]
#[derive(Clone)]
struct Db {
    storage: Storage<Self>,
    executed: Arc<Mutex<Vec<&'static str>>>,
}

impl Db {
    fn open() -> (Self, salsa::Outside<Self>) {
        let (storage, outside) = salsa::Storage::open();
        (
            Self {
                storage,
                executed: Default::default(),
            },
            outside,
        )
    }
}

impl Database for Db {}

/// The handle of a singleton input.
macro_rules! singleton {
    ($outside:ident, $db:expr, $Struct:ident) => {{
        let db = &*$db;
        $outside
            .session(db, |session| {
                session.detach($Struct::get_in(session).unwrap().key())
            })
            .unwrap()
    }};
}

/// A new struct, whose handle is not wanted.
macro_rules! make {
    ($outside:expr, $db:expr, $Struct:ident $(, $arg:expr)*) => {
        $outside
            .session($db, |session| {
                $Struct::new_in(session $(, $arg)*).unwrap();
            })
            .unwrap()
    };
}

/// What a query gives, asked of a database: the plain keys are admitted by the session.
macro_rules! ask {
    ($outside:expr, $db:expr, $query:ident) => {
        $outside
            .session($db, |session| $query::in_session(session).unwrap())
            .unwrap()
    };
    ($outside:expr, $db:expr, $query:ident, $a:expr) => {{
        let a = $a;
        $outside
            .session($db, |session| {
                {
                    let arg = session.attach(a).unwrap();
                    $query::in_session(session, arg)
                }
                .unwrap()
            })
            .unwrap()
    }};
}

/// What a session lent, kept after it.
#[cfg(feature = "accumulator")]
fn copies<A: Clone>(lent: Vec<&A>) -> Vec<A> {
    lent.into_iter().cloned().collect()
}

/// What a query accumulated, read in a session of the database.
#[cfg(feature = "accumulator")]
macro_rules! accumulated {
    ($outside:expr, $db:expr, $query:ident, $A:ty) => {
        $outside
            .session($db, |session| {
                copies($query::accumulated_in::<$A, _>(session).unwrap())
            })
            .unwrap()
    };
    ($outside:expr, $db:expr, $query:ident, $A:ty, $a:expr) => {{
        let a = $a;
        $outside
            .session($db, |session| {
                copies(
                    $query::accumulated_in::<$A, _>(session, session.attach(a).unwrap()).unwrap(),
                )
            })
            .unwrap()
    }};
}

/// The interned key of a number, as the database holds it.
fn new_key(outside: &mut salsa::Outside<Db>, db: &Db, n: u32) -> salsa::Detached<Key<'static>, Db> {
    let _db_ref = db;
    outside
        .session(db, |session| {
            let made = Key::new_in(session, n).key();
            session.detach(made)
        })
        .unwrap()
}

impl TestDb for Db {
    fn record(&self, name: &'static str) {
        self.executed.lock().unwrap().push(name);
    }
}

/// The key that `transient_key` made for the state input and a number, asked of a database.
fn transient_key_of(
    outside: &mut salsa::Outside<Db>,
    db: &Db,
    n: u32,
) -> salsa::Detached<TransientKey<'static>, Db> {
    outside
        .session(db, |session| {
            let state = session
                .attach(session.detach(State::get_in(session).unwrap().key()))
                .unwrap();
            transient_key::in_session(session, state, n).unwrap()
        })
        .unwrap()
}

#[salsa::tracked(persist, returns(copy))]
fn leaf<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    key: salsa::Branded<'db, 'b, Key<'db>>,
) -> Result<u32, salsa::Stopped> {
    let n = Key::n_in(query.slotted(key), query);
    query.db().record(if n == 0 { "leaf_0" } else { "leaf_1" });
    let bits = *State::bits_in(State::get_in(query).unwrap(), query);
    if bits & (1 << n) != 0 {
        #[cfg(feature = "accumulator")]
        Diagnostic(n).accumulate_in(query);
    }
    Ok(0)
}

#[salsa::tracked]
struct Scratch<'db> {
    n: u32,
}

#[salsa::tracked(persist)]
struct SavedScratch<'db> {
    #[tracked]
    n: u32,
}

#[salsa::tracked(persist, returns(copy))]
fn output_leaf<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    scratch: salsa::Branded<'db, 'b, SavedScratch<'db>>,
) -> Result<u32, salsa::Stopped> {
    query.db().record("output_leaf");
    let n = *SavedScratch::n_in(query.slotted(scratch), query);
    #[cfg(feature = "accumulator")]
    Diagnostic(n + 10).accumulate_in(query);
    #[cfg(not(feature = "accumulator"))]
    let _ = n;
    Ok(0)
}

#[salsa::tracked(specify, returns(copy))]
fn specified<'db, 'b>(
    _query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    _scratch: salsa::Branded<'db, 'b, Scratch<'db>>,
) -> Result<u32, salsa::Stopped> {
    unreachable!("the forwarding query supplies this result")
}

#[salsa::tracked(returns(copy))]
fn forwarding<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    key: salsa::Branded<'db, 'b, Key<'db>>,
) -> Result<u32, salsa::Stopped> {
    query.db().record("forwarding");
    let outputs = Key::n_in(query.slotted(key), query);
    if outputs == 3 {
        let scratch = SavedScratch::new_in(query, outputs);
        output_leaf::in_query(query, scratch.slotted().key())?;
    } else if outputs != 0 {
        let scratch = Scratch::new_in(query, outputs);
        if outputs == 2 {
            specified::specify_in(query, scratch, outputs);
        }
    }
    // Call order decides contribution order.
    let (first, second) = if *Order::reversed_in(Order::get_in(query).unwrap(), query) {
        (1, 0)
    } else {
        (0, 1)
    };
    let first = *{
        let arg = Key::new_in(query, first).key();
        leaf::in_query(query, arg)
    }?;
    Ok(first
        + *{
            let arg = Key::new_in(query, second).key();
            leaf::in_query(query, arg)
        }?)
}

#[salsa::tracked(persist, returns(copy))]
fn root<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    key: salsa::Branded<'db, 'b, Key<'db>>,
) -> Result<u32, salsa::Stopped> {
    query.db().record("root");
    // The repeated leaf also checks DAG deduplication in the observed build.
    Ok(*forwarding::in_query(query, key)?
        + *{
            let arg = Key::new_in(query, 1).key();
            leaf::in_query(query, arg)
        }?)
}

/// The ways a database is saved and restored: two monolithic encodings, and every segmented or typed restore entry. A format at or
/// past `FORMATS` is no restart at all: the database goes on in the process that has it.
const FORMATS: usize = 6;

/// A saved database, in whichever of the formats it was saved.
#[derive(Default, serde::Serialize, serde::Deserialize)]
struct Saved {
    whole: Vec<u8>,
    header: String,
    parts: Vec<(u32, String)>,
}

fn save_as(outside: &mut salsa::Outside<Db>, db: &mut Db, format: usize) -> Saved {
    let mut saved = Saved::default();
    match format {
        0 => {
            saved.whole = serde_json::to_string(&salsa::PersistenceExt::as_serialize(db, outside))
                .unwrap()
                .into_bytes()
        }
        1 => {
            saved.whole =
                rmp_serde::to_vec(&salsa::PersistenceExt::as_serialize(db, outside)).unwrap()
        }
        _ => {
            let mut parts = Vec::new();
            salsa::PersistenceExt::try_save_segments(
                db,
                outside,
                &mut JsonSink {
                    header: &mut saved.header,
                    parts: &mut parts,
                },
            )
            .unwrap();
            saved.parts = parts
                .into_iter()
                .map(|(segment, text)| (segment.index, text))
                .collect();
        }
    }
    saved
}

fn restore_as(saved: &Saved, format: usize) -> (Db, salsa::Outside<Db>) {
    let (mut restored, mut outside) = Db::open();
    // Every way to restore says what it restored, and the same of the same state.
    let restoration = match format {
        0 => salsa::PersistenceExt::deserialize(
            &mut restored,
            &mut outside,
            &mut serde_json::Deserializer::from_slice(&saved.whole),
        )
        .unwrap(),
        1 => salsa::PersistenceExt::deserialize(
            &mut restored,
            &mut outside,
            &mut rmp_serde::Deserializer::new(&saved.whole[..]),
        )
        .unwrap(),
        2 => {
            let txn = salsa::PersistenceExt::begin_restore(
                &mut restored,
                &mut outside,
                serde_json::from_str(&saved.header).unwrap(),
            )
            .unwrap();
            transaction::drive(txn, |expected| {
                let (_, text) = saved
                    .parts
                    .iter()
                    .find(|(index, _)| *index == expected.index())
                    .unwrap();
                expected.restore(&mut serde_json::Deserializer::from_str(text))
            })
            .unwrap()
        }
        3 => {
            let header = serde_json::from_str(&saved.header).unwrap();
            for (index, text) in &saved.parts {
                salsa::PersistenceExt::restore_segment(
                    &mut restored,
                    &mut outside,
                    &header,
                    *index,
                    &mut serde_json::Deserializer::from_str(text),
                )
                .unwrap();
            }
            salsa::PersistenceExt::finish_segments(&mut restored, &mut outside, header)
        }
        _ => {
            let header: serde_json::Value = serde_json::from_str(&saved.header).unwrap();
            let parts = saved
                .parts
                .iter()
                .map(|(index, text)| format!("\"{index}\":{text}"))
                .collect::<Vec<_>>()
                .join(",");
            let text = format!(
                r#"{{"format":{},"runtime":{},"pages":{},"ingredients":{{{parts}}}}}"#,
                header["format"], header["runtime"], header["pages"]
            );
            if format == 4 {
                salsa::PersistenceExt::deserialize(
                    &mut restored,
                    &mut outside,
                    &mut serde_json::Deserializer::from_str(&text),
                )
                .unwrap()
            } else {
                salsa::PersistenceExt::try_deserialize(
                    &mut restored,
                    &mut outside,
                    &mut serde_json::Deserializer::from_str(&text),
                )
                .unwrap()
            }
        }
    };
    assert_eq!(
        restoration.saved_at(),
        salsa::plumbing::current_revision(&restored),
        "format {format}: the restore says the revision the storage is at"
    );
    (restored, outside)
}

/// A chain of `stages` steps over one database. Each runs in a process of its own, on a new database restored from what the one before
/// saved (the first on a new one), because a process has one storage ever and a restart is a new process. A format that is no format
/// runs them one after another on the same database instead.
fn restarts(
    test: &str,
    format: usize,
    stages: usize,
    step: impl Fn(usize, &mut salsa::Outside<Db>, &mut Db),
) {
    if format >= FORMATS {
        let (mut db, mut outside) = Db::open();
        for n in 0..stages {
            step(n, &mut outside, &mut db);
        }
        return;
    }
    process::across_restarts::<Saved>(test, stages, |n, carried| {
        let (mut db, mut outside) = match carried {
            None => Db::open(),
            Some(saved) => restore_as(&saved, format),
        };
        step(n, &mut outside, &mut db);
        if n + 1 == stages {
            Saved::default()
        } else {
            save_as(&mut outside, &mut db, format)
        }
    });
}

fn read(outside: &mut salsa::Outside<Db>, db: &Db, outputs: u32, expected: &[u32]) {
    let key = new_key(outside, db, outputs);
    assert_eq!(ask!(outside, db, root, key), 0);
    #[cfg(feature = "accumulator")]
    {
        let expected: Vec<u32> = (outputs == 3)
            .then_some(13)
            .into_iter()
            .chain(expected.iter().copied())
            .collect();
        assert_eq!(
            accumulated!(outside, db, root, Diagnostic, key)
                .iter()
                .map(|value| value.0)
                .collect::<Vec<_>>(),
            expected
        );
    }
    #[cfg(not(feature = "accumulator"))]
    let _ = expected;
}

#[track_caller]
fn assert_executed(db: &Db, expected: &[&str]) {
    let mut actual = db.executed.lock().unwrap().clone();
    let mut expected = expected.to_vec();
    // Flattened scalar sets may verify children in either order. Their counts
    // must agree; diagnostic order is checked separately by `read`.
    actual.sort_unstable();
    expected.sort_unstable();
    assert_eq!(actual, expected);
}

#[test]
fn persisted_reuse_is_independent_of_accumulator_instrumentation() {
    const TEST: &str = "persisted_reuse_is_independent_of_accumulator_instrumentation";
    let mut cases = Vec::new();
    for binary in [false, true] {
        for durability in [salsa::Durability::LOW, salsa::Durability::HIGH] {
            for outputs in 0..=3 {
                cases.push((binary, durability, outputs));
            }
        }
    }
    process::each(TEST, &cases, |&(binary, durability, outputs)| {
        // Plain forwarding, unsaved tracked outputs, specified results,
        // and persisted outputs observed by a persisted descendant.
        restarts(TEST, binary as usize, 4, |n, outside, db| match n {
            0 => {
                outside
                    .session(db, |session| {
                        State::builder(3)
                            .durability(durability)
                            .new_in(session)
                            .unwrap();
                    })
                    .unwrap();
                make!(outside, db, Order, false);
                read(outside, db, outputs, &[0, 1]);
                let mut expected = vec!["root", "forwarding"];
                if outputs == 3 {
                    expected.push("output_leaf");
                }
                expected.extend(["leaf_0", "leaf_1"]);
                assert_executed(db, &expected);
            }
            1 | 3 => {
                let expected: &[u32] = if n == 1 { &[0, 1] } else { &[1, 0] };
                read(outside, db, outputs, expected);
                assert!(
                    db.executed.lock().unwrap().is_empty(),
                    "unchanged restore (binary={binary}, durability={durability:?}, outputs={outputs}): {:?}",
                    *db.executed.lock().unwrap()
                );
            }
            _ => {
                read(outside, db, outputs, &[0, 1]);
                assert!(db.executed.lock().unwrap().is_empty());

                // The production read refreshes the changed children. Their
                // scalar results backdate; observing new diagnostics must not
                // execute their cached caller or the forwarding query.
                let hoisted0 = singleton!(outside, db, State);
                State::set_bits(outside, hoisted0, db).unwrap().to(1);
                db.executed.lock().unwrap().clear();
                read(outside, db, outputs, &[0]);
                assert_executed(db, &["leaf_0", "leaf_1"]);

                let hoisted0 = singleton!(outside, db, Order);
                Order::set_reversed(outside, hoisted0, db).unwrap().to(true);
                db.executed.lock().unwrap().clear();
                read(outside, db, outputs, &[0]);
                assert_executed(db, &["root", "forwarding"]);
                for (bits, expected) in [(0, vec![]), (2, vec![1]), (3, vec![1, 0])] {
                    let hoisted0 = singleton!(outside, db, State);
                    State::set_bits(outside, hoisted0, db).unwrap().to(bits);
                    db.executed.lock().unwrap().clear();
                    read(outside, db, outputs, &expected);
                    assert_executed(db, &["leaf_0", "leaf_1"]);
                }
            }
        });
    });
}

// There is deliberately no return-value codec on this native producer.
#[derive(Clone, PartialEq, Eq)]
struct NativeValue(u32);

#[salsa::tracked(returns(clone))]
fn native_producer<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    key: salsa::Branded<'db, 'b, Key<'db>>,
) -> Result<NativeValue, salsa::Stopped> {
    query.db().record("native_producer");
    let bits = *State::bits_in(State::get_in(query).unwrap(), query);
    if bits != 0 {
        #[cfg(feature = "accumulator")]
        Diagnostic(Key::n_in(query.slotted(key), query) + 20).accumulate_in(query);
    }
    #[cfg(not(feature = "accumulator"))]
    let _ = Key::n_in(query.slotted(key), query);
    Ok(NativeValue(0))
}

#[salsa::tracked(returns(clone))]
fn native_constant<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
) -> Result<NativeValue, salsa::Stopped> {
    query.db().record("native_constant");
    let bits = *State::bits_in(State::get_in(query).unwrap(), query);
    if bits != 0 {
        #[cfg(feature = "accumulator")]
        Diagnostic(30).accumulate_in(query);
    }
    Ok(NativeValue(0))
}

#[salsa::tracked(persist, returns(copy))]
fn native_left<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
) -> Result<u32, salsa::Stopped> {
    query.db().record("native_left");
    Ok({
        let arg = Key::new_in(query, 0).key();
        native_producer::in_query(query, arg)
    }?
    .0 + native_constant::in_query(query)?.0)
}

#[salsa::tracked(persist, returns(copy))]
fn native_right<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
) -> Result<u32, salsa::Stopped> {
    query.db().record("native_right");
    Ok({
        let arg = Key::new_in(query, 0).key();
        native_producer::in_query(query, arg)
    }?
    .0)
}

#[salsa::tracked(persist, returns(copy))]
fn native_root<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
) -> Result<u32, salsa::Stopped> {
    query.db().record("native_root");
    // Call order decides contribution order.
    Ok(
        if *Order::reversed_in(Order::get_in(query).unwrap(), query) {
            let right = *native_right::in_query(query)?;
            right + *native_left::in_query(query)?
        } else {
            let left = *native_left::in_query(query)?;
            left + *native_right::in_query(query)?
        },
    )
}

fn read_native(outside: &mut salsa::Outside<Db>, db: &Db, expected: &[u32]) {
    assert_eq!(ask!(outside, db, native_root), 0);
    #[cfg(feature = "accumulator")]
    assert_eq!(
        accumulated!(outside, db, native_root, Diagnostic)
            .iter()
            .map(|d| d.0)
            .collect::<Vec<_>>(),
        expected
    );
    #[cfg(not(feature = "accumulator"))]
    let _ = expected;
}

#[test]
fn native_payloads_reuse_without_persisting_return_values() {
    const TEST: &str = "native_payloads_reuse_without_persisting_return_values";
    let mut cases = Vec::new();
    for format in 0..FORMATS {
        for durability in [salsa::Durability::LOW, salsa::Durability::HIGH] {
            cases.push((format, durability));
        }
    }
    let changes = [0, 1, 0, 1];
    let expected = |bits: u32| -> &'static [u32] { if bits == 0 { &[] } else { &[20, 30] } };
    process::each(TEST, &cases, |&(format, durability)| {
        restarts(TEST, format, 7, |n, outside, db| {
            if n == 0 {
                outside
                    .session(db, |session| {
                        State::builder(1)
                            .durability(durability)
                            .new_in(session)
                            .unwrap();
                    })
                    .unwrap();
                make!(outside, db, Order, false);
                read_native(outside, db, &[20, 30]);
                assert_executed(
                    db,
                    &[
                        "native_root",
                        "native_left",
                        "native_right",
                        "native_producer",
                        "native_constant",
                    ],
                );
            } else {
                // What the one before left is read again, after a restart.
                read_native(
                    outside,
                    db,
                    expected(if n < 3 { 1 } else { changes[n - 3] }),
                );
                assert_executed(db, &[]);
            }
            // The two saved parents share one native producer. Keep its own
            // contributions in its original slot, so the DAG emits it once.
            if (2..6).contains(&n) {
                let bits = changes[n - 2];
                let hoisted0 = singleton!(outside, db, State);
                State::set_bits(outside, hoisted0, db).unwrap().to(bits);
                db.executed.lock().unwrap().clear();
                read_native(outside, db, expected(bits));
                assert_executed(
                    db,
                    &[
                        "native_left",
                        "native_right",
                        "native_producer",
                        "native_constant",
                    ],
                );
            }
            if n == 6 {
                let hoisted0 = singleton!(outside, db, Order);
                Order::set_reversed(outside, hoisted0, db).unwrap().to(true);
                db.executed.lock().unwrap().clear();
                read_native(outside, db, &[20, 30]);
                assert_executed(db, &["native_root"]);
            }
        });
    });
}

#[test]
fn retained_native_contributors_reuse_across_restarts() {
    const TEST: &str = "retained_native_contributors_reuse_across_restarts";
    let mut cases = Vec::new();
    for format in 0..FORMATS {
        for bits in [0, 1] {
            cases.push((format, bits));
        }
    }
    process::each(TEST, &cases, |&(format, bits)| {
        let expected: &[u32] = if bits == 0 { &[] } else { &[20, 30] };
        restarts(TEST, format, 4, |n, outside, db| match n {
            0 => {
                make!(outside, db, State, bits);
                make!(outside, db, Order, false);
                read_native(outside, db, expected);
                salsa::Database::record_memo_layer(db, outside);
                let hoisted0 = singleton!(outside, db, Order);
                Order::set_reversed(outside, hoisted0, db).unwrap().to(true);
                read_native(outside, db, expected);
                salsa::PersistenceExt::keep_variants(db, outside);
                let hoisted0 = singleton!(outside, db, Order);
                Order::set_reversed(outside, hoisted0, db)
                    .unwrap()
                    .to(false);
                let _layer = salsa::Database::end_memo_layer(db, outside);
            }
            // Resave the retained variant unread as well as after publication.
            1 => assert_executed(db, &[]),
            2 => {
                assert_executed(db, &[]);
                let hoisted0 = singleton!(outside, db, Order);
                Order::set_reversed(outside, hoisted0, db).unwrap().to(true);
                read_native(outside, db, expected);
                assert_executed(db, &[]);
            }
            _ => {
                read_native(outside, db, expected);
                assert_executed(db, &[]);
                // A real value read reconstructs only that value, while keeping the
                // producer in the same memo slot and preserving DAG deduplication.
                assert_eq!(
                    ask!(outside, db, native_producer, new_key(outside, db, 0)).0,
                    0
                );
                assert_executed(db, &["native_producer"]);
                db.executed.lock().unwrap().clear();
                read_native(outside, db, expected);
                assert_executed(db, &[]);
            }
        });
    });
}

#[salsa::tracked(persist, returns(copy))]
fn native_changing_root<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
) -> Result<u32, salsa::Stopped> {
    query.db().record("native_changing_root");
    Ok(*State::bits_in(State::get_in(query).unwrap(), query)
        + {
            let arg = Key::new_in(query, 0).key();
            native_producer::in_query(query, arg)
        }?
        .0
        + native_constant::in_query(query)?.0)
}

fn read_native_changing(outside: &mut salsa::Outside<Db>, db: &Db, bits: u32, expected: &[u32]) {
    assert_eq!(ask!(outside, db, native_changing_root), bits);
    #[cfg(feature = "accumulator")]
    assert_eq!(
        accumulated!(outside, db, native_changing_root, Diagnostic)
            .iter()
            .map(|d| d.0)
            .collect::<Vec<_>>(),
        expected
    );
    #[cfg(not(feature = "accumulator"))]
    let _ = expected;
}

#[test]
fn retained_native_payloads_reuse_after_input_changes() {
    const TEST: &str = "retained_native_payloads_reuse_after_input_changes";
    let mut cases = Vec::new();
    for format in 0..FORMATS {
        for restart in [false, true] {
            cases.push((format, restart));
        }
    }
    process::each(TEST, &cases, |&(format, restart)| {
        // With a restart, two restores come before the edits; without, the edits follow the build in its own process.
        let middle = if restart { 2 } else { 0 };
        restarts(TEST, format, middle + 2, |n, outside, db| {
            if n == 0 {
                make!(outside, db, State, 0);
                make!(outside, db, Order, false);
                read_native_changing(outside, db, 0, &[]);
                salsa::Database::record_memo_layer(db, outside);
                let hoisted0 = singleton!(outside, db, State);
                State::set_bits(outside, hoisted0, db).unwrap().to(1);
                read_native_changing(outside, db, 1, &[20, 30]);
                salsa::PersistenceExt::keep_variants(db, outside);
                let hoisted0 = singleton!(outside, db, State);
                State::set_bits(outside, hoisted0, db).unwrap().to(0);
                let _layer = salsa::Database::end_memo_layer(db, outside);
                read_native_changing(outside, db, 0, &[]);
            }
            if n == middle {
                let hoisted0 = singleton!(outside, db, State);
                State::set_bits(outside, hoisted0, db).unwrap().to(1);
                db.executed.lock().unwrap().clear();
                read_native_changing(outside, db, 1, &[20, 30]);
                assert_executed(db, &[]);
                // Live header reuse must discard the old native return value too.
                assert_eq!(
                    ask!(outside, db, native_producer, new_key(outside, db, 0)).0,
                    0
                );
                assert_executed(db, &["native_producer"]);
                db.executed.lock().unwrap().clear();
                read_native_changing(outside, db, 1, &[20, 30]);
                assert_executed(db, &[]);
            }
            if n == middle + 1 {
                read_native_changing(outside, db, 1, &[20, 30]);
                assert_executed(db, &[]);
                // Reusing a native header never publishes an unguarded old return
                // value. A real value read still reconstructs that value once.
                assert_eq!(
                    ask!(outside, db, native_producer, new_key(outside, db, 0)).0,
                    0
                );
                assert_executed(db, &["native_producer"]);
                db.executed.lock().unwrap().clear();
                read_native_changing(outside, db, 1, &[20, 30]);
                assert_executed(db, &[]);
            }
        });
    });
}

#[salsa::tracked(persist, returns(copy))]
fn native_fingerprint<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    key: salsa::Branded<'db, 'b, Key<'db>>,
) -> Result<u32, salsa::Stopped> {
    query.db().record("native_fingerprint");
    Ok(native_producer::in_query(query, key)?.0)
}

#[salsa::tracked(persist, returns(copy))]
fn native_cutoff_root<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    key: salsa::Branded<'db, 'b, Key<'db>>,
) -> Result<u32, salsa::Stopped> {
    query.db().record("native_cutoff_root");
    Ok(native_producer::in_query(query, key)?.0)
}

/// Cutoffs are host policy, so they are installed on each fresh database too.
fn register_cutoffs(outside: &mut salsa::Outside<Db>, db: &mut Db) {
    assert!(salsa::PersistenceExt::register_cutoff(
        db,
        outside,
        "native_producer",
        "native_fingerprint"
    ));
}

#[test]
fn native_cutoffs_preserve_reuse_through_stale_saves() {
    const TEST: &str = "native_cutoffs_preserve_reuse_through_stale_saves";
    let mut cases = Vec::new();
    for format in 0..FORMATS {
        for durability in [salsa::Durability::LOW, salsa::Durability::HIGH] {
            for initially in [0, 1] {
                cases.push((format, durability, initially));
            }
        }
    }
    process::each(TEST, &cases, |&(format, durability, initially)| {
        // What is said of the diagnostics once the root has been asked for.
        let accumulated = |outside: &mut salsa::Outside<Db>, db: &Db, bits: u32| {
            db.executed.lock().unwrap().clear();
            #[cfg(feature = "accumulator")]
            assert_eq!(
                accumulated!(
                    outside,
                    db,
                    native_cutoff_root,
                    Diagnostic,
                    new_key(outside, db, 0)
                )
                .iter()
                .map(|d| d.0)
                .collect::<Vec<_>>(),
                if bits == 0 { vec![] } else { vec![20] }
            );
            #[cfg(not(feature = "accumulator"))]
            let _ = bits;
            assert_executed(db, &[]);
        };
        // The input goes through `initially`, the other, and `initially` again. Each change is saved without bringing scalar values or
        // diagnostics current, and restore must still see the changed input.
        let other = 1 - initially;
        restarts(TEST, format, 6, |n, outside, db| {
            if n == 0 {
                outside
                    .session(db, |session| {
                        State::builder(initially)
                            .durability(durability)
                            .new_in(session)
                            .unwrap();
                    })
                    .unwrap();
                register_cutoffs(outside, db);
                assert_eq!(
                    ask!(outside, db, native_cutoff_root, new_key(outside, db, 0)),
                    0
                );
                ask!(outside, db, native_fingerprint, new_key(outside, db, 0));
                return;
            }
            register_cutoffs(outside, db);
            match n {
                1 => {
                    assert_eq!(
                        ask!(outside, db, native_cutoff_root, new_key(outside, db, 0)),
                        0
                    );
                    assert_executed(db, &[]);
                    accumulated(outside, db, initially);
                }
                2 | 4 => {
                    let bits = if n == 2 { other } else { initially };
                    let hoisted0 = singleton!(outside, db, State);
                    State::set_bits(outside, hoisted0, db).unwrap().to(bits);
                }
                _ => {
                    let bits = if n == 3 { other } else { initially };
                    assert_eq!(
                        ask!(outside, db, native_cutoff_root, new_key(outside, db, 0)),
                        0
                    );
                    assert_executed(db, &["native_fingerprint", "native_producer"]);
                    accumulated(outside, db, bits);
                }
            }
        });
    });
}

#[salsa::tracked(returns(clone))]
fn native_output<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    key: salsa::Branded<'db, 'b, Key<'db>>,
) -> Result<NativeValue, salsa::Stopped> {
    query.db().record("native_output");
    let bits = *State::bits_in(State::get_in(query).unwrap(), query);
    let output = SavedScratch::new_in(query, bits);
    assert_eq!(*SavedScratch::n_in(output.slotted(), query), bits);
    let own_payload = Key::n_in(query.slotted(key), query) == 0;
    #[cfg(feature = "accumulator")]
    if own_payload {
        Diagnostic(40).accumulate_in(query);
    }
    #[cfg(not(feature = "accumulator"))]
    let _ = own_payload;
    output_leaf::in_query(query, output.slotted().key())?;
    native_output_consumer::in_query(query, output.slotted().key())?;
    Ok(NativeValue(0))
}

#[salsa::tracked(persist, returns(copy))]
fn native_output_root<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    key: salsa::Branded<'db, 'b, Key<'db>>,
) -> Result<u32, salsa::Stopped> {
    query.db().record("native_output_root");
    Ok(native_output::in_query(query, key)?.0)
}

fn read_native_output(outside: &mut salsa::Outside<Db>, db: &Db, bits: u32) {
    let key = new_key(outside, db, 0);
    assert_eq!(ask!(outside, db, native_output_root, key), 0);
    #[cfg(feature = "accumulator")]
    assert_eq!(
        accumulated!(outside, db, native_output_root, Diagnostic, key)
            .iter()
            .map(|d| d.0)
            .collect::<Vec<_>>(),
        [40, 10 + bits, 50 + bits]
    );
    #[cfg(not(feature = "accumulator"))]
    let _ = bits;
}

#[test]
fn native_persisted_output_owners_preserve_snapshot_reuse() {
    const TEST: &str = "native_persisted_output_owners_preserve_snapshot_reuse";
    let mut cases = Vec::new();
    for format in 0..FORMATS {
        for durability in [salsa::Durability::LOW, salsa::Durability::HIGH] {
            cases.push((format, durability));
        }
    }
    let changes = [0, 2, 1];
    process::each(TEST, &cases, |&(format, durability)| {
        // After the first two restores, each change is saved, read changed in its own process, and saved and read again in the next.
        restarts(TEST, format, 9, |n, outside, db| {
            if n == 0 {
                outside
                    .session(db, |session| {
                        State::builder(1)
                            .durability(durability)
                            .new_in(session)
                            .unwrap();
                    })
                    .unwrap();
                read_native_output(outside, db, 1);
                return;
            }
            let (bits, changed) = if n < 3 {
                (1, false)
            } else {
                (changes[(n - 3) / 2], n % 2 == 1)
            };
            read_native_output(outside, db, bits);
            if changed {
                assert_executed(
                    db,
                    &[
                        "native_output_root",
                        "native_output",
                        "output_leaf",
                        "native_output_consumer",
                    ],
                );
            } else {
                assert_executed(db, &[]);
            }
            // The next change is written once the unchanged read is made.
            if n % 2 == 0 && n < 8 {
                let hoisted0 = singleton!(outside, db, State);
                State::set_bits(outside, hoisted0, db)
                    .unwrap()
                    .to(changes[n / 2 - 1]);
            }
        });
    });
}

#[salsa::tracked(returns(clone))]
fn native_output_consumer<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    output: salsa::Branded<'db, 'b, SavedScratch<'db>>,
) -> Result<NativeValue, salsa::Stopped> {
    query.db().record("native_output_consumer");
    let bits = *SavedScratch::n_in(query.slotted(output), query);
    #[cfg(feature = "accumulator")]
    Diagnostic(50 + bits).accumulate_in(query);
    #[cfg(not(feature = "accumulator"))]
    let _ = bits;
    Ok(NativeValue(0))
}

#[salsa::tracked(persist, returns(copy))]
fn persisted_output_root<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
) -> Result<u32, salsa::Stopped> {
    query.db().record("persisted_output_root");
    let bits = *State::bits_in(State::get_in(query).unwrap(), query);
    let output = SavedScratch::new_in(query, bits);
    Ok(native_output_consumer::in_query(query, output.slotted().key())?.0)
}

fn read_persisted_output(outside: &mut salsa::Outside<Db>, db: &Db, bits: u32) {
    assert_eq!(ask!(outside, db, persisted_output_root), 0);
    #[cfg(feature = "accumulator")]
    assert_eq!(
        accumulated!(outside, db, persisted_output_root, Diagnostic)
            .iter()
            .map(|d| d.0)
            .collect::<Vec<_>>(),
        [50 + bits]
    );
    #[cfg(not(feature = "accumulator"))]
    let _ = bits;
}

#[test]
fn native_tracked_arguments_preserve_snapshot_reuse() {
    const TEST: &str = "native_tracked_arguments_preserve_snapshot_reuse";
    let mut cases = Vec::new();
    for format in 0..FORMATS {
        for durability in [salsa::Durability::LOW, salsa::Durability::HIGH] {
            cases.push((format, durability));
        }
    }
    let changes = [0, 2, 1];
    process::each(TEST, &cases, |&(format, durability)| {
        // After the first two restores, each change is saved, read changed in its own process, and saved and read again in the next.
        restarts(TEST, format, 9, |n, outside, db| {
            if n == 0 {
                outside
                    .session(db, |session| {
                        State::builder(1)
                            .durability(durability)
                            .new_in(session)
                            .unwrap();
                    })
                    .unwrap();
                read_persisted_output(outside, db, 1);
                return;
            }
            let (bits, changed) = if n < 3 {
                (1, false)
            } else {
                (changes[(n - 3) / 2], n % 2 == 1)
            };
            read_persisted_output(outside, db, bits);
            if changed {
                assert_executed(db, &["persisted_output_root", "native_output_consumer"]);
            } else {
                assert_executed(db, &[]);
            }
            // The next change is written once the unchanged read is made.
            if n % 2 == 0 && n < 8 {
                let hoisted0 = singleton!(outside, db, State);
                State::set_bits(outside, hoisted0, db)
                    .unwrap()
                    .to(changes[n / 2 - 1]);
            }
        });
    });
}

#[salsa::tracked(persist, returns(copy))]
fn native_output_variant_root<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    key: salsa::Branded<'db, 'b, Key<'db>>,
) -> Result<bool, salsa::Stopped> {
    query.db().record("native_output_variant_root");
    native_output::in_query(query, key)?;
    Ok(*Order::reversed_in(Order::get_in(query).unwrap(), query))
}

fn read_native_output_variant(
    outside: &mut salsa::Outside<Db>,
    db: &Db,
    mode: u32,
    reversed: bool,
    bits: u32,
) {
    let key = new_key(outside, db, mode);
    assert_eq!(ask!(outside, db, native_output_variant_root, key), reversed);
    #[cfg(feature = "accumulator")]
    assert_eq!(
        accumulated!(outside, db, native_output_variant_root, Diagnostic, key)
            .iter()
            .map(|d| d.0)
            .collect::<Vec<_>>(),
        if mode == 0 {
            vec![40, 10 + bits, 50 + bits]
        } else {
            vec![10 + bits, 50 + bits]
        }
    );
    #[cfg(not(feature = "accumulator"))]
    let _ = bits;
}

#[test]
fn retained_native_output_contributors_preserve_snapshot_reuse() {
    const TEST: &str = "retained_native_output_contributors_preserve_snapshot_reuse";
    let mut cases = Vec::new();
    for format in 0..FORMATS {
        for mode in [0, 1] {
            cases.push((format, mode));
        }
    }
    process::each(TEST, &cases, |&(format, mode)| {
        restarts(TEST, format, 4, |n, outside, db| match n {
            0 => {
                make!(outside, db, State, 0);
                make!(outside, db, Order, false);
                read_native_output_variant(outside, db, mode, false, 0);
                salsa::Database::record_memo_layer(db, outside);
                let hoisted0 = singleton!(outside, db, Order);
                Order::set_reversed(outside, hoisted0, db).unwrap().to(true);
                read_native_output_variant(outside, db, mode, true, 0);
                salsa::PersistenceExt::keep_variants(db, outside);
                let hoisted0 = singleton!(outside, db, Order);
                Order::set_reversed(outside, hoisted0, db)
                    .unwrap()
                    .to(false);
                let _layer = salsa::Database::end_memo_layer(db, outside);
                read_native_output_variant(outside, db, mode, false, 0);
            }
            1 => {}
            2 => {
                let hoisted0 = singleton!(outside, db, Order);
                Order::set_reversed(outside, hoisted0, db).unwrap().to(true);
                db.executed.lock().unwrap().clear();
                read_native_output_variant(outside, db, mode, true, 0);
                assert_executed(db, &[]);
            }
            _ => {
                read_native_output_variant(outside, db, mode, true, 0);
                assert_executed(db, &[]);
                // The reused graph still observes changed fields in later revisions.
                let hoisted0 = singleton!(outside, db, State);
                State::set_bits(outside, hoisted0, db).unwrap().to(2);
                read_native_output_variant(outside, db, mode, true, 2);
            }
        });
    });
}

#[salsa::tracked(returns(clone))]
fn transient_producer<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
) -> Result<NativeValue, salsa::Stopped> {
    query.db().record("transient_producer");
    let bits = *State::bits_in(State::get_in(query).unwrap(), query);
    #[cfg(feature = "accumulator")]
    TransientDiagnostic(bits).accumulate_in(query);
    #[cfg(not(feature = "accumulator"))]
    let _ = bits;
    Ok(NativeValue(0))
}

#[salsa::tracked(persist, returns(copy))]
fn transient_root<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
) -> Result<u32, salsa::Stopped> {
    query.db().record("transient_root");
    Ok(*State::bits_in(State::get_in(query).unwrap(), query)
        + transient_producer::in_query(query)?.0)
}

fn read_transient(outside: &mut salsa::Outside<Db>, db: &Db, bits: u32) {
    assert_eq!(ask!(outside, db, transient_root), bits);
    #[cfg(feature = "accumulator")]
    assert_eq!(
        accumulated!(outside, db, transient_root, TransientDiagnostic)
            .iter()
            .map(|d| d.0)
            .collect::<Vec<_>>(),
        [bits]
    );
}

#[test]
fn live_native_payload_variants_do_not_require_a_disk_codec() {
    let (mut db, mut outside) = Db::open();
    make!(outside, &db, State, 0);
    read_transient(&mut outside, &db, 0);
    for _ in 0..2 {
        salsa::Database::record_memo_layer(&mut db, &mut outside);
        let hoisted0 = singleton!(outside, &db, State);
        State::set_bits(&mut outside, hoisted0, &mut db)
            .unwrap()
            .to(1);
        read_transient(&mut outside, &db, 1);
        salsa::PersistenceExt::keep_variants(&db, &mut outside);
        let hoisted0 = singleton!(outside, &db, State);
        State::set_bits(&mut outside, hoisted0, &mut db)
            .unwrap()
            .to(0);
        let _layer = salsa::Database::end_memo_layer(&mut db, &mut outside);
        read_transient(&mut outside, &db, 0);
        let hoisted0 = singleton!(outside, &db, State);
        State::set_bits(&mut outside, hoisted0, &mut db)
            .unwrap()
            .to(1);
        db.executed.lock().unwrap().clear();
        read_transient(&mut outside, &db, 1);
        assert_executed(&db, &[]);
        // Header reuse never publishes an arbitrary native return value.
        ask!(outside, &db, transient_producer);
        assert_executed(&db, &["transient_producer"]);
        let hoisted0 = singleton!(outside, &db, State);
        State::set_bits(&mut outside, hoisted0, &mut db)
            .unwrap()
            .to(0);
        read_transient(&mut outside, &db, 0);
    }
}

#[salsa::tracked(returns(clone))]
fn transient_key_producer<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    key: salsa::Branded<'db, 'b, TransientKey<'db>>,
) -> Result<NativeValue, salsa::Stopped> {
    query.db().record("transient_key_producer");
    let value = *State::bits_in(State::get_in(query).unwrap(), query)
        + TransientKey::n_in(query.slotted(key), query).0;
    #[cfg(feature = "accumulator")]
    Diagnostic(value).accumulate_in(query);
    #[cfg(not(feature = "accumulator"))]
    let _ = value;
    Ok(NativeValue(0))
}

#[salsa::tracked(persist, returns(copy))]
fn transient_key_root<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
) -> Result<u32, salsa::Stopped> {
    query.db().record("transient_key_root");
    let state = State::get_in(query).unwrap().key();
    let bits = *State::bits_in(State::get_in(query).unwrap(), query);
    let key = *transient_key::in_query(query, state, 7)?;
    let key = query.attach::<TransientKey<'static>>(key).unwrap();
    Ok(bits + transient_key_producer::in_query(query, key)?.0)
}

#[test]
fn live_native_payload_variants_do_not_require_an_argument_codec() {
    let (mut db, mut outside) = Db::open();
    make!(outside, &db, State, 0);
    assert_eq!(ask!(outside, &db, transient_key_root), 0);
    salsa::Database::record_memo_layer(&mut db, &mut outside);
    let hoisted0 = singleton!(outside, &db, State);
    State::set_bits(&mut outside, hoisted0, &mut db)
        .unwrap()
        .to(1);
    assert_eq!(ask!(outside, &db, transient_key_root), 1);
    salsa::PersistenceExt::keep_variants(&db, &mut outside);
    let hoisted0 = singleton!(outside, &db, State);
    State::set_bits(&mut outside, hoisted0, &mut db)
        .unwrap()
        .to(0);
    let _layer = salsa::Database::end_memo_layer(&mut db, &mut outside);
    assert_eq!(ask!(outside, &db, transient_key_root), 0);
    let hoisted0 = singleton!(outside, &db, State);
    State::set_bits(&mut outside, hoisted0, &mut db)
        .unwrap()
        .to(1);
    db.executed.lock().unwrap().clear();
    assert_eq!(ask!(outside, &db, transient_key_root), 1);
    #[cfg(feature = "accumulator")]
    assert_eq!(
        accumulated!(outside, &db, transient_key_root, Diagnostic)
            .iter()
            .map(|d| d.0)
            .collect::<Vec<_>>(),
        [8]
    );
    assert_executed(&db, &[]);
}

#[test]
fn native_argument_variants_reject_reused_slots_and_restart() {
    const TEST: &str = "native_argument_variants_reject_reused_slots_and_restart";
    process::each(TEST, &[false, true], |&restart| {
        // Native identity guards must never be written into disk variants, so a restart is a format of its own; without one the keys
        // are reused by the same database.
        restarts(
            TEST,
            if restart { 1 } else { FORMATS },
            2,
            |n, outside, db| {
                if n == 0 {
                    make!(outside, db, State, 0);
                    let original = transient_key_of(outside, db, 7).id();
                    assert_eq!(ask!(outside, db, transient_key_root), 0);
                    salsa::Database::record_memo_layer(db, outside);
                    let hoisted0 = singleton!(outside, db, State);
                    State::set_bits(outside, hoisted0, db).unwrap().to(1);
                    assert_eq!(ask!(outside, db, transient_key_root), 1);
                    salsa::PersistenceExt::keep_variants(db, outside);
                    let hoisted0 = singleton!(outside, db, State);
                    State::set_bits(outside, hoisted0, db).unwrap().to(0);
                    let _layer = salsa::Database::end_memo_layer(db, outside);
                    assert_eq!(ask!(outside, db, transient_key_root), 0);
                    if !restart {
                        for n in 10..30 {
                            let hoisted0 = singleton!(outside, db, State);
                            State::set_bits(outside, hoisted0, db).unwrap().to(n);
                            transient_key_of(outside, db, n);
                        }
                        assert_ne!(transient_key_of(outside, db, 7).id(), original);
                    }
                } else {
                    let hoisted0 = singleton!(outside, db, State);
                    State::set_bits(outside, hoisted0, db).unwrap().to(1);
                    db.executed.lock().unwrap().clear();
                    assert_eq!(ask!(outside, db, transient_key_root), 1);
                    #[cfg(feature = "accumulator")]
                    assert_eq!(
                        accumulated!(outside, db, transient_key_root, Diagnostic)
                            .iter()
                            .map(|d| d.0)
                            .collect::<Vec<_>>(),
                        [8]
                    );
                    assert_executed(db, &["transient_key_root", "transient_key_producer"]);
                }
            },
        );
    });
}

#[salsa::tracked(returns(clone))]
fn native_output_only<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
) -> Result<NativeValue, salsa::Stopped> {
    query.db().record("native_output_only");
    let bits = *State::bits_in(State::get_in(query).unwrap(), query);
    SavedScratch::new_in(query, bits % 2);
    #[cfg(feature = "accumulator")]
    Diagnostic(60 + bits).accumulate_in(query);
    Ok(NativeValue(0))
}

#[salsa::tracked(persist, returns(copy))]
fn native_output_only_root<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
) -> Result<u32, salsa::Stopped> {
    query.db().record("native_output_only_root");
    Ok(*State::bits_in(State::get_in(query).unwrap(), query)
        + native_output_only::in_query(query)?.0)
}

fn read_output_only(outside: &mut salsa::Outside<Db>, db: &Db, bits: u32) {
    assert_eq!(ask!(outside, db, native_output_only_root), bits);
    #[cfg(feature = "accumulator")]
    assert_eq!(
        accumulated!(outside, db, native_output_only_root, Diagnostic)
            .iter()
            .map(|d| d.0)
            .collect::<Vec<_>>(),
        [60 + bits]
    );
}

#[test]
fn retained_diagnostics_reuse_despite_changed_unobserved_fields() {
    const TEST: &str = "retained_diagnostics_reuse_despite_changed_unobserved_fields";
    process::each(TEST, &(0..=FORMATS).collect::<Vec<_>>(), |&format| {
        restarts(TEST, format, 2, |n, outside, db| {
            if n == 0 {
                make!(outside, db, State, 0);
                salsa::PersistenceExt::keep_fields_over_layers::<SavedScratch<'static>, (u32,)>(
                    db, outside,
                );
                read_output_only(outside, db, 0);
                salsa::Database::record_memo_layer(db, outside);
                let hoisted0 = singleton!(outside, db, State);
                State::set_bits(outside, hoisted0, db).unwrap().to(1);
                read_output_only(outside, db, 1);
                salsa::PersistenceExt::keep_variants(db, outside);
                let hoisted0 = singleton!(outside, db, State);
                State::set_bits(outside, hoisted0, db).unwrap().to(0);
                let _layer = salsa::Database::end_memo_layer(db, outside);
                read_output_only(outside, db, 0);
                let hoisted0 = singleton!(outside, db, State);
                State::set_bits(outside, hoisted0, db).unwrap().to(2);
                read_output_only(outside, db, 2);
            } else {
                let hoisted0 = singleton!(outside, db, State);
                State::set_bits(outside, hoisted0, db).unwrap().to(1);
                db.executed.lock().unwrap().clear();
                read_output_only(outside, db, 1);
                assert_executed(db, &[]);
            }
        });
    });
}

#[test]
fn native_output_variants_reuse_equal_fields_with_new_revision_stamps() {
    let (mut db, mut outside) = Db::open();
    make!(outside, &db, State, 0);
    salsa::PersistenceExt::keep_fields_over_layers::<SavedScratch<'static>, (u32,)>(
        &mut db,
        &mut outside,
    );
    read_output_only(&mut outside, &db, 0);
    salsa::Database::record_memo_layer(&mut db, &mut outside);
    let hoisted0 = singleton!(outside, &db, State);
    State::set_bits(&mut outside, hoisted0, &mut db)
        .unwrap()
        .to(1);
    read_output_only(&mut outside, &db, 1);
    salsa::PersistenceExt::keep_variants(&db, &mut outside);
    let hoisted0 = singleton!(outside, &db, State);
    State::set_bits(&mut outside, hoisted0, &mut db)
        .unwrap()
        .to(0);
    let _layer = salsa::Database::end_memo_layer(&mut db, &mut outside);
    read_output_only(&mut outside, &db, 0);
    for bits in [2, 3] {
        let hoisted0 = singleton!(outside, &db, State);
        State::set_bits(&mut outside, hoisted0, &mut db)
            .unwrap()
            .to(bits);
        read_output_only(&mut outside, &db, bits);
    }
    let hoisted0 = singleton!(outside, &db, State);
    State::set_bits(&mut outside, hoisted0, &mut db)
        .unwrap()
        .to(1);
    db.executed.lock().unwrap().clear();
    read_output_only(&mut outside, &db, 1);
    assert_executed(&db, &[]);
}

#[test]
fn native_output_variants_reuse_equal_fields_after_restart() {
    const TEST: &str = "native_output_variants_reuse_equal_fields_after_restart";
    process::each(TEST, &(0..FORMATS).collect::<Vec<_>>(), |&format| {
        restarts(TEST, format, 4, |n, outside, db| match n {
            0 => {
                make!(outside, db, State, 0);
                salsa::PersistenceExt::keep_fields_over_layers::<SavedScratch<'static>, (u32,)>(
                    db, outside,
                );
                read_output_only(outside, db, 0);
                salsa::Database::record_memo_layer(db, outside);
                let hoisted0 = singleton!(outside, db, State);
                State::set_bits(outside, hoisted0, db).unwrap().to(1);
                read_output_only(outside, db, 1);
                salsa::PersistenceExt::keep_variants(db, outside);
                let hoisted0 = singleton!(outside, db, State);
                State::set_bits(outside, hoisted0, db).unwrap().to(0);
                let _layer = salsa::Database::end_memo_layer(db, outside);
                read_output_only(outside, db, 0);
                for bits in [2, 3] {
                    let hoisted0 = singleton!(outside, db, State);
                    State::set_bits(outside, hoisted0, db).unwrap().to(bits);
                    read_output_only(outside, db, bits);
                }
            }
            // Re-saving an unread variant must retain the guards as well.
            1 => {}
            2 => {
                let hoisted0 = singleton!(outside, db, State);
                State::set_bits(outside, hoisted0, db).unwrap().to(1);
                read_output_only(outside, db, 1);
                assert_executed(db, &[]);
            }
            _ => {
                read_output_only(outside, db, 1);
                assert_executed(db, &[]);
            }
        });
    });
}

#[cfg(feature = "accumulator")]
#[test]
fn damaged_creator_guards_preserve_independent_diagnostics() {
    #[derive(serde::Deserialize)]
    struct GuardedVariant {
        _reads: serde::de::IgnoredAny,
        _memo: serde::de::IgnoredAny,
        fingerprints: Vec<u64>,
    }

    fn guarded_variant(value: &serde_json::Value) -> Option<(Vec<u8>, Vec<u64>)> {
        match value {
            serde_json::Value::Object(entries) => entries.iter().find_map(|(key, value)| {
                if key.starts_with("kept:") {
                    value.as_array()?.iter().find_map(|entry| {
                        let bytes: Vec<u8> = serde_json::from_value(entry.get(1)?.clone()).ok()?;
                        let guarded: GuardedVariant = rmp_serde::from_slice(&bytes).ok()?;
                        Some((bytes, guarded.fingerprints))
                    })
                } else {
                    guarded_variant(value)
                }
            }),
            serde_json::Value::Array(values) => values.iter().find_map(guarded_variant),
            _ => None,
        }
    }

    const TEST: &str = "damaged_creator_guards_preserve_independent_diagnostics";
    process::each(TEST, &[0, 1, 2, 3, 4], |&damage| {
        // The first process saves the state with its guards damaged; the second restores that.
        process::across_restart(
            TEST,
            || {
                let (mut db, mut outside) = Db::open();
                make!(outside, &db, State, 0);
                salsa::PersistenceExt::keep_fields_over_layers::<SavedScratch<'static>, (u32,)>(
                    &mut db,
                    &mut outside,
                );
                read_output_only(&mut outside, &db, 0);
                salsa::Database::record_memo_layer(&mut db, &mut outside);
                let hoisted0 = singleton!(outside, &db, State);
                State::set_bits(&mut outside, hoisted0, &mut db)
                    .unwrap()
                    .to(1);
                read_output_only(&mut outside, &db, 1);
                salsa::PersistenceExt::keep_variants(&db, &mut outside);
                let hoisted0 = singleton!(outside, &db, State);
                State::set_bits(&mut outside, hoisted0, &mut db)
                    .unwrap()
                    .to(0);
                let _layer = salsa::Database::end_memo_layer(&mut db, &mut outside);
                read_output_only(&mut outside, &db, 0);
                let hoisted0 = singleton!(outside, &db, State);
                State::set_bits(&mut outside, hoisted0, &mut db)
                    .unwrap()
                    .to(3);
                read_output_only(&mut outside, &db, 3);

                let text = serde_json::to_string(&salsa::PersistenceExt::as_serialize(
                    &mut db,
                    &mut outside,
                ))
                .unwrap();
                let (original, fingerprints) =
                    guarded_variant(&serde_json::from_str(&text).unwrap())
                        .expect("saved output guards");
                assert_eq!(fingerprints.len(), 1);
                let suffix = rmp_serde::to_vec(&fingerprints).unwrap();
                assert!(original.ends_with(&suffix));
                let damaged = match damage {
                    0 => vec![],
                    1 => vec![fingerprints[0]; 2],
                    _ => vec![fingerprints[0] ^ 1],
                };
                let mut bytes = original[..original.len() - suffix.len()].to_vec();
                match damage {
                    3 => bytes.push(0xc0), // Explicitly absent guards.
                    4 => {
                        // An old two-element variant cannot prove creator ownership.
                        assert_eq!(bytes[0], 0x93);
                        bytes[0] = 0x92;
                    }
                    _ => bytes.extend(rmp_serde::to_vec(&damaged).unwrap()),
                }
                // Replace only the payload, preserving ingredient entry order and all
                // other snapshot metadata.
                text.replace(
                    &serde_json::to_string(&original).unwrap(),
                    &serde_json::to_string(&bytes).unwrap(),
                )
            },
            |text: String| {
                let (mut restored, mut outside) = Db::open();
                salsa::PersistenceExt::deserialize(
                    &mut restored,
                    &mut outside,
                    &mut serde_json::Deserializer::from_str(&text),
                )
                .unwrap();
                let hoisted0 = singleton!(outside, &restored, State);
                State::set_bits(&mut outside, hoisted0, &mut restored)
                    .unwrap()
                    .to(1);
                read_output_only(&mut outside, &restored, 1);
                assert_executed(&restored, &[]);
                // The historical diagnostics did not validate the creator's scalar memo.
                assert_eq!(ask!(outside, &restored, native_output_only).0, 0);
                assert_executed(&restored, &["native_output_only"]);
            },
        );
    });
}

#[salsa::tracked(returns(clone))]
fn native_output_with_reader<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
) -> Result<NativeValue, salsa::Stopped> {
    query.db().record("native_output_with_reader");
    let bits = *State::bits_in(State::get_in(query).unwrap(), query);
    let scratch = SavedScratch::new_in(query, bits % 2);
    output_leaf::in_query(query, scratch.slotted().key())?;
    #[cfg(feature = "accumulator")]
    Diagnostic(80 + bits).accumulate_in(query);
    Ok(NativeValue(0))
}

#[salsa::tracked(persist, returns(copy))]
fn native_output_with_reader_root<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
) -> Result<u32, salsa::Stopped> {
    query.db().record("native_output_with_reader_root");
    Ok(*State::bits_in(State::get_in(query).unwrap(), query)
        + native_output_with_reader::in_query(query)?.0)
}

#[cfg(feature = "accumulator")]
#[test]
fn tracing_rejected_output_variants_does_not_refresh_stale_fields() {
    const TEST: &str = "tracing_rejected_output_variants_does_not_refresh_stale_fields";
    fn run() -> Vec<String> {
        let (mut db, mut outside) = Db::open();
        make!(outside, &db, State, 0);
        salsa::PersistenceExt::keep_fields_over_layers::<SavedScratch<'static>, (u32,)>(
            &mut db,
            &mut outside,
        );
        assert_eq!(ask!(outside, &db, native_output_with_reader_root), 0);
        salsa::Database::record_memo_layer(&mut db, &mut outside);
        let hoisted0 = singleton!(outside, &db, State);
        State::set_bits(&mut outside, hoisted0, &mut db)
            .unwrap()
            .to(1);
        assert_eq!(ask!(outside, &db, native_output_with_reader_root), 1);
        salsa::PersistenceExt::keep_variants(&db, &mut outside);
        let hoisted0 = singleton!(outside, &db, State);
        State::set_bits(&mut outside, hoisted0, &mut db)
            .unwrap()
            .to(0);
        let _layer = salsa::Database::end_memo_layer(&mut db, &mut outside);
        assert_eq!(ask!(outside, &db, native_output_with_reader_root), 0);
        let hoisted0 = singleton!(outside, &db, State);
        State::set_bits(&mut outside, hoisted0, &mut db)
            .unwrap()
            .to(2);
        assert_eq!(ask!(outside, &db, native_output_with_reader_root), 2);
        let hoisted0 = singleton!(outside, &db, State);
        State::set_bits(&mut outside, hoisted0, &mut db)
            .unwrap()
            .to(1);
        db.executed.lock().unwrap().clear();
        assert_eq!(ask!(outside, &db, native_output_with_reader_root), 1);
        #[cfg(feature = "accumulator")]
        assert_eq!(
            accumulated!(outside, &db, native_output_with_reader_root, Diagnostic)
                .iter()
                .map(|d| d.0)
                .collect::<Vec<_>>(),
            [81, 11]
        );
        db.executed
            .lock()
            .unwrap()
            .iter()
            .map(|name| name.to_string())
            .collect()
    }

    // Each run has a process of its own, as it has a database of its own.
    let ran = process::each(TEST, &[false, true], |&traced| {
        if traced {
            let subscriber = tracing_subscriber::fmt()
                .with_max_level(tracing::Level::DEBUG)
                .with_writer(std::io::sink)
                .finish();
            tracing::subscriber::with_default(subscriber, run)
        } else {
            run()
        }
    });
    assert_eq!(ran[1], ran[0], "debug tracing must preserve execution");
}

#[test]
fn retained_descendant_diagnostics_do_not_require_live_fields() {
    const TEST: &str = "retained_descendant_diagnostics_do_not_require_live_fields";
    process::each(TEST, &(0..FORMATS).collect::<Vec<_>>(), |&format| {
        restarts(TEST, format, 2, |n, outside, db| {
            if n == 0 {
                make!(outside, db, State, 0);
                salsa::PersistenceExt::keep_fields_over_layers::<SavedScratch<'static>, (u32,)>(
                    db, outside,
                );
                assert_eq!(ask!(outside, db, native_output_with_reader_root), 0);
                salsa::Database::record_memo_layer(db, outside);
                let hoisted0 = singleton!(outside, db, State);
                State::set_bits(outside, hoisted0, db).unwrap().to(1);
                assert_eq!(ask!(outside, db, native_output_with_reader_root), 1);
                salsa::PersistenceExt::keep_variants(db, outside);
                let hoisted0 = singleton!(outside, db, State);
                State::set_bits(outside, hoisted0, db).unwrap().to(0);
                let _layer = salsa::Database::end_memo_layer(db, outside);
                assert_eq!(ask!(outside, db, native_output_with_reader_root), 0);
                let hoisted0 = singleton!(outside, db, State);
                State::set_bits(outside, hoisted0, db).unwrap().to(2);
                assert_eq!(ask!(outside, db, native_output_with_reader_root), 2);
            } else {
                let hoisted0 = singleton!(outside, db, State);
                State::set_bits(outside, hoisted0, db).unwrap().to(1);
                assert_eq!(ask!(outside, db, native_output_with_reader_root), 1);
                #[cfg(feature = "accumulator")]
                assert_eq!(
                    accumulated!(outside, db, native_output_with_reader_root, Diagnostic)
                        .iter()
                        .map(|d| d.0)
                        .collect::<Vec<_>>(),
                    [81, 11]
                );
                assert_executed(db, &[]);
                // A scalar fetch must still reconstruct the native creator. This also
                // checks that diagnostic validation never read-locked its stale fields.
                assert_eq!(ask!(outside, db, native_output_with_reader).0, 0);
                assert_executed(db, &["native_output_with_reader"]);
                #[cfg(feature = "accumulator")]
                assert_eq!(
                    accumulated!(outside, db, native_output_with_reader, Diagnostic)
                        .iter()
                        .map(|d| d.0)
                        .collect::<Vec<_>>(),
                    [81, 11]
                );
            }
        });
    });
}

#[salsa::tracked(persist)]
struct HistoricalOutput<'db> {
    name: u32,
    #[tracked]
    #[returns(copy)]
    value: u32,
}

#[salsa::tracked(persist, returns(copy))]
fn historical_shared<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    output: salsa::Branded<'db, 'b, HistoricalOutput<'db>>,
) -> Result<u32, salsa::Stopped> {
    query.db().record("historical_shared");
    let value = HistoricalOutput::value_in(query.slotted(output), query);
    #[cfg(feature = "accumulator")]
    Diagnostic(400 + value).accumulate_in(query);
    Ok(value)
}

#[salsa::tracked(persist, returns(copy))]
fn historical_left<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    output: salsa::Branded<'db, 'b, HistoricalOutput<'db>>,
) -> Result<u32, salsa::Stopped> {
    query.db().record("historical_left");
    let value = HistoricalOutput::value_in(query.slotted(output), query);
    #[cfg(feature = "accumulator")]
    Diagnostic(200 + value).accumulate_in(query);
    #[cfg(not(feature = "accumulator"))]
    let _ = value;
    Ok(*historical_shared::in_query(query, output)?)
}

#[salsa::tracked(persist, returns(copy))]
fn historical_right<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    output: salsa::Branded<'db, 'b, HistoricalOutput<'db>>,
) -> Result<u32, salsa::Stopped> {
    query.db().record("historical_right");
    let value = HistoricalOutput::value_in(query.slotted(output), query);
    #[cfg(feature = "accumulator")]
    Diagnostic(300 + value).accumulate_in(query);
    #[cfg(not(feature = "accumulator"))]
    let _ = value;
    Ok(*historical_shared::in_query(query, output)?)
}

#[salsa::tracked(returns(clone))]
fn historical_creator<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
) -> Result<NativeValue, salsa::Stopped> {
    query.db().record("historical_creator");
    let bits = *State::bits_in(State::get_in(query).unwrap(), query);
    let output = HistoricalOutput::new_in(query, bits % 3, bits);
    #[cfg(feature = "accumulator")]
    Diagnostic(100 + bits).accumulate_in(query);
    if bits % 2 == 1 {
        historical_left::in_query(query, output.slotted().key())?;
        historical_right::in_query(query, output.slotted().key())?;
    } else {
        historical_right::in_query(query, output.slotted().key())?;
        historical_left::in_query(query, output.slotted().key())?;
    }
    Ok(NativeValue(0))
}

#[salsa::tracked(persist, returns(copy))]
fn historical_root<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
) -> Result<u32, salsa::Stopped> {
    query.db().record("historical_root");
    Ok(*State::bits_in(State::get_in(query).unwrap(), query)
        + historical_creator::in_query(query)?.0)
}

#[salsa::tracked(persist, returns(copy))]
fn historical_wrapper<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
) -> Result<u32, salsa::Stopped> {
    query.db().record("historical_wrapper");
    Ok(*historical_root::in_query(query)?)
}

#[salsa::tracked(persist, returns(copy))]
fn historical_value_child<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
) -> Result<u32, salsa::Stopped> {
    query.db().record("historical_value_child");
    Ok(historical_creator::in_query(query)?.0)
}

#[salsa::tracked(persist, returns(copy))]
fn historical_value_parent<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
) -> Result<bool, salsa::Stopped> {
    query.db().record("historical_value_parent");
    historical_value_child::in_query(query)?;
    Ok(*Order::reversed_in(Order::get_in(query).unwrap(), query))
}

#[test_log::test]
fn changed_historical_diagnostics_preserve_scalar_parent_reuse() {
    const TEST: &str = "changed_historical_diagnostics_preserve_scalar_parent_reuse";
    let mut cases = Vec::new();
    for adopt_first in [false, true] {
        for format in 0..=FORMATS {
            cases.push((adopt_first, format));
        }
    }
    process::each(TEST, &cases, |&(adopt_first, format)| {
        // The graph is built; with `adopt_first` the exact historical graph is adopted first, then it is changed; each is a restart.
        let stages = 2 + adopt_first as usize;
        restarts(TEST, format, stages, |n, outside, db| {
            if n == 0 {
                make!(outside, db, State, 0);
                make!(outside, db, Order, false);
                assert!(!ask!(outside, db, historical_value_parent));
                salsa::Database::record_memo_layer(db, outside);
                let hoisted0 = singleton!(outside, db, State);
                State::set_bits(outside, hoisted0, db).unwrap().to(1);
                let hoisted0 = singleton!(outside, db, Order);
                Order::set_reversed(outside, hoisted0, db).unwrap().to(true);
                assert!(ask!(outside, db, historical_value_parent));
                salsa::PersistenceExt::keep_variants(db, outside);
                let hoisted0 = singleton!(outside, db, State);
                State::set_bits(outside, hoisted0, db).unwrap().to(0);
                let hoisted0 = singleton!(outside, db, Order);
                Order::set_reversed(outside, hoisted0, db)
                    .unwrap()
                    .to(false);
                let _layer = salsa::Database::end_memo_layer(db, outside);
                assert!(!ask!(outside, db, historical_value_parent));
                let hoisted0 = singleton!(outside, db, State);
                State::set_bits(outside, hoisted0, db).unwrap().to(2);
                assert!(!ask!(outside, db, historical_value_parent));
            }
            // First adopt the exact historical graph. Its scalar dependency on the
            // equal-valued child must survive adoption and another restart.
            if adopt_first && n == 1 {
                let hoisted0 = singleton!(outside, db, State);
                State::set_bits(outside, hoisted0, db).unwrap().to(1);
                let hoisted0 = singleton!(outside, db, Order);
                Order::set_reversed(outside, hoisted0, db).unwrap().to(true);
                db.executed.lock().unwrap().clear();
                assert!(ask!(outside, db, historical_value_parent));
                #[cfg(feature = "accumulator")]
                assert_eq!(
                    accumulated!(outside, db, historical_value_parent, Diagnostic)
                        .iter()
                        .map(|d| d.0)
                        .collect::<Vec<_>>(),
                    [101, 201, 401, 301]
                );
                assert!(
                    !db.executed
                        .lock()
                        .unwrap()
                        .contains(&"historical_value_parent")
                );
            }
            if n + 1 == stages {
                let hoisted0 = singleton!(outside, db, State);
                State::set_bits(outside, hoisted0, db).unwrap().to(3);
                if !adopt_first {
                    let hoisted0 = singleton!(outside, db, Order);
                    Order::set_reversed(outside, hoisted0, db).unwrap().to(true);
                }
                db.executed.lock().unwrap().clear();
                assert!(ask!(outside, db, historical_value_parent));
                #[cfg(feature = "accumulator")]
                assert_eq!(
                    accumulated!(outside, db, historical_value_parent, Diagnostic)
                        .iter()
                        .map(|d| d.0)
                        .collect::<Vec<_>>(),
                    [103, 203, 403, 303]
                );
                {
                    let mut executed = db.executed.lock().unwrap();
                    assert!(
                        !executed.contains(&"historical_value_parent"),
                        "format={format}, adopt_first={adopt_first}, executed={executed:?}"
                    );
                    // Refreshing the native child's equal value may itself prove
                    // the persisted child current. Either route must spare the parent.
                    assert!(
                        executed
                            .iter()
                            .filter(|&&name| name == "historical_value_child")
                            .count()
                            <= 1
                    );
                    executed.retain(|&name| name != "historical_value_child");
                }
                assert_executed(
                    db,
                    &[
                        "historical_creator",
                        "historical_left",
                        "historical_shared",
                        "historical_right",
                    ],
                );
            }
        });
    });
}

#[test]
fn historical_diagnostics_survive_replaced_outputs_and_shared_descendants() {
    const TEST: &str = "historical_diagnostics_survive_replaced_outputs_and_shared_descendants";
    process::each(TEST, &(0..=FORMATS).collect::<Vec<_>>(), |&format| {
        // Preserve unread snapshots without looking up deleted node keys: two restarts come before anything is asked.
        restarts(TEST, format, 3, |n, outside, db| {
            if n == 0 {
                make!(outside, db, State, 0);
                assert_eq!(ask!(outside, db, historical_root), 0);
                salsa::Database::record_memo_layer(db, outside);
                let hoisted0 = singleton!(outside, db, State);
                State::set_bits(outside, hoisted0, db).unwrap().to(1);
                assert_eq!(ask!(outside, db, historical_root), 1);
                salsa::PersistenceExt::keep_variants(db, outside);
                let hoisted0 = singleton!(outside, db, State);
                State::set_bits(outside, hoisted0, db).unwrap().to(0);
                let _layer = salsa::Database::end_memo_layer(db, outside);
                assert_eq!(ask!(outside, db, historical_root), 0);
                let hoisted0 = singleton!(outside, db, State);
                State::set_bits(outside, hoisted0, db).unwrap().to(2);
                assert_eq!(ask!(outside, db, historical_root), 2);
            }
            if n < 2 {
                return;
            }
            let hoisted0 = singleton!(outside, db, State);
            State::set_bits(outside, hoisted0, db).unwrap().to(1);
            db.executed.lock().unwrap().clear();
            #[cfg(feature = "accumulator")]
            {
                // Contributions alone do not need to resurrect their tracked keys.
                let retained = accumulated!(outside, db, historical_creator, Diagnostic);
                assert_eq!(
                    retained.iter().map(|d| d.0).collect::<Vec<_>>(),
                    [101, 201, 401, 301]
                );
                assert_executed(db, &[]);
                assert_eq!(ask!(outside, db, historical_root), 1);
                assert_executed(db, &[]);
                assert_eq!(
                    accumulated!(outside, db, historical_root, Diagnostic)
                        .iter()
                        .map(|d| d.0)
                        .collect::<Vec<_>>(),
                    [101, 201, 401, 301]
                );
                // Replacing a creator memo must not invalidate borrowed diagnostics.
                ask!(outside, db, historical_creator);
                assert_eq!(
                    retained.iter().map(|d| d.0).collect::<Vec<_>>(),
                    [101, 201, 401, 301]
                );
            }
            #[cfg(not(feature = "accumulator"))]
            {
                assert_eq!(ask!(outside, db, historical_root), 1);
                // Without historical contributions, the native creator must
                // rebuild its replaced outputs before scalar reuse is possible.
                assert_executed(db, &["historical_creator", "historical_root"]);
            }
            // Invalidating external reads must invalidate the historical graph too.
            let hoisted0 = singleton!(outside, db, State);
            State::set_bits(outside, hoisted0, db).unwrap().to(4);
            assert_eq!(ask!(outside, db, historical_root), 4);
            #[cfg(feature = "accumulator")]
            assert_eq!(
                accumulated!(outside, db, historical_root, Diagnostic)
                    .iter()
                    .map(|d| d.0)
                    .collect::<Vec<_>>(),
                [104, 304, 404, 204]
            );
        });
    });
}

#[test]
fn retained_snapshots_can_be_captured_by_new_callers() {
    restarts(
        "retained_snapshots_can_be_captured_by_new_callers",
        1,
        2,
        |n, outside, db| {
            if n == 0 {
                make!(outside, db, State, 0);
                ask!(outside, db, historical_root);
                salsa::Database::record_memo_layer(db, outside);
                let hoisted0 = singleton!(outside, db, State);
                State::set_bits(outside, hoisted0, db).unwrap().to(1);
                ask!(outside, db, historical_root);
                salsa::PersistenceExt::keep_variants(db, outside);
                let hoisted0 = singleton!(outside, db, State);
                State::set_bits(outside, hoisted0, db).unwrap().to(0);
                let _layer = salsa::Database::end_memo_layer(db, outside);
                ask!(outside, db, historical_root);
                let hoisted0 = singleton!(outside, db, State);
                State::set_bits(outside, hoisted0, db).unwrap().to(2);
                ask!(outside, db, historical_root);
                salsa::Database::record_memo_layer(db, outside);
                let hoisted0 = singleton!(outside, db, State);
                State::set_bits(outside, hoisted0, db).unwrap().to(1);
                assert_eq!(ask!(outside, db, historical_wrapper), 1);
                salsa::PersistenceExt::keep_variants(db, outside);
                let hoisted0 = singleton!(outside, db, State);
                State::set_bits(outside, hoisted0, db).unwrap().to(2);
                let _layer = salsa::Database::end_memo_layer(db, outside);
                ask!(outside, db, historical_root);
            } else {
                let hoisted0 = singleton!(outside, db, State);
                State::set_bits(outside, hoisted0, db).unwrap().to(1);
                assert_eq!(ask!(outside, db, historical_wrapper), 1);
                #[cfg(feature = "accumulator")]
                assert_eq!(
                    accumulated!(outside, db, historical_wrapper, Diagnostic)
                        .iter()
                        .map(|d| d.0)
                        .collect::<Vec<_>>(),
                    [101, 201, 401, 301]
                );
                #[cfg(feature = "accumulator")]
                assert_executed(db, &[]);
                #[cfg(not(feature = "accumulator"))]
                assert_executed(db, &["historical_creator", "historical_root"]);
            }
        },
    );
}

#[salsa::tracked(returns(clone))]
fn historical_transient<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
) -> Result<NativeValue, salsa::Stopped> {
    query.db().record("historical_transient");
    let bits = *State::bits_in(State::get_in(query).unwrap(), query);
    #[cfg(feature = "accumulator")]
    TransientDiagnostic(600 + bits).accumulate_in(query);
    #[cfg(not(feature = "accumulator"))]
    let _ = bits;
    Ok((*historical_creator::in_query(query)?).clone())
}

#[salsa::tracked(persist, returns(copy))]
fn historical_transient_root<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
) -> Result<u32, salsa::Stopped> {
    query.db().record("historical_transient_root");
    Ok(*State::bits_in(State::get_in(query).unwrap(), query)
        + historical_transient::in_query(query)?.0)
}

#[test]
fn historical_diagnostics_without_codecs_reuse_live_and_replay_after_restart() {
    const TEST: &str = "historical_diagnostics_without_codecs_reuse_live_and_replay_after_restart";
    process::each(TEST, &[false, true], |&restart| {
        restarts(
            TEST,
            if restart { 1 } else { FORMATS },
            2,
            |n, outside, db| {
                if n == 0 {
                    make!(outside, db, State, 0);
                    ask!(outside, db, historical_transient_root);
                    salsa::Database::record_memo_layer(db, outside);
                    let hoisted0 = singleton!(outside, db, State);
                    State::set_bits(outside, hoisted0, db).unwrap().to(1);
                    ask!(outside, db, historical_transient_root);
                    salsa::PersistenceExt::keep_variants(db, outside);
                    let hoisted0 = singleton!(outside, db, State);
                    State::set_bits(outside, hoisted0, db).unwrap().to(0);
                    let _layer = salsa::Database::end_memo_layer(db, outside);
                    ask!(outside, db, historical_transient_root);
                    let hoisted0 = singleton!(outside, db, State);
                    State::set_bits(outside, hoisted0, db).unwrap().to(2);
                    ask!(outside, db, historical_transient_root);
                } else {
                    let hoisted0 = singleton!(outside, db, State);
                    State::set_bits(outside, hoisted0, db).unwrap().to(1);
                    db.executed.lock().unwrap().clear();
                    assert_eq!(ask!(outside, db, historical_transient_root), 1);
                    #[cfg(feature = "accumulator")]
                    {
                        assert_eq!(
                            accumulated!(
                                outside,
                                db,
                                historical_transient_root,
                                TransientDiagnostic
                            )
                            .iter()
                            .map(|d| d.0)
                            .collect::<Vec<_>>(),
                            [601]
                        );
                        assert_eq!(
                            accumulated!(outside, db, historical_transient_root, Diagnostic)
                                .iter()
                                .map(|d| d.0)
                                .collect::<Vec<_>>(),
                            [101, 201, 401, 301]
                        );
                    }
                    if restart || !cfg!(feature = "accumulator") {
                        assert_executed(
                            db,
                            &[
                                "historical_transient_root",
                                "historical_transient",
                                "historical_creator",
                            ],
                        );
                    } else {
                        assert_executed(db, &[]);
                    }
                }
            },
        );
    });
}

/// Collects the header and each ingredient as JSON text.
struct JsonSink<'a> {
    header: &'a mut String,
    parts: &'a mut Vec<(salsa::Segment, String)>,
}

impl salsa::SegmentSink for JsonSink<'_> {
    type Error = serde_json::Error;

    fn header<T: serde::Serialize>(&mut self, value: &T) -> Result<(), Self::Error> {
        *self.header = serde_json::to_string(value)?;
        Ok(())
    }

    fn segment<T: serde::Serialize>(
        &mut self,
        segment: salsa::Segment,
        value: &T,
    ) -> Result<(), Self::Error> {
        self.parts.push((segment, serde_json::to_string(value)?));
        Ok(())
    }
}
