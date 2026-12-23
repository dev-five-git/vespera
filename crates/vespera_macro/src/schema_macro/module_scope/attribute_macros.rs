//! Which attributes of an item cannot be an attribute macro: a macro is
//! expanded before a derive below it (or inside the item it is written on)
//! and may rewrite what the file shows, so `schema_type!` trusts the text of
//! a struct only where every attribute that could do so is one of these
//! (`garde_paths::rule_fns::derived`).

use syn::punctuated::Punctuated;

/// The attributes that leave the tokens below them as the file shows them:
/// rustc's own (of a struct and of a `mod`; a built-in name is never a macro
/// someone imported), and the helper attributes of the derives a source
/// carries (rustc accepts one above its derive, with a warning). Any other
/// attribute may be an attribute macro.
const INERT: [&str; 22] = [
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
    "path",
    "macro_use",
    "no_implicit_prelude",
    "coverage",
    "debugger_visualizer",
    "serde",
    "garde",
    "schema",
    "sea_orm",
];

/// The tools whose attributes rustc keeps as they are (`#[rustfmt::skip]`).
const TOOLS: [&str; 4] = ["rustfmt", "clippy", "diagnostic", "rust_analyzer"];

/// Whether `meta` is an attribute no macro expands ([`INERT`], [`TOOLS`]),
/// or a `cfg_attr` that adds only such attributes.
pub(in crate::schema_macro) fn inert(meta: &syn::Meta) -> bool {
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

/// Whether a `mod` item on the way from the crate root to the module at
/// `module_path` (`crate::..`) carries an attribute that may be an attribute
/// macro: the macro receives the whole module, so it may rewrite every item
/// in it before any derive of the module runs (cycle 2 round 11:
/// `#[rewrite] mod models { #[derive(Schema)] struct Src { .. } }` with the
/// DTO expanded first named a function the derive never wrote, E0599). Read
/// off the scopes of the modules around it, which a lookup of the struct has
/// built already; a module that is not found declares nothing.
pub(in crate::schema_macro) fn under_attribute_macro(module_path: &[String]) -> bool {
    (1..module_path.len()).any(|at| {
        super::module_scope(&module_path[..at])
            .is_some_and(|scope| scope.macro_mods.contains(&module_path[at]))
    })
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;
    use crate::schema_macro::file_cache::bump_epoch;

    /// The `mod` declarations between the crate root and a module decide
    /// whether its text can be trusted: every one of them, whichever file
    /// holds it. rustc's own attributes of a module are no macro.
    #[rstest]
    #[case::none("pub mod outer { pub mod models {} }", "crate::outer::models", false)]
    #[case::on_the_module(
        "pub mod outer { #[rewrite] pub mod models {} }",
        "crate::outer::models",
        true
    )]
    #[case::two_levels_up(
        "#[tools::rewrite] pub mod outer { pub mod models {} }",
        "crate::outer::models",
        true
    )]
    #[case::inner_attribute(
        "pub mod outer { #![rewrite] pub mod models {} }",
        "crate::outer::models",
        true
    )]
    #[case::conditional(
        "#[cfg_attr(feature = \"x\", rewrite)] pub mod outer { pub mod models {} }",
        "crate::outer::models",
        true
    )]
    #[case::beside(
        "#[rewrite] pub mod other {} pub mod outer { pub mod models {} }",
        "crate::outer::models",
        false
    )]
    #[case::in_a_module_file("pub mod filed;", "crate::filed::inline", true)]
    #[case::the_file_itself("pub mod filed;", "crate::filed", false)]
    #[case::built_in(
        "#[cfg(all())] #[path = \"o\"] #[macro_use] #[allow(dead_code)] #[doc = \"d\"] #[rustfmt::skip] \
         #[cfg_attr(all(), path = \"o\", deprecated)] #[no_implicit_prelude] #[coverage(off)] \
         #[debugger_visualizer(natvis_file = \"n\")] pub mod outer { pub mod models {} }",
        "crate::outer::models",
        false
    )]
    #[case::a_dropped_twin(
        "#[cfg(any())] #[rewrite] pub mod outer {} pub mod outer { pub mod models {} }",
        "crate::outer::models",
        false
    )]
    #[case::unknown_module("pub mod outer {}", "crate::elsewhere::models", false)]
    #[case::the_root("", "crate", false)]
    fn modules_an_attribute_macro_may_rewrite(
        #[case] root: &str,
        #[case] module: &str,
        #[case] expected: bool,
    ) {
        let dir = tempfile::TempDir::new().unwrap();
        let src = dir.path().join("src");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(src.join("lib.rs"), root).unwrap();
        std::fs::write(src.join("filed.rs"), "#[rewrite] pub mod inline {}").unwrap();
        let _guard = crate::env_access::test_env::set_var("CARGO_MANIFEST_DIR", dir.path());
        bump_epoch();
        let module: Vec<String> = module.split("::").map(String::from).collect();
        assert_eq!(under_attribute_macro(&module), expected);
    }
}
