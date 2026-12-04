//! Round-81 (R81-SM4-L1): a garde rule with a qualified self path,
//! `custom(<super::Limits as Check>::check)`, copied by `schema_type!` into
//! another module. The generated DTO must name `crate::models::Limits` and
//! `crate::checks::Check`, not `super::Limits` (E0412 / E0433 at the call
//! site) and the trait path must be re-rooted too.
#![deny(warnings)]

use garde::Validate;

mod checks {
    pub trait Check {
        // garde passes the context by reference.
        #[allow(clippy::trivially_copy_pass_by_ref)]
        fn check(value: &str, ctx: &()) -> garde::Result;
    }
}

mod models {
    pub struct Limits;

    impl crate::checks::Check for Limits {
        #[allow(clippy::trivially_copy_pass_by_ref)]
        fn check(value: &str, (): &()) -> garde::Result {
            if value.starts_with('x') {
                return Err(garde::Error::new("no x"));
            }
            Ok(())
        }
    }

    pub mod user {
        use crate::checks::Check;
        use serde::Deserialize;

        #[derive(Deserialize, Clone, garde::Validate)]
        pub struct Query {
            #[garde(custom(<super::Limits as Check>::check))]
            pub name: String,
        }
    }
}

mod routes {
    vespera::schema_type!(UserQuery from crate::models::user::Query, ignore);
}

#[test]
fn qualified_garde_rule_is_rerooted_into_the_dto() {
    let ok: routes::UserQuery = serde_json::from_str(r#"{"name":"abc"}"#).unwrap();
    assert!(ok.validate().is_ok());
    let rejected: routes::UserQuery = serde_json::from_str(r#"{"name":"xyz"}"#).unwrap();
    assert!(rejected.validate().is_err());
}
