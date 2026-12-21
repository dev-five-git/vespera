//! The scope rules of the call-site `use` bindings (R98-M4-M1, R98-M4-H1, the
//! R100 strict alias rule): a binding counts only in the module it sits in. A
//! child module that glob-imports its ancestor (`use super::*;`, `use crate::*;`)
//! does not get the ancestor's aliases: those names are `inherited_aliases`, which
//! the derive refuses with a compile error. A same-named item without
//! `#[derive(Schema)]` is not the derived item.

use syn::visit::Visit;

use super::{DeriveSite, UseCollector, derives_schema};

fn collect(src: &str) -> UseCollector {
    let file = syn::parse_str::<syn::File>(src).expect("the source parses");
    let mut collector = UseCollector::default();
    collector.visit_file(&file);
    collector
}

/// The derive `ident` of `src` known by its name alone (no position).
fn by_name(ident: &str) -> DeriveSite {
    DeriveSite::named(ident)
}

/// The crate alias names the derive `site` of `src` sees.
fn alias_names_for(src: &str, site: &DeriveSite) -> Vec<String> {
    let collector = collect(src);
    collector
        .crate_aliases(collector.scopes_of(site).as_deref())
        .into_iter()
        .map(|(alias, _)| alias)
        .collect()
}

/// The crate alias names the derive `ident` of `src` sees, by name.
fn alias_names(src: &str, ident: &str) -> Vec<String> {
    alias_names_for(src, &by_name(ident))
}

/// Whether the bare `Map` of the derive `site` of `src` is serde_json's.
fn bare_map_import_for(src: &str, site: &DeriveSite) -> bool {
    let collector = collect(src);
    collector.imports_serde_json_map(collector.scopes_of(site).as_deref())
}

/// Whether the bare `Map` of the derive `ident` of `src` is serde_json's, by name.
fn bare_map_import(src: &str, ident: &str) -> bool {
    bare_map_import_for(src, &by_name(ident))
}

/// The derive site of the `nth` item named `ident` of `src`, at its position.
fn at_nth(src: &str, ident: &str, nth: usize) -> DeriveSite {
    let collector = collect(src);
    let at = collector
        .declared
        .iter()
        .filter(|item| item.name == ident)
        .nth(nth)
        .expect("the item is declared")
        .at;
    DeriveSite {
        name: ident.to_owned(),
        at: Some(at),
    }
}

#[rstest::rstest]
#[case::sibling_module_without_glob(
    "use std::collections::HashMap as Map;\nmod child { #[derive(Schema)] pub struct Page; }",
    false
)]
#[case::child_globs_its_parent_is_not_followed(
    "use std::collections::HashMap as Map;\nmod child { use super::*; #[derive(Schema)] pub struct Page; }",
    false
)]
#[case::child_globs_the_crate_root_is_not_followed(
    "use std::collections::HashMap as Map;\nmod child { use crate::*; #[derive(Schema)] pub struct Page; }",
    false
)]
#[case::grandchild_without_glob(
    "use std::collections::HashMap as Map;\nmod a { use super::*; mod b { #[derive(Schema)] pub struct Page; } }",
    false
)]
#[case::grandchild_with_a_glob_chain_is_not_followed(
    "use std::collections::HashMap as Map;\nmod a { use super::*; mod b { use super::*; #[derive(Schema)] pub struct Page; } }",
    false
)]
#[case::grandchild_globs_the_crate_root_is_not_followed(
    "use std::collections::HashMap as Map;\nmod a { mod b { use crate::*; #[derive(Schema)] pub struct Page; } }",
    false
)]
#[case::grandchild_globs_its_grandparent_by_super_chain_is_not_followed(
    "use std::collections::HashMap as Map;\nmod a { mod b { use super::super::*; #[derive(Schema)] pub struct Page; } }",
    false
)]
#[case::grandchild_globs_an_ancestor_by_crate_path_is_not_followed(
    "mod a { use std::collections::HashMap as Map; mod b { use crate::a::*; #[derive(Schema)] pub struct Page; } }",
    false
)]
#[case::ancestor_glob_chain_is_not_followed(
    "mod a { use std::collections::HashMap as Map; mod b { use crate::a::*; mod c { use super::*; #[derive(Schema)] pub struct Page; } } }",
    false
)]
#[case::self_super_glob_is_not_followed(
    "mod a { use std::collections::HashMap as Map; mod b { use self::super::*; #[derive(Schema)] pub struct Page; } }",
    false
)]
#[case::glob_of_a_non_ancestor_module_does_not_reach(
    "mod a { mod b { use std::collections::HashMap as Map; } mod c { use crate::a::b::*; #[derive(Schema)] pub struct Page; } }",
    false
)]
#[case::own_module(
    "mod a { use std::collections::HashMap as Map; #[derive(Schema)] pub struct Page; }",
    true
)]
#[case::the_binding_module_is_a_sibling(
    "mod a { use std::collections::HashMap as Map; }\nmod b { #[derive(Schema)] pub struct Page; }",
    false
)]
fn an_alias_is_in_scope_only_where_the_module_can_see_it(#[case] src: &str, #[case] visible: bool) {
    assert_eq!(
        alias_names(src, "Page").contains(&"Map".to_owned()),
        visible,
        "{src}"
    );
}

/// R98-M4-H1: the derive is in `v1`, so `v2`'s same-named struct (no derive)
/// does not hide `v1`'s `sj` alias, and `v1`'s alias does not reach `v2`.
#[rstest::rstest]
#[case::derive_module_keeps_its_alias(
    "mod v1 { use vespera::serde_json as sj; #[derive(Schema)] pub struct Page; }\nmod v2 { pub struct Page; }",
    true
)]
#[case::same_name_without_derive_is_not_the_derived_item(
    "mod v1 { use vespera::serde_json as sj; pub struct Page; }\nmod v2 { #[derive(Schema)] pub struct Page; }",
    false
)]
#[case::both_modules_derive_a_page_so_no_alias_applies_by_name(
    "mod v1 { use vespera::serde_json as sj; #[derive(Schema)] pub struct Page; }\nmod v2 { #[derive(Schema)] pub struct Page; }",
    false
)]
#[case::no_derived_item_falls_back_to_the_declaring_module(
    "mod v1 { use vespera::serde_json as sj; pub struct Page; }",
    true
)]
#[case::macro_expanded_derive_sees_the_whole_file(
    "mod v1 { use vespera::serde_json as sj; }",
    true
)]
fn a_same_named_module_item_does_not_narrow_the_alias_wrongly(
    #[case] src: &str,
    #[case] visible: bool,
) {
    assert_eq!(
        alias_names(src, "Page").contains(&"sj".to_owned()),
        visible,
        "{src}"
    );
}

/// R98-M4-M1 / R98-M4-H1 for the bare `use vespera::serde_json::Map;` import.
#[rstest::rstest]
#[case::sibling_module_does_not_inherit_it(
    "use vespera::serde_json::Map;\nmod child { #[derive(Schema)] pub struct Page { pub m: Map } }",
    false
)]
#[case::child_with_a_parent_glob_does_not_inherit_it(
    "use vespera::serde_json::Map;\nmod child { use super::*; #[derive(Schema)] pub struct Page; }",
    false
)]
#[case::derive_module_import_counts_despite_a_same_named_struct_elsewhere(
    "mod v1 { use vespera::serde_json::Map; #[derive(Schema)] pub struct Page; }\nmod v2 { pub struct Page; }",
    true
)]
#[case::import_in_the_module_without_the_derive_is_not_used(
    "mod v1 { use vespera::serde_json::Map; pub struct Page; }\nmod v2 { #[derive(Schema)] pub struct Page; }",
    false
)]
fn bare_map_import_follows_the_derived_module(#[case] src: &str, #[case] imported: bool) {
    assert_eq!(bare_map_import(src, "Page"), imported, "{src}");
}

/// `#[derive(Schema)]` is found by its last path segment, among other derives.
#[rstest::rstest]
#[case::plain("#[derive(Schema)] struct A;", true)]
#[case::qualified("#[derive(Debug, vespera::Schema)] struct A;", true)]
#[case::other_derive("#[derive(Debug)] struct A;", false)]
#[case::not_a_derive("#[serde(rename_all = \"camelCase\")] struct A;", false)]
fn derives_schema_reads_the_derive_list(#[case] src: &str, #[case] derives: bool) {
    let item = syn::parse_str::<syn::ItemStruct>(src).expect("the item parses");
    assert_eq!(derives_schema(&item.attrs), derives, "{src}");
}

/// R98-P4-L1: nested declaring items restore the outer one when they return.
#[test]
fn with_declaring_item_restores_the_outer_item() {
    use super::{DECLARING_ITEM, with_declaring_item};
    let read = || DECLARING_ITEM.with(|current| current.borrow().clone());
    assert_eq!(read(), None);
    with_declaring_item("Outer", || {
        assert_eq!(read().as_deref(), Some("Outer"));
        with_declaring_item("Inner", || assert_eq!(read().as_deref(), Some("Inner")));
        assert_eq!(read().as_deref(), Some("Outer"));
    });
    assert_eq!(read(), None);
}

/// R99-S-1: two modules derive a `Page`. Each derive sees its own module's alias
/// through its position; the name alone is ambiguous and applies none.
#[test]
fn a_derive_at_its_own_position_sees_its_own_module() {
    let src = "mod v1 { use vespera::serde_json as sj; #[derive(Schema)] pub struct Page; }\nmod v2 { use std::collections::HashMap as Map; #[derive(Schema)] pub struct Page; }";
    assert_eq!(alias_names_for(src, &at_nth(src, "Page", 0)), ["sj"]);
    assert_eq!(alias_names_for(src, &at_nth(src, "Page", 1)), ["Map"]);
    assert!(alias_names(src, "Page").is_empty(), "ambiguous by name");
}

/// R99-S-2: the bare `Map` of `v2`'s `Page` is `v2`'s own struct, not the
/// serde_json map `v1` imports, so `v2` gets no serde_json exemption.
#[test]
fn a_bare_map_import_stays_with_the_derive_module_by_position() {
    let src = "mod v1 { use serde_json::Map; #[derive(Schema)] pub struct Page { pub m: Map } }\nmod v2 { pub struct Map { pub x: u8 } #[derive(Schema)] pub struct Page { pub m: Map } }";
    assert!(bare_map_import_for(src, &at_nth(src, "Page", 0)));
    assert!(!bare_map_import_for(src, &at_nth(src, "Page", 1)));
    assert!(!bare_map_import(src, "Page"), "ambiguous by name");
}

/// A name the file does not declare has no scope (a derive from a macro body or
/// another file): the caller decides what that means.
#[test]
fn a_name_the_file_does_not_declare_has_no_scope() {
    let collector = collect("use vespera::serde_json as sj;");
    assert!(collector.scopes_of(&by_name("Holder")).is_none());
}

/// The names the derive `Page` of `src` inherits through its ancestors' globs,
/// as `(name, target)` pairs (`inherited_aliases` of its one module).
fn inherited_for_page(src: &str) -> Vec<(String, String)> {
    let collector = collect(src);
    let scopes = collector.scopes_of(&by_name("Page")).unwrap_or_default();
    match scopes.as_slice() {
        [scope] => collector
            .inherited_aliases(scope)
            .into_iter()
            .map(|found| (found.name, found.target))
            .collect(),
        _ => panic!("one module declares the derive: {src}"),
    }
}

/// R100 rule 2: the names an ancestor binds that a glob would bring into the
/// derive's module, and nothing the derive's module binds itself.
#[rstest::rstest]
#[case::parent_alias(
    "use std::collections::HashMap as Map;\nmod child { use super::*; #[derive(Schema)] pub struct Page; }",
    &[("Map", "std::collections::HashMap")]
)]
#[case::transitive_ancestor_chain(
    "mod a { use std::collections::HashMap as Map; mod b { use crate::a::*; mod c { use super::*; #[derive(Schema)] pub struct Page; } } }",
    &[("Map", "std::collections::HashMap")]
)]
#[case::crate_alias(
    "use vespera::serde_json as sj;\nmod child { use super::*; #[derive(Schema)] pub struct Page; }",
    &[("sj", "vespera::serde_json")]
)]
#[case::serde_json_map_import(
    "use serde_json::Map;\nmod child { use super::*; #[derive(Schema)] pub struct Page; }",
    &[("Map", "serde_json::Map")]
)]
#[case::same_name_serde_json_map_rename(
    "use serde_json::Map as Map;\nmod child { use super::*; #[derive(Schema)] pub struct Page; }",
    &[("Map", "serde_json::Map")]
)]
#[case::sea_orm_json_value(
    "use sea_orm::JsonValue;\nmod child { use super::*; #[derive(Schema)] pub struct Page; }",
    &[("JsonValue", "sea_orm::JsonValue")]
)]
#[case::serde_json_value_as_json_value(
    "use serde_json::Value as JsonValue;\nmod child { use super::*; #[derive(Schema)] pub struct Page; }",
    &[("JsonValue", "serde_json::Value")]
)]
#[case::std_item_without_alias_is_not_one(
    "use std::collections::HashMap;\nmod child { use super::*; #[derive(Schema)] pub struct Page; }",
    &[]
)]
#[case::user_map_is_not_serde_json(
    "use crate::game::Map;\nmod child { use super::*; #[derive(Schema)] pub struct Page; }",
    &[]
)]
#[case::user_json_value_is_not_sea_orm(
    "use models::JsonValue;\nmod child { use super::*; #[derive(Schema)] pub struct Page; }",
    &[]
)]
#[case::rename_to_another_name_is_not_serde_json_map(
    "use serde_json::Map as Json;\nmod child { use super::*; #[derive(Schema)] pub struct Page; }",
    &[]
)]
#[case::the_module_binds_the_name_itself(
    "use std::collections::HashMap as Map;\nmod child { use std::collections::BTreeMap as Map; use super::*; #[derive(Schema)] pub struct Page; }",
    &[]
)]
#[case::the_module_declares_the_name_itself(
    "use std::collections::HashMap as Map;\nmod child { pub struct Map; use super::*; #[derive(Schema)] pub struct Page; }",
    &[]
)]
#[case::a_non_ancestor_glob_is_not_followed(
    "mod a { mod b { use std::collections::HashMap as Map; } mod c { use crate::a::b::*; #[derive(Schema)] pub struct Page; } }",
    &[]
)]
#[case::a_glob_climbing_past_the_crate_root_is_ignored(
    "use std::collections::HashMap as Map;
mod child { use super::super::*; #[derive(Schema)] pub struct Page; }",
    &[]
)]
#[case::an_alias_reached_by_two_globs_is_listed_once(
    "use std::collections::HashMap as Map;\nmod child { use super::*; use self::super::*; #[derive(Schema)] pub struct Page; }",
    &[("Map", "std::collections::HashMap")]
)]
#[case::vespera_serde_json_map_import_keeps_the_written_path(
    "use vespera::serde_json::Map;\nmod child { use super::*; #[derive(Schema)] pub struct Page; }",
    &[("Map", "vespera::serde_json::Map")]
)]
#[case::an_intermediate_module_declaration_shadows_the_root_alias(
    "use serde_json::Map;\nmod a { pub struct Map { pub x: u8 } use super::*; pub mod b { use super::*; #[derive(Schema)] pub struct Page; } }",
    &[]
)]
#[case::an_intermediate_module_binding_shadows_the_root_alias(
    "use serde_json::Map;\nmod a { use crate::game::Map; use super::*; mod b { use super::*; #[derive(Schema)] pub struct Page; } }",
    &[]
)]
fn a_glob_brings_in_only_the_ancestor_names_a_field_could_name(
    #[case] src: &str,
    #[case] expected: &[(&str, &str)],
) {
    let expected: Vec<(String, String)> = expected
        .iter()
        .map(|(name, target)| ((*name).to_owned(), (*target).to_owned()))
        .collect();
    assert_eq!(inherited_for_page(src), expected, "{src}");
}

/// The compile errors of a field type `ty` of the derive `Page` of `src`, with
/// the type parameters `generics` (which shadow a name of the same spelling).
fn loud_errors(src: &str, ty: &str, generics: &[&str]) -> Vec<String> {
    use super::inherited::inherited_errors;
    let collector = collect(src);
    let scopes = collector.scopes_of(&by_name("Page")).unwrap_or_default();
    let inherited = match scopes.as_slice() {
        [scope] => collector.inherited_aliases(scope),
        _ => Vec::new(),
    };
    let ty: syn::Type = syn::parse_str(ty).expect("the type parses");
    let generics: std::collections::HashSet<String> = generics
        .iter()
        .map(|generic| (*generic).to_owned())
        .collect();
    inherited_errors(&ty, &generics, &inherited)
        .iter()
        .map(ToString::to_string)
        .collect()
}

#[test]
fn a_field_rooting_an_inherited_alias_names_the_import_and_its_module() {
    let src = "mod a { use std::collections::HashMap as Map; mod b { use super::*; #[derive(Schema)] pub struct Page; } }";
    assert_eq!(
        loud_errors(src, "Vec<Map<String, u8>>", &[]),
        [
            "`Map` here comes from the glob import of `use std::collections::HashMap as Map` in module `a`; vespera does not follow aliases through glob imports - write the full path (`std::collections::HashMap`) or import it in this module"
        ]
    );
}

#[test]
fn an_inherited_alias_of_the_crate_root_says_so() {
    let src = "use std::collections::HashMap as Map;\nmod child { use super::*; #[derive(Schema)] pub struct Page; }";
    let errors = loud_errors(src, "Map<String, u8>", &[]);
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(
        errors[0].contains("`use std::collections::HashMap as Map` in the crate root;"),
        "{errors:?}"
    );
}

#[test]
fn a_generic_parameter_or_a_leading_colon_path_is_not_the_inherited_name() {
    let src = "use std::collections::HashMap as Map;\nmod child { use super::*; #[derive(Schema)] pub struct Page; }";
    assert_eq!(
        loud_errors(src, "Map<u8, u8>", &["Map"]),
        Vec::<String>::new()
    );
    assert_eq!(loud_errors(src, "::Map", &[]), Vec::<String>::new());
    assert_eq!(loud_errors(src, "Other", &[]), Vec::<String>::new());
}

/// A stored item keeps its text as stored: inside a declaring item the call-site
/// file's alias (`sj` here) is not applied, while outside one it is resolved
/// (R101-SCOPE-5: the aliases are injected, so the test fails if the
/// declaring-item short-circuit is removed).
#[test]
fn a_stored_item_keeps_its_text_under_the_call_site_path() {
    let path: syn::Path = syn::parse_quote!(sj::Map);
    let segments = |path: &syn::Path| -> Vec<String> {
        path.segments
            .iter()
            .map(|segment| segment.ident.to_string())
            .collect()
    };
    let aliases = || vec![("sj".to_owned(), "vespera::serde_json".to_owned())].into();
    let kept = super::with_declaring_item("Stored", || super::call_site_path_with(&path, aliases));
    assert!(matches!(kept, std::borrow::Cow::Borrowed(_)));
    assert_eq!(segments(&kept), ["sj", "Map"]);
    let resolved = super::call_site_path_with(&path, aliases);
    assert!(matches!(resolved, std::borrow::Cow::Owned(_)));
    assert_eq!(segments(&resolved), ["vespera", "serde_json", "Map"]);
}

/// Coverage of the three glob / own-binding shapes the inherited-name walk and the
/// serde_json visibility check read: a plain `use` in the derive's own module
/// (its name is an own binding, not a candidate), an external crate's glob in an
/// ancestor (binds nothing vespera follows), and a `self::`-rooted glob (the
/// module's own `self`, climbed back to its parent).
#[rstest::rstest]
#[case::a_plain_use_in_the_derive_module_is_an_own_binding(
    "use std::collections::HashMap as Map;\nmod child { use std::fmt::Debug; use super::*; #[derive(Schema)] pub struct Page; }",
    &[("Map", "std::collections::HashMap")]
)]
#[case::an_external_glob_in_an_ancestor_binds_nothing_followed(
    "mod a { use std::collections::HashMap as Map; use some_crate::*; mod b { use super::*; #[derive(Schema)] pub struct Page; } }",
    &[("Map", "std::collections::HashMap")]
)]
#[case::a_self_rooted_glob_reaches_the_parent(
    "mod a { use std::collections::HashMap as Map; mod b { use self::super::*; #[derive(Schema)] pub struct Page; } }",
    &[("Map", "std::collections::HashMap")]
)]
fn a_glob_shape_brings_in_only_what_it_names(#[case] src: &str, #[case] expected: &[(&str, &str)]) {
    let expected: Vec<(String, String)> = expected
        .iter()
        .map(|(name, target)| ((*name).to_owned(), (*target).to_owned()))
        .collect();
    assert_eq!(inherited_for_page(src), expected, "{src}");
}

/// A serde_json `Map` glob of the module's own `self::super` parent is not
/// followed (the ancestor glob rule), so the bare `Map` is not serde_json's there.
#[test]
fn a_self_rooted_ancestor_glob_does_not_import_serde_json_map() {
    let src = "use vespera::serde_json::Map;\nmod child { use self::super::*; #[derive(Schema)] pub struct Page; }";
    assert!(!bare_map_import(src, "Page"), "{src}");
}

/// What `resolve_file_aliases` pre-resolves for the derive `Page` of `src`: whether
/// its bare `Map` is serde_json's (`binds_bare_map`) and the full path its bare
/// `JsonValue` stands for (`bare_json_value_target`), as `(map, json_value)`.
fn pre_resolved_for_page(src: &str) -> (bool, Option<String>) {
    let collector = collect(src);
    let scopes = collector.scopes_of(&by_name("Page")).unwrap_or_default();
    let json_value = collector.bare_json_value_target(&scopes).map(|path| {
        path.segments
            .iter()
            .map(|segment| segment.ident.to_string())
            .collect::<Vec<_>>()
            .join("::")
    });
    (collector.binds_bare_map(&scopes), json_value)
}

/// R101-SCOPE-3: a bare `Map` / `JsonValue` the derive's own module binds to
/// serde_json or SeaORM is pre-resolved (a serde_json glob too, unless the module
/// declares its own `Map`); a crate's glob or a user item of the name is not.
#[rstest::rstest]
#[case::explicit_serde_json_map(
    "mod child { use serde_json::Map; #[derive(Schema)] pub struct Page; }",
    (true, None)
)]
#[case::serde_json_glob_map(
    "mod child { use serde_json::*; #[derive(Schema)] pub struct Page; }",
    (true, None)
)]
#[case::serde_json_glob_shadowed_by_an_own_map(
    "mod child { use serde_json::*; pub struct Map { pub x: u8 } #[derive(Schema)] pub struct Page; }",
    (false, None)
)]
#[case::crate_glob_map_is_not_pre_resolved(
    "mod child { use crate::models::*; #[derive(Schema)] pub struct Page; }",
    (false, None)
)]
#[case::sea_orm_json_value(
    "mod child { use sea_orm::JsonValue; #[derive(Schema)] pub struct Page; }",
    (false, Some("sea_orm::JsonValue".to_owned()))
)]
#[case::sea_orm_prelude_json_value(
    "mod child { use sea_orm::prelude::JsonValue; #[derive(Schema)] pub struct Page; }",
    (false, Some("sea_orm::prelude::JsonValue".to_owned()))
)]
#[case::serde_json_value_renamed_to_json_value(
    "mod child { use serde_json::Value as JsonValue; #[derive(Schema)] pub struct Page; }",
    (false, Some("serde_json::Value".to_owned()))
)]
#[case::sea_orm_glob_json_value(
    "mod child { use sea_orm::*; #[derive(Schema)] pub struct Page; }",
    (false, Some("sea_orm::JsonValue".to_owned()))
)]
#[case::crate_json_value_is_not_pre_resolved(
    "mod child { use models::JsonValue; #[derive(Schema)] pub struct Page; }",
    (false, None)
)]
fn a_bare_map_or_json_value_is_pre_resolved_as_the_module_binds_it(
    #[case] src: &str,
    #[case] expected: (bool, Option<String>),
) {
    assert_eq!(pre_resolved_for_page(src), expected, "{src}");
}
