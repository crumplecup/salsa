use crate::Database;
use std::fmt::Debug;
use std::hash::{Hash, Hasher};
use std::marker::PhantomData;
use std::num::NonZeroU32;

use crate::zalsa::Zalsa;

/// The `Id` of a salsa struct in the database `Table`.
///
/// The high-order bits of an `Id` store a 32-bit generation counter, while
/// the low-order bits pack a `PageIndex` and
/// `SlotIndex` within the page.
///
/// The low-order bits of `Id` are a `u32` ranging from `0..Id::MAX_U32`.
/// The maximum range is smaller than a standard `u32` to leave
/// room for niches; currently there is only one niche, so that
/// `Option<Id>` is the same size as an `Id`.
///
/// As an end-user of `Salsa` you will generally not use `Id` directly,
/// it is wrapped in new types.
///
/// An `Id<K>` names a slot of the shape `K` (`One<T>`: a slot of type `T`): a page makes one when it allocates the slot, so it needs no
/// look to know it. The plain `Id` is of no shape in particular (`Erased`), which is what an id is when it comes from outside (a saved
/// state, or made up) and has not been let in. It is the same size as an `Id`, and has the same niche.
pub struct Id<K = Erased> {
    index: NonZeroU32,
    generation: u32,
    kind: PhantomData<fn() -> K>,
}

pub use crate::table::column::Erased;

/// How many of the high bits of the index of an id say which variant of a supertype it is of.
const ARM_BITS: u32 = 5;

/// How many bits of the index of an id name its slot: what is left when the arm is taken.
const SLOT_BITS: u32 = 32 - ARM_BITS;

/// How many leaves a supertype can have: its variants, and the variants of the supertypes that are among them, as each is an arm.
pub const MAX_ARMS: usize = 1 << ARM_BITS;

/// Which of the leaves of a supertype a slot is of, in the order that the supertype lists them.
///
/// An `Arm` is the variant of a *tag* of a supertype (`Id<Many>`): what the supertype's tag says of its slot, in place of what a lookup of
/// the slot in the table would. Only the code that a supertype's derive writes makes one of a number (`Arm::of_leaf`, in a constant, where
/// a supertype with more leaves than there are arms fails to compile), and what makes a tag of a supertype from the tag of a variant is
/// [`Id::enclosed`], the only way an arm gets into an id.
#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Arm(u8);

impl Arm {
    /// The arm of the first leaf, which is the arm of every slot that is not of a supertype.
    pub const FIRST: Arm = Arm(0);

    /// The arm of the leaf numbered `leaf`. In a constant, a number that is past the last arm is an error of the build.
    #[inline]
    pub const fn of_leaf(leaf: usize) -> Arm {
        assert!(
            leaf < MAX_ARMS,
            "a supertype has more leaves (variants, and the variants of the supertypes among them) than a tag can name"
        );
        Arm(leaf as u8)
    }

    /// The number of the leaf.
    #[inline]
    pub const fn leaf(self) -> usize {
        self.0 as usize
    }
}

impl<K> Clone for Id<K> {
    #[inline]
    fn clone(&self) -> Self {
        *self
    }
}
impl<K> Copy for Id<K> {}
impl<K> PartialEq for Id<K> {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        self.index == other.index && self.generation == other.generation
    }
}
impl<K> Eq for Id<K> {}
impl<K> PartialOrd for Id<K> {
    #[inline]
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}
impl<K> Ord for Id<K> {
    #[inline]
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        (self.index, self.generation).cmp(&(other.index, other.generation))
    }
}

impl Id {
    /// The index of the last slot that an id names, and one more than the most slots of all the ingredients: the bits above those of the slot
    /// are the arm of a tag of a supertype, so the space of slots is not all of a `u32`.
    pub const MAX_U32: u32 = (1 << SLOT_BITS) - 0x100;
    pub const MAX_USIZE: usize = Self::MAX_U32 as usize;

    /// Create a `salsa::Id` from a u32 value, without a generation. A value that is not less than [`Self::MAX_U32`] is the last index
    /// there is.
    ///
    /// In general, you should not need to create salsa ids yourself,
    /// but it can be useful if you are using the type as a general
    /// purpose "identifier" internally.
    #[doc(hidden)]
    #[inline]
    pub const fn from_index(index: u32) -> Self {
        Self::clamped(index)
    }

    /// The id of `index`, or of the last index there is when it is beyond: for what makes an index that is in
    /// range by its own construction, which has no use for the unsafe constructor and no way to see the clamp.
    #[inline]
    pub(crate) const fn clamped(index: u32) -> Self {
        let last = Self::MAX_U32 - 1;
        let index = if index < last { index } else { last };
        Id {
            index: NonZeroU32::MIN.saturating_add(index),
            generation: 0,
            kind: PhantomData,
        }
    }

    /// The id that holds the word `word` as its index, and no generation: for what is kept in the space of an id, as the payload of an
    /// origin is, and is not the id of a slot, so that the bits of the arm are part of the word and none of it is clamped. Read back with
    /// [`Self::index`].
    #[inline]
    pub(crate) const fn holding(word: u32) -> Self {
        Id {
            index: NonZeroU32::MIN.saturating_add(word),
            generation: 0,
            kind: PhantomData,
        }
    }

    /// Create a `salsa::Id` from a `u64` value.
    ///
    /// This should only be used to recreate an `Id` together with `Id::as_u64`,
    /// and may panic if the `Id` is invalid.
    #[inline]
    #[doc(hidden)]
    pub const fn from_bits(bits: u64) -> Self {
        Self::try_from_bits(bits).expect("attempted to create invalid `Id`")
    }

    /// Returns `None` if the encoded index is zero.
    #[inline]
    pub(crate) const fn try_from_bits(bits: u64) -> Option<Self> {
        let Some(index) = NonZeroU32::new(bits as u32) else {
            return None;
        };
        let generation = (bits >> 32) as u32;

        Some(Id {
            index,
            generation,
            kind: PhantomData,
        })
    }

    /// The id of an index word (see [`Self::index_word`]) and a generation.
    #[inline]
    pub(crate) const fn of_parts(index_word: NonZeroU32, generation: u32) -> Self {
        Id {
            index: index_word,
            generation,
            kind: PhantomData,
        }
    }
}

/// An `Id` that can be read and replaced while it is shared: held as its bits in one word, so that no reader needs to be told that nothing is
/// writing it, which is what a cell of an `Id` would have to be told by each of them.
///
/// Reads and writes are relaxed: what orders them is the protocol of whoever owns it (a lock, a revision that cannot end), as it was
/// for a cell. The difference is that a reader that breaks the protocol reads an old id, and does not read a torn one.
pub(crate) struct AtomicId<K = Erased>(crate::sync::atomic::AtomicU64, PhantomData<fn() -> K>);

impl<K> AtomicId<K> {
    pub(crate) fn new(id: Id<K>) -> Self {
        Self(
            crate::sync::atomic::AtomicU64::new(id.as_bits()),
            PhantomData,
        )
    }

    #[inline]
    pub(crate) fn load(&self) -> Id<K> {
        let bits = self.0.load(crate::sync::atomic::Ordering::Relaxed);
        // Written only from an `Id`, whose index word is never zero, so the fallback is not taken: it is what makes this total.
        let index = NonZeroU32::new(bits as u32).unwrap_or(NonZeroU32::MIN);
        Id {
            index,
            generation: (bits >> 32) as u32,
            kind: PhantomData,
        }
    }

    /// Whether this holds `id`: one word compared, with nothing built from it.
    #[inline(always)]
    pub(crate) fn is(&self, id: Id<K>) -> bool {
        self.0.load(crate::sync::atomic::Ordering::Relaxed) == id.as_bits()
    }

    #[inline]
    pub(crate) fn store(&self, id: Id<K>) {
        self.0
            .store(id.as_bits(), crate::sync::atomic::Ordering::Relaxed);
    }
}

impl Id {
    /// This id as that of a slot of type `T`, given the owned page that holds its slot: only the table makes one, as it allocates in it.
    #[inline]
    pub(crate) fn of_owned<T: crate::table::Slot>(
        self,
        _page: &crate::table::owned::OwnedPage<T>,
    ) -> Id<crate::table::column::One<T>> {
        Id {
            index: self.index,
            generation: self.generation,
            kind: PhantomData,
        }
    }
}

impl<K> Id<K> {
    /// The arm of this id: which leaf of a supertype a tag made from the slot of a variant is of, and the first leaf for any other id.
    #[inline(always)]
    pub const fn arm(self) -> Arm {
        Arm(((self.index.get() - 1) >> SLOT_BITS) as u8)
    }

    /// The number of the slot, with the arm left out: what the table and the pages of a struct find it by.
    #[inline(always)]
    pub const fn slot_index(self) -> u32 {
        (self.index.get() - 1) & ((1 << SLOT_BITS) - 1)
    }

    /// The tag of a supertype that this tag of a variant is, when the variant's first leaf is the leaf `first` of the supertype: the only
    /// way a tag of a supertype is made. A tag that is of a supertype already (the variant is one, with leaves of its own) keeps which of
    /// them it is, after the leaves that come before it.
    #[inline(always)]
    pub const fn enclosed(self, first: Arm) -> Id<crate::table::column::Many> {
        // The arm is below `MAX_ARMS` and so are the leaves of the supertype, of which this is one: the sum is the arm of a leaf of it, and
        // the index word is below `u32::MAX` because the slot is below `Id::MAX_U32`.
        Id {
            index: NonZeroU32::MIN
                .saturating_add((self.index.get() - 1) + ((first.0 as u32) << SLOT_BITS)),
            generation: self.generation,
            kind: PhantomData,
        }
    }

    /// The tag of the variant of a supertype that this tag of the supertype is of, when the variant's first leaf is the leaf `first`: what
    /// the supertype's decode does once it has found, by the arm, which variant it is.
    #[inline(always)]
    pub const fn opened<V>(self, first: Arm) -> Id<V> {
        Id {
            index: NonZeroU32::MIN.saturating_add(
                (self.index.get() - 1).saturating_sub((first.0 as u32) << SLOT_BITS),
            ),
            generation: self.generation,
            kind: PhantomData,
        }
    }
}

impl Id {
    /// This id as one of the kind `K`: for the code that has found out, from the page that holds its slot, that it names one.
    #[inline(always)]
    pub(crate) fn of_kind<K>(self) -> Id<K> {
        Id {
            index: self.index,
            generation: self.generation,
            kind: PhantomData,
        }
    }

    /// This id as one of the shape that `guard` is of: the guard was made for the slot of the id, which the code that holds both says, so
    /// the id names a slot of that shape.
    #[inline(always)]
    #[doc(hidden)]
    pub fn of_guard<Sh>(self, _guard: &crate::table::column::SlotGuard<'_, Sh>) -> Id<Sh> {
        Id {
            index: self.index,
            generation: self.generation,
            kind: PhantomData,
        }
    }
}

impl<K: crate::table::column::Shape> Id<K> {
    /// This slot as a slot of one of the table's structs: every shape is one, so nothing is checked.
    #[inline(always)]
    pub(crate) fn many(self) -> Id<crate::table::column::Many> {
        Id {
            index: self.index,
            generation: self.generation,
            kind: PhantomData,
        }
    }
}

impl<K> Id<K> {
    /// The id of the same slot at the generation `of` has: a slot that was reused is restored with the generation that it was saved at.
    #[inline]
    pub(crate) fn in_generation_of(self, of: Id) -> Self {
        Id {
            index: self.index,
            generation: of.generation,
            kind: PhantomData,
        }
    }

    /// The id of a slot of the kind `K` that a restored value names, which is the saved state's word that the slot is of this kind: the
    /// one place where a number is let in as a tag, and only while a value is decoded.
    #[cfg(feature = "persistence")]
    #[doc(hidden)]
    #[inline]
    pub fn of_restored(id: Id, _evidence: crate::Restoring) -> Self {
        Id {
            index: id.index,
            generation: id.generation,
            kind: PhantomData,
        }
    }

    /// This id as one of no kind in particular.
    #[inline]
    pub const fn erase(self) -> Id {
        Id {
            index: self.index,
            generation: self.generation,
            kind: PhantomData,
        }
    }

    /// Return a `u64` representation of this `Id`.
    #[inline]
    pub fn as_bits(self) -> u64 {
        u64::from(self.index.get()) | (u64::from(self.generation) << 32)
    }

    /// Returns a new `Id` with same index, but the generation incremented by one.
    ///
    /// Returns `None` if the generation would overflow, i.e. the current generation
    /// is `u32::MAX`.
    #[inline]
    pub fn next_generation(self) -> Option<Self> {
        self.generation()
            .checked_add(1)
            .map(|generation| self.with_generation(generation))
    }

    /// Mark the `Id` with a generation.
    ///
    /// This `Id` will refer to the same page and slot in the database,
    /// but will differ from other identifiers of the slot based on the
    /// provided generation.
    #[inline]
    pub const fn with_generation(self, generation: u32) -> Self {
        Id {
            index: self.index,
            generation,
            kind: PhantomData,
        }
    }

    /// The word that holds the index (one more than it, which is never zero), for what keeps an index without the
    /// arithmetic of converting it, and makes an `Id` of it again with [`Self::of_parts`].
    #[inline]
    pub(crate) const fn index_word(self) -> NonZeroU32 {
        self.index
    }

    /// Return the index portion of this `Id`.
    #[inline]
    pub const fn index(self) -> u32 {
        self.index.get() - 1
    }

    /// Return the generation of this `Id`.
    #[inline]
    pub const fn generation(self) -> u32 {
        self.generation
    }
}

impl<K> Hash for Id<K> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        // Convert to a `u64` to avoid dispatching multiple calls to `H::write`.
        state.write_u64(self.as_bits());
    }
}

#[cfg(feature = "persistence")]
impl serde::Serialize for Id {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        crate::variants::said_id(*self);
        serde::Serialize::serialize(&self.as_bits(), serializer)
    }
}

#[cfg(feature = "persistence")]
impl<'de> serde::Deserialize<'de> for Id {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        serde::Deserialize::deserialize(deserializer).map(Self::from_bits)
    }
}

impl<K> Debug for Id<K> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match (self.arm().leaf(), self.generation()) {
            (0, 0) => write!(f, "Id({:x})", self.index()),
            (0, generation) => write!(f, "Id({:x}g{:x})", self.index(), generation),
            (arm, 0) => write!(f, "Id({:x}a{arm})", self.slot_index()),
            (arm, generation) => write!(f, "Id({:x}a{arm}g{:x})", self.slot_index(), generation),
        }
    }
}

/// Internal salsa trait for types that can be represented as a salsa id.
pub trait AsId: Sized {
    fn as_id(&self) -> Id;
}

impl AsId for Id {
    #[inline]
    fn as_id(&self) -> Id {
        *self
    }
}

/// A handle that is made from the tag of the slot it names, and from nothing else: a tag is made only by the allocation of the slot, so
/// a handle that was made from one names a slot that has a value, whatever else is known of it. A number does not make a handle: it is
/// told to be a slot by a door that looks at it (`Session::adopt_id`), and the tag that door gives is what makes one.
pub trait FromMinted: Sized {
    /// The shape of the slot it names.
    type Kind;

    /// The handle for the slot that `tag` was made for.
    fn from_minted(tag: Id<Self::Kind>) -> Self;
}

/// A handle that holds the tag of its slot, which is what it was made from.
pub trait Tagged: Copy {
    /// The shape of the slot it names.
    type Kind;

    /// The tag of the slot.
    fn tag(self) -> Id<Self::Kind>;
}

/// [`FromMinted`] for the handles that need the database to be made: an enum of salsa structs finds which variant the slot is of.
pub trait FromTagIn {
    /// The shape of the slot it names.
    type Kind;

    /// The handle for the slot that `tag` was made for.
    fn from_tag<Db: Database>(tag: Id<Self::Kind>, zalsa: &Zalsa<Db>) -> Self;
}

impl<T: FromMinted> FromTagIn for T {
    type Kind = <T as FromMinted>::Kind;

    #[inline]
    fn from_tag<Db: Database>(tag: Id<Self::Kind>, _zalsa: &Zalsa<Db>) -> Self {
        FromMinted::from_minted(tag)
    }
}

// A kind costs nothing: the same size as the plain id whatever the kind is, and `Option` still takes the niche.
crate::layout::size_is!(Id<()>, size_of::<Id>());
crate::layout::size_is!(Id<Erased>, size_of::<Id>());
crate::layout::size_is!(Id<crate::table::column::One<u64>>, size_of::<Id>());
crate::layout::size_is!(Option<Id<()>>, size_of::<Id>());
crate::layout::size_is!(Option<Id<crate::table::column::One<u64>>>, size_of::<Id>());
