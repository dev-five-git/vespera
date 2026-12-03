//! Bare path arguments (`fn get(session: Session)` on `/u/{session}`): the
//! schema of the segment is the argument's type only when that type describes
//! one segment. A struct, an object, an array or a data enum is a custom
//! extractor (or a value that is not a segment), so the string placeholder
//! stays; a unit-variant enum (a string), a scalar and a newtype over one keep
//! their schema (R68-P0-L2; sidecar of `operation`, `use super::*` semantics).

use std::collections::{HashMap, HashSet};

use rstest::rstest;
use vespera_core::schema::{SchemaRef, SchemaType};

use super::OperationRouteConfig;
use super::build_operation_from_function;

/// What the schema of the `name` path parameter is.
#[derive(Debug, PartialEq)]
enum Shape {
    /// The `{type: string}` placeholder every path segment starts from.
    Placeholder,
    /// A `$ref` to a component (a unit-variant enum here).
    Ref,
    /// An inline integer.
    Integer,
    /// Anything else, as its JSON.
    Other(String),
}

fn shape_of(sig_src: &str, name: &str, definitions: &[(&str, &str)]) -> Shape {
    let sig: syn::Signature = syn::parse_str(sig_src).expect("signature parse failed");
    let known: HashSet<&str> = definitions.iter().map(|(name, _)| *name).collect();
    let definitions: HashMap<&str, &str> = definitions.iter().copied().collect();
    let op = build_operation_from_function(
        &sig,
        &format!("/u/{{{name}}}"),
        &known,
        &definitions,
        OperationRouteConfig::default(),
    );
    let schema = op
        .parameters
        .unwrap_or_default()
        .into_iter()
        .find(|param| param.name == name)
        .and_then(|param| param.schema)
        .expect("path parameter with a schema");
    match &schema {
        SchemaRef::Ref(_) => Shape::Ref,
        SchemaRef::Inline(inline) if inline.schema_type == Some(SchemaType::Integer) => {
            Shape::Integer
        }
        SchemaRef::Inline(_) => {
            let json = serde_json::to_value(&schema).unwrap();
            let placeholder =
                serde_json::to_value(crate::parser::parameters::string_path_schema()).unwrap();
            if json == placeholder {
                Shape::Placeholder
            } else {
                Shape::Other(json.to_string())
            }
        }
    }
}

const SESSION: (&str, &str) = ("Session", "pub struct Session { pub id: u32 }");
const ROLE: (&str, &str) = ("Role", "pub enum Role { Admin, User }");
const EVENT: (&str, &str) = ("Event", "pub enum Event { Login(u32), Logout }");
const USER_ID: (&str, &str) = ("UserId", "pub struct UserId(pub u64);");
const SLUG: (&str, &str) = ("Slug", "#[serde(transparent)] pub struct Slug(Role);");
const OWNED: (&str, &str) = ("Owned", "pub struct Owned(Session);");
// Two same-named declarations: the bare ident `Status` aliases the enum, and
// `b::Status` is the struct (the scoped keys tell them apart).
const STATUS: (&str, &str) = ("Status", "pub enum Status { Active, Inactive }");
const A_STATUS: (&str, &str) = ("a::Status", "pub enum Status { Active, Inactive }");
const B_STATUS: (&str, &str) = ("b::Status", "pub struct Status { pub id: u32 }");

#[rstest]
#[case::custom_struct_is_placeholder("fn get(session: Session) -> String", &[SESSION], Shape::Placeholder)]
#[case::unit_enum_is_ref("fn get(session: Role) -> String", &[ROLE], Shape::Ref)]
#[case::data_enum_is_placeholder("fn get(session: Event) -> String", &[EVENT], Shape::Placeholder)]
#[case::vec_is_placeholder("fn get(session: Vec<u32>) -> String", &[], Shape::Placeholder)]
#[case::scalar_is_kept("fn get(session: u32) -> String", &[], Shape::Integer)]
#[case::unknown_type_is_placeholder("fn get(session: OrgCtx) -> String", &[], Shape::Placeholder)]
#[case::newtype_over_scalar_is_ref("fn get(session: UserId) -> String", &[USER_ID], Shape::Ref)]
#[case::transparent_over_unit_enum_is_ref("fn get(session: Slug) -> String", &[ROLE, SLUG], Shape::Ref)]
#[case::newtype_over_struct_is_placeholder("fn get(session: Owned) -> String", &[SESSION, OWNED], Shape::Placeholder)]
#[case::scoped_struct_is_not_the_bare_enum("fn get(session: b::Status) -> String", &[STATUS, A_STATUS, B_STATUS], Shape::Placeholder)]
#[case::scoped_enum_is_ref("fn get(session: a::Status) -> String", &[STATUS, A_STATUS, B_STATUS], Shape::Ref)]
fn bare_path_argument_keeps_only_segment_schemas(
    #[case] sig: &str,
    #[case] definitions: &[(&str, &str)],
    #[case] expected: Shape,
) {
    assert_eq!(shape_of(sig, "session", definitions), expected);
}
