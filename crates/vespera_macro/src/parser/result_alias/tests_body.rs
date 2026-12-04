//! Aliases inside a `Json` response body are expanded like the other response
//! positions, and request bodies are left as written (sidecar of
//! `result_alias`; `use super::*` semantics).

use rstest::rstest;

use super::*;

fn expand_return(file_src: &str, ret: &str) -> String {
    let file: syn::File = syn::parse_str(file_src).unwrap();
    let mut sig: syn::Signature = syn::parse_str(&format!("fn handler() {ret}")).unwrap();
    expand_return_type_alias(&mut sig, None, Some(&file), None);
    let output = &sig.output;
    quote::quote!(#output).to_string()
}

/// `Json<UserList>` documents the aliased body: the alias is expanded inside
/// the wrapper, alone or in a `Result` / tuple.
#[rstest]
#[case::json_body(
    "type UserList = Vec<User>;",
    "-> Json<UserList>",
    "-> Json < Vec < User > >"
)]
#[case::json_generic_body(
    "type Page<T> = Vec<T>;",
    "-> Json<Page<User>>",
    "-> Json < Vec < User > >"
)]
#[case::json_body_in_result(
    "type UserList = Vec<User>;",
    "-> Result<Json<UserList>, AppError>",
    "-> Result < Json < Vec < User > > , AppError >"
)]
#[case::json_body_in_tuple(
    "type UserList = Vec<User>;",
    "-> (StatusCode, Json<UserList>)",
    "-> (StatusCode , Json < Vec < User > >)"
)]
#[case::json_body_alias_of_alias(
    "type Inner = Vec<User>; type UserList = Inner;",
    "-> Json<UserList>",
    "-> Json < Vec < User > >"
)]
// Only a `Json` / `Form` body is a response position: other wrappers and
// plain arguments document no alias body, so they are left as written.
#[case::form_body(
    "type UserList = Vec<User>;",
    "-> Form<UserList>",
    "-> Form < Vec < User > >"
)]
#[case::html_body_untouched("type Page = String;", "-> Html<Page>", "-> Html < Page >")]
#[case::vec_argument_untouched(
    "type UserList = Vec<User>;",
    "-> Vec<UserList>",
    "-> Vec < UserList >"
)]
// The containers the schema unwraps inside a body are walked, so an alias
// spelled inside them documents the same items as one spelled through an
// alias argument (`Json<Page<Row>>` with `type Page<T> = Vec<T>`).
#[case::json_vec_of_alias("type Row = User;", "-> Json<Vec<Row>>", "-> Json < Vec < User > >")]
#[case::json_option_of_alias(
    "type Row = User;",
    "-> Json<Option<Row>>",
    "-> Json < Option < User > >"
)]
#[case::json_box_of_alias("type Row = User;", "-> Json<Box<Row>>", "-> Json < Box < User > >")]
#[case::json_nested_containers(
    "type Row = User;",
    "-> Json<Vec<Option<Row>>>",
    "-> Json < Vec < Option < User > > >"
)]
#[case::json_map_value_of_alias(
    "type Row = User;",
    "-> Json<HashMap<String, Row>>",
    "-> Json < HashMap < String , User > >"
)]
// A map's key is not a body position (the schema layer reads only its value).
#[case::json_map_key_untouched(
    "type Key = String;",
    "-> Json<HashMap<Key, u8>>",
    "-> Json < HashMap < Key , u8 > >"
)]
#[case::json_wrapper_of_alias_untouched(
    "type Row = User;",
    "-> Json<Html<Row>>",
    "-> Json < Html < Row > >"
)]
#[case::form_vec_of_alias("type Row = User;", "-> Form<Vec<Row>>", "-> Form < Vec < User > >")]
#[case::json_in_result_vec_of_alias(
    "type Row = User;",
    "-> Result<Json<Vec<Row>>, AppError>",
    "-> Result < Json < Vec < User > > , AppError >"
)]
// An array, a slice or a reference is transparent to the schema layer, so an
// alias element is a body position too.
#[case::json_array_of_alias("type Row = User;", "-> Json<[Row; 2]>", "-> Json < [User ; 2] >")]
#[case::json_slice_of_alias("type Row = User;", "-> Json<&[Row]>", "-> Json < & [User] >")]
#[case::json_reference_of_alias("type Row = User;", "-> Json<&Row>", "-> Json < & User >")]
// The same shapes at the top level are left as written.
#[case::top_level_array_untouched("type Row = User;", "-> [Row; 2]", "-> [Row ; 2]")]
#[case::top_level_slice_untouched("type Row = User;", "-> [Row]", "-> [Row]")]
// Outside a body a container is not a response position: the top-level
// `Vec<Row>` and `Option<Row>` keep the alias as written.
#[case::top_level_vec_of_alias_untouched("type Row = User;", "-> Vec<Row>", "-> Vec < Row >")]
#[case::top_level_option_of_alias_untouched(
    "type Row = User;",
    "-> Option<Row>",
    "-> Option < Row >"
)]
// An alias argument is a body position: the alias may splice it into a `Json`.
#[case::alias_argument_spliced_into_json(
    "type Page<T> = Json<T>; type Row = User;",
    "-> Page<Vec<Row>>",
    "-> Json < Vec < User > >"
)]
// A defaulted parameter is spliced into the body the same way, so the alias
// inside a default is a body position too (the use site leaves it out).
#[case::container_default_of_alias(
    "type Row = User; type Page<T, U = Vec<Row>> = Json<U>;",
    "-> Page<Foo>",
    "-> Json < Vec < User > >"
)]
#[case::alias_default_of_alias(
    "type Row = User; type Users = Vec<Row>; type Page<T, U = Users> = Json<U>;",
    "-> Page<Foo>",
    "-> Json < Vec < User > >"
)]
// A default that names an earlier parameter still resolves through it.
#[case::default_naming_earlier_parameter(
    "type Row = User; type Users<T> = Vec<T>; type Page<T, U = Users<T>> = Json<U>;",
    "-> Page<Row>",
    "-> Json < Vec < User > >"
)]
fn expands_aliases_inside_json_bodies(
    #[case] file_src: &str,
    #[case] ret: &str,
    #[case] expected: &str,
) {
    assert_eq!(expand_return(file_src, ret), expected);
}

/// The gate reads the source file for an alias that is only a `Json` body, and
/// for a wrapper name itself (`Html<Page>`, `Response<User>`): a user
/// `type Html<T>` in scope is what that name means, so only the file tells
/// whether there is one. A plain name with no alias position is not gated.
#[rstest]
#[case::json_body("-> Json<UserList>", true)]
#[case::json_in_result("-> Result<Json<UserList>, AppError>", true)]
#[case::json_of_builtin("-> Json<u8>", true)]
#[case::form_body("-> Form<UserList>", true)]
#[case::json_of_container("-> Json<Vec<Row>>", true)]
#[case::json_of_map_value("-> Json<HashMap<String, Row>>", true)]
// A `Result` with three type arguments is no alias candidate (its arity is
// not 1 or 2), so its arguments are searched as response positions; a lifetime
// argument among them is skipped.
#[case::result_of_three_arguments("-> Result<UserList, AppError, u8>", true)]
#[case::result_of_three_arguments_with_lifetime("-> Result<'static, UserList, AppError, u8>", true)]
#[case::html_body("-> Html<Page>", true)]
#[case::axum_response_name("-> Response<User>", true)]
#[case::no_alias_position("-> ()", false)]
fn gate_follows_json_bodies(#[case] ret: &str, #[case] expected: bool) {
    let sig: syn::Signature = syn::parse_str(&format!("fn handler() {ret}")).unwrap();
    assert_eq!(needs_alias_expansion(&sig), expected);
}

/// An alias in a `Json` body declared by another file of the crate is found
/// there too, the same as any other response position.
#[test]
fn crate_wide_lookup_expands_a_json_body_alias() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path();
    std::fs::write(src.join("models.rs"), "pub type UserList = Vec<User>;").unwrap();
    crate::schema_macro::file_cache::bump_epoch();

    let mut sig: syn::Signature = syn::parse_str("fn h() -> Json<UserList>").unwrap();
    assert!(expand_return_type_alias(&mut sig, None, None, Some(src)));
    let output = &sig.output;
    assert_eq!(
        quote::quote!(#output).to_string(),
        "-> Json < Vec < User > >"
    );
}

/// A builtin OpenAPI name is an alias like any other when a `type` item in the
/// handler's file defines it: the bare `Date` means the crate's `AppDate`, not
/// a date string. An imported builtin name is another crate's, so a same-named
/// alias elsewhere in the crate is unrelated.
#[rstest]
#[case::body_alias("pub type Date = AppDate;", "-> Json<Date>", "-> Json < AppDate >")]
#[case::return_alias("pub type Uuid<T> = Envelope<T>;", "-> Uuid<u8>", "-> Envelope < u8 >")]
#[case::imported_name_is_not_an_alias(
    "use chrono::Date; mod other { pub type Date = AppDate; }",
    "-> Json<Date>",
    "-> Json < Date >"
)]
fn builtin_named_aliases_follow_the_handler_file(
    #[case] file_src: &str,
    #[case] ret: &str,
    #[case] expected: &str,
) {
    assert_eq!(expand_return(file_src, ret), expected);
}
