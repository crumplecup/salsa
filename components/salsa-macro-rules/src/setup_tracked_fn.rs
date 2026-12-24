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
        expose: $expose:tt,
        handle: $Handle:ident,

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
        // Suppress this clippy lint because we sometimes require `'db` where the ordinary Rust rules would not.
        #[allow(clippy::needless_lifetimes)]
        $(#[$attr])*
        $vis fn $fn_name<$db_lt, $DB>(
            $db: &$db_lt $DB,
            $($input_id: $input_ty,)*
        ) -> ::salsa::plumbing::return_mode_ty!(($return_mode, __), $db_lt, $output_ty)
        where
            $DB: $($Db)+ + ::salsa::plumbing::StoresJar<$fn_name>,
        {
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

        // What a tracked method gives out, to be read by key or called without naming the database: a value that is the
        // function, and is nothing else.
        ::salsa::plumbing::macro_if! { $expose =>
            #[doc(hidden)]
            #[allow(non_camel_case_types)]
            #[derive(Clone, Copy)]
            $vis struct $Handle;

            impl $fn_name {
                #[doc(hidden)]
                #[inline(always)]
                $vis fn handle() -> $Handle {
                    $Handle
                }
            }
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
                fn id_to_input<$db_lt>(zalsa: &$db_lt $zalsa::Zalsa<$DB>, key: ::salsa::Id) -> Self::Input<$db_lt> {
                    $zalsa::macro_if! {
                        if $needs_interner {
                            $fn_name::intern_ingredient_(zalsa).fields_by_id(zalsa, key).clone()
                        } else {
                            $zalsa::FromIdWithDb::from_id(key, zalsa)
                        }
                    }
                }

                #[inline]
                fn guard_of_live(zalsa: &$zalsa::Zalsa<$DB>, id: ::salsa::Id) -> $zalsa::SlotGuard<'_, Self::StructShape> {
                    $zalsa::macro_if! {
                        if $needs_interner {
                            $fn_name::intern_ingredient_(zalsa).guard(zalsa, id)
                        } else {
                            <Self::SalsaStruct<'_> as $zalsa::InDb<$DB>>::guard(zalsa, id)
                        }
                    }
                }

                #[inline]
                fn open(zalsa: &$zalsa::Zalsa<$DB>, id: ::salsa::Id) -> $zalsa::Result<$zalsa::SlotGuard<'_, Self::StructShape>, $zalsa::Gone> {
                    $zalsa::macro_if! {
                        if $needs_interner {
                            $zalsa::Result::Ok($fn_name::intern_ingredient_(zalsa).guard(zalsa, id))
                        } else {
                            <Self::SalsaStruct<'_> as $zalsa::InDb<$DB>>::open(zalsa, id)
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
                        ::salsa::Id,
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

                        type Fields = ($($interned_input_ty),*);

                        type Struct<$db_lt> = $InternedData<$db_lt>;

                        fn serialize<S: $zalsa::serde::Serializer>(
                            fields: &Self::Fields,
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
                        ) -> ::std::result::Result<Self::Fields, D::Error> {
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

            $zalsa::macro_if! {
                if $needs_interner {
                    impl $fn_name {
                        /// The query for arguments that a session interns: they are interned in the
                        /// session's own storage, so the key they make is of it, which its type says.
                        $(#[$attr])*
                        #[allow(clippy::needless_lifetimes)]
                        pub fn in_session<$db_lt, '__salsa_b, $DB>(
                            session: &$zalsa::Session<$db_lt, '__salsa_b, $DB>,
                            $($input_id: $($in_ty)*,)*
                        ) -> $zalsa::return_mode_ty!(($return_mode, __), $db_lt, $output_ty)
                        where
                            $DB: $($Db)+ + $zalsa::StoresJar<$fn_name>,
                        {
                            $zalsa::macro_if! { $track_sites =>
                                $zalsa::note_site(::core::panic::Location::caller());
                            }
                            let key = session.intern::<$Configuration, _>(
                                $fn_name::intern_ingredient_::<$DB>,
                                ($($($key_expr)*),*),
                            );
                            let result = session.fetch::<$FnConfiguration<$DB>>($fn_name::fn_ingredient_::<$DB>, key);
                            $zalsa::return_mode_expression!(($return_mode, __), $output_ty, result,)
                        }

                        /// The same, read by the query that is running, and held: see [`Seared`]. The arguments are
                        /// interned in the query's own storage, so the key they make is of it.
                        $(#[$attr])*
                        #[allow(clippy::needless_lifetimes)]
                        pub fn in_query<$db_lt, '__salsa_b, $DB>(
                            query: &$zalsa::Query<$db_lt, '__salsa_b, $DB>,
                            $($input_id: $($in_ty)*,)*
                        ) -> $zalsa::Seared<$db_lt, '__salsa_b, $output_ty>
                        where
                            $DB: $($Db)+ + $zalsa::StoresJar<$fn_name>,
                        {
                            $zalsa::macro_if! { $track_sites =>
                                $zalsa::note_site(::core::panic::Location::caller());
                            }
                            let key = query.intern::<$Configuration, _>(
                                $fn_name::intern_ingredient_::<$DB>,
                                ($($($key_expr)*),*),
                            );
                            query.read::<$FnConfiguration<$DB>>($fn_name::fn_ingredient_::<$DB>, key)
                        }
                    }
                } else {
                    impl $fn_name {
                        /// The query for a key that a session has adopted: it is of the session's
                        /// database, which its type says, so the database is not asked.
                        $(#[$attr])*
                        #[allow(clippy::needless_lifetimes)]
                        pub fn in_session<$db_lt, '__salsa_b, $DB>(
                            session: &$zalsa::Session<$db_lt, '__salsa_b, $DB>,
                            $($input_id: $zalsa::Branded<$db_lt, '__salsa_b, $interned_input_ty>,)*
                        ) -> $zalsa::return_mode_ty!(($return_mode, __), $db_lt, $output_ty)
                        where
                            $DB: $($Db)+ + $zalsa::StoresJar<$fn_name>,
                        {
                            $zalsa::macro_if! { $track_sites =>
                                $zalsa::note_site(::core::panic::Location::caller());
                            }
                            let result = session.fetch::<$FnConfiguration<$DB>>(
                                $fn_name::fn_ingredient_::<$DB>,
                                $($input_id),*
                            );
                            $zalsa::return_mode_expression!(($return_mode, __), $output_ty, result,)
                        }

                        /// The same, read by the query that is running, and held: see [`Seared`].
                        $(#[$attr])*
                        #[allow(clippy::needless_lifetimes)]
                        pub fn in_query<$db_lt, '__salsa_b, $DB>(
                            query: &$zalsa::Query<$db_lt, '__salsa_b, $DB>,
                            $($input_id: $zalsa::Branded<$db_lt, '__salsa_b, $interned_input_ty>,)*
                        ) -> $zalsa::Seared<$db_lt, '__salsa_b, $output_ty>
                        where
                            $DB: $($Db)+ + $zalsa::StoresJar<$fn_name>,
                        {
                            $zalsa::macro_if! { $track_sites =>
                                $zalsa::note_site(::core::panic::Location::caller());
                            }
                            query.read::<$FnConfiguration<$DB>>(
                                $fn_name::fn_ingredient_::<$DB>,
                                $($input_id),*
                            )
                        }
                    }
                }
            }

            $zalsa::macro_if! { $expose =>
                $zalsa::macro_if! {
                    if $track_sites {
                impl<$DB: $($Db)+ + $zalsa::StoresJar<$fn_name>> $zalsa::TrackedFn<$DB> for $Handle {
                    type Input<$db_lt> = ($($input_ty,)*);
                    type Returned<$db_lt> = $zalsa::return_mode_ty!(($return_mode, __), $db_lt, $output_ty);

                    #[inline(always)]
                    #[track_caller]
                    fn call<$db_lt>(&self, db: &$db_lt $DB, input: Self::Input<$db_lt>) -> Self::Returned<$db_lt> {
                        let ($($input_id,)*) = input;
                        $fn_name(db, $($input_id),*)
                    }
                }
                    } else {
                impl<$DB: $($Db)+ + $zalsa::StoresJar<$fn_name>> $zalsa::TrackedFn<$DB> for $Handle {
                    type Input<$db_lt> = ($($input_ty,)*);
                    type Returned<$db_lt> = $zalsa::return_mode_ty!(($return_mode, __), $db_lt, $output_ty);

                    #[inline(always)]
                    fn call<$db_lt>(&self, db: &$db_lt $DB, input: Self::Input<$db_lt>) -> Self::Returned<$db_lt> {
                        let ($($input_id,)*) = input;
                        $fn_name(db, $($input_id),*)
                    }
                }
                    }
                }

                $zalsa::macro_if! {
                    if $needs_interner {
                    } else {
                        impl<$DB: $($Db)+ + $zalsa::StoresJar<$fn_name>> $zalsa::KeyedFn<$DB> for $Handle {
                            type Key<$db_lt> = <$FnConfiguration<$DB> as $zalsa::function::Configuration>::SalsaStruct<$db_lt>;
                            type Output = <$FnConfiguration<$DB> as $zalsa::function::Configuration>::Output;

                            #[inline(always)]
                            fn fetch<'__salsa_s, '__salsa_b>(
                                &self,
                                session: &$zalsa::Session<'__salsa_s, '__salsa_b, $DB>,
                                key: $zalsa::Branded<'__salsa_s, '__salsa_b, Self::Key<'__salsa_s>>,
                            ) -> &'__salsa_s Self::Output {
                                session.fetch::<$FnConfiguration<$DB>>($fn_name::fn_ingredient_::<$DB>, key)
                            }

                            #[inline(always)]
                            fn read<'__salsa_s, '__salsa_b>(
                                &self,
                                query: &$zalsa::Query<'__salsa_s, '__salsa_b, $DB>,
                                key: $zalsa::Branded<'__salsa_s, '__salsa_b, Self::Key<'__salsa_s>>,
                            ) -> $zalsa::Seared<'__salsa_s, '__salsa_b, Self::Output> {
                                query.read::<$FnConfiguration<$DB>>($fn_name::fn_ingredient_::<$DB>, key)
                            }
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

                type SalsaStruct<$db_lt> = $InternedData<$db_lt>;

                type StructShape = <$InternedData<'static> as $zalsa::SalsaStructInDb>::Shape;

                type Input<$db_lt> = ($($interned_input_ty),*);

                type Output = $output_ty;

                type Eviction = $Eviction;

                type Cycle = $crate::setup_cycle_type!($cycle_recovery_strategy, $zalsa, $FnConfiguration<$DB>);

                $($values_equal)+

                $(
                    fn heap_size(value: &Self::Output) -> Option<usize> {
                        Some($heap_size_fn(value))
                    }
                )?

                fn execute<$db_lt>(run: $zalsa::function::Run<$db_lt, Self>) -> Self::Output {
                    $($inner_fn)*

                    $zalsa::macro_if! {
                        if $query_form {
                            $zalsa::macro_if! {
                                if $needs_interner {
                                    let ($($input_id),*): ($($interned_input_ty),*) = run.input();
                                    run.in_query_keyless(|$db| $inner($db, $($($query_arg)*),*))
                                } else {
                                    run.in_query(|$db, $($input_id),*| $inner($db, $($input_id),*))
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
                        <$InternedData<'static> as $zalsa::SalsaStructInDb>::Deps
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
                    /// Reads accumulated values, panicking with a typed
                    /// `AccumulatorReadError` if saved payloads cannot be read.
                    /// Use `try_accumulated` to handle these errors as a `Result`.
                    #[track_caller]
                    pub fn accumulated<$db_lt, A: ::salsa::Accumulator>(
                        $db: &$db_lt (impl $($Db)+ + $zalsa::StoresJar<$fn_name> + $zalsa::StoresJar<$zalsa::accumulator::JarImpl<A>>),
                        $($input_id: $interned_input_ty,)*
                    ) -> Vec<&$db_lt A>
                    {
                        use ::salsa::plumbing as $zalsa;
                        let key = $zalsa::macro_if! {
                            if $needs_interner {{
                                let (zalsa, zalsa_local) = $db.zalsas();
                                $fn_name::intern_ingredient_(zalsa).intern_id(zalsa, zalsa_local, ($($input_id),*))
                            }} else {
                                $zalsa::AsId::as_id(&($($input_id),*))
                            }
                        };

                        $fn_name::fn_ingredient_($db, $db.zalsa()).accumulated_by::<A>($db, key)
                    }

                    /// [`Self::accumulated`] in a session: the arguments are the ones `in_session` takes, and the key they make
                    /// is of the session's own storage.
                    #[track_caller]
                    #[allow(clippy::needless_lifetimes)]
                    pub fn accumulated_in<$db_lt, '__salsa_b, A: ::salsa::Accumulator, $DB>(
                        session: &$zalsa::Session<$db_lt, '__salsa_b, $DB>,
                        $($input_id: $zalsa::macro_if! {
                            if $needs_interner { $($in_ty)* } else { $zalsa::Branded<$db_lt, '__salsa_b, $interned_input_ty> }
                        },)*
                    ) -> Vec<&$db_lt A>
                    where
                        $DB: $($Db)+ + $zalsa::StoresJar<$fn_name> + $zalsa::StoresJar<$zalsa::accumulator::JarImpl<A>>,
                    {
                        let key = $zalsa::macro_if! {
                            if $needs_interner {
                                session.intern::<$Configuration, _>(
                                    $fn_name::intern_ingredient_::<$DB>,
                                    ($($($key_expr)*),*),
                                ).id()
                            } else {
                                ($($input_id.id()),*)
                            }
                        };
                        let db = session.db();
                        $fn_name::fn_ingredient_(db, db.zalsa()).accumulated_by::<A>(db, key)
                    }

                    /// [`Self::try_accumulated`] in a session: the arguments are the ones `in_session` takes, and the key they make
                    /// is of the session's own storage.
                    #[track_caller]
                    #[allow(clippy::needless_lifetimes)]
                    pub fn try_accumulated_in<$db_lt, '__salsa_b, A: ::salsa::Accumulator, $DB>(
                        session: &$zalsa::Session<$db_lt, '__salsa_b, $DB>,
                        $($input_id: $zalsa::macro_if! {
                            if $needs_interner { $($in_ty)* } else { $zalsa::Branded<$db_lt, '__salsa_b, $interned_input_ty> }
                        },)*
                    ) -> ::std::result::Result<Vec<&$db_lt A>, ::salsa::AccumulatorReadError>
                    where
                        $DB: $($Db)+ + $zalsa::StoresJar<$fn_name> + $zalsa::StoresJar<$zalsa::accumulator::JarImpl<A>>,
                    {
                        let key = $zalsa::macro_if! {
                            if $needs_interner {
                                session.intern::<$Configuration, _>(
                                    $fn_name::intern_ingredient_::<$DB>,
                                    ($($($key_expr)*),*),
                                ).id()
                            } else {
                                ($($input_id.id()),*)
                            }
                        };
                        let db = session.db();
                        $fn_name::fn_ingredient_(db, db.zalsa()).try_accumulated_by::<A>(db, key)
                    }

                    /// Reads accumulated values, returning errors from persisted
                    /// accumulator codecs. Query panics and cancellation retain
                    /// their normal Salsa behavior.
                    /// Errors record this call site; `#[track_caller]` helpers
                    /// can forward the location of their own callers.
                    #[track_caller]
                    pub fn try_accumulated<$db_lt, A: ::salsa::Accumulator>(
                        $db: &$db_lt (impl $($Db)+ + $zalsa::StoresJar<$fn_name> + $zalsa::StoresJar<$zalsa::accumulator::JarImpl<A>>),
                        $($input_id: $interned_input_ty,)*
                    ) -> ::std::result::Result<Vec<&$db_lt A>, ::salsa::AccumulatorReadError>
                    {
                        use ::salsa::plumbing as $zalsa;
                        let key = $zalsa::macro_if! {
                            if $needs_interner {{
                                let (zalsa, zalsa_local) = $db.zalsas();
                                $fn_name::intern_ingredient_(zalsa).intern_id(zalsa, zalsa_local, ($($input_id),*))
                            }} else {
                                $zalsa::AsId::as_id(&($($input_id),*))
                            }
                        };

                        $fn_name::fn_ingredient_($db, $db.zalsa()).try_accumulated_by::<A>($db, key)
                    }
                }

                $zalsa::macro_if! { $is_specifiable =>
                    pub fn specify<$db_lt, $DB>(
                        $db: &$db_lt $DB,
                        $($input_id: $interned_input_ty,)*
                        value: $output_ty,
                    )
                    where
                        $DB: $($Db)+ + $zalsa::StoresJar<$fn_name>,
                    {
                        let key = $zalsa::AsId::as_id(&($($input_id),*));
                        $fn_name::fn_ingredient_($db, $db.zalsa()).specify_and_record(
                            $db,
                            key,
                            value,
                        )
                    }
                }

                $zalsa::macro_if! { $is_specifiable =>
                    /// As `specify`, for a struct that the running query made: `query` is the proof that one is running, and `made`
                    /// that it made the struct, so neither is looked for, and a struct that it did not make is not accepted.
                    pub fn specify_in<$db_lt, '__salsa_b, $DB>(
                        query: &$zalsa::Query<$db_lt, '__salsa_b, $DB>,
                        $($input_id: $zalsa::Made<$db_lt, '__salsa_b, $interned_input_ty>,)*
                        value: $output_ty,
                    )
                    where
                        $DB: $($Db)+ + $zalsa::StoresJar<$fn_name>,
                    {
                        let key = $zalsa::AsId::as_id(&($($input_id.id()),*));
                        $fn_name::fn_ingredient_(query.db(), query.zalsa()).specify_made(query, key, value)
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

                fn fn_ingredient_mut<$DB>(db: &mut $DB) -> &mut $zalsa::function::IngredientImpl<$FnConfiguration<$DB>>
                where
                    $DB: $($Db)+ + $zalsa::StoresJar<$fn_name>,
                {
                    let jar = db.zalsa_mut().jar_mut::<$fn_name>();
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
                db: &$db_lt $DB,
                id: ::salsa::Id,
                last_provisional_value: Option<&<$config as $zalsa::function::Configuration>::Output>,
                ($($input_id),*): ($($interned_input_ty),*)
            ) -> <$config as $zalsa::function::Configuration>::Output {
                $crate::setup_cycle_initial_body! {
                    $strategy,
                    ($($cycle_recovery_initial)*),
                    (db, id, last_provisional_value $(, $input_id)*)
                }
            }

            fn recover<$db_lt>(
                db: &$db_lt $DB,
                cycle: &::salsa::Cycle,
                last_provisional_value: &<$config as $zalsa::function::Configuration>::Output,
                value: <$config as $zalsa::function::Configuration>::Output,
                ($($input_id),*): ($($interned_input_ty),*)
            ) -> <$config as $zalsa::function::Configuration>::Output {
                $($cycle_recovery_fn)*(db, cycle, last_provisional_value, value, $($input_id),*)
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
            fn $setter<$DB>(db: &mut $DB, value: usize)
            where
                $DB: $($Db)+ + $zalsa::StoresJar<$fn_name>,
            {
                $fn_name::fn_ingredient_mut(db).set_capacity(value);
            }
        }
    };
}
