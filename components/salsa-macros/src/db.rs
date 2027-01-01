use proc_macro2::TokenStream;
use syn::parse::{Parse, ParseStream};

use crate::hygiene::Hygiene;
use crate::token_stream_with_error;

// Source:
//
// #[salsa::db]
// pub struct Database {
//    storage: salsa::Storage<Self>,
// }

pub(crate) fn db(
    args: proc_macro::TokenStream,
    input: proc_macro::TokenStream,
) -> proc_macro::TokenStream {
    let jars = syn::parse_macro_input!(args as Jars);
    let hygiene = Hygiene::from1(&input);
    let item = parse_macro_input!(input as syn::Item);
    let db_macro = DbMacro {
        hygiene,
        entries: jars.entries,
        scratch: jars.scratch,
        events: jars.events,
        spill: jars.spill,
    };
    match db_macro.try_db(item) {
        Ok(v) => crate::debug::dump_tokens("db", v).into(),
        Err(e) => token_stream_with_error(input, e),
    }
}

/// The arguments of the attribute on a database struct: `jars(A, B, ..)`, the salsa structs, tracked functions and accumulators it has,
/// in the order of their indices. A struct with a lifetime is written with `'static`. A jar may be given a `#[cfg(..)]`, and the database
/// then has the layout for each way the conditions of the jars can be.
///
/// `scratch(X, Y, ..)` names the kinds of [`Scratch`](salsa::Scratch) that a handle of the database keeps: each is a typed place in the
/// storage of the handle, and a kind that is not named is not there to be asked for.
///
/// `spill(Store)` names the type of the store that the database spills the values of its memos to (a [`SpillStore`](salsa::SpillStore)): a
/// handle is made with a value of it. A database that names none has `salsa::NoSpill`, which holds nothing.
///
/// `events(Sink)` names the type that takes the events of the storage (an [`EventSink`](salsa::EventSink)): a handle is made with a value
/// of it. A database that names none takes none, and the code that makes events is not run.
struct Jars {
    entries: Vec<JarEntry>,
    scratch: Vec<syn::Type>,
    events: Option<syn::Type>,
    spill: Option<syn::Type>,
}

struct JarEntry {
    /// The condition of a `#[cfg(condition)]` on the jar.
    cfg: Option<TokenStream>,
    ty: syn::Type,
}

impl Parse for Jars {
    fn parse(input: ParseStream) -> syn::Result<Self> {
        let mut entries = Vec::new();
        let mut scratch = Vec::new();
        let mut events = None;
        let mut spill = None;
        let (mut seen_jars, mut seen_scratch) = (false, false);
        while !input.is_empty() {
            let keyword: syn::Ident = input.parse()?;
            let content;
            syn::parenthesized!(content in input);
            if keyword == "jars" && !seen_jars {
                seen_jars = true;
                while !content.is_empty() {
                    let attrs = content.call(syn::Attribute::parse_outer)?;
                    let mut cfg = None;
                    for attr in attrs {
                        if !attr.path().is_ident("cfg") || cfg.is_some() {
                            return Err(syn::Error::new_spanned(
                                attr,
                                "a jar may have one `#[cfg(..)]` and no other attribute",
                            ));
                        }
                        cfg = Some(attr.parse_args::<TokenStream>()?);
                    }
                    let ty: syn::Type = content.parse()?;
                    entries.push(JarEntry { cfg, ty });
                    if content.is_empty() {
                        break;
                    }
                    content.parse::<syn::Token![,]>()?;
                }
            } else if keyword == "scratch" && !seen_scratch {
                seen_scratch = true;
                let kinds = content.parse_terminated(syn::Type::parse, syn::Token![,])?;
                scratch.extend(kinds);
            } else if keyword == "events" && events.is_none() {
                events = Some(content.parse::<syn::Type>()?);
            } else if keyword == "spill" && spill.is_none() {
                spill = Some(content.parse::<syn::Type>()?);
            } else {
                return Err(syn::Error::new_spanned(
                    keyword,
                    "expected `jars(..)`, the salsa structs and tracked functions the database has, `scratch(..)`, the kinds of scratch its handles keep, and `events(..)`, the sink of its events, and `spill(..)`, the store its memos spill to, each once",
                ));
            }
            if input.is_empty() {
                break;
            }
            input.parse::<syn::Token![,]>()?;
        }
        Ok(Jars {
            entries,
            scratch,
            events,
            spill,
        })
    }
}

struct DbMacro {
    hygiene: Hygiene,
    entries: Vec<JarEntry>,
    scratch: Vec<syn::Type>,
    events: Option<syn::Type>,
    spill: Option<syn::Type>,
}

#[allow(non_snake_case)]
impl DbMacro {
    fn try_db(self, input: syn::Item) -> syn::Result<TokenStream> {
        match input {
            syn::Item::Struct(input) => {
                let has_storage_impl = self.has_storage_impl(&input)?;
                Ok(quote! {
                    #has_storage_impl
                    #input
                })
            }
            syn::Item::Trait(input) => Err(syn::Error::new_spanned(
                input,
                "`db` applies to the database struct only: a trait that a query is generic over needs no attribute",
            )),
            syn::Item::Impl(input) => Err(syn::Error::new_spanned(
                input,
                "`db` applies to the database struct only: an impl of a trait needs no attribute",
            )),
            _ => Err(syn::Error::new_spanned(
                input,
                "`db` must be applied to a struct",
            )),
        }
    }

    fn find_storage_field(&self, input: &syn::ItemStruct) -> syn::Result<syn::Ident> {
        let storage = "storage";
        for field in input.fields.iter() {
            if let Some(i) = &field.ident {
                if i == storage {
                    return Ok(i.clone());
                }
            } else {
                return Err(syn::Error::new_spanned(
                    field,
                    "database struct must be a braced struct (`{}`) with a field named `storage`",
                ));
            }
        }

        Err(syn::Error::new_spanned(
            &input.ident,
            "database struct must be a braced struct (`{}`) with a field named `storage`",
        ))
    }

    fn has_storage_impl(&self, input: &syn::ItemStruct) -> syn::Result<TokenStream> {
        let storage = self.find_storage_field(input)?;
        let db = &input.ident;
        let zalsa = self.hygiene.ident("zalsa");

        // The conditions of the jars, each once: a layout is made for each way they can hold.
        let mut conditions: Vec<&TokenStream> = Vec::new();
        for entry in &self.entries {
            if let Some(cfg) = &entry.cfg
                && !conditions
                    .iter()
                    .any(|seen| seen.to_string() == cfg.to_string())
            {
                conditions.push(cfg);
            }
        }
        let layouts = (0..1usize << conditions.len()).map(|mask| {
            let holds = |cfg: &TokenStream| {
                let at = conditions
                    .iter()
                    .position(|seen| seen.to_string() == cfg.to_string())
                    .unwrap_or_default();
                mask >> at & 1 == 1
            };
            let jars: Vec<&syn::Type> = self
                .entries
                .iter()
                .filter(|entry| entry.cfg.as_ref().is_none_or(holds))
                .map(|entry| &entry.ty)
                .collect();
            let layout = self.layout(db, &zalsa, &jars);
            let tests = conditions.iter().enumerate().map(|(at, cfg)| {
                if mask >> at & 1 == 1 {
                    quote!(#cfg)
                } else {
                    quote!(not(#cfg))
                }
            });
            quote! {
                #[cfg(all(#(#tests),*))]
                #[allow(clippy::all)]
                #[allow(dead_code)]
                const _: () = {
                    use salsa::plumbing as #zalsa;

                    #layout
                };
            }
        });

        Ok(quote! {
            #[allow(clippy::all)]
            #[allow(dead_code)]
            const _: () = {
                use salsa::plumbing as #zalsa;

                impl salsa::Identity for #db {
                    type Is = #db;

                    fn of_is(local: &mut #zalsa::DbLocal<#db>) -> &mut #zalsa::DbLocal<#db> {
                        local
                    }
                }

                impl #zalsa::HasStorage for #db {
                    #[inline(always)]
                    fn storage(&self) -> &#zalsa::Storage<Self> {
                        &self.#storage
                    }

                    #[inline(always)]
                    fn storage_mut(&mut self) -> &mut #zalsa::Storage<Self> {
                        &mut self.#storage
                    }
                }
            };

            #(#layouts)*
        })
    }

    /// The layout of the database: the ingredients of each jar it names, nested after the universal ones, with the places of the jars as
    /// constants, so that finding the ingredients of a jar is a field projection and a jar that is not named is not found.
    fn layout(&self, db: &syn::Ident, zalsa: &syn::Ident, jars: &[&syn::Type]) -> TokenStream {
        let count = jars.len();
        let jar: Vec<syn::Ident> = (0..count).map(|k| format_ident!("Jar{k}")).collect();
        let ing: Vec<syn::Ident> = (0..count)
            .map(|k| format_ident!("Ingredients{k}"))
            .collect();
        let first: Vec<syn::Ident> = (0..count).map(|k| format_ident!("FIRST{k}")).collect();
        let wired: Vec<syn::Ident> = (0..count).map(|k| format_ident!("wired{k}")).collect();
        let made: Vec<syn::Ident> = (0..count).map(|k| format_ident!("made{k}")).collect();
        let ty = jars;
        let events = match &self.events {
            Some(ty) => quote!(#ty),
            None => quote!(#zalsa::NoEvents),
        };
        let spill = match &self.spill {
            Some(ty) => quote!(#ty),
            None => quote!(#zalsa::NoSpill),
        };
        let scratch_ty = &self.scratch;
        let scratch_field: Vec<syn::Ident> = (0..scratch_ty.len())
            .map(|k| format_ident!("scratch{k}"))
            .collect();

        // The nest is balanced, so that finding the ingredient at an index takes as many steps as the logarithm of how many jars there are,
        // not as many as there are jars before it: `Pair<Pair<I0, I1>, Pair<I2, I3>>`. The jars are in order, so that the indices are.
        let mut places = Places {
            paths: vec![quote!(); count],
            steps: vec![Vec::new(); count],
        };
        let (tail, value) = if count > 0 {
            let (tail, value) =
                balanced(&ing, &made, 0, (quote!(), Vec::new()), &mut places, zalsa);
            (Some(tail), Some(value))
        } else {
            (None, None)
        };
        let (nest, nested) = match (tail, value) {
            (Some(tail), Some(value)) => (
                quote!(#zalsa::Pair<#zalsa::Universal, #tail>),
                quote!(#zalsa::Pair(universal, #value)),
            ),
            _ => (quote!(#zalsa::Universal), quote!(universal)),
        };

        let firsts = (0..count).map(|k| {
            let name = &first[k];
            let before = (0..k).map(|j| {
                let i = &ing[j];
                quote!(+ <#i as #zalsa::IngredientSet<#db>>::COUNT)
            });
            quote!(const #name: u32 = #zalsa::Universal::COUNT #(#before)*;)
        });

        let stores = (0..count).map(|k| {
            let (j, i, f) = (&jar[k], &ing[k], &first[k]);
            // The projection of the jar: past the layout and the universal ingredients, then down the nest.
            let path = {
                let down = &places.paths[k];
                quote!(.0 .1 #down)
            };
            let path_mut = path.clone();
            // The slot of the database that a slot of the jar is: the jar's place in the nest, which is the slot it is wrapped in, innermost
            // step last, and the universal ingredients first of all.
            let slot_in = {
                let wrap = places.steps[k].iter().rev().map(|second| {
                    if *second {
                        quote!(let slot = #zalsa::Either::Second(slot);)
                    } else {
                        quote!(let slot = #zalsa::Either::First(slot);)
                    }
                });
                quote! {
                    let slot = local;
                    #(#wrap)*
                    #zalsa::Either::Second(slot)
                }
            };
            // The cells of the database are a nest of tuples with the shape of the ingredients, past the universal ones.
            let cells_path = {
                let down = &places.paths[k];
                quote!(.1 #down)
            };
            quote! {
                impl #zalsa::StoresJar<#j> for #db {
                    const FIRST: #zalsa::IngredientIndex = #zalsa::IngredientIndex::at(#f);

                    #[inline(always)]
                    fn jar_in(jars: &#zalsa::Layout<Nest>) -> &#i {
                        &jars #path
                    }

                    #[inline(always)]
                    fn jar_in_mut(jars: &mut #zalsa::Layout<Nest>) -> &mut #i {
                        &mut jars #path_mut
                    }

                    #[inline(always)]
                    fn slot_in(
                        local: <#i as #zalsa::IngredientSet<#db>>::Slot,
                    ) -> <#zalsa::Layout<Nest> as #zalsa::Jars<#db>>::Slot {
                        #slot_in
                    }

                    #[inline(always)]
                    fn unfinished_in(
                        cells: &<#zalsa::Layout<Nest> as #zalsa::Jars<#db>>::Unfinished,
                    ) -> &<#i as #zalsa::IngredientSet<#db>>::Unfinished {
                        &cells #cells_path
                    }

                    #[inline(always)]
                    fn unfinished_in_mut(
                        cells: &mut <#zalsa::Layout<Nest> as #zalsa::Jars<#db>>::Unfinished,
                    ) -> &mut <#i as #zalsa::IngredientSet<#db>>::Unfinished {
                        &mut cells #cells_path
                    }

                    #[inline(always)]
                    fn lane_in_mut(
                        cells: &mut <#zalsa::Layout<Nest> as #zalsa::Jars<#db>>::Lane,
                    ) -> &mut <#i as #zalsa::IngredientSet<#db>>::Lane {
                        &mut cells #cells_path
                    }

                    #[inline(always)]
                    fn accumulated_in(
                        cells: &<#zalsa::Layout<Nest> as #zalsa::Jars<#db>>::Accumulated,
                    ) -> &<#i as #zalsa::IngredientSet<#db>>::Accumulated {
                        &cells #cells_path
                    }

                    #[inline(always)]
                    fn accumulated_in_mut(
                        cells: &mut <#zalsa::Layout<Nest> as #zalsa::Jars<#db>>::Accumulated,
                    ) -> &mut <#i as #zalsa::IngredientSet<#db>>::Accumulated {
                        &mut cells #cells_path
                    }
                }
            }
        });

        let wires = (0..count).map(|k| {
            let (j, w) = (&jar[k], &wired[k]);
            quote! {
                impl #zalsa::Wire<#j> for Wirings {
                    fn wire(&self) -> &#zalsa::Wired {
                        &self.#w
                    }
                }
            }
        });

        quote! {
            #(type #jar = <#ty as #zalsa::HasJar<#db>>::Jar;)*
            #(type #ing = <#jar as #zalsa::Jar<#db>>::Ingredients;)*
            #(#firsts)*

            type Nest = #nest;

            /// What each jar of the database is wired to: the cell that the ingredients of a struct and of the functions of it share.
            struct Wirings {
                #(#wired: #zalsa::Wired,)*
            }

            #(#wires)*

            impl Wirings {
                fn freeze(self) {
                    #(self.#wired.freeze();)*
                }
            }

            impl #zalsa::Construct<#db> for Nest {
                fn construct() -> Self {
                    let universal = #zalsa::Universal::new(#zalsa::IngredientIndex::at(0));
                    let wirings = Wirings {
                        #(#wired: #zalsa::Wired::new(#zalsa::IngredientIndex::at(#first + <#jar as #zalsa::Jar<#db>>::STRUCT_AT)),)*
                    };
                    #(let #made = <#jar as #zalsa::Jar<#db>>::create_ingredients(
                        #zalsa::IngredientIndex::at(#first),
                        &wirings,
                    );)*
                    wirings.freeze();
                    #nested
                }
            }

            /// The places of the kinds of scratch that the database names, one field for each.
            #[derive(Default)]
            pub struct Scratches {
                #(#scratch_field: #zalsa::ScratchCell<#scratch_ty>,)*
            }

            #(
                impl #zalsa::HasScratch<#scratch_ty> for #db {
                    #[inline(always)]
                    fn scratch_cell(&self) -> &#zalsa::ScratchCell<#scratch_ty> {
                        &#zalsa::HasStorage::storage(self).scratches().#scratch_field
                    }
                }
            )*

            impl #zalsa::HasJars for #db {
                type Jars = #zalsa::Layout<Nest>;
                type Scratches = Scratches;
                type Events = #events;
                type Spill = #spill;
            }

            #(#stores)*
        }
    }
}

/// Where each jar is in the nest of the ingredients: the projection of it from the root, and the steps down to it, which are `false` to go to
/// the first of a pair and `true` to go to the second.
struct Places {
    paths: Vec<TokenStream>,
    steps: Vec<Vec<bool>>,
}

/// The nest of the ingredients `ing[from..]` that are in `made[from..]`, balanced, with the type and the value of it, and in `paths` the
/// projection of each ingredient (from the root of this nest, which is `prefix` from the root it is a part of).
fn balanced(
    ing: &[syn::Ident],
    made: &[syn::Ident],
    from: usize,
    (prefix, way): (TokenStream, Vec<bool>),
    places: &mut Places,
    zalsa: &syn::Ident,
) -> (TokenStream, TokenStream) {
    match ing.len() {
        1 => {
            places.paths[from] = prefix;
            places.steps[from] = way;
            let (i, m) = (&ing[0], &made[0]);
            (quote!(#i), quote!(#m))
        }
        len => {
            let mid = len / 2;
            let (left_prefix, right_prefix) = (quote!(#prefix .0), quote!(#prefix .1));
            let mut left_way = way.clone();
            left_way.push(false);
            let mut right_way = way;
            right_way.push(true);
            let (left_ty, left) = balanced(
                &ing[..mid],
                &made[..mid],
                from,
                (left_prefix, left_way),
                places,
                zalsa,
            );
            let (right_ty, right) = balanced(
                &ing[mid..],
                &made[mid..],
                from + mid,
                (right_prefix, right_way),
                places,
                zalsa,
            );
            (
                quote!(#zalsa::Pair<#left_ty, #right_ty>),
                quote!(#zalsa::Pair(#left, #right)),
            )
        }
    }
}
