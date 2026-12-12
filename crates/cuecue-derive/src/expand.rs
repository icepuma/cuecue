//! The `CueSchema` impl. Generated code builds the CUE text at run time, because the schema
//! of a field's type is only known through its own `CueSchema` impl.

use std::fmt::Write as _;

use proc_macro2::TokenStream;
use quote::quote;
use syn::ext::IdentExt;
use syn::{Data, DeriveInput, Fields, Type, WherePredicate, parse_quote};

use crate::attrs::{self, Container, SerdeDefault, label, quote_cue};
use crate::case::Rule;

/// A serialized field.
struct Field<'a> {
    member: syn::Member,
    ty: &'a Type,
    a: attrs::Field,
    /// The serialized name (named fields only).
    name: String,
}

struct Cx<'a> {
    c: &'a Container,
    /// The container's serialized name (for a struct's `#[serde(tag)]`).
    name: String,
    preds: Vec<WherePredicate>,
}

pub(crate) fn expand(input: &DeriveInput) -> syn::Result<TokenStream> {
    let c = attrs::container(&input.attrs)?;
    let mut cx = Cx {
        c: &c,
        name: c.rename.clone().unwrap_or(input.ident.unraw().to_string()),
        preds: Vec::new(),
    };
    let body = match &input.data {
        Data::Struct(s) => cx.strukt(&s.fields)?,
        Data::Enum(e) => cx.enumeration(e)?,
        Data::Union(u) => {
            return Err(syn::Error::new_spanned(
                u.union_token,
                "CueSchema cannot be derived for unions",
            ));
        }
    };

    let base: String = cx
        .name
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_')
        .collect();
    let mut generics = input.generics.clone();
    let params: Vec<_> = generics
        .type_params()
        .map(|t| t.ident.clone())
        .collect::<Vec<_>>();
    for t in generics.type_params_mut() {
        t.bounds.push(parse_quote!(::cuecue_codegen::CueSchema));
    }
    generics.make_where_clause().predicates.extend(cx.preds);
    let (impl_g, ty_g, where_g) = generics.split_for_impl();

    let name = if params.is_empty() {
        quote!(::std::string::String::from(#base))
    } else {
        quote! {{
            let args: ::std::vec::Vec<::std::string::String> = ::std::vec![#(
                ::cuecue_codegen::__private::__mangle(
                    &<#params as ::cuecue_codegen::CueSchema>::cue_type(defs))
            ),*];
            ::std::format!("{}_{}", #base, args.join("_"))
        }}
    };
    let doc = &c.doc;
    let fn_body = if c.transparent {
        body
    } else {
        quote! {
            let name = #name;
            defs.define(::std::any::type_name::<Self>(), name, #doc, |defs| #body)
        }
    };
    let ident = &input.ident;
    Ok(quote! {
        #[automatically_derived]
        impl #impl_g ::cuecue_codegen::CueSchema for #ident #ty_g #where_g {
            fn cue_type(defs: &mut ::cuecue_codegen::Definitions) -> ::std::string::String {
                #fn_body
            }
        }
    })
}

fn collect_fields(fields: &Fields, rule: Option<Rule>) -> syn::Result<Vec<Field<'_>>> {
    let mut out = Vec::new();
    for (i, f) in fields.iter().enumerate() {
        let a = attrs::field(&f.attrs)?;
        if a.skip {
            continue;
        }
        let (member, raw) = match &f.ident {
            Some(id) => (syn::Member::Named(id.clone()), id.unraw().to_string()),
            None => (syn::Member::Unnamed(i.into()), String::new()),
        };
        if a.flatten && is_option(&f.ty) {
            return Err(syn::Error::new_spanned(
                &f.ty,
                "CueSchema does not support `#[serde(flatten)]` on an `Option`",
            ));
        }
        let name = a
            .rename
            .clone()
            .unwrap_or_else(|| rule.map_or_else(|| raw.clone(), |r| r.field(&raw)));
        out.push(Field {
            member,
            ty: &f.ty,
            a,
            name,
        });
    }
    Ok(out)
}

impl Cx<'_> {
    fn strukt(&mut self, fields: &Fields) -> syn::Result<TokenStream> {
        let fs = collect_fields(fields, self.c.rename_all)?;
        Ok(match fields {
            Fields::Named(_) if !self.c.transparent => {
                let (lines, taken) = match &self.c.tag {
                    Some(t) => (
                        format!("{}: {}\n", label(t), quote_cue(&self.name)),
                        vec![t.clone()],
                    ),
                    None => (String::new(), Vec::new()),
                };
                self.block(&fs, &lines, &taken, !self.c.deny_unknown_fields)
            }
            Fields::Unit => quote!(::std::string::String::from("null")),
            _ => tuple(&fs),
        })
    }

    /// A struct literal of `fs`; `lines` are fixed fields (a tag), `taken` their names.
    fn block(
        &mut self,
        fs: &[Field<'_>],
        lines: &str,
        taken: &[String],
        open: bool,
    ) -> TokenStream {
        let mut names: Vec<&str> = taken.iter().map(String::as_str).collect();
        names.extend(fs.iter().filter(|f| !f.a.flatten).map(|f| f.name.as_str()));
        let pattern = if names.is_empty() {
            "string".to_owned()
        } else {
            let alts: Vec<String> = names.iter().map(|n| regex_escape(n)).collect();
            format!("!~{}", quote_cue(&format!("^({})$", alts.join("|"))))
        };
        let stmts: Vec<_> = fs.iter().map(|f| self.field_stmt(f, &pattern)).collect();
        let tail = if open { "...\n}" } else { "}" };
        quote! {{
            let mut s = ::std::string::String::from("{\n");
            s.push_str(#lines);
            #(#stmts)*
            s.push_str(#tail);
            s
        }}
    }

    fn field_stmt(&mut self, f: &Field<'_>, pattern: &str) -> TokenStream {
        let ty = f.ty;
        let schema = quote!(<#ty as ::cuecue_codegen::CueSchema>);
        let mut doc = String::new();
        for l in f.a.doc.lines() {
            let _ = writeln!(doc, "//{l}");
        }
        if f.a.flatten {
            return quote! {
                s.push_str(#doc);
                match #schema::__cue_map_value(defs) {
                    ::std::option::Option::Some(v) => {
                        s.push_str(&::std::format!("[{}]: {}\n", #pattern, v));
                    }
                    ::std::option::Option::None => {
                        let t = #schema::cue_type(defs);
                        s.push_str(&defs.__embed(&t));
                    }
                }
            };
        }
        let lbl = label(&f.name);
        let optional = f.a.optional || f.a.default.is_some() || self.c.default;
        let ser = quote!(::cuecue_codegen::__private::serde::Serialize);
        let json = quote!(::cuecue_codegen::__private::__default_json);
        let default = if let Some(d) = &f.a.cue_default {
            quote!(::std::option::Option::Some(::std::string::String::from(#d)))
        } else {
            match (&f.a.default, &f.member) {
                (Some(SerdeDefault::Std), _) => {
                    self.preds
                        .push(parse_quote!(#ty: ::std::default::Default + #ser));
                    quote!(#json(&<#ty as ::std::default::Default>::default()))
                }
                (Some(SerdeDefault::Path(p)), _) => {
                    self.preds.push(parse_quote!(#ty: #ser));
                    quote!(#json(&#p()))
                }
                (None, m) if self.c.default => {
                    self.preds.push(parse_quote!(Self: ::std::default::Default));
                    self.preds.push(parse_quote!(#ty: #ser));
                    quote!(#json(&<Self as ::std::default::Default>::default().#m))
                }
                (None, _) => quote!(::std::option::Option::None),
            }
        };
        let cs = &f.a.constraints;
        let (base, null) = if let Some(t) = &f.a.ty {
            (quote!(::std::string::String::from(#t)), quote!(false))
        } else {
            (
                quote!(#schema::__cue_option(defs).unwrap_or_else(|| #schema::cue_type(defs))),
                quote!(#schema::__cue_option(defs).is_some()),
            )
        };
        quote! {{
            s.push_str(#doc);
            let null: bool = #null;
            let mut ty: ::std::string::String = #base;
            if !#cs.is_empty() {
                ty = if ty.contains('|') {
                    ::std::format!("({}){}", ty, #cs)
                } else {
                    ::std::format!("{}{}", ty, #cs)
                };
            }
            if null {
                ty = ::std::format!("null | {}", ty);
            }
            let default: ::std::option::Option<::std::string::String> = #default;
            if let ::std::option::Option::Some(d) = default {
                ty = ::std::format!("*{} | {}", d, ty);
            }
            let opt = if #optional || null { "?: " } else { ": " };
            s.push_str(&::std::format!("{}{}{}\n", #lbl, opt, ty));
        }}
    }

    fn enumeration(&mut self, e: &syn::DataEnum) -> syn::Result<TokenStream> {
        let cont = self.c;
        let open = !cont.deny_unknown_fields;
        let mut alts = Vec::new();
        for v in &e.variants {
            let va = attrs::variant(&v.attrs)?;
            if va.skip {
                continue;
            }
            let raw = v.ident.unraw().to_string();
            let name = va.rename.unwrap_or_else(|| {
                cont.rename_all
                    .map_or_else(|| raw.clone(), |r| r.variant(&raw))
            });
            let fs = collect_fields(&v.fields, va.rename_all.or(cont.rename_all_fields))?;
            let q = quote_cue(&name);
            let lit = |s: String| quote!(::std::string::String::from(#s));
            let alt = match (&cont.tag, &cont.content, cont.untagged, &v.fields) {
                // untagged
                (_, _, true, Fields::Unit) => lit("null".into()),
                (_, _, true, Fields::Named(_)) => self.block(&fs, "", &[], open),
                (_, _, true, _) => tuple(&fs),
                // adjacently tagged
                (Some(t), Some(ct), _, fields) => {
                    let tag = format!("{}: {q}\n", label(t));
                    let tail = if open { "...\n}" } else { "}" };
                    if matches!(fields, Fields::Unit) {
                        lit(format!("{{\n{tag}{tail}"))
                    } else {
                        let payload = if matches!(fields, Fields::Named(_)) {
                            self.block(&fs, "", &[], open)
                        } else {
                            tuple(&fs)
                        };
                        let head = format!("{{\n{tag}{}: ", label(ct));
                        quote!(::std::format!("{}{}\n{}", #head, #payload, #tail))
                    }
                }
                // internally tagged
                (Some(t), None, _, fields) => {
                    let tag = format!("{}: {q}\n", label(t));
                    match fields {
                        Fields::Named(_) => self.block(&fs, &tag, std::slice::from_ref(t), open),
                        Fields::Unit => {
                            let tail = if open { "...\n}" } else { "}" };
                            lit(format!("{{\n{tag}{tail}"))
                        }
                        Fields::Unnamed(u) if u.unnamed.len() == 1 => {
                            let inner = tuple(&fs);
                            quote! {{
                                let t = #inner;
                                ::std::format!("{{\n{}{}}}", #tag, defs.__embed(&t))
                            }}
                        }
                        Fields::Unnamed(u) => {
                            return Err(syn::Error::new_spanned(
                                u,
                                "internally tagged enums cannot have tuple variants",
                            ));
                        }
                    }
                }
                // externally tagged
                (None, _, _, Fields::Unit) => lit(q),
                (None, _, _, fields) => {
                    let payload = if matches!(fields, Fields::Named(_)) {
                        self.block(&fs, "", &[], open)
                    } else {
                        tuple(&fs)
                    };
                    let head = format!("{{{}: ", label(&name));
                    quote!(::std::format!("{}{}}}", #head, #payload))
                }
            };
            alts.push(alt);
        }
        if alts.is_empty() {
            return Ok(quote!(::std::string::String::from("_|_")));
        }
        Ok(quote! {{
            let alts: ::std::vec::Vec<::std::string::String> = ::std::vec![#(#alts),*];
            alts.join(" | ")
        }})
    }
}

/// A tuple element or newtype payload.
fn elem(f: &Field<'_>) -> TokenStream {
    let ty = f.ty;
    let base = if let Some(t) = &f.a.ty {
        quote!(::std::string::String::from(#t))
    } else {
        quote!(<#ty as ::cuecue_codegen::CueSchema>::cue_type(defs))
    };
    let cs = &f.a.constraints;
    if cs.is_empty() {
        base
    } else {
        quote! {{
            let t = #base;
            if t.contains('|') {
                ::std::format!("({}){}", t, #cs)
            } else {
                ::std::format!("{}{}", t, #cs)
            }
        }}
    }
}

fn is_option(ty: &Type) -> bool {
    matches!(ty, Type::Path(p) if p.path.segments.last().is_some_and(|s| s.ident == "Option"))
}

fn regex_escape(s: &str) -> String {
    let mut out = String::new();
    for c in s.chars() {
        if "\\.+*?()|[]{}^$".contains(c) {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// `T`, or `[A, B]` for several fields.
fn tuple(fs: &[Field<'_>]) -> TokenStream {
    if let [f] = fs {
        return elem(f);
    }
    let es = fs.iter().map(elem);
    quote! {{
        let es: ::std::vec::Vec<::std::string::String> = ::std::vec![#(#es),*];
        ::std::format!("[{}]", es.join(", "))
    }}
}
