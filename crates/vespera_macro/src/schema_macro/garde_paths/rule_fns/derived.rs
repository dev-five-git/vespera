//! Whether the text of a struct shows what its `#[derive(Schema)]` will
//! write: `schema_type!` names the functions of a struct read from its file
//! before that derive has run.

use syn::ext::IdentExt;
use syn::punctuated::Punctuated;

use super::super::super::module_scope::{Resolved, inert, resolve_name, under_attribute_macro};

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
/// copied). An attribute below the derive is expanded after it: the derive
/// has run by then, on the struct as written (built with a real macro in
/// both positions, cycle 2 round 11).
///
/// A macro on a `mod` around the struct receives the struct too
/// ([`under_attribute_macro`]; round 11: the same E0599 for
/// `#[rewrite] mod models { .. }`, at any depth).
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
    attrs.iter().any(derives)
        && above.all(|attr| inert(&attr.meta))
        && !under_attribute_macro(module_path)
}
