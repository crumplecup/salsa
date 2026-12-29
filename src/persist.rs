//! Values that are saved and restored with the rows of the database they are in.
//!
//! A value that names rows has to be given the table to name them in, and serde gives a `Serialize` impl a serializer and nothing else.
//! [`Persist`] is the shape of serde's two traits with the context in the call: [`Persist::save`] is given the [`RowWriter`] of the save,
//! and [`Persist::load`] the [`RowReader`] of the restore. A value that is made of parts passes the context to each of them (through
//! [`Saving`] and [`Loading`], which are what a serde container is given in place of a part), so no part finds the table
//! anywhere but in the call that it is in.
//!
//! A type that names no rows and already has serde's two traits does not write anything of its own: [`Serde`] is its
//! [`Persist`], and the macros pick it for the output of a persisted query when the output is not [`Persist`].

use std::marker::PhantomData;
use std::sync::Arc;

use serde::de::{DeserializeOwned, DeserializeSeed, EnumAccess, SeqAccess, VariantAccess, Visitor};
use serde::ser::{SerializeSeq, SerializeTuple};
use serde::{Deserializer, Serialize, Serializer};

use crate::rows::{RowReader, RowWriter};

/// A value that is saved and restored with the rows of its database.
pub trait Persist: Sized {
    /// Writes the value to `serializer`, naming parts as rows of `rows` where it is worth it.
    ///
    /// # Errors
    ///
    /// As the serializer says.
    fn save<S: Serializer>(&self, rows: &RowWriter<'_>, serializer: S) -> Result<S::Ok, S::Error>;

    /// Reads a value that [`save`](Self::save) wrote, finding the rows it names in `rows`.
    ///
    /// # Errors
    ///
    /// As the deserializer says, or if the value names a row that `rows` does not have.
    fn load<'de, D: Deserializer<'de>>(
        rows: &RowReader<'_>,
        deserializer: D,
    ) -> Result<Self, D::Error>;
}

/// A part of a value that is saved, as a container that serde writes it is given it: it writes the part with the context of the save.
pub struct Saving<'a, 't, T: ?Sized>(pub &'a T, pub &'a RowWriter<'t>);

impl<T: Persist> Serialize for Saving<'_, '_, T> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.0.save(self.1, serializer)
    }
}

/// A part of a value that is restored, as a container that serde reads it is given it: it reads the part with the context of the
/// restore.
pub struct Loading<'a, 't, T>(pub &'a RowReader<'t>, PhantomData<fn() -> T>);

impl<'a, 't, T> Loading<'a, 't, T> {
    pub fn new(rows: &'a RowReader<'t>) -> Self {
        Self(rows, PhantomData)
    }
}

impl<'de, T: Persist> DeserializeSeed<'de> for Loading<'_, '_, T> {
    type Value = T;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<T, D::Error> {
        T::load(self.0, deserializer)
    }
}

/// A value with serde's traits that names no rows: written as serde writes it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Serde<T>(pub T);

impl<T: Serialize + DeserializeOwned> Persist for Serde<T> {
    fn save<S: Serializer>(&self, _: &RowWriter<'_>, serializer: S) -> Result<S::Ok, S::Error> {
        self.0.serialize(serializer)
    }

    fn load<'de, D: Deserializer<'de>>(
        _: &RowReader<'_>,
        deserializer: D,
    ) -> Result<Self, D::Error> {
        T::deserialize(deserializer).map(Serde)
    }
}

macro_rules! persist_by_serde {
    ($($ty:ty),* $(,)?) => {$(
        impl Persist for $ty {
            fn save<S: Serializer>(&self, _: &RowWriter<'_>, serializer: S) -> Result<S::Ok, S::Error> {
                Serialize::serialize(self, serializer)
            }

            fn load<'de, D: Deserializer<'de>>(
                _: &RowReader<'_>,
                deserializer: D,
            ) -> Result<Self, D::Error> {
                serde::Deserialize::deserialize(deserializer)
            }
        }
    )*};
}

persist_by_serde!(
    (),
    bool,
    char,
    u8,
    u16,
    u32,
    u64,
    u128,
    usize,
    i8,
    i16,
    i32,
    i64,
    i128,
    isize,
    f32,
    f64,
    String,
    crate::Failed,
);

/// What a tracked function returns: the value or the error, told apart by a tag, as serde tells a `Result` apart. A pair of which
/// one half is there would not do: there is no telling `Some` of nothing, as `Ok(None)` and `Ok(())` are, from `None`.
impl<T: Persist, E: Persist> Persist for Result<T, E> {
    fn save<S: Serializer>(&self, rows: &RowWriter<'_>, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Ok(value) => {
                serializer.serialize_newtype_variant("Result", 0, "Ok", &Saving(value, rows))
            }
            Err(error) => {
                serializer.serialize_newtype_variant("Result", 1, "Err", &Saving(error, rows))
            }
        }
    }

    fn load<'de, D: Deserializer<'de>>(
        rows: &RowReader<'_>,
        deserializer: D,
    ) -> Result<Self, D::Error> {
        #[derive(serde::Deserialize)]
        enum Side {
            #[serde(rename = "Ok")]
            Value,
            #[serde(rename = "Err")]
            Error,
        }

        struct ResultVisitor<'a, 't, T, E>(&'a RowReader<'t>, PhantomData<fn() -> (T, E)>);

        impl<'de, T: Persist, E: Persist> Visitor<'de> for ResultVisitor<'_, '_, T, E> {
            type Value = Result<T, E>;

            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a result")
            }

            fn visit_enum<A: EnumAccess<'de>>(self, data: A) -> Result<Self::Value, A::Error> {
                match data.variant()? {
                    (Side::Value, variant) => variant
                        .newtype_variant_seed(Loading::<T>::new(self.0))
                        .map(Ok),
                    (Side::Error, variant) => variant
                        .newtype_variant_seed(Loading::<E>::new(self.0))
                        .map(Err),
                }
            }
        }

        deserializer.deserialize_enum("Result", &["Ok", "Err"], ResultVisitor(rows, PhantomData))
    }
}

impl<T: Persist> Persist for Box<T> {
    fn save<S: Serializer>(&self, rows: &RowWriter<'_>, serializer: S) -> Result<S::Ok, S::Error> {
        (**self).save(rows, serializer)
    }

    fn load<'de, D: Deserializer<'de>>(
        rows: &RowReader<'_>,
        deserializer: D,
    ) -> Result<Self, D::Error> {
        T::load(rows, deserializer).map(Box::new)
    }
}

impl<T: Persist> Persist for Arc<T> {
    fn save<S: Serializer>(&self, rows: &RowWriter<'_>, serializer: S) -> Result<S::Ok, S::Error> {
        (**self).save(rows, serializer)
    }

    fn load<'de, D: Deserializer<'de>>(
        rows: &RowReader<'_>,
        deserializer: D,
    ) -> Result<Self, D::Error> {
        T::load(rows, deserializer).map(Arc::new)
    }
}

impl<T: Persist> Persist for Option<T> {
    fn save<S: Serializer>(&self, rows: &RowWriter<'_>, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            None => serializer.serialize_none(),
            Some(value) => serializer.serialize_some(&Saving(value, rows)),
        }
    }

    fn load<'de, D: Deserializer<'de>>(
        rows: &RowReader<'_>,
        deserializer: D,
    ) -> Result<Self, D::Error> {
        struct OptionVisitor<'a, 't, T>(&'a RowReader<'t>, PhantomData<fn() -> T>);

        impl<'de, T: Persist> Visitor<'de> for OptionVisitor<'_, '_, T> {
            type Value = Option<T>;

            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("an option")
            }

            fn visit_none<E: serde::de::Error>(self) -> Result<Self::Value, E> {
                Ok(None)
            }

            fn visit_unit<E: serde::de::Error>(self) -> Result<Self::Value, E> {
                Ok(None)
            }

            fn visit_some<D: Deserializer<'de>>(
                self,
                deserializer: D,
            ) -> Result<Self::Value, D::Error> {
                T::load(self.0, deserializer).map(Some)
            }
        }

        deserializer.deserialize_option(OptionVisitor(rows, PhantomData))
    }
}

impl<T: Persist> Persist for Vec<T> {
    fn save<S: Serializer>(&self, rows: &RowWriter<'_>, serializer: S) -> Result<S::Ok, S::Error> {
        let mut seq = serializer.serialize_seq(Some(self.len()))?;
        for element in self {
            seq.serialize_element(&Saving(element, rows))?;
        }
        seq.end()
    }

    fn load<'de, D: Deserializer<'de>>(
        rows: &RowReader<'_>,
        deserializer: D,
    ) -> Result<Self, D::Error> {
        struct VecVisitor<'a, 't, T>(&'a RowReader<'t>, PhantomData<fn() -> T>);

        impl<'de, T: Persist> Visitor<'de> for VecVisitor<'_, '_, T> {
            type Value = Vec<T>;

            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a sequence")
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                // A length that a file claims is not trusted for what is reserved.
                let mut values = Vec::with_capacity(seq.size_hint().unwrap_or(0).min(4096));
                while let Some(value) = seq.next_element_seed(Loading::<T>::new(self.0))? {
                    values.push(value);
                }
                Ok(values)
            }
        }

        deserializer.deserialize_seq(VecVisitor(rows, PhantomData))
    }
}

macro_rules! persist_tuple {
    ($len:expr; $($name:ident $at:tt),+) => {
        impl<$($name: Persist),+> Persist for ($($name,)+) {
            fn save<S: Serializer>(&self, rows: &RowWriter<'_>, serializer: S) -> Result<S::Ok, S::Error> {
                let mut tuple = serializer.serialize_tuple($len)?;
                $(tuple.serialize_element(&Saving(&self.$at, rows))?;)+
                tuple.end()
            }

            fn load<'de, De: Deserializer<'de>>(
                rows: &RowReader<'_>,
                deserializer: De,
            ) -> Result<Self, De::Error> {
                struct TupleVisitor<'a, 't, $($name),+>(&'a RowReader<'t>, PhantomData<fn() -> ($($name,)+)>);

                impl<'de, $($name: Persist),+> Visitor<'de> for TupleVisitor<'_, '_, $($name),+> {
                    type Value = ($($name,)+);

                    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                        write!(f, "a tuple of {}", $len)
                    }

                    fn visit_seq<Seq: SeqAccess<'de>>(self, mut seq: Seq) -> Result<Self::Value, Seq::Error> {
                        Ok(($(
                            seq.next_element_seed(Loading::<$name>::new(self.0))?
                                .ok_or_else(|| serde::de::Error::invalid_length($at, &self))?,
                        )+))
                    }
                }

                deserializer.deserialize_tuple($len, TupleVisitor(rows, PhantomData))
            }
        }
    };
}

persist_tuple!(1; A 0);
persist_tuple!(2; A 0, B 1);
persist_tuple!(3; A 0, B 1, C 2);
persist_tuple!(4; A 0, B 1, C 2, D 3);

/// How the macros write and read the output of a persisted query: as [`Persist`] where it is, and as serde where it is not.
///
/// The choice is made where the output type is known, by what it implements (a method that takes `&self` of a value is found
/// before one that takes `&&self` of it), so an output that is both is [`Persist`].
#[doc(hidden)]
pub mod dispatch {
    use std::marker::PhantomData;

    use serde::{Deserializer, Serializer};

    use super::Persist;
    use crate::rows::{RowReader, RowWriter};

    pub struct SaveOf<'a, T>(pub &'a T);

    pub trait SaveByPersist<T> {
        fn save_value<S: Serializer>(
            &self,
            rows: &RowWriter<'_>,
            serializer: S,
        ) -> Result<S::Ok, S::Error>;
    }

    impl<T: Persist> SaveByPersist<T> for SaveOf<'_, T> {
        fn save_value<S: Serializer>(
            &self,
            rows: &RowWriter<'_>,
            serializer: S,
        ) -> Result<S::Ok, S::Error> {
            self.0.save(rows, serializer)
        }
    }

    pub trait SaveBySerde<T> {
        fn save_value<S: Serializer>(
            &self,
            rows: &RowWriter<'_>,
            serializer: S,
        ) -> Result<S::Ok, S::Error>;
    }

    impl<T: serde::Serialize> SaveBySerde<T> for &SaveOf<'_, T> {
        fn save_value<S: Serializer>(
            &self,
            _: &RowWriter<'_>,
            serializer: S,
        ) -> Result<S::Ok, S::Error> {
            self.0.serialize(serializer)
        }
    }

    pub struct LoadOf<T>(PhantomData<fn() -> T>);

    impl<T> LoadOf<T> {
        pub const fn new() -> Self {
            Self(PhantomData)
        }
    }

    impl<T> Default for LoadOf<T> {
        fn default() -> Self {
            Self::new()
        }
    }

    pub trait LoadByPersist<T> {
        fn load_value<'de, D: Deserializer<'de>>(
            &self,
            rows: &RowReader<'_>,
            deserializer: D,
        ) -> Result<T, D::Error>;
    }

    impl<T: Persist> LoadByPersist<T> for LoadOf<T> {
        fn load_value<'de, D: Deserializer<'de>>(
            &self,
            rows: &RowReader<'_>,
            deserializer: D,
        ) -> Result<T, D::Error> {
            T::load(rows, deserializer)
        }
    }

    pub trait LoadBySerde<T> {
        fn load_value<'de, D: Deserializer<'de>>(
            &self,
            rows: &RowReader<'_>,
            deserializer: D,
        ) -> Result<T, D::Error>;
    }

    impl<T: serde::de::DeserializeOwned> LoadBySerde<T> for &LoadOf<T> {
        fn load_value<'de, D: Deserializer<'de>>(
            &self,
            _: &RowReader<'_>,
            deserializer: D,
        ) -> Result<T, D::Error> {
            <T as serde::Deserialize>::deserialize(deserializer)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rows::{RowReader, RowTable, RowWriter};

    /// What is written is read back, with the table that the write was given.
    fn round_trip<T: Persist + PartialEq + std::fmt::Debug>(value: &T) {
        let table = RowTable::new();
        let bytes = {
            let rows = RowWriter::into_table(&table);
            let mut bytes = Vec::new();
            value
                .save(&rows, &mut rmp_serde::Serializer::new(&mut bytes))
                .unwrap();
            bytes
        };
        let rows = RowReader::of_table(&table);
        let read = T::load(&rows, &mut rmp_serde::Deserializer::from_read_ref(&bytes)).unwrap();
        assert_eq!(&read, value);
    }

    #[test]
    fn what_is_made_of_parts_is_read_back_as_it_was_written() {
        round_trip(&vec![Some(1u32), None, Some(3)]);
        round_trip(&(
            String::from("a"),
            7u8,
            Some(Box::new(5i64)),
            Arc::new(vec![1.5f64]),
        ));
        round_trip(&Vec::<(u8, bool)>::new());
    }

    #[test]
    fn a_value_with_serde_traits_is_a_part_with_the_adapter() {
        let map = std::collections::BTreeMap::from([(1u8, 2u8)]);
        round_trip(&vec![Serde(map.clone()), Serde(map)]);
    }
}
