/// Macro for setting up a function that must intern its arguments.
#[macro_export]
macro_rules! setup_input_struct {
    (
        // Attributes on the struct
        attrs: [$(#[$attr:meta]),*],

        // Visibility of the struct
        vis: $vis:vis,

        // Name of the struct
        Struct: $Struct:ident,

        // Name user gave for `new`
        new_fn: $new_fn:ident,
        new_fn_in: $new_fn_in:ident,

        // A series of option tuples; see `setup_tracked_struct` macro
        field_options: [$($field_option:tt),*],

        // Field names
        field_ids: [$($field_id:ident),*],

        // Names for field getter methods (typically `foo`)
        field_getters: [$($field_getter_vis:vis $field_getter_id:ident),*],

        // Names for the getters that read a field in a session (typically `foo_in`)
        field_getters_in: [$($field_getter_in_id:ident),*],

        // Names for field setter methods (typically `set_foo`)
        field_setters: [$($field_setter_vis:vis $field_setter_id:ident),*],

        // Field types
        field_tys: [$($field_ty:ty),*],

        // Indices for each field from 0..N -- must be unsuffixed (e.g., `0`, `1`).
        field_indices: [$($field_index:tt),*],

        // Attributes for each field
        field_attrs: [$([$(#[$field_attr:meta]),*]),*],

        // Fields that are required (have no default value). Each item is the fields name and type.
        required_fields: [$($required_field_id:ident $required_field_ty:ty),*],

        // Names for the field durability methods on the builder (typically `foo_durability`)
        field_durability_ids: [$($field_durability_id:ident),*],

        // Number of fields
        num_fields: $N:literal,

        // If true, this is a singleton input.
        is_singleton: $is_singleton:tt,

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
            $Builder:ident,
            $CACHE:ident,
            $Db:ident,
        ]
    ) => {
        $(#[$attr])*
        #[derive(Copy, Clone, PartialEq, Eq, Hash)]
        $vis struct $Struct(
            ::salsa::Id<::salsa::plumbing::One<::salsa::plumbing::input::Value<$Struct>>>,
        );

        // An id: nothing is written through a shared reference to it.
        impl ::salsa::frozen::Immutable for $Struct {
            fn immutable() -> ::salsa::frozen::NoInteriorMutability<Self> {
                let _ = ::salsa::frozen::plain::<::salsa::Id<::salsa::plumbing::One<::salsa::plumbing::input::Value<$Struct>>>>();
                ::salsa::frozen::NoInteriorMutability::__of_every_field()
            }
        }

        #[allow(clippy::all)]
        #[allow(dead_code)]
        const _: () = {
            use ::salsa::plumbing as $zalsa;
            use $zalsa::input as $zalsa_struct;

            type $Configuration = $Struct;

            impl<$Db: $zalsa::Database> $zalsa::HasJar<$Db> for $Struct {
                type Jar = $zalsa_struct::JarImpl<$Configuration>;
            }

            impl $zalsa_struct::Configuration for $Configuration {
                const LOCATION: $zalsa::Location = $zalsa::Location {
                    file: file!(),
                    line: line!(),
                };
                const DEBUG_NAME: &'static str = stringify!($Struct);
                const FIELD_DEBUG_NAMES: &'static [&'static str] = &[$(stringify!($field_id)),*];

                const PERSIST: bool = $persist;

                type Singleton = $zalsa::macro_if! {if $is_singleton {$zalsa::input::Singleton} else {$zalsa::input::NotSingleton}};

                type Struct = $Struct;

                type Fields = ($($field_ty,)*);

                type Revisions = [$zalsa::Revision; $N];
                type Durabilities = [$zalsa::Durability; $N];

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
                    $zalsa::Headed::<$Db>::head(<$Db as $zalsa::StoresJar<$zalsa_struct::JarImpl<$Configuration>>>::jar(zalsa))
                }

                pub fn ingredient_mut<$Db>(zalsa_mut: &mut $zalsa::Zalsa<$Db>) -> (&mut $zalsa_struct::IngredientImpl<Self>, &mut $zalsa::Runtime, $zalsa::CurrentRevision)
                where
                    $Db: $zalsa::Database + $zalsa::StoresJar<$zalsa_struct::JarImpl<$Configuration>>,
                {
                    let (jar, runtime, now) = zalsa_mut.jar_and_runtime_mut::<$zalsa_struct::JarImpl<$Configuration>>();
                    (&mut jar.0, runtime, now)
                }
            }

            impl $zalsa::FromMinted for $Struct {
                type Kind = $zalsa::One<$zalsa_struct::Value<$Configuration>>;

                fn from_minted(tag: $zalsa::Id<Self::Kind>) -> Self {
                    Self(tag)
                }
            }

            impl $zalsa::Tagged for $Struct {
                type Kind = $zalsa::One<$zalsa_struct::Value<$Configuration>>;

                #[inline]
                fn tag(self) -> $zalsa::Id<Self::Kind> {
                    self.0
                }
            }

            impl $zalsa::AsId for $Struct {
                fn as_id(&self) -> salsa::Id {
                    self.0.erase()
                }
            }

            $zalsa::macro_if! { $generate_debug_impl =>
                impl ::std::fmt::Debug for $Struct {
                    fn fmt(&self, f: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
                        f.debug_struct(stringify!($Struct))
                            .field("[salsa id]", &self.0)
                            .finish()
                    }
                }
            }

            impl $zalsa_struct::Struct for $Struct {
                type Configuration = $Configuration;
            }

            impl $zalsa::SlotStruct for $Struct {
                type Resolved<'s> = $zalsa_struct::Resolved<'s, $Configuration>;
            }

            impl<$Db> $zalsa::ResolveIn<$Db> for $Struct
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

            impl<$Db> $zalsa::InDb<$Db> for $Struct
            where
                $Db: $zalsa::Database + $zalsa::StoresJar<$zalsa_struct::JarImpl<$Configuration>>,
            {
                fn indices() -> $zalsa::IngredientIndices {
                    <$Db as $zalsa::StoresJar<$zalsa_struct::JarImpl<$Configuration>>>::FIRST.into()
                }

                #[inline]
                fn guard_if_of(zalsa: &$zalsa::Zalsa<$Db>, id: $zalsa::Id) -> $zalsa::Option<$zalsa::SlotGuard<'_, Self::Shape>> {
                    zalsa.owned_guard_if_of::<$zalsa_struct::Value<$Configuration>>(id)
                }

                #[inline]
                fn guard(zalsa: &$zalsa::Zalsa<$Db>, tag: $zalsa::Id<Self::Shape>) -> $zalsa::SlotGuard<'_, Self::Shape> {
                    $Configuration::ingredient_(zalsa).guard(tag)
                }

                #[inline]
                fn try_guard(zalsa: &$zalsa::Zalsa<$Db>, tag: $zalsa::Id<Self::Shape>) -> $zalsa::Result<$zalsa::SlotGuard<'_, Self::Shape>, $zalsa::Gone> {
                    ::std::result::Result::Ok($Configuration::ingredient_(zalsa).guard(tag))
                }
            }

            impl $zalsa::Detachable for $Struct {
                type Static = $Struct;
                type At<'db> = $Struct;
            }

            impl<__B, __R> $zalsa::OpensFrom<__B, __R> for $Struct {}

            impl $zalsa::SalsaStructInDb for $Struct {
                const LEAF_TYPE_IDS: &'static [$zalsa::TypeId] = &[$zalsa::TypeId::of::<$Struct>()];

                type Deps = ::std::boxed::Box<$zalsa_struct::JarImpl<$Configuration>>;

                type Shape = $zalsa::One<$zalsa_struct::Value<$Configuration>>;


                type Fate = $zalsa::Immortal;
            }

            $zalsa::macro_if! { $persist =>
                impl $zalsa::Persist for $Struct {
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
            impl $Struct {
                /// Makes the input in a session: what is made is of the session's storage, which its type
                /// says, so it is not adopted before it is read. A singleton is answered with
                /// [`SingletonMade`](::salsa::SingletonMade) if there is one already.
                #[inline]
                #[allow(non_snake_case)]
                pub fn $new_fn_in<'s, 'b, $Db, __P: $zalsa::Role>(session: &mut $zalsa::Session<'s, 'b, '_, $Db, __P>, $($required_field_id: $required_field_ty),*) -> <<$Configuration as $zalsa_struct::Configuration>::Singleton as $zalsa_struct::SingletonChoice>::Made<$zalsa::Slotted<'s, 'b, Self>>
                where
                    $Db: $zalsa::Database + $zalsa::StoresJar<$zalsa_struct::JarImpl<$Configuration>>,
                {
                    Self::builder($($required_field_id,)*).new_in(session)
                }

                pub fn builder($($required_field_id: $required_field_ty),*) -> <Self as $zalsa_struct::HasBuilder>::Builder
                {
                    builder::new_builder($($zalsa::maybe_default!($field_option, $field_ty, $field_id,)),*)
                }

                $(
                    $(#[$field_attr])*
                    /// In a session: the input is the one the session found the slot of, so the slot is
                    /// not looked for.
                    #[allow(non_snake_case)]
                    $field_getter_vis fn $field_getter_in_id<'s, 'b, $Db, __P: $zalsa::Role>(
                        slot: $zalsa::Slotted<'s, 'b, Self>,
                        session: &mut $zalsa::Session<'s, 'b, '_, $Db, __P>,
                    ) -> $zalsa::return_mode_ty!($field_option, 's, $field_ty)
                    where
                        $Db: $zalsa::Database + $zalsa::StoresJar<$zalsa_struct::JarImpl<$Configuration>>,
                    {
                        let fields = slot.field(session, $field_index);
                        $zalsa::return_mode_expression!(
                            $field_option,
                            $field_ty,
                            &fields.$field_index,
                        )
                    }
                )*

                $(
                    #[must_use]
                    $field_setter_vis fn $field_setter_id<'db, $Db, Key>(
                        outside: &mut ::salsa::Outside<$Db>,
                        key: Key,
                        db: &'db mut $Db,
                    ) -> ::std::result::Result<impl salsa::Setter<FieldTy = $field_ty> + use<'db, $Db, Key>, salsa::NeverChanges>
                    where
                        $Db: $zalsa::Database + $zalsa::StoresJar<$zalsa_struct::JarImpl<$Configuration>>,
                        Key: $zalsa::input::SetterKey<Self, <$Db as ::salsa::Identity>::Is>,
                    {
                        let zalsa = db.zalsa_mut(outside);
                        let (ingredient, runtime, now) = $Configuration::ingredient_mut(zalsa);
                        // The field is asked for the right to be written, and that is refused if it never changes.
                        let writable = ingredient.writable(
                            $zalsa::input::SetterKey::<Self, <$Db as ::salsa::Identity>::Is>::setter_tag(key),
                            $field_index,
                        )?;
                        ::std::result::Result::Ok($zalsa::input::SetterImpl::new(
                            runtime,
                            now,
                            writable,
                            |fields, f| ::std::mem::replace(&mut fields.$field_index, f),
                        ))
                    }
                )*

                $zalsa::macro_if! { $is_singleton =>
                    pub fn try_get<$Db>(db: &$Db) -> Option<salsa::Detached<Self, <$Db as ::salsa::Identity>::Is>>
                    where
                        $Db: $zalsa::Database + $zalsa::StoresJar<$zalsa_struct::JarImpl<$Configuration>>,
                    {
                        let zalsa = db.zalsa();
                        $Configuration::ingredient_(zalsa).singleton_of(zalsa)
                    }

                    /// The singleton in a session, if it was made: found live there, so what is read of it is read with no look.
                    #[inline]
                    pub fn get_in<'s, 'b, $Db, __P: $zalsa::Role>(session: &$zalsa::Session<'s, 'b, '_, $Db, __P>) -> Option<$zalsa::Slotted<'s, 'b, Self>>
                    where
                        $Db: $zalsa::Database + $zalsa::StoresJar<$zalsa_struct::JarImpl<$Configuration>>,
                    {
                        let found = $Configuration::ingredient_(session.db().zalsa()).get_singleton_input()?;
                        session.adopt_slot(found).ok()
                    }

                }

                /// Debug formatting for this struct with the values of its fields, which are read from `db`.
                pub fn default_debug_fmt<$Db>(this: Self, db: &$Db, f: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result
                where
                    $Db: $zalsa::Database + $zalsa::StoresJar<$zalsa_struct::JarImpl<$Configuration>>,
                    // rustc rejects trivial bounds, but it cannot see through higher-ranked bounds
                    // with its check :^)
                    $(for<'__trivial_bounds> $field_ty: ::std::fmt::Debug),*
                {
                    let zalsa = db.zalsa();
                    let mut f = f.debug_struct(stringify!($Struct));
                    let f = f.field("[salsa id]", &$zalsa::AsId::as_id(&this));
                    let fields = $Configuration::ingredient_(zalsa).leak_fields(this);
                    $(
                        let f = f.field(stringify!($field_id), &fields.$field_index);
                    )*
                    f.finish()
                }

                /// This struct with the values of its fields, which are read in the session, as something that is `Debug`.
                pub fn debug_in<'s, 'b, $Db, __P: $zalsa::Role>(
                    slot: $zalsa::Slotted<'s, 'b, Self>,
                    session: &$zalsa::Session<'s, 'b, '_, $Db, __P>,
                ) -> impl ::std::fmt::Debug + 's
                where
                    $Db: $zalsa::Database + $zalsa::StoresJar<$zalsa_struct::JarImpl<$Configuration>>,
                    $(for<'__trivial_bounds> $field_ty: ::std::fmt::Debug),*
                {
                    Self::debug(<Self as $zalsa::FromMinted>::from_minted(slot.key().tag()), session.db())
                }

                /// This struct with the values of its fields, which are read from `db`, as something that is `Debug`.
                pub fn debug<'db, $Db>(self, db: &'db $Db) -> impl ::std::fmt::Debug + 'db
                where
                    $Db: $zalsa::Database + $zalsa::StoresJar<$zalsa_struct::JarImpl<$Configuration>>,
                    $(for<'__trivial_bounds> $field_ty: ::std::fmt::Debug),*
                {
                    $zalsa::DebugWith::new(move |f| Self::default_debug_fmt(self, db, f))
                }
            }

            impl $zalsa_struct::HasBuilder for $Struct {
                type Builder = builder::$Builder;
            }

            // Implement `new` here instead of inside the builder module
            // because $Configuration can't be named in `builder`.
            impl builder::$Builder {
                /// Makes the input in a session: what is made is of the session's storage, which its type
                /// says, so it is not adopted before it is read. A singleton is answered with
                /// [`SingletonMade`](::salsa::SingletonMade) if there is one already.
                pub fn new_in<'s, 'b, $Db, __P: $zalsa::Role>(self, session: &mut $zalsa::Session<'s, 'b, '_, $Db, __P>) -> <<$Configuration as $zalsa_struct::Configuration>::Singleton as $zalsa_struct::SingletonChoice>::Made<$zalsa::Slotted<'s, 'b, $Struct>>
                where
                    $Db: $zalsa::Database + $zalsa::StoresJar<$zalsa_struct::JarImpl<$Configuration>>,
                {
                    let current_revision = session.zalsa().current_revision();
                    let (fields, revision, durabilities) = builder::builder_into_inner(self, current_revision);
                    session.create_input::<$Configuration>(session.registered::<$zalsa_struct::JarImpl<$Configuration>>(), fields, revision, durabilities)
                }
            }

            mod builder {
                use super::*;

                use ::salsa::plumbing as $zalsa;
                use $zalsa::input as $zalsa_struct;

                // These are standalone functions instead of methods on `Builder` to prevent
                // that the enclosing module can call them.
                pub(super) fn new_builder($($field_id: $field_ty),*) -> $Builder {
                    $Builder {
                        fields: ($($field_id,)*),
                        durabilities: [::salsa::Durability::default(); $N],
                    }
                }

                pub(super) fn builder_into_inner(builder: $Builder, revision: $zalsa::Revision) -> (($($field_ty,)*), [$zalsa::Revision; $N], [$zalsa::Durability; $N]) {
                    (builder.fields, [revision; $N], [$(builder.durabilities[$field_index]),*])
                }

                #[must_use]
                pub struct $Builder {
                    /// The field values.
                    fields: ($($field_ty,)*),

                    /// The durabilities per field.
                    durabilities: [::salsa::Durability; $N],
                }

                impl $Builder {
                    /// Sets the durability of all fields.
                    ///
                    /// Overrides any previously set durabilities.
                    pub fn durability(mut self, durability: ::salsa::Durability) -> Self {
                        self.durabilities = [durability; $N];
                        self
                    }

                    $($zalsa::maybe_default_tt! { $field_option =>
                        /// Sets the value of the field `$field_id`.
                        #[must_use]
                        pub fn $field_id(mut self, value: $field_ty) -> Self
                        {
                            self.fields.$field_index = value;
                            self
                        }
                    })*

                    $(
                        /// Sets the durability for the field `$field_id`.
                        #[must_use]
                        #[allow(non_snake_case)]
                        pub fn $field_durability_id(mut self, durability: ::salsa::Durability) -> Self
                        {
                            self.durabilities[$field_index] = durability;
                            self
                        }
                    )*
                }
            }
        };
    };
}
