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
//! deserializers a caller uses on either side. The choice is a [`Form`], which the save or the restore of a state is given
//! and gives to each ingredient it saves or restores: it is carried in the call, and is nowhere else.

use std::borrow::Cow;
use std::fmt;

use serde::de::{self, DeserializeOwned};
use serde::ser::{self, SerializeMap};

/// How the entries of the ingredients of a state are, which the state says in its format number: as bytes of their own, or as the
/// fields they are. There are two, and each is a state of a save or of a restore, so a value that says which is not a flag.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Form {
    /// Each entry is the bytes of its own: one value to the format.
    Blobs,
    /// Each entry is the fields it has, as a person reads them.
    Fields,
}

impl Form {
    /// The form that says whether entries are bytes of their own.
    pub const fn of(blobs: bool) -> Self {
        if blobs { Self::Blobs } else { Self::Fields }
    }
}

/// What the save of an ingredient writes its entries with: the [`Form`] the state says, and the bytes of the entry being written, which
/// are put in the buffer the last was, so that it is not grown from nothing for each., and is the ingredient's for the length of its save.
pub(crate) struct Writer {
    form: Form,
    bytes: Vec<u8>,
}

impl Writer {
    pub(crate) const fn new(form: Form) -> Self {
        Self {
            form,
            bytes: Vec::new(),
        }
    }

    /// The form of the entries written.
    pub(crate) const fn form(&self) -> Form {
        self.form
    }

    /// Writes an entry of `map`: as bytes of its own in the form of blobs, or else as it is. `failed` says what an
    /// encoding error becomes, which is where a save keeps the error it was given.
    pub(crate) fn entry<M, K, V>(
        &mut self,
        map: &mut M,
        key: &K,
        value: &V,
        failed: impl FnOnce(rmp_serde::encode::Error) -> M::Error,
    ) -> Result<(), M::Error>
    where
        M: SerializeMap,
        K: ?Sized + serde::Serialize,
        V: ?Sized + serde::Serialize,
    {
        if self.form == Form::Fields {
            return map.serialize_entry(key, value);
        }
        self.bytes.clear();
        rmp_serde::encode::write(&mut self.bytes, value)
            .map_err(failed)
            .and_then(|()| map.serialize_entry(key, &Bytes(&self.bytes)))
    }
}

/// Reads the value of an entry of `map`: from the bytes it was saved as in the form of blobs, or else as it is.
///
/// The bytes that cannot be decoded are a refusal of the restore (see [`crate::restore::Refusal`]), which the format that reads the entries
/// says; the `Err` is the format that the state is read through failing.
pub(crate) fn next_value<'de, M, V>(
    access: &mut M,
    form: Form,
) -> Result<crate::restore::Restored<V>, M::Error>
where
    M: de::MapAccess<'de>,
    V: DeserializeOwned,
{
    if form == Form::Fields {
        return access.next_value().map(Ok);
    }
    let mut bytes = Cow::Borrowed(&[][..]);
    access.next_value_seed(Blob(&mut bytes))?;
    Ok(decode(&bytes))
}

/// Reads the value of an entry of `map` by `seed`: as [`next_value`] does, for a value that is read with something it is given.
pub(crate) fn next_seed<'de, M, S, V>(
    access: &mut M,
    form: Form,
    seed: S,
) -> Result<crate::restore::Restored<V>, M::Error>
where
    M: de::MapAccess<'de>,
    S: for<'a> de::DeserializeSeed<'a, Value = V>,
{
    if form == Form::Fields {
        return access.next_value_seed(seed).map(Ok);
    }
    let mut bytes = Cow::Borrowed(&[][..]);
    access.next_value_seed(Blob(&mut bytes))?;
    Ok(decode_seed(&bytes, seed))
}

/// Reads the value of an entry of `map` by a seed that refuses what it reads as a value (see [`crate::restore::Refusal`]).
pub(crate) fn next_restored_seed<'de, M, S, V>(
    access: &mut M,
    form: Form,
    seed: S,
) -> Result<crate::restore::Restored<V>, M::Error>
where
    M: de::MapAccess<'de>,
    S: for<'a> de::DeserializeSeed<'a, Value = crate::restore::Restored<V>>,
{
    if form == Form::Fields {
        return access.next_value_seed(seed);
    }
    let mut bytes = Cow::Borrowed(&[][..]);
    access.next_value_seed(Blob(&mut bytes))?;
    Ok(decode_seed(&bytes, seed).and_then(|restored| restored))
}

/// Reads a value by `seed` from the bytes of an entry, keeping the error of the format for what restores it.
pub(crate) fn decode_seed<S, V>(bytes: &[u8], seed: S) -> crate::restore::Restored<V>
where
    S: for<'a> de::DeserializeSeed<'a, Value = V>,
{
    let mut deserializer = rmp_serde::Deserializer::from_read_ref(bytes);
    seed.deserialize(&mut deserializer)
        .map_err(crate::restore::Refusal::read)
}

/// The runs of the sets of a table: a list of lists of `(start, length)`.
pub(crate) type Runs = Vec<Vec<(u32, u32)>>;

/// Reads the runs of the sets of a table (see `flatten::SavedSets`): a list of lists of `(start, length)`.
///
/// Of all that a restore reads these are the most numbers, and each is read by Serde's generic path
/// (a tuple visitor and a number visitor, some thirty instructions for a number). From the bytes of an entry
/// they are read here directly, as MessagePack writes a list of lists of pairs of unsigned integers; bytes that are
/// anything else (another encoder's choice of how to write a number, a damaged entry) are read by the generic path, which
/// gives the error or the same runs.
pub(crate) fn next_runs<'de, M>(
    access: &mut M,
    form: Form,
) -> Result<crate::restore::Restored<Runs>, M::Error>
where
    M: de::MapAccess<'de>,
{
    if form == Form::Fields {
        return access.next_value().map(Ok);
    }
    let mut bytes = Cow::Borrowed(&[][..]);
    access.next_value_seed(Blob(&mut bytes))?;
    Ok(match read_runs(&bytes) {
        Some(runs) => Ok(runs),
        None => decode(&bytes),
    })
}

/// The runs of the sets in `bytes`, if they are a packed table (see `set_table`) or are written the way MessagePack's
/// encoder writes the lists of them, which is how every state was that was saved before they were packed.
fn read_runs(bytes: &[u8]) -> Option<Vec<Vec<(u32, u32)>>> {
    if let Some(table) = crate::set_table::unpack_value(bytes) {
        return Some(table);
    }
    let mut at = 0;
    let sets = read_array_len(bytes, &mut at)?;
    // A set is at least a byte, so a length that the bytes cannot hold is a damaged entry, and is not made room for.
    let mut all = Vec::with_capacity(sets.min(bytes.len()));
    for _ in 0..sets {
        let runs = read_array_len(bytes, &mut at)?;
        if runs > bytes.len() - at {
            return None;
        }
        let mut set = Vec::with_capacity(runs);
        for _ in 0..runs {
            if *bytes.get(at)? != 0x92 {
                return None;
            }
            at += 1;
            let start = read_unsigned(bytes, &mut at)?;
            let length = read_unsigned(bytes, &mut at)?;
            set.push((start, length));
        }
        all.push(set);
    }
    (at == bytes.len()).then_some(all)
}

fn read_array_len(bytes: &[u8], at: &mut usize) -> Option<usize> {
    let tag = *bytes.get(*at)?;
    *at += 1;
    match tag {
        0x90..=0x9f => Some(usize::from(tag & 0x0f)),
        0xdc => {
            let n = u16::from_be_bytes(bytes.get(*at..*at + 2)?.try_into().ok()?);
            *at += 2;
            Some(usize::from(n))
        }
        0xdd => {
            let n = u32::from_be_bytes(bytes.get(*at..*at + 4)?.try_into().ok()?);
            *at += 4;
            usize::try_from(n).ok()
        }
        _ => None,
    }
}

fn read_unsigned(bytes: &[u8], at: &mut usize) -> Option<u32> {
    let tag = *bytes.get(*at)?;
    *at += 1;
    match tag {
        0x00..=0x7f => Some(u32::from(tag)),
        0xcc => {
            let n = *bytes.get(*at)?;
            *at += 1;
            Some(u32::from(n))
        }
        0xcd => {
            let n = u16::from_be_bytes(bytes.get(*at..*at + 2)?.try_into().ok()?);
            *at += 2;
            Some(u32::from(n))
        }
        0xce => {
            let n = u32::from_be_bytes(bytes.get(*at..*at + 4)?.try_into().ok()?);
            *at += 4;
            Some(n)
        }
        _ => None,
    }
}

/// Reads a value from the bytes of an entry, keeping the error of the format for what restores it.
pub(crate) fn decode<V>(bytes: &[u8]) -> crate::restore::Restored<V>
where
    V: DeserializeOwned,
{
    rmp_serde::from_slice(bytes).map_err(crate::restore::Refusal::read)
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

    fn encoded(runs: &Vec<Vec<(u32, u32)>>) -> Vec<u8> {
        let mut bytes = Vec::new();
        rmp_serde::encode::write(&mut bytes, runs).unwrap();
        bytes
    }

    #[test]
    fn runs_are_read_as_the_generic_path_reads_them() {
        let numbers = [0, 1, 127, 128, 255, 256, 65_535, 65_536, u32::MAX];
        let mut runs: Vec<Vec<(u32, u32)>> = vec![vec![], vec![(0, 0)]];
        // Sets of every width of length, and of every width of number.
        for width in [1, 15, 16, 17, 300] {
            runs.push(
                (0..width)
                    .map(|at| {
                        (
                            numbers[at % numbers.len()],
                            numbers[(at * 7) % numbers.len()],
                        )
                    })
                    .collect(),
            );
        }
        // More sets than a one-byte length holds.
        runs.extend((0..70_000u32).map(|at| vec![(at, at % 5)]));
        let bytes = encoded(&runs);
        assert_eq!(read_runs(&bytes).as_ref(), Some(&runs));
        assert_eq!(read_runs(&encoded(&Vec::new())), Some(Vec::new()));
    }

    #[test]
    fn runs_that_are_not_written_as_expected_are_left_to_the_generic_path() {
        let runs = vec![vec![(1, 2), (3, 4)], vec![(5, 6)]];
        let bytes = encoded(&runs);
        // Cut short, and with something after.
        assert_eq!(read_runs(&bytes[..bytes.len() - 1]), None);
        let mut longer = bytes.clone();
        longer.push(0);
        assert_eq!(read_runs(&longer), None);
        // A number written wider than needed is the same number, in whatever width the fast path knows...
        let mut wide = vec![0x91, 0x91, 0x92, 0xce, 0, 0, 0, 1, 0x02];
        assert_eq!(read_runs(&wide), Some(vec![vec![(1, 2)]]));
        // ...and a width it does not know (another encoder's) is left to the generic path, which reads it.
        wide = vec![0x91, 0x91, 0x92, 0xcf, 0, 0, 0, 0, 0, 0, 0, 1, 0x02];
        assert_eq!(read_runs(&wide), None);
        assert_eq!(
            decode::<Vec<Vec<(u32, u32)>>>(&wide).ok(),
            Some(vec![vec![(1, 2)]])
        );
        // A length that the bytes cannot hold is not made room for.
        wide = vec![0xdd, 0xff, 0xff, 0xff, 0xff];
        assert_eq!(read_runs(&wide), None);
        wide = vec![0x91, 0xdd, 0xff, 0xff, 0xff, 0xff];
        assert_eq!(read_runs(&wide), None);
    }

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

    /// The entries as a state saves them, in the form it says.
    struct Saving<'a>(&'a Entries, Form);

    impl serde::Serialize for Saving<'_> {
        fn serialize<S: ser::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
            let mut map = serializer.serialize_map(Some(self.0.0.len()))?;
            let mut writer = Writer::new(self.1);
            for (key, entry) in &self.0.0 {
                writer.entry(&mut map, key, entry, ser::Error::custom)?;
            }
            map.end()
        }
    }

    /// The entries as a state restores them, in the form it says.
    struct Loading(Form);

    impl<'de> de::DeserializeSeed<'de> for Loading {
        type Value = crate::restore::Restored<Entries>;

        fn deserialize<D: de::Deserializer<'de>>(
            self,
            deserializer: D,
        ) -> Result<Self::Value, D::Error> {
            struct Visitor(Form);

            impl<'de> de::Visitor<'de> for Visitor {
                type Value = crate::restore::Restored<Entries>;

                fn expecting(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
                    formatter.write_str("entries")
                }

                fn visit_map<M: de::MapAccess<'de>>(
                    self,
                    mut map: M,
                ) -> Result<Self::Value, M::Error> {
                    let mut entries = Vec::new();
                    while let Some(key) = map.next_key::<u32>()? {
                        let entry = crate::restore::refused!(next_value(&mut map, self.0)?);
                        entries.push((key, entry));
                    }
                    Ok(Ok(Entries(entries)))
                }
            }

            deserializer.deserialize_map(Visitor(self.0))
        }
    }

    fn restored<'de, D: de::Deserializer<'de>>(
        form: Form,
        from: D,
    ) -> Result<crate::restore::Restored<Entries>, D::Error> {
        de::DeserializeSeed::deserialize(Loading(form), from)
    }

    /// Saves the entries as a state does: in the form a header says, by the serializer given.
    fn saved(form: Form, save: impl FnOnce(&Saving<'_>) -> Vec<u8>) -> Vec<u8> {
        save(&Saving(&entries(), form))
    }

    #[test]
    fn binary_formats_save_bytes_and_restore_them_borrowed_or_not() {
        let bytes = saved(Form::Blobs, |entries| rmp_serde::to_vec(entries).unwrap());
        // The entries are binary values of their own, not arrays of fields.
        assert!(bytes.windows(3).any(|window| window == b"one"));
        for restored in [
            restored(Form::Blobs, &mut rmp_serde::Deserializer::new(&bytes[..])).unwrap(),
            restored(
                Form::Blobs,
                &mut rmp_serde::Deserializer::from_read_ref(&bytes[..]),
            )
            .unwrap(),
        ] {
            assert_eq!(restored.unwrap().0, entries().0);
        }
    }

    #[test]
    fn human_readable_formats_keep_their_entries_readable() {
        let text = serde_json::to_string(&Saving(&entries(), Form::Fields)).unwrap();
        assert_eq!(
            text,
            r#"{"1":{"name":"one","numbers":[1,2,3]},"2":{"name":"two","numbers":[]}}"#
        );
        let restored =
            restored(Form::Fields, &mut serde_json::Deserializer::from_str(&text)).unwrap();
        assert_eq!(restored.unwrap().0, entries().0);
    }

    /// What a state says is what restores it, whatever the deserializer calls itself: this is a deserializer that says it
    /// is for people to read, given the bytes of a serializer that said it was not.
    #[test]
    fn the_state_says_how_its_entries_are_saved_and_not_the_deserializer() {
        let bytes = saved(Form::Blobs, |entries| rmp_serde::to_vec(entries).unwrap());
        let mut readable = rmp_serde::Deserializer::new(&bytes[..]).with_human_readable();
        let restored_blobs = restored(Form::Blobs, &mut readable).unwrap();
        assert_eq!(restored_blobs.unwrap().0, entries().0);

        let fields = rmp_serde::to_vec(&Saving(&entries(), Form::Fields)).unwrap();
        let restored_fields =
            restored(Form::Fields, &mut rmp_serde::Deserializer::new(&fields[..])).unwrap();
        assert_eq!(restored_fields.unwrap().0, entries().0);
    }

    #[test]
    fn a_damaged_entry_is_an_error_with_the_format_error_kept() {
        let mut bytes = saved(Form::Blobs, |entries| rmp_serde::to_vec(entries).unwrap());
        // Break the string of the first entry: "one" becomes a length that runs past its entry.
        let at = bytes
            .windows(3)
            .position(|window| window == b"one")
            .unwrap();
        bytes[at - 1] = 0xa9;
        let context = crate::restore::RestoreContext::enter();
        let error = context
            .finish(restored(
                Form::Blobs,
                &mut rmp_serde::Deserializer::new(&bytes[..]),
            ))
            .unwrap_err();
        assert_eq!(error.kind(), crate::RestoreErrorKind::Deserialize);
        let mut cause: &dyn std::error::Error = &error;
        while !cause.is::<rmp_serde::decode::Error>() {
            cause = std::error::Error::source(cause)
                .unwrap_or_else(|| panic!("no error of the format among the sources of {error:?}"));
        }
    }
}
