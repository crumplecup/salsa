use super::Accumulator;

/// A complete persistence codec for one accumulator type.
///
/// The constructor requires both operations, so an accumulator cannot advertise
/// persistence while inheriting a missing operation that panics at runtime.
pub struct AccumulatorCodec<A> {
    encode: fn(&[A]) -> Result<Vec<u8>, rmp_serde::encode::Error>,
    decode: fn(&[u8]) -> Result<Vec<A>, rmp_serde::decode::Error>,
}

/// Implemented by the accumulator macro for serde or custom value codecs.
pub trait AccumulatorCodecImpl<A> {
    fn serialize<S: serde::Serializer>(value: &A, serializer: S) -> Result<S::Ok, S::Error>;
    fn deserialize<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<A, D::Error>;
}

impl<A: Accumulator> AccumulatorCodec<A> {
    pub const fn new<C: AccumulatorCodecImpl<A>>() -> Self {
        Self {
            encode: encode::<A, C>,
            decode: decode::<A, C>,
        }
    }

    pub(crate) fn encode(&self, values: &[A]) -> Result<Vec<u8>, rmp_serde::encode::Error> {
        (self.encode)(values)
    }

    pub(crate) fn decode(&self, bytes: &[u8]) -> Result<Vec<A>, rmp_serde::decode::Error> {
        (self.decode)(bytes)
    }
}

fn encode<A, C: AccumulatorCodecImpl<A>>(
    values: &[A],
) -> Result<Vec<u8>, rmp_serde::encode::Error> {
    struct Value<'a, A, C>(&'a A, std::marker::PhantomData<C>);
    impl<A, C: AccumulatorCodecImpl<A>> serde::Serialize for Value<'_, A, C> {
        fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
            C::serialize(self.0, serializer)
        }
    }
    struct Values<'a, A, C>(&'a [A], std::marker::PhantomData<C>);
    impl<A, C: AccumulatorCodecImpl<A>> serde::Serialize for Values<'_, A, C> {
        fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
            serializer.collect_seq(
                self.0
                    .iter()
                    .map(|value| Value::<A, C>(value, std::marker::PhantomData)),
            )
        }
    }
    rmp_serde::to_vec(&Values::<A, C>(values, std::marker::PhantomData))
}

fn decode<A, C: AccumulatorCodecImpl<A>>(bytes: &[u8]) -> Result<Vec<A>, rmp_serde::decode::Error> {
    struct Value<A, C>(A, std::marker::PhantomData<C>);
    impl<'de, A, C: AccumulatorCodecImpl<A>> serde::Deserialize<'de> for Value<A, C> {
        fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
            C::deserialize(deserializer).map(|value| Self(value, std::marker::PhantomData))
        }
    }
    let values = rmp_serde::from_slice::<Vec<Value<A, C>>>(bytes)?;
    Ok(values.into_iter().map(|value| value.0).collect())
}
