//! A known schema's parsed definition, and the generic substitution applied
//! to it before a concrete instantiation (`Page<User>`) is inlined.

use crate::gather::Gather as _;
use std::collections::BTreeSet;

use proc_macro2::{TokenStream, TokenTree};
use syn::{Type, ext::IdentExt};

use super::super::super::{
    generics::{parameter_bounds, substitute_checked, substitute_type},
    ident_text::ident_text,
};
use crate::tree_walk::{NodeMut, Rewriter, walk_mut};

/// Parse a known schema's definition (a struct or an enum) into a `syn::Item`.
///
/// MUST NOT memoise the parsed AST in a `thread_local` (or any storage that
/// outlives the macro invocation).  A `syn::ItemStruct` parsed during real
/// proc-macro expansion holds bridge-backed `proc_macro2` tokens whose `Drop`
/// calls into the proc-macro bridge; if such a value survived in TLS until the
/// proc-macro server thread exits, that drop would run with NO active expansion
/// and abort the compile ("procedural macro API is used outside of a procedural
/// macro" -> STATUS_STACK_BUFFER_OVERRUN).  Every AST returned here is therefore
/// dropped within the same invocation that parsed it.
pub(super) fn parse_schema_def(def: &str) -> Option<SchemaDef> {
    // Moves the parse out when the memo does not share it (a clone otherwise).
    let item = crate::parser::schema::item_memo::parse_item(def)?;
    SchemaDef::of(std::rc::Rc::unwrap_or_clone(item))
}

/// Plain data read off a definition string's attributes, memoised per macro
/// invocation: every `$ref` to a hub type (`User` referenced from N routes
/// and M schemas, in both the response and the request-view pass) re-parsed
/// the whole definition to read them.  Both are pure functions of the
/// string, and only `String`s / `bool`s are kept (no AST — see
/// [`parse_schema_def`]); the memo is dropped when the epoch changes so it
/// stays bounded in a long-lived proc-macro server.
#[derive(Default)]
// The outer `Option` is "not computed yet", the inner the fact itself.
#[allow(clippy::option_option)]
struct DefFacts {
    /// `#[schema(name = "..")]` (see `component_name`).
    name: Option<Option<String>>,
    /// `#[schema(ref = ..)]` (see `extract_schema_ref_override`).
    ref_override: Option<Option<(String, bool)>>,
}

thread_local! {
    static DEF_FACTS: std::cell::RefCell<(u64, std::collections::HashMap<String, DefFacts>)> =
        std::cell::RefCell::new((0, std::collections::HashMap::new()));
}

/// The memoised `read` of `def`'s [`DefFacts`] slot chosen by `slot`.
fn def_fact<T: Clone>(
    def: &str,
    slot: fn(&mut DefFacts) -> &mut Option<T>,
    compute: impl FnOnce(&str) -> T,
) -> T {
    let epoch = crate::schema_macro::file_cache::current_epoch();
    let hit = DEF_FACTS.with(|facts| {
        let mut facts = facts.borrow_mut();
        if facts.0 != epoch {
            *facts = (epoch, std::collections::HashMap::new());
        }
        facts.1.get_mut(def).and_then(|entry| slot(entry).clone())
    });
    if let Some(value) = hit {
        return value;
    }
    // Computed with no borrow held, so a re-entrant lookup cannot panic.
    let value = compute(def);
    DEF_FACTS.with(|facts| {
        let mut facts = facts.borrow_mut();
        *slot(facts.1.entry(def.to_owned()).or_default()) = Some(value.clone());
    });
    value
}

/// `#[schema(name = "..")]` of the definition `def`, if any.
pub(super) fn schema_name_of(def: &str) -> Option<String> {
    def_fact(
        def,
        |facts| &mut facts.name,
        // A struct / enum / union parses as an item with the attributes it
        // has as a derive input; any other text is neither.
        |def| match &*crate::parser::schema::item_memo::parse_item(def)? {
            syn::Item::Struct(syn::ItemStruct { attrs, .. })
            | syn::Item::Enum(syn::ItemEnum { attrs, .. })
            | syn::Item::Union(syn::ItemUnion { attrs, .. }) => {
                crate::schema_impl::extract_schema_name_attr(attrs)
            }
            _ => None,
        },
    )
}

/// `#[schema(ref = ..)]` override (`(component, nullable)`) of the
/// definition `def`, if any.
pub(super) fn ref_override_of(def: &str) -> Option<(String, bool)> {
    def_fact(
        def,
        |facts| &mut facts.ref_override,
        // Read through the memo's shared item: only its attributes are needed,
        // so nothing is copied (`parse_schema_def` hands out an owned one).
        |def| match &*crate::parser::schema::item_memo::parse_item(def)? {
            syn::Item::Struct(syn::ItemStruct { attrs, .. })
            | syn::Item::Enum(syn::ItemEnum { attrs, .. }) => {
                super::extract_schema_ref_override(attrs)
            }
            _ => None,
        },
    )
}

/// Whether the definition text `def` may hold an attribute argument
/// `key = ..` (the whole word `key`, spaces, `=`). Only a scan, so the facts
/// above are asked of a definition that can have them: every `$ref` to a type
/// with some `#[schema(..)]` on a field parsed that whole definition for them.
/// It may answer yes for other text (`table_name = ..` is not `name`, but a doc
/// comment may say anything), never no for an argument that is there.
pub(in crate::parser::schema) fn may_assign(def: &str, key: &str) -> bool {
    def.match_indices(key).any(|(at, _)| {
        !def[..at].ends_with(|before: char| before == '_' || before.is_alphanumeric())
            && def[at + key.len()..].trim_start().starts_with('=')
    })
}

/// The expression each const parameter of `generics` takes from `args`
/// (`Buf<u8, 4>` gives `N` = `4`). The non-lifetime parameters and arguments
/// are paired by position, as rustc pairs them; a bare identifier argument
/// (`Buf<u8, LEN>`, parsed as a type) is the path expression it spells. A
/// parameter with no argument takes its declared default (`const N: usize =
/// 4`), if it has one.
pub(in crate::parser) fn const_argument_exprs(
    generics: &syn::Generics,
    args: &syn::AngleBracketedGenericArguments,
) -> Vec<(String, syn::Expr)> {
    let mut given = args
        .args
        .iter()
        .filter(|arg| !matches!(arg, syn::GenericArgument::Lifetime(_)));
    generics
        .params
        .iter()
        .filter(|param| !matches!(param, syn::GenericParam::Lifetime(_)))
        .filter_map(|param| {
            let arg = given.next();
            let syn::GenericParam::Const(param) = param else {
                return None;
            };
            let expr = match arg {
                None => param.default.as_ref()?.1.clone(),
                Some(syn::GenericArgument::Const(expr)) => expr.clone(),
                Some(syn::GenericArgument::Type(syn::Type::Path(syn::TypePath {
                    qself: None,
                    path,
                    ..
                }))) => syn::Expr::Path(syn::ExprPath {
                    attrs: Vec::new(),
                    qself: None,
                    path: path.clone(),
                }),
                Some(_) => return None,
            };
            Some((param.ident.unraw().to_string(), expr))
        })
        .into_list()
}

/// The type arguments of `args` (`Buf<u8, LEN>`: `u8`). An argument paired
/// with a const parameter of `generics` is a value even when it parses as a
/// type (a bare identifier), so it is not one.
fn type_argument_types(
    generics: &syn::Generics,
    args: &syn::AngleBracketedGenericArguments,
) -> Vec<Type> {
    let mut params = generics
        .params
        .iter()
        .filter(|param| !matches!(param, syn::GenericParam::Lifetime(_)));
    args.args
        .iter()
        .filter(|arg| !matches!(arg, syn::GenericArgument::Lifetime(_)))
        .filter_map(|arg| {
            let param = params.next();
            let syn::GenericArgument::Type(ty) = arg else {
                return None;
            };
            (!matches!(param, Some(syn::GenericParam::Const(_)))).then(|| ty.clone())
        })
        .into_list()
}

/// What stands for the parameters of a generic definition where it is used.
pub(super) struct Arguments {
    pub(super) names: Vec<String>,
    /// The type of each of `names`, up to the first one that is given none.
    pub(super) types: Vec<Type>,
    pub(super) consts: Vec<(String, syn::Expr)>,
}

impl Arguments {
    /// Of a use that gives `given` to the parameters `generics`. A type
    /// parameter left out takes its default (`Page<T, M = Meta>` used as
    /// `Page<User>` is `Page<User, Meta>`), which may name the parameters
    /// before it. A const argument spelled as a bare identifier (`Buf<u8, LEN>`)
    /// is no type argument. Const parameters take their argument's expression
    /// (`Buf<u8, 4>` pins `[T; N]` to 4). A default may name one too
    /// (`T = [u8; N]`), so it takes the same values.
    pub(super) fn of(
        generics: &syn::Generics,
        given: &syn::AngleBracketedGenericArguments,
    ) -> Self {
        let consts = const_argument_exprs(generics, given);
        let mut types = type_argument_types(generics, given);
        let names: Vec<String> = generics
            .type_params()
            .map(|parameter| ident_text(&parameter.ident))
            .into_list();
        for parameter in generics.type_params().skip(types.len()) {
            let Some((_, default)) = &parameter.default else {
                break;
            };
            let earlier: Vec<&Type> = types.iter().into_list();
            // Consts first (see `SchemaDef::instantiate`).
            let sized = substitute_const_type(default, &consts);
            types.push(substitute_type(&sized, &names[..earlier.len()], &earlier));
        }
        Self {
            names,
            types,
            consts,
        }
    }

    /// Whether there is something to replace, and something for all of it. A
    /// definition with neither a type nor a const argument (`Borrowed<'a>`) is its
    /// own component; a const-only one (`Matrix<3>`) is inlined with its lengths.
    pub(super) const fn is_complete(&self) -> bool {
        (!self.names.is_empty() || !self.consts.is_empty()) && self.names.len() == self.types.len()
    }
}

/// `item` as it is meant by a use without arguments: `Resp`, of `struct Resp<T =
/// User>`, is `Resp<User>`. `None` when that is `item` as it stands: it has no
/// parameters, or one without a default, and then nothing names it alone (its
/// component documents a parameter as any value).
///
/// The parameters stay declared: a `Resp<User>` inside is the type itself
/// (`generic_instances::with_definition`).
pub fn with_default_arguments(item: &syn::Item) -> Option<syn::Item> {
    let (syn::Item::Struct(syn::ItemStruct { generics, .. })
    | syn::Item::Enum(syn::ItemEnum { generics, .. })) = item
    else {
        return None;
    };
    let mut defaulted = generics
        .params
        .iter()
        .filter_map(|parameter| match parameter {
            syn::GenericParam::Type(parameter) => Some(parameter.default.is_some()),
            syn::GenericParam::Const(parameter) => Some(parameter.default.is_some()),
            syn::GenericParam::Lifetime(_) => None,
        });
    if !defaulted.next()? || !defaulted.all(|has_default| has_default) {
        return None;
    }
    let arguments = Arguments::of(
        generics,
        &syn::AngleBracketedGenericArguments {
            colon2_token: None,
            lt_token: syn::token::Lt::default(),
            args: syn::punctuated::Punctuated::new(),
            gt_token: syn::token::Gt::default(),
        },
    );
    let mut definition = SchemaDef::of(item.clone())?;
    definition.instantiate(&arguments);
    Some(match definition {
        SchemaDef::Struct(item) => syn::Item::Struct(item),
        SchemaDef::Enum(item) => syn::Item::Enum(item),
    })
}

/// Replaces a path expression naming a const parameter by the expression the
/// instantiation gives it.
struct ConstArgs<'a> {
    consts: &'a [(String, syn::Expr)],
}

impl ConstArgs<'_> {
    /// The expression given to the const parameter that `path` alone names.
    fn given(&self, path: &syn::Path) -> Option<syn::Expr> {
        let ident = path.get_ident()?.unraw();
        let given = self.consts.iter().find(|(name, _)| ident == name.as_str());
        given.map(|(_, value)| value.clone())
    }
}

impl Rewriter for ConstArgs<'_> {
    fn rewrite(&mut self, mut node: NodeMut<'_>) {
        match &mut node {
            NodeMut::Expr(expr) => {
                if let syn::Expr::Path(syn::ExprPath {
                    qself: None, path, ..
                }) = &**expr
                    && let Some(value) = self.given(path)
                {
                    **expr = value;
                    return;
                }
            }
            // A const parameter written as a generic argument (`Buf<T, N>`, parsed as
            // a type) becomes the const argument it stands for.
            NodeMut::GenericArgument(arg) => {
                if let syn::GenericArgument::Type(syn::Type::Path(syn::TypePath {
                    qself: None,
                    path,
                    ..
                })) = &**arg
                    && let Some(value) = self.given(path)
                {
                    **arg = syn::GenericArgument::Const(value);
                    return;
                }
            }
            _ => {}
        }
        walk_mut(self, node);
    }
}

/// A known schema's parsed definition.
pub(super) enum SchemaDef {
    Struct(syn::ItemStruct),
    Enum(syn::ItemEnum),
}

impl SchemaDef {
    fn of(item: syn::Item) -> Option<Self> {
        match item {
            syn::Item::Struct(item) => Some(Self::Struct(item)),
            syn::Item::Enum(item) => Some(Self::Enum(item)),
            _ => None,
        }
    }

    pub(super) const fn attrs(&self) -> &Vec<syn::Attribute> {
        match self {
            Self::Struct(item) => &item.attrs,
            Self::Enum(item) => &item.attrs,
        }
    }

    pub(super) const fn generics_mut(&mut self) -> &mut syn::Generics {
        match self {
            Self::Struct(item) => &mut item.generics,
            Self::Enum(item) => &mut item.generics,
        }
    }

    /// Every field type the definition declares (every variant's for an enum),
    /// before any substitution.
    pub(super) fn field_types(&self) -> Vec<&syn::Type> {
        match self {
            Self::Struct(item) => item.fields.iter().map(|field| &field.ty).into_list(),
            Self::Enum(item) => item
                .variants
                .iter()
                .flat_map(|variant| variant.fields.iter().map(|field| &field.ty))
                .into_list(),
        }
    }

    /// The identifiers the body writes itself, before the substitution: its
    /// field types, minus its own parameters (`type_params` and the const ones).
    pub(super) fn body_literals(&mut self, type_params: &[String]) -> BTreeSet<String> {
        let mut scope = type_params.to_vec();
        scope.extend(
            self.generics_mut()
                .const_params()
                .map(|param| param.ident.unraw().to_string()),
        );
        super::super::generic_instances::body_literals(self.field_types(), &scope)
    }

    /// Puts `arguments` in the place of the parameters, in every field (named AND
    /// tuple fields: tuple structs map to their inner / prefixItems schema; every
    /// variant's fields for an enum) and in the types its attributes name
    /// (`value_type`, `into`). Consts first: a type argument spelled like a const
    /// parameter (`Buf<N, 4>` with a user type `N`) must not be rewritten by the
    /// const.
    pub(super) fn instantiate(&mut self, arguments: &Arguments) {
        self.substitute_consts(&arguments.consts);
        let bounds = parameter_bounds(self.generics_mut());
        let types: Vec<&Type> = arguments.types.iter().into_list();
        self.substitute(&arguments.names, &types, &bounds);
    }

    /// Replace the generic parameters `params` by `concrete` in every field
    /// type and in the types the attributes name (`#[schema(value_type =
    /// Vec<T>)]`, `#[serde(into = "Wire<T>")]`) — container, variants and
    /// fields (all variants of an enum).
    pub(super) fn substitute(
        &mut self,
        params: &[String],
        concrete: &[&Type],
        bounds: &[Vec<syn::Path>],
    ) {
        self.rewrite_types(&|ty| substitute_checked(ty, params, concrete, bounds).0);
    }

    /// Apply `rewrite` to every field type and to every type the container,
    /// variant and field attributes name (`value_type`, `into`, `from`,
    /// `try_from`). The field types are rewritten first; then the attributes
    /// are rewritten container first, then every variant's, then every
    /// field's, not in source order.
    fn rewrite_types(&mut self, rewrite: &dyn Fn(&Type) -> Type) {
        let mut attrs: Vec<&mut Vec<syn::Attribute>> = Vec::new();
        let mut fields: Vec<&mut syn::Field> = Vec::new();
        match self {
            Self::Struct(item) => {
                attrs.push(&mut item.attrs);
                fields.extend(item.fields.iter_mut());
            }
            Self::Enum(item) => {
                attrs.push(&mut item.attrs);
                for variant in &mut item.variants {
                    attrs.push(&mut variant.attrs);
                    fields.extend(variant.fields.iter_mut());
                }
            }
        }
        for field in fields {
            field.ty = rewrite(&field.ty);
            attrs.push(&mut field.attrs);
        }
        for attr in attrs.into_iter().flatten() {
            if let syn::Meta::List(list) = &mut attr.meta
                && (list.path.is_ident("schema") || list.path.is_ident("serde"))
            {
                list.tokens = substitute_tokens(list.tokens.clone(), rewrite);
            }
        }
    }

    /// Replace the const parameters `consts` (see [`const_argument_exprs`]) by
    /// their argument expressions in every field type and in the types the
    /// attributes name (`#[schema(value_type = [T; N])]`), so an array length
    /// `[T; N]` becomes the literal the instantiation gives (`[T; 4]`, which
    /// pins `minItems` / `maxItems`).
    pub(super) fn substitute_consts(&mut self, consts: &[(String, syn::Expr)]) {
        if consts.is_empty() {
            return;
        }
        self.rewrite_types(&|ty| substitute_const_type(ty, consts));
    }
}

/// `ty` with the const parameters `consts` replaced by their argument
/// expressions (see [`SchemaDef::substitute_consts`]).
pub(in crate::parser) fn substitute_const_type(ty: &Type, consts: &[(String, syn::Expr)]) -> Type {
    let mut ty = ty.clone();
    ConstArgs { consts }.rewrite(NodeMut::Type(&mut ty));
    ty
}

/// The types `attrs` name through `#[schema(value_type = T)]` and the serde
/// `into` / `from` / `try_from` keys, in the order [`SchemaDef::rewrite_types`]
/// visits them (read through the same walk, nothing rewritten).
pub fn attribute_types(attrs: &[syn::Attribute]) -> Vec<Type> {
    let mut found = Vec::new();
    for attr in attrs {
        if let syn::Meta::List(list) = &attr.meta
            && (list.path.is_ident("schema") || list.path.is_ident("serde"))
        {
            collect_tokens(list.tokens.clone(), &mut found);
        }
    }
    found
}

/// The types [`substitute_tokens`] hands to its `rewrite`, in the same order
/// (the same walk, read only: no token stream is rebuilt, and only the values
/// of the typed keys are collected and parsed).
fn collect_tokens(tokens: TokenStream, found: &mut Vec<Type>) {
    let trees: Vec<TokenTree> = tokens.into_iter().into_list();
    let mut index = 0;
    while index < trees.len() {
        let key = match &trees[index] {
            TokenTree::Ident(ident) => ident.to_string(),
            TokenTree::Group(group) => {
                collect_tokens(group.stream(), found);
                index += 1;
                continue;
            }
            _ => String::new(),
        };
        let assigned =
            matches!(trees.get(index + 1), Some(TokenTree::Punct(p)) if p.as_char() == '=');
        index += 1;
        if !assigned {
            continue;
        }
        index += 1;
        let end = value_end(&trees, index);
        if matches!(key.as_str(), "value_type" | "into" | "from" | "try_from") {
            let value: TokenStream = trees[index..end].iter().cloned().collect();
            found.extend(value_type_of(&key, value));
        }
        index = end;
    }
}

/// The type the value of the typed key `key` names (see [`substitute_value`]).
fn value_type_of(key: &str, value: TokenStream) -> Option<Type> {
    if key == "value_type" {
        return syn::parse2::<Type>(value).ok();
    }
    syn::parse2::<syn::LitStr>(value)
        .ok()
        .and_then(|lit| lit.parse::<Type>().ok())
}

/// Applies `rewrite` to the types `attrs` name (see [`attribute_types`]), in
/// place: the same walk [`SchemaDef::substitute`] uses for the attributes.
pub fn rewrite_attribute_types(attrs: &mut [syn::Attribute], rewrite: &dyn Fn(&Type) -> Type) {
    for attr in attrs {
        if let syn::Meta::List(list) = &mut attr.meta
            && (list.path.is_ident("schema") || list.path.is_ident("serde"))
        {
            list.tokens = substitute_tokens(list.tokens.clone(), rewrite);
        }
    }
}

/// `tokens` of an attribute list with `rewrite` applied to the type after
/// `value_type =` and to the type string after `into =` / `from =` /
/// `try_from =` (other keys, `rename = "T"` included, are left alone).
fn substitute_tokens(tokens: TokenStream, rewrite: &dyn Fn(&Type) -> Type) -> TokenStream {
    let trees: Vec<TokenTree> = tokens.into_iter().into_list();
    let mut out = TokenStream::new();
    let mut index = 0;
    while index < trees.len() {
        let key = match &trees[index] {
            TokenTree::Ident(ident) => ident.to_string(),
            TokenTree::Group(group) => {
                let mut inner = proc_macro2::Group::new(
                    group.delimiter(),
                    substitute_tokens(group.stream(), rewrite),
                );
                inner.set_span(group.span());
                out.extend([TokenTree::Group(inner)]);
                index += 1;
                continue;
            }
            _ => String::new(),
        };
        let assigned =
            matches!(trees.get(index + 1), Some(TokenTree::Punct(p)) if p.as_char() == '=');
        out.extend(trees[index..=index].iter().cloned());
        index += 1;
        if !assigned {
            continue;
        }
        out.extend(trees[index..=index].iter().cloned());
        index += 1;
        let end = value_end(&trees, index);
        let value: TokenStream = trees[index..end].iter().cloned().collect();
        out.extend(substitute_value(&key, value, rewrite));
        index = end;
    }
    out
}

/// The index of the `,` ending the value that starts at `start` (or
/// `trees.len()`): the first comma outside every `<..>` pair, since `<` /
/// `>` are plain puncts (`HashMap<String, T>` is one value). The `>` of a
/// `->` closes nothing.
fn value_end(trees: &[TokenTree], start: usize) -> usize {
    let mut depth = 0usize;
    let mut after_dash = false;
    for (offset, tree) in trees[start..].iter().enumerate() {
        let TokenTree::Punct(punct) = tree else {
            after_dash = false;
            continue;
        };
        match punct.as_char() {
            ',' if depth == 0 => return start + offset,
            '<' => depth += 1,
            '>' if !after_dash => depth = depth.saturating_sub(1),
            _ => {}
        }
        after_dash = punct.as_char() == '-';
    }
    trees.len()
}

/// The substituted `value` of `key` (unchanged for other keys or a value
/// that is not a type / type string).
fn substitute_value(key: &str, value: TokenStream, rewrite: &dyn Fn(&Type) -> Type) -> TokenStream {
    let substituted = match key {
        "value_type" => syn::parse2::<Type>(value.clone())
            .ok()
            .map(|ty| quote::ToTokens::into_token_stream(rewrite(&ty))),
        "into" | "from" | "try_from" => syn::parse2::<syn::LitStr>(value.clone())
            .ok()
            .and_then(|lit| Some((lit.parse::<Type>().ok()?, lit.span())))
            .map(|(ty, span)| {
                let ty = rewrite(&ty);
                let text = quote::ToTokens::into_token_stream(ty).to_string();
                quote::ToTokens::into_token_stream(syn::LitStr::new(&text, span))
            }),
        _ => None,
    };
    substituted.unwrap_or(value)
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;

    /// What stands for the parameters of a definition named without arguments: every
    /// default, in its fields and in the types its attributes name. A definition
    /// that is never named so is not touched.
    #[rstest]
    #[case::types(
        "struct S<T = User, M = Vec<T>> { a: T, b: Option<M>, c: u8 }",
        Some("struct S<T = User, M = Vec<T>> { a: User, b: Option<Vec<User>>, c: u8 }")
    )]
    #[case::attributes(
        "#[serde(into = \"Wire<T>\", rename = \"T\")] struct S<T = u8>(#[schema(value_type = [T; 2])] T);",
        Some(
            "#[serde(into = \"Wire < u8 >\", rename = \"T\")] struct S<T = u8>(#[schema(value_type = [u8; 2])] u8);"
        )
    )]
    #[case::constants(
        "struct S<const N: usize = 4, T = [u8; N]> { a: T, b: Buf<N> }",
        Some("struct S<const N: usize = 4, T = [u8; N]> { a: [u8; 4], b: Buf<4> }")
    )]
    #[case::variants(
        "enum E<'a, T = &'a str> { A(T), B { b: T }, C }",
        Some("enum E<'a, T = &'a str> { A(&'a str), B { b: &'a str }, C }")
    )]
    #[case::projection(
        "struct S<T: Clone + Deref = Box<u8>> { a: T::Target }",
        Some("struct S<T: Clone + Deref = Box<u8>> { a: <Box<u8> as Deref>::Target }")
    )]
    #[case::a_type_without_a_default("struct S<T, M = u8> { a: T, b: M }", None)]
    #[case::a_constant_without_a_default("struct S<const N: usize, T = u8> { a: [T; N] }", None)]
    #[case::a_lifetime("struct S<'a> { a: &'a str }", None)]
    #[case::no_parameters("struct S { a: T }", None)]
    #[case::no_type("fn s<T>() {}", None)]
    fn a_definition_named_without_arguments(#[case] item: &str, #[case] expected: Option<&str>) {
        let text = |item: &syn::Item| quote::quote!(#item).to_string();
        let parsed = |item: &str| syn::parse_str::<syn::Item>(item).unwrap();
        let filled = with_default_arguments(&parsed(item));
        let expected = expected.map(|expected| text(&parsed(expected)));
        assert_eq!(filled.as_ref().map(text), expected);
        // Filled, it names no parameter any more.
        let again = filled.as_ref().and_then(with_default_arguments);
        assert_eq!(again.as_ref().map(text), expected);
    }

    /// The memoised facts match a fresh parse, on a miss and on a hit, and
    /// survive no epoch change.
    #[test]
    fn definition_facts_are_memoised_per_epoch() {
        let named = "#[schema(name = \"UserDto\")] struct User { id: i32 }";
        let reffed = "#[schema(ref = \"Other\")] struct Wrapped { id: i32 }";
        crate::schema_macro::file_cache::bump_epoch();
        for _ in 0..2 {
            assert_eq!(schema_name_of(named).as_deref(), Some("UserDto"));
            assert_eq!(schema_name_of(reffed), None);
            assert_eq!(ref_override_of(named), None);
            assert_eq!(ref_override_of(reffed), Some(("Other".to_owned(), false)));
            assert_eq!(ref_override_of("not rust"), None);
            // Rust, but no type.
            assert_eq!(schema_name_of("fn user() {}"), None);
            assert_eq!(ref_override_of("fn user() {}"), None);
        }
        crate::schema_macro::file_cache::bump_epoch();
        assert_eq!(schema_name_of(named).as_deref(), Some("UserDto"));
        DEF_FACTS.with(|facts| assert_eq!(facts.borrow().1.len(), 1));
    }

    /// Only the whole word followed by `=` can be the argument.
    #[rstest]
    #[case::argument("# [schema (name = \"X\")] struct S ;", "name", true)]
    #[case::no_spaces("#[schema(nullable,ref=\"X\")]struct S;", "ref", true)]
    #[case::raw("#[schema(r#name = \"X\")] struct S;", "name", true)]
    #[case::second_match("#[schema(format = \"name\", name = \"X\")] struct S;", "name", true)]
    #[case::longer_key(
        "#[serde(rename = \"X\")] #[t(table_name = 1)] struct S;",
        "name",
        false
    )]
    #[case::field(
        "#[schema(minimum = 1)] struct S { name: String, href: u8 }",
        "name",
        false
    )]
    #[case::string("#[schema(pattern = \"ref\")] struct S;", "ref", false)]
    #[case::last_word("ref", "ref", false)]
    fn arguments_a_definition_may_hold(#[case] def: &str, #[case] key: &str, #[case] may: bool) {
        assert_eq!(may_assign(def, key), may, "{def}");
    }

    /// `#[schema(name)]` is read off a struct, an enum or a union (what parses
    /// as a derive input); any other item, or text that is no item, has none.
    #[rstest]
    #[case::enumeration("#[schema(name = \"E2\")] enum E { A }", Some("E2"))]
    #[case::union("#[schema(name = \"U2\")] union U { a: u8 }", Some("U2"))]
    #[case::function("#[schema(name = \"F\")] fn f() {}", None)]
    #[case::not_an_item("#[schema(name = \"X\")]", None)]
    fn schema_names_of_items(#[case] def: &str, #[case] expected: Option<&str>) {
        assert_eq!(schema_name_of(def).as_deref(), expected, "{def}");
    }

    /// Field types and the types attributes name are substituted; other
    /// keys (`rename = "T"`, `bound`) and other attributes are not.
    #[rstest]
    #[case::value_type(
        "struct W<T> { #[schema(value_type = Vec<T>, format = \"x\")] a: Foo<T> }",
        "struct W < T > { # [schema (value_type = Vec < String > , format = \"x\")] a : Foo < String > }"
    )]
    #[case::into_from(
        "#[serde(into = \"Wire<T>\", try_from = \"Wire<T>\", rename = \"T\", rename(serialize = \"T\"))] #[derive(Clone)] struct W<T>(T);",
        "# [serde (into = \"Wire < String >\" , try_from = \"Wire < String >\" , rename = \"T\" , rename (serialize = \"T\"))] # [derive (Clone)] struct W < T > (String) ;"
    )]
    #[case::enum_variants(
        "#[serde(from = \"T\")] enum E<T> { #[serde(into = \"T\")] A(#[schema(value_type = T)] T), B { b: T } }",
        "# [serde (from = \"String\")] enum E < T > { # [serde (into = \"String\")] A (# [schema (value_type = String)] String) , B { b : String } }"
    )]
    // A comma inside `<..>` belongs to the value (`HashMap<String, T>`); a
    // `->`'s `>` closes no bracket.
    #[case::value_type_map(
        "struct W<T> { #[schema(value_type = HashMap<String, T>, format = \"x\")] a: T }",
        "struct W < T > { # [schema (value_type = HashMap < String , String > , format = \"x\")] a : String }"
    )]
    #[case::value_type_result(
        "struct W<T> { #[schema(value_type = Result<T, Vec<T>>)] a: T }",
        "struct W < T > { # [schema (value_type = Result < String , Vec < String > >)] a : String }"
    )]
    #[case::value_type_fn_arrow(
        "struct W<T> { #[schema(value_type = Pair<fn() -> u8, T>, nullable)] a: T }",
        "struct W < T > { # [schema (value_type = Pair < fn () -> u8 , String > , nullable)] a : String }"
    )]
    #[case::unparsable_values(
        "struct W<T> { #[schema(value_type = +, into = 1, flag)] #[serde(from = \"<\")] a: T }",
        "struct W < T > { # [schema (value_type = +, into = 1 , flag)] # [serde (from = \"<\")] a : String }"
    )]
    fn attribute_types_are_substituted(#[case] src: &str, #[case] expected: &str) {
        let mut def = parse_schema_def(src).unwrap();
        let concrete: Type = syn::parse_quote!(String);
        def.substitute(&["T".to_string()], &[&concrete], &[]);
        let tokens = match def {
            SchemaDef::Struct(item) => quote::ToTokens::into_token_stream(item),
            SchemaDef::Enum(item) => quote::ToTokens::into_token_stream(item),
        };
        assert_eq!(tokens.to_string(), expected);
    }

    /// Differential: the read-only `attribute_types` walk collects exactly the
    /// types (in the same order) the rewriting walk hands to its `rewrite`,
    /// malformed / unknown / nested / non-list attributes included.
    #[rstest]
    #[case::typed_keys(
        "#[schema(value_type = Vec<T>, format = \"x\")] #[serde(into = \"Wire<T>\", try_from = \"A\", from = \"B\")]"
    )]
    #[case::nested_groups(
        "#[serde(rename(serialize = \"T\"), x(value_type = Inner, into = \"In\"))]"
    )]
    #[case::map_and_arrow(
        "#[schema(value_type = HashMap<String, T>, other = Pair<fn() -> u8, T>, value_type = Result<T, Vec<T>>)]"
    )]
    #[case::malformed(
        "#[schema(value_type = +, into = 1, flag, from = \"<\", try_from = )] #[serde(= value_type, into =)]"
    )]
    #[case::raw_and_repeated("#[serde(r#from = \"A\", from = \"B\", from = \"C\")]")]
    #[case::other_attributes(
        "#[doc = \"x\"] #[derive(Clone)] #[schema] #[serde = \"x\"] #[garde(value_type = X)]"
    )]
    #[case::empty("")]
    fn attribute_types_match_the_rewriting_walk(#[case] attrs: &str) {
        let item: syn::ItemStruct = syn::parse_str(&format!("{attrs} struct S;")).unwrap();
        let recorded = std::cell::RefCell::new(Vec::new());
        let mut copy = item.attrs.clone();
        rewrite_attribute_types(&mut copy, &|ty: &Type| {
            recorded.borrow_mut().push(ty.clone());
            ty.clone()
        });
        let print = |types: &[Type]| -> Vec<String> {
            types
                .iter()
                .map(|ty| quote::ToTokens::to_token_stream(ty).to_string())
                .collect()
        };
        assert_eq!(
            print(&attribute_types(&item.attrs)),
            print(&recorded.into_inner())
        );
    }

    /// The generic parameters of `struct X{params}` and the arguments of
    /// `X{args}`.
    fn generics_and_args(
        params: &str,
        args: &str,
    ) -> (syn::Generics, syn::AngleBracketedGenericArguments) {
        let item: syn::ItemStruct = syn::parse_str(&format!("struct X{params} {{}}")).unwrap();
        let path: syn::TypePath = syn::parse_str(&format!("X{args}")).unwrap();
        let syn::PathArguments::AngleBracketed(args) =
            path.path.segments.last().unwrap().arguments.clone()
        else {
            panic!("no generic arguments");
        };
        (item.generics, args)
    }

    /// The `(parameter, argument)` pairs of `params` (a generic list) and the
    /// `args` (an argument list) as printed expressions.
    fn const_pairs(params: &str, args: &str) -> Vec<(String, String)> {
        let (generics, args) = generics_and_args(params, args);
        const_argument_exprs(&generics, &args)
            .into_iter()
            .map(|(name, expr)| (name, quote::ToTokens::to_token_stream(&expr).to_string()))
            .collect()
    }

    /// Const parameters pair with arguments by position, lifetimes skipped on
    /// both sides; a type parameter's slot or a non-value argument names
    /// nothing, and a missing argument takes the parameter's default, if any.
    #[rstest]
    #[case::positional("<'a, T, const N: usize>", "<'static, u8, 4>", &[("N", "4")])]
    #[case::no_lifetime_given("<'a, T, const N: usize>", "<u8, 4>", &[("N", "4")])]
    #[case::path_argument("<T, const N: usize>", "<u8, LEN>", &[("N", "LEN")])]
    #[case::block_argument("<T, const N: usize>", "<u8, { 2 * 2 }>", &[("N", "{ 2 * 2 }")])]
    #[case::non_value_argument("<T, const N: usize>", "<u8, [u8; 2]>", &[])]
    #[case::type_parameter_slot("<const N: usize, T>", "<4, u8>", &[("N", "4")])]
    #[case::missing_argument("<T, const N: usize>", "<u8>", &[])]
    #[case::missing_argument_takes_default("<T, const N: usize = 4>", "<u8>", &[("N", "4")])]
    #[case::given_argument_beats_default("<T, const N: usize = 4>", "<u8, 2>", &[("N", "2")])]
    #[case::default_after_type_slots(
        "<T, const N: usize, const M: usize = 3>",
        "<u8, 2>",
        &[("N", "2"), ("M", "3")]
    )]
    fn const_arguments_pair_by_position(
        #[case] params: &str,
        #[case] args: &str,
        #[case] expected: &[(&str, &str)],
    ) {
        let expected: Vec<(String, String)> = expected
            .iter()
            .map(|(name, expr)| ((*name).to_string(), (*expr).to_string()))
            .collect();
        assert_eq!(const_pairs(params, args), expected);
    }

    /// Type arguments are the ones paired with a type parameter (or with no
    /// parameter at all): a bare identifier in a const slot is not a type.
    #[rstest]
    #[case::bare_identifier_in_const_slot("<T, const N: usize>", "<u8, LEN>", &["u8"])]
    #[case::const_slot_before_type("<const N: usize, T>", "<LEN, u8>", &["u8"])]
    #[case::lifetimes_skipped("<'a, T, const N: usize>", "<'static, u8, 4>", &["u8"])]
    #[case::extra_argument_kept("<T>", "<u8, u16>", &["u8", "u16"])]
    fn type_arguments_skip_const_slots(
        #[case] params: &str,
        #[case] args: &str,
        #[case] expected: &[&str],
    ) {
        let (generics, args) = generics_and_args(params, args);
        let printed: Vec<String> = type_argument_types(&generics, &args)
            .iter()
            .map(|ty| quote::ToTokens::to_token_stream(ty).to_string())
            .collect();
        assert_eq!(printed, expected);
    }

    /// A const parameter's uses in field types (array lengths, also inside
    /// other types, of structs and of every enum variant) become its argument;
    /// other names stay.
    #[test]
    fn const_arguments_replace_array_lengths() {
        let mut def = parse_schema_def(
            "struct W<T, const N: usize> { a: [T; N], b: Vec<[u8; N]>, c: [u8; M] }",
        )
        .unwrap();
        let u8_ty: Type = syn::parse_quote!(u8);
        let four: syn::Expr = syn::parse_quote!(4);
        def.substitute(&["T".to_string()], &[&u8_ty], &[]);
        def.substitute_consts(&[("N".to_string(), four)]);
        let SchemaDef::Struct(item) = &def else {
            panic!("a struct");
        };
        let types: Vec<String> = item
            .fields
            .iter()
            .map(|field| quote::ToTokens::to_token_stream(&field.ty).to_string())
            .collect();
        assert_eq!(types, ["[u8 ; 4]", "Vec < [u8 ; 4] >", "[u8 ; M]"]);

        let mut def =
            parse_schema_def("enum E<const N: usize> { A([u8; N]), B { x: [u8; N] } }").unwrap();
        let two: syn::Expr = syn::parse_quote!(2);
        def.substitute_consts(&[("N".to_string(), two)]);
        let SchemaDef::Enum(item) = &def else {
            panic!("an enum");
        };
        let lengths: Vec<String> = item
            .variants
            .iter()
            .flat_map(|variant| variant.fields.iter())
            .map(|field| quote::ToTokens::to_token_stream(&field.ty).to_string())
            .collect();
        assert_eq!(lengths, ["[u8 ; 2]", "[u8 ; 2]"]);
    }
}
