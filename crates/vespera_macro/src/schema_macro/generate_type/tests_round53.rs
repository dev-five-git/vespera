//! Round-53 `schema_type!` fixes: a `rename` / `add` name that only a
//! statically removed `#[cfg]` field carries is not a collision.

use std::collections::HashMap;

use super::*;
use crate::env_access::{COMPILER_ARGS_KEY, test_env::set_var};
use crate::schema_macro::SchemaTypeInput;

/// `legacy` only exists with `feature = "legacy"`.
const SOURCE: &str = r#"
pub struct Src {
    pub id: i64,
    #[cfg(feature = "legacy")]
    pub legacy: i64,
}
"#;

const FEATURE_OFF: &str = "rustc\n--crate-name\nx\n";
const FEATURE_ON: &str = "rustc\n--crate-name\nx\n--cfg\nfeature=\"legacy\"";

/// The generated code of `dsl` with the compiler command line `args`, or the
/// error it is refused with.
fn generate_with(args: &str, dsl: &str) -> Result<String, String> {
    let _args = set_var(COMPILER_ARGS_KEY, args);
    let storage = HashMap::from([(
        "Src".to_string(),
        StructMetadata::new("Src".to_string(), SOURCE.to_string()),
    )]);
    let input: SchemaTypeInput = syn::parse_str(dsl).unwrap();
    generate_schema_type_code(&input, &storage)
        .map(|(tokens, _)| tokens.to_string())
        .map_err(|err| err.to_string())
}

/// R53-SM5-L1: with the feature off `legacy` names no field of the DTO, so a
/// `rename` onto it or an `add` of it is accepted; with the feature on the
/// field is emitted and the same entries still collide. R54-SM3-L1: a refused
/// row must fail with the collision diagnostic, not any other error.
#[rstest::rstest]
#[case::rename_onto_removed_field(
    FEATURE_OFF,
    r#"Dto from Src, rename = [("id", "legacy")]"#,
    true,
    ""
)]
#[case::add_onto_removed_field(FEATURE_OFF, r#"Dto from Src, add = [("legacy": i64)]"#, true, "")]
#[case::rename_onto_kept_field(
    FEATURE_ON,
    r#"Dto from Src, rename = [("id", "legacy")]"#,
    false,
    "`rename` target `legacy` is also the name of another field of the generated type"
)]
#[case::add_onto_kept_field(
    FEATURE_ON,
    r#"Dto from Src, add = [("legacy": i64)]"#,
    false,
    "`add` field `legacy` is already a field of the generated type"
)]
fn removed_field_name_is_no_collision(
    #[case] args: &str,
    #[case] dsl: &str,
    #[case] accepted: bool,
    #[case] diagnostic: &str,
) {
    let result = generate_with(args, dsl);
    if accepted {
        assert!(result.is_ok(), "{result:?}");
    } else {
        let err = result.expect_err("a kept field collides");
        assert!(err.contains(diagnostic), "{err}");
    }
}
