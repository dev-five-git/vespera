//! Unit tests of the `serde_json::Map` / crate-alias leaf helpers (the sidecar of
//! `map_leaf`).

use rstest::rstest;

use super::*;

fn parse_ty(src: &str) -> Type {
    syn::parse_str::<Type>(src).expect("valid type")
}

/// A lazy import that must never be read: qualified spellings decide alone.
fn unread() -> BareImports {
    LazyCell::new(Box::new(|| {
        panic!("a qualified path does not read the file")
    }))
}

/// A bare-name import that holds both names.
fn imported() -> BareImports {
    LazyCell::new(Box::new(|| BareNames {
        map: true,
        json_value: true,
    }))
}

fn not_imported() -> BareImports {
    LazyCell::new(Box::new(BareNames::default))
}

/// A crate-alias import that already holds `aliases`.
fn aliased(aliases: &[(&str, &str)]) -> CrateAliasImport {
    let owned: Vec<(String, String)> = aliases
        .iter()
        .map(|(alias, name)| ((*alias).to_string(), (*name).to_string()))
        .collect();
    LazyCell::new(Box::new(move || owned.clone()) as AliasReader)
}

fn crate_aliases_of(src: &str) -> Vec<(String, String)> {
    let file: syn::File = syn::parse_str(src).expect("valid file");
    let mut collector = UseCollector::default();
    collector.visit_file(&file);
    collector.crate_aliases(None)
}

#[rstest]
#[case::crate_alias("use vespera::serde_json as sj;", &[("sj", "vespera::serde_json")])]
#[case::self_alias_in_group("use vespera::serde_json::{self as sj};", &[("sj", "vespera::serde_json")])]
#[case::crate_root_alias("use serde_json as sj;", &[("sj", "serde_json")])]
#[case::extern_crate_alias("extern crate serde_json as sj;", &[("sj", "serde_json")])]
#[case::crate_rooted_alias("use crate::serde_json as sj;", &[])]
#[case::user_module_alias("use vespera::models as m;", &[])]
#[case::plain_import("use serde_json::Map;", &[])]
#[case::crate_rooted_serde_json_alias("use crate::serde_json as sj;", &[])]
#[case::self_rooted_extern_alias("use self::serde_json::{self as sj};", &[])]
#[case::std_module_alias("use std::time as st;", &[("st", "std::time")])]
#[case::core_module_in_group("use core::{time as ct};", &[("ct", "core::time")])]
#[case::std_root_alias("use std as s;", &[("s", "std")])]
#[case::std_module_self_alias("use std::time::{self as t};", &[("t", "std::time")])]
#[case::std_root_self_alias("use std::{self as s};", &[("s", "std")])]
#[case::std_item_alias("use std::time::Duration as D;", &[("D", "std::time::Duration")])]
#[case::crate_rooted_std_alias("use crate::std::time as st;", &[])]
// R95-MR4-L1: an alias the file declares as an item of its own is not an alias.
#[case::std_alias_of_a_declared_struct(
    "use std::collections::HashMap as Map;\nstruct Map { v: u8 }",
    &[]
)]
// R96-M4-L2: the exclusion is scoped to the module that holds the `use` and
// declares the name, so another module's `Map` does not drop the alias.
#[case::alias_kept_beside_a_child_module_declaring_it(
    "use std::collections::HashMap as Map;\nmod other { mod Map {} }",
    &[("Map", "std::collections::HashMap")]
)]
#[case::alias_beside_a_sibling_module_declaring_it(
    "mod db { use std::collections::HashMap as Map; }\npub mod models { pub struct Map; }",
    &[("Map", "std::collections::HashMap")]
)]
#[case::alias_dropped_by_its_own_module_declaration(
    "mod db { use std::collections::HashMap as Map; struct Map; }",
    &[]
)]
#[case::std_alias_beside_other_declarations(
    "use std::collections::HashMap as Map;\nmod other { enum E {} union U { a: u8 } type T = u8; trait Tr {} }",
    &[("Map", "std::collections::HashMap")]
)]
fn crate_aliases_bind_serde_json_extern_and_std_items(
    #[case] src: &str,
    #[case] expected: &[(&str, &str)],
) {
    let expected: Vec<(String, String)> = expected
        .iter()
        .map(|(alias, name)| ((*alias).to_string(), (*name).to_string()))
        .collect();
    assert_eq!(crate_aliases_of(src), expected, "{src}");
}

/// A raw-ident use segment (`use std::r#try as t`) is stored as `r#try`
/// in the alias target: the rewrite names the raw identifier instead of
/// panicking in `Ident::new` (round-85 MR4-L2).
#[test]
fn resolve_names_a_raw_ident_segment_of_an_alias_target() {
    let aliases = aliased(&[("t", "std::r#try")]);
    let resolved = through_crate_alias(&parse_ty("t::Foo"), &aliases);
    assert_eq!(
        quote::quote!(#resolved).to_string().replace(' ', ""),
        "std::r#try::Foo"
    );
}

/// The qualified self's `position` follows the root it sits in: in
/// `<T as sj::Tr>::X` the trait path is `sj::Tr`, which grows to
/// `vespera::serde_json::Tr`, so `as` must still bound the whole trait path
/// (round-85 MR4-L2 nit).
#[test]
fn alias_rewrite_moves_the_qualified_self_position_with_a_grown_root() {
    let mut ty = parse_ty("<T as sj::Tr>::X");
    let aliases = vec![("sj".to_string(), "vespera::serde_json".to_string())];
    AliasRewriter(&aliases).visit_type_mut(&mut ty);
    let out = quote::quote!(#ty).to_string();
    assert!(out.contains("as vespera :: serde_json :: Tr >"), "{out}");
}

/// Every aliased root the stored derive text names is rewritten: a type
/// inside a `#[schema(..)]` token list, a trait bound (generic, `where`,
/// `dyn`) and a plain field type alike (R83-MR4-2). The text is re-parsed in
/// whichever file the `vespera!` expansion sits in, so none may keep `sj`.
#[test]
fn resolve_rewrites_attribute_tokens_and_trait_bounds() {
    let mut input: syn::DeriveInput = syn::parse_quote! {
        struct S<T: sj::Trait> where T: sj::Other {
            #[schema(value_type = sj::Value)]
            v: u8,
            #[serde(into = "sj::Dto")]
            w: u8,
            d: Box<dyn sj::Trait>,
            t: T,
        }
    };
    let aliases = vec![("sj".to_string(), "serde_json".to_string())];
    AliasRewriter(&aliases).visit_derive_input_mut(&mut input);
    let out = quote::ToTokens::to_token_stream(&input).to_string();
    assert!(out.contains("T : serde_json :: Trait"), "{out}");
    assert!(out.contains("T : serde_json :: Other"), "{out}");
    assert!(out.contains("dyn serde_json :: Trait"), "{out}");
    assert!(out.contains("value_type = serde_json :: Value"), "{out}");
    assert!(out.contains("into = \"serde_json :: Dto\""), "{out}");
    assert!(!out.contains("sj"), "{out}");
}

#[rstest]
#[case::value_through_alias("sj::Value", "serde_json::Value")]
#[case::map_through_alias("sj::Map<String, u8>", "serde_json::Map<String,u8>")]
#[case::unaliased_root("chrono::Utc", "chrono::Utc")]
#[case::bare_alias_name("sj", "sj")]
fn through_crate_alias_renames_the_root(#[case] src: &str, #[case] expected: &str) {
    let aliases = aliased(&[("sj", "serde_json")]);
    let resolved = through_crate_alias(&parse_ty(src), &aliases);
    assert_eq!(
        quote::quote!(#resolved).to_string().replace(' ', ""),
        expected
    );
}

#[test]
fn through_crate_alias_leaves_a_non_path_type_alone() {
    let aliases = aliased(&[("sj", "serde_json")]);
    let tuple = parse_ty("(sj::Value, u8)");
    let resolved = through_crate_alias(&tuple, &aliases);
    assert_eq!(
        quote::quote!(#resolved).to_string(),
        quote::quote!(#tuple).to_string()
    );
}

#[test]
fn serde_json_map_is_exempt_through_any_serde_json_path() {
    let unread = unread();
    assert!(is_serde_json_map_leaf(
        &parse_ty("serde_json::Map<String, u8>"),
        &unread
    ));
    assert!(is_serde_json_map_leaf(
        &parse_ty("vespera::serde_json::Map<String, serde_json::Value>"),
        &unread
    ));
    assert!(is_serde_json_map_leaf(
        &parse_ty("::serde_json::Map"),
        &unread
    ));
    assert!(is_serde_json_map_leaf(
        &parse_ty("serde_json::map::Map<String, u8>"),
        &unread
    ));
    assert!(!is_serde_json_map_leaf(&parse_ty("foo::Map"), &unread));
    // A `serde_json` segment under `crate` / `self` / `super` is a module of
    // the call-site crate, not the external crate.
    assert!(!is_serde_json_map_leaf(
        &parse_ty("crate::serde_json::Map<String, u8>"),
        &unread
    ));
    assert!(!is_serde_json_map_leaf(
        &parse_ty("self::serde_json::Map"),
        &unread
    ));
    assert!(!is_serde_json_map_leaf(
        &parse_ty("super::serde_json::Map"),
        &unread
    ));
    assert!(!is_serde_json_map_leaf(
        &parse_ty("&serde_json::Map"),
        &unread
    ));
}

#[test]
fn bare_map_is_exempt_only_when_the_file_imports_it() {
    assert!(is_serde_json_map_leaf(
        &parse_ty("Map<String, u8>"),
        &imported()
    ));
    assert!(!is_serde_json_map_leaf(
        &parse_ty("Map<String, u8>"),
        &not_imported()
    ));
}

#[test]
fn bare_imports_read_no_file_without_a_call_site() {
    // Unit tests have no call-site file, so no import is found.
    let bare = bare_imports(DeriveSite::named("Page"));
    assert!(!bare.map && !bare.json_value);
}

/// A bare `std` / `core` item alias expands to the item (its generic
/// arguments move onto it); a bare crate alias and an unaliased name stay.
#[rstest::rstest]
#[case::std_item_with_arguments("Map<String, u8>", "std :: collections :: HashMap < String , u8 >")]
#[case::std_item("D", "std :: time :: Duration")]
#[case::bare_crate_alias("sj", "sj")]
#[case::crate_alias_path("sj::Map", "serde_json :: Map")]
#[case::unaliased("Other", "Other")]
fn bare_alias_expands_only_to_a_std_item(#[case] src: &str, #[case] expected: &str) {
    let aliases = [
        ("Map".to_string(), "std::collections::HashMap".to_string()),
        ("D".to_string(), "std::time::Duration".to_string()),
        ("sj".to_string(), "serde_json".to_string()),
    ];
    let resolved = through_crate_alias(&parse_ty(src), &aliases);
    assert_eq!(quote::quote!(#resolved).to_string(), expected);
}

/// `expand_std_aliases` rewrites a std alias anywhere in the type and leaves a
/// crate alias as written.
#[test]
fn expand_std_aliases_rewrites_nested_std_aliases_only() {
    let aliases = [
        ("Map".to_string(), "std::collections::HashMap".to_string()),
        ("sj".to_string(), "serde_json".to_string()),
    ];
    let expanded = expand_std_aliases(&parse_ty("Vec<Map<sj::Key, u8>>"), &aliases);
    assert_eq!(
        quote::quote!(#expanded).to_string(),
        "Vec < std :: collections :: HashMap < sj :: Key , u8 > >"
    );
}

#[test]
fn resolve_path_with_renames_only_an_aliased_root() {
    let aliases = [("sj".to_string(), "serde_json".to_string())];
    let sj_path: syn::Path = syn::parse_str("sj::Map").unwrap();
    let resolved = resolve_path_with(&sj_path, &aliases);
    assert!(matches!(resolved, Cow::Owned(_)));
    assert_eq!(quote::quote!(#resolved).to_string(), "serde_json :: Map");
    let plain: syn::Path = syn::parse_str("chrono::Utc").unwrap();
    assert!(matches!(
        resolve_path_with(&plain, &aliases),
        Cow::Borrowed(_)
    ));
}

#[test]
fn std_module_alias_expands_to_the_whole_module_path() {
    // `use std::time as st;` binds a module: `st::Duration` is std's Duration.
    let aliases = crate_aliases_of("use std::time as st;");
    let duration = parse_ty("st::Duration");
    let resolved = through_crate_alias(&duration, &aliases);
    assert_eq!(
        quote::quote!(#resolved).to_string().replace(' ', ""),
        "std::time::Duration"
    );
}

/// R82-P4-L1: the derive rewrites the aliased roots of its field types to
/// the crates they name in the file that declares the struct; a root the
/// file does not alias is kept.
#[test]
fn resolve_file_aliases_rewrites_the_declaring_files_roots() {
    let path = std::env::temp_dir().join(format!("vespera-resolve-{}.rs", std::process::id()));
    std::fs::write(
        &path,
        "use vespera::serde_json as sj;\nuse std::time as st;\n",
    )
    .unwrap();
    let mut input: syn::DeriveInput = syn::parse_str(
        "struct Page { extra: Option<sj::Map<String, st::Duration>>, plain: chrono::Utc }",
    )
    .unwrap();
    resolve_file_aliases(&mut input, Some(&path));
    std::fs::remove_file(&path).unwrap();
    let text = quote::quote!(#input).to_string().replace(' ', "");
    assert!(
        text.contains("vespera::serde_json::Map<String,std::time::Duration>"),
        "{text}"
    );
    assert!(text.contains("chrono::Utc"), "{text}");
}

/// R95-MR4-L1: a type parameter of the derived item named like a std alias
/// of the file stays the parameter (the stored definition would otherwise
/// lose it), while the same name outside the generics is still rewritten.
#[test]
fn resolve_file_aliases_keeps_a_generic_parameter_named_like_a_std_alias() {
    let path = std::env::temp_dir().join(format!("vespera-generic-{}.rs", std::process::id()));
    std::fs::write(&path, "use std::collections::HashMap as Map;\n").unwrap();
    let mut generic: syn::DeriveInput = syn::parse_str("struct Holder<Map> { m: Map }").unwrap();
    let mut plain: syn::DeriveInput = syn::parse_str("struct Page { m: Map }").unwrap();
    resolve_file_aliases(&mut generic, Some(&path));
    resolve_file_aliases(&mut plain, Some(&path));
    std::fs::remove_file(&path).unwrap();
    let generic = quote::quote!(#generic).to_string().replace(' ', "");
    let plain = quote::quote!(#plain).to_string().replace(' ', "");
    assert!(generic.contains("m:Map"), "{generic}");
    assert!(!generic.contains("HashMap"), "{generic}");
    assert!(plain.contains("std::collections::HashMap"), "{plain}");
}

/// The memo answers a file's aliases from its path and mtime: a second
/// call on the same file is a hit, another file is read on its own.
#[test]
fn memoized_crate_aliases_are_keyed_by_file() {
    let dir = std::env::temp_dir();
    let with_alias = dir.join(format!("vespera-memo-{}-a.rs", std::process::id()));
    let without = dir.join(format!("vespera-memo-{}-b.rs", std::process::id()));
    std::fs::write(&with_alias, "use vespera::serde_json as sj;\n").unwrap();
    std::fs::write(&without, "use crate::game::Map;\n").unwrap();
    let expected = vec![("sj".to_string(), "vespera::serde_json".to_string())];
    assert_eq!(memoized_crate_aliases(Some(&with_alias)), expected);
    assert_eq!(memoized_crate_aliases(Some(&with_alias)), expected);
    assert_eq!(memoized_crate_aliases(Some(&without)), Vec::new());
    assert_eq!(memoized_crate_aliases(None), Vec::new());
    std::fs::remove_file(&with_alias).unwrap();
    std::fs::remove_file(&without).unwrap();
}

/// R80-MR4-L1: an edit that changes the length but restores the mtime (a
/// coarse-timestamp filesystem, a `cp -p`) is not answered from the memo.
#[test]
fn memoized_crate_aliases_notice_an_edit_that_keeps_the_mtime() {
    let path = std::env::temp_dir().join(format!("vespera-memo-{}-c.rs", std::process::id()));
    std::fs::write(&path, "use vespera::serde_json as sj;\n").unwrap();
    let original = std::fs::metadata(&path).unwrap().modified().unwrap();
    file_cache::bump_epoch();
    let before = vec![("sj".to_string(), "vespera::serde_json".to_string())];
    assert_eq!(memoized_crate_aliases(Some(&path)), before);

    std::fs::write(&path, "use vespera::serde_json as renamed;\n").unwrap();
    std::fs::File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_modified(original)
        .unwrap();
    file_cache::bump_epoch();
    let after = vec![("renamed".to_string(), "vespera::serde_json".to_string())];
    assert_eq!(memoized_crate_aliases(Some(&path)), after);
    std::fs::remove_file(&path).unwrap();
}

#[test]
fn crate_alias_import_reads_no_file_without_a_call_site() {
    // Unit tests have no call-site file, so no alias is found.
    assert!(crate_alias_import(&HashSet::new(), DeriveSite::named("Page")).is_empty());
}

/// A generic parameter named like an alias shadows it, and only that alias
/// (R96-M4-L1): `struct Holder<Text> { t: Text }` must not assert the std item.
#[test]
fn drop_generic_aliases_keeps_only_the_aliases_no_parameter_shadows() {
    let generics: HashSet<String> = HashSet::from(["Text".to_string(), "'a".to_string()]);
    let aliases = vec![
        ("Text".to_string(), "std::ffi::OsString".to_string()),
        ("Map".to_string(), "std::collections::HashMap".to_string()),
    ];
    assert_eq!(
        drop_generic_aliases(aliases, &generics),
        vec![("Map".to_string(), "std::collections::HashMap".to_string())]
    );
}

#[rstest]
#[case::plain("use serde_json::Map;", true)]
#[case::group("use serde_json::{Map, Value};", true)]
#[case::re_export("use vespera::serde_json::Map;", true)]
#[case::leading_colons("use ::serde_json::Map;", true)]
#[case::inline_module("mod models { use serde_json::Map; }", true)]
#[case::user_map("use crate::game::Map;", false)]
#[case::other_name_from_serde_json("use serde_json::Value;", false)]
#[case::renamed("use serde_json::Map as Json;", false)]
#[case::same_name_rename("use serde_json::Map as Map;", true)]
#[case::same_name_rename_re_export("use vespera::serde_json::{Map as Map};", true)]
#[case::same_name_rename_of_user_map("use crate::game::Map as Map;", false)]
#[case::renamed_value_as_map("use serde_json::Value as Map;", false)]
#[case::glob("use serde_json::*;", true)]
#[case::glob_of_user_prelude("use crate::prelude::*;", true)]
#[case::prelude_re_export("mod prelude { pub use serde_json::Map; }", true)]
#[case::crate_alias("use serde_json as sj; use sj::Map;", true)]
#[case::self_alias_in_group("use serde_json::{self as sj}; use sj::Map;", true)]
#[case::self_alias_of_re_export("use vespera::serde_json::{self as sj}; use sj::Map;", true)]
#[case::re_exported_crate_alias("use vespera::serde_json as sj; use sj::Map;", true)]
#[case::extern_crate_alias("extern crate serde_json as sj; use sj::Map;", true)]
#[case::crate_alias_of_other_name("use serde_json as sj; use sj::Value;", false)]
#[case::unknown_alias("use sj::Map;", false)]
#[case::extern_crate_without_alias("extern crate serde_json;", false)]
#[case::crate_rooted_map("use crate::serde_json::Map;", false)]
#[case::crate_rooted_group("use crate::serde_json::{Map, Value};", false)]
#[case::self_rooted_map("use self::serde_json::Map;", false)]
#[case::super_rooted_map("mod m { use super::serde_json::Map; }", false)]
#[case::crate_rooted_same_name_rename("use crate::serde_json::Map as Map;", false)]
#[case::crate_rooted_self_alias_then_map(
    "use crate::serde_json::{self as sj}; use sj::Map;",
    false
)]
#[case::crate_rooted_crate_alias_then_map("use crate::serde_json as sj; use sj::Map;", false)]
#[case::fn_body("fn build() { use serde_json::Map; }", true)]
#[case::block_body("fn build() { { use serde_json::Map; } }", true)]
#[case::declared_out_of_line("mod models;", false)]
#[case::not_a_use("struct Map;", false)]
fn import_of_map_from_serde_json(#[case] src: &str, #[case] imports: bool) {
    let file: syn::File = syn::parse_str(src).expect("valid file");
    let mut collector = UseCollector::default();
    collector.visit_file(&file);
    assert_eq!(collector.imports_serde_json_map(None), imports, "{src}");
}

/// The call-site file's crate aliases are read from the same file (the
/// `use vespera::serde_json as sj;` line is found; no file gives none).
#[test]
fn call_site_file_crate_aliases_are_read() {
    let file = std::env::temp_dir().join(format!("vespera-crate-alias-{}.rs", std::process::id()));
    std::fs::write(
        &file,
        "use vespera::serde_json as sj;
",
    )
    .unwrap();
    assert_eq!(
        crate_aliases_at(Some(&file)),
        vec![("sj".to_string(), "vespera::serde_json".to_string())]
    );
    assert_eq!(crate_aliases_at(None), Vec::new());
    std::fs::remove_file(&file).unwrap();
}

#[test]
fn call_site_file_is_read_for_its_import() {
    let dir = std::env::temp_dir();
    let pid = std::process::id();
    let serde_file = dir.join(format!("vespera-map-leaf-{pid}-serde.rs"));
    let user_file = dir.join(format!("vespera-map-leaf-{pid}-user.rs"));
    std::fs::write(&serde_file, "use serde_json::Map;\n").unwrap();
    std::fs::write(&user_file, "use crate::game::Map;\n").unwrap();
    assert!(bare_names_at(Some(&serde_file), None).map);
    assert!(!bare_names_at(Some(&user_file), None).map);
    assert!(!bare_names_at(Some(&dir.join("missing.rs")), None).map);
    assert!(!bare_names_at(None, None).map);
    std::fs::remove_file(&serde_file).unwrap();
    std::fs::remove_file(&user_file).unwrap();
}

/// The bare `JsonValue` import rules (see `imports_json_value`).
#[rstest::rstest]
#[case::sea_orm_import("use sea_orm::JsonValue;\n", true)]
#[case::sea_orm_prelude_import("use sea_orm::prelude::JsonValue;\n", true)]
#[case::serde_json_value_rename("use serde_json::Value as JsonValue;\n", true)]
#[case::glob_is_lenient("use sea_orm::prelude::*;\n", true)]
#[case::user_module_import("use crate::models::JsonValue;\n", false)]
#[case::user_module_path_import("use models::JsonValue;\n", false)]
#[case::other_rename("use sea_orm::JsonValue as Json;\n", false)]
#[case::no_import("struct S;\n", false)]
fn bare_json_value_import_follows_the_use_items(#[case] src: &str, #[case] imported: bool) {
    let dir = tempfile::TempDir::new().expect("temp dir");
    let file = dir.path().join("call_site.rs");
    std::fs::write(&file, src).unwrap();
    assert_eq!(
        bare_names_at(Some(&file), None).json_value,
        imported,
        "{src}"
    );
}

/// R97-MR4-M1 / R98-M4-M1: a `use ... as Map` binds only in the module it sits
/// in. A derive in a sibling module keeps its `Map` (the user type there), and a
/// module nested under the binding's module sees it only through `use super::*;`
/// (a `use` is not inherited by a child module).
#[test]
fn resolve_file_aliases_applies_an_alias_only_where_it_is_visible() {
    let path = std::env::temp_dir().join(format!("vespera-scope-{}.rs", std::process::id()));
    std::fs::write(
        &path,
        "use std::collections::HashMap as Top;
         mod db { use std::collections::HashMap as Map; }
         mod models { pub struct Page { pub m: Map, pub t: Top } }
         mod store { use std::collections::HashMap as Map; pub struct Shelf { pub m: Map } }
         mod inherits { use super::*; pub struct Pantry { pub t: Top } }
",
    )
    .unwrap();
    let mut sibling: syn::DeriveInput = syn::parse_str("struct Page { m: Map, t: Top }").unwrap();
    let mut same: syn::DeriveInput = syn::parse_str("struct Shelf { m: Map }").unwrap();
    let mut glob: syn::DeriveInput = syn::parse_str("struct Pantry { t: Top }").unwrap();
    resolve_file_aliases(&mut sibling, Some(&path));
    resolve_file_aliases(&mut same, Some(&path));
    resolve_file_aliases(&mut glob, Some(&path));
    std::fs::remove_file(&path).unwrap();
    let sibling = quote::quote!(#sibling).to_string().replace(' ', "");
    let same = quote::quote!(#same).to_string().replace(' ', "");
    let glob = quote::quote!(#glob).to_string().replace(' ', "");
    assert!(sibling.contains("m:Map"), "{sibling}");
    assert!(!sibling.contains("m:std"), "{sibling}");
    assert!(sibling.contains("t:Top"), "{sibling}");
    assert!(!sibling.contains("t:std"), "{sibling}");
    assert!(same.contains("m:std::collections::HashMap"), "{same}");
    // `inherits` reaches `Top` only through `use super::*;`, which is not followed (R100).
    assert!(glob.contains("t:Top"), "{glob}");
    assert!(!glob.contains("t:std"), "{glob}");
}

/// R97-MR4-L1: a bare `Map` imported from serde_json in one module does not
/// exempt a user `Map` leaf of a derive in a sibling module.
#[test]
fn bare_serde_json_map_import_is_read_only_in_its_module() {
    let dir = tempfile::TempDir::new().expect("temp dir");
    let file = dir.path().join("scoped_map.rs");
    std::fs::write(
        &file,
        "mod db { use serde_json::Map; }\nmod models { pub struct Page { pub m: Map } }\n",
    )
    .unwrap();
    assert!(!bare_names_at(Some(&file), Some(&DeriveSite::named("Page"))).map);
    // A derive the file does not declare sees the whole file (the fallback).
    assert!(bare_names_at(Some(&file), Some(&DeriveSite::named("Missing"))).map);
    assert!(bare_names_at(Some(&file), None).map);
}

/// R100-SCOPE-1: a derive whose own module imports serde_json's `Map` stores its
/// bare `Map` leaves (field, attribute type) as the full path, so the conversion
/// documents an object whatever component is named `Map`. A type parameter named
/// `Map` shadows the import, and a derive in a module without the import keeps
/// its bare `Map`.
#[test]
fn a_derive_modules_serde_json_map_import_is_stored_as_the_full_path() {
    let path = std::env::temp_dir().join(format!("vespera-bare-map-{}.rs", std::process::id()));
    std::fs::write(
        &path,
        "mod json { use serde_json::Map; pub struct Settings; pub struct Holder<Map> { pub m: Map } }\n\
         mod user { pub struct Plain { pub m: Map } }\n",
    )
    .unwrap();
    let mut settings: syn::DeriveInput = syn::parse_str(
        "struct Settings { extra: Map<String, u8>, #[schema(value_type = Map<u8, u8>)] other: u8 }",
    )
    .unwrap();
    let mut holder: syn::DeriveInput = syn::parse_str("struct Holder<Map> { m: Map }").unwrap();
    let mut plain: syn::DeriveInput = syn::parse_str("struct Plain { m: Map }").unwrap();
    resolve_file_aliases(&mut settings, Some(&path));
    resolve_file_aliases(&mut holder, Some(&path));
    resolve_file_aliases(&mut plain, Some(&path));
    std::fs::remove_file(&path).unwrap();
    let settings = quote::quote!(#settings).to_string().replace(' ', "");
    let holder = quote::quote!(#holder).to_string().replace(' ', "");
    let plain = quote::quote!(#plain).to_string().replace(' ', "");
    assert!(
        settings.contains("extra:vespera::serde_json::Map<String,u8>"),
        "{settings}"
    );
    assert!(
        settings.contains("value_type=vespera::serde_json::Map<u8,u8>"),
        "{settings}"
    );
    assert!(holder.contains("m:Map"), "{holder}");
    assert!(!holder.contains("serde_json"), "{holder}");
    assert!(plain.contains("m:Map"), "{plain}");
    assert!(!plain.contains("serde_json"), "{plain}");
}

/// R101-SCOPE-3: a bare `Map` that a serde_json glob of the derive's module binds,
/// and a bare `JsonValue` that its SeaORM import binds, are stored as their full
/// paths (fields and attribute types alike). A `Map` the module declares itself, a
/// type parameter named `Map`, and a crate glob's `Map` keep the bare name.
#[test]
fn a_glob_or_sea_orm_json_value_import_is_stored_as_the_full_path() {
    let path = std::env::temp_dir().join(format!("vespera-bare-glob-{}.rs", std::process::id()));
    std::fs::write(
        &path,
        "mod glob { use serde_json::*; pub struct Settings; }\n\
         mod sea { use sea_orm::JsonValue; pub struct Row; }\n\
         mod shadow { use serde_json::*; pub struct Map { pub x: u8 } pub struct Holder; }\n\
         mod crate_glob { use crate::models::*; pub struct Plain; }\n",
    )
    .unwrap();
    let mut settings: syn::DeriveInput = syn::parse_str(
        "struct Settings { extra: Map<String, u8>, #[schema(value_type = Map<u8, u8>)] other: u8 }",
    )
    .unwrap();
    let mut row: syn::DeriveInput =
        syn::parse_str("struct Row { v: JsonValue, #[schema(value_type = JsonValue)] w: u8 }")
            .unwrap();
    let mut holder: syn::DeriveInput = syn::parse_str("struct Holder<Map> { m: Map }").unwrap();
    let mut plain: syn::DeriveInput = syn::parse_str("struct Plain { m: Map }").unwrap();
    resolve_file_aliases(&mut settings, Some(&path));
    resolve_file_aliases(&mut row, Some(&path));
    resolve_file_aliases(&mut holder, Some(&path));
    resolve_file_aliases(&mut plain, Some(&path));
    std::fs::remove_file(&path).unwrap();
    let settings = quote::quote!(#settings).to_string().replace(' ', "");
    let row = quote::quote!(#row).to_string().replace(' ', "");
    let holder = quote::quote!(#holder).to_string().replace(' ', "");
    let plain = quote::quote!(#plain).to_string().replace(' ', "");
    assert!(
        settings.contains("extra:vespera::serde_json::Map<String,u8>"),
        "{settings}"
    );
    assert!(
        settings.contains("value_type=vespera::serde_json::Map<u8,u8>"),
        "{settings}"
    );
    assert!(row.contains("v:sea_orm::JsonValue"), "{row}");
    assert!(row.contains("value_type=sea_orm::JsonValue"), "{row}");
    assert!(holder.contains("m:Map"), "{holder}");
    assert!(plain.contains("m:Map"), "{plain}");
    assert!(!plain.contains("serde_json"), "{plain}");
}

/// The attribute types a `BareRewriter` reaches (`value_type`) are rewritten like
/// the field types, and a type parameter of the same name keeps its bare path.
#[test]
fn bare_rewriter_rewrites_attribute_types_and_keeps_type_parameters() {
    let target: syn::Path = syn::parse_quote!(vespera::serde_json::Map);
    let mut input: syn::DeriveInput =
        syn::parse_str("#[schema(value_type = Map<u8, u8>)] struct S { m: Map<u8, u8> }").unwrap();
    bare_map::BareRewriter {
        params: &[],
        bare: "Map",
        target: &target,
    }
    .visit_derive_input_mut(&mut input);
    let rewritten = quote::quote!(#input).to_string().replace(' ', "");
    assert!(
        rewritten.contains("value_type=vespera::serde_json::Map<u8,u8>"),
        "{rewritten}"
    );
    assert!(
        rewritten.contains("m:vespera::serde_json::Map<u8,u8>"),
        "{rewritten}"
    );
    let mut generic: syn::DeriveInput = syn::parse_str("struct G<Map> { m: Map }").unwrap();
    bare_map::BareRewriter {
        params: &["Map".to_owned()],
        bare: "Map",
        target: &target,
    }
    .visit_derive_input_mut(&mut generic);
    assert!(
        quote::quote!(#generic)
            .to_string()
            .replace(' ', "")
            .contains("m:Map")
    );
}
