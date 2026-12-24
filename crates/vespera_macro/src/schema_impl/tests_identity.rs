//! Item identity (`source_identity`) and item-count tests: a move within a
//! file is a replacement, same-named items of one file conflict, and
//! `count_items_named` ignores items a `#[cfg]` rules out.

use super::tests::remove_current_crate_schema;
use super::*;

/// The metadata of `input` stored as `schema_name` by a derive in `file`.
fn build_struct_metadata(
    input: &syn::DeriveInput,
    schema_name: String,
    file: Option<&Path>,
) -> StructMetadata {
    let site = file.map_or_else(ItemSite::default, |file| {
        ItemSite::of(&input.ident.to_string(), ident_position(&input.ident), file)
    });
    super::build_struct_metadata(&mut input.clone(), schema_name, file, &site)
}

/// The identity of `input` derived in `file`.
fn derive_source_identity(input: &syn::DeriveInput, file: &Path) -> String {
    super::derive_source_identity(input, ident_position(&input.ident), file)
}

#[test]
fn build_struct_metadata_omits_identity_without_call_site_file() {
    let input: syn::DeriveInput = syn::parse_quote! {
        struct User { id: i32 }
    };

    let metadata = build_struct_metadata(&input, "UserSchema".to_string(), None);

    assert_eq!(metadata.name, "UserSchema");
    assert!(metadata.definition.contains("struct User"));
    assert_eq!(metadata.source_identity, None);
}

#[test]
fn build_struct_metadata_attaches_identity_from_call_site_file() {
    let input: syn::DeriveInput = syn::parse_quote! {
        struct User { id: i32 }
    };
    let call_site_file = Path::new("some/path.rs");

    let metadata = build_struct_metadata(&input, "UserSchema".to_string(), Some(call_site_file));

    assert_eq!(metadata.name, "UserSchema");
    let identity = metadata.source_identity.expect("identity");
    assert!(
        identity.starts_with("some/path.rs::User@"),
        "identity carries the ident position: {identity}"
    );
}

/// Same-named structs in two inline `mod`s of ONE file get distinct
/// identities (span position), so the second registration is rejected as a
/// duplicate instead of silently replacing the first.
#[test]
fn same_named_structs_in_inline_mods_of_one_file_conflict() {
    let dir = tempfile::TempDir::new().unwrap();
    let file = dir.path().join("models.rs");
    let source =
        "mod a {\n    struct User { id: i32 }\n}\nmod b {\n    struct User { name: String }\n}\n";
    std::fs::write(&file, source).unwrap();
    let parsed: syn::File = syn::parse_str(source).unwrap();
    let structs: Vec<syn::DeriveInput> = parsed
        .items
        .iter()
        .filter_map(|item| match item {
            syn::Item::Mod(module) => module.content.as_ref().map(|(_, items)| &items[0]),
            _ => None,
        })
        .map(|item| syn::parse2(quote::quote!(#item)).unwrap())
        .collect();
    let key = "__test_inline_mod_duplicate__".to_string();
    remove_current_crate_schema(&key);

    let first = build_struct_metadata(&structs[0], key.clone(), Some(&file));
    let second = build_struct_metadata(&structs[1], key.clone(), Some(&file));
    assert_ne!(first.source_identity, second.source_identity);
    assert!(register_schema(key.clone(), first).is_ok());
    assert!(
        register_schema(key.clone(), second).is_err(),
        "two different `User` structs in one file must conflict"
    );
    remove_current_crate_schema(&key);
}

/// A single item whose position changed (IDE edit) is still a replacement;
/// when the file holds zero (not locatable) or several items of that name,
/// the move is ambiguous and the strict `line:column` identity applies.
#[rstest::rstest]
#[case::single_item("\n\nstruct User { id: i64 }\n", true)]
#[case::not_found("\n\nstruct Other { id: i64 }\n", false)]
#[case::second_in_fn_body("fn f() { struct User; }\nstruct User { id: i64 }\n", false)]
// R43-SM-L1: a `macro_rules!` body naming the item may declare a second `User`
// the literal scan cannot see, so the move is ambiguous and refused.
#[case::macro_rules_names_it(
    "macro_rules! gen { () => { struct User; } }\nstruct User { id: i64 }\n",
    false
)]
// R44-SM0-L1: an invocation that only names the type declares nothing, so the
// edited item is still the one moved item; a statement-position invocation that
// declares a `User` is counted like an item-position one.
#[case::schema_type_only_names_it(
    "schema_type!(UserDto from User, omit = [\"id\"]);\n\nstruct User { id: i64 }\n",
    true
)]
#[case::statement_macro_declares_it(
    "fn f() { gen!(struct User); }\n\nstruct User { id: i64 }\n",
    false
)]
fn moved_item_replacement(#[case] source: &str, #[case] replaced: bool) {
    let dir = tempfile::TempDir::new().unwrap();
    let file = dir.path().join("models.rs");
    std::fs::write(&file, source).unwrap();
    let path = file.display();
    let key = format!("__test_moved_item_{replaced}_{}__", source.len());
    remove_current_crate_schema(&key);

    assert!(
        register_schema(
            key.clone(),
            StructMetadata::new(key.clone(), "struct User { id: i32 }".to_string())
                .with_source_identity(format!("{path}::User@1:7")),
        )
        .is_ok()
    );
    let second = register_schema(
        key.clone(),
        StructMetadata::new(key.clone(), "struct User { id: i64 }".to_string())
            .with_source_identity(format!("{path}::User@3:7")),
    );
    assert_eq!(second.is_ok(), replaced);
    assert_eq!(
        current_crate_schemas()[&key].definition.contains("i64"),
        replaced
    );
    remove_current_crate_schema(&key);
}

#[rstest::rstest]
#[case::nested_mods("mod a { struct X; mod b { enum X {} } } struct X;", 3)]
#[case::other_names("struct Y; mod a { struct Z; }", 0)]
#[case::external_mod("mod a; struct X;", 1)]
#[case::fn_body("fn f() { struct X; } struct X;", 2)]
#[case::impl_and_const("impl T { fn g() { enum X {} } } const C: () = { struct X; };", 2)]
#[case::static_and_nested_block("static S: u8 = { if true { struct X; } 0 };", 1)]
// L5 (round 18): a twin (or module) `#[cfg]` rules out is not counted;
// an unknown predicate still is.
#[case::inactive_twin(
    "#[cfg(any())] struct X; #[cfg(not(any()))] struct X; #[cfg(unix)] enum X {}",
    2
)]
#[case::inactive_module(
    "#[cfg(any())] mod a { struct X; } #[cfg(all())] mod b { struct X; }",
    1
)]
// R32-SM0-L1: a `cfg_attr(p, cfg(q))` the compiler drops is not counted either.
#[case::inactive_cfg_attr_twin("#[cfg_attr(all(), cfg(any()))] struct X; struct X;", 1)]
#[case::inactive_cfg_attr_module("#[cfg_attr(all(), cfg(any()))] mod a { struct X; } struct X;", 1)]
#[case::active_cfg_attr_twin("#[cfg_attr(any(), cfg(any()))] struct X; struct X;", 2)]
// S20-0-2 (round 20): a `#[cfg]` that is false on a fn / impl / trait /
// const / static hides the items declared inside its body too.
// An active trait is walked too (its default method body holds an item).
#[case::active_trait("trait T { fn g() { struct X; } } struct X;", 2)]
#[case::inactive_fn("#[cfg(any())] fn f() { struct X; } struct X;", 1)]
#[case::inactive_impl("#[cfg(any())] impl T { fn g() { enum X {} } } struct X;", 1)]
#[case::inactive_trait("#[cfg(any())] trait T { fn g() { struct X; } } struct X;", 1)]
#[case::inactive_const("#[cfg(any())] const C: () = { struct X; }; struct X;", 1)]
#[case::inactive_static("#[cfg(any())] static S: u8 = { struct X; 0 }; struct X;", 1)]
// R21-SM0-1 (round 21): the same holds for a method or associated const of an
// impl / trait block; an active method is the control.
#[case::impl_method_control("impl T { #[cfg(all())] fn g() { struct X; } } struct X;", 2)]
#[case::inactive_impl_method("impl T { #[cfg(any())] fn g() { struct X; } } struct X;", 1)]
#[case::inactive_trait_method("trait T { #[cfg(any())] fn g() { struct X; } } struct X;", 1)]
#[case::inactive_impl_const("impl T { #[cfg(any())] const C: () = { struct X; }; } struct X;", 1)]
#[case::active_impl_const_control(
    "impl T { #[cfg(all())] const C: () = { struct X; }; } struct X;",
    2
)]
#[case::inactive_trait_const("trait T { #[cfg(any())] const C: () = { struct X; }; } struct X;", 1)]
#[case::active_trait_const_control(
    "trait T { #[cfg(all())] const C: () = { struct X; }; } struct X;",
    2
)]
// R80-SMB0-L1: a false `#[cfg]` on a non-macro expression statement (a block,
// `if`, `match`, loop) hides the items inside it; the active forms are controls.
#[case::inactive_block_statement("fn f() { #[cfg(any())] { struct X; } } struct X;", 1)]
#[case::active_block_statement_control("fn f() { #[cfg(all())] { struct X; } } struct X;", 2)]
#[case::inactive_if_statement("fn f() { #[cfg(any())] if true { struct X; } } struct X;", 1)]
#[case::inactive_match_statement(
    "fn f() { #[cfg(any())] match 0 { _ => { struct X; } } } struct X;",
    1
)]
#[case::inactive_loop_statement("fn f() { #[cfg(any())] loop { struct X; } } struct X;", 1)]
#[case::active_if_statement_control("fn f() { #[cfg(all())] if true { struct X; } } struct X;", 2)]
// R91-SMB0-L1: a false `#[cfg]` on a `match` arm or a struct-literal field
// hides the items inside it; the active forms are the controls.
#[case::inactive_match_arm(
    "fn f(x: u8) { match x { #[cfg(any())] _ => { struct X; } _ => {} } } struct X;",
    1
)]
#[case::active_match_arm_control(
    "fn f(x: u8) { match x { #[cfg(all())] _ => { struct X; } _ => {} } } struct X;",
    2
)]
#[case::inactive_struct_field(
    "fn f() { let _ = S { #[cfg(any())] a: { struct X; 1 } }; } struct X;",
    1
)]
#[case::active_struct_field_control(
    "fn f() { let _ = S { #[cfg(all())] a: { struct X; 1 } }; } struct X;",
    2
)]
fn count_items_named_descends_into_nested_items(#[case] source: &str, #[case] expected: usize) {
    let parsed: syn::File = syn::parse_str(source).unwrap();
    assert_eq!(count_items_named(&parsed.items, "X"), expected);
}

/// R43-SM-L1: a macro item counts (apart from the literal declarations) when
/// its tokens declare the item at any group depth, unless a `#[cfg]` rules it
/// out; a macro naming another item does not count.
/// R44-SM0-L1: a macro that only NAMES the item (`schema_type!(Dto from X)`)
/// declares nothing and does not count, in item or statement position alike.
#[rstest::rstest]
#[case::macro_rules_mentions_name("macro_rules! gen { () => { struct X; } } struct X;", 1)]
#[case::macro_rules_other_name("macro_rules! gen { () => { struct Y; } } struct X;", 0)]
#[case::inactive_macro_item("#[cfg(any())] macro_rules! gen { () => { struct X; } } struct X;", 0)]
#[case::invocation_declaring_struct("gen!(struct X);", 1)]
#[case::invocation_declaring_enum("gen!(enum X {});", 1)]
#[case::invocation_declaring_type("gen!(type X = u8;);", 1)]
#[case::invocation_naming_it("gen!(X);", 0)]
#[case::schema_type_naming_source("schema_type!(UserDto from X, omit = [\"id\"]);", 0)]
#[case::statement_declaring_it("fn f() { gen!(struct X); } struct X;", 1)]
#[case::statement_naming_it("fn f() { gen!(X); } struct X;", 0)]
#[case::inactive_statement_macro("fn f() { #[cfg(any())] gen!(struct X); } struct X;", 0)]
#[case::expression_tail_declares_it("fn f() { gen!(struct X) } struct X;", 1)]
#[case::let_initialiser_declares_it("fn f() { let _ = gen!(struct X); } struct X;", 1)]
// R79-SMI-L1: a false `#[cfg]` on a `let` or on a `macro_rules!` generator
// hides what it declares; the active forms are the controls.
#[case::inactive_let_declares_it("fn f() { #[cfg(any())] let _ = gen!(struct X); } struct X;", 0)]
#[case::active_let_control("fn f() { #[cfg(all())] let _ = gen!(struct X); } struct X;", 1)]
#[case::inactive_generator_invocation(
    "#[cfg(any())] macro_rules! make { ($n:ident) => { struct $n; } } make!(X);",
    0
)]
#[case::active_generator_invocation_control(
    "macro_rules! make { ($n:ident) => { struct $n; } } make!(X);",
    1
)]
#[case::expression_tail_naming_it("fn f() { gen!(X) } struct X;", 0)]
// R80-SMB0-L1: a macro inside a disabled expression statement declares nothing.
#[case::inactive_block_statement_declares_it(
    "fn f() { #[cfg(any())] { gen!(struct X); } } struct X;",
    0
)]
#[case::active_block_statement_control("fn f() { #[cfg(all())] { gen!(struct X); } } struct X;", 1)]
// R91-SMB0-L1: the same for a macro in a disabled match arm or struct-literal field.
#[case::inactive_match_arm_declares_it(
    "fn f(x: u8) { match x { #[cfg(any())] _ => { gen!(struct X); } _ => {} } } struct X;",
    0
)]
#[case::active_match_arm_declares_it_control(
    "fn f(x: u8) { match x { #[cfg(all())] _ => { gen!(struct X); } _ => {} } } struct X;",
    1
)]
#[case::inactive_struct_field_declares_it(
    "fn f() { let _ = S { #[cfg(any())] a: { gen!(struct X); 1 } }; } struct X;",
    0
)]
fn macro_items_naming_the_item(#[case] source: &str, #[case] expected: usize) {
    let parsed: syn::File = syn::parse_str(source).unwrap();
    assert_eq!(count_named(&parsed.items, "X").1, expected);
}

/// R23-SM1: a span without a line (no position reported) for the derive's
/// input, so the identity falls back to the item's own tokens. Two same-named
/// structs of one file with different bodies then keep distinct identities,
/// and the second registration is a duplicate instead of a silent replacement.
#[test]
fn positionless_same_named_items_keep_distinct_identities() {
    let _positions = hide_positions();
    let first: syn::DeriveInput = syn::parse_str("struct User { id: i32 }").unwrap();
    let second: syn::DeriveInput = syn::parse_str("struct User { name: String }").unwrap();
    let file = Path::new("lib.rs");
    let first = derive_source_identity(&first, file);
    let second = derive_source_identity(&second, file);
    assert!(first.starts_with("lib.rs::User@tokens:"), "{first}");
    assert_ne!(first, second);
}

/// The same item (identical tokens) gets the same identity: the suffix is a
/// function of the item, not of when it was expanded.
#[test]
fn positionless_identity_is_stable_for_the_same_item() {
    let _positions = hide_positions();
    let one: syn::DeriveInput = syn::parse_str("struct User { id: i32 }").unwrap();
    let two: syn::DeriveInput = syn::parse_str("struct User { id: i32 }").unwrap();
    let file = Path::new("lib.rs");
    assert_eq!(
        derive_source_identity(&one, file),
        derive_source_identity(&two, file)
    );
}

/// Two types one macro calls by a name of its own, with other fields where it is called
/// again: the last one stays, and it is no error (the name is nowhere the author could
/// change it). A type of another macro, or of none, conflicts as ever.
#[test]
fn the_types_of_one_macro_take_each_others_place() {
    let key = "__same_macro_twice__";
    let of = |file: &str, field: &str, in_macro: Option<&str>| {
        let mut metadata = StructMetadata::new(
            key.to_string(),
            format!("struct ListQuery {{ {field} : u32 }}"),
        )
        .with_source_identity(format!("src/routes/{file}.rs::ListQuery@1:0"));
        metadata.name_in_macro = in_macro.map(str::to_string);
        metadata
    };
    super::tests::remove_current_crate_schema(key);
    let register = |metadata| register_schema(key.to_string(), metadata);
    let stored = || current_crate_schemas()[key].definition.clone();
    let macros = Some("src/macros.rs@3:19");
    assert_eq!(register(of("a", "page", macros)), Ok(()));
    assert_eq!(register(of("b", "size", macros)), Ok(()));
    assert!(stored().contains("size"));
    for other in [None, Some("src/macros.rs@9:19")] {
        assert_eq!(register(of("c", "no", other)), Err(()));
        assert!(stored().contains("size"));
    }
    let text = same_macro_warning("ListQuery");
    assert!(
        text.starts_with("warning: vespera: a macro writes"),
        "{text}"
    );
    super::tests::remove_current_crate_schema(key);
}

/// The token a derive reads the number of its macro call off is one the macro writes.
#[rstest::rstest]
#[case::a_struct("pub struct Item { a: u8 }", 4)]
#[case::an_enum("enum Item { A }", 0)]
#[case::a_union("pub(crate) union Item { a: u8 }", 11)]
fn the_keyword_of_an_item(#[case] item: &str, #[case] column: usize) {
    let input: syn::DeriveInput = syn::parse_str(item).unwrap();
    assert_eq!(keyword(&input).start().column, column);
}

/// A type whose name the macro is given tells the other items of the call where it is;
/// one its file declares is of no call.
#[test]
fn a_type_named_by_the_call_tells_the_others() {
    use crate::schema_macro::crate_layout::{place_at, place_of_call, test_call_site::expand_at};
    let dir = tempfile::TempDir::new().unwrap();
    let file = dir.path().join("a.rs");
    std::fs::write(&file, "query!(Page);\npub struct Item;\n").unwrap();
    let place = |name: &str, mark: &str, call: u32| {
        let _site = expand_at(dir.path().join("macros.rs"), 3)
            .with_token(name, &file, mark)
            .in_call(call);
        crate::schema_macro::file_cache::bump_epoch();
        let input: syn::DeriveInput = syn::parse_str(&format!("pub struct {name};")).unwrap();
        place_at(input.ident.span(), keyword(&input), TokenStream::new);
        process_derive_schema(&input).0.unwrap();
        place_of_call(call).map(|(_, at)| (at.line, at.column))
    };
    assert_eq!(place("Page", "query!(", 7_400_001), Some((1, 7)));
    assert_eq!(place("Item", "struct ", 7_400_002), None);
}

/// What tells two such types from others: where the macro has the name.
#[test]
fn a_type_named_by_a_macro_says_where() {
    use crate::schema_macro::crate_layout::{place_at, test_call_site::expand_at};
    let dir = tempfile::TempDir::new().unwrap();
    let file = |name: &str, text: &str| {
        let file = dir.path().join(name);
        std::fs::write(&file, text).unwrap();
        file
    };
    let macros = "macro_rules! query {\n    ($f:ident) => {\n        #[derive(Schema)] struct ListQuery { $f: u32 }\n    };\n}\n";
    let macros = file("macros.rs", macros);
    let call = file("a.rs", "mod inner {\n    query!(page);\n}\n");
    let _site = expand_at(macros.clone(), 3).with_token("page", &call, "query!");
    crate::schema_macro::file_cache::bump_epoch();
    let input: syn::DeriveInput = syn::parse_str("struct ListQuery { page: u32 }").unwrap();
    place_at(input.ident.span(), keyword(&input), || {
        quote::ToTokens::to_token_stream(&input)
    });
    let in_macro = Some(format!("{}@3:0", macros.display()));
    let identity = Some(format!("{}::ListQuery@2:11", call.display()));

    let (metadata, _) = process_derive_schema(&input);
    let metadata = metadata.unwrap();
    assert_eq!(metadata.name_in_macro, in_macro);
    assert_eq!(metadata.source_identity, identity);
    let dto = named_type_metadata("Query", &input.ident, "struct ListQuery {}".to_string());
    assert_eq!(dto.name_in_macro, in_macro);
    assert_eq!(dto.source_identity, identity);
}
