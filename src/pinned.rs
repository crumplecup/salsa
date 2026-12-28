//! A link held by a value that keeps the slot it names from being reused.
//!
//! A [`Detached`](crate::Detached) is only as live as what retains it, and a value that holds one in a field is not that: the slot it
//! names can be reused after the value was made. A [`Pinned`] is the link a value holds under a pin. The slot has a count of the values
//! that hold a pin on it, a slot with any is not reused, and the count goes down where the value that holds the pin is dropped. So a
//! value that is retained has the slots its `Pinned` fields name retained too, and a link read out of it is opened with nothing looked at
//! ([`Session::open_pinned`](crate::Session::open_pinned)).
//!
//! It is made by one thing: [`Lookup::into_owned`] of a [`Pinning`], which is made from a [`Slotted`] (the proof that the slot is retained
//! now) and takes the pin as the slot is given to the value, which happens once, when the value is made and not when it is found again.
//! It is neither `Clone` nor `Copy`, so it is read by reference out of the value that holds it, and whoever has the reference has the
//! value, which is retained as long. A pin that is not given back would leave the slot unreused for good, so a `Pinned` is only a field
//! written exactly `Pinned<..>` (any other way is refused: see [`Unpinned`]).

use std::fmt;
use std::hash::{Hash, Hasher};
use std::marker::{PhantomData, PhantomPinned};

use crate::Database;
use crate::id::Id;
use crate::interned::{HashEqLike, Lookup};
use crate::salsa_struct::{Detachable, ResolveIn, SalsaStructInDb, SlotStruct};
use crate::session::{Detached, Slotted};
use crate::storage_layout::HasJars;
use crate::zalsa::Zalsa;

/// The link a value holds to a slot it keeps from being reused: see the [module](self).
pub struct Pinned<D: SalsaStructInDb, Db> {
    id: Id<D::Shape>,
    _of: PhantomData<fn() -> (D, Db)>,
    /// Makes the type `!Unpin`, which every type that holds one is too: see [`Unpinned`].
    _held: PhantomPinned,
}

impl<D: SalsaStructInDb, Db> Pinned<D, Db> {
    /// The id, for a link that is kept as a number: it is not a proof, which the reference to the `Pinned` is.
    pub fn id(&self) -> Id {
        self.id.erase()
    }

    /// The link as one that can be kept anywhere: it is only as live as the other things that retain it.
    pub fn detached(&self) -> Detached<D, Db> {
        Detached::of_id(self.id)
    }

    /// The id as the tag of its slot, for the code that the macros write and the door that opens it.
    #[doc(hidden)]
    pub fn tag(&self) -> Id<D::Shape> {
        self.id
    }
}

/// A pinned link is saved as its id: only the link of a struct that is saved itself is saved (`D: Serialize` is the struct's own proof that
/// it is), so a file that holds a pin holds the slot it is on.
#[cfg(feature = "persistence")]
impl<D: serde::Serialize + SalsaStructInDb, Db> serde::Serialize for Pinned<D, Db> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.id.erase().serialize(serializer)
    }
}

/// A pinned link is restored as the id it was saved as, and takes its pin once everything is restored (`Zalsa::restore_pins`): the slot it
/// names may not be restored yet, and the count is the number of the links that hold it, which is only known then.
#[cfg(feature = "persistence")]
impl<'de, D: serde::Deserialize<'de> + SalsaStructInDb, Db> serde::Deserialize<'de>
    for Pinned<D, Db>
{
    fn deserialize<De: serde::Deserializer<'de>>(deserializer: De) -> Result<Self, De::Error> {
        let id = <Id as serde::Deserialize>::deserialize(deserializer)?;
        let Some(evidence) = crate::Restoring::current() else {
            return Err(<De::Error as serde::de::Error>::custom(
                "a pinned link is read only as part of a restored value",
            ));
        };
        crate::restoring::note_pinned(id);
        Ok(Self {
            id: Id::of_restored(id, evidence),
            _of: PhantomData,
            _held: PhantomPinned,
        })
    }
}

impl<D: SalsaStructInDb, Db> PartialEq for Pinned<D, Db> {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
    }
}

impl<D: SalsaStructInDb, Db> Eq for Pinned<D, Db> {}

impl<D: SalsaStructInDb, Db> Hash for Pinned<D, Db> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.id.hash(state);
    }
}

impl<D: SalsaStructInDb, Db> fmt::Debug for Pinned<D, Db> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("Pinned").field(&self.id).finish()
    }
}

/// A slot that is to be pinned by the value it is given to: made from the [`Slotted`] that proves the slot is retained, and `'s` is how
/// long. The pin is taken where the value that holds it is made (`Lookup::into_owned`), not where this is made, so a value that is found
/// again and not made takes none.
pub struct Pinning<'s, S: SlotStruct, Db> {
    id: Id<S::Shape>,
    resolved: S::Resolved<'s>,
    _of: PhantomData<fn() -> Db>,
}

impl<'s, S: SlotStruct, Db> Pinning<'s, S, Db> {
    /// The slot that `slotted` found, to be pinned. Refused to compile for a kind whose slots are not reused, which a pin holds nothing of.
    #[doc(hidden)]
    pub fn new(slotted: Slotted<'s, '_, S>) -> Self {
        const {
            assert!(
                S::PINNABLE,
                "only a struct whose slots are reused is pinned"
            )
        };
        Self {
            id: slotted.key().tag(),
            resolved: slotted.resolved(),
            _of: PhantomData,
        }
    }
}

impl<S: SlotStruct, Db> Hash for Pinning<'_, S, Db> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.id.hash(state);
    }
}

impl<'s, S: SlotStruct + Detachable, Db> Lookup<Pinned<S::Static, Db>> for Pinning<'s, S, Db> {
    fn into_owned(self) -> Pinned<S::Static, Db> {
        S::pin(self.resolved);
        Pinned {
            id: self.id,
            _of: PhantomData,
            _held: PhantomPinned,
        }
    }
}

impl<S: SlotStruct + Detachable, Db> HashEqLike<Pinning<'_, S, Db>> for Pinned<S::Static, Db> {
    fn eq(&self, data: &Pinning<'_, S, Db>) -> bool {
        self.id == data.id
    }
}

/// A type that holds no [`Pinned`]. The macro of an interned struct finds the fields to give a pin back from by their spelling (a field
/// written exactly `Pinned<..>`), so a `Pinned` held any other way (through an alias, inside an `Option`, a tuple, a `Vec` or a struct) would
/// keep its pin for good. A `Pinned` is `!Unpin`, and so is every type that holds one but a pointer to it (`Box`, `Arc`: those are `Unpin`
/// whatever they point to, so a `Pinned` behind one is not caught), and the macro asks that every other field is `Unpinned`, at the span of that field's type.
#[doc(hidden)]
pub trait Unpinned {}

impl<T: Unpin + ?Sized> Unpinned for T {}

/// Gives back the pin that a field holds, where the value that holds it is dropped from a slot that is reused: for a database of the
/// identity the `Pinned` names, which has the struct it names.
#[doc(hidden)]
pub trait ReleaseIn<Z: HasJars> {
    fn release(&self, zalsa: &Zalsa<Z>);
}

impl<D, Is, Z> ReleaseIn<Z> for Pinned<D, Is>
where
    D: SalsaStructInDb + ResolveIn<Z>,
    Z: Database + crate::Identity<Is = Is>,
{
    #[inline(always)]
    fn release(&self, zalsa: &Zalsa<Z>) {
        D::unpin(zalsa, self.id);
    }
}
