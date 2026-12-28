//! The cells that edges are kept in, in the pool of [`crate::wishing_tree`]: a word for each field of the edge, so that a slot is written by
//! whoever holds its tag and read by reference, with no `unsafe`.
//!
//! The index of an edge is never zero, and is kept as one less than it is, so that a cell that holds nothing (all words zero) is an edge
//! (index one) and a load is an add and not a check: nothing is decoded that can fail, and a cell that is read before it is written is a
//! value and not a panic. (A cell is only read through a list that was written to it, so this is for the compiler to know and not for the
//! program to meet.)

#![forbid(unsafe_code)]

use std::num::NonZeroU32;
use std::sync::atomic::AtomicU32;
use std::sync::atomic::Ordering::Relaxed;

use super::{IngredientIndex, PackedQueryEdge, QueryEdge};
use crate::wishing_tree::Cell;

/// An index that is kept one less than it is.
#[inline(always)]
fn keep(index: NonZeroU32) -> u32 {
    index.get().wrapping_sub(1)
}

#[inline(always)]
fn unkeep(kept: u32) -> NonZeroU32 {
    NonZeroU32::MIN.saturating_add(kept)
}

/// A [`PackedQueryEdge`]: the index and the word that holds the generation and the ingredient.
pub(crate) struct PackedCell {
    index: AtomicU32,
    metadata: AtomicU32,
}

impl PackedCell {
    /// A cell that holds `edge`, for a list that is not in a pool.
    pub(crate) fn new(edge: PackedQueryEdge) -> Self {
        Self {
            index: AtomicU32::new(keep(edge.index)),
            metadata: AtomicU32::new(edge.metadata),
        }
    }
}

impl crate::wishing_tree::Overwrite for PackedCell {}

impl Cell for PackedCell {
    type Item = PackedQueryEdge;

    fn vacant() -> Self {
        Self {
            index: AtomicU32::new(0),
            metadata: AtomicU32::new(0),
        }
    }

    #[inline(always)]
    fn load(&self) -> PackedQueryEdge {
        PackedQueryEdge {
            index: unkeep(self.index.load(Relaxed)),
            metadata: self.metadata.load(Relaxed),
        }
    }

    #[inline(always)]
    fn store(&self, edge: PackedQueryEdge) {
        self.index.store(keep(edge.index), Relaxed);
        self.metadata.store(edge.metadata, Relaxed);
    }
}

/// A [`QueryEdge`]: its three words.
pub(crate) struct WideCell {
    index: AtomicU32,
    generation: AtomicU32,
    ingredient: AtomicU32,
}

impl WideCell {
    /// A cell that holds `edge`, for a list that is not in a pool.
    pub(crate) fn new(edge: QueryEdge) -> Self {
        Self {
            index: AtomicU32::new(keep(edge.index)),
            generation: AtomicU32::new(edge.generation),
            ingredient: AtomicU32::new(edge.ingredient.as_u32()),
        }
    }
}

impl crate::wishing_tree::Overwrite for WideCell {}

impl Cell for WideCell {
    type Item = QueryEdge;

    fn vacant() -> Self {
        Self {
            index: AtomicU32::new(0),
            generation: AtomicU32::new(0),
            ingredient: AtomicU32::new(0),
        }
    }

    #[inline(always)]
    fn load(&self) -> QueryEdge {
        QueryEdge {
            index: unkeep(self.index.load(Relaxed)),
            generation: self.generation.load(Relaxed),
            // The kind of the edge is the tag bit of its ingredient: it is kept, as it was written.
            ingredient: IngredientIndex::from_stored_tagged(self.ingredient.load(Relaxed)),
        }
    }

    #[inline(always)]
    fn store(&self, edge: QueryEdge) {
        self.index.store(keep(edge.index), Relaxed);
        self.generation.store(edge.generation, Relaxed);
        self.ingredient.store(edge.ingredient.as_u32(), Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wishing_tree::{Lane, Pool};

    /// The brand of the pools of the tests.
    struct Brand;

    fn edge(index: u32, generation: u32, ingredient: u32) -> QueryEdge {
        QueryEdge {
            index: NonZeroU32::new(index).unwrap(),
            generation,
            ingredient: IngredientIndex::from_stored(ingredient),
        }
    }

    #[test]
    fn a_vacant_cell_decodes_to_an_edge_and_not_a_panic() {
        let packed = PackedCell::vacant().load();
        assert_eq!(packed.index.get(), 1);
        let wide = WideCell::vacant().load();
        assert_eq!(wide.index.get(), 1);
        assert_eq!(wide.generation, 0);
    }

    /// What kind an edge is rides in its ingredient: an output stays an output when it is kept in a cell, in a pool or in an allocation.
    #[test]
    fn an_output_is_still_an_output_when_it_is_kept() {
        let input = edge(3, 7, 5);
        let output = QueryEdge {
            ingredient: input.ingredient.with_tag(true),
            ..input
        };
        assert_eq!(input.kind(), super::super::QueryEdgeKind::Input);
        assert_eq!(output.kind(), super::super::QueryEdgeKind::Output);
        assert_eq!(WideCell::new(output).load(), output);
        assert_eq!(WideCell::new(output).load().kind(), output.kind());
        assert_eq!(WideCell::new(input).load().kind(), input.kind());
    }

    #[test]
    fn every_index_survives_being_kept() {
        for index in [1, 2, 0x7FFF_FFFF, u32::MAX] {
            let index = NonZeroU32::new(index).unwrap();
            assert_eq!(unkeep(keep(index)), index);
        }
    }

    #[test]
    fn edges_make_the_trip_through_the_pool_as_both_layouts() {
        let wide: Pool<WideCell, Brand, 8, 4> = Pool::new();
        let mut lane = Lane::new();
        let edges = [edge(3, 7, 5), edge(4, 0xFFFFF, 6)];
        let stored = lane.grant(&wide).unwrap().fill(edges);
        let got: Vec<_> = wide.items(&stored).collect();
        assert_eq!(got, edges);

        let packed: Pool<PackedCell, Brand, 8, 4> = Pool::new();
        let mut lane = Lane::new();
        let edges = [PackedQueryEdge::new(edge(3, 7, 5)).unwrap()];
        let stored = lane.grant(&packed).unwrap().fill(edges);
        let got: Vec<_> = packed.items(&stored).map(PackedQueryEdge::edge).collect();
        assert_eq!(got, [edge(3, 7, 5)]);
    }
}
