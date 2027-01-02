/// Macro for setting up a function that must intern its arguments.
#[macro_export]
macro_rules! setup_interned_struct {
    (
        // Attributes on the struct
        attrs: [$(#[$attr:meta]),*],

        // Visibility of the struct
        vis: $vis:vis,

        // Name of the struct
        Struct: $Struct:ident,

        // Name of the struct type with a `'static` argument (unless this type has no db lifetime,
        // in which case this is the same as `$Struct`)
        StructWithStatic: $StructWithStatic:ty,

        // Name of the `'db` lifetime that the user gave
        db_lt: $db_lt:lifetime,

        // optional db lifetime argument.
        db_lt_arg: $($db_lt_arg:lifetime)?,

        // Static parameters carry the identity of links stored in the fields.
        type_params: [$($param:ident: [$($bounds:tt)*]),*],

        // The minimum number of revisions to keep the value interned.
        revisions: $($revisions:expr)?,

        // the lifetime used in the desugared interned struct.
        // if the `db_lt_arg`, is present, this is `db_lt_arg`, but otherwise,
        // it is `'static`.
        interior_lt: $interior_lt:lifetime,

        // Name user gave for `new`
        new_fn: $new_fn:ident,

        // The name of the constructor in a session
        new_fn_in: $new_fn_in:ident,

        // The name of the constructor in a query, which gives the proof that the query interned the value
        new_fn_made: $new_fn_made:ident,

        // Whether the value is never reclaimed (`revisions = usize::MAX`, written so)
        immortal: $immortal:tt,

        // A series of option tuples; see `setup_tracked_struct` macro
        field_options: [$($field_option:tt),*],

        // Field names
        field_ids: [$($field_id:ident),*],

        // Names for field setter methods (typically `set_foo`)
        field_getters: [$($field_getter_vis:vis $field_getter_id:ident),*],

        // Names for the getters that read a field in a session (typically `foo_in`)
        field_getters_in: [$($field_getter_in_id:ident),*],

        // Field types
        field_tys: [$($field_ty:ty),*],

        // Indices for each field from 0..N -- must be unsuffixed (e.g., `0`, `1`).
        field_indices: [$($field_index:tt),*],

        // The fields that are a `Pinned`, which give their pin back where the value is dropped from a slot that is reused.
        pinned: [$($pinned_ty:ty => $pinned_index:tt),*],

        // The other fields, which hold no `Pinned`: a `Pinned` held through them would never give its pin back.
        unpinned: [$($unpinned_ty:ty),*],

        // Indexed types for each field (T0, T1, ...)
        field_indexed_tys: [$($indexed_ty:ident),*],

        // Attrs for each field.
        field_attrs: [$([$(#[$field_attr:meta]),*]),*],

        // Number of fields
        num_fields: $N:literal,

        // If true, generate a debug impl.
        generate_debug_impl: $generate_debug_impl:tt,

        // The function used to implement `C::heap_size`.
        heap_size_fn: $($heap_size_fn:path)?,

        // If `true`, `serialize_fn` and `deserialize_fn` have been provided.
        persist: $persist:tt,

        // The path to the `serialize` function for the value's fields.
        serialize_fn: $($serialize_fn:path)?,

        // The path to the `serialize` function for the value's fields.
        deserialize_fn: $($deserialize_fn:path)?,

        // Annoyingly macro-rules hygiene does not extend to items defined in the macro.
        // We have the procedural macro generate names for those items that are
        // not used elsewhere in the user's code.
        unused_names: [
            $zalsa:ident,
            $zalsa_struct:ident,
            $Db:ident,
        ]
    ) => {
        $(#[$attr])*
        $vis struct $Struct< $($db_lt_arg,)? $($param: $($bounds)*),* >(
            ::salsa::Id<::salsa::plumbing::One<::salsa::plumbing::interned::Value<$StructWithStatic>>>,
            std::marker::PhantomData<fn() -> &$interior_lt ()>
        );

        impl<$($db_lt_arg,)? $($param: $($bounds)*),*> ::std::marker::Copy for $Struct<$($db_lt_arg,)? $($param),*> {}
        impl<$($db_lt_arg,)? $($param: $($bounds)*),*> ::std::clone::Clone for $Struct<$($db_lt_arg,)? $($param),*> {
            fn clone(&self) -> Self { *self }
        }
        impl<$($db_lt_arg,)? $($param: $($bounds)*),*> ::std::cmp::PartialEq for $Struct<$($db_lt_arg,)? $($param),*> {
            fn eq(&self, other: &Self) -> bool {
                let left = self.0;
                let right = other.0;
                left == right
            }
        }
        impl<$($db_lt_arg,)? $($param: $($bounds)*),*> ::std::cmp::Eq for $Struct<$($db_lt_arg,)? $($param),*> {}
        impl<$($db_lt_arg,)? $($param: $($bounds)*),*> ::std::hash::Hash for $Struct<$($db_lt_arg,)? $($param),*> {
            fn hash<H: ::std::hash::Hasher>(&self, state: &mut H) {
                let id = self.0;
                ::std::hash::Hash::hash(&id, state);
            }
        }

        // An id and a marker: nothing is written through a shared reference to it.
        impl< $($db_lt_arg,)? $($param: $($bounds)*),* > ::salsa::frozen::Immutable for $Struct< $($db_lt_arg,)? $($param),* > {
            fn immutable() -> ::salsa::frozen::NoInteriorMutability<Self> {
                let _ = ::salsa::frozen::pair(
                    ::salsa::frozen::plain::<::salsa::Id<::salsa::plumbing::One<::salsa::plumbing::interned::Value<$StructWithStatic>>>>(),
                    <std::marker::PhantomData<fn() -> &$interior_lt ()> as ::salsa::frozen::Immutable>::immutable(),
                );
                ::salsa::frozen::NoInteriorMutability::__of_every_field()
            }
        }

        #[allow(clippy::all)]
        #[allow(dead_code)]
        const _: () = {
            use ::salsa::plumbing as $zalsa;
            use $zalsa::interned as $zalsa_struct;

            impl<$($db_lt_arg,)? $($param: $($bounds)*,)* $Db: $zalsa::Database> $zalsa::HasJar<$Db> for $Struct<$($db_lt_arg,)? $($param),*> {
                type Jar = $zalsa_struct::JarImpl<$StructWithStatic>;
            }

            /// Key to use during hash lookups. Each field is some type that implements `Lookup<T>`
            /// for the owned type. This permits interning with an `&str` when a `String` is required and so forth.
            struct StructKey<$db_lt, $($param: $($bounds)*,)* $($indexed_ty),*>(
                $($indexed_ty,)*
                ::std::marker::PhantomData<fn() -> (&$db_lt (), $StructWithStatic)>,
            );

            impl<$db_lt, $($param: $($bounds)*,)* $($indexed_ty: ::std::hash::Hash,)*> ::std::hash::Hash
                for StructKey<$db_lt, $($param,)* $($indexed_ty),*> {
                fn hash<H: ::std::hash::Hasher>(&self, state: &mut H) {
                    $(::std::hash::Hash::hash(&self.$field_index, state);)*
                }
            }

            impl<$db_lt, $($param: $($bounds)*,)* $($indexed_ty,)*> $zalsa::HashEqLike<StructKey<$db_lt, $($param,)* $($indexed_ty),*>>
                for ($($field_ty,)*)
                where
                $($field_ty: $zalsa::HashEqLike<$indexed_ty>),*
                {

                fn eq(&self, data: &StructKey<$db_lt, $($param,)* $($indexed_ty),*>) -> bool {
                    ($($zalsa::HashEqLike::<$indexed_ty>::eq(&self.$field_index, &data.$field_index) && )* true)
                }
            }

            impl<$db_lt, $($param: $($bounds)*,)* $($indexed_ty: $zalsa::Lookup<$field_ty>),*> $zalsa::Lookup<($($field_ty,)*)>
                for StructKey<$db_lt, $($param,)* $($indexed_ty),*> {

                #[allow(unused_unit)]
                fn into_owned(self) -> ($($field_ty,)*) {
                    ($($zalsa::Lookup::into_owned(self.$field_index),)*)
                }
            }

            impl<$($param: $($bounds)*),*> $zalsa::interned::Configuration for $StructWithStatic {
                const LOCATION: $zalsa::Location = $zalsa::Location {
                    file: file!(),
                    line: line!(),
                };
                const DEBUG_NAME: &'static str = stringify!($Struct);
                const PERSIST: bool = $persist;

                $(
                    const REVISIONS: ::core::num::NonZeroUsize = ::core::num::NonZeroUsize::new($revisions).unwrap();
                )?

                type Fields = ($($field_ty,)*);
                type Struct<'db> = $Struct< $($db_lt_arg,)? $($param),* >;

                $(
                    fn heap_size(value: &Self::Fields) -> Option<usize> {
                        Some($heap_size_fn(value))
                    }
                )?

                fn serialize<S: $zalsa::serde::Serializer>(
                    fields: &Self::Fields,
                    rows: &$zalsa::RowWriter<'_>,
                    serializer: S,
                ) -> ::std::result::Result<S::Ok, S::Error> {
                    $zalsa::macro_if! {
                        if $persist {
                            $zalsa::macro_if! { iftt ($($serialize_fn)?) {
                                $($serialize_fn(fields, rows, serializer))?
                            } else {
                                {
                                    use $zalsa::persist_dispatch::{ModeByPersist as _, ModeBySerde as _, ModeOf, Modes};
                                    ($((&ModeOf::<$field_ty>::new()).mode(),)*).save(fields, rows, serializer)
                                }
                            } }
                        } else {
                            ::std::result::Result::Err(<S::Error as $zalsa::serde::ser::Error>::custom(
"this value is not marked with the `persist` attribute, so it cannot be serialized"))
                        }
                    }
                }

                fn deserialize<'de, D: $zalsa::serde::Deserializer<'de>>(
                    rows: &$zalsa::RowReader<'_>,
                    deserializer: D,
                ) -> ::std::result::Result<Self::Fields, D::Error> {
                    $zalsa::macro_if! {
                        if $persist {
                            $zalsa::macro_if! { iftt ($($deserialize_fn)?) {
                                $($deserialize_fn(rows, deserializer))?
                            } else {
                                {
                                    use $zalsa::persist_dispatch::{ModeByPersist as _, ModeBySerde as _, ModeOf, Modes};
                                    ($((&ModeOf::<$field_ty>::new()).mode(),)*).load(rows, deserializer)
                                }
                            } }
                        } else {
                            ::std::result::Result::Err(<D::Error as $zalsa::serde::de::Error>::custom(
"this value is not marked with the `persist` attribute, so it cannot be deserialized"))
                        }
                    }
                }

                fn held<__H: $zalsa::Holds>(fields: &Self::Fields, holds: &mut __H) {
                    $zalsa::macro_if! {
                        if $persist {
                            $zalsa::macro_if! { iftt ($($serialize_fn)?) {
                                let _ = (fields, holds);
                            } else {
                                {
                                    use $zalsa::persist_dispatch::{ModeByPersist as _, ModeBySerde as _, ModeOf, Modes};
                                    ($((&ModeOf::<$field_ty>::new()).mode(),)*).held(fields, holds);
                                }
                            } }
                        } else {
                            let _ = (fields, holds);
                        }
                    }
                }
            }

            impl<$($param: $($bounds)*),*> $StructWithStatic {
                pub fn ingredient<$Db>(zalsa: &$zalsa::Zalsa<$Db>) -> &$zalsa_struct::IngredientImpl<Self>
                where
                    $Db: $zalsa::Database + $zalsa::StoresJar<$zalsa_struct::JarImpl<$StructWithStatic>>,
                {
                    Self::ingredient_bound(zalsa).ingredient()
                }

                pub fn ingredient_bound<$Db>(zalsa: &$zalsa::Zalsa<$Db>) -> $zalsa::Bound<'_, $zalsa_struct::IngredientImpl<Self>, $Db>
                where
                    $Db: $zalsa::Database + $zalsa::StoresJar<$zalsa_struct::JarImpl<$StructWithStatic>>,
                {
                    $zalsa::Bound::of_jar::<$zalsa_struct::JarImpl<$StructWithStatic>>(zalsa)
                }
            }

            impl< $($db_lt_arg,)? $($param: $($bounds)*),* > $zalsa::AsId for $Struct< $($db_lt_arg,)? $($param),* > {
                fn as_id(&self) -> ::salsa::Id {
                    // Copy the ID before borrowing it in case the handle is packed.
                    let id = self.0;
                    id.erase()
                }
            }

            impl< $($db_lt_arg,)? $($param: $($bounds)*),* > $zalsa::FromMinted for $Struct< $($db_lt_arg,)? $($param),* > {
                type Kind = $zalsa::One<$zalsa_struct::Value<$StructWithStatic>>;

                fn from_minted(tag: $zalsa::Id<Self::Kind>) -> Self {
                    Self(tag, ::std::marker::PhantomData)
                }
            }

            impl< $($db_lt_arg,)? $($param: $($bounds)*),* > $zalsa::Tagged for $Struct< $($db_lt_arg,)? $($param),* > {
                type Kind = $zalsa::One<$zalsa_struct::Value<$StructWithStatic>>;

                #[inline]
                fn tag(self) -> $zalsa::Id<Self::Kind> {
                    self.0
                }
            }

            $zalsa::macro_if! { $generate_debug_impl =>
                impl< $($db_lt_arg,)? $($param: $($bounds)*),* > ::std::fmt::Debug for $Struct< $($db_lt_arg,)? $($param),* > {
                    fn fmt(&self, f: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
                        f.debug_tuple(stringify!($Struct))
                            .field(&$zalsa::AsId::as_id(self))
                            .finish()
                    }
                }
            }

            impl< $($db_lt_arg,)? $($param: $($bounds)*),* > $zalsa::SalsaStructInDb for $Struct< $($db_lt_arg,)? $($param),* > {
                const LEAF_TYPE_IDS: &'static [$zalsa::TypeId] = &[$zalsa::TypeId::of::<$StructWithStatic>()];

                type Deps = ::std::boxed::Box<$zalsa_struct::JarImpl<$StructWithStatic>>;

                type Shape = $zalsa::One<$zalsa_struct::Value<$StructWithStatic>>;

                // Opened by a check of the generation, which a configuration that never reclaims (`usize::MAX` revisions) does not make. A type
                // parameter of the struct cannot be in a const generic, so the fate is not computed from the revisions as a type: the flag is.
                type Fate = $zalsa::Mortal;

                // A value that is reclaimed (any count of revisions but `usize::MAX`) leaves its slot to another, so an id of it can be stale.
                const CAN_BE_GONE: bool = <$StructWithStatic as $zalsa_struct::Configuration>::REVISIONS.get() != ::core::primitive::usize::MAX;

                const REOPENABLE: bool = true;
            }

            $zalsa::macro_if! {
                iftt ($($db_lt_arg)?) {
                    impl<$($param: $($bounds)*),*> $zalsa::Detachable for $Struct<'_, $($param),*> {
                        type Static = $Struct<'static, $($param),*>;
                        type At<'db> = $Struct<'db, $($param),*>;
                    }

                    $zalsa::macro_if! {
                        if $immortal {
                            impl<__B, __R, $($param: $($bounds)*),*> $zalsa::OpensFrom<__B, __R> for $Struct<'_, $($param),*> {}
                        } else {
                            /// A value that is reclaimed leaves its slot to another, so a link to one is opened with nothing looked at
                            /// only when it says which function interned it and the value it is in was read from that function.
                            impl<__F, $($param: $($bounds)*),*> $zalsa::OpensFrom<$zalsa::By<__F>, $zalsa::By<__F>> for $Struct<'_, $($param),*> {}
                        }
                    }
                } else {
                    impl<$($param: $($bounds)*),*> $zalsa::Detachable for $Struct<$($param),*> {
                        type Static = $Struct<$($param),*>;
                        type At<'db> = $Struct<$($param),*>;
                    }

                    $zalsa::macro_if! {
                        if $immortal {
                            impl<__B, __R, $($param: $($bounds)*),*> $zalsa::OpensFrom<__B, __R> for $Struct<$($param),*> {}
                        } else {
                            impl<__F, $($param: $($bounds)*),*> $zalsa::OpensFrom<$zalsa::By<__F>, $zalsa::By<__F>> for $Struct<$($param),*> {}
                        }
                    }
                }
            }

            // The check that no other field holds a `Pinned`: each is asked at the span of its own type. A type parameter is taken to hold none.
            const _: () = {
                fn __a_pinned_is_a_field_written_exactly_pinned<T: $zalsa::Unpinned + ?Sized>() {}
                fn __check<$($param: $($bounds)*),*>()
                where
                    $($param: ::core::marker::Unpin,)*
                {
                    $( let _ = __a_pinned_is_a_field_written_exactly_pinned::<$unpinned_ty>; )*
                }
            };

            impl<$($param: $($bounds)*,)* $Db> $zalsa_struct::ReleasesPins<$Db, $StructWithStatic> for $StructWithStatic
            where
                $Db: $zalsa::Database,
                $($pinned_ty: $zalsa::ReleaseIn<$Db>,)*
            {
                #[inline(always)]
                fn release_pins(fields: &<Self as $zalsa_struct::Configuration>::Fields, zalsa: &$zalsa::Zalsa<$Db>) {
                    let _ = (fields, zalsa);
                    $( $zalsa::ReleaseIn::release(&fields.$pinned_index, zalsa); )*
                }
            }

            impl<$($db_lt_arg,)? $($param: $($bounds)*),*> $zalsa::SlotStruct for $Struct<$($db_lt_arg,)? $($param),*> {
                type Resolved<'s> = $zalsa_struct::Resolved<'s, $StructWithStatic>;

                // Pinned by a value that names it, which is then not reused while that value is: this kind's slots are.
                const PINNABLE: bool = true;

                #[inline(always)]
                fn pin(resolved: Self::Resolved<'_>) {
                    resolved.pin();
                }
            }

            impl<$($db_lt_arg,)? $($param: $($bounds)*,)* $Db> $zalsa::ResolveIn<$Db> for $Struct<$($db_lt_arg,)? $($param),*>
            where
                $Db: $zalsa::Database + $zalsa::StoresJar<$zalsa_struct::JarImpl<$StructWithStatic>>,
            {
                #[inline]
                fn resolve(zalsa: &$zalsa::Zalsa<$Db>, tag: $zalsa::Id<<Self as $zalsa::SalsaStructInDb>::Shape>) -> Self::Resolved<'_> {
                    <$StructWithStatic>::ingredient(zalsa).resolve_admitted(zalsa, tag)
                }

                #[inline]
                fn unpin(zalsa: &$zalsa::Zalsa<$Db>, tag: $zalsa::Id<<Self as $zalsa::SalsaStructInDb>::Shape>) {
                    <$StructWithStatic>::ingredient(zalsa).unpin(zalsa, tag)
                }

                #[inline]
                fn resolve_if_of(zalsa: &$zalsa::Zalsa<$Db>, id: $zalsa::Id) -> $zalsa::Option<Self::Resolved<'_>> {
                    <$StructWithStatic>::ingredient(zalsa).resolve_if_of(zalsa, id)
                }
            }

            impl<$($db_lt_arg,)? $($param: $($bounds)*,)* $Db> $zalsa::InDb<$Db> for $Struct<$($db_lt_arg,)? $($param),*>
            where
                $Db: $zalsa::Database + $zalsa::StoresJar<$zalsa_struct::JarImpl<$StructWithStatic>>,
            {
                fn indices() -> $zalsa::IngredientIndices {
                    <$Db as $zalsa::StoresJar<$zalsa_struct::JarImpl<$StructWithStatic>>>::FIRST.into()
                }

                #[inline]
                fn guard_if_of(zalsa: &$zalsa::Zalsa<$Db>, id: $zalsa::Id) -> $zalsa::Option<$zalsa::SlotGuard<'_, Self::Shape>> {
                    <$StructWithStatic>::ingredient(zalsa).guard_if_of(zalsa, id)
                }

                #[inline]
                fn guard(zalsa: &$zalsa::Zalsa<$Db>, tag: $zalsa::Id<Self::Shape>) -> $zalsa::SlotGuard<'_, Self::Shape> {
                    <$StructWithStatic>::ingredient(zalsa).guard(zalsa, tag)
                }

                #[inline]
                fn guard_admitted(zalsa: &$zalsa::Zalsa<$Db>, tag: $zalsa::Id<Self::Shape>) -> $zalsa::SlotGuard<'_, Self::Shape> {
                    <$StructWithStatic>::ingredient(zalsa).guard_admitted(zalsa, tag)
                }

                #[inline]
                fn retain_for_query<__W: $zalsa::Walks, __T: $zalsa::Top<$Db>>(zalsa: &$zalsa::Zalsa<$Db>, zalsa_local: &mut $zalsa::Walking<'_, '_, $Db, __W, __T>, tag: $zalsa::Id<Self::Shape>) {
                    <$StructWithStatic>::ingredient(zalsa).report_open(zalsa, zalsa_local, tag)
                }

                #[inline]
                fn try_guard(zalsa: &$zalsa::Zalsa<$Db>, tag: $zalsa::Id<Self::Shape>) -> $zalsa::Result<$zalsa::SlotGuard<'_, Self::Shape>, $zalsa::Gone> {
                    <$StructWithStatic>::ingredient(zalsa).try_guard(zalsa, tag)
                }
            }

            $zalsa::macro_if! { $persist =>
                impl<$($db_lt_arg,)? $($param: $($bounds)*),*> $zalsa::Persist for $Struct<$($db_lt_arg,)? $($param),*> {
                    fn held<__H: $zalsa::Holds>(&self, holds: &mut __H) {
                        holds.handle($zalsa::AsId::as_id(self));
                    }

                    fn save<__S: $zalsa::serde::Serializer>(
                        &self,
                        _rows: &$zalsa::RowWriter<'_>,
                        serializer: __S,
                    ) -> ::std::result::Result<__S::Ok, __S::Error> {
                        $zalsa::serde::Serialize::serialize(&$zalsa::AsId::as_id(self), serializer)
                    }

                    fn load<'__de, __D: $zalsa::serde::Deserializer<'__de>>(
                        rows: &$zalsa::RowReader<'_>,
                        deserializer: __D,
                    ) -> ::std::result::Result<Self, __D::Error> {
                        let id = <$zalsa::Id as $zalsa::serde::Deserialize>::deserialize(deserializer)?;
                        ::std::result::Result::Ok($zalsa::FromMinted::from_minted($zalsa::Id::of_restored(id, rows.evidence())))
                    }
                }
            }

            impl<$db_lt, $($param: $($bounds)*),*> $Struct< $($db_lt_arg,)? $($param),* >  {
                /// Interns the value in a session: what is interned is of the session's storage, which its type
                /// says, so it is not adopted before it is read.
                #[allow(non_snake_case)]
                pub fn $new_fn_in<'b, $Db, __P: $zalsa::Role, $($indexed_ty: $zalsa::Lookup<$field_ty> + ::std::hash::Hash,)*>(
                    session: &mut $zalsa::Session<$db_lt, 'b, '_, $Db, __P>,
                    $($field_id: $indexed_ty),*
                ) -> $zalsa::Slotted<$db_lt, 'b, Self>
                where
                    $Db: $zalsa::Database + $zalsa::StoresJar<$zalsa_struct::JarImpl<$StructWithStatic>>,
                    $StructWithStatic: $zalsa_struct::ReleasesPins<$Db, $StructWithStatic>,
                    $(
                        $field_ty: $zalsa::HashEqLike<$indexed_ty>,
                    )*
                {
                    session.intern_slotted::<$StructWithStatic, _>(
                        <$StructWithStatic>::ingredient::<$Db>,
                        StructKey($($field_id,)* ::std::marker::PhantomData::<fn() -> (&$db_lt (), $StructWithStatic)>),
                    )
                }

                /// Interns the value in the running query that `query` is the proof of, and gives back the proof that the query interned it
                /// ([`salsa::Made`]), which is also its key and its slot: what a link that says which function interned it is made from.
                #[allow(non_snake_case)]
                pub fn $new_fn_made<'b, $Db, __M, __P: $zalsa::Running, $($indexed_ty: $zalsa::Lookup<$field_ty> + ::std::hash::Hash,)*>(
                    query: &mut $zalsa::Query<$db_lt, 'b, '_, $Db, __M, __P>,
                    $($field_id: $indexed_ty),*
                ) -> $zalsa::Made<$db_lt, 'b, Self>
                where
                    $Db: $zalsa::Database + $zalsa::StoresJar<$zalsa_struct::JarImpl<$StructWithStatic>>,
                    $StructWithStatic: $zalsa_struct::ReleasesPins<$Db, $StructWithStatic>,
                    $(
                        $field_ty: $zalsa::HashEqLike<$indexed_ty>,
                    )*
                {
                    query.intern_made::<$StructWithStatic, _>(
                        <$StructWithStatic>::ingredient::<$Db>,
                        StructKey($($field_id,)* ::std::marker::PhantomData::<fn() -> (&$db_lt (), $StructWithStatic)>),
                    )
                }

                $(
                    $(#[$field_attr])*
                    /// In a session: the value is the one the session validated, so its slot is not looked for.
                    #[allow(non_snake_case)]
                    $field_getter_vis fn $field_getter_in_id<'b, $Db, __P: $zalsa::Role>(
                        slot: $zalsa::Slotted<$db_lt, 'b, Self>,
                        _session: &$zalsa::Session<$db_lt, 'b, '_, $Db, __P>,
                    ) -> $zalsa::return_mode_ty!($field_option, $db_lt, $field_ty)
                    where
                        $Db: $zalsa::Database + $zalsa::StoresJar<$zalsa_struct::JarImpl<$StructWithStatic>>,
                    {
                        let fields = slot.resolved().fields();
                        $zalsa::return_mode_expression!(
                            $field_option,
                            $field_ty,
                            &fields.$field_index,
                        )
                    }
                )*

                /// This struct with the values of its fields, as something that is `Debug`.
                pub fn debug_in<'b, $Db, __P: $zalsa::Role>(
                    slot: $zalsa::Slotted<$db_lt, 'b, Self>,
                    session: &$zalsa::Session<$db_lt, 'b, '_, $Db, __P>,
                ) -> impl ::std::fmt::Debug + $db_lt
                where
                    $Db: $zalsa::Database + $zalsa::StoresJar<$zalsa_struct::JarImpl<$StructWithStatic>>,
                    $(for<'__trivial_bounds> $field_ty: ::std::fmt::Debug),*
                {
                    Self::debug(<Self as $zalsa::FromMinted>::from_minted(slot.key().tag()), session.db())
                }
            }

            // Duplication can be dropped here once we no longer allow the `no_lifetime` hack
            $zalsa::macro_if! {
                iftt ($($db_lt_arg)?) {
                    impl<'__salsa_d, $($param: $($bounds)*),*> $Struct<'__salsa_d, $($param),*> {
                        /// Debug formatting for this struct with the values of its fields, which are read from `db`.
                        pub fn default_debug_fmt<$Db>(this: Self, db: &$Db, f: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result
                        where
                            $Db: $zalsa::Database + $zalsa::StoresJar<$zalsa_struct::JarImpl<$StructWithStatic>>,
                            // rustc rejects trivial bounds, but it cannot see through higher-ranked bounds
                            // with its check :^)
                            $(for<$db_lt> $field_ty: ::std::fmt::Debug),*
                        {
                            let zalsa = db.zalsa();
                            let fields = <$StructWithStatic>::ingredient(zalsa).fields(zalsa, this);
                            let mut f = f.debug_struct(stringify!($Struct));
                            $(
                                let f = f.field(stringify!($field_id), &fields.$field_index);
                            )*
                            f.finish()
                        }

                        /// This struct with the values of its fields, which are read from `db`, as something that is `Debug`.
                        pub fn debug<$Db>(self, db: &'__salsa_d $Db) -> impl ::std::fmt::Debug + '__salsa_d
                        where
                            $Db: $zalsa::Database + $zalsa::StoresJar<$zalsa_struct::JarImpl<$StructWithStatic>>,
                            $(for<$db_lt> $field_ty: ::std::fmt::Debug),*
                        {
                            $zalsa::DebugWith::new(move |f| Self::default_debug_fmt(self, db, f))
                        }
                    }
                } else {
                    impl<$($param: $($bounds)*),*> $Struct<$($param),*> {
                        /// Debug formatting for this struct with the values of its fields, which are read from `db`.
                        pub fn default_debug_fmt<$Db>(this: Self, db: &$Db, f: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result
                        where
                            $Db: $zalsa::Database + $zalsa::StoresJar<$zalsa_struct::JarImpl<$StructWithStatic>>,
                            // rustc rejects trivial bounds, but it cannot see through higher-ranked bounds
                            // with its check :^)
                            $(for<$db_lt> $field_ty: ::std::fmt::Debug),*
                        {
                            let zalsa = db.zalsa();
                            let fields = <$StructWithStatic>::ingredient(zalsa).fields(zalsa, this);
                            let mut f = f.debug_struct(stringify!($Struct));
                            $(
                                let f = f.field(stringify!($field_id), &fields.$field_index);
                            )*
                            f.finish()
                        }

                        /// This struct with the values of its fields, which are read from `db`, as something that is `Debug`.
                        pub fn debug<'__salsa_d, $Db>(self, db: &'__salsa_d $Db) -> impl ::std::fmt::Debug + '__salsa_d
                        where
                            $Db: $zalsa::Database + $zalsa::StoresJar<$zalsa_struct::JarImpl<$StructWithStatic>>,
                            $(for<$db_lt> $field_ty: ::std::fmt::Debug),*
                        {
                            $zalsa::DebugWith::new(move |f| Self::default_debug_fmt(self, db, f))
                        }
                    }
                }
            }
        };
    };
}
