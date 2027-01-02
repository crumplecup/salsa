#![cfg(feature = "persistence")]

//! Compare RA's tracked-struct map ownership with query-owned maps and independent projections.
//! Weak references check original payload ownership, not heap bytes or process RSS; the store
//! here keeps encoded test data. Direct-input selection does not imply complete context retirement.

mod common;
#[path = "common/process.rs"]
mod process;

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, Weak};

use salsa::{Database, Setter, SpillKey, SpillStore, Storage};

trait Needs:
    salsa::Database
    + salsa::Identity<Is = Db>
    + salsa::Has<Context>
    + salsa::Has<Pair<'static>>
    + salsa::Has<MapInputs>
    + salsa::Has<Module<'static>>
    + salsa::Has<ModuleContext>
    + salsa::Has<pair>
    + salsa::Has<direct>
    + salsa::Has<read_map>
    + salsa::Has<maps>
    + salsa::Has<external_map>
    + salsa::Has<local_map>
    + salsa::Has<external_consumer>
    + salsa::Has<local_consumer>
    + salsa::Has<remembered_module>
    + salsa::Has<module_payload>
    + salsa::Has<referenced_module>
    + salsa::Has<context_module>
    + salsa::Has<child_module>
    + salsa::Has<scratch_module_payload>
{
}

impl Needs for Db {}

// The spill store and query execution counters are process-global.
static FIXTURE: Mutex<()> = Mutex::new(());
static OWNERS: AtomicUsize = AtomicUsize::new(0);
static EXTERNAL_READS: AtomicUsize = AtomicUsize::new(0);
static LOCAL_READS: AtomicUsize = AtomicUsize::new(0);
static MODULE_PRODUCERS: AtomicUsize = AtomicUsize::new(0);

#[salsa::input(persist)]
struct Context {
    #[returns(copy)]
    value: usize,
}

#[salsa::db(jars(Context, Pair<'static>, MapInputs, Module<'static>, ModuleContext, pair, direct, read_map, maps, external_map, local_map, external_consumer, local_consumer, remembered_module, module_payload, referenced_module, context_module, child_module, scratch_module_payload), spill(common::GlobalSpill))]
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

/// The lifetime marker is deliberately absent from encoded data. A decoded payload has its
/// own marker, so a weak reference to the original checks whether that original was released.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
struct Payload {
    bytes: Vec<u8>,
    #[serde(skip)]
    alive: Arc<()>,
}

impl Payload {
    fn new(value: usize) -> Self {
        Self {
            bytes: vec![value as u8; 64 * 1024],
            alive: Arc::new(()),
        }
    }
}

/// RA's former `DefMapPair` shape: identity fields and a tracked semantic payload.
#[salsa::tracked(persist)]
struct Pair<'db> {
    name: usize,
    #[tracked]
    #[returns(ref)]
    map: Payload,
}

#[salsa::tracked(returns(ref), persist)]
fn pair<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    context: salsa::Branded<'db, 'b, Context>,
) -> Result<salsa::Detached<Pair<'static>, Db>, salsa::Stopped> {
    let value = Context::value_in(query.slotted(context), query);
    Ok({
        let made = Pair::new_in(query, value, Payload::new(value))
            .slotted()
            .key();
        query.detach(made)
    })
}

/// A direct memo payload serves as the control: spilling it does release the original.
#[salsa::tracked(returns(ref), persist)]
fn direct<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    context: salsa::Branded<'db, 'b, Context>,
) -> Result<Payload, salsa::Stopped> {
    Ok(Payload::new(Context::value_in(
        query.slotted(context),
        query,
    )))
}

#[salsa::tracked(returns(copy))]
fn read_map<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    context: salsa::Branded<'db, 'b, Context>,
) -> Result<usize, salsa::Stopped> {
    let detached = *pair::in_query(query, context)?;
    let pair = query.attach::<Pair<'static>>(detached).unwrap();
    Ok(Pair::map_in(query.slotted(pair), query).bytes.len())
}

#[derive(Default)]
struct EncodedStore(Mutex<HashMap<SpillKey, Vec<u8>>>);

impl SpillStore for EncodedStore {
    fn put(&self, key: SpillKey, bytes: &[u8]) {
        self.0.lock().unwrap().insert(key, bytes.to_vec());
    }

    fn get(&self, key: SpillKey) -> Option<Vec<u8>> {
        self.0.lock().unwrap().get(&key).cloned()
    }
}

struct ResetSpillStore;

impl Drop for ResetSpillStore {
    fn drop(&mut self) {
        common::set_spill_store(None);
    }
}

fn live(markers: &[Weak<()>]) -> usize {
    markers
        .iter()
        .filter(|marker| marker.strong_count() > 0)
        .count()
}

/// Even the global query eviction/spill leaves every tracked-struct payload resident.
/// A future context-retirement implementation must release these while preserving re-entry.
#[test]
fn query_eviction_and_spilling_leave_tracked_context_payloads_owned_by_the_database() {
    const TEST: &str =
        "query_eviction_and_spilling_leave_tracked_context_payloads_owned_by_the_database";
    let _fixture = FIXTURE.lock().unwrap();
    let _reset = ResetSpillStore;
    process::each(TEST, &[1, 4, 16], |&contexts| {
        common::set_spill_store(Some(Arc::new(EncodedStore::default())));
        let (mut db, mut outside) = Db::open();
        let mut maps = Vec::new();
        let mut memos = Vec::new();
        for value in 0..contexts {
            let context = new_context(&mut outside, &db, value);
            maps.push(pair_marker(&mut outside, &db, context));
            memos.push(direct_marker(&mut outside, &db, context));
            assert_eq!(read_map_of(&mut outside, &db, context), 64 * 1024);

            assert!(db.drop_regenerable_values(&mut outside) > 0);
            let report = db.spill_persisted(&mut outside);
            assert!(report.written > 0);
            assert_eq!(live(&memos), 0, "direct memo payloads were released");
            assert_eq!(live(&maps), value + 1, "tracked maps accumulate");
        }
        drop(db);
        assert_eq!(live(&maps), 0, "the database owned the remaining maps");
    });
}

#[salsa::input(persist)]
struct MapInputs {
    #[returns(copy)]
    name: usize,
    #[returns(copy)]
    external: usize,
    #[returns(copy)]
    local: usize,
}

/// Small tracked identity remains independent of the large query-owned payloads.
#[salsa::tracked(debug, persist)]
struct Module<'db> {
    name: usize,
}

#[derive(Debug, PartialEq, Eq, salsa::Persist)]
struct Maps {
    #[persist(serde)]
    external: Arc<Payload>,
    #[persist(serde)]
    local: Arc<Payload>,
    module: salsa::Detached<Module<'static>, Db>,
}

#[salsa::tracked(returns(ref), persist)]
fn maps<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    inputs: salsa::Branded<'db, 'b, MapInputs>,
) -> Result<Maps, salsa::Stopped> {
    OWNERS.fetch_add(1, Ordering::SeqCst);
    let slotted = query.slotted(inputs);
    Ok(Maps {
        external: Arc::new(Payload::new(MapInputs::external_in(slotted, query))),
        local: Arc::new(Payload::new(MapInputs::local_in(slotted, query))),
        module: {
            let made = {
                let arg = MapInputs::name_in(slotted, query);
                Module::new_in(query, arg)
            }
            .slotted()
            .key();
            query.detach(made)
        },
    })
}

/// Separate query boundaries let each projection backdate independently of the other.
#[salsa::tracked(returns(ref))]
fn external_map<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    inputs: salsa::Branded<'db, 'b, MapInputs>,
) -> Result<Arc<Payload>, salsa::Stopped> {
    Ok(Arc::clone(&maps::in_query(query, inputs)?.external))
}

#[salsa::tracked(returns(ref))]
fn local_map<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    inputs: salsa::Branded<'db, 'b, MapInputs>,
) -> Result<Arc<Payload>, salsa::Stopped> {
    Ok(Arc::clone(&maps::in_query(query, inputs)?.local))
}

#[salsa::tracked(returns(copy))]
fn external_consumer<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    inputs: salsa::Branded<'db, 'b, MapInputs>,
) -> Result<u8, salsa::Stopped> {
    EXTERNAL_READS.fetch_add(1, Ordering::SeqCst);
    Ok(external_map::in_query(query, inputs)?.bytes[0])
}

#[salsa::tracked(returns(copy))]
fn local_consumer<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    inputs: salsa::Branded<'db, 'b, MapInputs>,
) -> Result<u8, salsa::Stopped> {
    LOCAL_READS.fetch_add(1, Ordering::SeqCst);
    Ok(local_map::in_query(query, inputs)?.bytes[0])
}

/// Another persisted result can retain module identity without retaining a map.
#[salsa::tracked(returns(copy), persist)]
fn remembered_module<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    inputs: salsa::Branded<'db, 'b, MapInputs>,
) -> Result<salsa::Detached<Module<'static>, Db>, salsa::Stopped> {
    Ok(maps::in_query(query, inputs)?.module)
}

/// Like RA's module identity fields, `name` is immutable and reading it records no input edge.
/// The result still occupies a separate memo for every module identity used as a key.
#[salsa::tracked(returns(ref), persist)]
fn module_payload<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    module: salsa::Branded<'db, 'b, Module<'db>>,
) -> Result<Payload, salsa::Stopped> {
    Ok(Payload::new(*Module::name_in(query.slotted(module), query)))
}

#[salsa::input(persist)]
struct ModuleContext {
    #[returns(copy)]
    name: usize,
    #[returns(copy)]
    dependency: salsa::Detached<MapInputs, Db>,
}

/// Returning another query's identity does not make it an output of this query.
#[salsa::tracked(returns(copy), persist)]
fn referenced_module<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    context: salsa::Branded<'db, 'b, ModuleContext>,
) -> Result<salsa::Detached<Module<'static>, Db>, salsa::Stopped> {
    let dependency = ModuleContext::dependency_in(query.slotted(context), query);
    Ok({
        let arg = query.attach(dependency).unwrap();
        maps::in_query(query, arg)
    }?
    .module)
}

#[salsa::tracked(returns(copy), persist)]
fn context_module<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    context: salsa::Branded<'db, 'b, ModuleContext>,
) -> Result<salsa::Detached<Module<'static>, Db>, salsa::Stopped> {
    MODULE_PRODUCERS.fetch_add(1, Ordering::SeqCst);
    let shared = *referenced_module::in_query(query, context)?;
    let shared = query.attach::<Module<'static>>(shared).unwrap();
    module_payload::in_query(query, shared)?;
    let name = ModuleContext::name_in(query.slotted(context), query);
    Ok({
        let made = Module::new_in(query, name).slotted().key();
        query.detach(made)
    })
}

#[salsa::tracked(returns(copy), persist)]
fn child_module<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    module: salsa::Branded<'db, 'b, Module<'db>>,
) -> Result<salsa::Detached<Module<'static>, Db>, salsa::Stopped> {
    MODULE_PRODUCERS.fetch_add(1, Ordering::SeqCst);
    let name = *Module::name_in(query.slotted(module), query) + 1;
    Ok({
        let made = Module::new_in(query, name).slotted().key();
        query.detach(made)
    })
}

#[salsa::tracked(returns(ref))]
fn scratch_module_payload<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    module: salsa::Branded<'db, 'b, Module<'db>>,
) -> Result<Payload, salsa::Stopped> {
    Ok(Payload::new(*Module::name_in(query.slotted(module), query)))
}

// What the tests ask of the database: each runs its query in a session of its own, with the plain
// handles the test keeps admitted by it, and gives back what outlives the session.

fn run<'s, R>(
    outside: &'s mut salsa::Outside<Db>,
    db: &'s Db,
    job: impl for<'b> FnOnce(&mut salsa::Session<'s, 'b, '_, Db, salsa::Outer>) -> R,
) -> R {
    outside.session(db, job).unwrap()
}

fn new_context(
    outside: &mut salsa::Outside<Db>,
    db: &Db,
    value: usize,
) -> salsa::Detached<Context, Db> {
    run(outside, db, |session| {
        let made = Context::new_in(session, value).key();
        session.detach(made)
    })
}

fn new_inputs(
    outside: &mut salsa::Outside<Db>,
    db: &Db,
    name: usize,
    external: usize,
    local: usize,
) -> salsa::Detached<MapInputs, Db> {
    run(outside, db, |session| {
        let made = MapInputs::new_in(session, name, external, local).key();
        session.detach(made)
    })
}

fn new_module_context(
    outside: &mut salsa::Outside<Db>,
    db: &Db,
    name: usize,
    dependency: salsa::Detached<MapInputs, Db>,
) -> salsa::Detached<ModuleContext, Db> {
    run(outside, db, |session| {
        let made = ModuleContext::new_in(session, name, dependency).key();
        session.detach(made)
    })
}

fn external_of(
    outside: &mut salsa::Outside<Db>,
    db: &Db,
    inputs: salsa::Detached<MapInputs, Db>,
) -> usize {
    run(outside, db, |session| {
        MapInputs::external_in(session.attach_slot(inputs).unwrap(), session)
    })
}

fn pair_marker(
    outside: &mut salsa::Outside<Db>,
    db: &Db,
    context: salsa::Detached<Context, Db>,
) -> Weak<()> {
    run(outside, db, |session| {
        let pair = *{
            let arg = session.attach(context).unwrap();
            pair::in_session(session, arg)
        }
        .unwrap();
        let pair = session.attach::<Pair<'static>>(pair).unwrap();
        Arc::downgrade(&Pair::map_in(session.slotted(pair), session).alive)
    })
}

fn direct_marker(
    outside: &mut salsa::Outside<Db>,
    db: &Db,
    context: salsa::Detached<Context, Db>,
) -> Weak<()> {
    run(outside, db, |session| {
        Arc::downgrade(
            &{
                let arg = session.attach(context).unwrap();
                direct::in_session(session, arg)
            }
            .unwrap()
            .alive,
        )
    })
}

fn read_map_of(
    outside: &mut salsa::Outside<Db>,
    db: &Db,
    context: salsa::Detached<Context, Db>,
) -> usize {
    run(outside, db, |session| {
        {
            let arg = session.attach(context).unwrap();
            read_map::in_session(session, arg)
        }
        .unwrap()
    })
}

fn maps_module(
    outside: &mut salsa::Outside<Db>,
    db: &Db,
    inputs: salsa::Detached<MapInputs, Db>,
) -> salsa::Detached<Module<'static>, Db> {
    run(outside, db, |session| {
        {
            let arg = session.attach(inputs).unwrap();
            maps::in_session(session, arg)
        }
        .unwrap()
        .module
    })
}

fn maps_external_byte(
    outside: &mut salsa::Outside<Db>,
    db: &Db,
    inputs: salsa::Detached<MapInputs, Db>,
) -> u8 {
    run(outside, db, |session| {
        {
            let arg = session.attach(inputs).unwrap();
            maps::in_session(session, arg)
        }
        .unwrap()
        .external
        .bytes[0]
    })
}

fn external_byte(
    outside: &mut salsa::Outside<Db>,
    db: &Db,
    inputs: salsa::Detached<MapInputs, Db>,
) -> u8 {
    run(outside, db, |session| {
        {
            let arg = session.attach(inputs).unwrap();
            external_map::in_session(session, arg)
        }
        .unwrap()
        .bytes[0]
    })
}

fn local_byte(
    outside: &mut salsa::Outside<Db>,
    db: &Db,
    inputs: salsa::Detached<MapInputs, Db>,
) -> u8 {
    run(outside, db, |session| {
        {
            let arg = session.attach(inputs).unwrap();
            local_map::in_session(session, arg)
        }
        .unwrap()
        .bytes[0]
    })
}

fn external_consumer_of(
    outside: &mut salsa::Outside<Db>,
    db: &Db,
    inputs: salsa::Detached<MapInputs, Db>,
) -> u8 {
    run(outside, db, |session| {
        {
            let arg = session.attach(inputs).unwrap();
            external_consumer::in_session(session, arg)
        }
        .unwrap()
    })
}

fn local_consumer_of(
    outside: &mut salsa::Outside<Db>,
    db: &Db,
    inputs: salsa::Detached<MapInputs, Db>,
) -> u8 {
    run(outside, db, |session| {
        {
            let arg = session.attach(inputs).unwrap();
            local_consumer::in_session(session, arg)
        }
        .unwrap()
    })
}

fn remembered_module_of(
    outside: &mut salsa::Outside<Db>,
    db: &Db,
    inputs: salsa::Detached<MapInputs, Db>,
) -> salsa::Detached<Module<'static>, Db> {
    run(outside, db, |session| {
        {
            let arg = session.attach(inputs).unwrap();
            remembered_module::in_session(session, arg)
        }
        .unwrap()
    })
}

fn context_module_of(
    outside: &mut salsa::Outside<Db>,
    db: &Db,
    context: salsa::Detached<ModuleContext, Db>,
) -> salsa::Detached<Module<'static>, Db> {
    run(outside, db, |session| {
        {
            let arg = session.attach(context).unwrap();
            context_module::in_session(session, arg)
        }
        .unwrap()
    })
}

fn child_module_of(
    outside: &mut salsa::Outside<Db>,
    db: &Db,
    module: salsa::Detached<Module<'static>, Db>,
) -> salsa::Detached<Module<'static>, Db> {
    run(outside, db, |session| {
        {
            let arg = session.attach::<Module<'static>>(module).unwrap();
            child_module::in_session(session, arg)
        }
        .unwrap()
    })
}

fn module_payload_byte(
    outside: &mut salsa::Outside<Db>,
    db: &Db,
    module: salsa::Detached<Module<'static>, Db>,
) -> u8 {
    run(outside, db, |session| {
        let module = session.attach::<Module<'static>>(module).unwrap();
        module_payload::in_session(session, module).unwrap().bytes[0]
    })
}

fn module_payload_marker(
    outside: &mut salsa::Outside<Db>,
    db: &Db,
    module: salsa::Detached<Module<'static>, Db>,
) -> Weak<()> {
    run(outside, db, |session| {
        let module = session.attach::<Module<'static>>(module).unwrap();
        Arc::downgrade(&module_payload::in_session(session, module).unwrap().alive)
    })
}

fn module_markers(
    outside: &mut salsa::Outside<Db>,
    db: &Db,
    modules: &[salsa::Detached<Module<'static>, Db>],
) -> Vec<Weak<()>> {
    modules
        .iter()
        .flat_map(|&module| {
            let scratch = run(outside, db, |session| {
                let module = session.attach::<Module<'static>>(module).unwrap();
                Arc::downgrade(
                    &scratch_module_payload::in_session(session, module)
                        .unwrap()
                        .alive,
                )
            });
            [module_payload_marker(outside, db, module), scratch]
        })
        .collect()
}

/// Producer records select keys even when their payloads have no input dependencies, without
/// following reads into shared work or treating a returned shared identity as newly created.
#[test]
fn tracked_outputs_release_nested_module_payloads_and_preserve_shared_work() {
    const TEST: &str = "tracked_outputs_release_nested_module_payloads_and_preserve_shared_work";
    let _fixture = FIXTURE.lock().unwrap();
    let _reset = ResetSpillStore;
    /// What is carried to the process that restores: the saved state, and the numbers of what is looked for in it.
    #[derive(serde::Serialize, serde::Deserialize)]
    struct Carry {
        saved: String,
        ordinary: u64,
        dependency: u64,
        expected: Vec<(u64, [u64; 3])>,
    }
    process::each(TEST, &[1, 4, 16], |&contexts| {
        common::set_spill_store(Some(Arc::new(EncodedStore::default())));
        process::across_restarts::<Carry>(TEST, 2, |_, carried| {
            let (mut db, mut outside, ordinary, dependency, expected) = match carried {
                None => {
                    let (mut db, mut outside) = Db::open();
                    assert!(db.tracked_output_keys(&mut outside, &[]).is_empty());
                    let ordinary = new_inputs(&mut outside, &db, 100, 101, 102);
                    let ordinary_module = maps_module(&mut outside, &db, ordinary);
                    let ordinary_markers = module_markers(&mut outside, &db, &[ordinary_module]);
                    let dependency = new_inputs(&mut outside, &db, 200, 201, 202);
                    let mut expected = Vec::new();
                    let mut originals = Vec::new();
                    for _ in 0..contexts {
                        // Identical names still have context-specific producing keys.
                        let context = new_module_context(&mut outside, &db, 7, dependency);
                        let root = context_module_of(&mut outside, &db, context);
                        let child = child_module_of(&mut outside, &db, root);
                        let grandchild = child_module_of(&mut outside, &db, child);
                        let modules = [root, child, grandchild];
                        let owned = module_markers(&mut outside, &db, &modules);
                        originals.extend(owned);
                        let identities = modules.map(|module| module.id());
                        let mut wanted: Vec<_> =
                            std::iter::once(context.id()).chain(identities).collect();
                        wanted.sort();
                        let mut selected =
                            db.tracked_output_keys(&mut outside, &[context.id(), context.id()]);
                        selected.sort();
                        assert_eq!(selected, wanted);
                        let shared = {
                            let __hoisted = &[maps_module(&mut outside, &db, dependency)];
                            module_markers(&mut outside, &db, __hoisted)
                        };
                        let producers = MODULE_PRODUCERS.load(Ordering::SeqCst);
                        retire_inputs(&mut outside, &mut db, &selected);
                        assert_eq!(
                            live(&originals),
                            0,
                            "completed module allocations are released"
                        );
                        assert_eq!(live(&ordinary_markers), 2);
                        assert_eq!(live(&shared), 2);
                        assert_eq!(MODULE_PRODUCERS.load(Ordering::SeqCst), producers);
                        assert_eq!(
                            db.tracked_output_keys(&mut outside, &[context.id()]).len(),
                            4
                        );
                        assert_eq!(
                            held_for(&mut outside, &mut db, &selected, "module_payload"),
                            0
                        );
                        expected.push((bits_of(&context), identities.map(|id| id.as_bits())));
                    }
                    (
                        db,
                        outside,
                        bits_of(&ordinary),
                        bits_of(&dependency),
                        expected,
                    )
                }
                Some(carry) => {
                    let (db, outside) = restore(&carry.saved);
                    (
                        db,
                        outside,
                        carry.ordinary,
                        carry.dependency,
                        carry.expected,
                    )
                }
            };
            let ordinary_inputs = inputs_in(&mut outside, &db, ordinary);
            let dependency_inputs = inputs_in(&mut outside, &db, dependency);
            let producers = MODULE_PRODUCERS.load(Ordering::SeqCst);
            let owners = OWNERS.load(Ordering::SeqCst);
            for (context, identities) in &expected {
                let context = module_context_in(&mut outside, &db, *context);
                let identities = identities.map(|bits| {
                    run(&mut outside, &db, |session| {
                        session
                            .detach(
                                session
                                    .adopt_id::<Module<'static>>(salsa::Id::from_bits(bits))
                                    .unwrap(),
                            )
                            .id()
                    })
                });
                // Inspect and retire before re-entry, including after restoring spilled memos.
                let selected = db.tracked_output_keys(&mut outside, &[context.id()]);
                assert_eq!(selected.len(), 4);
                for id in &identities {
                    assert!(selected.contains(id));
                }
                assert_eq!(
                    held_for(&mut outside, &mut db, &selected, "module_payload"),
                    0
                );
                retire_inputs(&mut outside, &mut db, &selected);
                let root = context_module_of(&mut outside, &db, context);
                let child = child_module_of(&mut outside, &db, root);
                let grandchild = child_module_of(&mut outside, &db, child);
                let modules = [root, child, grandchild];
                assert_eq!(modules.map(|module| module.id()), identities);
                let decoded = module_markers(&mut outside, &db, &modules);
                for (module, value) in modules.into_iter().zip([7, 8, 9]) {
                    assert_eq!(module_payload_byte(&mut outside, &db, module), value);
                }
                retire_inputs(&mut outside, &mut db, &selected);
                assert_eq!(live(&decoded), 0);
                assert_eq!(
                    {
                        let __hoisted = maps_module(&mut outside, &db, ordinary_inputs);
                        module_payload_byte(&mut outside, &db, __hoisted)
                    },
                    100
                );
                assert_eq!(
                    {
                        let __hoisted = maps_module(&mut outside, &db, dependency_inputs);
                        module_payload_byte(&mut outside, &db, __hoisted)
                    },
                    200
                );
            }
            assert_eq!(MODULE_PRODUCERS.load(Ordering::SeqCst), producers);
            assert_eq!(OWNERS.load(Ordering::SeqCst), owners);
            Carry {
                saved: save(&mut outside, &mut db),
                ordinary,
                dependency,
                expected,
            }
        });
    });
}

#[test]
fn tracked_output_selection_uses_the_current_producers_after_an_edit() {
    let _fixture = FIXTURE.lock().unwrap();
    let (mut db, mut outside) = Db::open();
    let dependency = new_inputs(&mut outside, &db, 100, 101, 102);
    let context = new_module_context(&mut outside, &db, 7, dependency);
    let original = context_module_of(&mut outside, &db, context);
    let original_child = child_module_of(&mut outside, &db, original);
    let previous = [original.id(), original_child.id()];
    assert_eq!(
        db.tracked_output_keys(&mut outside, &[context.id()]).len(),
        3
    );

    ModuleContext::set_name(&mut outside, context, &mut db)
        .unwrap()
        .to(8);
    let changed = context_module_of(&mut outside, &db, context);
    let changed_child = child_module_of(&mut outside, &db, changed);
    assert_eq!(module_payload_byte(&mut outside, &db, changed_child), 9);
    let current = [changed.id(), changed_child.id()];
    let selected = db.tracked_output_keys(&mut outside, &[context.id()]);
    assert_eq!(selected.len(), 3);
    assert!(current.iter().all(|id| selected.contains(id)));
    assert!(previous.iter().all(|id| !selected.contains(id)));
    assert_eq!(maps_external_byte(&mut outside, &db, dependency), 101);
}

/// Inspect only the existing saved dependency representation; this does not classify ownership.
fn saved_query(outside: &mut salsa::Outside<Db>, db: &mut Db, query: &str) -> serde_json::Value {
    let saved: serde_json::Value = serde_json::from_str(&save(outside, db)).unwrap();
    saved["ingredients"]
        .as_object()
        .unwrap()
        .iter()
        .find_map(|(index, value)| {
            let index = serde_json::from_str::<salsa::IngredientIndex>(index).unwrap();
            (db.ingredient_debug_name(index) == query).then(|| value.clone())
        })
        .unwrap_or_else(|| panic!("missing saved query {query}"))
}

/// Input dependency reachability alone cannot identify all context-keyed working values.
/// Immutable tracked identity fields do not record the query that created the identity.
#[test]
fn context_keyed_payloads_can_have_no_input_dependencies() {
    const TEST: &str = "context_keyed_payloads_can_have_no_input_dependencies";
    let _fixture = FIXTURE.lock().unwrap();
    process::each(TEST, &[1, 4, 16], |&contexts| {
        // The first process saves; the second restores that, and finds the same payloads and the same saved query.
        process::across_restart(
            TEST,
            || {
                let (mut db, mut outside) = Db::open();
                let ordinary = new_inputs(&mut outside, &db, 7, 2, 3);
                let ordinary_marker = {
                    let __hoisted = maps_module(&mut outside, &db, ordinary);
                    module_payload_marker(&mut outside, &db, __hoisted)
                };
                let mut originals = Vec::new();
                let mut identities = Vec::new();
                let mut inputs = Vec::new();
                for value in 0..contexts {
                    // Equal names still have distinct identities because their producing query keys differ.
                    let context = new_inputs(&mut outside, &db, 7, value, value + 1);
                    let module = maps_module(&mut outside, &db, context);
                    assert!(!identities.contains(&module.id().as_bits()));
                    identities.push(module.id().as_bits());
                    originals.push(module_payload_marker(&mut outside, &db, module));
                    inputs.push(bits_of(&context));
                }
                assert_eq!(live(&originals), contexts);
                assert_eq!(ordinary_marker.strong_count(), 1);

                let query = saved_query(&mut outside, &mut db, "module_payload");
                assert_eq!(query["universe"], serde_json::json!([]));
                assert_eq!(query["sets"], serde_json::json!([]));
                let memos: Vec<_> = query
                    .as_object()
                    .unwrap()
                    .iter()
                    .filter(|(key, _)| key.contains(':'))
                    .collect();
                assert_eq!(memos.len(), contexts + 1);
                for (_, memo) in memos {
                    assert_eq!(
                        memo["revisions"]["origin"],
                        serde_json::json!({ "SharedDerived": [[], []] })
                    );
                }

                (save(&mut outside, &mut db), identities, inputs, query)
            },
            |(saved, identities, inputs, query): (
                String,
                Vec<u64>,
                Vec<u64>,
                serde_json::Value,
            )| {
                let (mut restored, mut outside) = restore(&saved);
                for context in inputs {
                    let context = inputs_in(&mut outside, &restored, context);
                    let module = maps_module(&mut outside, &restored, context);
                    assert!(identities.contains(&module.id().as_bits()));
                    assert_eq!(module_payload_byte(&mut outside, &restored, module), 7);
                }
                assert_eq!(
                    saved_query(&mut outside, &mut restored, "module_payload"),
                    query
                );
            },
        );
    });
}

fn markers(
    outside: &mut salsa::Outside<Db>,
    db: &Db,
    inputs: salsa::Detached<MapInputs, Db>,
) -> [Weak<()>; 2] {
    run(outside, db, |session| {
        let inputs = session.attach(inputs).unwrap();
        let owner = maps::in_session(session, inputs).unwrap();
        assert!(Arc::ptr_eq(
            &owner.external,
            external_map::in_session(session, inputs).unwrap()
        ));
        assert!(Arc::ptr_eq(
            &owner.local,
            local_map::in_session(session, inputs).unwrap()
        ));
        [
            Arc::downgrade(&owner.external.alive),
            Arc::downgrade(&owner.local.alive),
        ]
    })
}

fn retire(outside: &mut salsa::Outside<Db>, db: &mut Db) {
    db.drop_regenerable_values(outside);
    let report = db.spill_persisted(outside);
    assert!(report.written + report.dropped_again > 0);
}

fn retire_inputs(
    outside: &mut salsa::Outside<Db>,
    db: &mut Db,
    inputs: &[salsa::Id],
) -> salsa::SpillReport {
    db.values_in_memory_for_inputs(outside, inputs, true, false, &[], &mut |_, _| {});
    db.spill_persisted_for_inputs(outside, inputs)
}

fn held_for(
    outside: &mut salsa::Outside<Db>,
    db: &mut Db,
    inputs: &[salsa::Id],
    query: &str,
) -> u64 {
    let mut held = 0;
    db.values_in_memory_for_inputs(outside, inputs, false, true, &[query], &mut |_, count| {
        held += count
    });
    held
}

/// Selecting exact copied input keys releases map owners/projections and preserves shared work,
/// including a dependency first used while processing the first context.
#[test]
fn direct_input_retirement_releases_maps_and_preserves_shared_work() {
    const TEST: &str = "direct_input_retirement_releases_maps_and_preserves_shared_work";
    let _fixture = FIXTURE.lock().unwrap();
    let _reset = ResetSpillStore;
    process::each(TEST, &[1, 4, 16], |&contexts| {
        common::set_spill_store(Some(Arc::new(EncodedStore::default())));
        // The live database is checked in the first process, and saved; the restored one is checked in the second. What is carried is
        // the saved state, and the numbers of the inputs and modules that are looked for in it.
        process::across_restarts::<(String, Vec<(u64, u64)>)>(TEST, 2, |_, carried| {
            let (mut db, mut outside, expected) = match carried {
                None => {
                    let (mut db, mut outside) = Db::open();
                    let ordinary = new_inputs(&mut outside, &db, 100, 101, 102);
                    let dependency = new_inputs(&mut outside, &db, 103, 104, 105);
                    let mut shared = markers(&mut outside, &db, ordinary).to_vec();
                    assert_eq!(external_consumer_of(&mut outside, &db, ordinary), 101);
                    let mut originals = Vec::new();
                    let mut expected = Vec::new();
                    for value in 0..contexts {
                        let context = new_inputs(&mut outside, &db, value, value + 1, value + 2);
                        originals.extend(markers(&mut outside, &db, context));
                        let module = remembered_module_of(&mut outside, &db, context)
                            .id()
                            .as_bits();
                        expected.push((bits_of(&context), module));
                        if value == 0 {
                            shared.extend(markers(&mut outside, &db, dependency));
                            assert_eq!(external_consumer_of(&mut outside, &db, dependency), 104);
                        }
                        let selected = [context.id(), context.id()];
                        assert_eq!(held_for(&mut outside, &mut db, &selected, "maps"), 1);
                        let report = retire_inputs(&mut outside, &mut db, &selected);
                        assert_eq!(
                            report
                                .by_query
                                .iter()
                                .find(|row| row.query == "maps")
                                .unwrap()
                                .values,
                            1
                        );
                        assert_eq!(held_for(&mut outside, &mut db, &selected, "maps"), 0);
                        assert_eq!(
                            held_for(&mut outside, &mut db, &selected, "external_map"),
                            0
                        );
                        assert_eq!(held_for(&mut outside, &mut db, &selected, "local_map"), 0);
                        assert_eq!(live(&originals), 0);
                        assert_eq!(live(&shared), 4);
                        let before = (
                            OWNERS.load(Ordering::SeqCst),
                            EXTERNAL_READS.load(Ordering::SeqCst),
                        );
                        assert_eq!(external_consumer_of(&mut outside, &db, ordinary), 101);
                        assert_eq!(external_consumer_of(&mut outside, &db, dependency), 104);
                        assert_eq!(
                            (
                                OWNERS.load(Ordering::SeqCst),
                                EXTERNAL_READS.load(Ordering::SeqCst)
                            ),
                            before
                        );
                    }
                    (db, outside, expected)
                }
                Some((saved, expected)) => {
                    let (db, outside) = restore(&saved);
                    (db, outside, expected)
                }
            };
            let owners = OWNERS.load(Ordering::SeqCst);
            for &(context, module) in &expected {
                let context = inputs_in(&mut outside, &db, context);
                let decoded = markers(&mut outside, &db, context);
                assert_eq!(
                    maps_module(&mut outside, &db, context).id().as_bits(),
                    module
                );
                assert_eq!(
                    external_byte(&mut outside, &db, context),
                    external_of(&mut outside, &db, context) as u8
                );
                let report = retire_inputs(&mut outside, &mut db, &[context.id()]);
                assert!(report.written + report.dropped_again > 0);
                assert_eq!(live(&decoded), 0);
            }
            assert_eq!(
                OWNERS.load(Ordering::SeqCst),
                owners,
                "owners decoded without recomputation"
            );
            (save(&mut outside, &mut db), expected)
        });
    });
}

#[test]
fn empty_selection_drops_nothing_and_without_a_store_persisted_owners_remain() {
    const TEST: &str = "empty_selection_drops_nothing_and_without_a_store_persisted_owners_remain";
    let _fixture = FIXTURE.lock().unwrap();
    let _reset = ResetSpillStore;
    process::across_restart(
        TEST,
        || {
            common::set_spill_store(Some(Arc::new(EncodedStore::default())));
            let (mut db, mut outside) = Db::open();
            let inputs = new_inputs(&mut outside, &db, 1, 2, 3);
            let original = markers(&mut outside, &db, inputs);
            assert_eq!(
                retire_inputs(&mut outside, &mut db, &[]),
                salsa::SpillReport::default()
            );
            assert_eq!(live(&original), 2);
            assert_eq!(
                held_for(&mut outside, &mut db, &[inputs.id()], "external_map"),
                1
            );
            assert_eq!(
                held_for(&mut outside, &mut db, &[inputs.id()], "local_map"),
                1
            );

            common::set_spill_store(None);
            assert_eq!(
                retire_inputs(&mut outside, &mut db, &[inputs.id()]),
                salsa::SpillReport::default()
            );
            assert_eq!(live(&original), 2, "the persisted owner was preserved");
            assert_eq!(held_for(&mut outside, &mut db, &[inputs.id()], "maps"), 1);
            assert_eq!(
                held_for(&mut outside, &mut db, &[inputs.id()], "external_map"),
                0
            );
            assert_eq!(
                held_for(&mut outside, &mut db, &[inputs.id()], "local_map"),
                0
            );
            (save(&mut outside, &mut db), bits_of(&inputs))
        },
        |(saved, inputs): (String, u64)| {
            let (mut restored, mut outside) = restore(&saved);
            let inputs = inputs_in(&mut outside, &restored, inputs);
            assert_eq!(external_byte(&mut outside, &restored, inputs), 2);
            assert_eq!(local_byte(&mut outside, &restored, inputs), 3);
            assert_eq!(OWNERS.load(Ordering::SeqCst), 0);
            assert_eq!(
                held_for(&mut outside, &mut restored, &[inputs.id()], "maps"),
                1
            );
        },
    );
}

#[test]
fn query_owned_maps_release_all_payloads_and_reenter_with_the_same_modules() {
    const TEST: &str = "query_owned_maps_release_all_payloads_and_reenter_with_the_same_modules";
    let _fixture = FIXTURE.lock().unwrap();
    let _reset = ResetSpillStore;
    process::each(TEST, &[1, 4, 16], |&contexts| {
        common::set_spill_store(Some(Arc::new(EncodedStore::default())));
        let (mut db, mut outside) = Db::open();
        let mut originals = Vec::new();
        let mut expected = Vec::new();
        for name in 0..contexts {
            let inputs = new_inputs(&mut outside, &db, name, name + 1, name + 2);
            originals.extend(markers(&mut outside, &db, inputs));
            let module = remembered_module_of(&mut outside, &db, inputs)
                .id()
                .as_bits();
            expected.push((inputs, module));
            assert_eq!(
                external_consumer_of(&mut outside, &db, inputs),
                (name + 1) as u8
            );
            assert_eq!(
                local_consumer_of(&mut outside, &db, inputs),
                (name + 2) as u8
            );
            retire(&mut outside, &mut db);
            assert_eq!(live(&originals), 0, "completed maps were released");
        }

        let owners = OWNERS.load(Ordering::SeqCst);
        for (name, (inputs, module)) in expected.into_iter().enumerate() {
            let decoded = markers(&mut outside, &db, inputs);
            assert_eq!(
                remembered_module_of(&mut outside, &db, inputs)
                    .id()
                    .as_bits(),
                module
            );
            assert_eq!(
                maps_module(&mut outside, &db, inputs).id().as_bits(),
                module
            );
            assert_eq!(
                external_consumer_of(&mut outside, &db, inputs),
                (name + 1) as u8
            );
            assert_eq!(
                local_consumer_of(&mut outside, &db, inputs),
                (name + 2) as u8
            );
            retire(&mut outside, &mut db);
            assert_eq!(live(&decoded), 0, "decoded maps were released again");
        }
        assert_eq!(OWNERS.load(Ordering::SeqCst), owners, "re-entry decoded");
    });
}

#[test]
fn spilling_the_owner_leaves_projection_references_until_they_are_evicted() {
    let _fixture = FIXTURE.lock().unwrap();
    let _reset = ResetSpillStore;
    common::set_spill_store(Some(Arc::new(EncodedStore::default())));
    let (mut db, mut outside) = Db::open();
    let inputs = new_inputs(&mut outside, &db, 1, 2, 3);
    let originals = markers(&mut outside, &db, inputs);
    assert!(db.spill_persisted(&mut outside).written > 0);
    assert_eq!(live(&originals), 2, "projections still own both maps");
    db.drop_regenerable_values(&mut outside);
    assert_eq!(live(&originals), 0, "the last map references were released");
}

/// Saves a database and ends it, so that the one restored from the save is the only storage of its type alive.
fn save(outside: &mut salsa::Outside<Db>, db: &mut Db) -> String {
    serde_json::to_string(&salsa::PersistenceExt::as_serialize(db, outside)).unwrap()
}

/// What a saved state keeps of a struct, which a handle is not: its number, carried to the process that restores it.
fn bits_of<S: salsa::plumbing::SalsaStructInDb>(handle: &salsa::Detached<S, Db>) -> u64 {
    handle.id().as_bits()
}

/// The inputs that `bits` names in `db`, a storage that a state was restored into, or the one that the number came from.
fn inputs_in(
    outside: &mut salsa::Outside<Db>,
    db: &Db,
    bits: u64,
) -> salsa::Detached<MapInputs, Db> {
    run(outside, db, |session| {
        let key = session
            .adopt_id::<MapInputs>(salsa::Id::from_bits(bits))
            .unwrap();
        session.detach(key)
    })
}

/// The module context that `bits` names in `db`.
fn module_context_in(
    outside: &mut salsa::Outside<Db>,
    db: &Db,
    bits: u64,
) -> salsa::Detached<ModuleContext, Db> {
    run(outside, db, |session| {
        let key = session
            .adopt_id::<ModuleContext>(salsa::Id::from_bits(bits))
            .unwrap();
        session.detach(key)
    })
}

/// `before` makes a database and what is carried with it, and `after` is run on the database: in a new process that restored it from a
/// save if `restart`, and in this one if not.
fn after_a_restart<C>(
    test: &str,
    restart: bool,
    before: impl FnOnce() -> (Db, salsa::Outside<Db>, C),
    after: impl FnOnce(Db, salsa::Outside<Db>, C),
) where
    C: serde::Serialize + serde::de::DeserializeOwned,
{
    if restart {
        process::across_restart(
            test,
            || {
                let (mut db, mut outside, carried) = before();
                (save(&mut outside, &mut db), carried)
            },
            |(saved, carried): (String, C)| {
                let (db, outside) = restore(&saved);
                after(db, outside, carried)
            },
        );
    } else {
        let (db, outside, carried) = before();
        after(db, outside, carried);
    }
}

fn restore(saved: &str) -> (Db, salsa::Outside<Db>) {
    let (mut db, mut outside) = Db::open();
    salsa::PersistenceExt::deserialize(
        &mut db,
        &mut outside,
        &mut serde_json::Deserializer::from_str(saved),
    )
    .unwrap();
    (db, outside)
}

#[test]
fn module_identity_survives_owner_recomputation_in_cold_and_restored_databases() {
    const TEST: &str =
        "module_identity_survives_owner_recomputation_in_cold_and_restored_databases";
    let _fixture = FIXTURE.lock().unwrap();
    let _reset = ResetSpillStore;
    common::set_spill_store(None);
    // The cold database is checked in the first process, and saved; the restored one is checked in the second.
    process::across_restarts::<(String, u64, u64)>(TEST, 2, |stage, carried| {
        let restored = stage == 1;
        let (mut db, mut outside, inputs, module) = match carried {
            None => {
                let (db, mut outside) = Db::open();
                let inputs = new_inputs(&mut outside, &db, 1, 2, 3);
                let module = remembered_module_of(&mut outside, &db, inputs)
                    .id()
                    .as_bits();
                (db, outside, inputs, module)
            }
            Some((saved, inputs, module)) => {
                let (db, mut outside) = restore(&saved);
                let inputs = inputs_in(&mut outside, &db, inputs);
                (db, outside, inputs, module)
            }
        };
        let originals = markers(&mut outside, &db, inputs);
        db.drop_regenerable_values(&mut outside);
        let mut held = 0;
        db.values_in_memory(&mut outside, true, true, &["maps"], &mut |_, count| {
            held += count
        });
        assert_eq!(
            held, 1,
            "the owning query value was evicted without spilling"
        );
        assert_eq!(live(&originals), 0);

        let owners = OWNERS.load(Ordering::SeqCst);
        if restored {
            // A restored memo still has encoded bytes after dropping its decoded value. An
            // input edit forces execution instead of merely decoding that value again.
            MapInputs::set_local(&mut outside, inputs, &mut db)
                .unwrap()
                .to(4);
        }
        assert_eq!(
            maps_module(&mut outside, &db, inputs).id().as_bits(),
            module
        );
        assert_eq!(
            remembered_module_of(&mut outside, &db, inputs)
                .id()
                .as_bits(),
            module
        );
        assert_eq!(
            OWNERS.load(Ordering::SeqCst),
            owners + 1,
            "the owner executed"
        );
        assert_eq!(external_consumer_of(&mut outside, &db, inputs), 2);
        assert_eq!(
            local_consumer_of(&mut outside, &db, inputs),
            if restored { 4 } else { 3 }
        );
        (save(&mut outside, &mut db), bits_of(&inputs), module)
    });
}

/// Check warm, spilled-owner and saved/restored paths. Consumers/projections stay warm during
/// each edit: evicting their values would itself require their recomputation on the next read.
#[test]
fn independent_projections_preserve_invalidation_and_module_identity() {
    const TEST: &str = "independent_projections_preserve_invalidation_and_module_identity";
    let mut cases = Vec::new();
    for restored in [false, true] {
        for spilled in [false, true] {
            cases.push((restored, spilled));
        }
    }
    process::each(TEST, &cases, |&(restored, spilled)| {
        let _fixture = FIXTURE.lock().unwrap();
        let _reset = ResetSpillStore;
        common::set_spill_store(Some(Arc::new(EncodedStore::default())));
        after_a_restart(
            TEST,
            restored,
            || {
                let (db, mut outside) = Db::open();
                let inputs = new_inputs(&mut outside, &db, 1, 2, 3);
                let module = remembered_module_of(&mut outside, &db, inputs)
                    .id()
                    .as_bits();
                assert_eq!(external_consumer_of(&mut outside, &db, inputs), 2);
                assert_eq!(local_consumer_of(&mut outside, &db, inputs), 3);
                (db, outside, (bits_of(&inputs), module))
            },
            |mut db, mut outside, (inputs, module)| {
                let inputs = inputs_in(&mut outside, &db, inputs);
                if restored {
                    assert_eq!(
                        maps_module(&mut outside, &db, inputs).id().as_bits(),
                        module
                    );
                    assert_eq!(
                        remembered_module_of(&mut outside, &db, inputs)
                            .id()
                            .as_bits(),
                        module
                    );
                    assert_eq!(OWNERS.load(Ordering::SeqCst), 0, "restored owner decoded");
                    external_consumer_of(&mut outside, &db, inputs);
                    local_consumer_of(&mut outside, &db, inputs);
                }
                if spilled {
                    assert!(db.spill_persisted(&mut outside).written > 0);
                }

                let before = (
                    OWNERS.load(Ordering::SeqCst),
                    EXTERNAL_READS.load(Ordering::SeqCst),
                    LOCAL_READS.load(Ordering::SeqCst),
                );
                MapInputs::set_local(&mut outside, inputs, &mut db)
                    .unwrap()
                    .to(4);
                assert_eq!(external_consumer_of(&mut outside, &db, inputs), 2);
                assert_eq!(local_consumer_of(&mut outside, &db, inputs), 4);
                assert_eq!(OWNERS.load(Ordering::SeqCst), before.0 + 1);
                assert_eq!(EXTERNAL_READS.load(Ordering::SeqCst), before.1);
                assert_eq!(LOCAL_READS.load(Ordering::SeqCst), before.2 + 1);
                assert_eq!(
                    maps_module(&mut outside, &db, inputs).id().as_bits(),
                    module
                );

                let before = (
                    EXTERNAL_READS.load(Ordering::SeqCst),
                    LOCAL_READS.load(Ordering::SeqCst),
                );
                MapInputs::set_external(&mut outside, inputs, &mut db)
                    .unwrap()
                    .to(5);
                assert_eq!(external_consumer_of(&mut outside, &db, inputs), 5);
                assert_eq!(local_consumer_of(&mut outside, &db, inputs), 4);
                assert_eq!(EXTERNAL_READS.load(Ordering::SeqCst), before.0 + 1);
                assert_eq!(LOCAL_READS.load(Ordering::SeqCst), before.1);
                assert_eq!(
                    remembered_module_of(&mut outside, &db, inputs)
                        .id()
                        .as_bits(),
                    module
                );
            },
        );
    });
}
