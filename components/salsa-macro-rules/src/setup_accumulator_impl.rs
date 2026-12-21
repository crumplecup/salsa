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
            $CACHE:ident,
            $ingredient:ident,
            $Codec:ident,
        ]
    ) => {
        #[allow(clippy::all)]
        #[allow(dead_code)]
        const _: () = {
            use salsa::plumbing as $zalsa;
            use salsa::plumbing::accumulator as $zalsa_struct;

            impl $zalsa::HasJar for $Struct {
                type Jar = $zalsa_struct::JarImpl<$Struct>;
                const KIND: $zalsa::JarKind = $zalsa::JarKind::Struct;
            }

            $zalsa::register_jar! {
                $zalsa::ErasedJar::erase::<$Struct>()
            }

            fn $ingredient(zalsa: &$zalsa::Zalsa) -> &$zalsa_struct::IngredientImpl<$Struct> {
                static $CACHE: $zalsa::IngredientCache<$zalsa_struct::IngredientImpl<$Struct>> =
                    $zalsa::IngredientCache::new();

                // The ingredient at offset 0 in `JarImpl<$Struct>` is said to have type
                // `IngredientImpl<$Struct>`, which the cache looks at before it keeps it.
                $CACHE.get_or_create::<$zalsa_struct::JarImpl<$Struct>, 0>(zalsa).ingredient()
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
                    Db: ?Sized + $zalsa::Database,
                {
                    let (zalsa, zalsa_local) = db.zalsas();
                    $ingredient(zalsa).push(zalsa_local, self);
                }

                fn accumulate_in<Db>(self, query: &$zalsa::Query<'_, '_, Db>)
                where
                    Db: ?Sized + $zalsa::Database,
                {
                    $ingredient(query.zalsa()).push_in(query, self);
                }
            }
        };
    };
}
