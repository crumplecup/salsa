use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use salsa::{Database, EventKind, Setter, Storage};

trait Needs:
    salsa::Database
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

impl Default for EventDatabase {
    fn default() -> Self {
        let will_discard = Arc::new(AtomicUsize::new(0));
        let did_discard = Arc::new(AtomicUsize::new(0));
        Self {
            storage: Storage::new(Discards {
                will: Arc::clone(&will_discard),
                did: Arc::clone(&did_discard),
            }),
            will_discard,
            did_discard,
        }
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
fn overridable<'db>(db: &'db impl Needs, owner: Owner<'db>) -> salsa::Detached<Child<'static>, _> {
    salsa::with_query(db, |query| {
        query.detach(
            query
                .adopt({ Child::new(db, owner.value(db) + 10) })
                .unwrap(),
        )
    })
    .unwrap()
}

#[salsa::tracked(returns(copy))]
fn specify_over_derived_memo(db: &impl Needs, input: Input) -> salsa::Detached<Child<'static>, _> {
    salsa::with_query(db, |query| {
        query.detach(
            query
                .adopt({
                    let owner = Owner::new(db, 1);
                    if input.specify(db) {
                        let replacement = Child::new(db, 99);
                        overridable::specify(
                            db,
                            owner,
                            query.detach(query.adopt(replacement).unwrap()),
                        );
                        replacement
                    } else {
                        overridable(db, owner).to_db(db)
                    }
                })
                .unwrap(),
        )
    })
    .unwrap()
}

#[test]
fn specify_discards_tracked_outputs_of_derived_memo() {
    let mut db = EventDatabase::default();
    let input = Input::new(&db, false);

    assert_eq!(
        specify_over_derived_memo(&db, input).to_db(&db).value(&db),
        11
    );
    assert_eq!(db.will_discard.load(Ordering::Relaxed), 0);
    assert_eq!(db.did_discard.load(Ordering::Relaxed), 0);

    input.set_specify(&mut db).to(true);

    assert_eq!(
        specify_over_derived_memo(&db, input).to_db(&db).value(&db),
        99
    );
    assert_eq!(db.will_discard.load(Ordering::Relaxed), 1);
    assert_eq!(db.did_discard.load(Ordering::Relaxed), 1);
}
