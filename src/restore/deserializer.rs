//! Retain concrete format errors while crossing erased-serde's Display-only bridge.
//!
//! Every visitor/access boundary keeps its original error locally until the erased
//! visitor returns. Only a transport error crosses that bridge; the original is
//! moved back into the result afterwards. No error is cloned, boxed, or formatted
//! to recover it, and borrowed deserializers and errors remain supported.

use crate::Database;
use crate::storage_layout::Jars;
use std::cell::RefCell;
use std::fmt;

use serde::de::{self, DeserializeSeed, EnumAccess, MapAccess, SeqAccess, VariantAccess, Visitor};

pub(super) struct Capture<'a, T, E> {
    inner: T,
    error: &'a RefCell<Option<E>>,
}

impl<'a, T, E> Capture<'a, T, E> {
    pub(super) fn new(inner: T, error: &'a RefCell<Option<E>>) -> Self {
        Self { inner, error }
    }

    fn capture<R>(&self, result: Result<R, E>) -> Result<R, E>
    where
        E: de::Error,
    {
        capture(result, self.error)
    }
}

fn capture<T, E: de::Error>(result: Result<T, E>, error: &RefCell<Option<E>>) -> Result<T, E> {
    result.map_err(|source| {
        *error.borrow_mut() = Some(source);
        E::custom("retained Salsa deserialization error")
    })
}

pub(super) fn finish<T, E>(result: Result<T, E>, error: RefCell<Option<E>>) -> Result<T, E> {
    result.map_err(|transport| error.into_inner().unwrap_or(transport))
}

struct WrappedVisitor<V>(V);
struct WrappedSeed<S>(S);

impl<'de, S: DeserializeSeed<'de>> DeserializeSeed<'de> for WrappedSeed<S> {
    type Value = S::Value;

    fn deserialize<D: de::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<Self::Value, D::Error> {
        let error = RefCell::new(None);
        let result = self.0.deserialize(Capture::new(deserializer, &error));
        finish(result, error)
    }
}

macro_rules! deserialize {
    ($($method:ident $(($($arg:ident: $ty:ty),*))?;)*) => {$ (
        fn $method<V: Visitor<'de>>(self, $($($arg: $ty,)*)? visitor: V) -> Result<V::Value, D::Error> {
            capture(self.inner.$method($($($arg,)*)? WrappedVisitor(visitor)), self.error)
        }
    )*};
}

impl<'de, D: de::Deserializer<'de>> de::Deserializer<'de> for Capture<'_, D, D::Error> {
    type Error = D::Error;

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
        self.inner.is_human_readable()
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
        let error = RefCell::new(None);
        let result = self.0.visit_some(Capture::new(deserializer, &error));
        finish(result, error)
    }

    fn visit_newtype_struct<D: de::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<Self::Value, D::Error> {
        let error = RefCell::new(None);
        let result = self
            .0
            .visit_newtype_struct(Capture::new(deserializer, &error));
        finish(result, error)
    }

    fn visit_seq<A: SeqAccess<'de>>(self, access: A) -> Result<Self::Value, A::Error> {
        let error = RefCell::new(None);
        let result = self.0.visit_seq(Capture::new(access, &error));
        finish(result, error)
    }

    fn visit_map<A: MapAccess<'de>>(self, access: A) -> Result<Self::Value, A::Error> {
        let error = RefCell::new(None);
        let result = self.0.visit_map(Capture::new(access, &error));
        finish(result, error)
    }

    fn visit_enum<A: EnumAccess<'de>>(self, access: A) -> Result<Self::Value, A::Error> {
        let error = RefCell::new(None);
        let result = self.0.visit_enum(Capture::new(access, &error));
        finish(result, error)
    }
}

impl<'de, A: SeqAccess<'de>> SeqAccess<'de> for Capture<'_, A, A::Error> {
    type Error = A::Error;

    fn next_element_seed<S: DeserializeSeed<'de>>(
        &mut self,
        seed: S,
    ) -> Result<Option<S::Value>, A::Error> {
        let result = self.inner.next_element_seed(WrappedSeed(seed));
        self.capture(result)
    }

    fn size_hint(&self) -> Option<usize> {
        self.inner.size_hint()
    }
}

impl<'de, A: MapAccess<'de>> MapAccess<'de> for Capture<'_, A, A::Error> {
    type Error = A::Error;

    fn next_key_seed<S: DeserializeSeed<'de>>(
        &mut self,
        seed: S,
    ) -> Result<Option<S::Value>, A::Error> {
        let result = self.inner.next_key_seed(WrappedSeed(seed));
        self.capture(result)
    }

    fn next_value_seed<S: DeserializeSeed<'de>>(&mut self, seed: S) -> Result<S::Value, A::Error> {
        let result = self.inner.next_value_seed(WrappedSeed(seed));
        self.capture(result)
    }

    fn size_hint(&self) -> Option<usize> {
        self.inner.size_hint()
    }
}

impl<'a, 'de, A: EnumAccess<'de>> EnumAccess<'de> for Capture<'a, A, A::Error> {
    type Error = A::Error;
    type Variant = Capture<'a, A::Variant, A::Error>;

    fn variant_seed<S: DeserializeSeed<'de>>(
        self,
        seed: S,
    ) -> Result<(S::Value, Self::Variant), A::Error> {
        let (value, variant) = capture(self.inner.variant_seed(WrappedSeed(seed)), self.error)?;
        Ok((value, Capture::new(variant, self.error)))
    }
}

impl<'de, A: VariantAccess<'de>> VariantAccess<'de> for Capture<'_, A, A::Error> {
    type Error = A::Error;

    fn unit_variant(self) -> Result<(), A::Error> {
        capture(self.inner.unit_variant(), self.error)
    }

    fn newtype_variant_seed<S: DeserializeSeed<'de>>(self, seed: S) -> Result<S::Value, A::Error> {
        capture(
            self.inner.newtype_variant_seed(WrappedSeed(seed)),
            self.error,
        )
    }

    fn tuple_variant<V: Visitor<'de>>(self, len: usize, visitor: V) -> Result<V::Value, A::Error> {
        capture(
            self.inner.tuple_variant(len, WrappedVisitor(visitor)),
            self.error,
        )
    }

    fn struct_variant<V: Visitor<'de>>(
        self,
        fields: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, A::Error> {
        capture(
            self.inner.struct_variant(fields, WrappedVisitor(visitor)),
            self.error,
        )
    }
}

pub(crate) fn deserialize_ingredient<
    'de,
    D: de::Deserializer<'de>,
    Db: Database,
    I: crate::ingredient::Ingredient<Db>,
>(
    ingredient: &mut I,
    decoding: crate::zalsa::Decoding<'_>,
    deserializer: D,
) -> Result<(), D::Error> {
    let error = RefCell::new(None);
    let deserializer = Capture::new(deserializer, &error);
    let deserializer = &mut <dyn erased_serde::Deserializer>::erase(deserializer);
    let result = ingredient
        .deserialize(decoding, deserializer)
        .map_err(de::Error::custom);
    finish(result, error)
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
        let error = RefCell::new(None);
        let mut erased = <dyn erased_serde::Deserializer>::erase(Capture::new(decoder, &error));
        let result = erased_serde::deserialize(&mut erased).map_err(de::Error::custom);
        finish(result, error)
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
