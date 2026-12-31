use proc_macro2::{Literal, Span, TokenStream};
use quote::ToTokens;
use syn::spanned::Spanned;
use syn::{Ident, ItemFn};

use crate::hygiene::Hygiene;
use crate::options::{AllowedOptions, AllowedPersistOptions, Eviction, Options};
use crate::xform::{ChangeLt, InferToDb};
use crate::{db_lifetime, fn_util};

// Source:
//
// #[salsa::db]
// pub struct Database {
//    storage: salsa::Storage<Self>,
// }

pub(crate) fn tracked_fn(args: proc_macro::TokenStream, item: ItemFn) -> syn::Result<TokenStream> {
    let hygiene = Hygiene::from2(&item);
    let args: FnArgs = syn::parse(args)?;
    let db_macro = Macro { hygiene, args };
    db_macro.try_fn(item)
}

pub type FnArgs = Options<TrackedFn>;

pub struct TrackedFn;

impl AllowedOptions for TrackedFn {
    const RETURNS: bool = true;

    const SPECIFY: bool = true;

    const NO_EQ: bool = true;

    const DEBUG: bool = false;

    const NO_LIFETIME: bool = false;

    const SINGLETON: bool = false;

    const DATA: bool = false;

    const DB: bool = false;

    const CYCLE_FN: bool = true;

    const CYCLE_INITIAL: bool = true;

    const CYCLE_RESULT: bool = true;

    const EVICTION: bool = true;

    const CONSTRUCTOR_NAME: bool = false;

    const REVISIONS: bool = false;

    const HEAP_SIZE: bool = true;

    const SELF_TY: bool = true;

    const PERSIST: AllowedPersistOptions = AllowedPersistOptions::AllowedIdent;
}

struct Macro {
    hygiene: Hygiene,
    args: FnArgs,
}

struct ValidFn<'item> {
    db_ident: &'item syn::Ident,
    db_path: &'item syn::punctuated::Punctuated<syn::TypeParamBound, syn::Token![+]>,
}

const ALLOWED_RETURN_MODES: &[&str] = &["copy", "clone", "ref", "deref", "as_ref", "as_deref"];

#[allow(non_snake_case)]
impl Macro {
    fn try_fn(&self, original: syn::ItemFn) -> syn::Result<TokenStream> {
        // A function whose first argument is a `Query` is written for the proof, and is run with it; everything else here is
        // generated from the ordinary function that it stands for: the one that takes the database and the struct.
        let view = query_view(&original)?;
        let query_form = view.is_some();
        let item = view.unwrap_or_else(|| original.clone());
        let ValidFn { db_ident, db_path } = self.validity_check(&item)?;

        // With the `statistics` feature, the function says where it was called from, for the counts of reads by place.
        let track_sites = cfg!(feature = "statistics");
        let attrs: Vec<syn::Attribute> = item
            .attrs
            .iter()
            .cloned()
            .chain(track_sites.then(|| syn::parse_quote!(#[track_caller])))
            .collect();
        let attrs = &attrs;
        let fn_name = &item.sig.ident;
        let vis = &item.vis;
        let db_lt = db_lifetime::db_lifetime(&item.sig.generics);
        let DB = self.hygiene.scoped_ident(fn_name, "DB");
        let input_ids = self.input_ids(&item);
        let input_tys = self.input_tys(&item)?;
        let with_db_lifetime =
            |ty: &syn::Type| InferToDb(&DB).in_type(&ChangeLt::elided_to(&db_lt).in_type(ty));
        let interned_input_tys = input_tys
            .iter()
            .map(|&ty| with_db_lifetime(ty))
            .collect::<Vec<_>>();
        let output_as_written = self.output_ty(&db_lt, &item)?;
        let output_ty = with_db_lifetime(&output_as_written);
        let (cycle_recovery_fn, cycle_recovery_initial, cycle_recovery_strategy) =
            self.cycle_recovery()?;
        self.role_check(&original, query_form)?;
        let is_specifiable = self.args.specify.is_some();

        let heap_size_fn = self.args.heap_size_fn.iter();
        let eq = if let Some(token) = &self.args.no_eq {
            if self.args.cycle_fn.is_some() {
                return Err(syn::Error::new_spanned(
                    token,
                    "the `no_eq` option cannot be used with `cycle_fn`",
                ));
            }
            quote!(false)
        } else {
            quote_spanned!(output_ty.span() =>
                old_value == new_value
            )
        };
        // we need to generate the entire function here
        // as the locals (parameters) will have def site hygiene otherwise
        // if emitted in the decl macro
        let eq = quote! {
            fn values_equal(
                old_value: &Self::Output,
                new_value: &Self::Output,
            ) -> bool {
                #eq
            }
        };

        // What a body written for the query is given for each of its arguments, when there are several: a salsa struct is `Branded` again
        // from its key (it is of the storage that the query runs in, and an immortal kind is live), and anything else is itself.
        let query_args: Vec<TokenStream> = if query_form && original.sig.inputs.len() > 2 {
            original
                .sig
                .inputs
                .iter()
                .skip(1)
                .zip(&input_ids)
                .map(|(arg, id)| {
                    let syn::FnArg::Typed(typed) = arg else {
                        return quote!(#id);
                    };
                    match generic_args_of(&typed.ty, "Branded").and_then(|args| args.get(2)) {
                        Some(syn::GenericArgument::Type(_)) => {
                            quote!(#db_ident.reopen(#id))
                        }
                        _ => quote!(#id),
                    }
                })
                .collect()
        } else {
            Vec::new()
        };

        // What a session or a query is given for each argument, and what the key is made of: a salsa struct of a query written for the
        // proof is given `Branded`, and is kept as its `keyed`; anything else is itself.
        let (in_tys, key_exprs): (Vec<TokenStream>, Vec<TokenStream>) =
            if query_form && original.sig.inputs.len() > 2 {
                original
                    .sig
                    .inputs
                    .iter()
                    .skip(1)
                    .zip(&input_ids)
                    .zip(&input_tys)
                    .map(|((arg, id), ty)| {
                        let branded = match arg {
                            syn::FnArg::Typed(typed) => generic_args_of(&typed.ty, "Branded")
                                .and_then(|args| args.get(2))
                                .map(|arg| (typed, arg)),
                            _ => None,
                        };
                        match branded {
                            Some((_, syn::GenericArgument::Type(key_ty))) => (
                                quote!(::salsa::Branded<#db_lt, '__salsa_b, #key_ty>),
                                quote!(#id.keyed()),
                            ),
                            _ => (quote!(#ty), quote!(#id)),
                        }
                    })
                    .unzip()
            } else {
                (
                    input_tys.iter().map(|ty| quote!(#ty)).collect(),
                    input_ids.iter().map(|id| quote!(#id)).collect(),
                )
            };

        let mut inner_fn = original;
        inner_fn.attrs.retain_mut(fn_util::retain_body_attr);
        inner_fn.vis = syn::Visibility::Inherited;
        inner_fn.sig.ident = self.hygiene.ident("inner");
        // Name the database when the signature uses `_` for its identity, including query bodies.
        if crate::xform::says_infer_db(&inner_fn.sig) {
            struct NameDatabase<'a>(&'a Ident);
            impl syn::visit_mut::VisitMut for NameDatabase<'_> {
                fn visit_type_mut(&mut self, ty: &mut syn::Type) {
                    if matches!(ty, syn::Type::ImplTrait(_)) {
                        let db = self.0;
                        *ty = syn::parse_quote!(#db);
                    } else {
                        syn::visit_mut::visit_type_mut(self, ty);
                    }
                }
            }
            // `validity_check` and `query_view` have checked the database argument's shape.
            if let Some(syn::FnArg::Typed(first)) = inner_fn.sig.inputs.first_mut() {
                syn::visit_mut::VisitMut::visit_type_mut(&mut NameDatabase(&DB), &mut first.ty);
            }
            inner_fn
                .sig
                .generics
                .params
                .push(syn::parse_quote!(#DB: #db_path));
            for arg in inner_fn.sig.inputs.iter_mut().skip(1) {
                if let syn::FnArg::Typed(typed) = arg {
                    *typed.ty = InferToDb(&DB).in_type(&typed.ty);
                }
            }
            if let syn::ReturnType::Type(_, ty) = &mut inner_fn.sig.output {
                **ty = InferToDb(&DB).in_type(ty);
            }
        }

        let zalsa = self.hygiene.ident("zalsa");
        let Configuration = self.hygiene.scoped_ident(fn_name, "Configuration");
        let InternedData = self.hygiene.scoped_ident(fn_name, "InternedData");
        let FnConfiguration = self.hygiene.scoped_ident(fn_name, "FnConfiguration");
        let inner = &inner_fn.sig.ident;

        let function_type = function_type(&item);

        if let Some(specify) = &self.args.specify
            && matches!(
                function_type,
                FunctionType::Constant | FunctionType::RequiresInterning
            )
        {
            return Err(syn::Error::new_spanned(
                specify,
                "only functions with a single salsa struct as their input can be specified",
            ));
        }

        if let (Some(eviction), Some(token)) = (self.args.eviction, &self.args.specify) {
            let option = eviction.option_name();
            return Err(syn::Error::new_spanned(
                token,
                format!("the `specify` and `{option}` options cannot be used together"),
            ));
        }

        let needs_interner = match function_type {
            FunctionType::Constant | FunctionType::RequiresInterning => true,
            FunctionType::SalsaStruct => false,
        };

        let (policy, capacity, setter) = match self.args.eviction {
            None => (quote!(NoopEviction), 0, quote!()),
            Some(Eviction::LruShorthand(n)) => (quote!(Lru), n, quote!(set_lru_capacity)),
            Some(Eviction::Lru(n)) => (quote!(Lru), n, quote!(set_eviction_capacity)),
            Some(Eviction::Sieve(n)) => (quote!(Sieve), n, quote!(set_eviction_capacity)),
        };
        let capacity = Literal::usize_unsuffixed(capacity);

        let return_mode = self
            .args
            .returns
            .clone()
            .unwrap_or(Ident::new("ref", Span::call_site()));

        // Validate return mode
        if !ALLOWED_RETURN_MODES
            .iter()
            .any(|mode| mode == &return_mode.to_string())
        {
            return Err(syn::Error::new(
                return_mode.span(),
                format!("Invalid return mode. Allowed modes are: {ALLOWED_RETURN_MODES:?}"),
            ));
        }

        let persist = self.args.persist();
        // Unit argument identities need no user codec, even when the result is
        // intentionally kept out of persistence.
        let persist_arguments = persist
            || (cfg!(feature = "persistence") && matches!(function_type, FunctionType::Constant));

        let self_ty = match &self.args.self_ty {
            Some(ty) => quote! { self_ty: #ty, },
            None => quote! {},
        };

        Ok(crate::debug::dump_tokens(
            fn_name,
            quote![salsa::plumbing::setup_tracked_fn! {
                attrs: [#(#attrs),*],
                vis: #vis,
                fn_name: #fn_name,
                db_lt: #db_lt,
                Db: { #db_path },
                db: #db_ident,
                input_ids: [#(#input_ids),*],
                input_tys: [#(#input_tys),*],
                in_tys: [#({ #in_tys }),*],
                key_exprs: [#({ #key_exprs }),*],
                interned_input_tys: [#(#interned_input_tys),*],
                output_ty: #output_ty,
                inner_fn: { #inner_fn },
                cycle_recovery_fn: #cycle_recovery_fn,
                cycle_recovery_initial: #cycle_recovery_initial,
                cycle_recovery_strategy: #cycle_recovery_strategy,
                is_specifiable: #is_specifiable,
                values_equal: {#eq},
                needs_interner: #needs_interner,
                query_form: #query_form,
                query_args: [#({ #query_args }),*],
                track_sites: #track_sites,
                heap_size_fn: #(#heap_size_fn)*,
                eviction: ::salsa::plumbing::function::#policy,
                eviction_capacity: #capacity,
                capacity_setter: #setter,
                return_mode: #return_mode,
                persist: #persist,
                persist_arguments: #persist_arguments,
                #self_ty
                unused_names: [
                    #zalsa,
                    #Configuration,
                    #InternedData,
                    #FnConfiguration,
                    #DB,
                    #inner,
                ]
            }],
        ))
    }

    fn validity_check<'item>(&self, item: &'item syn::ItemFn) -> syn::Result<ValidFn<'item>> {
        db_lifetime::require_optional_db_lifetime(&item.sig.generics)?;

        if item.sig.inputs.is_empty() {
            return Err(syn::Error::new_spanned(
                &item.sig.ident,
                "tracked functions must have at least a database argument",
            ));
        }

        let (db_ident, db_path) =
            check_db_argument(&item.sig.inputs[0], item.sig.generics.lifetimes().next())?;

        Ok(ValidFn { db_ident, db_path })
    }

    /// A function that recovers from cycles runs under a round of its own, and says so in the type of its `Query`: `Owns`. A function that
    /// does not is a member of the cycles that it is in, which is what `Query` is when it says nothing, and does not say `Owns`. The type
    /// is the kind's, so what is written is checked here, where both the options and the signature are, with what is to be written said.
    fn role_check(&self, original: &syn::ItemFn, query_form: bool) -> syn::Result<()> {
        let recovers = self.args.cycle_fn.is_some()
            || self.args.cycle_initial.is_some()
            || self.args.cycle_result.is_some();
        if !recovers {
            if let Some(syn::FnArg::Typed(first)) = original.sig.inputs.first()
                && let syn::Type::Reference(reference) = &*first.ty
                && let Some(args) = generic_args_of(&reference.elem, "Query")
                && args.len() == 6
                && matches!(args.last(), Some(syn::GenericArgument::Type(syn::Type::Path(path)))
                    if path.path.segments.last().is_some_and(|segment| segment.ident == "Owns"))
            {
                return Err(syn::Error::new_spanned(
                    &first.ty,
                    "only a function that recovers from cycles (`cycle_fn` and `cycle_initial`, or `cycle_result`) is the `Owns` of a round: this one does not, so its `Query` says nothing of it",
                ));
            }
            return Ok(());
        }
        if !query_form {
            return Err(syn::Error::new_spanned(
                &original.sig,
                "a function that recovers from cycles runs under a round of its own, which the `Query` that proves a query is running is the proof of: it takes `query: &mut Query<'db, 'b, '_, impl Db, Anyone, Owns>` as its first argument, and not the database",
            ));
        }
        if let Some(syn::FnArg::Typed(first)) = original.sig.inputs.first()
            && let syn::Type::Reference(reference) = &*first.ty
            && let Some(args) = generic_args_of(&reference.elem, "Query")
            && args.len() < 6
        {
            return Err(syn::Error::new_spanned(
                &first.ty,
                "a function that recovers from cycles owns the round that it runs under, and its `Query` says so: `Query<'db, 'b, '_, impl Db, Anyone, Owns>` (or `Query<'db, 'b, '_, impl Db, By<f>, Owns>` for the function `f` itself)",
            ));
        }
        Ok(())
    }

    fn cycle_recovery(&self) -> syn::Result<(TokenStream, TokenStream, TokenStream)> {
        // TODO should we ask the user to specify a struct that impls a trait with two methods,
        // rather than asking for two methods separately?
        match (
            &self.args.cycle_fn,
            &self.args.cycle_initial,
            &self.args.cycle_result,
        ) {
            (Some(cycle_fn), Some(cycle_initial), None) => Ok((
                quote!(((#cycle_fn))),
                quote!(((#cycle_initial))),
                quote!(Fixpoint),
            )),
            (None, None, None) => Ok((quote!(()), quote!(()), quote!(Panic))),
            (Some(cycle_fn), None, None) => Err(syn::Error::new_spanned(
                cycle_fn,
                "must provide `cycle_initial` along with `cycle_fn`",
            )),
            (None, Some(cycle_initial), None) => Ok((
                quote!((salsa::plumbing::unexpected_cycle_recovery!)),
                quote!(((#cycle_initial))),
                quote!(Fixpoint),
            )),
            (None, None, Some(cycle_result)) => Ok((
                quote!((salsa::plumbing::unexpected_cycle_recovery!)),
                quote!(((#cycle_result))),
                quote!(FallbackImmediate),
            )),
            (cycle_fn, cycle_initial, Some(cycle_result)) => {
                // Where the first of what is given besides `cycle_result` is; `cycle_fn` alone (without `cycle_initial`) is also
                // too much, and has no `cycle_initial` to point at.
                let given = match (cycle_initial, cycle_fn) {
                    (Some(cycle_initial), _) => quote!(#cycle_initial),
                    (None, Some(cycle_fn)) => quote!(#cycle_fn),
                    (None, None) => quote!(#cycle_result),
                };
                Err(syn::Error::new_spanned(
                    given,
                    "must provide either `cycle_result` or `cycle_fn` & `cycle_initial`, not both",
                ))
            }
        }
    }

    fn input_ids(&self, item: &ItemFn) -> Vec<syn::Ident> {
        fn_util::input_ids(&self.hygiene, &item.sig, 1)
    }

    fn input_tys<'syn>(&self, item: &'syn ItemFn) -> syn::Result<Vec<&'syn syn::Type>> {
        fn_util::input_tys(&item.sig, 1)
    }

    fn output_ty(&self, db_lt: &syn::Lifetime, item: &syn::ItemFn) -> syn::Result<syn::Type> {
        fn_util::output_ty(Some(db_lt), &item.sig)
    }
}

#[derive(Debug, PartialEq, Eq, Hash)]
enum FunctionType {
    Constant,
    SalsaStruct,
    RequiresInterning,
}

/// The type argument that a path type has at `index` of its last segment, if it is of that name and has a type there.
fn generic_args_of<'ty>(
    ty: &'ty syn::Type,
    name: &str,
) -> Option<&'ty syn::punctuated::Punctuated<syn::GenericArgument, syn::Token![,]>> {
    let syn::Type::Path(path) = ty else {
        return None;
    };
    let segment = path.path.segments.last()?;
    if segment.ident != name {
        return None;
    }
    match &segment.arguments {
        syn::PathArguments::AngleBracketed(args) => Some(&args.args),
        _ => None,
    }
}

/// The ordinary function that a function written for the proof stands for, or `None` if the function is not written for it.
///
/// `fn f<'db, 'b>(query: &mut Query<'db, 'b, '_, impl Db>, key: Branded<'db, 'b, S<'db>>) -> T` is `fn f<'db>(query: &'db impl Db, key: S<'db>) -> T`
/// to everything but its body: the database is what the key is looked for in, and the key is what a query is of. Its body is given the
/// proof (that a query is running, and that the key is a live slot of this storage) by the fetch that runs it, which has both.
fn query_view(item: &syn::ItemFn) -> syn::Result<Option<syn::ItemFn>> {
    let Some(syn::FnArg::Typed(first)) = item.sig.inputs.first() else {
        return Ok(None);
    };
    let syn::Type::Reference(reference) = &*first.ty else {
        return Ok(None);
    };
    let Some(args) = generic_args_of(&reference.elem, "Query") else {
        return Ok(None);
    };
    // The query is given to the body to run on: it is the one that has the right to, and a shared reference to it has not.
    if reference.mutability.is_none() {
        return Err(syn::Error::new_spanned(
            &first.ty,
            "a `Query` is lent to its function to run on, so it is `&mut Query<'db, 'b, '_, impl Db>`",
        ));
    }
    let shape = "must be `&mut Query<'db, 'b, '_, impl Db>` (or `&mut Query<'db, 'b, '_, impl Db, By<f>>` for the function `f` itself, and `Query<'db, 'b, '_, impl Db, Anyone, Owns>` or `Query<'db, 'b, '_, impl Db, By<f>, Owns>` for a function that recovers from cycles), where `Db` is some Salsa Database trait";
    let (
        Some(syn::GenericArgument::Lifetime(db_lt)),
        Some(syn::GenericArgument::Lifetime(brand)),
        Some(syn::GenericArgument::Lifetime(_run)),
        Some(syn::GenericArgument::Type(db_ty)),
    ) = (args.get(0), args.get(1), args.get(2), args.get(3))
    else {
        return Err(syn::Error::new_spanned(&first.ty, shape));
    };
    if !(4..=6).contains(&args.len()) || !matches!(db_ty, syn::Type::ImplTrait(_)) {
        return Err(syn::Error::new_spanned(&first.ty, shape));
    }
    let strip_brand = |view: &mut syn::ItemFn| {
        view.sig.generics.params = view
            .sig
            .generics
            .params
            .iter()
            .filter(|param| {
                !matches!(param, syn::GenericParam::Lifetime(lt) if lt.lifetime.ident == brand.ident)
            })
            .cloned()
            .collect();
    };
    if item.sig.inputs.len() > 2 {
        // Several arguments are interned, so each is `'static` in the key: a salsa struct is its `Detached`, and the body is given
        // it `Branded` again (`Query::reopen`). Any other argument is the value itself.
        let mut view = item.clone();
        if let syn::FnArg::Typed(first) = &mut view.sig.inputs[0] {
            *first.ty = syn::parse_quote!(& #db_lt #db_ty);
        }
        for arg in view.sig.inputs.iter_mut().skip(1) {
            let syn::FnArg::Typed(typed) = arg else {
                return Err(syn::Error::new_spanned(arg, "unexpected receiver"));
            };
            if let Some(key_args) = generic_args_of(&typed.ty, "Branded") {
                let (
                    Some(syn::GenericArgument::Lifetime(key_brand)),
                    Some(syn::GenericArgument::Type(key_ty)),
                ) = (key_args.get(1), key_args.get(2))
                else {
                    return Err(syn::Error::new_spanned(
                        &typed.ty,
                        "must be `Branded<'db, 'b, S>`, with the `'b` of the query",
                    ));
                };
                if key_brand.ident != brand.ident {
                    return Err(syn::Error::new_spanned(
                        &typed.ty,
                        "must be `Branded<'db, 'b, S>`, with the `'b` of the query",
                    ));
                }
                // The key is `'static`: what the struct borrows is not named in it.
                let mut key_ty = key_ty.clone();
                syn::visit_mut::VisitMut::visit_type_mut(&mut StaticLifetimes, &mut key_ty);
                *typed.ty = syn::parse_quote!(
                    ::salsa::plumbing::Keyed<<#key_ty as ::salsa::plumbing::Detachable>::Static>
                );
            }
        }
        strip_brand(&mut view);
        return Ok(Some(view));
    }
    if item.sig.inputs.len() == 1 {
        let mut view = item.clone();
        if let syn::FnArg::Typed(first) = &mut view.sig.inputs[0] {
            *first.ty = syn::parse_quote!(& #db_lt #db_ty);
        }
        strip_brand(&mut view);
        return Ok(Some(view));
    }
    let syn::FnArg::Typed(second) = &item.sig.inputs[1] else {
        return Err(syn::Error::new_spanned(
            &item.sig.inputs[1],
            "unexpected receiver",
        ));
    };
    let key_shape = "must be `Branded<'db, 'b, S>`, with the `'b` of the query";
    let Some(key_args) = generic_args_of(&second.ty, "Branded") else {
        return Err(syn::Error::new_spanned(&second.ty, key_shape));
    };
    let (Some(syn::GenericArgument::Lifetime(key_brand)), Some(syn::GenericArgument::Type(key_ty))) =
        (key_args.get(1), key_args.get(2))
    else {
        return Err(syn::Error::new_spanned(&second.ty, key_shape));
    };
    if key_brand.ident != brand.ident {
        return Err(syn::Error::new_spanned(&second.ty, key_shape));
    }

    let mut view = item.clone();
    let db_ref: syn::Type = syn::parse_quote!(& #db_lt #db_ty);
    if let syn::FnArg::Typed(first) = &mut view.sig.inputs[0] {
        *first.ty = db_ref;
    }
    if let syn::FnArg::Typed(second) = &mut view.sig.inputs[1] {
        *second.ty = key_ty.clone();
    }
    strip_brand(&mut view);
    Ok(Some(view))
}

fn function_type(item_fn: &syn::ItemFn) -> FunctionType {
    match item_fn.sig.inputs.len() {
        0 => unreachable!(
            "functions have been checked to have at least a database argument by this point"
        ),
        1 => FunctionType::Constant,
        2 => FunctionType::SalsaStruct,
        _ => FunctionType::RequiresInterning,
    }
}

pub fn check_db_argument<'arg>(
    fn_arg: &'arg syn::FnArg,
    explicit_lt: Option<&'arg syn::LifetimeParam>,
) -> syn::Result<(
    &'arg syn::Ident,
    &'arg syn::punctuated::Punctuated<syn::TypeParamBound, syn::Token![+]>,
)> {
    match fn_arg {
        syn::FnArg::Receiver(_) => {
            // If we see `&self` where a database was expected, that indicates
            // that `#[tracked]` was applied to a method.
            Err(syn::Error::new_spanned(
                fn_arg,
                "#[salsa::tracked] must also be applied to the impl block for tracked methods",
            ))
        }
        syn::FnArg::Typed(typed) => {
            let syn::Pat::Ident(db_pat_ident) = &*typed.pat else {
                return Err(syn::Error::new_spanned(
                    &typed.pat,
                    "database parameter must have a simple name",
                ));
            };

            let syn::PatIdent {
                attrs,
                by_ref,
                mutability,
                ident: db_ident,
                subpat,
            } = db_pat_ident;

            if !attrs.is_empty() {
                return Err(syn::Error::new_spanned(
                    db_pat_ident,
                    "database parameter cannot have attributes",
                ));
            }

            if by_ref.is_some() {
                return Err(syn::Error::new_spanned(
                    by_ref,
                    "database parameter cannot be borrowed",
                ));
            }

            if mutability.is_some() {
                return Err(syn::Error::new_spanned(
                    mutability,
                    "database parameter cannot be mutable",
                ));
            }

            if let Some((at, _)) = subpat {
                return Err(syn::Error::new_spanned(
                    at,
                    "database parameter cannot have a subpattern",
                ));
            }

            let tykind_error_msg =
                "must have type `&impl Db`, where `Db` is some Salsa Database trait";

            let syn::Type::Reference(ref_type) = &*typed.ty else {
                return Err(syn::Error::new(typed.ty.span(), tykind_error_msg));
            };

            if let Some(lt) = explicit_lt
                && ref_type.lifetime.is_none()
            {
                return Err(syn::Error::new_spanned(
                    ref_type.and_token,
                    format!("must have a `{}` lifetime", lt.lifetime.to_token_stream()),
                ));
            }

            let extract_db_path = || -> Result<
                &'arg syn::punctuated::Punctuated<syn::TypeParamBound, syn::Token![+]>,
                Span,
            > {
                if let Some(m) = &ref_type.mutability {
                    return Err(m.span());
                }

                let mut elem = &*ref_type.elem;
                while let syn::Type::Paren(paren) = elem {
                    elem = &paren.elem;
                }
                let syn::Type::ImplTrait(d) = elem else {
                    return Err(ref_type.span());
                };

                for bound in &d.bounds {
                    let syn::TypeParamBound::Trait(syn::TraitBound {
                        paren_token,
                        lifetimes,
                        modifiers,
                        maybe,
                        ..
                    }) = bound
                    else {
                        return Err(bound.span());
                    };

                    if let Some(p) = paren_token {
                        return Err(p.span.open());
                    }

                    if modifiers.require_empty().is_err() || maybe.is_some() {
                        return Err(bound.span());
                    }

                    if let Some(lt) = lifetimes {
                        return Err(lt.span());
                    }
                }

                Ok(&d.bounds)
            };

            let db_path =
                extract_db_path().map_err(|span| syn::Error::new(span, tykind_error_msg))?;

            Ok((db_ident, db_path))
        }
    }
}

/// Every lifetime of a type made `'static`.
struct StaticLifetimes;

impl syn::visit_mut::VisitMut for StaticLifetimes {
    fn visit_lifetime_mut(&mut self, lifetime: &mut syn::Lifetime) {
        *lifetime = syn::Lifetime::new("'static", lifetime.span());
    }
}
