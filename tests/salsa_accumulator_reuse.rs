#![recursion_limit = "512"]
#![cfg(feature = "persistence")]

//! Run this graph both with and without `accumulator`: observing a persisted
//! computation must not increase scalar query execution over its uninstrumented build.

#[cfg(feature = "accumulator")]
use salsa::Accumulator;
use salsa::{Database, Setter, Storage};
use std::sync::{Arc, Mutex};

#[cfg(feature = "accumulator")]
trait Needs:
    salsa::Database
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

#[derive(Clone, Copy, PartialEq, Eq, salsa::SalsaValue)]
struct SameShard(u32);

impl std::hash::Hash for SameShard {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        // Make slot reuse deterministic in the native identity guard test.
        state.write_u8(0);
    }
}

#[salsa::tracked(returns(copy))]
fn transient_key(
    db: &impl Needs,
    state: State,
    n: u32,
) -> salsa::Detached<TransientKey<'static>, _> {
    salsa::with_query(db, |query| {
        query.detach(
            query
                .adopt({
                    let _ = state.bits(db);
                    TransientKey::new(db, SameShard(n))
                })
                .unwrap(),
        )
    })
    .unwrap()
}

#[cfg(feature = "accumulator")]
#[salsa::accumulator(persist)]
#[derive(serde::Serialize, serde::Deserialize)]
struct Diagnostic(u32);

#[cfg(feature = "accumulator")]
#[salsa::accumulator]
struct TransientDiagnostic(u32);

trait TestDb: Database {
    fn record(&self, name: &'static str);
}

#[salsa::db(jars(State, Order, Key<'static>, TransientKey<'static>, #[cfg(feature = "accumulator")] Diagnostic, #[cfg(feature = "accumulator")] TransientDiagnostic, Scratch<'static>, SavedScratch<'static>, HistoricalOutput<'static>, transient_key, leaf, output_leaf, specified, forwarding, root, native_producer, native_constant, native_left, native_right, native_root, native_changing_root, native_fingerprint, native_cutoff_root, native_output, native_output_root, native_output_consumer, persisted_output_root, native_output_variant_root, transient_producer, transient_root, transient_key_producer, transient_key_root, native_output_only, native_output_only_root, native_output_with_reader, native_output_with_reader_root, historical_shared, historical_left, historical_right, historical_creator, historical_root, historical_wrapper, historical_value_child, historical_value_parent, historical_transient, historical_transient_root))]
#[derive(Default, Clone)]
struct Db {
    storage: Storage<Self>,
    executed: Arc<Mutex<Vec<&'static str>>>,
}

impl Database for Db {}

impl TestDb for Db {
    fn record(&self, name: &'static str) {
        self.executed.lock().unwrap().push(name);
    }
}

#[salsa::tracked(persist, returns(copy))]
fn leaf<'db>(db: &'db impl Needs, key: Key<'db>) -> u32 {
    let n = key.n(db);
    db.record(if n == 0 { "leaf_0" } else { "leaf_1" });
    let bits = *State::get(db).bits(db);
    if bits & (1 << n) != 0 {
        #[cfg(feature = "accumulator")]
        Diagnostic(n).accumulate(db);
    }
    0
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
fn output_leaf<'db>(db: &'db impl Needs, scratch: SavedScratch<'db>) -> u32 {
    db.record("output_leaf");
    let n = *scratch.n(db);
    #[cfg(feature = "accumulator")]
    Diagnostic(n + 10).accumulate(db);
    #[cfg(not(feature = "accumulator"))]
    let _ = n;
    0
}

#[salsa::tracked(specify, returns(copy))]
fn specified<'db>(_db: &'db impl Needs, _scratch: Scratch<'db>) -> u32 {
    unreachable!("the forwarding query supplies this result")
}

#[salsa::tracked(returns(copy))]
fn forwarding<'db>(db: &'db impl Needs, key: Key<'db>) -> u32 {
    db.record("forwarding");
    let outputs = key.n(db);
    if outputs == 3 {
        let scratch = SavedScratch::new(db, outputs);
        output_leaf(db, scratch);
    } else if outputs != 0 {
        let scratch = Scratch::new(db, outputs);
        if outputs == 2 {
            specified::specify(db, scratch, outputs);
        }
    }
    // Call order decides contribution order.
    let (first, second) = if *Order::get(db).reversed(db) {
        (1, 0)
    } else {
        (0, 1)
    };
    let first = leaf(db, Key::new(db, first));
    first + leaf(db, Key::new(db, second))
}

#[salsa::tracked(persist, returns(copy))]
fn root<'db>(db: &'db impl Needs, key: Key<'db>) -> u32 {
    db.record("root");
    // The repeated leaf also checks DAG deduplication in the observed build.
    forwarding(db, key) + leaf(db, Key::new(db, 1))
}

/// Saves a database and ends it, then restores what was saved into a new one: a storage is the only one of its type alive.
fn roundtrip(mut db: Db, binary: bool) -> Db {
    let bytes = if binary {
        rmp_serde::to_vec(&salsa::PersistenceExt::as_serialize(&mut db)).unwrap()
    } else {
        serde_json::to_string(&salsa::PersistenceExt::as_serialize(&mut db))
            .unwrap()
            .into_bytes()
    };
    drop(db);
    let mut restored = Db::default();
    if binary {
        salsa::PersistenceExt::deserialize(
            &mut restored,
            &mut rmp_serde::Deserializer::new(&bytes[..]),
        )
        .unwrap();
    } else {
        salsa::PersistenceExt::deserialize(
            &mut restored,
            &mut serde_json::Deserializer::from_slice(&bytes),
        )
        .unwrap();
    }
    restored
}

fn read(db: &Db, outputs: u32, expected: &[u32]) {
    let key = Key::new(db, outputs);
    assert_eq!(root(db, key), 0);
    #[cfg(feature = "accumulator")]
    {
        let expected: Vec<u32> = (outputs == 3)
            .then_some(13)
            .into_iter()
            .chain(expected.iter().copied())
            .collect();
        assert_eq!(
            root::accumulated::<Diagnostic>(db, key)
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
    for binary in [false, true] {
        for durability in [salsa::Durability::LOW, salsa::Durability::HIGH] {
            for outputs in 0..=3 {
                // Plain forwarding, unsaved tracked outputs, specified results,
                // and persisted outputs observed by a persisted descendant.
                let mut db = Db::default();
                let _ = State::builder(3).durability(durability).new(&db);
                Order::new(&db, false);
                read(&db, outputs, &[0, 1]);
                let mut expected = vec!["root", "forwarding"];
                if outputs == 3 {
                    expected.push("output_leaf");
                }
                expected.extend(["leaf_0", "leaf_1"]);
                assert_executed(&db, &expected);

                for _ in 0..2 {
                    db = roundtrip(db, binary);
                    read(&db, outputs, &[0, 1]);
                    assert!(
                        db.executed.lock().unwrap().is_empty(),
                        "unchanged restore (binary={binary}, durability={durability:?}, outputs={outputs}): {:?}",
                        *db.executed.lock().unwrap()
                    );
                }

                // The production read refreshes the changed children. Their
                // scalar results backdate; observing new diagnostics must not
                // execute their cached caller or the forwarding query.
                State::get(&db).set_bits(&mut db).to(1);
                db.executed.lock().unwrap().clear();
                read(&db, outputs, &[0]);
                assert_executed(&db, &["leaf_0", "leaf_1"]);

                Order::get(&db).set_reversed(&mut db).to(true);
                db.executed.lock().unwrap().clear();
                read(&db, outputs, &[0]);
                assert_executed(&db, &["root", "forwarding"]);
                for (bits, expected) in [(0, vec![]), (2, vec![1]), (3, vec![1, 0])] {
                    State::get(&db).set_bits(&mut db).to(bits);
                    db.executed.lock().unwrap().clear();
                    read(&db, outputs, &expected);
                    assert_executed(&db, &["leaf_0", "leaf_1"]);
                }
                db = roundtrip(db, binary);
                read(&db, outputs, &[1, 0]);
                assert!(db.executed.lock().unwrap().is_empty());
            }
        }
    }
}

// There is deliberately no return-value codec on this native producer.
#[derive(Clone, PartialEq, Eq)]
struct NativeValue(u32);

#[salsa::tracked(returns(clone))]
fn native_producer<'db>(db: &'db impl Needs, key: Key<'db>) -> NativeValue {
    db.record("native_producer");
    let bits = *State::get(db).bits(db);
    if bits != 0 {
        #[cfg(feature = "accumulator")]
        Diagnostic(key.n(db) + 20).accumulate(db);
    }
    #[cfg(not(feature = "accumulator"))]
    let _ = key.n(db);
    NativeValue(0)
}

#[salsa::tracked(returns(clone))]
fn native_constant(db: &impl Needs) -> NativeValue {
    db.record("native_constant");
    let bits = *State::get(db).bits(db);
    if bits != 0 {
        #[cfg(feature = "accumulator")]
        Diagnostic(30).accumulate(db);
    }
    NativeValue(0)
}

#[salsa::tracked(persist, returns(copy))]
fn native_left(db: &impl Needs) -> u32 {
    db.record("native_left");
    native_producer(db, Key::new(db, 0)).0 + native_constant(db).0
}

#[salsa::tracked(persist, returns(copy))]
fn native_right(db: &impl Needs) -> u32 {
    db.record("native_right");
    native_producer(db, Key::new(db, 0)).0
}

#[salsa::tracked(persist, returns(copy))]
fn native_root(db: &impl Needs) -> u32 {
    db.record("native_root");
    // Call order decides contribution order.
    if *Order::get(db).reversed(db) {
        let right = native_right(db);
        right + native_left(db)
    } else {
        let left = native_left(db);
        left + native_right(db)
    }
}

fn read_native(db: &Db, expected: &[u32]) {
    assert_eq!(native_root(db), 0);
    #[cfg(feature = "accumulator")]
    assert_eq!(
        native_root::accumulated::<Diagnostic>(db)
            .iter()
            .map(|d| d.0)
            .collect::<Vec<_>>(),
        expected
    );
    #[cfg(not(feature = "accumulator"))]
    let _ = expected;
}

// Exercise both monolithic encodings and every segmented/typed restore entry.
fn native_roundtrip(mut db: Db, format: usize) -> Db {
    if format < 2 {
        return roundtrip(db, format == 1);
    }
    let mut header = String::new();
    let mut parts = Vec::new();
    salsa::PersistenceExt::try_save_segments(
        &mut db,
        &mut JsonSink {
            header: &mut header,
            parts: &mut parts,
        },
    )
    .unwrap();
    drop(db);
    let mut restored = Db::default();
    if format == 2 {
        let mut txn = salsa::PersistenceExt::begin_restore(
            &mut restored,
            serde_json::from_str(&header).unwrap(),
        )
        .unwrap();
        for (segment, text) in parts {
            txn.restore_segment(
                segment.index,
                &mut serde_json::Deserializer::from_str(&text),
            )
            .unwrap();
        }
        txn.commit().unwrap();
    } else if format == 3 {
        let header = serde_json::from_str(&header).unwrap();
        for (segment, text) in parts {
            salsa::PersistenceExt::restore_segment(
                &mut restored,
                &header,
                segment.index,
                &mut serde_json::Deserializer::from_str(&text),
            )
            .unwrap();
        }
        salsa::PersistenceExt::finish_segments(&mut restored, header);
    } else {
        let header: serde_json::Value = serde_json::from_str(&header).unwrap();
        let parts = parts
            .into_iter()
            .map(|(segment, text)| format!("\"{}\":{text}", segment.index))
            .collect::<Vec<_>>()
            .join(",");
        let text = format!(
            r#"{{"format":{},"runtime":{},"pages":{},"ingredients":{{{parts}}}}}"#,
            header["format"], header["runtime"], header["pages"]
        );
        if format == 4 {
            salsa::PersistenceExt::deserialize(
                &mut restored,
                &mut serde_json::Deserializer::from_str(&text),
            )
            .unwrap();
        } else {
            salsa::PersistenceExt::try_deserialize(
                &mut restored,
                &mut serde_json::Deserializer::from_str(&text),
            )
            .unwrap();
        }
    }
    restored
}

#[test]
fn native_payloads_reuse_without_persisting_return_values() {
    for format in 0..6 {
        for durability in [salsa::Durability::LOW, salsa::Durability::HIGH] {
            let mut db = Db::default();
            let _ = State::builder(1).durability(durability).new(&db);
            Order::new(&db, false);
            read_native(&db, &[20, 30]);
            assert_executed(
                &db,
                &[
                    "native_root",
                    "native_left",
                    "native_right",
                    "native_producer",
                    "native_constant",
                ],
            );
            for _ in 0..2 {
                db = native_roundtrip(db, format);
                read_native(&db, &[20, 30]);
                assert_executed(&db, &[]);
            }
            // The two saved parents share one native producer. Keep its own
            // contributions in its original slot, so the DAG emits it once.
            for bits in [0, 1, 0, 1] {
                State::get(&db).set_bits(&mut db).to(bits);
                db.executed.lock().unwrap().clear();
                read_native(&db, if bits == 0 { &[] } else { &[20, 30] });
                assert_executed(
                    &db,
                    &[
                        "native_left",
                        "native_right",
                        "native_producer",
                        "native_constant",
                    ],
                );
                db = native_roundtrip(db, format);
                read_native(&db, if bits == 0 { &[] } else { &[20, 30] });
                assert_executed(&db, &[]);
            }
            Order::get(&db).set_reversed(&mut db).to(true);
            db.executed.lock().unwrap().clear();
            read_native(&db, &[20, 30]);
            assert_executed(&db, &["native_root"]);
        }
    }
}

#[test]
fn retained_native_contributors_reuse_across_restarts() {
    for format in 0..6 {
        for bits in [0, 1] {
            let mut db = Db::default();
            State::new(&db, bits);
            Order::new(&db, false);
            let expected: &[u32] = if bits == 0 { &[] } else { &[20, 30] };
            read_native(&db, expected);
            salsa::Database::record_memo_layer(&mut db);
            Order::get(&db).set_reversed(&mut db).to(true);
            read_native(&db, expected);
            salsa::PersistenceExt::keep_variants(&db);
            Order::get(&db).set_reversed(&mut db).to(false);
            let _layer = salsa::Database::end_memo_layer(&mut db);
            // Resave the retained variant unread as well as after publication.
            for _ in 0..2 {
                db = native_roundtrip(db, format);
                assert_executed(&db, &[]);
            }
            Order::get(&db).set_reversed(&mut db).to(true);
            read_native(&db, expected);
            assert_executed(&db, &[]);
            db = native_roundtrip(db, format);
            read_native(&db, expected);
            assert_executed(&db, &[]);
            // A real value read reconstructs only that value, while keeping the
            // producer in the same memo slot and preserving DAG deduplication.
            assert_eq!(native_producer(&db, Key::new(&db, 0)).0, 0);
            assert_executed(&db, &["native_producer"]);
            db.executed.lock().unwrap().clear();
            read_native(&db, expected);
            assert_executed(&db, &[]);
        }
    }
}

#[salsa::tracked(persist, returns(copy))]
fn native_changing_root(db: &impl Needs) -> u32 {
    db.record("native_changing_root");
    *State::get(db).bits(db) + native_producer(db, Key::new(db, 0)).0 + native_constant(db).0
}

fn read_native_changing(db: &Db, bits: u32, expected: &[u32]) {
    assert_eq!(native_changing_root(db), bits);
    #[cfg(feature = "accumulator")]
    assert_eq!(
        native_changing_root::accumulated::<Diagnostic>(db)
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
    for format in 0..6 {
        for restart in [false, true] {
            let mut db = Db::default();
            State::new(&db, 0);
            Order::new(&db, false);
            read_native_changing(&db, 0, &[]);
            salsa::Database::record_memo_layer(&mut db);
            State::get(&db).set_bits(&mut db).to(1);
            read_native_changing(&db, 1, &[20, 30]);
            salsa::PersistenceExt::keep_variants(&db);
            State::get(&db).set_bits(&mut db).to(0);
            let _layer = salsa::Database::end_memo_layer(&mut db);
            read_native_changing(&db, 0, &[]);
            if restart {
                db = native_roundtrip(db, format);
                db = native_roundtrip(db, format);
            }
            State::get(&db).set_bits(&mut db).to(1);
            db.executed.lock().unwrap().clear();
            read_native_changing(&db, 1, &[20, 30]);
            assert_executed(&db, &[]);
            // Live header reuse must discard the old native return value too.
            assert_eq!(native_producer(&db, Key::new(&db, 0)).0, 0);
            assert_executed(&db, &["native_producer"]);
            db.executed.lock().unwrap().clear();
            read_native_changing(&db, 1, &[20, 30]);
            assert_executed(&db, &[]);
            db = native_roundtrip(db, format);
            read_native_changing(&db, 1, &[20, 30]);
            assert_executed(&db, &[]);
            // Reusing a native header never publishes an unguarded old return
            // value. A real value read still reconstructs that value once.
            assert_eq!(native_producer(&db, Key::new(&db, 0)).0, 0);
            assert_executed(&db, &["native_producer"]);
            db.executed.lock().unwrap().clear();
            read_native_changing(&db, 1, &[20, 30]);
            assert_executed(&db, &[]);
        }
    }
}

#[salsa::tracked(persist, returns(copy))]
fn native_fingerprint<'db>(db: &'db impl Needs, key: Key<'db>) -> u32 {
    db.record("native_fingerprint");
    native_producer(db, key).0
}

#[salsa::tracked(persist, returns(copy))]
fn native_cutoff_root<'db>(db: &'db impl Needs, key: Key<'db>) -> u32 {
    db.record("native_cutoff_root");
    native_producer(db, key).0
}

fn cutoff_roundtrip(db: Db, format: usize) -> Db {
    let restored = native_roundtrip(db, format);
    // Cutoffs are host policy, so install them on each fresh database too.
    assert!(salsa::PersistenceExt::register_cutoff(
        &restored,
        "native_producer",
        "native_fingerprint"
    ));
    restored
}

#[test]
fn native_cutoffs_preserve_reuse_through_stale_saves() {
    for format in 0..6 {
        for durability in [salsa::Durability::LOW, salsa::Durability::HIGH] {
            for initially in [0, 1] {
                let mut db = Db::default();
                let _ = State::builder(initially).durability(durability).new(&db);
                assert!(salsa::PersistenceExt::register_cutoff(
                    &db,
                    "native_producer",
                    "native_fingerprint"
                ));
                assert_eq!(native_cutoff_root(&db, Key::new(&db, 0)), 0);
                native_fingerprint(&db, Key::new(&db, 0));
                db = cutoff_roundtrip(db, format);
                for bits in [initially, 1 - initially, initially] {
                    if *State::get(&db).bits(&db) != bits {
                        State::get(&db).set_bits(&mut db).to(bits);
                        // Save without bringing scalar values or diagnostics
                        // current; restore must still see the changed input.
                        db = cutoff_roundtrip(db, format);
                        assert_eq!(native_cutoff_root(&db, Key::new(&db, 0)), 0);
                        assert_executed(&db, &["native_fingerprint", "native_producer"]);
                    } else {
                        assert_eq!(native_cutoff_root(&db, Key::new(&db, 0)), 0);
                        assert_executed(&db, &[]);
                    }
                    db.executed.lock().unwrap().clear();
                    #[cfg(feature = "accumulator")]
                    assert_eq!(
                        native_cutoff_root::accumulated::<Diagnostic>(&db, Key::new(&db, 0))
                            .iter()
                            .map(|d| d.0)
                            .collect::<Vec<_>>(),
                        if bits == 0 { vec![] } else { vec![20] }
                    );
                    assert_executed(&db, &[]);
                    db = cutoff_roundtrip(db, format);
                }
            }
        }
    }
}

#[salsa::tracked(returns(clone))]
fn native_output<'db>(db: &'db impl Needs, key: Key<'db>) -> NativeValue {
    db.record("native_output");
    let bits = *State::get(db).bits(db);
    let output = SavedScratch::new(db, bits);
    assert_eq!(*output.n(db), bits);
    let own_payload = key.n(db) == 0;
    #[cfg(feature = "accumulator")]
    if own_payload {
        Diagnostic(40).accumulate(db);
    }
    #[cfg(not(feature = "accumulator"))]
    let _ = own_payload;
    output_leaf(db, output);
    native_output_consumer(db, output);
    NativeValue(0)
}

#[salsa::tracked(persist, returns(copy))]
fn native_output_root<'db>(db: &'db impl Needs, key: Key<'db>) -> u32 {
    db.record("native_output_root");
    native_output(db, key).0
}

fn read_native_output(db: &Db, bits: u32) {
    let key = Key::new(db, 0);
    assert_eq!(native_output_root(db, key), 0);
    #[cfg(feature = "accumulator")]
    assert_eq!(
        native_output_root::accumulated::<Diagnostic>(db, key)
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
    for format in 0..6 {
        for durability in [salsa::Durability::LOW, salsa::Durability::HIGH] {
            let mut db = Db::default();
            let _ = State::builder(1).durability(durability).new(&db);
            read_native_output(&db, 1);
            for _ in 0..2 {
                db = native_roundtrip(db, format);
                read_native_output(&db, 1);
                assert_executed(&db, &[]);
            }
            for bits in [0, 2, 1] {
                State::get(&db).set_bits(&mut db).to(bits);
                db = native_roundtrip(db, format);
                read_native_output(&db, bits);
                assert_executed(
                    &db,
                    &[
                        "native_output_root",
                        "native_output",
                        "output_leaf",
                        "native_output_consumer",
                    ],
                );
                db = native_roundtrip(db, format);
                read_native_output(&db, bits);
                assert_executed(&db, &[]);
            }
        }
    }
}

#[salsa::tracked(returns(clone))]
fn native_output_consumer<'db>(db: &'db impl Needs, output: SavedScratch<'db>) -> NativeValue {
    db.record("native_output_consumer");
    let bits = *output.n(db);
    #[cfg(feature = "accumulator")]
    Diagnostic(50 + bits).accumulate(db);
    #[cfg(not(feature = "accumulator"))]
    let _ = bits;
    NativeValue(0)
}

#[salsa::tracked(persist, returns(copy))]
fn persisted_output_root(db: &impl Needs) -> u32 {
    db.record("persisted_output_root");
    let bits = *State::get(db).bits(db);
    let output = SavedScratch::new(db, bits);
    native_output_consumer(db, output).0
}

fn read_persisted_output(db: &Db, bits: u32) {
    assert_eq!(persisted_output_root(db), 0);
    #[cfg(feature = "accumulator")]
    assert_eq!(
        persisted_output_root::accumulated::<Diagnostic>(db)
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
    for format in 0..6 {
        for durability in [salsa::Durability::LOW, salsa::Durability::HIGH] {
            let mut db = Db::default();
            let _ = State::builder(1).durability(durability).new(&db);
            read_persisted_output(&db, 1);
            for _ in 0..2 {
                db = native_roundtrip(db, format);
                read_persisted_output(&db, 1);
                assert_executed(&db, &[]);
            }
            for bits in [0, 2, 1] {
                State::get(&db).set_bits(&mut db).to(bits);
                db = native_roundtrip(db, format);
                read_persisted_output(&db, bits);
                assert_executed(&db, &["persisted_output_root", "native_output_consumer"]);
                db = native_roundtrip(db, format);
                read_persisted_output(&db, bits);
                assert_executed(&db, &[]);
            }
        }
    }
}

#[salsa::tracked(persist, returns(copy))]
fn native_output_variant_root<'db>(db: &'db impl Needs, key: Key<'db>) -> bool {
    db.record("native_output_variant_root");
    native_output(db, key);
    *Order::get(db).reversed(db)
}

fn read_native_output_variant(db: &Db, mode: u32, reversed: bool, bits: u32) {
    let key = Key::new(db, mode);
    assert_eq!(native_output_variant_root(db, key), reversed);
    #[cfg(feature = "accumulator")]
    assert_eq!(
        native_output_variant_root::accumulated::<Diagnostic>(db, key)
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
    for format in 0..6 {
        for mode in [0, 1] {
            let mut db = Db::default();
            State::new(&db, 0);
            Order::new(&db, false);
            read_native_output_variant(&db, mode, false, 0);
            salsa::Database::record_memo_layer(&mut db);
            Order::get(&db).set_reversed(&mut db).to(true);
            read_native_output_variant(&db, mode, true, 0);
            salsa::PersistenceExt::keep_variants(&db);
            Order::get(&db).set_reversed(&mut db).to(false);
            let _layer = salsa::Database::end_memo_layer(&mut db);
            read_native_output_variant(&db, mode, false, 0);
            db = native_roundtrip(db, format);
            db = native_roundtrip(db, format);
            Order::get(&db).set_reversed(&mut db).to(true);
            db.executed.lock().unwrap().clear();
            read_native_output_variant(&db, mode, true, 0);
            assert_executed(&db, &[]);
            db = native_roundtrip(db, format);
            read_native_output_variant(&db, mode, true, 0);
            assert_executed(&db, &[]);
            // The reused graph still observes changed fields in later revisions.
            State::get(&db).set_bits(&mut db).to(2);
            read_native_output_variant(&db, mode, true, 2);
        }
    }
}

#[salsa::tracked(returns(clone))]
fn transient_producer(db: &impl Needs) -> NativeValue {
    db.record("transient_producer");
    let bits = *State::get(db).bits(db);
    #[cfg(feature = "accumulator")]
    TransientDiagnostic(bits).accumulate(db);
    #[cfg(not(feature = "accumulator"))]
    let _ = bits;
    NativeValue(0)
}

#[salsa::tracked(persist, returns(copy))]
fn transient_root(db: &impl Needs) -> u32 {
    db.record("transient_root");
    *State::get(db).bits(db) + transient_producer(db).0
}

fn read_transient(db: &Db, bits: u32) {
    assert_eq!(transient_root(db), bits);
    #[cfg(feature = "accumulator")]
    assert_eq!(
        transient_root::accumulated::<TransientDiagnostic>(db)
            .iter()
            .map(|d| d.0)
            .collect::<Vec<_>>(),
        [bits]
    );
}

#[test]
fn live_native_payload_variants_do_not_require_a_disk_codec() {
    let mut db = Db::default();
    State::new(&db, 0);
    read_transient(&db, 0);
    for _ in 0..2 {
        salsa::Database::record_memo_layer(&mut db);
        State::get(&db).set_bits(&mut db).to(1);
        read_transient(&db, 1);
        salsa::PersistenceExt::keep_variants(&db);
        State::get(&db).set_bits(&mut db).to(0);
        let _layer = salsa::Database::end_memo_layer(&mut db);
        read_transient(&db, 0);
        State::get(&db).set_bits(&mut db).to(1);
        db.executed.lock().unwrap().clear();
        read_transient(&db, 1);
        assert_executed(&db, &[]);
        // Header reuse never publishes an arbitrary native return value.
        transient_producer(&db);
        assert_executed(&db, &["transient_producer"]);
        State::get(&db).set_bits(&mut db).to(0);
        read_transient(&db, 0);
    }
}

#[salsa::tracked(returns(clone))]
fn transient_key_producer<'db>(db: &'db impl Needs, key: TransientKey<'db>) -> NativeValue {
    db.record("transient_key_producer");
    let value = *State::get(db).bits(db) + key.n(db).0;
    #[cfg(feature = "accumulator")]
    Diagnostic(value).accumulate(db);
    #[cfg(not(feature = "accumulator"))]
    let _ = value;
    NativeValue(0)
}

#[salsa::tracked(persist, returns(copy))]
fn transient_key_root(db: &impl Needs) -> u32 {
    db.record("transient_key_root");
    *State::get(db).bits(db)
        + transient_key_producer(db, transient_key(db, State::get(db), 7).to_db(db)).0
}

#[test]
fn live_native_payload_variants_do_not_require_an_argument_codec() {
    let mut db = Db::default();
    State::new(&db, 0);
    assert_eq!(transient_key_root(&db), 0);
    salsa::Database::record_memo_layer(&mut db);
    State::get(&db).set_bits(&mut db).to(1);
    assert_eq!(transient_key_root(&db), 1);
    salsa::PersistenceExt::keep_variants(&db);
    State::get(&db).set_bits(&mut db).to(0);
    let _layer = salsa::Database::end_memo_layer(&mut db);
    assert_eq!(transient_key_root(&db), 0);
    State::get(&db).set_bits(&mut db).to(1);
    db.executed.lock().unwrap().clear();
    assert_eq!(transient_key_root(&db), 1);
    #[cfg(feature = "accumulator")]
    assert_eq!(
        transient_key_root::accumulated::<Diagnostic>(&db)
            .iter()
            .map(|d| d.0)
            .collect::<Vec<_>>(),
        [8]
    );
    assert_executed(&db, &[]);
}

#[test]
fn native_argument_variants_reject_reused_slots_and_restart() {
    for restart in [false, true] {
        let mut db = Db::default();
        State::new(&db, 0);
        let original = transient_key(&db, State::get(&db), 7).id();
        assert_eq!(transient_key_root(&db), 0);
        salsa::Database::record_memo_layer(&mut db);
        State::get(&db).set_bits(&mut db).to(1);
        assert_eq!(transient_key_root(&db), 1);
        salsa::PersistenceExt::keep_variants(&db);
        State::get(&db).set_bits(&mut db).to(0);
        let _layer = salsa::Database::end_memo_layer(&mut db);
        assert_eq!(transient_key_root(&db), 0);
        if restart {
            // Native identity guards must never be written into disk variants.
            db = native_roundtrip(db, 1);
        } else {
            for n in 10..30 {
                State::get(&db).set_bits(&mut db).to(n);
                transient_key(&db, State::get(&db), n);
            }
            assert_ne!(transient_key(&db, State::get(&db), 7).id(), original);
        }
        State::get(&db).set_bits(&mut db).to(1);
        db.executed.lock().unwrap().clear();
        assert_eq!(transient_key_root(&db), 1);
        #[cfg(feature = "accumulator")]
        assert_eq!(
            transient_key_root::accumulated::<Diagnostic>(&db)
                .iter()
                .map(|d| d.0)
                .collect::<Vec<_>>(),
            [8]
        );
        assert_executed(&db, &["transient_key_root", "transient_key_producer"]);
    }
}

#[salsa::tracked(returns(clone))]
fn native_output_only(db: &impl Needs) -> NativeValue {
    db.record("native_output_only");
    let bits = *State::get(db).bits(db);
    SavedScratch::new(db, bits % 2);
    #[cfg(feature = "accumulator")]
    Diagnostic(60 + bits).accumulate(db);
    NativeValue(0)
}

#[salsa::tracked(persist, returns(copy))]
fn native_output_only_root(db: &impl Needs) -> u32 {
    db.record("native_output_only_root");
    *State::get(db).bits(db) + native_output_only(db).0
}

fn read_output_only(db: &Db, bits: u32) {
    assert_eq!(native_output_only_root(db), bits);
    #[cfg(feature = "accumulator")]
    assert_eq!(
        native_output_only_root::accumulated::<Diagnostic>(db)
            .iter()
            .map(|d| d.0)
            .collect::<Vec<_>>(),
        [60 + bits]
    );
}

#[test]
fn retained_diagnostics_reuse_despite_changed_unobserved_fields() {
    for format in 0..7 {
        let mut db = Db::default();
        State::new(&db, 0);
        salsa::PersistenceExt::keep_fields_over_layers::<SavedScratch<'static>, (u32,)>(&mut db);
        read_output_only(&db, 0);
        salsa::Database::record_memo_layer(&mut db);
        State::get(&db).set_bits(&mut db).to(1);
        read_output_only(&db, 1);
        salsa::PersistenceExt::keep_variants(&db);
        State::get(&db).set_bits(&mut db).to(0);
        let _layer = salsa::Database::end_memo_layer(&mut db);
        read_output_only(&db, 0);
        State::get(&db).set_bits(&mut db).to(2);
        read_output_only(&db, 2);
        if format < 6 {
            db = native_roundtrip(db, format);
        }
        State::get(&db).set_bits(&mut db).to(1);
        db.executed.lock().unwrap().clear();
        read_output_only(&db, 1);
        assert_executed(&db, &[]);
    }
}

#[test]
fn native_output_variants_reuse_equal_fields_with_new_revision_stamps() {
    let mut db = Db::default();
    State::new(&db, 0);
    salsa::PersistenceExt::keep_fields_over_layers::<SavedScratch<'static>, (u32,)>(&mut db);
    read_output_only(&db, 0);
    salsa::Database::record_memo_layer(&mut db);
    State::get(&db).set_bits(&mut db).to(1);
    read_output_only(&db, 1);
    salsa::PersistenceExt::keep_variants(&db);
    State::get(&db).set_bits(&mut db).to(0);
    let _layer = salsa::Database::end_memo_layer(&mut db);
    read_output_only(&db, 0);
    for bits in [2, 3] {
        State::get(&db).set_bits(&mut db).to(bits);
        read_output_only(&db, bits);
    }
    State::get(&db).set_bits(&mut db).to(1);
    db.executed.lock().unwrap().clear();
    read_output_only(&db, 1);
    assert_executed(&db, &[]);
}

#[test]
fn native_output_variants_reuse_equal_fields_after_restart() {
    for format in 0..6 {
        let mut db = Db::default();
        State::new(&db, 0);
        salsa::PersistenceExt::keep_fields_over_layers::<SavedScratch<'static>, (u32,)>(&mut db);
        read_output_only(&db, 0);
        salsa::Database::record_memo_layer(&mut db);
        State::get(&db).set_bits(&mut db).to(1);
        read_output_only(&db, 1);
        salsa::PersistenceExt::keep_variants(&db);
        State::get(&db).set_bits(&mut db).to(0);
        let _layer = salsa::Database::end_memo_layer(&mut db);
        read_output_only(&db, 0);
        for bits in [2, 3] {
            State::get(&db).set_bits(&mut db).to(bits);
            read_output_only(&db, bits);
        }
        // Re-saving an unread variant must retain the guards as well.
        for _ in 0..2 {
            db = native_roundtrip(db, format);
        }
        State::get(&db).set_bits(&mut db).to(1);
        read_output_only(&db, 1);
        assert_executed(&db, &[]);
        db = native_roundtrip(db, format);
        read_output_only(&db, 1);
        assert_executed(&db, &[]);
    }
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

    for damage in 0..5 {
        let mut db = Db::default();
        State::new(&db, 0);
        salsa::PersistenceExt::keep_fields_over_layers::<SavedScratch<'static>, (u32,)>(&mut db);
        read_output_only(&db, 0);
        salsa::Database::record_memo_layer(&mut db);
        State::get(&db).set_bits(&mut db).to(1);
        read_output_only(&db, 1);
        salsa::PersistenceExt::keep_variants(&db);
        State::get(&db).set_bits(&mut db).to(0);
        let _layer = salsa::Database::end_memo_layer(&mut db);
        read_output_only(&db, 0);
        State::get(&db).set_bits(&mut db).to(3);
        read_output_only(&db, 3);

        let text = serde_json::to_string(&salsa::PersistenceExt::as_serialize(&mut db)).unwrap();
        let (original, fingerprints) =
            guarded_variant(&serde_json::from_str(&text).unwrap()).expect("saved output guards");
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
        let text = text.replace(
            &serde_json::to_string(&original).unwrap(),
            &serde_json::to_string(&bytes).unwrap(),
        );
        drop(db);
        let mut restored = Db::default();
        salsa::PersistenceExt::deserialize(
            &mut restored,
            &mut serde_json::Deserializer::from_str(&text),
        )
        .unwrap();
        State::get(&restored).set_bits(&mut restored).to(1);
        read_output_only(&restored, 1);
        assert_executed(&restored, &[]);
        // The historical diagnostics did not validate the creator's scalar memo.
        assert_eq!(native_output_only(&restored).0, 0);
        assert_executed(&restored, &["native_output_only"]);
    }
}

#[salsa::tracked(returns(clone))]
fn native_output_with_reader(db: &impl Needs) -> NativeValue {
    db.record("native_output_with_reader");
    let bits = *State::get(db).bits(db);
    let scratch = SavedScratch::new(db, bits % 2);
    output_leaf(db, scratch);
    #[cfg(feature = "accumulator")]
    Diagnostic(80 + bits).accumulate(db);
    NativeValue(0)
}

#[salsa::tracked(persist, returns(copy))]
fn native_output_with_reader_root(db: &impl Needs) -> u32 {
    db.record("native_output_with_reader_root");
    *State::get(db).bits(db) + native_output_with_reader(db).0
}

#[cfg(feature = "accumulator")]
#[test]
fn tracing_rejected_output_variants_does_not_refresh_stale_fields() {
    fn run() -> Vec<&'static str> {
        let mut db = Db::default();
        State::new(&db, 0);
        salsa::PersistenceExt::keep_fields_over_layers::<SavedScratch<'static>, (u32,)>(&mut db);
        assert_eq!(native_output_with_reader_root(&db), 0);
        salsa::Database::record_memo_layer(&mut db);
        State::get(&db).set_bits(&mut db).to(1);
        assert_eq!(native_output_with_reader_root(&db), 1);
        salsa::PersistenceExt::keep_variants(&db);
        State::get(&db).set_bits(&mut db).to(0);
        let _layer = salsa::Database::end_memo_layer(&mut db);
        assert_eq!(native_output_with_reader_root(&db), 0);
        State::get(&db).set_bits(&mut db).to(2);
        assert_eq!(native_output_with_reader_root(&db), 2);
        State::get(&db).set_bits(&mut db).to(1);
        db.executed.lock().unwrap().clear();
        assert_eq!(native_output_with_reader_root(&db), 1);
        #[cfg(feature = "accumulator")]
        assert_eq!(
            native_output_with_reader_root::accumulated::<Diagnostic>(&db)
                .iter()
                .map(|d| d.0)
                .collect::<Vec<_>>(),
            [81, 11]
        );
        db.executed.lock().unwrap().clone()
    }

    let expected = run();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::DEBUG)
        .with_writer(std::io::sink)
        .finish();
    let traced = tracing::subscriber::with_default(subscriber, run);
    assert_eq!(traced, expected, "debug tracing must preserve execution");
}

#[test]
fn retained_descendant_diagnostics_do_not_require_live_fields() {
    for format in 0..6 {
        let mut db = Db::default();
        State::new(&db, 0);
        salsa::PersistenceExt::keep_fields_over_layers::<SavedScratch<'static>, (u32,)>(&mut db);
        assert_eq!(native_output_with_reader_root(&db), 0);
        salsa::Database::record_memo_layer(&mut db);
        State::get(&db).set_bits(&mut db).to(1);
        assert_eq!(native_output_with_reader_root(&db), 1);
        salsa::PersistenceExt::keep_variants(&db);
        State::get(&db).set_bits(&mut db).to(0);
        let _layer = salsa::Database::end_memo_layer(&mut db);
        assert_eq!(native_output_with_reader_root(&db), 0);
        State::get(&db).set_bits(&mut db).to(2);
        assert_eq!(native_output_with_reader_root(&db), 2);
        db = native_roundtrip(db, format);
        State::get(&db).set_bits(&mut db).to(1);
        assert_eq!(native_output_with_reader_root(&db), 1);
        #[cfg(feature = "accumulator")]
        assert_eq!(
            native_output_with_reader_root::accumulated::<Diagnostic>(&db)
                .iter()
                .map(|d| d.0)
                .collect::<Vec<_>>(),
            [81, 11]
        );
        assert_executed(&db, &[]);
        // A scalar fetch must still reconstruct the native creator. This also
        // checks that diagnostic validation never read-locked its stale fields.
        assert_eq!(native_output_with_reader(&db).0, 0);
        assert_executed(&db, &["native_output_with_reader"]);
        #[cfg(feature = "accumulator")]
        assert_eq!(
            native_output_with_reader::accumulated::<Diagnostic>(&db)
                .iter()
                .map(|d| d.0)
                .collect::<Vec<_>>(),
            [81, 11]
        );
    }
}

#[salsa::tracked(persist)]
struct HistoricalOutput<'db> {
    name: u32,
    #[tracked]
    #[returns(copy)]
    value: u32,
}

#[salsa::tracked(persist, returns(copy))]
fn historical_shared<'db>(db: &'db impl Needs, output: HistoricalOutput<'db>) -> u32 {
    db.record("historical_shared");
    let value = output.value(db);
    #[cfg(feature = "accumulator")]
    Diagnostic(400 + value).accumulate(db);
    value
}

#[salsa::tracked(persist, returns(copy))]
fn historical_left<'db>(db: &'db impl Needs, output: HistoricalOutput<'db>) -> u32 {
    db.record("historical_left");
    let value = output.value(db);
    #[cfg(feature = "accumulator")]
    Diagnostic(200 + value).accumulate(db);
    #[cfg(not(feature = "accumulator"))]
    let _ = value;
    historical_shared(db, output)
}

#[salsa::tracked(persist, returns(copy))]
fn historical_right<'db>(db: &'db impl Needs, output: HistoricalOutput<'db>) -> u32 {
    db.record("historical_right");
    let value = output.value(db);
    #[cfg(feature = "accumulator")]
    Diagnostic(300 + value).accumulate(db);
    #[cfg(not(feature = "accumulator"))]
    let _ = value;
    historical_shared(db, output)
}

#[salsa::tracked(returns(clone))]
fn historical_creator(db: &impl Needs) -> NativeValue {
    db.record("historical_creator");
    let bits = *State::get(db).bits(db);
    let output = HistoricalOutput::new(db, bits % 3, bits);
    #[cfg(feature = "accumulator")]
    Diagnostic(100 + bits).accumulate(db);
    if bits % 2 == 1 {
        historical_left(db, output);
        historical_right(db, output);
    } else {
        historical_right(db, output);
        historical_left(db, output);
    }
    NativeValue(0)
}

#[salsa::tracked(persist, returns(copy))]
fn historical_root(db: &impl Needs) -> u32 {
    db.record("historical_root");
    *State::get(db).bits(db) + historical_creator(db).0
}

#[salsa::tracked(persist, returns(copy))]
fn historical_wrapper(db: &impl Needs) -> u32 {
    db.record("historical_wrapper");
    historical_root(db)
}

#[salsa::tracked(persist, returns(copy))]
fn historical_value_child(db: &impl Needs) -> u32 {
    db.record("historical_value_child");
    historical_creator(db).0
}

#[salsa::tracked(persist, returns(copy))]
fn historical_value_parent(db: &impl Needs) -> bool {
    db.record("historical_value_parent");
    historical_value_child(db);
    *Order::get(db).reversed(db)
}

#[test_log::test]
fn changed_historical_diagnostics_preserve_scalar_parent_reuse() {
    for adopt_first in [false, true] {
        for format in 0..7 {
            let mut db = Db::default();
            State::new(&db, 0);
            Order::new(&db, false);
            assert!(!historical_value_parent(&db));
            salsa::Database::record_memo_layer(&mut db);
            State::get(&db).set_bits(&mut db).to(1);
            Order::get(&db).set_reversed(&mut db).to(true);
            assert!(historical_value_parent(&db));
            salsa::PersistenceExt::keep_variants(&db);
            State::get(&db).set_bits(&mut db).to(0);
            Order::get(&db).set_reversed(&mut db).to(false);
            let _layer = salsa::Database::end_memo_layer(&mut db);
            assert!(!historical_value_parent(&db));
            State::get(&db).set_bits(&mut db).to(2);
            assert!(!historical_value_parent(&db));
            if format < 6 {
                db = native_roundtrip(db, format);
            }
            // First adopt the exact historical graph. Its scalar dependency on the
            // equal-valued child must survive adoption and another restart.
            if adopt_first {
                State::get(&db).set_bits(&mut db).to(1);
                Order::get(&db).set_reversed(&mut db).to(true);
                db.executed.lock().unwrap().clear();
                assert!(historical_value_parent(&db));
                #[cfg(feature = "accumulator")]
                assert_eq!(
                    historical_value_parent::accumulated::<Diagnostic>(&db)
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
                if format < 6 {
                    db = native_roundtrip(db, format);
                }
            }
            State::get(&db).set_bits(&mut db).to(3);
            if !adopt_first {
                Order::get(&db).set_reversed(&mut db).to(true);
            }
            db.executed.lock().unwrap().clear();
            assert!(historical_value_parent(&db));
            #[cfg(feature = "accumulator")]
            assert_eq!(
                historical_value_parent::accumulated::<Diagnostic>(&db)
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
                &db,
                &[
                    "historical_creator",
                    "historical_left",
                    "historical_shared",
                    "historical_right",
                ],
            );
        }
    }
}

#[test]
fn historical_diagnostics_survive_replaced_outputs_and_shared_descendants() {
    for format in 0..7 {
        let mut db = Db::default();
        State::new(&db, 0);
        assert_eq!(historical_root(&db), 0);
        salsa::Database::record_memo_layer(&mut db);
        State::get(&db).set_bits(&mut db).to(1);
        assert_eq!(historical_root(&db), 1);
        salsa::PersistenceExt::keep_variants(&db);
        State::get(&db).set_bits(&mut db).to(0);
        let _layer = salsa::Database::end_memo_layer(&mut db);
        assert_eq!(historical_root(&db), 0);
        State::get(&db).set_bits(&mut db).to(2);
        assert_eq!(historical_root(&db), 2);
        if format < 6 {
            // Preserve unread snapshots without looking up deleted node keys.
            for _ in 0..2 {
                db = native_roundtrip(db, format);
            }
        }
        State::get(&db).set_bits(&mut db).to(1);
        db.executed.lock().unwrap().clear();
        #[cfg(feature = "accumulator")]
        {
            // Contributions alone do not need to resurrect their tracked keys.
            let retained = historical_creator::accumulated::<Diagnostic>(&db);
            assert_eq!(
                retained.iter().map(|d| d.0).collect::<Vec<_>>(),
                [101, 201, 401, 301]
            );
            assert_executed(&db, &[]);
            assert_eq!(historical_root(&db), 1);
            assert_executed(&db, &[]);
            assert_eq!(
                historical_root::accumulated::<Diagnostic>(&db)
                    .iter()
                    .map(|d| d.0)
                    .collect::<Vec<_>>(),
                [101, 201, 401, 301]
            );
            // Replacing a creator memo must not invalidate borrowed diagnostics.
            historical_creator(&db);
            assert_eq!(
                retained.iter().map(|d| d.0).collect::<Vec<_>>(),
                [101, 201, 401, 301]
            );
        }
        #[cfg(not(feature = "accumulator"))]
        {
            assert_eq!(historical_root(&db), 1);
            // Without historical contributions, the native creator must
            // rebuild its replaced outputs before scalar reuse is possible.
            assert_executed(&db, &["historical_creator", "historical_root"]);
        }
        // Invalidating external reads must invalidate the historical graph too.
        State::get(&db).set_bits(&mut db).to(4);
        assert_eq!(historical_root(&db), 4);
        #[cfg(feature = "accumulator")]
        assert_eq!(
            historical_root::accumulated::<Diagnostic>(&db)
                .iter()
                .map(|d| d.0)
                .collect::<Vec<_>>(),
            [104, 304, 404, 204]
        );
    }
}

#[test]
fn retained_snapshots_can_be_captured_by_new_callers() {
    let mut db = Db::default();
    State::new(&db, 0);
    historical_root(&db);
    salsa::Database::record_memo_layer(&mut db);
    State::get(&db).set_bits(&mut db).to(1);
    historical_root(&db);
    salsa::PersistenceExt::keep_variants(&db);
    State::get(&db).set_bits(&mut db).to(0);
    let _layer = salsa::Database::end_memo_layer(&mut db);
    historical_root(&db);
    State::get(&db).set_bits(&mut db).to(2);
    historical_root(&db);
    salsa::Database::record_memo_layer(&mut db);
    State::get(&db).set_bits(&mut db).to(1);
    assert_eq!(historical_wrapper(&db), 1);
    salsa::PersistenceExt::keep_variants(&db);
    State::get(&db).set_bits(&mut db).to(2);
    let _layer = salsa::Database::end_memo_layer(&mut db);
    historical_root(&db);
    db = native_roundtrip(db, 1);
    State::get(&db).set_bits(&mut db).to(1);
    assert_eq!(historical_wrapper(&db), 1);
    #[cfg(feature = "accumulator")]
    assert_eq!(
        historical_wrapper::accumulated::<Diagnostic>(&db)
            .iter()
            .map(|d| d.0)
            .collect::<Vec<_>>(),
        [101, 201, 401, 301]
    );
    #[cfg(feature = "accumulator")]
    assert_executed(&db, &[]);
    #[cfg(not(feature = "accumulator"))]
    assert_executed(&db, &["historical_creator", "historical_root"]);
}

#[salsa::tracked(returns(clone))]
fn historical_transient(db: &impl Needs) -> NativeValue {
    db.record("historical_transient");
    let bits = *State::get(db).bits(db);
    #[cfg(feature = "accumulator")]
    TransientDiagnostic(600 + bits).accumulate(db);
    #[cfg(not(feature = "accumulator"))]
    let _ = bits;
    historical_creator(db)
}

#[salsa::tracked(persist, returns(copy))]
fn historical_transient_root(db: &impl Needs) -> u32 {
    db.record("historical_transient_root");
    *State::get(db).bits(db) + historical_transient(db).0
}

#[test]
fn historical_diagnostics_without_codecs_reuse_live_and_replay_after_restart() {
    for restart in [false, true] {
        let mut db = Db::default();
        State::new(&db, 0);
        historical_transient_root(&db);
        salsa::Database::record_memo_layer(&mut db);
        State::get(&db).set_bits(&mut db).to(1);
        historical_transient_root(&db);
        salsa::PersistenceExt::keep_variants(&db);
        State::get(&db).set_bits(&mut db).to(0);
        let _layer = salsa::Database::end_memo_layer(&mut db);
        historical_transient_root(&db);
        State::get(&db).set_bits(&mut db).to(2);
        historical_transient_root(&db);
        if restart {
            db = native_roundtrip(db, 1);
        }
        State::get(&db).set_bits(&mut db).to(1);
        db.executed.lock().unwrap().clear();
        assert_eq!(historical_transient_root(&db), 1);
        #[cfg(feature = "accumulator")]
        {
            assert_eq!(
                historical_transient_root::accumulated::<TransientDiagnostic>(&db)
                    .iter()
                    .map(|d| d.0)
                    .collect::<Vec<_>>(),
                [601]
            );
            assert_eq!(
                historical_transient_root::accumulated::<Diagnostic>(&db)
                    .iter()
                    .map(|d| d.0)
                    .collect::<Vec<_>>(),
                [101, 201, 401, 301]
            );
        }
        if restart || !cfg!(feature = "accumulator") {
            assert_executed(
                &db,
                &[
                    "historical_transient_root",
                    "historical_transient",
                    "historical_creator",
                ],
            );
        } else {
            assert_executed(&db, &[]);
        }
    }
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
