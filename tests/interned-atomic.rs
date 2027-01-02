#![cfg(not(shuttle))]

//! Readers must not see a reusable slot as valid until its old memos have been cleared.

use std::hash::{Hash, Hasher};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use crossbeam_channel::bounded;
use salsa::{Database, Setter};

trait Needs:
    salsa::Database
    + salsa::Identity<Is = TestDb>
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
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

/// A new input of the value.
fn new_input(
    outside: &mut salsa::Outside<TestDb>,
    db: &TestDb,
    value: u32,
) -> salsa::Detached<Input, TestDb> {
    outside
        .session(db, |session| {
            let made = Input::new_in(session, value).key();
            session.detach(made)
        })
        .unwrap()
}

/// What `intern` gives for the input.
fn intern_of(
    outside: &mut salsa::Outside<TestDb>,
    db: &TestDb,
    input: salsa::Detached<Input, TestDb>,
) -> salsa::Detached<Value<'static>, TestDb> {
    outside
        .session(db, |session| {
            intern::in_session(session, session.attach(input).unwrap()).unwrap()
        })
        .unwrap()
}

/// What `payload` gives for the value, and nothing else is read.
fn payload_of(
    outside: &mut salsa::Outside<TestDb>,
    db: &TestDb,
    value: salsa::Detached<Value<'static>, TestDb>,
) {
    outside
        .session(db, |session| {
            payload::in_session(session, session.attach::<Value<'static>>(value).unwrap()).unwrap();
        })
        .unwrap();
}

/// What `shared_payload` gives for the value, as a handle that does not keep it alive.
fn shared_payload_of(
    outside: &mut salsa::Outside<TestDb>,
    db: &TestDb,
    value: salsa::Detached<Value<'static>, TestDb>,
) -> (std::sync::Weak<str>, String) {
    outside
        .session(db, |session| {
            let payload = shared_payload::in_session(
                session,
                session.attach::<Value<'static>>(value).unwrap(),
            )
            .unwrap();
            (Arc::downgrade(payload), payload.to_string())
        })
        .unwrap()
}

#[test]
fn panic_during_memo_cleanup_leaves_slot_reusable() {
    let panic_once = AtomicBool::new(true);
    let (mut db, mut outside) = database(OnDiscard::PanicOnce(panic_once));
    let input = new_input(&mut outside, &db, 0);
    let old = intern_of(&mut outside, &db, input);
    let old_id = old.id();

    // Both memos own the same payload. Whichever callback panics first,
    // unwinding must also drop the memo that hasn't been visited.
    let (old_payload, _) = shared_payload_of(&mut outside, &db, old);
    assert_eq!(old_payload.strong_count(), 2);

    Input::set_value(&mut outside, input, &mut db)
        .unwrap()
        .to(1);
    assert!(catch_unwind(AssertUnwindSafe(|| intern_of(&mut outside, &db, input))).is_err());
    // The memos of the slot are buried, and dropped at the next exclusive boundary, which a write is: the unvisited one is among them.
    Input::set_value(&mut outside, input, &mut db)
        .unwrap()
        .to(1);
    assert_eq!(old_payload.strong_count(), 0);

    let replacement = intern_of(&mut outside, &db, input);
    assert_eq!(replacement.id(), old_id.next_generation().unwrap());
    let value = outside
        .session(&db, |session| {
            let value = session.slotted(session.attach::<Value<'static>>(replacement).unwrap());
            Value::value_in(value, session)
        })
        .unwrap();
    assert_eq!(value, SameShard(1));
    assert_eq!(shared_payload_of(&mut outside, &db, replacement).1, "1");
}

/// The bound on when the value of a discarded memo is dropped, as a contract and not as an accident of the pool.
///
/// The memos of a slot that is reused are buried, and the pool drops what is buried when it is swept, which it is at an exclusive
/// boundary (a write, a retirement): a reader of the same revision can hold a reference into a memo that is displaced, so nothing
/// that is buried is dropped before the reader's borrow has ended, and the boundary is the first moment that the borrow checker can say
/// so. What is asked of it is therefore only an upper bound: **by the end of the first exclusive operation after the discard, the
/// value is dropped, and not kept for a later one.** (How early it is dropped before that is left open, so the test does not ask.)
#[test]
fn a_discarded_value_is_dropped_by_the_first_exclusive_boundary_after_it() {
    let (mut db, mut outside) = database(OnDiscard::PanicOnce(AtomicBool::new(false)));
    let input = new_input(&mut outside, &db, 0);
    let old = intern_of(&mut outside, &db, input);
    let (old_payload, _) = shared_payload_of(&mut outside, &db, old);
    assert_eq!(old_payload.strong_count(), 2, "both memos hold the payload");

    // The write moves the revision on, which makes the slot reusable, and the next intern reuses it and discards the memos.
    Input::set_value(&mut outside, input, &mut db)
        .unwrap()
        .to(1);
    let replacement = intern_of(&mut outside, &db, input);
    assert_ne!(
        replacement.id(),
        old.id(),
        "the slot was reused, so the memos were discarded"
    );

    // The first exclusive operation after the discard: the value is dropped by the end of it.
    Input::set_value(&mut outside, input, &mut db)
        .unwrap()
        .to(2);
    assert_eq!(
        old_payload.strong_count(),
        0,
        "a discarded memo's value outlived the first exclusive boundary after its discard"
    );
}

fn assert_unpublished_during_cleanup(non_reusable: bool) {
    let (entered_send, entered_receive) = bounded(1);
    let (resume_send, resume_receive) = bounded::<()>(0);
    let (mut db, mut outside) = database(OnDiscard::Gate {
        entered: entered_send,
        resume: resume_receive,
    });
    let input = new_input(&mut outside, &db, 0);
    let old = intern_of(&mut outside, &db, input);
    let old_id = old.id();
    payload_of(&mut outside, &db, old);
    Input::set_value(&mut outside, input, &mut db)
        .unwrap()
        .to(1);

    let writer_db = db.clone();
    let mut writer_outside = outside.another();
    let writer = std::thread::spawn(move || {
        let replacement = if non_reusable {
            // Values interned outside queries are non-reusable.
            writer_outside
                .session(&writer_db, |session| {
                    let made = Value::new_in(session, SameShard(1)).key();
                    session.detach(made)
                })
                .unwrap()
        } else {
            intern_of(&mut writer_outside, &writer_db, input)
        };
        let value = writer_outside
            .session(&writer_db, |session| {
                let value = session.slotted(session.attach::<Value<'static>>(replacement).unwrap());
                Value::value_in(value, session)
            })
            .unwrap();
        assert_eq!(value, SameShard(1));
        replacement.id()
    });
    entered_receive
        .recv_timeout(Duration::from_secs(5))
        .expect("writer did not reach memo cleanup");

    let reader_db = db.clone();
    let mut reader_outside = outside.another();
    let (send, receive) = bounded(1);
    let reader = std::thread::spawn(move || {
        // A stale ID returned by a cached query without validating its producer is not let in: the slot is not
        // published until its old memos are cleared.
        let attached = catch_unwind(AssertUnwindSafe(|| {
            reader_outside.session(&reader_db, |session| {
                session.attach::<Value<'static>>(old).is_ok()
            })
        }));
        // It is refused by the door (an `Err`), or by the check of the slot (a panic): it is not let in.
        let refused = !matches!(attached, Ok(Ok(true)));
        send.send(refused).unwrap();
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

fn database(on_discard: OnDiscard) -> (TestDb, salsa::Outside<TestDb>) {
    let (storage, outside) = salsa::Storage::open_with(on_discard);
    (TestDb { storage }, outside)
}

#[salsa::tracked(returns(copy))]
fn intern<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    input: salsa::Branded<'db, 'b, Input>,
) -> Result<salsa::Detached<Value<'static>, TestDb>, salsa::Stopped> {
    let value = Input::value_in(query.slotted(input), query);
    Ok({
        let made = Value::new_in(query, SameShard(value)).key();
        query.detach(made)
    })
}

#[salsa::tracked(returns(ref))]
fn payload<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    value: salsa::Branded<'db, 'b, Value<'db>>,
) -> Result<Arc<str>, salsa::Stopped> {
    Ok(Value::value_in(query.slotted(value), query)
        .0
        .to_string()
        .into())
}

#[salsa::tracked(returns(ref))]
fn shared_payload<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    value: salsa::Branded<'db, 'b, Value<'db>>,
) -> Result<Arc<str>, salsa::Stopped> {
    Ok((*payload::in_query(query, value)?).clone())
}
