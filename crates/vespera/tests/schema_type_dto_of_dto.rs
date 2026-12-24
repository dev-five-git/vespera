//! A DTO of a `schema_type!` DTO: the first one's serde attributes name
//! functions the macro wrote beside it (a SeaORM column default, the container
//! default, the `partial` codec adapters). The second DTO carried those names
//! as written, so it named functions its own module does not have (E0425), or,
//! with one external glob import in scope (every SeaORM entity file has one),
//! functions of that crate.

// The functions are visible in the whole crate; a private field type they
// name is no warning in the user's crate.
#![deny(private_interfaces)]

use serde_json::json;

mod models {
    use serde::{Deserialize, Serialize};
    use vespera::{Schema, schema_type};

    #[derive(Clone)]
    struct Cents(i64);

    mod cents {
        use serde::{Deserialize, Deserializer, Serializer};

        use super::Cents;

        pub(super) fn serialize<S: Serializer>(value: &Cents, s: S) -> Result<S::Ok, S::Error> {
            s.serialize_str(&value.0.to_string())
        }

        pub(super) fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Cents, D::Error> {
            let text = String::deserialize(d)?;
            text.parse().map(Cents).map_err(serde::de::Error::custom)
        }
    }

    #[derive(Schema, Serialize, Deserialize, Clone)]
    #[serde(default)]
    pub struct Settings {
        pub theme: String,
        pub size: u8,
    }

    impl Default for Settings {
        fn default() -> Self {
            Self {
                theme: "dark".to_string(),
                size: 12,
            }
        }
    }

    #[derive(Schema, Serialize, Deserialize, Clone)]
    pub struct Account {
        pub id: i32,
        #[serde(with = "crate::as_text")]
        #[schema(value_type = String)]
        pub balance: i64,
        #[serde(with = "cents")]
        #[schema(value_type = String)]
        fee: Cents,
    }

    schema_type!(SettingsDto from Settings);
    schema_type!(AccountPatch from Account, partial);
    schema_type!(SeededDto from crate::schema_type_fixtures::seeded::Seeded, add = [("note": String)]);

    impl AccountPatch {
        pub fn fee_cents(&self) -> Option<i64> {
            self.fee.as_ref().map(|cents| cents.0)
        }
    }
}

mod as_text {
    use serde::{Deserialize, Deserializer, Serializer};

    #[allow(clippy::trivially_copy_pass_by_ref)]
    pub fn serialize<S: Serializer>(value: &i64, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&value.to_string())
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<i64, D::Error> {
        let text = String::deserialize(d)?;
        text.parse().map_err(serde::de::Error::custom)
    }
}

mod routes {
    use vespera::schema_type;

    schema_type!(SettingsBrief from crate::models::SettingsDto, pick = ["theme"]);
    schema_type!(BalancePatch from crate::models::AccountPatch, pick = ["balance"]);
    schema_type!(SeededCount from crate::models::SeededDto, pick = ["count"]);

    /// One DTO further, from a child module.
    pub mod deep {
        use vespera::schema_type;

        schema_type!(SettingsTheme from super::SettingsBrief);
        schema_type!(BalanceOnly from super::BalancePatch);
        schema_type!(CountOnly from super::SeededCount);
    }
}

/// The external glob import every SeaORM entity file has
/// (`use sea_orm::entity::prelude::*;`) supplies none of these functions, not
/// even for a DTO beside the first one.
mod entity {
    #[allow(unused_imports)]
    use serde_json::value::*;
    use vespera::schema_type;

    schema_type!(EntityDto from crate::schema_type_fixtures::seeded::Seeded, add = [("note": String)]);
    schema_type!(EntityCount from EntityDto, pick = ["count"]);
}

fn read<T: serde::de::DeserializeOwned>(value: serde_json::Value) -> T {
    serde_json::from_value(value).unwrap()
}

#[test]
fn container_default_reaches_a_dto_of_a_dto() {
    assert_eq!(read::<models::SettingsDto>(json!({})).size, 12);
    assert_eq!(read::<routes::SettingsBrief>(json!({})).theme, "dark");
    assert_eq!(read::<routes::deep::SettingsTheme>(json!({})).theme, "dark");
}

#[test]
fn partial_codec_reaches_a_dto_of_a_dto() {
    let patch: routes::BalancePatch = read(json!({ "balance": "7" }));
    assert_eq!(patch.balance, Some(7));
    assert_eq!(
        serde_json::to_value(&patch).unwrap(),
        json!({ "balance": "7" })
    );
    let only: routes::deep::BalanceOnly = read(json!({}));
    assert_eq!(only.balance, None);
    let only = routes::deep::BalanceOnly::from(patch);
    assert_eq!(
        serde_json::to_value(only).unwrap(),
        json!({ "balance": "7" })
    );
    let source: models::AccountPatch = read(json!({ "fee": "3" }));
    assert_eq!(source.fee_cents(), Some(3));
}

#[test]
fn column_default_reaches_a_dto_of_a_dto() {
    assert_eq!(read::<routes::SeededCount>(json!({})).count, 5);
    assert_eq!(read::<routes::deep::CountOnly>(json!({})).count, 5);
    assert_eq!(read::<entity::EntityCount>(json!({})).count, 5);
    // The document advertises the default serde fills.
    let document = vespera::schema!(crate::routes::deep::CountOnly);
    let count = &document.properties.as_ref().expect("properties")["count"];
    assert_eq!(serde_json::to_value(count).unwrap()["default"], json!(5));
}
