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

        // Name of the struct data. This is a parameter because `std::concat_idents`
        // is unstable and taking an additional dependency is unnecessary.
        StructData: $StructDataIdent:ident,

        // Name of the struct type with a `'static` argument (unless this type has no db lifetime,
        // in which case this is the same as `$Struct`)
        StructWithStatic: $StructWithStatic:ty,

        // Name of the `'db` lifetime that the user gave
        db_lt: $db_lt:lifetime,

        // optional db lifetime argument.
        db_lt_arg: $($db_lt_arg:lifetime)?,

        // the salsa ID
        id: $Id:path,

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

        // Ensures that every field can be rebound to the database lifetime.
        assert_fields_are_salsa_values: {$($assert_fields_are_salsa_values:tt)*},

        field_erasures: [$({$($field_erasure:tt)*}),*],

        // Annoyingly macro-rules hygiene does not extend to items defined in the macro.
        // We have the procedural macro generate names for those items that are
        // not used elsewhere in the user's code.
        unused_names: [
            $zalsa:ident,
            $zalsa_struct:ident,
            $Configuration:ident,
            $CACHE:ident,
            $Db:ident,
        ]
    ) => {
        $(#[$attr])*
        #[derive(Copy, Clone, PartialEq, Eq, Hash)]
        $vis struct $Struct< $($db_lt_arg)? >(
            $Id,
            std::marker::PhantomData<fn() -> &$interior_lt ()>
        );

        // An id and a marker: nothing is written through a shared reference to it.
        impl< $($db_lt_arg)? > ::salsa::frozen::Immutable for $Struct< $($db_lt_arg)? > {
            fn immutable() -> ::salsa::frozen::NoInteriorMutability<Self> {
                let _ = ::salsa::frozen::pair(
                    ::salsa::frozen::plain::<$Id>(),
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

            type $Configuration = $StructWithStatic;

            impl<$($db_lt_arg,)? $Db: $zalsa::Database> $zalsa::HasJar<$Db> for $Struct<$($db_lt_arg)?> {
                type Jar = $zalsa_struct::JarImpl<$Configuration>;
            }

            #[allow(unused_lifetimes)]
            fn _assert_fields_are_salsa_values<$db_lt>() {
                use $zalsa::{SalsaValueDispatch, SalsaValueFallback as _};
                $($assert_fields_are_salsa_values)*
            }
            let _ = _assert_fields_are_salsa_values;

            type $StructDataIdent<$db_lt> = ($($field_ty,)*);

            /// Key to use during hash lookups. Each field is some type that implements `Lookup<T>`
            /// for the owned type. This permits interning with an `&str` when a `String` is required and so forth.
            #[derive(Hash)]
            struct StructKey<$db_lt, $($indexed_ty),*>(
                $($indexed_ty,)*
                ::std::marker::PhantomData<&$db_lt ()>,
            );

            impl<$db_lt, $($indexed_ty,)*> $zalsa::HashEqLike<StructKey<$db_lt, $($indexed_ty),*>>
                for $StructDataIdent<$db_lt>
                where
                $($field_ty: $zalsa::HashEqLike<$indexed_ty>),*
                {



                fn eq(&self, data: &StructKey<$db_lt, $($indexed_ty),*>) -> bool {
                    ($($zalsa::HashEqLike::<$indexed_ty>::eq(&self.$field_index, &data.$field_index) && )* true)
                }
            }

            impl<$db_lt, $($indexed_ty: $zalsa::Lookup<$field_ty>),*> $zalsa::Lookup<$StructDataIdent<$db_lt>>
                for StructKey<$db_lt, $($indexed_ty),*> {

                #[allow(unused_unit)]
                fn into_owned(self) -> $StructDataIdent<$db_lt> {
                    ($($zalsa::Lookup::into_owned(self.$field_index),)*)
                }
            }

            impl $zalsa::interned::Configuration for $StructWithStatic {
                const LOCATION: $zalsa::Location = $zalsa::Location {
                    file: file!(),
                    line: line!(),
                };
                const DEBUG_NAME: &'static str = stringify!($Struct);
                const PERSIST: bool = $persist;

                $(
                    const REVISIONS: ::core::num::NonZeroUsize = ::core::num::NonZeroUsize::new($revisions).unwrap();
                )?

                type Fields<'a> = $StructDataIdent<'a>;
                type Struct<'db> = $Struct< $($db_lt_arg)? >;


                fn fields_erasure() -> $zalsa::Erasure<$zalsa::InternedFieldsOf<Self>> {
                    use $zalsa::Erasures as _;

                    // One family for each field, so that the proof of a field is made from the type it is.
                    struct __SalsaField<const N: usize>;
                    $(
                        impl $zalsa::Family for __SalsaField<$field_index> {
                            type At<$db_lt> = $field_ty;
                        }
                    )*

                    ($($($field_erasure)*,)*).all().retype::<$zalsa::InternedFieldsOf<Self>>()
                }

                fn trace_fields<$db_lt>(fields: &Self::Fields<$db_lt>, tracer: &mut impl ::salsa::Tracer) {
                    use $zalsa::{TraceDispatch, TraceFallback as _};
                    $( TraceDispatch::<$field_ty>::trace(&fields.$field_index, tracer); )*
                }

                $(
                    fn heap_size(value: &Self::Fields<'_>) -> Option<usize> {
                        Some($heap_size_fn(value))
                    }
                )?

                fn serialize<S: $zalsa::serde::Serializer>(
                    fields: &Self::Fields<'_>,
                    serializer: S,
                ) -> ::std::result::Result<S::Ok, S::Error> {
                    $zalsa::macro_if! {
                        if $persist {
                            $($serialize_fn(fields, serializer))?
                        } else {
                            ::std::result::Result::Err(<S::Error as $zalsa::serde::ser::Error>::custom(
"this value is not marked with the `persist` attribute, so it cannot be serialized"))
                        }
                    }
                }

                fn deserialize<'de, D: $zalsa::serde::Deserializer<'de>>(
                    deserializer: D,
                ) -> ::std::result::Result<Self::Fields<'static>, D::Error> {
                    $zalsa::macro_if! {
                        if $persist {
                            $($deserialize_fn(deserializer))?
                        } else {
                            ::std::result::Result::Err(<D::Error as $zalsa::serde::de::Error>::custom(
"this value is not marked with the `persist` attribute, so it cannot be deserialized"))
                        }
                    }
                }
            }

            impl $Configuration {
                pub fn ingredient<$Db>(zalsa: &$zalsa::Zalsa<$Db>) -> &$zalsa_struct::IngredientImpl<Self>
                where
                    $Db: $zalsa::Database + $zalsa::StoresJar<$zalsa_struct::JarImpl<$Configuration>>,
                {
                    Self::ingredient_bound(zalsa).ingredient()
                }

                pub fn ingredient_bound<$Db>(zalsa: &$zalsa::Zalsa<$Db>) -> $zalsa::Bound<'_, $zalsa_struct::IngredientImpl<Self>, $Db>
                where
                    $Db: $zalsa::Database + $zalsa::StoresJar<$zalsa_struct::JarImpl<$Configuration>>,
                {
                    $zalsa::Bound::of_jar::<$zalsa_struct::JarImpl<$Configuration>>(zalsa)
                }
            }

            impl< $($db_lt_arg)? > $zalsa::AsId for $Struct< $($db_lt_arg)? > {
                fn as_id(&self) -> ::salsa::Id {
                    // Copy the ID before borrowing it in case the handle is packed.
                    let id = self.0;
                    id.as_id()
                }
            }

            impl< $($db_lt_arg)? > $zalsa::FromId for $Struct< $($db_lt_arg)? > {
                fn from_id(id: ::salsa::Id) -> Self {
                    Self(<$Id>::from_id(id), ::std::marker::PhantomData)
                }
            }

            unsafe impl< $($db_lt_arg)? > Send for $Struct< $($db_lt_arg)? > {}

            unsafe impl< $($db_lt_arg)? > Sync for $Struct< $($db_lt_arg)? > {}

            $zalsa::macro_if! { $generate_debug_impl =>
                impl< $($db_lt_arg)? > ::std::fmt::Debug for $Struct< $($db_lt_arg)? > {
                    fn fmt(&self, f: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
                        f.debug_tuple(stringify!($Struct))
                            .field(&$zalsa::AsId::as_id(self))
                            .finish()
                    }
                }
            }

            impl< $($db_lt_arg)? > $zalsa::SalsaStructInDb for $Struct< $($db_lt_arg)? > {
                const LEAF_TYPE_IDS: &'static [$zalsa::TypeId] = &[$zalsa::TypeId::of::<$Struct>()];

                type Deps = ::std::boxed::Box<$zalsa_struct::JarImpl<$Configuration>>;

                #[inline]
                fn cast(id: $zalsa::Id, type_id: $zalsa::TypeId) -> $zalsa::Option<Self> {
                    if type_id == $zalsa::TypeId::of::<$Struct>() {
                        $zalsa::Some(<$Struct as $zalsa::FromId>::from_id(id))
                    } else {
                        $zalsa::None
                    }
                }

                type Shape = $zalsa::One<$zalsa_struct::Value<$Configuration>>;


                type Fate = $zalsa::Immortal;
            }

            $zalsa::macro_if! {
                iftt ($($db_lt_arg)?) {
                    impl $zalsa::Detachable for $Struct<'_> {
                        type Static = $Struct<'static>;
                        type At<'db> = $Struct<'db>;
                    }
                } else {
                    impl $zalsa::Detachable for $Struct {
                        type Static = $Struct;
                        type At<'db> = $Struct;
                    }
                }
            }

            impl<$($db_lt_arg)?> $zalsa::SlotStruct for $Struct<$($db_lt_arg)?> {
                type Resolved<'s> = $zalsa_struct::Resolved<'s, $Configuration>;
            }

            impl<$($db_lt_arg,)? $Db> $zalsa::ResolveIn<$Db> for $Struct<$($db_lt_arg)?>
            where
                $Db: $zalsa::Database + $zalsa::StoresJar<$zalsa_struct::JarImpl<$Configuration>>,
            {
                #[inline]
                fn resolve(zalsa: &$zalsa::Zalsa<$Db>, id: $zalsa::Id) -> Self::Resolved<'_> {
                    $Configuration::ingredient(zalsa).resolve(zalsa, id)
                }
            }

            impl<$($db_lt_arg,)? $Db> $zalsa::InDb<$Db> for $Struct<$($db_lt_arg)?>
            where
                $Db: $zalsa::Database + $zalsa::StoresJar<$zalsa_struct::JarImpl<$Configuration>>,
            {
                fn indices() -> $zalsa::IngredientIndices {
                    <$Db as $zalsa::StoresJar<$zalsa_struct::JarImpl<$Configuration>>>::FIRST.into()
                }

                #[inline]
                fn guard_if_of(zalsa: &$zalsa::Zalsa<$Db>, id: $zalsa::Id) -> $zalsa::Option<$zalsa::SlotGuard<'_, Self::Shape>> {
                    $Configuration::ingredient(zalsa).guard_if_of(zalsa, id)
                }

                #[inline]
                fn guard(zalsa: &$zalsa::Zalsa<$Db>, id: $zalsa::Id) -> $zalsa::SlotGuard<'_, Self::Shape> {
                    $Configuration::ingredient(zalsa).guard(zalsa, id)
                }

                #[inline]
                fn try_guard(zalsa: &$zalsa::Zalsa<$Db>, id: $zalsa::Id) -> $zalsa::Result<$zalsa::SlotGuard<'_, Self::Shape>, $zalsa::Gone> {
                    ::std::result::Result::Ok($Configuration::ingredient(zalsa).guard(zalsa, id))
                }
            }

            $zalsa::macro_if! { $persist =>
                impl<$($db_lt_arg)?> $zalsa::serde::Serialize for $Struct<$($db_lt_arg)?> {
                    fn serialize<S>(&self, serializer: S) -> ::std::result::Result<S::Ok, S::Error>
                    where
                        S: $zalsa::serde::Serializer,
                    {
                        $zalsa::serde::Serialize::serialize(&$zalsa::AsId::as_id(self), serializer)
                    }
                }

                impl<'de, $($db_lt_arg)?> $zalsa::serde::Deserialize<'de> for $Struct<$($db_lt_arg)?> {
                    fn deserialize<D>(deserializer: D) -> ::std::result::Result<Self, D::Error>
                    where
                        D: $zalsa::serde::Deserializer<'de>,
                    {
                        let id = $zalsa::Id::deserialize(deserializer)?;
                        Ok($zalsa::FromId::from_id(id))
                    }
                }
            }


            impl< $($db_lt_arg)? > $zalsa::Trace for $Struct< $($db_lt_arg)? > {
                #[inline(always)]
                fn trace(&self, _tracer: &mut impl $zalsa::Tracer) {}
            }

            // SAFETY: An id holds no handle.
            unsafe impl< $($db_lt_arg)? > $zalsa::Retained for $Struct< $($db_lt_arg)? > {}

            unsafe impl< $($db_lt_arg)? > $zalsa::SalsaValue for $Struct< $($db_lt_arg)? > {}

            impl<$db_lt> $Struct< $($db_lt_arg)? >  {
                pub fn $new_fn<$Db, $($indexed_ty: $zalsa::Lookup<$field_ty> + ::std::hash::Hash,)*>(db: &$db_lt $Db,  $($field_id: $indexed_ty),*) -> Self
                where
                    $Db: $zalsa::Database + $zalsa::StoresJar<$zalsa_struct::JarImpl<$Configuration>>,
                    $(
                        $field_ty: $zalsa::HashEqLike<$indexed_ty>,
                    )*
                {
                    let (zalsa, zalsa_local) = db.zalsas();
                    $Configuration::ingredient(zalsa).intern(zalsa, zalsa_local,
                        StructKey::<$db_lt>($($field_id,)* ::std::marker::PhantomData::default()))
                }

                /// [`Self::new`] in a session: what is interned is of the session's storage, which its type
                /// says, so it is not adopted before it is read.
                #[allow(non_snake_case)]
                pub fn $new_fn_in<'b, $Db, $($indexed_ty: $zalsa::Lookup<$field_ty> + ::std::hash::Hash,)*>(
                    session: &$zalsa::Session<$db_lt, 'b, $Db>,
                    $($field_id: $indexed_ty),*
                ) -> $zalsa::Slotted<$db_lt, 'b, Self>
                where
                    $Db: $zalsa::Database + $zalsa::StoresJar<$zalsa_struct::JarImpl<$Configuration>>,
                    $(
                        $field_ty: $zalsa::HashEqLike<$indexed_ty>,
                    )*
                {
                    session.intern_slotted::<$Configuration, _>(
                        $Configuration::ingredient::<$Db>,
                        StructKey::<$db_lt>($($field_id,)* ::std::marker::PhantomData::default()),
                    )
                }

                $(
                    $(#[$field_attr])*
                    /// In a session: the value is the one the session validated, so its slot is not looked for.
                    #[allow(non_snake_case)]
                    $field_getter_vis fn $field_getter_in_id<'b, $Db>(
                        slot: $zalsa::Slotted<$db_lt, 'b, Self>,
                        _session: &$zalsa::Session<$db_lt, 'b, $Db>,
                    ) -> $zalsa::return_mode_ty!($field_option, $db_lt, $field_ty)
                    where
                        $Db: $zalsa::Database + $zalsa::StoresJar<$zalsa_struct::JarImpl<$Configuration>>,
                    {
                        let fields = slot.resolved().fields();
                        $zalsa::return_mode_expression!(
                            $field_option,
                            $field_ty,
                            &fields.$field_index,
                        )
                    }
                )*

                $(
                    $(#[$field_attr])*
                    $field_getter_vis fn $field_getter_id<$Db>(self, db: &'db $Db) -> $zalsa::return_mode_ty!($field_option, 'db, $field_ty)
                    where
                        $Db: $zalsa::Database + $zalsa::StoresJar<$zalsa_struct::JarImpl<$Configuration>>,
                    {
                        let zalsa = db.zalsa();
                        let fields = $Configuration::ingredient(zalsa).fields(zalsa, self);
                        $zalsa::return_mode_expression!(
                            $field_option,
                            $field_ty,
                            &fields.$field_index,
                        )
                    }
                )*
            }

            // Duplication can be dropped here once we no longer allow the `no_lifetime` hack
            $zalsa::macro_if! {
                iftt ($($db_lt_arg)?) {
                    impl<'__salsa_d> $Struct<'__salsa_d> {
                        /// Debug formatting for this struct with the values of its fields, which are read from `db`.
                        pub fn default_debug_fmt<$Db>(this: Self, db: &$Db, f: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result
                        where
                            $Db: $zalsa::Database + $zalsa::StoresJar<$zalsa_struct::JarImpl<$Configuration>>,
                            // rustc rejects trivial bounds, but it cannot see through higher-ranked bounds
                            // with its check :^)
                            $(for<$db_lt> $field_ty: ::std::fmt::Debug),*
                        {
                            let zalsa = db.zalsa();
                            let fields = $Configuration::ingredient(zalsa).fields(zalsa, this);
                            let mut f = f.debug_struct(stringify!($Struct));
                            $(
                                let f = f.field(stringify!($field_id), &fields.$field_index);
                            )*
                            f.finish()
                        }

                        /// This struct with the values of its fields, which are read from `db`, as something that is `Debug`.
                        pub fn debug<$Db>(self, db: &'__salsa_d $Db) -> impl ::std::fmt::Debug + '__salsa_d
                        where
                            $Db: $zalsa::Database + $zalsa::StoresJar<$zalsa_struct::JarImpl<$Configuration>>,
                            $(for<$db_lt> $field_ty: ::std::fmt::Debug),*
                        {
                            $zalsa::DebugWith::new(move |f| Self::default_debug_fmt(self, db, f))
                        }
                    }
                } else {
                    impl $Struct {
                        /// Debug formatting for this struct with the values of its fields, which are read from `db`.
                        pub fn default_debug_fmt<$Db>(this: Self, db: &$Db, f: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result
                        where
                            $Db: $zalsa::Database + $zalsa::StoresJar<$zalsa_struct::JarImpl<$Configuration>>,
                            // rustc rejects trivial bounds, but it cannot see through higher-ranked bounds
                            // with its check :^)
                            $(for<$db_lt> $field_ty: ::std::fmt::Debug),*
                        {
                            let zalsa = db.zalsa();
                            let fields = $Configuration::ingredient(zalsa).fields(zalsa, this);
                            let mut f = f.debug_struct(stringify!($Struct));
                            $(
                                let f = f.field(stringify!($field_id), &fields.$field_index);
                            )*
                            f.finish()
                        }

                        /// This struct with the values of its fields, which are read from `db`, as something that is `Debug`.
                        pub fn debug<'__salsa_d, $Db>(self, db: &'__salsa_d $Db) -> impl ::std::fmt::Debug + '__salsa_d
                        where
                            $Db: $zalsa::Database + $zalsa::StoresJar<$zalsa_struct::JarImpl<$Configuration>>,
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
