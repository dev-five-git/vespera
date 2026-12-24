//! A type, a constant or a function a private module holds and a `use` beside that
//! module re-exports (`mod status; pub use status::Status;`): a DTO of another module
//! names it as every other module does, by the re-export.

use std::collections::HashMap;

use rstest::rstest;

use super::file_lookup::set_test_call_site_module;
use super::generate_type::generate_schema_type_code;
use super::input::SchemaTypeInput;

/// The tokens of `Dto from <source>` written in `crate::routes`, for a crate with the
/// given `src` files beside its `lib.rs`.
fn dto(source: &str, files: &[(&str, &str)]) -> syn::Result<String> {
    let dir = tempfile::TempDir::new().unwrap();
    let root = ("lib.rs", "pub mod models;\npub mod routes;\n");
    for (path, content) in files.iter().chain([&root]) {
        let file = dir.path().join("src").join(path);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, content).unwrap();
    }
    let _env = crate::env_access::test_env::set_var("CARGO_MANIFEST_DIR", dir.path());
    crate::schema_macro::file_cache::bump_epoch();
    let _call_site = set_test_call_site_module("crate::routes");
    let input: SchemaTypeInput = syn::parse_str(&format!("Dto from {source}"))?;
    generate_schema_type_code(&input, &HashMap::new()).map(|(tokens, _)| tokens.to_string())
}

const STATUS: &str = "pub enum Status { Open }\n\
     pub mod kind { pub enum Kind { A } enum Hidden { B } }\n\
     pub const LEN: usize = 4;\n\
     pub fn open() -> Status { Status::Open }\n";

/// A DTO of `models/user.rs`, whose `Model` has the one `field`, beside a private
/// `status` module of which `models.rs` has the import `reexport`.
fn dto_of(reexport: &str, imports: &str, field: &str) -> syn::Result<String> {
    let models = format!("mod status;\n{reexport}\npub mod user;\n");
    let user = format!("{imports}\npub struct Model {{ {field} }}\n");
    let files = [
        ("models.rs", models.as_str()),
        ("models/status.rs", STATUS),
        ("models/user.rs", user.as_str()),
    ];
    dto("crate::models::user::Model", &files)
}

/// However the source comes by the type: it was refused as "`status` is private to
/// `crate::models`", though `crate::models::Status` names it from everywhere.
#[rstest]
#[case::through_super("", "super::Status")]
#[case::glob_import("use super::*;", "Status")]
#[case::import_of_the_reexport("use super::Status;", "Status")]
#[case::import_of_the_private_path("use super::status::Status;", "Status")]
#[case::the_private_path("", "super::status::Status")]
#[case::generic_argument("use super::*;", "Option<Vec<Status>>")]
fn a_type_is_named_by_its_reexport(
    #[case] imports: &str,
    #[case] written: &str,
    #[values(
        "pub use status::Status;",
        "pub use status::*;",
        "pub(crate) use self::status::{Status, kind};"
    )]
    reexport: &str,
) {
    let tokens = dto_of(reexport, imports, &format!("pub status: {written}")).unwrap();
    assert!(tokens.contains("crate :: models :: Status"), "{tokens}");
}

/// The names behind a re-exported module, a constant in an array length, and the
/// functions of serde attributes.
#[rstest]
#[case::type_of_a_module(
    "pub use status::kind;",
    "pub kind: super::kind::Kind",
    "crate :: models :: kind :: Kind"
)]
#[case::array_length(
    "pub use status::LEN;",
    "pub hash: [u8; super::LEN]",
    "crate :: models :: LEN"
)]
#[case::length_of_the_glob(
    "pub use status::*;",
    "pub hash: [u8; super::status::LEN]",
    "crate :: models :: LEN"
)]
#[case::serde_default(
    "pub use status::{Status, open};",
    "#[serde(default = \"super::open\")] pub status: super::Status",
    "\"crate::models::open\""
)]
#[case::serde_codec(
    "pub use status::kind;",
    "#[serde(with = \"super::kind\")] pub kind: super::kind::Kind",
    "\"crate::models::kind\""
)]
fn whatever_a_dto_names_is_named_by_its_reexport(
    #[case] reexport: &str,
    #[case] field: &str,
    #[case] expected: &str,
) {
    let tokens = dto_of(reexport, "", field).unwrap();
    assert!(tokens.contains(expected), "{tokens}");
}

/// Nothing outside `crate::models` can name the item: the refusal stays.
#[rstest]
#[case::no_reexport("", "pub status: super::status::Status")]
#[case::private_import("use status::Status;", "pub status: super::Status")]
#[case::private_glob("use status::*;", "pub status: super::Status")]
#[case::another_name("pub use status::Status as State;", "pub status: super::State")]
#[case::private_item_of_the_module("pub use status::kind;", "pub kind: super::kind::Hidden")]
fn what_no_reexport_names_is_refused(#[case] reexport: &str, #[case] field: &str) {
    let tokens = dto_of(reexport, "", field).unwrap();
    assert!(tokens.contains("is private to"), "{tokens}");
}

/// A source of a private module, the layout most crates have: the types beside it are
/// re-exported with it, through one private module or two.
#[rstest]
#[case::one_module(
    &[
        ("models.rs", "mod user;\npub use user::{Model, Role};\n"),
        ("models/user.rs", "pub enum Role { Admin }\npub struct Model { pub role: Role }\n"),
    ]
)]
#[case::two_modules(
    &[
        ("models.rs", "mod entities;\npub use entities::{Model, Role};\n"),
        ("models/entities.rs", "mod user;\npub use user::{Model, Role};\n"),
        (
            "models/entities/user.rs",
            "pub enum Role { Admin }\npub struct Model { pub role: Role }\n"
        ),
    ]
)]
#[case::globs(
    &[
        ("models.rs", "mod entities;\npub use entities::*;\n"),
        ("models/entities.rs", "mod user;\npub use user::*;\n"),
        (
            "models/entities/user.rs",
            "pub enum Role { Admin }\npub struct Model { pub role: Role }\n"
        ),
    ]
)]
fn a_source_of_a_private_module_has_its_types(#[case] files: &[(&str, &str)]) {
    let tokens = dto("crate::models::Model", files).unwrap();
    assert!(
        tokens.contains("role : crate :: models :: Role"),
        "{tokens}"
    );
}

/// The same of a constant and of a function, which a second `use` hands on.
#[test]
fn a_source_of_a_private_module_has_its_values() {
    let user = "pub const LEN: usize = 4;\n\
         pub fn seed() -> [u8; LEN] { [1; LEN] }\n\
         pub struct Model { #[serde(default = \"seed\")] pub seed: [u8; LEN] }\n";
    let files = [
        (
            "models.rs",
            "mod entities;\npub use entities::{LEN, Model, seed};\n",
        ),
        (
            "models/entities.rs",
            "mod user;\npub use user::{LEN, Model, seed};\n",
        ),
        ("models/entities/user.rs", user),
    ];
    let tokens = dto("crate::models::Model", &files).unwrap();
    for named in ["\"crate::models::seed\"", "[u8 ; crate :: models :: LEN]"] {
        assert!(tokens.contains(named), "{tokens}");
    }
}
