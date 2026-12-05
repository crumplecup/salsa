use std::any::Any;
use std::fmt::Debug;

use crate::accumulator::Accumulator;

#[derive(Clone, Debug)]
pub(crate) struct Accumulated<A: Accumulator> {
    values: Vec<A>,
}

pub(crate) trait AnyAccumulated: Any + Send + Sync {
    fn as_dyn_any(&self) -> &dyn Any;
    fn as_dyn_any_mut(&mut self) -> &mut dyn Any;

    #[cfg(feature = "persistence")]
    fn is_persistable(&self) -> bool;

    #[cfg(feature = "persistence")]
    fn encoded(&self) -> Result<std::borrow::Cow<'_, [u8]>, rmp_serde::encode::Error>;
}

impl<A: Accumulator> Accumulated<A> {
    pub fn push(&mut self, value: A) {
        self.values.push(value);
    }

    pub fn extend_with_accumulated<'slf>(&'slf self, values: &mut Vec<&'slf A>) {
        values.extend(&self.values);
    }
}

impl<A: Accumulator> Default for Accumulated<A> {
    fn default() -> Self {
        Self {
            values: Default::default(),
        }
    }
}

impl<A> AnyAccumulated for Accumulated<A>
where
    A: Accumulator,
{
    fn as_dyn_any(&self) -> &dyn Any {
        self
    }

    fn as_dyn_any_mut(&mut self) -> &mut dyn Any {
        self
    }

    #[cfg(feature = "persistence")]
    fn is_persistable(&self) -> bool {
        A::PERSIST
    }

    #[cfg(feature = "persistence")]
    fn encoded(&self) -> Result<std::borrow::Cow<'_, [u8]>, rmp_serde::encode::Error> {
        rmp_serde::to_vec(self).map(std::borrow::Cow::Owned)
    }
}

impl dyn AnyAccumulated {
    pub fn values<A: Accumulator>(&self) -> &Accumulated<A> {
        #[cfg(feature = "persistence")]
        if let Some(saved) = self
            .as_dyn_any()
            .downcast_ref::<persistence::SavedAccumulated>()
        {
            return saved.values::<A>();
        }
        self.as_dyn_any().downcast_ref().unwrap()
    }

    pub fn accumulate<A: Accumulator>(&mut self, value: A) {
        self.as_dyn_any_mut()
            .downcast_mut::<Accumulated<A>>()
            .unwrap()
            .push(value);
    }
}

#[cfg(feature = "persistence")]
pub(super) mod persistence {
    use super::*;
    use std::borrow::Cow;
    use std::sync::OnceLock;

    // The outer snapshot stores each accumulator type's contributions as bytes,
    // so decoding needs no attached database or erased deserializer registry.
    // The native accumulated read already knows A and supplies its codec.
    pub(crate) struct SavedAccumulated {
        pub bytes: Box<[u8]>,
        pub decoded: OnceLock<Box<dyn AnyAccumulated>>,
    }

    impl SavedAccumulated {
        pub fn values<A: Accumulator>(&self) -> &Accumulated<A> {
            self.decoded
                .get_or_init(|| {
                    let values = rmp_serde::from_slice::<Accumulated<A>>(&self.bytes)
                        .unwrap_or_else(|error| {
                            panic!("failed to restore accumulator {}: {error}", A::DEBUG_NAME)
                        });
                    Box::new(values)
                })
                .as_dyn_any()
                .downcast_ref()
                .unwrap()
        }
    }

    impl AnyAccumulated for SavedAccumulated {
        fn as_dyn_any(&self) -> &dyn Any {
            self
        }
        fn as_dyn_any_mut(&mut self) -> &mut dyn Any {
            self
        }
        fn is_persistable(&self) -> bool {
            true
        }
        fn encoded(&self) -> Result<Cow<'_, [u8]>, rmp_serde::encode::Error> {
            Ok(Cow::Borrowed(&self.bytes))
        }
    }

    impl<A: Accumulator> serde::Serialize for Accumulated<A> {
        fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
            struct Value<'a, A>(&'a A);
            impl<A: Accumulator> serde::Serialize for Value<'_, A> {
                fn serialize<S: serde::Serializer>(
                    &self,
                    serializer: S,
                ) -> Result<S::Ok, S::Error> {
                    A::serialize_accumulated(self.0, serializer)
                }
            }
            serializer.collect_seq(self.values.iter().map(Value))
        }
    }

    impl<'de, A: Accumulator> serde::Deserialize<'de> for Accumulated<A> {
        fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
            struct Value<A>(A);
            impl<'de, A: Accumulator> serde::Deserialize<'de> for Value<A> {
                fn deserialize<D: serde::Deserializer<'de>>(
                    deserializer: D,
                ) -> Result<Self, D::Error> {
                    A::deserialize_accumulated(deserializer).map(Self)
                }
            }
            let values = <Vec<Value<A>> as serde::Deserialize>::deserialize(deserializer)?;
            Ok(Self {
                values: values.into_iter().map(|v| v.0).collect(),
            })
        }
    }
}
