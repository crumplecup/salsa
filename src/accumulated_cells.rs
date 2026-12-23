//! What a memo holds of the values its query accumulated: one cell for each ingredient, in the shape of the jars.
//!
//! An ingredient says what it contributes ([`Ingredient::Accumulated`](crate::ingredient::Ingredient)): nothing (`()`) for all but an
//! accumulator, whose cell holds the values of its one type. The cells of a database are a nest of them with the shape of its ingredients, so
//! that a cell is reached by the path that reaches its jar, as a field, and no cell is looked up by an index or recovers its type from
//! a value that does not say it.

/// The cells of an ingredient, of a jar, or of a database.
pub trait AccumulatedCells: Default + Send + Sync + 'static {
    /// Whether nothing was accumulated in any cell.
    fn is_empty(&self) -> bool;

    /// Drops what every cell holds.
    fn clear(&mut self);

    /// The bytes that the cells hold on the heap.
    fn allocation_size(&self) -> usize;

    /// Whether every cell that holds values can say them as bytes.
    #[cfg(all(feature = "persistence", feature = "accumulator"))]
    fn is_persistable(&self) -> bool;

    /// What each cell that holds values and can say them as bytes says, by the ingredient it is of, except where `saved` already says it.
    #[cfg(all(feature = "persistence", feature = "accumulator"))]
    fn save<'a>(
        &'a self,
        saved: &[crate::accumulator::accumulated_map::Saved],
        out: &mut Vec<(crate::IngredientIndex, std::borrow::Cow<'a, [u8]>)>,
    ) -> Result<(), crate::accumulator::accumulated_map::EncodeFailure>;
}

/// What an ingredient that accumulates nothing holds.
impl AccumulatedCells for () {
    fn is_empty(&self) -> bool {
        true
    }

    fn clear(&mut self) {}

    fn allocation_size(&self) -> usize {
        0
    }

    #[cfg(all(feature = "persistence", feature = "accumulator"))]
    fn is_persistable(&self) -> bool {
        true
    }

    #[cfg(all(feature = "persistence", feature = "accumulator"))]
    fn save<'a>(
        &'a self,
        _: &[crate::accumulator::accumulated_map::Saved],
        _: &mut Vec<(crate::IngredientIndex, std::borrow::Cow<'a, [u8]>)>,
    ) -> Result<(), crate::accumulator::accumulated_map::EncodeFailure> {
        Ok(())
    }
}

/// The cells of two sets of ingredients.
impl<A: AccumulatedCells, B: AccumulatedCells> AccumulatedCells for (A, B) {
    fn is_empty(&self) -> bool {
        self.0.is_empty() && self.1.is_empty()
    }

    fn clear(&mut self) {
        self.0.clear();
        self.1.clear();
    }

    fn allocation_size(&self) -> usize {
        self.0.allocation_size() + self.1.allocation_size()
    }

    #[cfg(all(feature = "persistence", feature = "accumulator"))]
    fn is_persistable(&self) -> bool {
        self.0.is_persistable() && self.1.is_persistable()
    }

    #[cfg(all(feature = "persistence", feature = "accumulator"))]
    fn save<'a>(
        &'a self,
        saved: &[crate::accumulator::accumulated_map::Saved],
        out: &mut Vec<(crate::IngredientIndex, std::borrow::Cow<'a, [u8]>)>,
    ) -> Result<(), crate::accumulator::accumulated_map::EncodeFailure> {
        self.0.save(saved, out)?;
        self.1.save(saved, out)
    }
}
