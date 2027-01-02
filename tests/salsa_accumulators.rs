#![cfg(all(feature = "persistence", feature = "accumulator"))]

//! Optimizations must preserve the native accumulator graph independently of
//! return-value equality: appearance, removal, execution order and DAG deduplication.

#[path = "common/process.rs"]
mod process;

use salsa::{Accumulator, Branded, Database, Query, Setter, Slotted, Storage};
use std::sync::{Arc, Mutex};

trait Needs:
    salsa::Database
    + TestDb
    + salsa::Has<State>
    + salsa::Has<Diagnostic>
    + salsa::Has<Key<'static>>
    + salsa::Has<leaf_query>
    + salsa::Has<transient>
    + salsa::Has<root>
    + salsa::Has<unsaved_producer>
    + salsa::Has<unsaved_parent>
    + salsa::Has<direct>
    + salsa::Has<optional>
{
}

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

fn leaf<'db, 'b>(query: &mut Query<'db, 'b, '_, impl Needs>, n: u32) -> u32 {
    *{
        let arg = Key::new_in(query, n).key();
        leaf_query::in_query(query, arg)
    }
    .unwrap()
}

#[salsa::tracked(persist, returns(copy))]
fn leaf_query<'db, 'b>(
    query: &mut Query<'db, 'b, '_, impl Needs>,
    key: Branded<'db, 'b, Key<'db>>,
) -> Result<u32, salsa::Stopped> {
    let n = Key::n_in(query.slotted(key), query);
    query.db().record("leaf");
    if diagnostics_wanted(query) & (1 << n) != 0 {
        Diagnostic(n).accumulate_in(query);
    }
    Ok(0)
}

fn state<'db, 'b>(query: &mut Query<'db, 'b, '_, impl Needs>) -> Slotted<'db, 'b, State> {
    State::get_in(query).unwrap()
}

fn diagnostics_wanted<'db, 'b>(query: &mut Query<'db, 'b, '_, impl Needs>) -> u32 {
    State::diagnostics_in(state(query), query)
}

fn reversed<'db, 'b>(query: &mut Query<'db, 'b, '_, impl Needs>) -> bool {
    State::reversed_in(state(query), query)
}

#[salsa::tracked(returns(copy))]
fn transient<'db, 'b>(query: &mut Query<'db, 'b, '_, impl Needs>) -> Result<u32, salsa::Stopped> {
    query.db().record("transient");
    Ok(leaf(query, 0) + leaf(query, 1))
}

#[salsa::tracked(persist, returns(copy))]
fn root<'db, 'b>(query: &mut Query<'db, 'b, '_, impl Needs>) -> Result<u32, salsa::Stopped> {
    query.db().record("root");
    // Call order decides contribution order.
    Ok(if reversed(query) {
        let leaf = leaf(query, 1);
        leaf + *transient::in_query(query)?
    } else {
        let transient = *transient::in_query(query)?;
        transient + leaf(query, 1)
    })
}

#[salsa::tracked(returns(copy))]
fn unsaved_producer<'db, 'b>(
    query: &mut Query<'db, 'b, '_, impl Needs>,
) -> Result<u32, salsa::Stopped> {
    if diagnostics_wanted(query) != 0 {
        Diagnostic(10).accumulate_in(query);
    }
    Ok(leaf(query, 0))
}

#[salsa::tracked(persist, returns(copy))]
fn unsaved_parent<'db, 'b>(
    query: &mut Query<'db, 'b, '_, impl Needs>,
) -> Result<u32, salsa::Stopped> {
    Ok(*unsaved_producer::in_query(query)?)
}

/// No transient links: an empty diagnostic graph can be reused across a restore.
#[salsa::tracked(persist, returns(copy))]
fn direct<'db, 'b>(query: &mut Query<'db, 'b, '_, impl Needs>) -> Result<u32, salsa::Stopped> {
    query.db().record("direct");
    Ok(leaf(query, 0))
}

#[salsa::tracked(persist, returns(copy))]
fn optional<'db, 'b>(query: &mut Query<'db, 'b, '_, impl Needs>) -> Result<u32, salsa::Stopped> {
    Ok(if reversed(query) {
        leaf(query, 1)
    } else {
        leaf(query, 0) + leaf(query, 1)
    })
}

/// The entries from outside a query.
fn run_leaf(outside: &mut salsa::Outside<Db>, db: &Db, n: u32) -> u32 {
    outside
        .session(db, |session| {
            {
                let arg = Key::new_in(session, n).key();
                leaf_query::in_session(session, arg)
            }
            .unwrap()
        })
        .unwrap()
}

fn run_root(outside: &mut salsa::Outside<Db>, db: &Db) -> u32 {
    outside
        .session(db, |session| root::in_session(session).unwrap())
        .unwrap()
}

fn run_direct(outside: &mut salsa::Outside<Db>, db: &Db) -> u32 {
    outside
        .session(db, |session| direct::in_session(session).unwrap())
        .unwrap()
}

fn run_unsaved_parent(outside: &mut salsa::Outside<Db>, db: &Db) -> u32 {
    outside
        .session(db, |session| unsaved_parent::in_session(session).unwrap())
        .unwrap()
}

/// The singleton, as a plain handle to set it with.
fn state_of(outside: &mut salsa::Outside<Db>, db: &Db) -> salsa::Detached<State, Db> {
    outside
        .session(db, |session| {
            session.detach(State::get_in(session).unwrap().key())
        })
        .unwrap()
}

fn collect(diagnostics: Vec<&Diagnostic>) -> Vec<u32> {
    diagnostics.iter().map(|d| d.0).collect()
}

fn diagnostics(outside: &mut salsa::Outside<Db>, db: &Db) -> Vec<u32> {
    outside
        .session(db, |session| {
            collect(root::accumulated_in::<Diagnostic, _>(session).unwrap())
        })
        .unwrap()
}

fn direct_diagnostics(outside: &mut salsa::Outside<Db>, db: &Db) -> Vec<u32> {
    outside
        .session(db, |session| {
            collect(direct::accumulated_in::<Diagnostic, _>(session).unwrap())
        })
        .unwrap()
}

fn optional_diagnostics(outside: &mut salsa::Outside<Db>, db: &Db) -> Vec<u32> {
    outside
        .session(db, |session| {
            collect(optional::accumulated_in::<Diagnostic, _>(session).unwrap())
        })
        .unwrap()
}

fn new_db(bits: u32) -> (Db, salsa::Outside<Db>) {
    let (db, mut outside) = Db::open();
    outside
        .session(&db, |session| {
            State::new_in(session, bits, false).unwrap();
        })
        .unwrap();
    (db, outside)
}

/// A database that `make` made, saved as a host saves it (every persisted memo verified first), and what `after` makes of what is restored
/// from the save in a new process: a restart.
fn after_a_restore(
    test: &str,
    make: impl FnOnce() -> (Db, salsa::Outside<Db>),
    after: impl FnOnce(Db, salsa::Outside<Db>),
) {
    process::across_restart(
        test,
        || {
            let (mut db, mut outside) = make();
            salsa::PersistenceExt::verify_persisted_memos(&db, &mut outside);
            serde_json::to_string(&salsa::PersistenceExt::as_serialize(&mut db, &mut outside))
                .unwrap()
        },
        |text: String| {
            let (db, outside) = restored_from(&text);
            after(db, outside)
        },
    );
}

fn restored_from(text: &str) -> (Db, salsa::Outside<Db>) {
    let (mut restored, mut outside) = Db::open();
    salsa::PersistenceExt::deserialize(
        &mut restored,
        &mut outside,
        &mut serde_json::Deserializer::from_str(text),
    )
    .unwrap();
    (restored, outside)
}

#[test]
fn certification_propagates_diagnostic_changes_through_backdated_values() {
    let (mut db, mut outside) = new_db(0);
    assert!(diagnostics(&mut outside, &db).is_empty());
    for bits in [3, 1, 0, 2] {
        let hoisted0 = state_of(&mut outside, &db);
        State::set_diagnostics(&mut outside, hoisted0, &mut db)
            .unwrap()
            .to(bits);
        // Both values backdate. Certification may spare their callers, but must
        // refresh the callers' accumulator summaries before marking them current.
        assert_eq!(run_leaf(&mut outside, &db, 0), 0);
        assert_eq!(run_leaf(&mut outside, &db, 1), 0);
        db.executed.lock().unwrap().clear();
        let report = db.certify_unchanged_memos(&mut outside);
        assert!(report.certified >= 2, "{report:?}");
        let expected: Vec<_> = (0..2).filter(|n| bits & (1 << n) != 0).collect();
        assert_eq!(diagnostics(&mut outside, &db), expected);
        assert!(db.executed.lock().unwrap().is_empty());
    }
}

#[test]
fn restore_reconstructs_diagnostics_in_native_order_without_duplicates() {
    after_a_restore(
        "restore_reconstructs_diagnostics_in_native_order_without_duplicates",
        || {
            let (db, mut outside) = new_db(3);
            assert_eq!(diagnostics(&mut outside, &db), [0, 1]);
            (db, outside)
        },
        |mut db, mut outside| {
            let report = db.certify_unchanged_memos(&mut outside);
            assert!(
                report
                    .left_for
                    .iter()
                    .any(|(why, _)| why.contains("requires reexecution")),
                "{report:?}"
            );
            assert_eq!(run_root(&mut outside, &db), 0); // A plain value read must also restore side outputs.
            assert_eq!(diagnostics(&mut outside, &db), [0, 1]);
            let hoisted0 = state_of(&mut outside, &db);
            State::set_reversed(&mut outside, hoisted0, &mut db)
                .unwrap()
                .to(true);
            assert_eq!(diagnostics(&mut outside, &db), [1, 0]);
            let hoisted0 = state_of(&mut outside, &db);
            State::set_diagnostics(&mut outside, hoisted0, &mut db)
                .unwrap()
                .to(0);
            assert!(diagnostics(&mut outside, &db).is_empty());
        },
    );
}

#[test]
fn an_initially_empty_flattened_graph_can_later_produce_diagnostics() {
    after_a_restore(
        "an_initially_empty_flattened_graph_can_later_produce_diagnostics",
        || {
            let (db, mut outside) = new_db(0);
            assert!(diagnostics(&mut outside, &db).is_empty());
            (db, outside)
        },
        |mut db, mut outside| {
            assert!(diagnostics(&mut outside, &db).is_empty());
            let hoisted0 = state_of(&mut outside, &db);
            State::set_diagnostics(&mut outside, hoisted0, &mut db)
                .unwrap()
                .to(3);
            // The children backdate after diagnostics appear. A flattened set of value
            // dependencies cannot replace the original contributor links, even if it
            // held no diagnostics at save time.
            run_leaf(&mut outside, &db, 0);
            run_leaf(&mut outside, &db, 1);
            db.certify_unchanged_memos(&mut outside);
            assert_eq!(diagnostics(&mut outside, &db), [0, 1]);
        },
    );
}

#[test]
fn empty_accumulators_with_a_persisted_query_graph_reuse_their_values() {
    after_a_restore(
        "empty_accumulators_with_a_persisted_query_graph_reuse_their_values",
        || {
            let (db, mut outside) = new_db(0);
            run_direct(&mut outside, &db);
            (db, outside)
        },
        |mut db, mut outside| {
            assert_eq!(run_direct(&mut outside, &db), 0);
            assert!(db.executed.lock().unwrap().is_empty());
            let hoisted0 = state_of(&mut outside, &db);
            State::set_diagnostics(&mut outside, hoisted0, &mut db)
                .unwrap()
                .to(1);
            run_leaf(&mut outside, &db, 0);
            let report = db.certify_unchanged_memos(&mut outside);
            assert!(report.certified >= 1, "{report:?}");
            assert_eq!(direct_diagnostics(&mut outside, &db), [0]);
        },
    );
}

#[test]
fn closure_verification_refreshes_diagnostics_without_executing_callers() {
    let (mut db, mut outside) = new_db(0);
    assert!(diagnostics(&mut outside, &db).is_empty());
    let hoisted0 = state_of(&mut outside, &db);
    State::set_diagnostics(&mut outside, hoisted0, &mut db)
        .unwrap()
        .to(3);
    run_leaf(&mut outside, &db, 0);
    run_leaf(&mut outside, &db, 1);
    db.executed.lock().unwrap().clear();
    salsa::PersistenceExt::verify_persisted_memos_by_closure_part(&db, &mut outside, 0, 1);
    assert_eq!(diagnostics(&mut outside, &db), [0, 1]);
    assert!(db.executed.lock().unwrap().is_empty());
}

#[test]
fn empty_variant_cannot_hide_later_contributions_behind_an_equal_child_value() {
    let (mut db, mut outside) = new_db(1);
    assert_eq!(direct_diagnostics(&mut outside, &db).len(), 1);
    salsa::Database::record_memo_layer(&mut db, &mut outside);
    let hoisted0 = state_of(&mut outside, &db);
    State::set_diagnostics(&mut outside, hoisted0, &mut db)
        .unwrap()
        .to(0);
    assert!(direct_diagnostics(&mut outside, &db).is_empty());
    salsa::PersistenceExt::keep_variants(&db, &mut outside);
    let hoisted0 = state_of(&mut outside, &db);
    State::set_diagnostics(&mut outside, hoisted0, &mut db)
        .unwrap()
        .to(1);
    let _layer = salsa::Database::end_memo_layer(&mut db, &mut outside);
    // The child still returns zero, but its diagnostic stream has changed.
    // A value fingerprint cannot stand in for that child's contributor link.
    assert_eq!(direct_diagnostics(&mut outside, &db).len(), 1);
    let hoisted0 = state_of(&mut outside, &db);
    State::set_diagnostics(&mut outside, hoisted0, &mut db)
        .unwrap()
        .to(0);
    assert!(direct_diagnostics(&mut outside, &db).is_empty());
    let hoisted0 = state_of(&mut outside, &db);
    State::set_diagnostics(&mut outside, hoisted0, &mut db)
        .unwrap()
        .to(1);
    assert_eq!(direct_diagnostics(&mut outside, &db).len(), 1);
}

#[test]
fn saving_again_before_reading_restored_memos_retains_the_replay_requirement() {
    const TEST: &str = "saving_again_before_reading_restored_memos_retains_the_replay_requirement";
    // The first process saves; the second restores that and saves again; the third restores that.
    process::across_restarts::<String>(TEST, 3, |stage, text| match stage {
        0 => {
            let (mut db, mut outside) = new_db(3);
            assert_eq!(diagnostics(&mut outside, &db), [0, 1]);
            salsa::PersistenceExt::verify_persisted_memos(&db, &mut outside);
            serde_json::to_string(&salsa::PersistenceExt::as_serialize(&mut db, &mut outside))
                .unwrap()
        }
        1 => {
            let (mut db, mut outside) = restored_from(&text.unwrap());
            // Serialize without verification or reads. Encoded values may be reused,
            // but their out-of-date marker must survive this second save.
            serde_json::to_string(&salsa::PersistenceExt::as_serialize(&mut db, &mut outside))
                .unwrap()
        }
        _ => {
            let text = text.unwrap();
            let (mut db, mut outside) = restored_from(&text);
            salsa::PersistenceExt::verify_persisted_memos_by_closure_part(&db, &mut outside, 0, 1);
            db.certify_unchanged_memos(&mut outside);
            assert_eq!(diagnostics(&mut outside, &db), [0, 1]);
            text
        }
    });
}

#[test]
fn bulk_verification_reconstructs_diagnostics_before_reporting_memos_current() {
    after_a_restore(
        "bulk_verification_reconstructs_diagnostics_before_reporting_memos_current",
        || {
            let (db, mut outside) = new_db(3);
            assert_eq!(diagnostics(&mut outside, &db), [0, 1]);
            (db, outside)
        },
        |db, mut outside| {
            assert!(!salsa::PersistenceExt::unverified_persisted_memos(&db).is_empty());
            salsa::PersistenceExt::verify_persisted_memos(&db, &mut outside);
            assert!(salsa::PersistenceExt::unverified_persisted_memos(&db).is_empty());
            assert!(!db.executed.lock().unwrap().is_empty());
            db.executed.lock().unwrap().clear();
            assert_eq!(diagnostics(&mut outside, &db), [0, 1]);
            assert!(db.executed.lock().unwrap().is_empty());
        },
    );
}

#[test]
fn changing_a_branch_retires_its_contributions_after_restore() {
    fn collected(outside: &mut salsa::Outside<Db>, db: &Db) -> Vec<u32> {
        optional_diagnostics(outside, db)
    }
    after_a_restore(
        "changing_a_branch_retires_its_contributions_after_restore",
        || {
            let (db, mut outside) = new_db(3);
            assert_eq!(collected(&mut outside, &db), [0, 1]);
            (db, outside)
        },
        |mut db, mut outside| {
            assert_eq!(collected(&mut outside, &db), [0, 1]);
            let hoisted0 = state_of(&mut outside, &db);
            State::set_reversed(&mut outside, hoisted0, &mut db)
                .unwrap()
                .to(true);
            db.certify_unchanged_memos(&mut outside);
            assert_eq!(collected(&mut outside, &db), [1]);
            let hoisted0 = state_of(&mut outside, &db);
            State::set_reversed(&mut outside, hoisted0, &mut db)
                .unwrap()
                .to(false);
            assert_eq!(collected(&mut outside, &db), [0, 1]);
        },
    );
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

        fn record_debug(&mut self, _: &tracing::field::Field, _: &dyn std::fmt::Debug) {}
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

    process::each(
        "save_reports_distinguish_missing_payloads_from_unsaved_contributors",
        &[(0, 0), (3, 2)],
        |&(bits, payloads)| {
            let reports = Reports(Arc::default(), std::thread::current().id());
            let subscriber = tracing_subscriber::registry().with(reports.clone());
            tracing::subscriber::set_global_default(subscriber).unwrap();
            let (mut db, mut outside) = new_db(bits);
            run_root(&mut outside, &db);
            run_unsaved_parent(&mut outside, &db);
            serde_json::to_string(&salsa::PersistenceExt::as_serialize(&mut db, &mut outside))
                .unwrap();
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
        },
    );
}
