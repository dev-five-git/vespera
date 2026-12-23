//! Differential oracle for the hidden rule functions
//! (`crates/vespera_macro/src/schema_macro/garde_paths/rule_fns.rs`): a
//! `#[garde(custom(..))]` rule of a source that derives `Schema` is not copied
//! into the `schema_type!` DTO. The source's derive writes a hidden function
//! that calls the rule in the source module, and the DTO names that function.
//!
//! The shape is `garde_reroot_oracle.rs`'s: a source module (`models`) with a
//! bounded rule and a DTO in another module (`routes`). The DTO must compile,
//! and on the same inputs its validator must agree with the source struct's:
//! rustc is the oracle for the names, the source struct is the oracle for the
//! meaning.
//!
//! This file holds what the re-rooting walker cannot read, because the answer
//! is not in the text of the source module or not nameable from the DTO's: an
//! item a macro generates (`n01`, `n02`), a trait in scope only in the source
//! module (`n03`, `n04`), a prelude name the DTO's module defines again
//! (`n05`), `Self` of an `impl` inside the rule (`n06`), private items
//! (`n07`), a `macro_rules!` of the source module (`n08`), a private type in
//! the closure's annotation (`n09`) and a source in a private module
//! (`n10`). On the walker `n01`, `n02` and `n05` compiled and disagreed, the
//! others did not compile. `garde_rule_fn_oracle_shapes.rs` holds the shapes
//! of rule, struct and `schema_type!` parameter, `garde_rule_fn_oracle_ported*.rs`
//! cases of the walker's oracle with a deriving source.

#![allow(
    unused_variables,
    unused_imports,
    unused_macros,
    dead_code,
    deprecated,
    non_snake_case,
    non_upper_case_globals,
    clippy::all,
    clippy::pedantic,
    clippy::nursery
)]

use serde::de::DeserializeOwned;

/// The DTO and the source accept or reject every probe input alike, and the
/// source accepts some of them and rejects others: a rule that answers all of
/// them alike could not show a DTO that reads a name differently.
fn agree<S, D>()
where
    S: DeserializeOwned + garde::Validate<Context = ()>,
    D: DeserializeOwned + garde::Validate<Context = ()>,
{
    let mut seen = [false; 2];
    for n in [0usize, 1, 2, 3, 4, 5, 6, 7, 9, 50] {
        let body = format!(r#"{{"n":{n}}}"#);
        let source: S = serde_json::from_str(&body).unwrap();
        let dto: D = serde_json::from_str(&body).unwrap();
        seen[usize::from(source.validate().is_ok())] = true;
        assert_eq!(
            source.validate().is_ok(),
            dto.validate().is_ok(),
            "n = {n}: the DTO validator disagrees with the source"
        );
    }
    assert_eq!(
        seen, [true; 2],
        "the probe inputs do not straddle the bound"
    );
}

// n01: a function a macro generates in the source module, named like one the
// module's glob import exports (the module's own item wins).
mod n01 {
    macro_rules! own_min {
        () => {
            pub fn min(a: usize, _b: usize) -> usize {
                a + 4
            }
        };
    }
    pub mod models {
        use std::cmp::*;
        own_min!();
        #[derive(serde::Deserialize, Clone, vespera::Schema, garde::Validate)]
        pub struct N01 {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                if min(*v, 9) < 6 { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::n01::models::N01, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::N01, routes::Dto>();
    }
}

// n02: a constant a macro generates in the source module, named like one the
// module's glob import exports, in an expression and as a pattern.
mod n02 {
    macro_rules! own_max {
        () => {
            pub const MAX: usize = 5;
        };
    }
    pub mod models {
        use std::usize::*;
        own_max!();
        #[derive(serde::Deserialize, Clone, vespera::Schema, garde::Validate)]
        pub struct N02 {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = match *v { MAX => false, k => k < MAX };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::n02::models::N02, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::N02, routes::Dto>();
    }
}

// n03: a trait only the source module imports, for a method of the value
// (`Rem`) and of a value the rule builds (`Datelike`).
mod n03 {
    pub mod models {
        use std::ops::Rem;
        use vespera::chrono::Datelike;
        #[derive(serde::Deserialize, Clone, vespera::Schema, garde::Validate)]
        pub struct N03 {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let day = vespera::chrono::NaiveDate::from_ymd_opt(2000, 1, 1 + (*v as u32).rem(28));
                let ok: bool = day.is_some_and(|day| day.year() == 2000 && day.day() < 6);
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::n03::models::N03, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::N03, routes::Dto>();
    }
}

// n04: a private trait of the source module, its method called on the value.
mod n04 {
    pub mod models {
        trait Small {
            fn small(&self) -> bool;
        }
        impl Small for usize {
            fn small(&self) -> bool {
                *self < 5
            }
        }
        #[derive(serde::Deserialize, Clone, vespera::Schema, garde::Validate)]
        pub struct N04 {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                if v.small() { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::n04::models::N04, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::N04, routes::Dto>();
    }
}

// n05: the DTO's module defines the prelude's `Ok` and the standard library's
// `usize::MAX` path head again: the rule reads what its own module reads.
mod n05 {
    pub mod models {
        #[derive(serde::Deserialize, Clone, vespera::Schema, garde::Validate)]
        pub struct N05 {
            #[garde(custom(|v: &usize, _: &()| -> Result<(), garde::Error> {
                match Some(*v) {
                    Some(k) if k < 5 && k < usize::MAX => Ok(()),
                    _ => Err(garde::Error::new("e")),
                }
            }))]
            pub n: usize,
        }
    }
    pub mod routes {
        pub fn Ok(_: ()) -> garde::Result {
            Err(garde::Error::new("the DTO module's `Ok`"))
        }
        pub const MAX: usize = 50;
        vespera::schema_type!(Dto from crate::n05::models::N05, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::N05, routes::Dto>();
    }
}

// n06: `Self` inside an `impl` the rule's block declares is that `impl`'s
// type, not the source struct.
mod n06 {
    pub mod models {
        #[derive(serde::Deserialize, Clone, vespera::Schema, garde::Validate)]
        pub struct N06 {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                struct Limit;
                impl Limit {
                    const MAX: usize = 5;
                    fn holds(&self, n: usize) -> bool {
                        n < Self::MAX
                    }
                }
                if Limit.holds(*v) { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::n06::models::N06, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::N06, routes::Dto>();
    }
}

// n07: a private constant, a private function and a private child module of
// the source module.
mod n07 {
    pub mod models {
        const MAX: usize = 9;
        fn under(n: usize, max: usize) -> bool {
            n < max
        }
        mod limits {
            pub const STEP: usize = 4;
        }
        #[derive(serde::Deserialize, Clone, vespera::Schema, garde::Validate)]
        pub struct N07 {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                if under(*v, MAX - limits::STEP) { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::n07::models::N07, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::N07, routes::Dto>();
    }
}

// n08: a `macro_rules!` of the source module (textually scoped, private
// constant in its body) invoked in the rule.
mod n08 {
    pub mod models {
        const LIMIT: usize = 5;
        macro_rules! under {
            ($value:expr) => {
                $value < LIMIT
            };
        }
        #[derive(serde::Deserialize, Clone, vespera::Schema, garde::Validate)]
        pub struct N08 {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                if under!(*v) { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::n08::models::N08, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::N08, routes::Dto>();
    }
}

// n09: the closure's annotations name types private to the source module.
mod n09 {
    pub mod models {
        type Count = usize;
        type Nothing = ();
        #[derive(serde::Deserialize, Clone, vespera::Schema, garde::Validate)]
        pub struct N09 {
            #[garde(custom(|v: &Count, _: &Nothing| -> garde::Result {
                if *v < 5 { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::n09::models::N09, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::N09, routes::Dto>();
    }
}

// n10: a source in a private module, re-exported with `pub use`: the DTO
// names the type as its call does.
mod n10 {
    pub mod models {
        mod hidden {
            const MAX: usize = 5;
            #[derive(serde::Deserialize, Clone, vespera::Schema, garde::Validate)]
            pub struct N10 {
                #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                    if *v < MAX { Ok(()) } else { Err(garde::Error::new("e")) }
                }))]
                pub n: usize,
            }
        }
        pub use hidden::N10;
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::n10::models::N10, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::N10, routes::Dto>();
    }
}
