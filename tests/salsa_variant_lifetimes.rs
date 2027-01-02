#![cfg(feature = "persistence")]

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use salsa::Setter;
use serde::{Deserialize, Serialize, Serializer};

trait Needs:
    salsa::Database + salsa::Identity<Is = TestDb> + salsa::Has<Setting> + salsa::Has<answer>
{
}

#[salsa::db(jars(Setting, answer))]
#[derive(Clone)]
struct TestDb {
    storage: salsa::Storage<Self>,
}

impl TestDb {
    fn open() -> (Self, salsa::Outside<Self>) {
        let (storage, outside) = salsa::Storage::open();
        (Self { storage }, outside)
    }
}

impl salsa::Database for TestDb {}

impl Needs for TestDb {}

static PANIC_IN_CODEC: AtomicBool = AtomicBool::new(false);
static RUNS: AtomicUsize = AtomicUsize::new(0);

#[derive(Clone, PartialEq, Eq, Deserialize)]
#[serde(transparent)]
struct Value(u32);

impl Serialize for Value {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        assert!(
            !PANIC_IN_CODEC.load(Ordering::SeqCst),
            "a dependency codec panicked during variant validation"
        );
        self.0.serialize(serializer)
    }
}

#[salsa::input(persist, singleton)]
struct Setting {
    value: Value,
}

#[salsa::tracked(persist, returns(ref))]
fn answer<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
) -> Result<String, salsa::Stopped> {
    RUNS.fetch_add(1, Ordering::SeqCst);
    Ok(Setting::value_in(Setting::get_in(query).unwrap(), query)
        .0
        .to_string())
}

/// What `answer` gives.
fn answered(outside: &mut salsa::Outside<TestDb>, db: &TestDb) -> String {
    outside
        .session(db, |session| answer::in_session(session).unwrap().clone())
        .unwrap()
}

#[test]
fn a_codec_panic_preserves_retained_variants_for_the_next_attempt() {
    let (mut db, mut outside) = TestDb::open();
    let setting = outside
        .session(&db, |session| {
            let made = Setting::new_in(session, Value(1)).unwrap().key();
            session.detach(made)
        })
        .unwrap();
    assert_eq!(answered(&mut outside, &db), "1");
    salsa::Database::record_memo_layer(&mut db, &mut outside);
    Setting::set_value(&mut outside, setting, &mut db)
        .unwrap()
        .to(Value(2));
    assert_eq!(answered(&mut outside, &db), "2");
    salsa::PersistenceExt::keep_variants(&db, &mut outside);
    Setting::set_value(&mut outside, setting, &mut db)
        .unwrap()
        .to(Value(1));
    drop(salsa::Database::end_memo_layer(&mut db, &mut outside));
    assert_eq!(answered(&mut outside, &db), "1");
    Setting::set_value(&mut outside, setting, &mut db)
        .unwrap()
        .to(Value(2));

    PANIC_IN_CODEC.store(true, Ordering::SeqCst);
    let result =
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| answered(&mut outside, &db)));
    PANIC_IN_CODEC.store(false, Ordering::SeqCst);
    assert!(result.is_err());
    let runs = RUNS.load(Ordering::SeqCst);
    let value = answered(&mut outside, &db);
    assert_eq!(value, "2");
    assert_eq!(
        RUNS.load(Ordering::SeqCst),
        runs,
        "reuse survived unwinding"
    );
    assert_eq!(value, "2", "the published value remains borrowed");
}
