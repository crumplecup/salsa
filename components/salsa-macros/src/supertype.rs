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

    let (Some((last_name, init_names)), Some((last_type, init_types))) =
        (variant_names.split_last(), variant_types.split_last())
    else {
        return Err(syn::Error::new_spanned(
            &enum_item,
            "a supertype has at least one variant",
        ));
    };
    let from_tag = quote! {
        impl #impl_generics zalsa::FromTagIn for #enum_name #type_generics
        #where_clause {
            type Kind = zalsa::Many;

            #[inline]
            fn from_tag<__SalsaDb: zalsa::Database>(__tag: zalsa::Id<zalsa::Many>, zalsa: &zalsa::Zalsa<__SalsaDb>) -> Self {
                // The variant whose slot it is: each is asked, by the type of the slot, for the tag of its own shape. A `Many` tag was made
                // from the slot of one of them, so the last is the one that none of the others said it was.
                #(
                    if let ::core::option::Option::Some(__variant_tag) = zalsa.tag_if_a::<#init_types>(__tag.erase()) {
                        return Self::#init_names(<#init_types as zalsa::FromTagIn>::from_tag(__variant_tag, zalsa));
                    }
                )*
                Self::#last_name(<#last_type as zalsa::FromTagIn>::from_tag(zalsa.tag_of_the_rest::<#last_type>(__tag), zalsa))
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

            type Shape = zalsa::Many;

            #[inline]
            fn is_slot_type(slot: ::core::any::TypeId) -> bool {
                false #( || <#variant_types_static as zalsa::SalsaStructInDb>::is_slot_type(slot) )*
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
                // Any variant's slot is a slot of the supertype, whichever page it is in: each variant says whether the slot is its own.
                #(
                    if let ::core::option::Option::Some(guard) = <#variant_types as zalsa::InDb<__SalsaDb>>::guard_if_of(zalsa, id) {
                        return ::core::option::Option::Some(<<#variant_types as zalsa::SalsaStructInDb>::Shape as zalsa::Shape>::many(guard));
                    }
                )*
                ::core::option::Option::None
            }

            #[inline]
            fn guard(zalsa: &zalsa::Zalsa<__SalsaDb>, tag: zalsa::Id<Self::Shape>) -> zalsa::SlotGuard<'_, Self::Shape> {
                // The tag is of the slot of one of the variants: the last is the one that none of the others says it is.
                #(
                    if let ::core::option::Option::Some(tag) = zalsa.tag_if_a::<#init_types>(tag.erase()) {
                        return <<#init_types as zalsa::SalsaStructInDb>::Shape as zalsa::Shape>::many(<#init_types as zalsa::InDb<__SalsaDb>>::guard(zalsa, tag));
                    }
                )*
                <<#last_type as zalsa::SalsaStructInDb>::Shape as zalsa::Shape>::many(<#last_type as zalsa::InDb<__SalsaDb>>::guard(zalsa, zalsa.tag_of_the_rest::<#last_type>(tag)))
            }

            #[inline]
            fn retain_for_query(zalsa: &zalsa::Zalsa<__SalsaDb>, zalsa_local: &mut zalsa::Local<'_, '_, __SalsaDb>, tag: zalsa::Id<Self::Shape>) {
                #(
                    if let ::core::option::Option::Some(tag) = zalsa.tag_if_a::<#init_types>(tag.erase()) {
                        return <#init_types as zalsa::InDb<__SalsaDb>>::retain_for_query(zalsa, zalsa_local, tag);
                    }
                )*
                <#last_type as zalsa::InDb<__SalsaDb>>::retain_for_query(zalsa, zalsa_local, zalsa.tag_of_the_rest::<#last_type>(tag))
            }

            #[inline]
            fn try_guard(zalsa: &zalsa::Zalsa<__SalsaDb>, tag: zalsa::Id<Self::Shape>) -> ::core::result::Result<zalsa::SlotGuard<'_, Self::Shape>, zalsa::Gone> {
                #(
                    if let ::core::option::Option::Some(tag) = zalsa.tag_if_a::<#init_types>(tag.erase()) {
                        return <#init_types as zalsa::InDb<__SalsaDb>>::try_guard(zalsa, tag)
                            .map(<<#init_types as zalsa::SalsaStructInDb>::Shape as zalsa::Shape>::many);
                    }
                )*
                <#last_type as zalsa::InDb<__SalsaDb>>::try_guard(zalsa, zalsa.tag_of_the_rest::<#last_type>(tag))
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
                #(
                    if let ::core::option::Option::Some(variant) = session.variant::<Self, #init_types>(key) {
                        return #split_name::#init_names(variant);
                    }
                )*
                #split_name::#last_name(session.variant_of_the_rest::<Self, #last_type>(key))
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
            impl #kept_impl_generics zalsa::VariantOf<#enum_static> for #variant_types_static {}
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
