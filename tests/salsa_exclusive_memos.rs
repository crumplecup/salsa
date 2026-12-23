#![cfg(feature = "persistence")]

use std::sync::{Arc, Mutex};

use salsa::plumbing::{AsId, DatabaseKeyIndex, ZalsaDatabase, current_revision};
use salsa::{Database, EventKind, Setter, Storage};

trait Needs:
    salsa::Database
    + salsa::Identity<Is = Db>
    + salsa::Has<Setting>
    + salsa::Has<Key<'static>>
    + salsa::Has<Cell<'static>>
    + salsa::Has<ReusableKey<'static>>
    + salsa::Has<payload>
    + salsa::Has<maker>
    + salsa::Has<observed>
    + salsa::Has<mixed_value>
    + salsa::Has<reusable_key>
    + salsa::Has<key_number>
    + salsa::Has<read_reusable_number>
    + salsa::Has<paired_value>
    + salsa::Has<untracked_value>
    + salsa::Has<assigned_value>
    + salsa::Has<assigned_cell>
    + salsa::Has<persisted_reusable_number>
    + salsa::Has<native_double>
    + salsa::Has<persisted_double>
    + salsa::Has<native_cell_value>
    + salsa::Has<persisted_cell_value>
    + salsa::Has<persisted_tracked_value>
{
}

impl Needs for Db {}

#[salsa::input(persist, singleton)]
struct Setting {
    #[returns(copy)]
    value: u32,
}

#[salsa::interned(persist)]
struct Key<'db> {
    n: u32,
}

#[salsa::tracked(persist)]
struct Cell<'db> {
    key: u32,
    #[tracked]
    value: u32,
}

#[salsa::tracked(persist, returns(ref))]
fn payload<'db>(db: &'db impl Needs, key: Key<'db>) -> Vec<u32> {
    vec![Setting::get(db).value(db) + key.n(db); 8]
}

#[salsa::tracked(persist, returns(copy))]
fn maker(db: &impl Needs) -> salsa::Detached<Cell<'static>, _> {
    salsa::with_query(db, |query| {
        query.detach(
            query
                .adopt({ Cell::new(db, 0, Setting::get(db).value(db) / 10) })
                .unwrap(),
        )
    })
    .unwrap()
}

#[salsa::tracked(persist, returns(copy))]
fn observed(db: &impl Needs) -> u32 {
    *maker(db).to_db(db).value(db)
}

#[salsa::db(jars(Setting, Key<'static>, Cell<'static>, ReusableKey<'static>, payload, maker, observed, mixed_value, reusable_key, key_number, read_reusable_number, paired_value, untracked_value, assigned_value, assigned_cell, persisted_reusable_number, native_double, persisted_double, native_cell_value, persisted_cell_value, persisted_tracked_value), events(Executions))]
#[derive(Clone)]
struct Db {
    storage: Storage<Self>,
    executions: Arc<Mutex<Vec<DatabaseKeyIndex>>>,
}

/// Records the keys that are executed.
struct Executions(Arc<Mutex<Vec<DatabaseKeyIndex>>>);

impl<Db> salsa::EventSink<Db> for Executions {
    fn event(&self, _zalsa: &salsa::plumbing::Zalsa<Db>, event: salsa::Event)
    where
        Db: Database,
    {
        if let EventKind::WillExecute { database_key } = event.kind {
            self.0.lock().unwrap().push(database_key);
        }
    }
}

impl Default for Db {
    fn default() -> Self {
        let executions = Arc::new(Mutex::new(Vec::new()));
        let record = executions.clone();
        Self {
            storage: Storage::new(Executions(record)),
            executions,
        }
    }
}

impl Database for Db {}

impl Db {
    fn execution_key(&self, name: &str) -> DatabaseKeyIndex {
        *self
            .executions
            .lock()
            .unwrap()
            .iter()
            .rev()
            .find(|key| self.ingredient_debug_name(key.ingredient_index()) == name)
            .unwrap()
    }

    fn execution_count(&self) -> usize {
        self.executions.lock().unwrap().len()
    }
}

#[test]
fn guard_inspects_idle_keys_without_executing_or_extending_the_revision() {
    let mut db = Db::default();
    let setting = Setting::new(&db, 1);
    let key = Key::new(&db, 5);
    assert_eq!(payload(&db, key), &[6; 8]);
    let memo_key = db.execution_key("payload");
    let verified = current_revision(&db);
    setting.set_value(&mut db).to(2);
    let current = current_revision(&db);
    let executions = db.execution_count();
    {
        let memos = db.zalsa_mut_for_inspection().exclusive_memos();
        let memo = memos.get(memo_key).unwrap();
        assert!(memo.is_verified_at(verified));
        assert!(!memo.is_verified_at(current));
        assert_eq!(memo.tracked_output_ids().count(), 0);
    }
    assert_eq!(current_revision(&db), current);
    assert_eq!(db.execution_count(), executions);
    assert_eq!(payload(&db, Key::new(&db, 5)), &[7; 8]);
}

#[test]
fn guard_inspection_keeps_restored_payloads_encoded() {
    let mut original = Db::default();
    Setting::new(&original, 1);
    let key = Key::new(&original, 5);
    assert_eq!(payload(&original, key), &[6; 8]);
    let memo_key = original.execution_key("payload");
    let saved = rmp_serde::to_vec(&salsa::PersistenceExt::as_serialize(&mut original)).unwrap();
    drop(original);
    let mut db = Db::default();
    salsa::PersistenceExt::deserialize(
        &mut db,
        &mut rmp_serde::Deserializer::new(saved.as_slice()),
    )
    .unwrap();
    let current = current_revision(&db);
    {
        let memos = db.zalsa_mut_for_inspection().exclusive_memos();
        assert!(memos.get(memo_key).unwrap().is_verified_at(current));
    }
    let mut resident = 0;
    db.values_in_memory(false, true, &["payload"], &mut |_, count| resident += count);
    assert_eq!(resident, 0);
    assert_eq!(db.execution_count(), 0);
    assert_eq!(payload(&db, Key::new(&db, 5)), &[6; 8]);
    assert_eq!(db.execution_count(), 0);
}

#[test]
fn invalidation_retains_output_identity_but_requires_replay_after_save_and_restore() {
    let mut db = Db::default();
    let setting = Setting::new(&db, 1);
    assert_eq!(observed(&db), 0);
    let output = maker(&db).id();
    db.record_memo_layer();
    setting.set_value(&mut db).to(20);
    assert_eq!(observed(&db), 2);
    maker(&db);
    let memo_key = db.execution_key("maker");
    setting.set_value(&mut db).to(1);
    let layer = db.end_memo_layer();
    assert!(!layer.is_empty());
    let current = current_revision(&db);
    {
        let memos = db.zalsa_mut_for_inspection().exclusive_memos();
        let memo = memos.get(memo_key).unwrap();
        assert!(!memo.is_verified_at(current));
        assert_eq!(memo.tracked_output_ids().collect::<Vec<_>>(), [output]);
    }
    assert!(
        db.cached_query_keys(&[memo_key.key_index()], &["maker"])
            .is_empty()
    );
    db.certify_unchanged_memos();
    assert!(
        db.cached_query_keys(&[memo_key.key_index()], &["maker"])
            .is_empty()
    );

    let saved = rmp_serde::to_vec(&salsa::PersistenceExt::as_serialize(&mut db)).unwrap();
    drop(db);
    let mut restored = Db::default();
    salsa::PersistenceExt::deserialize(
        &mut restored,
        &mut rmp_serde::Deserializer::new(saved.as_slice()),
    )
    .unwrap();
    assert_eq!(restored.execution_count(), 0);
    assert!(
        restored
            .cached_query_keys(&[memo_key.key_index()], &["maker"])
            .is_empty()
    );
    assert_eq!(observed(&restored), 0);
    assert_eq!(maker(&restored).id(), output);
    assert!(
        restored.execution_count() > 0,
        "the invalidated maker must replay"
    );
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, salsa::Supertype)]
enum MixedKey<'db> {
    Key(Key<'db>),
    Setting(Setting),
    Cell(Cell<'db>),
}

#[salsa::tracked(returns(copy))]
fn mixed_value(db: &impl Needs, key: MixedKey<'_>) -> u32 {
    match key {
        MixedKey::Key(key) => *key.n(db),
        MixedKey::Setting(setting) => setting.value(db),
        MixedKey::Cell(cell) => *cell.value(db),
    }
}

#[test]
fn inspection_covers_each_supertype_leaf_and_rejects_mismatched_memo_keys() {
    let mut db = Db::default();
    let setting = Setting::new(&db, 10);
    let key = Key::new(&db, 7);
    let cell = maker(&db);
    let ids = [key.as_id(), setting.as_id(), cell.id()];
    assert_eq!(mixed_value(&db, MixedKey::Key(key)), 7);
    assert_eq!(mixed_value(&db, MixedKey::Setting(setting)), 10);
    assert_eq!(mixed_value(&db, MixedKey::Cell(cell.to_db(&db))), 1);
    payload(&db, key);
    let query = db.execution_key("mixed_value").ingredient_index();
    let memo_keys: Vec<_> = db
        .executions
        .lock()
        .unwrap()
        .iter()
        .copied()
        .filter(|key| key.ingredient_index() == query)
        .collect();
    let payload_query = db.execution_key("payload").ingredient_index();
    let executions = db.execution_count();
    let mut found = db.memo_keys(&["mixed_value"]);
    found.sort();
    let mut expected = ids;
    expected.sort();
    assert_eq!(found, expected);
    let revision = current_revision(&db);
    {
        let memos = db.zalsa_mut_for_inspection().exclusive_memos();
        for key in memo_keys {
            assert!(memos.get(key).unwrap().is_verified_at(revision));
        }
        // The same physical table slot index cannot be interpreted as a different input type.
        for id in &ids[1..] {
            let mismatched =
                serde_json::from_value(serde_json::json!([id, payload_query])).unwrap();
            assert!(memos.get(mismatched).is_none());
        }
    }
    assert_eq!(db.execution_count(), executions);
    assert_eq!(current_revision(&db), revision);
}

// Force one shard so that this small fixture deterministically reuses the previous slot.
#[derive(Clone, PartialEq, Eq, salsa::SalsaValue)]
struct ReusableNumber(u32);

impl std::hash::Hash for ReusableNumber {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        state.write_u8(0);
    }
}

#[salsa::interned(revisions = 1)]
struct ReusableKey<'db> {
    number: ReusableNumber,
}

#[salsa::tracked(returns(copy))]
fn reusable_key(db: &impl Needs) -> salsa::Detached<ReusableKey<'static>, _> {
    salsa::with_query(db, |query| {
        query.detach(
            query
                .adopt({ ReusableKey::new(db, ReusableNumber(Setting::get(db).value(db))) })
                .unwrap(),
        )
    })
    .unwrap()
}

#[salsa::tracked(returns(copy))]
fn key_number(db: &impl Needs, key: ReusableKey<'_>) -> u32 {
    key.number(db).0
}

#[salsa::tracked(returns(copy))]
fn read_reusable_number(db: &impl Needs) -> u32 {
    key_number(db, reusable_key(db).to_db(db))
}

#[test]
fn certification_retains_interned_dependencies_like_ordinary_verification() {
    for certify in [false, true] {
        let mut db = Db::default();
        Setting::new(&db, 0);
        assert_eq!(read_reusable_number(&db), 0);
        let first_id = reusable_key(&db).id();
        db.synthetic_write(salsa::Durability::LOW);
        if certify {
            let report = db.certify_unchanged_memos();
            assert!(report.certified > 0);
        } else {
            assert_eq!(read_reusable_number(&db), 0);
        }
        let next = ReusableKey::new(&db, ReusableNumber(1));
        assert_ne!(next.as_id(), first_id.next_generation().unwrap());
        assert_eq!(read_reusable_number(&db), 0);
    }
}

#[test]
fn passive_inspection_preserves_slot_reuse_while_field_enumeration_keeps_slots_alive() {
    let mut db = Db::default();
    let setting = Setting::new(&db, 0);
    let first = reusable_key(&db);
    assert_eq!(key_number(&db, first.to_db(&db)), 0);
    let first_id = first.id();
    let old_memo = db.execution_key("key_number");
    setting.set_value(&mut db).to(1);
    assert_eq!(db.memo_keys(&["key_number"]), [first_id]);
    db.certify_unchanged_memos();
    let second = reusable_key(&db);
    assert_eq!(second.id(), first_id.next_generation().unwrap());
    assert_eq!(key_number(&db, second.to_db(&db)), 1);
    let second_id = second.id();
    {
        let current_memo = db.execution_key("key_number");
        let memos = db.zalsa_mut_for_inspection().exclusive_memos();
        assert!(
            memos.get(old_memo).is_none(),
            "a stale ID cannot expose the replacement's memo"
        );
        assert!(memos.get(current_memo).is_some());
    }

    setting.set_value(&mut db).to(2);
    let entries = salsa::plumbing::interned::IngredientImpl::entries(
        ReusableKey::ingredient_bound(db.zalsa()),
    )
    .collect::<Vec<_>>();
    assert_eq!(entries.len(), 1);
    let third = reusable_key(&db);
    assert_ne!(third.id(), second_id.next_generation().unwrap());
    assert_eq!(key_number(&db, third.to_db(&db)), 2);
}

#[test]
fn bulk_payload_access_preserves_idle_slot_reuse_and_rejects_stale_generations() {
    for drop in [false, true] {
        let mut db = Db::default();
        let setting = Setting::new(&db, 0);
        let first = reusable_key(&db);
        let first_id = first.id();
        assert_eq!(key_number(&db, first.to_db(&db)), 0);
        setting.set_value(&mut db).to(1);
        let revision = current_revision(&db);
        let executions = db.execution_count();
        let mut found = Vec::new();
        db.values_in_memory(drop, true, &["key_number"], &mut |query, count| {
            found.push((query, count));
        });
        assert_eq!(found, [("key_number", 1)]);
        assert_eq!(current_revision(&db), revision);
        assert_eq!(db.execution_count(), executions);

        // Neither counting nor dropping may keep the idle slot alive. Reusing
        // it also exercises pointers retained by the interner under Miri.
        let second = reusable_key(&db);
        let second_id = second.id();
        assert_eq!(second_id, first_id.next_generation().unwrap());
        assert_eq!(key_number(&db, second.to_db(&db)), 1);
        let executions = db.execution_count();
        db.values_in_memory_for_inputs(
            &[first_id, first_id],
            true,
            true,
            &["key_number"],
            &mut |_, _| panic!("the stale ID must not select the replacement"),
        );
        let mut held = 0;
        db.values_in_memory_for_inputs(
            &[second_id, second_id],
            false,
            false,
            &["key_number"],
            &mut |_, count| held += count,
        );
        assert_eq!(held, 1, "duplicate IDs count the resident value once");
        let mut dropped = 0;
        db.values_in_memory_for_inputs(
            &[second_id, second_id],
            true,
            true,
            &["key_number"],
            &mut |_, count| dropped += count,
        );
        assert_eq!(dropped, 1);
        assert_eq!(db.execution_count(), executions);
        assert_eq!(key_number(&db, reusable_key(&db).to_db(&db)), 1);
        assert_eq!(db.execution_count(), executions + 1);
    }
}

#[salsa::tracked(returns(copy))]
fn paired_value(db: &impl Needs, setting: Setting, key: salsa::Detached<Key<'static>, Db>) -> u32 {
    let key = key.to_db(db);

    setting.value(db) + key.n(db)
}

#[test]
fn bulk_payload_access_covers_supertype_leaves_and_generated_argument_keys() {
    let mut db = Db::default();
    let setting = Setting::new(&db, 10);
    let key = Key::new(&db, 7);
    let cell = maker(&db);
    let inputs = [setting.as_id(), key.as_id(), cell.id(), setting.as_id()];
    assert_eq!(mixed_value(&db, MixedKey::Setting(setting)), 10);
    assert_eq!(mixed_value(&db, MixedKey::Key(key)), 7);
    assert_eq!(mixed_value(&db, MixedKey::Cell(cell.to_db(&db))), 1);
    assert_eq!(
        paired_value(
            &db,
            setting,
            salsa::with_session(&db, |session| session.detach(session.adopt(key).unwrap()))
                .unwrap()
        ),
        17
    );
    let executions = db.execution_count();
    let queries = &["mixed_value", "paired_value"];
    let mut found = Vec::new();
    db.values_in_memory(false, false, queries, &mut |query, count| {
        found.push((query, count));
    });
    found.sort_unstable();
    assert_eq!(found, [("mixed_value", 3), ("paired_value", 1)]);
    db.values_in_memory_for_inputs(&[], true, true, queries, &mut |_, _| {
        panic!("an empty selection must not drop anything")
    });
    let mut selected = Vec::new();
    db.values_in_memory_for_inputs(&inputs, true, true, queries, &mut |query, count| {
        selected.push((query, count));
    });
    assert_eq!(selected, [("mixed_value", 3)]);
    found.clear();
    db.values_in_memory(false, true, queries, &mut |query, count| {
        found.push((query, count));
    });
    assert_eq!(
        found,
        [("paired_value", 1)],
        "composite keys are not direct inputs"
    );
    assert_eq!(db.execution_count(), executions);
    let mut dropped = Vec::new();
    db.values_in_memory(true, true, queries, &mut |query, count| {
        dropped.push((query, count));
    });
    assert_eq!(dropped, [("paired_value", 1)]);
    assert_eq!(
        paired_value(
            &db,
            setting,
            salsa::with_session(&db, |session| session
                .detach(session.adopt(Key::new(&db, 7)).unwrap()))
            .unwrap()
        ),
        17
    );
    assert_eq!(db.execution_count(), executions + 1);
}

#[test]
fn bulk_payload_access_does_not_freeze_unverified_tracked_fields() {
    let mut db = Db::default();
    let setting = Setting::new(&db, 1);
    let cell = maker(&db);
    let id = cell.id();
    assert_eq!(persisted_tracked_value(&db, cell.to_db(&db)), 0);
    setting.set_value(&mut db).to(20);
    let executions = db.execution_count();
    for drop in [false, true] {
        let mut held = 0;
        db.values_in_memory(drop, true, &["persisted_tracked_value"], &mut |_, count| {
            held += count;
        });
        assert_eq!(held, 1);
    }
    assert_eq!(db.execution_count(), executions);
    let cell = maker(&db);
    assert_eq!(cell.id(), id);
    assert_eq!(persisted_tracked_value(&db, cell.to_db(&db)), 2);
    assert_eq!(db.execution_count(), executions + 2);
}

#[salsa::tracked(returns(copy))]
fn untracked_value(db: &impl Needs) -> u32 {
    db.report_untracked_read();
    Setting::get(db).value(db)
}

#[salsa::tracked(specify, returns(copy))]
fn assigned_value(_db: &impl Needs, _cell: Cell<'_>) -> u32 {
    panic!("a specified value must remain resident")
}

#[salsa::tracked(returns(copy))]
fn assigned_cell(db: &impl Needs) -> salsa::Detached<Cell<'static>, _> {
    salsa::with_query(db, |query| {
        query.detach(
            query
                .adopt({
                    let cell = Cell::new(db, 1, 0);
                    assigned_value::specify(db, cell, 17);
                    cell
                })
                .unwrap(),
        )
    })
    .unwrap()
}

#[test]
fn bulk_payload_drop_retains_values_that_cannot_be_recomputed() {
    let mut db = Db::default();
    Setting::new(&db, 3);
    assert_eq!(untracked_value(&db), 3);
    assert_eq!(assigned_value(&db, assigned_cell(&db).to_db(&db)), 17);
    let executions = db.execution_count();
    let queries = &["untracked_value", "assigned_value"];
    for drop in [false, true, false] {
        let mut found = Vec::new();
        db.values_in_memory(drop, true, queries, &mut |query, count| {
            found.push((query, count));
        });
        found.sort_unstable();
        assert_eq!(found, [("assigned_value", 1), ("untracked_value", 1)]);
    }
    assert_eq!(untracked_value(&db), 3);
    assert_eq!(assigned_value(&db, assigned_cell(&db).to_db(&db)), 17);
    assert_eq!(db.execution_count(), executions);
}

#[salsa::tracked(persist, returns(copy))]
fn persisted_reusable_number(db: &impl Needs) -> u32 {
    read_reusable_number(db)
}

#[test]
fn closure_verification_retains_idle_dependency_keys_like_ordinary_verification() {
    for by_closure in [false, true] {
        let mut db = Db::default();
        Setting::new(&db, 0);
        assert_eq!(persisted_reusable_number(&db), 0);
        let first_id = reusable_key(&db).id();
        db.synthetic_write(salsa::Durability::LOW);
        if by_closure {
            salsa::PersistenceExt::verify_persisted_memos_by_closure_part(&db, 0, 1);
        } else {
            assert_eq!(persisted_reusable_number(&db), 0);
        }
        let next = ReusableKey::new(&db, ReusableNumber(1));
        assert_ne!(next.as_id(), first_id.next_generation().unwrap());
        assert_eq!(persisted_reusable_number(&db), 0);
    }
}

#[salsa::tracked(returns(copy))]
fn native_double(db: &impl Needs) -> u32 {
    Setting::get(db).value(db) * 2
}

#[salsa::tracked(persist, returns(copy))]
fn persisted_double(db: &impl Needs) -> u32 {
    native_double(db) + 1
}

#[test]
fn closure_verification_can_overlap_query_replacement() {
    let mut db = Db::default();
    let setting = Setting::new(&db, 0);
    assert_eq!(persisted_double(&db), 1);
    for value in 1..=4 {
        setting.set_value(&mut db).to(value);
        let verifier = db.clone();
        let reader = db.clone();
        let start = std::sync::Barrier::new(2);
        std::thread::scope(|scope| {
            let start = &start;
            scope.spawn(move || {
                start.wait();
                salsa::PersistenceExt::verify_persisted_memos_by_closure_part(&verifier, 0, 1);
            });
            scope.spawn(move || {
                start.wait();
                assert_eq!(persisted_double(&reader), value * 2 + 1);
            });
        });
        assert_eq!(persisted_double(&db), value * 2 + 1);
    }
}

#[salsa::tracked(returns(copy))]
fn native_cell_value<'db>(db: &'db impl Needs, cell: Cell<'db>) -> u32 {
    *cell.value(db)
}

#[salsa::tracked(persist, returns(copy))]
fn persisted_cell_value(db: &impl Needs) -> u32 {
    native_cell_value(db, maker(db).to_db(db))
}

#[test]
fn closure_verification_does_not_freeze_unverified_tracked_fields() {
    let mut db = Db::default();
    let setting = Setting::new(&db, 1);
    assert_eq!(persisted_cell_value(&db), 0);
    setting.set_value(&mut db).to(20);
    salsa::PersistenceExt::verify_persisted_memos_by_closure_part(&db, 0, 1);
    assert_eq!(persisted_cell_value(&db), 2);
}

#[salsa::tracked(persist, returns(copy))]
fn persisted_tracked_value<'db>(db: &'db impl Needs, cell: Cell<'db>) -> u32 {
    *cell.value(db)
}

#[test]
fn closure_verification_leaves_tracked_keys_to_their_creators_and_preserves_reuse() {
    let mut db = Db::default();
    let setting = Setting::new(&db, 1);
    assert_eq!(persisted_tracked_value(&db, maker(&db).to_db(&db)), 0);
    let executions = db.execution_count();
    setting.set_value(&mut db).to(2);
    salsa::PersistenceExt::verify_persisted_memos_by_closure_part(&db, 0, 1);
    assert_eq!(
        db.execution_count(),
        executions,
        "the bulk walk runs nothing"
    );
    assert_eq!(persisted_tracked_value(&db, maker(&db).to_db(&db)), 0);
    assert_eq!(
        db.execution_count(),
        executions + 1,
        "only the creator reruns"
    );
    setting.set_value(&mut db).to(20);
    salsa::PersistenceExt::verify_persisted_memos_by_closure_part(&db, 0, 1);
    assert_eq!(persisted_tracked_value(&db, maker(&db).to_db(&db)), 2);
}
