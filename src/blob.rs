//! Entries of a saved ingredient as the bytes of their own, in every format a person does not read.
//!
//! A saved ingredient is a map of entries. Decoded field by field through a format, each entry costs a call
//! for every value in it, through Serde's type erasure and the layer that keeps a format's own errors across it
//! (see `restore::deserializer`). Written as bytes of its own, an entry is one value to the format, and
//! is decoded afterwards by [`rmp_serde`] with the types it has, with no erasure: a restore does a few
//! calls an entry, not a few dozen. The bytes are MessagePack, which is also what values are saved as.
//!
//! A format meant to be read by a person (JSON) keeps its entries as they are. Which of the two a state has is
//! written in it, as its format number, by the serializer that saved its header: a restore does what the state says
//! and not what its own deserializer would have done, so that what was saved restores whichever serializers and
//! deserializers a caller uses on either side. [`Writing`] and [`Reading`] hold the choice while the ingredients of a
//! state are saved or restored, on the thread that does it.

use std::borrow::Cow;
use std::cell::Cell;
use std::fmt;

use serde::de::{self, DeserializeOwned};
use serde::ser::{self, SerializeMap};

thread_local! {
    /// The bytes of the entry being saved.
    static ENTRY: Cell<Vec<u8>> = const { Cell::new(Vec::new()) };
    /// The bytes of a value being saved within an entry.
    static VALUE: Cell<Vec<u8>> = const { Cell::new(Vec::new()) };
    static WRITING: Cell<Option<bool>> = const { Cell::new(None) };
    static READING: Cell<Option<bool>> = const { Cell::new(None) };
}

/// For as long as it is held, ingredients are saved with their entries as bytes of their own, or not, as given.
#[must_use = "the choice holds while this is held"]
pub(crate) struct Writing(Option<bool>);

impl Writing {
    pub(crate) fn enter(blobs: bool) -> Self {
        Self(WRITING.replace(Some(blobs)))
    }
}

impl Drop for Writing {
    fn drop(&mut self) {
        WRITING.set(self.0);
    }
}

/// For as long as it is held, ingredients are restored with their entries as the state says they were saved.
#[must_use = "the choice holds while this is held"]
pub(crate) struct Reading(Option<bool>);

impl Reading {
    pub(crate) fn enter(blobs: bool) -> Self {
        Self(READING.replace(Some(blobs)))
    }
}

impl Drop for Reading {
    fn drop(&mut self) {
        READING.set(self.0);
    }
}

/// Whether the entries of the ingredient being saved are saved as bytes of their own. An ingredient is only saved
/// by a save of a state, which says so (see [`Writing`]).
pub(crate) fn writing() -> bool {
    WRITING
        .get()
        .expect("an ingredient is saved inside the save of a state, which says how its entries are")
}

/// Whether the entries of the ingredient being restored were saved as bytes of their own. An ingredient is only
/// restored by a restore of a state, which says so (see [`Reading`]).
pub(crate) fn reading() -> bool {
    READING.get().expect(
        "an ingredient is restored inside the restore of a state, which says how its entries are",
    )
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
    // The bytes of each entry are written into the buffer the last was, so that it is not grown from nothing for each.
    // It is taken while it is used, so that an entry that is saved within another has a buffer of its own.
    let mut bytes = ENTRY.take();
    bytes.clear();
    let written = rmp_serde::encode::write(&mut bytes, value)
        .map_err(failed)
        .and_then(|()| map.serialize_entry(key, &Bytes(&bytes)));
    ENTRY.set(bytes);
    written
}

/// A buffer for the bytes of a value saved within an entry, which is the one the last such value was written into:
/// it is not grown from nothing for each. It is taken while it is held, so a value saved within another has one of its own.
pub(crate) struct ValueBytes(Vec<u8>);

impl ValueBytes {
    pub(crate) fn take() -> Self {
        let mut bytes = VALUE.take();
        bytes.clear();
        Self(bytes)
    }
}

impl std::ops::Deref for ValueBytes {
    type Target = Vec<u8>;

    fn deref(&self) -> &Vec<u8> {
        &self.0
    }
}

impl std::ops::DerefMut for ValueBytes {
    fn deref_mut(&mut self) -> &mut Vec<u8> {
        &mut self.0
    }
}

impl Drop for ValueBytes {
    fn drop(&mut self) {
        // The thread may be ending: then there is nothing to keep it for.
        let _ = VALUE.try_with(|cell| cell.set(std::mem::take(&mut self.0)));
    }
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
    let mut bytes = Cow::Borrowed(&[][..]);
    access.next_value_seed(Blob(&mut bytes))?;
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

/// Reads the bytes of an entry into the place it is given: borrowed from what is restored when the format lets them
/// be.
///
/// They are put there and not returned, as a seed that returns nothing is not allocated for by the type erasure that
/// the ingredients are restored through, which would be once for each entry.
struct Blob<'a, 'de>(&'a mut Cow<'de, [u8]>);

impl<'de> de::DeserializeSeed<'de> for Blob<'_, 'de> {
    type Value = ();

    fn deserialize<D: de::Deserializer<'de>>(self, deserializer: D) -> Result<(), D::Error> {
        struct Visitor<'a, 'de>(&'a mut Cow<'de, [u8]>);

        impl<'de> de::Visitor<'de> for Visitor<'_, 'de> {
            type Value = ();

            fn expecting(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
                formatter.write_str("the bytes of an entry")
            }

            fn visit_borrowed_bytes<E: de::Error>(self, bytes: &'de [u8]) -> Result<(), E> {
                *self.0 = Cow::Borrowed(bytes);
                Ok(())
            }

            fn visit_bytes<E: de::Error>(self, bytes: &[u8]) -> Result<(), E> {
                *self.0 = Cow::Owned(bytes.to_vec());
                Ok(())
            }

            fn visit_byte_buf<E: de::Error>(self, bytes: Vec<u8>) -> Result<(), E> {
                *self.0 = Cow::Owned(bytes);
                Ok(())
            }
        }

        deserializer.deserialize_bytes(Visitor(self.0))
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
            let blobs = writing();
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

            deserializer.deserialize_map(Visitor(reading()))
        }
    }

    /// Saves the entries as a state does: with the choice a header says, by the serializer given.
    fn saved(blobs: bool, save: impl FnOnce(&Entries) -> Vec<u8>) -> Vec<u8> {
        let _writing = Writing::enter(blobs);
        save(&entries())
    }

    #[test]
    fn binary_formats_save_bytes_and_restore_them_borrowed_or_not() {
        let bytes = saved(true, |entries| rmp_serde::to_vec(entries).unwrap());
        // The entries are binary values of their own, not arrays of fields.
        assert!(bytes.windows(3).any(|window| window == b"one"));
        let _reading = Reading::enter(true);
        for restored in [
            rmp_serde::from_slice::<Entries>(&bytes).unwrap(),
            rmp_serde::from_read::<_, Entries>(&bytes[..]).unwrap(),
        ] {
            assert_eq!(restored.0, entries().0);
        }
    }

    #[test]
    fn human_readable_formats_keep_their_entries_readable() {
        let text = {
            let _writing = Writing::enter(false);
            serde_json::to_string(&entries()).unwrap()
        };
        assert_eq!(
            text,
            r#"{"1":{"name":"one","numbers":[1,2,3]},"2":{"name":"two","numbers":[]}}"#
        );
        let _reading = Reading::enter(false);
        assert_eq!(
            serde_json::from_str::<Entries>(&text).unwrap().0,
            entries().0
        );
    }

    /// What a state says is what restores it, whatever the deserializer calls itself: this is a deserializer that says it
    /// is for people to read, given the bytes of a serializer that said it was not.
    #[test]
    fn the_state_says_how_its_entries_are_saved_and_not_the_deserializer() {
        let bytes = saved(true, |entries| rmp_serde::to_vec(entries).unwrap());
        let _reading = Reading::enter(true);
        let mut readable = rmp_serde::Deserializer::new(&bytes[..]).with_human_readable();
        let restored = <Entries as serde::Deserialize>::deserialize(&mut readable).unwrap();
        assert_eq!(restored.0, entries().0);

        let fields = {
            let _writing = Writing::enter(false);
            rmp_serde::to_vec(&entries()).unwrap()
        };
        let _reading = Reading::enter(false);
        let restored = rmp_serde::from_slice::<Entries>(&fields).unwrap();
        assert_eq!(restored.0, entries().0);
    }

    #[test]
    fn a_damaged_entry_is_an_error_with_the_format_error_kept() {
        let mut bytes = saved(true, |entries| rmp_serde::to_vec(entries).unwrap());
        // Break the string of the first entry: "one" becomes a length that runs past its entry.
        let at = bytes
            .windows(3)
            .position(|window| window == b"one")
            .unwrap();
        bytes[at - 1] = 0xa9;
        let _reading = Reading::enter(true);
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
