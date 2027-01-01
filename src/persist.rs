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

/// What a value says of the slots of the database that it holds, to whoever asks (see [`Persist::held`]).
pub trait Holds {
    /// The value holds a handle to the slot `id`.
    fn handle(&mut self, id: crate::Id);

    /// The value holds a pin on the slot `id`: a handle that keeps it alive.
    fn pinned(&mut self, id: crate::Id);
}

/// A value that is saved and restored with the rows of its database.
pub trait Persist: Sized {
    /// Says each slot of the database that the value holds: a handle is said by the one that is the handle, and a value that is made of
    /// parts says each of them. It is a method of its own and not what [`save`](Self::save) writes, so that it is a visit of the value
    /// and not a reading of bytes.
    fn held<H: Holds>(&self, holds: &mut H);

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
    fn held<H: Holds>(&self, _: &mut H) {}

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
            fn held<H: Holds>(&self, _: &mut H) {}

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
);

/// What a tracked function returns: the value or the error, told apart by a tag, as serde tells a `Result` apart. A pair of which
/// one half is there would not do: there is no telling `Some` of nothing, as `Ok(None)` and `Ok(())` are, from `None`.
impl<T: Persist, E: Persist> Persist for Result<T, E> {
    fn held<H: Holds>(&self, holds: &mut H) {
        match self {
            Ok(value) => value.held(holds),
            Err(error) => error.held(holds),
        }
    }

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
    fn held<H: Holds>(&self, holds: &mut H) {
        (**self).held(holds);
    }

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
    fn held<H: Holds>(&self, holds: &mut H) {
        (**self).held(holds);
    }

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
    fn held<H: Holds>(&self, holds: &mut H) {
        if let Some(value) = self {
            value.held(holds);
        }
    }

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
    fn held<H: Holds>(&self, holds: &mut H) {
        for element in self {
            element.held(holds);
        }
    }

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
            fn held<Hs: Holds>(&self, holds: &mut Hs) {
                $(self.$at.held(holds);)+
            }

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

    use serde::de::{DeserializeSeed, SeqAccess, Visitor};
    use serde::ser::SerializeTuple as _;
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

    pub struct HeldOf<'a, T>(pub &'a T);

    pub trait HeldByPersist<T> {
        fn held_value<H: super::Holds>(&self, holds: &mut H);
    }

    impl<T: Persist> HeldByPersist<T> for HeldOf<'_, T> {
        fn held_value<H: super::Holds>(&self, holds: &mut H) {
            self.0.held(holds);
        }
    }

    /// A value that is written as serde writes it holds no slot: a handle is not written by serde.
    pub trait HeldBySerde<T> {
        fn held_value<H: super::Holds>(&self, holds: &mut H);
    }

    impl<T: serde::Serialize> HeldBySerde<T> for &HeldOf<'_, T> {
        fn held_value<H: super::Holds>(&self, _: &mut H) {}
    }

    /// How one part of a value is written and read: by [`Persist`] where it is, and as serde writes it where it is not. The choice is made
    /// where the part's type is known (see [`ModeOf`]) and is a value, so code that is generic over the parts (the tuples of
    /// [`Modes`]) does not choose.
    pub trait Mode<T> {
        fn save<S: Serializer>(
            value: &T,
            rows: &RowWriter<'_>,
            serializer: S,
        ) -> Result<S::Ok, S::Error>;

        fn load<'de, D: Deserializer<'de>>(
            rows: &RowReader<'_>,
            deserializer: D,
        ) -> Result<T, D::Error>;

        fn held<H: super::Holds>(value: &T, holds: &mut H);
    }

    /// A part that is [`Persist`].
    #[derive(Clone, Copy, Debug, Default)]
    pub struct ByPersist;

    /// A part that is written as serde writes it, and holds no slot (a handle is not written by serde).
    #[derive(Clone, Copy, Debug, Default)]
    pub struct BySerde;

    impl<T: Persist> Mode<T> for ByPersist {
        fn save<S: Serializer>(
            value: &T,
            rows: &RowWriter<'_>,
            serializer: S,
        ) -> Result<S::Ok, S::Error> {
            value.save(rows, serializer)
        }

        fn load<'de, D: Deserializer<'de>>(
            rows: &RowReader<'_>,
            deserializer: D,
        ) -> Result<T, D::Error> {
            T::load(rows, deserializer)
        }

        fn held<H: super::Holds>(value: &T, holds: &mut H) {
            value.held(holds);
        }
    }

    impl<T: serde::Serialize + serde::de::DeserializeOwned> Mode<T> for BySerde {
        fn save<S: Serializer>(
            value: &T,
            _: &RowWriter<'_>,
            serializer: S,
        ) -> Result<S::Ok, S::Error> {
            value.serialize(serializer)
        }

        fn load<'de, D: Deserializer<'de>>(
            _: &RowReader<'_>,
            deserializer: D,
        ) -> Result<T, D::Error> {
            <T as serde::Deserialize>::deserialize(deserializer)
        }

        fn held<H: super::Holds>(_: &T, _: &mut H) {}
    }

    /// Asks for the [`Mode`] of `T`: `ModeOf::<T>::new().mode()` is [`ByPersist`] where `T` is `Persist` and [`BySerde`] where it is serde's (a
    /// method that takes `&self` of a value is found before one that takes `&&self` of it, so a type that is both is `Persist`).
    pub struct ModeOf<T>(PhantomData<fn() -> T>);

    impl<T> ModeOf<T> {
        pub const fn new() -> Self {
            Self(PhantomData)
        }
    }

    impl<T> Default for ModeOf<T> {
        fn default() -> Self {
            Self::new()
        }
    }

    pub trait ModeByPersist {
        fn mode(&self) -> ByPersist;
    }

    impl<T: Persist> ModeByPersist for ModeOf<T> {
        fn mode(&self) -> ByPersist {
            ByPersist
        }
    }

    pub trait ModeBySerde {
        fn mode(&self) -> BySerde;
    }

    impl<T: serde::Serialize + serde::de::DeserializeOwned> ModeBySerde for &ModeOf<T> {
        fn mode(&self) -> BySerde {
            BySerde
        }
    }

    /// A part of a value, as a container that serde writes is given it, written by the mode `M`.
    struct Saved<'a, 't, T, M>(&'a T, &'a RowWriter<'t>, PhantomData<fn() -> M>);

    impl<T, M: Mode<T>> serde::Serialize for Saved<'_, '_, T, M> {
        fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
            M::save(self.0, self.1, serializer)
        }
    }

    /// A part of a value, as a container that serde reads is given it, read by the mode `M`.
    struct Loaded<'a, 't, T, M>(&'a RowReader<'t>, PhantomData<fn() -> (T, M)>);

    impl<'de, T, M: Mode<T>> DeserializeSeed<'de> for Loaded<'_, '_, T, M> {
        type Value = T;

        fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<T, D::Error> {
            M::load(self.0, deserializer)
        }
    }

    /// The modes of the parts of a value `F` that is made of parts: a tuple of them for a tuple of parts, a mode for a value that is one
    /// part. Written as a tuple of the parts is, which is how the fields of a struct and the arguments of a query are.
    pub trait Modes<F> {
        fn save<S: Serializer>(
            &self,
            value: &F,
            rows: &RowWriter<'_>,
            serializer: S,
        ) -> Result<S::Ok, S::Error>;

        fn load<'de, D: Deserializer<'de>>(
            &self,
            rows: &RowReader<'_>,
            deserializer: D,
        ) -> Result<F, D::Error>;

        fn held<H: super::Holds>(&self, value: &F, holds: &mut H);
    }

    /// A value that is one part.
    impl<T, M: Mode<T>> Modes<T> for M {
        fn save<S: Serializer>(
            &self,
            value: &T,
            rows: &RowWriter<'_>,
            serializer: S,
        ) -> Result<S::Ok, S::Error> {
            M::save(value, rows, serializer)
        }

        fn load<'de, D: Deserializer<'de>>(
            &self,
            rows: &RowReader<'_>,
            deserializer: D,
        ) -> Result<T, D::Error> {
            M::load(rows, deserializer)
        }

        fn held<H: super::Holds>(&self, value: &T, holds: &mut H) {
            M::held(value, holds);
        }
    }

    /// A value that has no part is written as a unit is.
    impl Modes<()> for () {
        fn save<S: Serializer>(
            &self,
            _: &(),
            _: &RowWriter<'_>,
            serializer: S,
        ) -> Result<S::Ok, S::Error> {
            serializer.serialize_unit()
        }

        fn load<'de, D: Deserializer<'de>>(
            &self,
            _: &RowReader<'_>,
            deserializer: D,
        ) -> Result<(), D::Error> {
            <() as serde::Deserialize>::deserialize(deserializer)
        }

        fn held<H: super::Holds>(&self, _: &(), _: &mut H) {}
    }

    macro_rules! modes_of_tuple {
        ($len:expr; $($mode:ident $name:ident $at:tt),+) => {
            impl<$($name, $mode: Mode<$name>),+> Modes<($($name,)+)> for ($($mode,)+) {
                fn save<S: Serializer>(
                    &self,
                    value: &($($name,)+),
                    rows: &RowWriter<'_>,
                    serializer: S,
                ) -> Result<S::Ok, S::Error> {
                    let mut tuple = serializer.serialize_tuple($len)?;
                    $(tuple.serialize_element(&Saved::<$name, $mode>(&value.$at, rows, PhantomData))?;)+
                    tuple.end()
                }

                fn load<'de, De: Deserializer<'de>>(
                    &self,
                    rows: &RowReader<'_>,
                    deserializer: De,
                ) -> Result<($($name,)+), De::Error> {
                    struct TupleVisitor<'a, 't, $($name, $mode),+>(
                        &'a RowReader<'t>,
                        PhantomData<fn() -> ($($name, $mode,)+)>,
                    );

                    impl<'de, $($name, $mode: Mode<$name>),+> Visitor<'de> for TupleVisitor<'_, '_, $($name, $mode),+> {
                        type Value = ($($name,)+);

                        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                            write!(f, "a tuple of {}", $len)
                        }

                        fn visit_seq<Seq: SeqAccess<'de>>(
                            self,
                            mut seq: Seq,
                        ) -> Result<Self::Value, Seq::Error> {
                            Ok(($(
                                seq.next_element_seed(Loaded::<$name, $mode>(self.0, PhantomData))?
                                    .ok_or_else(|| serde::de::Error::invalid_length($at, &self))?,
                            )+))
                        }
                    }

                    deserializer.deserialize_tuple($len, TupleVisitor::<$($name, $mode),+>(rows, PhantomData))
                }

                fn held<Hs: super::Holds>(&self, value: &($($name,)+), holds: &mut Hs) {
                    $($mode::held(&value.$at, holds);)+
                }
            }
        };
    }

    modes_of_tuple!(1; M0 A0 0);
    modes_of_tuple!(2; M0 A0 0, M1 A1 1);
    modes_of_tuple!(3; M0 A0 0, M1 A1 1, M2 A2 2);
    modes_of_tuple!(4; M0 A0 0, M1 A1 1, M2 A2 2, M3 A3 3);
    modes_of_tuple!(5; M0 A0 0, M1 A1 1, M2 A2 2, M3 A3 3, M4 A4 4);
    modes_of_tuple!(6; M0 A0 0, M1 A1 1, M2 A2 2, M3 A3 3, M4 A4 4, M5 A5 5);
    modes_of_tuple!(7; M0 A0 0, M1 A1 1, M2 A2 2, M3 A3 3, M4 A4 4, M5 A5 5, M6 A6 6);
    modes_of_tuple!(8; M0 A0 0, M1 A1 1, M2 A2 2, M3 A3 3, M4 A4 4, M5 A5 5, M6 A6 6, M7 A7 7);
    modes_of_tuple!(9; M0 A0 0, M1 A1 1, M2 A2 2, M3 A3 3, M4 A4 4, M5 A5 5, M6 A6 6, M7 A7 7, M8 A8 8);
    modes_of_tuple!(10; M0 A0 0, M1 A1 1, M2 A2 2, M3 A3 3, M4 A4 4, M5 A5 5, M6 A6 6, M7 A7 7, M8 A8 8, M9 A9 9);
    modes_of_tuple!(11; M0 A0 0, M1 A1 1, M2 A2 2, M3 A3 3, M4 A4 4, M5 A5 5, M6 A6 6, M7 A7 7, M8 A8 8, M9 A9 9, M10 A10 10);
    modes_of_tuple!(12; M0 A0 0, M1 A1 1, M2 A2 2, M3 A3 3, M4 A4 4, M5 A5 5, M6 A6 6, M7 A7 7, M8 A8 8, M9 A9 9, M10 A10 10, M11 A11 11);
    modes_of_tuple!(13; M0 A0 0, M1 A1 1, M2 A2 2, M3 A3 3, M4 A4 4, M5 A5 5, M6 A6 6, M7 A7 7, M8 A8 8, M9 A9 9, M10 A10 10, M11 A11 11, M12 A12 12);
    modes_of_tuple!(14; M0 A0 0, M1 A1 1, M2 A2 2, M3 A3 3, M4 A4 4, M5 A5 5, M6 A6 6, M7 A7 7, M8 A8 8, M9 A9 9, M10 A10 10, M11 A11 11, M12 A12 12, M13 A13 13);
    modes_of_tuple!(15; M0 A0 0, M1 A1 1, M2 A2 2, M3 A3 3, M4 A4 4, M5 A5 5, M6 A6 6, M7 A7 7, M8 A8 8, M9 A9 9, M10 A10 10, M11 A11 11, M12 A12 12, M13 A13 13, M14 A14 14);
    modes_of_tuple!(16; M0 A0 0, M1 A1 1, M2 A2 2, M3 A3 3, M4 A4 4, M5 A5 5, M6 A6 6, M7 A7 7, M8 A8 8, M9 A9 9, M10 A10 10, M11 A11 11, M12 A12 12, M13 A13 13, M14 A14 14, M15 A15 15);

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

/// Defines the value of an entry of a saved struct ingredient and the seed that reads it: a struct of the fields that are plain serde's
/// (`before` the fields of the struct and `after` them, in the order they are written in) and the fields of the struct, which are read
/// with the reader they are given, as the configuration `$Bound` says.
///
/// The value is written as a struct (an array to the formats that write structs as arrays, and a map to the others), so it is read from
/// either.
macro_rules! saved_value {
    (
        $(#[$meta:meta])*
        $vis:vis struct $Value:ident / $Seed:ident<$C:ident: $Bound:path> as $name:literal {
            before { $($before:ident : $before_ty:ty),* $(,)? }
            after { $($after:ident : $after_ty:ty),* $(,)? }
        }
    ) => {
        $(#[$meta])*
        $vis struct $Value<$C: $Bound> {
            $($before: $before_ty,)*
            fields: <$C as $Bound>::Fields,
            $($after: $after_ty,)*
        }

        /// Reads the value of an entry, with the reader that its fields are read with.
        $vis struct $Seed<'a, 't, $C: $Bound>(
            &'a $crate::rows::RowReader<'t>,
            ::std::marker::PhantomData<fn() -> $C>,
        );

        impl<'a, 't, $C: $Bound> $Seed<'a, 't, $C> {
            $vis fn new(rows: &'a $crate::rows::RowReader<'t>) -> Self {
                Self(rows, ::std::marker::PhantomData)
            }
        }

        impl<'de, $C: $Bound> ::serde::de::DeserializeSeed<'de> for $Seed<'_, '_, $C> {
            type Value = $Value<$C>;

            fn deserialize<D: ::serde::Deserializer<'de>>(self, deserializer: D) -> Result<$Value<$C>, D::Error> {
                deserializer.deserialize_struct(
                    $name,
                    &[$(stringify!($before),)* "fields", $(stringify!($after)),*],
                    self,
                )
            }
        }

        impl<'de, $C: $Bound> ::serde::de::Visitor<'de> for $Seed<'_, '_, $C> {
            type Value = $Value<$C>;

            fn expecting(&self, f: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
                f.write_str(concat!("the value of an entry of ", $name))
            }

            #[allow(unused_assignments)]
            fn visit_seq<A: ::serde::de::SeqAccess<'de>>(self, mut seq: A) -> Result<$Value<$C>, A::Error> {
                let mut at = 0_usize;
                $(
                    let $before: $before_ty = seq
                        .next_element()?
                        .ok_or_else(|| ::serde::de::Error::invalid_length(at, &self))?;
                    at += 1;
                )*
                let fields = seq
                    .next_element_seed(Fields::<$C>(self.0, ::std::marker::PhantomData))?
                    .ok_or_else(|| ::serde::de::Error::invalid_length(at, &self))?;
                at += 1;
                $(
                    let $after: $after_ty = seq
                        .next_element()?
                        .ok_or_else(|| ::serde::de::Error::invalid_length(at, &self))?;
                    at += 1;
                )*
                Ok($Value { $($before,)* fields, $($after,)* })
            }

            fn visit_map<A: ::serde::de::MapAccess<'de>>(self, mut map: A) -> Result<$Value<$C>, A::Error> {
                $(let mut $before: Option<$before_ty> = None;)*
                let mut fields: Option<<$C as $Bound>::Fields> = None;
                $(let mut $after: Option<$after_ty> = None;)*
                while let Some(key) = map.next_key::<String>()? {
                    $(
                        if key == stringify!($before) {
                            $before = Some(map.next_value()?);
                            continue;
                        }
                    )*
                    if key == "fields" {
                        fields = Some(map.next_value_seed(Fields::<$C>(self.0, ::std::marker::PhantomData))?);
                        continue;
                    }
                    $(
                        if key == stringify!($after) {
                            $after = Some(map.next_value()?);
                            continue;
                        }
                    )*
                    map.next_value::<::serde::de::IgnoredAny>()?;
                }
                Ok($Value {
                    $($before: $before.ok_or_else(|| ::serde::de::Error::missing_field(stringify!($before)))?,)*
                    fields: fields.ok_or_else(|| ::serde::de::Error::missing_field("fields"))?,
                    $($after: $after.ok_or_else(|| ::serde::de::Error::missing_field(stringify!($after)))?,)*
                })
            }
        }

        /// The fields of the struct, read with the reader.
        struct Fields<'a, 't, $C: $Bound>(
            &'a $crate::rows::RowReader<'t>,
            ::std::marker::PhantomData<fn() -> $C>,
        );

        impl<'de, $C: $Bound> ::serde::de::DeserializeSeed<'de> for Fields<'_, '_, $C> {
            type Value = <$C as $Bound>::Fields;

            fn deserialize<D: ::serde::Deserializer<'de>>(
                self,
                deserializer: D,
            ) -> Result<Self::Value, D::Error> {
                <$C as $Bound>::deserialize(self.0, deserializer).map_err(::serde::de::Error::custom)
            }
        }
    };
}

pub(crate) use saved_value;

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

    /// A value that holds a slot, and says so.
    struct Link(crate::Id);

    impl Persist for Link {
        fn held<H: Holds>(&self, holds: &mut H) {
            holds.handle(self.0);
        }

        fn save<S: Serializer>(&self, _: &RowWriter<'_>, serializer: S) -> Result<S::Ok, S::Error> {
            self.0.as_bits().serialize(serializer)
        }

        fn load<'de, D: Deserializer<'de>>(
            _: &RowReader<'_>,
            deserializer: D,
        ) -> Result<Self, D::Error> {
            let bits = <u64 as serde::Deserialize>::deserialize(deserializer)?;
            crate::Id::try_from_bits(bits)
                .map(Link)
                .ok_or_else(|| serde::de::Error::custom("not an id"))
        }
    }

    #[derive(Default)]
    struct Seen(Vec<crate::Id>);

    impl Holds for Seen {
        fn handle(&mut self, id: crate::Id) {
            self.0.push(id);
        }

        fn pinned(&mut self, id: crate::Id) {
            self.0.push(id);
        }
    }

    #[test]
    fn a_value_says_each_slot_its_parts_hold_and_a_serde_part_holds_none() {
        let (a, b, c) = (
            crate::Id::from_index(1),
            crate::Id::from_index(2),
            crate::Id::from_index(3),
        );
        type Held = (Vec<Link>, Option<Box<Link>>, Result<Link, u8>, Serde<u64>);
        let value: Held = (
            vec![Link(a), Link(b)],
            Some(Box::new(Link(c))),
            Err(7),
            Serde(9),
        );
        let mut seen = Seen::default();
        value.held(&mut seen);
        assert_eq!(seen.0, vec![a, b, c]);
    }

    /// The fields of a struct are written as a tuple of the parts, each by the mode its type has: the same bytes serde writes for a tuple of
    /// types that are serde's, and a part that names rows or holds a slot is written by what it is.
    #[test]
    fn fields_are_written_as_the_tuple_and_each_part_by_its_mode() {
        use dispatch::{ModeByPersist as _, ModeBySerde as _, ModeOf, Modes as _};
        let fields = (String::from("a"), 7u8, Link(crate::Id::from_index(5)));
        // `String` and `u8` are `Persist` and serde's: the first wins. A map is serde's only.
        // The borrow is the chooser's: a method on `&ModeOf` is found after the one on `ModeOf`.
        #[allow(clippy::needless_borrow)]
        let modes = (
            (&ModeOf::<String>::new()).mode(),
            (&ModeOf::<u8>::new()).mode(),
            (&ModeOf::<Link>::new()).mode(),
        );
        let table = RowTable::new();
        let rows = RowWriter::into_table(&table);
        let mut bytes = Vec::new();
        modes
            .save(&fields, &rows, &mut rmp_serde::Serializer::new(&mut bytes))
            .unwrap();
        // The same bytes serde writes for the tuple of what they are.
        let plain = rmp_serde::to_vec(&(String::from("a"), 7u8, fields.2.0.as_bits())).unwrap();
        assert_eq!(bytes, plain);
        let reader = RowReader::of_table(&table);
        let read: (String, u8, Link) = modes
            .load(&reader, &mut rmp_serde::Deserializer::from_read_ref(&bytes))
            .unwrap();
        assert_eq!((read.0.as_str(), read.1, read.2.0), ("a", 7, fields.2.0));
        let mut seen = Seen::default();
        modes.held(&fields, &mut seen);
        assert_eq!(seen.0, vec![fields.2.0]);

        // A part that is serde's alone, and a value that is a single part and not a tuple.
        let map = std::collections::BTreeMap::from([(1u8, 2u8)]);
        let mode = (&ModeOf::<std::collections::BTreeMap<u8, u8>>::new()).mode();
        let mut bytes = Vec::new();
        mode.save(&map, &rows, &mut rmp_serde::Serializer::new(&mut bytes))
            .unwrap();
        assert_eq!(bytes, rmp_serde::to_vec(&map).unwrap());
        let back: std::collections::BTreeMap<u8, u8> = mode
            .load(&reader, &mut rmp_serde::Deserializer::from_read_ref(&bytes))
            .unwrap();
        assert_eq!(back, map);
    }

    #[test]
    fn a_value_with_serde_traits_is_a_part_with_the_adapter() {
        let map = std::collections::BTreeMap::from([(1u8, 2u8)]);
        round_trip(&vec![Serde(map.clone()), Serde(map)]);
    }
}
