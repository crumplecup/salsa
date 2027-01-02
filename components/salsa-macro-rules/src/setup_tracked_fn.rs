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
        Db: {$($Db:tt)+},

        // Name of the database parameter given by the user.
        db: $db:ident,

        // An identifier for each function argument EXCEPT the database.
        // We prefer to use the identifier the user gave, but if the user gave a pattern
        // (e.g., `(a, b): (u32, u32)`) we will synthesize an identifier.
        input_ids: [$($input_id:ident),*],

        // Types of the function arguments (may reference `$generics`).
        input_tys: [$($input_ty:ty),*],
        in_tys: [$({$($in_ty:tt)*}),*],
        key_exprs: [$({$($key_expr:tt)*}),*],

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
        query_form: $query_form:tt,
        query_args: [$({$($query_arg:tt)*}),*],

        // Whether the function is given out as a value that can be called, read by a session, or read by a query,
        // for a function that is defined where nothing outside can name it: a tracked method.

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



        $(self_ty: $self_ty:ty,)?

        // Annoyingly macro-rules hygiene does not extend to items defined in the macro.
        // We have the procedural macro generate names for those items that are
        // not used elsewhere in the user's code.
        unused_names: [
            $zalsa:ident,
            $Configuration:ident,
            $InternedData:ident,
            $FnConfiguration:ident,
            $DB:ident,
            $inner:ident,
        ]
    ) => {
        // The module needs be last in the macro expansion in order to make the tracked
        // function's ident be identified as a function, not a struct, during semantic highlighting.
        // for more details, see https://github.com/salsa-rs/salsa/pull/612.
        #[doc(hidden)]
        #[allow(non_camel_case_types)]
        $vis struct $fn_name {
            _priv: ::std::convert::Infallible,
        }

        const _: () = {
            use ::salsa::plumbing as $zalsa;

            // As visible as the jar, which names it in the types of its ingredients. It is the configuration of what interns the
            // arguments of the function, which is what no database is a parameter of.
            #[doc(hidden)]
            $vis struct $Configuration;

            // The configuration of the function, of the database it is run in: as visible as the jar.
            #[doc(hidden)]
            $vis struct $FnConfiguration<$DB>(::std::marker::PhantomData<fn() -> $DB>);

            impl<$DB: $($Db)+ + $zalsa::StoresJar<$fn_name>> $zalsa::function::Inputs for $FnConfiguration<$DB> {
                fn id_to_input<$db_lt>(zalsa: &$db_lt $zalsa::Zalsa<$DB>, key: $zalsa::Id<Self::StructShape>) -> Self::Input<$db_lt> {
                    $zalsa::macro_if! {
                        if $needs_interner {
                            $fn_name::intern_ingredient_(zalsa).fields_by_id(zalsa, key).clone()
                        } else {
                            $zalsa::FromTagIn::from_tag(key, zalsa)
                        }
                    }
                }

                #[inline(always)]
                fn slot() -> $zalsa::SlotOf<$DB> {
                    <$DB as $zalsa::StoresJar<$fn_name>>::slot_in(
                        <<$fn_name as $zalsa::Jar<$DB>>::Ingredients as $zalsa::Headed<$DB>>::head_slot(),
                    )
                }

                #[inline(always)]
                fn unfinished(cells: &$zalsa::round::Cells<$DB>) -> &$zalsa::round::Made<Self> {
                    let jar = <$DB as $zalsa::StoresJar<$fn_name>>::unfinished_in(cells);
                    $zalsa::macro_if! {
                        if $needs_interner { &jar.0 } else { jar }
                    }
                }

                #[inline(always)]
                fn unfinished_mut(cells: &mut $zalsa::round::Cells<$DB>) -> &mut $zalsa::round::Made<Self> {
                    let jar = <$DB as $zalsa::StoresJar<$fn_name>>::unfinished_in_mut(cells);
                    $zalsa::macro_if! {
                        if $needs_interner { &mut jar.0 } else { jar }
                    }
                }

                #[inline(always)]
                fn lane_mut(
                    lanes: &mut <<$DB as $zalsa::HasJars>::Jars as $zalsa::Jars<$DB>>::Lane,
                ) -> &mut $zalsa::MemoLane<$zalsa::function::Memo<Self>> {
                    let jar = <$DB as $zalsa::StoresJar<$fn_name>>::lane_in_mut(lanes);
                    $zalsa::macro_if! {
                        if $needs_interner { &mut jar.0 } else { jar }
                    }
                }

                #[inline(always)]
                fn ingredient_in_mut(jars: &mut <$DB as $zalsa::HasJars>::Jars) -> &mut $zalsa::function::IngredientImpl<Self> {
                    let jar = <$DB as $zalsa::StoresJar<$fn_name>>::jar_in_mut(jars);
                    $zalsa::macro_if! {
                        if $needs_interner { &mut jar.0 } else { jar }
                    }
                }

                #[inline]
                fn guard_of_live(zalsa: &$zalsa::Zalsa<$DB>, tag: $zalsa::Id<Self::StructShape>) -> $zalsa::SlotGuard<'_, Self::StructShape> {
                    $zalsa::macro_if! {
                        if $needs_interner {
                            $fn_name::intern_ingredient_(zalsa).guard(zalsa, tag)
                        } else {
                            <Self::SalsaStruct<'_> as $zalsa::InDb<$DB>>::guard(zalsa, tag)
                        }
                    }
                }

                #[inline]
                fn open(zalsa: &$zalsa::Zalsa<$DB>, tag: $zalsa::Id<Self::StructShape>) -> $zalsa::Result<$zalsa::SlotGuard<'_, Self::StructShape>, $zalsa::Gone> {
                    $zalsa::macro_if! {
                        if $needs_interner {
                            $zalsa::Result::Ok($fn_name::intern_ingredient_(zalsa).guard(zalsa, tag))
                        } else {
                            <Self::SalsaStruct<'_> as $zalsa::InDb<$DB>>::open(zalsa, tag)
                        }
                    }
                }
            }

            impl<$DB: $($Db)+> $zalsa::HasJar<$DB> for $fn_name {
                type Jar = $fn_name;
            }

            $zalsa::macro_if! {
                if $needs_interner {
                    #[derive(Copy, Clone)]
                    #[doc(hidden)]
                    $vis struct $InternedData<$db_lt>(
                        ::salsa::Id<$zalsa::One<$zalsa::interned::Value<$Configuration>>>,
                        ::std::marker::PhantomData<fn() -> &$db_lt ()>,
                    );

                    impl $zalsa::SalsaStructInDb for $InternedData<'_> {
                        const LEAF_TYPE_IDS: &'static [$zalsa::TypeId] = &[$zalsa::TypeId::of::<$InternedData>()];

                        type Deps = ::std::boxed::Box<$fn_name>;

                        type Shape = $zalsa::One<$zalsa::interned::Value<$Configuration>>;


                        type Fate = $zalsa::Immortal;
                    }

                    impl $zalsa::AsId for $InternedData<'_> {
                        #[inline]
                        fn as_id(&self) -> ::salsa::Id {
                            self.0.erase()
                        }
                    }

                    impl $zalsa::Tagged for $InternedData<'_> {
                        type Kind = $zalsa::One<$zalsa::interned::Value<$Configuration>>;

                        #[inline]
                        fn tag(self) -> $zalsa::Id<Self::Kind> {
                            self.0
                        }
                    }

                    impl $zalsa::FromMinted for $InternedData<'_> {
                        type Kind = $zalsa::One<$zalsa::interned::Value<$Configuration>>;

                        #[inline]
                        fn from_minted(tag: $zalsa::Id<Self::Kind>) -> Self {
                            Self(tag, ::core::marker::PhantomData)
                        }
                    }

                    // The key of a function has no field that is pinned.
                    impl<Db: $zalsa::Database> $zalsa::interned::ReleasesPins<Db, $Configuration> for $Configuration {
                        #[inline(always)]
                        fn release_pins(_fields: &<Self as $zalsa::interned::Configuration>::Fields, _zalsa: &$zalsa::Zalsa<Db>) {}
                    }

                    impl $zalsa::interned::Configuration for $Configuration {
                        const LOCATION: $zalsa::Location = $zalsa::Location {
                            file: file!(),
                            line: line!(),
                        };
                        const DEBUG_NAME: &'static str = concat!($(stringify!($self_ty), "::",)? stringify!($fn_name), "::interned_arguments");
                        const PERSIST: bool = $persist_arguments;

                        type Fields = ($($interned_input_ty),*);

                        type Struct<$db_lt> = $InternedData<$db_lt>;

                        fn serialize<S: $zalsa::serde::Serializer>(
                            fields: &Self::Fields,
                            rows: &$zalsa::RowWriter<'_>,
                            serializer: S,
                        ) -> ::std::result::Result<S::Ok, S::Error> {
                            $zalsa::macro_if! {
                                if $persist_arguments {
                                    {
                                        use $zalsa::persist_dispatch::{ModeByPersist as _, ModeBySerde as _, ModeOf, Modes};
                                        Modes::save(&($((&ModeOf::<$interned_input_ty>::new()).mode()),*), fields, rows, serializer)
                                    }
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
                                if $persist_arguments {
                                    {
                                        use $zalsa::persist_dispatch::{ModeByPersist as _, ModeBySerde as _, ModeOf, Modes};
                                        Modes::load(&($((&ModeOf::<$interned_input_ty>::new()).mode()),*), rows, deserializer)
                                    }
                                } else {
                                    ::std::result::Result::Err(<D::Error as $zalsa::serde::de::Error>::custom(
"this value is not marked with the `persist` attribute, so it cannot be deserialized"))
                                }
                            }
                        }

                        fn held<__H: $zalsa::Holds>(fields: &Self::Fields, holds: &mut __H) {
                            $zalsa::macro_if! {
                                if $persist_arguments {
                                    {
                                        use $zalsa::persist_dispatch::{ModeByPersist as _, ModeBySerde as _, ModeOf, Modes};
                                        Modes::held(&($((&ModeOf::<$interned_input_ty>::new()).mode()),*), fields, holds);
                                    }
                                } else {
                                    let _ = (fields, holds);
                                }
                            }
                        }
                    }
                } else {

                    $zalsa::macro_if! { $persist =>
                        // A key that is written is `Persist` or serde's: the choice is made here where the type is known, and fails to compile where it is neither.
                        #[allow(unused_lifetimes)]
                        fn assert_query_input_is_persistable<$db_lt, $DB: $($Db)+>() {
                            use $zalsa::persist_dispatch::{ModeByPersist as _, ModeBySerde as _, ModeOf};
                            let _ = ($((&ModeOf::<$interned_input_ty>::new()).mode()),*);
                        }
                    }
                }
            }

            $zalsa::macro_if! {
                if $needs_interner {
                    impl $fn_name {
                        /// The query for arguments that a session interns: they are interned in the
                        /// session's own storage, so the key they make is of it, which its type says.
                        $(#[$attr])*
                        #[allow(clippy::needless_lifetimes)]
                        #[inline]
                        pub fn in_session<'__salsa_q, $db_lt, '__salsa_b, $DB, __P: $zalsa::Asks>(
                            session: &mut $zalsa::Session<$db_lt, '__salsa_b, '__salsa_q, $DB, __P>,
                            $($input_id: $($in_ty)*,)*
                        ) -> $zalsa::fetched_ty!(($return_mode, __), '__salsa_q, $output_ty)
                        where
                            $DB: $($Db)+ + $zalsa::StoresJar<$fn_name>,
                        {
                            $zalsa::macro_if! { $track_sites =>
                                session.note_site(::core::panic::Location::caller());
                            }
                            let key = session.intern::<$Configuration, _>(
                                $fn_name::intern_ingredient_::<$DB>,
                                ($($($key_expr)*),*),
                            );
                            let result = session.fetch::<$FnConfiguration<$DB>>($fn_name::fn_ingredient_::<$DB>, key);
                            $zalsa::fetched_expression!(($return_mode, __), $output_ty, result)
                        }

                        /// The same, read by the query that is running, and held: see [`Seared`]. The arguments are
                        /// interned in the query's own storage, so the key they make is of it.
                        $(#[$attr])*
                        #[allow(clippy::needless_lifetimes)]
                        #[inline]
                        pub fn in_query<'__salsa_q, $db_lt, '__salsa_b, $DB, __M, __P: $zalsa::Running>(
                            query: &mut $zalsa::Query<$db_lt, '__salsa_b, '__salsa_q, $DB, __M, __P>,
                            $($input_id: $($in_ty)*,)*
                        ) -> ::std::result::Result<
                            $zalsa::Seared<'__salsa_q, '__salsa_b, <$output_ty as $zalsa::Returns>::Value, $zalsa::By<$fn_name>>,
                            $zalsa::Stopped,
                        >
                        where
                            $DB: $($Db)+ + $zalsa::StoresJar<$fn_name>,
                        {
                            $zalsa::macro_if! { $track_sites =>
                                query.note_site(::core::panic::Location::caller());
                            }
                            let key = query.intern::<$Configuration, _>(
                                $fn_name::intern_ingredient_::<$DB>,
                                ($($($key_expr)*),*),
                            );
                            query.read::<$FnConfiguration<$DB>, $fn_name>($fn_name::fn_ingredient_::<$DB>, key)
                        }
                    }
                } else {
                    impl $fn_name {
                        /// The query for a key that a session has adopted: it is of the session's
                        /// database, which its type says, so the database is not asked.
                        $(#[$attr])*
                        #[allow(clippy::needless_lifetimes)]
                        #[inline]
                        pub fn in_session<'__salsa_q, $db_lt, '__salsa_b, $DB, __P: $zalsa::Asks>(
                            session: &mut $zalsa::Session<$db_lt, '__salsa_b, '__salsa_q, $DB, __P>,
                            $($input_id: $zalsa::Branded<$db_lt, '__salsa_b, $interned_input_ty>,)*
                        ) -> $zalsa::fetched_ty!(($return_mode, __), '__salsa_q, $output_ty)
                        where
                            $DB: $($Db)+ + $zalsa::StoresJar<$fn_name>,
                        {
                            $zalsa::macro_if! { $track_sites =>
                                session.note_site(::core::panic::Location::caller());
                            }
                            let result = session.fetch::<$FnConfiguration<$DB>>(
                                $fn_name::fn_ingredient_::<$DB>,
                                $($input_id),*
                            );
                            $zalsa::fetched_expression!(($return_mode, __), $output_ty, result)
                        }

                        /// The same, read by the query that is running, and held: see [`Seared`].
                        $(#[$attr])*
                        #[allow(clippy::needless_lifetimes)]
                        #[inline]
                        pub fn in_query<'__salsa_q, $db_lt, '__salsa_b, $DB, __M, __P: $zalsa::Running>(
                            query: &mut $zalsa::Query<$db_lt, '__salsa_b, '__salsa_q, $DB, __M, __P>,
                            $($input_id: $zalsa::Branded<$db_lt, '__salsa_b, $interned_input_ty>,)*
                        ) -> ::std::result::Result<
                            $zalsa::Seared<'__salsa_q, '__salsa_b, <$output_ty as $zalsa::Returns>::Value, $zalsa::By<$fn_name>>,
                            $zalsa::Stopped,
                        >
                        where
                            $DB: $($Db)+ + $zalsa::StoresJar<$fn_name>,
                        {
                            $zalsa::macro_if! { $track_sites =>
                                query.note_site(::core::panic::Location::caller());
                            }
                            query.read::<$FnConfiguration<$DB>, $fn_name>(
                                $fn_name::fn_ingredient_::<$DB>,
                                $($input_id),*
                            )
                        }
                    }
                }
            }

            $crate::setup_cycle_recovery! {
                strategy: $cycle_recovery_strategy,
                zalsa: $zalsa,
                config: $FnConfiguration<$DB>,
                generics: [$DB: $($Db)+],
                db_lt: $db_lt,
                db: $DB,
                inputs: [($($input_id),*): ($($interned_input_ty),*)],
                initial: ($($cycle_recovery_initial)*),
                recover: ($($cycle_recovery_fn)*),
            }

            impl<$DB: $($Db)+> $zalsa::function::Configuration for $FnConfiguration<$DB> {
                const LOCATION: $zalsa::Location = $zalsa::Location {
                    file: file!(),
                    line: line!(),
                };
                const DEBUG_NAME: &'static str = concat!($(stringify!($self_ty), "::", )? stringify!($fn_name));
                const PERSIST: bool = $persist;

                type DbView = $DB;

                $zalsa::macro_if! {
                    if $needs_interner {
                        type SalsaStruct<$db_lt> = $InternedData<$db_lt>;
                    } else {
                        type SalsaStruct<$db_lt> = ($($interned_input_ty),*);
                    }
                }

                type StructShape = <Self::SalsaStruct<'static> as $zalsa::SalsaStructInDb>::Shape;

                type Input<$db_lt> = ($($interned_input_ty),*);

                type Output = <$output_ty as $zalsa::Returns>::Value;

                type Eviction = $Eviction;

                type Cycle = $crate::setup_cycle_type!($cycle_recovery_strategy, $zalsa, $FnConfiguration<$DB>);

                type Role = $crate::setup_cycle_role!($cycle_recovery_strategy, $zalsa);

                $($values_equal)+

                $(
                    fn heap_size(value: &Self::Output) -> Option<usize> {
                        Some($heap_size_fn(value))
                    }
                )?

                fn execute<$db_lt, '__salsa_q>(run: $zalsa::function::Run<$db_lt, '__salsa_q, Self>) -> $zalsa::Result<Self::Output, $zalsa::Stopped> {
                    $($inner_fn)*

                    $zalsa::macro_if! {
                        if $query_form {
                            $zalsa::macro_if! {
                                if $needs_interner {
                                    let ($($input_id),*): ($($interned_input_ty),*) = run.input();
                                    run.in_query_keyless::<$fn_name, _>(|$db| {
                                        // The arguments are made of the queries, which then are given up for the one that is run.
                                        let ($($input_id,)*) = ($($($query_arg)*,)*);
                                        $inner(&mut $db.pick(), $($input_id),*)
                                    })
                                } else {
                                    run.in_query::<$fn_name, _>(|$db, $($input_id),*| $inner(&mut $db.pick(), $($input_id),*))
                                }
                            }
                        } else {
                            let $db = run.db();
                            let ($($input_id),*): ($($interned_input_ty),*) = run.input();
                            $inner($db, $($input_id),*)
                        }
                    }
                }

                fn serialize<S: $zalsa::serde::Serializer>(
                    value: &Self::Output,
                    rows: &$zalsa::RowWriter<'_>,
                    serializer: S,
                ) -> ::std::result::Result<S::Ok, S::Error> {
                    $zalsa::macro_if! {
                        if $persist {
                            {
                                use $zalsa::persist_dispatch::{SaveByPersist as _, SaveBySerde as _, SaveOf};
                                (&SaveOf(value)).save_value(rows, serializer)
                            }
                        } else {
                            let _ = (rows, value, serializer);
                            ::std::result::Result::Err(<S::Error as $zalsa::serde::ser::Error>::custom(
"this value is not marked with the `persist` attribute, so it cannot be serialized"))
                        }
                    }
                }

                fn held<__H: $zalsa::Holds>(value: &Self::Output, holds: &mut __H) {
                    $zalsa::macro_if! {
                        if $persist {
                            {
                                use $zalsa::persist_dispatch::{HeldByPersist as _, HeldBySerde as _, HeldOf};
                                (&HeldOf(value)).held_value(holds);
                            }
                        } else {
                            let _ = (value, holds);
                        }
                    }
                }

                fn deserialize<'de, D: $zalsa::serde::Deserializer<'de>>(
                    rows: &$zalsa::RowReader<'_>,
                    deserializer: D,
                ) -> ::std::result::Result<Self::Output, D::Error> {
                    $zalsa::macro_if! {
                        if $persist {
                            {
                                use $zalsa::persist_dispatch::{LoadByPersist as _, LoadBySerde as _, LoadOf};
                                (&LoadOf::<Self::Output>::new()).load_value(rows, deserializer)
                            }
                        } else {
                            let _ = (rows, deserializer);
                            ::std::result::Result::Err(<D::Error as $zalsa::serde::de::Error>::custom(
"this value is not marked with the `persist` attribute, so it cannot be deserialized"))
                        }
                    }
                }
            }

            impl<$DB: $($Db)+> $zalsa::TrackedFnJar<$DB> for $fn_name {}

            impl<$DB: $($Db)+> $zalsa::Jar<$DB> for $fn_name {
                // Where the struct the function is over has its ingredient: after the function's own, if the function interns its arguments.
                const STRUCT_AT: u32 = $zalsa::macro_if! { if $needs_interner { 1 } else { 0 } };

                // The structs this function is over: its own jar, if it interns its arguments, and otherwise the jars of its struct, which
                // the database has to have all of.
                type Deps = $zalsa::macro_if! {
                    if $needs_interner {
                        ::std::boxed::Box<$fn_name>
                    } else {
                        <<$FnConfiguration<$DB> as $zalsa::function::Configuration>::SalsaStruct<'static> as $zalsa::SalsaStructInDb>::Deps
                    }
                };

                type Ingredients = $zalsa::macro_if! {
                    if $needs_interner {
                        $zalsa::Pair<
                            $zalsa::function::IngredientImpl<$FnConfiguration<$DB>>,
                            $zalsa::interned::IngredientImpl<$Configuration>,
                        >
                    } else {
                        $zalsa::function::IngredientImpl<$FnConfiguration<$DB>>
                    }
                };

                fn create_ingredients<W: $zalsa::Wires<Self::Deps>>(
                    first_index: $zalsa::IngredientIndex,
                    wiring: &W,
                ) -> Self::Ingredients {
                    $zalsa::macro_if! { $needs_interner =>
                        let mut columns = ::std::option::Option::None;
                        wiring.each(&mut |wired| columns = ::std::option::Option::Some(wired.columns()));
                        let intern_ingredient = <$zalsa::interned::IngredientImpl<$Configuration>>::new(
                            first_index.successor(0),
                            columns.unwrap_or_default(),
                        );
                    }

                    let fn_ingredient = <$zalsa::function::IngredientImpl<$FnConfiguration<$DB>>>::new::<Self::Deps, W>(
                        wiring,
                        first_index,
                        $capacity,
                    );
                    $zalsa::macro_if! {
                        if $needs_interner {
                            $zalsa::Pair(fn_ingredient, intern_ingredient)
                        } else {
                            fn_ingredient
                        }
                    }
                }
            }

            impl $fn_name {
                $zalsa::gate_accumulated! {
                    /// Reads accumulated values in a session, or says why they cannot be read. The arguments are the ones `in_session` takes, and the key they make
                    /// is of the session's own storage.
                    #[track_caller]
                    #[allow(clippy::needless_lifetimes)]
                    pub fn accumulated_in<'__salsa_q, $db_lt, '__salsa_b, A: ::salsa::Accumulator, $DB>(
                        session: &mut $zalsa::Session<$db_lt, '__salsa_b, '__salsa_q, $DB, impl $zalsa::Asks>,
                        $($input_id: $zalsa::macro_if! {
                            if $needs_interner { $($in_ty)* } else { $zalsa::Branded<$db_lt, '__salsa_b, $interned_input_ty> }
                        },)*
                    ) -> ::std::result::Result<Vec<&'__salsa_q A>, ::salsa::AccumulatorReadError>
                    where
                        $DB: $($Db)+ + $zalsa::StoresJar<$fn_name> + $zalsa::StoresJar<$zalsa::accumulator::JarImpl<A>>,
                    {
                        let key = $zalsa::macro_if! {
                            if $needs_interner {
                                session.intern::<$Configuration, _>(
                                    $fn_name::intern_ingredient_::<$DB>,
                                    ($($($key_expr)*),*),
                                ).tag()
                            } else {
                                ($($input_id.tag()),*)
                            }
                        };
                        let db = session.db();
                        $fn_name::fn_ingredient_(db, db.zalsa()).accumulated_by::<A, _>(db, session.zalsa_local().beneath(), key)
                    }

                }

                $zalsa::macro_if! { $is_specifiable =>
                    /// Specifies the result for a struct that the running query made: `query` is the proof that one is running, and `made`
                    /// that it made the struct, so neither is looked for, and a struct that it did not make is not accepted.
                    pub fn specify_in<$db_lt, '__salsa_b, $DB, __M, __P: $zalsa::Running>(
                        query: &mut $zalsa::Query<$db_lt, '__salsa_b, '_, $DB, __M, __P>,
                        $($input_id: $zalsa::Made<$db_lt, '__salsa_b, $interned_input_ty>,)*
                        value: <$output_ty as $zalsa::Returns>::Value,
                    ) -> ($($zalsa::Slotted<$db_lt, '__salsa_b, $interned_input_ty>),*)
                    where
                        $DB: $($Db)+ + $zalsa::StoresJar<$fn_name>,
                    {
                        let slotted = ($($input_id.slotted()),*);
                        $fn_name::fn_ingredient_(query.db(), query.zalsa()).specify_made(query, $($input_id),*, value);
                        slotted
                    }
                }

                $zalsa::macro_if! { $needs_interner =>
                    #[inline]
                    fn intern_ingredient_<'z, $DB>(
                        zalsa: &'z $zalsa::Zalsa<$DB>,
                    ) -> &'z $zalsa::interned::IngredientImpl<$Configuration>
                    where
                        $DB: $($Db)+ + $zalsa::StoresJar<$fn_name>,
                    {
                        Self::intern_ingredient_bound_(zalsa).ingredient()
                    }

                    #[inline]
                    fn intern_ingredient_bound_<'z, $DB>(
                        zalsa: &'z $zalsa::Zalsa<$DB>,
                    ) -> $zalsa::Bound<'z, $zalsa::interned::IngredientImpl<$Configuration>, $DB>
                    where
                        $DB: $($Db)+ + $zalsa::StoresJar<$fn_name>,
                    {
                        $zalsa::Bound::of_jar_part::<$fn_name>(zalsa, |jar| &jar.1)
                    }
                }

                #[inline]
                fn fn_ingredient_<'z, $DB>(_db: &$DB, zalsa: &'z $zalsa::Zalsa<$DB>) -> $zalsa::Bound<'z, $zalsa::function::IngredientImpl<$FnConfiguration<$DB>>, $DB>
                where
                    $DB: $($Db)+ + $zalsa::StoresJar<$fn_name>,
                {
                    $zalsa::Bound::of_jar::<$fn_name>(zalsa)
                }

                fn fn_ingredient_mut<'a, $DB>(db: &'a mut $DB, outside: &'a mut ::salsa::Outside<$DB>) -> &'a mut $zalsa::function::IngredientImpl<$FnConfiguration<$DB>>
                where
                    $DB: $($Db)+ + $zalsa::StoresJar<$fn_name>,
                {
                    let jar = db.zalsa_mut(outside).jar_mut::<$fn_name>();
                    $zalsa::macro_if! {
                        if $needs_interner { &mut jar.0 } else { jar }
                    }
                }
            }

            $crate::setup_tracked_fn_setter! {
                fn_name: $fn_name,
                setter: [$($setter)?],
                db: [$($Db)+],
                zalsa: $zalsa,
                fn_configuration: $FnConfiguration,
                db_param: $DB,
                needs_interner: $needs_interner,
            }
        };
    };
}

/// The role that a tracked function has in a cycle (see `Configuration::Role`): one that recovers from it owns the round it runs
/// under, and one that does not is a member of the round of whatever it was called from.
#[macro_export]
macro_rules! setup_cycle_role {
    (Panic, $zalsa:ident) => {
        $zalsa::Member
    };
    ($strategy:ident, $zalsa:ident) => {
        $zalsa::Owns
    };
}

/// The type that says how a tracked function is in a cycle (see `Configuration::Cycle`).
#[macro_export]
macro_rules! setup_cycle_type {
    (Panic, $zalsa:ident, $config:ty) => {
        $zalsa::function::NoRecovery
    };
    ($strategy:ident, $zalsa:ident, $config:ty) => {
        $zalsa::function::Recovers<$config>
    };
}

/// The recovery of a tracked function that has one: what it makes of a cycle, as the functions the user gave. A function that has none
/// has no recovery to make.
#[macro_export]
macro_rules! setup_cycle_recovery {
    (
        strategy: Panic,
        $($rest:tt)*
    ) => {};
    (
        strategy: $strategy:ident,
        zalsa: $zalsa:ident,
        config: $config:ty,
        generics: [$($generics:tt)*],
        db_lt: $db_lt:lifetime,
        db: $DB:ident,
        inputs: [($($input_id:ident),*): ($($interned_input_ty:ty),*)],
        initial: ($($cycle_recovery_initial:tt)*),
        recover: ($($cycle_recovery_fn:tt)*),
    ) => {
        impl<$($generics)*> $zalsa::function::Recovery<$config> for $config {
            const IMMEDIATE: bool = $crate::setup_cycle_immediate!($strategy);

            fn initial<$db_lt>(
                query: &mut $zalsa::Query<$db_lt, '_, '_, $DB, $zalsa::Anyone, $zalsa::Owns>,
                id: ::salsa::Id,
                last_provisional_value: Option<::salsa::Provisional<'_, <$config as $zalsa::function::Configuration>::Output>>,
                ($($input_id),*): ($($interned_input_ty),*)
            ) -> <$config as $zalsa::function::Configuration>::Output {
                $crate::setup_cycle_initial_body! {
                    $strategy,
                    ($($cycle_recovery_initial)*),
                    (query, id, last_provisional_value $(, $input_id)*)
                }
            }

            fn recover<$db_lt>(
                query: &mut $zalsa::Query<$db_lt, '_, '_, $DB, $zalsa::Anyone, $zalsa::Owns>,
                cycle: &::salsa::Cycle,
                last_provisional_value: ::salsa::Provisional<'_, <$config as $zalsa::function::Configuration>::Output>,
                value: <$config as $zalsa::function::Configuration>::Output,
                ($($input_id),*): ($($interned_input_ty),*)
            ) -> <$config as $zalsa::function::Configuration>::Output {
                $($cycle_recovery_fn)*(query, cycle, last_provisional_value, value, $($input_id),*)
            }
        }
    };
}

/// Whether the strategy gives every participant of a cycle its initial value.
#[macro_export]
macro_rules! setup_cycle_immediate {
    (FallbackImmediate) => {
        true
    };
    ($strategy:ident) => {
        false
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

/// The setter of the eviction capacity of a tracked function: its own macro, because the bounds on the database are a list of bounds and the
/// name of the setter is optional, and a template cannot repeat both.
#[macro_export]
macro_rules! setup_tracked_fn_setter {
    (
        fn_name: $fn_name:ident,
        setter: [],
        db: [$($Db:tt)+],
        zalsa: $zalsa:ident,
        fn_configuration: $FnConfiguration:ident,
        db_param: $DB:ident,
        needs_interner: $needs_interner:tt,
    ) => {};
    (
        fn_name: $fn_name:ident,
        setter: [$setter:ident],
        db: [$($Db:tt)+],
        zalsa: $zalsa:ident,
        fn_configuration: $FnConfiguration:ident,
        db_param: $DB:ident,
        needs_interner: $needs_interner:tt,
    ) => {
        impl $fn_name {
            /// Sets the eviction capacity. Zero disables eviction.
            ///
            /// **WARNING:** Just like an ordinary write, this method triggers
            /// cancellation. If you invoke it while a snapshot exists, it
            /// will block until that snapshot is dropped -- if that snapshot
            /// is owned by the current thread, this could trigger deadlock.
            fn $setter<$DB>(outside: &mut ::salsa::Outside<$DB>, db: &mut $DB, value: usize)
            where
                $DB: $($Db)+ + $zalsa::StoresJar<$fn_name>,
            {
                $fn_name::fn_ingredient_mut(db, outside).set_capacity(value);
            }
        }
    };
}
