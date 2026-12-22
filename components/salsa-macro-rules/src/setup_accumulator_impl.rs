/// Macro for setting up a function that must intern its arguments.
#[macro_export]
macro_rules! setup_accumulator_impl {
    (
        // Name of the struct
        Struct: $Struct:ident,

        persist: $persist:tt,
        serialize_fn: $($serialize_fn:path)?,
        deserialize_fn: $($deserialize_fn:path)?,

        // Annoyingly macro-rules hygiene does not extend to items defined in the macro.
        // We have the procedural macro generate names for those items that are
        // not used elsewhere in the user's code.
        unused_names: [
            $zalsa:ident,
            $zalsa_struct:ident,
            $ingredient:ident,
            $Codec:ident,
        ]
    ) => {
        #[allow(clippy::all)]
        #[allow(dead_code)]
        const _: () = {
            use salsa::plumbing as $zalsa;
            use salsa::plumbing::accumulator as $zalsa_struct;

            impl<__SalsaDb: $zalsa::Database> $zalsa::HasJar<__SalsaDb> for $Struct {
                type Jar = $zalsa_struct::JarImpl<$Struct>;
            }

            fn $ingredient<__SalsaDb>(zalsa: &$zalsa::Zalsa<__SalsaDb>) -> &$zalsa_struct::IngredientImpl<$Struct>
            where
                __SalsaDb: $zalsa::Database + $zalsa::StoresJar<$zalsa_struct::JarImpl<$Struct>>,
            {
                $zalsa::Headed::<__SalsaDb>::head(<__SalsaDb as $zalsa::StoresJar<$zalsa_struct::JarImpl<$Struct>>>::jar(zalsa))
            }

            $zalsa::macro_if! {
                if $persist {
                    pub struct $Codec;

                    impl $zalsa_struct::AccumulatorCodecImpl<$Struct> for $Codec {
                        fn serialize<S: $zalsa::serde::Serializer>(
                            value: &$Struct,
                            serializer: S,
                        ) -> ::std::result::Result<S::Ok, S::Error> {
                            $($serialize_fn(value, serializer))?
                        }

                        fn deserialize<'de, D: $zalsa::serde::Deserializer<'de>>(
                            deserializer: D,
                        ) -> ::std::result::Result<$Struct, D::Error> {
                            $($deserialize_fn(deserializer))?
                        }
                    }
                } else {}
            }

            impl $zalsa::Accumulator for $Struct {
                const DEBUG_NAME: &'static str = stringify!($Struct);

                $zalsa::macro_if! {
                    if $persist {
                        const CODEC: ::std::option::Option<$zalsa_struct::AccumulatorCodec<Self>> =
                            ::std::option::Option::Some($zalsa_struct::AccumulatorCodec::new::<$Codec>());
                    } else {}
                }

                fn accumulate<Db>(self, db: &Db)
                where
                    Db: $zalsa::Database + $zalsa::StoresJar<$zalsa_struct::JarImpl<$Struct>>,
                {
                    let (zalsa, zalsa_local) = db.zalsas();
                    $ingredient(zalsa).push(zalsa_local, self);
                }

                fn accumulate_in<Db>(self, query: &$zalsa::Query<'_, '_, Db>)
                where
                    Db: $zalsa::Database + $zalsa::StoresJar<$zalsa_struct::JarImpl<$Struct>>,
                {
                    $ingredient(query.zalsa()).push_in(query, self);
                }
            }
        };
    };
}
