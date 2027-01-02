//! Revision-retained access to an initialized interned slot.

use super::{Configuration, IMMORTAL, IngredientImpl, Resolved, Value};
use crate::Database;
use crate::ingredient_cache::Bound;
use crate::{Event, EventKind, Id};

/// Construction validates the exact generation under its shard lock and retains
/// it for the storage's current revision. The database borrow prevents that
/// revision from ending, so the slot cannot be reused while its fields escape.
pub(super) struct ValidatedSlot<'db, C: Configuration> {
    #[cfg_attr(
        not(any(feature = "persistence", feature = "salsa_unstable")),
        allow(dead_code)
    )]
    value: Resolved<'db, C>,
    id: Id,
}

impl<'db, C: Configuration> ValidatedSlot<'db, C> {
    pub fn new<Db: Database>(bound: Bound<'db, IngredientImpl<C>, Db>, id: Id) -> Option<Self> {
        let slot = Self::retain(bound, id, Some(id))?;
        // Retention is established before invoking user-provided event handlers.
        // No shard lock needs to be held while those handlers run.
        bound.zalsa().event(|| {
            Event::new(EventKind::DidValidateInternedValue {
                key: bound.database_key_index(id),
                revision: bound.zalsa().current_revision(),
            })
        });
        Some(slot)
    }

    /// Capture the generation currently occupying an enumerated slot, which the enumeration stands on: it visits the slots of this
    /// ingredient's type in the storage's table, so it is not looked for again. Selection and retention happen under the same lock, so
    /// reuse cannot race between them.
    pub fn current<Db: Database>(
        bound: Bound<'db, IngredientImpl<C>, Db>,
        value: &'db Value<C>,
    ) -> Option<Self> {
        Self::retain_value(bound, value, None)
    }

    fn retain<Db: Database>(
        bound: Bound<'db, IngredientImpl<C>, Db>,
        index: Id,
        expected: Option<Id>,
    ) -> Option<Self> {
        // A slot of the ingredient's own pages is initialized and the ingredient's: nothing else is looked at.
        let value = bound.ingredient().pages.get(index)?;
        Self::retain_value(bound, value, expected)
    }

    /// Validate and retain the generation that occupies `value`, which is of `ingredient`.
    fn retain_value<Db: Database>(
        bound: Bound<'db, IngredientImpl<C>, Db>,
        value: &'db Value<C>,
        expected: Option<Id>,
    ) -> Option<Self> {
        let (ingredient, zalsa) = (bound.ingredient(), bound.zalsa());
        let revision = zalsa.current_revision();
        if C::REVISIONS != IMMORTAL {
            ingredient.revision_queue.record(revision);
        }
        let id = {
            let _shard = ingredient.shards[value.shard as usize].lock();
            let id = value.lru.id.load().erase();
            if expected.is_some_and(|expected| id.erase() != expected) {
                return None;
            }
            // Preserve the maximum stamp used by values interned outside queries.
            let retained = value.lru.last_interned_at.load().max(revision);
            value.lru.last_interned_at.store(retained);
            id
        };
        Some(Self {
            value: Resolved::retained(value),
            id,
        })
    }

    pub fn id(&self) -> Id {
        self.id
    }

    #[cfg(feature = "salsa_unstable")]
    pub fn value(&self) -> &'db Value<C> {
        self.value.value()
    }

    #[cfg(any(feature = "persistence", feature = "salsa_unstable"))]
    pub fn fields(&self) -> &'db C::Fields {
        // Construction retained this exact generation for the current revision, which is what a `Resolved` says.
        self.value.fields()
    }
}

#[cfg(all(test, feature = "persistence"))]
mod tests {
    use super::*;
    use crate as salsa;
    use crate::Setter;
    use crate::plumbing::{AsId, ZalsaDatabase};
    use std::hash::{Hash, Hasher};

    #[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
    struct SameShard(String);

    impl Hash for SameShard {
        fn hash<H: Hasher>(&self, state: &mut H) {
            0u8.hash(state);
        }
    }

    #[salsa::input]
    struct Source {
        text: String,
    }

    #[salsa::interned(persist, revisions = 1)]
    struct Symbol<'db> {
        text: SameShard,
    }

    trait Needs:
        salsa::Database
        + salsa::Identity<Is = TestDb>
        + salsa::Has<Source>
        + salsa::Has<Symbol<'static>>
        + salsa::Has<intern>
    {
    }

    impl Needs for TestDb {}

    #[salsa::tracked]
    fn intern<'db, 'b>(
        query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
        source: salsa::Branded<'db, 'b, Source>,
    ) -> Result<salsa::Detached<Symbol<'static>, TestDb>, salsa::Stopped> {
        let text = Source::text_in(query.slotted(source), query).clone();
        Ok({
            let made = Symbol::new_in(query, SameShard(text)).key();
            query.detach(made)
        })
    }

    /// A source with `text`.
    fn new_source(
        outside: &mut salsa::Outside<TestDb>,
        db: &TestDb,
        text: &str,
    ) -> salsa::Detached<Source, TestDb> {
        outside
            .session(db, |session| {
                let made = Source::new_in(session, text.into()).key();
                session.detach(made)
            })
            .unwrap()
    }

    /// What `intern` gives for `source`.
    fn interned(
        outside: &mut salsa::Outside<TestDb>,
        db: &TestDb,
        source: salsa::Detached<Source, TestDb>,
    ) -> salsa::Detached<Symbol<'static>, TestDb> {
        outside
            .session(db, |session| {
                *intern::in_session(session, session.attach(source).unwrap()).unwrap()
            })
            .unwrap()
    }

    /// The database of these tests.
    #[salsa::db(jars(Source, Symbol<'static>, intern))]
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

    #[test]
    fn retained_fields_survive_concurrent_reuse_pressure() {
        crate::in_execution(|| {
            let (mut db, mut outside) = TestDb::open();
            let source = new_source(&mut outside, &db, "first");
            let id = interned(&mut outside, &db, source).id();
            Source::set_text(&mut outside, source, &mut db)
                .unwrap()
                .to("second".into());
            let writer = db.clone();
            let slot = ValidatedSlot::new(Symbol::ingredient_bound(db.zalsa()), id).unwrap();
            let borrowed = &slot.fields().0.0;
            let next =
                crate::sync::thread::spawn(move || interned(&mut outside, &writer, source).id())
                    .join()
                    .unwrap();
            assert_ne!(next.index(), id.index());
            assert_eq!(borrowed, "first");
            assert_eq!(slot.fields().0.0, "first");
        });
    }

    #[test]
    fn validation_rejects_missing_wrongly_typed_stale_and_future_ids() {
        crate::in_execution(|| {
            let (mut db, mut outside) = TestDb::open();
            let source = new_source(&mut outside, &db, "first");
            let old = interned(&mut outside, &db, source).id();
            Source::set_text(&mut outside, source, &mut db)
                .unwrap()
                .to("second".into());
            let new = interned(&mut outside, &db, source).id();
            assert_eq!(new, old.next_generation().unwrap());
            let ingredient = Symbol::ingredient_bound(db.zalsa());
            for invalid in [
                source.id(),
                old,
                new.next_generation().unwrap(),
                Id::from_bits(u64::from(u32::MAX)),
            ] {
                assert!(ValidatedSlot::new(ingredient, invalid).is_none());
            }
            assert_eq!(
                ValidatedSlot::new(ingredient, new).unwrap().fields().0.0,
                "second"
            );
        });
    }

    #[test]
    fn validation_preserves_the_non_reusable_stamp() {
        crate::in_execution(|| {
            let (db, mut outside) = TestDb::open();
            let symbol = outside
                .session(&db, |session| {
                    let made = Symbol::new_in(session, SameShard("outside a query".into())).key();
                    session.detach(made)
                })
                .unwrap();
            let slot =
                ValidatedSlot::new(Symbol::ingredient_bound(db.zalsa()), symbol.id()).unwrap();
            assert_eq!(
                slot.value.value().lru.last_interned_at.load(),
                crate::Revision::max()
            );
            assert_eq!(slot.fields().0.0, "outside a query");
        });
    }

    #[test]
    #[cfg(feature = "salsa_unstable")]
    fn entries_retain_the_selected_generation_after_the_entry_is_dropped() {
        crate::in_execution(|| {
            let (mut db, mut outside) = TestDb::open();
            let source = new_source(&mut outside, &db, "first");
            let old = interned(&mut outside, &db, source).id();
            Source::set_text(&mut outside, source, &mut db)
                .unwrap()
                .to("second".into());
            let current = interned(&mut outside, &db, source).id();
            assert_eq!(current, old.next_generation().unwrap());
            Source::set_text(&mut outside, source, &mut db)
                .unwrap()
                .to("third".into());
            let writer = db.clone();

            let fields = {
                let entry = IngredientImpl::entries(Symbol::ingredient_bound(db.zalsa()))
                    .find(|entry| entry.key().key_index().index() == current.index())
                    .unwrap();
                assert_eq!(entry.key().key_index(), current);
                assert_eq!(entry.as_struct().as_id(), current);
                entry.fields()
            };
            let next =
                crate::sync::thread::spawn(move || interned(&mut outside, &writer, source).id())
                    .join()
                    .unwrap();
            assert_ne!(next.index(), current.index());
            assert_eq!(fields.0.0, "second");
        });
    }
}
