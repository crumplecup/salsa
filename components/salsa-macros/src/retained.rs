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
    let (field_types, trace_body) = match &input.data {
        syn::Data::Struct(data) => {
            let (pattern, calls) = fields_of(&data.fields);
            (
                field_types(&data.fields),
                quote! { let Self #pattern = self; #calls },
            )
        }
        syn::Data::Enum(data) => {
            let mut types = Vec::new();
            let mut arms = Vec::new();
            for variant in &data.variants {
                let name = &variant.ident;
                let (pattern, calls) = fields_of(&variant.fields);
                types.extend(field_types(&variant.fields));
                arms.push(quote! { Self::#name #pattern => { #calls } });
            }
            let body = if arms.is_empty() {
                quote! { match *self {} }
            } else {
                quote! { match self { #(#arms)* } }
            };
            (types, body)
        }
        syn::Data::Union(_) => unreachable!(),
    };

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

fn field_types(fields: &syn::Fields) -> Vec<syn::Type> {
    fields.iter().map(|field| field.ty.clone()).collect()
}

/// The pattern that binds every field, and the calls that trace what it binds.
fn fields_of(fields: &syn::Fields) -> (TokenStream, TokenStream) {
    match fields {
        syn::Fields::Named(named) => {
            let names: Vec<_> = named
                .named
                .iter()
                .map(|f| f.ident.clone().unwrap())
                .collect();
            (
                quote! { { #(#names),* } },
                quote! { #(::salsa::Trace::trace(#names, tracer);)* },
            )
        }
        syn::Fields::Unnamed(unnamed) => {
            let names: Vec<_> = (0..unnamed.unnamed.len())
                .map(|i| quote::format_ident!("field_{i}"))
                .collect();
            (
                quote! { ( #(#names),* ) },
                quote! { #(::salsa::Trace::trace(#names, tracer);)* },
            )
        }
        syn::Fields::Unit => (quote! {}, quote! {}),
    }
}
