use crate::sync::atomic::{AtomicU8, Ordering};

/// Describes how likely a value is to change—how "durable" it is.
///
/// By default, inputs have [`Durability::LOW`] and interned values have
/// [`Durability::NEVER_CHANGE`]. Inputs can be explicitly set with other
/// durabilities.
///
/// We use durabilities to optimize the work of "revalidating" a query
/// after some input has changed. Ordinarily, in a new revision,
/// queries have to trace all their inputs back to the base inputs to
/// determine if any of those inputs have changed. But if we know that
/// the only changes were to inputs of low durability (the common
/// case), and we know that the query only used inputs of medium
/// durability or higher, then we can skip that enumeration.
///
/// Typically, one assigns low durabilities to inputs that the user is
/// frequently editing. Medium or high durabilities are used for
/// configuration, the source from library crates, or other things
/// that are unlikely to be edited.
#[derive(Copy, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Durability(DurabilityVal);

#[cfg(feature = "persistence")]
impl serde::Serialize for Durability {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        serde::Serialize::serialize(&(self.0 as u8), serializer)
    }
}

/// A durability as a state says it, before it is known to be one: the byte that was saved. What a state says is not a durability until
/// [`SavedDurability::restore`] makes it one, so a byte that is none is refused where it is read, and a [`Durability`] is never made of one.
#[cfg(feature = "persistence")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub struct SavedDurability(u8);

#[cfg(feature = "persistence")]
impl<'de> serde::Deserialize<'de> for SavedDurability {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        u8::deserialize(deserializer).map(Self)
    }
}

#[cfg(feature = "persistence")]
impl SavedDurability {
    /// The durability the byte says, or the refusal that it says none.
    #[inline]
    pub fn restore(self) -> crate::restore::Restored<Durability> {
        match DurabilityVal::try_from(self.0) {
            Ok(value) => Ok(Durability(value)),
            Err(InvalidDurability(value)) => Err(invalid_durability(value)),
        }
    }
}

/// The durabilities of the fields of an input as a state says them, which is an array of one each: [`Self::Saved`] is the array of the bytes, and
/// [`Self::restore`] makes it the array of durabilities, or refuses a byte that is none of them.
#[cfg(feature = "persistence")]
#[doc(hidden)]
pub trait DurabilitiesOfAState: Sized {
    /// The durabilities as a state says them.
    type Saved: serde::de::DeserializeOwned;

    /// The durabilities that the state says, or the refusal that one of them is none.
    fn restore(saved: Self::Saved) -> crate::restore::Restored<Self>;
}

#[cfg(feature = "persistence")]
impl<const N: usize> DurabilitiesOfAState for [Durability; N]
where
    [SavedDurability; N]: serde::de::DeserializeOwned,
{
    type Saved = [SavedDurability; N];

    fn restore(saved: Self::Saved) -> crate::restore::Restored<Self> {
        let mut restored = [Durability::MIN; N];
        for (slot, saved) in restored.iter_mut().zip(saved) {
            *slot = saved.restore()?;
        }
        Ok(restored)
    }
}

/// The refusal of a byte that is no durability, built out of line: a restore reads one of these for every memo, and the refusal
/// must not be in the code that does.
#[cfg(feature = "persistence")]
#[cold]
#[inline(never)]
fn invalid_durability(value: u8) -> crate::restore::Refusal {
    crate::RestoreStateError::InvalidDurability { value }.into()
}

impl std::fmt::Debug for Durability {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if f.alternate() {
            match self.0 {
                DurabilityVal::Low => f.write_str("Durability::LOW"),
                DurabilityVal::Medium => f.write_str("Durability::MEDIUM"),
                DurabilityVal::High => f.write_str("Durability::HIGH"),
                DurabilityVal::NeverChange => f.write_str("Durability::NEVER_CHANGE"),
            }
        } else {
            f.debug_tuple("Durability")
                .field(&(self.0 as usize))
                .finish()
        }
    }
}

// We use an enum here instead of a u8 for niches.
#[derive(Copy, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum DurabilityVal {
    Low = 0,
    Medium = 1,
    High = 2,
    NeverChange = 3,
}

impl DurabilityVal {
    /// The durability that the low two bits of `value` are. Every byte is one, so this has no failure: what an
    /// [`AtomicDurability`] holds is only ever a durability's two bits.
    #[inline]
    fn from_low_bits(value: u8) -> Self {
        match value & 0b11 {
            0 => DurabilityVal::Low,
            1 => DurabilityVal::Medium,
            2 => DurabilityVal::High,
            _ => DurabilityVal::NeverChange,
        }
    }
}

/// The byte is not one of the four durabilities.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct InvalidDurability(pub(crate) u8);

impl TryFrom<u8> for DurabilityVal {
    type Error = InvalidDurability;

    fn try_from(value: u8) -> Result<Self, InvalidDurability> {
        match value {
            0 => Ok(DurabilityVal::Low),
            1 => Ok(DurabilityVal::Medium),
            2 => Ok(DurabilityVal::High),
            3 => Ok(DurabilityVal::NeverChange),
            _ => Err(InvalidDurability(value)),
        }
    }
}

impl Durability {
    /// Low durability: things that change frequently.
    ///
    /// Example: part of the crate being edited
    pub const LOW: Durability = Durability(DurabilityVal::Low);

    /// Medium durability: things that change sometimes, but rarely.
    ///
    /// Example: a Cargo.toml file
    pub const MEDIUM: Durability = Durability(DurabilityVal::Medium);

    /// High durability: things that are not expected to change under
    /// common usage.
    ///
    /// Example: the standard library or something from crates.io
    pub const HIGH: Durability = Durability(DurabilityVal::High);

    /// Values with this durability never change in place.
    ///
    /// Setting an input field to this durability permanently freezes that
    /// field. Any later attempt to change its value or durability will panic.
    pub const NEVER_CHANGE: Durability = Durability(DurabilityVal::NeverChange);

    /// The minimum possible durability; equivalent to LOW but
    /// "conceptually" distinct (i.e., if we add more durability
    /// levels, this could change).
    pub(crate) const MIN: Durability = Self::LOW;

    /// The maximum possible durability; equivalent to NEVER_CHANGE but
    /// "conceptually" distinct (i.e., if we add more durability
    /// levels, this could change).
    pub(crate) const MAX: Durability = Self::NEVER_CHANGE;

    /// Number of durability levels whose last-change revision is tracked.
    /// `NEVER_CHANGE` needs no runtime revision slot.
    pub(crate) const LEN: usize = Self::HIGH.0 as usize + 1;

    pub(crate) fn index(self) -> usize {
        self.0 as usize
    }

    /// This durability as one that can change, or the refusal that it is [`Durability::NEVER_CHANGE`], which cannot.
    ///
    /// This is the one way to make a [`Changeable`], so whatever has one does not check again.
    #[inline]
    pub const fn changeable(self) -> Result<Changeable, NeverChanges> {
        match self.0 {
            DurabilityVal::NeverChange => Err(NeverChanges),
            _ => Ok(Changeable(self)),
        }
    }
}

/// A durability that is not [`Durability::NEVER_CHANGE`]: what a write that raises the levels of the runtime below it is made at.
///
/// Only [`Durability::changeable`] makes one (and the three constants, which are the durabilities that it accepts), so a write, which is
/// always at the durability of the value that it replaces, cannot be asked for at one that never changes.
#[derive(Copy, Clone, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub struct Changeable(Durability);

impl Changeable {
    /// [`Durability::LOW`].
    pub const LOW: Changeable = Changeable(Durability::LOW);

    /// [`Durability::MEDIUM`].
    pub const MEDIUM: Changeable = Changeable(Durability::MEDIUM);

    /// [`Durability::HIGH`].
    pub const HIGH: Changeable = Changeable(Durability::HIGH);

    /// The durability this is, which is never [`Durability::NEVER_CHANGE`].
    #[inline]
    pub const fn durability(self) -> Durability {
        self.0
    }
}

/// The refusal of a durability that never changes: what a field that was set to [`Durability::NEVER_CHANGE`] is, and what a write to it, or
/// a write at that durability, is answered with, where it is asked for.
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub struct NeverChanges;

impl std::fmt::Display for NeverChanges {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("a field that never changes cannot be written")
    }
}

impl std::error::Error for NeverChanges {}

impl Default for Durability {
    fn default() -> Self {
        Durability::LOW
    }
}

/// Durability published to readers without taking the interned shard lock.
pub(crate) struct AtomicDurability(AtomicU8);

impl AtomicDurability {
    pub(crate) fn new(durability: Durability) -> Self {
        Self(AtomicU8::new(durability.0 as u8))
    }

    #[inline]
    pub(crate) fn load(&self) -> Durability {
        Durability(DurabilityVal::from_low_bits(self.0.load(Ordering::Acquire)))
    }

    pub(crate) fn store(&self, durability: Durability) {
        self.0.store(durability.0 as u8, Ordering::Release);
    }
}
