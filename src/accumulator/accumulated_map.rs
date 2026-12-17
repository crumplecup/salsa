use std::ops;

use rustc_hash::FxBuildHasher;

use crate::IngredientIndex;
use crate::accumulator::accumulated::Accumulated;
use crate::accumulator::{Accumulator, AccumulatorReadError, AnyAccumulated};
use crate::sync::atomic::{AtomicBool, Ordering};

#[derive(Default)]
pub struct AccumulatedMap {
    map: hashbrown::HashMap<IngredientIndex, Box<dyn AnyAccumulated>, FxBuildHasher>,
}

impl std::fmt::Debug for AccumulatedMap {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AccumulatedMap")
            .field("map", &self.map.keys())
            .finish()
    }
}

impl AccumulatedMap {
    pub fn accumulate<A: Accumulator>(&mut self, index: IngredientIndex, value: A) {
        self.map
            .entry(index)
            .or_insert_with(|| <Box<Accumulated<A>>>::default())
            .accumulate(value);
    }

    #[track_caller]
    pub fn extend_with_accumulated<'slf, A: Accumulator>(
        &'slf self,
        index: IngredientIndex,
        output: &mut Vec<&'slf A>,
    ) -> Result<(), AccumulatorReadError> {
        let Some(a) = self.map.get(&index) else {
            return Ok(());
        };

        a.values::<A>()?.extend_with_accumulated(output);
        Ok(())
    }

    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }

    #[cfg(feature = "persistence")]
    pub(crate) fn is_persistable(&self) -> bool {
        self.map.values().all(|values| values.is_persistable())
    }

    #[cfg(feature = "persistence")]
    pub(crate) fn for_save<'a>(
        &'a self,
        errors: Option<&'a crate::save::SaveContext>,
    ) -> persistence::SerializeAccumulatedMap<'a> {
        persistence::SerializeAccumulatedMap(self, errors)
    }

    pub fn clear(&mut self) {
        self.map.clear()
    }

    pub fn allocation_size(&self) -> usize {
        self.map.allocation_size()
    }
}

#[cfg(feature = "persistence")]
pub(crate) mod persistence {
    use super::*;
    use crate::accumulator::accumulated::persistence::SavedAccumulated;
    use serde::de::{self, MapAccess, Visitor};
    use serde::ser::SerializeMap;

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

    impl serde::Serialize for AccumulatedMap {
        fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
            self.for_save(None).serialize(serializer)
        }
    }

    pub(crate) struct SerializeAccumulatedMap<'a>(
        pub(super) &'a AccumulatedMap,
        pub(super) Option<&'a crate::save::SaveContext>,
    );

    impl SerializeAccumulatedMap<'_> {
        pub(crate) fn is_empty(&self) -> bool {
            self.0.is_empty()
        }
    }

    impl serde::Serialize for SerializeAccumulatedMap<'_> {
        fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
            // Stable ordering also lets an unread, restored map retain its encoding.
            let mut entries: Vec<_> = self
                .0
                .map
                .iter()
                .filter(|(_, values)| values.is_persistable())
                .collect();
            entries.sort_unstable_by_key(|(index, _)| **index);
            let mut map = serializer.serialize_map(Some(entries.len()))?;
            for (index, values) in entries {
                let bytes = values.encoded().map_err(|source| {
                    crate::save::encode_error(
                        self.1,
                        crate::SaveErrorKind::Accumulator {
                            accumulator: values.debug_name(),
                        },
                        source,
                    )
                })?;
                map.serialize_entry(index, &Bytes(bytes))?;
            }
            map.end()
        }
    }

    impl<'de> serde::Deserialize<'de> for AccumulatedMap {
        fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
            struct MapVisitor;
            impl<'de> Visitor<'de> for MapVisitor {
                type Value = AccumulatedMap;
                fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                    f.write_str("accumulator payloads by ingredient")
                }
                fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<Self::Value, M::Error> {
                    let mut result = AccumulatedMap::default();
                    while let Some((index, Bytes(bytes))) =
                        map.next_entry::<IngredientIndex, Bytes<Box<[u8]>>>()?
                    {
                        if result
                            .map
                            .insert(index, Box::new(SavedAccumulated::new(bytes)))
                            .is_some()
                        {
                            return Err(de::Error::custom("duplicate accumulator ingredient"));
                        }
                    }
                    Ok(result)
                }
            }
            deserializer.deserialize_map(MapVisitor)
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
