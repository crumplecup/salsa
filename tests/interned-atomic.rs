#![cfg(not(shuttle))]

//! Readers must not see a reusable slot as valid until its old memos have been cleared.

use std::hash::{Hash, Hasher};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use crossbeam_channel::bounded;
use salsa::plumbing::{AsId, FromId};
use salsa::{Database, Setter};

trait Needs:
    salsa::Database
    + salsa::Has<Input>
    + salsa::Has<Value<'static>>
    + salsa::Has<intern>
    + salsa::Has<payload>
    + salsa::Has<shared_payload>
{
}

impl Needs for TestDb {}

#[salsa::db(jars(Input, Value<'static>, intern, payload, shared_payload), events(OnDiscard))]
#[derive(Clone)]
struct TestDb {
    storage: salsa::Storage<Self>,
}

impl Database for TestDb {}

#[salsa::input]
struct Input {
    #[returns(copy)]
    value: u32,
}

#[salsa::interned(revisions = 1)]
struct Value<'db> {
    #[returns(copy)]
    value: SameShard,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, salsa::SalsaValue)]
struct SameShard(u32);

impl Hash for SameShard {
    fn hash<H: Hasher>(&self, state: &mut H) {
        0u8.hash(state);
    }
}

#[test]
fn reuse_publishes_revision_after_memo_cleanup() {
    assert_unpublished_during_cleanup(false);
}

#[test]
fn reuse_publishes_durability_after_memo_cleanup() {
    assert_unpublished_during_cleanup(true);
}

#[test]
fn panic_during_memo_cleanup_leaves_slot_reusable() {
    let panic_once = AtomicBool::new(true);
    let mut db = database(OnDiscard::PanicOnce(panic_once));
    let input = Input::new(&db, 0);
    let old = intern(&db, input);
    let old_id = old.id();
    // Both memos own the same payload. Whichever callback panics first,
    // unwinding must also drop the memo that hasn't been visited.
    let old_payload = Arc::downgrade(shared_payload(&db, old.to_db(&db)));
    assert_eq!(old_payload.strong_count(), 2);
    input.set_value(&mut db).to(1);

    assert!(catch_unwind(AssertUnwindSafe(|| intern(&db, input))).is_err());
    assert_eq!(old_payload.strong_count(), 0);

    let replacement = intern(&db, input);
    assert_eq!(replacement.id(), old_id.next_generation().unwrap());
    assert_eq!(replacement.to_db(&db).value(&db), SameShard(1));
    assert_eq!(shared_payload(&db, replacement.to_db(&db)).as_ref(), "1");
}

fn assert_unpublished_during_cleanup(non_reusable: bool) {
    let (entered_send, entered_receive) = bounded(1);
    let (resume_send, resume_receive) = bounded::<()>(0);
    let mut db = database(OnDiscard::Gate {
        entered: entered_send,
        resume: resume_receive,
    });
    let input = Input::new(&db, 0);
    let old = intern(&db, input);
    let old_id = old.id();
    payload(&db, old.to_db(&db));
    input.set_value(&mut db).to(1);

    let writer_db = db.clone();
    let writer = std::thread::spawn(move || {
        let replacement = if non_reusable {
            // Values interned outside queries are non-reusable.
            Value::new(&writer_db, SameShard(1))
        } else {
            intern(&writer_db, input).to_db(&writer_db)
        };
        assert_eq!(replacement.value(&writer_db), SameShard(1));
        replacement.as_id()
    });

    entered_receive
        .recv_timeout(Duration::from_secs(5))
        .expect("writer did not reach memo cleanup");
    let reader_db = db.clone();
    let (send, receive) = bounded(1);
    let reader = std::thread::spawn(move || {
        // Simulate a stale ID returned by a cached query without validating its producer.
        let stale = Value::from_id(old_id);
        let result = catch_unwind(AssertUnwindSafe(|| stale.value(&reader_db)));
        send.send(result.is_err()).unwrap();
    });

    // The reader must reject the slot even while the writer holds its shard lock. Release
    // the writer on timeout too, so a regression to locking fails instead of deadlocking.
    let rejected = receive.recv_timeout(Duration::from_secs(5));
    drop(resume_send);
    reader.join().unwrap();
    let new_id = writer.join().unwrap();

    assert!(rejected.expect("reader waited for the shard lock"));
    assert_eq!(new_id, old_id.next_generation().unwrap());
}

/// What the database does when a value is discarded.
enum OnDiscard {
    /// Panics the first time.
    PanicOnce(AtomicBool),
    /// Says that it was reached, and waits to be let go.
    Gate {
        entered: crossbeam_channel::Sender<()>,
        resume: crossbeam_channel::Receiver<()>,
    },
}

impl<Db> salsa::EventSink<Db> for OnDiscard {
    fn event(&self, _zalsa: &salsa::plumbing::Zalsa<Db>, event: salsa::Event)
    where
        Db: Database,
    {
        if !matches!(event.kind, salsa::EventKind::DidDiscard { .. }) {
            return;
        }
        match self {
            OnDiscard::PanicOnce(once) => {
                if once.swap(false, Ordering::Relaxed) {
                    panic!("memo cleanup panic");
                }
            }
            OnDiscard::Gate { entered, resume } => {
                let _ = entered.send(());
                // Dropping the sender also releases a writer that arrives after the test times out.
                let _ = resume.recv();
            }
        }
    }
}

fn database(on_discard: OnDiscard) -> TestDb {
    TestDb {
        storage: salsa::Storage::new(on_discard),
    }
}

#[salsa::tracked(returns(copy))]
fn intern(db: &impl Needs, input: Input) -> salsa::Detached<Value<'static>, _> {
    salsa::with_query(db, |query| {
        query.detach(
            query
                .adopt({ Value::new(db, SameShard(input.value(db))) })
                .unwrap(),
        )
    })
    .unwrap()
}

#[salsa::tracked(returns(ref))]
fn payload<'db>(db: &'db impl Needs, value: Value<'db>) -> Arc<str> {
    value.value(db).0.to_string().into()
}

#[salsa::tracked(returns(ref))]
fn shared_payload<'db>(db: &'db impl Needs, value: Value<'db>) -> Arc<str> {
    Arc::clone(payload(db, value))
}
