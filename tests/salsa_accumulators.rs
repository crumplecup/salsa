#![cfg(all(
    feature = "persistence",
    feature = "inventory",
    feature = "accumulator"
))]

//! Optimizations must preserve the native accumulator graph independently of
//! return-value equality: appearance, removal, execution order and DAG deduplication.

use salsa::{Accumulator, Database, Setter, Storage};
use std::sync::{Arc, Mutex};

trait Needs: salsa::Database + TestDb + std::fmt::Debug + salsa::Has<State> + salsa::Has<Diagnostic> + salsa::Has<Key<'static>> + salsa::Has<leaf_query> + salsa::Has<transient> + salsa::Has<root> + salsa::Has<unsaved_producer> + salsa::Has<unsaved_parent> + salsa::Has<direct> + salsa::Has<optional> {}

impl Needs for Db {}

#[salsa::input(persist, singleton)]
struct State {
    #[returns(copy)]
    diagnostics: u32,
    #[returns(copy)]
    reversed: bool,
}

// Intentionally no serde implementations: native accumulators don't require them.
#[salsa::accumulator]
#[derive(Debug, PartialEq, Eq)]
struct Diagnostic(u32);

trait TestDb: Database {
    fn record(&self, query: &'static str);
}

#[salsa::db(jars(State, Diagnostic, Key<'static>, leaf_query, transient, root, unsaved_producer, unsaved_parent, direct, optional))]
#[derive(Default, Clone)]
struct Db {
    storage: Storage<Self>,
    executed: Arc<Mutex<Vec<&'static str>>>,
}

impl Database for Db {}

impl TestDb for Db {
    fn record(&self, query: &'static str) {
        self.executed.lock().unwrap().push(query);
    }
}

#[salsa::interned(persist)]
struct Key<'db> {
    #[returns(copy)]
    n: u32,
}

fn leaf(db: &impl Needs, n: u32) -> u32 {
    leaf_query(db, Key::new(db, n))
}

#[salsa::tracked(persist, returns(copy))]
fn leaf_query<'db>(db: &'db impl Needs, key: Key<'db>) -> u32 {
    let n = key.n(db);
    db.record("leaf");
    if State::get(db).diagnostics(db) & (1 << n) != 0 {
        Diagnostic(n).accumulate(db);
    }
    0
}

#[salsa::tracked(returns(copy))]
fn transient(db: &impl Needs) -> u32 {
    db.record("transient");
    leaf(db, 0) + leaf(db, 1)
}

#[salsa::tracked(persist, returns(copy))]
fn root(db: &impl Needs) -> u32 {
    db.record("root");
    // Call order decides contribution order.
    if State::get(db).reversed(db) {
        let leaf = leaf(db, 1);
        leaf + transient(db)
    } else {
        let transient = transient(db);
        transient + leaf(db, 1)
    }
}

#[salsa::tracked(returns(copy))]
fn unsaved_producer(db: &impl Needs) -> u32 {
    if State::get(db).diagnostics(db) != 0 {
        Diagnostic(10).accumulate(db);
    }
    leaf(db, 0)
}

#[salsa::tracked(persist, returns(copy))]
fn unsaved_parent(db: &impl Needs) -> u32 {
    unsaved_producer(db)
}

/// No transient links: an empty diagnostic graph can be reused across a restore.
#[salsa::tracked(persist, returns(copy))]
fn direct(db: &impl Needs) -> u32 {
    db.record("direct");
    leaf(db, 0)
}

#[salsa::tracked(persist, returns(copy))]
fn optional(db: &impl Needs) -> u32 {
    if State::get(db).reversed(db) {
        leaf(db, 1)
    } else {
        leaf(db, 0) + leaf(db, 1)
    }
}

fn diagnostics(db: &Db) -> Vec<u32> {
    root::accumulated::<Diagnostic>(db)
        .iter()
        .map(|d| d.0)
        .collect()
}

fn new_db(bits: u32) -> Db {
    let db = Db::default();
    State::new(&db, bits, false);
    db
}

fn restore(db: &mut Db) -> Db {
    <dyn Database>::verify_persisted_memos(db);
    let text = serde_json::to_string(&<dyn Database>::as_serialize(db)).unwrap();
    let mut restored = Db::default();
    <dyn Database>::deserialize(
        &mut restored,
        &mut serde_json::Deserializer::from_str(&text),
    )
    .unwrap();
    TestDb::zalsa_register_downcaster(&restored);
    <dyn Database>::init_view_casters(&restored);
    restored
}

#[test]
fn certification_propagates_diagnostic_changes_through_backdated_values() {
    let mut db = new_db(0);
    assert!(diagnostics(&db).is_empty());
    for bits in [3, 1, 0, 2] {
        State::get(&db).set_diagnostics(&mut db).to(bits);
        // Both values backdate. Certification may spare their callers, but must
        // refresh the callers' accumulator summaries before marking them current.
        assert_eq!(leaf(&db, 0), 0);
        assert_eq!(leaf(&db, 1), 0);
        db.executed.lock().unwrap().clear();
        let report = db.certify_unchanged_memos();
        assert!(report.certified >= 2, "{report:?}");
        let expected: Vec<_> = (0..2).filter(|n| bits & (1 << n) != 0).collect();
        assert_eq!(diagnostics(&db), expected);
        assert!(db.executed.lock().unwrap().is_empty());
    }
}

#[test]
fn restore_reconstructs_diagnostics_in_native_order_without_duplicates() {
    let mut db = new_db(3);
    assert_eq!(diagnostics(&db), [0, 1]);
    let mut db = restore(&mut db);
    let report = db.certify_unchanged_memos();
    assert!(
        report
            .left_for
            .iter()
            .any(|(why, _)| why.contains("requires reexecution")),
        "{report:?}"
    );
    assert_eq!(root(&db), 0); // A plain value read must also restore side outputs.
    assert_eq!(diagnostics(&db), [0, 1]);
    State::get(&db).set_reversed(&mut db).to(true);
    assert_eq!(diagnostics(&db), [1, 0]);
    State::get(&db).set_diagnostics(&mut db).to(0);
    assert!(diagnostics(&db).is_empty());
}

#[test]
fn an_initially_empty_flattened_graph_can_later_produce_diagnostics() {
    let mut db = new_db(0);
    assert!(diagnostics(&db).is_empty());
    let mut db = restore(&mut db);
    assert!(diagnostics(&db).is_empty());
    State::get(&db).set_diagnostics(&mut db).to(3);
    // The children backdate after diagnostics appear. A flattened set of value
    // dependencies cannot replace the original contributor links, even if it
    // held no diagnostics at save time.
    leaf(&db, 0);
    leaf(&db, 1);
    db.certify_unchanged_memos();
    assert_eq!(diagnostics(&db), [0, 1]);
}

#[test]
fn empty_accumulators_with_a_persisted_query_graph_reuse_their_values() {
    let mut db = new_db(0);
    direct(&db);
    let mut db = restore(&mut db);
    assert_eq!(direct(&db), 0);
    assert!(db.executed.lock().unwrap().is_empty());
    State::get(&db).set_diagnostics(&mut db).to(1);
    leaf(&db, 0);
    let report = db.certify_unchanged_memos();
    assert!(report.certified >= 1, "{report:?}");
    assert_eq!(
        direct::accumulated::<Diagnostic>(&db)
            .iter()
            .map(|d| d.0)
            .collect::<Vec<_>>(),
        [0]
    );
}

#[test]
fn closure_verification_refreshes_diagnostics_without_executing_callers() {
    let mut db = new_db(0);
    assert!(diagnostics(&db).is_empty());
    State::get(&db).set_diagnostics(&mut db).to(3);
    leaf(&db, 0);
    leaf(&db, 1);
    db.executed.lock().unwrap().clear();
    <dyn Database>::verify_persisted_memos_by_closure_part(&db, 0, 1);
    assert_eq!(diagnostics(&db), [0, 1]);
    assert!(db.executed.lock().unwrap().is_empty());
}

#[test]
fn empty_variant_cannot_hide_later_contributions_behind_an_equal_child_value() {
    let mut db = new_db(1);
    assert_eq!(direct::accumulated::<Diagnostic>(&db).len(), 1);
    <dyn Database>::record_memo_layer(&mut db);
    State::get(&db).set_diagnostics(&mut db).to(0);
    assert!(direct::accumulated::<Diagnostic>(&db).is_empty());
    <dyn Database>::keep_variants(&db);
    State::get(&db).set_diagnostics(&mut db).to(1);
    let _layer = <dyn Database>::end_memo_layer(&mut db);
    // The child still returns zero, but its diagnostic stream has changed.
    // A value fingerprint cannot stand in for that child's contributor link.
    assert_eq!(direct::accumulated::<Diagnostic>(&db).len(), 1);
    State::get(&db).set_diagnostics(&mut db).to(0);
    assert!(direct::accumulated::<Diagnostic>(&db).is_empty());
    State::get(&db).set_diagnostics(&mut db).to(1);
    assert_eq!(direct::accumulated::<Diagnostic>(&db).len(), 1);
}

#[test]
fn saving_again_before_reading_restored_memos_retains_the_replay_requirement() {
    let mut db = new_db(3);
    assert_eq!(diagnostics(&db), [0, 1]);
    let mut db = restore(&mut db);
    // Serialize without verification or reads. Encoded values may be reused,
    // but their out-of-date marker must survive this second save.
    let text = serde_json::to_string(&<dyn Database>::as_serialize(&mut db)).unwrap();
    let mut db = Db::default();
    <dyn Database>::deserialize(&mut db, &mut serde_json::Deserializer::from_str(&text)).unwrap();
    TestDb::zalsa_register_downcaster(&db);
    <dyn Database>::init_view_casters(&db);
    <dyn Database>::verify_persisted_memos_by_closure_part(&db, 0, 1);
    db.certify_unchanged_memos();
    assert_eq!(diagnostics(&db), [0, 1]);
}

#[test]
fn bulk_verification_reconstructs_diagnostics_before_reporting_memos_current() {
    let mut db = new_db(3);
    assert_eq!(diagnostics(&db), [0, 1]);
    let db = restore(&mut db);
    assert!(!<dyn Database>::unverified_persisted_memos(&db).is_empty());
    <dyn Database>::verify_persisted_memos(&db);
    assert!(<dyn Database>::unverified_persisted_memos(&db).is_empty());
    assert!(!db.executed.lock().unwrap().is_empty());
    db.executed.lock().unwrap().clear();
    assert_eq!(diagnostics(&db), [0, 1]);
    assert!(db.executed.lock().unwrap().is_empty());
}

#[test]
fn changing_a_branch_retires_its_contributions_after_restore() {
    fn collected(db: &Db) -> Vec<u32> {
        optional::accumulated::<Diagnostic>(db)
            .iter()
            .map(|d| d.0)
            .collect()
    }
    let mut db = new_db(3);
    assert_eq!(collected(&db), [0, 1]);
    let mut db = restore(&mut db);
    assert_eq!(collected(&db), [0, 1]);
    State::get(&db).set_reversed(&mut db).to(true);
    db.certify_unchanged_memos();
    assert_eq!(collected(&db), [1]);
    State::get(&db).set_reversed(&mut db).to(false);
    assert_eq!(collected(&db), [0, 1]);
}

#[test]
fn save_reports_distinguish_missing_payloads_from_unsaved_contributors() {
    use tracing_subscriber::layer::SubscriberExt as _;

    #[derive(Clone)]
    struct Reports(Arc<Mutex<Vec<Fields>>>, std::thread::ThreadId);

    #[derive(Debug, Default)]
    struct Fields {
        ingredient: String,
        payloads: Option<u64>,
        graph: Option<u64>,
    }

    impl tracing::field::Visit for Fields {
        fn record_u64(&mut self, field: &tracing::field::Field, value: u64) {
            match field.name() {
                "accumulator_payload_replays" => self.payloads = Some(value),
                "accumulator_graph_replays" => self.graph = Some(value),
                _ => {}
            }
        }

        fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
            if field.name() == "ingredient" {
                self.ingredient = value.to_owned();
            }
        }

        fn record_debug(&mut self, _: &tracing::field::Field, _: &impl Needs) {}
    }

    impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for Reports {
        fn on_event(
            &self,
            event: &tracing::Event<'_>,
            _: tracing_subscriber::layer::Context<'_, S>,
        ) {
            if event.metadata().target() == "salsa::persistence"
                && std::thread::current().id() == self.1
            {
                let mut fields = Fields::default();
                event.record(&mut fields);
                if fields.payloads.is_some() {
                    self.0.lock().unwrap().push(fields);
                }
            }
        }
    }

    let reports = Reports(Arc::default(), std::thread::current().id());
    let subscriber = tracing_subscriber::registry().with(reports.clone());
    // Keep the subscriber registered while other tests log on their own threads.
    // The layer records this thread only, so parallel databases don't mix counts.
    tracing::subscriber::set_global_default(subscriber).unwrap();
    for (bits, payloads) in [(0, 0), (3, 2)] {
        reports.0.lock().unwrap().clear();
        let mut db = new_db(bits);
        root(&db);
        unsaved_parent(&db);
        serde_json::to_string(&<dyn Database>::as_serialize(&mut db)).unwrap();
        let reports = reports.0.lock().unwrap();
        let root = reports
            .iter()
            .find(|report| report.ingredient == "root")
            .unwrap_or_else(|| panic!("no root save report: {reports:?}"));
        assert_eq!(root.payloads, Some(0));
        // The forwarding query has no contributions of its own. Its ordered
        // persisted contributor links survive separately from the value sets.
        assert_eq!(root.graph, Some(0));
        let unsaved = reports
            .iter()
            .find(|report| report.ingredient == "unsaved_parent")
            .unwrap();
        assert_eq!(unsaved.payloads, Some(0));
        assert_eq!(unsaved.graph, Some(u64::from(bits != 0)));
        let leaf = reports
            .iter()
            .find(|report| report.ingredient == "leaf_query")
            .unwrap();
        assert_eq!(leaf.payloads, Some(payloads));
        assert_eq!(leaf.graph, Some(0));
    }
}
