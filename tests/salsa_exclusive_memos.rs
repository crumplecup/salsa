#![cfg(feature = "persistence")]

#[path = "common/process.rs"]
mod process;

use std::sync::{Arc, Mutex};

use salsa::plumbing::{DatabaseKeyIndex, ZalsaDatabase, current_revision};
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
fn payload<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    key: salsa::Branded<'db, 'b, Key<'db>>,
) -> Result<Vec<u32>, salsa::Stopped> {
    let setting = Setting::value_in(Setting::get_in(query).unwrap(), query);
    Ok(vec![setting + *Key::n_in(query.slotted(key), query); 8])
}

#[salsa::tracked(persist, returns(copy))]
fn maker<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
) -> Result<salsa::Detached<Cell<'static>, Db>, salsa::Stopped> {
    let setting = Setting::value_in(Setting::get_in(query).unwrap(), query);
    Ok({
        let made = Cell::new_in(query, 0, setting / 10).slotted().key();
        query.detach(made)
    })
}

#[salsa::tracked(persist, returns(copy))]
fn observed<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
) -> Result<u32, salsa::Stopped> {
    let detached = *maker::in_query(query)?;
    let cell = query.attach::<Cell<'static>>(detached).unwrap();
    Ok(*Cell::value_in(query.slotted(cell), query))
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

impl Db {
    fn open() -> (Self, salsa::Outside<Self>) {
        let executions = Arc::new(Mutex::new(Vec::new()));
        let record = executions.clone();
        let (storage, outside) = Storage::open_with(Executions(record));
        (
            Self {
                storage,
                executions,
            },
            outside,
        )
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

/// As `make`, for a singleton, which there is one of.
macro_rules! make_single {
    ($outside:ident, $db:expr, $input:ident $(, $arg:expr)*) => {{
        let db: &Db = &*$db;
        $outside.session(db, |session| {
            { let made = $input::new_in(session $(, $arg)*).unwrap().key(); session.detach(made) }
        })
        .unwrap()
    }};
}

/// What a query that takes no key gives.
macro_rules! ask {
    ($outside:ident, $db:expr, $query:ident) => {{
        let db: &Db = &*$db;
        $outside
            .session(db, |session| $query::in_session(session).unwrap())
            .unwrap()
    }};
}

fn payload_of(
    outside: &mut salsa::Outside<Db>,
    db: &Db,
    key: salsa::Detached<Key<'static>, Db>,
) -> Vec<u32> {
    outside
        .session(db, |session| {
            payload::in_session(session, session.attach(key).unwrap())
                .unwrap()
                .clone()
        })
        .unwrap()
}

#[test]
fn guard_inspects_idle_keys_without_executing_or_extending_the_revision() {
    let (mut db, mut outside) = Db::open();
    let setting = make_single!(outside, &db, Setting, 1);
    let key = make!(outside, &db, Key, 5);
    assert_eq!(payload_of(&mut outside, &db, key), [6; 8]);
    let memo_key = db.execution_key("payload");
    let verified = current_revision(&db);
    Setting::set_value(&mut outside, setting, &mut db)
        .unwrap()
        .to(2);
    let current = current_revision(&db);
    let executions = db.execution_count();
    {
        let memos = db.zalsa_mut_for_inspection(&mut outside).exclusive_memos();
        let memo = memos.get(memo_key).unwrap();
        assert!(memo.is_verified_at(verified));
        assert!(!memo.is_verified_at(current));
        assert_eq!(memo.tracked_output_ids().count(), 0);
    }
    assert_eq!(current_revision(&db), current);
    assert_eq!(db.execution_count(), executions);
    let key = make!(outside, &db, Key, 5);
    assert_eq!(payload_of(&mut outside, &db, key), [7; 8]);
}

#[test]
fn guard_inspection_keeps_restored_payloads_encoded() {
    const TEST: &str = "guard_inspection_keeps_restored_payloads_encoded";
    process::across_restart(
        TEST,
        || {
            let (mut original, mut outside) = Db::open();
            make_single!(outside, &original, Setting, 1);
            let key = make!(outside, &original, Key, 5);
            assert_eq!(payload_of(&mut outside, &original, key), [6; 8]);
            let memo_key = original.execution_key("payload");
            let saved = rmp_serde::to_vec(&salsa::PersistenceExt::as_serialize(
                &mut original,
                &mut outside,
            ))
            .unwrap();
            (memo_key, saved)
        },
        |(memo_key, saved)| {
            let (mut db, mut outside) = Db::open();
            salsa::PersistenceExt::deserialize(
                &mut db,
                &mut outside,
                &mut rmp_serde::Deserializer::new(saved.as_slice()),
            )
            .unwrap();
            let current = current_revision(&db);
            {
                let memos = db.zalsa_mut_for_inspection(&mut outside).exclusive_memos();
                assert!(memos.get(memo_key).unwrap().is_verified_at(current));
            }
            let mut resident = 0;
            db.values_in_memory(&mut outside, false, true, &["payload"], &mut |_, count| {
                resident += count
            });
            assert_eq!(resident, 0);
            assert_eq!(db.execution_count(), 0);
            let key = make!(outside, &db, Key, 5);
            assert_eq!(payload_of(&mut outside, &db, key), [6; 8]);
            assert_eq!(db.execution_count(), 0);
        },
    );
}

#[test]
fn invalidation_retains_output_identity_but_requires_replay_after_save_and_restore() {
    const TEST: &str =
        "invalidation_retains_output_identity_but_requires_replay_after_save_and_restore";
    process::across_restart(
        TEST,
        || {
            let (mut db, mut outside) = Db::open();
            let setting = make_single!(outside, &db, Setting, 1);
            assert_eq!(ask!(outside, &db, observed), 0);
            let output = ask!(outside, &db, maker).id();
            db.record_memo_layer(&mut outside);
            Setting::set_value(&mut outside, setting, &mut db)
                .unwrap()
                .to(20);
            assert_eq!(ask!(outside, &db, observed), 2);
            ask!(outside, &db, maker);
            let memo_key = db.execution_key("maker");
            Setting::set_value(&mut outside, setting, &mut db)
                .unwrap()
                .to(1);
            let layer = db.end_memo_layer(&mut outside);
            assert!(!layer.is_empty());
            let current = current_revision(&db);
            {
                let memos = db.zalsa_mut_for_inspection(&mut outside).exclusive_memos();
                let memo = memos.get(memo_key).unwrap();
                assert!(!memo.is_verified_at(current));
                assert_eq!(memo.tracked_output_ids().collect::<Vec<_>>(), [output]);
            }
            assert!(
                db.cached_query_keys(&mut outside, &[memo_key.key_index()], &["maker"])
                    .is_empty()
            );
            db.certify_unchanged_memos(&mut outside);
            assert!(
                db.cached_query_keys(&mut outside, &[memo_key.key_index()], &["maker"])
                    .is_empty()
            );

            let saved =
                rmp_serde::to_vec(&salsa::PersistenceExt::as_serialize(&mut db, &mut outside))
                    .unwrap();
            (output, memo_key, saved)
        },
        |(output, memo_key, saved)| {
            let (mut restored, mut outside) = Db::open();
            salsa::PersistenceExt::deserialize(
                &mut restored,
                &mut outside,
                &mut rmp_serde::Deserializer::new(saved.as_slice()),
            )
            .unwrap();
            assert_eq!(restored.execution_count(), 0);
            assert!(
                restored
                    .cached_query_keys(&mut outside, &[memo_key.key_index()], &["maker"])
                    .is_empty()
            );
            assert_eq!(ask!(outside, &restored, observed), 0);
            assert_eq!(ask!(outside, &restored, maker).id(), output);
            assert!(
                restored.execution_count() > 0,
                "the invalidated maker must replay"
            );
        },
    );
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, salsa::Supertype)]
enum MixedKey<'db> {
    Key(Key<'db>),
    Setting(Setting),
    Cell(Cell<'db>),
}

#[salsa::tracked(returns(copy))]
fn mixed_value<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    key: salsa::Branded<'db, 'b, MixedKey<'db>>,
) -> Result<u32, salsa::Stopped> {
    Ok(match MixedKey::split(key, query) {
        MixedKeySplit::Key(key) => *Key::n_in(query.slotted(key), query),
        MixedKeySplit::Setting(setting) => Setting::value_in(query.slotted(setting), query),
        MixedKeySplit::Cell(cell) => *Cell::value_in(query.slotted(cell), query),
    })
}

fn mixed_of(
    outside: &mut salsa::Outside<Db>,
    db: &Db,
    key: salsa::Detached<MixedKey<'static>, Db>,
) -> u32 {
    outside
        .session(db, |session| {
            mixed_value::in_session(session, session.attach(key).unwrap()).unwrap()
        })
        .unwrap()
}

#[test]
fn inspection_covers_each_supertype_leaf_and_rejects_mismatched_memo_keys() {
    let (mut db, mut outside) = Db::open();
    let setting = make_single!(outside, &db, Setting, 10);
    let key = make!(outside, &db, Key, 7);
    let cell = ask!(outside, &db, maker);
    let ids = [key.id(), setting.id(), cell.id()];
    assert_eq!(
        mixed_of(&mut outside, &db, key.widen::<MixedKey<'static>>().any()),
        7
    );
    assert_eq!(
        mixed_of(
            &mut outside,
            &db,
            setting.widen::<MixedKey<'static>>().any()
        ),
        10
    );
    assert_eq!(
        mixed_of(&mut outside, &db, cell.widen::<MixedKey<'static>>().any()),
        1
    );
    payload_of(&mut outside, &db, key);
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
    let mut found = db.memo_keys(&mut outside, &["mixed_value"]);
    found.sort();
    let mut expected = ids;
    expected.sort();
    assert_eq!(found, expected);
    let revision = current_revision(&db);
    {
        let memos = db.zalsa_mut_for_inspection(&mut outside).exclusive_memos();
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
#[derive(Clone, PartialEq, Eq)]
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
fn reusable_key<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
) -> Result<salsa::Detached<ReusableKey<'static>, Db>, salsa::Stopped> {
    let setting = Setting::value_in(Setting::get_in(query).unwrap(), query);
    Ok({
        let made = ReusableKey::new_in(query, ReusableNumber(setting)).key();
        query.detach(made)
    })
}

#[salsa::tracked(returns(copy))]
fn key_number<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    key: salsa::Branded<'db, 'b, ReusableKey<'db>>,
) -> Result<u32, salsa::Stopped> {
    Ok(ReusableKey::number_in(query.slotted(key), query).0)
}

#[salsa::tracked(returns(copy))]
fn read_reusable_number<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
) -> Result<u32, salsa::Stopped> {
    let detached = *reusable_key::in_query(query)?;
    let key = query.attach::<ReusableKey<'static>>(detached).unwrap();
    Ok(*key_number::in_query(query, key)?)
}

/// What `key_number` gives for a key that `reusable_key` gave.
fn key_number_of(
    outside: &mut salsa::Outside<Db>,
    db: &Db,
    key: salsa::Detached<ReusableKey<'static>, Db>,
) -> u32 {
    outside
        .session(db, |session| {
            key_number::in_session(
                session,
                session.attach::<ReusableKey<'static>>(key).unwrap(),
            )
            .unwrap()
        })
        .unwrap()
}

#[test]
fn certification_retains_interned_dependencies_like_ordinary_verification() {
    const TEST: &str = "certification_retains_interned_dependencies_like_ordinary_verification";
    process::each(TEST, &[false, true], |&certify| {
        let (mut db, mut outside) = Db::open();
        make_single!(outside, &db, Setting, 0);
        assert_eq!(ask!(outside, &db, read_reusable_number), 0);
        let first_id = ask!(outside, &db, reusable_key).id();
        db.synthetic_write(&mut outside, salsa::Changeable::LOW);
        if certify {
            let report = db.certify_unchanged_memos(&mut outside);
            assert!(report.certified > 0);
        } else {
            assert_eq!(ask!(outside, &db, read_reusable_number), 0);
        }
        let next = make!(outside, &db, ReusableKey, ReusableNumber(1));
        assert_ne!(next.id(), first_id.next_generation().unwrap());
        assert_eq!(ask!(outside, &db, read_reusable_number), 0);
    });
}

#[test]
fn passive_inspection_preserves_slot_reuse_while_field_enumeration_keeps_slots_alive() {
    let (mut db, mut outside) = Db::open();
    let setting = make_single!(outside, &db, Setting, 0);
    let first = ask!(outside, &db, reusable_key);
    assert_eq!(key_number_of(&mut outside, &db, first), 0);
    let first_id = first.id();
    let old_memo = db.execution_key("key_number");
    Setting::set_value(&mut outside, setting, &mut db)
        .unwrap()
        .to(1);
    assert_eq!(db.memo_keys(&mut outside, &["key_number"]), [first_id]);
    db.certify_unchanged_memos(&mut outside);
    let second = ask!(outside, &db, reusable_key);
    assert_eq!(second.id(), first_id.next_generation().unwrap());
    assert_eq!(key_number_of(&mut outside, &db, second), 1);
    let second_id = second.id();
    {
        let current_memo = db.execution_key("key_number");
        let memos = db.zalsa_mut_for_inspection(&mut outside).exclusive_memos();
        assert!(
            memos.get(old_memo).is_none(),
            "a stale ID cannot expose the replacement's memo"
        );
        assert!(memos.get(current_memo).is_some());
    }

    Setting::set_value(&mut outside, setting, &mut db)
        .unwrap()
        .to(2);
    let entries = salsa::plumbing::interned::IngredientImpl::entries(
        ReusableKey::ingredient_bound(db.zalsa()),
    )
    .collect::<Vec<_>>();
    assert_eq!(entries.len(), 1);
    let third = ask!(outside, &db, reusable_key);
    assert_ne!(third.id(), second_id.next_generation().unwrap());
    assert_eq!(key_number_of(&mut outside, &db, third), 2);
}

#[test]
fn bulk_payload_access_preserves_idle_slot_reuse_and_rejects_stale_generations() {
    const TEST: &str =
        "bulk_payload_access_preserves_idle_slot_reuse_and_rejects_stale_generations";
    process::each(TEST, &[false, true], |&drop| {
        let (mut db, mut outside) = Db::open();
        let setting = make_single!(outside, &db, Setting, 0);
        let first = ask!(outside, &db, reusable_key);
        let first_id = first.id();
        assert_eq!(key_number_of(&mut outside, &db, first), 0);
        Setting::set_value(&mut outside, setting, &mut db)
            .unwrap()
            .to(1);
        let revision = current_revision(&db);
        let executions = db.execution_count();
        let mut found = Vec::new();
        db.values_in_memory(
            &mut outside,
            drop,
            true,
            &["key_number"],
            &mut |query, count| {
                found.push((query, count));
            },
        );
        assert_eq!(found, [("key_number", 1)]);
        assert_eq!(current_revision(&db), revision);
        assert_eq!(db.execution_count(), executions);

        // Neither counting nor dropping may keep the idle slot alive. Reusing
        // it also exercises pointers retained by the interner under Miri.
        let second = ask!(outside, &db, reusable_key);
        let second_id = second.id();
        assert_eq!(second_id, first_id.next_generation().unwrap());
        assert_eq!(key_number_of(&mut outside, &db, second), 1);
        let executions = db.execution_count();
        db.values_in_memory_for_inputs(
            &mut outside,
            &[first_id, first_id],
            true,
            true,
            &["key_number"],
            &mut |_, _| panic!("the stale ID must not select the replacement"),
        );
        let mut held = 0;
        db.values_in_memory_for_inputs(
            &mut outside,
            &[second_id, second_id],
            false,
            false,
            &["key_number"],
            &mut |_, count| held += count,
        );
        assert_eq!(held, 1, "duplicate IDs count the resident value once");
        let mut dropped = 0;
        db.values_in_memory_for_inputs(
            &mut outside,
            &[second_id, second_id],
            true,
            true,
            &["key_number"],
            &mut |_, count| dropped += count,
        );
        assert_eq!(dropped, 1);
        assert_eq!(db.execution_count(), executions);
        assert_eq!(
            {
                let arg = ask!(outside, &db, reusable_key);
                key_number_of(&mut outside, &db, arg)
            },
            1
        );
        assert_eq!(db.execution_count(), executions + 1);
    });
}

#[salsa::tracked(returns(copy))]
fn paired_value<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    setting: salsa::Branded<'db, 'b, Setting>,
    key: salsa::Detached<Key<'static>, Db>,
) -> Result<u32, salsa::Stopped> {
    let key = query.attach::<Key<'static>>(key).unwrap();
    Ok(Setting::value_in(query.slotted(setting), query) + *Key::n_in(query.slotted(key), query))
}

fn paired_of(
    outside: &mut salsa::Outside<Db>,
    db: &Db,
    setting: salsa::Detached<Setting, Db>,
    key: salsa::Detached<Key<'static>, Db>,
) -> u32 {
    outside
        .session(db, |session| {
            paired_value::in_session(session, session.attach(setting).unwrap(), key).unwrap()
        })
        .unwrap()
}

#[test]
fn bulk_payload_access_covers_supertype_leaves_and_generated_argument_keys() {
    let (mut db, mut outside) = Db::open();
    let setting = make_single!(outside, &db, Setting, 10);
    let key = make!(outside, &db, Key, 7);
    let cell = ask!(outside, &db, maker);
    let inputs = [setting.id(), key.id(), cell.id(), setting.id()];
    assert_eq!(
        mixed_of(
            &mut outside,
            &db,
            setting.widen::<MixedKey<'static>>().any()
        ),
        10
    );
    assert_eq!(
        mixed_of(&mut outside, &db, key.widen::<MixedKey<'static>>().any()),
        7
    );
    assert_eq!(
        mixed_of(&mut outside, &db, cell.widen::<MixedKey<'static>>().any()),
        1
    );
    assert_eq!(paired_of(&mut outside, &db, setting, key), 17);
    let executions = db.execution_count();
    let queries = &["mixed_value", "paired_value"];
    let mut found = Vec::new();
    db.values_in_memory(&mut outside, false, false, queries, &mut |query, count| {
        found.push((query, count));
    });
    found.sort_unstable();
    assert_eq!(found, [("mixed_value", 3), ("paired_value", 1)]);
    db.values_in_memory_for_inputs(&mut outside, &[], true, true, queries, &mut |_, _| {
        panic!("an empty selection must not drop anything")
    });
    let mut selected = Vec::new();
    db.values_in_memory_for_inputs(
        &mut outside,
        &inputs,
        true,
        true,
        queries,
        &mut |query, count| {
            selected.push((query, count));
        },
    );
    assert_eq!(selected, [("mixed_value", 3)]);
    found.clear();
    db.values_in_memory(&mut outside, false, true, queries, &mut |query, count| {
        found.push((query, count));
    });
    assert_eq!(
        found,
        [("paired_value", 1)],
        "composite keys are not direct inputs"
    );
    assert_eq!(db.execution_count(), executions);
    let mut dropped = Vec::new();
    db.values_in_memory(&mut outside, true, true, queries, &mut |query, count| {
        dropped.push((query, count));
    });
    assert_eq!(dropped, [("paired_value", 1)]);
    assert_eq!(
        {
            let arg = make!(outside, &db, Key, 7);
            paired_of(&mut outside, &db, setting, arg)
        },
        17
    );
    assert_eq!(db.execution_count(), executions + 1);
}

#[test]
fn bulk_payload_access_does_not_freeze_unverified_tracked_fields() {
    let (mut db, mut outside) = Db::open();
    let setting = make_single!(outside, &db, Setting, 1);
    let cell = ask!(outside, &db, maker);
    let id = cell.id();
    assert_eq!(persisted_tracked_of(&mut outside, &db, cell), 0);
    Setting::set_value(&mut outside, setting, &mut db)
        .unwrap()
        .to(20);
    let executions = db.execution_count();
    for drop in [false, true] {
        let mut held = 0;
        db.values_in_memory(
            &mut outside,
            drop,
            true,
            &["persisted_tracked_value"],
            &mut |_, count| {
                held += count;
            },
        );
        assert_eq!(held, 1);
    }
    assert_eq!(db.execution_count(), executions);
    let cell = ask!(outside, &db, maker);
    assert_eq!(cell.id(), id);
    assert_eq!(persisted_tracked_of(&mut outside, &db, cell), 2);
    assert_eq!(db.execution_count(), executions + 2);
}

#[salsa::tracked(returns(copy))]
fn untracked_value<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
) -> Result<u32, salsa::Stopped> {
    query.report_untracked_read();
    Ok(Setting::value_in(Setting::get_in(query).unwrap(), query))
}

#[salsa::tracked(specify, returns(copy))]
fn assigned_value<'db, 'b>(
    _query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    _cell: salsa::Branded<'db, 'b, Cell<'db>>,
) -> Result<u32, salsa::Stopped> {
    panic!("a specified value must remain resident")
}

#[salsa::tracked(returns(copy))]
fn assigned_cell<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
) -> Result<salsa::Detached<Cell<'static>, Db>, salsa::Stopped> {
    let cell = Cell::new_in(query, 1, 0);
    let cell = assigned_value::specify_in(query, cell, 17);
    Ok(query.detach(cell.key()))
}

fn assigned_of(
    outside: &mut salsa::Outside<Db>,
    db: &Db,
    cell: salsa::Detached<Cell<'static>, Db>,
) -> u32 {
    outside
        .session(db, |session| {
            assigned_value::in_session(session, session.attach::<Cell<'static>>(cell).unwrap())
                .unwrap()
        })
        .unwrap()
}

#[test]
fn bulk_payload_drop_retains_values_that_cannot_be_recomputed() {
    let (mut db, mut outside) = Db::open();
    make_single!(outside, &db, Setting, 3);
    assert_eq!(ask!(outside, &db, untracked_value), 3);
    assert_eq!(
        {
            let arg = ask!(outside, &db, assigned_cell);
            assigned_of(&mut outside, &db, arg)
        },
        17
    );
    let executions = db.execution_count();
    let queries = &["untracked_value", "assigned_value"];
    for drop in [false, true, false] {
        let mut found = Vec::new();
        db.values_in_memory(&mut outside, drop, true, queries, &mut |query, count| {
            found.push((query, count));
        });
        found.sort_unstable();
        assert_eq!(found, [("assigned_value", 1), ("untracked_value", 1)]);
    }
    assert_eq!(ask!(outside, &db, untracked_value), 3);
    assert_eq!(
        {
            let arg = ask!(outside, &db, assigned_cell);
            assigned_of(&mut outside, &db, arg)
        },
        17
    );
    assert_eq!(db.execution_count(), executions);
}

#[salsa::tracked(persist, returns(copy))]
fn persisted_reusable_number<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
) -> Result<u32, salsa::Stopped> {
    Ok(*read_reusable_number::in_query(query)?)
}

#[test]
fn closure_verification_retains_idle_dependency_keys_like_ordinary_verification() {
    const TEST: &str =
        "closure_verification_retains_idle_dependency_keys_like_ordinary_verification";
    process::each(TEST, &[false, true], |&by_closure| {
        let (mut db, mut outside) = Db::open();
        make_single!(outside, &db, Setting, 0);
        assert_eq!(ask!(outside, &db, persisted_reusable_number), 0);
        let first_id = ask!(outside, &db, reusable_key).id();
        db.synthetic_write(&mut outside, salsa::Changeable::LOW);
        if by_closure {
            salsa::PersistenceExt::verify_persisted_memos_by_closure_part(&db, &mut outside, 0, 1);
        } else {
            assert_eq!(ask!(outside, &db, persisted_reusable_number), 0);
        }
        let next = make!(outside, &db, ReusableKey, ReusableNumber(1));
        assert_ne!(next.id(), first_id.next_generation().unwrap());
        assert_eq!(ask!(outside, &db, persisted_reusable_number), 0);
    });
}

#[salsa::tracked(returns(copy))]
fn native_double<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
) -> Result<u32, salsa::Stopped> {
    Ok(Setting::value_in(Setting::get_in(query).unwrap(), query) * 2)
}

#[salsa::tracked(persist, returns(copy))]
fn persisted_double<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
) -> Result<u32, salsa::Stopped> {
    Ok(*native_double::in_query(query)? + 1)
}

#[test]
fn closure_verification_can_overlap_query_replacement() {
    let (mut db, mut outside) = Db::open();
    let setting = make_single!(outside, &db, Setting, 0);
    assert_eq!(ask!(outside, &db, persisted_double), 1);
    for value in 1..=4 {
        Setting::set_value(&mut outside, setting, &mut db)
            .unwrap()
            .to(value);
        let verifier = db.clone();
        let reader = db.clone();
        let mut reader_outside = outside.another();
        let mut verifier_outside = outside.another();
        let start = std::sync::Barrier::new(2);
        std::thread::scope(|scope| {
            let start = &start;
            scope.spawn(move || {
                start.wait();
                salsa::PersistenceExt::verify_persisted_memos_by_closure_part(
                    &verifier,
                    &mut verifier_outside,
                    0,
                    1,
                );
            });
            scope.spawn(move || {
                start.wait();
                assert_eq!(
                    ask!(reader_outside, &reader, persisted_double),
                    value * 2 + 1
                );
            });
        });
        assert_eq!(ask!(outside, &db, persisted_double), value * 2 + 1);
    }
}

#[salsa::tracked(returns(copy))]
fn native_cell_value<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    cell: salsa::Branded<'db, 'b, Cell<'db>>,
) -> Result<u32, salsa::Stopped> {
    Ok(*Cell::value_in(query.slotted(cell), query))
}

#[salsa::tracked(persist, returns(copy))]
fn persisted_cell_value<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
) -> Result<u32, salsa::Stopped> {
    let detached = *maker::in_query(query)?;
    let cell = query.attach::<Cell<'static>>(detached).unwrap();
    Ok(*native_cell_value::in_query(query, cell)?)
}

#[test]
fn closure_verification_does_not_freeze_unverified_tracked_fields() {
    let (mut db, mut outside) = Db::open();
    let setting = make_single!(outside, &db, Setting, 1);
    assert_eq!(ask!(outside, &db, persisted_cell_value), 0);
    Setting::set_value(&mut outside, setting, &mut db)
        .unwrap()
        .to(20);
    salsa::PersistenceExt::verify_persisted_memos_by_closure_part(&db, &mut outside, 0, 1);
    assert_eq!(ask!(outside, &db, persisted_cell_value), 2);
}

#[salsa::tracked(persist, returns(copy))]
fn persisted_tracked_value<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    cell: salsa::Branded<'db, 'b, Cell<'db>>,
) -> Result<u32, salsa::Stopped> {
    Ok(*Cell::value_in(query.slotted(cell), query))
}

fn persisted_tracked_of(
    outside: &mut salsa::Outside<Db>,
    db: &Db,
    cell: salsa::Detached<Cell<'static>, Db>,
) -> u32 {
    outside
        .session(db, |session| {
            persisted_tracked_value::in_session(
                session,
                session.attach::<Cell<'static>>(cell).unwrap(),
            )
            .unwrap()
        })
        .unwrap()
}

#[test]
fn closure_verification_leaves_tracked_keys_to_their_creators_and_preserves_reuse() {
    let (mut db, mut outside) = Db::open();
    let setting = make_single!(outside, &db, Setting, 1);
    assert_eq!(
        {
            let arg = ask!(outside, &db, maker);
            persisted_tracked_of(&mut outside, &db, arg)
        },
        0
    );
    let executions = db.execution_count();
    Setting::set_value(&mut outside, setting, &mut db)
        .unwrap()
        .to(2);
    salsa::PersistenceExt::verify_persisted_memos_by_closure_part(&db, &mut outside, 0, 1);
    assert_eq!(
        db.execution_count(),
        executions,
        "the bulk walk runs nothing"
    );
    assert_eq!(
        {
            let arg = ask!(outside, &db, maker);
            persisted_tracked_of(&mut outside, &db, arg)
        },
        0
    );
    assert_eq!(
        db.execution_count(),
        executions + 1,
        "only the creator reruns"
    );
    Setting::set_value(&mut outside, setting, &mut db)
        .unwrap()
        .to(20);
    salsa::PersistenceExt::verify_persisted_memos_by_closure_part(&db, &mut outside, 0, 1);
    assert_eq!(
        {
            let arg = ask!(outside, &db, maker);
            persisted_tracked_of(&mut outside, &db, arg)
        },
        2
    );
}
