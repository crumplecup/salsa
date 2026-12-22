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
            fn trace(&self, tracer: &mut impl ::salsa::Tracer) {
                #trace_body
            }
        }

        #[automatically_derived]
        // SAFETY: Every field is `Retained`, by the bounds, and `trace` traces every field.
        unsafe impl #impl_generics ::salsa::Retained for #ident #type_generics #where_clause {}
    })
}

/// Every field of the data.
fn all_fields(data: &syn::Data) -> Vec<&syn::Field> {
    match data {
        syn::Data::Struct(data) => data.fields.iter().collect(),
        syn::Data::Enum(data) => data
            .variants
            .iter()
            .flat_map(|variant| variant.fields.iter())
            .collect(),
        syn::Data::Union(_) => Vec::new(),
    }
}

/// The function named by `#[immutable(with = "path")]` on the field, which returns the evidence of its type.
fn evidence_of(field: &syn::Field) -> Option<syn::Path> {
    let mut with = None;
    for attr in field
        .attrs
        .iter()
        .filter(|attr| attr.path().is_ident("immutable"))
    {
        let _ = attr.parse_nested_meta(|meta| {
            if meta.path.is_ident("with") {
                let lit: syn::LitStr = meta.value()?.parse()?;
                with = Some(lit.parse::<syn::Path>()?);
            }
            Ok(())
        });
    }
    with
}

/// Whether the field says `#[immutable(<flag>)]`.
fn has_flag(field: &syn::Field, flag: &str) -> bool {
    field
        .attrs
        .iter()
        .filter(|attr| attr.path().is_ident("immutable"))
        .any(|attr| {
            let mut found = false;
            let _ = attr.parse_nested_meta(|meta| {
                found |= meta.path.is_ident(flag);
                Ok(())
            });
            found
        })
}

/// Whether the field says `#[immutable(static_type)]`: its type holds no lifetime, which the call of
/// `salsa::frozen::static_type` makes the compiler check.
fn is_static_type(field: &syn::Field) -> bool {
    field
        .attrs
        .iter()
        .filter(|attr| attr.path().is_ident("immutable"))
        .any(|attr| {
            let mut found = false;
            let _ = attr.parse_nested_meta(|meta| {
                found |= meta.path.is_ident("static_type");
                Ok(())
            });
            found
        })
}

/// Whether the field says `#[immutable(plain)]`: its type has no lifetime and is `Copy`, which the call of
/// `salsa::frozen::plain` makes the compiler check.
fn is_plain(field: &syn::Field) -> bool {
    field
        .attrs
        .iter()
        .filter(|attr| attr.path().is_ident("immutable"))
        .any(|attr| {
            let mut plain = false;
            let _ = attr.parse_nested_meta(|meta| {
                plain |= meta.path.is_ident("plain");
                Ok(())
            });
            plain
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
    call: &dyn Fn(&syn::Field, TokenStream) -> TokenStream,
) -> TokenStream {
    body_of(data, false, &quote! { Self }, &quote! { self }, skip, call)
}

/// As [`trace_body`], for the type at `path` (which names it without its generic arguments), whose value is `value`.
fn body_of(
    data: &syn::Data,
    rest: bool,
    path: &TokenStream,
    value: &TokenStream,
    skip: &dyn Fn(&syn::Field) -> bool,
    call: &dyn Fn(&syn::Field, TokenStream) -> TokenStream,
) -> TokenStream {
    match data {
        syn::Data::Struct(data) => {
            let (pattern, calls) = fields_of(&data.fields, rest, skip, call);
            quote! { let #path #pattern = #value; #calls }
        }
        syn::Data::Enum(data) => {
            if data.variants.is_empty() {
                return quote! { match *#value {} };
            }
            let arms = data.variants.iter().map(|variant| {
                let name = &variant.ident;
                let (pattern, calls) = fields_of(&variant.fields, rest, skip, call);
                quote! { #path::#name #pattern => { #calls } }
            });
            quote! { match #value { #(#arms)* } }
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
    rest: bool,
    skip: &dyn Fn(&syn::Field) -> bool,
    call: &dyn Fn(&syn::Field, TokenStream) -> TokenStream,
) -> (TokenStream, TokenStream) {
    let bindings = |name: syn::Ident, field: &syn::Field| {
        if skip(field) {
            (quote! { _ }, TokenStream::new())
        } else {
            (quote! { #name }, call(field, quote! { #name }))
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
            let dots = if rest {
                quote! { , .. }
            } else {
                quote! {}
            };
            (quote! { { #(#patterns),* #dots } }, quote! { #(#calls)* })
        }
        syn::Fields::Unnamed(unnamed) => {
            let (patterns, calls): (Vec<_>, Vec<_>) = unnamed
                .unnamed
                .iter()
                .enumerate()
                .map(|(i, field)| bindings(quote::format_ident!("field_{i}"), field))
                .unzip();
            let dots = if rest {
                quote! { , .. }
            } else {
                quote! {}
            };
            (quote! { ( #(#patterns),* #dots ) }, quote! { #(#calls)* })
        }
        syn::Fields::Unit => (quote! {}, quote! {}),
    }
}

/// `derive(Immutable)`: every field type is `Immutable`, which the bounds require of the compiler, and the body asks
/// each field of every variant for its evidence, by one pattern that binds all of them, so a field that is added is
/// a field that needs evidence, and cannot be left out of a list. The evidence of the type is made by exchange of
/// theirs.
///
/// `#[immutable(remote = "Type")]` is for a type of another crate, which has no impl of ours (the orphan rule), and is
/// restated by the type that derives: the body is then a match on the real type, which the compiler checks against the
/// restatement (a variant, a field, or a field type that differs is an error), and what is made is the function
/// `immutable_of`, which returns the evidence of the real type.
pub(crate) fn immutable_derive(input: syn::DeriveInput) -> syn::Result<TokenStream> {
    if let syn::Data::Union(union) = &input.data {
        return Err(syn::Error::new_spanned(
            union.union_token,
            "`derive(Immutable)` does not support `union`",
        ));
    }

    let (remote, rest) = remote_of(&input)?;
    let ident = &input.ident;
    let field_types: Vec<syn::Type> = all_fields(&input.data)
        .into_iter()
        .filter(|field| {
            !is_plain(field)
                && !is_static_type(field)
                && !has_flag(field, "recursive")
                && evidence_of(field).is_none()
        })
        .map(|field| field.ty.clone())
        .collect();
    let asks = &|field: &syn::Field, binding: TokenStream| {
        let ty = &field.ty;
        let evidence = if let Some(with) = evidence_of(field) {
            // The evidence of a type of another crate, which a restatement of it makes (`remote`): its function.
            quote! { #with() }
        } else if has_flag(field, "recursive") {
            // The type is a part of itself: the evidence being made is assumed for that part.
            quote! { ::salsa::frozen::__recursive::<#ty>() }
        } else if is_static_type(field) {
            // A type with no lifetime, which the compiler checks at the call.
            quote! { ::salsa::frozen::static_type::<#ty>() }
        } else if is_plain(field) {
            // A type with no lifetime and `Copy`, which the compiler checks at the call: no evidence to ask for.
            quote! { ::salsa::frozen::plain::<#ty>() }
        } else {
            quote! { <#ty as ::salsa::frozen::Immutable>::immutable() }
        };
        quote! {
            let _: &#ty = #binding;
            let _: ::salsa::frozen::NoInteriorMutability<#ty> = #evidence;
        }
    };

    let mut generics = input.generics.clone();
    generics.make_where_clause().predicates.extend(
        field_types.iter().map(|ty| -> syn::WherePredicate {
            syn::parse_quote!(#ty: ::salsa::frozen::Immutable)
        }),
    );
    let (impl_generics, type_generics, where_clause) = generics.split_for_impl();

    if let Some(remote) = remote {
        let path = without_arguments(&remote);
        let body = body_of(
            &input.data,
            rest,
            &path,
            &quote! { remote },
            &|_| false,
            asks,
        );
        return Ok(quote! {
            #[automatically_derived]
            impl #impl_generics #ident #type_generics #where_clause {
                /// The evidence of the type that this restates. It is made by a match on that type that names every
                /// field, so the compiler checks that this is that type.
                #[allow(dead_code, clippy::all)]
                pub fn immutable_of() -> ::salsa::frozen::NoInteriorMutability<#remote> {
                    let _ = |remote: &#remote| { #body };
                    ::salsa::frozen::NoInteriorMutability::__of_every_field()
                }
            }
        });
    }

    let body = trace_body(&input.data, &|_| false, asks);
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

/// The type named by `#[immutable(remote = "...")]`, if there is one, and whether `rest` says that it has private fields
/// (which a pattern ends with `..` for, and which are not asked for).
fn remote_of(input: &syn::DeriveInput) -> syn::Result<(Option<syn::Type>, bool)> {
    let mut remote = None;
    let mut rest = false;
    for attr in input
        .attrs
        .iter()
        .filter(|attr| attr.path().is_ident("immutable"))
    {
        attr.parse_nested_meta(|meta| {
            if meta.path.is_ident("remote") {
                let lit: syn::LitStr = meta.value()?.parse()?;
                remote = Some(lit.parse::<syn::Type>()?);
                Ok(())
            } else if meta.path.is_ident("rest") {
                rest = true;
                Ok(())
            } else {
                Err(meta.error("expected `remote = \"Type\"` or `rest`"))
            }
        })?;
    }
    Ok((remote, rest))
}

/// The path of a type with no generic arguments, which is how a pattern names it (they are inferred from the value).
fn without_arguments(ty: &syn::Type) -> TokenStream {
    match ty {
        syn::Type::Path(path) => {
            let mut path = path.path.clone();
            for segment in &mut path.segments {
                segment.arguments = syn::PathArguments::None;
            }
            quote! { #path }
        }
        other => {
            syn::Error::new_spanned(other, "`remote` names a type by its path").into_compile_error()
        }
    }
}
