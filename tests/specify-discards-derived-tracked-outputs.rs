use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use salsa::{Database, EventKind, Setter, Storage};

trait Needs:
    salsa::Database
    + salsa::Identity<Is = EventDatabase>
    + salsa::Has<Owner<'static>>
    + salsa::Has<Input>
    + salsa::Has<Child<'static>>
    + salsa::Has<overridable>
    + salsa::Has<specify_over_derived_memo>
{
}

impl Needs for EventDatabase {}

#[salsa::db(jars(Owner<'static>, Input, Child<'static>, overridable, specify_over_derived_memo), events(Discards))]
struct EventDatabase {
    storage: Storage<Self>,
    will_discard: Arc<AtomicUsize>,
    did_discard: Arc<AtomicUsize>,
}

/// Counts the discards of stale outputs.
struct Discards {
    will: Arc<AtomicUsize>,
    did: Arc<AtomicUsize>,
}

impl<Db> salsa::EventSink<Db> for Discards {
    fn event(&self, _zalsa: &salsa::plumbing::Zalsa<Db>, event: salsa::Event)
    where
        Db: Database,
    {
        match event.kind {
            EventKind::WillDiscardStaleOutput { .. } => {
                self.will.fetch_add(1, Ordering::Relaxed);
            }
            EventKind::DidDiscard { .. } => {
                self.did.fetch_add(1, Ordering::Relaxed);
            }
            _ => {}
        }
    }
}

impl EventDatabase {
    fn open() -> (Self, salsa::Outside<Self>) {
        let will_discard = Arc::new(AtomicUsize::new(0));
        let did_discard = Arc::new(AtomicUsize::new(0));
        let (storage, outside) = Storage::open_with(Discards {
            will: Arc::clone(&will_discard),
            did: Arc::clone(&did_discard),
        });
        (
            Self {
                storage,
                will_discard,
                did_discard,
            },
            outside,
        )
    }
}

impl Database for EventDatabase {}

#[salsa::tracked]
struct Owner<'db> {
    #[returns(copy)]
    value: u32,
}

#[salsa::input]
struct Input {
    #[returns(copy)]
    specify: bool,
}

#[salsa::tracked]
struct Child<'db> {
    #[returns(copy)]
    value: u32,
}

#[salsa::tracked(returns(copy), specify)]
fn overridable<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    owner: salsa::Branded<'db, 'b, Owner<'db>>,
) -> Result<salsa::Detached<Child<'static>, EventDatabase>, salsa::Stopped> {
    let value = Owner::value_in(query.slotted(owner), query);
    Ok({
        let made = Child::new_in(query, value + 10).slotted().key();
        query.detach(made)
    })
}

#[salsa::tracked(returns(copy))]
fn specify_over_derived_memo<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    input: salsa::Branded<'db, 'b, Input>,
) -> Result<salsa::Detached<Child<'static>, EventDatabase>, salsa::Stopped> {
    let owner = Owner::new_in(query, 1);
    Ok(if Input::specify_in(query.slotted(input), query) {
        let replacement = Child::new_in(query, 99);
        let replacement = query.detach(replacement.slotted().key());
        overridable::specify_in(query, owner, replacement);
        replacement
    } else {
        *overridable::in_query(query, owner.slotted().key())?
    })
}

#[test]
fn specify_discards_tracked_outputs_of_derived_memo() {
    let (mut db, mut outside) = EventDatabase::open();
    let input = outside
        .session(&db, |session| {
            let made = Input::new_in(session, false).key();
            session.detach(made)
        })
        .unwrap();
    let value = |outside: &mut salsa::Outside<EventDatabase>, db: &EventDatabase| {
        outside
            .session(db, |session| {
                let child =
                    specify_over_derived_memo::in_session(session, session.attach(input).unwrap())
                        .unwrap();
                let child = session.slotted(session.attach::<Child<'static>>(child).unwrap());
                Child::value_in(child, session)
            })
            .unwrap()
    };

    assert_eq!(value(&mut outside, &db), 11);
    assert_eq!(db.will_discard.load(Ordering::Relaxed), 0);
    assert_eq!(db.did_discard.load(Ordering::Relaxed), 0);

    Input::set_specify(&mut outside, input, &mut db)
        .unwrap()
        .to(true);

    assert_eq!(value(&mut outside, &db), 99);
    assert_eq!(db.will_discard.load(Ordering::Relaxed), 1);
    assert_eq!(db.did_discard.load(Ordering::Relaxed), 1);
}
