use proc_macro2::TokenStream;
use syn::visit_mut::VisitMut;

use crate::token_stream_with_error;

/// The implementation of the `supertype` macro.
///
/// For an entity enum `Foo` with variants `Variant1, ..., VariantN`, we generate
/// mappings between the variants and their corresponding supertypes.
pub(crate) fn supertype(input: proc_macro::TokenStream) -> proc_macro::TokenStream {
    let enum_item = parse_macro_input!(input as syn::ItemEnum);
    match enum_impl(enum_item) {
        Ok(v) => v.into(),
        Err(e) => token_stream_with_error(input, e),
    }
}

fn enum_impl(enum_item: syn::ItemEnum) -> syn::Result<TokenStream> {
    let enum_name = enum_item.ident.clone();
    let mut variant_names = Vec::new();
    let mut variant_types = Vec::new();
    if enum_item.variants.is_empty() {
        return Err(syn::Error::new(
            enum_item.enum_token.span,
            "empty enums are not permitted",
        ));
    }
    for variant in &enum_item.variants {
        let valid = match &variant.fields {
            syn::Fields::Unnamed(fields) => {
                variant_names.push(variant.ident.clone());
                variant_types.push(fields.unnamed[0].ty.clone());
                fields.unnamed.len() == 1
            }
            syn::Fields::Unit | syn::Fields::Named(_) => false,
        };
        if !valid {
            return Err(syn::Error::new(
                variant.ident.span(),
                "the only form allowed is `Variant(SalsaStruct)`",
            ));
        }
    }

    let (impl_generics, type_generics, where_clause) = enum_item.generics.split_for_impl();

    let as_id = quote! {
        impl #impl_generics zalsa::AsId for #enum_name #type_generics
        #where_clause {
            #[inline]
            fn as_id(&self) -> zalsa::Id {
                match self {
                    #( Self::#variant_names(__v) => zalsa::AsId::as_id(__v), )*
                }
            }
        }
    };

    let from_id = quote! {
        impl #impl_generics zalsa::FromIdWithDb for #enum_name #type_generics
        #where_clause {
            #[inline]
            fn from_id<__SalsaDb: zalsa::Database>(__id: zalsa::Id, zalsa: &zalsa::Zalsa<__SalsaDb>) -> Self {
                let __type_id = zalsa.lookup_page_type_id(__id);
                <Self as zalsa::SalsaStructInDb>::cast(__id, __type_id).expect("invalid enum variant")
            }
        }
    };

    // Build variant types with all enum lifetime params replaced by 'static,
    // for use in const context (where generic lifetime params are not available).
    let enum_lifetimes: Vec<syn::Lifetime> = enum_item
        .generics
        .lifetimes()
        .map(|lt| lt.lifetime.clone())
        .collect();
    let variant_types_static: Vec<syn::Type> = variant_types
        .iter()
        .map(|ty| replace_lifetimes_with_static(ty, &enum_lifetimes))
        .collect();

    // Generate variant index identifiers for the const concatenation
    let variant_indices: Vec<syn::Ident> = variant_names
        .iter()
        .enumerate()
        .map(|(i, _)| quote::format_ident!("__VARIANT_{}", i))
        .collect();

    let salsa_struct_in_db = quote! {
        impl #impl_generics zalsa::SalsaStructInDb for #enum_name #type_generics
        #where_clause {
            const LEAF_TYPE_IDS: &'static [zalsa::TypeId] = {
                // Get each variant's leaf type IDs as consts.
                // We use the 'static version of variant types since consts
                // cannot reference generic lifetime parameters.
                #(
                    const #variant_indices: &[zalsa::TypeId] =
                        <#variant_types_static as zalsa::SalsaStructInDb>::LEAF_TYPE_IDS;
                )*

                // Total number of leaf type IDs across all variants
                const __N: usize = #( #variant_indices.len() + )* 0;

                // Build concatenated array
                const __IDS: [zalsa::TypeId; __N] = {
                    let mut __result = [zalsa::TypeId::of::<()>(); __N];
                    let mut __dst: usize = 0;
                    #(
                        {
                            let mut __i: usize = 0;
                            while __i < #variant_indices.len() {
                                __result[__dst] = #variant_indices[__i];
                                __dst += 1;
                                __i += 1;
                            }
                        }
                    )*
                    __result
                };
                &__IDS
            };

            // What a jar that is of the supertype is wired to: the wiring of each variant.
            type Deps = ( #( <#variant_types as zalsa::SalsaStructInDb>::Deps, )* );

            #[inline]
            fn cast(id: zalsa::Id, type_id: ::core::any::TypeId) -> Option<Self> {
                #(
                    // Subtle: the ingredient can be missing, but in this case the id cannot come
                    // from it - because it wasn't initialized yet.
                    if let Some(result) = <#variant_types as zalsa::SalsaStructInDb>::cast(id, type_id) {
                        Some(Self::#variant_names(result))
                    } else
                )*
                {
                    None
                }
            }

            type Shape = zalsa::Many;

            #[inline]
            fn is_slot_type(slot: ::core::any::TypeId) -> bool {
                false #( || <#variant_types_static as zalsa::SalsaStructInDb>::is_slot_type(slot) )*
            }

            // A supertype can be gone if one of its variants can.
            type Fate = <zalsa::CanBeGone<{ false #( || <#variant_types_static as zalsa::SalsaStructInDb>::CAN_BE_GONE )* }> as zalsa::FateOf>::Fate;

        }
    };

    let mut db_generics = enum_item.generics.clone();
    db_generics
        .params
        .push(syn::parse_quote!(__SalsaDb: zalsa::Database));
    let (db_impl_generics, _, _) = db_generics.split_for_impl();
    let in_db = quote! {
        impl #db_impl_generics zalsa::InDb<__SalsaDb> for #enum_name #type_generics
        where
            #( #variant_types: zalsa::InDb<__SalsaDb>, )*
        {
            fn indices() -> zalsa::IngredientIndices {
                // Constants, which name no lifetime parameter of the enum: the leaves of each variant are what its static form has.
                const __LEAVES: &[&[zalsa::TypeId]] =
                    &[#( <#variant_types_static as zalsa::SalsaStructInDb>::LEAF_TYPE_IDS ),*];
                zalsa::assert_supertype_no_overlap(
                    stringify!(#enum_name),
                    __LEAVES,
                    &[#( stringify!(#variant_names) ),*],
                );
                zalsa::IngredientIndices::merge([ #( <#variant_types as zalsa::InDb<__SalsaDb>>::indices() ),* ])
            }

            #[inline]
            fn guard_if_of(zalsa: &zalsa::Zalsa<__SalsaDb>, id: zalsa::Id) -> ::core::option::Option<zalsa::SlotGuard<'_, Self::Shape>> {
                // Any variant's slot is a slot of the supertype, whichever page it is in: each variant says whether the slot is its own.
                #(
                    if let ::core::option::Option::Some(guard) = <#variant_types as zalsa::InDb<__SalsaDb>>::guard_if_of(zalsa, id) {
                        return ::core::option::Option::Some(<<#variant_types as zalsa::SalsaStructInDb>::Shape as zalsa::Shape>::many(guard));
                    }
                )*
                ::core::option::Option::None
            }

            #[inline]
            fn guard(zalsa: &zalsa::Zalsa<__SalsaDb>, id: zalsa::Id) -> zalsa::SlotGuard<'_, Self::Shape> {
                // The `Id` could map to any variant of the supertype enum.
                match <Self as zalsa::InDb<__SalsaDb>>::guard_if_of(zalsa, id) {
                    ::core::option::Option::Some(guard) => guard,
                    ::core::option::Option::None => zalsa.foreign_struct(id),
                }
            }

            #[inline]
            fn try_guard(zalsa: &zalsa::Zalsa<__SalsaDb>, id: zalsa::Id) -> ::core::result::Result<zalsa::SlotGuard<'_, Self::Shape>, zalsa::Gone> {
                #(
                    if zalsa.names_a::<#variant_types>(id) {
                        return <#variant_types as zalsa::InDb<__SalsaDb>>::try_guard(zalsa, id)
                            .map(<<#variant_types as zalsa::SalsaStructInDb>::Shape as zalsa::Shape>::many);
                    }
                )*
                zalsa.foreign_struct(id)
            }
        }
    };

    let all_impls = quote! {
        const _: () = {
            use salsa::plumbing as zalsa;

            #as_id
            #from_id
            #salsa_struct_in_db
            #in_db
        };
    };
    Ok(all_impls)
}

/// Replace all occurrences of the given lifetime parameters with `'static`.
///
/// This is needed because associated consts cannot reference generic lifetime
/// parameters from the enclosing impl block.
fn replace_lifetimes_with_static(ty: &syn::Type, lifetimes: &[syn::Lifetime]) -> syn::Type {
    struct LifetimeReplacer<'a>(&'a [syn::Lifetime]);

    impl VisitMut for LifetimeReplacer<'_> {
        fn visit_lifetime_mut(&mut self, lt: &mut syn::Lifetime) {
            if self.0.iter().any(|param_lt| param_lt.ident == lt.ident) {
                *lt = syn::Lifetime::new("'static", lt.apostrophe);
            }
        }
    }

    let mut ty = ty.clone();
    LifetimeReplacer(lifetimes).visit_type_mut(&mut ty);
    ty
}
