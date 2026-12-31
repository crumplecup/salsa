use std::collections::HashSet;

use proc_macro2::TokenStream;
use quote::ToTokens;
use syn::parse::Nothing;
use syn::visit_mut::VisitMut;

use crate::xform::ChangeSelfPath;

pub(crate) fn tracked_impl(
    args: proc_macro::TokenStream,
    item: syn::ItemImpl,
) -> syn::Result<TokenStream> {
    let _: Nothing = syn::parse(args)?;
    let generated = Macro.try_generate(item)?;
    Ok(generated)
}

struct Macro;

impl Macro {
    fn try_generate(&self, mut impl_item: syn::ItemImpl) -> syn::Result<TokenStream> {
        let member_items = std::mem::take(&mut impl_item.items);
        let member_idents: HashSet<_> = member_items
            .iter()
            .filter_map(|item| match item {
                syn::ImplItem::Const(it) => Some(it.ident.clone()),
                syn::ImplItem::Fn(it) => Some(it.sig.ident.clone()),
                syn::ImplItem::Type(it) => Some(it.ident.clone()),
                syn::ImplItem::Macro(_) => None,
                syn::ImplItem::Verbatim(_) => None,
                _ => None,
            })
            .collect();
        let mut companions = Vec::new();
        // A method written for the proof (its first argument is a `Query`) is a function of the module, named as the jar of a method is,
        // and is the same as one written there: it has no receiver, and nothing of the impl is in its body but the type that `Self` is.
        let mut lifted = Vec::new();
        let mut kept = Vec::with_capacity(member_items.len());
        for mut member_item in member_items {
            if let syn::ImplItem::Fn(fn_item) = &mut member_item
                && fn_item.attrs.iter().any(|attr| self.is_tracked_attr(attr))
            {
                if !self.is_query_form(fn_item) {
                    return Err(syn::Error::new_spanned(
                        &fn_item.sig,
                        "a tracked method takes the `Query` that proves the running query as its first argument: `fn name(query: &mut Query<..>, ..)`",
                    ));
                }
                let trait_ = match &impl_item.trait_ {
                    Some((path, _)) if impl_item.modifiers.polarity.is_none() => {
                        Some((path, &member_idents))
                    }
                    _ => None,
                };
                let mut change = ChangeSelfPath::new(&impl_item.self_ty, trait_);
                change.visit_impl_item_fn_mut(fn_item);
                let mut sig = fn_item.sig.clone();
                sig.ident = self.jar_name(&impl_item, &fn_item.sig.ident)?;
                let mut attrs = fn_item.attrs.clone();
                attrs.push(syn::parse_quote!(#[allow(non_snake_case)]));
                lifted.push(syn::ItemFn {
                    attrs,
                    vis: fn_item.vis.clone(),
                    modifiers: fn_item.modifiers.clone(),
                    sig,
                    block: Box::new(fn_item.block.clone()),
                });
            } else {
                kept.push(member_item);
            }
        }
        companions.extend(lifted.into_iter().map(|item| item.into_token_stream()));
        impl_item.items = kept;
        let mut tokens = impl_item.to_token_stream();
        tokens.extend(companions);
        Ok(crate::debug::dump_tokens(
            format!("impl {:?}", impl_item.self_ty),
            tokens,
        ))
    }

    /// The name of what a method is as a function of the module: the jar that a database names. It is the type, the trait if the impl is of
    /// one, and the method, joined with underscores: `Cell_tripled`, `Cell_Display_fmt`.
    fn jar_name(&self, impl_item: &syn::ItemImpl, method: &syn::Ident) -> syn::Result<syn::Ident> {
        let last = |path: &syn::Path| {
            path.segments
                .last()
                .map(|segment| segment.ident.to_string())
        };
        let mut type_ty = &*impl_item.self_ty;
        while let syn::Type::Group(group) = type_ty {
            type_ty = &group.elem;
        }
        let syn::Type::Path(type_path) = type_ty else {
            return Err(syn::Error::new_spanned(
                &impl_item.self_ty,
                "a tracked method is a function of the module named after the type, so the type must be a path",
            ));
        };
        let type_name = last(&type_path.path).ok_or_else(|| {
            syn::Error::new_spanned(&impl_item.self_ty, "the type of the impl has no name")
        })?;
        let name = match &impl_item.trait_ {
            Some((path, _)) => {
                format!("{type_name}_{}_{method}", last(path).unwrap_or_default())
            }
            None => format!("{type_name}_{method}"),
        };
        Ok(syn::Ident::new(&name, method.span()))
    }

    /// Whether the method is written for the proof: no receiver, and a `Query` as the first argument.
    fn is_query_form(&self, fn_item: &syn::ImplItemFn) -> bool {
        let Some(syn::FnArg::Typed(first)) = fn_item.sig.inputs.first() else {
            return false;
        };
        let syn::Type::Reference(reference) = &*first.ty else {
            return false;
        };
        matches!(
            &*reference.elem,
            syn::Type::Path(path)
                if path.path.segments.last().is_some_and(|segment| segment.ident == "Query")
        )
    }

    fn is_tracked_attr(&self, attr: &syn::Attribute) -> bool {
        if attr.path().segments.len() != 2 {
            return false;
        }

        let seg0 = &attr.path().segments[0];
        let seg1 = &attr.path().segments[1];

        seg0.ident == "salsa"
            && seg1.ident == "tracked"
            && seg0.arguments.is_empty()
            && seg1.arguments.is_empty()
    }
}
