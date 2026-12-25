//! The resolution check of a storage-fallback `explicit` adapter (R23-SM3-02,
//! R24-SM3-01/02): a name the DTO's own module resolves differently from the
//! call site (or not at all) is refused, because the proxy copies it into the
//! call-site module.

use crate::gather::Gather as _;
use syn::parse::Parser;
use syn::punctuated::Punctuated;

use crate::schema_macro::cfg_eval::{Predicate, statically_active, statically_false};
use crate::schema_macro::module_scope::{
    Namespace, Resolved, readable_from, resolve_name, resolve_value_name,
};
use crate::schema_macro::transformation::serde_path_namespace;
use crate::schema_macro::type_utils::is_std_resolved;
use crate::tree_walk::{Node, Reader, walk};

use super::adapter_ref::cfg_attr_items;

/// Whether a name the copied text uses is one the call site cannot resolve, judged
/// in the namespace the name is used in (a fn or const is a value, a module or
/// type a type).
type Judge<'a> = &'a dyn Fn(&str, Namespace) -> bool;

/// [`resolve_name`] or [`resolve_value_name`], by the namespace `ns` the judged
/// name is used in (R82-SM4-M1).
fn resolve_in(segments: &[String], module: &[String], ns: Namespace) -> Resolved {
    match ns {
        Namespace::Type => resolve_name(segments, module),
        Namespace::Value => resolve_value_name(segments, module),
    }
}

/// Walks a DTO's field types for the first single-name type `unresolved`
/// accepts.
struct Types<'a> {
    unresolved: Judge<'a>,
    found: Option<String>,
}

impl Types<'_> {
    /// Judges the root of `path`: a single name is the item itself, a
    /// multi-segment one (`enums::Status`) names a module the call site must
    /// resolve too (R25-SM3-02). A crate the compiler links is no module of
    /// the DTO's file, so its root is not judged. A `self` / `super` root
    /// names the DTO's module, which the call site never has, so it is refused
    /// whatever the DTO's module resolves (as `path_is_unresolved` does).
    /// Only the first `len` segments are the path judged (fewer for the
    /// trait path of a qualified-self type). `ns` is the namespace of that
    /// path's last judged segment: a root that is also the last segment takes
    /// it, a multi-segment path's root names a module or type (R82-SM4-M1).
    fn judge(&mut self, path: &syn::Path, len: usize, ns: Namespace) {
        if self.found.is_none()
            && let Some(root) = path.segments.first().filter(|_| len > 0)
        {
            // Shown as written (`r#type`), judged unraw like every scope lookup.
            let shown = root.ident.to_string();
            let name = crate::parser::strip_raw_prefix_owned(shown.clone());
            let judged = len == 1 || !crate::schema_macro::file_lookup::is_extern_crate(&name);
            let relative = matches!(name.as_str(), "self" | "super");
            let root_ns = if len == 1 { ns } else { Namespace::Type };
            if judged && (relative || (self.unresolved)(&name, root_ns)) {
                self.found = Some(shown);
            }
        }
    }
}

impl Types<'_> {
    /// Judges a single name in type position. It may also be a const generic
    /// argument (`Digest<HASH_LEN>`), a value: it is refused only when neither
    /// namespace leaves it resolved to the same item at the call site and in
    /// the DTO's module (R95-SM4-2; `Judge` answers "differs or unknown").
    fn judge_single(&mut self, path: &syn::Path) {
        if self.found.is_none()
            && let Some(root) = path.segments.first()
        {
            let shown = root.ident.to_string();
            let name = crate::parser::strip_raw_prefix_owned(shown.clone());
            let relative = matches!(name.as_str(), "self" | "super");
            let unresolved = self.unresolved;
            if relative
                || (unresolved(&name, Namespace::Type) && unresolved(&name, Namespace::Value))
            {
                self.found = Some(shown);
            }
        }
    }
}

impl Reader<'_> for Types<'_> {
    fn read(&mut self, node: Node<'_>) {
        match node {
            // A qualified-self path `<T as keys::Trait>::Out` names its trait path
            // (the first `position` segments) the call site must resolve too; the
            // self type `T` stands below it.
            Node::Type(syn::Type::Path(ty)) => {
                let len = ty
                    .qself
                    .as_ref()
                    .map_or(ty.path.segments.len(), |qself| qself.position);
                if ty.qself.is_none() && len == 1 {
                    self.judge_single(&ty.path);
                } else {
                    self.judge(&ty.path, len, Namespace::Type);
                }
            }
            // A const expression (an array length `[u8; HASH_LEN]`, a const generic
            // argument `Digest<{ HASH_LEN }>`) names a value the call site must resolve
            // too, judged by its root like a type path (R34-SM4-L1, value namespace
            // R82-SM4-M1).
            // A qualified-self expression path (`<Hash as keys::Sized>::LEN`) names its
            // trait path the same way a qualified type path does (R71-SM4-L2).
            Node::ExprPath(expr) => {
                let (len, ns) = expr.qself.as_ref().map_or_else(
                    || (expr.path.segments.len(), Namespace::Value),
                    |qself| (qself.position, Namespace::Type),
                );
                self.judge(&expr.path, len, ns);
            }
            // A trait named in a bound (`dyn Lookup`, `Iterator<Item: Lookup>`,
            // `impl Lookup`) is a path the call site must resolve too, and no type
            // (R58-SM4-L1).
            Node::TraitBound(bound) => {
                self.judge(&bound.path, bound.path.segments.len(), Namespace::Type);
            }
            _ => {}
        }
        walk(self, node);
    }
}

/// The `Meta` items of a comma-separated list (`tokens` of a `serde(..)`).
fn metas(tokens: proc_macro2::TokenStream) -> Vec<syn::Meta> {
    Punctuated::<syn::Meta, syn::Token![,]>::parse_terminated
        .parse2(tokens)
        .map(|items| items.into_iter().into_list())
        .unwrap_or_default()
}

/// The `serde(..)` items of `attrs`: a plain `serde(..)` and the ones a
/// `cfg_attr(predicate, serde(..))` adds whose predicate `keep_cfg` accepts.
/// The container judges only the statically active ones (the proxy honours
/// nothing else, R35-SM4-L1); a field's items are all judged. A nested
/// `cfg_attr(q, serde(..))` under `predicate` is read under `all(predicate,
/// q)`, the predicate `field_attrs::filtered_cfg_items` gives the copy
/// (R36-SM4-L1).
pub(super) fn serde_metas(
    attrs: &[syn::Attribute],
    keep_cfg: &dyn Fn(&Predicate) -> bool,
) -> Vec<syn::Meta> {
    attrs
        .iter()
        .flat_map(|attr| {
            if attr.path().is_ident("serde") {
                attr.meta
                    .require_list()
                    .map(|list| metas(list.tokens.clone()))
                    .unwrap_or_default()
            } else if attr.path().is_ident("cfg_attr") {
                attr.parse_args_with(cfg_attr_items).map_or_else(
                    |_| Vec::new(),
                    |(predicate, items)| cfg_serde_metas(&predicate, items, keep_cfg),
                )
            } else {
                Vec::new()
            }
        })
        .into_list()
}

/// The serde items a `cfg_attr` under `predicate` adds (see [`serde_metas`]).
fn cfg_serde_metas(
    predicate: &Predicate,
    items: Punctuated<syn::Meta, syn::Token![,]>,
    keep_cfg: &dyn Fn(&Predicate) -> bool,
) -> Vec<syn::Meta> {
    items
        .into_iter()
        .flat_map(|meta| match meta {
            syn::Meta::List(list) if list.path.is_ident("serde") && keep_cfg(predicate) => {
                metas(list.tokens)
            }
            syn::Meta::List(list) if list.path.is_ident("cfg_attr") => {
                list.parse_args_with(cfg_attr_items).map_or_else(
                    |_| Vec::new(),
                    |(inner, nested)| {
                        let combined: Predicate = syn::parse_quote!(all(#predicate, #inner));
                        cfg_serde_metas(&combined, nested, keep_cfg)
                    },
                )
            }
            _ => Vec::new(),
        })
        .into_list()
}

/// The `key = "value"` string items among `metas`.
fn string_items(metas: &[syn::Meta]) -> Vec<(String, String)> {
    metas
        .iter()
        .filter_map(|meta| match meta {
            syn::Meta::NameValue(nv) => match (nv.path.get_ident(), &nv.value) {
                (
                    Some(key),
                    syn::Expr::Lit(syn::ExprLit {
                        lit: syn::Lit::Str(lit),
                        ..
                    }),
                ) => Some((key.to_string(), lit.value())),
                _ => None,
            },
            _ => None,
        })
        .into_list()
}

/// A serde function / module path copied into the proxy (`default = "f"`,
/// `with = "codec::parse"`) whose root the call site cannot resolve. A root
/// naming a crate the compiler links (`serde_json::Value`) is no module of
/// the DTO's file, so it is not judged. `ns` is the namespace of the item the
/// key names (a fn for `default`, a module for `with`); a multi-segment path's
/// root is a module or type whatever it is (R82-SM4-M1).
fn path_is_unresolved(text: &str, ns: Namespace, unresolved: Judge) -> Option<String> {
    let path: syn::Path = syn::parse_str(text).ok()?;
    let segments: Vec<String> = path
        .segments
        .iter()
        .map(|segment| segment.ident.to_string())
        .into_list();
    // The root is judged unraw (`r#type::de` names the `type` module).
    let root = crate::parser::strip_raw_prefix_owned(segments.first()?.clone());
    let root_ns = if segments.len() == 1 {
        ns
    } else {
        Namespace::Type
    };
    let relative = matches!(root.as_str(), "self" | "super")
        || (!crate::schema_macro::file_lookup::is_extern_crate(&root)
            && unresolved(&root, root_ns));
    relative.then(|| segments.join("::"))
}

/// A serde type copied into the proxy (`from = "Wire"`, `try_from = ..`): its
/// first single-name type the call site cannot resolve.
fn type_is_unresolved(text: &str, unresolved: Judge) -> Option<String> {
    let ty: syn::Type = syn::parse_str(text).ok()?;
    let mut types = Types {
        unresolved,
        found: None,
    };
    types.read(Node::Type(&ty));
    types.found
}

/// The item path `path` names once `pub use` re-exports are followed (the
/// last segment is the item): `crate::models::Status` re-exported from
/// `crate::types` is `crate::types::Status` (R53-SM4-L1).
fn canonical_item(mut path: Vec<String>) -> Vec<String> {
    let defined = path.pop().unwrap_or_default();
    let (mut module, name) =
        crate::schema_macro::reexported_item(&path, &defined).unwrap_or((path, defined));
    module.push(name);
    module
}

/// The first single-name type or serde path of a storage-fallback DTO that the
/// call site cannot resolve the way the DTO's module does (and that is not a
/// primitive or prelude name). The check covers the field types and every
/// serde function / type path the proxy copies: field `default`,
/// `skip_serializing_if`, `with`, `serialize_with`, `deserialize_with`, and
/// container `default`, `from`, `try_from` (R24-SM3-01). `dto_module` is the
/// DTO's own module (`None`: unknown, so only unresolved names are judged); a
/// name that resolves to another item there than at the call site is refused
/// too, since the proxy would name the call-site item (R24-SM3-02).
/// A multi-segment type path is judged by its root, as a serde path is
/// (R25-SM3-02); a root the compiler links (an `--extern` crate) and the std
/// crates and prelude names are never judged (R25-SM3-01). With no call-site
/// module (no call-site file) only non-relative names go unjudged; a `self` /
/// `super` root is refused whatever the module (SM4-L1, round 38, R53-SM4-L3),
/// as `Types::judge` and `path_is_unresolved` do.
pub(super) fn unresolved_at_call_site(
    dto: &syn::ItemStruct,
    dto_module: Option<&[String]>,
) -> Option<String> {
    let call_site = crate::schema_macro::call_site_module();
    let unresolved = |name: &str, ns: Namespace| {
        if crate::schema_macro::type_utils::is_prelude_name(name) || is_std_resolved(name) {
            return false;
        }
        let Some(call_site) = call_site.as_deref() else {
            return false;
        };
        let segments = [name.to_string()];
        match resolve_in(&segments, call_site, ns) {
            Resolved::Unknown => true,
            // The DTO module must resolve the name to the same item. `Unknown`
            // there (a non-crate glob such as `sea_orm::prelude::*`) is a
            // difference too: the proxy would name the call-site item (R28-SM3-01).
            // Both sides are followed through `pub use` re-exports (R53-SM4-L1):
            // `resolve_name` names the item by the module that imports it.
            Resolved::Path(here) => {
                let here = canonical_item(here);
                dto_module.is_some_and(|module| match resolve_in(&segments, module, ns) {
                    Resolved::Path(there) => canonical_item(there) != here,
                    Resolved::Unknown => true,
                })
            }
        }
    };
    let mut types = Types {
        unresolved: &unresolved,
        found: None,
    };
    let live_fields = || dto.fields.iter().filter(|field| !compiled_out(field));
    for field in live_fields() {
        types.read(Node::Type(&field.ty));
    }
    let serde_check = |items: Vec<syn::Meta>| {
        string_items(&items)
            .into_iter()
            .find_map(|(key, value)| match key.as_str() {
                "from" | "try_from" => type_is_unresolved(&value, &unresolved),
                "default"
                | "skip_serializing_if"
                | "with"
                | "serialize_with"
                | "deserialize_with" => {
                    path_is_unresolved(&value, serde_path_namespace(&key), &unresolved)
                }
                _ => None,
            })
    };
    types
        .found
        .or_else(|| serde_check(serde_metas(&dto.attrs, &statically_active)))
        .or_else(|| {
            // R76-SM4-L1: a statically false predicate (`cfg_attr(any(), ..)`)
            // drops its serde item, so only the undecided and true ones are judged.
            live_fields().find_map(|field| {
                serde_check(serde_metas(&field.attrs, &|predicate| {
                    !statically_false(predicate)
                }))
            })
        })
}

/// Whether the compiler drops `field` under its statically false `cfg`s
/// (`cfg_attr(p, cfg(q))` included): the expansion never names it, so its
/// types, serde paths and readability are not the call site's concern
/// (R30-SM3-L4).
fn compiled_out(field: &syn::Field) -> bool {
    crate::schema_macro::cfg_eval::compiled_out(&field.attrs)
}

/// `pub` or `pub(crate)`: readable from every module of the crate, so the one
/// visibility known readable without the DTO's module (R30-SM3-L3).
fn public_or_crate(vis: &syn::Visibility) -> bool {
    match vis {
        syn::Visibility::Public(_) => true,
        syn::Visibility::Restricted(restricted) => restricted.path.is_ident("crate"),
        syn::Visibility::Inherited => false,
    }
}

/// Whether the wrapper's bare adapter name `adapter` resolves at the call site
/// to some other item than the stored one at `stored` (its defining module,
/// followed through re-exports). The wrapper writes the adapter by that bare
/// name, so a different same-named struct there would be the one used
/// (R30-SM3-L2, the R24-SM3-02 rule). A name the call site does not pin
/// (unknown, or only glob-imported) is left to rustc.
fn adapter_names_other_item(adapter: &str, stored: &[String]) -> bool {
    let call_site = crate::schema_macro::call_site_module().unwrap_or_default();
    let Resolved::Path(mut path) = resolve_name(&[adapter.to_string()], &call_site) else {
        return false;
    };
    let defined = path.pop().unwrap_or_default();
    let (module, name) =
        crate::schema_macro::reexported_item(&path, &defined).unwrap_or((path, defined));
    module != stored || name != adapter
}

/// Refuses a storage-fallback adapter DTO the call site cannot use: a name it
/// does not resolve the way its own module does ([`unresolved_at_call_site`]),
/// or a field the call site cannot read (R29-SM3-L2). The wrapper builds the
/// DTO with a struct literal there, which names every field, so a private one
/// is E0451 inside the generated code; the error is spanned at the adapter.
pub(super) fn check_storage_fallback(
    field_name: &str,
    adapter_name: &syn::Ident,
    dto_name: &str,
    dto: &syn::ItemStruct,
    dto_module: Option<&[String]>,
) -> syn::Result<()> {
    if dto_module.is_some_and(|stored| adapter_names_other_item(dto_name, stored)) {
        return Err(syn::Error::new_spanned(
            adapter_name,
            format!(
                "schema_type!: relation field `{field_name}` adapter `{dto_name}` is declared in another module, but `{dto_name}` at the call site names another item; import the declared `{dto_name}` here, or declare the adapter in this file"
            ),
        ));
    }
    if let Some(name) = unresolved_at_call_site(dto, dto_module) {
        return Err(syn::Error::new_spanned(
            adapter_name,
            format!(
                "schema_type!: relation field `{field_name}` adapter `{dto_name}` is declared in another module and names `{name}`, which the call-site module does not resolve; import `{name}` here, use an absolute path in that struct, or declare the adapter in this file"
            ),
        ));
    }
    let call_site = crate::schema_macro::call_site_module();
    // Without the DTO's module nothing but `pub` / `pub(crate)` is known to be
    // readable: an inherited field must not pass as readable everywhere
    // (R30-SM3-L3).
    let readable = |field: &syn::Field| {
        dto_module.map_or_else(
            || public_or_crate(&field.vis),
            |module| readable_from(&field.vis, module, call_site.as_deref()),
        )
    };
    let private = dto
        .fields
        .iter()
        .filter(|field| !compiled_out(field))
        .find(|field| !readable(field))
        .and_then(|field| field.ident.as_ref());
    if let Some(ident) = private {
        return Err(syn::Error::new_spanned(
            adapter_name,
            format!(
                "schema_type!: relation field `{field_name}` adapter `{dto_name}` is declared in another module and its field `{ident}` is not readable from this module (the generated struct literal sets every field); make `{ident}` `pub` or declare the adapter in this file"
            ),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schema_macro::file_cache::bump_epoch;
    use crate::schema_macro::file_lookup::set_test_call_site_module;

    /// R29-SM3-L2: a private field of a storage-fallback DTO is refused, naming
    /// the field; `pub` / `pub(crate)` fields and a call site inside the DTO's
    /// module pass.
    #[rstest::rstest]
    #[case::private_field("struct D { id: i32 }", "crate::routes", Some("id"))]
    #[case::second_private_field(
        "struct D { pub id: i32, name: String }",
        "crate::routes",
        Some("name")
    )]
    #[case::public_field("struct D { pub id: i32 }", "crate::routes", None)]
    #[case::crate_visible_field("struct D { pub(crate) id: i32 }", "crate::routes", None)]
    #[case::same_module("struct D { id: i32 }", "crate::models::card", None)]
    // R30-SM3-L4: a field compiled out at the call site is never named.
    #[case::cfg_off_private_field(
        "struct D { pub id: i32, #[cfg(false)] name: String }",
        "crate::routes",
        None
    )]
    fn storage_fallback_fields_must_be_readable_at_the_call_site(
        #[case] src: &str,
        #[case] call_site: &str,
        #[case] refused: Option<&str>,
    ) {
        let _call = set_test_call_site_module(call_site);
        let dto: syn::ItemStruct = syn::parse_str(src).unwrap();
        let module = ["crate", "models", "card"].map(String::from);
        let adapter = syn::Ident::new("OwnerCard", proc_macro2::Span::call_site());
        let result = check_storage_fallback("owner", &adapter, "OwnerCard", &dto, Some(&module));
        match refused {
            Some(field) => {
                let error = result.unwrap_err().to_string();
                assert!(error.contains(&format!("field `{field}`")), "{error}");
            }
            None => assert!(result.is_ok()),
        }
    }

    /// R24-SM3-01: every serde path and type the proxy copies is judged, not
    /// only a field's `default`.
    #[rstest::rstest]
    #[case::deserialize_with(
        "struct D { #[serde(deserialize_with = \"codec::parse_id\")] id: i32 }",
        Some("codec::parse_id")
    )]
    #[case::skip_serializing_if(
        "struct D { #[serde(skip_serializing_if = \"is_zero\")] id: i32 }",
        Some("is_zero")
    )]
    #[case::cfg_attr_serialize_with(
        "struct D { #[cfg_attr(feature = \"x\", serde(serialize_with = \"codec::write\"))] id: i32 }",
        Some("codec::write")
    )]
    #[case::container_default("#[serde(default = \"make\")] struct D { id: i32 }", Some("make"))]
    #[case::container_from("#[serde(from = \"Wire\")] struct D { id: i32 }", Some("Wire"))]
    // A `Self::` root is a prelude-like name the call site always has.
    #[case::self_root("struct D { #[serde(with = \"Self::codec\")] id: i32 }", None)]
    // A `self::` / `super::` root names the DTO's module, which the call site
    // lacks: refused even with no DTO module to compare (`None` here).
    #[case::lowercase_self_root("struct D { id: self::Status }", Some("self"))]
    #[case::super_root("struct D { id: super::Status }", Some("super"))]
    // A qualified-self trait path is a path the call site must resolve too
    // (the self type `i32` is a prelude name and is not judged).
    #[case::qself_trait_path("struct D { id: <i32 as keys::Keyed>::Out }", Some("keys"))]
    #[case::qself_without_trait("struct D { id: <i32>::Out }", None)]
    // R25-SM3-02: a multi-segment type is judged by its root.
    #[case::multi_segment_from(
        "#[serde(try_from = \"codec::Wire\")] struct D { id: i32 }",
        Some("codec")
    )]
    #[case::multi_segment_field_type("struct D { status: enums::Status }", Some("enums"))]
    // R25-SM3-01: the std crates and prelude names resolve everywhere.
    #[case::std_root_default(
        "struct D { #[serde(skip_serializing_if = \"std::option::Option::is_none\")] id: Option<i32> }",
        None
    )]
    #[case::std_prelude_default(
        "struct D { #[serde(default = \"Default::default\")] id: i32 }",
        None
    )]
    #[case::std_field_type("struct D { id: std::option::Option<i32> }", None)]
    // R29-SM4-01: `Decimal` is no prelude name, so the call site must resolve
    // it like any other imported name.
    #[case::decimal_is_judged("struct D { total: Decimal }", Some("Decimal"))]
    // R34-SM4-L1: an array length and a const generic argument name a const
    // the call site must resolve, judged by its root.
    #[case::array_length_const("struct D { digest: [u8; HASH_LEN] }", Some("HASH_LEN"))]
    #[case::const_generic_argument(
        "struct D { digest: std::marker::PhantomData<{ HASH_LEN }> }",
        Some("HASH_LEN")
    )]
    // R71-SM4-L2 / R82-SM4-M1: a qualified-self const names its trait path (a
    // type namespace path) the call site must resolve; the self type is a
    // prelude name here.
    #[case::qself_const_trait_path(
        "struct D { digest: [u8; <i32 as keys::Sized>::LEN] }",
        Some("keys")
    )]
    // A serde value that is no string literal is no copied path.
    #[case::non_string_value("struct D { #[serde(with = codec)] id: i32 }", None)]
    // R30-SM3-L4: a compiled-out field's type and serde path are not copied.
    #[case::cfg_off_field_type("struct D { #[cfg(false)] total: Decimal }", None)]
    #[case::cfg_off_serde_path(
        "struct D { #[cfg(false)] #[serde(with = \"codec::parse\")] id: i32 }",
        None
    )]
    fn copied_serde_paths_are_judged(#[case] source: &str, #[case] expected: Option<&str>) {
        let _call = set_test_call_site_module("crate::b");
        let dto: syn::ItemStruct = syn::parse_str(source).unwrap();
        assert_eq!(
            unresolved_at_call_site(&dto, None),
            expected.map(str::to_string)
        );
    }

    /// R24-SM3-02: a name both modules resolve, to DIFFERENT items, is refused;
    /// the same item on both sides is not.
    #[test]
    fn name_resolving_to_another_item_at_the_call_site_is_refused() {
        let dir = tempfile::TempDir::new().unwrap();
        let src = dir.path().join("src");
        std::fs::create_dir_all(&src).unwrap();
        for (file, text) in [
            ("lib.rs", "pub mod a;\npub mod b;\npub mod x;\npub mod y;"),
            ("a.rs", "use crate::x::Kind;"),
            ("b.rs", "use crate::y::Kind;"),
            ("x.rs", "pub struct Kind;"),
            ("y.rs", "pub struct Kind;"),
        ] {
            std::fs::write(src.join(file), text).unwrap();
        }
        let _env = crate::env_access::test_env::set_var("CARGO_MANIFEST_DIR", dir.path());
        bump_epoch();
        let _call = set_test_call_site_module("crate::b");
        let dto: syn::ItemStruct = syn::parse_str("struct D { kind: Kind }").unwrap();
        let dto_in = |module: &[&str]| module.iter().map(ToString::to_string).collect::<Vec<_>>();
        assert_eq!(
            unresolved_at_call_site(&dto, Some(&dto_in(&["crate", "a"]))),
            Some("Kind".to_string())
        );
        assert_eq!(
            unresolved_at_call_site(&dto, Some(&dto_in(&["crate", "b"]))),
            None
        );
    }

    /// R28-SM3-01: a DTO module that names the type only through a non-crate
    /// glob (`use sea_orm::entity::prelude::*;`, which `resolve_name` never
    /// pins) does not resolve it to the call site's item, so the copied name is
    /// refused. Resolved on both sides to the same item it is not.
    #[test]
    fn dto_side_glob_name_is_refused_when_the_call_site_resolves_it() {
        let dir = tempfile::TempDir::new().unwrap();
        let src = dir.path().join("src");
        std::fs::create_dir_all(&src).unwrap();
        for (file, text) in [
            ("lib.rs", "pub mod user;\npub mod routes;\npub mod types;"),
            ("user.rs", "use sea_orm::entity::prelude::*;"),
            ("routes.rs", "use crate::types::Uuid;"),
            ("types.rs", "pub struct Uuid;"),
        ] {
            std::fs::write(src.join(file), text).unwrap();
        }
        let _env = crate::env_access::test_env::set_var("CARGO_MANIFEST_DIR", dir.path());
        bump_epoch();
        let _call = set_test_call_site_module("crate::routes");
        let dto: syn::ItemStruct = syn::parse_str("struct D { id: Uuid }").unwrap();
        let dto_in = |module: &[&str]| module.iter().map(ToString::to_string).collect::<Vec<_>>();
        assert_eq!(
            unresolved_at_call_site(&dto, Some(&dto_in(&["crate", "user"]))),
            Some("Uuid".to_string())
        );
        assert_eq!(
            unresolved_at_call_site(&dto, Some(&dto_in(&["crate", "routes"]))),
            None
        );
    }

    /// R53-SM4-L1: the call site imports `Status` through a `pub use` re-export
    /// (`crate::models::Status` = `crate::types::Status`) and the DTO module
    /// imports the defining item. Both name the same item, so it is not refused;
    /// a call site that does not import `Status` at all still is.
    #[rstest::rstest]
    #[case::same_item_through_reexport("use crate::models::Status;", None)]
    #[case::not_imported_at_call_site("", Some("Status"))]
    fn reexported_name_resolving_to_the_same_item_is_accepted(
        #[case] import: &str,
        #[case] refused: Option<&str>,
    ) {
        let dir = tempfile::TempDir::new().unwrap();
        let src = dir.path().join("src");
        for (file, text) in [
            (
                "lib.rs",
                "pub mod types;\npub mod models;\npub mod routes;\n",
            ),
            ("types.rs", "pub enum Status { Open }\n"),
            (
                "models.rs",
                "pub mod card;\npub use crate::types::Status;\n",
            ),
            ("models/card.rs", "use crate::types::Status;\n"),
            ("routes.rs", import),
        ] {
            let path = src.join(file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
        let _env = crate::env_access::test_env::set_var("CARGO_MANIFEST_DIR", dir.path());
        bump_epoch();
        let _call = set_test_call_site_module("crate::routes");
        let dto: syn::ItemStruct = syn::parse_str("struct D { status: Status }").unwrap();
        let module = ["crate", "models", "card"].map(String::from);
        assert_eq!(
            unresolved_at_call_site(&dto, Some(&module)),
            refused.map(str::to_string)
        );
    }

    /// Judges a storage-fallback DTO in `models::card` (which defines the fn
    /// `default_name` and the const `HASH_LEN`) copied to a call site whose
    /// module `routes` has the `routes_src` items.
    fn judge_value_names(routes_src: &str, dto_src: &str) -> Option<String> {
        let dir = tempfile::TempDir::new().unwrap();
        let src = dir.path().join("src");
        for (file, text) in [
            (
                "lib.rs",
                "pub mod defaults;\npub mod models;\npub mod other;\npub mod routes;\n",
            ),
            (
                "defaults.rs",
                "pub use crate::models::card::default_name;\n",
            ),
            ("models.rs", "pub mod card;\n"),
            (
                "models/card.rs",
                "pub fn default_name() -> u8 { 0 }\npub const HASH_LEN: usize = 4;\npub struct Digest<const N: usize>(pub [u8; N]);\n",
            ),
            ("other.rs", "pub const HASH_LEN: usize = 8;\n"),
            ("routes.rs", routes_src),
        ] {
            let path = src.join(file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
        let _env = crate::env_access::test_env::set_var("CARGO_MANIFEST_DIR", dir.path());
        bump_epoch();
        let _call = set_test_call_site_module("crate::routes");
        let dto: syn::ItemStruct = syn::parse_str(dto_src).unwrap();
        let module = ["crate", "models", "card"].map(String::from);
        unresolved_at_call_site(&dto, Some(&module))
    }

    /// R82-SM4-M1: a serde function path and an array-length const are values,
    /// judged in the value namespace. A `pub fn` / `pub const` the call site
    /// imports (or a glob supplies) resolves on both sides; one the call site
    /// does not import is still refused.
    #[rstest::rstest]
    #[case::imported_serde_fn(
        "use crate::models::card::default_name;",
        "struct D { #[serde(default = \"default_name\")] id: u8 }",
        None
    )]
    #[case::glob_supplied_serde_fn(
        "use crate::defaults::*;",
        "struct D { #[serde(default = \"default_name\")] id: u8 }",
        None
    )]
    #[case::serde_fn_not_imported(
        "",
        "struct D { #[serde(default = \"default_name\")] id: u8 }",
        Some("default_name")
    )]
    #[case::imported_const_array_length(
        "use crate::models::card::HASH_LEN;",
        "struct D { digest: [u8; HASH_LEN] }",
        None
    )]
    #[case::glob_supplied_const_array_length(
        "use crate::defaults::*;",
        "struct D { digest: [u8; HASH_LEN] }",
        Some("HASH_LEN")
    )]
    #[case::const_array_length_not_imported(
        "",
        "struct D { digest: [u8; HASH_LEN] }",
        Some("HASH_LEN")
    )]
    fn copied_value_names_resolve_in_the_value_namespace(
        #[case] routes_src: &str,
        #[case] dto_src: &str,
        #[case] expected: Option<&str>,
    ) {
        assert_eq!(
            judge_value_names(routes_src, dto_src),
            expected.map(str::to_string)
        );
    }

    /// R95-SM4-2: a single name in type position that is a const generic
    /// argument (`Digest<HASH_LEN>`) is judged in the value namespace too: an
    /// imported const (the call site's) passes, one the call site does not
    /// import, or imports from another module, is still refused.
    #[rstest::rstest]
    #[case::imported_const_generic(
        "use crate::models::card::{Digest, HASH_LEN};",
        "struct OwnerCard { digest: Digest<HASH_LEN> }",
        None
    )]
    #[case::const_generic_not_imported(
        "use crate::models::card::Digest;",
        "struct OwnerCard { digest: Digest<HASH_LEN> }",
        Some("HASH_LEN")
    )]
    #[case::const_generic_other_module(
        "use crate::models::card::Digest;\nuse crate::other::HASH_LEN;",
        "struct OwnerCard { digest: Digest<HASH_LEN> }",
        Some("HASH_LEN")
    )]
    #[case::braced_const_generic_imported(
        "use crate::models::card::{Digest, HASH_LEN};",
        "struct OwnerCard { digest: Digest<{ HASH_LEN }> }",
        None
    )]
    fn const_generic_argument_passes_in_either_namespace(
        #[case] routes_src: &str,
        #[case] dto_src: &str,
        #[case] expected: Option<&str>,
    ) {
        assert_eq!(
            judge_value_names(routes_src, dto_src),
            expected.map(str::to_string)
        );
    }

    /// R30-SM3-L2: the wrapper writes the adapter by its bare name, so a call
    /// site whose `Owner` is another item is refused. The stored item (also
    /// through an import of it) and a name the call site does not pin pass.
    #[rstest::rstest]
    #[case::other_module_item("use crate::api::Owner;", true)]
    #[case::stored_item("use crate::models::card::Owner;", false)]
    #[case::unpinned_name("", false)]
    fn adapter_name_must_name_the_stored_item(#[case] import: &str, #[case] refused: bool) {
        let dir = tempfile::TempDir::new().unwrap();
        let src = dir.path().join("src");
        for (file, text) in [
            ("lib.rs", "pub mod api;\npub mod models;\npub mod routes;\n"),
            ("api.rs", "pub struct Owner { pub id: i32 }\n"),
            ("models.rs", "pub mod card;\n"),
            ("models/card.rs", "pub struct Owner { pub id: i32 }\n"),
            ("routes.rs", import),
        ] {
            let path = src.join(file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
        let _env = crate::env_access::test_env::set_var("CARGO_MANIFEST_DIR", dir.path());
        bump_epoch();
        let _call = set_test_call_site_module("crate::routes");
        let dto: syn::ItemStruct = syn::parse_str("struct Owner { pub id: i32 }").unwrap();
        let adapter = syn::Ident::new("Owner", proc_macro2::Span::call_site());
        let module = ["crate", "models", "card"].map(String::from);
        let result = check_storage_fallback("owner", &adapter, "Owner", &dto, Some(&module));
        assert_eq!(result.is_err(), refused, "{result:?}");
        if refused {
            let error = result.unwrap_err().to_string();
            assert!(error.contains("names another item"), "{error}");
        }
    }

    /// R30-SM3-L3: with the DTO's module unknown, only `pub` / `pub(crate)`
    /// fields are readable; an inherited or `pub(super)` one is refused.
    #[rstest::rstest]
    #[case::inherited("struct D { id: i32 }", Some("id"))]
    #[case::pub_super("struct D { pub(super) id: i32 }", Some("id"))]
    #[case::public("struct D { pub id: i32 }", None)]
    #[case::crate_visible("struct D { pub(crate) id: i32 }", None)]
    fn unknown_dto_module_admits_only_public_fields(
        #[case] src: &str,
        #[case] refused: Option<&str>,
    ) {
        let _call = set_test_call_site_module("crate::routes");
        let dto: syn::ItemStruct = syn::parse_str(src).unwrap();
        let adapter = syn::Ident::new("D", proc_macro2::Span::call_site());
        let result = check_storage_fallback("owner", &adapter, "D", &dto, None);
        match refused {
            Some(field) => {
                let error = result.unwrap_err().to_string();
                assert!(error.contains(&format!("field `{field}`")), "{error}");
            }
            None => assert!(result.is_ok()),
        }
    }
}
