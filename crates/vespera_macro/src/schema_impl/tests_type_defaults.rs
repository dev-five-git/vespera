//! The default of the type of a bare `#[serde(default)]` field: [`TypeDefaults`] asks for the
//! module the type is written in only when its file binds the type's name.

use rstest::rstest;

use super::*;
use crate::schema_macro::set_test_call_site_module;
use crate::schema_macro::type_utils::get_type_default;

/// What the types below may be written among: imports, renames, globs, items, aliases, names
/// that only another scope or another build sees.
const FILES: &[&str] = &[
    "",
    "use std::collections::HashMap; use chrono::{DateTime, Utc};",
    "use crate::types::Vec;",
    "use crate::types::{self, Decimal as Price};",
    "use std::{string, collections::{self, HashMap as Map}};",
    "use crate::types::*;",
    "use chrono::prelude::*;",
    "struct Vec; enum Option { None }",
    "type Vec<T> = std::vec::Vec<T>; pub type Count = u32; type Id = uuid::Uuid;",
    "mod std { pub mod collections { pub struct HashMap; } }",
    "trait Decimal {} union Count { a: u8 }",
    "extern crate uuid as Decimal; extern crate chrono;",
    "use crate::types::Vec as r#Option; struct r#Count;",
    "use crate::types::Vec as _;",
    "#[cfg(any())] use crate::types::Vec; #[cfg(any())] mod std {}",
    "fn body() { use crate::types::Vec; struct Option; }",
    "mod other { use crate::types::*; pub struct Vec; }",
];

const TYPES: &[&str] = &[
    "Vec<String>",
    "r#Vec<String>",
    "Option<Vec<u8>>",
    "std::collections::HashMap<String, u8>",
    "::std::vec::Vec<u8>",
    "collections::HashMap<String, u8>",
    "Map<String, u8>",
    "u32",
    "Count",
    "Id",
    "Decimal",
    "Price",
    "types::Decimal",
    "self::Vec<u8>",
    "super::Vec<u8>",
    "crate::types::Vec",
    "DateTime<Utc>",
    "chrono::NaiveDate",
    "Unknown",
    "<u8 as Trait>::Decimal",
    "(u8, u8)",
    "[u8; 2]",
];

/// Where the struct stands among the text of a file, and the module it is in.
fn placed(place: &str, text: &str) -> (String, &'static str) {
    match place {
        "file" => (format!("{text}\npub struct Page;"), "crate::dto"),
        "module" => (
            format!("use crate::types::*;\nmod inner {{ {text} pub struct Page; }}"),
            "crate::dto::inner",
        ),
        _ => (
            format!("fn build() {{ {text} struct Page; }}"),
            "crate::dto",
        ),
    }
}

/// The position of the name `Page` in `text`.
fn position_of_page(text: &str) -> LineColumn {
    let (line, before) = text
        .lines()
        .enumerate()
        .find_map(|(line, text)| Some((line + 1, text.split_once("struct Page")?.0)))
        .unwrap();
    LineColumn {
        line,
        column: before.chars().count() + "struct ".len(),
    }
}

/// Whatever the file binds, a type's default is the one its own module gives.
#[rstest]
fn the_default_of_a_type_is_what_its_module_says(#[values("file", "module", "body")] place: &str) {
    for text in FILES {
        let dir = tempfile::TempDir::new().unwrap();
        let _manifest = crate::env_access::test_env::set_var("CARGO_MANIFEST_DIR", dir.path());
        let src = dir.path().join("src");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(src.join("lib.rs"), "mod dto; mod types;").unwrap();
        std::fs::write(
            src.join("types.rs"),
            "pub struct Vec; pub struct Decimal; pub struct Option; pub type Id = uuid::Uuid;",
        )
        .unwrap();
        let (written, module) = placed(place, text);
        let file = src.join("dto.rs");
        std::fs::write(&file, &written).unwrap();
        crate::schema_macro::file_cache::bump_epoch();
        let _module = set_test_call_site_module(module);
        let module: Vec<String> = module.split("::").map(str::to_owned).collect();

        let site = ItemSite::of("Page", Some(position_of_page(&written)), &file);
        for ty in TYPES {
            let types = TypeDefaults::of(&site);
            let ty: syn::Type = syn::parse_str(ty).unwrap();
            assert_eq!(
                types.value(&ty),
                get_type_default(&ty, &module),
                "{} in {written}",
                quote::quote!(#ty)
            );
        }
    }
}

/// The usual field types of the usual file are read without their module; one its file binds
/// is not, and one whose file is not known never is.
#[test]
fn the_module_is_asked_for_a_bound_name_only() {
    let dir = tempfile::TempDir::new().unwrap();
    let _manifest = crate::env_access::test_env::set_var("CARGO_MANIFEST_DIR", dir.path());
    let file = dir.path().join("dto.rs");
    let text = "use serde::Deserialize; use crate::types::Vec; struct Page;";
    std::fs::write(&file, text).unwrap();
    crate::schema_macro::file_cache::bump_epoch();
    let site = ItemSite::of("Page", Some(position_of_page(text)), &file);
    let unknown = ItemSite::default();
    let asked = |site: &ItemSite, ty: &str| {
        let types = TypeDefaults::of(site);
        types.value(&syn::parse_str(ty).unwrap());
        types.module.get().is_some()
    };
    for ty in [
        "Option<Vec<u8>>",
        "bool",
        "std::vec::Vec<u8>",
        "chrono::NaiveDate",
    ] {
        assert!(!asked(&site, ty), "{ty}");
        assert!(asked(&unknown, ty), "{ty}");
    }
    assert!(asked(&site, "Vec<u8>"));
}
