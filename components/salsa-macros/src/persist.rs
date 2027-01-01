use proc_macro2::{Span, TokenStream};
use quote::{format_ident, quote};

/// `derive(Persist)`: the type is saved and restored with the rows of its database, each field with the context that the type was given.
///
/// A field is `Persist` (the bound that the impl has, so a field that is not is an error and not a part that is silently written
/// without rows), or is marked `#[persist(serde)]` and is written as serde writes it: use that for a part that names no rows.
///
/// A struct is written as serde writes one, and an enum as serde writes an externally tagged one. A value is read back from the
/// fields in order (what `rmp_serde` writes, which is how salsa writes the value of a memo), and not from a map of them.
pub(crate) fn persist_derive(input: syn::DeriveInput) -> syn::Result<TokenStream> {
    if let syn::Data::Union(union) = &input.data {
        return Err(syn::Error::new_spanned(
            union.union_token,
            "`derive(Persist)` does not support `union`",
        ));
    }

    let ident = &input.ident;
    let name = ident.to_string();
    let serde = quote! { ::salsa::plumbing::serde };
    let self_ty = {
        let (_, type_generics, _) = input.generics.split_for_impl();
        quote! { #ident #type_generics }
    };

    let (save, load, bounds, held) = match &input.data {
        syn::Data::Struct(data) => {
            let shape = Shape::of(&data.fields)?;
            let access: Vec<TokenStream> = shape
                .fields
                .iter()
                .map(|field| {
                    let member = &field.member;
                    quote! { self.#member }
                })
                .collect();
            let save = shape.save_struct(&name, &access);
            let held = shape.holding(&access);
            let visitor = shape.visitor_item(
                &format_ident!("__Visitor"),
                &input.generics,
                &self_ty,
                &quote! { #ident },
            );
            let names = shape.names();
            let visit = quote! { __Visitor(rows, ::std::marker::PhantomData) };
            let call = match &data.fields {
                syn::Fields::Named(_) => {
                    quote! { deserializer.deserialize_struct(#name, &[#(#names),*], #visit) }
                }
                syn::Fields::Unnamed(fields) => {
                    let len = fields.unnamed.len();
                    quote! { deserializer.deserialize_tuple_struct(#name, #len, #visit) }
                }
                syn::Fields::Unit => {
                    quote! { deserializer.deserialize_unit_struct(#name, #visit) }
                }
            };
            (save, quote! { #visitor #call }, shape.bounds(), held)
        }
        syn::Data::Enum(data) => {
            if data.variants.is_empty() {
                return Err(syn::Error::new_spanned(
                    ident,
                    "`derive(Persist)` does not support an enum with no variants",
                ));
            }
            let mut bounds = Vec::new();
            let mut save_arms = Vec::new();
            let mut held_arms = Vec::new();
            let mut visitors = Vec::new();
            let mut load_arms = Vec::new();
            let mut variant_names = Vec::new();
            for (at, variant) in data.variants.iter().enumerate() {
                let at32 = u32::try_from(at).map_err(|_| {
                    syn::Error::new_spanned(variant, "too many variants for `derive(Persist)`")
                })?;
                let vident = &variant.ident;
                let vname = vident.to_string();
                variant_names.push(vname.clone());
                let shape = Shape::of(&variant.fields)?;
                bounds.extend(shape.bounds());

                let (pattern, access) = shape.pattern(&quote! { #ident::#vident });
                let body = shape.save_variant(&name, at32, &vname, &access);
                save_arms.push(quote! { #pattern => { #body } });
                let holding = shape.holding(&access);
                held_arms.push(quote! { #pattern => { #holding } });

                let visitor_name = format_ident!("__VisitorV{at}");
                let arm = match &variant.fields {
                    syn::Fields::Unit => quote! {
                        {
                            #serde::de::VariantAccess::unit_variant(variant)?;
                            ::std::result::Result::Ok(#ident::#vident)
                        }
                    },
                    syn::Fields::Unnamed(fields) if fields.unnamed.len() == 1 => {
                        let seed = shape.seed(0);
                        quote! {
                            #serde::de::VariantAccess::newtype_variant_seed(variant, #seed)
                                .map(#ident::#vident)
                        }
                    }
                    syn::Fields::Unnamed(fields) => {
                        visitors.push(shape.visitor_item(
                            &visitor_name,
                            &input.generics,
                            &self_ty,
                            &quote! { #ident::#vident },
                        ));
                        let len = fields.unnamed.len();
                        quote! {
                            #serde::de::VariantAccess::tuple_variant(
                                variant,
                                #len,
                                #visitor_name(self.0, ::std::marker::PhantomData),
                            )
                        }
                    }
                    syn::Fields::Named(_) => {
                        visitors.push(shape.visitor_item(
                            &visitor_name,
                            &input.generics,
                            &self_ty,
                            &quote! { #ident::#vident },
                        ));
                        let names = shape.names();
                        quote! {
                            #serde::de::VariantAccess::struct_variant(
                                variant,
                                &[#(#names),*],
                                #visitor_name(self.0, ::std::marker::PhantomData),
                            )
                        }
                    }
                };
                load_arms.push(quote! { #at32 => #arm, });
            }
            let save = quote! {
                match self {
                    #(#save_arms)*
                }
            };
            let params = param_decls(&input.generics);
            let args = param_args(&input.generics);
            let where_predicates = where_predicates(&input.generics, &bounds);
            let load = quote! {
                struct __Variant(u32);

                impl<'__de> #serde::Deserialize<'__de> for __Variant {
                    fn deserialize<__D: #serde::Deserializer<'__de>>(
                        deserializer: __D,
                    ) -> ::std::result::Result<Self, __D::Error> {
                        struct __Id;

                        impl<'__de> #serde::de::Visitor<'__de> for __Id {
                            type Value = __Variant;

                            fn expecting(&self, f: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
                                f.write_str("a variant")
                            }

                            fn visit_u64<__E: #serde::de::Error>(
                                self,
                                value: u64,
                            ) -> ::std::result::Result<__Variant, __E> {
                                u32::try_from(value)
                                    .ok()
                                    .filter(|at| (*at as usize) < [#(#variant_names),*].len())
                                    .map(__Variant)
                                    .ok_or_else(|| {
                                        __E::invalid_value(#serde::de::Unexpected::Unsigned(value), &"a variant")
                                    })
                            }

                            fn visit_str<__E: #serde::de::Error>(
                                self,
                                value: &str,
                            ) -> ::std::result::Result<__Variant, __E> {
                                [#(#variant_names),*]
                                    .iter()
                                    .position(|name| *name == value)
                                    .map(|at| __Variant(at as u32))
                                    .ok_or_else(|| __E::unknown_variant(value, &[#(#variant_names),*]))
                            }
                        }

                        deserializer.deserialize_identifier(__Id)
                    }
                }

                #(#visitors)*

                struct __EnumVisitor<'__r, '__t, #params>(
                    &'__r ::salsa::rows::RowReader<'__t>,
                    ::std::marker::PhantomData<fn() -> #self_ty>,
                );

                impl<'__de, '__r, '__t, #params> #serde::de::Visitor<'__de>
                    for __EnumVisitor<'__r, '__t, #args>
                where
                    #where_predicates
                {
                    type Value = #self_ty;

                    fn expecting(&self, f: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
                        f.write_str(concat!("an enum ", #name))
                    }

                    fn visit_enum<__A: #serde::de::EnumAccess<'__de>>(
                        self,
                        data: __A,
                    ) -> ::std::result::Result<Self::Value, __A::Error> {
                        let (__Variant(at), variant) = data.variant::<__Variant>()?;
                        match at {
                            #(#load_arms)*
                            _ => ::std::result::Result::Err(#serde::de::Error::custom("a variant that the type does not have")),
                        }
                    }
                }

                deserializer.deserialize_enum(
                    #name,
                    &[#(#variant_names),*],
                    __EnumVisitor(rows, ::std::marker::PhantomData),
                )
            };
            let held = quote! {
                match self {
                    #(#held_arms)*
                }
            };
            (save, load, bounds, held)
        }
        syn::Data::Union(_) => unreachable!("checked above"),
    };

    let mut generics = input.generics.clone();
    generics
        .make_where_clause()
        .predicates
        .extend(
            bounds
                .iter()
                .filter(|bound| !bound.serde)
                .map(|bound| -> syn::WherePredicate {
                    let ty = &bound.ty;
                    syn::parse_quote!(#ty: ::salsa::Persist)
                }),
        );
    let (impl_generics, type_generics, where_clause) = generics.split_for_impl();

    Ok(quote! {
        #[automatically_derived]
        impl #impl_generics ::salsa::Persist for #ident #type_generics #where_clause {
            fn held<__H: ::salsa::Holds>(&self, holds: &mut __H) {
                let _ = &holds;
                #held
            }

            fn save<__S: #serde::Serializer>(
                &self,
                rows: &::salsa::rows::RowWriter<'_>,
                serializer: __S,
            ) -> ::std::result::Result<__S::Ok, __S::Error> {
                use #serde::ser::{
                    SerializeStruct as _, SerializeStructVariant as _, SerializeTupleStruct as _,
                    SerializeTupleVariant as _,
                };
                #save
            }

            fn load<'__de, __D: #serde::Deserializer<'__de>>(
                rows: &::salsa::rows::RowReader<'_>,
                deserializer: __D,
            ) -> ::std::result::Result<Self, __D::Error> {
                #load
            }
        }
    })
}

/// The generic parameters of the type, as they are declared (with their bounds, with no defaults), for an item that repeats them.
fn param_decls(generics: &syn::Generics) -> TokenStream {
    let params = generics.params.iter().map(|param| match param {
        syn::GenericParam::Type(ty) => {
            let (ident, bounds) = (&ty.ident, &ty.bounds);
            if bounds.is_empty() {
                quote! { #ident }
            } else {
                quote! { #ident: #bounds }
            }
        }
        syn::GenericParam::Lifetime(lifetime) => {
            let (ident, bounds) = (&lifetime.lifetime, &lifetime.bounds);
            if bounds.is_empty() {
                quote! { #ident }
            } else {
                quote! { #ident: #bounds }
            }
        }
        syn::GenericParam::Const(constant) => {
            let (ident, ty) = (&constant.ident, &constant.ty);
            quote! { const #ident: #ty }
        }
    });
    quote! { #(#params),* }
}

/// The generic parameters of the type, as they are given.
fn param_args(generics: &syn::Generics) -> TokenStream {
    let args = generics.params.iter().map(|param| match param {
        syn::GenericParam::Type(ty) => {
            let ident = &ty.ident;
            quote! { #ident }
        }
        syn::GenericParam::Lifetime(lifetime) => {
            let ident = &lifetime.lifetime;
            quote! { #ident }
        }
        syn::GenericParam::Const(constant) => {
            let ident = &constant.ident;
            quote! { #ident }
        }
    });
    quote! { #(#args),* }
}

/// What a field is bounded by: `Persist`, or serde's `Deserialize` where it is written as serde writes it.
struct Bound {
    ty: syn::Type,
    serde: bool,
}

/// The where clause of an item that repeats the generics of the type: its own, and what the fields need.
fn where_predicates(generics: &syn::Generics, bounds: &[Bound]) -> TokenStream {
    let own = generics
        .where_clause
        .iter()
        .flat_map(|clause| clause.predicates.iter());
    let needs = bounds.iter().map(|bound| {
        let ty = &bound.ty;
        if bound.serde {
            quote! { #ty: ::salsa::plumbing::serde::Deserialize<'__de> }
        } else {
            quote! { #ty: ::salsa::Persist }
        }
    });
    quote! { #(#own,)* #(#needs,)* }
}

/// How the fields of a struct or a variant are held and written.
struct Shape {
    fields: Vec<ShapeField>,
    named: bool,
    unit: bool,
}

struct ShapeField {
    member: syn::Member,
    ty: syn::Type,
    serde: bool,
}

impl Shape {
    fn of(fields: &syn::Fields) -> syn::Result<Shape> {
        let (list, named, unit): (Vec<&syn::Field>, bool, bool) = match fields {
            syn::Fields::Named(fields) => (fields.named.iter().collect(), true, false),
            syn::Fields::Unnamed(fields) => (fields.unnamed.iter().collect(), false, false),
            syn::Fields::Unit => (Vec::new(), false, true),
        };
        let mut out = Vec::new();
        for (at, field) in list.into_iter().enumerate() {
            out.push(ShapeField {
                member: match &field.ident {
                    Some(ident) => syn::Member::Named(ident.clone()),
                    None => syn::Member::Unnamed(syn::Index {
                        index: u32::try_from(at).unwrap_or(u32::MAX),
                        span: Span::call_site(),
                    }),
                },
                ty: field.ty.clone(),
                serde: serde_marked(field)?,
            });
        }
        Ok(Shape {
            fields: out,
            named,
            unit,
        })
    }

    fn bounds(&self) -> Vec<Bound> {
        self.fields
            .iter()
            .map(|field| Bound {
                ty: field.ty.clone(),
                serde: field.serde,
            })
            .collect()
    }

    fn names(&self) -> Vec<String> {
        self.fields
            .iter()
            .map(|field| match &field.member {
                syn::Member::Named(ident) => ident.to_string(),
                syn::Member::Unnamed(index) => index.index.to_string(),
            })
            .collect()
    }

    /// What says each slot the fields hold, where the place of each is in `access`: the fields that are written as serde writes them hold none.
    fn holding(&self, access: &[TokenStream]) -> TokenStream {
        let visits = self
            .fields
            .iter()
            .zip(access)
            .filter(|(field, _)| !field.serde)
            .map(|(_, access)| quote! { ::salsa::Persist::held(&#access, holds); });
        quote! { #(#visits)* }
    }

    /// The expression that writes the field whose place is `access`.
    fn saving(&self, at: usize, access: &TokenStream) -> TokenStream {
        if self.fields[at].serde {
            quote! { &#access }
        } else {
            quote! { &::salsa::Saving(&#access, rows) }
        }
    }

    /// The seed that reads the field, in a visitor that has the reader as its first field.
    fn seed(&self, at: usize) -> TokenStream {
        let ty = &self.fields[at].ty;
        if self.fields[at].serde {
            quote! { ::std::marker::PhantomData::<#ty> }
        } else {
            quote! { ::salsa::Loading::<#ty>::new(self.0) }
        }
    }

    fn save_struct(&self, name: &str, access: &[TokenStream]) -> TokenStream {
        let len = self.fields.len();
        if self.unit {
            return quote! { serializer.serialize_unit_struct(#name) };
        }
        let writes = self.writes(access);
        let start = if self.named {
            quote! { serializer.serialize_struct(#name, #len)? }
        } else {
            quote! { serializer.serialize_tuple_struct(#name, #len)? }
        };
        quote! {
            let mut st = #start;
            #(#writes)*
            st.end()
        }
    }

    fn writes(&self, access: &[TokenStream]) -> Vec<TokenStream> {
        let names = self.names();
        (0..self.fields.len())
            .map(|at| {
                let value = self.saving(at, &access[at]);
                if self.named {
                    let field = &names[at];
                    quote! { st.serialize_field(#field, #value)?; }
                } else {
                    quote! { st.serialize_field(#value)?; }
                }
            })
            .collect()
    }

    /// The pattern that matches the variant and binds each field by reference, and the place of each.
    fn pattern(&self, path: &TokenStream) -> (TokenStream, Vec<TokenStream>) {
        let bindings: Vec<syn::Ident> = (0..self.fields.len())
            .map(|at| format_ident!("__f{at}"))
            .collect();
        let access: Vec<TokenStream> = bindings.iter().map(|b| quote! { (*#b) }).collect();
        let pattern = if self.unit {
            quote! { #path }
        } else if self.named {
            let members = self.fields.iter().map(|field| &field.member);
            quote! { #path { #(#members: #bindings),* } }
        } else {
            quote! { #path ( #(#bindings),* ) }
        };
        (pattern, access)
    }

    fn save_variant(
        &self,
        name: &str,
        at: u32,
        variant: &str,
        access: &[TokenStream],
    ) -> TokenStream {
        let len = self.fields.len();
        if self.unit {
            return quote! { serializer.serialize_unit_variant(#name, #at, #variant) };
        }
        if !self.named && len == 1 {
            let value = self.saving(0, &access[0]);
            return quote! { serializer.serialize_newtype_variant(#name, #at, #variant, #value) };
        }
        let writes = self.writes(access);
        let start = if self.named {
            quote! { serializer.serialize_struct_variant(#name, #at, #variant, #len)? }
        } else {
            quote! { serializer.serialize_tuple_variant(#name, #at, #variant, #len)? }
        };
        quote! {
            let mut st = #start;
            #(#writes)*
            st.end()
        }
    }

    /// A visitor named `vname` that reads the fields in order and builds `constructor` of them.
    fn visitor_item(
        &self,
        vname: &syn::Ident,
        generics: &syn::Generics,
        self_ty: &TokenStream,
        constructor: &TokenStream,
    ) -> TokenStream {
        let params = param_decls(generics);
        let args = param_args(generics);
        let where_predicates = where_predicates(generics, &self.bounds());
        let reads = (0..self.fields.len()).map(|at| {
            let binding = format_ident!("__v{at}");
            let seed = self.seed(at);
            quote! {
                let #binding = seq
                    .next_element_seed(#seed)?
                    .ok_or_else(|| ::salsa::plumbing::serde::de::Error::invalid_length(#at, &self))?;
            }
        });
        let bindings: Vec<syn::Ident> = (0..self.fields.len())
            .map(|at| format_ident!("__v{at}"))
            .collect();
        let build = if self.unit {
            quote! { #constructor }
        } else if self.named {
            let members = self.fields.iter().map(|field| &field.member);
            quote! { #constructor { #(#members: #bindings),* } }
        } else {
            quote! { #constructor ( #(#bindings),* ) }
        };
        let serde = quote! { ::salsa::plumbing::serde };
        let visit = if self.unit {
            quote! {
                fn visit_unit<__E: #serde::de::Error>(self) -> ::std::result::Result<Self::Value, __E> {
                    ::std::result::Result::Ok(#build)
                }
            }
        } else {
            quote! {
                fn visit_seq<__A: #serde::de::SeqAccess<'__de>>(
                    self,
                    mut seq: __A,
                ) -> ::std::result::Result<Self::Value, __A::Error> {
                    let _ = &mut seq;
                    #(#reads)*
                    ::std::result::Result::Ok(#build)
                }
            }
        };
        quote! {
            struct #vname<'__r, '__t, #params>(
                &'__r ::salsa::rows::RowReader<'__t>,
                ::std::marker::PhantomData<fn() -> #self_ty>,
            );

            impl<'__de, '__r, '__t, #params> #serde::de::Visitor<'__de> for #vname<'__r, '__t, #args>
            where
                #where_predicates
            {
                type Value = #self_ty;

                fn expecting(&self, f: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
                    f.write_str("the fields of a value, in order")
                }

                #visit
            }
        }
    }
}

fn serde_marked(field: &syn::Field) -> syn::Result<bool> {
    let mut serde = false;
    for attr in &field.attrs {
        if !attr.path().is_ident("persist") {
            continue;
        }
        attr.parse_nested_meta(|meta| {
            if meta.path.is_ident("serde") {
                serde = true;
                Ok(())
            } else {
                Err(meta.error("expected `serde`"))
            }
        })?;
    }
    Ok(serde)
}
