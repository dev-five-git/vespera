//! Differential oracle for the `#[garde(..)]` re-rooting walker
//! (`crates/vespera_macro/src/schema_macro/garde_paths.rs`), round 7 of the
//! cycle-2 audit: what the round-6 walker read wrong. A name the crate does
//! not name beside the module's external globs (it was guessed to be the one
//! glob's, or left without the globs in a rule that is no closure), a name of
//! two namespaces under a block's glob import (imported twice in one block),
//! a prelude module globbed twice under different conditions, and a `mod` a
//! block declares. The lints of the imports are in
//! `garde_reroot_oracle_r7_lints.rs`.
//!
//! The shape is `garde_reroot_oracle.rs`'s: a source module (`models`) with a
//! bounded `#[garde(custom(..))]` rule and a `schema_type!` DTO in another
//! module (`routes`). The DTO must compile, and on the same inputs its
//! validator must agree with the source struct's: rustc is the oracle for the
//! names, the source struct is the oracle for the meaning.

// Each case is a source shape the walker must read as written, lint or not
// (an uppercase binding, a lowercase constant, a block that shadows a name).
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
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(pick(max)))]
            pub n: usize,
        }
    }

    pub mod routes {
        pub fn max(a: usize, b: usize) -> usize {
            0
        }
        vespera::schema_type!(Dto from crate::g1::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// g2: the same where the DTO's module names nothing (E0425).
mod g2 {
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
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(pick(max)))]
            pub n: usize,
        }
    }

    pub mod routes {
        vespera::schema_type!(Dto from crate::g2::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// g3: a type only one of two external globs names, in a rule that is no closure.
mod g3 {
    pub mod models {
        use std::cmp::*;
        use std::num::*;
        pub fn nz(m: Option<NonZeroUsize>) -> impl Fn(&usize, &()) -> garde::Result {
            move |v, _| {
                if *v < m.unwrap().get() {
                    Ok(())
                } else {
                    Err(garde::Error::new("e"))
                }
            }
        }
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(nz(NonZeroUsize::new(5))))]
            pub n: usize,
        }
    }

    pub mod routes {
        vespera::schema_type!(Dto from crate::g3::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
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
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = { let mut a = *v; let b = take(&mut a); b < 5 && a == 0 };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }

    pub mod routes {
        vespera::schema_type!(Dto from crate::g4::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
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
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = *v < LIMIT;
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }

    pub mod routes {
        pub use crate::g5::models::LIMIT;
        vespera::schema_type!(Dto from crate::g5::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// g6: a prelude trait named by a path, beside one external glob.
mod g6 {
    pub mod models {
        use std::cmp::Ordering::*;
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = ExactSizeIterator::len(&(0..*v)) < 5;
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }

    pub mod routes {
        vespera::schema_type!(Dto from crate::g6::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// g7: a closure without parameter types as the value of the block of imports.
mod g7 {
    pub mod models {
        use std::cmp::Ordering::*;
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|v, _| { let _unused = v; Ok(()) }), custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = match v.cmp(&5) { Less => true, _ => false };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }

    pub mod routes {
        vespera::schema_type!(Dto from crate::g7::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// n1: a function beside a re-exported module of its name, both under a block glob.
mod n1 {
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
        pub fn limit() -> usize {
            5
        }
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = { use super::kinds::inner::*; *v < limit() && limit::TOP == 5 && OTHER == 50 };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }

    pub mod routes {
        vespera::schema_type!(Dto from crate::n1::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// n2: a unit variant beside a braced struct of its name, both under a block glob.
mod n2 {
    pub mod models {
        use self::Kind::*;
        pub struct User {
            pub a: usize,
        }
        pub enum Kind {
            User,
            Admin,
        }
        pub mod inner {
            pub const OTHER: usize = 50;
        }
        pub fn kind(n: usize) -> Kind {
            if n < 5 { User } else { Admin }
        }
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = { use self::inner::*; let u = User { a: 1 }; match kind(*v) { User => u.a == 1 && OTHER == 50, Admin => false } };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }

    pub mod routes {
        vespera::schema_type!(Dto from crate::n2::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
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
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = match v.cmp(&5) { Less => true, _ => false };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }

    pub mod routes {
        vespera::schema_type!(Dto from crate::p1::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// m1: `use super::..` in a `mod` a block declares is the source module.
mod m1 {
    pub const MAX: usize = 50;
    pub mod models {
        pub const MAX: usize = 5;
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = { mod m { use super::MAX as CAP; pub fn under(x: usize) -> bool { x < CAP && x < super::MAX } } m::under(*v) };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }

    pub mod routes {
        vespera::schema_type!(Dto from crate::m1::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// m2: a `mod` a block declares names its own constant, not the source module's.
mod m2 {
    pub mod models {
        pub const MAX: usize = 50;
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = { mod m { pub const MAX: usize = 5; pub fn under(x: usize) -> bool { x < MAX } } m::under(*v) };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }

    pub mod routes {
        vespera::schema_type!(Dto from crate::m2::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// m3: `use super::*;` in a `mod` a block declares.
mod m3 {
    pub mod models {
        pub const MAX: usize = 5;
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = { mod m { use super::*; pub fn under(x: usize) -> bool { x < MAX } } m::under(*v) };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }

    pub mod routes {
        vespera::schema_type!(Dto from crate::m3::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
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

        #[derive(serde::Deserialize, Clone, garde::Validate)]
        #[garde(context(Ctx as ctx))]
        pub struct Src {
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
        vespera::schema_type!(Dto from crate::x1::models::Src, ignore);
        vespera::schema_type!(Partial from crate::x1::models::Src, partial, ignore);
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
            let source: models::Src = serde_json::from_str(&body).unwrap();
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

// x2: names only one of two external globs supplies in the rules that take an
// expression and are no `custom(..)`: each is the value of its block of
// imports.
mod x2 {
    pub mod models {
        use std::env::consts::*;
        use std::f64::consts::*;

        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(contains(OS), prefix(OS), suffix(ARCH), length(max = OS.len() + ARCH.len() + 1))]
            pub s: String,
            #[garde(range(min = E, max = PI))]
            pub x: f64,
        }
    }

    pub mod routes {
        vespera::schema_type!(Dto from crate::x2::models::Src, ignore);
    }

    #[test]
    fn agrees() {
        use garde::Validate;
        use std::env::consts::{ARCH, OS};
        let mut seen = [false; 2];
        let texts = [
            format!("{OS}-{ARCH}"),
            format!("{OS}--{ARCH}"),
            format!("{ARCH}-{OS}"),
            String::new(),
        ];
        for (s, x) in texts.iter().flat_map(|s| [(s, 3.0), (s, 2.0), (s, 4.0)]) {
            let body = serde_json::json!({ "s": s, "x": x }).to_string();
            let source: models::Src = serde_json::from_str(&body).unwrap();
            let dto: routes::Dto = serde_json::from_str(&body).unwrap();
            seen[usize::from(source.validate().is_ok())] = true;
            assert_eq!(
                source.validate().is_ok(),
                dto.validate().is_ok(),
                "s = {s}, x = {x}: the DTO disagrees"
            );
        }
        assert_eq!(
            seen, [true; 2],
            "the probe inputs do not straddle the bounds"
        );
    }
}
