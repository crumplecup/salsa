use std::marker::PhantomData;

use crate::id::Tagged;
use crate::input::{Configuration, Writable, Written};
use crate::salsa_struct::SalsaStructInDb;
use crate::zalsa::CurrentRevision;
use crate::{Detached, Durability, Id, Runtime};

/// What names the input to be set, `S`, of the database `Is`: the key that a session detached, which says so.
pub trait SetterKey<S: Tagged, Is> {
    /// The tag of the slot it names.
    fn setter_tag(self) -> Id<S::Kind>;
}

impl<S, Is, B> SetterKey<S, Is> for Detached<S, Is, B>
where
    S: SalsaStructInDb + Tagged<Kind = <S as SalsaStructInDb>::Shape>,
{
    #[inline]
    fn setter_tag(self) -> Id<S::Kind> {
        self.tag()
    }
}

/// Setter for a field of an input: a field that can change, since the one that never changes is refused where the setter is asked for.
pub trait Setter: Sized {
    type FieldTy;

    /// Sets the durability that the field will have after this write.
    ///
    /// Setting the durability to [`Durability::NEVER_CHANGE`] is allowed, but
    /// the field cannot be changed again afterward: asking for its setter is refused as [`NeverChanges`](crate::NeverChanges).
    fn with_durability(self, durability: Durability) -> Self;

    /// Sets the field to `value`, and says what the write did, which includes the value it replaced.
    fn to(self, value: Self::FieldTy) -> Written<Self::FieldTy>;
}

#[must_use]
pub struct SetterImpl<'setter, C: Configuration, S, F> {
    runtime: &'setter mut Runtime,
    now: CurrentRevision,
    writable: Writable<'setter, C>,
    durability: Option<Durability>,
    setter: S,
    phantom: PhantomData<fn(F)>,
}

impl<'setter, C, S, F> SetterImpl<'setter, C, S, F>
where
    C: Configuration,
    S: FnOnce(&mut C::Fields, F) -> F,
{
    pub fn new(
        runtime: &'setter mut Runtime,
        now: CurrentRevision,
        writable: Writable<'setter, C>,
        setter: S,
    ) -> Self {
        SetterImpl {
            runtime,
            now,
            writable,
            durability: None,
            setter,
            phantom: PhantomData,
        }
    }
}

impl<C, S, F> Setter for SetterImpl<'_, C, S, F>
where
    C: Configuration,
    S: FnOnce(&mut C::Fields, F) -> F,
{
    type FieldTy = F;

    fn with_durability(mut self, durability: Durability) -> Self {
        self.durability = Some(durability);
        self
    }

    fn to(self, value: F) -> Written<F> {
        let Self {
            runtime,
            now,
            writable,
            durability,
            setter,
            phantom: _,
        } = self;

        writable.write(runtime, now, durability, |tuple| setter(tuple, value))
    }
}
