//! Differential oracle for the `#[garde(..)]` re-rooting walker
//! (`crates/vespera_macro/src/schema_macro/garde_paths.rs`), round 5 of the
//! cycle-2 audit. This file:
//! the items, `use`s and macros of a block, and the places a path sits that
//! the round-4 walk did not reach: format strings of assertion macros,
//! qualified paths, trait objects, array lengths, const generic arguments.
//!
//! The shape is `garde_reroot_oracle.rs`'s: a source module (`models`) with a
//! bounded `#[garde(custom(..))]` rule and a `schema_type!` DTO in another
//! module (`routes`). The DTO must compile, and on the same inputs its
//! validator must agree with the source struct's: rustc is the oracle for the
//! names, the source struct is the oracle for the meaning.

// Each case is a source shape the walker must read as written, lint or not
// (an uppercase binding, a lowercase type, a block that shadows a name).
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

// a22: block `use self::..`.
mod a22 {
    pub mod models {
        pub mod inner {
            pub const LIMIT: usize = 5;
        }
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = { use self::inner::LIMIT; *v < LIMIT };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::a22::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// a22b: block `use` of a module of the source module, and `super::`.
mod a22b {
    pub const TOP: usize = 5;
    pub mod models {
        pub mod inner {
            pub const LIMIT: usize = 5;
        }
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = { use inner::LIMIT as L; use super::TOP; *v < L && *v < TOP };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::a22b::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// a22c: block glob `use` of an enum of the source module.
mod a22c {
    pub mod models {
        pub enum Kind {
            Low,
            High,
        }
        pub fn kind(n: usize) -> Kind {
            if n < 5 { Kind::Low } else { Kind::High }
        }
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = { use self::Kind::*; match kind(*v) { Low => true, High => false } };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::a22c::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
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
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = { use Kind::{Low, High}; match kind(*v) { Low => true, High => false } };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::a22d::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// a23: block const as a range pattern bound.
mod a23 {
    pub mod models {
        pub const LIMIT: usize = 9;
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = { const LIMIT: usize = 4; matches!(*v, 0..=LIMIT) && match *v { 0..=LIMIT => true, _ => false } };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::a23::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// a24: block enum named like a module enum.
mod a24 {
    pub mod models {
        pub enum E {
            X,
        }
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = { enum E { A, B } let e = if *v < 5 { E::A } else { E::B }; match e { E::A => true, E::B => false } };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::a24::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// a26: block `macro_rules!`.
mod a26 {
    pub mod models {
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = { macro_rules! lim { () => { 5usize }; } *v < lim!() };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::a26::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// a27: `matches!` with an or-pattern, a guard and a trailing comma.
mod a27 {
    pub mod models {
        pub const MAX: usize = 5;
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = matches!(*v, 0 | 1 | MAX if MAX > 0,);
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::a27::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// a28: nested `matches!`.
mod a28 {
    pub mod models {
        pub const MAX: usize = 5;
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = matches!(matches!(*v, 0..=MAX), true);
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::a28::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// a29: pattern macros inside assertion macros.
mod a29 {
    pub mod models {
        pub const MAX: usize = 5;
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = { assert!(matches!(MAX, 5)); debug_assert_eq!(MAX, 5, "{MAX}"); debug_assert!(MAX == 5, "{}", MAX); *v < MAX };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::a29::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// a30: `if let` inside `vec![]`.
mod a30 {
    pub mod models {
        pub const MAX: usize = 5;
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = vec![if let Some(k) = Some(*v) { k < MAX } else { false }][0];
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::a30::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// a31: inline capture of a local named like a fn of the module.
mod a31 {
    pub mod models {
        pub fn limit() -> usize {
            5
        }
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = { let limit = *v; format!("{limit}").len() == 1 && limit < 5 };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::a31::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// a31b: inline capture of a module const.
mod a31b {
    pub mod models {
        pub const MAX: usize = 5;
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = format!("{MAX}{}", *v).len() == 2 && *v < MAX;
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::a31b::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// a32: inline capture in an assertion message.
mod a32 {
    pub mod models {
        pub const MAX: usize = 5;
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = { assert!(*v < 1000, "{MAX}"); assert_eq!(MAX, 5, "{MAX:>3}"); *v < MAX };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::a32::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// a32b: a string compared in an assertion is not a format string.
mod a32b {
    pub mod models {
        pub const MAX: usize = 5;
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = { assert_eq!("{MAX}", "{MAX}"); assert_ne!("{MAX}", "5"); *v < MAX };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::a32b::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// a32c: inline capture in `write!` and `unreachable!`.
mod a32c {
    pub mod models {
        pub const MAX: usize = 5;
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = { use std::fmt::Write; let mut s = String::new(); write!(s, "{MAX}").unwrap(); if s.len() != 1 { unreachable!("{MAX}") } *v < MAX };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::a32c::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// a33: turbofish in method position and qualified paths.
mod a33 {
    pub mod models {
        #[derive(Default)]
        pub struct Wire(pub usize);
        pub struct Inner(pub usize);
        impl From<Inner> for Wire {
            fn from(i: Inner) -> Self {
                Wire(i.0)
            }
        }
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = [Wire(*v)].into_iter().collect::<Vec<Wire>>().len() == 1 && <Wire as Default>::default().0 == 0 && <Wire as From<Inner>>::from(Inner(*v)).0 < 5;
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::a33::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// a34: `dyn Trait` and `impl Trait` of the module.
mod a34 {
    pub mod models {
        pub trait Check {
            fn ok(&self) -> bool;
        }
        pub struct Wire(pub usize);
        impl Check for Wire {
            fn ok(&self) -> bool {
                self.0 < 5
            }
        }
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = { fn run(c: impl Check) -> bool { c.ok() } let w = Wire(*v); let c: &dyn Check = &w; c.ok() && run(Wire(*v)) };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::a34::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// a35: closure return type, alias cast, array type with a const length.
mod a35 {
    pub mod models {
        pub const MAX: usize = 5;
        pub type Alias = u64;
        pub struct Wire(pub usize);
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = { let mk = |x: usize| -> Wire { Wire(x) }; let a: [usize; MAX] = [*v; MAX]; (mk(*v).0 as Alias) < 5 && a.len() == MAX };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::a35::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// a36: non-expression macros.
mod a36 {
    pub mod models {
        pub const MAX: usize = 5;
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = concat!("a", stringify!(MAX)).len() == 4 && (cfg!(debug_assertions) || true) && line!() > 0 && env!("CARGO_PKG_NAME").len() > 0 && module_path!().len() > 0 && *v < MAX;
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::a36::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// a38: raw identifiers.
mod a38 {
    pub mod models {
        pub const MAX: usize = 5;
        pub fn r#type() -> usize {
            5
        }
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = *v < r#type() && !matches!(*v, r#MAX) && r#MAX == 5;
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::a38::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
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
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = { let _ = (); *v < crate::a39::TOP && *v < super::TOP && inner::up() == 5 && ::std::cmp::max(*v, 1) < 5 && std::cmp::min(*v, 1) < 2 && self::inner::IN == 5 && super::deep::models2::X == 1 };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::a39::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// a40: generic parameter of a block fn named like a module type.
mod a40 {
    pub mod models {
        pub struct T(pub usize);
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = { fn id<T: Copy>(x: T) -> T { let y: T = x; y } id(*v) < 5 && T(1).0 == 1 };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::a40::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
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
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(self::checks::lt5), custom(lt(MAX)))]
            pub n: usize,
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::a42::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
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
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = *v < Buf::<MAX>::n() && *v < Buf::<{ MAX }>::n();
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::a43::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}
