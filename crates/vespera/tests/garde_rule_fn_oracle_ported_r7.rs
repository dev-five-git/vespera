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

// The cases of `garde_reroot_oracle_r7.rs`.
mod r7 {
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

    // e1: a block glob supplies the constant a pattern and an expression name.

    // g1: a function only one of two external globs names, in a rule that is no closure; the DTO's module names another.
    mod g1 {
        pub mod models {
            use std::cmp::*;
            use std::mem::*;
            pub fn pick(f: fn(usize, usize) -> usize) -> impl Fn(&usize, &()) -> garde::Result {
                move |v, _| {
                    if f(*v, 0) < 5 {
                        Ok(())
                    } else {
                        Err(garde::Error::new("e"))
                    }
                }
            }
            #[derive(serde::Deserialize, Clone, garde::Validate, vespera::Schema)]
            pub struct SrcR7G1 {
                #[garde(custom(pick(max)))]
                pub n: usize,
            }
        }

        pub mod routes {
            pub fn max(a: usize, b: usize) -> usize {
                0
            }
            vespera::schema_type!(Dto from crate::r7::g1::models::SrcR7G1, ignore);
        }
        #[test]
        fn agrees() {
            super::agree::<models::SrcR7G1, routes::Dto>();
        }
    }

    // g4: a name the crate's prelude globs from another crate, beside the module's own external glob.
    mod g4 {
        pub mod prelude {
            pub use std::mem::*;
        }
        pub mod models {
            use super::prelude::*;
            use std::cmp::*;
            #[derive(serde::Deserialize, Clone, garde::Validate, vespera::Schema)]
            pub struct SrcR7G4 {
                #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = { let mut a = *v; let b = take(&mut a); b < 5 && a == 0 };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
                pub n: usize,
            }
        }

        pub mod routes {
            vespera::schema_type!(Dto from crate::r7::g4::models::SrcR7G4, ignore);
        }
        #[test]
        fn agrees() {
            super::agree::<models::SrcR7G4, routes::Dto>();
        }
    }

    // g5: a constant a macro generates in the source module, beside one external glob.
    mod g5 {
        macro_rules! limit {
            () => {
                pub const LIMIT: usize = 5;
            };
        }
        pub mod models {
            use std::cmp::Ordering::*;
            limit!();
            #[derive(serde::Deserialize, Clone, garde::Validate, vespera::Schema)]
            pub struct SrcR7G5 {
                #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = *v < LIMIT;
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
                pub n: usize,
            }
        }

        pub mod routes {
            pub use crate::r7::g5::models::LIMIT;
            vespera::schema_type!(Dto from crate::r7::g5::models::SrcR7G5, ignore);
        }
        #[test]
        fn agrees() {
            super::agree::<models::SrcR7G5, routes::Dto>();
        }
    }

    // g7: a closure without parameter types as the value of the block of imports.
    mod g7 {
        pub mod models {
            use std::cmp::Ordering::*;
            #[derive(serde::Deserialize, Clone, garde::Validate, vespera::Schema)]
            pub struct SrcR7G7 {
                #[garde(custom(|v, _| { let _unused = v; Ok(()) }), custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = match v.cmp(&5) { Less => true, _ => false };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
                pub n: usize,
            }
        }

        pub mod routes {
            vespera::schema_type!(Dto from crate::r7::g7::models::SrcR7G7, ignore);
        }
        #[test]
        fn agrees() {
            super::agree::<models::SrcR7G7, routes::Dto>();
        }
    }

    // p1: a prelude that globs one module twice, once under a `#[cfg]` the compiler drops.
    mod p1 {
        pub mod base {
            pub use std::cmp::Ordering::*;
        }
        pub mod extra {
            pub use super::base::*;
        }
        pub mod prelude {
            #[cfg(target_os = "none")]
            pub use super::extra::*;

            // The conditional import comes first (an import group of its own).
            pub use super::base::*;
        }
        pub mod models {
            use super::prelude::*;
            #[derive(serde::Deserialize, Clone, garde::Validate, vespera::Schema)]
            pub struct SrcR7P1 {
                #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = match v.cmp(&5) { Less => true, _ => false };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
                pub n: usize,
            }
        }

        pub mod routes {
            vespera::schema_type!(Dto from crate::r7::p1::models::SrcR7P1, ignore);
        }
        #[test]
        fn agrees() {
            super::agree::<models::SrcR7P1, routes::Dto>();
        }
    }

    // m3: `use super::*;` in a `mod` a block declares.
    mod m3 {
        pub mod models {
            pub const MAX: usize = 5;
            #[derive(serde::Deserialize, Clone, garde::Validate, vespera::Schema)]
            pub struct SrcR7M3 {
                #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = { mod m { use super::*; pub fn under(x: usize) -> bool { x < MAX } } m::under(*v) };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
                pub n: usize,
            }
        }

        pub mod routes {
            vespera::schema_type!(Dto from crate::r7::m3::models::SrcR7M3, ignore);
        }
        #[test]
        fn agrees() {
            super::agree::<models::SrcR7M3, routes::Dto>();
        }
    }

    // x1: the context garde binds (`ctx`), beside one external glob: in a closure,
    // in `inner(..)`, in a rule that is no closure, twice on one field, and under
    // `partial`.
    mod x1 {
        pub mod models {
            use std::cmp::Ordering::*;

            pub struct Ctx {
                pub max: usize,
            }

            #[derive(serde::Deserialize, Clone, garde::Validate, vespera::Schema)]
            #[garde(context(Ctx as ctx))]
            pub struct SrcR7X1 {
                #[garde(inner(custom(|v: &usize, c: &Ctx| -> garde::Result {
                match v.cmp(&c.max) { Less => Ok(()), _ => Err(garde::Error::new("e")) }
            })))]
                pub n: Vec<usize>,
                #[garde(
                custom(|v: &usize, _: &Ctx| -> garde::Result {
                    match v.cmp(&ctx.max) { Less => Ok(()), _ => Err(garde::Error::new("a")) }
                }),
                custom(|v: &usize, _: &Ctx| -> garde::Result {
                    match v.cmp(&1) { Greater => Ok(()), _ => Err(garde::Error::new("b")) }
                }),
                range(max = ctx.max * 8)
            )]
                pub m: usize,
            }
        }

        pub mod routes {
            vespera::schema_type!(Dto from crate::r7::x1::models::SrcR7X1, ignore);
            vespera::schema_type!(Partial from crate::r7::x1::models::SrcR7X1, partial, ignore);
        }

        #[test]
        fn agrees() {
            use garde::Validate;
            let ctx = models::Ctx { max: 5 };
            let mut seen = [false; 2];
            let probes = [
                (0usize, 2usize),
                (4, 4),
                (5, 2),
                (9, 2),
                (1, 0),
                (1, 1),
                (1, 5),
                (1, 50),
                (4, 3),
            ];
            for (n, m) in probes {
                let body = format!(r#"{{"n":[{n}],"m":{m}}}"#);
                let source: models::SrcR7X1 = serde_json::from_str(&body).unwrap();
                let dto: routes::Dto = serde_json::from_str(&body).unwrap();
                let partial: routes::Partial = serde_json::from_str(&body).unwrap();
                let expected = source.validate_with(&ctx).is_ok();
                seen[usize::from(expected)] = true;
                assert_eq!(
                    expected,
                    dto.validate_with(&ctx).is_ok(),
                    "n = {n}, m = {m}: the DTO disagrees"
                );
                assert_eq!(
                    expected,
                    partial.validate_with(&ctx).is_ok(),
                    "n = {n}, m = {m}: the partial DTO disagrees"
                );
            }
            assert_eq!(
                seen, [true; 2],
                "the probe inputs do not straddle the bounds"
            );
        }
    }
}

// The cases of `garde_reroot_oracle_r8.rs`.
mod r8 {
    use serde::de::DeserializeOwned;

    /// The DTO and the source accept or reject every probe input alike under the
    /// context `ctx`, and the source accepts some of them and rejects others: a
    /// rule that answers all of them alike could not show a DTO that reads a name
    /// differently.
    fn agree_with<S, D, C>(ctx: &C)
    where
        S: DeserializeOwned + garde::Validate<Context = C>,
        D: DeserializeOwned + garde::Validate<Context = C>,
    {
        let mut seen = [false; 2];
        for n in [0usize, 1, 2, 3, 4, 5, 6, 7, 9, 50] {
            let body = format!(r#"{{"n":{n}}}"#);
            let source: S = serde_json::from_str(&body).unwrap();
            let dto: D = serde_json::from_str(&body).unwrap();
            seen[usize::from(source.validate_with(ctx).is_ok())] = true;
            assert_eq!(
                source.validate_with(ctx).is_ok(),
                dto.validate_with(ctx).is_ok(),
                "n = {n}: the DTO validator disagrees with the source"
            );
        }
        assert_eq!(
            seen, [true; 2],
            "the probe inputs do not straddle the bound"
        );
    }

    /// [`agree_with`] without a context.
    fn agree<S, D>()
    where
        S: DeserializeOwned + garde::Validate<Context = ()>,
        D: DeserializeOwned + garde::Validate<Context = ()>,
    {
        agree_with::<S, D, ()>(&());
    }

    // a1: the context binding is named like a function one of two external globs exports.
    mod a1 {
        pub mod models {
            use std::cmp::*;
            use std::mem::*;
            pub type Pick = fn(usize, usize) -> usize;
            #[derive(serde::Deserialize, Clone, garde::Validate, vespera::Schema)]
            #[garde(context(Pick as min))]
            pub struct SrcR8A1 {
                #[garde(custom(|v: &usize, _: &Pick| -> garde::Result {
                if min(*v, 9) < 5 { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
                pub n: usize,
            }
        }
        pub mod routes {
            pub use crate::r8::a1::models::Pick;
            vespera::schema_type!(Dto from crate::r8::a1::models::SrcR8A1, ignore);
        }
        #[test]
        fn agrees() {
            let pick: models::Pick = |a, _| if a < 3 { 0 } else { 9 };
            super::agree_with::<models::SrcR8A1, routes::Dto, models::Pick>(&pick);
        }
    }

    // a4: a sibling field named like a function an external glob exports, read in a closure.
    mod a4 {
        pub mod models {
            use std::cmp::*;
            use std::mem::*;
            pub fn five() -> usize {
                5
            }
            #[derive(serde::Deserialize, Clone, garde::Validate, vespera::Schema)]
            pub struct SrcR8A4 {
                #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                if *v < *min { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
                pub n: usize,
                #[garde(skip)]
                #[serde(default = "five")]
                pub skipped: usize,
                #[garde(range(max = 100))]
                #[serde(default = "five")]
                pub min: usize,
            }
        }
        pub mod routes {
            vespera::schema_type!(Dto from crate::r8::a4::models::SrcR8A4, ignore);
        }
        #[test]
        fn agrees() {
            super::agree::<models::SrcR8A4, routes::Dto>();
        }
    }

    // a8: the context binding named like a function of the source module.
    mod a8 {
        pub mod models {
            pub type Pick = fn(usize, usize) -> usize;
            pub fn pick(a: usize, _b: usize) -> usize {
                a
            }
            #[derive(serde::Deserialize, Clone, garde::Validate, vespera::Schema)]
            #[garde(context(Pick as pick))]
            pub struct SrcR8A8 {
                #[garde(custom(|v: &usize, _: &Pick| -> garde::Result {
                if pick(*v, 9) < 5 { Ok(()) } else { Err(garde::Error::new("e")) }
            }), range(max = pick(40, 9)))]
                pub n: usize,
            }
        }
        pub mod routes {
            pub use crate::r8::a8::models::Pick;
            vespera::schema_type!(Dto from crate::r8::a8::models::SrcR8A8, ignore);
        }
        #[test]
        fn agrees() {
            let pick: models::Pick = |a, _| if a < 3 { 0 } else { 9 };
            super::agree_with::<models::SrcR8A8, routes::Dto, models::Pick>(&pick);
        }
    }

    // a9: a field garde skips is not bound: its name is the glob import's function.
    mod a9 {
        pub mod models {
            use std::cmp::*;
            use std::mem::*;
            pub fn five() -> usize {
                5
            }
            #[derive(serde::Deserialize, Clone, garde::Validate, vespera::Schema)]
            pub struct SrcR8A9 {
                #[garde(range(max = min(4, 9)), custom(|v: &usize, _: &()| -> garde::Result {
                if max(*v, 1) < 5 { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
                pub n: usize,
                #[garde(skip)]
                #[serde(default = "five")]
                pub min: usize,
                #[cfg_attr(all(), garde(skip))]
                #[serde(default = "five")]
                pub max: usize,
            }
        }
        pub mod routes {
            vespera::schema_type!(Dto from crate::r8::a9::models::SrcR8A9, ignore);
        }
        #[test]
        fn agrees() {
            super::agree::<models::SrcR8A9, routes::Dto>();
        }
    }

    // a10: a field read by a format capture and under a block glob, with a name of two
    // namespaces beside it (the imports are nested), beside two external globs.
    mod a10 {
        pub mod kinds {
            pub mod limit {
                pub const TOP: usize = 5;
            }
            pub mod inner {
                pub const OTHER: usize = 50;
            }
        }
        pub mod models {
            pub use super::kinds::limit;
            use std::cmp::*;
            use std::mem::*;
            pub fn limit() -> usize {
                5
            }
            pub fn five() -> usize {
                5
            }
            #[derive(serde::Deserialize, Clone, garde::Validate, vespera::Schema)]
            pub struct SrcR8A10 {
                #[garde(
                custom(|v: &usize, _: &()| -> garde::Result {
                    if format!("{min}{0}", *v) < String::from("55") { Ok(()) } else { Err(garde::Error::new("e")) }
                }),
                range(max = { use super::kinds::inner::*; limit() + limit::TOP + OTHER + *min - 61 + size_of::<u8>() })
            )]
                pub n: usize,
                #[garde(range(max = 100))]
                #[serde(default = "five")]
                pub min: usize,
            }
        }
        pub mod routes {
            vespera::schema_type!(Dto from crate::r8::a10::models::SrcR8A10, ignore);
        }
        #[test]
        fn agrees() {
            super::agree::<models::SrcR8A10, routes::Dto>();
        }
    }

    // a11: the context and a sibling field passed as they are, from a closure in the rule's
    // closure and from the closure a function returns, beside two external globs.
    mod a11 {
        pub mod models {
            use std::cmp::*;
            use std::mem::*;
            pub struct Ctx {
                pub max: usize,
            }
            pub fn helper(v: &usize, c: &Ctx, low: &usize) -> bool {
                *v < c.max && *v >= *low
            }
            pub fn with<'a>(
                f: impl Fn(&usize) -> bool + 'a,
            ) -> impl Fn(&usize, &Ctx) -> garde::Result + 'a {
                move |v, _| {
                    if f(v) {
                        Ok(())
                    } else {
                        Err(garde::Error::new("w"))
                    }
                }
            }
            #[derive(serde::Deserialize, Clone, garde::Validate, vespera::Schema)]
            #[garde(context(Ctx as ctx))]
            pub struct SrcR8A11 {
                #[garde(
                custom(|v: &usize, _: &Ctx| -> garde::Result {
                    let f = |x: &usize| helper(x, ctx, min);
                    if f(v) { Ok(()) } else { Err(garde::Error::new("e")) }
                }),
                custom(with(|x| helper(x, ctx, min)))
            )]
                pub n: usize,
                #[garde(range(max = 100))]
                #[serde(default)]
                pub min: usize,
            }
        }
        pub mod routes {
            pub use crate::r8::a11::models::Ctx;
            vespera::schema_type!(Dto from crate::r8::a11::models::SrcR8A11, ignore);
        }
        #[test]
        fn agrees() {
            let ctx = models::Ctx { max: 5 };
            super::agree_with::<models::SrcR8A11, routes::Dto, models::Ctx>(&ctx);
        }
    }

    // c1: one glob under a condition and under its negation; c2: under `cfg_attr(.., cfg(..))`;
    // c3: a glob the compiler drops beside it.
    mod c1 {
        pub mod prelude {
            #[cfg(any())]
            pub use nowhere::*;
            #[cfg(windows)]
            pub use std::cmp::Ordering::*;
            #[cfg(not(windows))]
            pub use std::cmp::Ordering::*;
        }
        pub mod models {
            use super::prelude::*;
            #[cfg_attr(all(), cfg(any()))]
            use nowhere_either::*;
            #[cfg_attr(all(), cfg(all()))]
            use std::f64::consts::*;
            #[derive(serde::Deserialize, Clone, garde::Validate, vespera::Schema)]
            pub struct SrcR8C1 {
                #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                match v.cmp(&5) { Less if PI > 3.0 => Ok(()), _ => Err(garde::Error::new("e")) }
            }))]
                pub n: usize,
            }
        }
        pub mod routes {
            vespera::schema_type!(Dto from crate::r8::c1::models::SrcR8C1, ignore);
        }
        #[test]
        fn agrees() {
            super::agree::<models::SrcR8C1, routes::Dto>();
        }
    }

    // m6: `use super::*;` in a block `mod` brings what the source module imports for itself:
    // a name of a private crate glob, a private import, a variant of an external glob, and
    // its own constant in a pattern.
    mod m6 {
        pub mod prelude {
            pub const CAP: usize = 50;
        }
        pub mod models {
            use super::prelude::*;
            use std::cmp::Ordering::*;
            use std::cmp::max as larger;
            pub const MAX: usize = 5;
            pub const SIX: usize = 6;
            #[derive(serde::Deserialize, Clone, garde::Validate, vespera::Schema)]
            pub struct SrcR8M6 {
                #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = {
                    mod m {
                        use super::*;
                        pub const SIX: usize = 60;
                        pub fn under(x: usize) -> bool {
                            match (x, x.cmp(&MAX)) {
                                (MAX, _) => false,
                                (n, Less) => larger(n, 1) < CAP && SIX == 60,
                                _ => false,
                            }
                        }
                    }
                    m::under(*v)
                };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
                pub n: usize,
            }
        }
        pub mod routes {
            vespera::schema_type!(Dto from crate::r8::m6::models::SrcR8M6, ignore);
        }
        #[test]
        fn agrees() {
            super::agree::<models::SrcR8M6, routes::Dto>();
        }
    }

    // p2: an external glob exports names of the prelude (`Result`): the rule reads the glob's,
    // as the source module does.
    mod p2 {
        pub mod models {
            use std::fmt::*;
            #[derive(serde::Deserialize, Clone, garde::Validate, vespera::Schema)]
            pub struct SrcR8P2 {
                #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let mut s = String::new();
                let r: Result = write!(s, "{v}");
                if r.is_ok() && s.len() < 2 && *v < 5 { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
                pub n: usize,
            }
        }
        pub mod routes {
            vespera::schema_type!(Dto from crate::r8::p2::models::SrcR8P2, ignore);
        }
        #[test]
        fn agrees() {
            super::agree::<models::SrcR8P2, routes::Dto>();
        }
    }
}
