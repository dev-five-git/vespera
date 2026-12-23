//! The lints of the hidden rule functions `#[derive(Schema)]` writes
//! (`crates/vespera_macro/src/schema_impl/rule_fns.rs`) and of the paths
//! `schema_type!` names them by.
//!
//! The functions carry no `#[allow]`: under a `forbid` of the lint an `allow`
//! is E0453, as round 6 of the walker's audit found for the imports it wrote
//! (`garde_reroot_oracle_r7_lints.rs`). This file forbids every lint a
//! function could raise and denies the rest: an unused associated function
//! (`dead_code`: the name starts with an underscore), a private type in a
//! more visible signature (`private_interfaces`: the function is as visible
//! as its field, and takes the field's type), `unreachable_pub` (`pub(crate)`
//! for a `pub` field), `missing_docs` (`#[doc(hidden)]`), and what the rule's
//! own tokens raise a second time. Should rustc report one there, this file
//! stops compiling.

#![forbid(
    dead_code,
    private_interfaces,
    private_bounds,
    unreachable_pub,
    missing_docs,
    unused_imports,
    unused_variables,
    unused_parens,
    elided_lifetimes_in_paths,
    unnameable_types
)]
#![deny(warnings, unused, unused_qualifications)]

/// The source module.
pub mod models {
    /// Private to the module: the rule of `secret` names it, and so does the
    /// function written for that rule, which is as private as the field.
    #[derive(Debug, Clone, serde::Deserialize, PartialEq, Eq)]
    struct Secret(usize);

    impl vespera::Schema for Secret {}

    const MAX: usize = 5;

    #[expect(
        clippy::trivially_copy_pass_by_ref,
        reason = "the signature garde calls a rule with"
    )]
    fn under_max(value: &usize, (): &()) -> garde::Result {
        if *value < MAX {
            Ok(())
        } else {
            Err(garde::Error::new("m"))
        }
    }

    fn at_most(max: usize) -> impl Fn(&usize, &()) -> garde::Result {
        move |value, ()| {
            if *value <= max {
                Ok(())
            } else {
                Err(garde::Error::new("k"))
            }
        }
    }

    /// A source with a rule of every kind.
    #[derive(serde::Deserialize, Clone, vespera::Schema, garde::Validate)]
    pub struct Src {
        /// A closure that names a private constant.
        #[garde(custom(|value: &usize, (): &()| -> garde::Result {
            if *value < MAX { Ok(()) } else { Err(garde::Error::new("n")) }
        }))]
        pub n: usize,
        /// A path and a call.
        #[garde(custom(under_max), custom(at_most(3)))]
        pub(crate) m: usize,
        /// Elements, under `inner(..)`.
        #[serde(default)]
        #[garde(inner(custom(|value: &usize, (): &()| -> garde::Result {
            if *value < MAX { Ok(()) } else { Err(garde::Error::new("k")) }
        })))]
        pub k: Vec<usize>,
        /// A private field of a private type.
        #[garde(custom(|value: &Secret, (): &()| -> garde::Result {
            if value.0 < MAX { Ok(()) } else { Err(garde::Error::new("secret")) }
        }))]
        secret: Secret,
    }

    impl Src {
        /// The private field's value.
        #[must_use]
        pub fn secret(&self) -> usize {
            self.secret.0
        }
    }

    #[expect(
        clippy::trivially_copy_pass_by_ref,
        reason = "the signature garde calls a rule with"
    )]
    fn short(value: &str, (): &()) -> garde::Result {
        if value.len() < MAX {
            Ok(())
        } else {
            Err(garde::Error::new("label"))
        }
    }

    /// Rules that are clean in the function garde pastes them into, and must
    /// be in the hidden function too (or have none): a borrow clippy calls
    /// needless, which garde allows there (`clippy::needless_borrow`, a
    /// warning of `cargo clippy` on the hidden function without the same
    /// `allow`); a `return` that leaves `validate_into` (E0069 in a function
    /// returning `garde::Result`); the impl's `Self::Context` (E0223 in an
    /// inherent impl).
    #[derive(serde::Deserialize, vespera::Schema, garde::Validate)]
    pub struct Pasted {
        /// A borrow of a borrow.
        #[garde(custom(|value: &String, unit: &()| short(&value, unit)))]
        pub label: String,
        /// Leaves the validation of the struct.
        #[garde(custom({ if MAX == 0 { return; } under_max }))]
        pub early: usize,
        /// The context of garde's impl.
        #[garde(custom(|value: &usize, context: &&&Self::Context| under_max(value, context)))]
        pub own: usize,
    }

    /// A struct no `schema_type!` reads: its functions are never called.
    #[derive(serde::Deserialize, vespera::Schema, garde::Validate)]
    pub struct Unread<T: Clone> {
        /// The items.
        #[garde(custom(|value: &Vec<T>, (): &()| -> garde::Result {
            if value.len() < MAX { Ok(()) } else { Err(garde::Error::new("items")) }
        }))]
        pub items: Vec<T>,
    }
}

/// The DTOs' module.
pub mod routes {
    vespera::schema_type!(Dto from crate::models::Src, pick = ["n", "m", "k"], ignore);
    vespera::schema_type!(Patch from crate::models::Src, pick = ["n", "m", "k"], partial, ignore);
    vespera::schema_type!(Label from crate::models::Pasted, pick = ["label"], ignore);
}

#[test]
fn rules_written_for_the_function_garde_writes() {
    use garde::Validate;
    let mut seen = [false; 2];
    for (label, early, own) in [("ab", 1, 1), ("abcdef", 1, 1), ("ab", 9, 1), ("ab", 1, 9)] {
        let body = format!(r#"{{"label":"{label}","early":{early},"own":{own}}}"#);
        let source: models::Pasted = serde_json::from_str(&body).unwrap();
        let dto: routes::Label = serde_json::from_str(&body).unwrap();
        let passes = label.len() < 5 && early < 5 && own < 5;
        seen[usize::from(passes)] = true;
        assert_eq!(source.validate().is_ok(), passes, "{body}");
        assert_eq!(dto.validate().is_ok(), label.len() < 5, "{body}");
    }
    assert_eq!(seen, [true; 2]);
}

#[test]
fn the_dtos_agree_with_the_source() {
    use garde::Validate;
    let mut seen = [false; 2];
    for (n, m, k) in [(1, 1, 1), (5, 1, 1), (1, 4, 1), (1, 1, 5), (9, 9, 9)] {
        let body = format!(r#"{{"n":{n},"m":{m},"k":[{k}],"secret":0}}"#);
        let source: models::Src = serde_json::from_str(&body).unwrap();
        let dto: routes::Dto = serde_json::from_str(&body).unwrap();
        let patch: routes::Patch = serde_json::from_str(&body).unwrap();
        assert_eq!(source.secret(), 0);
        seen[usize::from(source.validate().is_ok())] = true;
        assert_eq!(source.validate().is_ok(), dto.validate().is_ok(), "{body}");
        assert_eq!(
            source.validate().is_ok(),
            patch.validate().is_ok(),
            "{body}"
        );
    }
    assert_eq!(seen, [true; 2]);
    let unread: models::Unread<u8> = serde_json::from_str(r#"{"items":[1]}"#).unwrap();
    assert!(unread.validate().is_ok() && unread.items == [1]);
}
