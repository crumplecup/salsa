//! What the dependencies on an ingredient are, said once for the storage.
//!
//! A memo's edge names an ingredient and a key. What checking the edge is depends on what the ingredient is: a query is brought up to date,
//! an input's field says when it changed, an interned value is valid or was reused. That used to be asked of the ingredient at every check
//! of every edge (`is_function`, and the owner of the page of the key for a tracked struct's field), as a visit of the ingredient and a
//! look at the table. Each ingredient says its [`Class`] once, when the storage is made, and the [`Directory`] holds them by index.

use crate::Database;
use crate::ingredient::Ingredient;
use crate::zalsa::IngredientIndex;

/// What the dependencies on an ingredient are.
#[doc(hidden)]
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum Class {
    /// A tracked function: a dependency on it is a dependency on a query, which is brought up to date by being shown valid.
    Query,
    /// A field of an input struct: its record says when it last changed, and a write pushes to it.
    InputField,
    /// A field of a tracked struct: its record says when it last changed, but its creator has to be up to date first.
    TrackedField,
    /// A tracked struct itself.
    TrackedStruct,
    /// An interned struct: valid, or its slot was reused, whatever revision is asked about.
    Interned,
    /// A keyed entry: its record says.
    Keyed,
    /// Anything that no memo's edge names: an input struct, a table of rows, an accumulator.
    Other,
    /// No ingredient: what a number that names none is. It is answered as changed, and never as a revision.
    Absent,
}

impl Class {
    /// Whether a dependency of this class is one on a tracked struct or on a field of one.
    #[inline]
    pub fn is_tracked(self) -> bool {
        matches!(self, Self::TrackedField | Self::TrackedStruct)
    }
}

/// The classes of the ingredients of one storage, by index: made when the storage is, from the ingredients themselves, and the same for as
/// long as the storage is (a restore replaces what the ingredients hold, and not which ingredients there are).
pub(crate) struct Directory(Box<[Class]>);

impl Directory {
    /// Each ingredient of `jars` says its class, and the index it has is where it is put.
    pub(crate) fn of<Db: Database>(jars: &Db::Jars) -> Self {
        use crate::storage_layout::Jars;
        let mut classes = vec![Class::Absent; <Db::Jars as Jars<Db>>::COUNT as usize];
        jars.visit_each(&mut Classify, &mut |said| {
            if let Some((index, class)) = said
                && let Some(place) = classes.get_mut(index.as_u32() as usize)
            {
                *place = class;
            }
        });
        Self(classes.into_boxed_slice())
    }

    #[cfg(feature = "persistence")]
    /// The functions of the storage, in the order of their indices: each is a function because it said so when the storage was made, which is
    /// what makes the index the typed one.
    pub(crate) fn functions(
        &self,
    ) -> impl Iterator<Item = IngredientIndex<crate::zalsa::Function>> + '_ {
        self.0
            .iter()
            .enumerate()
            .filter(|(_, class)| **class == Class::Query)
            .map(|(at, _)| {
                IngredientIndex::of_function_said_by_directory(IngredientIndex::from_stored(
                    at as u32,
                ))
            })
    }

    #[cfg(feature = "persistence")]
    /// The function at `index`, if the ingredient there said it was one: the door from a number to the typed index.
    pub(crate) fn function_at(
        &self,
        index: IngredientIndex,
    ) -> Option<IngredientIndex<crate::zalsa::Function>> {
        (self.class_of(index) == Class::Query)
            .then(|| IngredientIndex::of_function_said_by_directory(index))
    }

    /// The class of the ingredient at `index`: [`Class::Absent`] if this storage has none there.
    #[inline]
    pub(crate) fn class_of(&self, index: IngredientIndex) -> Class {
        self.0
            .get(index.as_u32() as usize)
            .copied()
            .unwrap_or(Class::Absent)
    }
}

/// What an ingredient says it is, with the index it has.
struct Classify;

impl<Db: Database> crate::storage_layout::Visitor<Db> for Classify {
    type Out<'a> = Option<(IngredientIndex, Class)>;

    fn ingredient<'a, I: Ingredient<Db>>(&mut self, ingredient: &'a I) -> Self::Out<'a>
    where
        Self: 'a,
    {
        Some((ingredient.ingredient_index(), ingredient.class()))
    }

    fn absent<'a>(&mut self) -> Self::Out<'a>
    where
        Self: 'a,
    {
        None
    }
}

#[cfg(all(test, feature = "macros", not(shuttle)))]
mod tests {
    use super::*;
    use crate as salsa;
    use crate::zalsa::ZalsaDatabase;

    trait Needs:
        salsa::Database
        + salsa::Has<Source>
        + salsa::Has<Made<'static>>
        + salsa::Has<Name<'static>>
        + salsa::Has<made_of>
    {
    }

    #[salsa::db(jars(Source, Made<'static>, Name<'static>, made_of))]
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

    #[salsa::input]
    struct Source {
        first: u32,
        second: u32,
    }

    #[salsa::tracked]
    struct Made<'db> {
        #[tracked]
        tracked: u32,
        identity: u32,
    }

    #[salsa::interned]
    struct Name<'db> {
        text: String,
    }

    #[salsa::tracked]
    fn made_of<'db, 'b>(
        query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
        source: salsa::Branded<'db, 'b, Source>,
    ) -> Result<u32, salsa::Stopped> {
        Ok(*Source::first_in(query.slotted(source), query))
    }

    /// Every ingredient of a storage says what it is, and the directory has it at the index the ingredient has: the fields of an input
    /// and of a tracked struct are the two kinds of field, and a number that names nothing is absent.
    #[test]
    fn the_directory_has_what_each_ingredient_says_at_the_index_it_has() {
        let (db, _outside) = TestDb::open();
        let zalsa = db.zalsa();
        let said: Vec<(&str, Class)> = zalsa
            .ingredients()
            .map(|ingredient| {
                (
                    ingredient.debug_name(),
                    zalsa.class_of(ingredient.ingredient_index()),
                )
            })
            .collect();
        let count = |class| said.iter().filter(|(_, said)| *said == class).count();
        assert_eq!(count(Class::InputField), 2, "{said:?}");
        assert_eq!(count(Class::TrackedField), 1, "{said:?}");
        assert_eq!(count(Class::TrackedStruct), 1, "{said:?}");
        assert_eq!(count(Class::Interned), 1, "{said:?}");
        assert_eq!(count(Class::Query), 1, "{said:?}");
        assert_eq!(count(Class::Absent), 0, "{said:?}");
        assert_eq!(
            count(Class::Keyed),
            1,
            "every storage has the keyed entries: {said:?}"
        );
        assert_eq!(
            count(Class::Other),
            2,
            "the input struct and the table of rows: {said:?}"
        );
        assert!(
            said.iter()
                .all(|(name, class)| (*class == Class::Query) == name.contains("made_of")),
            "{said:?}"
        );
        assert_eq!(
            zalsa.class_of(IngredientIndex::from_stored(said.len() as u32 + 7)),
            Class::Absent
        );
        assert!(Class::TrackedField.is_tracked());
        assert!(!Class::InputField.is_tracked());
    }
}
