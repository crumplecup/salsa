use proc_macro2::TokenStream;

use crate::hygiene::Hygiene;
use crate::options::{AllowedOptions, AllowedPersistOptions, Options};
use crate::salsa_struct::{SalsaStruct, SalsaStructAllowedOptions};
use crate::{db_lifetime, token_stream_with_error};

/// For an entity struct `Foo` with fields `f1: T1, ..., fN: TN`, we generate...
///
/// * the "id struct" `struct Foo(salsa::Id)`
/// * the entity ingredient, which maps the id fields to the `Id`
/// * for each value field, a function ingredient
pub(crate) fn interned(
    args: proc_macro::TokenStream,
    input: proc_macro::TokenStream,
) -> proc_macro::TokenStream {
    let args = syn::parse_macro_input!(args as InternedArgs);
    let hygiene = Hygiene::from1(&input);
    let struct_item = parse_macro_input!(input as syn::ItemStruct);
    let m = Macro {
        hygiene,
        args,
        struct_item,
    };
    match m.try_macro() {
        Ok(v) => v.into(),
        Err(e) => token_stream_with_error(input, e),
    }
}

type InternedArgs = Options<InternedStruct>;

struct InternedStruct;

impl AllowedOptions for InternedStruct {
    const RETURNS: bool = false;

    const SPECIFY: bool = false;

    const NO_EQ: bool = false;

    const DEBUG: bool = true;

    const NO_LIFETIME: bool = true;

    const SINGLETON: bool = false;

    const DATA: bool = true;

    const DB: bool = false;

    const CYCLE_FN: bool = false;

    const CYCLE_INITIAL: bool = false;

    const CYCLE_RESULT: bool = false;

    const EVICTION: bool = false;

    const CONSTRUCTOR_NAME: bool = true;

    const REVISIONS: bool = true;

    const HEAP_SIZE: bool = true;

    const SELF_TY: bool = false;

    const PERSIST: AllowedPersistOptions = AllowedPersistOptions::AllowedValue;
}

impl SalsaStructAllowedOptions for InternedStruct {
    const KIND: &'static str = "interned";

    const ALLOW_TRACKED: bool = false;

    const HAS_LIFETIME: bool = true;

    const ELIDABLE_LIFETIME: bool = true;

    const ALLOW_DEFAULT: bool = false;
}

struct Macro {
    hygiene: Hygiene,
    args: InternedArgs,
    struct_item: syn::ItemStruct,
}

impl Macro {
    #[allow(non_snake_case)]
    fn try_macro(&self) -> syn::Result<TokenStream> {
        let salsa_struct = SalsaStruct::new(&self.struct_item, &self.args)?;

        let attrs = &self.struct_item.attrs;
        let vis = &self.struct_item.vis;
        let struct_ident = &self.struct_item.ident;
        let db_lt = db_lifetime::db_lifetime(&self.struct_item.generics);
        let generics = &self.struct_item.generics;
        if let Some(clause) = &generics.where_clause {
            return Err(syn::Error::new_spanned(
                clause,
                "put interned type parameter bounds on the parameter",
            ));
        }
        if generics.lifetimes().count() > 1 {
            return Err(syn::Error::new_spanned(
                generics,
                "only one database lifetime is accepted",
            ));
        }
        for param in &generics.params {
            if let syn::GenericParam::Const(_) = param {
                return Err(syn::Error::new_spanned(
                    param,
                    "interned const parameters are not supported",
                ));
            }
        }
        for param in generics.type_params() {
            if let Some((_, default)) = &param.default {
                return Err(syn::Error::new_spanned(
                    default,
                    "interned type parameter defaults are not supported",
                ));
            }
        }
        let type_params: Vec<_> = generics.type_params().map(|p| &p.ident).collect();
        let type_bounds: Vec<_> = generics.type_params().map(|p| &p.bounds).collect();
        let new_fn = salsa_struct.constructor_name();
        let new_fn_in = quote::format_ident!("{}_in", new_fn);
        let new_fn_made = quote::format_ident!("{}_made", new_fn);
        let field_ids = salsa_struct.field_ids();
        let field_indices = salsa_struct.field_indices();
        let num_fields = salsa_struct.num_fields();
        let field_vis = salsa_struct.field_vis();
        let field_getter_ids = salsa_struct.field_getter_ids();
        let field_session_getter_ids = salsa_struct.field_session_getter_ids();
        let field_options = salsa_struct.field_options();
        let field_tys = salsa_struct.field_tys();
        let field_indexed_tys = salsa_struct.field_indexed_tys();
        let field_unused_attrs = salsa_struct.field_attrs();
        let generate_debug_impl = salsa_struct.generate_debug_impl();
        let has_lifetime = salsa_struct.generate_lifetime();
        let revisions = salsa_struct.revisions();
        // A value that is never reclaimed is the one written `revisions = usize::MAX`, as that is: any other way of writing the same number
        // (a constant, say) is taken to be reclaimed, which is the side that asks more of a link to it.
        let immortal = salsa_struct.revisions().any(is_usize_max);
        // The fields written as `Pinned<..>` give their pin back where the value is dropped from a slot that is reused. One written any
        // other way (an alias, or inside another type) keeps its pin, which leaves the slot it names unreused.
        let pinned: Vec<_> = field_tys
            .iter()
            .zip(&field_indices)
            .filter(|(ty, _)| is_pinned(ty))
            .map(|(ty, index)| quote!(#ty => #index))
            .collect();

        // Every other field must hold none: a `Pinned` held any other way is refused (`Unpinned`).
        let unpinned: Vec<_> = field_tys.iter().filter(|ty| !is_pinned(ty)).collect();

        let (db_lt_arg, cfg, interior_lt) = if has_lifetime {
            (
                Some(db_lt.clone()),
                quote!(#struct_ident<'static, #(#type_params),*>),
                db_lt.clone(),
            )
        } else {
            let span = syn::spanned::Spanned::span(&self.struct_item.generics);
            let static_lifetime = syn::Lifetime {
                apostrophe: span,
                ident: syn::Ident::new("static", span),
            };

            (
                None,
                quote!(#struct_ident<#(#type_params),*>),
                static_lifetime,
            )
        };

        let persist = self.args.persist();
        let serialize_fn = salsa_struct.serialize_fn();
        let deserialize_fn = salsa_struct.deserialize_fn();

        let heap_size_fn = self.args.heap_size_fn.iter();

        let zalsa = self.hygiene.ident("zalsa");
        let zalsa_struct = self.hygiene.ident("zalsa_struct");
        let Db = self.hygiene.ident("Db");

        Ok(crate::debug::dump_tokens(
            struct_ident,
            quote! {
                salsa::plumbing::setup_interned_struct!(
                    attrs: [#(#attrs),*],
                    vis: #vis,
                    Struct: #struct_ident,
                    StructWithStatic: #cfg,
                    db_lt: #db_lt,
                    db_lt_arg: #db_lt_arg,
                    type_params: [#(#type_params: ['static + #type_bounds]),*],
                    revisions: #(#revisions)*,
                    interior_lt: #interior_lt,
                    new_fn: #new_fn,
                    new_fn_in: #new_fn_in,
                    new_fn_made: #new_fn_made,
                    immortal: #immortal,
                    field_options: [#(#field_options),*],
                    field_ids: [#(#field_ids),*],
                    field_getters: [#(#field_vis #field_getter_ids),*],
                    field_getters_in: [#(#field_session_getter_ids),*],
                    field_tys: [#(#field_tys),*],
                    field_indices: [#(#field_indices),*],
                    pinned: [#(#pinned),*],
                    unpinned: [#(#unpinned),*],
                    field_indexed_tys: [#(#field_indexed_tys),*],
                    field_attrs: [#([#(#field_unused_attrs),*]),*],
                    num_fields: #num_fields,
                    generate_debug_impl: #generate_debug_impl,
                    heap_size_fn: #(#heap_size_fn)*,
                    persist: #persist,
                    serialize_fn: #(#serialize_fn)*,
                    deserialize_fn: #(#deserialize_fn)*,
                    unused_names: [
                        #zalsa,
                        #zalsa_struct,
                        #Db,
                    ]
                );
            },
        ))
    }
}

/// Whether the type is written as `Pinned<..>`, by whatever path.
fn is_pinned(ty: &syn::Type) -> bool {
    matches!(ty, syn::Type::Path(path) if path.path.segments.last().is_some_and(|s| s.ident == "Pinned"))
}

/// Whether `expr` is written `usize::MAX`.
fn is_usize_max(expr: &syn::Expr) -> bool {
    let syn::Expr::Path(path) = expr else {
        return false;
    };
    let path = &path.path;
    path.leading_colon.is_none()
        && path.segments.len() == 2
        && path
            .segments
            .first()
            .is_some_and(|segment| segment.ident == "usize" && segment.arguments.is_none())
        && path
            .segments
            .last()
            .is_some_and(|segment| segment.ident == "MAX" && segment.arguments.is_none())
}
