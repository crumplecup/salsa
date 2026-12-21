//! Revision-retained access to an initialized interned slot.

use super::{Configuration, IMMORTAL, IngredientImpl, Value};
use crate::zalsa::Zalsa;
use crate::{Event, EventKind, Id};

/// Construction validates the exact generation under its shard lock and retains
/// it for the storage's current revision. The database borrow prevents that
/// revision from ending, so the slot cannot be reused while its fields escape.
pub(super) struct ValidatedSlot<'db, C: Configuration> {
    #[cfg_attr(
        not(any(feature = "persistence", feature = "salsa_unstable")),
        allow(dead_code)
    )]
    value: &'db Value<C>,
    id: Id,
}

impl<'db, C: Configuration> ValidatedSlot<'db, C> {
    pub fn new(ingredient: &IngredientImpl<C>, zalsa: &'db Zalsa, id: Id) -> Option<Self> {
        let slot = Self::retain(ingredient, zalsa, id, Some(id))?;
        // Retention is established before invoking user-provided event handlers.
        // No shard lock needs to be held while those handlers run.
        zalsa.event(&|| {
            Event::new(EventKind::DidValidateInternedValue {
                key: ingredient.database_key_index(id),
                revision: zalsa.current_revision(),
            })
        });
        Some(slot)
    }

    /// Capture the generation currently occupying an enumerated slot, which the enumeration stands on: it visits the slots of this
    /// ingredient's type in `zalsa`'s table, so it is not looked for again. Selection and retention happen under the same lock, so
    /// reuse cannot race between them.
    pub fn current(
        ingredient: &IngredientImpl<C>,
        zalsa: &'db Zalsa,
        value: &'db Value<C>,
    ) -> Option<Self> {
        zalsa.assert_ingredient(ingredient);
        Self::retain_value(ingredient, zalsa, value, None)
    }

    fn retain(
        ingredient: &IngredientImpl<C>,
        zalsa: &'db Zalsa,
        index: Id,
        expected: Option<Id>,
    ) -> Option<Self> {
        zalsa.assert_ingredient(ingredient);
        if zalsa.table().initialized_ingredient_index(index) != Some(ingredient.ingredient_index) {
            return None;
        }
        let value = zalsa.table().get::<Value<C>>(index);
        Self::retain_value(ingredient, zalsa, value, expected)
    }

    /// Validate and retain the generation that occupies `value`, which is of `ingredient`.
    fn retain_value(
        ingredient: &IngredientImpl<C>,
        zalsa: &'db Zalsa,
        value: &'db Value<C>,
        expected: Option<Id>,
    ) -> Option<Self> {
        let revision = zalsa.current_revision();
        if C::REVISIONS != IMMORTAL {
            ingredient.revision_queue.record(revision);
        }
        let id = {
            let _shard = ingredient.shards[value.shard as usize].lock();
            // SAFETY: The slot belongs to this ingredient, and its shard lock
            // excludes all writes to its incarnation's ID.
            let id = unsafe { *value.lru.id.get() };
            if expected.is_some_and(|expected| id != expected) {
                return None;
            }
            // Preserve the maximum stamp used by values interned outside queries.
            let retained = value.lru.last_interned_at.load().max(revision);
            value.lru.last_interned_at.store(retained);
            id
        };
        Some(Self { value, id })
    }

    pub fn id(&self) -> Id {
        self.id
    }

    #[cfg(feature = "salsa_unstable")]
    pub fn value(&self) -> &'db Value<C> {
        self.value
    }

    #[cfg(any(feature = "persistence", feature = "salsa_unstable"))]
    pub fn fields(&self) -> &'db C::Fields<'db> {
        // SAFETY: Construction retained this exact generation for the current
        // revision. Its shard cannot reuse or mutate its fields until the storage
        // borrow ends. Configuration guarantees lifetime restoration.
        IngredientImpl::<C>::from_internal_data(unsafe { &*self.value.fields.get() })
    }
}

#[cfg(all(test, feature = "persistence"))]
mod tests {
    use super::*;
    use crate as salsa;
    use crate::plumbing::{AsId, ZalsaDatabase};
    use crate::{Database, Setter};
    use std::hash::{Hash, Hasher};

    #[derive(
        Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize, salsa::SalsaValue,
    )]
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

    #[salsa::tracked]
    fn intern(db: &dyn Database, source: Source) -> Symbol<'_> {
        Symbol::new(db, SameShard(source.text(db).clone()))
    }

    #[test]
    fn retained_fields_survive_concurrent_reuse_pressure() {
        crate::in_execution(|| {
            let mut db = crate::DatabaseImpl::default();
            let source = Source::new(&db, "first".into());
            let id = intern(&db, source).as_id();
            source.set_text(&mut db).to("second".into());
            let writer = db.clone();
            let slot = ValidatedSlot::new(Symbol::ingredient(db.zalsa()), db.zalsa(), id).unwrap();
            let borrowed = &slot.fields().0.0;
            let next = crate::sync::thread::spawn(move || intern(&writer, source).as_id())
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
            let mut db = crate::DatabaseImpl::default();
            let source = Source::new(&db, "first".into());
            let old = intern(&db, source).as_id();
            source.set_text(&mut db).to("second".into());
            let new = intern(&db, source).as_id();
            assert_eq!(new, old.next_generation().unwrap());
            let ingredient = Symbol::ingredient(db.zalsa());
            for invalid in [
                source.as_id(),
                old,
                new.next_generation().unwrap(),
                Id::from_bits(u64::from(u32::MAX)),
            ] {
                assert!(ValidatedSlot::new(ingredient, db.zalsa(), invalid).is_none());
            }
            assert_eq!(
                ValidatedSlot::new(ingredient, db.zalsa(), new)
                    .unwrap()
                    .fields()
                    .0
                    .0,
                "second"
            );
        });
    }

    #[test]
    fn validation_rejects_foreign_ingredients_before_retaining_a_slot() {
        crate::in_execution(|| {
            let db = crate::DatabaseImpl::default();
            let source = Source::new(&db, "first".into());
            intern(&db, source);
            let other = crate::DatabaseImpl::default();
            let other_source = Source::new(&other, "other".into());
            let symbol = intern(&other, other_source);
            let fields = symbol.text(&other);
            let rejected = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                ValidatedSlot::new(
                    Symbol::ingredient(db.zalsa()),
                    other.zalsa(),
                    symbol.as_id(),
                )
            }));
            assert!(rejected.is_err());
            assert_eq!(fields.0, "other");
        });
    }

    #[test]
    fn validation_preserves_the_non_reusable_stamp() {
        crate::in_execution(|| {
            let db = crate::DatabaseImpl::default();
            let symbol = Symbol::new(&db, SameShard("outside a query".into()));
            let slot =
                ValidatedSlot::new(Symbol::ingredient(db.zalsa()), db.zalsa(), symbol.as_id())
                    .unwrap();
            assert_eq!(
                slot.value.lru.last_interned_at.load(),
                crate::Revision::max()
            );
            assert_eq!(slot.fields().0.0, "outside a query");
        });
    }

    #[test]
    #[cfg(feature = "salsa_unstable")]
    fn entries_retain_the_selected_generation_after_the_entry_is_dropped() {
        crate::in_execution(|| {
            let mut db = crate::DatabaseImpl::default();
            let source = Source::new(&db, "first".into());
            let old = intern(&db, source).as_id();
            source.set_text(&mut db).to("second".into());
            let current = intern(&db, source).as_id();
            assert_eq!(current, old.next_generation().unwrap());
            source.set_text(&mut db).to("third".into());
            let writer = db.clone();

            let fields = {
                let entry = Symbol::ingredient(db.zalsa())
                    .entries(db.zalsa())
                    .find(|entry| entry.key().key_index().index() == current.index())
                    .unwrap();
                assert_eq!(entry.key().key_index(), current);
                assert_eq!(entry.as_struct().as_id(), current);
                entry.fields()
            };
            let next = crate::sync::thread::spawn(move || intern(&writer, source).as_id())
                .join()
                .unwrap();
            assert_ne!(next.index(), current.index());
            assert_eq!(fields.0.0, "second");
        });
    }

    #[test]
    fn entries_reject_foreign_ingredients_before_enumeration() {
        crate::in_execution(|| {
            let db = crate::DatabaseImpl::default();
            let other = crate::DatabaseImpl::default();
            let symbol = Symbol::new(&other, SameShard("other".into()));
            let fields = symbol.text(&other);
            let rejected = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                // Construction must reject the pairing even if the iterator is never advanced.
                Symbol::ingredient(db.zalsa()).entries(other.zalsa())
            }));
            assert!(rejected.is_err());
            assert_eq!(fields.0, "other");
        });
    }
}
