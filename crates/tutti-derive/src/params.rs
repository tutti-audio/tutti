//! `#[derive(Params)]`: a node's params, written from the config struct that states them.
//!
//! The struct's fields are the config's values: a `#[required]` field is a constructor
//! argument, an `#[option]` a plain value with a default, a `#[param]` a param with an
//! address, an initial value and a cell in the node's `cells`. The derive writes the
//! cells struct, the config's `new` and chained options, the node's declared rows, and the
//! traits the graph needs of a node with params.

use proc_macro2::TokenStream as TokenStream2;
use quote::{ToTokens, quote};
use syn::parse::ParseStream;
use syn::punctuated::Punctuated;
use syn::{
    Data, DeriveInput, Expr, Field, Fields, GenericArgument, GenericParam, Generics, Ident,
    PathArguments, Token, Type, spanned::Spanned,
};

use crate::graph_crate;

/// What the struct says of the node its config builds.
struct Node {
    ty: Type,
    /// The node's generic parameters: the config's own unless the struct says otherwise.
    generics: Vec<GenericParam>,
    cells: Ident,
    /// The type the node's insertion returns, built by `NodeControls`; `ParamSet` when none.
    controls: Option<Type>,
    /// The name of the private required-argument constructor, when the config keeps its own
    /// public constructors; the derive writes `pub fn new` when none.
    constructor: Option<Ident>,
    /// The fn that makes the node's fork source from `&node`; the derive then writes no
    /// `ParamNode` and builds the parts from the controls first.
    fork: Option<Expr>,
}

impl Node {
    /// Whether the node has the type parameter `ident`.
    fn has(&self, ident: &Ident) -> bool {
        self.generics
            .iter()
            .any(|g| matches!(g, GenericParam::Type(t) if t.ident == *ident))
    }
}

/// The length of a sized row: the expression `new` evaluates over the required fields.
struct Count {
    expr: Box<Expr>,
    /// The required field the expression names alone, which `new` converts with `Into`.
    field: Option<Ident>,
}

impl Count {
    fn of(expr: Expr) -> Self {
        let field = match &expr {
            Expr::Path(path) if path.qself.is_none() => path.path.get_ident().cloned(),
            _ => None,
        };
        Self {
            expr: Box::new(expr),
            field,
        }
    }

    /// The expression as the messages quote it.
    fn text(&self) -> String {
        self.expr
            .to_token_stream()
            .to_string()
            .replace(" :: ", "::")
            .replace(" . ", ".")
            .replace(" (", "(")
            .replace("( ", "(")
            .replace(" )", ")")
    }
}

/// How a `#[param]` field's value maps to rows.
enum Shape<'a> {
    /// One row of the field's unit.
    One(&'a Type),
    /// One row when the config gives a value.
    Optional(&'a Type),
    /// `len` rows at indices `0..len`, each of the unit.
    Counted(&'a Type, &'a Expr),
    /// As many rows as the required field `count` holds, each of the unit.
    Sized(&'a Type, Count),
}

struct Row<'a> {
    kind: Ident,
    shape: Shape<'a>,
    default: Option<TokenStream2>,
    stepped: bool,
    port: bool,
    whole: bool,
}

enum Entry<'a> {
    Required,
    Option(TokenStream2),
    Param(Row<'a>),
    /// The field stands for the node's published cells (`#[published_group]`): a constructor
    /// argument that is no param, no structure and no cell of the cells struct.
    Group,
}

struct Item<'a> {
    name: &'a Ident,
    ty: &'a Type,
    entry: Entry<'a>,
    /// The config writes no chained option for the field.
    unchained: bool,
}

fn refusal(span: impl Spanned, ty: &Ident, why: &str) -> syn::Error {
    syn::Error::new(span.span(), format!("`{ty}` cannot derive Params: {why}"))
}

/// The tokens of `default = <expr>`: one expression, so a comma inside it
/// (`Foo::<A, B>::new()`) belongs to it.
fn default_expr(input: ParseStream) -> syn::Result<TokenStream2> {
    Ok(input.parse::<Expr>()?.into_token_stream())
}

fn node_of(input: &DeriveInput) -> syn::Result<Node> {
    let cfg = &input.ident;
    let mut found = None;
    for attr in input.attrs.iter().filter(|a| a.path().is_ident("params")) {
        let (mut ty, mut cells, mut generics, mut controls, mut constructor, mut fork) =
            (None, None, None, None, None, None);
        attr.parse_nested_meta(|meta| {
            if meta.path.is_ident("node") {
                ty = Some(meta.value()?.parse::<Type>()?);
            } else if meta.path.is_ident("cells") {
                cells = Some(meta.value()?.parse::<Ident>()?);
            } else if meta.path.is_ident("controls") {
                controls = Some(meta.value()?.parse::<Type>()?);
            } else if meta.path.is_ident("fork") {
                fork = Some(meta.value()?.parse::<Expr>()?);
            } else if meta.path.is_ident("new") {
                let name = meta.value()?.parse::<Ident>()?;
                if name == "new" {
                    return Err(refusal(
                        &name,
                        cfg,
                        "`new = new` names the constructor the derive already writes; drop the attribute or name another",
                    ));
                }
                constructor = Some(name);
            } else if meta.path.is_ident("node_generics") {
                let content;
                syn::parenthesized!(content in meta.input);
                let params = Punctuated::<GenericParam, Token![,]>::parse_terminated(&content)?;
                generics = Some(params.into_iter().collect::<Vec<_>>());
            } else {
                return Err(meta.error("expected `node`, `cells`, `controls`, `fork`, `node_generics` or `new`"));
            }
            Ok(())
        })?;
        let (Some(ty), Some(cells)) = (ty, cells) else {
            return Err(refusal(
                attr,
                cfg,
                "`#[params(node = Node, cells = Cells)]` names the node and its cells",
            ));
        };
        if fork.is_some() && controls.is_none() {
            return Err(refusal(
                attr,
                cfg,
                "`fork = ..` builds the fork source of a node whose controls it also names: add `controls = ..`",
            ));
        }
        let generics: Vec<GenericParam> = generics
            .unwrap_or_else(|| input.generics.params.iter().cloned().collect())
            .into_iter()
            .map(without_default)
            .collect();
        if fork.is_some() && !matches!(generics.first(), Some(GenericParam::Type(_))) {
            return Err(refusal(
                attr,
                cfg,
                "`fork = ..` types the fork source by the node's first generic, the lane float: the node has no type parameter",
            ));
        }
        found = Some(Node {
            ty,
            generics,
            cells,
            controls,
            constructor,
            fork,
        });
    }
    found.ok_or_else(|| refusal(cfg, cfg, "it needs `#[params(node = Node, cells = Cells)]`"))
}

/// `param` without its default: an impl's generics take none.
fn without_default(mut param: GenericParam) -> GenericParam {
    if let GenericParam::Type(t) = &mut param {
        t.eq_token = None;
        t.default = None;
    }
    param
}

fn shape_of(ty: &Type) -> Shape<'_> {
    match ty {
        Type::Array(array) => Shape::Counted(&array.elem, &array.len),
        _ => first_type_arg(ty, "Option").map_or(Shape::One(ty), Shape::Optional),
    }
}

/// `T` of a `Vec<T>`.
fn vec_elem(ty: &Type) -> Option<&Type> {
    first_type_arg(ty, "Vec")
}

/// `T` of a path type whose last segment is `name<T, ..>`.
fn first_type_arg<'a>(ty: &'a Type, name: &str) -> Option<&'a Type> {
    let Type::Path(path) = ty else { return None };
    let segment = path.path.segments.last().filter(|s| s.ident == name)?;
    let PathArguments::AngleBracketed(args) = &segment.arguments else {
        return None;
    };
    match args.args.first() {
        Some(GenericArgument::Type(inner)) => Some(inner),
        _ => None,
    }
}

fn entry_of<'a>(cfg: &Ident, field: &'a Field) -> syn::Result<(Entry<'a>, bool)> {
    let name = field.ident.as_ref().expect("a named field");
    let mut entry = None;
    let mut unchained = false;
    for attr in &field.attrs {
        let states = ["required", "option", "param", "published_group"]
            .iter()
            .any(|word| attr.path().is_ident(word));
        if states && entry.is_some() {
            return Err(refusal(
                attr,
                cfg,
                &format!(
                    "field `{name}` states more than one of `#[required]`, `#[option(..)]`, `#[param(..)]` and `#[published_group]`"
                ),
            ));
        }
        if attr.path().is_ident("required") {
            entry = Some(Entry::Required);
        } else if attr.path().is_ident("published_group") {
            entry = Some(Entry::Group);
        } else if attr.path().is_ident("option") {
            let mut default = None;
            attr.parse_nested_meta(|meta| {
                if meta.path.is_ident("default") {
                    default = Some(default_expr(meta.value()?)?);
                } else if meta.path.is_ident("unchained") {
                    unchained = true;
                } else {
                    return Err(meta.error("expected `default = ..` or `unchained`"));
                }
                Ok(())
            })?;
            let default = default.ok_or_else(|| {
                refusal(attr, cfg, &format!("option `{name}` has no `default = ..`"))
            })?;
            entry = Some(Entry::Option(default));
        } else if attr.path().is_ident("param") {
            let (mut kind, mut default, mut count) = (None, None, None);
            let (mut set, mut whole, mut stepped) = (false, false, false);
            attr.parse_nested_meta(|meta| {
                if meta.path.is_ident("default") {
                    default = Some(default_expr(meta.value()?)?);
                } else if meta.path.is_ident("count") {
                    count = Some(Count::of(meta.value()?.parse::<Expr>()?));
                } else if meta.path.is_ident("set") {
                    set = true;
                } else if meta.path.is_ident("whole") {
                    whole = true;
                } else if meta.path.is_ident("stepped") {
                    stepped = true;
                } else if meta.path.is_ident("unchained") {
                    unchained = true;
                } else {
                    kind = Some(meta.path.get_ident().cloned().ok_or_else(|| {
                        meta.error("expected a `UnitParam` kind, `default = ..`, `count = ..`, `set`, `whole`, `stepped` or `unchained`")
                    })?);
                }
                Ok(())
            })?;
            let kind =
                kind.ok_or_else(|| refusal(attr, cfg, &format!("param `{name}` names no kind")))?;
            let shape = match (vec_elem(&field.ty), count) {
                (Some(unit), Some(count)) => Shape::Sized(unit, count),
                (Some(_), None) => {
                    return Err(refusal(
                        attr,
                        cfg,
                        &format!(
                            "param `{name}` is a `Vec` and needs `count = <expression over required fields>`"
                        ),
                    ));
                }
                (None, Some(_)) => {
                    return Err(refusal(
                        attr,
                        cfg,
                        &format!("`count` on param `{name}` needs a `Vec` field"),
                    ));
                }
                (None, None) => shape_of(&field.ty),
            };
            if stepped && (set || whole || !matches!(shape, Shape::One(_) | Shape::Sized(..))) {
                return Err(refusal(
                    attr,
                    cfg,
                    &format!(
                        "stepped param `{name}` is a value, or a `Vec` of them, that is set by address and lands whole"
                    ),
                ));
            }
            if default.is_none() && !matches!(shape, Shape::Optional(_)) {
                return Err(refusal(
                    attr,
                    cfg,
                    &format!("param `{name}` has no `default = ..`"),
                ));
            }
            entry = Some(Entry::Param(Row {
                kind,
                shape,
                default,
                stepped,
                port: !set && !stepped,
                whole,
            }));
        }
    }
    let entry = entry.ok_or_else(|| {
        refusal(
            field,
            cfg,
            &format!(
                "field `{name}` is none of `#[required]`, `#[option(..)]`, `#[param(..)]` and `#[published_group]`"
            ),
        )
    })?;
    Ok((entry, unchained))
}

pub(crate) fn expand(input: TokenStream2) -> syn::Result<TokenStream2> {
    let input: DeriveInput = syn::parse2(input)?;
    let cfg = &input.ident;
    let Data::Struct(data) = &input.data else {
        return Err(refusal(
            cfg,
            cfg,
            "only a struct with named fields states params",
        ));
    };
    let Fields::Named(fields) = &data.fields else {
        return Err(refusal(
            cfg,
            cfg,
            "only a struct with named fields states params",
        ));
    };
    if let Some(param) = input
        .generics
        .params
        .iter()
        .find(|p| !matches!(p, GenericParam::Type(_)))
    {
        return Err(refusal(param, cfg, "a config is generic over types only"));
    }
    let node = node_of(&input)?;
    let items = fields
        .named
        .iter()
        .map(|field| {
            let (entry, unchained) = entry_of(cfg, field)?;
            Ok(Item {
                name: field.ident.as_ref().expect("a named field"),
                ty: &field.ty,
                entry,
                unchained,
            })
        })
        .collect::<syn::Result<Vec<_>>>()?;
    let groups = items.iter().filter(|i| matches!(i.entry, Entry::Group));
    if let Some(second) = groups.clone().nth(1) {
        return Err(refusal(
            second.name,
            cfg,
            "a config has at most one `#[published_group]` field",
        ));
    }
    if let Some(group) = groups.clone().next()
        && (node.fork.is_none() || node.controls.is_none())
    {
        return Err(refusal(
            group.name,
            cfg,
            "`#[published_group]` declares its cells over the node's controls, so `#[params(..)]` names both `controls = ..` and `fork = ..`",
        ));
    }
    for (item, row) in items.iter().filter_map(|item| match &item.entry {
        Entry::Param(row) => Some((item, row)),
        _ => None,
    }) {
        let Shape::Sized(
            _,
            Count {
                field: Some(count), ..
            },
        ) = &row.shape
        else {
            continue;
        };
        let target = items.iter().find(|other| other.name == count);
        match target.map(|other| &other.entry) {
            Some(Entry::Required) => {}
            Some(_) => {
                return Err(refusal(
                    count,
                    cfg,
                    &format!(
                        "`count = {count}` of param `{}` names a field that is not `#[required]`",
                        item.name
                    ),
                ));
            }
            None => {
                return Err(refusal(
                    count,
                    cfg,
                    &format!("`count = {count}` of param `{}` names no field", item.name),
                ));
            }
        }
    }
    for generic in input.generics.type_params().filter(|p| !node.has(&p.ident)) {
        for (item, _) in items.iter().filter_map(|item| match &item.entry {
            Entry::Param(row) => Some((item, row)),
            _ => None,
        }) {
            if mentions(item.ty.to_token_stream(), &generic.ident) {
                return Err(refusal(
                    item.ty,
                    cfg,
                    &format!(
                        "param `{}` names `{}`, a generic the node lacks, so its row cannot be a cell of the node",
                        item.name, generic.ident
                    ),
                ));
            }
        }
    }
    Ok(Written {
        cfg,
        generics: &input.generics,
        node: &node,
        items: &items,
    }
    .write())
}

/// What the derive writes, from the parsed struct.
struct Written<'a> {
    cfg: &'a Ident,
    generics: &'a Generics,
    node: &'a Node,
    items: &'a [Item<'a>],
}

impl<'a> Written<'a> {
    fn rows(&self) -> impl Iterator<Item = (&'a Item<'a>, &'a Row<'a>)> {
        self.items.iter().filter_map(|item| match &item.entry {
            Entry::Param(row) => Some((item, row)),
            _ => None,
        })
    }

    fn write(&self) -> TokenStream2 {
        let cells = self.cells();
        let config = self.config();
        let node = self.node_rows();
        let traits = self.traits();
        let has = self.has_params();
        quote! { #cells #config #node #traits #has }
    }

    /// Whether the config has the type parameter `ident`.
    fn has_generic(&self, ident: &Ident) -> bool {
        self.generics.type_params().any(|p| p.ident == *ident)
    }

    /// The config's generics split by the node's: those the node has too (the cells struct's),
    /// and the rest (the type parameters of `from_config` and of the config's `NodeConfig`),
    /// each where predicate going with the rest when it names one of them.
    fn split_generics(&self) -> (Generics, Generics) {
        let (mut kept, mut extra) = (Generics::default(), Generics::default());
        for param in &self.generics.params {
            match param {
                GenericParam::Type(t) if !self.node.has(&t.ident) => {
                    extra.params.push(param.clone())
                }
                _ => kept.params.push(param.clone()),
            }
        }
        for predicate in self
            .generics
            .where_clause
            .iter()
            .flat_map(|w| &w.predicates)
        {
            let tokens = predicate.to_token_stream();
            let names_extra = extra
                .type_params()
                .any(|p| mentions(tokens.clone(), &p.ident));
            let side = if names_extra { &mut extra } else { &mut kept };
            side.make_where_clause().predicates.push(predicate.clone());
        }
        (kept, extra)
    }

    /// The cells struct and its constructors.
    fn cells(&self) -> TokenStream2 {
        let (graph, cfg, cells) = (graph_crate(), self.cfg, &self.node.cells);
        let (kept, extra) = self.split_generics();
        let generics = &kept;
        let (ig, tg, wc) = generics.split_for_impl();
        let (_, config_tg, _) = self.generics.split_for_impl();
        let extra_params = extra.params.iter().collect::<Vec<_>>();
        let extra_generics = if extra_params.is_empty() {
            quote!()
        } else {
            quote!(<#(#extra_params),*>)
        };
        let extra_where = &extra.where_clause;
        let names: Vec<_> = self.rows().map(|(item, _)| item.name).collect();
        let types = self.rows().map(|(item, row)| {
            let ty = item.ty;
            if let (true, Shape::One(unit)) = (row.stepped, &row.shape) {
                quote!(#graph::LiveWriter<#unit>)
            } else if let (true, Shape::Sized(unit, _)) = (row.stepped, &row.shape) {
                quote!(::std::boxed::Box<[#graph::LiveWriter<#unit>]>)
            } else if let Shape::Sized(unit, _) = &row.shape {
                quote!(::std::boxed::Box<[<#unit as #graph::__private::ParamEntry>::Cell]>)
            } else {
                quote!(<#ty as #graph::__private::ParamEntry>::Cell)
            }
        });
        let built = self.rows().map(|(item, row)| {
            let name = item.name;
            if row.stepped && matches!(row.shape, Shape::Sized(..)) {
                quote!(#name: config.#name.iter().copied().map(#graph::LiveWriter::new).collect())
            } else if row.stepped {
                quote!(#name: #graph::LiveWriter::new(config.#name))
            } else if matches!(row.shape, Shape::Sized(..)) {
                quote!(#name: #graph::__private::OwnedCell::from_value(config.#name.clone()))
            } else {
                quote!(#name: #graph::__private::OwnedCell::from_value(config.#name))
            }
        });
        let detached = self.rows().map(|(item, row)| {
            let name = item.name;
            if row.stepped && matches!(row.shape, Shape::Sized(..)) {
                quote!(#name: self.#name.iter().map(#graph::LiveWriter::detached).collect())
            } else if row.stepped {
                quote!(#name: self.#name.detached())
            } else {
                quote!(#name: #graph::__private::OwnedCell::detached(&self.#name))
            }
        });
        let type_params: Vec<_> = generics.type_params().map(|p| &p.ident).collect();
        let (marker, marker_init) = if type_params.is_empty() {
            (quote!(), quote!())
        } else {
            (
                quote!(__generics: ::core::marker::PhantomData<fn() -> (#(#type_params,)*)>,),
                quote!(__generics: ::core::marker::PhantomData,),
            )
        };
        let doc = format!(
            "The cells of a node built from a [`{cfg}`]. `Clone` shares them; \
             [`detached`](Self::detached) copies them apart."
        );
        quote! {
            #[doc = #doc]
            #[derive(Clone, Debug)]
            pub(crate) struct #cells #generics #wc {
                #(pub(crate) #names: #types,)*
                #marker
            }

            impl #ig #cells #tg #wc {
                /// The cells at the values `config` holds.
                #[must_use]
                pub(crate) fn from_config #extra_generics (config: &#cfg #config_tg) -> Self
                #extra_where
                {
                    // A config with no params reads nothing from it.
                    let _ = config;
                    Self { #(#built,)* #marker_init }
                }

                /// Cells that share nothing with these, each holding the value its
                /// cell holds now.
                #[must_use]
                pub(crate) fn detached(&self) -> Self {
                    Self { #(#detached,)* #marker_init }
                }
            }
        }
    }

    /// The config's constructor and chained options.
    fn config(&self) -> TokenStream2 {
        let (cfg, generics) = (self.cfg, self.generics);
        let (ig, tg, wc) = generics.split_for_impl();
        let required: Vec<_> = self
            .items
            .iter()
            .filter(|i| matches!(i.entry, Entry::Required | Entry::Group))
            .collect();
        let args = required.iter().map(|i| {
            let (name, ty) = (i.name, i.ty);
            quote!(#name: impl ::core::convert::Into<#ty>)
        });
        let req_let = required.iter().map(|i| {
            let (name, ty) = (i.name, i.ty);
            quote!(let #name: #ty = #name.into();)
        });
        let req_names = required.iter().map(|i| i.name);
        let (counts, panics, total) = self.counts();
        let defaults = self.items.iter().filter_map(|item| {
            let name = item.name;
            match &item.entry {
                Entry::Required | Entry::Group => None,
                Entry::Option(default) => Some(quote!(#name: #default)),
                Entry::Param(row) => {
                    let default = match (&row.shape, &row.default) {
                        (Shape::Optional(_), None) => quote!(::core::option::Option::None),
                        (Shape::Counted(_, len), Some(d)) => quote!([#d; #len]),
                        (Shape::Sized(..), Some(d)) => {
                            let n = sized_len(name);
                            quote!((0..#n).map(|__i| (#d)(__i, #n)).collect())
                        }
                        (_, Some(d)) => d.clone(),
                        (_, None) => unreachable!("a default is checked when the field is read"),
                    };
                    Some(quote!(#name: #default))
                }
            }
        });
        let chained = self
            .items
            .iter()
            .filter(|i| {
                !i.unchained
                    && match &i.entry {
                        Entry::Required | Entry::Group => false,
                        Entry::Param(row) => !matches!(row.shape, Shape::Sized(..)),
                        Entry::Option(_) => true,
                    }
            })
            .map(|item| {
                let (name, ty) = (item.name, item.ty);
                let doc = match item.entry {
                    Entry::Param(_) => format!("The initial value of `{name}`."),
                    Entry::Group => unreachable!("a group has no chained option"),
                    _ => format!("The option `{name}`."),
                };
                quote! {
                    #[doc = #doc]
                    #[must_use]
                    pub fn #name(mut self, value: #ty) -> Self {
                        self.#name = value;
                        self
                    }
                }
            });
        let (vis, name, lint) = match &self.node.constructor {
            Some(name) => (quote!(), name.clone(), quote!()),
            None => (
                quote!(pub),
                Ident::new("new", self.cfg.span()),
                quote!(#[allow(clippy::new_without_default)]),
            ),
        };
        quote! {
            impl #ig #cfg #tg #wc {
                /// The configuration from its required values, every param and option at its
                /// declared default.
                #(#[doc = #panics])*
                #[must_use]
                #lint
                #vis fn #name(#(#args),*) -> Self {
                    #(#req_let)*
                    #counts
                    #total
                    Self { #(#req_names,)* #(#defaults,)* }
                }

                #(#chained)*
            }
        }
    }

    /// What `new` checks of the row counts: each sized row's count converted and bounded, the
    /// `# Panics` doc lines for those checks, and the bound on the node's port rows in all.
    ///
    /// A port row is capped at `MAX_PARAM_PORTS` and a set-only row at the address's `u8` index
    /// bound; the port rows together are capped at `MAX_PARAM_PORTS`, an optional row counted
    /// as present. The total is a compile-time assertion when no row is sized.
    fn counts(&self) -> (TokenStream2, Vec<String>, TokenStream2) {
        let (graph, cfg) = (graph_crate(), self.cfg);
        let max = quote!(#graph::MAX_PARAM_PORTS);
        let (mut checks, mut panics, mut terms) = (Vec::new(), Vec::new(), Vec::new());
        let (mut sized, mut const_checks) = (false, Vec::new());
        for (item, row) in self.rows() {
            let name = item.name;
            match &row.shape {
                Shape::One(_) | Shape::Optional(_) if row.port => terms.push(quote!(1usize)),
                Shape::One(_) | Shape::Optional(_) => {}
                Shape::Counted(_, len) if row.port => terms.push(quote!(#len)),
                Shape::Counted(_, len) => {
                    let why = format!(
                        "counted param `{name}` has more indices than the address's `u8` index holds"
                    );
                    const_checks.push(quote!(const { assert!(#len <= 256, #why) }));
                }
                Shape::Sized(_, count) => {
                    sized = true;
                    let n = sized_len(name);
                    let text = count.text();
                    let len = match &count.field {
                        Some(field) => quote!(::core::convert::Into::<usize>::into(#field)),
                        None => count.expr.to_token_stream(),
                    };
                    let cap = if row.port {
                        max.clone()
                    } else {
                        quote!(256usize)
                    };
                    let bound = if row.port { "MAX_PARAM_PORTS" } else { "256" };
                    // The text is a `format!` string's: a brace of the expression is escaped.
                    let shown = text.replace('{', "{{").replace('}', "}}");
                    let why =
                        format!("`{cfg}`: `{shown}` is {{}}, but `{name}` takes 1 to {{}} indices");
                    checks.push(quote! {
                        let #n: usize = #len;
                        assert!((1..=#cap).contains(&#n), #why, #n, #cap);
                    });
                    panics.push(format!("If `{text}` is 0 or more than {bound} (`{name}`)."));
                    if row.port {
                        terms.push(quote!(#n));
                    }
                }
            }
        }
        let total = if terms.is_empty() {
            quote!()
        } else if sized {
            let why =
                format!("`{cfg}`: its modulatable params are {{}}, but a node has at most {{}}");
            panics.push("If the modulatable params together are more than `MAX_PARAM_PORTS`, an optional one counted as present.".to_owned());
            quote! {
                let __ports: usize = 0usize #(+ #terms)*;
                assert!(__ports <= #max, #why, __ports, #max);
            }
        } else {
            let why = format!("`{cfg}` has more modulatable params than `MAX_PARAM_PORTS`");
            quote! {
                const {
                    let __ports: usize = 0usize #(+ #terms)*;
                    assert!(__ports <= #max, #why)
                }
            }
        };
        if !panics.is_empty() {
            panics.splice(0..0, ["".to_owned(), "# Panics".to_owned(), "".to_owned()]);
        }
        (quote!(#(#const_checks)* #(#checks)*), panics, total)
    }

    /// The node's declared rows: ports, set, base and the driven read.
    fn node_rows(&self) -> TokenStream2 {
        let (graph, node) = (graph_crate(), self.node);
        let (ty, params) = (&node.ty, &node.generics);
        let private = quote!(#graph::__private);
        let visits = self.rows().map(|(item, row)| {
            let (name, kind) = (item.name, &row.kind);
            let (port, whole) = (row.port, row.whole);
            let unit = match &row.shape {
                Shape::One(unit)
                | Shape::Optional(unit)
                | Shape::Counted(unit, _)
                | Shape::Sized(unit, _) => unit,
            };
            let indices = match &row.shape {
                Shape::Counted(_, len) => Some(quote!(#len)),
                Shape::Sized(..) => Some(quote!(n.cells.#name.len())),
                _ => None,
            };
            match indices {
                Some(len) => quote! {
                    for i in 0..#len {
                        if !#private::row::<#unit, _>(
                            &mut *visit,
                            #private::UnitAddr::new(#private::UnitParam::#kind, i as u8),
                            #port,
                            #whole,
                            &n.cells.#name[i],
                        ) {
                            return false;
                        }
                    }
                },
                _ => quote! {
                    if !#private::row::<#unit, _>(
                        &mut *visit,
                        #private::UnitAddr::first(#private::UnitParam::#kind),
                        #port,
                        #whole,
                        &n.cells.#name,
                    ) {
                        return false;
                    }
                },
            }
        });
        quote! {
            impl<#(#params),*> #ty {
                #[allow(dead_code, clippy::cast_possible_truncation)]
                pub(crate) fn declared_visit(&self, visit: #private::Visit<'_>) -> bool {
                    let n = self;
                    // A node with no rows visits nothing.
                    let _ = (&n, &visit);
                    #(#visits)*
                    true
                }

                /// The params the graph may modulate, in port order.
                #[allow(dead_code)]
                pub(crate) fn declared_ports(&self) -> #graph::ParamPorts {
                    #private::ports(|visit| self.declared_visit(visit))
                }

                /// The params a host reaches by address.
                #[allow(dead_code)]
                pub(crate) fn declared_set(&self) -> #graph::ParamSet {
                    #private::set(|visit| self.declared_visit(visit))
                }

                /// Port `k`'s cell value.
                #[allow(dead_code)]
                pub(crate) fn declared_base(&self, k: usize) -> Option<f64> {
                    #private::base(|visit| self.declared_visit(visit), k)
                }

                /// What this block reads for the param of kind `P` (a `UnitParam` as `u16`),
                /// through the port its row declares.
                #[allow(dead_code)]
                pub(crate) fn declared_param<'a, const P: u16, __LaneF: #private::Float>(
                    &self,
                    io: &#graph::Io<'a, __LaneF>,
                ) -> #graph::ParamInput<'a, __LaneF>
                where
                    Self: #graph::HasParam<P>,
                {
                    #private::input(|visit| self.declared_visit(visit), io, P, 0)
                }

                /// [`declared_param`](Self::declared_param) for index `index` of a counted
                /// param.
                #[allow(dead_code)]
                pub(crate) fn declared_param_at<'a, const P: u16, __LaneF: #private::Float>(
                    &self,
                    io: &#graph::Io<'a, __LaneF>,
                    index: u8,
                ) -> #graph::ParamInput<'a, __LaneF>
                where
                    Self: #graph::HasParams<P>,
                {
                    #private::input(|visit| self.declared_visit(visit), io, P, index)
                }
            }
        }
    }

    /// `ParamNode`, `IntoNode` and `NodeConfig`.
    fn traits(&self) -> TokenStream2 {
        let (graph, cfg, node) = (graph_crate(), self.cfg, self.node);
        let (ty, params) = (&node.ty, &node.generics);
        let private = quote!(#graph::__private);
        let (_, tg, _) = self.generics.split_for_impl();
        // The node's first generic is the lane float when the config does not have it too, and
        // always when the node names its `fork` (the fork source is typed by the float).
        let float_param = match params.first() {
            Some(GenericParam::Type(first))
                if node.fork.is_some() || !self.has_generic(&first.ident) =>
            {
                Some(first.ident.clone())
            }
            _ => None,
        };
        let (_, extra) = self.split_generics();
        let extra_params = extra.params.iter();
        let cfg_params = self
            .generics
            .params
            .iter()
            .cloned()
            .map(without_default)
            .collect::<Vec<_>>();
        let (float, impl_generics) = match &float_param {
            Some(float) => (quote!(#float), quote!(#(#params,)* #(#extra_params),*)),
            None => (
                quote!(__LaneF),
                quote!(__LaneF: #private::Float, #(#cfg_params),*),
            ),
        };
        // The node's own impls are generic over the float they add, unless the fork source
        // pins it to the node's first generic.
        let (lane, node_generics) = if node.fork.is_some() {
            (float.clone(), quote!(#(#params),*))
        } else {
            (
                quote!(__LaneF),
                quote!(__LaneF: #private::Float, #(#params),*),
            )
        };
        let compared = self.items.iter().filter_map(|item| match item.entry {
            Entry::Required | Entry::Option(_) => Some(item.ty),
            Entry::Param(_) | Entry::Group => None,
        });
        let same = self.items.iter().filter_map(|item| {
            let name = item.name;
            match &item.entry {
                Entry::Required | Entry::Option(_) => Some(quote!(&& self.#name == other.#name)),
                Entry::Param(row) if !row.stepped && !matches!(row.shape, Shape::Sized(..)) => {
                    Some(quote! {
                        && #private::Initial::present(self.#name)
                            == #private::Initial::present(other.#name)
                    })
                }
                Entry::Param(_) | Entry::Group => None,
            }
        });
        let initials = self.items.iter().filter_map(|item| {
            let (name, ty) = (item.name, item.ty);
            let row = match &item.entry {
                Entry::Param(row) => row,
                Entry::Group => {
                    return Some(quote! {
                        let initials = <#ty as #graph::PublishedGroup<#float>>::initials(
                            &self.#name,
                            initials,
                        );
                    });
                }
                _ => return None,
            };
            let kind = &row.kind;
            Some(if row.stepped && !matches!(row.shape, Shape::Sized(..)) {
                quote! {
                    let initials = initials.param(
                        #private::UnitAddr::first(#private::UnitParam::#kind),
                        #graph::ParamValue::to_cell(self.#name),
                    );
                }
            } else {
                let value = if matches!(row.shape, Shape::Sized(..)) {
                    quote!(self.#name.as_slice())
                } else {
                    quote!(self.#name)
                };
                quote! {
                    let initials = #private::Initial::extend(
                        #value,
                        #private::UnitParam::#kind,
                        initials,
                    );
                }
            })
        });
        let group = self
            .items
            .iter()
            .find(|item| matches!(item.entry, Entry::Group))
            .map(|item| item.ty);
        let (controls, controls_bound, into_parts) = match (&node.controls, &node.fork) {
            (Some(controls), Some(fork)) => {
                let declare = group.map(|group| {
                    quote! {
                        let parts = <#group as #graph::PublishedGroup<#lane>>::declare(parts);
                    }
                });
                let group_bound = group.map(
                    |group| quote!(#group: #graph::PublishedGroup<#lane, Controls = #controls>,),
                );
                (
                    quote!(#controls),
                    quote!(#controls: #graph::NodeControls<#ty>, #group_bound),
                    quote! {
                        let fork = (#fork)(&self);
                        let params = self.declared_set();
                        let controls = <#controls as #graph::NodeControls<#ty>>::from_node(
                            params.clone(),
                            &self,
                        );
                        let parts = #graph::NodeParts::new(
                            ::std::boxed::Box::new(self),
                            controls,
                            fork,
                            ::core::option::Option::None,
                        )
                        .params(params);
                        #declare
                        parts
                    },
                )
            }
            (Some(controls), None) => (
                quote!(#controls),
                quote!(#controls: #graph::NodeControls<#ty>,),
                quote! {
                    let controls = <#controls as #graph::NodeControls<#ty>>::from_node(
                        #graph::ParamNode::<#lane>::param_set(&self),
                        &self,
                    );
                    let #graph::NodeParts {
                        node,
                        fork,
                        params,
                        cells,
                        reclaimer,
                        published,
                        adopted,
                        ..
                    } = #graph::param_parts(self);
                    #graph::NodeParts {
                        node,
                        controls,
                        fork,
                        params,
                        cells,
                        reclaimer,
                        published,
                        adopted,
                    }
                },
            ),
            (None, _) => (
                quote!(#graph::ParamSet),
                quote!(),
                quote!(#graph::param_parts(self)),
            ),
        };
        // A node that names its fork has no clone to fork from, so it is no `ParamNode`.
        let (param_node, into_where) = if node.fork.is_some() {
            (quote!(), quote!(#ty: #graph::Node<#lane>,))
        } else {
            (
                quote! {
                    impl<#node_generics> #graph::ParamNode<#lane> for #ty
                    where
                        #ty: #graph::Node<#lane> + Clone,
                    {
                        fn param_set(&self) -> #graph::ParamSet {
                            self.declared_set()
                        }

                        fn fork_fresh(&self) -> Self {
                            let mut fork = self.clone();
                            fork.cells = self.cells.detached();
                            #graph::Node::<#lane>::reset(&mut fork);
                            fork
                        }
                    }
                },
                quote!(#ty: #graph::ParamNode<#lane> + Clone,),
            )
        };
        quote! {
            #param_node

            impl<#node_generics> #graph::IntoNode<#lane> for #ty
            where
                #into_where
                #controls_bound
            {
                type Controls = #controls;

                fn into_parts(self) -> #graph::NodeParts<#controls, #lane> {
                    #into_parts
                }
            }

            impl<#impl_generics> #graph::NodeConfig<#float> for #cfg #tg
            where
                #ty: #private::BuiltFrom<#cfg #tg, #float>,
                #cfg #tg: Clone + Send + 'static,
                #(#compared: #private::CompareIn<#float>,)*
            {
                type Node = #ty;

                fn build(&self, _: &#graph::HostValues) -> #ty {
                    <#ty as #private::BuiltFrom<Self, #float>>::built_from(
                        ::core::clone::Clone::clone(self),
                    )
                }

                #[allow(unused_variables)]
                fn same_structure(&self, other: &Self) -> bool {
                    true #(#same)*
                }

                #[allow(clippy::let_and_return)]
                fn initials(&self) -> #graph::Initials {
                    let initials = #graph::Initials::new();
                    #(#initials)*
                    initials
                }
            }
        }
    }

    /// One `HasParam` per kind, on the node and on its config; `HasParams` for a counted
    /// kind's.
    fn has_params(&self) -> TokenStream2 {
        let (graph, cfg, node) = (graph_crate(), self.cfg, self.node);
        let (ty, params) = (&node.ty, &node.generics);
        let (ig, tg, _) = self.generics.split_for_impl();
        let impls = self.rows().map(|(_, row)| {
            let kind = &row.kind;
            let (unit, counted) = match &row.shape {
                Shape::One(unit) | Shape::Optional(unit) => (unit, false),
                Shape::Counted(unit, _) | Shape::Sized(unit, _) => (unit, true),
            };
            let kind = quote!({ #graph::__private::UnitParam::#kind as u16 });
            let counted = counted.then(|| {
                quote! {
                    impl<#(#params),*> #graph::HasParams<#kind> for #ty {}
                    impl #ig #graph::HasParams<#kind> for #cfg #tg {}
                }
            });
            quote! {
                impl<#(#params),*> #graph::HasParam<#kind> for #ty {
                    type Unit = #unit;
                }
                impl #ig #graph::HasParam<#kind> for #cfg #tg {
                    type Unit = #unit;
                }
                #counted
            }
        });
        quote!(#(#impls)*)
    }
}

/// Whether `ident` is a token of `tokens`, at any depth.
fn mentions(tokens: TokenStream2, ident: &Ident) -> bool {
    tokens.into_iter().any(|tree| match tree {
        proc_macro2::TokenTree::Ident(i) => i == *ident,
        proc_macro2::TokenTree::Group(g) => mentions(g.stream(), ident),
        _ => false,
    })
}

/// The local `new` holds a sized row's converted count under this name.
fn sized_len(field: &Ident) -> Ident {
    quote::format_ident!("__len_{field}")
}
