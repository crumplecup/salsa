#![cfg(feature = "persistence")]

//! Owner links follow actual RAM representations, including delayed and encoded payloads.

mod common;
#[path = "common/process.rs"]
mod process;

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use salsa::plumbing::ZalsaDatabase;
use salsa::{Database, Id, QueryOwnership, Setter, SpillKey, SpillStore, Storage};

trait Needs:
    salsa::Database
    + salsa::Identity<Is = Db>
    + salsa::Has<Source>
    + salsa::Has<Arguments<'static>>
    + salsa::Has<Reusable<'static>>
    + salsa::Has<Assigned<'static>>
    + salsa::Has<transient>
    + salsa::Has<persisted>
    + salsa::Has<volatile>
    + salsa::Has<cycle>
    + salsa::Has<limited>
    + salsa::Has<interruptible>
    + salsa::Has<keys>
    + salsa::Has<reused_payload>
    + salsa::Has<assigned>
    + salsa::Has<assign>
    + salsa::Has<cancellable>
    + salsa::Has<immediate_fallback>
{
}

impl Needs for Db {}

static FIXTURE: Mutex<()> = Mutex::new(());
static EXECUTIONS: AtomicUsize = AtomicUsize::new(0);
static CLASSIFICATIONS: AtomicUsize = AtomicUsize::new(0);
static DECODES: AtomicUsize = AtomicUsize::new(0);

/// A new input, as the database holds it.
macro_rules! make {
    ($outside:ident, $db:expr, $input:ident $(, $arg:expr)*) => {{
        let db: &Db = &*$db;
        $outside.session(db, |session| {
            { let made = $input::new_in(session $(, $arg)*).key(); session.detach(made) }
        })
        .unwrap()
    }};
}

/// What a query that gives a `Payload` says for the arguments that have the id: how it is held, and what it holds.
macro_rules! seen {
    ($outside:ident, $db:expr, $query:ident, $key:expr) => {{
        let db: &Db = &*$db;
        $outside
            .session(db, |session| {
                let payload = {
                    let arg = session.adopt_id::<Arguments>($key).unwrap();
                    $query::in_session(session, arg)
                }
                .unwrap();
                Seen {
                    alive: Arc::downgrade(&payload.alive),
                    bytes: payload.bytes.clone(),
                }
            })
            .unwrap()
    }};
}

/// What a query that gives a small value says for the arguments that have the id.
macro_rules! value {
    ($outside:ident, $db:expr, $query:ident, $key:expr) => {{
        let db: &Db = &*$db;
        $outside
            .session(db, |session| {
                {
                    let arg = session.adopt_id::<Arguments>($key).unwrap();
                    $query::in_session(session, arg)
                }
                .unwrap()
            })
            .unwrap()
    }};
}

/// What a `Payload` is, without the borrow of the session that read it.
struct Seen {
    alive: std::sync::Weak<()>,
    bytes: Vec<u8>,
}

#[salsa::input(persist)]
struct Source {
    owners: Vec<Id>,
    #[returns(copy)]
    value: u8,
}

#[salsa::interned(persist)]
struct Arguments<'db> {
    source: salsa::Detached<Source, Db>,
    offset: u8,
}

#[salsa::db(jars(Source, Arguments<'static>, Reusable<'static>, Assigned<'static>, transient, persisted, volatile, cycle, limited, interruptible, keys, reused_payload, assigned, assign, cancellable, immediate_fallback), spill(common::GlobalSpill))]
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

#[derive(Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
struct Payload {
    #[serde(serialize_with = "encode_bytes", deserialize_with = "decode_bytes")]
    bytes: Vec<u8>,
    #[serde(skip)]
    alive: Arc<()>,
}

fn encode_bytes<S: serde::Serializer>(bytes: &[u8], serializer: S) -> Result<S::Ok, S::Error> {
    if bytes.first() == Some(&255) {
        return Err(serde::ser::Error::custom("fixture rejects encoding"));
    }
    serde::Serialize::serialize(bytes, serializer)
}

fn decode_bytes<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<Vec<u8>, D::Error> {
    DECODES.fetch_add(1, Ordering::SeqCst);
    serde::Deserialize::deserialize(deserializer)
}

/// The source the arguments are of, read by a query.
fn source_of<'db, 'b>(
    session: &mut salsa::Session<'db, 'b, '_, impl Needs, impl salsa::Role>,
    arguments: salsa::Branded<'db, 'b, Arguments<'db>>,
) -> salsa::Slotted<'db, 'b, Source> {
    session
        .attach_slot(*Arguments::source_in(session.slotted(arguments), session))
        .unwrap()
}

fn payload<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    arguments: salsa::Branded<'db, 'b, Arguments<'db>>,
) -> Payload {
    EXECUTIONS.fetch_add(1, Ordering::SeqCst);
    let offset = *Arguments::offset_in(query.slotted(arguments), query);
    Payload {
        bytes: vec![
            Source::value_in(source_of(query, arguments), query).wrapping_add(offset);
            4096
        ],
        alive: Arc::new(()),
    }
}

#[salsa::tracked(returns(ref))]
fn transient<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    arguments: salsa::Branded<'db, 'b, Arguments<'db>>,
) -> Result<Payload, salsa::Stopped> {
    Ok(payload(query, arguments))
}

#[salsa::tracked(persist, returns(ref))]
fn persisted<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    arguments: salsa::Branded<'db, 'b, Arguments<'db>>,
) -> Result<Payload, salsa::Stopped> {
    Ok(payload(query, arguments))
}

#[salsa::tracked(returns(ref))]
fn volatile<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    arguments: salsa::Branded<'db, 'b, Arguments<'db>>,
) -> Result<Payload, salsa::Stopped> {
    query.report_untracked_read();
    Ok(payload(query, arguments))
}

/// What owns the source of the arguments that have the id.
fn owners_of_source(session: &mut salsa::Session<'_, '_, '_, Db>, id: Id) -> Vec<Id> {
    let arguments = session.adopt_id::<Arguments>(id).unwrap();
    let source = source_of(session, arguments);
    Source::owners_in(source, session).clone()
}

fn owners(session: &mut salsa::Session<'_, '_, '_, Db>, id: Id) -> QueryOwnership {
    CLASSIFICATIONS.fetch_add(1, Ordering::SeqCst);
    QueryOwnership::owned(owners_of_source(session, id))
}

fn register(outside: &mut salsa::Outside<Db>, db: &mut Db) {
    salsa::register_query_ownership::<transient, Db>(outside, db, owners).unwrap();
    salsa::register_query_ownership::<persisted, Db>(outside, db, owners).unwrap();
    salsa::register_query_ownership::<volatile, Db>(outside, db, owners).unwrap();
}

/// The id of the arguments for the source and the offset.
fn arguments_id(
    outside: &mut salsa::Outside<Db>,
    db: &Db,
    source: salsa::Detached<Source, Db>,
    offset: u8,
) -> Id {
    outside
        .session(db, |session| {
            Arguments::new_in(session, source, offset).key().id()
        })
        .unwrap()
}

/// The id of the arguments for the source and the offset, which `persisted` has been asked for.
fn persisted_id(
    outside: &mut salsa::Outside<Db>,
    db: &Db,
    source: salsa::Detached<Source, Db>,
    offset: u8,
) -> Id {
    outside
        .session(db, |session| {
            let key = Arguments::new_in(session, source, offset).key();
            persisted::in_session(session, key).unwrap();
            key.id()
        })
        .unwrap()
}

fn fixture() -> (Db, Id, salsa::Detached<Source, Db>, Id, salsa::Outside<Db>) {
    let (mut db, mut outside) = Db::open();
    register(&mut outside, &mut db);
    let root = make!(outside, &db, Source, vec![], 0).id();
    salsa::activate_owner_roots(&mut outside, &mut db, &[root]);
    let source = make!(outside, &db, Source, vec![root], 7);
    let key = arguments_id(&mut outside, &db, source, 0);
    (db, root, source, key, outside)
}

#[derive(Default)]
struct Store {
    bytes: Mutex<HashMap<SpillKey, Vec<u8>>>,
    panic_put: AtomicBool,
}

impl SpillStore for Store {
    fn put(&self, key: SpillKey, bytes: &[u8]) {
        assert!(
            !self.panic_put.load(Ordering::SeqCst),
            "fixture store panics"
        );
        self.bytes.lock().unwrap().insert(key, bytes.to_vec());
    }

    fn get(&self, key: SpillKey) -> Option<Vec<u8>> {
        self.bytes.lock().unwrap().get(&key).cloned()
    }
}

struct Reset;
impl Drop for Reset {
    fn drop(&mut self) {
        common::set_spill_store(None);
    }
}

#[test]
fn replacement_releases_deferred_allocations_at_the_exclusive_boundary() {
    let _fixture = FIXTURE.lock().unwrap();
    let (mut db, root, source, key, mut outside) = fixture();
    let old = seen!(outside, &db, transient, key).alive;
    Source::set_value(&mut outside, source, &mut db)
        .unwrap()
        .to(8);
    let current = seen!(outside, &db, transient, key).alive;
    assert_eq!(
        salsa::owner_index_stats(&mut outside, &mut db).memberships,
        1
    );
    assert_eq!(
        old.strong_count(),
        1,
        "replaced allocation is safely deferred"
    );
    let before = (
        EXECUTIONS.load(Ordering::SeqCst),
        CLASSIFICATIONS.load(Ordering::SeqCst),
    );
    let report = salsa::retire_owned_values(&mut outside, &mut db, &[root]);
    assert_eq!((report.released, report.deferred_released), (1, 1));
    assert_eq!((old.strong_count(), current.strong_count()), (0, 0));
    assert_eq!(
        (
            EXECUTIONS.load(Ordering::SeqCst),
            CLASSIFICATIONS.load(Ordering::SeqCst)
        ),
        before
    );
    assert_eq!(salsa::owner_index_stats(&mut outside, &mut db).capacity, 0);
}

#[test]
fn spill_fetch_and_restore_track_encoded_and_decoded_ram_without_reclassification() {
    const TEST: &str =
        "spill_fetch_and_restore_track_encoded_and_decoded_ram_without_reclassification";
    process::across_restart(
        TEST,
        || {
            let _fixture = FIXTURE.lock().unwrap();
            let _reset = Reset;
            let store = Arc::new(Store::default());
            common::set_spill_store(Some(store));
            let (mut db, root, _, key, mut outside) = fixture();
            let original = seen!(outside, &db, persisted, key).alive;
            let before = (
                EXECUTIONS.load(Ordering::SeqCst),
                CLASSIFICATIONS.load(Ordering::SeqCst),
                DECODES.load(Ordering::SeqCst),
            );
            let report = salsa::retire_owned_values(&mut outside, &mut db, &[root]);
            assert_eq!((report.released, report.spill.written), (1, 1));
            assert_eq!(original.strong_count(), 0);
            assert_eq!(
                salsa::owner_index_stats(&mut outside, &mut db).memberships,
                0
            );
            salsa::activate_owner_roots(&mut outside, &mut db, &[root]);
            assert_eq!(seen!(outside, &db, persisted, key).bytes, vec![7; 4096]);
            assert_eq!(
                salsa::owner_index_stats(&mut outside, &mut db).memberships,
                1
            );
            assert_eq!(
                (
                    EXECUTIONS.load(Ordering::SeqCst),
                    CLASSIFICATIONS.load(Ordering::SeqCst)
                ),
                (before.0, before.1)
            );
            assert_eq!(DECODES.load(Ordering::SeqCst), before.2 + 1);
            let encoded =
                rmp_serde::to_vec(&salsa::PersistenceExt::as_serialize(&mut db, &mut outside))
                    .unwrap();
            (root, key, encoded)
        },
        |(root, key, encoded)| {
            let _fixture = FIXTURE.lock().unwrap();
            let _reset = Reset;
            common::set_spill_store(Some(Arc::new(Store::default())));
            let (mut restored, mut outside) = Db::open();
            salsa::PersistenceExt::deserialize(
                &mut restored,
                &mut outside,
                &mut rmp_serde::Deserializer::new(encoded.as_slice()),
            )
            .unwrap();
            register(&mut outside, &mut restored);
            let before = (
                EXECUTIONS.load(Ordering::SeqCst),
                CLASSIFICATIONS.load(Ordering::SeqCst),
            );
            let before_decode = DECODES.load(Ordering::SeqCst);
            assert_eq!(
                salsa::owner_index_stats(&mut outside, &mut restored).memberships,
                1,
                "held bytes are indexed before decode"
            );
            assert_eq!(DECODES.load(Ordering::SeqCst), before_decode);
            let report = salsa::retire_owned_values(&mut outside, &mut restored, &[root]);
            assert_eq!((report.released, report.spill.written), (1, 1));
            assert_eq!(
                DECODES.load(Ordering::SeqCst),
                before_decode,
                "retirement never decodes"
            );
            assert_eq!(
                salsa::owner_index_stats(&mut outside, &mut restored).capacity,
                0
            );
            salsa::activate_owner_roots(&mut outside, &mut restored, &[root]);
            assert_eq!(
                seen!(outside, &restored, persisted, key).bytes,
                vec![7; 4096]
            );
            assert_eq!(
                salsa::owner_index_stats(&mut outside, &mut restored).memberships,
                1
            );
            assert_eq!(
                (
                    EXECUTIONS.load(Ordering::SeqCst),
                    CLASSIFICATIONS.load(Ordering::SeqCst)
                ),
                before
            );
        },
    );
}

#[test]
fn unavailable_failed_and_panicking_spills_preserve_payloads_and_retry_links() {
    let _fixture = FIXTURE.lock().unwrap();
    let _reset = Reset;
    common::set_spill_store(None);
    let (mut db, root, source, key, mut outside) = fixture();
    let alive = seen!(outside, &db, persisted, key).alive;
    assert_eq!(
        salsa::retire_owned_values(&mut outside, &mut db, &[root]).retained,
        1
    );
    assert_eq!(alive.strong_count(), 1);
    let store = Arc::new(Store::default());
    store.panic_put.store(true, Ordering::SeqCst);
    common::set_spill_store(Some(store.clone()));
    assert!(
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| salsa::retire_owned_values(
            &mut outside,
            &mut db,
            &[root]
        )))
        .is_err()
    );
    assert_eq!(
        alive.strong_count(),
        1,
        "store panic preserves the computed value"
    );
    assert_eq!(
        salsa::owner_index_stats(&mut outside, &mut db).memberships,
        1
    );
    store.panic_put.store(false, Ordering::SeqCst);
    assert_eq!(
        salsa::retire_owned_values(&mut outside, &mut db, &[root]).released,
        1
    );
    assert_eq!(alive.strong_count(), 0);
    salsa::activate_owner_roots(&mut outside, &mut db, &[root]);
    Source::set_value(&mut outside, source, &mut db)
        .unwrap()
        .to(255);
    let failed = seen!(outside, &db, persisted, key).alive;
    assert_eq!(
        salsa::retire_owned_values(&mut outside, &mut db, &[root]).retained,
        1
    );
    assert_eq!(failed.strong_count(), 1);
    assert_eq!(
        salsa::owner_index_stats(&mut outside, &mut db).memberships,
        1
    );
}

#[test]
fn non_recomputable_origins_remain_indexed_and_explicit_drop_detaches_eligible_memos() {
    let _fixture = FIXTURE.lock().unwrap();
    let (mut db, root, _, key, mut outside) = fixture();
    let protected = seen!(outside, &db, volatile, key).alive;
    seen!(outside, &db, transient, key);
    assert_eq!(
        salsa::owner_index_stats(&mut outside, &mut db).memberships,
        2
    );
    db.drop_regenerable_values(&mut outside);
    assert_eq!(
        salsa::owner_index_stats(&mut outside, &mut db).memberships,
        1
    );
    let report = salsa::retire_owned_values(&mut outside, &mut db, &[root]);
    assert_eq!(
        (report.selected, report.retained, report.released),
        (1, 1, 0)
    );
    assert_eq!(protected.strong_count(), 1);
}

#[salsa::tracked(returns(copy), cycle_initial = cycle_initial)]
fn cycle<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs, salsa::Anyone, salsa::Owns>,
    arguments: salsa::Branded<'db, 'b, Arguments<'db>>,
) -> Result<u8, salsa::Stopped> {
    Ok(
        cycle::in_query(query, arguments)?
            .max(Source::value_in(source_of(query, arguments), query)),
    )
}

fn cycle_initial(
    _query: &mut salsa::Query<'_, '_, '_, impl Needs, salsa::Anyone, salsa::Owns>,
    _id: Id,
    _last_provisional_value: Option<salsa::Provisional<'_, u8>>,
    _arguments: Arguments<'_>,
) -> u8 {
    0
}

#[salsa::tracked(returns(ref), lru = 1)]
fn limited<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    arguments: salsa::Branded<'db, 'b, Arguments<'db>>,
) -> Result<Payload, salsa::Stopped> {
    Ok(payload(query, arguments))
}

#[salsa::tracked(returns(ref))]
fn interruptible<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    arguments: salsa::Branded<'db, 'b, Arguments<'db>>,
) -> Result<Payload, salsa::Stopped> {
    Ok(match Source::value_in(source_of(query, arguments), query) {
        0 => panic!("fixture body panics"),
        1 => std::panic::resume_unwind(Box::new(salsa::Cancelled::Local)),
        _ => payload(query, arguments),
    })
}

#[test]
fn cycles_lru_panics_and_cancellation_leave_only_current_resident_links() {
    let _fixture = FIXTURE.lock().unwrap();
    let (mut db, root, source, key, mut outside) = fixture();
    salsa::register_query_ownership::<cycle, Db>(&mut outside, &mut db, owners).unwrap();
    salsa::register_query_ownership::<limited, Db>(&mut outside, &mut db, owners).unwrap();
    salsa::register_query_ownership::<interruptible, Db>(&mut outside, &mut db, owners).unwrap();
    assert_eq!(value!(outside, &db, cycle, key), 7);
    assert_eq!(
        salsa::owner_index_stats(&mut outside, &mut db).memberships,
        1
    );
    let report = salsa::retire_owned_values(&mut outside, &mut db, &[root]);
    assert_eq!(
        (report.selected, report.released, report.retained),
        (1, 1, 0)
    );
    salsa::activate_owner_roots(&mut outside, &mut db, &[root]);
    for value in [0, 1] {
        Source::set_value(&mut outside, source, &mut db)
            .unwrap()
            .to(value);
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            seen!(outside, &db, interruptible, key)
        }));
        assert!(result.is_err());
        assert_eq!(
            salsa::owner_index_stats(&mut outside, &mut db).memberships,
            0
        );
    }
    Source::set_value(&mut outside, source, &mut db)
        .unwrap()
        .to(7);
    seen!(outside, &db, interruptible, key);
    for offset in 0..10 {
        outside
            .session(&db, |session| {
                {
                    let arg = Arguments::new_in(session, source, offset).key();
                    limited::in_session(session, arg)
                }
                .unwrap();
            })
            .unwrap();
    }
    assert_eq!(
        salsa::owner_index_stats(&mut outside, &mut db).memberships,
        11
    );
    db.trigger_lru_eviction(&mut outside);
    let stats = salsa::owner_index_stats(&mut outside, &mut db);
    assert!(stats.memberships < 11, "LRU must detach evicted memos");
    assert_eq!(
        salsa::retire_owned_values(&mut outside, &mut db, &[root]).released,
        stats.memberships
    );
    assert_eq!(salsa::owner_index_stats(&mut outside, &mut db).capacity, 0);
}

#[test]
fn parallel_publication_has_one_link_per_exact_memo() {
    let _fixture = FIXTURE.lock().unwrap();
    let (mut db, root, source, _, mut outside) = fixture();
    let handles: Vec<_> = (0..4).map(|_| (db.clone(), outside.another())).collect();
    std::thread::scope(|scope| {
        for (handle, mut outside) in handles {
            scope.spawn(move || {
                for offset in 0..16 {
                    outside
                        .session(&handle, |session| {
                            {
                                let arg = Arguments::new_in(session, source, offset).key();
                                transient::in_session(session, arg)
                            }
                            .unwrap();
                        })
                        .unwrap();
                }
            });
        }
    });
    assert_eq!(
        salsa::owner_index_stats(&mut outside, &mut db).memberships,
        16
    );
    let report = salsa::retire_owned_values(&mut outside, &mut db, &[root]);
    assert_eq!(
        (report.visited, report.selected, report.released),
        (16, 16, 16)
    );
    assert_eq!(salsa::owner_index_stats(&mut outside, &mut db).capacity, 0);
}

#[test]
fn decoder_panic_does_not_attach_a_disk_only_memo() {
    let _fixture = FIXTURE.lock().unwrap();
    let _reset = Reset;
    let store = Arc::new(Store::default());
    common::set_spill_store(Some(store.clone()));
    let (mut db, root, _, key, mut outside) = fixture();
    seen!(outside, &db, persisted, key);
    assert_eq!(
        salsa::retire_owned_values(&mut outside, &mut db, &[root]).released,
        1
    );
    salsa::activate_owner_roots(&mut outside, &mut db, &[root]);
    let original = store.bytes.lock().unwrap().clone();
    for bytes in store.bytes.lock().unwrap().values_mut() {
        bytes.clear();
    }
    assert!(
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| seen!(
            outside, &db, persisted, key
        )))
        .is_err()
    );
    assert_eq!(
        salsa::owner_index_stats(&mut outside, &mut db).memberships,
        0
    );
    *store.bytes.lock().unwrap() = original;
    assert_eq!(seen!(outside, &db, persisted, key).bytes, vec![7; 4096]);
    assert_eq!(
        salsa::owner_index_stats(&mut outside, &mut db).memberships,
        1
    );
}

#[salsa::interned(revisions = 1)]
struct Reusable<'db> {
    source: salsa::Detached<Source, Db>,
    number: u32,
}

#[salsa::tracked(returns(ref))]
fn keys<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    source: salsa::Branded<'db, 'b, Source>,
) -> Result<Vec<salsa::Detached<Reusable<'static>, Db>>, salsa::Stopped> {
    let revision = u32::from(Source::value_in(query.slotted(source), query));
    let plain = query.detach(source);
    Ok((0..1024)
        .map(|number| {
            let made = Reusable::new_in(query, plain, revision * 1024 + number).key();
            query.detach(made)
        })
        .collect())
}

#[salsa::tracked(returns(ref))]
fn reused_payload<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    key: salsa::Branded<'db, 'b, Reusable<'db>>,
) -> Result<Payload, salsa::Stopped> {
    Ok(Payload {
        bytes: vec![*Reusable::number_in(query.slotted(key), query) as u8; 128],
        alive: Arc::new(()),
    })
}

fn reused_owners(session: &mut salsa::Session<'_, '_, '_, Db>, id: Id) -> QueryOwnership {
    let owners = {
        let key = session.slotted(session.adopt_id::<Reusable>(id).unwrap());
        let source = session
            .attach_slot(*Reusable::source_in(key, session))
            .unwrap();
        Source::owners_in(source, session).clone()
    };
    QueryOwnership::owned(owners)
}

#[test]
fn slot_reuse_detaches_old_generations_before_indexing_new_memos() {
    let _fixture = FIXTURE.lock().unwrap();
    let (mut db, root, source, _, mut outside) = fixture();
    salsa::register_query_ownership::<reused_payload, Db>(&mut outside, &mut db, reused_owners)
        .unwrap();
    let mut markers = Vec::new();
    let mut reused = false;
    for revision in 0..5 {
        Source::set_value(&mut outside, source, &mut db)
            .unwrap()
            .to(revision);
        // Inspecting idle memo keys must not keep their interned slots alive this revision.
        db.memo_keys(&mut outside, &["reused_payload"]);
        outside
            .session(&db, |session| {
                let source = session.attach(source).unwrap();
                for key in keys::in_session(session, source).unwrap() {
                    reused |= key.id().generation() > 0;
                    let key = session.attach::<Reusable<'static>>(*key).unwrap();
                    markers.push(Arc::downgrade(
                        &reused_payload::in_session(session, key).unwrap().alive,
                    ));
                }
            })
            .unwrap();
    }
    assert!(reused, "fixture must exercise real slot reclamation");
    let live = markers
        .iter()
        .filter(|marker| marker.strong_count() > 0)
        .count();
    assert!(live < markers.len());
    assert_eq!(
        salsa::owner_index_stats(&mut outside, &mut db).memberships,
        live
    );
    // A memo that was displaced when its slot was reused is dropped at the exclusive boundary, which drains it before it retires the
    // owners: the payload of it is alive until then, and the report says it was drained and not released.
    let report = salsa::retire_owned_values(&mut outside, &mut db, &[root]);
    assert!(
        report.released < live,
        "the displaced payloads are not counted as released"
    );
    assert!(
        report.deferred_released >= live - report.released,
        "every payload that was alive and is not released was drained at the boundary"
    );
    assert!(markers.iter().all(|marker| marker.strong_count() == 0));
    assert_eq!(salsa::owner_index_stats(&mut outside, &mut db).capacity, 0);
}

#[salsa::tracked]
struct Assigned<'db> {
    source: salsa::Detached<Source, Db>,
}

#[salsa::tracked(specify, returns(ref))]
fn assigned<'db, 'b>(
    _query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    _key: salsa::Branded<'db, 'b, Assigned<'db>>,
) -> Result<Payload, salsa::Stopped> {
    unreachable!("fixture always specifies its value")
}

#[salsa::tracked(returns(copy))]
fn assign<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    source: salsa::Branded<'db, 'b, Source>,
) -> Result<salsa::Detached<Assigned<'static>, Db>, salsa::Stopped> {
    let plain = query.detach(source);
    let key = Assigned::new_in(query, plain);
    let key = {
        let arg = Payload {
            bytes: vec![Source::value_in(query.slotted(source), query); 128],
            alive: Arc::new(()),
        };
        assigned::specify_in(query, key, arg)
    };
    Ok(query.detach(key.key()))
}

fn assigned_owners(session: &mut salsa::Session<'_, '_, '_, Db>, id: Id) -> QueryOwnership {
    let owners = {
        let key = session.slotted(session.adopt_id::<Assigned>(id).unwrap());
        let source = session
            .attach_slot(*Assigned::source_in(key, session))
            .unwrap();
        Source::owners_in(source, session).clone()
    };
    QueryOwnership::owned(owners)
}

#[test]
fn assigned_values_refuse_retirement_without_changing_revision() {
    let _fixture = FIXTURE.lock().unwrap();
    let (mut db, root, source, _, mut outside) = fixture();
    salsa::register_query_ownership::<assigned, Db>(&mut outside, &mut db, assigned_owners)
        .unwrap();
    let alive = outside
        .session(&db, |session| {
            let key = {
                let arg = session.attach(source).unwrap();
                assign::in_session(session, arg)
            }
            .unwrap();
            let key = session.attach::<Assigned<'static>>(key).unwrap();
            Arc::downgrade(&assigned::in_session(session, key).unwrap().alive)
        })
        .unwrap();
    let revision = db.zalsa().current_revision();
    let report = salsa::retire_owned_values(&mut outside, &mut db, &[root]);
    assert_eq!(
        (report.selected, report.retained, report.refused),
        (1, 1, 1)
    );
    assert_eq!(db.zalsa().current_revision(), revision);
    assert_eq!(alive.strong_count(), 1);
    assert_eq!(
        salsa::owner_index_stats(&mut outside, &mut db).memberships,
        1
    );
    salsa::activate_owner_roots(&mut outside, &mut db, &[root]);
    assert_eq!(db.zalsa().current_revision(), revision);
}

#[test]
fn incompatible_snapshot_versions_fail_before_loading_memos() {
    const TEST: &str = "incompatible_snapshot_versions_fail_before_loading_memos";
    // Versions 4 and 5 are the two ways of saving entries (see `blob`); any other is refused, as is 1, the format of
    // stamps as they were, which is no longer written or read.
    process::each(TEST, &["[0]", "[1]", "[6]", "{\"format\":6}"], |&encoded| {
        let _fixture = FIXTURE.lock().unwrap();
        let (mut db, mut outside) = Db::open();
        let error = salsa::PersistenceExt::deserialize(
            &mut db,
            &mut outside,
            &mut serde_json::Deserializer::from_str(encoded),
        )
        .unwrap_err();
        assert!(
            error.to_string().contains("ownership format") || error.to_string().contains("format"),
            "{error}"
        );
        assert_eq!(
            salsa::owner_index_stats(&mut outside, &mut db),
            Default::default()
        );
    });
}

static STARTED: Mutex<Option<std::sync::mpsc::SyncSender<()>>> = Mutex::new(None);

#[salsa::tracked(returns(ref))]
fn cancellable<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    arguments: salsa::Branded<'db, 'b, Arguments<'db>>,
) -> Result<Payload, salsa::Stopped> {
    let started = STARTED.lock().unwrap().take();
    if let Some(started) = started {
        started.send(()).unwrap();
        loop {
            query.check_cancelled()?;
            std::thread::yield_now();
        }
    }
    Ok(payload(query, arguments))
}

#[test]
fn retirement_cancels_an_inflight_query_before_mutating_storage() {
    let _fixture = FIXTURE.lock().unwrap();
    let (mut db, root, _, key, mut outside) = fixture();
    salsa::register_query_ownership::<cancellable, Db>(&mut outside, &mut db, owners).unwrap();
    let (started, wait) = std::sync::mpsc::sync_channel(1);
    *STARTED.lock().unwrap() = Some(started);
    let other = db.clone();
    let mut worker_outside = outside.another();
    let worker = std::thread::spawn(move || {
        worker_outside.session(&other, |session| {
            {
                let arg = session.adopt_id::<Arguments>(key).unwrap();
                cancellable::in_session(session, arg)
            }
            .map(|_| ())
        })
    });
    wait.recv_timeout(std::time::Duration::from_secs(10))
        .unwrap();
    let revision = db.zalsa().current_revision();
    let report = salsa::retire_owned_values(&mut outside, &mut db, &[root]);
    assert!(worker.join().unwrap().is_err());
    assert_eq!((report.selected, report.released), (0, 0));
    assert_eq!(
        salsa::owner_index_stats(&mut outside, &mut db).memberships,
        0
    );
    assert_eq!(db.zalsa().current_revision(), revision);
    salsa::activate_owner_roots(&mut outside, &mut db, &[root]);
    assert_eq!(seen!(outside, &db, cancellable, key).bytes, vec![7; 4096]);
    assert_eq!(
        salsa::owner_index_stats(&mut outside, &mut db).memberships,
        1
    );
    assert_eq!(
        salsa::retire_owned_values(&mut outside, &mut db, &[root]).released,
        1
    );
}

#[salsa::tracked(returns(copy), cycle_result = fallback)]
fn immediate_fallback<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs, salsa::Anyone, salsa::Owns>,
    arguments: salsa::Branded<'db, 'b, Arguments<'db>>,
) -> Result<u8, salsa::Stopped> {
    Ok(*immediate_fallback::in_query(query, arguments)? + 1)
}

fn fallback(
    _query: &mut salsa::Query<'_, '_, '_, impl Needs, salsa::Anyone, salsa::Owns>,
    _id: Id,
    _arguments: Arguments<'_>,
) -> u8 {
    0
}

#[test]
fn immediate_cycle_fallback_has_one_current_membership() {
    let _fixture = FIXTURE.lock().unwrap();
    let (mut db, root, _, key, mut outside) = fixture();
    salsa::register_query_ownership::<immediate_fallback, Db>(&mut outside, &mut db, owners)
        .unwrap();
    assert_eq!(value!(outside, &db, immediate_fallback, key), 0);
    assert_eq!(
        salsa::owner_index_stats(&mut outside, &mut db).memberships,
        1
    );
    assert_eq!(
        salsa::retire_owned_values(&mut outside, &mut db, &[root]).released,
        1
    );
    assert_eq!(salsa::owner_index_stats(&mut outside, &mut db).capacity, 0);
}

#[test]
fn restored_encoded_population_retires_by_owner_without_decoding_or_scanning_neighbors() {
    const TEST: &str =
        "restored_encoded_population_retires_by_owner_without_decoding_or_scanning_neighbors";
    let mut cases = Vec::new();
    for contexts in [1, 4, 16] {
        for shared_count in [1, 32] {
            cases.push((contexts, shared_count));
        }
    }
    // Each case saves in one process and restores in another.
    process::each(TEST, &cases, |&(contexts, shared_count)| {
        let _fixture = FIXTURE.lock().unwrap();
        let _reset = Reset;
        common::set_spill_store(Some(Arc::new(Store::default())));
        process::across_restart(
            TEST,
            || {
                let (mut db, mut outside) = Db::open();
                register(&mut outside, &mut db);
                let roots: Vec<_> = (0..contexts)
                    .map(|_| make!(outside, &db, Source, vec![], 0).id())
                    .collect();
                salsa::activate_owner_roots(&mut outside, &mut db, &roots);
                let local_keys: Vec<_> = roots
                    .iter()
                    .enumerate()
                    .map(|(index, &root)| {
                        let source = make!(outside, &db, Source, vec![root], index as u8);
                        persisted_id(&mut outside, &db, source, 0)
                    })
                    .collect();
                let source = make!(outside, &db, Source, vec![], 23);
                let shared_keys: Vec<_> = (0..shared_count)
                    .map(|offset| persisted_id(&mut outside, &db, source, offset as u8))
                    .collect();
                let saved =
                    rmp_serde::to_vec(&salsa::PersistenceExt::as_serialize(&mut db, &mut outside))
                        .unwrap();
                (saved, roots, local_keys, shared_keys)
            },
            |(saved, roots, local_keys, shared_keys): (Vec<u8>, Vec<Id>, Vec<Id>, Vec<Id>)| {
                let before = (
                    DECODES.load(Ordering::SeqCst),
                    EXECUTIONS.load(Ordering::SeqCst),
                    CLASSIFICATIONS.load(Ordering::SeqCst),
                );
                let (mut restored, mut outside) = Db::open();
                salsa::PersistenceExt::deserialize(
                    &mut restored,
                    &mut outside,
                    &mut rmp_serde::Deserializer::new(saved.as_slice()),
                )
                .unwrap();
                register(&mut outside, &mut restored);
                assert_eq!(
                    salsa::owner_index_stats(&mut outside, &mut restored).memberships,
                    contexts
                );
                for (index, &root) in roots.iter().enumerate() {
                    let report = salsa::retire_owned_values(&mut outside, &mut restored, &[root]);
                    assert_eq!(
                        (
                            report.visited,
                            report.selected,
                            report.released,
                            report.spill.written
                        ),
                        (1, 1, 1, 1)
                    );
                    let stats = salsa::owner_index_stats(&mut outside, &mut restored);
                    assert_eq!(
                        (stats.memberships, stats.shared),
                        (contexts - index - 1, shared_count as usize)
                    );
                }
                assert_eq!(
                    salsa::owner_index_stats(&mut outside, &mut restored).capacity,
                    0
                );
                assert_eq!(
                    (
                        DECODES.load(Ordering::SeqCst),
                        EXECUTIONS.load(Ordering::SeqCst),
                        CLASSIFICATIONS.load(Ordering::SeqCst)
                    ),
                    before
                );
                for (index, &key) in local_keys.iter().enumerate() {
                    salsa::activate_owner_roots(
                        &mut outside,
                        &mut restored,
                        &roots[index..index + 1],
                    );
                    assert_eq!(
                        seen!(outside, &restored, persisted, key).bytes,
                        vec![index as u8; 4096]
                    );
                }
                for (offset, &key) in shared_keys.iter().enumerate() {
                    assert_eq!(
                        seen!(outside, &restored, persisted, key).bytes,
                        vec![23 + offset as u8; 4096]
                    );
                }
                assert_eq!(
                    (
                        EXECUTIONS.load(Ordering::SeqCst),
                        CLASSIFICATIONS.load(Ordering::SeqCst)
                    ),
                    (before.1, before.2)
                );
            },
        );
    });
}
