//! Retain concrete format errors that Salsa's own visitors would turn into text.
//!
//! A format's error crosses the code that reads a state (salsa's own, and the `Deserialize` impls of the user's types) as the [`Captured`] error of
//! the deserializer that code is given: the error of the format, as a value of the variant that says so, and a message as the other. An
//! error that is passed on with `?` arrives where the state was handed to the format as the error it was, whole (its kind, its line, its
//! source), and a message that code made (`Error::custom`) arrives as a message. Nothing is kept on the side: what an error is, is its type.

use crate::Database;
use std::fmt;

use serde::de::{self, DeserializeSeed, EnumAccess, MapAccess, SeqAccess, VariantAccess, Visitor};

/// What a read of a state fails with while it is read through a [`Capture`]: the error of the format, or what the code reading said.
pub(super) enum Captured<E> {
    /// The format failed: its own error, as it made it.
    Format(E),
    /// The code reading said why it refused what the format gave it.
    Said(String),
}

impl<E: de::Error> Captured<E> {
    /// The error of the format, at the edge where the state was handed over: the format's own if it failed, and a message of it if the reader said one.
    pub(super) fn of_format(self) -> E {
        match self {
            Self::Format(error) => error,
            Self::Said(message) => E::custom(message),
        }
    }
}

impl<E: fmt::Debug> fmt::Debug for Captured<E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Format(error) => error.fmt(f),
            Self::Said(message) => message.fmt(f),
        }
    }
}

impl<E: fmt::Display> fmt::Display for Captured<E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Format(error) => error.fmt(f),
            Self::Said(message) => message.fmt(f),
        }
    }
}

impl<E: std::error::Error> std::error::Error for Captured<E> {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Format(error) => error.source(),
            Self::Said(_) => None,
        }
    }
}

impl<E: de::Error> de::Error for Captured<E> {
    fn custom<T: fmt::Display>(message: T) -> Self {
        Self::Said(message.to_string())
    }
}

/// A deserializer, or an access to what one holds, whose errors are [`Captured`].
pub(super) struct Capture<T>(T);

impl<T> Capture<T> {
    pub(super) fn new(inner: T) -> Self {
        Self(inner)
    }
}

struct WrappedVisitor<V>(V);
struct WrappedSeed<S>(S);

impl<'de, S: DeserializeSeed<'de>> DeserializeSeed<'de> for WrappedSeed<S> {
    type Value = S::Value;

    fn deserialize<D: de::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<Self::Value, D::Error> {
        self.0
            .deserialize(Capture::new(deserializer))
            .map_err(Captured::of_format)
    }
}

macro_rules! deserialize {
    ($($method:ident $(($($arg:ident: $ty:ty),*))?;)*) => {$ (
        fn $method<V: Visitor<'de>>(self, $($($arg: $ty,)*)? visitor: V) -> Result<V::Value, Self::Error> {
            self.0.$method($($($arg,)*)? WrappedVisitor(visitor)).map_err(Captured::Format)
        }
    )*};
}

impl<'de, D: de::Deserializer<'de>> de::Deserializer<'de> for Capture<D> {
    type Error = Captured<D::Error>;

    deserialize! {
        deserialize_any; deserialize_bool;
        deserialize_i8; deserialize_i16; deserialize_i32; deserialize_i64; deserialize_i128;
        deserialize_u8; deserialize_u16; deserialize_u32; deserialize_u64; deserialize_u128;
        deserialize_f32; deserialize_f64; deserialize_char;
        deserialize_str; deserialize_string; deserialize_bytes; deserialize_byte_buf;
        deserialize_option; deserialize_unit;
        deserialize_unit_struct(name: &'static str);
        deserialize_newtype_struct(name: &'static str);
        deserialize_seq; deserialize_tuple(len: usize);
        deserialize_tuple_struct(name: &'static str, len: usize);
        deserialize_map; deserialize_struct(name: &'static str, fields: &'static [&'static str]);
        deserialize_enum(name: &'static str, variants: &'static [&'static str]);
        deserialize_identifier; deserialize_ignored_any;
    }

    fn is_human_readable(&self) -> bool {
        self.0.is_human_readable()
    }
}

macro_rules! visit {
    ($($method:ident($ty:ty);)*) => {$ (
        fn $method<E: de::Error>(self, value: $ty) -> Result<Self::Value, E> {
            self.0.$method(value)
        }
    )*};
}

impl<'de, V: Visitor<'de>> Visitor<'de> for WrappedVisitor<V> {
    type Value = V::Value;

    fn expecting(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
        self.0.expecting(formatter)
    }

    visit! {
        visit_bool(bool);
        visit_i8(i8); visit_i16(i16); visit_i32(i32); visit_i64(i64); visit_i128(i128);
        visit_u8(u8); visit_u16(u16); visit_u32(u32); visit_u64(u64); visit_u128(u128);
        visit_f32(f32); visit_f64(f64); visit_char(char);
        visit_str(&str); visit_borrowed_str(&'de str); visit_string(String);
        visit_bytes(&[u8]); visit_borrowed_bytes(&'de [u8]); visit_byte_buf(Vec<u8>);
    }

    fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> {
        self.0.visit_none()
    }

    fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
        self.0.visit_unit()
    }

    fn visit_some<D: de::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<Self::Value, D::Error> {
        self.0
            .visit_some(Capture::new(deserializer))
            .map_err(Captured::of_format)
    }

    fn visit_newtype_struct<D: de::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<Self::Value, D::Error> {
        self.0
            .visit_newtype_struct(Capture::new(deserializer))
            .map_err(Captured::of_format)
    }

    fn visit_seq<A: SeqAccess<'de>>(self, access: A) -> Result<Self::Value, A::Error> {
        self.0
            .visit_seq(Capture::new(access))
            .map_err(Captured::of_format)
    }

    fn visit_map<A: MapAccess<'de>>(self, access: A) -> Result<Self::Value, A::Error> {
        self.0
            .visit_map(Capture::new(access))
            .map_err(Captured::of_format)
    }

    fn visit_enum<A: EnumAccess<'de>>(self, access: A) -> Result<Self::Value, A::Error> {
        self.0
            .visit_enum(Capture::new(access))
            .map_err(Captured::of_format)
    }
}

impl<'de, A: SeqAccess<'de>> SeqAccess<'de> for Capture<A> {
    type Error = Captured<A::Error>;

    fn next_element_seed<S: DeserializeSeed<'de>>(
        &mut self,
        seed: S,
    ) -> Result<Option<S::Value>, Self::Error> {
        self.0
            .next_element_seed(WrappedSeed(seed))
            .map_err(Captured::Format)
    }

    fn size_hint(&self) -> Option<usize> {
        self.0.size_hint()
    }
}

impl<'de, A: MapAccess<'de>> MapAccess<'de> for Capture<A> {
    type Error = Captured<A::Error>;

    fn next_key_seed<S: DeserializeSeed<'de>>(
        &mut self,
        seed: S,
    ) -> Result<Option<S::Value>, Self::Error> {
        self.0
            .next_key_seed(WrappedSeed(seed))
            .map_err(Captured::Format)
    }

    fn next_value_seed<S: DeserializeSeed<'de>>(
        &mut self,
        seed: S,
    ) -> Result<S::Value, Self::Error> {
        self.0
            .next_value_seed(WrappedSeed(seed))
            .map_err(Captured::Format)
    }

    fn size_hint(&self) -> Option<usize> {
        self.0.size_hint()
    }
}

impl<'de, A: EnumAccess<'de>> EnumAccess<'de> for Capture<A> {
    type Error = Captured<A::Error>;
    type Variant = Capture<A::Variant>;

    fn variant_seed<S: DeserializeSeed<'de>>(
        self,
        seed: S,
    ) -> Result<(S::Value, Self::Variant), Self::Error> {
        let (value, variant) = self
            .0
            .variant_seed(WrappedSeed(seed))
            .map_err(Captured::Format)?;
        Ok((value, Capture::new(variant)))
    }
}

impl<'de, A: VariantAccess<'de>> VariantAccess<'de> for Capture<A> {
    type Error = Captured<A::Error>;

    fn unit_variant(self) -> Result<(), Self::Error> {
        self.0.unit_variant().map_err(Captured::Format)
    }

    fn newtype_variant_seed<S: DeserializeSeed<'de>>(
        self,
        seed: S,
    ) -> Result<S::Value, Self::Error> {
        self.0
            .newtype_variant_seed(WrappedSeed(seed))
            .map_err(Captured::Format)
    }

    fn tuple_variant<V: Visitor<'de>>(
        self,
        len: usize,
        visitor: V,
    ) -> Result<V::Value, Self::Error> {
        self.0
            .tuple_variant(len, WrappedVisitor(visitor))
            .map_err(Captured::Format)
    }

    fn struct_variant<V: Visitor<'de>>(
        self,
        fields: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, Self::Error> {
        self.0
            .struct_variant(fields, WrappedVisitor(visitor))
            .map_err(Captured::Format)
    }
}

pub(crate) fn deserialize_ingredient<
    'de,
    D: de::Deserializer<'de>,
    Db: Database,
    I: crate::ingredient::Ingredient<Db>,
>(
    ingredient: &mut I,
    decoding: crate::zalsa::Decoding<'_, Db>,
    deserializer: D,
) -> Result<super::Restored, D::Error> {
    ingredient
        .deserialize(decoding, Capture::new(deserializer))
        .map_err(Captured::of_format)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::error::Error;
    use std::io::{self, Read};

    fn decode<'de, T: serde::Deserialize<'de>, D: de::Deserializer<'de>>(
        decoder: D,
    ) -> Result<T, D::Error> {
        T::deserialize(Capture::new(decoder)).map_err(Captured::of_format)
    }

    #[derive(Debug, PartialEq, serde::Serialize, serde::Deserialize)]
    struct Newtype(Vec<u8>);
    #[derive(Debug, PartialEq, serde::Serialize, serde::Deserialize)]
    enum Variant {
        Unit,
        Newtype(Newtype),
        Tuple(bool, String, Option<u64>),
        Struct {
            nested: BTreeMap<String, Vec<Option<Newtype>>>,
        },
    }

    #[derive(Debug)]
    struct Cause;
    impl fmt::Display for Cause {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("nested read failed")
        }
    }
    impl Error for Cause {}
    struct Reader<'a>(&'a [u8]);
    impl Read for Reader<'_> {
        fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
            if self.0.is_empty() {
                return Err(io::Error::new(io::ErrorKind::PermissionDenied, Cause));
            }
            self.0.read(output)
        }
    }

    #[test]
    fn all_compound_shapes_retain_nested_format_errors() {
        let value = vec![
            Variant::Unit,
            Variant::Newtype(Newtype(vec![1, 2, 3])),
            Variant::Tuple(true, "hello".into(), Some(300)),
            Variant::Struct {
                nested: BTreeMap::from([("field".into(), vec![None, Some(Newtype(vec![4, 5]))])]),
            },
        ];
        let bytes = rmp_serde::to_vec(&value).unwrap();
        assert_eq!(
            decode::<Vec<Variant>, _>(&mut rmp_serde::Deserializer::new(&bytes[..])).unwrap(),
            value
        );
        for end in 0..bytes.len() {
            let error =
                decode::<Vec<Variant>, _>(&mut rmp_serde::Deserializer::new(Reader(&bytes[..end])))
                    .unwrap_err();
            let mut cause: &dyn Error = &error;
            while !cause.is::<io::Error>() {
                cause = cause
                    .source()
                    .unwrap_or_else(|| panic!("at byte {end}: {error:?}"));
            }
            assert!(
                cause
                    .downcast_ref::<io::Error>()
                    .unwrap()
                    .get_ref()
                    .unwrap()
                    .is::<Cause>(),
                "at byte {end}: {error:?}"
            );
        }
    }

    #[test]
    fn borrowed_values_remain_borrowed_and_custom_errors_remain_concrete() {
        let text = "[\"borrowed\",23]";
        let value: (&str, u32) = decode(&mut serde_json::Deserializer::from_str(text)).unwrap();
        assert_eq!(value, ("borrowed", 23));
        assert_eq!(value.0.as_ptr(), text[2..].as_ptr());
        let error =
            decode::<Vec<u32>, _>(&mut serde_json::Deserializer::from_str("[1,\"invalid\"]"))
                .unwrap_err();
        assert!(error.is_data());
        assert_eq!(error.line(), 1);
        assert_eq!(error.column(), 12);
        assert!(error.to_string().contains("expected u32"));
    }
}
