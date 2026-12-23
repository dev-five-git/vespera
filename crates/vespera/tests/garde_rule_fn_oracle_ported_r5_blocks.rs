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

// The cases of `garde_reroot_oracle_r5_blocks.rs`.
mod blocks {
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

    // a22: block `use self::..`.
    mod a22 {
        pub mod models {
            pub mod inner {
                pub const LIMIT: usize = 5;
            }
            #[derive(serde::Deserialize, Clone, garde::Validate, vespera::Schema)]
            pub struct SrcBlocksA22 {
                #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = { use self::inner::LIMIT; *v < LIMIT };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
                pub n: usize,
            }
        }
        pub mod routes {
            vespera::schema_type!(Dto from crate::blocks::a22::models::SrcBlocksA22, ignore);
        }
        #[test]
        fn agrees() {
            super::agree::<models::SrcBlocksA22, routes::Dto>();
        }
    }

    // a22d: block glob `use` of a bare enum name of the source module.
    mod a22d {
        pub mod models {
            pub enum Kind {
                Low,
                High,
            }
            pub fn kind(n: usize) -> Kind {
                if n < 5 { Kind::Low } else { Kind::High }
            }
            #[derive(serde::Deserialize, Clone, garde::Validate, vespera::Schema)]
            pub struct SrcBlocksA22d {
                #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = { use Kind::{Low, High}; match kind(*v) { Low => true, High => false } };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
                pub n: usize,
            }
        }
        pub mod routes {
            vespera::schema_type!(Dto from crate::blocks::a22d::models::SrcBlocksA22d, ignore);
        }
        #[test]
        fn agrees() {
            super::agree::<models::SrcBlocksA22d, routes::Dto>();
        }
    }

    // a26: block `macro_rules!`.
    mod a26 {
        pub mod models {
            #[derive(serde::Deserialize, Clone, garde::Validate, vespera::Schema)]
            pub struct SrcBlocksA26 {
                #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = { macro_rules! lim { () => { 5usize }; } *v < lim!() };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
                pub n: usize,
            }
        }
        pub mod routes {
            vespera::schema_type!(Dto from crate::blocks::a26::models::SrcBlocksA26, ignore);
        }
        #[test]
        fn agrees() {
            super::agree::<models::SrcBlocksA26, routes::Dto>();
        }
    }

    // a29: pattern macros inside assertion macros.
    mod a29 {
        pub mod models {
            pub const MAX: usize = 5;
            #[derive(serde::Deserialize, Clone, garde::Validate, vespera::Schema)]
            pub struct SrcBlocksA29 {
                #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = { assert!(matches!(MAX, 5)); debug_assert_eq!(MAX, 5, "{MAX}"); debug_assert!(MAX == 5, "{}", MAX); *v < MAX };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
                pub n: usize,
            }
        }
        pub mod routes {
            vespera::schema_type!(Dto from crate::blocks::a29::models::SrcBlocksA29, ignore);
        }
        #[test]
        fn agrees() {
            super::agree::<models::SrcBlocksA29, routes::Dto>();
        }
    }

    // a31: inline capture of a local named like a fn of the module.
    mod a31 {
        pub mod models {
            pub fn limit() -> usize {
                5
            }
            #[derive(serde::Deserialize, Clone, garde::Validate, vespera::Schema)]
            pub struct SrcBlocksA31 {
                #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = { let limit = *v; format!("{limit}").len() == 1 && limit < 5 };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
                pub n: usize,
            }
        }
        pub mod routes {
            vespera::schema_type!(Dto from crate::blocks::a31::models::SrcBlocksA31, ignore);
        }
        #[test]
        fn agrees() {
            super::agree::<models::SrcBlocksA31, routes::Dto>();
        }
    }

    // a31b: inline capture of a module const.
    mod a31b {
        pub mod models {
            pub const MAX: usize = 5;
            #[derive(serde::Deserialize, Clone, garde::Validate, vespera::Schema)]
            pub struct SrcBlocksA31b {
                #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = format!("{MAX}{}", *v).len() == 2 && *v < MAX;
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
                pub n: usize,
            }
        }
        pub mod routes {
            vespera::schema_type!(Dto from crate::blocks::a31b::models::SrcBlocksA31b, ignore);
        }
        #[test]
        fn agrees() {
            super::agree::<models::SrcBlocksA31b, routes::Dto>();
        }
    }

    // a32c: inline capture in `write!` and `unreachable!`.
    mod a32c {
        pub mod models {
            pub const MAX: usize = 5;
            #[derive(serde::Deserialize, Clone, garde::Validate, vespera::Schema)]
            pub struct SrcBlocksA32c {
                #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = { use std::fmt::Write; let mut s = String::new(); write!(s, "{MAX}").unwrap(); if s.len() != 1 { unreachable!("{MAX}") } *v < MAX };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
                pub n: usize,
            }
        }
        pub mod routes {
            vespera::schema_type!(Dto from crate::blocks::a32c::models::SrcBlocksA32c, ignore);
        }
        #[test]
        fn agrees() {
            super::agree::<models::SrcBlocksA32c, routes::Dto>();
        }
    }

    // a35: closure return type, alias cast, array type with a const length.
    mod a35 {
        pub mod models {
            pub const MAX: usize = 5;
            pub type Alias = u64;
            pub struct Wire(pub usize);
            #[derive(serde::Deserialize, Clone, garde::Validate, vespera::Schema)]
            pub struct SrcBlocksA35 {
                #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = { let mk = |x: usize| -> Wire { Wire(x) }; let a: [usize; MAX] = [*v; MAX]; (mk(*v).0 as Alias) < 5 && a.len() == MAX };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
                pub n: usize,
            }
        }
        pub mod routes {
            vespera::schema_type!(Dto from crate::blocks::a35::models::SrcBlocksA35, ignore);
        }
        #[test]
        fn agrees() {
            super::agree::<models::SrcBlocksA35, routes::Dto>();
        }
    }

    // a39: path roots.
    mod a39 {
        pub const TOP: usize = 5;
        pub mod deep {
            pub mod models2 {
                pub const X: usize = 1;
            }
        }
        pub mod models {
            pub mod inner {
                pub const IN: usize = 5;
                pub fn up() -> usize {
                    super::super::TOP
                }
            }
            #[derive(serde::Deserialize, Clone, garde::Validate, vespera::Schema)]
            pub struct SrcBlocksA39 {
                #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = { let _ = (); *v < crate::blocks::a39::TOP && *v < super::TOP && inner::up() == 5 && ::std::cmp::max(*v, 1) < 5 && std::cmp::min(*v, 1) < 2 && self::inner::IN == 5 && super::deep::models2::X == 1 };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
                pub n: usize,
            }
        }
        pub mod routes {
            vespera::schema_type!(Dto from crate::blocks::a39::models::SrcBlocksA39, ignore);
        }
        #[test]
        fn agrees() {
            super::agree::<models::SrcBlocksA39, routes::Dto>();
        }
    }

    // a42: `custom(path)` and `custom(call)`.
    mod a42 {
        pub mod models {
            pub mod checks {
                pub fn lt5(v: &usize, _: &()) -> garde::Result {
                    if *v < 5 {
                        Ok(())
                    } else {
                        Err(garde::Error::new("e"))
                    }
                }
            }
            pub fn lt(max: usize) -> impl FnOnce(&usize, &()) -> garde::Result {
                move |v, _| {
                    if *v < max {
                        Ok(())
                    } else {
                        Err(garde::Error::new("e"))
                    }
                }
            }
            pub const MAX: usize = 7;
            #[derive(serde::Deserialize, Clone, garde::Validate, vespera::Schema)]
            pub struct SrcBlocksA42 {
                #[garde(custom(self::checks::lt5), custom(lt(MAX)))]
                pub n: usize,
            }
        }
        pub mod routes {
            vespera::schema_type!(Dto from crate::blocks::a42::models::SrcBlocksA42, ignore);
        }
        #[test]
        fn agrees() {
            super::agree::<models::SrcBlocksA42, routes::Dto>();
        }
    }

    // a43: const generic arguments.
    mod a43 {
        pub mod models {
            pub const MAX: usize = 5;
            pub struct Buf<const N: usize>;
            impl<const N: usize> Buf<N> {
                pub fn n() -> usize {
                    N
                }
            }
            #[derive(serde::Deserialize, Clone, garde::Validate, vespera::Schema)]
            pub struct SrcBlocksA43 {
                #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = *v < Buf::<MAX>::n() && *v < Buf::<{ MAX }>::n();
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
                pub n: usize,
            }
        }
        pub mod routes {
            vespera::schema_type!(Dto from crate::blocks::a43::models::SrcBlocksA43, ignore);
        }
        #[test]
        fn agrees() {
            super::agree::<models::SrcBlocksA43, routes::Dto>();
        }
    }
}

// The cases of `garde_reroot_oracle_r5_scopes.rs`.
mod scopes {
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

    // a13b: variants of a std enum glob-imported beside another external glob.
    mod a13b {
        pub mod models {
            use std::cmp::Ordering::*;
            use std::fmt::*;
            #[derive(serde::Deserialize, Clone, garde::Validate, vespera::Schema)]
            pub struct SrcScopesA13b {
                #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = match v.cmp(&5) { Less => true, Equal => false, Greater => false };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
                pub n: usize,
            }
        }
        pub mod routes {
            vespera::schema_type!(Dto from crate::scopes::a13b::models::SrcScopesA13b, ignore);
        }
        #[test]
        fn agrees() {
            super::agree::<models::SrcScopesA13b, routes::Dto>();
        }
    }

    // a57: block impl: method parameters and `Self`.
    mod a57 {
        pub mod models {
            pub fn limit() -> usize {
                100
            }
            pub const MAX: usize = 5;
            #[derive(serde::Deserialize, Clone, garde::Validate, vespera::Schema)]
            pub struct SrcScopesA57 {
                #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = { struct Loc(usize); impl Loc { fn new(x: usize) -> Self { Loc(x) } fn lt(&self, limit: usize) -> bool { self.0 < limit && MAX > 0 } } Loc::new(*v).lt(5) };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
                pub n: usize,
            }
        }
        pub mod routes {
            vespera::schema_type!(Dto from crate::scopes::a57::models::SrcScopesA57, ignore);
        }
        #[test]
        fn agrees() {
            super::agree::<models::SrcScopesA57, routes::Dto>();
        }
    }

    // a57b: block impl method parameter named like a module fn.
    mod a57b {
        pub mod models {
            pub fn limit() -> usize {
                100
            }
            pub const MAX: usize = 5;
            #[derive(serde::Deserialize, Clone, garde::Validate, vespera::Schema)]
            pub struct SrcScopesA57b {
                #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = { struct Loc(usize); impl Loc { fn lt(&self, limit: usize) -> bool { self.0 < limit && MAX > 0 } } Loc(*v).lt(5) };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
                pub n: usize,
            }
        }
        pub mod routes {
            vespera::schema_type!(Dto from crate::scopes::a57b::models::SrcScopesA57b, ignore);
        }
        #[test]
        fn agrees() {
            super::agree::<models::SrcScopesA57b, routes::Dto>();
        }
    }

    // a71: type-position qualified path and const in array type inside a cast.
    mod a71 {
        pub mod models {
            pub const MAX: usize = 5;
            pub trait HasOut {
                type Out;
            }
            pub struct Wire;
            impl HasOut for Wire {
                type Out = usize;
            }
            #[derive(serde::Deserialize, Clone, garde::Validate, vespera::Schema)]
            pub struct SrcScopesA71 {
                #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = { let x: <Wire as HasOut>::Out = *v; let z = std::mem::size_of::<[u8; MAX]>(); x < z };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
                pub n: usize,
            }
        }
        pub mod routes {
            vespera::schema_type!(Dto from crate::scopes::a71::models::SrcScopesA71, ignore);
        }
        #[test]
        fn agrees() {
            super::agree::<models::SrcScopesA71, routes::Dto>();
        }
    }

    // a80: type alias to a tuple struct used as a constructor path head.
    mod a80 {
        pub mod models {
            pub struct Wire(pub usize);
            impl Wire {
                pub fn new(x: usize) -> Self {
                    Wire(x)
                }
            }
            pub type W = Wire;
            #[derive(serde::Deserialize, Clone, garde::Validate, vespera::Schema)]
            pub struct SrcScopesA80 {
                #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = W::new(*v).0 < 5;
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
                pub n: usize,
            }
        }
        pub mod routes {
            vespera::schema_type!(Dto from crate::scopes::a80::models::SrcScopesA80, ignore);
        }
        #[test]
        fn agrees() {
            super::agree::<models::SrcScopesA80, routes::Dto>();
        }
    }

    // a86: a mut closure parameter beside the imported globs.
    mod a86 {
        pub mod models {
            use std::cmp::Ordering::*;
            use std::fmt::*;
            #[derive(serde::Deserialize, Clone, garde::Validate, vespera::Schema)]
            pub struct SrcScopesA86 {
                #[garde(custom(|mut v: &usize, _: &()| -> garde::Result { if false { v = &0; } match v.cmp(&5) { Less => Ok(()), Equal | Greater => Err(garde::Error::new("e")) } }))]
                pub n: usize,
            }
        }
        pub mod routes {
            vespera::schema_type!(Dto from crate::scopes::a86::models::SrcScopesA86, ignore);
        }
        #[test]
        fn agrees() {
            super::agree::<models::SrcScopesA86, routes::Dto>();
        }
    }

    // b02: a unit struct in an `if let`.
    mod b02 {
        pub mod models {
            pub struct Unit;
            #[derive(serde::Deserialize, Clone, garde::Validate, vespera::Schema)]
            pub struct SrcScopesB02 {
                #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = if let Unit = Unit { *v < 5 } else { false };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
                pub n: usize,
            }
        }
        pub mod routes {
            vespera::schema_type!(Dto from crate::scopes::b02::models::SrcScopesB02, ignore);
        }
        #[test]
        fn agrees() {
            super::agree::<models::SrcScopesB02, routes::Dto>();
        }
    }

    // b05: a binding named like an imported function of another crate.
    mod b05 {
        pub mod models {
            use std::cmp::max;
            #[derive(serde::Deserialize, Clone, garde::Validate, vespera::Schema)]
            pub struct SrcScopesB05 {
                #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = { let m = max(*v, 1); match m { max => max < 5 } };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
                pub n: usize,
            }
        }
        pub mod routes {
            vespera::schema_type!(Dto from crate::scopes::b05::models::SrcScopesB05, ignore);
        }
        #[test]
        fn agrees() {
            super::agree::<models::SrcScopesB05, routes::Dto>();
        }
    }

    // b08: an associated constant of a generic parameter named like a module type.
    mod b08 {
        pub mod models {
            pub struct T;
            pub trait HasMax {
                const MAX: usize;
            }
            impl HasMax for usize {
                const MAX: usize = 5;
            }
            #[derive(serde::Deserialize, Clone, garde::Validate, vespera::Schema)]
            pub struct SrcScopesB08 {
                #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = { fn top<T: HasMax>(_: &T) -> usize { T::MAX } let _ = T; *v < top(v) };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
                pub n: usize,
            }
        }
        pub mod routes {
            vespera::schema_type!(Dto from crate::scopes::b08::models::SrcScopesB08, ignore);
        }
        #[test]
        fn agrees() {
            super::agree::<models::SrcScopesB08, routes::Dto>();
        }
    }

    // b11: uppercase binding and a std variant in one closure.
    mod b11 {
        pub mod models {
            use std::cmp::Ordering::*;
            #[derive(serde::Deserialize, Clone, garde::Validate, vespera::Schema)]
            pub struct SrcScopesB11 {
                #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = { let N = 5usize; match v.cmp(&N) { Less => true, _ => false } };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
                pub n: usize,
            }
        }
        pub mod routes {
            vespera::schema_type!(Dto from crate::scopes::b11::models::SrcScopesB11, ignore);
        }
        #[test]
        fn agrees() {
            super::agree::<models::SrcScopesB11, routes::Dto>();
        }
    }
}
