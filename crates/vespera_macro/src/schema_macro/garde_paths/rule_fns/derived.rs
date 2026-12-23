//! Whether the text of a struct shows what its `#[derive(Schema)]` will
//! write: `schema_type!` names the functions of a struct read from its file
//! before that derive has run.

use syn::ext::IdentExt;
use syn::punctuated::Punctuated;

use super::super::super::module_scope::{Resolved, resolve_name};

/// The attributes that leave the tokens a derive written below them receives
/// as the file shows them: rustc's own, and the helper attributes of the
/// derives a source carries (rustc accepts one above its derive, with a
/// warning). Any other attribute may be an attribute macro, which is
/// expanded before a derive below it and may rewrite the struct.
const INERT: [&str; 17] = [
    "doc",
    "cfg",
    "derive",
    "allow",
    "warn",
    "deny",
    "forbid",
    "expect",
    "deprecated",
    "must_use",
    "repr",
    "non_exhaustive",
    "automatically_derived",
    "serde",
    "garde",
    "schema",
    "sea_orm",
];

/// The tools whose attributes rustc keeps as they are (`#[rustfmt::skip]`).
const TOOLS: [&str; 4] = ["rustfmt", "clippy", "diagnostic", "rust_analyzer"];

/// Whether `meta` is an attribute no macro expands ([`INERT`], [`TOOLS`]),
/// or a `cfg_attr` that adds only such attributes.
fn inert(meta: &syn::Meta) -> bool {
    let path = meta.path();
    if path.is_ident("cfg_attr") {
        let metas = Punctuated::<syn::Meta, syn::Token![,]>::parse_terminated;
        let added = meta
            .require_list()
            .and_then(|list| list.parse_args_with(metas));
        // The first is the predicate.
        return added.is_ok_and(|added| added.iter().skip(1).all(inert));
    }
    let first = path.segments.first().map(|segment| &segment.ident);
    let named = |names: &[&str]| {
        names
            .iter()
            .any(|name| first.is_some_and(|first| first == name))
    };
    match path.get_ident() {
        Some(_) => named(&INERT),
        None => path.leading_colon.is_none() && named(&TOOLS),
    }
}

/// Whether `attrs` hold an unconditional `#[derive(..)]` of vespera's
/// `Schema` that receives the struct as the text shows it:
/// `vespera::Schema`, `::vespera::Schema`, or a name the module at
/// `module_path` imports from there (`use vespera::Schema as S;`). A name
/// that reaches it another way (a glob, a re-export) is not followed, and a
/// `cfg_attr(.., derive(Schema))` is not read: the rule is then copied.
///
/// So is the rule of a struct with an attribute above that derive that may
/// be an attribute macro (`#[sea_orm::model]`, anything not [`inert`]): the
/// macro runs first, and the derive writes its functions for what the macro
/// returned (cycle 2 round 10: one that rewrote a rule left the DTO naming a
/// function the derive never wrote, E0599, where the rule used to be
/// copied). An attribute below the derive is expanded after it.
pub(super) fn derives_schema(attrs: &[syn::Attribute], module_path: &[String]) -> bool {
    let is_schema = |path: &syn::Path| {
        let mut segments: Vec<String> = path
            .segments
            .iter()
            .map(|segment| segment.ident.unraw().to_string())
            .collect();
        if path.leading_colon.is_none() {
            match resolve_name(&segments, module_path) {
                Resolved::Path(resolved) => segments = resolved,
                // `vespera::Schema` where the module names no `vespera`.
                Resolved::Unknown if segments.len() > 1 => {}
                Resolved::Unknown => return false,
            }
        }
        let rooted = segments.first().is_some_and(String::is_empty);
        segments[usize::from(rooted)..] == ["vespera", "Schema"]
    };
    let derives = |attr: &syn::Attribute| {
        let paths = Punctuated::<syn::Path, syn::Token![,]>::parse_terminated;
        attr.path().is_ident("derive")
            && attr
                .parse_args_with(paths)
                .is_ok_and(|paths| paths.iter().any(is_schema))
    };
    let mut above = attrs.iter().take_while(|attr| !derives(attr));
    attrs.iter().any(derives) && above.all(|attr| inert(&attr.meta))
}
