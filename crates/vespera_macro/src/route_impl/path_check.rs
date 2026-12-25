//! `#[route]` check that a `Path<T>` extractor can deserialize the route's
//! path parameters. A definite mismatch used to compile, document the
//! segments as `string`, and fail on every request (axum's `Path`
//! rejection: `500` for a wrong argument count, `400` for an unknown field).
//!
//! The app may be mounted under a parameterised prefix
//! (`Router::nest("/{tenant}", app)`), so the extractor can legitimately see
//! MORE parameters than the route's own `path` declares, never fewer. Only
//! cases that fail whatever the prefix are rejected (error spanned on the
//! `Path<..>` type; `Validated` / `ValidatedWith` / `Result<_, Rejection>`
//! / `Option` wrappers are seen through):
//! - `Path<(A, B, ..)>` with FEWER elements than the route's own parameters;
//! - `Path<scalar>` (a primitive such as `u32` / `String`) on a route with
//!   two or more own parameters;
//! - `Path<Struct>` (a named-field struct declared once in the handler's own
//!   module of the route file) with `#[serde(deny_unknown_fields)]` when one of
//!   the route's own parameters matches no field (by serde name or `alias`).
//!   Structs with a `#[serde(flatten)]` field, generics, a container
//!   `from` / `try_from`, or a container `transparent` (serde ignores
//!   `deny_unknown_fields` there) are not checked, nor are structs with a
//!   `cfg_attr(p, serde(..))` the compiler may apply (its rename or
//!   `rename_all` is not read here).
//!
//! A longer tuple, a scalar on a route with 0 / 1 own parameters, and a
//! struct field without a matching segment are accepted (a prefix may supply
//! the rest); anything else (`HashMap`, `Vec`, a type declared elsewhere) is
//! left to axum.

use std::path::Path as FsPath;

use crate::tree_walk::nested_meta;
use quote::ToTokens;
use syn::Type;

use crate::parser::schema::{
    SerdeSide, extract_deny_unknown_fields, extract_field_rename_for, extract_flatten,
    extract_rename_all_for, extract_serde_skip_flags, extract_transparent, is_primitive_type,
    rename_field, strip_raw_prefix_owned, wire_override::container_override_type,
};
use crate::parser::{extract_path_parameters, request_extractor};
use crate::schema_macro::cfg_eval::{cfg_attr_metas, statically_false};
#[cfg(test)]
use crate::schema_macro::field_attrs::field_cfgs;

mod struct_index;

/// Check every `Path<T>` / `Validated<Path<T>>` argument of `sig` against
/// the `{params}` of the `#[route(path)]` (none without a `path`). Structs
/// are looked up among the items of the handler's own (inline) module of
/// `source_file` (`inline_module`, `""` = the file's top level; `None` =
/// unknown, no struct is checked). A name declared more than once there
/// (cfg twins) is ambiguous and not checked either.
pub fn check_path_extractors(
    sig: &syn::Signature,
    route_path: Option<&str>,
    source_file: Option<&FsPath>,
    inline_module: Option<&str>,
) -> syn::Result<()> {
    // One parse of the file per content version serves every handler of it
    // (`struct_index`).
    let lookup = |name: &str| struct_index::struct_in_file(source_file?, inline_module?, name);
    check_with_lookup(sig, route_path, lookup)
}

/// The only struct named `name` among the items of the inline module
/// `scope` (`a::b`, `""` = `items` themselves): the rule `struct_index` keeps
/// the answers of, and its test oracle.
#[cfg(test)]
fn struct_in_module(items: Vec<syn::Item>, scope: &str, name: &str) -> Option<syn::ItemStruct> {
    let mut items = items;
    for segment in scope.split("::").filter(|segment| !segment.is_empty()) {
        let mut modules = items.into_iter().filter_map(|item| match item {
            syn::Item::Mod(module) if syn::ext::IdentExt::unraw(&module.ident) == segment => {
                module.content.map(|(_, items)| items)
            }
            _ => None,
        });
        items = modules.next()?;
        if modules.next().is_some() {
            return None;
        }
    }
    let mut structs = items.into_iter().filter_map(|item| match item {
        syn::Item::Struct(item) if same_ident(&item.ident, name) => Some(item),
        _ => None,
    });
    let found = structs.next()?;
    // A `#[cfg]`-gated struct may be the one a cfg-off build does not define:
    // the name then means whatever else it resolves to (a `use`), so the
    // fields are unknown and the check is skipped. A `cfg_attr(p, cfg(q))`
    // gates it the same way (`field_cfgs` yields its `cfg(q)`).
    let gated = !field_cfgs(&found.attrs).is_empty();
    (!gated && structs.next().is_none()).then_some(found)
}

/// Whether `ident` spells `name`, both unraw'd (`r#Ids` is `Ids`): a raw
/// declaration and a plain use of one identifier name the same item.
fn same_ident(ident: &syn::Ident, name: &str) -> bool {
    syn::ext::IdentExt::unraw(ident) == name.trim_start_matches("r#")
}

pub(super) fn check_with_lookup(
    sig: &syn::Signature,
    route_path: Option<&str>,
    lookup: impl Fn(&str) -> Option<syn::ItemStruct>,
) -> syn::Result<()> {
    // A handler type parameter is not the struct of the same name in the
    // module (`fn h<Ids: DeserializeOwned>(Path(p): Path<Ids>)`), so it is
    // never looked up.
    let lookup = |name: &str| {
        let is_type_param = sig
            .generics
            .type_params()
            .any(|param| same_ident(&param.ident, name));
        if is_type_param { None } else { lookup(name) }
    };
    for input in &sig.inputs {
        let syn::FnArg::Typed(pat_type) = input else {
            continue;
        };
        let ty = request_extractor(&pat_type.ty);
        // axum's `Option<Path<T>>` is `None` only when the route has no path
        // parameters at all; a mismatch is still a rejection.
        let ty = unwrap_extractor(ty, "Option").map_or(ty, request_extractor);
        let Some(inner) = unwrap_extractor(ty, "Path") else {
            continue;
        };
        let params = extract_path_parameters(route_path.unwrap_or(""));
        let route_path =
            route_path.map_or_else(|| "without `path`".to_string(), |path| format!("`{path}`"));
        if let Some(message) = mismatch(inner, &params, &route_path, &lookup) {
            return Err(syn::Error::new_spanned(ty, message));
        }
    }
    Ok(())
}

/// The first type argument of `ty` when its last path segment is `name`.
fn unwrap_extractor<'a>(ty: &'a Type, name: &str) -> Option<&'a Type> {
    let Type::Path(type_path) = ty else {
        return None;
    };
    let segment = type_path.path.segments.last()?;
    if segment.ident != name {
        return None;
    }
    let syn::PathArguments::AngleBracketed(args) = &segment.arguments else {
        return None;
    };
    match args.args.first()? {
        syn::GenericArgument::Type(inner) => Some(inner),
        _ => None,
    }
}

fn mismatch(
    inner: &Type,
    params: &[String],
    route_path: &str,
    lookup: &impl Fn(&str) -> Option<syn::ItemStruct>,
) -> Option<String> {
    let extracts = |count: usize| {
        let noun = if count == 1 { "" } else { "s" };
        let route_noun = if params.len() == 1 { "" } else { "s" };
        format!(
            "route {route_path} has {} path parameter{route_noun} but `Path<{}>` extracts {count} value{noun}",
            params.len(),
            type_display(inner),
        )
    };
    match inner {
        // `Path<()>` deserializes as a unit (axum ignores the parameters).
        Type::Tuple(tuple) => (!tuple.elems.is_empty() && tuple.elems.len() < params.len())
            .then(|| extracts(tuple.elems.len())),
        Type::Paren(paren) => mismatch(&paren.elem, params, route_path, lookup),
        _ if is_primitive_type(inner) => (params.len() >= 2).then(|| extracts(1)),
        Type::Path(type_path)
            if type_path.qself.is_none() && type_path.path.segments.len() == 1 =>
        {
            let segment = &type_path.path.segments[0];
            if !segment.arguments.is_empty() {
                return None;
            }
            let item = lookup(&segment.ident.to_string())?;
            struct_mismatch(&item, inner, params, route_path)
        }
        _ => None,
    }
}

fn struct_mismatch(
    item: &syn::ItemStruct,
    inner: &Type,
    params: &[String],
    route_path: &str,
) -> Option<String> {
    let syn::Fields::Named(fields) = &item.fields else {
        return None;
    };
    // A container `from` / `try_from` makes serde's derived impl deserialize
    // another type and convert it, so this struct's own `deny_unknown_fields`
    // never runs (and its fields are never read). `container_override_type`
    // also returns a `#[schema(value_type)]` override: treating that as a
    // serde override only skips the check, which is the safe direction. A
    // container `transparent` deserializes its one field and ignores
    // `deny_unknown_fields`, so an unmatched segment is not a failure either.
    // A `cfg_attr(p, serde(..))` the compiler may apply (`p` not statically
    // false) can carry a rename, a `rename_all` or `deny_unknown_fields` that
    // the readers here do not see (R54-MR3-L1): the check is undecided, so it
    // is skipped rather than decided on the bare attributes.
    if !extract_deny_unknown_fields(&item.attrs)
        || container_override_type(&item.attrs, SerdeSide::Deserialize).is_some()
        || extract_transparent(&item.attrs)
        || !item.generics.params.is_empty()
        || maybe_serde_cfg_attr(&item.attrs)
        || fields
            .named
            .iter()
            .any(|f| extract_flatten(&f.attrs) || maybe_serde_cfg_attr(&f.attrs))
    {
        return None;
    }
    let rename_all = extract_rename_all_for(&item.attrs, SerdeSide::Deserialize);
    let mut matched = vec![false; params.len()];
    for field in &fields.named {
        let skip = extract_serde_skip_flags(&field.attrs);
        if skip.skip || skip.skip_deserializing {
            continue;
        }
        let names = field_wire_names(field, rename_all.as_deref());
        for (seen, param) in matched.iter_mut().zip(params) {
            *seen |= names.contains(param);
        }
    }
    if let Some((param, _)) = params.iter().zip(&matched).find(|(_, seen)| !**seen) {
        return Some(format!(
            "route {route_path} has the path parameter `{{{param}}}`, but `Path<{}>` has no field for it and denies unknown fields",
            type_display(inner),
        ));
    }
    None
}

/// Whether `attrs` carry a `cfg_attr(p, serde(..))` the compiler may apply
/// (`p` not statically false): its serde items are not read by the attribute
/// readers, so the struct's check is undecided (see [`struct_mismatch`]).
fn maybe_serde_cfg_attr(attrs: &[syn::Attribute]) -> bool {
    cfg_attr_metas(attrs)
        .iter()
        .any(|(predicate, meta)| meta.path().is_ident("serde") && !statically_false(predicate))
}

/// The names serde reads a field from: its (deserialize-side) wire name
/// first, then every `alias`.
fn field_wire_names(field: &syn::Field, rename_all: Option<&str>) -> Vec<String> {
    let primary =
        extract_field_rename_for(&field.attrs, SerdeSide::Deserialize).unwrap_or_else(|| {
            let rust_name = field.ident.as_ref().map_or_else(String::new, |ident| {
                strip_raw_prefix_owned(ident.to_string())
            });
            rename_field(&rust_name, rename_all)
        });
    let mut names = vec![primary];
    for attr in field
        .attrs
        .iter()
        .filter(|attr| attr.path().is_ident("serde"))
    {
        let _ = nested_meta(attr, &mut |meta| {
            if meta.path.is_ident("alias") {
                names.push(meta.value()?.parse::<syn::LitStr>()?.value());
            } else if meta.input.peek(syn::Token![=]) {
                meta.value()?.parse::<syn::Expr>()?;
            } else if meta.input.peek(syn::token::Paren) {
                meta.input.parse::<proc_macro2::Group>()?;
            }
            Ok(())
        });
    }
    names
}

/// `quote` spacing (`(u32 , String)`) tidied for a diagnostic.
fn type_display(ty: &Type) -> String {
    ty.to_token_stream()
        .to_string()
        .replace(" ,", ",")
        .replace("( ", "(")
        .replace(" )", ")")
        .replace(" :: ", "::")
        .replace(":: ", "::")
        .replace(" < ", "<")
        .replace("< ", "<")
        .replace(" <", "<")
        .replace(" >", ">")
        .replace("& ", "&")
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;

    #[rstest]
    #[case::cfg(r#"#[cfg(feature = "legacy")]"#)]
    #[case::cfg_attr_statically_false("#[cfg_attr(all(), cfg(any()))]")]
    #[case::cfg_attr_unknown("#[cfg_attr(unix, cfg(all()))]")]
    fn cfg_gated_struct_is_not_taken_as_the_definition(#[case] attr: &str) {
        let source = format!("{attr} pub struct Params {{ id: u32 }}");
        let gated = syn::parse_file(&source).unwrap().items;
        assert!(struct_in_module(gated, "", "Params").is_none());
        assert_eq!(indexed(&source, "", "Params"), None);
    }

    /// [`struct_index::struct_in_file`] of `source` written to a file that
    /// spells `deny_unknown_fields`, as tokens.
    fn indexed(source: &str, scope: &str, name: &str) -> Option<String> {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("route.rs");
        std::fs::write(&file, format!("{source}\n// deny_unknown_fields")).unwrap();
        crate::schema_macro::file_cache::bump_epoch();
        struct_index::struct_in_file(&file, scope, name)
            .map(|item| quote::quote!(#item).to_string())
    }

    #[test]
    fn ungated_struct_is_taken_as_the_definition() {
        let plain = syn::parse_file("pub struct Params { id: u32 }")
            .unwrap()
            .items;
        assert!(struct_in_module(plain, "", "Params").is_some());
    }

    /// A file that never spells `deny_unknown_fields` has no struct the check
    /// can reject, so it is not parsed for one.
    #[test]
    fn a_file_without_a_strict_struct_is_not_indexed() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("route.rs");
        std::fs::write(&file, "pub struct Params { id: u32 }").unwrap();
        crate::schema_macro::file_cache::bump_epoch();
        assert!(struct_index::struct_in_file(&file, "", "Params").is_none());
    }

    #[rstest]
    #[case::raw_declaration("pub struct r#Params { id: u32 }", "Params")]
    #[case::raw_lookup("pub struct Params { id: u32 }", "r#Params")]
    fn raw_and_plain_idents_name_the_same_struct(#[case] source: &str, #[case] name: &str) {
        let items = syn::parse_file(source).unwrap().items;
        let found = struct_in_module(items, "", name).map(|item| quote::quote!(#item).to_string());
        assert!(found.is_some());
        assert_eq!(indexed(source, "", name), found);
    }

    /// A raw handler type parameter (`<r#Strict>`) shadows the struct named
    /// `Strict` just as a plain one does.
    #[test]
    fn raw_handler_type_parameter_shadows_the_struct_of_its_plain_name() {
        let sig: syn::Signature =
            syn::parse_str("async fn h<r#Strict: Send>(p: Path<Strict>)").unwrap();
        assert_eq!(
            check_with_lookup(&sig, Some("/{org}/{id}"), lookup).map_err(|e| e.to_string()),
            Ok(())
        );
    }

    const STRUCTS: &str = r#"
        struct Ids { org: String, id: u32 }
        struct Renamed { #[serde(rename = "userId")] user_id: u32 }
        #[serde(rename_all = "camelCase")]
        struct Camel { user_id: u32 }
        #[serde(deny_unknown_fields)]
        struct StrictAliased {
            #[serde(alias = "uid", default = "f")] id: u32,
            #[serde(rename(deserialize = "organization"), alias = "o")] org: String,
            #[serde(default)] page: u32,
        }
        #[serde(deny_unknown_fields)]
        struct StrictTuple(u32);
        #[serde(deny_unknown_fields)]
        struct StrictSkip { id: u32, #[serde(skip)] x: u8 }
        #[serde(transparent, deny_unknown_fields)]
        struct StrictTransparent { id: u32 }
        #[serde(deny_unknown_fields)]
        struct StrictFlat { #[serde(flatten)] rest: Ids }
        #[serde(deny_unknown_fields)]
        struct Strict { id: u32 }
        #[serde(deny_unknown_fields, rename_all = "camelCase")]
        struct StrictCamel { user_id: u32 }
        #[serde(deny_unknown_fields)]
        struct StrictGeneric<T> { id: T }
        struct RawIds { org: String, id: u32 }
        #[serde(deny_unknown_fields, from = "RawIds")]
        struct StrictFrom { org: String }
        #[serde(deny_unknown_fields, try_from = "RawIds")]
        struct StrictTryFrom { org: String }
        #[serde(deny_unknown_fields)]
        struct StrictCfgRename { #[cfg_attr(unix, serde(rename = "userId"))] user_id: u32 }
        #[serde(deny_unknown_fields)]
        #[cfg_attr(unix, serde(rename_all = "camelCase"))]
        struct StrictCfgCamel { user_id: u32 }
        #[serde(deny_unknown_fields)]
        struct StrictCfgOff { #[cfg_attr(any(), serde(rename = "userId"))] user_id: u32 }
    "#;

    fn lookup(name: &str) -> Option<syn::ItemStruct> {
        let file: syn::File = syn::parse_str(STRUCTS).unwrap();
        file.items.into_iter().find_map(|item| match item {
            syn::Item::Struct(s) if s.ident == name => Some(s),
            _ => None,
        })
    }

    fn check(path: Option<&str>, arg: &str) -> Result<(), String> {
        let sig: syn::Signature = syn::parse_str(&format!("async fn h({arg})")).unwrap();
        check_with_lookup(&sig, path, lookup).map_err(|e| e.to_string())
    }

    #[rstest]
    #[case::scalar_one(Some("/{id}"), "Path(id): Path<u32>")]
    #[case::qualified(Some("/{id}"), "p: axum::extract::Path<String>")]
    #[case::tuple_exact(Some("/{a}/{b}"), "Path((a, b)): Path<(String, u32)>")]
    #[case::one_tuple(Some("/{a}"), "p: Path<(u32,)>")]
    // `Path<()>` deserializes as a unit whatever the parameters.
    #[case::unit(Some("/{id}"), "_p: Path<()>")]
    #[case::validated_tuple(Some("/{a}/{b}"), "p: Validated<Path<(String, u32)>>")]
    #[case::axum_07(Some("/:a/{*b}"), "p: Path<(String, String)>")]
    #[case::map(Some("/{a}/{b}"), "p: Path<HashMap<String, String>>")]
    #[case::vec(Some("/{a}/{b}"), "p: Path<Vec<(String, String)>>")]
    #[case::unknown_type(Some("/{a}/{b}"), "p: Path<Elsewhere>")]
    #[case::qualified_struct(Some("/{a}"), "p: Path<other::Ids>")]
    // A nest prefix (`/{tenant}`) may supply MORE parameters than the
    // route's own path declares.
    #[case::tuple_longer_nest_prefix(Some("/{id}"), "Path((t, id)): Path<(String, u32)>")]
    #[case::tuple_without_path(None, "p: Path<(String,)>")]
    #[case::scalar_without_path(None, "p: Path<String>")]
    #[case::struct_exact(Some("/{org}/{id}"), "p: Path<Ids>")]
    #[case::struct_extra_param(Some("/{org}/{id}/{x}"), "p: Path<Ids>")]
    #[case::struct_field_from_prefix(Some("/{id}"), "p: Path<Ids>")]
    #[case::struct_renamed(Some("/{userId}"), "p: Path<Renamed>")]
    #[case::struct_rename_all_mismatch_lenient(Some("/{user_id}"), "p: Path<Camel>")]
    #[case::strict_exact(Some("/{id}"), "p: Path<Strict>")]
    #[case::strict_field_from_prefix(None, "p: Path<Strict>")]
    #[case::strict_alias(Some("/{uid}/{o}"), "p: Path<StrictAliased>")]
    #[case::strict_rename_all(Some("/{userId}"), "p: Path<StrictCamel>")]
    #[case::strict_flatten(Some("/{x}"), "p: Path<StrictFlat>")]
    #[case::strict_generic(Some("/{x}"), "p: Path<StrictGeneric<u32>>")]
    #[case::strict_generic_inferred(Some("/{x}"), "p: Path<StrictGeneric>")]
    #[case::strict_tuple_struct(Some("/{x}"), "p: Path<StrictTuple>")]
    #[case::strict_transparent(Some("/{x}"), "p: Path<StrictTransparent>")]
    #[case::paren_tuple(Some("/{a}/{b}"), "p: Path<((u32, u32))>")]
    #[case::lifetime_argument(Some("/{a}/{b}"), "p: Path<'static>")]
    #[case::receiver(Some("/{a}/{b}"), "&self, p: Path<(u32, u32)>")]
    #[case::reference_arg(Some("/{a}/{b}"), "r: &str, p: Path<(u32, u32)>")]
    #[case::bare_path_type(Some("/{a}/{b}"), "p: Path")]
    #[case::option_tuple_exact(Some("/{a}/{b}"), "p: Option<Path<(String, u32)>>")]
    #[case::option_of_other(Some("/{a}/{b}"), "p: Option<Query<u32>>")]
    // serde's `from` / `try_from` deserializes another type: `deny_unknown_fields`
    // on this struct is never applied, so the unmatched `{id}` is fine.
    #[case::strict_from(Some("/{org}/{id}"), "p: Path<StrictFrom>")]
    #[case::strict_try_from(Some("/{org}/{id}"), "p: Path<StrictTryFrom>")]
    // A `cfg_attr(unix, serde(rename / rename_all))` may be live: the wire
    // name is unknown, so the unmatched `{userId}` is not reported.
    #[case::strict_cfg_attr_rename(Some("/{userId}"), "p: Path<StrictCfgRename>")]
    #[case::strict_cfg_attr_rename_all(Some("/{userId}"), "p: Path<StrictCfgCamel>")]
    #[case::no_path_extractor(None, "Json(b): Json<(u32, u32)>")]
    fn accepted(#[case] path: Option<&str>, #[case] arg: &str) {
        assert_eq!(check(path, arg), Ok(()));
    }

    /// A handler type parameter named like a struct of the module is that
    /// parameter, not the struct: its `Path<T>` is left to axum. The same
    /// struct named outside the generic list is still checked.
    #[test]
    fn handler_type_parameter_shadows_the_struct_of_its_name() {
        let check_sig = |sig: &str| {
            let sig: syn::Signature = syn::parse_str(sig).unwrap();
            check_with_lookup(&sig, Some("/{org}/{id}"), lookup).map_err(|e| e.to_string())
        };
        assert_eq!(
            check_sig("async fn h<Strict: Send>(p: Path<Strict>)"),
            Ok(())
        );
        assert!(check_sig("async fn h(p: Path<Strict>)").is_err());
    }

    #[rstest]
    #[case::tuple_short(
        Some("/a/{x}/{y}/{z}"),
        "Path(p): Path<(A, B)>",
        "route `/a/{x}/{y}/{z}` has 3 path parameters but `Path<(A, B)>` extracts 2 values"
    )]
    #[case::validated_tuple(
        Some("/{x}/{y}"),
        "p: Validated<Path<(u32,)>>",
        "route `/{x}/{y}` has 2 path parameters but `Path<(u32,)>` extracts 1 value"
    )]
    #[case::scalar_two(
        Some("/{a}/{b}"),
        "p: axum::extract::Path<u32>",
        "route `/{a}/{b}` has 2 path parameters but `Path<u32>` extracts 1 value"
    )]
    #[case::strict_rename_all_mismatch(
        Some("/{user_id}"),
        "p: Path<StrictCamel>",
        "route `/{user_id}` has the path parameter `{user_id}`, but `Path<StrictCamel>` has no field for it and denies unknown fields"
    )]
    #[case::strict_skipped_field(
        Some("/{id}/{x}"),
        "p: Path<StrictSkip>",
        "route `/{id}/{x}` has the path parameter `{x}`, but `Path<StrictSkip>` has no field for it and denies unknown fields"
    )]
    #[case::paren_tuple_short(
        Some("/{a}/{b}/{c}"),
        "p: Path<((u32, u32))>",
        "route `/{a}/{b}/{c}` has 3 path parameters but `Path<(u32, u32)>` extracts 2 values"
    )]
    #[case::strict_extra(
        Some("/{id}/{x}"),
        "p: Path<Strict>",
        "route `/{id}/{x}` has the path parameter `{x}`, but `Path<Strict>` has no field for it and denies unknown fields"
    )]
    #[case::result_tuple_short(
        Some("/{x}/{y}"),
        "p: Result<Path<(u32,)>, PathRejection>",
        "route `/{x}/{y}` has 2 path parameters but `Path<(u32,)>` extracts 1 value"
    )]
    #[case::validated_with_tuple_short(
        Some("/{x}/{y}"),
        "p: ValidatedWith<Ctx, Path<(u32,)>>",
        "route `/{x}/{y}` has 2 path parameters but `Path<(u32,)>` extracts 1 value"
    )]
    #[case::option_tuple_short(
        Some("/{x}/{y}"),
        "p: Option<Path<(u32,)>>",
        "route `/{x}/{y}` has 2 path parameters but `Path<(u32,)>` extracts 1 value"
    )]
    #[case::option_strict_extra(
        Some("/{id}/{x}"),
        "p: Option<Validated<Path<Strict>>>",
        "route `/{id}/{x}` has the path parameter `{x}`, but `Path<Strict>` has no field for it and denies unknown fields"
    )]
    // `cfg_attr(any(), ..)` is never applied, so the plain field name stays.
    #[case::strict_cfg_attr_statically_off(
        Some("/{userId}"),
        "p: Path<StrictCfgOff>",
        "route `/{userId}` has the path parameter `{userId}`, but `Path<StrictCfgOff>` has no field for it and denies unknown fields"
    )]
    fn rejected(#[case] path: Option<&str>, #[case] arg: &str, #[case] message: &str) {
        assert_eq!(check(path, arg), Err(message.to_string()));
    }

    #[test]
    fn structs_are_looked_up_in_the_route_source_file() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("route.rs");
        std::fs::write(
            &file,
            "#[serde(deny_unknown_fields)] struct Strict { id: u32 }",
        )
        .unwrap();
        let sig: syn::Signature = syn::parse_str("async fn h(p: Path<Strict>)").unwrap();
        let err = check_path_extractors(&sig, Some("/{id}/{x}"), Some(&file), Some(""))
            .unwrap_err()
            .to_string();
        assert!(err.contains("has the path parameter `{x}`"), "{err}");
        assert!(check_path_extractors(&sig, Some("/{id}"), Some(&file), Some("")).is_ok());
        // Unknown in the file / no source file / unknown module: not checked.
        let other: syn::Signature = syn::parse_str("async fn h(p: Path<Other>)").unwrap();
        assert!(check_path_extractors(&other, Some("/{id}/{x}"), Some(&file), Some("")).is_ok());
        assert!(check_path_extractors(&sig, Some("/{id}/{x}"), None, Some("")).is_ok());
        assert!(check_path_extractors(&sig, Some("/{id}/{x}"), Some(&file), None).is_ok());
    }

    const SCOPED: &str = r"
        #[serde(deny_unknown_fields)] struct Params { id: u32 }
        #[cfg(unix)] #[serde(deny_unknown_fields)] struct Twin { id: u32 }
        #[cfg(not(unix))] #[serde(deny_unknown_fields)] struct Twin { id: u32, slug: String }
        mod v2 {
            #[serde(deny_unknown_fields)] struct Params { id: u32, slug: String }
            mod r#inner { #[serde(deny_unknown_fields)] struct Params { id: u32 } }
        }
        #[cfg(unix)] mod dup { struct Params { id: u32 } }
        #[cfg(not(unix))] mod dup { struct Params { id: u32 } }
        mod outline;
    ";

    /// The struct is resolved in the handler's own inline module; a name
    /// declared twice (cfg twins) or a module that is not inline is not
    /// checked.
    #[rstest]
    #[case::top_level("", "Params", Some("Params { id : u32 }"))]
    #[case::inline_module("v2", "Params", Some("Params { id : u32 , slug"))]
    #[case::nested_raw_module("v2::inner", "Params", Some("Params { id : u32 }"))]
    #[case::not_in_module("v2", "Twin", None)]
    #[case::cfg_twins("", "Twin", None)]
    #[case::duplicate_module("dup", "Params", None)]
    #[case::outline_module("outline", "Params", None)]
    #[case::missing_module("nope", "Params", None)]
    fn structs_resolve_in_the_handler_module(
        #[case] scope: &str,
        #[case] name: &str,
        #[case] expected: Option<&str>,
    ) {
        let file: syn::File = syn::parse_str(SCOPED).unwrap();
        let found =
            struct_in_module(file.items, scope, name).map(|item| quote::quote!(#item).to_string());
        assert_eq!(
            indexed(SCOPED, scope, name),
            found,
            "the cached index agrees"
        );
        match expected {
            Some(fields) => assert!(
                found.as_deref().is_some_and(|s| s.contains(fields)),
                "{found:?}"
            ),
            None => assert_eq!(found, None),
        }
    }

    /// A handler in `mod v2` extracting `v2::Params` is not checked against
    /// the top-level `Params` (false compile error).
    #[test]
    fn inline_module_struct_shadows_the_top_level_one() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("route.rs");
        std::fs::write(&file, SCOPED).unwrap();
        let sig: syn::Signature = syn::parse_str("async fn get(p: Path<Params>)").unwrap();
        assert!(check_path_extractors(&sig, Some("/{id}/{slug}"), Some(&file), Some("v2")).is_ok());
        assert!(check_path_extractors(&sig, Some("/{id}/{slug}"), Some(&file), Some("")).is_err());
        let twin: syn::Signature = syn::parse_str("async fn get(p: Path<Twin>)").unwrap();
        assert!(check_path_extractors(&twin, Some("/{id}/{slug}"), Some(&file), Some("")).is_ok());
    }
}
