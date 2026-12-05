use std::any::Any;
use std::fmt::Debug;

use crate::accumulator::{Accumulator, AccumulatorReadError};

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
    fn debug_name(&self) -> &'static str;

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
        A::CODEC.is_some()
    }

    #[cfg(feature = "persistence")]
    fn debug_name(&self) -> &'static str {
        A::DEBUG_NAME
    }

    #[cfg(feature = "persistence")]
    fn encoded(&self) -> Result<std::borrow::Cow<'_, [u8]>, rmp_serde::encode::Error> {
        let codec = A::CODEC.ok_or_else(|| {
            <rmp_serde::encode::Error as serde::ser::Error>::custom(
                "accumulator has no persistence codec",
            )
        })?;
        codec.encode(&self.values).map(std::borrow::Cow::Owned)
    }
}

impl dyn AnyAccumulated {
    #[track_caller]
    pub fn values<A: Accumulator>(&self) -> Result<&Accumulated<A>, AccumulatorReadError> {
        #[cfg(feature = "persistence")]
        if let Some(saved) = self
            .as_dyn_any()
            .downcast_ref::<persistence::SavedAccumulated>()
        {
            return saved.values::<A>();
        }
        Ok(self.as_dyn_any().downcast_ref().unwrap())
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
        bytes: Box<[u8]>,
        decoded: OnceLock<Box<dyn AnyAccumulated>>,
        // Serialize fallible initialization, without caching failures or decoding
        // the same payload more than once when readers race.
        decode_lock: parking_lot::Mutex<()>,
    }

    impl SavedAccumulated {
        pub fn new(bytes: Box<[u8]>) -> Self {
            Self {
                bytes,
                decoded: OnceLock::new(),
                decode_lock: parking_lot::Mutex::new(()),
            }
        }

        #[track_caller]
        pub fn values<A: Accumulator>(&self) -> Result<&Accumulated<A>, AccumulatorReadError> {
            let decoded = if let Some(decoded) = self.decoded.get() {
                decoded
            } else {
                let _guard = self.decode_lock.lock();
                if let Some(decoded) = self.decoded.get() {
                    decoded
                } else {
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
                    self.decoded
                        .get_or_init(|| Box::new(Accumulated::<A> { values }))
                }
            };
            Ok(decoded.as_dyn_any().downcast_ref().unwrap())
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
        fn debug_name(&self) -> &'static str {
            // Saved payloads are copied without invoking an encoder.
            "saved accumulator"
        }
        fn encoded(&self) -> Result<Cow<'_, [u8]>, rmp_serde::encode::Error> {
            Ok(Cow::Borrowed(&self.bytes))
        }
    }
}
