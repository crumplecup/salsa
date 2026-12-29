use std::ops;

#[cfg(feature = "persistence")]
use crate::IngredientIndex;
use crate::accumulated_cells::AccumulatedCells;
#[cfg(feature = "persistence")]
use crate::accumulator::accumulated::AccCell;
use crate::accumulator::{Accumulator, AccumulatorReadError, JarImpl};
use crate::storage_layout::{HasJars, Jars};
use crate::sync::atomic::{AtomicBool, Ordering};
use crate::zalsa::StoresJar;

/// What a read of the values a query accumulated gives: the query's own, and whether anything it read has any, or why the read
/// of the query gave nothing.
pub type ReadAccumulated<'db, Db> =
    Result<(Option<&'db AccumulatedMap<Db>>, InputAccumulatedValues), crate::Stopped>;

/// What a memo holds of the values its query accumulated: the cells of the database, in the shape of its jars, and (after a restore)
/// the bytes of the cells that have not been read, which are decoded into their cell when the accumulator that reads them says its type.
pub struct AccumulatedMap<Db: HasJars> {
    cells: <<Db as HasJars>::Jars as Jars<Db>>::Accumulated,
    #[cfg(feature = "persistence")]
    saved: Vec<Saved>,
}

impl<Db: HasJars> Default for AccumulatedMap<Db> {
    fn default() -> Self {
        Self {
            cells: Default::default(),
            #[cfg(feature = "persistence")]
            saved: Vec::new(),
        }
    }
}

impl<Db: HasJars> std::fmt::Debug for AccumulatedMap<Db> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AccumulatedMap")
            .field("empty", &self.is_empty())
            .finish()
    }
}

impl<Db: HasJars> AccumulatedMap<Db> {
    pub fn is_empty(&self) -> bool {
        #[cfg(feature = "persistence")]
        if !self.saved.is_empty() {
            return false;
        }
        self.cells.is_empty()
    }

    #[cfg(feature = "persistence")]
    pub(crate) fn is_persistable(&self) -> bool {
        self.cells.is_persistable()
    }

    pub fn clear(&mut self) {
        self.cells.clear();
        #[cfg(feature = "persistence")]
        self.saved.clear();
    }

    pub fn allocation_size(&self) -> usize {
        #[cfg(feature = "persistence")]
        let saved = self.saved.capacity() * std::mem::size_of::<Saved>()
            + self
                .saved
                .iter()
                .map(|saved| saved.bytes.len())
                .sum::<usize>();
        #[cfg(not(feature = "persistence"))]
        let saved = 0;
        self.cells.allocation_size() + saved
    }
}

impl<Db: HasJars> AccumulatedMap<Db> {
    /// Adds a value to the cell of the accumulator `A`, which is reached through the jar that the database has it in.
    pub fn accumulate<A: Accumulator>(&mut self, value: A)
    where
        Db: StoresJar<JarImpl<A>>,
    {
        <Db as StoresJar<JarImpl<A>>>::accumulated_in_mut(&mut self.cells)
            .push(<Db as StoresJar<JarImpl<A>>>::FIRST, value);
    }

    /// The values of the accumulator `A`, after the ones in `output`.
    #[track_caller]
    pub fn extend_with_accumulated<'slf, A: Accumulator>(
        &'slf self,
        output: &mut Vec<&'slf A>,
    ) -> Result<(), AccumulatorReadError>
    where
        Db: StoresJar<JarImpl<A>>,
    {
        let cell = <Db as StoresJar<JarImpl<A>>>::accumulated_in(&self.cells);
        if let Some(accumulated) = cell.get() {
            accumulated.extend_with_accumulated(output);
            return Ok(());
        }
        #[cfg(feature = "persistence")]
        if let Some(saved) = self
            .saved
            .iter()
            .find(|saved| saved.index == <Db as StoresJar<JarImpl<A>>>::FIRST)
        {
            saved.decode(cell)?.extend_with_accumulated(output);
        }
        Ok(())
    }

    #[cfg(feature = "persistence")]
    pub(crate) fn for_save<'a>(
        &'a self,
        errors: Option<&'a crate::save::SaveContext>,
    ) -> persistence::SerializeAccumulatedMap<'a, Db> {
        persistence::SerializeAccumulatedMap(self, errors)
    }
}

/// The bytes of the values of an accumulator that a restore found in a memo and nothing has read yet.
#[cfg(feature = "persistence")]
pub struct Saved {
    pub(crate) index: IngredientIndex,
    bytes: Box<[u8]>,
    // Serialize fallible initialization, without caching failures or decoding
    // the same payload more than once when readers race.
    decode_lock: parking_lot::Mutex<()>,
}

/// An accumulator's values that could not be encoded.
#[cfg(feature = "persistence")]
pub struct EncodeFailure {
    pub(crate) accumulator: &'static str,
    pub(crate) source: rmp_serde::encode::Error,
}

#[cfg(feature = "persistence")]
impl Saved {
    fn new(index: IngredientIndex, bytes: Box<[u8]>) -> Self {
        Self {
            index,
            bytes,
            decode_lock: parking_lot::Mutex::new(()),
        }
    }

    /// The values the bytes say, decoded into `cell` the first time and found there after.
    #[track_caller]
    fn decode<'a, A: Accumulator>(
        &self,
        cell: &'a AccCell<A>,
    ) -> Result<&'a crate::accumulator::accumulated::Accumulated<A>, AccumulatorReadError> {
        if let Some(decoded) = cell.get() {
            return Ok(decoded);
        }
        let _guard = self.decode_lock.lock();
        if let Some(decoded) = cell.get() {
            return Ok(decoded);
        }
        let Some(codec) = A::CODEC else {
            return Err(AccumulatorReadError::missing_codec(A::DEBUG_NAME));
        };
        // Call tracked constructors directly: a map_err closure or
        // function pointer would stop caller propagation here.
        let values = match codec.decode(&self.bytes) {
            Ok(values) => values,
            Err(source) => {
                return Err(AccumulatorReadError::decode(A::DEBUG_NAME, source));
            }
        };
        Ok(cell.decoded(self.index, values))
    }
}

#[cfg(feature = "persistence")]
pub(crate) mod persistence {
    use super::*;
    use serde::de::{self, MapAccess, Visitor};
    use serde::ser::SerializeMap;
    use std::marker::PhantomData;

    struct Bytes<B>(B);

    impl<B: AsRef<[u8]>> serde::Serialize for Bytes<B> {
        fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
            serializer.serialize_bytes(self.0.as_ref())
        }
    }

    impl<'de> serde::Deserialize<'de> for Bytes<Box<[u8]>> {
        fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
            struct ByteVisitor;
            impl<'de> Visitor<'de> for ByteVisitor {
                type Value = Bytes<Box<[u8]>>;
                fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                    f.write_str("accumulator payload bytes")
                }
                fn visit_bytes<E: de::Error>(self, bytes: &[u8]) -> Result<Self::Value, E> {
                    Ok(Bytes(bytes.into()))
                }
                fn visit_byte_buf<E: de::Error>(self, bytes: Vec<u8>) -> Result<Self::Value, E> {
                    Ok(Bytes(bytes.into_boxed_slice()))
                }
                fn visit_seq<M: de::SeqAccess<'de>>(
                    self,
                    mut seq: M,
                ) -> Result<Self::Value, M::Error> {
                    let mut bytes = Vec::new();
                    while let Some(byte) = seq.next_element()? {
                        bytes.push(byte);
                    }
                    Ok(Bytes(bytes.into_boxed_slice()))
                }
            }
            deserializer.deserialize_bytes(ByteVisitor)
        }
    }

    impl<Db: HasJars> serde::Serialize for AccumulatedMap<Db> {
        fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
            self.for_save(None).serialize(serializer)
        }
    }

    pub(crate) struct SerializeAccumulatedMap<'a, Db: HasJars>(
        pub(super) &'a AccumulatedMap<Db>,
        pub(super) Option<&'a crate::save::SaveContext>,
    );

    impl<Db: HasJars> SerializeAccumulatedMap<'_, Db> {
        pub(crate) fn is_empty(&self) -> bool {
            self.0.is_empty()
        }
    }

    impl<Db: HasJars> serde::Serialize for SerializeAccumulatedMap<'_, Db> {
        fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
            let mut entries = Vec::new();
            self.0
                .cells
                .save(&self.0.saved, &mut entries)
                .map_err(|failure| {
                    crate::save::encode_error(
                        self.1,
                        crate::SaveErrorKind::Accumulator {
                            accumulator: failure.accumulator,
                        },
                        failure.source,
                    )
                })?;
            entries.extend(
                self.0
                    .saved
                    .iter()
                    .map(|saved| (saved.index, std::borrow::Cow::Borrowed(&saved.bytes[..]))),
            );
            // Stable ordering also lets an unread, restored map retain its encoding.
            entries.sort_unstable_by_key(|(index, _)| *index);
            let mut map = serializer.serialize_map(Some(entries.len()))?;
            for (index, bytes) in entries {
                map.serialize_entry(&index, &Bytes(bytes))?;
            }
            map.end()
        }
    }

    impl<'de, Db: HasJars> serde::Deserialize<'de> for AccumulatedMap<Db> {
        fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
            struct MapVisitor<Db>(PhantomData<fn() -> Db>);
            impl<'de, Db: HasJars> Visitor<'de> for MapVisitor<Db> {
                type Value = AccumulatedMap<Db>;
                fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                    f.write_str("accumulator payloads by ingredient")
                }
                fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<Self::Value, M::Error> {
                    let mut result = AccumulatedMap::<Db>::default();
                    while let Some((index, Bytes(bytes))) =
                        map.next_entry::<IngredientIndex, Bytes<Box<[u8]>>>()?
                    {
                        if result.saved.iter().any(|saved| saved.index == index) {
                            return Err(de::Error::custom("duplicate accumulator ingredient"));
                        }
                        result.saved.push(Saved::new(index, bytes));
                    }
                    Ok(result)
                }
            }
            deserializer.deserialize_map(MapVisitor(PhantomData))
        }
    }
}

/// Tracks whether any input read during a query's execution has any accumulated values.
///
/// Knowning whether any input has accumulated values makes aggregating the accumulated values
/// cheaper because we can skip over entire subtrees.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub enum InputAccumulatedValues {
    /// The query nor any of its inputs have any accumulated values.
    #[default]
    Empty,

    /// The query or any of its inputs have at least one accumulated value.
    Any,
}

impl InputAccumulatedValues {
    pub const fn is_any(self) -> bool {
        matches!(self, Self::Any)
    }

    pub const fn is_empty(self) -> bool {
        matches!(self, Self::Empty)
    }

    pub fn or_else(self, other: impl FnOnce() -> Self) -> Self {
        if self.is_any() { Self::Any } else { other() }
    }
}

impl ops::BitOr for InputAccumulatedValues {
    type Output = Self;

    fn bitor(self, rhs: Self) -> Self::Output {
        match (self, rhs) {
            (Self::Any, _) | (_, Self::Any) => Self::Any,
            (Self::Empty, Self::Empty) => Self::Empty,
        }
    }
}

impl ops::BitOrAssign for InputAccumulatedValues {
    fn bitor_assign(&mut self, rhs: Self) {
        *self = *self | rhs;
    }
}

#[derive(Debug, Default)]
pub struct AtomicInputAccumulatedValues(AtomicBool);

impl Clone for AtomicInputAccumulatedValues {
    fn clone(&self) -> Self {
        Self(AtomicBool::new(self.0.load(Ordering::Relaxed)))
    }
}

impl AtomicInputAccumulatedValues {
    pub(crate) fn new(accumulated_inputs: InputAccumulatedValues) -> Self {
        Self(AtomicBool::new(accumulated_inputs.is_any()))
    }

    pub(crate) fn store(&self, accumulated: InputAccumulatedValues) {
        self.0.store(accumulated.is_any(), Ordering::Release);
    }

    pub(crate) fn load(&self) -> InputAccumulatedValues {
        if self.0.load(Ordering::Acquire) {
            InputAccumulatedValues::Any
        } else {
            InputAccumulatedValues::Empty
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn atomic_input_accumulated_values() {
        crate::in_execution(|| {
            let val = AtomicInputAccumulatedValues::new(InputAccumulatedValues::Empty);
            assert_eq!(val.load(), InputAccumulatedValues::Empty);
            val.store(InputAccumulatedValues::Any);
            assert_eq!(val.load(), InputAccumulatedValues::Any);
            let val = AtomicInputAccumulatedValues::new(InputAccumulatedValues::Any);
            assert_eq!(val.load(), InputAccumulatedValues::Any);
            val.store(InputAccumulatedValues::Empty);
            assert_eq!(val.load(), InputAccumulatedValues::Empty);
        });
    }
}
