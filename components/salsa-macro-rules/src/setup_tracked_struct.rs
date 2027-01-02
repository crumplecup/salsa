/// Macro for setting up a function that must intern its arguments.
#[macro_export]
macro_rules! setup_tracked_struct {
    (
        // Attributes on the function.
        attrs: [$(#[$attr:meta]),*],

        // Visibility of the struct.
        vis: $vis:vis,

        // Name of the struct.
        Struct: $Struct:ident,

        // Name of the `'db` lifetime that the user gave.
        db_lt: $db_lt:lifetime,

        // Name user gave for `new`.
        new_fn: $new_fn:ident,

        // The constructor for a query that is running and has its token (typically `new_in`)
        new_fn_in: $new_fn_in:ident,

        // Field names.
        field_ids: [$($field_id:ident),*],

        // Tracked field names.
        tracked_ids: [$($tracked_id:ident),*],

        // Visibility and names of tracked fields.
        tracked_getters: [$($tracked_getter_vis:vis $tracked_getter_id:ident),*],

        // Names for the getters of tracked fields that read in a session (typically `foo_in`)
        tracked_getters_in: [$($tracked_getter_in_id:ident),*],

        // Visibility and names of untracked fields.
        untracked_getters: [$($untracked_getter_vis:vis $untracked_getter_id:ident),*],

        // Names for the getters of untracked fields that read in a session (typically `foo_in`)
        untracked_getters_in: [$($untracked_getter_in_id:ident),*],

        // Field types, may reference `db_lt`.
        field_tys: [$($field_ty:ty),*],


        // Tracked field types.
        tracked_tys: [$($tracked_ty:ty),*],

        // Untracked field types.
        untracked_tys: [$($untracked_ty:ty),*],

        // Indices for each field from 0..N -- must be unsuffixed (e.g., `0`, `1`).
        field_indices: [$($field_index:tt),*],

        // Absolute indices of any tracked fields, relative to all other fields of this struct.
        absolute_tracked_indices: [$($absolute_tracked_index:tt),*],

        // Indices of any tracked fields, relative to only tracked fields on this struct.
        relative_tracked_indices: [$($relative_tracked_index:tt),*],

        // Absolute indices of any untracked fields.
        absolute_untracked_indices: [$($absolute_untracked_index:tt),*],

        // Equality functions for tracked fields.
        tracked_field_equalities: [$($tracked_field_equality:tt),*],

        // Equality functions for untracked fields.
        untracked_field_equalities: [$($untracked_field_equality:tt),*],

        // A set of "field options" for each tracked field.
        //
        // Each field option is a tuple `(return_mode, maybe_default)` where:
        //
        // * `return_mode` is an identifier as specified in `salsa_macros::options::Option::returns`
        // * `maybe_default` is either the identifier `default` or `required`
        //
        // These are used to drive conditional logic for each field via recursive macro invocation
        // (see e.g. @return_mode below).
        tracked_options: [$($tracked_option:tt),*],

        // A set of "field options" for each untracked field.
        // (see docs for `tracked_options`).
        untracked_options: [$($untracked_option:tt),*],

        // Attrs for each field.
        tracked_field_attrs: [$([$(#[$tracked_field_attr:meta]),*]),*],
        untracked_field_attrs: [$([$(#[$untracked_field_attr:meta]),*]),*],

        // Number of tracked fields.
        num_tracked_fields: $N:literal,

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
            $Configuration:ident,
            $CACHE:ident,
            $Db:ident,
            $Revision:ident,
        ]
    ) => {
        $(#[$attr])*
        #[derive(Copy, Clone, PartialEq, Eq, Hash)]
        $vis struct $Struct<$db_lt>(
            ::salsa::Id<::salsa::plumbing::One<::salsa::plumbing::tracked_struct::Value<$Struct<'static>>>>,
            ::std::marker::PhantomData<fn() -> &$db_lt ()>
        );

        // An id and a marker: nothing is written through a shared reference to it.
        impl<$db_lt> ::salsa::frozen::Immutable for $Struct<$db_lt> {
            fn immutable() -> ::salsa::frozen::NoInteriorMutability<Self> {
                let _ = ::salsa::frozen::pair(
                    ::salsa::frozen::plain::<::salsa::Id<::salsa::plumbing::One<::salsa::plumbing::tracked_struct::Value<$Struct<'static>>>>>(),
                    <::std::marker::PhantomData<fn() -> &$db_lt ()> as ::salsa::frozen::Immutable>::immutable(),
                );
                ::salsa::frozen::NoInteriorMutability::__of_every_field()
            }
        }

        #[allow(dead_code)]
        #[allow(clippy::all)]
        const _: () = {
            use ::salsa::plumbing as $zalsa;
            use $zalsa::tracked_struct as $zalsa_struct;
            use $zalsa::Revision as $Revision;

            type $Configuration = $Struct<'static>;

            impl<$db_lt, $Db: $zalsa::Database> $zalsa::HasJar<$Db> for $Struct<$db_lt> {
                type Jar = $zalsa_struct::JarImpl<$Configuration>;
            }

            impl $zalsa_struct::Configuration for $Configuration {
                const LOCATION: $zalsa::Location = $zalsa::Location {
                    file: file!(),
                    line: line!(),
                };
                const DEBUG_NAME: &'static str = stringify!($Struct);

                const TRACKED_FIELD_NAMES: &'static [&'static str] = &[
                    $(stringify!($tracked_id),)*
                ];

                const TRACKED_FIELD_INDICES: &'static [usize] = &[
                    $($relative_tracked_index,)*
                ];

                const PERSIST: bool = $persist;

                type Fields = ($($field_ty,)*);

                type Revisions = [$zalsa::AtomicRevision; $N];

                type Struct<$db_lt> = $Struct<$db_lt>;

                fn untracked_fields(fields: &Self::Fields) -> impl ::std::hash::Hash {
                    ( $( &fields.$absolute_untracked_index ),* )
                }

                fn new_revisions(current_revision: $Revision) -> Self::Revisions {
                    std::array::from_fn(|_| $zalsa::AtomicRevision::new(current_revision))
                }

                fn update_fields(
                    current_revision: $Revision,
                    revisions: &Self::Revisions,
                    old_fields: &mut Self::Fields,
                    new_fields: Self::Fields,
                ) -> $zalsa::Updated {
                    let mut updated = $zalsa::Updated::none();
                    $(
                        if $zalsa::update_field(
                            &mut old_fields.$absolute_tracked_index,
                            new_fields.$absolute_tracked_index,
                            $tracked_field_equality,
                        ) {
                            updated.stamp(&revisions[$relative_tracked_index], current_revision);
                        }
                    )*;

                    // If any identity field has changed, the update says so: the tracked struct itself should be considered
                    // changed.
                    $(
                        updated.identity($zalsa::update_field(
                            &mut old_fields.$absolute_untracked_index,
                            new_fields.$absolute_untracked_index,
                            $untracked_field_equality,
                        ));
                    )*
                    updated
                }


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

            impl $Configuration {
                pub fn ingredient<$Db>(db: &$Db) -> &$zalsa_struct::IngredientImpl<Self>
                where
                    $Db: $zalsa::Database + $zalsa::StoresJar<$zalsa_struct::JarImpl<$Configuration>>,
                {
                    Self::ingredient_(db.zalsa())
                }

                fn ingredient_<$Db>(zalsa: &$zalsa::Zalsa<$Db>) -> &$zalsa_struct::IngredientImpl<Self>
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

            impl<$db_lt> $zalsa::FromMinted for $Struct<$db_lt> {
                type Kind = $zalsa::One<$zalsa_struct::Value<$Configuration>>;

                #[inline]
                fn from_minted(tag: $zalsa::Id<Self::Kind>) -> Self {
                    $Struct(tag, ::std::marker::PhantomData)
                }
            }

            impl $zalsa::Tagged for $Struct<'_> {
                type Kind = $zalsa::One<$zalsa_struct::Value<$Configuration>>;

                #[inline]
                fn tag(self) -> $zalsa::Id<Self::Kind> {
                    self.0
                }
            }

            impl $zalsa::AsId for $Struct<'_> {
                #[inline]
                fn as_id(&self) -> $zalsa::Id {
                    self.0.erase()
                }
            }

            impl $zalsa::SalsaStructInDb for $Struct<'_> {
                const LEAF_TYPE_IDS: &'static [$zalsa::TypeId] = &[$zalsa::TypeId::of::<$Struct<'static>>()];

                type Deps = ::std::boxed::Box<$zalsa_struct::JarImpl<$Configuration>>;

                type Shape = $zalsa::One<$zalsa_struct::Value<$Configuration>>;


                type Fate = $zalsa::Mortal;
            }

            impl $zalsa::SlotStruct for $Struct<'_> {
                type Resolved<'s> = $zalsa_struct::Resolved<'s, $Configuration>;
            }

            impl<$Db> $zalsa::ResolveIn<$Db> for $Struct<'_>
            where
                $Db: $zalsa::Database + $zalsa::StoresJar<$zalsa_struct::JarImpl<$Configuration>>,
            {
                #[inline]
                fn resolve(zalsa: &$zalsa::Zalsa<$Db>, tag: $zalsa::Id<<Self as $zalsa::SalsaStructInDb>::Shape>) -> Self::Resolved<'_> {
                    $Configuration::ingredient_(zalsa).resolve(zalsa, tag)
                }

                #[inline]
                fn resolve_if_of(zalsa: &$zalsa::Zalsa<$Db>, id: $zalsa::Id) -> $zalsa::Option<Self::Resolved<'_>> {
                    $Configuration::ingredient_(zalsa).resolve_if_of(zalsa, id)
                }
            }

            impl<$Db> $zalsa::InDb<$Db> for $Struct<'_>
            where
                $Db: $zalsa::Database + $zalsa::StoresJar<$zalsa_struct::JarImpl<$Configuration>>,
            {
                fn indices() -> $zalsa::IngredientIndices {
                    <$Db as $zalsa::StoresJar<$zalsa_struct::JarImpl<$Configuration>>>::FIRST.into()
                }

                #[inline]
                fn guard_if_of(zalsa: &$zalsa::Zalsa<$Db>, id: $zalsa::Id) -> $zalsa::Option<$zalsa::SlotGuard<'_, Self::Shape>> {
                    $Configuration::ingredient_(zalsa).guard_if_of(zalsa, id)
                }

                #[inline]
                fn guard(zalsa: &$zalsa::Zalsa<$Db>, tag: $zalsa::Id<Self::Shape>) -> $zalsa::SlotGuard<'_, Self::Shape> {
                    $Configuration::ingredient_(zalsa).guard(zalsa, tag)
                }

                #[inline]
                fn retain_for_query<__W: $zalsa::Walks, __T: $zalsa::Top<$Db>>(zalsa: &$zalsa::Zalsa<$Db>, zalsa_local: &mut $zalsa::Walking<'_, '_, $Db, __W, __T>, tag: $zalsa::Id<Self::Shape>) {
                    $Configuration::ingredient_(zalsa).report_open(zalsa_local, tag)
                }

                #[inline]
                fn try_guard(zalsa: &$zalsa::Zalsa<$Db>, tag: $zalsa::Id<Self::Shape>) -> $zalsa::Result<$zalsa::SlotGuard<'_, Self::Shape>, $zalsa::Gone> {
                    $Configuration::ingredient_(zalsa).try_guard(zalsa, tag)
                }
            }

            impl $zalsa::Detachable for $Struct<'_> {
                type Static = $Struct<'static>;
                type At<'db> = $Struct<'db>;
            }

            /// A tracked struct is deleted when the query that made it does not make it again, so a link to one is opened with
            /// nothing looked at only when it says which function made it and the value it is in was read from that function.
            impl<__F> $zalsa::OpensFrom<$zalsa::By<__F>, $zalsa::By<__F>> for $Struct<'_> {}

            impl<$Db> $zalsa::TrackedStructInDb<$Db> for $Struct<'_>
            where
                $Db: $zalsa::Database + $zalsa::StoresJar<$zalsa_struct::JarImpl<$Configuration>>,
            {
                type Configuration = $Configuration;

                fn database_key_index(zalsa: &$zalsa::Zalsa<$Db>, id: $zalsa::Id) -> $zalsa::DatabaseKeyIndex {
                    $Configuration::ingredient_(zalsa).database_key_index(id)
                }
            }

            $zalsa::macro_if! { $persist =>
                impl $zalsa::Persist for $Struct<'_> {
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


            $zalsa::macro_if! { $generate_debug_impl =>
                impl ::std::fmt::Debug for $Struct<'_> {
                    fn fmt(&self, f: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
                        f.debug_struct(stringify!($Struct))
                            .field("[salsa id]", &$zalsa::AsId::as_id(self))
                            .finish()
                    }
                }
            }

            impl<$db_lt> $Struct<$db_lt> {
                /// Makes the struct in the running query that `query` is the proof of, and gives back the proof that the
                /// query made it ([`salsa::Made`]), which is also its key and its slot, and is of that query and cannot leave it.
                #[allow(non_snake_case)]
                pub fn $new_fn_in<'b, $Db, __M, __P: $zalsa::Running>(
                    query: &mut $zalsa::Query<$db_lt, 'b, '_, $Db, __M, __P>,
                    $($field_id: $field_ty),*
                ) -> $zalsa::Made<$db_lt, 'b, Self>
                where
                    $Db: $zalsa::Database + $zalsa::StoresJar<$zalsa_struct::JarImpl<$Configuration>>,
                {
                    let this = $Configuration::ingredient_bound(query.zalsa()).new_struct(
                        &mut query.running_state(),
                        ($($field_id,)*)
                    );
                    query.made(this)
                }

                $(
                    $(#[$tracked_field_attr])*
                    /// In a session: the struct is the one the session read-locked, so its slot is not looked for.
                    #[allow(non_snake_case)]
                    $tracked_getter_vis fn $tracked_getter_in_id<'b, $Db, __P: $zalsa::Role>(
                        slot: $zalsa::Slotted<$db_lt, 'b, Self>,
                        session: &mut $zalsa::Session<$db_lt, 'b, '_, $Db, __P>,
                    ) -> $crate::return_mode_ty!($tracked_option, $db_lt, $tracked_ty)
                    where
                        $Db: $zalsa::Database,
                    {
                        let fields = $zalsa_struct::IngredientImpl::<$Configuration>::tracked_field_in(
                            &mut session.state_mut().reborrow_beneath(),
                            slot.id(),
                            slot.resolved(),
                            $relative_tracked_index,
                        );
                        $crate::return_mode_expression!(
                            $tracked_option,
                            $tracked_ty,
                            &fields.$absolute_tracked_index,
                        )
                    }
                )*

                $(
                    $(#[$untracked_field_attr])*
                    /// In a session: the struct is the one the session read-locked, so its slot is not looked for.
                    #[allow(non_snake_case)]
                    $untracked_getter_vis fn $untracked_getter_in_id<'b, $Db, __P: $zalsa::Role>(
                        slot: $zalsa::Slotted<$db_lt, 'b, Self>,
                        _session: &$zalsa::Session<$db_lt, 'b, '_, $Db, __P>,
                    ) -> $crate::return_mode_ty!($untracked_option, $db_lt, $untracked_ty)
                    where
                        $Db: $zalsa::Database,
                    {
                        let fields = $zalsa_struct::IngredientImpl::<$Configuration>::untracked_field_in(slot.resolved());
                        $crate::return_mode_expression!(
                            $untracked_option,
                            $untracked_ty,
                            &fields.$absolute_untracked_index,
                        )
                    }
                )*

            }

            #[allow(unused_lifetimes)]
            impl<'_db> $Struct<'_db> {
                /// Debug formatting for this struct with the values of its fields, which are read from `db`.
                pub fn default_debug_fmt<$Db>(this: Self, db: &$Db, f: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result
                where
                    $Db: $zalsa::Database + $zalsa::StoresJar<$zalsa_struct::JarImpl<$Configuration>>,
                    // The actual lifetime of `Self` does not matter here so we discard
                    // it with the `'_db` lifetime name as we cannot shadow lifetimes.
                    $(for<$db_lt> $field_ty: ::std::fmt::Debug),*
                {
                    let zalsa = db.zalsa();
                    let fields = $Configuration::ingredient_(zalsa).leak_fields(zalsa, this);
                    let mut f = f.debug_struct(stringify!($Struct));
                    let f = f.field("[salsa id]", &$zalsa::AsId::as_id(&this));
                    $(
                        let f = f.field(stringify!($field_id), &fields.$field_index);
                    )*
                    f.finish()
                }

                /// This struct with the values of its fields, which are read in the session, as something that is `Debug`.
                pub fn debug_in<'b, $Db, __P: $zalsa::Role>(
                    slot: $zalsa::Slotted<'_db, 'b, Self>,
                    session: &$zalsa::Session<'_db, 'b, '_, $Db, __P>,
                ) -> impl ::std::fmt::Debug + '_db
                where
                    $Db: $zalsa::Database + $zalsa::StoresJar<$zalsa_struct::JarImpl<$Configuration>>,
                    $(for<$db_lt> $field_ty: ::std::fmt::Debug),*
                {
                    Self::debug(<Self as $zalsa::FromMinted>::from_minted(slot.key().tag()), session.db())
                }

                /// This struct with the values of its fields, which are read from `db`, as something that is `Debug`.
                pub fn debug<$Db>(self, db: &'_db $Db) -> impl ::std::fmt::Debug + '_db
                where
                    $Db: $zalsa::Database + $zalsa::StoresJar<$zalsa_struct::JarImpl<$Configuration>>,
                    $(for<$db_lt> $field_ty: ::std::fmt::Debug),*
                {
                    $zalsa::DebugWith::new(move |f| Self::default_debug_fmt(self, db, f))
                }
            }
        };
    };
}
