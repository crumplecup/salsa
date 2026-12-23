use std::sync::OnceLock;

use crate::IngredientIndex;
use crate::accumulated_cells::AccumulatedCells;
use crate::accumulator::Accumulator;

/// The values of one accumulator that a query accumulated, and which ingredient it is.
pub(crate) struct Accumulated<A: Accumulator> {
    #[cfg(feature = "persistence")]
    pub(super) index: IngredientIndex,
    values: Vec<A>,
}

impl<A: Accumulator> Accumulated<A> {
    pub fn extend_with_accumulated<'slf>(&'slf self, values: &mut Vec<&'slf A>) {
        values.extend(&self.values);
    }
}

/// What a memo holds of the values of one accumulator: what an accumulator ingredient contributes to the cells of a memo
/// ([`Ingredient::Accumulated`](crate::ingredient::Ingredient)). It is reached by the path of its jar, so it is of the type that the
/// reader says, and nothing is recovered from a value that does not say what it is.
pub struct AccCell<A: Accumulator> {
    values: OnceLock<Box<Accumulated<A>>>,
}

impl<A: Accumulator> Default for AccCell<A> {
    fn default() -> Self {
        Self {
            values: OnceLock::new(),
        }
    }
}

impl<A: Accumulator> std::fmt::Debug for AccCell<A> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AccCell")
            .field("accumulator", &A::DEBUG_NAME)
            .field("accumulated", &self.values.get().is_some())
            .finish()
    }
}

impl<A: Accumulator> AccCell<A> {
    /// Adds a value, in the cell of the accumulator `index`.
    pub(crate) fn push(&mut self, index: IngredientIndex, value: A) {
        #[cfg(not(feature = "persistence"))]
        let _ = index;
        let mut accumulated = self.values.take().unwrap_or_else(|| {
            Box::new(Accumulated {
                #[cfg(feature = "persistence")]
                index,
                values: Vec::new(),
            })
        });
        accumulated.values.push(value);
        // Taken out above, so it is empty and there is nothing to lose.
        let _ = self.values.set(accumulated);
    }

    pub(crate) fn get(&self) -> Option<&Accumulated<A>> {
        self.values.get().map(|accumulated| &**accumulated)
    }

    /// The values that bytes were decoded to, if no one else has set them.
    #[cfg(feature = "persistence")]
    pub(super) fn decoded(&self, index: IngredientIndex, values: Vec<A>) -> &Accumulated<A> {
        self.values
            .get_or_init(|| Box::new(Accumulated { index, values }))
    }
}

impl<A: Accumulator> AccumulatedCells for AccCell<A> {
    fn is_empty(&self) -> bool {
        self.values.get().is_none()
    }

    fn clear(&mut self) {
        self.values.take();
    }

    fn allocation_size(&self) -> usize {
        self.values.get().map_or(0, |accumulated| {
            std::mem::size_of::<Accumulated<A>>()
                + accumulated.values.capacity() * std::mem::size_of::<A>()
        })
    }

    #[cfg(feature = "persistence")]
    fn is_persistable(&self) -> bool {
        self.values.get().is_none() || A::CODEC.is_some()
    }

    #[cfg(feature = "persistence")]
    fn save<'a>(
        &'a self,
        saved: &[super::accumulated_map::Saved],
        out: &mut Vec<(IngredientIndex, std::borrow::Cow<'a, [u8]>)>,
    ) -> Result<(), super::accumulated_map::EncodeFailure> {
        let Some(accumulated) = self.values.get() else {
            return Ok(());
        };
        // What a restore said of it is saved as it was said, whether or not it was read.
        if saved.iter().any(|saved| saved.index == accumulated.index) {
            return Ok(());
        }
        let Some(codec) = A::CODEC else {
            return Ok(());
        };
        let bytes = codec.encode(&accumulated.values).map_err(|source| {
            super::accumulated_map::EncodeFailure {
                accumulator: A::DEBUG_NAME,
                source,
            }
        })?;
        out.push((accumulated.index, std::borrow::Cow::Owned(bytes)));
        Ok(())
    }
}
