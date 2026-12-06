#![cfg(all(feature = "persistence", feature = "inventory"))]

//! Run this graph both with and without `accumulator`: observing a persisted
//! computation must preserve the execution counts of its uninstrumented build.

#[cfg(feature = "accumulator")]
use salsa::Accumulator;
use salsa::{Database, Setter, Storage};
use std::sync::{Arc, Mutex};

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

#[cfg(feature = "accumulator")]
#[salsa::accumulator(persist)]
#[derive(serde::Serialize, serde::Deserialize)]
struct Diagnostic(u32);

#[salsa::db]
trait TestDb: Database {
    fn record(&self, name: &'static str);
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
    fn record(&self, name: &'static str) {
        self.executed.lock().unwrap().push(name);
    }
}

#[salsa::tracked(persist, returns(copy))]
fn leaf<'db>(db: &'db dyn TestDb, key: Key<'db>) -> u32 {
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
fn output_leaf<'db>(db: &'db dyn TestDb, scratch: SavedScratch<'db>) -> u32 {
    db.record("output_leaf");
    let n = *scratch.n(db);
    #[cfg(feature = "accumulator")]
    Diagnostic(n + 10).accumulate(db);
    #[cfg(not(feature = "accumulator"))]
    let _ = n;
    0
}

#[salsa::tracked(specify, returns(copy))]
fn specified<'db>(_db: &'db dyn TestDb, _scratch: Scratch<'db>) -> u32 {
    unreachable!("the forwarding query supplies this result")
}

#[salsa::tracked(returns(copy))]
fn forwarding<'db>(db: &'db dyn TestDb, key: Key<'db>) -> u32 {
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
    if *Order::get(db).reversed(db) {
        leaf(db, Key::new(db, 1)) + leaf(db, Key::new(db, 0))
    } else {
        leaf(db, Key::new(db, 0)) + leaf(db, Key::new(db, 1))
    }
}

#[salsa::tracked(persist, returns(copy))]
fn root<'db>(db: &'db dyn TestDb, key: Key<'db>) -> u32 {
    db.record("root");
    // The repeated leaf also checks DAG deduplication in the observed build.
    forwarding(db, key) + leaf(db, Key::new(db, 1))
}

fn roundtrip(db: &mut Db, binary: bool) -> Db {
    let mut restored = Db::default();
    if binary {
        let bytes = rmp_serde::to_vec(&<dyn Database>::as_serialize(db)).unwrap();
        <dyn Database>::deserialize(&mut restored, &mut rmp_serde::Deserializer::new(&bytes[..]))
            .unwrap();
    } else {
        let text = serde_json::to_string(&<dyn Database>::as_serialize(db)).unwrap();
        <dyn Database>::deserialize(
            &mut restored,
            &mut serde_json::Deserializer::from_str(&text),
        )
        .unwrap();
    }
    TestDb::zalsa_register_downcaster(&restored);
    <dyn Database>::init_view_casters(&restored);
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
                    db = roundtrip(&mut db, binary);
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
                db = roundtrip(&mut db, binary);
                read(&db, outputs, &[1, 0]);
                assert!(db.executed.lock().unwrap().is_empty());
            }
        }
    }
}
