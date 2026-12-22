//! Differential oracle for the `#[garde(..)]` re-rooting walker
//! (`crates/vespera_macro/src/schema_macro/garde_paths.rs`), round 8 of the
//! cycle-2 audit: what the round-7 walker read wrong. A name garde binds
//! around a rule (the context, a sibling field) beside a glob import that
//! exports that name, or a function of the module by that name; `alloc` as a
//! module a glob import supplies; and a `mod` of a block that glob-imports the
//! source module. The lints of what is written around a rule are in
//! `garde_reroot_oracle_r8_lints.rs`.
//!
//! The shape is `garde_reroot_oracle.rs`'s: a source module (`models`) with a
//! bounded `#[garde(..)]` rule and a `schema_type!` DTO in another module
//! (`routes`). The DTO must compile, and on the same inputs its validator must
//! agree with the source struct's: rustc is the oracle for the names, the
//! source struct is the oracle for the meaning.
//!
//! On the round-7 walker `a1`, `a2`, `a3` and `a8` compiled and disagreed,
//! and `a4`, `a5`, `a7`, `a10`, `a11`, `b1` and `m6` did not compile. The
//! others passed there and lock what the fixes must keep: a field garde skips
//! is no binding (`a9`), a module named like a linked crate (`b2`), one glob
//! under a condition and under its negation (`c1`), names of two namespaces
//! in a rule that is no closure (`n3`), a block `mod` with its own names
//! (`m4`), a glob that exports prelude names (`p2`) and the names a rule binds
//! itself (`t1`).

// Each case is a source shape the walker must read as written, lint or not.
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

// b2: a crate renamed where the crate root links it.
extern crate serde_json as sj;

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
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        #[garde(context(Pick as min))]
        pub struct Src {
            #[garde(custom(|v: &usize, _: &Pick| -> garde::Result {
                if min(*v, 9) < 5 { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }
    pub mod routes {
        pub use crate::a1::models::Pick;
        vespera::schema_type!(Dto from crate::a1::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        let pick: models::Pick = |a, _| if a < 3 { 0 } else { 9 };
        super::agree_with::<models::Src, routes::Dto, models::Pick>(&pick);
    }
}

// a2: the context binding is named like a function the one external glob exports.
mod a2 {
    pub mod models {
        use std::cmp::*;
        pub type Pick = fn(usize, usize) -> usize;
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        #[garde(context(Pick as min))]
        pub struct Src {
            #[garde(custom(|v: &usize, _: &Pick| -> garde::Result {
                if min(*v, 9) < 5 { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }
    pub mod routes {
        pub use crate::a2::models::Pick;
        vespera::schema_type!(Dto from crate::a2::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        let pick: models::Pick = |a, _| if a < 3 { 0 } else { 9 };
        super::agree_with::<models::Src, routes::Dto, models::Pick>(&pick);
    }
}

// a3: the same binding in a rule that is no closure.
mod a3 {
    pub mod models {
        use std::cmp::*;
        use std::mem::*;
        pub type Pick = fn(usize, usize) -> usize;
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        #[garde(context(Pick as min))]
        pub struct Src {
            #[garde(range(max = min(4, 9)))]
            pub n: usize,
        }
    }
    pub mod routes {
        pub use crate::a3::models::Pick;
        vespera::schema_type!(Dto from crate::a3::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        let pick: models::Pick = |_, _| 2;
        super::agree_with::<models::Src, routes::Dto, models::Pick>(&pick);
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
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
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
        vespera::schema_type!(Dto from crate::a4::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// a5: a sibling field named like a function an external glob exports, in a rule that is no closure.
mod a5 {
    pub mod models {
        use std::cmp::*;
        use std::mem::*;
        pub fn five() -> usize {
            5
        }
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(range(max = *min - 1))]
            pub n: usize,
            #[garde(range(max = 100))]
            #[serde(default = "five")]
            pub min: usize,
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::a5::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// a7: a sibling field named like a function of the source module (no glob import at all).
mod a7 {
    pub mod models {
        pub fn limit() -> usize {
            50
        }
        pub fn five() -> usize {
            5
        }
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(range(max = *limit - 1), custom(|v: &usize, _: &()| -> garde::Result {
                if *v < *limit && format!("{limit}") == "5" { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
            #[garde(range(max = 100))]
            #[serde(default = "five")]
            pub limit: usize,
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::a7::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// a8: the context binding named like a function of the source module.
mod a8 {
    pub mod models {
        pub type Pick = fn(usize, usize) -> usize;
        pub fn pick(a: usize, _b: usize) -> usize {
            a
        }
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        #[garde(context(Pick as pick))]
        pub struct Src {
            #[garde(custom(|v: &usize, _: &Pick| -> garde::Result {
                if pick(*v, 9) < 5 { Ok(()) } else { Err(garde::Error::new("e")) }
            }), range(max = pick(40, 9)))]
            pub n: usize,
        }
    }
    pub mod routes {
        pub use crate::a8::models::Pick;
        vespera::schema_type!(Dto from crate::a8::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        let pick: models::Pick = |a, _| if a < 3 { 0 } else { 9 };
        super::agree_with::<models::Src, routes::Dto, models::Pick>(&pick);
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
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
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
        vespera::schema_type!(Dto from crate::a9::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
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
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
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
        vespera::schema_type!(Dto from crate::a10::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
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
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        #[garde(context(Ctx as ctx))]
        pub struct Src {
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
        pub use crate::a11::models::Ctx;
        vespera::schema_type!(Dto from crate::a11::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        let ctx = models::Ctx { max: 5 };
        super::agree_with::<models::Src, routes::Dto, models::Ctx>(&ctx);
    }
}

// b1: `alloc` is a module a glob import supplies, no crate.
mod b1 {
    pub mod models {
        use std::*;
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(range(max = alloc::Layout::from_size_align(5, 1).unwrap().size()))]
            pub n: usize,
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::b1::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// b2: a module of the source module named like a linked crate, beside an external glob;
// b3: a crate renamed at the crate root (`extern crate .. as ..`).
mod b2 {
    pub mod models {
        use std::cmp::Ordering::*;
        pub mod serde_json {
            pub const MAX: usize = 4;
        }
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(range(max = serde_json::MAX), custom(|v: &usize, _: &()| -> garde::Result {
                let cap = sj::json!(5).as_u64().unwrap() as usize;
                match v.cmp(&cap) { Less => Ok(()), _ => Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::b2::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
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
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                match v.cmp(&5) { Less if PI > 3.0 => Ok(()), _ => Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::c1::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// n3: three names with one item per namespace under a block glob, in a rule that is no
// closure and in a range argument.
mod n3 {
    pub mod kinds {
        pub mod limit {
            pub const TOP: usize = 5;
        }
        pub mod low {
            pub const TOP: usize = 1;
        }
        pub mod inner {
            pub const OTHER: usize = 50;
        }
    }
    pub mod models {
        use self::Kind::*;
        pub use super::kinds::{limit, low};
        pub fn limit() -> usize {
            5
        }
        pub fn low() -> usize {
            1
        }
        pub struct User {
            pub a: usize,
        }
        pub enum Kind {
            User,
            Admin,
        }
        pub fn under(max: usize) -> impl Fn(&usize, &()) -> garde::Result {
            move |v, _| {
                if *v < max {
                    Ok(())
                } else {
                    Err(garde::Error::new("e"))
                }
            }
        }
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(
                custom(under({ use super::kinds::inner::*; let u = User { a: OTHER }; match (Admin, User) { (Admin, User) => limit() + limit::TOP + low() + low::TOP + u.a - 57, _ => 0 } })),
                range(max = { use super::kinds::inner::*; limit() + limit::TOP + low() + low::TOP + OTHER - 2 })
            )]
            pub n: usize,
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::n3::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// m4: a block `mod` named like a module of the source module, with `pub(super)` items,
// `self::`, `crate::` and a module two levels deep.
mod m4 {
    pub const TOP: usize = 50;
    pub mod models {
        pub const MAX: usize = 5;
        pub mod inner {
            pub const CAP: usize = 50;
        }
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = {
                    mod inner {
                        pub(super) const CAP: usize = 5;
                        pub mod deep {
                            pub fn under(x: usize) -> bool {
                                x < super::super::MAX && x < super::CAP && x < self::cap() && x < crate::m4::TOP && x < super::super::inner::CAP
                            }
                            fn cap() -> usize { super::super::super::TOP }
                        }
                    }
                    inner::deep::under(*v) && inner::CAP == 5
                };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::m4::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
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
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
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
        vespera::schema_type!(Dto from crate::m6::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// p2: an external glob exports names of the prelude (`Result`): the rule reads the glob's,
// as the source module does.
mod p2 {
    pub mod models {
        use std::fmt::*;
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let mut s = String::new();
                let r: Result = write!(s, "{v}");
                if r.is_ok() && s.len() < 2 && *v < 5 { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::p2::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// t1: a closure parameter and a `let` named like functions an external glob exports.
mod t1 {
    pub mod models {
        use std::cmp::*;
        use std::mem::*;
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|min: &usize, _: &()| -> garde::Result {
                let max = 5usize;
                let swap = |a: usize, b: usize| a < b;
                if swap(*min, max) { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::t1::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}
