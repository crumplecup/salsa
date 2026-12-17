use proc_macro2::TokenStream;
use quote::quote;

/// `derive(Retained)`: every field is `Retained`, which the bounds below require of the compiler, and `trace`
/// traces every field, which is generated from the same list, so a field cannot be proved and then left out.
pub(crate) fn retained_derive(input: syn::DeriveInput) -> syn::Result<TokenStream> {
    if let syn::Data::Union(union) = &input.data {
        return Err(syn::Error::new_spanned(
            union.union_token,
            "`derive(Retained)` does not support `union`",
        ));
    }

    let ident = &input.ident;
    let field_types = all_field_types(&input.data);
    let trace_body = trace_body(&input.data, &|_| false, &|_, field| {
        quote! { ::salsa::Trace::trace(#field, tracer); }
    });

    let mut generics = input.generics.clone();
    generics.make_where_clause().predicates.extend(
        field_types
            .iter()
            .map(|ty| -> syn::WherePredicate { syn::parse_quote!(#ty: ::salsa::Retained) }),
    );
    let (impl_generics, type_generics, where_clause) = generics.split_for_impl();

    Ok(quote! {
        #[automatically_derived]
        impl #impl_generics ::salsa::Trace for #ident #type_generics #where_clause {
            fn trace(&self, tracer: &mut dyn ::salsa::Tracer) {
                #trace_body
            }
        }

        #[automatically_derived]
        // SAFETY: Every field is `Retained`, by the bounds, and `trace` traces every field.
        unsafe impl #impl_generics ::salsa::Retained for #ident #type_generics #where_clause {}
    })
}

/// The type of every field of the data.
pub(crate) fn all_field_types(data: &syn::Data) -> Vec<syn::Type> {
    let fields: Vec<&syn::Fields> = match data {
        syn::Data::Struct(data) => vec![&data.fields],
        syn::Data::Enum(data) => data
            .variants
            .iter()
            .map(|variant| &variant.fields)
            .collect(),
        syn::Data::Union(_) => Vec::new(),
    };
    fields
        .into_iter()
        .flat_map(|fields| fields.iter().map(|field| field.ty.clone()))
        .collect()
}

/// The body of a `trace` that says every field of the data that `skip` does not name: `call` makes the
/// statement for one field, given its type and the reference that is bound to it. The fields are
/// all bound by one pattern, so a field cannot be left out by being left out of a list.
pub(crate) fn trace_body(
    data: &syn::Data,
    skip: &dyn Fn(&syn::Field) -> bool,
    call: &dyn Fn(&syn::Type, TokenStream) -> TokenStream,
) -> TokenStream {
    match data {
        syn::Data::Struct(data) => {
            let (pattern, calls) = fields_of(&data.fields, skip, call);
            quote! { let Self #pattern = self; #calls }
        }
        syn::Data::Enum(data) => {
            if data.variants.is_empty() {
                return quote! { match *self {} };
            }
            let arms = data.variants.iter().map(|variant| {
                let name = &variant.ident;
                let (pattern, calls) = fields_of(&variant.fields, skip, call);
                quote! { Self::#name #pattern => { #calls } }
            });
            quote! { match self { #(#arms)* } }
        }
        // Refused by the derive before this is called; a union that got here is refused again, not guessed at.
        syn::Data::Union(_) => {
            quote! { ::core::compile_error!("`derive(Retained)` does not support `union`"); }
        }
    }
}

/// The pattern that binds every field, and the calls that trace what it binds.
fn fields_of(
    fields: &syn::Fields,
    skip: &dyn Fn(&syn::Field) -> bool,
    call: &dyn Fn(&syn::Type, TokenStream) -> TokenStream,
) -> (TokenStream, TokenStream) {
    let bindings = |name: syn::Ident, field: &syn::Field| {
        if skip(field) {
            (quote! { _ }, TokenStream::new())
        } else {
            (quote! { #name }, call(&field.ty, quote! { #name }))
        }
    };
    match fields {
        syn::Fields::Named(named) => {
            let (patterns, calls): (Vec<_>, Vec<_>) = named
                .named
                .iter()
                // A named field has its name; one that does not is not a field of `Fields::Named`.
                .filter_map(|field| {
                    let name = field.ident.clone()?;
                    let (binding, call) = bindings(name.clone(), field);
                    // Shorthand for a field that is bound, and `name: _` for one that is skipped.
                    Some(if skip(field) {
                        (quote! { #name: #binding }, call)
                    } else {
                        (binding, call)
                    })
                })
                .unzip();
            (quote! { { #(#patterns),* } }, quote! { #(#calls)* })
        }
        syn::Fields::Unnamed(unnamed) => {
            let (patterns, calls): (Vec<_>, Vec<_>) = unnamed
                .unnamed
                .iter()
                .enumerate()
                .map(|(i, field)| bindings(quote::format_ident!("field_{i}"), field))
                .unzip();
            (quote! { ( #(#patterns),* ) }, quote! { #(#calls)* })
        }
        syn::Fields::Unit => (quote! {}, quote! {}),
    }
}

/// `derive(Immutable)`: every field type is `Immutable`, which the bounds require of the compiler, and the body asks
/// each field of every variant for its evidence, by one pattern that binds all of them, so a field that is added is
/// a field that needs evidence, and cannot be left out of a list. The evidence of the type is made by exchange of
/// theirs.
pub(crate) fn immutable_derive(input: syn::DeriveInput) -> syn::Result<TokenStream> {
    if let syn::Data::Union(union) = &input.data {
        return Err(syn::Error::new_spanned(
            union.union_token,
            "`derive(Immutable)` does not support `union`",
        ));
    }

    let ident = &input.ident;
    let field_types = all_field_types(&input.data);
    let body = trace_body(&input.data, &|_| false, &|ty, field| {
        quote! {
            let _: ::salsa::frozen::NoInteriorMutability<#ty> =
                <#ty as ::salsa::frozen::Immutable>::immutable();
            let _ = #field;
        }
    });

    let mut generics = input.generics.clone();
    generics.make_where_clause().predicates.extend(
        field_types.iter().map(|ty| -> syn::WherePredicate {
            syn::parse_quote!(#ty: ::salsa::frozen::Immutable)
        }),
    );
    let (impl_generics, type_generics, where_clause) = generics.split_for_impl();

    Ok(quote! {
        #[automatically_derived]
        impl #impl_generics #ident #type_generics #where_clause {
            /// Never called: it is what makes the compiler ask for the evidence of every field, by name.
            #[allow(dead_code, clippy::all)]
            fn __immutable_every_field(&self) {
                #body
            }
        }

        #[automatically_derived]
        impl #impl_generics ::salsa::frozen::Immutable for #ident #type_generics #where_clause {
            fn immutable() -> ::salsa::frozen::NoInteriorMutability<Self> {
                ::salsa::frozen::NoInteriorMutability::__of_every_field()
            }
        }
    })
}
