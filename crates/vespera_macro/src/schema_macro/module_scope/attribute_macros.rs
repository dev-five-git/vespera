//! Which attributes of an item cannot be an attribute macro: a macro is
//! expanded before a derive below it (or inside the item it is written on)
//! and may rewrite what the file shows, so `schema_type!` trusts the text of
//! a struct only where every attribute that could do so is one of these
//! (`garde_paths::rule_fns::derived`).

use syn::punctuated::Punctuated;

/// The attributes that leave the tokens below them as the file shows them:
/// rustc's own, of a struct and of a `mod` (a built-in name is never a macro
/// someone imported: rustc refuses the use as ambiguous, E0659). Any other
/// attribute may be an attribute macro.
const BUILT_IN: [&str; 18] = [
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
];

/// The helper attributes of the derives a struct with a function carries:
/// `Schema` declares `schema` and `serde`, and the derive its `#[garde(..)]`
/// rules are for declares `garde`. rustc accepts one above its derive (the
/// lint `legacy_derive_helpers`) and refuses an attribute macro used under a
/// name a derive of the struct declares (E0659), so such a name is inert on
/// the struct. `sea_orm` is none of them: a struct that does not derive
/// SeaORM's model has no helper of that name, and `use tools::rewrite as
/// sea_orm;` above its derive runs the macro (built, cycle 2 round 12; round
/// 10 trusted the name). A `mod` has no derive at all: any of these names on
/// a module is an attribute macro, or does not compile.
const HELPERS: [&str; 3] = ["serde", "garde", "schema"];

/// The tools whose attributes rustc keeps as they are (`#[rustfmt::skip]`).
const TOOLS: [&str; 4] = ["rustfmt", "clippy", "diagnostic", "rust_analyzer"];

/// Whether `meta` is an attribute no macro expands ([`BUILT_IN`], [`TOOLS`],
/// and [`HELPERS`] when `helpers`), or a `cfg_attr` that adds only such
/// attributes.
fn inert_with(meta: &syn::Meta, helpers: bool) -> bool {
    let path = meta.path();
    if path.is_ident("cfg_attr") {
        let metas = Punctuated::<syn::Meta, syn::Token![,]>::parse_terminated;
        let added = meta
            .require_list()
            .and_then(|list| list.parse_args_with(metas));
        // The first is the predicate.
        let all = |added: Punctuated<syn::Meta, syn::Token![,]>| {
            added.iter().skip(1).all(|meta| inert_with(meta, helpers))
        };
        return added.is_ok_and(all);
    }
    let first = path.segments.first().map(|segment| &segment.ident);
    let named = |names: &[&str]| {
        names
            .iter()
            .any(|name| first.is_some_and(|first| first == name))
    };
    match path.get_ident() {
        Some(_) => named(&BUILT_IN) || (helpers && named(&HELPERS)),
        None => path.leading_colon.is_none() && named(&TOOLS),
    }
}

/// Whether the attribute `meta` of a struct is one no macro expands: rustc's
/// own, a tool's, a helper of the struct's derives, or a `cfg_attr` of those.
pub(in crate::schema_macro) fn inert(meta: &syn::Meta) -> bool {
    inert_with(meta, true)
}

/// [`inert`] for an attribute of a `mod` item, where no name is a derive's
/// helper (cycle 2 round 12: round 11 read `#[schema] mod models { .. }` as
/// the helper it is on a struct, and trusted the text of the structs in it).
pub(super) fn inert_on_module(meta: &syn::Meta) -> bool {
    inert_with(meta, false)
}

/// Whether a `mod` item on the way from the crate root to the module at
/// `module_path` (`crate::..`) carries an attribute that may be an attribute
/// macro: the macro receives the whole module, so it may rewrite every item
/// in it before any derive of the module runs (cycle 2 round 11:
/// `#[rewrite] mod models { #[derive(Schema)] struct Src { .. } }` with the
/// DTO expanded first named a function the derive never wrote, E0599). A
/// module that is not found declares nothing.
///
/// Read off the `mod` index of the files around it (`declared::ModEntry`,
/// the index the lookup of the module has read to place it). Cycle 2 round
/// 12: round 11 read the scopes of the modules around it, and the scope of
/// the crate root is asked for by nothing else: one full parse of the root
/// file per process, 22 -> 23 parses for 300 DTOs of sources declared first.
pub(in crate::schema_macro) fn under_attribute_macro(module_path: &[String]) -> bool {
    let rooted = module_path.first().is_some_and(|root| root == "crate");
    let layout = super::super::crate_layout::crate_layout().filter(|_| rooted);
    let (Some(layout), Some(segments)) = (layout, super::crate_relative(module_path)) else {
        return false;
    };
    (0..segments.len()).any(|at| {
        // Every twin of the name the build keeps: the text does not say which one it is.
        let rewrites = |module: &super::declared::ModEntry| {
            module.name == segments[at] && !module.compiled_out && module.macro_attr
        };
        super::declared::module_mods(&layout, &segments[..at])
            .is_some_and(|mods| mods.iter().any(rewrites))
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
    // A module file the root's text does not declare (a macro declares it)
    // is read as the file it is, like the lookup that found the struct in it.
    #[case::in_a_module_file_no_text_declares(
        "declare! { mod filed; }",
        "crate::filed::inline",
        true
    )]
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

    /// Wherever the declaration of a module stands (a module file, a
    /// `mod.rs`, an inline block, a `#[path]`, and for a child that is a
    /// file, a directory or inline itself), an attribute macro written on it
    /// counts, on a `mod x;` as on a block, and one written there later is
    /// seen by the next expansion: the answer is read off the files' `mod`
    /// index, an input of whatever asks (cycle 2 round 13: round 12 held
    /// only an inline block of the crate root against an edit).
    #[rstest]
    #[case::in_a_file("a.rs", "pub mod b;", Some("a/b.rs"))]
    #[case::in_a_directory("a/mod.rs", "pub mod b;", Some("a/b.rs"))]
    #[case::of_a_directory("a/mod.rs", "pub mod b;", Some("a/b/mod.rs"))]
    #[case::inline("a.rs", "pub mod b { pub mod deeper {} }", None)]
    #[case::placed("a.rs", "#[path = \"placed.rs\"] pub mod b;", Some("placed.rs"))]
    #[case::conditionally("a/mod.rs", "#[cfg(all())] pub mod b;", Some("a/b.rs"))]
    fn an_attribute_macro_on_a_declaration_is_seen_wherever_it_stands(
        #[case] parent: &str,
        #[case] declaration: &str,
        #[case] child: Option<&str>,
    ) {
        let dir = tempfile::TempDir::new().unwrap();
        let write = |name: &str, text: &str| {
            let file = dir.path().join("src").join(name);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, text).unwrap();
        };
        write("lib.rs", "pub mod a;");
        write(parent, declaration);
        if let Some(child) = child {
            write(child, "pub mod deeper {}");
        }
        let _guard = crate::env_access::test_env::set_var("CARGO_MANIFEST_DIR", dir.path());
        bump_epoch();
        let modules = ["crate::a::b", "crate::a::b::deeper"];
        let under = |module: &str| {
            let module: Vec<String> = module.split("::").map(String::from).collect();
            under_attribute_macro(&module)
        };
        assert_eq!(modules.map(under), [false, false]);
        write(parent, &format!("#[rewrite] {declaration}"));
        bump_epoch();
        assert_eq!(modules.map(under), [true, true]);
        // The module beside it is not under it.
        assert!(!under("crate::a"));
        write(
            parent,
            &format!("#[cfg_attr(feature = \"x\", tools::rewrite)] {declaration}"),
        );
        bump_epoch();
        assert_eq!(modules.map(under), [true, true]);
        write(parent, &format!("#[allow(dead_code)] {declaration}"));
        bump_epoch();
        assert_eq!(modules.map(under), [false, false]);
    }
}
