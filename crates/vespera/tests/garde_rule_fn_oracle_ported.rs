//! Differential oracle for the hidden rule functions
//! (`crates/vespera_macro/src/schema_macro/garde_paths/rule_fns.rs`): cases
//! of the re-rooting walker's oracle (`garde_reroot_oracle*.rs`, about one in
//! three and every category) whose source derives `Schema` too. A rule that
//! reads only what its module names then runs in the source module through
//! its hidden function; one that reads what garde binds around it (a sibling
//! field, the context) is still copied. Either way the DTO must compile and
//! agree with its source, as in the walker's oracle, whose own files keep
//! sources that derive `garde::Validate` alone.
//!
//! Each case is the walker's as it was written (module per source file,
//! `Src` renamed so every derive registers its own schema name).

#![allow(
    unused_unsafe,
    unused_variables,
    unused_must_use,
    unused_imports,
    unused_macros,
    dead_code,
    deprecated,
    irrefutable_let_patterns,
    non_snake_case,
    non_camel_case_types,
    non_upper_case_globals,
    unreachable_patterns,
    clippy::all,
    clippy::pedantic,
    clippy::nursery
)]

// The cases of `garde_reroot_oracle.rs`.
mod base {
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

    // c01: a `let` ends with its block; a use after the block is a path again.
    mod c01 {
        pub mod models {
            pub const MAX: usize = 5;
            pub fn limit() -> usize {
                3
            }
            #[derive(serde::Deserialize, Clone, garde::Validate, vespera::Schema)]
            pub struct SrcBaseC01 {
                #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = {
                    let x = { let limit = 3usize; limit + *v };
                    x < 9 && limit() > 0
                };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
                pub n: usize,
            }
        }
        pub mod routes {
            vespera::schema_type!(Dto from crate::base::c01::models::SrcBaseC01, ignore);
        }
        #[test]
        fn agrees() {
            super::agree::<models::SrcBaseC01, routes::Dto>();
        }
    }

    // c04: `let .. else`.
    mod c04 {
        pub mod models {
            pub const MAX: usize = 5;
            pub fn limit() -> usize {
                3
            }
            #[derive(serde::Deserialize, Clone, garde::Validate, vespera::Schema)]
            pub struct SrcBaseC04 {
                #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = {
                    let Some(limit) = Some(*v) else { unreachable!() };
                    limit < MAX
                };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
                pub n: usize,
            }
        }
        pub mod routes {
            vespera::schema_type!(Dto from crate::base::c04::models::SrcBaseC04, ignore);
        }
        #[test]
        fn agrees() {
            super::agree::<models::SrcBaseC04, routes::Dto>();
        }
    }

    // c07: or-patterns bind the same names in every alternative.
    mod c07 {
        pub mod models {
            pub const MAX: usize = 5;
            pub fn limit() -> usize {
                3
            }
            #[derive(serde::Deserialize, Clone, garde::Validate, vespera::Schema)]
            pub struct SrcBaseC07 {
                #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = match (*v, *v) {
                    (a, 0) | (0, a) => a > MAX,
                    _ => limit() > 0,
                };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
                pub n: usize,
            }
        }
        pub mod routes {
            vespera::schema_type!(Dto from crate::base::c07::models::SrcBaseC07, ignore);
        }
        #[test]
        fn agrees() {
            super::agree::<models::SrcBaseC07, routes::Dto>();
        }
    }

    // c10: let chains (edition 2024).
    mod c10 {
        pub mod models {
            pub const MAX: usize = 5;
            pub fn limit() -> usize {
                3
            }
            #[derive(serde::Deserialize, Clone, garde::Validate, vespera::Schema)]
            pub struct SrcBaseC10 {
                #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = if let Some(k) = Some(*v) && k > 0 && limit() > 0 {
                    k < MAX
                } else {
                    false
                };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
                pub n: usize,
            }
        }
        pub mod routes {
            vespera::schema_type!(Dto from crate::base::c10::models::SrcBaseC10, ignore);
        }
        #[test]
        fn agrees() {
            super::agree::<models::SrcBaseC10, routes::Dto>();
        }
    }

    // c13: a closure parameter shadows a function of the module inside its body.
    mod c13 {
        pub mod models {
            pub const MAX: usize = 5;
            pub fn limit() -> usize {
                3
            }
            #[derive(serde::Deserialize, Clone, garde::Validate, vespera::Schema)]
            pub struct SrcBaseC13 {
                #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = {
                    let f = |limit: usize| limit + 1;
                    f(*v) > 3 && limit() > 0
                };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
                pub n: usize,
            }
        }
        pub mod routes {
            vespera::schema_type!(Dto from crate::base::c13::models::SrcBaseC13, ignore);
        }
        #[test]
        fn agrees() {
            super::agree::<models::SrcBaseC13, routes::Dto>();
        }
    }

    // c16: const, async (not run) and unsafe blocks.
    mod c16 {
        pub mod models {
            pub const MAX: usize = 5;
            pub fn limit() -> usize {
                3
            }
            #[derive(serde::Deserialize, Clone, garde::Validate, vespera::Schema)]
            pub struct SrcBaseC16 {
                #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = {
                    let c = const { MAX > 0 };
                    let _f = async move { MAX };
                    let u = unsafe { limit() };
                    c && u > 0 && *v < MAX
                };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
                pub n: usize,
            }
        }
        pub mod routes {
            vespera::schema_type!(Dto from crate::base::c16::models::SrcBaseC16, ignore);
        }
        #[test]
        fn agrees() {
            super::agree::<models::SrcBaseC16, routes::Dto>();
        }
    }

    // c19: `mut` and `ref` bindings shadow a function.
    mod c19 {
        pub mod models {
            pub const MAX: usize = 5;
            pub fn limit() -> usize {
                3
            }
            #[derive(serde::Deserialize, Clone, garde::Validate, vespera::Schema)]
            pub struct SrcBaseC19 {
                #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = {
                    let mut limit = 3usize;
                    let ref r = limit;
                    let rr = *r;
                    limit += *v;
                    limit > rr && MAX > 0
                };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
                pub n: usize,
            }
        }
        pub mod routes {
            vespera::schema_type!(Dto from crate::base::c19::models::SrcBaseC19, ignore);
        }
        #[test]
        fn agrees() {
            super::agree::<models::SrcBaseC19, routes::Dto>();
        }
    }

    // c21: a range pattern with a constant bound.
    mod c21 {
        pub mod models {
            pub const MAX: usize = 5;
            #[derive(serde::Deserialize, Clone, garde::Validate, vespera::Schema)]
            pub struct SrcBaseC21 {
                #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = match *v {
                    x @ 1..=MAX => x > 0,
                    _ => false,
                };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
                pub n: usize,
            }
        }
        pub mod routes {
            vespera::schema_type!(Dto from crate::base::c21::models::SrcBaseC21, ignore);
        }
        #[test]
        fn agrees() {
            super::agree::<models::SrcBaseC21, routes::Dto>();
        }
    }

    // c22: `x @ CONST`.
    mod c22 {
        pub mod models {
            pub const MAX: usize = 5;
            #[derive(serde::Deserialize, Clone, garde::Validate, vespera::Schema)]
            pub struct SrcBaseC22 {
                #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = match *v {
                    x @ MAX => x == MAX,
                    _ => false,
                };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
                pub n: usize,
            }
        }
        pub mod routes {
            vespera::schema_type!(Dto from crate::base::c22::models::SrcBaseC22, ignore);
        }
        #[test]
        fn agrees() {
            super::agree::<models::SrcBaseC22, routes::Dto>();
        }
    }

    // c23: a constant used as a match pattern (no binding of that name).
    mod c23 {
        pub mod models {
            pub const MAX: usize = 5;
            #[derive(serde::Deserialize, Clone, garde::Validate, vespera::Schema)]
            pub struct SrcBaseC23 {
                #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = match *v {
                    MAX => true,
                    _ => false,
                };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
                pub n: usize,
            }
        }
        pub mod routes {
            vespera::schema_type!(Dto from crate::base::c23::models::SrcBaseC23, ignore);
        }
        #[test]
        fn agrees() {
            super::agree::<models::SrcBaseC23, routes::Dto>();
        }
    }
}

// The cases of `garde_reroot_oracle_more.rs`.
mod more {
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

    // c24: a unit struct used as a match pattern.
    mod c24 {
        pub mod models {
            pub struct Unit;
            #[derive(serde::Deserialize, Clone, garde::Validate, vespera::Schema)]
            pub struct SrcMoreC24 {
                #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = match Unit {
                    Unit => *v > 0,
                };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
                pub n: usize,
            }
        }
        pub mod routes {
            vespera::schema_type!(Dto from crate::more::c24::models::SrcMoreC24, ignore);
        }
        #[test]
        fn agrees() {
            super::agree::<models::SrcMoreC24, routes::Dto>();
        }
    }

    // c27: a const and a struct declared inside the closure body are local.
    mod c27 {
        pub mod models {
            pub const MAX: usize = 5;
            #[derive(serde::Deserialize, Clone, garde::Validate, vespera::Schema)]
            pub struct SrcMoreC27 {
                #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = {
                    const LOCALC: usize = 2;
                    struct LocalT(usize);
                    let t = LocalT(*v);
                    t.0 + LOCALC < 9 && MAX > 0
                };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
                pub n: usize,
            }
        }
        pub mod routes {
            vespera::schema_type!(Dto from crate::more::c27::models::SrcMoreC27, ignore);
        }
        #[test]
        fn agrees() {
            super::agree::<models::SrcMoreC27, routes::Dto>();
        }
    }

    // c30: a constant in a `matches!` guard (the guard does not parse as an
    // expression list).
    mod c30 {
        pub mod models {
            pub const MAX: usize = 5;
            #[derive(serde::Deserialize, Clone, garde::Validate, vespera::Schema)]
            pub struct SrcMoreC30 {
                #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = matches!(Some(*v), Some(k) if k < MAX);
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
                pub n: usize,
            }
        }
        pub mod routes {
            vespera::schema_type!(Dto from crate::more::c30::models::SrcMoreC30, ignore);
        }
        #[test]
        fn agrees() {
            super::agree::<models::SrcMoreC30, routes::Dto>();
        }
    }

    // c32: a constant as a format argument, and an implicit capture.
    mod c32 {
        pub mod models {
            pub const MAX: usize = 5;
            #[derive(serde::Deserialize, Clone, garde::Validate, vespera::Schema)]
            pub struct SrcMoreC32 {
                #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = format!("{}", MAX).len() == 1 && format!("{MAX}").len() == 1 && *v < 5;
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
                pub n: usize,
            }
        }
        pub mod routes {
            vespera::schema_type!(Dto from crate::more::c32::models::SrcMoreC32, ignore);
        }
        #[test]
        fn agrees() {
            super::agree::<models::SrcMoreC32, routes::Dto>();
        }
    }

    // c33: `assert!` and `vec![x; n]` arguments.
    mod c33 {
        pub mod models {
            pub const MAX: usize = 5;
            pub fn limit() -> usize {
                3
            }
            #[derive(serde::Deserialize, Clone, garde::Validate, vespera::Schema)]
            pub struct SrcMoreC33 {
                #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                assert!(MAX > 0);
                let ok: bool = vec![MAX; 2].len() == 2 && vec![limit(); 2].len() == 2 && *v < 5;
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
                pub n: usize,
            }
        }
        pub mod routes {
            vespera::schema_type!(Dto from crate::more::c33::models::SrcMoreC33, ignore);
        }
        #[test]
        fn agrees() {
            super::agree::<models::SrcMoreC33, routes::Dto>();
        }
    }

    // c36: `super::` and `self::` paths of the source module.
    mod c36 {
        pub const TOP: usize = 7;
        pub mod models {
            pub const MAX: usize = 5;
            #[derive(serde::Deserialize, Clone, garde::Validate, vespera::Schema)]
            pub struct SrcMoreC36 {
                #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = super::TOP > 0 && self::MAX > 0 && ::std::cmp::max(1usize, *v) < 5;
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
                pub n: usize,
            }
        }
        pub mod routes {
            vespera::schema_type!(Dto from crate::more::c36::models::SrcMoreC36, ignore);
        }
        #[test]
        fn agrees() {
            super::agree::<models::SrcMoreC36, routes::Dto>();
        }
    }

    // c39: a `static` read in an expression.
    mod c39 {
        pub mod models {
            pub static LIMIT: usize = 5;
            #[derive(serde::Deserialize, Clone, garde::Validate, vespera::Schema)]
            pub struct SrcMoreC39 {
                #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = *v < LIMIT + 1;
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
                pub n: usize,
            }
        }
        pub mod routes {
            vespera::schema_type!(Dto from crate::more::c39::models::SrcMoreC39, ignore);
        }
        #[test]
        fn agrees() {
            super::agree::<models::SrcMoreC39, routes::Dto>();
        }
    }

    // c42: an item a closure body declares shadows a function of the source
    // module of the same name; the body's call is the local item.
    mod c42 {
        pub mod models {
            pub fn helper(x: usize) -> usize {
                x + 100
            }
            #[derive(serde::Deserialize, Clone, garde::Validate, vespera::Schema)]
            pub struct SrcMoreC42 {
                #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = {
                    fn helper(x: usize) -> usize {
                        x + 1
                    }
                    helper(*v) < 10
                };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
                pub n: usize,
            }
        }
        pub mod routes {
            vespera::schema_type!(Dto from crate::more::c42::models::SrcMoreC42, ignore);
        }
        #[test]
        fn agrees() {
            super::agree::<models::SrcMoreC42, routes::Dto>();
        }
    }

    // c47: a `const` a closure body declares shadows the source module's constant
    // of the same name in a pattern: the block's constant is the one matched.
    mod c47 {
        pub mod models {
            pub const MAX: usize = 5;
            #[derive(serde::Deserialize, Clone, garde::Validate, vespera::Schema)]
            pub struct SrcMoreC47 {
                #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = {
                    const MAX: usize = 2;
                    match *v {
                        MAX => true,
                        _ => false,
                    }
                };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
                pub n: usize,
            }
        }
        pub mod routes {
            vespera::schema_type!(Dto from crate::more::c47::models::SrcMoreC47, ignore);
        }
        #[test]
        fn agrees() {
            super::agree::<models::SrcMoreC47, routes::Dto>();
        }
    }
}
