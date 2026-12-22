/// Macro for setting up a function that must intern its arguments.
#[macro_export]
macro_rules! setup_tracked_fn {
    (
        // Attributes on the function
        attrs: [$(#[$attr:meta]),*],

        // Visibility of the function
        vis: $vis:vis,

        // Name of the function
        fn_name: $fn_name:ident,

        // Name of the `'db` lifetime that the user gave; if they didn't, then defaults to `'db`
        db_lt: $db_lt:lifetime,

        // Path to the database trait that the user's database parameter used
        Db: $Db:path,

        // Name of the database parameter given by the user.
        db: $db:ident,

        // An identifier for each function argument EXCEPT the database.
        // We prefer to use the identifier the user gave, but if the user gave a pattern
        // (e.g., `(a, b): (u32, u32)`) we will synthesize an identifier.
        input_ids: [$($input_id:ident),*],

        // Types of the function arguments (may reference `$generics`).
        input_tys: [$($input_ty:ty),*],

        // Types of the function arguments as should be put in interned struct.
        interned_input_tys: [$($interned_input_ty:ty),*],

        // Return type of the function (may reference `$generics`).
        output_ty: $output_ty:ty,

        // Function body, may reference identifiers defined in `$input_pats` and the generics from `$generics`
        inner_fn: {$($inner_fn:tt)*},

        // Path to the cycle recovery function to use.
        cycle_recovery_fn: ($($cycle_recovery_fn:tt)*),

        // Path to function to get the initial value to use for cycle recovery.
        cycle_recovery_initial: ($($cycle_recovery_initial:tt)*),

        // Name of cycle recovery strategy variant to use.
        cycle_recovery_strategy: $cycle_recovery_strategy:ident,

        // If true, this is specifiable.
        is_specifiable: $is_specifiable:tt,

        // Equality check strategy function
        values_equal: {$($values_equal:tt)+},

        // If true, the input needs an interner (because it has >1 argument).
        needs_interner: $needs_interner:tt,

        // Whether the function is given out as a value that can be called, read by a session, or read by a query,
        // for a function that is defined where nothing outside can name it: a tracked method.
        expose: $expose:tt,

        // Whether the function says where it was called from, which is what the counts of reads by place are of.
        track_sites: $track_sites:tt,

        // The function used to implement `C::heap_size`.
        heap_size_fn: $($heap_size_fn:path)?,

        // The eviction policy type for this function
        eviction: $Eviction:ty,

        eviction_capacity: $capacity:tt,
        capacity_setter: $($setter:ident)?,

        // The return mode for the function, see `salsa_macros::options::Option::returns`
        return_mode: $return_mode:tt,

        // If true, the input and output values implement `serde::{Serialize, Deserialize}`.
        persist: $persist:tt,
        persist_arguments: $persist_arguments:tt,

        assert_interned_inputs_are_salsa_values: {$($assert_interned_inputs_are_salsa_values:tt)*},

        assert_output_is_salsa_value_or_static: {$($assert_output_is_salsa_value_or_static:tt)*},

        output_erasure: {$($output_erasure:tt)*},

        interned_input_indices: [$($interned_input_index:tt),*],
        interned_input_erasures: [$({$($interned_input_erasure:tt)*}),*],

        $(self_ty: $self_ty:ty,)?

        // Annoyingly macro-rules hygiene does not extend to items defined in the macro.
        // We have the procedural macro generate names for those items that are
        // not used elsewhere in the user's code.
        unused_names: [
            $zalsa:ident,
            $Configuration:ident,
            $InternedData:ident,
            $FN_CACHE:ident,
            $INTERN_CACHE:ident,
            $inner:ident,
        ]
    ) => {
        // Suppress this clippy lint because we sometimes require `'db` where the ordinary Rust rules would not.
        #[allow(clippy::needless_lifetimes)]
        $(#[$attr])*
        $vis fn $fn_name<$db_lt>(
            $db: &$db_lt dyn $Db,
            $($input_id: $input_ty,)*
        ) -> ::salsa::plumbing::return_mode_ty!(($return_mode, __), $db_lt, $output_ty) {
            use ::salsa::plumbing as $zalsa;

            $zalsa::macro_if! { $track_sites =>
                $zalsa::note_site(::core::panic::Location::caller());
            }

            $zalsa::attach_query($db, |zalsa, zalsa_local| {
                let result = $zalsa::macro_if! {
                    if $needs_interner {
                        {
                            let key = $fn_name::intern_ingredient_(zalsa).intern_id(zalsa, zalsa_local, ($($input_id),*));
                            $fn_name::fn_ingredient_($db, zalsa).fetch($db, zalsa_local, key)
                        }
                    } else {
                        {
                            $fn_name::fn_ingredient_($db, zalsa).fetch($db, zalsa_local, $zalsa::AsId::as_id(&($($input_id),*)))
                        }
                    }
                };

                $zalsa::return_mode_expression!(($return_mode, __), $output_ty, result,)
            })
        }

        // The module needs be last in the macro expansion in order to make the tracked
        // function's ident be identified as a function, not a struct, during semantic highlighting.
        // for more details, see https://github.com/salsa-rs/salsa/pull/612.
        #[doc(hidden)]
        #[allow(non_camel_case_types)]
        $vis struct $fn_name {
            _priv: ::std::convert::Infallible,
        }

        // What a tracked method gives out in the place of a function that nothing outside can name: a value that
        // is the function, and is nothing else. The body of a method holds one function, so the names are not shared.
        ::salsa::plumbing::macro_if! { $expose =>
            #[doc(hidden)]
            #[derive(Clone, Copy)]
            struct __SalsaFn;

            #[doc(hidden)]
            #[allow(dead_code)]
            #[inline(always)]
            fn __salsa_fn() -> __SalsaFn {
                __SalsaFn
            }
        }

        const _: () = {
            use ::salsa::plumbing as $zalsa;

            // As visible as the jar, which names it in the types of its ingredients.
            #[doc(hidden)]
            $vis struct $Configuration;

            $zalsa::register_jar! {
                $zalsa::ErasedJar::erase::<$fn_name>()
            }

            impl $zalsa::HasJar for $fn_name {
                type Jar = $fn_name;
                const KIND: $zalsa::JarKind = $zalsa::JarKind::TrackedFn;
            }

            static $FN_CACHE: $zalsa::IngredientCache<$zalsa::function::IngredientImpl<$Configuration>> =
                $zalsa::IngredientCache::new();

            $zalsa::macro_if! {
                if $needs_interner {
                    #[allow(unused_lifetimes)]
                    fn _assert_interned_inputs_are_salsa_values<$db_lt>() {
                        use $zalsa::{SalsaValueDispatch, SalsaValueFallback as _};
                        $($assert_interned_inputs_are_salsa_values)*
                    }
                    let _ = _assert_interned_inputs_are_salsa_values;

                    #[derive(Copy, Clone)]
                    #[doc(hidden)]
                    $vis struct $InternedData<$db_lt>(
                        ::salsa::Id,
                        ::std::marker::PhantomData<fn() -> &$db_lt ()>,
                    );

                    static $INTERN_CACHE: $zalsa::IngredientCache<$zalsa::interned::IngredientImpl<$Configuration>> =
                        $zalsa::IngredientCache::new();

                    impl $zalsa::SalsaStructInDb for $InternedData<'_> {
                        const LEAF_TYPE_IDS: &'static [$zalsa::TypeId] = &[$zalsa::TypeId::of::<$InternedData>()];

                        fn lookup_ingredient_index(aux: &$zalsa::Zalsa) -> $zalsa::IngredientIndices {
                            $zalsa::IngredientIndices::empty()
                        }

                        fn register(_: &mut $zalsa::Registrar) -> $zalsa::IngredientIndices {
                            $zalsa::IngredientIndices::empty()
                        }

                        fn entries(
                            zalsa: &$zalsa::Zalsa
                        ) -> impl Iterator<Item = $zalsa::DatabaseKeyIndex> + '_ {
                            let ingredient_index = zalsa.lookup_jar_by_type::<$fn_name>().successor(0);
                            $zalsa::interned::IngredientImpl::entries(<$Configuration>::intern_ingredient_bound_(zalsa)).map(|entry| entry.key())
                        }

                        #[inline]
                        fn cast(id: $zalsa::Id, type_id: ::core::any::TypeId) -> Option<Self> {
                            if type_id == ::core::any::TypeId::of::<$InternedData>() {
                                Some($InternedData(id, ::core::marker::PhantomData))
                            } else {
                                None
                            }
                        }

                        type Shape = $zalsa::One<$zalsa::interned::Value<$Configuration>>;


                        #[inline]
                        fn guard_if_of(zalsa: &$zalsa::Zalsa, id: $zalsa::Id) -> $zalsa::Option<$zalsa::SlotGuard<'_, Self::Shape>> {
                            zalsa.guard_if_of::<$zalsa::interned::Value<$Configuration>>(id)
                        }

                        #[inline]
                        fn guard(zalsa: &$zalsa::Zalsa, id: $zalsa::Id) -> $zalsa::SlotGuard<'_, Self::Shape> {
                            zalsa.guard::<$zalsa::interned::Value<$Configuration>>(id)
                        }

                        type Fate = $zalsa::Immortal;

                        #[inline]
                        fn try_guard(zalsa: &$zalsa::Zalsa, id: $zalsa::Id) -> $zalsa::Result<$zalsa::SlotGuard<'_, Self::Shape>, $zalsa::Gone> {
                            zalsa.try_guard::<$zalsa::interned::Value<$Configuration>>(id)
                        }
                    }

                    impl $zalsa::AsId for $InternedData<'_> {
                        #[inline]
                        fn as_id(&self) -> ::salsa::Id {
                            self.0
                        }
                    }

                    impl $zalsa::FromId for $InternedData<'_> {
                        #[inline]
                        fn from_id(id: ::salsa::Id) -> Self {
                            Self(id, ::core::marker::PhantomData)
                        }
                    }

                    impl $zalsa::interned::Configuration for $Configuration {
                        const LOCATION: $zalsa::Location = $zalsa::Location {
                            file: file!(),
                            line: line!(),
                        };
                        const DEBUG_NAME: &'static str = concat!($(stringify!($self_ty), "::",)? stringify!($fn_name), "::interned_arguments");
                        const PERSIST: bool = $persist_arguments;

                        type Fields<$db_lt> = ($($interned_input_ty),*);

                        type Struct<$db_lt> = $InternedData<$db_lt>;

                        // The assertion above requires every argument to be `Retained`: a handle that one
                        // holds is said here, as the fields of an interned struct are, so the walk of the
                        // database keeps what the key names.
                        fn fields_erasure() -> $zalsa::Erasure<$zalsa::InternedFieldsOf<Self>> {
                            use $zalsa::Erasures as _;

                            // One family for each argument, so that the proof of an argument is made from its type.
                            struct __SalsaField<const N: usize>;
                            $(
                                impl $zalsa::Family for __SalsaField<$interned_input_index> {
                                    type At<$db_lt> = $interned_input_ty;
                                }
                            )*

                            ($($($interned_input_erasure)*,)*)
                                .written()
                                .retype::<$zalsa::InternedFieldsOf<Self>>()
                        }

                        fn trace_fields<$db_lt>(fields: &Self::Fields<$db_lt>, tracer: &mut dyn ::salsa::Tracer) {
                            use $zalsa::{TraceDispatch, TraceFallback as _};
                            let ($($input_id),*) = fields;
                            $( TraceDispatch::<$interned_input_ty>::trace($input_id, tracer); )*
                        }

                        fn serialize<S: $zalsa::serde::Serializer>(
                            fields: &Self::Fields<'_>,
                            serializer: S,
                        ) -> ::std::result::Result<S::Ok, S::Error> {
                            $zalsa::macro_if! {
                                if $persist_arguments {
                                    $zalsa::serde::Serialize::serialize(fields, serializer)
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
                                if $persist_arguments {
                                    $zalsa::serde::Deserialize::deserialize(deserializer)
                                } else {
                                    ::std::result::Result::Err(<D::Error as $zalsa::serde::de::Error>::custom(
"this value is not marked with the `persist` attribute, so it cannot be deserialized"))
                                }
                            }
                        }
                    }
                } else {
                    type $InternedData<$db_lt> = ($($interned_input_ty),*);

                    $zalsa::macro_if! { $persist =>
                        const fn query_input_is_persistable<T>()
                        where
                            T: $zalsa::serde::Serialize + for<'de> $zalsa::serde::Deserialize<'de>,
                        {
                        }

                        #[allow(unused_lifetimes)]
                        fn assert_query_input_is_persistable<$db_lt>() {
                            query_input_is_persistable::<$($interned_input_ty),*>();
                        }
                    }
                }
            }

            impl $Configuration {
                fn fn_ingredient(db: &dyn $Db) -> &$zalsa::function::IngredientImpl<$Configuration> {
                    let zalsa = db.zalsa();
                    Self::fn_ingredient_(db, zalsa).ingredient()
                }

                #[inline]
                fn fn_ingredient_<'z>(db: &dyn $Db, zalsa: &'z $zalsa::Zalsa) -> $zalsa::Bound<'z, $zalsa::function::IngredientImpl<$Configuration>> {
                    // The ingredient at offset 0 in `$fn_name` is said to have type
                    // `function::IngredientImpl<$Configuration>`, which the cache looks at before it
                    // keeps it.
                    let ingredient = $FN_CACHE.get_or_create::<$fn_name, 0>(zalsa);
                    ingredient.get_or_init(|| <dyn $Db as $Db>::zalsa_register_downcaster(db));
                    ingredient
                }

                pub fn fn_ingredient_mut(db: &mut dyn $Db) -> &mut $zalsa::function::IngredientImpl<Self> {
                    let view = <dyn $Db as $Db>::zalsa_register_downcaster(db);
                    let zalsa_mut = db.zalsa_mut();
                    let (ingredient, _) = zalsa_mut.lookup_jar_ingredient_mut::<$fn_name>();
                    let ingredient = ingredient.assert_type_mut::<$zalsa::function::IngredientImpl<Self>>();
                    ingredient.get_or_init(|| view);
                    ingredient
                }

                $zalsa::macro_if! { $needs_interner =>
                    fn intern_ingredient(
                        zalsa: &$zalsa::Zalsa,
                    ) -> &$zalsa::interned::IngredientImpl<$Configuration> {
                        Self::intern_ingredient_(zalsa)
                    }

                    #[inline]
                    fn intern_ingredient_<'z>(
                        zalsa: &'z $zalsa::Zalsa
                    ) -> &'z $zalsa::interned::IngredientImpl<$Configuration> {
                        Self::intern_ingredient_bound_(zalsa).ingredient()
                    }

                    #[inline]
                    fn intern_ingredient_bound_<'z>(
                        zalsa: &'z $zalsa::Zalsa
                    ) -> $zalsa::Bound<'z, $zalsa::interned::IngredientImpl<$Configuration>> {
                        // When an interner is needed, the ingredient at offset 1 in `$fn_name` is
                        // said to have type `interned::IngredientImpl<$Configuration>`, which the
                        // cache looks at before it keeps it.
                        $INTERN_CACHE.get_or_create::<$fn_name, 1>(zalsa)
                    }
                }
            }

            $zalsa::macro_if! {
                if $needs_interner {
                    // There is no `in_query` for a query with arguments to intern: what it gives back would have to live
                    // no longer than each of them, which their lifetimes, when they are elided, cannot be named for.
                    impl $fn_name {
                        /// The query for arguments that a session interns: they are interned in the
                        /// session's own storage, so the key they make is of it, which its type says.
                        #[allow(clippy::needless_lifetimes)]
                        pub fn in_session<$db_lt, '__salsa_b>(
                            session: &$zalsa::Session<$db_lt, '__salsa_b, dyn $Db>,
                            $($input_id: $input_ty,)*
                        ) -> $zalsa::return_mode_ty!(($return_mode, __), $db_lt, $output_ty) {
                            let key = session.intern::<$Configuration, _>(
                                $Configuration::intern_ingredient_,
                                ($($input_id),*),
                            );
                            let result = session.fetch::<$Configuration>($Configuration::fn_ingredient_, key);
                            $zalsa::return_mode_expression!(($return_mode, __), $output_ty, result,)
                        }
                    }
                } else {
                    impl $fn_name {
                        /// The query for a key that a session has adopted: it is of the session's
                        /// database, which its type says, so the database is not asked.
                        #[allow(clippy::needless_lifetimes)]
                        pub fn in_session<$db_lt, '__salsa_b>(
                            session: &$zalsa::Session<$db_lt, '__salsa_b, dyn $Db>,
                            $($input_id: $zalsa::Branded<$db_lt, '__salsa_b, $interned_input_ty>,)*
                        ) -> $zalsa::return_mode_ty!(($return_mode, __), $db_lt, $output_ty) {
                            let result = session.fetch::<$Configuration>(
                                $Configuration::fn_ingredient_,
                                $($input_id),*
                            );
                            $zalsa::return_mode_expression!(($return_mode, __), $output_ty, result,)
                        }

                        /// The same, read by the query that is running, and held: see [`Seared`].
                        #[allow(clippy::needless_lifetimes)]
                        pub fn in_query<$db_lt, '__salsa_b>(
                            query: &$zalsa::Query<$db_lt, '__salsa_b, dyn $Db>,
                            $($input_id: $zalsa::Branded<$db_lt, '__salsa_b, $interned_input_ty>,)*
                        ) -> $zalsa::Seared<$db_lt, '__salsa_b, $output_ty> {
                            query.read::<$Configuration>(
                                $Configuration::fn_ingredient_,
                                $($input_id),*
                            )
                        }
                    }
                }
            }

            $zalsa::macro_if! { $expose =>
                $zalsa::macro_if! {
                    if $track_sites {
                impl $zalsa::TrackedFn for __SalsaFn {
                    type Db = dyn $Db;
                    type Input<$db_lt> = ($($input_ty,)*);
                    type Returned<$db_lt> = $zalsa::return_mode_ty!(($return_mode, __), $db_lt, $output_ty);

                    #[inline(always)]
                    #[track_caller]
                    fn call<$db_lt>(&self, db: &$db_lt dyn $Db, input: Self::Input<$db_lt>) -> Self::Returned<$db_lt> {
                        let ($($input_id,)*) = input;
                        $fn_name(db, $($input_id),*)
                    }
                }
                    } else {
                impl $zalsa::TrackedFn for __SalsaFn {
                    type Db = dyn $Db;
                    type Input<$db_lt> = ($($input_ty,)*);
                    type Returned<$db_lt> = $zalsa::return_mode_ty!(($return_mode, __), $db_lt, $output_ty);

                    #[inline(always)]
                    fn call<$db_lt>(&self, db: &$db_lt dyn $Db, input: Self::Input<$db_lt>) -> Self::Returned<$db_lt> {
                        let ($($input_id,)*) = input;
                        $fn_name(db, $($input_id),*)
                    }
                }
                    }
                }

                $zalsa::macro_if! {
                    if $needs_interner {
                    } else {
                        impl $zalsa::KeyedFn for __SalsaFn {
                            type Key<$db_lt> = <$Configuration as $zalsa::function::Configuration>::SalsaStruct<$db_lt>;
                            type Output<$db_lt> = <$Configuration as $zalsa::function::Configuration>::Output<$db_lt>;

                            #[inline(always)]
                            fn fetch<'__salsa_s, '__salsa_b>(
                                &self,
                                session: &$zalsa::Session<'__salsa_s, '__salsa_b, dyn $Db>,
                                key: $zalsa::Branded<'__salsa_s, '__salsa_b, Self::Key<'__salsa_s>>,
                            ) -> &'__salsa_s Self::Output<'__salsa_s> {
                                session.fetch::<$Configuration>($Configuration::fn_ingredient_, key)
                            }

                            #[inline(always)]
                            fn read<'__salsa_s, '__salsa_b>(
                                &self,
                                query: &$zalsa::Query<'__salsa_s, '__salsa_b, dyn $Db>,
                                key: $zalsa::Branded<'__salsa_s, '__salsa_b, Self::Key<'__salsa_s>>,
                            ) -> $zalsa::Seared<'__salsa_s, '__salsa_b, Self::Output<'__salsa_s>> {
                                query.read::<$Configuration>($Configuration::fn_ingredient_, key)
                            }
                        }
                    }
                }
            }

            $($assert_output_is_salsa_value_or_static)*

            impl $zalsa::function::Configuration for $Configuration {
                const LOCATION: $zalsa::Location = $zalsa::Location {
                    file: file!(),
                    line: line!(),
                };
                const DEBUG_NAME: &'static str = concat!($(stringify!($self_ty), "::", )? stringify!($fn_name));
                const PERSIST: bool = $persist;

                type DbView = dyn $Db;

                type SalsaStruct<$db_lt> = $InternedData<$db_lt>;

                type StructShape = <$InternedData<'static> as $zalsa::SalsaStructInDb>::Shape;

                type Input<$db_lt> = ($($interned_input_ty),*);

                type Output<$db_lt> = $output_ty;

                type Eviction = $Eviction;

                const CYCLE_STRATEGY: $zalsa::CycleRecoveryStrategy = $zalsa::CycleRecoveryStrategy::$cycle_recovery_strategy;

                $($values_equal)+

                fn output_erasure() -> $zalsa::Erasure<$zalsa::OutputOf<Self>> {
                    $($output_erasure)*
                }

                fn trace_output(output: &Self::Output<'_>, tracer: &mut dyn ::salsa::Tracer) {
                    use $zalsa::{TraceDispatch, TraceFallback as _};
                    TraceDispatch::<Self::Output<'_>>::trace(output, tracer)
                }

                $(
                    fn heap_size(value: &Self::Output<'_>) -> Option<usize> {
                        Some($heap_size_fn(value))
                    }
                )?

                fn execute<$db_lt>($db: &$db_lt Self::DbView, ($($input_id),*): ($($interned_input_ty),*)) -> Self::Output<$db_lt> {
                    $($inner_fn)*

                    $inner($db, $($input_id),*)
                }

                fn cycle_initial<$db_lt>(
                    db: &$db_lt Self::DbView,
                    id: ::salsa::Id,
                    last_provisional_value: Option<&Self::Output<$db_lt>>,
                    ($($input_id),*): ($($interned_input_ty),*)
                ) -> Self::Output<$db_lt> {
                    $crate::setup_cycle_initial_body! {
                        $cycle_recovery_strategy,
                        ($($cycle_recovery_initial)*),
                        (db, id, last_provisional_value $(, $input_id)*)
                    }
                }

                fn recover_from_cycle<$db_lt>(
                    db: &$db_lt dyn $Db,
                    cycle: &::salsa::Cycle,
                    last_provisional_value: &Self::Output<$db_lt>,
                    value: Self::Output<$db_lt>,
                    ($($input_id),*): ($($interned_input_ty),*)
                ) -> Self::Output<$db_lt> {
                    $($cycle_recovery_fn)*(db, cycle, last_provisional_value, value, $($input_id),*)
                }

                fn id_to_input<$db_lt>(zalsa: &$db_lt $zalsa::Zalsa, key: ::salsa::Id) -> Self::Input<$db_lt> {
                    $zalsa::macro_if! {
                        if $needs_interner {
                            $Configuration::intern_ingredient_(zalsa).data(zalsa, key).clone()
                        } else {
                            $zalsa::FromIdWithDb::from_id(key, zalsa)
                        }
                    }
                }

                fn serialize<S: $zalsa::serde::Serializer>(
                    value: &Self::Output<'_>,
                    serializer: S,
                ) -> ::std::result::Result<S::Ok, S::Error> {
                    $zalsa::macro_if! {
                        if $persist {
                            $zalsa::serde::Serialize::serialize(value, serializer)
                        } else {
                            ::std::result::Result::Err(<S::Error as $zalsa::serde::ser::Error>::custom(
"this value is not marked with the `persist` attribute, so it cannot be serialized"))
                        }
                    }
                }

                fn deserialize<'de, D: $zalsa::serde::Deserializer<'de>>(
                    deserializer: D,
                ) -> ::std::result::Result<Self::Output<'static>, D::Error> {
                    $zalsa::macro_if! {
                        if $persist {
                            $zalsa::serde::Deserialize::deserialize(deserializer)
                        } else {
                            ::std::result::Result::Err(<D::Error as $zalsa::serde::de::Error>::custom(
"this value is not marked with the `persist` attribute, so it cannot be deserialized"))
                        }
                    }
                }
            }

            impl $zalsa::TrackedFnJar for $fn_name {}

            impl $zalsa::Jar for $fn_name {
                // The indices of the structs this function is over: they are added before it if they are not in, so there is no order that
                // the jars must be given in.
                type Deps = $zalsa::IngredientIndices;

                type Ingredients = $zalsa::macro_if! {
                    if $needs_interner {
                        (
                            $zalsa::function::IngredientImpl<$Configuration>,
                            $zalsa::interned::IngredientImpl<$Configuration>,
                        )
                    } else {
                        $zalsa::function::IngredientImpl<$Configuration>
                    }
                };

                fn dependencies(registrar: &mut $zalsa::Registrar) -> Self::Deps {
                    $zalsa::macro_if! {
                        if $needs_interner {
                            $zalsa::IngredientIndices::empty()
                        } else {
                            <$InternedData as $zalsa::SalsaStructInDb>::register(registrar)
                        }
                    }
                }

                fn create_ingredients(
                    registrar: &mut $zalsa::Registrar,
                    first_index: $zalsa::IngredientIndex,
                    deps: Self::Deps,
                ) -> Self::Ingredients {
                    let struct_index: $zalsa::IngredientIndices = $zalsa::macro_if! {
                        if $needs_interner {
                            first_index.successor(0).into()
                        } else {
                            deps
                        }
                    };

                    $zalsa::macro_if! { $needs_interner =>
                        let intern_ingredient = <$zalsa::interned::IngredientImpl<$Configuration>>::new(
                            first_index.successor(0),
                            registrar.columns_for(first_index.successor(0)),
                        );
                    }

                    let fn_ingredient = <$zalsa::function::IngredientImpl<$Configuration>>::new(
                        registrar,
                        first_index,
                        struct_index,
                        $capacity,
                    );
                    $zalsa::macro_if! {
                        if $needs_interner {
                            (fn_ingredient, intern_ingredient)
                        } else {
                            fn_ingredient
                        }
                    }
                }
            }

            impl $fn_name {
                $zalsa::gate_accumulated! {
                    /// Reads accumulated values, panicking with a typed
                    /// `AccumulatorReadError` if saved payloads cannot be read.
                    /// Use `try_accumulated` to handle these errors as a `Result`.
                    #[track_caller]
                    pub fn accumulated<$db_lt, A: ::salsa::Accumulator>(
                        $db: &$db_lt dyn $Db,
                        $($input_id: $interned_input_ty,)*
                    ) -> Vec<&$db_lt A> {
                        use ::salsa::plumbing as $zalsa;
                        let key = $zalsa::macro_if! {
                            if $needs_interner {{
                                let (zalsa, zalsa_local) = $db.zalsas();
                                $Configuration::intern_ingredient(zalsa).intern_id(zalsa, zalsa_local, ($($input_id),*))
                            }} else {
                                $zalsa::AsId::as_id(&($($input_id),*))
                            }
                        };

                        $Configuration::fn_ingredient_($db, $db.zalsa()).accumulated_by::<A>($db, key)
                    }

                    /// Reads accumulated values, returning errors from persisted
                    /// accumulator codecs. Query panics and cancellation retain
                    /// their normal Salsa behavior.
                    /// Errors record this call site; `#[track_caller]` helpers
                    /// can forward the location of their own callers.
                    #[track_caller]
                    pub fn try_accumulated<$db_lt, A: ::salsa::Accumulator>(
                        $db: &$db_lt dyn $Db,
                        $($input_id: $interned_input_ty,)*
                    ) -> ::std::result::Result<Vec<&$db_lt A>, ::salsa::AccumulatorReadError> {
                        use ::salsa::plumbing as $zalsa;
                        let key = $zalsa::macro_if! {
                            if $needs_interner {{
                                let (zalsa, zalsa_local) = $db.zalsas();
                                $Configuration::intern_ingredient(zalsa).intern_id(zalsa, zalsa_local, ($($input_id),*))
                            }} else {
                                $zalsa::AsId::as_id(&($($input_id),*))
                            }
                        };

                        $Configuration::fn_ingredient_($db, $db.zalsa()).try_accumulated_by::<A>($db, key)
                    }
                }

                $zalsa::macro_if! { $is_specifiable =>
                    pub fn specify<$db_lt>(
                        $db: &$db_lt dyn $Db,
                        $($input_id: $interned_input_ty,)*
                        value: $output_ty,
                    ) {
                        let key = $zalsa::AsId::as_id(&($($input_id),*));
                        $Configuration::fn_ingredient_($db, $db.zalsa()).specify_and_record(
                            $db,
                            key,
                            value,
                        )
                    }
                }

                $zalsa::macro_if! { $is_specifiable =>
                    /// As `specify`, for a struct that the running query made: `query` is the proof that one is running, and `made`
                    /// that it made the struct, so neither is looked for, and a struct that it did not make is not accepted.
                    pub fn specify_in<$db_lt, '__salsa_b>(
                        query: &$zalsa::Query<$db_lt, '__salsa_b, dyn $Db>,
                        $($input_id: $zalsa::Made<$db_lt, '__salsa_b, $interned_input_ty>,)*
                        value: $output_ty,
                    ) {
                        let key = $zalsa::AsId::as_id(&($($input_id.id()),*));
                        $Configuration::fn_ingredient_(query.db(), query.zalsa()).specify_made(query, key, value)
                    }
                }

                $(
                    /// Sets the eviction capacity. Zero disables eviction.
                    ///
                    /// **WARNING:** Just like an ordinary write, this method triggers
                    /// cancellation. If you invoke it while a snapshot exists, it
                    /// will block until that snapshot is dropped -- if that snapshot
                    /// is owned by the current thread, this could trigger deadlock.
                    fn $setter(db: &mut dyn $Db, value: usize) {
                        $Configuration::fn_ingredient_mut(db).set_capacity(value);
                    }
                )?

                $zalsa::macro_if! { $needs_interner =>
                    #[inline]
                    fn intern_ingredient_(
                        zalsa: &$zalsa::Zalsa,
                    ) -> &$zalsa::interned::IngredientImpl<$Configuration> {
                        $Configuration::intern_ingredient_(zalsa)
                    }

                    #[inline]
                    fn intern_ingredient_bound_(
                        zalsa: &$zalsa::Zalsa,
                    ) -> $zalsa::Bound<'_, $zalsa::interned::IngredientImpl<$Configuration>> {
                        $Configuration::intern_ingredient_bound_(zalsa)
                    }
                }

                #[inline]
                fn fn_ingredient_<'z>(db: &dyn $Db, zalsa: &'z $zalsa::Zalsa) -> $zalsa::Bound<'z, $zalsa::function::IngredientImpl<$Configuration>> {
                    $Configuration::fn_ingredient_(db, zalsa)
                }
            }
        };
    };
}

/// Generate the cycle initializer body for its recovery strategy.
#[macro_export]
macro_rules! setup_cycle_initial_body {
    // Immediate fallback callbacks don't accept the previous value.
    (
        FallbackImmediate,
        ($($callback:tt)*),
        ($db:ident, $id:ident, $previous:ident $(, $input:ident)*)
    ) => {{
        let _ = $previous;
        $($callback)*($db, $id $(, $input)*)
    }};

    // Fixpoint initializers and the unexpected-cycle handler do.
    (
        $strategy:ident,
        ($($callback:tt)*),
        ($db:ident, $id:ident, $previous:ident $(, $input:ident)*)
    ) => {
        $($callback)*($db, $id, $previous, $($input),*)
    };
}
