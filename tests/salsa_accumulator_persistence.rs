#![cfg(all(
    feature = "persistence",
    feature = "inventory",
    feature = "accumulator"
))]

//! Persist native contributions without replacing their query graph or weakening
//! backdating, execution order, or DAG deduplication.

use salsa::{Accumulator, Database, Setter, Storage};
use std::cell::Cell;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

#[salsa::input(persist, singleton)]
struct State {
    #[returns(copy)]
    bits: u32,
}

// Separate inputs ensure variant fingerprints for order do not also compare
// diagnostic-producing state that the parent only reads through its children.
#[salsa::input(persist, singleton)]
struct Order {
    #[returns(copy)]
    reversed: bool,
}

#[salsa::accumulator(persist)]
#[derive(Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
struct Diagnostic(u32);

// Custom codecs do not require serde implementations on the accumulated type.
#[salsa::accumulator(persist(serialize = encode_opaque, deserialize = decode_opaque))]
struct Opaque(u32);

thread_local! { static DECODED: Cell<usize> = const { Cell::new(0) }; }

fn encode_opaque<S: serde::Serializer>(value: &Opaque, serializer: S) -> Result<S::Ok, S::Error> {
    serde::Serialize::serialize(&value.0, serializer)
}

fn decode_opaque<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<Opaque, D::Error> {
    DECODED.with(|count| count.set(count.get() + 1));
    serde::Deserialize::deserialize(deserializer).map(Opaque)
}

#[salsa::accumulator]
struct TransientDiagnostic(u32);

#[salsa::db]
trait TestDb: Database {
    fn record(&self, query: &'static str);
}

#[salsa::db]
#[derive(Default, Clone)]
struct Db {
    storage: Storage<Self>,
    executed: Arc<Mutex<Vec<&'static str>>>,
}

#[salsa::db]
impl Database for Db {}

#[salsa::db]
impl TestDb for Db {
    fn record(&self, query: &'static str) {
        self.executed.lock().unwrap().push(query);
    }
}

#[salsa::interned(persist)]
struct Key<'db> {
    n: u32,
}

#[salsa::tracked(persist, returns(copy))]
fn leaf<'db>(db: &'db dyn TestDb, key: Key<'db>) -> u32 {
    db.record("leaf");
    let n = *key.n(db);
    if State::get(db).bits(db) & (1 << n) != 0 {
        Diagnostic(n).accumulate(db);
        Diagnostic(n + 10).accumulate(db);
        Opaque(n).accumulate(db);
    }
    0
}

#[salsa::tracked(persist, returns(copy))]
fn branch(db: &dyn TestDb) -> u32 {
    db.record("branch");
    leaf(db, Key::new(db, 0)) + leaf(db, Key::new(db, 1))
}

#[salsa::tracked(persist, returns(copy))]
fn root(db: &dyn TestDb) -> u32 {
    db.record("root");
    Diagnostic(99).accumulate(db);
    if Order::get(db).reversed(db) {
        leaf(db, Key::new(db, 1)) + branch(db)
    } else {
        branch(db) + leaf(db, Key::new(db, 1))
    }
}

#[salsa::tracked(returns(copy))]
fn transient(db: &dyn TestDb) -> u32 {
    branch(db)
}

#[salsa::tracked(persist, returns(copy))]
fn flattened(db: &dyn TestDb) -> u32 {
    db.record("flattened");
    transient(db)
}

#[salsa::tracked(persist, returns(copy))]
fn plain_leaf(db: &dyn TestDb) -> u32 {
    db.record("plain_leaf");
    if State::get(db).bits(db) != 0 {
        TransientDiagnostic(7).accumulate(db);
    }
    0
}

#[salsa::tracked(persist, returns(copy))]
fn mixed(db: &dyn TestDb) -> u32 {
    db.record("mixed");
    Diagnostic(88).accumulate(db);
    plain_leaf(db)
}

#[salsa::tracked(persist, returns(copy))]
fn mixed_own(db: &dyn TestDb) -> u32 {
    db.record("mixed_own");
    Diagnostic(80).accumulate(db);
    TransientDiagnostic(State::get(db).bits(db)).accumulate(db);
    0
}

fn new_db(bits: u32) -> Db {
    let db = Db::default();
    State::new(&db, bits);
    Order::new(&db, false);
    db
}

fn diagnostics(db: &Db) -> Vec<u32> {
    root::accumulated::<Diagnostic>(db)
        .iter()
        .map(|d| d.0)
        .collect()
}

fn register_views(db: &Db) {
    TestDb::zalsa_register_downcaster(db);
    <dyn Database>::init_view_casters(db);
}

fn save(db: &mut Db) -> String {
    <dyn Database>::verify_persisted_memos(db);
    serde_json::to_string(&<dyn Database>::as_serialize(db)).unwrap()
}

fn restore(text: &str) -> Db {
    let mut db = Db::default();
    <dyn Database>::deserialize(&mut db, &mut serde_json::Deserializer::from_str(text)).unwrap();
    register_views(&db);
    db
}

#[test]
fn accumulator_codecs_do_not_shadow_serde_methods() {
    use serde::{Deserialize, Serialize};

    let mut bytes = Vec::new();
    Diagnostic::serialize(&Diagnostic(7), &mut serde_json::Serializer::new(&mut bytes)).unwrap();
    let value = Diagnostic::deserialize(&mut serde_json::Deserializer::from_slice(&bytes)).unwrap();
    assert_eq!(value, Diagnostic(7));
}

#[test]
fn restore_reuses_contributions_in_execution_order_with_dag_deduplication() {
    let mut db = new_db(3);
    assert_eq!(diagnostics(&db), [99, 0, 10, 1, 11]);
    let mut db = restore(&save(&mut db));
    assert_eq!(diagnostics(&db), [99, 0, 10, 1, 11]);
    assert!(db.executed.lock().unwrap().is_empty());
    Order::get(&db).set_reversed(&mut db).to(true);
    assert_eq!(diagnostics(&db), [99, 1, 11, 0, 10]);
    assert_eq!(*db.executed.lock().unwrap(), ["root"]);
}

#[test]
fn custom_payloads_decode_once_on_first_accumulated_read() {
    let mut db = new_db(3);
    root(&db);
    let mut db = restore(&save(&mut db));
    DECODED.with(|count| count.set(0));
    root(&db);
    diagnostics(&db);
    let again = save(&mut db);
    DECODED.with(|count| assert_eq!(count.get(), 0));
    for _ in 0..2 {
        assert_eq!(
            root::accumulated::<Opaque>(&db)
                .iter()
                .map(|v| v.0)
                .collect::<Vec<_>>(),
            [0, 1]
        );
    }
    DECODED.with(|count| assert_eq!(count.get(), 2));
    assert_eq!(save(&mut db), again);
    assert!(db.executed.lock().unwrap().is_empty());
}

#[test]
fn unread_payloads_survive_repeated_saves() {
    let mut db = new_db(3);
    root(&db);
    let first = save(&mut db);
    let mut db = restore(&first);
    let second = save(&mut db);
    assert_eq!(first, second);
    let db = restore(&second);
    assert_eq!(diagnostics(&db), [99, 0, 10, 1, 11]);
    assert!(db.executed.lock().unwrap().is_empty());
}

#[test]
fn restored_summaries_follow_diagnostic_changes_when_return_values_backdate() {
    let mut db = new_db(0);
    assert_eq!(diagnostics(&db), [99]);
    let mut db = restore(&save(&mut db));
    for bits in [3, 1, 0, 2] {
        State::get(&db).set_bits(&mut db).to(bits);
        leaf(&db, Key::new(&db, 0));
        leaf(&db, Key::new(&db, 1));
        db.executed.lock().unwrap().clear();
        let report = db.certify_unchanged_memos();
        assert!(report.certified >= 2, "{report:?}");
        let mut expected = vec![99];
        for n in 0..2 {
            if bits & (1 << n) != 0 {
                expected.extend([n, n + 10]);
            }
        }
        assert_eq!(diagnostics(&db), expected);
        assert!(db.executed.lock().unwrap().is_empty());
        db = restore(&save(&mut db));
        assert_eq!(diagnostics(&db), expected);
        assert!(db.executed.lock().unwrap().is_empty());
    }
}

#[test]
fn mixed_codecs_refresh_only_the_child_without_a_codec() {
    let mut db = new_db(1);
    mixed(&db);
    let mut db = restore(&save(&mut db));
    assert_eq!(
        mixed::accumulated::<Diagnostic>(&db)
            .iter()
            .map(|d| d.0)
            .collect::<Vec<_>>(),
        [88]
    );
    assert_eq!(
        mixed::accumulated::<TransientDiagnostic>(&db)
            .iter()
            .map(|d| d.0)
            .collect::<Vec<_>>(),
        [7]
    );
    assert_eq!(*db.executed.lock().unwrap(), ["plain_leaf"]);
    State::get(&db).set_bits(&mut db).to(0);
    assert!(mixed::accumulated::<TransientDiagnostic>(&db).is_empty());
}

#[test]
fn transient_contributor_links_still_require_replay() {
    let mut db = new_db(3);
    flattened(&db);
    let db = restore(&save(&mut db));
    assert_eq!(
        flattened::accumulated::<Diagnostic>(&db)
            .iter()
            .map(|d| d.0)
            .collect::<Vec<_>>(),
        [0, 10, 1, 11]
    );
    assert_eq!(*db.executed.lock().unwrap(), ["flattened"]);
}

#[test]
fn a_partially_serialized_map_replays_before_exposing_any_values() {
    let mut db = new_db(3);
    mixed_own(&db);
    let mut db = restore(&save(&mut db));
    // A second save must not turn the partial map into a valid memo.
    let second = serde_json::to_string(&<dyn Database>::as_serialize(&mut db)).unwrap();
    assert!(db.executed.lock().unwrap().is_empty());
    let db = restore(&second);
    assert_eq!(
        mixed_own::accumulated::<Diagnostic>(&db)
            .iter()
            .map(|d| d.0)
            .collect::<Vec<_>>(),
        [80]
    );
    assert_eq!(
        mixed_own::accumulated::<TransientDiagnostic>(&db)
            .iter()
            .map(|d| d.0)
            .collect::<Vec<_>>(),
        [3]
    );
    assert_eq!(*db.executed.lock().unwrap(), ["mixed_own"]);
}

#[test]
fn saving_stale_memos_preserves_diagnostic_invalidation() {
    let mut db = new_db(0);
    assert_eq!(diagnostics(&db), [99]);
    State::get(&db).set_bits(&mut db).to(3);
    // Save without verifying: restored contributors must still notice the edit,
    // even though every query's return value remains zero.
    let text = serde_json::to_string(&<dyn Database>::as_serialize(&mut db)).unwrap();
    let db = restore(&text);
    assert_eq!(diagnostics(&db), [99, 0, 10, 1, 11]);
}

#[test]
fn variants_cannot_drop_their_own_persistable_contributions() {
    let mut db = new_db(0);
    leaf(&db, Key::new(&db, 0));
    <dyn Database>::record_memo_layer(&mut db);
    State::get(&db).set_bits(&mut db).to(1);
    assert_eq!(
        leaf::accumulated::<Diagnostic>(&db, Key::new(&db, 0)).len(),
        2
    );
    <dyn Database>::keep_variants(&db);
    State::get(&db).set_bits(&mut db).to(0);
    let _layer = <dyn Database>::end_memo_layer(&mut db);
    assert!(leaf::accumulated::<Diagnostic>(&db, Key::new(&db, 0)).is_empty());
    // A value-only variant would return zero here but lose the contributions
    // when rebuilding its dependency data, despite their persistence codecs.
    State::get(&db).set_bits(&mut db).to(1);
    db.executed.lock().unwrap().clear();
    assert_eq!(
        leaf::accumulated::<Diagnostic>(&db, Key::new(&db, 0)).len(),
        2
    );
    assert!(db.executed.lock().unwrap().is_empty(), "reuse the variant");
    let mut db = restore(&save(&mut db));
    State::get(&db).set_bits(&mut db).to(0);
    assert!(leaf::accumulated::<Diagnostic>(&db, Key::new(&db, 0)).is_empty());
}

#[test]
fn restored_variants_keep_custom_payloads_lazy() {
    let mut db = new_db(0);
    leaf(&db, Key::new(&db, 0));
    <dyn Database>::record_memo_layer(&mut db);
    State::get(&db).set_bits(&mut db).to(1);
    leaf(&db, Key::new(&db, 0));
    <dyn Database>::keep_variants(&db);
    State::get(&db).set_bits(&mut db).to(0);
    let _layer = <dyn Database>::end_memo_layer(&mut db);

    let mut db = restore(&save(&mut db));
    let mut db = restore(&save(&mut db));
    DECODED.with(|count| count.set(0));
    State::get(&db).set_bits(&mut db).to(1);
    leaf(&db, Key::new(&db, 0));
    assert_eq!(
        leaf::accumulated::<Diagnostic>(&db, Key::new(&db, 0)).len(),
        2
    );
    DECODED.with(|count| assert_eq!(count.get(), 0));
    for _ in 0..2 {
        let values = leaf::accumulated::<Opaque>(&db, Key::new(&db, 0));
        assert_eq!(values.len(), 1);
        assert_eq!(values[0].0, 0);
    }
    DECODED.with(|count| assert_eq!(count.get(), 1));
    assert!(db.executed.lock().unwrap().is_empty(), "reuse the variant");
}

#[test]
fn variants_preserve_the_contributor_graph_and_refresh_empty_summaries() {
    for restart in [false, true] {
        let mut db = new_db(0);
        assert_eq!(diagnostics(&db), [99]);
        <dyn Database>::record_memo_layer(&mut db);
        Order::get(&db).set_reversed(&mut db).to(true);
        assert_eq!(diagnostics(&db), [99]);
        <dyn Database>::keep_variants(&db);
        Order::get(&db).set_reversed(&mut db).to(false);
        let _layer = <dyn Database>::end_memo_layer(&mut db);
        if restart {
            db = restore(&save(&mut db));
        }

        // Every child still returns zero, but its previously empty side outputs
        // change. A parent's matching variant must keep the original ordered
        // graph, refresh children, and recompute its accumulator summary.
        State::get(&db).set_bits(&mut db).to(3);
        Order::get(&db).set_reversed(&mut db).to(true);
        db.executed.lock().unwrap().clear();
        assert_eq!(diagnostics(&db), [99, 1, 11, 0, 10]);
        assert_eq!(*db.executed.lock().unwrap(), ["leaf", "leaf"]);

        let mut db = restore(&save(&mut db));
        assert_eq!(diagnostics(&db), [99, 1, 11, 0, 10]);
        assert!(db.executed.lock().unwrap().is_empty());
        State::get(&db).set_bits(&mut db).to(0);
        assert_eq!(diagnostics(&db), [99]);
        assert_eq!(*db.executed.lock().unwrap(), ["leaf", "leaf"]);
    }
}

#[derive(Default)]
struct Store(Mutex<HashMap<salsa::SpillKey, Vec<u8>>>);

impl salsa::SpillStore for Store {
    fn put(&self, key: salsa::SpillKey, bytes: &[u8]) {
        self.0.lock().unwrap().insert(key, bytes.to_vec());
    }

    fn get(&self, key: salsa::SpillKey) -> Option<Vec<u8>> {
        self.0.lock().unwrap().get(&key).cloned()
    }
}

// The store is process-wide; only these lifecycle tests install one.
static STORE_FIXTURE: Mutex<()> = Mutex::new(());

struct ResetStore;
impl Drop for ResetStore {
    fn drop(&mut self) {
        salsa::set_spill_store(None);
    }
}

#[test]
fn spilled_values_keep_diagnostics_through_restore_and_backdating() {
    let _guard = STORE_FIXTURE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let _reset = ResetStore;
    salsa::set_spill_store(Some(Arc::new(Store::default())));
    let mut db = new_db(3);
    assert_eq!(diagnostics(&db), [99, 0, 10, 1, 11]);
    db.executed.lock().unwrap().clear();
    assert_eq!(db.spill_persisted().written, 4);
    assert_eq!(diagnostics(&db), [99, 0, 10, 1, 11]);
    assert!(db.executed.lock().unwrap().is_empty());

    let mut db = restore(&save(&mut db));
    assert_eq!(diagnostics(&db), [99, 0, 10, 1, 11]);
    assert!(db.executed.lock().unwrap().is_empty());
    db.spill_persisted();
    State::get(&db).set_bits(&mut db).to(0);
    assert_eq!(diagnostics(&db), [99]);
    assert_eq!(*db.executed.lock().unwrap(), ["leaf", "leaf"]);
    let db = restore(&save(&mut db));
    assert_eq!(diagnostics(&db), [99]);
    assert!(db.executed.lock().unwrap().is_empty());
}

#[test]
fn evicting_return_values_replaces_contributions_without_duplicates() {
    let mut db = new_db(3);
    assert_eq!(diagnostics(&db), [99, 0, 10, 1, 11]);
    db.executed.lock().unwrap().clear();
    db.values_in_memory(true, true, &["leaf"], &mut |_, _| {});
    assert_eq!(diagnostics(&db), [99, 0, 10, 1, 11]);
    assert_eq!(*db.executed.lock().unwrap(), ["leaf", "leaf"]);

    State::get(&db).set_bits(&mut db).to(0);
    db.values_in_memory(true, true, &[], &mut |_, _| {});
    assert_eq!(diagnostics(&db), [99]);
    let db = restore(&save(&mut db));
    assert_eq!(diagnostics(&db), [99]);
    assert!(db.executed.lock().unwrap().is_empty());
}

fn leaf_owner(db: &dyn TestDb, _key: salsa::Id) -> salsa::QueryOwnership {
    use salsa::plumbing::AsId;
    salsa::QueryOwnership::owned([State::get(db).as_id()])
}

#[test]
fn retiring_owned_values_preserves_native_contributions_and_reentry() {
    use salsa::plumbing::AsId;

    let _guard = STORE_FIXTURE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let _reset = ResetStore;
    // Persistent values are retained without a store, or spilled with one.
    for spill in [false, true] {
        salsa::set_spill_store(
            spill.then(|| Arc::new(Store::default()) as Arc<dyn salsa::SpillStore>),
        );
        let mut db = new_db(3);
        salsa::register_query_ownership::<leaf, dyn TestDb>(&mut db, leaf_owner);
        let owners = [State::get(&db).as_id()];
        salsa::activate_owner_roots(&mut db, &owners);
        assert_eq!(diagnostics(&db), [99, 0, 10, 1, 11]);
        db.executed.lock().unwrap().clear();
        let report = salsa::retire_owned_values(&mut db, &owners);
        assert_eq!(report.released, if spill { 2 } else { 0 });
        assert_eq!(report.retained, if spill { 0 } else { 2 });
        salsa::activate_owner_roots(&mut db, &owners);
        assert_eq!(diagnostics(&db), [99, 0, 10, 1, 11]);
        assert!(db.executed.lock().unwrap().is_empty());
        // Accumulated reads only need child metadata. Fetch the return values
        // themselves before expecting their RAM ownership links to reattach.
        leaf(&db, Key::new(&db, 0));
        leaf(&db, Key::new(&db, 1));
        assert_eq!(salsa::owner_index_stats(&mut db).memberships, 2);
        State::get(&db).set_bits(&mut db).to(0);
        assert_eq!(diagnostics(&db), [99]);
        let db = restore(&save(&mut db));
        assert_eq!(diagnostics(&db), [99]);
        assert!(db.executed.lock().unwrap().is_empty());
    }
}

#[salsa::tracked(persist, returns(copy), cycle_fn = recover_cycle, cycle_initial = initial_cycle)]
fn cyclic(db: &dyn TestDb, key: Key<'_>) -> u32 {
    Diagnostic(42).accumulate(db);
    if State::get(db).bits(db) == 0 {
        0
    } else {
        cyclic(db, Key::new(db, 1 - key.n(db)))
    }
}

fn initial_cycle(_db: &dyn TestDb, _id: salsa::Id, _last: Option<&u32>, _key: Key<'_>) -> u32 {
    0
}

fn recover_cycle(
    _db: &dyn TestDb,
    _cycle: &salsa::Cycle,
    _last: &u32,
    value: u32,
    _key: Key<'_>,
) -> u32 {
    value
}

#[test]
fn restore_preserves_upstreams_rejection_of_accumulators_in_fixpoint_cycles() {
    for restart in [false, true] {
        let mut db = new_db(0);
        assert_eq!(
            cyclic::accumulated::<Diagnostic>(&db, Key::new(&db, 0)).len(),
            1
        );
        if restart {
            db = restore(&save(&mut db));
            assert_eq!(
                cyclic::accumulated::<Diagnostic>(&db, Key::new(&db, 0)).len(),
                1
            );
        }
        State::get(&db).set_bits(&mut db).to(1);
        let panic = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            cyclic::accumulated::<Diagnostic>(&db, Key::new(&db, 0));
        }))
        .expect_err("persistence must not bypass native cycle restrictions");
        let message = panic
            .downcast_ref::<String>()
            .map(String::as_str)
            .or_else(|| panic.downcast_ref::<&str>().copied())
            .unwrap_or("");
        assert!(
            message.contains("doesn't support accumulated values"),
            "{message}"
        );
    }
}

#[test]
fn segmented_snapshots_restore_accumulators_without_replay() {
    let mut db = new_db(3);
    root(&db);
    let mut header = Vec::new();
    let mut segments = Vec::new();
    <dyn Database>::save_segments::<rmp_serde::encode::Error>(
        &mut db,
        |part| {
            header = rmp_serde::to_vec(part)?;
            Ok(())
        },
        |segment, part| {
            segments.push((segment.index, rmp_serde::to_vec(part)?));
            Ok(())
        },
    )
    .unwrap();
    let header: salsa::SegmentHeader = rmp_serde::from_slice(&header).unwrap();
    let mut db = Db::default();
    for (index, bytes) in segments {
        <dyn Database>::restore_segment(
            &mut db,
            &header,
            index,
            &mut rmp_serde::Deserializer::new(bytes.as_slice()),
        )
        .unwrap();
    }
    <dyn Database>::finish_segments(&mut db, header);
    register_views(&db);
    assert_eq!(diagnostics(&db), [99, 0, 10, 1, 11]);
    assert_eq!(
        root::accumulated::<Opaque>(&db)
            .iter()
            .map(|v| v.0)
            .collect::<Vec<_>>(),
        [0, 1]
    );
    assert!(db.executed.lock().unwrap().is_empty());
}

#[test]
fn binary_snapshots_preserve_payloads_and_summaries() {
    let mut db = new_db(3);
    root(&db);
    let bytes = rmp_serde::to_vec(&<dyn Database>::as_serialize(&mut db)).unwrap();
    let mut restored = Db::default();
    <dyn Database>::deserialize(
        &mut restored,
        &mut rmp_serde::Deserializer::new(bytes.as_slice()),
    )
    .unwrap();
    register_views(&restored);
    assert_eq!(diagnostics(&restored), [99, 0, 10, 1, 11]);
    assert!(restored.executed.lock().unwrap().is_empty());
}
