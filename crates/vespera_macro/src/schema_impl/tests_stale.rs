//! A stored `#[derive(Schema)]` entry whose item left its file (renamed,
//! moved to another file, file deleted) in a long-lived proc-macro server
//! (rust-analyzer) no longer blocks a new item of that name with a false
//! duplicate-name error; a stored item still in its (possibly edited) file
//! keeps the strict error a clean build raises.

use std::path::Path;

use super::*;
use crate::schema_macro::file_cache::bump_epoch;

fn identity(file: &Path, line: usize) -> String {
    format!("{}::User@{line}:11", file.display())
}

fn remove(key: &str) {
    let mut guard = SCHEMA_STORAGE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(bucket) = guard.get_mut(&current_crate_key()) {
        Arc::make_mut(bucket).remove(key);
    }
}

#[rstest::rstest]
#[case::unchanged(Some("pub struct User { id: i32 }\n"), false)]
#[case::edited_still_there(Some("pub struct User { id: i64, extra: u8 }\n"), false)]
#[case::renamed(Some("pub struct Account { id: i32 }\n"), true)]
#[case::moved_out(Some("// User moved to b.rs\n"), true)]
#[case::file_deleted(None, true)]
// R26-SM-L1: a file that no longer parses (mid-edit) still may hold the item.
#[case::unparseable_still_there(Some("pub struct User { id: i64, \nfn broken( {\n"), false)]
fn stale_entry_of_a_changed_file(#[case] first_file_after: Option<&str>, #[case] accepted: bool) {
    let dir = tempfile::TempDir::new().unwrap();
    let first = dir.path().join("a.rs");
    let second = dir.path().join("b.rs");
    std::fs::write(&first, "pub struct User { id: i32 }\n").unwrap();
    std::fs::write(&second, "\npub struct User { name: String }\n").unwrap();
    let key = format!("__test_stale_entry_{accepted}_{first_file_after:?}__");
    remove(&key);
    bump_epoch();
    assert!(
        register_schema(
            key.clone(),
            StructMetadata::new(key.clone(), "struct User { id: i32 }".to_string())
                .with_source_identity(identity(&first, 1)),
        )
        .is_ok()
    );

    if first_file_after != Some("pub struct User { id: i32 }\n") {
        match first_file_after {
            Some(source) => std::fs::write(&first, source).unwrap(),
            None => std::fs::remove_file(&first).unwrap(),
        }
    }
    bump_epoch();
    let result = register_schema(
        key.clone(),
        StructMetadata::new(key.clone(), "struct User { name: String }".to_string())
            .with_source_identity(identity(&second, 2)),
    );
    assert_eq!(result.is_ok(), accepted);
    assert_eq!(
        current_crate_schemas()[&key].definition.contains("name"),
        accepted
    );
    remove(&key);
}

/// R25-SM0-L1: a variant of a same-named item whose item was deleted from its
/// file (the file changed since the registration) is no longer a variant, so
/// `schema!` raises the missing-derive error a clean build raises instead of
/// reading the stale definition. The other module's variant still resolves.
#[test]
fn variant_of_a_deleted_item_is_no_longer_a_variant() {
    const SOURCE: &str = "pub struct VariantGone { pub limit: u32 }\n";
    let dir = tempfile::TempDir::new().unwrap();
    let src = dir.path().join("src");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::write(src.join("lib.rs"), "pub mod first;\npub mod second;\n").unwrap();
    let first = src.join("first.rs");
    let second = src.join("second.rs");
    std::fs::write(&first, SOURCE).unwrap();
    std::fs::write(&second, SOURCE).unwrap();
    let _guard = crate::env_access::test_env::set_var("CARGO_MANIFEST_DIR", dir.path());
    bump_epoch();

    let metadata = |file: &Path| {
        StructMetadata::new("VariantGone".to_string(), SOURCE.trim().to_string())
            .with_source_identity(format!("{}::VariantGone@1:11", file.display()))
    };
    let first_module = ["crate", "first"].map(String::from);
    let second_module = ["crate", "second"].map(String::from);
    assert!(register_schema("VariantGone".to_string(), metadata(&first)).is_ok());
    assert!(register_schema("VariantGone".to_string(), metadata(&second)).is_ok());
    assert!(variants::in_module("VariantGone", &second_module).is_some());

    std::fs::write(&second, "// VariantGone was deleted\n").unwrap();
    bump_epoch();
    assert!(variants::in_module("VariantGone", &second_module).is_none());
    assert!(variants::in_module("VariantGone", &first_module).is_some());
}

/// R26-SM-L1: a same-named variant whose file no longer parses (an unbalanced
/// brace typed mid-edit) is still a variant. Dropping it made `schema_type!`
/// read the other module's same-named item instead of the imported one.
#[test]
fn variant_of_an_unparseable_file_is_kept() {
    const SOURCE: &str = "pub struct VariantBroken { pub limit: u32 }\n";
    let dir = tempfile::TempDir::new().unwrap();
    let src = dir.path().join("src");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::write(src.join("lib.rs"), "pub mod first;\npub mod second;\n").unwrap();
    let first = src.join("first.rs");
    let second = src.join("second.rs");
    std::fs::write(&first, SOURCE).unwrap();
    std::fs::write(&second, SOURCE).unwrap();
    let _guard = crate::env_access::test_env::set_var("CARGO_MANIFEST_DIR", dir.path());
    bump_epoch();

    let metadata = |file: &Path| {
        StructMetadata::new("VariantBroken".to_string(), SOURCE.trim().to_string())
            .with_source_identity(format!("{}::VariantBroken@1:11", file.display()))
    };
    let first_module = ["crate", "first"].map(String::from);
    assert!(register_schema("VariantBroken".to_string(), metadata(&first)).is_ok());
    assert!(register_schema("VariantBroken".to_string(), metadata(&second)).is_ok());

    std::fs::write(
        &first,
        "pub struct VariantBroken { pub limit: u32 \nfn broken( {\n",
    )
    .unwrap();
    bump_epoch();
    assert!(variants::in_module("VariantBroken", &first_module).is_some());
}

/// R34-SM-L1: two same-named items in sibling inline modules of ONE file. Deleting
/// `mod a`'s item leaves `mod b`'s resolving: the staleness of a file's item is
/// decided per module, not by the name over the whole file.
#[test]
fn deleted_item_of_one_module_leaves_its_sibling_resolving() {
    const SOURCE: &str = "pub mod a {\n    pub struct StaleModuleTwin { pub limit: u32 }\n}\n\
        pub mod b {\n    pub struct StaleModuleTwin { pub limit: u32 }\n}\n";
    let dir = tempfile::TempDir::new().unwrap();
    let src = dir.path().join("src");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::write(src.join("lib.rs"), "pub mod pair;\n").unwrap();
    let pair = src.join("pair.rs");
    std::fs::write(&pair, SOURCE).unwrap();
    let _guard = crate::env_access::test_env::set_var("CARGO_MANIFEST_DIR", dir.path());
    bump_epoch();

    let metadata = |line: usize| {
        StructMetadata::new(
            "StaleModuleTwin".to_string(),
            "pub struct StaleModuleTwin { pub limit: u32 }".to_string(),
        )
        .with_source_identity(format!("{}::StaleModuleTwin@{line}:5", pair.display()))
    };
    let module_a = ["crate", "pair", "a"].map(String::from);
    let module_b = ["crate", "pair", "b"].map(String::from);
    assert!(register_schema("StaleModuleTwin".to_string(), metadata(2)).is_ok());
    assert!(register_schema("StaleModuleTwin".to_string(), metadata(5)).is_ok());
    assert!(variants::in_module("StaleModuleTwin", &module_a).is_some());
    assert!(variants::in_module("StaleModuleTwin", &module_b).is_some());

    // Same line count: `mod a` keeps its braces, its item is gone.
    std::fs::write(
        &pair,
        "pub mod a {\n    // StaleModuleTwin was deleted\n}\n\
        pub mod b {\n    pub struct StaleModuleTwin { pub limit: u32 }\n}\n",
    )
    .unwrap();
    bump_epoch();
    assert!(variants::in_module("StaleModuleTwin", &module_a).is_none());
    assert!(variants::in_module("StaleModuleTwin", &module_b).is_some());
}

/// SM0-L1 (IDE-only): `mod a { struct User }` moved to the file's top level,
/// with a new `mod b { struct User }` beside it, is a duplicate name. The
/// stored entry's own module no longer declares `User`, but the file does, so
/// the entry has not left its file and the strict error is raised.
#[test]
fn item_moved_out_of_its_module_beside_a_same_named_twin_is_a_duplicate() {
    let dir = tempfile::TempDir::new().unwrap();
    let file = dir.path().join("moved_twin.rs");
    std::fs::write(
        &file,
        "pub mod a {\n    pub struct MovedTwin { id: i32 }\n}\n",
    )
    .unwrap();
    let identity = format!("{}::MovedTwin@2:15", file.display());
    remove("MovedTwin");
    bump_epoch();
    assert!(
        register_schema(
            "MovedTwin".to_string(),
            StructMetadata::new(
                "MovedTwin".to_string(),
                "struct MovedTwin { id: i32 }".to_string()
            )
            .with_source_identity(identity),
        )
        .is_ok()
    );

    std::fs::write(
        &file,
        "pub struct MovedTwin { id: i32 }\npub mod b {\n    pub struct MovedTwin { name: String }\n}\n",
    )
    .unwrap();
    bump_epoch();
    let result = register_schema(
        "MovedTwin".to_string(),
        StructMetadata::new(
            "MovedTwin".to_string(),
            "struct MovedTwin { name: String }".to_string(),
        )
        .with_source_identity(format!("{}::MovedTwin@1:11", file.display())),
    );
    remove("MovedTwin");
    assert!(result.is_err());
}

/// SM0-L2 (IDE-only): a `schema_type!`-generated DTO has no textual declaration.
/// It has left its file only when the invocation that names it at its recorded
/// position is gone, not after every edit of the file.
#[test]
fn schema_type_entry_is_left_only_when_its_invocation_is_gone() {
    let dir = tempfile::TempDir::new().unwrap();
    let file = dir.path().join("dto.rs");
    std::fs::write(&file, "schema_type!(UserDto from Model);\n").unwrap();
    bump_epoch();
    let identity = format!("{}::UserDto@1:14", file.display());
    super::stale::record(Some(&identity));
    let stored = StructMetadata {
        source_identity: Some(identity),
        ..StructMetadata::new("UserDto".to_string(), String::new())
    };

    std::fs::write(
        &file,
        "schema_type!(UserDto from Model, omit = [\"id\"]);\n",
    )
    .unwrap();
    bump_epoch();
    assert!(!super::stale::left_its_file(&stored));

    std::fs::write(
        &file,
        "// UserDto moved\n\nschema_type!(UserDto from Model);\n",
    )
    .unwrap();
    bump_epoch();
    assert!(super::stale::left_its_file(&stored));

    std::fs::write(&file, "// UserDto was removed\n").unwrap();
    bump_epoch();
    assert!(super::stale::left_its_file(&stored));
}

/// R58-SMB0-L1: a `schema_type!` inside a statically disabled item names no DTO
/// (the clean build does not see it), so it does not keep a stored entry alive;
/// an enabled one still does.
#[test]
fn disabled_schema_type_invocation_does_not_keep_its_entry() {
    let dir = tempfile::TempDir::new().unwrap();
    let file = dir.path().join("dto.rs");
    std::fs::write(&file, "schema_type!(UserDto from Model);\n").unwrap();
    bump_epoch();
    let identity = format!("{}::UserDto@1:14", file.display());
    super::stale::record(Some(&identity));
    let stored = StructMetadata {
        source_identity: Some(identity),
        ..StructMetadata::new("UserDto".to_string(), String::new())
    };

    // Same line, so only the `cfg` decides whether the invocation still names it.
    std::fs::write(
        &file,
        "#[cfg(any())] mod api { schema_type!(UserDto from Model); }\n",
    )
    .unwrap();
    bump_epoch();
    assert!(super::stale::left_its_file(&stored));

    std::fs::write(&file, "mod api { schema_type!(UserDto from Model); }\n").unwrap();
    bump_epoch();
    assert!(!super::stale::left_its_file(&stored));
}

/// R80-SMB0-L1: a `schema_type!` inside a disabled expression statement (a block,
/// `if`, `match`) names no DTO either; the enabled form is the control.
#[rstest::rstest]
#[case::block("{ schema_type!(UserDto from Model); }")]
#[case::if_expression("if true { schema_type!(UserDto from Model); }")]
#[case::match_expression("match 0 { _ => { schema_type!(UserDto from Model); } }")]
fn disabled_expression_statement_invocation_does_not_keep_its_entry(#[case] statement: &str) {
    let dir = tempfile::TempDir::new().unwrap();
    let file = dir.path().join("dto.rs");
    std::fs::write(&file, "schema_type!(UserDto from Model);\n").unwrap();
    bump_epoch();
    let identity = format!("{}::UserDto@1:14", file.display());
    super::stale::record(Some(&identity));
    let stored = StructMetadata {
        source_identity: Some(identity),
        ..StructMetadata::new("UserDto".to_string(), String::new())
    };

    std::fs::write(&file, format!("fn f() {{ #[cfg(any())] {statement} }}\n")).unwrap();
    bump_epoch();
    assert!(super::stale::left_its_file(&stored));

    // A different length too: Windows may give both writes the same mtime.
    std::fs::write(
        &file,
        format!("fn f() {{ #[cfg(not(any()))] {statement} }}\n"),
    )
    .unwrap();
    bump_epoch();
    assert!(!super::stale::left_its_file(&stored));
}

/// R91-SMB0-L1: a `schema_type!` in the body of a `match` arm or a struct-literal
/// field is disabled by a false `#[cfg]` on that arm / field, so it names no DTO;
/// the enabled form is the control. `{cfg}` is replaced by the attribute.
#[rstest::rstest]
#[case::match_arm(
    "fn f(x: u8) { match x { {cfg} _ => { schema_type!(UserDto from Model); } _ => {} } }\n"
)]
#[case::struct_field(
    "fn f() { let _ = S { {cfg} a: { schema_type!(UserDto from Model); 1 } }; }\n"
)]
fn disabled_arm_or_field_invocation_does_not_keep_its_entry(#[case] template: &str) {
    let dir = tempfile::TempDir::new().unwrap();
    let file = dir.path().join("dto.rs");
    std::fs::write(&file, "schema_type!(UserDto from Model);\n").unwrap();
    bump_epoch();
    let identity = format!("{}::UserDto@1:14", file.display());
    super::stale::record(Some(&identity));
    let stored = StructMetadata {
        source_identity: Some(identity),
        ..StructMetadata::new("UserDto".to_string(), String::new())
    };

    std::fs::write(&file, template.replace("{cfg}", "#[cfg(any())]")).unwrap();
    bump_epoch();
    assert!(super::stale::left_its_file(&stored));

    // A different length too: Windows may give both writes the same mtime.
    std::fs::write(&file, template.replace("{cfg}", "#[cfg(not(any()))]")).unwrap();
    bump_epoch();
    assert!(!super::stale::left_its_file(&stored));
}

/// SM0-L2 (IDE-only): every re-expansion of a moved `schema_type!` replaces its
/// record, so the fingerprint map holds one entry for the DTO, not one per edit.
#[test]
fn moved_schema_type_invocation_keeps_one_record() {
    let dir = tempfile::TempDir::new().unwrap();
    let file = dir.path().join("grow.rs");
    for line in [1, 2, 3] {
        let source = format!(
            "{}schema_type!(GrowDto from Model);\n",
            "\n".repeat(line - 1)
        );
        std::fs::write(&file, source).unwrap();
        bump_epoch();
        super::stale::record(Some(&format!("{}::GrowDto@{line}:14", file.display())));
    }
    let entries = super::stale::FINGERPRINTS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .keys()
        .filter(|key| key.starts_with(&format!("{}::GrowDto", file.display())))
        .count();
    assert_eq!(entries, 1);
}

/// A deleted `#[derive(Schema)]` keeps its record (it is not a generated
/// entry), so a `schema_type!` of the same name registered later at another
/// line does not turn the deleted derive into a duplicate.
#[test]
fn deleted_derive_is_left_when_a_generated_twin_takes_its_name() {
    let dir = tempfile::TempDir::new().unwrap();
    let file = dir.path().join("guard.rs");
    std::fs::write(&file, "pub struct GuardDto { id: i32 }\n").unwrap();
    remove("GuardDto");
    bump_epoch();
    assert!(
        register_schema(
            "GuardDto".to_string(),
            StructMetadata::new(
                "GuardDto".to_string(),
                "struct GuardDto { id: i32 }".to_string()
            )
            .with_source_identity(format!("{}::GuardDto@1:12", file.display())),
        )
        .is_ok()
    );

    std::fs::write(&file, "\nschema_type!(GuardDto from Model);\n").unwrap();
    bump_epoch();
    let result = register_schema(
        "GuardDto".to_string(),
        StructMetadata::new(
            "GuardDto".to_string(),
            "struct GuardDto { name: String }".to_string(),
        )
        .with_source_identity(format!("{}::GuardDto@2:14", file.display())),
    );
    remove("GuardDto");
    assert!(result.is_ok());
}

/// SM0-L1 (round 40, IDE-only): a derived entry whose item is replaced on its
/// own line by a `schema_type!` naming the same ident has left its position:
/// the invocation is not the item (only a generated record's invocation counts).
/// A derived item edited in place on that line is still declared.
#[test]
fn derive_replaced_by_schema_type_on_its_line_has_left_the_file() {
    let dir = tempfile::TempDir::new().unwrap();
    let file = dir.path().join("swap.rs");
    std::fs::write(&file, "#[derive(Schema)] pub struct User { id: i32 }\n").unwrap();
    bump_epoch();
    let identity = identity(&file, 1);
    super::stale::record(Some(&identity));
    let stored = StructMetadata {
        source_identity: Some(identity),
        ..StructMetadata::new("User".to_string(), String::new())
    };

    std::fs::write(&file, "#[derive(Schema)] pub struct User { id: i64 }\n").unwrap();
    bump_epoch();
    assert!(!super::stale::left_its_file(&stored));

    std::fs::write(&file, "schema_type!(User from Model);\n").unwrap();
    bump_epoch();
    assert!(super::stale::left_its_file(&stored));
}

/// SM0-L1 (round 40), variant scope: the same swap inside the inline module
/// the derive sat in.
#[test]
fn derive_replaced_by_schema_type_in_its_module_has_left_the_module() {
    let dir = tempfile::TempDir::new().unwrap();
    let file = dir.path().join("swap_mod.rs");
    std::fs::write(
        &file,
        "mod m { #[derive(Schema)] pub struct User { id: i32 } }\n",
    )
    .unwrap();
    bump_epoch();
    let identity = identity(&file, 1);
    super::stale::record(Some(&identity));
    let stored = StructMetadata {
        source_identity: Some(identity),
        ..StructMetadata::new("User".to_string(), String::new())
    };

    std::fs::write(&file, "mod m { schema_type!(User from Model); }\n").unwrap();
    bump_epoch();
    assert!(super::stale::left_its_module(&stored));

    std::fs::write(
        &file,
        "mod m { #[derive(Schema)] pub struct User { id: i64 } }\n",
    )
    .unwrap();
    bump_epoch();
    assert!(!super::stale::left_its_module(&stored));
}

/// R41-SM0-L1: a variant of `a` is not kept by a `schema_type!` naming the same
/// item in a sibling module `b` on the line `a`'s invocation was recorded at.
#[test]
fn sibling_module_invocation_on_the_same_line_does_not_keep_a_variant() {
    let dir = tempfile::TempDir::new().unwrap();
    let file = dir.path().join("sibling_line.rs");
    std::fs::write(
        &file,
        "mod a {\n    schema_type!(User from Model);\n}\nmod b {\n    schema_type!(User from Model);\n}\n",
    )
    .unwrap();
    bump_epoch();
    let identity = identity(&file, 2);
    super::stale::record(Some(&identity));
    let stored = StructMetadata {
        source_identity: Some(identity),
        ..StructMetadata::new("User".to_string(), String::new())
    };

    // `a`'s invocation is gone; `b`'s now sits on the line `a`'s was recorded at.
    std::fs::write(
        &file,
        "mod a {}\nmod b { schema_type!(User from Model); }\n",
    )
    .unwrap();
    bump_epoch();
    assert!(super::stale::left_its_module(&stored));

    // `a`'s own invocation back on that line: still a variant of `a`.
    std::fs::write(
        &file,
        "mod a {\n    schema_type!(User from Model);\n}\nmod b {}\n",
    )
    .unwrap();
    bump_epoch();
    assert!(!super::stale::left_its_module(&stored));
}

/// A `#[derive(Schema)]` that a user `macro_rules!` produces (`User`, line 4).
const MACRO_MADE: &str = "macro_rules! make {\n    () => {\n        #[derive(vespera::Schema)]\n        pub struct User { id: i32 }\n    };\n}\nmake!();\n";

/// R48-SM0-L1: a derive a user macro produces has no textual declaration, but
/// the macro that names it still declares it. While the macro is in the file
/// an edit does not make it "left" (cargo reports the same-named item as a
/// duplicate); once the macro is gone it has left the file. R49-SM0-L1: a macro
/// that only names the type (`impl_json!(User);`) declares nothing, so the
/// derive it used to produce has left the file too.
#[rstest::rstest]
#[case::macro_still_names_it(
    "// edited\nmacro_rules! make {\n    () => {\n        #[derive(vespera::Schema)]\n        pub struct User { id: i32 }\n    };\n}\nmake!();\n",
    false
)]
#[case::macro_gone("pub struct Other {}\n", true)]
#[case::macro_only_names_it("// edited\nimpl_json!(User);\n", true)]
fn derive_produced_by_a_user_macro_is_left_only_once_its_macro_is_gone(
    #[case] after: &str,
    #[case] accepted: bool,
) {
    let dir = tempfile::TempDir::new().unwrap();
    let macro_made = dir.path().join("macro_made.rs");
    let other = dir.path().join("other.rs");
    std::fs::write(&macro_made, MACRO_MADE).unwrap();
    std::fs::write(&other, "pub struct User { name: String }\n").unwrap();
    // Per case (the length is unique), so parallel cases never share an entry.
    let key = format!("__r49_macro_made_{}__", after.len());
    remove(&key);
    bump_epoch();
    assert!(
        register_schema(
            key.clone(),
            StructMetadata::new(key.clone(), "struct User { id: i32 }".to_string())
                .with_source_identity(identity(&macro_made, 4)),
        )
        .is_ok()
    );

    std::fs::write(&macro_made, after).unwrap();
    bump_epoch();
    let result = register_schema(
        key.clone(),
        StructMetadata::new(key.clone(), "struct User { name: String }".to_string())
            .with_source_identity(identity(&other, 1)),
    );
    remove(&key);
    assert_eq!(result.is_ok(), accepted);
}

/// R50-SM0-L1: a file-local `macro_rules!` that produces the derive from a
/// metavariable (`struct $name`) declares the item its invocation names, so the
/// edit that keeps `make_dto!(User)` does not leave `User`; an invocation of
/// another name does.
#[rstest::rstest]
#[case::generator_still_names_it(
    "// edited\nmacro_rules! make_dto {\n    ($name:ident) => {\n        #[derive(vespera::Schema)]\n        pub struct $name { id: i32 }\n    };\n}\nmake_dto!(User);\n",
    false
)]
#[case::generator_names_another(
    "macro_rules! make_dto {\n    ($name:ident) => {\n        #[derive(vespera::Schema)]\n        pub struct $name { id: i32 }\n    };\n}\nmake_dto!(Other);\n",
    true
)]
#[case::generator_names_it_in_a_group(
    "macro_rules! make_dto {\n    ($name:ident) => {\n        #[derive(vespera::Schema)]\n        pub struct $name { id: i32 }\n    };\n}\nmake_dto!(Other, [User]);\n",
    false
)]
fn derive_produced_by_a_file_local_generator_is_left_only_when_not_named(
    #[case] after: &str,
    #[case] accepted: bool,
) {
    let dir = tempfile::TempDir::new().unwrap();
    let generated = dir.path().join("generated.rs");
    let other = dir.path().join("other.rs");
    std::fs::write(&generated, MACRO_MADE_BY_GENERATOR).unwrap();
    std::fs::write(&other, "pub struct User { name: String }\n").unwrap();
    // Per case (the length is unique), so parallel cases never share an entry.
    let key = format!("__r50_generator_{}__", after.len());
    remove(&key);
    bump_epoch();
    assert!(
        register_schema(
            key.clone(),
            StructMetadata::new(key.clone(), "struct User { id: i32 }".to_string())
                .with_source_identity(identity(&generated, 4)),
        )
        .is_ok()
    );

    std::fs::write(&generated, after).unwrap();
    bump_epoch();
    let result = register_schema(
        key.clone(),
        StructMetadata::new(key.clone(), "struct User { name: String }".to_string())
            .with_source_identity(identity(&other, 1)),
    );
    remove(&key);
    assert_eq!(result.is_ok(), accepted);
}

/// The file-local generator of
/// [`derive_produced_by_a_file_local_generator_is_left_only_when_not_named`].
const MACRO_MADE_BY_GENERATOR: &str = "macro_rules! make_dto {\n    ($name:ident) => {\n        #[derive(vespera::Schema)]\n        pub struct $name { id: i32 }\n    };\n}\nmake_dto!(User);\n";

/// R51-SM0-L1: a statement-position macro in a fn body that declares the item
/// (`fn f() { gen!(struct User); }`) still declares it, as an item-position
/// one does (R44-SM0-L1), so the stored entry has not left the file. A
/// statement macro that only names the type declares nothing.
#[rstest::rstest]
#[case::statement_macro_still_declares_it("// edited\nfn f() { gen!(struct User); }\n", false)]
#[case::statement_macro_only_names_it("// edited\nfn f() { impl_json!(User); }\n", true)]
fn statement_macro_declaring_the_item_keeps_its_entry(#[case] after: &str, #[case] accepted: bool) {
    let dir = tempfile::TempDir::new().unwrap();
    let stmt_made = dir.path().join("stmt_made.rs");
    let other = dir.path().join("other.rs");
    std::fs::write(&stmt_made, "fn f() { gen!(struct User); }\n").unwrap();
    std::fs::write(&other, "pub struct User { name: String }\n").unwrap();
    // Per case (the length is unique), so parallel cases never share an entry.
    let key = format!("__r51_stmt_made_{}__", after.len());
    remove(&key);
    bump_epoch();
    assert!(
        register_schema(
            key.clone(),
            StructMetadata::new(key.clone(), "struct User { id: i32 }".to_string())
                .with_source_identity(identity(&stmt_made, 1)),
        )
        .is_ok()
    );

    std::fs::write(&stmt_made, after).unwrap();
    bump_epoch();
    let result = register_schema(
        key.clone(),
        StructMetadata::new(key.clone(), "struct User { name: String }".to_string())
            .with_source_identity(identity(&other, 1)),
    );
    remove(&key);
    assert_eq!(result.is_ok(), accepted);
}

/// The file of [`generator_outside_the_module_keeps_the_variant`]: the generator
/// is defined at the top of the file and invoked as `invocation` in `mod first`;
/// `second` declares its own `Page`.
fn generator_outside_module_file(prefix: &str, invocation: &str) -> String {
    format!(
        "{prefix}macro_rules! make_dto {{\n    ($name:ident) => {{\n        #[derive(vespera::Schema)]\n        pub struct $name {{ id: i32 }}\n    }};\n}}\npub mod first {{\n    {invocation}\n}}\npub mod second {{\n    pub struct Page {{ id: i32 }}\n}}\n"
    )
}

/// R52-SM0-L1: a `#[derive(Schema)]` that a file-local generator defined at the
/// top of the file produces inside `mod first` has no textual declaration. The
/// generator is visible inside the module, so the invocation naming `Page`
/// still declares `first::Page` after an edit; one naming another item does
/// not, and the variant has left its module.
#[rstest::rstest]
#[case::invocation_still_names_it("// edited\n", "make_dto!(Page);", false)]
#[case::invocation_names_another("", "make_dto!(Other);", true)]
fn generator_outside_the_module_keeps_the_variant(
    #[case] prefix: &str,
    #[case] invocation: &str,
    #[case] left: bool,
) {
    let dir = tempfile::TempDir::new().unwrap();
    let file = dir.path().join("generator_outside.rs");
    std::fs::write(&file, generator_outside_module_file("", "make_dto!(Page);")).unwrap();
    bump_epoch();
    // The invocation sits on line 8 of the file as first written.
    let identity = format!("{}::Page@8:11", file.display());
    super::stale::record(Some(&identity));
    let stored = StructMetadata {
        source_identity: Some(identity),
        ..StructMetadata::new("Page".to_string(), String::new())
    };

    std::fs::write(&file, generator_outside_module_file(prefix, invocation)).unwrap();
    bump_epoch();
    assert_eq!(super::stale::left_its_module(&stored), left);
}

/// R55-SM0-3 (a) / R55-SM0-1: an item moved from `mod a` into `mod b`, beside a
/// same-named twin in `mod c`. `mod a` no longer declares the name, so its
/// variant has left and resolves to nothing; the twin and the moved item
/// still resolve. Dropping `a`'s record on the move made `a`'s stale variant
/// resolve (the stale definition was documented).
#[test]
fn item_moved_to_another_module_leaves_its_variant_beside_a_twin() {
    const DEFINITION: &str = "pub struct Moved { x: u8 }";
    let dir = tempfile::TempDir::new().unwrap();
    let src = dir.path().join("src");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::write(src.join("lib.rs"), "pub mod pair;\n").unwrap();
    let pair = src.join("pair.rs");
    std::fs::write(
        &pair,
        "pub mod a {\n    pub struct Moved { x: u8 }\n}\npub mod c {\n    pub struct Moved { x: u8 }\n}\n",
    )
    .unwrap();
    let _guard = crate::env_access::test_env::set_var("CARGO_MANIFEST_DIR", dir.path());
    bump_epoch();

    let metadata = |line: usize| {
        StructMetadata::new("Moved".to_string(), DEFINITION.to_string())
            .with_source_identity(format!("{}::Moved@{line}:16", pair.display()))
    };
    let module = |name: &str| ["crate", "pair", name].map(String::from);
    assert!(register_schema("Moved".to_string(), metadata(2)).is_ok());
    assert!(register_schema("Moved".to_string(), metadata(5)).is_ok());

    std::fs::write(
        &pair,
        "pub mod a {}\npub mod b {\n    pub struct Moved { x: u8 }\n}\npub mod c {\n    pub struct Moved { x: u8 }\n}\n",
    )
    .unwrap();
    bump_epoch();
    assert!(register_schema("Moved".to_string(), metadata(3)).is_ok());

    assert!(variants::in_module("Moved", &module("a")).is_none());
    assert!(variants::in_module("Moved", &module("b")).is_some());
    assert!(variants::in_module("Moved", &module("c")).is_some());
}

/// R55-SM0-3 (b) / R55-SM0-1: a `schema_type!` DTO in `mod a` is removed while
/// `mod b` derives the same name. The DTO has left `mod a` (its invocation is
/// gone), and `left_its_module` says so for its record. Dropping `a`'s
/// generated record on `b`'s registration made that answer "not left", so the
/// removed DTO's variant kept resolving.
#[test]
fn schema_type_removed_beside_a_same_named_derive_has_left_its_module() {
    const DEFINITION: &str = "struct User { id: i32 }";
    // `mod c` declares a plain `User` too: with one textual declaration the
    // second registration reads as the first item moved (`is_same_item_moved`).
    const TWIN: &str = "pub mod c {\n    pub struct User { id: i32 }\n}\n";
    let dir = tempfile::TempDir::new().unwrap();
    let src = dir.path().join("src");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::write(src.join("lib.rs"), "pub mod pair;\n").unwrap();
    let pair = src.join("pair.rs");
    std::fs::write(
        &pair,
        format!(
            "pub mod a {{\n    schema_type!(User from Model);\n}}\npub mod b {{\n    pub struct User {{ id: i32 }}\n}}\n{TWIN}"
        ),
    )
    .unwrap();
    let _guard = crate::env_access::test_env::set_var("CARGO_MANIFEST_DIR", dir.path());
    bump_epoch();

    let metadata = |line: usize| {
        StructMetadata::new("User".to_string(), DEFINITION.to_string())
            .with_source_identity(format!("{}::User@{line}:15", pair.display()))
    };
    let dto = StructMetadata {
        source_identity: Some(format!("{}::User@2:15", pair.display())),
        ..StructMetadata::new("User".to_string(), String::new())
    };
    assert!(register_schema("User".to_string(), metadata(2)).is_ok());
    assert!(register_schema("User".to_string(), metadata(5)).is_ok());
    assert!(!super::stale::left_its_module(&dto));

    // The same lines: `mod a` keeps its braces and loses the invocation.
    std::fs::write(
        &pair,
        format!(
            "pub mod a {{\n    // User was removed\n}}\npub mod b {{\n    pub struct User {{ id: i32 }}\n}}\n{TWIN}"
        ),
    )
    .unwrap();
    bump_epoch();
    assert!(register_schema("User".to_string(), metadata(5)).is_ok());

    assert!(super::stale::left_its_module(&dto));
}

/// A compiler run (stable sources) keeps no record: the file's fingerprint is
/// then fetched once per process, so no record could ever differ from it, and
/// `left_its_file` answers `false` exactly as it does with a record.
#[test]
fn compiler_run_keeps_no_record() {
    let dir = tempfile::TempDir::new().unwrap();
    let file = dir.path().join("compiled.rs");
    std::fs::write(&file, "pub struct User {}\n").unwrap();
    let _args = crate::env_access::test_env::set_var(
        crate::env_access::COMPILER_ARGS_KEY,
        "rustc\n--crate-name\napp",
    );
    bump_epoch();
    let identity = identity(&file, 1);
    super::stale::record(Some(&identity));
    let recorded = super::stale::FINGERPRINTS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .contains_key(&identity);
    assert!(!recorded, "a compiler run records nothing");
    let stored = StructMetadata {
        source_identity: Some(identity),
        ..StructMetadata::new("User".to_string(), String::new())
    };
    std::fs::write(&file, "pub struct Renamed {}\n").unwrap();
    bump_epoch();
    assert!(!super::stale::left_its_file(&stored));
}
