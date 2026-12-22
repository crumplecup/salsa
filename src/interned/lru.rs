//! The links of the list of interned values that may be reused, most recently used first.
//!
//! A value links to its neighbours by id, and the shard holds the ids of the two ends. The values are found through the ingredient's pages,
//! which is the only place that an id of the ingredient leads to a value, so the list holds no pointer, and a link can name nothing
//! but a slot of the ingredient. The links are read and written only under the lock of the shard that the value is of.

use crate::Id;
use crate::sync::atomic::{AtomicU64, Ordering};

/// Where a link leads.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Link {
    /// The value is not in the list.
    Unlinked,
    /// The end of the list: there is no neighbour on this side.
    End,
    /// The neighbour: only its index is looked at, so the generation that it had when it was linked may be old.
    To(Id),
}

/// The bits of [`Link::Unlinked`]: an index of an id is below `Id::MAX_U32`, so no id has them.
const UNLINKED: u64 = u64::MAX;

impl Link {
    fn bits(self) -> u64 {
        match self {
            Link::Unlinked => UNLINKED,
            Link::End => 0,
            Link::To(id) => id.as_bits(),
        }
    }

    fn of_bits(bits: u64) -> Self {
        if bits == UNLINKED {
            return Link::Unlinked;
        }
        // Written only from a `Link`, so a word that is not an id is the zero of `End`.
        Id::try_from_bits(bits).map_or(Link::End, Link::To)
    }
}

/// A link that is shared, as an atomic word: relaxed, since the lock of the shard orders every use, and a word is never torn.
pub(super) struct AtomicLink(AtomicU64);

impl AtomicLink {
    pub(super) fn new(link: Link) -> Self {
        Self(AtomicU64::new(link.bits()))
    }

    #[inline]
    pub(super) fn load(&self) -> Link {
        Link::of_bits(self.0.load(Ordering::Relaxed))
    }

    #[inline]
    pub(super) fn store(&self, link: Link) {
        self.0.store(link.bits(), Ordering::Relaxed);
    }
}

/// The two ends of the list of a shard.
pub(super) struct Ends {
    pub(super) front: Link,
    pub(super) back: Link,
}

impl Ends {
    pub(super) const fn empty() -> Self {
        Self {
            front: Link::End,
            back: Link::End,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every kind of link is read back as written, and the three kinds are three words.
    #[test]
    fn links_round_trip() {
        let id = Id::from_bits(0x0000_0003_0000_0007);
        let atomic = AtomicLink::new(Link::Unlinked);
        for link in [Link::Unlinked, Link::End, Link::To(id), Link::End] {
            atomic.store(link);
            assert_eq!(atomic.load(), link);
        }
        assert_ne!(Link::End.bits(), Link::Unlinked.bits());
        assert_ne!(Link::To(id).bits(), Link::End.bits());
    }
}
