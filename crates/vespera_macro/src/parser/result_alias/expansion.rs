//! In-place expansion of a handler's return type through the alias chain
//! (the lookup rules are in the parent module's docs).

use proc_macro2::Span;
use syn::visit_mut::VisitMut;

use super::imports::local_glob_supplies_result;
use super::inline_modules::module_items;
use super::names::AliasNames;
use super::{
    DefinitionKey, FileRef, Import, MAX_ALIAS_DEPTH, NextScope, Path, ReturnType, Scope, Type,
    alias_candidate, alias_qualifier, definition_key, find_alias, fn_module, glob_parents,
    import_kind, is_external_path, source_key,
};
use crate::{
    collector::test_scope::attrs_test_only,
    parser::schema::{
        const_argument_exprs, is_builtin_openapi_type, substitute_const_type, substitute_type,
    },
    parser::{ident_is, ident_text},
    schema_macro::type_utils::last_path_segment,
};

/// The prefix of the placeholder idents an alias body's parameters stand for
/// while the body is expanded (see [`expand_alias`]).
const PARAM_PREFIX: &str = "__vespera_alias_param_";

/// Whether the bare `Result` `ty` (in `scope`, a handler's file) may name the
/// crate's `Result` alias. A `use` naming `Result` decides: a local one may be
/// the alias, another crate's never is. Without one, a local glob
/// (`use crate::error::*;`) must supply the alias; a one-argument `Result<T>`
/// with no glob at all keeps the crate-wide lookup.
fn bare_result_may_be_alias(ty: &Type, scope: &Scope<'_>, src_dir: Option<&Path>) -> bool {
    import_kind(scope.items(), "Result").map_or_else(
        || {
            local_glob_supplies_result(scope, src_dir)
                || (type_argument_count(ty) != 2 && glob_parents(scope.items()).is_empty())
        },
        |named| named == Import::Local,
    )
}

/// Whether an alias can apply to `ty` or to a response position nested in it
/// (a tuple element, a `Result` argument or a `Json` body, as
/// [`expand_position`] walks them). `body` is whether `ty` sits in a `Json` /
/// `Form` body already; the top-level return type does not.
pub(super) fn has_alias_position(ty: &Type, body: bool) -> bool {
    if alias_candidate(ty).is_some() {
        return true;
    }
    match ty {
        Type::Tuple(tuple) => tuple
            .elems
            .iter()
            .any(|elem| has_alias_position(elem, body)),
        Type::Path(type_path) => type_path
            .path
            .segments
            .last()
            .is_some_and(|segment| nested_args_have_alias(segment, body)),
        // `(T)` and a `$t:ty` fragment are the type they wrap (see
        // `type_groups`), so an alias inside them is one of the positions.
        Type::Paren(syn::TypeParen { elem, .. }) | Type::Group(syn::TypeGroup { elem, .. }) => {
            has_alias_position(elem, body)
        }
        // An array, a slice or a reference is transparent to the schema layer
        // inside a body (`Json<[Row; 2]>`); a top-level one is not a position.
        Type::Array(syn::TypeArray { elem, .. })
        | Type::Slice(syn::TypeSlice { elem, .. })
        | Type::Reference(syn::TypeReference { elem, .. })
            if body =>
        {
            has_alias_position(elem, body)
        }
        _ => false,
    }
}

/// Calls `found` with the name of every position of `ty` an alias can apply
/// to, the ones [`expand_position`] walks when no alias applies (a superset of
/// the names it looks up: `has_alias_position` positions, nested ones too).
pub(super) fn for_each_alias_candidate(ty: &Type, found: &mut dyn FnMut(&str)) {
    fn walk(ty: &Type, body: bool, found: &mut dyn FnMut(&str)) {
        if let Some(name) = alias_candidate(ty) {
            found(&name);
        }
        match ty {
            Type::Tuple(tuple) => {
                for elem in &tuple.elems {
                    walk(elem, body, found);
                }
            }
            Type::Paren(syn::TypeParen { elem, .. }) | Type::Group(syn::TypeGroup { elem, .. }) => {
                walk(elem, body, found);
            }
            Type::Array(syn::TypeArray { elem, .. })
            | Type::Slice(syn::TypeSlice { elem, .. })
            | Type::Reference(syn::TypeReference { elem, .. })
                if body =>
            {
                walk(elem, body, found);
            }
            Type::Path(type_path) => {
                if let Some(segment) = type_path.path.segments.last()
                    && let syn::PathArguments::AngleBracketed(args) = &segment.arguments
                {
                    let count = type_argument_count_of(args);
                    let (indices, inner_body) = response_positions(&segment.ident, count, body);
                    for inner in type_arguments_at(args, &indices) {
                        walk(inner, inner_body, found);
                    }
                }
            }
            _ => {}
        }
    }
    walk(ty, false, found);
}

/// Whether one of the response positions of `segment` (see
/// [`response_positions`]) has an alias position.
fn nested_args_have_alias(segment: &syn::PathSegment, body: bool) -> bool {
    let syn::PathArguments::AngleBracketed(args) = &segment.arguments else {
        return false;
    };
    let count = type_argument_count_of(args);
    let (indices, inner_body) = response_positions(&segment.ident, count, body);
    type_arguments_at(args, &indices).any(|inner| has_alias_position(inner, inner_body))
}

/// The number of type arguments in `args` (lifetimes and const arguments are
/// not counted).
fn type_argument_count_of(args: &syn::AngleBracketedGenericArguments) -> usize {
    args.args
        .iter()
        .filter(|arg| matches!(arg, syn::GenericArgument::Type(_)))
        .count()
}

/// The type arguments of `args` at the given positions (counted among the
/// type arguments only, see [`type_argument_count_of`]).
fn type_arguments_at<'a>(
    args: &'a syn::AngleBracketedGenericArguments,
    indices: &'a [usize],
) -> impl Iterator<Item = &'a Type> + 'a {
    args.args
        .iter()
        .filter_map(|arg| match arg {
            syn::GenericArgument::Type(ty) => Some(ty),
            _ => None,
        })
        .enumerate()
        .filter_map(|(index, ty)| indices.contains(&index).then_some(ty))
}

/// Which type arguments of a path segment named `name` with `count` type
/// arguments are response positions an alias can name, and whether those
/// positions are `Json` / `Form` body positions (`body`, the caller's flag, is
/// kept for a `Result`'s arguments, which document their body the same way):
///
/// - every argument of a `Result`;
/// - the body of a `Json` or a `Form` (its first argument, the body axum
///   documents), which turns the flag on;
/// - inside a body, the value a transparent container hands on: the element of
///   `Vec` / `VecDeque` / `LinkedList` / `BinaryHeap` / `HashSet` / `BTreeSet`,
///   the payload of `Option` / `Box` / `Arc` / `Rc` / `Cow`, and the value of
///   `HashMap` / `BTreeMap` (the schema layer unwraps each one, see
///   `type_schema/conversion.rs`). These only count in a body: a top-level
///   `Vec<UserList>` is not a response, so it is left as written.
///
/// Other wrappers (`Html`, `Sse`, `Bytes`, `Response`, ...) carry no schema of
/// their own, so an alias inside them documents nothing.
fn response_positions(ident: &syn::Ident, count: usize, body: bool) -> (Vec<usize>, bool) {
    match ident_text(ident).as_str() {
        "Json" | "Form" => (vec![0], true),
        "Result" => ((0..count).collect(), body),
        "HashMap" | "BTreeMap" if body => (vec![1], true),
        "Vec" | "VecDeque" | "LinkedList" | "BinaryHeap" | "HashSet" | "BTreeSet" | "Option"
        | "Box" | "Arc" | "Rc" | "Cow"
            if body =>
        {
            (vec![0], true)
        }
        _ => (Vec::new(), body),
    }
}

/// Expand the return type of `sig` in place through the aliases found in
/// `same_file` (the handler's file) and (if given) the crate source
/// directory `src_dir`.
///
/// The top-level type is expanded, and so are the positions a response is
/// built from: the elements of a tuple, the arguments of a `Result`
/// (`Result<Created<User>, AppError>` with `type Created<T> = (StatusCode,
/// Json<T>)` documents the `Json<User>` body) and the body of a `Json`
/// (`Json<UserList>` with `type UserList = Vec<User>` documents the array).
/// Inside a body, the containers the schema unwraps (`Json<Vec<Row>>`,
/// `Json<Option<Row>>`, a map's value) are walked too; a top-level `Vec<Row>`
/// is not a response and stays as written. Request bodies are not expanded:
/// this function only sees the return type.
/// Each nested position is looked up in the scope its type is written in, so
/// the names of an alias defined in another file resolve there. The nesting is bounded by
/// [`MAX_ALIAS_DEPTH`], and an alias that is already being expanded is not
/// applied again, so a cyclic alias cannot recurse forever.
///
/// `module` is the inline module the handler is declared in (its path from the
/// outermost module; `None` or empty: the top level), known from the handler's
/// position. Without it the handler is found by name, and the first same-named
/// fn wins when two modules declare one (see [`handler_module`]).
///
/// Returns `true` when the return type changed.
pub fn expand_return_type_alias(
    sig: &mut syn::Signature,
    same_path: Option<&Path>,
    same_file: Option<&syn::File>,
    src_dir: Option<&Path>,
) -> bool {
    expand_return_type_alias_in(sig, same_path, same_file, src_dir, None)
}

/// [`expand_return_type_alias`] for a handler declared in `module` (`None`:
/// the file root).
pub fn expand_return_type_alias_in(
    sig: &mut syn::Signature,
    same_path: Option<&Path>,
    same_file: Option<&syn::File>,
    src_dir: Option<&Path>,
    module: Option<&[String]>,
) -> bool {
    let handler = ident_text(&sig.ident);
    // The handler's own type parameters name the parameter, not an alias, even
    // where the crate declares `type Item = ..` (`fn h<Item>() -> Json<Item>`):
    // they are renamed to placeholders no alias lookup matches while the type
    // is expanded, then renamed back.
    let params: Vec<syn::Ident> = sig
        .generics
        .type_params()
        .map(|param| param.ident.clone())
        .collect();
    let placeholders: Vec<syn::Ident> = (0..params.len())
        .map(|index| syn::Ident::new(&format!("{PARAM_PREFIX}generic_{index}"), Span::call_site()))
        .collect();
    let ReturnType::Type(_, ty) = &mut sig.output else {
        return false;
    };
    let before = quote::quote!(#ty).to_string();
    let handler_scope = same_file.map(|file| {
        NextScope::Ready(Scope {
            module: handler_module(&file.items, &handler, module),
            file: FileRef::Borrowed(file),
            path: same_path.map(source_key),
        })
    });
    let names = AliasNames::new(same_file, src_dir);
    rename_idents(ty, &params, &placeholders);
    expand_position(ty, handler_scope.as_ref(), src_dir, &names, 0, &[], false);
    rename_idents(ty, &placeholders, &params);
    quote::quote!(#ty).to_string() != before
}

/// The inline module the handler `handler` is declared in: `at` when that
/// module declares a non-test fn of that name, else the module [`fn_module`]
/// finds by name.
fn handler_module(items: &[syn::Item], handler: &str, at: Option<&[String]>) -> Vec<String> {
    at.filter(|path| {
        module_items(items, path).is_some_and(|inner| {
            inner.iter().any(|item| {
                matches!(item, syn::Item::Fn(function)
                    if !attrs_test_only(&function.attrs) && ident_is(&function.sig.ident, handler))
            })
        })
    })
    .map_or_else(
        || fn_module(items, handler).unwrap_or_default(),
        <[String]>::to_vec,
    )
}

/// Renames the bare type paths `from[i]` (one segment, no arguments) in `ty`
/// to `to[i]`, wherever they are written.
fn rename_idents(ty: &mut Type, from: &[syn::Ident], to: &[syn::Ident]) {
    struct Rename<'a> {
        from: &'a [syn::Ident],
        to: &'a [syn::Ident],
    }
    impl VisitMut for Rename<'_> {
        fn visit_type_path_mut(&mut self, type_path: &mut syn::TypePath) {
            let path = &mut type_path.path;
            if !self.from.is_empty()
                && type_path.qself.is_none()
                && path.leading_colon.is_none()
                && path.segments.len() == 1
                && let Some(segment) = path.segments.first_mut()
                && segment.arguments.is_empty()
                && let Some(index) = {
                    let name = ident_text(&segment.ident);
                    self.from.iter().position(|ident| ident_is(ident, &name))
                }
            {
                segment.ident = self.to[index].clone();
            }
            syn::visit_mut::visit_type_path_mut(self, type_path);
        }
    }
    Rename { from, to }.visit_type_mut(ty);
}

/// Expands `ty`, written in `scope` (`None`: no file known): through the
/// alias it names when one applies ([`expand_alias`]), else the response
/// positions nested in it (tuple elements, `Result` arguments, and inside a
/// body the transparent containers, see [`response_positions`]). `depth`
/// levels deep at most. `active` are the alias definitions being expanded
/// around `ty`. `body` is whether `ty` sits in a `Json` / `Form` body.
fn expand_position(
    ty: &mut Type,
    scope: Option<&NextScope<'_>>,
    src_dir: Option<&Path>,
    names: &AliasNames,
    depth: usize,
    active: &[DefinitionKey],
    body: bool,
) {
    if depth >= MAX_ALIAS_DEPTH {
        return;
    }
    if let Some(expanded) = expand_alias(ty, scope, src_dir, names, depth, active, body) {
        *ty = expanded;
        return;
    }
    match ty {
        Type::Tuple(tuple) => {
            for elem in &mut tuple.elems {
                expand_position(elem, scope, src_dir, names, depth + 1, active, body);
            }
        }
        Type::Paren(syn::TypeParen { elem, .. }) | Type::Group(syn::TypeGroup { elem, .. }) => {
            expand_position(elem, scope, src_dir, names, depth + 1, active, body);
        }
        // The element of an array / slice / reference inside a body is that
        // body's element (`Json<[Row; 2]>`, `Json<&[Row]>`, `Json<&Row>`); a
        // top-level one is left as written.
        Type::Array(syn::TypeArray { elem, .. })
        | Type::Slice(syn::TypeSlice { elem, .. })
        | Type::Reference(syn::TypeReference { elem, .. })
            if body =>
        {
            expand_position(elem, scope, src_dir, names, depth + 1, active, body);
        }
        Type::Path(type_path) => {
            if let Some(segment) = type_path.path.segments.last_mut()
                && let syn::PathArguments::AngleBracketed(args) = &mut segment.arguments
            {
                let count = type_argument_count_of(args);
                let (indices, inner_body) = response_positions(&segment.ident, count, body);
                let mut index = 0;
                for arg in &mut args.args {
                    if let syn::GenericArgument::Type(inner) = arg {
                        if indices.contains(&index) {
                            expand_position(
                                inner,
                                scope,
                                src_dir,
                                names,
                                depth + 1,
                                active,
                                inner_body,
                            );
                        }
                        index += 1;
                    }
                }
            }
        }
        _ => {}
    }
}

/// The number of type arguments of `ty`'s last segment (`Result<A, B>` has 2;
/// lifetimes and const arguments are not counted).
fn type_argument_count(ty: &Type) -> usize {
    last_path_segment(ty).map_or(0, |segment| match &segment.arguments {
        syn::PathArguments::AngleBracketed(args) => args
            .args
            .iter()
            .filter(|arg| matches!(arg, syn::GenericArgument::Type(_)))
            .count(),
        _ => 0,
    })
}

/// `ty` (written in `scope`) with the alias it names applied and fully
/// expanded, or `None` when no alias applies to it.
///
/// Every name is resolved where it is written, so no part is looked up in the
/// wrong module:
///
/// - the use-site arguments (`Created<User>` in `Api<Created<User>>`) are
///   expanded in `scope`, before they are substituted;
/// - the alias body is expanded in the scope the alias is defined in, while
///   its own parameters are still placeholders (`__vespera_alias_param_N`),
///   which no lookup matches;
/// - only then are the placeholders replaced by the expanded arguments. The
///   result is not expanded again, so an argument's names never meet the
///   body's scope.
///
/// The const parameters take their use-site values after the body's nested
/// aliases are expanded: `Digest<32>` for `type Digest<const N: usize> =
/// Json<[u8; N]>` gives `Json<[u8; 32]>`, so the length is documented like a
/// written one. A const parameter the use site leaves out takes its default
/// when it has one, else keeps its name.
///
/// An alias already in `active` (its body is being expanded around `ty`) is
/// not applied again: a cycle stops where it closes.
fn expand_alias(
    ty: &Type,
    scope: Option<&NextScope<'_>>,
    src_dir: Option<&Path>,
    alias_names: &AliasNames,
    depth: usize,
    active: &[DefinitionKey],
    in_body: bool,
) -> Option<Type> {
    let name = alias_candidate(ty)?;
    if name.starts_with(PARAM_PREFIX) || depth + 1 >= MAX_ALIAS_DEPTH {
        return None;
    }
    // Only a `type <name>` item or a `use .. as <name>` rename can make the
    // name an alias (see `names`): any other name is left as written before
    // a scope is built or a file is read.
    if !alias_names.may_be_alias(&name) {
        return None;
    }
    // An alias found under `src/` names its file, parsed only now that the
    // type turned out to be an alias candidate.
    let here = scope.cloned().and_then(NextScope::materialize);
    if matches!(ty, Type::Path(path) if is_external_path(&path.path, here.as_ref(), src_dir)) {
        return None;
    }
    let qualifier = alias_qualifier(ty);
    // A builtin OpenAPI name is looked up in the handler's own file only (the
    // crate-wide scan would run for every `String` / `u8` position), except
    // `Result<T>`, the error alias a crate usually declares once in its src.
    // A bare `Result<A, B>` is std's unless this file imports `Result`, or a
    // local glob may bring it in (a crate-wide `type Result<T, E>` would otherwise
    // rewrite the prelude's `Result` in every file that never names it).
    let crate_src = src_dir.filter(|_| {
        if name == "Result" {
            qualifier.is_some()
                || here.as_ref().map_or(type_argument_count(ty) != 2, |scope| {
                    bare_result_may_be_alias(ty, scope, src_dir)
                })
        } else {
            !is_builtin_openapi_type(&name)
        }
    });
    let (alias, alias_scope) = find_alias(&name, qualifier.as_ref(), here.as_ref(), crate_src, 0)?;
    let key = definition_key(&alias, &alias_scope);
    if active.contains(&key) {
        return None;
    }
    let segment = last_path_segment(ty)?;
    let no_arguments: syn::AngleBracketedGenericArguments = syn::parse_quote!(<>);
    let (mut args, consts): (Vec<Type>, Vec<(String, syn::Expr)>) = match &segment.arguments {
        syn::PathArguments::AngleBracketed(args) => (
            type_arguments(&alias.generics, args),
            const_argument_exprs(&alias.generics, args),
        ),
        // `None` (and the `Fn(..)` sugar, which never reaches a return type):
        // no argument, so a const parameter takes its default only.
        _ => (
            Vec::new(),
            const_argument_exprs(&alias.generics, &no_arguments),
        ),
    };
    let params: Vec<&syn::TypeParam> = alias.generics.type_params().collect();
    if args.len() > params.len() {
        return None;
    }
    let param_names: Vec<String> = params
        .iter()
        .map(|param| ident_text(&param.ident))
        .collect();
    let names: Vec<String> = (0..params.len())
        .map(|index| format!("{PARAM_PREFIX}{index}"))
        .collect();
    let placeholders: Vec<Type> = names
        .iter()
        .map(|name| syn::parse_str(name).ok())
        .collect::<Option<Vec<Type>>>()?;
    let placeholder_refs: Vec<&Type> = placeholders.iter().collect();
    // The use-site arguments are not inside this alias's body: they expand
    // under the caller's active set. An argument may be spliced into a `Json`
    // body by the alias (`type Page<T> = Json<T>`), and the alias's own body
    // is not known until it is expanded, so every argument is a body position
    // (only a transparent container inside one is walked further).
    for arg in &mut args {
        expand_position(arg, scope, src_dir, alias_names, depth + 1, active, true);
    }
    let mut body_active = active.to_vec();
    body_active.push(key);
    let mut values: Vec<Type> = Vec::with_capacity(params.len());
    for (index, param) in params.iter().enumerate() {
        let value = if let Some(arg) = args.get(index) {
            arg.clone()
        } else {
            // A default may name earlier parameters (`type R<T, E =
            // Wrapper<T>>`): it is written in the alias's scope, so it is
            // expanded there while those are still placeholders. Like a
            // use-site argument, it may be spliced into a `Json` body by the
            // alias, so it is a body position too.
            let default = &param.default.as_ref()?.1;
            let mut default =
                substitute_type(default, &param_names[..index], &placeholder_refs[..index]);
            expand_position(
                &mut default,
                Some(&alias_scope),
                src_dir,
                alias_names,
                depth + 1,
                &body_active,
                true,
            );
            let earlier: Vec<&Type> = values.iter().collect();
            substitute_type(&default, &names[..index], &earlier)
        };
        values.push(value);
    }
    let mut body = substitute_type(&alias.ty, &param_names, &placeholder_refs);
    expand_position(
        &mut body,
        Some(&alias_scope),
        src_dir,
        alias_names,
        depth + 1,
        &body_active,
        in_body,
    );
    // The const parameters become their values after the body's nested aliases
    // are expanded, so an alias that takes this one's `N` is substituted too.
    let body = substitute_const_type(&body, &consts);
    let concrete: Vec<&Type> = values.iter().collect();
    Some(substitute_type(&body, &names, &concrete))
}

/// The type arguments of a use site that fill the type parameters of an
/// alias with `generics` (`Page<LIMIT, User>` for `type Page<const MAX:
/// usize, T>`: `[User]`). Lifetimes are skipped on both sides and the rest
/// are paired by position, as rustc pairs them. An argument paired with a
/// const parameter is a value even when it parses as a type (a bare
/// identifier such as `LIMIT`), so it is not a type argument. This mirrors
/// `type_argument_types` in `schema/type_schema/conversion/schema_def.rs`.
fn type_arguments(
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
        .collect()
}

#[cfg(test)]
mod tests_arg_count;
