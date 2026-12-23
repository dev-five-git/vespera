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

// The cases of `garde_reroot_oracle_r5_bindings.rs`.
mod bindings {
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

    // a01: uppercase closure parameter, no module item.
    mod a01 {
        pub mod models {
            #[derive(serde::Deserialize, Clone, garde::Validate, vespera::Schema)]
            pub struct SrcBindingsA01 {
                #[garde(custom(|V: &usize, _: &()| -> garde::Result {
                let ok: bool = *V < 5;
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
                pub n: usize,
            }
        }
        pub mod routes {
            vespera::schema_type!(Dto from crate::bindings::a01::models::SrcBindingsA01, ignore);
        }
        #[test]
        fn agrees() {
            super::agree::<models::SrcBindingsA01, routes::Dto>();
        }
    }

    // a04: uppercase let named like a fn of the module.
    mod a04 {
        pub mod models {
            pub fn Limit() -> usize {
                5
            }
            #[derive(serde::Deserialize, Clone, garde::Validate, vespera::Schema)]
            pub struct SrcBindingsA04 {
                #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = { let Limit = *v; Limit < 5 };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
                pub n: usize,
            }
        }
        pub mod routes {
            vespera::schema_type!(Dto from crate::bindings::a04::models::SrcBindingsA04, ignore);
        }
        #[test]
        fn agrees() {
            super::agree::<models::SrcBindingsA04, routes::Dto>();
        }
    }

    // a07: lowercase braced struct and a binding of its name.
    mod a07 {
        pub mod models {
            pub struct wire {
                pub a: usize,
            }
            #[derive(serde::Deserialize, Clone, garde::Validate, vespera::Schema)]
            pub struct SrcBindingsA07 {
                #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = { let wire = wire { a: *v }; let w2 = wire { a: 1 }; wire.a + w2.a < 6 };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
                pub n: usize,
            }
        }
        pub mod routes {
            vespera::schema_type!(Dto from crate::bindings::a07::models::SrcBindingsA07, ignore);
        }
        #[test]
        fn agrees() {
            super::agree::<models::SrcBindingsA07, routes::Dto>();
        }
    }

    // a10: two enums share variant names, one glob-imported.
    mod a10 {
        pub mod models {
            pub enum A {
                Low,
                High,
            }
            pub enum B {
                Low,
                High,
            }
            pub fn ka(n: usize) -> A {
                if n < 5 { A::Low } else { A::High }
            }
            use self::A::*;
            #[derive(serde::Deserialize, Clone, garde::Validate, vespera::Schema)]
            pub struct SrcBindingsA10 {
                #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = match ka(*v) { Low => true, High => false };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
                pub n: usize,
            }
        }
        pub mod routes {
            vespera::schema_type!(Dto from crate::bindings::a10::models::SrcBindingsA10, ignore);
        }
        #[test]
        fn agrees() {
            super::agree::<models::SrcBindingsA10, routes::Dto>();
        }
    }

    // a11: unit variants glob-imported from an enum of another module.
    mod a11 {
        pub mod kinds {
            pub enum Kind {
                Low,
                High,
            }
            pub fn kind(n: usize) -> Kind {
                if n < 5 { Kind::Low } else { Kind::High }
            }
        }
        pub mod models {
            use super::kinds::Kind::*;
            use super::kinds::kind;
            #[derive(serde::Deserialize, Clone, garde::Validate, vespera::Schema)]
            pub struct SrcBindingsA11 {
                #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = match kind(*v) { Low => true, High => false };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
                pub n: usize,
            }
        }
        pub mod routes {
            vespera::schema_type!(Dto from crate::bindings::a11::models::SrcBindingsA11, ignore);
        }
        #[test]
        fn agrees() {
            super::agree::<models::SrcBindingsA11, routes::Dto>();
        }
    }

    // a13: variants of a std enum glob-imported.
    mod a13 {
        pub mod models {
            use std::cmp::Ordering::*;
            #[derive(serde::Deserialize, Clone, garde::Validate, vespera::Schema)]
            pub struct SrcBindingsA13 {
                #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = match v.cmp(&5) { Less => true, Equal => false, Greater => false };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
                pub n: usize,
            }
        }
        pub mod routes {
            vespera::schema_type!(Dto from crate::bindings::a13::models::SrcBindingsA13, ignore);
        }
        #[test]
        fn agrees() {
            super::agree::<models::SrcBindingsA13, routes::Dto>();
        }
    }

    // a15: `Self::` constant in an expression and a pattern.
    mod a15 {
        pub mod models {
            #[derive(serde::Deserialize, Clone, garde::Validate, vespera::Schema)]
            pub struct SrcBindingsA15 {
                #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = *v < Self::MAX && !matches!(*v, Self::ZERO);
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
                pub n: usize,
            }
            impl SrcBindingsA15 {
                pub const MAX: usize = 5;
                pub const ZERO: usize = 0;
            }
        }
        pub mod routes {
            vespera::schema_type!(Dto from crate::bindings::a15::models::SrcBindingsA15, ignore);
        }
        #[test]
        fn agrees() {
            super::agree::<models::SrcBindingsA15, routes::Dto>();
        }
    }

    // a16: const of a nested module imported by name.
    mod a16 {
        pub mod models {
            pub mod inner {
                pub const LIMIT: usize = 5;
            }
            use self::inner::LIMIT;
            #[derive(serde::Deserialize, Clone, garde::Validate, vespera::Schema)]
            pub struct SrcBindingsA16 {
                #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = *v < LIMIT && !matches!(*v, LIMIT);
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
                pub n: usize,
            }
        }
        pub mod routes {
            vespera::schema_type!(Dto from crate::bindings::a16::models::SrcBindingsA16, ignore);
        }
        #[test]
        fn agrees() {
            super::agree::<models::SrcBindingsA16, routes::Dto>();
        }
    }

    // a19: associated constants in expressions and patterns.
    mod a19 {
        pub mod models {
            pub struct Limits;
            impl Limits {
                pub const MAX: usize = 5;
            }
            pub trait HasMax {
                const TOP: usize;
            }
            impl HasMax for Limits {
                const TOP: usize = 7;
            }
            #[derive(serde::Deserialize, Clone, garde::Validate, vespera::Schema)]
            pub struct SrcBindingsA19 {
                #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = *v < Limits::MAX && !matches!(*v, Limits::MAX) && *v < <Limits as HasMax>::TOP && !matches!(*v + 7, <Limits as HasMax>::TOP);
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
                pub n: usize,
            }
        }
        pub mod routes {
            vespera::schema_type!(Dto from crate::bindings::a19::models::SrcBindingsA19, ignore);
        }
        #[test]
        fn agrees() {
            super::agree::<models::SrcBindingsA19, routes::Dto>();
        }
    }

    // a20: block item declared after its use.
    mod a20 {
        pub mod models {
            pub fn helper(x: usize) -> usize {
                x + 100
            }
            #[derive(serde::Deserialize, Clone, garde::Validate, vespera::Schema)]
            pub struct SrcBindingsA20 {
                #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = { let r = helper(*v); fn helper(x: usize) -> usize { x + 1 } r < 6 };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
                pub n: usize,
            }
        }
        pub mod routes {
            vespera::schema_type!(Dto from crate::bindings::a20::models::SrcBindingsA20, ignore);
        }
        #[test]
        fn agrees() {
            super::agree::<models::SrcBindingsA20, routes::Dto>();
        }
    }

    // a21: inner block item shadows an outer block item.
    mod a21 {
        pub mod models {
            pub const K: usize = 1;
            #[derive(serde::Deserialize, Clone, garde::Validate, vespera::Schema)]
            pub struct SrcBindingsA21 {
                #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = { const K: usize = 9; let a = { const K: usize = 5; *v < K }; a && K == 9 };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
                pub n: usize,
            }
        }
        pub mod routes {
            vespera::schema_type!(Dto from crate::bindings::a21::models::SrcBindingsA21, ignore);
        }
        #[test]
        fn agrees() {
            super::agree::<models::SrcBindingsA21, routes::Dto>();
        }
    }

    // a44: variants imported by name.
    mod a44 {
        pub mod models {
            pub enum Kind {
                Low,
                High(usize),
            }
            pub fn kind(n: usize) -> Kind {
                if n < 5 { Kind::Low } else { Kind::High(n) }
            }
            use self::Kind::{High, Low};
            #[derive(serde::Deserialize, Clone, garde::Validate, vespera::Schema)]
            pub struct SrcBindingsA44 {
                #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = match kind(*v) { Low => true, High(_) => false };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
                pub n: usize,
            }
        }
        pub mod routes {
            vespera::schema_type!(Dto from crate::bindings::a44::models::SrcBindingsA44, ignore);
        }
        #[test]
        fn agrees() {
            super::agree::<models::SrcBindingsA44, routes::Dto>();
        }
    }

    // a73: lowercase const imported with use (documented: stays a binding).
    mod a73 {
        pub mod models {
            pub mod inner {
                pub const lim: usize = 5;
            }
            use self::inner::lim;
            #[derive(serde::Deserialize, Clone, garde::Validate, vespera::Schema)]
            pub struct SrcBindingsA73 {
                #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = match *v { lim => true, _ => false };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
                pub n: usize,
            }
        }
        pub mod routes {
            vespera::schema_type!(Dto from crate::bindings::a73::models::SrcBindingsA73, ignore);
        }
        #[test]
        fn agrees() {
            super::agree::<models::SrcBindingsA73, routes::Dto>();
        }
    }

    // a77: unit struct as a value and a fn pointer.
    mod a77 {
        pub mod models {
            pub struct Wire(pub usize);
            pub fn limit() -> usize {
                5
            }
            #[derive(serde::Deserialize, Clone, garde::Validate, vespera::Schema)]
            pub struct SrcBindingsA77 {
                #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = { let f: fn(usize) -> Wire = Wire; let g: fn() -> usize = limit; f(*v).0 < g() };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
                pub n: usize,
            }
        }
        pub mod routes {
            vespera::schema_type!(Dto from crate::bindings::a77::models::SrcBindingsA77, ignore);
        }
        #[test]
        fn agrees() {
            super::agree::<models::SrcBindingsA77, routes::Dto>();
        }
    }

    // a81: variants through a glob of a module that globs its enum.
    mod a81 {
        pub mod other {
            pub enum Kind {
                Low,
                High,
            }
            pub use self::Kind::*;
            pub fn kind(n: usize) -> Kind {
                if n < 5 { Low } else { High }
            }
        }
        pub mod models {
            use super::other::*;
            #[derive(serde::Deserialize, Clone, garde::Validate, vespera::Schema)]
            pub struct SrcBindingsA81 {
                #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = match kind(*v) { Low => true, High => false };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
                pub n: usize,
            }
        }
        pub mod routes {
            vespera::schema_type!(Dto from crate::bindings::a81::models::SrcBindingsA81, ignore);
        }
        #[test]
        fn agrees() {
            super::agree::<models::SrcBindingsA81, routes::Dto>();
        }
    }

    // a87: a lowercase const re-exported twice.
    mod a87 {
        pub mod deep {
            pub const lim: usize = 5;
        }
        pub mod mid {
            pub use super::deep::lim;
        }
        pub mod models {
            use super::mid::lim;
            #[derive(serde::Deserialize, Clone, garde::Validate, vespera::Schema)]
            pub struct SrcBindingsA87 {
                #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = !matches!(*v, lim) && *v <= lim;
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
                pub n: usize,
            }
        }
        pub mod routes {
            vespera::schema_type!(Dto from crate::bindings::a87::models::SrcBindingsA87, ignore);
        }
        #[test]
        fn agrees() {
            super::agree::<models::SrcBindingsA87, routes::Dto>();
        }
    }
}
