//! Round-68 `schema_type!` fixes: a `#[cfg]`-removed field is not an emitted
//! field, so a `rename` / `pick` naming a field only a removed twin carries is
//! refused, even when a dropped live twin shares its name (R68-SM2-L1).

use std::collections::HashMap;

use super::*;
use crate::env_access::{COMPILER_ARGS_KEY, test_env::set_var};
use crate::schema_macro::SchemaTypeInput;

/// `code` is a `#[cfg]` twin pair: the feature-on twin is emitted, the
/// feature-off twin carries a SeaORM default, so `omit_default` drops it.
const SOURCE: &str = r#"
pub struct Src {
    pub id: i64,
    #[cfg(feature = "legacy")]
    pub code: String,
    #[cfg(not(feature = "legacy"))]
    #[sea_orm(default_value = "a")]
    pub code: String,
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

/// R68-SM2-L1: with the feature off no `code` field is emitted (the removed
/// twin is not one, the live twin is dropped), so naming it is refused; with
/// the feature on the emitted `code` is renamed / picked as usual. R98-SM2-LT1:
/// the refusal names the field, the parameter and the reason, so an unrelated
/// refusal cannot pass.
#[rstest::rstest]
#[case::rename_of_dropped_name_refused(
    FEATURE_OFF,
    r#"Dto from Src, omit_default, rename = [("code", "c")]"#,
    Some(
        "`rename` names field `code`, which this type does not include: `omit_default` drops it (a SeaORM default / primary key)"
    )
)]
#[case::pick_of_dropped_name_refused(
    FEATURE_OFF,
    r#"Dto from Src, omit_default, pick = ["code"]"#,
    Some(
        "`pick` names field `code`, which this type does not include: `omit_default` drops it (a SeaORM default / primary key)"
    )
)]
#[case::rename_of_kept_name_accepted(
    FEATURE_ON,
    r#"Dto from Src, omit_default, rename = [("code", "c")]"#,
    None
)]
#[case::pick_of_kept_name_accepted(
    FEATURE_ON,
    r#"Dto from Src, omit_default, pick = ["code"]"#,
    None
)]
fn cfg_removed_twin_does_not_keep_a_dropped_name(
    #[case] args: &str,
    #[case] dsl: &str,
    #[case] refusal: Option<&str>,
) {
    let result = generate_with(args, dsl);
    match refusal {
        Some(message) => {
            assert!(
                result.as_ref().is_err_and(|err| err.contains(message)),
                "{result:?}"
            );
        }
        None => assert!(result.is_ok(), "{result:?}"),
    }
}
