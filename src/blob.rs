//! Entries of a saved ingredient as the bytes of their own, in every format a person does not read.
//!
//! A saved ingredient is a map of entries. Decoded field by field through a format, each entry costs a call
//! for every value in it, through Serde's type erasure and the layer that keeps a format's own errors across it
//! (see `restore::deserializer`). Written as bytes of its own, an entry is one value to the format, and
//! is decoded afterwards by [`rmp_serde`] with the types it has, with no erasure: a restore does a few
//! calls an entry, not a few dozen. The bytes are MessagePack, which is also what values are saved as.
//!
//! A format meant to be read by a person (JSON) keeps its entries as they are: [`blobs`] says which is the case,
//! the same way when saving and when restoring, so what was saved restores.

use std::borrow::Cow;
use std::fmt;

use serde::de::{self, DeserializeOwned};
use serde::ser::{self, SerializeMap};

/// Whether a serializer saves entries as bytes of their own.
pub(crate) fn blobs<S: ser::Serializer>(serializer: &S) -> bool {
    !serializer.is_human_readable()
}

/// Whether a deserializer reads entries as bytes of their own: whether the serializer that wrote them saved them so.
pub(crate) fn expects_blobs<'de, D: de::Deserializer<'de>>(deserializer: &D) -> bool {
    !deserializer.is_human_readable()
}

/// Writes an entry of `map`: as bytes of its own when `blobs`, or else as it is. `failed` says what an
/// encoding error becomes, which is where a save keeps the error it was given.
pub(crate) fn serialize_entry<M, K, V>(
    map: &mut M,
    blobs: bool,
    key: &K,
    value: &V,
    failed: impl FnOnce(rmp_serde::encode::Error) -> M::Error,
) -> Result<(), M::Error>
where
    M: SerializeMap,
    K: ?Sized + serde::Serialize,
    V: ?Sized + serde::Serialize,
{
    if !blobs {
        return map.serialize_entry(key, value);
    }
    let bytes = rmp_serde::to_vec(value).map_err(failed)?;
    map.serialize_entry(key, &Bytes(&bytes))
}

/// Reads the value of an entry of `map`: from the bytes it was saved as when `blobs`, or else as it is.
pub(crate) fn next_value<'de, M, V>(access: &mut M, blobs: bool) -> Result<V, M::Error>
where
    M: de::MapAccess<'de>,
    V: DeserializeOwned,
{
    if !blobs {
        return access.next_value();
    }
    let Blob(bytes) = access.next_value()?;
    decode(&bytes)
}

/// Reads a value from the bytes of an entry, keeping the error of the format for what restores it.
pub(crate) fn decode<V, E>(bytes: &[u8]) -> Result<V, E>
where
    V: DeserializeOwned,
    E: de::Error,
{
    rmp_serde::from_slice(bytes).map_err(crate::restore::decode_error)
}

struct Bytes<'a>(&'a [u8]);

impl serde::Serialize for Bytes<'_> {
    fn serialize<S: ser::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_bytes(self.0)
    }
}

/// The bytes of an entry, borrowed from what is restored when the format lets them be.
struct Blob<'de>(Cow<'de, [u8]>);

impl<'de> de::Deserialize<'de> for Blob<'de> {
    fn deserialize<D: de::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Visitor;

        impl<'de> de::Visitor<'de> for Visitor {
            type Value = Blob<'de>;

            fn expecting(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
                formatter.write_str("the bytes of an entry")
            }

            fn visit_borrowed_bytes<E: de::Error>(self, bytes: &'de [u8]) -> Result<Blob<'de>, E> {
                Ok(Blob(Cow::Borrowed(bytes)))
            }

            fn visit_bytes<E: de::Error>(self, bytes: &[u8]) -> Result<Blob<'de>, E> {
                Ok(Blob(Cow::Owned(bytes.to_vec())))
            }

            fn visit_byte_buf<E: de::Error>(self, bytes: Vec<u8>) -> Result<Blob<'de>, E> {
                Ok(Blob(Cow::Owned(bytes)))
            }
        }

        deserializer.deserialize_bytes(Visitor)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Debug, PartialEq, serde::Serialize, serde::Deserialize)]
    struct Entry {
        name: String,
        numbers: Vec<u64>,
    }

    #[derive(Debug)]
    struct Entries(Vec<(u32, Entry)>);

    fn entries() -> Entries {
        Entries(vec![
            (
                1,
                Entry {
                    name: "one".into(),
                    numbers: vec![1, 2, 3],
                },
            ),
            (
                2,
                Entry {
                    name: "two".into(),
                    numbers: vec![],
                },
            ),
        ])
    }

    impl serde::Serialize for Entries {
        fn serialize<S: ser::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
            let blobs = blobs(&serializer);
            let mut map = serializer.serialize_map(Some(self.0.len()))?;
            for (key, entry) in &self.0 {
                serialize_entry(&mut map, blobs, key, entry, ser::Error::custom)?;
            }
            map.end()
        }
    }

    impl<'de> de::Deserialize<'de> for Entries {
        fn deserialize<D: de::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
            struct Visitor(bool);

            impl<'de> de::Visitor<'de> for Visitor {
                type Value = Entries;

                fn expecting(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
                    formatter.write_str("entries")
                }

                fn visit_map<M: de::MapAccess<'de>>(self, mut map: M) -> Result<Entries, M::Error> {
                    let mut entries = Vec::new();
                    while let Some(key) = map.next_key::<u32>()? {
                        entries.push((key, next_value(&mut map, self.0)?));
                    }
                    Ok(Entries(entries))
                }
            }

            let blobs = expects_blobs(&deserializer);
            deserializer.deserialize_map(Visitor(blobs))
        }
    }

    #[test]
    fn binary_formats_save_bytes_and_restore_them_borrowed_or_not() {
        let bytes = rmp_serde::to_vec(&entries()).unwrap();
        // The entries are binary values of their own, not arrays of fields.
        assert!(bytes.windows(3).any(|window| window == b"one"));
        for restored in [
            rmp_serde::from_slice::<Entries>(&bytes).unwrap(),
            rmp_serde::from_read::<_, Entries>(&bytes[..]).unwrap(),
        ] {
            assert_eq!(restored.0, entries().0);
        }
    }

    #[test]
    fn human_readable_formats_keep_their_entries_readable() {
        let text = serde_json::to_string(&entries()).unwrap();
        assert_eq!(
            text,
            r#"{"1":{"name":"one","numbers":[1,2,3]},"2":{"name":"two","numbers":[]}}"#
        );
        assert_eq!(
            serde_json::from_str::<Entries>(&text).unwrap().0,
            entries().0
        );
    }

    #[test]
    fn a_damaged_entry_is_an_error_with_the_format_error_kept() {
        let mut bytes = rmp_serde::to_vec(&entries()).unwrap();
        // Break the string of the first entry: "one" becomes a length that runs past its entry.
        let at = bytes
            .windows(3)
            .position(|window| window == b"one")
            .unwrap();
        bytes[at - 1] = 0xa9;
        let context = crate::restore::RestoreContext::enter();
        let error = context
            .finish(rmp_serde::from_slice::<Entries>(&bytes))
            .unwrap_err();
        assert_eq!(error.kind(), crate::RestoreErrorKind::Deserialize);
        let mut cause: &dyn std::error::Error = &error;
        while !cause.is::<rmp_serde::decode::Error>() {
            cause = std::error::Error::source(cause)
                .unwrap_or_else(|| panic!("no error of the format among the sources of {error:?}"));
        }
    }
}
