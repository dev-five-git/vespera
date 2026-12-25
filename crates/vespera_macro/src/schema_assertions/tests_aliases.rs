//! A field of a `type` alias of the crate: the leaves of what the alias stands for are
//! asserted, wherever it is declared and however it comes to the item.

use std::path::Path;

use rstest::rstest;
use tempfile::TempDir;

use super::tests::{asserted, checked};
use super::tests_emission::places;
use super::*;
use crate::env_access::{COMPILER_ARGS_KEY, test_env::set_var};
use crate::schema_macro::crate_layout::test_call_site;
use crate::schema_macro::file_cache::{bump_epoch, facet_parses};

/// The modules around the file of the derive.
const CRATE: &[(&str, &str)] = &[
    (
        "src/lib.rs",
        "mod ids; mod models; mod circle; mod odd { pub mod kept; pub type Text = String; }\n\
         mod prelude { pub use crate::ids::*; pub use super::odd::Text as Words; }\npub type Top = u8;",
    ),
    (
        "src/ids.rs",
        "use crate::models::user::User; use std::collections::HashMap as Map;\n\
         pub type OrderId = i64; pub type Email = Option<String>; pub type Users = Vec<User>;\n\
         pub type Owner = User; pub type Owners = Owner; pub type Nested = Vec<Owner>;\n\
         pub type Named<T> = Map<String, T>; pub type Paged<T> = crate::models::Page<T>;\n\
         pub type Many<T> = Vec<T>; pub type Same<T> = T; pub type Pair<A, B = A> = (B, [A; 2]);\n\
         pub type Call = fn() -> u8; #[cfg(unix)] pub type Handle = i32; #[cfg(windows)] pub type Handle = u64;\n\
         pub struct Plain; pub mod inner { pub type Deep = super::OrderId; }",
    ),
    (
        "src/models/mod.rs",
        "pub mod user; pub mod order; pub use crate::ids::Email; pub use self::user::*;\n\
         pub use crate::ids as keys; pub struct Page<T>(T);",
    ),
    (
        "src/models/user.rs",
        "pub struct User; pub type UserId = u32; type r#Type = u8;",
    ),
    ("src/odd/kept.rs", "pub type Kept = bool;"),
    (
        "src/circle/mod.rs",
        "pub mod a { pub use super::b::*; } pub mod b { pub use super::a::*; pub use super::c::*; }\n\
         pub mod c { pub type Round = u8; } use self::d::{One, Two}; pub mod d { pub use super::{One, Two}; }",
    ),
];

/// The crate with the file `src/models/order.rs` that reads `text`.
fn crate_with(text: &str) -> TempDir {
    let dir = TempDir::new().unwrap();
    for (file, text) in CRATE.iter().chain([&("src/models/order.rs", text)]) {
        let file = dir.path().join(file);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, text).unwrap();
    }
    dir
}

/// What the derive of `item`, whose name stands at `position` of `file` in the crate at
/// `root`, asserts.
fn emitted_at(
    root: &Path,
    file: &str,
    item: &syn::DeriveInput,
    position: Option<proc_macro2::LineColumn>,
) -> TokenStream {
    let file = root.join(file);
    let _manifest = set_var("CARGO_MANIFEST_DIR", root);
    let _args = set_var(COMPILER_ARGS_KEY, "rustc\n--extern\nother=libother.rlib");
    let _site = test_call_site::set(file.clone());
    bump_epoch();
    let site = ItemSite::of(&item.ident.to_string(), position, &file);
    emit_field_assertions(item, &checked(item), &site)
}

/// The leaves it asserts.
fn leaves_at(
    root: &Path,
    file: &str,
    item: &syn::DeriveInput,
    position: Option<proc_macro2::LineColumn>,
) -> Vec<String> {
    asserted(emitted_at(root, file, item, position).to_string())
}

/// The struct `S` of `text`, wherever it is declared in it.
fn derive_in(text: &str) -> syn::DeriveInput {
    struct Finder(Option<syn::DeriveInput>);
    impl Reader<'_> for Finder {
        fn read(&mut self, node: Node<'_>) {
            if let Node::Item(syn::Item::Struct(item)) = node
                && item.ident == "S"
            {
                self.0 = Some(syn::parse_quote!(#item));
            }
            walk(self, node);
        }
    }
    let mut finder = Finder(None);
    finder.read(Node::File(&syn::parse_file(text).unwrap()));
    finder.0.unwrap()
}

/// The leaves the derive of the struct `S` in `src/models/order.rs`, which reads `text`,
/// asserts. No file is parsed to tell.
fn leaves(text: &str) -> Vec<String> {
    let dir = crate_with(text);
    let item = derive_in(text);
    let before = facet_parses();
    let position = Some(item.ident.span().start());
    let found = leaves_at(dir.path(), "src/models/order.rs", &item, position);
    assert_eq!(facet_parses(), before);
    found
}

/// An alias next to the item: its names are the ones the item sees, so whatever it stands for
/// can be asserted. One of a single type of the crate is asserted as it is written.
#[rstest]
#[case::scalar("type Id = i64; struct S { a: Id, b: Option<Id>, c: Vec<Id> }", &[])]
#[case::container("type Items = Vec<Item>; struct S { a: Items }", &["Item"])]
#[case::a_type_of_the_crate("type One = Item; struct S { a: One, b: Vec<One>, c: Item }", &["One", "One", "Item"])]
#[case::the_same_in_another("type One = Item; type Two = (One, One); struct S { a: Two, b: One }", &["Item", "Item", "One"])]
#[case::of_an_alias("type A = B; type B = Option<Item>; struct S { a: A }", &["Item"])]
#[case::generic("type Paged<T> = Page<T>; struct S { a: Paged<Item> }", &["Paged<Item>"])]
#[case::defaults(
    "type D<T, K = String, V = Vec<T>> = (HashMap<K, V>, K); struct S { a: D<Item>, b: D<u8, Item> }",
    &["Item", "Item"]
)]
#[case::shapes("type A<'a> = &'a [Item]; type B = (Item, [Other; 2]); struct S { a: A<'static>, b: B }",
    &["Item", "Item", "Other"])]
#[case::lifetimes(
    "type Text<'a> = Name<'a>; type Texts<'b, T> = (Vec<Text<'b>>, Pair<'b, T>);\n\
     struct S<'a> { a: Text<'static>, b: Texts<'static, Item>, c: Text<'a>, d: &'a u8 }",
    &["Text<'static>", "Name<'static>", "Pair<'static,Item>"]
)]
#[case::file_alias("use std::collections::HashMap as Map; type A = Map<String, Item>; struct S { a: A }", &["Item"])]
#[case::serde_json("type A = serde_json::Map<String, Item>; type B = serde_json::Value; struct S { a: A, b: B }", &["Item"])]
#[case::parameter_of_the_struct("type Id = i64; struct S<Id> { a: Id, b: Vec<Id> }", &[])]
#[case::given_a_parameter("type Paged<T> = Vec<T>; struct S<T> { a: Paged<T> }", &[])]
#[case::in_its_own_module("mod dto { type Id = i64; struct S { a: Id, b: self::Id } }", &[])]
#[case::in_its_own_block("fn f() { type Id = i64; struct S { a: Id } }", &[])]
#[case::around_the_block("type Id = i64; fn f() { struct S { a: Id } }", &[])]
#[case::nearer_item("type Id = i64; fn f() { struct Id; struct S { a: Id } }", &["Id"])]
#[case::nearer_import("type Id = i64; fn f() { use other::Id; struct S { a: Id } }", &["Id"])]
#[case::nearer_item_of_its_type("type A = Item; fn f() { struct Item; struct S { a: A } }", &["A"])]
#[case::raw("type r#type = i64; struct S { a: r#type }", &[])]
#[case::value_type("type Id = i64; struct S { #[schema(value_type = Vec<Id>)] a: Opaque }", &[])]
#[case::conversion("type Raw = Vec<Item>; #[serde(try_from = \"Raw\")] struct S { a: u8 }", &["Item"])]
fn an_alias_beside_the_item(#[case] text: &str, #[case] expected: &[&str]) {
    assert_eq!(leaves(text), expected);
}

/// What stays asserted as written, and is an error where it has no `Schema` impl: a use no
/// document shows the target of either.
#[rstest]
#[case::no_alias("struct Item; struct S { a: Item }", &["Item"])]
#[case::pointer("type Call = fn(); struct S { a: Call }", &["Call"])]
#[case::constant("type Bytes<const N: usize> = [u8; N]; struct S { a: Bytes<2> }", &["Bytes<2>"])]
#[case::twins("#[cfg(unix)] type Id = i32; #[cfg(windows)] type Id = u64; struct S { a: Id }", &["Id"])]
#[case::called_like_a_known_type("type Redirect = String; struct S { a: Redirect }", &["Redirect"])]
#[case::arguments_it_does_not_take("type Id = i64; struct S { a: Id<u8> }", &["Id<u8>"])]
#[case::argument_it_needs("type Many<T> = Vec<T>; struct S { a: Many }", &["Many"])]
#[case::circle("type A = Vec<B>; type B = Vec<A>; struct S { a: A }", &["A"])]
#[case::ninth(
    "type A = B; type B = C; type C = D; type D = E; type E = F; type F = G; type G = H; type H = I;\n\
     type I = u8; struct S { a: B, b: A }",
    &["A"]
)]
#[case::another_crate("use other::{Id, Tag as T}; struct S { a: Id, b: T, c: other::Id, d: ::other::Id }",
    &["Id", "T", "other::Id", "::other::Id"])]
#[case::std("use std::io::Error; struct S { a: Error, b: std::io::Error }", &["Error", "std::io::Error"])]
#[case::projection("type Id = i64; struct S { a: Id::Out }", &["Id::Out"])]
fn what_is_asserted_as_written(#[case] text: &str, #[case] expected: &[&str]) {
    assert_eq!(leaves(text), expected);
}

/// What an alias stands for is written somewhere else: an error about one of its leaves
/// points at the alias in the field.
#[test]
fn a_leaf_of_an_alias_stands_at_the_alias() {
    let text = "struct S {\n    a: Option<Ids>,\n    b: Item,\n    c: Own,\n}\n\
        type Ids = Vec<Inner>; type Inner = (Item, Vec<Other>); type Own = Item;";
    let dir = crate_with(text);
    let item = derive_in(text);
    let position = Some(item.ident.span().start());
    let emitted = emitted_at(dir.path(), "src/models/order.rs", &item, position);
    assert_eq!(
        asserted(emitted.to_string()),
        ["Item", "Other", "Item", "Own"]
    );
    let word = |line: usize, from: usize, to: usize| [[(line, from), (line, to)]; 2];
    assert_eq!(
        places(emitted),
        [
            word(2, 14, 17),
            word(2, 14, 17),
            word(3, 7, 11),
            word(4, 7, 10)
        ]
    );
}

/// More uses of aliases than one type is looked through are asserted as they stand.
#[test]
fn an_alias_of_very_many_others() {
    let text = "type A = (B, B, B, B, B, B, B); type B = (C, C, C, C, C, C, C);\n\
                type C = (D, D, D, D, D, D, D); type D = u8; struct S { a: A, b: D }";
    let found = leaves(text);
    assert!(!found.is_empty() && found.iter().all(|leaf| ["B", "C", "D"].contains(&&**leaf)));
}

/// An alias of another module, by every way one gets to it. Only the alias itself, for a type
/// of the crate, and what the use gives it can be written here.
#[rstest]
#[case::by_name("use crate::ids::OrderId;", "OrderId", &[])]
#[case::renamed("use crate::ids::OrderId as Id;", "Vec<Id>", &[])]
#[case::from_the_module_above("use super::super::ids::OrderId;", "OrderId", &[])]
#[case::path("", "crate::ids::OrderId", &[])]
#[case::path_of_this_module("", "super::super::ids::inner::Deep", &[])]
#[case::through_a_module("use crate::ids;", "ids::OrderId", &[])]
#[case::through_a_renamed_module("use crate::{ids::{self as keys, inner}, models};", "(keys::OrderId, inner::Deep)", &[])]
#[case::through_a_module_itself("use crate::ids::{self};", "ids::OrderId", &[])]
#[case::through_a_reexported_module("use crate::models::keys;", "(keys::OrderId, keys::inner::Deep, super::keys::Gone)", &["super::keys::Gone"])]
#[case::circle_of_modules("use crate::circle::Two;", "Two::Id", &["Two::Id"])]
#[case::inline_module("use crate::odd::Text;", "Text", &[])]
#[case::file_of_an_inline_module("use crate::odd::kept::Kept;", "Kept", &[])]
#[case::of_the_root("use crate::Top;", "Top", &[])]
#[case::reexport("use crate::models::Email;", "Email", &[])]
#[case::reexported_by_a_glob("use super::UserId;", "UserId", &[])]
#[case::glob("use crate::ids::*;", "OrderId", &[])]
#[case::glob_of_the_module_above("use super::*;", "(Email, UserId)", &[])]
#[case::prelude("use crate::prelude::*;", "(OrderId, Words)", &[])]
#[case::circle_of_globs("use crate::circle::a::*;", "(Round, Gone)", &["Gone"])]
#[case::circle_of_imports("use crate::circle::One;", "One", &["One"])]
#[case::a_type_of_the_crate("use crate::ids::{Owner, Owners};", "(Owner, Vec<Owners>)", &["Owner", "Owners"])]
#[case::types_inside_another("use crate::ids::{Users, Nested};", "(Users, Nested)", &[])]
#[case::given_a_type("use crate::ids::{Named, Paged, Many, Same};",
    "(Named<Item>, Paged<Item>, Many<Many<Item>>, Same<Item>)", &["Item", "Paged<Item>", "Item", "Item"])]
#[case::given_some_types("use crate::ids::Pair;", "(Pair<Item>, Pair<u8, Item>)", &["Item", "Item"])]
#[case::undecided("use crate::ids::Handle;", "Handle", &["Handle"])]
#[case::pointer("use crate::ids::Call;", "Call", &["Call"])]
#[case::a_struct("use crate::{ids::Plain, models::user::User};", "(Plain, User)", &["Plain", "User"])]
#[case::no_such_file("use crate::gone::Id;", "Id", &["Id"])]
#[case::above_the_root("use super::super::super::Id;", "Id", &["Id"])]
#[case::own_struct_over_a_glob("use crate::ids::*; struct OrderId;", "OrderId", &["OrderId"])]
#[case::a_module_called_like_its_type("use Id::Id; mod Id { pub type Id = u8; }", "Id", &[])]
fn an_alias_of_another_module(#[case] imports: &str, #[case] ty: &str, #[case] expected: &[&str]) {
    let text = format!("{imports} struct Item; struct S {{ a: {ty} }}");
    assert_eq!(leaves(&text), expected);
}

/// An item of an inline module sees what a glob brings in from the file around it.
#[test]
fn an_item_of_an_inline_module() {
    let text = "use crate::ids::OrderId; type Tag = String;\n\
                mod dto { use super::*; struct S { a: OrderId, b: Tag, c: super::Tag } }";
    assert_eq!(leaves(text), [""; 0]);
}

/// The item a macro writes is not among those of the file. Its names are the ones of the
/// module the macro was given its name in; without a position only a path from the crate root
/// tells.
#[test]
fn an_item_a_macro_writes() {
    let text = "type Id = u8;\nmod dto {\n    use crate::ids::OrderId;\n    write!(S);\n}\n";
    let dir = crate_with(text);
    let item = syn::parse_quote!(
        struct S {
            a: OrderId,
            b: crate::ids::OrderId,
            c: Id,
        }
    );
    let at = |line| Some(proc_macro2::LineColumn { line, column: 0 });
    let leaves = |position| leaves_at(dir.path(), "src/models/order.rs", &item, position);
    assert_eq!(leaves(at(4)), ["Id"]);
    assert_eq!(leaves(at(1)), ["OrderId"]);
    assert_eq!(leaves(None), ["OrderId", "Id"]);
}

/// The next expansion sees the edit of a file an alias was found, or looked for, in.
#[test]
fn an_edit_of_the_alias_is_seen() {
    let text = "use crate::ids::{OrderId, Plain}; struct S { a: OrderId, b: Plain }";
    let dir = crate_with(text);
    let item = derive_in(text);
    let leaves = || leaves_at(dir.path(), "src/models/order.rs", &item, None);
    assert_eq!(leaves(), ["Plain"]);
    let edited = "pub struct OrderId; pub type Plain = Vec<u8>;";
    std::fs::write(dir.path().join("src/ids.rs"), edited).unwrap();
    assert_eq!(leaves(), ["OrderId"]);
}
