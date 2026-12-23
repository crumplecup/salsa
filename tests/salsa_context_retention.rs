#![cfg(feature = "persistence")]

//! Compare RA's tracked-struct map ownership with query-owned maps and independent projections.
//! Weak references check original payload ownership, not heap bytes or process RSS; the store
//! here keeps encoded test data. Direct-input selection does not imply complete context retirement.

mod common;

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, Weak};

use salsa::plumbing::AsId;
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
#[derive(Clone, Default)]
struct Db {
    storage: Storage<Self>,
}

impl Database for Db {}

/// The lifetime marker is deliberately absent from encoded data. A decoded payload has its
/// own marker, so a weak reference to the original checks whether that original was released.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, salsa::SalsaValue)]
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
fn pair(db: &impl Needs, context: Context) -> salsa::Detached<Pair<'static>, _> {
    salsa::with_query(db, |query| {
        query.detach(
            query
                .adopt({
                    let value = context.value(db);
                    Pair::new(db, value, Payload::new(value))
                })
                .unwrap(),
        )
    })
    .unwrap()
}

/// A direct memo payload serves as the control: spilling it does release the original.
#[salsa::tracked(returns(ref), persist)]
fn direct(db: &impl Needs, context: Context) -> Payload {
    Payload::new(context.value(db))
}

#[salsa::tracked(returns(copy))]
fn read_map(db: &impl Needs, context: Context) -> usize {
    pair(db, context).to_db(db).map(db).bytes.len()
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
    let _fixture = FIXTURE.lock().unwrap();
    let _reset = ResetSpillStore;
    for contexts in [1, 4, 16] {
        common::set_spill_store(Some(Arc::new(EncodedStore::default())));
        let mut db = Db::default();
        let mut maps = Vec::new();
        let mut memos = Vec::new();
        for value in 0..contexts {
            let context = Context::new(&db, value);
            maps.push(Arc::downgrade(
                &pair(&db, context).to_db(&db).map(&db).alive,
            ));
            memos.push(Arc::downgrade(&direct(&db, context).alive));
            assert_eq!(read_map(&db, context), 64 * 1024);

            assert!(db.drop_regenerable_values() > 0);
            let report = db.spill_persisted();
            assert!(report.written > 0);
            assert_eq!(live(&memos), 0, "direct memo payloads were released");
            assert_eq!(live(&maps), value + 1, "tracked maps accumulate");
        }
        drop(db);
        assert_eq!(live(&maps), 0, "the database owned the remaining maps");
    }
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

#[derive(Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
struct Maps {
    external: Arc<Payload>,
    local: Arc<Payload>,
    module: salsa::Detached<Module<'static>, Db>,
}

#[salsa::tracked(returns(ref), persist)]
fn maps(db: &impl Needs, inputs: MapInputs) -> Maps {
    OWNERS.fetch_add(1, Ordering::SeqCst);
    Maps {
        external: Arc::new(Payload::new(inputs.external(db))),
        local: Arc::new(Payload::new(inputs.local(db))),
        module: salsa::with_query(db, |query| {
            query.detach(query.adopt(Module::new(db, inputs.name(db))).unwrap())
        })
        .unwrap(),
    }
}

/// Separate query boundaries let each projection backdate independently of the other.
#[salsa::tracked(returns(ref))]
fn external_map(db: &impl Needs, inputs: MapInputs) -> Arc<Payload> {
    Arc::clone(&maps(db, inputs).external)
}

#[salsa::tracked(returns(ref))]
fn local_map(db: &impl Needs, inputs: MapInputs) -> Arc<Payload> {
    Arc::clone(&maps(db, inputs).local)
}

#[salsa::tracked(returns(copy))]
fn external_consumer(db: &impl Needs, inputs: MapInputs) -> u8 {
    EXTERNAL_READS.fetch_add(1, Ordering::SeqCst);
    external_map(db, inputs).bytes[0]
}

#[salsa::tracked(returns(copy))]
fn local_consumer(db: &impl Needs, inputs: MapInputs) -> u8 {
    LOCAL_READS.fetch_add(1, Ordering::SeqCst);
    local_map(db, inputs).bytes[0]
}

/// Another persisted result can retain module identity without retaining a map.
#[salsa::tracked(returns(copy), persist)]
fn remembered_module(db: &impl Needs, inputs: MapInputs) -> salsa::Detached<Module<'static>, _> {
    maps(db, inputs).module
}

/// Like RA's module identity fields, `name` is immutable and reading it records no input edge.
/// The result still occupies a separate memo for every module identity used as a key.
#[salsa::tracked(returns(ref), persist)]
fn module_payload(db: &impl Needs, module: Module<'_>) -> Payload {
    Payload::new(*module.name(db))
}

#[salsa::input(persist)]
struct ModuleContext {
    #[returns(copy)]
    name: usize,
    #[returns(copy)]
    dependency: MapInputs,
}

/// Returning another query's identity does not make it an output of this query.
#[salsa::tracked(returns(copy), persist)]
fn referenced_module(
    db: &impl Needs,
    context: ModuleContext,
) -> salsa::Detached<Module<'static>, _> {
    maps(db, context.dependency(db)).module
}

#[salsa::tracked(returns(copy), persist)]
fn context_module(db: &impl Needs, context: ModuleContext) -> salsa::Detached<Module<'static>, _> {
    salsa::with_query(db, |query| {
        query.detach(
            query
                .adopt({
                    MODULE_PRODUCERS.fetch_add(1, Ordering::SeqCst);
                    let shared = referenced_module(db, context);
                    module_payload(db, shared.to_db(db));
                    Module::new(db, context.name(db))
                })
                .unwrap(),
        )
    })
    .unwrap()
}

#[salsa::tracked(returns(copy), persist)]
fn child_module<'db>(
    db: &'db impl Needs,
    module: Module<'db>,
) -> salsa::Detached<Module<'static>, _> {
    salsa::with_query(db, |query| {
        query.detach(
            query
                .adopt({
                    MODULE_PRODUCERS.fetch_add(1, Ordering::SeqCst);
                    Module::new(db, *module.name(db) + 1)
                })
                .unwrap(),
        )
    })
    .unwrap()
}

#[salsa::tracked(returns(ref))]
fn scratch_module_payload(db: &impl Needs, module: Module<'_>) -> Payload {
    Payload::new(*module.name(db))
}

fn module_markers(db: &Db, modules: &[salsa::Detached<Module<'static>, Db>]) -> Vec<Weak<()>> {
    modules
        .iter()
        .flat_map(|&module| {
            let module = module.to_db(db);
            [
                Arc::downgrade(&module_payload(db, module).alive),
                Arc::downgrade(&scratch_module_payload(db, module).alive),
            ]
        })
        .collect()
}

/// Producer records select keys even when their payloads have no input dependencies, without
/// following reads into shared work or treating a returned shared identity as newly created.
#[test]
fn tracked_outputs_release_nested_module_payloads_and_preserve_shared_work() {
    let _fixture = FIXTURE.lock().unwrap();
    let _reset = ResetSpillStore;
    for contexts in [1, 4, 16] {
        common::set_spill_store(Some(Arc::new(EncodedStore::default())));
        let mut db = Db::default();
        assert!(db.tracked_output_keys(&[]).is_empty());
        let ordinary = MapInputs::new(&db, 100, 101, 102);
        let ordinary_module = maps(&db, ordinary).module;
        let ordinary_markers = module_markers(&db, &[ordinary_module]);
        let dependency = MapInputs::new(&db, 200, 201, 202);
        let mut expected = Vec::new();
        let mut originals = Vec::new();
        for _ in 0..contexts {
            // Identical names still have context-specific producing keys.
            let context = ModuleContext::new(&db, 7, dependency);
            let root = context_module(&db, context);
            let child = child_module(&db, root.to_db(&db));
            let grandchild = child_module(&db, child.to_db(&db));
            let modules = [root, child, grandchild];
            let owned = module_markers(&db, &modules);
            originals.extend(owned);
            let identities = modules.map(|module| module.id());
            let mut wanted: Vec<_> = std::iter::once(context.as_id()).chain(identities).collect();
            wanted.sort();
            let mut selected = db.tracked_output_keys(&[context.as_id(), context.as_id()]);
            selected.sort();
            assert_eq!(selected, wanted);
            let shared = module_markers(&db, &[maps(&db, dependency).module]);
            let producers = MODULE_PRODUCERS.load(Ordering::SeqCst);
            retire_inputs(&mut db, &selected);
            assert_eq!(
                live(&originals),
                0,
                "completed module allocations are released"
            );
            assert_eq!(live(&ordinary_markers), 2);
            assert_eq!(live(&shared), 2);
            assert_eq!(MODULE_PRODUCERS.load(Ordering::SeqCst), producers);
            assert_eq!(db.tracked_output_keys(&[context.as_id()]).len(), 4);
            assert_eq!(held_for(&mut db, &selected, "module_payload"), 0);
            expected.push((context, identities));
        }

        for restored in [false, true] {
            if restored {
                db = restore(&save_closing(db));
            }
            let producers = MODULE_PRODUCERS.load(Ordering::SeqCst);
            let owners = OWNERS.load(Ordering::SeqCst);
            for (context, identities) in &expected {
                // Inspect and retire before re-entry, including after restoring spilled memos.
                let selected = db.tracked_output_keys(&[context.as_id()]);
                assert_eq!(selected.len(), 4);
                for id in identities {
                    assert!(selected.contains(id));
                }
                assert_eq!(held_for(&mut db, &selected, "module_payload"), 0);
                retire_inputs(&mut db, &selected);
                let root = context_module(&db, *context);
                let child = child_module(&db, root.to_db(&db));
                let grandchild = child_module(&db, child.to_db(&db));
                let modules = [root, child, grandchild];
                assert_eq!(modules.map(|module| module.id()), *identities);
                let decoded = module_markers(&db, &modules);
                for (module, value) in modules.into_iter().zip([7, 8, 9]) {
                    assert_eq!(module_payload(&db, module.to_db(&db)).bytes[0], value);
                }
                retire_inputs(&mut db, &selected);
                assert_eq!(live(&decoded), 0);
                assert_eq!(
                    module_payload(&db, maps(&db, ordinary).module.to_db(&db)).bytes[0],
                    100
                );
                assert_eq!(
                    module_payload(&db, maps(&db, dependency).module.to_db(&db)).bytes[0],
                    200
                );
            }
            assert_eq!(MODULE_PRODUCERS.load(Ordering::SeqCst), producers);
            assert_eq!(OWNERS.load(Ordering::SeqCst), owners);
        }
    }
}

#[test]
fn tracked_output_selection_uses_the_current_producers_after_an_edit() {
    let _fixture = FIXTURE.lock().unwrap();
    let mut db = Db::default();
    let dependency = MapInputs::new(&db, 100, 101, 102);
    let context = ModuleContext::new(&db, 7, dependency);
    let original = context_module(&db, context);
    let original_child = child_module(&db, original.to_db(&db));
    let previous = [original.id(), original_child.id()];
    assert_eq!(db.tracked_output_keys(&[context.as_id()]).len(), 3);

    context.set_name(&mut db).to(8);
    let changed = context_module(&db, context);
    let changed_child = child_module(&db, changed.to_db(&db));
    assert_eq!(module_payload(&db, changed_child.to_db(&db)).bytes[0], 9);
    let current = [changed.id(), changed_child.id()];
    let selected = db.tracked_output_keys(&[context.as_id()]);
    assert_eq!(selected.len(), 3);
    assert!(current.iter().all(|id| selected.contains(id)));
    assert!(previous.iter().all(|id| !selected.contains(id)));
    assert_eq!(maps(&db, dependency).external.bytes[0], 101);
}

/// Inspect only the existing saved dependency representation; this does not classify ownership.
fn saved_query(db: &mut Db, query: &str) -> serde_json::Value {
    let saved: serde_json::Value = serde_json::from_str(&save(db)).unwrap();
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
    let _fixture = FIXTURE.lock().unwrap();
    for contexts in [1, 4, 16] {
        let mut db = Db::default();
        let ordinary = MapInputs::new(&db, 7, 2, 3);
        let ordinary_marker =
            Arc::downgrade(&module_payload(&db, maps(&db, ordinary).module.to_db(&db)).alive);
        let mut originals = Vec::new();
        let mut identities = std::collections::HashSet::new();
        let mut inputs = Vec::new();
        for value in 0..contexts {
            // Equal names still have distinct identities because their producing query keys differ.
            let context = MapInputs::new(&db, 7, value, value + 1);
            let module = maps(&db, context).module;
            assert!(identities.insert(module.id().as_bits()));
            originals.push(Arc::downgrade(
                &module_payload(&db, module.to_db(&db)).alive,
            ));
            inputs.push(context);
        }
        assert_eq!(live(&originals), contexts);
        assert_eq!(ordinary_marker.strong_count(), 1);

        let query = saved_query(&mut db, "module_payload");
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

        let saved = save(&mut db);
        drop(db);
        let mut restored = restore(&saved);
        for context in inputs {
            let module = maps(&restored, context).module;
            assert!(identities.contains(&module.id().as_bits()));
            assert_eq!(
                module_payload(&restored, module.to_db(&restored)).bytes[0],
                7
            );
        }
        assert_eq!(saved_query(&mut restored, "module_payload"), query);
    }
}

fn markers(db: &Db, inputs: MapInputs) -> [Weak<()>; 2] {
    let owner = maps(db, inputs);
    assert!(Arc::ptr_eq(&owner.external, external_map(db, inputs)));
    assert!(Arc::ptr_eq(&owner.local, local_map(db, inputs)));
    [
        Arc::downgrade(&owner.external.alive),
        Arc::downgrade(&owner.local.alive),
    ]
}

fn retire(db: &mut Db) {
    db.drop_regenerable_values();
    let report = db.spill_persisted();
    assert!(report.written + report.dropped_again > 0);
}

fn retire_inputs(db: &mut Db, inputs: &[salsa::Id]) -> salsa::SpillReport {
    db.values_in_memory_for_inputs(inputs, true, false, &[], &mut |_, _| {});
    db.spill_persisted_for_inputs(inputs)
}

fn held_for(db: &mut Db, inputs: &[salsa::Id], query: &str) -> u64 {
    let mut held = 0;
    db.values_in_memory_for_inputs(inputs, false, true, &[query], &mut |_, count| held += count);
    held
}

/// Selecting exact copied input keys releases map owners/projections and preserves shared work,
/// including a dependency first used while processing the first context.
#[test]
fn direct_input_retirement_releases_maps_and_preserves_shared_work() {
    let _fixture = FIXTURE.lock().unwrap();
    let _reset = ResetSpillStore;
    for contexts in [1, 4, 16] {
        common::set_spill_store(Some(Arc::new(EncodedStore::default())));
        let mut db = Db::default();
        let ordinary = MapInputs::new(&db, 100, 101, 102);
        let dependency = MapInputs::new(&db, 103, 104, 105);
        let mut shared = markers(&db, ordinary).to_vec();
        assert_eq!(external_consumer(&db, ordinary), 101);
        let mut originals = Vec::new();
        let mut expected = Vec::new();
        for value in 0..contexts {
            let context = MapInputs::new(&db, value, value + 1, value + 2);
            originals.extend(markers(&db, context));
            let module = remembered_module(&db, context).id().as_bits();
            expected.push((context, module));
            if value == 0 {
                shared.extend(markers(&db, dependency));
                assert_eq!(external_consumer(&db, dependency), 104);
            }
            let selected = [context.as_id(), context.as_id()];
            assert_eq!(held_for(&mut db, &selected, "maps"), 1);
            let report = retire_inputs(&mut db, &selected);
            assert_eq!(
                report
                    .by_query
                    .iter()
                    .find(|row| row.query == "maps")
                    .unwrap()
                    .values,
                1
            );
            assert_eq!(held_for(&mut db, &selected, "maps"), 0);
            assert_eq!(held_for(&mut db, &selected, "external_map"), 0);
            assert_eq!(held_for(&mut db, &selected, "local_map"), 0);
            assert_eq!(live(&originals), 0);
            assert_eq!(live(&shared), 4);
            let before = (
                OWNERS.load(Ordering::SeqCst),
                EXTERNAL_READS.load(Ordering::SeqCst),
            );
            assert_eq!(external_consumer(&db, ordinary), 101);
            assert_eq!(external_consumer(&db, dependency), 104);
            assert_eq!(
                (
                    OWNERS.load(Ordering::SeqCst),
                    EXTERNAL_READS.load(Ordering::SeqCst)
                ),
                before
            );
        }

        for restored in [false, true] {
            if restored {
                db = restore(&save_closing(db));
            }
            let owners = OWNERS.load(Ordering::SeqCst);
            for (context, module) in &expected {
                let decoded = markers(&db, *context);
                assert_eq!(maps(&db, *context).module.id().as_bits(), *module);
                assert_eq!(
                    external_map(&db, *context).bytes[0],
                    (context.external(&db)) as u8
                );
                let report = retire_inputs(&mut db, &[context.as_id()]);
                assert!(report.written + report.dropped_again > 0);
                assert_eq!(live(&decoded), 0);
            }
            assert_eq!(
                OWNERS.load(Ordering::SeqCst),
                owners,
                "owners decoded without recomputation"
            );
        }
    }
}

#[test]
fn empty_selection_drops_nothing_and_without_a_store_persisted_owners_remain() {
    let _fixture = FIXTURE.lock().unwrap();
    let _reset = ResetSpillStore;
    common::set_spill_store(Some(Arc::new(EncodedStore::default())));
    let mut db = Db::default();
    let inputs = MapInputs::new(&db, 1, 2, 3);
    let original = markers(&db, inputs);
    assert_eq!(retire_inputs(&mut db, &[]), salsa::SpillReport::default());
    assert_eq!(live(&original), 2);
    assert_eq!(held_for(&mut db, &[inputs.as_id()], "external_map"), 1);
    assert_eq!(held_for(&mut db, &[inputs.as_id()], "local_map"), 1);

    common::set_spill_store(None);
    assert_eq!(
        retire_inputs(&mut db, &[inputs.as_id()]),
        salsa::SpillReport::default()
    );
    assert_eq!(live(&original), 2, "the persisted owner was preserved");
    assert_eq!(held_for(&mut db, &[inputs.as_id()], "maps"), 1);
    assert_eq!(held_for(&mut db, &[inputs.as_id()], "external_map"), 0);
    assert_eq!(held_for(&mut db, &[inputs.as_id()], "local_map"), 0);
    let owners = OWNERS.load(Ordering::SeqCst);
    let mut restored = restore(&save_closing(db));
    assert_eq!(external_map(&restored, inputs).bytes[0], 2);
    assert_eq!(local_map(&restored, inputs).bytes[0], 3);
    assert_eq!(OWNERS.load(Ordering::SeqCst), owners);
    assert_eq!(held_for(&mut restored, &[inputs.as_id()], "maps"), 1);
}

#[test]
fn query_owned_maps_release_all_payloads_and_reenter_with_the_same_modules() {
    let _fixture = FIXTURE.lock().unwrap();
    let _reset = ResetSpillStore;
    for contexts in [1, 4, 16] {
        common::set_spill_store(Some(Arc::new(EncodedStore::default())));
        let mut db = Db::default();
        let mut originals = Vec::new();
        let mut expected = Vec::new();
        for name in 0..contexts {
            let inputs = MapInputs::new(&db, name, name + 1, name + 2);
            originals.extend(markers(&db, inputs));
            let module = remembered_module(&db, inputs).id().as_bits();
            expected.push((inputs, module));
            assert_eq!(external_consumer(&db, inputs), (name + 1) as u8);
            assert_eq!(local_consumer(&db, inputs), (name + 2) as u8);
            retire(&mut db);
            assert_eq!(live(&originals), 0, "completed maps were released");
        }

        let owners = OWNERS.load(Ordering::SeqCst);
        for (name, (inputs, module)) in expected.into_iter().enumerate() {
            let decoded = markers(&db, inputs);
            assert_eq!(remembered_module(&db, inputs).id().as_bits(), module);
            assert_eq!(maps(&db, inputs).module.id().as_bits(), module);
            assert_eq!(external_consumer(&db, inputs), (name + 1) as u8);
            assert_eq!(local_consumer(&db, inputs), (name + 2) as u8);
            retire(&mut db);
            assert_eq!(live(&decoded), 0, "decoded maps were released again");
        }
        assert_eq!(OWNERS.load(Ordering::SeqCst), owners, "re-entry decoded");
    }
}

#[test]
fn spilling_the_owner_leaves_projection_references_until_they_are_evicted() {
    let _fixture = FIXTURE.lock().unwrap();
    let _reset = ResetSpillStore;
    common::set_spill_store(Some(Arc::new(EncodedStore::default())));
    let mut db = Db::default();
    let inputs = MapInputs::new(&db, 1, 2, 3);
    let originals = markers(&db, inputs);
    assert!(db.spill_persisted().written > 0);
    assert_eq!(live(&originals), 2, "projections still own both maps");
    db.drop_regenerable_values();
    assert_eq!(live(&originals), 0, "the last map references were released");
}

/// Saves a database and ends it, so that the one restored from the save is the only storage of its type alive.
fn save_closing(mut db: Db) -> String {
    save(&mut db)
}

fn save(db: &mut Db) -> String {
    serde_json::to_string(&salsa::PersistenceExt::as_serialize(db)).unwrap()
}

fn restore(saved: &str) -> Db {
    let mut db = Db::default();
    salsa::PersistenceExt::deserialize(&mut db, &mut serde_json::Deserializer::from_str(saved))
        .unwrap();
    db
}

#[test]
fn module_identity_survives_owner_recomputation_in_cold_and_restored_databases() {
    let _fixture = FIXTURE.lock().unwrap();
    let _reset = ResetSpillStore;
    common::set_spill_store(None);
    let mut db = Db::default();
    let inputs = MapInputs::new(&db, 1, 2, 3);
    let module = remembered_module(&db, inputs).id().as_bits();
    for restored in [false, true] {
        if restored {
            db = restore(&save_closing(db));
        }
        let originals = markers(&db, inputs);
        db.drop_regenerable_values();
        let mut held = 0;
        db.values_in_memory(true, true, &["maps"], &mut |_, count| held += count);
        assert_eq!(
            held, 1,
            "the owning query value was evicted without spilling"
        );
        assert_eq!(live(&originals), 0);

        let owners = OWNERS.load(Ordering::SeqCst);
        if restored {
            // A restored memo still has encoded bytes after dropping its decoded value. An
            // input edit forces execution instead of merely decoding that value again.
            inputs.set_local(&mut db).to(4);
        }
        assert_eq!(maps(&db, inputs).module.id().as_bits(), module);
        assert_eq!(remembered_module(&db, inputs).id().as_bits(), module);
        assert_eq!(
            OWNERS.load(Ordering::SeqCst),
            owners + 1,
            "the owner executed"
        );
        assert_eq!(external_consumer(&db, inputs), 2);
        assert_eq!(local_consumer(&db, inputs), if restored { 4 } else { 3 });
    }
}

/// Check warm, spilled-owner and saved/restored paths. Consumers/projections stay warm during
/// each edit: evicting their values would itself require their recomputation on the next read.
#[test]
fn independent_projections_preserve_invalidation_and_module_identity() {
    let _fixture = FIXTURE.lock().unwrap();
    let _reset = ResetSpillStore;
    for restored in [false, true] {
        for spilled in [false, true] {
            common::set_spill_store(Some(Arc::new(EncodedStore::default())));
            let mut db = Db::default();
            let inputs = MapInputs::new(&db, 1, 2, 3);
            let module = remembered_module(&db, inputs).id().as_bits();
            assert_eq!(external_consumer(&db, inputs), 2);
            assert_eq!(local_consumer(&db, inputs), 3);
            if restored {
                let saved = save(&mut db);
                let owners = OWNERS.load(Ordering::SeqCst);
                drop(db);
                db = restore(&saved);
                assert_eq!(maps(&db, inputs).module.id().as_bits(), module);
                assert_eq!(remembered_module(&db, inputs).id().as_bits(), module);
                assert_eq!(
                    OWNERS.load(Ordering::SeqCst),
                    owners,
                    "restored owner decoded"
                );
                external_consumer(&db, inputs);
                local_consumer(&db, inputs);
            }
            if spilled {
                assert!(db.spill_persisted().written > 0);
            }

            let before = (
                OWNERS.load(Ordering::SeqCst),
                EXTERNAL_READS.load(Ordering::SeqCst),
                LOCAL_READS.load(Ordering::SeqCst),
            );
            inputs.set_local(&mut db).to(4);
            assert_eq!(external_consumer(&db, inputs), 2);
            assert_eq!(local_consumer(&db, inputs), 4);
            assert_eq!(OWNERS.load(Ordering::SeqCst), before.0 + 1);
            assert_eq!(EXTERNAL_READS.load(Ordering::SeqCst), before.1);
            assert_eq!(LOCAL_READS.load(Ordering::SeqCst), before.2 + 1);
            assert_eq!(maps(&db, inputs).module.id().as_bits(), module);

            let before = (
                EXTERNAL_READS.load(Ordering::SeqCst),
                LOCAL_READS.load(Ordering::SeqCst),
            );
            inputs.set_external(&mut db).to(5);
            assert_eq!(external_consumer(&db, inputs), 5);
            assert_eq!(local_consumer(&db, inputs), 4);
            assert_eq!(EXTERNAL_READS.load(Ordering::SeqCst), before.0 + 1);
            assert_eq!(LOCAL_READS.load(Ordering::SeqCst), before.1);
            assert_eq!(remembered_module(&db, inputs).id().as_bits(), module);
        }
    }
}
