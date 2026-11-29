//! Round-48 `schema_type!` fixes: the registered metadata of an
//! `ignore, name = ".."` DTO keeps only the fields the build's `#[cfg]`s keep.

use std::collections::HashMap;

use super::*;
use crate::env_access::{COMPILER_ARGS_KEY, test_env::set_var};
use crate::schema_macro::SchemaTypeInput;

/// `gated` only exists with `feature = "x"`; `owner` is a twin pair.
const SOURCE: &str = r#"
pub struct Source {
    #[cfg(feature = "x")]
    pub gated: i32,
    #[cfg(feature = "x")]
    pub owner: i32,
    #[cfg(not(feature = "x"))]
    pub owner: String,
    pub id: i32,
}
"#;

/// The field names of the metadata `dsl` registers, with the compiler
/// command line `args` (`--cfg feature="x"` enables the feature).
fn metadata_fields(args: &str, dsl: &str) -> Vec<String> {
    let _args = set_var(COMPILER_ARGS_KEY, args);
    let storage = HashMap::from([(
        "Source".to_string(),
        StructMetadata::new("Source".to_string(), SOURCE.to_string()),
    )]);
    let input: SchemaTypeInput = syn::parse_str(dsl).unwrap();
    let (_, metadata) = generate_schema_type_code(&input, &storage).unwrap();
    let definition = metadata.expect("`name` registers metadata").definition;
    let item: syn::ItemStruct = syn::parse_str(&definition).unwrap();
    item.fields
        .iter()
        .map(|field| field.ident.as_ref().unwrap().to_string())
        .collect()
}

const FEATURE_OFF: &str = "rustc\n--crate-name\nx\n";
const FEATURE_ON: &str = "rustc\n--crate-name\nx\n--cfg\nfeature=\"x\"";
const IGNORED: &str = r#"Dto from Source, ignore, name = "DtoSchema""#;

/// R48-SM2-M1: a field the build's `#[cfg]` removes is absent from the
/// metadata, so the component documents no `gated` (and no twin it lacks).
#[test]
fn ignored_named_metadata_drops_cfg_removed_fields() {
    assert_eq!(
        metadata_fields(FEATURE_OFF, IGNORED),
        ["owner", "id"].map(str::to_string)
    );
    assert_eq!(
        metadata_fields(FEATURE_ON, IGNORED),
        ["gated", "owner", "id"].map(str::to_string)
    );
}

/// The generated code of `dsl` over the source struct `source`.
fn generated_code(source: &str, dsl: &str) -> String {
    let storage = HashMap::from([(
        "Source".to_string(),
        StructMetadata::new("Source".to_string(), source.to_string()),
    )]);
    let input: SchemaTypeInput = syn::parse_str(dsl).unwrap();
    let (tokens, _) = generate_schema_type_code(&input, &storage).unwrap();
    tokens.to_string()
}

/// R48-SM1-L1: `Order_item` + `id` and `Order` + `item_id` both gave the
/// default fn `default_Order_item_id`, which one module declares twice (E0428).
/// The DTO name's length leads the name, so the two differ.
#[test]
fn default_fns_of_underscored_and_plain_dto_names_differ() {
    let item_id =
        "pub struct Source {\n    #[sea_orm(default_value = \"5\")]\n    pub item_id: i32,\n}\n";
    let id = "pub struct Source {\n    #[sea_orm(default_value = \"5\")]\n    pub id: i32,\n}\n";
    let order = generated_code(item_id, "Order from Source");
    let order_item = generated_code(id, "Order_item from Source");
    assert!(order.contains("fn default_5_Order_item_id"), "{order}");
    assert!(
        order_item.contains("fn default_10_Order_item_id"),
        "{order_item}"
    );
}
