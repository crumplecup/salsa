//! A query that attaches a link it holds depends on the slot the link names. What it made from the slot is verified by retaining the
//! slot again, and made again if the slot was reused: it is not kept as an answer about a value that is no longer there.

use salsa::Setter;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

#[derive(Clone, Debug, PartialEq, Eq)]
struct SameShard(u32);
impl std::hash::Hash for SameShard {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        state.write_u8(0);
    }
}

#[salsa::input]
struct Input {
    #[returns(copy)]
    value: u32,
}

#[salsa::interned(revisions = 1)]
struct Value<'db> {
    value: SameShard,
}

trait Needs:
    salsa::Database
    + salsa::Identity<Is = GcDb>
    + salsa::Has<Input>
    + salsa::Has<Value<'static>>
    + salsa::Has<make_link>
    + salsa::Has<read_link>
{
}

static LINK: Mutex<Option<salsa::Detached<Value<'static>, GcDb>>> = Mutex::new(None);
static RUNS: AtomicUsize = AtomicUsize::new(0);

/// Interns inside a query, which is what makes a value that can be reused.
#[salsa::tracked(returns(copy))]
fn make_link<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    input: salsa::Branded<'db, 'b, Input>,
) -> Result<salsa::Detached<Value<'static>, GcDb>, salsa::Stopped> {
    let value = Input::value_in(query.slotted(input), query);
    Ok({
        let made = Value::new_in(query, SameShard(value)).key();
        query.detach(made)
    })
}

#[salsa::tracked(returns(copy))]
fn read_link<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    input: salsa::Branded<'db, 'b, Input>,
) -> Result<Option<u32>, salsa::Stopped> {
    let _ = Input::value_in(query.slotted(input), query);
    RUNS.fetch_add(1, Ordering::SeqCst);
    let Some(link) = *LINK.lock().unwrap() else {
        return Ok(None);
    };
    let Ok(link) = query.attach::<Value<'_>>(link) else {
        return Ok(None);
    };
    let slot = query.slotted(link);
    Ok(Some(Value::value_in(slot, query).0))
}

#[salsa::db(jars(Input, Value<'static>, make_link, read_link))]
#[derive(Clone)]
struct GcDb {
    storage: salsa::Storage<Self>,
}

impl GcDb {
    fn open() -> (Self, salsa::Outside<Self>) {
        let (storage, outside) = salsa::Storage::open();
        (Self { storage }, outside)
    }
}
impl salsa::Database for GcDb {}
impl Needs for GcDb {}

#[test]
fn a_result_made_from_an_attached_link_is_made_again_when_its_slot_is_reused() {
    let (mut db, mut outside) = GcDb::open();
    let (made, other) = outside
        .session(&db, |session| {
            (
                {
                    let made = Input::new_in(session, 7).key();
                    session.detach(made)
                },
                {
                    let made = Input::new_in(session, 0).key();
                    session.detach(made)
                },
            )
        })
        .unwrap();
    let link = outside
        .session(&db, |session| {
            make_link::in_session(session, session.attach(made).unwrap()).unwrap()
        })
        .unwrap();
    *LINK.lock().unwrap() = Some(link);
    let read = |outside: &mut salsa::Outside<GcDb>, db: &GcDb| {
        outside
            .session(db, |session| {
                read_link::in_session(session, session.attach(other).unwrap()).unwrap()
            })
            .unwrap()
    };
    assert_eq!(read(&mut outside, &db), Some(7));
    let runs = RUNS.load(Ordering::SeqCst);

    // A revision that does not touch what the query read, in which the query is read before another value is interned: verifying it
    // retains the slot of the link, so the slot is not reused, and the query does not run.
    Input::set_value(&mut outside, made, &mut db).unwrap().to(8);
    assert_eq!(read(&mut outside, &db), Some(7));
    assert_eq!(RUNS.load(Ordering::SeqCst), runs, "nothing it read changed");
    outside
        .session(&db, |session| {
            make_link::in_session(session, session.attach(made).unwrap()).unwrap();
        })
        .unwrap();

    // Revisions in which another value is interned and the query is not read: the slot of the link is reused, and what the query made
    // of it is not there.
    for value in 9..30 {
        Input::set_value(&mut outside, made, &mut db)
            .unwrap()
            .to(value);
        outside
            .session(&db, |session| {
                make_link::in_session(session, session.attach(made).unwrap()).unwrap();
            })
            .unwrap();
    }
    let reused = outside
        .session(&db, |session| session.attach::<Value<'_>>(link).is_err())
        .unwrap();
    assert!(reused, "the slot of the link was reused");
    assert_eq!(
        read(&mut outside, &db),
        None,
        "what was made from it is made again"
    );
    assert!(RUNS.load(Ordering::SeqCst) > runs);
}
