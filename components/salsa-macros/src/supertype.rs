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

    // The leaf of the supertype that each variant's first leaf is: the number of the leaves before it. A variant that is a supertype has
    // leaves of its own, so these are not the positions of the variants.
    let first_names: Vec<syn::Ident> = (0..=variant_names.len())
        .map(|i| quote::format_ident!("__SALSA_FIRST_{}", i))
        .collect();
    let firsts: Vec<TokenStream> = (0..=variant_names.len())
        .map(|i| {
            let before = &variant_types[..i];
            quote! { 0 #( + <#before as zalsa::SalsaStructInDb>::LEAF_TYPE_IDS.len() )* }
        })
        .collect();
    // The variant that a leaf is in is found from the first leaf of each variant after it: the end of a variant is the start of the next.
    let ends: Vec<TokenStream> = (1..variant_names.len())
        .map(|i| {
            let name = &first_names[i];
            quote! { Self::#name }
        })
        .collect();
    let firsts_of_variants: Vec<TokenStream> = (0..variant_names.len())
        .map(|i| {
            let name = &first_names[i];
            quote! { salsa::plumbing::Arm::of_leaf(Self::#name) }
        })
        .collect();
    let (first_of_last, firsts_of_init) = firsts_of_variants
        .split_last()
        .expect("a supertype has at least one variant");
    let init_first: Vec<&syn::Ident> = first_names[..variant_names.len() - 1].iter().collect();
    let last_first = &first_names[variant_names.len() - 1];
    let total_first = &first_names[variant_names.len()];
    let variant_firsts: Vec<&syn::Ident> = first_names[..variant_names.len()].iter().collect();
    let leaf_consts = quote! {
        impl #impl_generics #enum_name #type_generics
        #where_clause {
            #(
                #[doc(hidden)]
                const #first_names: usize = #firsts;
            )*
        }
    };

    let (Some((last_name, init_names)), Some((last_type, init_types))) =
        (variant_names.split_last(), variant_types.split_last())
    else {
        return Err(syn::Error::new_spanned(
            &enum_item,
            "a supertype has at least one variant",
        ));
    };

    let as_id = quote! {
        impl #impl_generics zalsa::AsId for #enum_name #type_generics
        #where_clause {
            #[inline]
            fn as_id(&self) -> zalsa::Id {
                match self {
                    #( Self::#variant_names(__v) => zalsa::AsId::as_id(__v).enclosed(#firsts_of_variants).erase(), )*
                }
            }

        }
    };
    let from_tag = quote! {
        impl #impl_generics zalsa::FromTagIn for #enum_name #type_generics
        #where_clause {
            type Kind = zalsa::Many;

            #[inline]
            fn from_tag<__SalsaDb: zalsa::Database>(__tag: zalsa::Id<zalsa::Many>, zalsa: &zalsa::Zalsa<__SalsaDb>) -> Self {
                // The variant that its arm says: the tag was made from the slot of a variant, with the leaf that is its first, and the
                // last is the one that none of the others has the leaf of.
                let __leaf = __tag.arm().leaf();
                #(
                    if __leaf < #ends {
                        return Self::#init_names(<#init_types as zalsa::FromTagIn>::from_tag(__tag.opened(#firsts_of_init), zalsa));
                    }
                )*
                Self::#last_name(<#last_type as zalsa::FromTagIn>::from_tag(__tag.opened(#first_of_last), zalsa))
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
                // Each leaf is an arm of the tags of the supertype, of which there are as many as the bits of a tag say.
                const _: () = assert!(
                    __N <= zalsa::MAX_ARMS,
                    "a supertype has more leaves (variants, and the variants of the supertypes among them) than a tag can name",
                );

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

            type Shape = zalsa::Many;

            #[inline]
            fn is_slot_type(slot: ::core::any::TypeId) -> bool {
                false #( || <#variant_types_static as zalsa::SalsaStructInDb>::is_slot_type(slot) )*
            }

            #[inline]
            fn is_slot_type_at(arm: zalsa::Arm, slot: ::core::any::TypeId) -> bool {
                // The variant that the arm is a leaf of says whether the slot is its own, with the arm as its own.
                let __leaf = arm.leaf();
                #(
                    if __leaf < #ends {
                        return <#init_types as zalsa::SalsaStructInDb>::is_slot_type_at(zalsa::Arm::of_leaf(__leaf - Self::#init_first), slot);
                    }
                )*
                // A leaf past the last is of none.
                (Self::#last_first..Self::#total_first).contains(&__leaf)
                    && <#last_type as zalsa::SalsaStructInDb>::is_slot_type_at(zalsa::Arm::of_leaf(__leaf - Self::#last_first), slot)
            }

            // A supertype can be gone if one of its variants can.
            type Fate = <zalsa::CanBeGone<{ false #( || <#variant_types_static as zalsa::SalsaStructInDb>::CAN_BE_GONE )* }> as zalsa::FateOf>::Fate;

            // A supertype can be an argument of a query with several if all of its variants can.
            const REOPENABLE: bool = true #( && <#variant_types_static as zalsa::SalsaStructInDb>::REOPENABLE )*;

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
                // The variant that the arm of the id says it is asked whether the slot is its own, which it looks at once: an id with an arm
                // past the last leaf is of none.
                let __leaf = id.arm().leaf();
                #(
                    if __leaf < #ends {
                        let __id: zalsa::Id = id.opened(#firsts_of_init);
                        return <#init_types as zalsa::InDb<__SalsaDb>>::guard_if_of(zalsa, __id)
                            .map(<<#init_types as zalsa::SalsaStructInDb>::Shape as zalsa::Shape>::many);
                    }
                )*
                if (Self::#last_first..Self::#total_first).contains(&__leaf) {
                    let __id: zalsa::Id = id.opened(#first_of_last);
                    return <#last_type as zalsa::InDb<__SalsaDb>>::guard_if_of(zalsa, __id)
                        .map(<<#last_type as zalsa::SalsaStructInDb>::Shape as zalsa::Shape>::many);
                }
                ::core::option::Option::None
            }

            #[inline]
            fn guard(zalsa: &zalsa::Zalsa<__SalsaDb>, tag: zalsa::Id<Self::Shape>) -> zalsa::SlotGuard<'_, Self::Shape> {
                // The variant that the arm of the tag says it is: the last is the one that none of the others has the leaf of.
                let __leaf = tag.arm().leaf();
                #(
                    if __leaf < #ends {
                        return <<#init_types as zalsa::SalsaStructInDb>::Shape as zalsa::Shape>::many(<#init_types as zalsa::InDb<__SalsaDb>>::guard(zalsa, tag.opened(#firsts_of_init)));
                    }
                )*
                <<#last_type as zalsa::SalsaStructInDb>::Shape as zalsa::Shape>::many(<#last_type as zalsa::InDb<__SalsaDb>>::guard(zalsa, tag.opened(#first_of_last)))
            }

            #[inline]
            fn retain_for_query<__W: zalsa::Walks, __T: zalsa::Top<__SalsaDb>>(zalsa: &zalsa::Zalsa<__SalsaDb>, zalsa_local: &mut zalsa::Walking<'_, '_, __SalsaDb, __W, __T>, tag: zalsa::Id<Self::Shape>) {
                let __leaf = tag.arm().leaf();
                #(
                    if __leaf < #ends {
                        return <#init_types as zalsa::InDb<__SalsaDb>>::retain_for_query(zalsa, zalsa_local, tag.opened(#firsts_of_init));
                    }
                )*
                <#last_type as zalsa::InDb<__SalsaDb>>::retain_for_query(zalsa, zalsa_local, tag.opened(#first_of_last))
            }

            #[inline]
            fn try_guard(zalsa: &zalsa::Zalsa<__SalsaDb>, tag: zalsa::Id<Self::Shape>) -> ::core::result::Result<zalsa::SlotGuard<'_, Self::Shape>, zalsa::Gone> {
                let __leaf = tag.arm().leaf();
                #(
                    if __leaf < #ends {
                        return <#init_types as zalsa::InDb<__SalsaDb>>::try_guard(zalsa, tag.opened(#firsts_of_init))
                            .map(<<#init_types as zalsa::SalsaStructInDb>::Shape as zalsa::Shape>::many);
                    }
                )*
                <#last_type as zalsa::InDb<__SalsaDb>>::try_guard(zalsa, tag.opened(#first_of_last))
                    .map(<<#last_type as zalsa::SalsaStructInDb>::Shape as zalsa::Shape>::many)
            }
        }
    };

    // The variants of a key of the supertype, as keys of their own: what a query over the supertype matches on, since the slot a key names
    // is of one of the variants, which is looked at once.
    let vis = &enum_item.vis;
    let split_name = quote::format_ident!("{}Split", enum_name);
    let generic_params: Vec<_> = enum_item.generics.params.iter().collect();
    let generic_names: Vec<TokenStream> = enum_item
        .generics
        .params
        .iter()
        .map(|param| match param {
            syn::GenericParam::Lifetime(lt) => {
                let lifetime = &lt.lifetime;
                quote!(#lifetime)
            }
            syn::GenericParam::Type(ty) => {
                let ident = &ty.ident;
                quote!(#ident)
            }
            syn::GenericParam::Const(c) => {
                let ident = &c.ident;
                quote!(#ident)
            }
        })
        .collect();
    let split = quote! {
        #[doc = concat!("The key of a [`", stringify!(#enum_name), "`] as the key of the variant whose slot it names (see [`", stringify!(#enum_name), "::split`]).")]
        #[derive(Clone, Copy)]
        #vis enum #split_name<'__salsa_s, '__salsa_b #(, #generic_params)*> {
            #( #variant_names(salsa::plumbing::Branded<'__salsa_s, '__salsa_b, #variant_types>), )*
        }

        impl #impl_generics #enum_name #type_generics #where_clause {
            /// The key as the key of the variant whose slot it names.
            #vis fn split<'__salsa_s, '__salsa_b, __SalsaDb, __P: salsa::plumbing::Role>(
                key: salsa::plumbing::Branded<'__salsa_s, '__salsa_b, Self>,
                session: &mut salsa::plumbing::Session<'__salsa_s, '__salsa_b, '_, __SalsaDb, __P>,
            ) -> #split_name<'__salsa_s, '__salsa_b #(, #generic_names)*>
            where
                __SalsaDb: salsa::plumbing::Database,
                #( #variant_types: salsa::plumbing::InDb<__SalsaDb>, )*
            {
                // The variant that the arm of the key says it is.
                let __leaf = session.arm(&key).leaf();
                #(
                    if __leaf < #ends {
                        return #split_name::#init_names(session.variant_at::<Self, #init_types>(key, #firsts_of_init));
                    }
                )*
                #split_name::#last_name(session.variant_at::<Self, #last_type>(key, #first_of_last))
            }
        }
    };

    // What each variant is of: its own static form is a variant of the static form of the enum, which is what a detached key names.
    // Only lifetimes are made static, so the impls are of the type and const parameters that the enum has.
    let static_args: Vec<TokenStream> = enum_item
        .generics
        .params
        .iter()
        .map(|param| match param {
            syn::GenericParam::Lifetime(_) => quote!('static),
            syn::GenericParam::Type(ty) => {
                let ident = &ty.ident;
                quote!(#ident)
            }
            syn::GenericParam::Const(c) => {
                let ident = &c.ident;
                quote!(#ident)
            }
        })
        .collect();
    let mut kept_generics = enum_item.generics.clone();
    kept_generics.params = kept_generics
        .params
        .into_iter()
        .filter(|param| !matches!(param, syn::GenericParam::Lifetime(_)))
        .collect();
    kept_generics.where_clause = None;
    let (kept_impl_generics, _, _) = kept_generics.split_for_impl();
    let enum_static = quote!(#enum_name<#(#static_args),*>);
    let variant_of = quote! {
        #(
            impl #kept_impl_generics zalsa::VariantOf<#enum_static> for #variant_types_static {
                const FIRST: zalsa::Arm = zalsa::Arm::of_leaf(<#enum_static>::#variant_firsts);
            }
        )*
    };

    // A key of a supertype is kept and taken in again as one of any other struct is.
    let at_args: Vec<TokenStream> = enum_item
        .generics
        .params
        .iter()
        .map(|param| match param {
            syn::GenericParam::Lifetime(_) => quote!('__salsa_db),
            syn::GenericParam::Type(ty) => {
                let ident = &ty.ident;
                quote!(#ident)
            }
            syn::GenericParam::Const(c) => {
                let ident = &c.ident;
                quote!(#ident)
            }
        })
        .collect();
    let detachable = quote! {
        impl #impl_generics zalsa::Detachable for #enum_name #type_generics #where_clause {
            type Static = #enum_static;
            type At<'__salsa_db> = #enum_name<#(#at_args),*>;
        }
    };

    let all_impls = quote! {
        const _: () = {
            use salsa::plumbing as zalsa;

            #leaf_consts
            #as_id
            #from_tag
            #salsa_struct_in_db
            #in_db
            #variant_of
            #detachable
        };

        #split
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
