//! Differential oracle for the `#[garde(..)]` re-rooting walker
//! (`crates/vespera_macro/src/schema_macro/garde_paths.rs`), round 5 of the
//! cycle-2 audit. This file:
//! which identifier is a binding and which is an item: uppercase bindings,
//! names the module defines in another namespace, variants and constants that
//! reach the module through imports, re-exports and glob imports.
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

// a01: uppercase closure parameter, no module item.
mod a01 {
    pub mod models {
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|V: &usize, _: &()| -> garde::Result {
                let ok: bool = *V < 5;
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::a01::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// a02: uppercase let, no module item.
mod a02 {
    pub mod models {
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = { let N = *v; N < 5 };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::a02::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// a03: uppercase let named like a braced struct of the module.
mod a03 {
    pub mod models {
        pub struct Wire {
            pub a: usize,
        }
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = { let Wire = *v; Wire < 5 };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::a03::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// a04: uppercase let named like a fn of the module.
mod a04 {
    pub mod models {
        pub fn Limit() -> usize {
            5
        }
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = { let Limit = *v; Limit < 5 };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::a04::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// a05: uppercase let named like a type alias of the module.
mod a05 {
    pub mod models {
        pub type Alias = usize;
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = { let Alias = *v; Alias < 5 };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::a05::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// a06: uppercase arm binding named like an enum of the module.
mod a06 {
    pub mod models {
        pub enum Kind {
            A,
        }
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = match *v { Kind => Kind < 5 };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::a06::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// a07: lowercase braced struct and a binding of its name.
mod a07 {
    pub mod models {
        pub struct wire {
            pub a: usize,
        }
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = { let wire = wire { a: *v }; let w2 = wire { a: 1 }; wire.a + w2.a < 6 };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::a07::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// a08: block fn named like a tuple struct of the module.
mod a08 {
    pub mod models {
        pub struct Wire(pub usize);
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = { fn Wire(x: usize) -> usize { x + 1 } Wire(*v) < 6 };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::a08::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// a09: closure parameter named like a fn of the module.
mod a09 {
    pub mod models {
        pub fn limit() -> usize {
            5
        }
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|limit: &usize, _: &()| -> garde::Result {
                let ok: bool = *limit < 5;
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::a09::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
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
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = match ka(*v) { Low => true, High => false };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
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
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = match kind(*v) { Low => true, High => false };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::a11::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// a12: enum imported by name, then its variants by glob.
mod a12 {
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
        use super::kinds::{Kind, kind};
        use Kind::*;
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = match kind(*v) { Low => true, High => false };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::a12::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// a13: variants of a std enum glob-imported.
mod a13 {
    pub mod models {
        use std::cmp::Ordering::*;
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = match v.cmp(&5) { Less => true, Equal => false, Greater => false };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::a13::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// a14: block enum globbed in the block shadows the module glob.
mod a14 {
    pub mod models {
        pub enum Kind {
            Low,
            High,
        }
        use self::Kind::*;
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = { enum Loc { Low, High } use Loc::*; let l = if *v < 5 { Loc::Low } else { Loc::High }; match l { Low => true, High => false } };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::a14::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// a15: `Self::` constant in an expression and a pattern.
mod a15 {
    pub mod models {
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = *v < Self::MAX && !matches!(*v, Self::ZERO);
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
        impl Src {
            pub const MAX: usize = 5;
            pub const ZERO: usize = 0;
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::a15::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// a16: const of a nested module imported by name.
mod a16 {
    pub mod models {
        pub mod inner {
            pub const LIMIT: usize = 5;
        }
        use self::inner::LIMIT;
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = *v < LIMIT && !matches!(*v, LIMIT);
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::a16::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// a17: const of a nested module imported under another name.
mod a17 {
    pub mod models {
        pub mod inner {
            pub const LIMIT: usize = 5;
        }
        use self::inner::LIMIT as CAP;
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = *v <= CAP && !matches!(*v, CAP);
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::a17::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// a18: const through a glob of a glob.
mod a18 {
    pub mod models {
        pub mod a {
            pub use self::b::*;
            pub mod b {
                pub const LIM: usize = 5;
            }
        }
        use self::a::*;
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = *v <= LIM && !matches!(*v, LIM);
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::a18::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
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
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = *v < Limits::MAX && !matches!(*v, Limits::MAX) && *v < <Limits as HasMax>::TOP && !matches!(*v + 7, <Limits as HasMax>::TOP);
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::a19::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// a20: block item declared after its use.
mod a20 {
    pub mod models {
        pub fn helper(x: usize) -> usize {
            x + 100
        }
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = { let r = helper(*v); fn helper(x: usize) -> usize { x + 1 } r < 6 };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::a20::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// a21: inner block item shadows an outer block item.
mod a21 {
    pub mod models {
        pub const K: usize = 1;
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = { const K: usize = 9; let a = { const K: usize = 5; *v < K }; a && K == 9 };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::a21::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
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
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = match kind(*v) { Low => true, High(_) => false };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::a44::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// a69: uppercase binding in a module with one external glob.
mod a69 {
    pub mod models {
        use std::cmp::*;
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = { let N = max(*v, 1); N < 5 };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::a69::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// a70: uppercase binding named like a unit struct in a nested scope.
mod a70 {
    pub mod models {
        pub struct Unit;
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = { let Unit = Unit; let f = |x: usize| x < 5; f(*v) };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::a70::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// a73: lowercase const imported with use (documented: stays a binding).
mod a73 {
    pub mod models {
        pub mod inner {
            pub const lim: usize = 5;
        }
        use self::inner::lim;
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = match *v { lim => true, _ => false };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::a73::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// a74: closure in closure with uppercase const pattern parameter of the module (unit struct).
mod a74 {
    pub mod models {
        pub struct Unit;
        pub const MAX: usize = 5;
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = { let f = |Unit: Unit, x: usize| x < MAX; f(Unit, *v) };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::a74::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// a76: tuple-variant constructor as a function value through a glob.
mod a76 {
    pub mod models {
        pub enum Kind {
            Low,
            High(usize),
        }
        use self::Kind::*;
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = match Some(*v).map(High) { Some(High(x)) => x < 5, _ => false };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::a76::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// a77: unit struct as a value and a fn pointer.
mod a77 {
    pub mod models {
        pub struct Wire(pub usize);
        pub fn limit() -> usize {
            5
        }
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = { let f: fn(usize) -> Wire = Wire; let g: fn() -> usize = limit; f(*v).0 < g() };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::a77::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// a78: uppercase binding named like a trait / mod-level static-free name in a for loop.
mod a78 {
    pub mod models {
        pub trait Max {}
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = { let mut ok = false; for Max in [*v] { ok = Max < 5; } ok };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::a78::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// a79: while-let chain and let-else with consts.
mod a79 {
    pub mod models {
        pub const MAX: usize = 5;
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = { let Some(MAX) = Some(MAX) else { return Ok(()) }; let mut it = [*v].into_iter(); let mut ok = false; while let Some(x) = it.next() && x < MAX { ok = true; } ok };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::a79::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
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
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = match kind(*v) { Low => true, High => false };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::a81::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// a82: variants of a re-exported enum.
mod a82 {
    pub mod inner {
        pub enum Kind {
            Low,
            High,
        }
        pub fn kind(n: usize) -> Kind {
            if n < 5 { Kind::Low } else { Kind::High }
        }
    }
    pub mod reexp {
        pub use super::inner::Kind;
    }
    pub mod models {
        use super::inner::kind;
        use super::reexp::Kind::*;
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = match kind(*v) { Low => true, High => false };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::a82::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// a83: constructors and variants beside one external glob.
mod a83 {
    pub mod models {
        use std::cmp::*;
        pub struct Wire(pub usize);
        pub struct Unit;
        pub enum Kind {
            Low,
            High(usize),
        }
        use self::Kind::*;
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = { let _u = Unit; let k = if Wire(*v).0 < 5 { Low } else { High(max(*v, 1)) }; match k { Low => true, High(_) => false } };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::a83::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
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
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = !matches!(*v, lim) && *v <= lim;
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::a87::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}
