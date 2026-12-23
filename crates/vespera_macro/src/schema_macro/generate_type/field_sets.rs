//! The per-field name sets `generate_type` derives from the source struct
//! before it emits anything.

use std::collections::HashSet;

use crate::parser::strip_raw_prefix_owned;
use crate::schema_macro::cfg_eval::compiled_out;
use crate::schema_macro::module_scope::{Namespace, path_readable_from, readable_from};
use crate::schema_macro::transformation::should_wrap_in_option;
use crate::schema_macro::type_utils::{is_option_type, is_seaorm_relation_type};

/// A SeaORM relation the build keeps: a `#[cfg]`-removed one is never read,
/// so it is no relation (no load, no `From` left out, no `partial` wrap).
pub(super) fn is_live_relation(field: &syn::Field) -> bool {
    is_seaorm_relation_type(&field.ty) && !compiled_out(&field.attrs)
}

/// The names more than one source field carries (`#[cfg]` twins): their
/// generated helpers are named by field index, the names would collide
/// otherwise.
pub(super) fn twin_names(fields: &syn::Fields) -> HashSet<String> {
    let mut seen = HashSet::new();
    fields
        .iter()
        .filter_map(|field| field.ident.as_ref())
        .map(|ident| strip_raw_prefix_owned(ident.to_string()))
        .filter(|name| !seen.insert(name.clone()))
        .collect()
}

/// The source fields `partial` wraps in `Option` (a wrapped field's garde
/// `matches(other)` then compares two `Option`s).
pub(super) fn wrapped_fields(
    fields: &syn::Fields,
    partial_all: bool,
    partial_set: &HashSet<String>,
) -> HashSet<String> {
    fields
        .iter()
        .filter_map(|field| field.ident.as_ref().map(|ident| (field, ident)))
        .map(|(field, ident)| (field, strip_raw_prefix_owned(ident.to_string())))
        // A `#[cfg]`-removed field is never emitted: a same-named live twin is
        // not wrapped by it (R65-SM2-L1).
        .filter(|(field, name)| {
            let (option, relation) = (is_option_type(&field.ty), is_live_relation(field));
            !compiled_out(&field.attrs)
                && should_wrap_in_option(name, partial_all, partial_set, option, relation)
        })
        .map(|(_, name)| name)
        .collect()
}

/// Whether the DTO declared in `call_site` may name the hidden functions of
/// `field`'s `custom(..)` garde rules (`garde_paths::rule_fns`): they are as
/// visible as the field, so the field must be known to be readable there (a
/// `pub` one is; any other needs both modules located), and a relation's rule
/// was written for the relation type, which the DTO replaces.
pub(super) fn names_rule_fn(
    field: &syn::Field,
    source_module: &[String],
    call_site: Option<&[String]>,
) -> bool {
    let located = call_site.is_some() && source_module.first().is_some_and(|root| root == "crate");
    let readable = matches!(field.vis, syn::Visibility::Public(_))
        || (located && readable_from(&field.vis, source_module, call_site));
    readable && !is_live_relation(field)
}

/// Whether every module of the crate can name a struct of visibility `vis`
/// declared in `source_module`: what is readable from the crate root is
/// readable everywhere. A DTO of a DTO copies `custom(<Source>::function)`
/// and must name `Source` from its own module; a source of a private module
/// (or one that is not `pub(crate)`) it reaches through the first DTO's
/// functions instead, so that DTO keeps them (`generate_type`). `true` when
/// the module is not located: nothing says otherwise.
///
/// The struct's own visibility is read first, and a module declared in the
/// crate root is the root's own: only a deeper path opens a module's scope
/// (confirmed against its file once per expansion).
pub(super) fn named_anywhere(source_module: &[String], vis: &syn::Visibility) -> bool {
    if source_module.first().is_none_or(|root| root != "crate") {
        return true;
    }
    let root = Some(&source_module[..1]);
    readable_from(vis, source_module, root)
        && (source_module.len() <= 2 || path_readable_from(source_module, Namespace::Type, root))
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;

    /// A struct the crate root can name needs no function of the DTO; one
    /// behind a private module, or not visible to the root itself, does.
    #[rstest]
    #[case::public_module("crate::open", "pub", true)]
    #[case::private_module_of_the_root("crate::closed", "pub", true)]
    #[case::crate_visible("crate::open", "pub(crate)", true)]
    #[case::visible_to_the_root("crate::open", "pub(super)", true)]
    #[case::the_root_itself("crate", "", true)]
    #[case::public_modules("crate::open::shown", "pub", true)]
    #[case::private_module("crate::open::hidden", "pub", false)]
    #[case::private_struct("crate::open", "", false)]
    #[case::restricted_struct("crate::open::shown", "pub(super)", false)]
    #[case::unknown_modules("crate::elsewhere::deeper", "pub", true)]
    #[case::unlocated("models", "", true)]
    #[case::no_module("", "", true)]
    fn sources_every_module_can_name(
        #[case] module: &str,
        #[case] vis: &str,
        #[case] expected: bool,
    ) {
        let dir = tempfile::TempDir::new().unwrap();
        let src = dir.path().join("src");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(src.join("lib.rs"), "pub mod open; mod closed;").unwrap();
        std::fs::write(src.join("closed.rs"), "").unwrap();
        std::fs::write(src.join("open.rs"), "mod hidden {} pub mod shown {}").unwrap();
        let _guard = crate::env_access::test_env::set_var("CARGO_MANIFEST_DIR", dir.path());
        crate::schema_macro::file_cache::bump_epoch();
        let module: Vec<String> = module
            .split("::")
            .filter(|part| !part.is_empty())
            .map(String::from)
            .collect();
        let vis: syn::Visibility = syn::parse_str(vis).unwrap();
        assert_eq!(named_anywhere(&module, &vis), expected);
    }

    #[rstest]
    #[case::public("pub n: u8", "crate::models", Some("crate::routes"), true)]
    #[case::public_unlocated("pub n: u8", "", None, true)]
    #[case::crate_visible("pub(crate) n: u8", "crate::models", Some("crate::routes"), true)]
    #[case::private_elsewhere("n: u8", "crate::models", Some("crate::routes"), false)]
    #[case::private_same_module("n: u8", "crate::models", Some("crate::models"), true)]
    #[case::private_unknown_call_site("n: u8", "crate::models", None, false)]
    #[case::private_unknown_source("pub(crate) n: u8", "", Some("crate::routes"), false)]
    #[case::relation("pub n: HasOne<Entity>", "crate::models", Some("crate::routes"), false)]
    fn rule_fns_are_named_where_the_field_is_readable(
        #[case] field: &str,
        #[case] source: &str,
        #[case] call_site: Option<&str>,
        #[case] expected: bool,
    ) {
        let path = |text: &str| -> Vec<String> {
            let segments = text.split("::").filter(|segment| !segment.is_empty());
            segments.map(String::from).collect()
        };
        let field = syn::parse::Parser::parse_str(syn::Field::parse_named, field).unwrap();
        let call_site = call_site.map(path);
        assert_eq!(
            names_rule_fn(&field, &path(source), call_site.as_deref()),
            expected
        );
    }

    /// R65-SM2-L1: a `#[cfg]`-removed `owner: String` that `partial` would wrap
    /// does not wrap the live `owner: Option<String>` beside it, whose garde
    /// `matches(owner)` then compares plain options. Only the live twin counts.
    #[test]
    fn removed_wrapped_twin_does_not_wrap_the_live_one() {
        let source: syn::ItemStruct = syn::parse_quote! {
            pub struct Model {
                #[cfg(any())]
                pub owner: String,
                #[cfg(all())]
                pub owner: Option<String>,
                pub name: String,
            }
        };
        let partial_set = HashSet::from(["owner".to_string(), "name".to_string()]);
        let wrapped = wrapped_fields(&source.fields, false, &partial_set);
        assert_eq!(wrapped, HashSet::from(["name".to_string()]));
    }
}
