//! What is done to the ingredient at a slot of the database.
//!
//! A slot is a place in the database that a query says of itself (`Inputs::slot`), so it is not a number that is looked up and may name
//! nothing: it is one of the variants of the database's ingredients, and what is done is an arm of the dispatch that is generic over the
//! ingredient that the slot is of. There is no ingredient that is absent, and nothing to answer for one. [`IngredientAt`] is what is done
//! to a number from outside, which is where the check is.
//!
//! [`IngredientAt`]: crate::ingredient_at::IngredientAt

use crate::Database;
use crate::ingredient::{Ingredient, OwnZalsa};
use crate::storage_layout::{Absent, Dispatch, HasJars, Jars, SlotOf};
use crate::zalsa::Zalsa;

/// Puts what `from` holds of the ingredient at `slot` in `into`: the round that a query ended in gives what it made to the round it ran
/// under.
pub(crate) fn absorb<Db: Database>(
    zalsa: &Zalsa<Db>,
    slot: SlotOf<Db>,
    from: &mut crate::round::Cells<Db>,
    from_lap: crate::round::Lap,
    into: &crate::round::Round<'_, Db>,
) {
    struct Op<'o, 'p, Db: Database> {
        zalsa: &'o Zalsa<Db>,
        from: &'o mut crate::round::Cells<Db>,
        from_lap: crate::round::Lap,
        into: &'o crate::round::Round<'p, Db>,
    }
    impl<Db: Database> Dispatch<Db> for Op<'_, '_, Db> {
        type Out<'a>
            = ()
        where
            Self: 'a;

        fn ingredient<'a, I: Ingredient<Db>>(self, ingredient: &'a I) -> Self::Out<'a>
        where
            Self: 'a,
        {
            ingredient.absorb(
                OwnZalsa::new(self.zalsa),
                self.from,
                self.from_lap,
                self.into,
            );
        }

        fn absent<'a>(self) -> Self::Out<'a>
        where
            Self: 'a,
        {
            <() as Absent>::absent()
        }
    }
    <<Db as HasJars>::Jars as Jars<Db>>::dispatch(
        zalsa.jars(),
        slot,
        Op {
            zalsa,
            from,
            from_lap,
            into,
        },
    );
}

/// Makes final what the round of `published` holds of the ingredient at `slot`.
pub(crate) fn settle<Db: Database, T: crate::zalsa_local::Top<Db>>(
    zalsa: &Zalsa<Db>,
    slot: SlotOf<Db>,
    published: &mut crate::function::Published<'_, '_, Db, T>,
) {
    struct Op<'o, 'g, 'db, Db: Database, T: crate::zalsa_local::Top<Db>> {
        zalsa: &'o Zalsa<Db>,
        published: &'o mut crate::function::Published<'g, 'db, Db, T>,
    }
    impl<Db: Database, T: crate::zalsa_local::Top<Db>> Dispatch<Db> for Op<'_, '_, '_, Db, T> {
        type Out<'a>
            = ()
        where
            Self: 'a;

        fn ingredient<'a, I: Ingredient<Db>>(self, ingredient: &'a I) -> Self::Out<'a>
        where
            Self: 'a,
        {
            ingredient.settle(OwnZalsa::new(self.zalsa), self.published);
        }

        fn absent<'a>(self) -> Self::Out<'a>
        where
            Self: 'a,
        {
            <() as Absent>::absent()
        }
    }
    <<Db as HasJars>::Jars as Jars<Db>>::dispatch(zalsa.jars(), slot, Op { zalsa, published });
}
