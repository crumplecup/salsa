use proc_macro2::TokenStream;
use quote::quote;

/// The proof that field `index` of a struct may be held at `'static`: its type holds no database lifetime, which
/// the compiler checks where the proof is made.
pub(crate) fn field_erasure(zalsa: &syn::Ident, index: usize) -> TokenStream {
    let family = quote! { __SalsaField<#index> };
    quote! { #zalsa::Erasure::<#family>::lifetime_free() }
}
