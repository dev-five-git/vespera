//! Differential oracle for the `#[garde(..)]` re-rooting walker
//! (`crates/vespera_macro/src/schema_macro/garde_paths.rs`), round 5 of the
//! cycle-2 audit. This file:
//! the scope of a name: a binding is a value (the module of its name is still
//! the source module's), generic and method parameters belong to their item,
//! and the external glob imports of the source module are imported where an
//! identifier only they can name is matched.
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

// a13b: variants of a std enum glob-imported beside another external glob.
mod a13b {
    pub mod models {
        use std::cmp::Ordering::*;
        use std::fmt::*;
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
        vespera::schema_type!(Dto from crate::a13b::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// a52: a binding named like a module of the source module.
mod a52 {
    pub mod models {
        pub mod checks {
            pub fn five() -> usize {
                5
            }
        }
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = { let checks = checks::five(); *v < checks && checks::five() == 5 };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::a52::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// a57: block impl: method parameters and `Self`.
mod a57 {
    pub mod models {
        pub fn limit() -> usize {
            100
        }
        pub const MAX: usize = 5;
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = { struct Loc(usize); impl Loc { fn new(x: usize) -> Self { Loc(x) } fn lt(&self, limit: usize) -> bool { self.0 < limit && MAX > 0 } } Loc::new(*v).lt(5) };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::a57::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// a57b: block impl method parameter named like a module fn.
mod a57b {
    pub mod models {
        pub fn limit() -> usize {
            100
        }
        pub const MAX: usize = 5;
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = { struct Loc(usize); impl Loc { fn lt(&self, limit: usize) -> bool { self.0 < limit && MAX > 0 } } Loc(*v).lt(5) };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::a57b::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// a57c: block trait default method parameter named like a module fn.
mod a57c {
    pub mod models {
        pub fn limit() -> usize {
            100
        }
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = { trait Lt { fn lt5(&self, limit: usize) -> bool { limit < 5 } } impl Lt for usize {} v.lt5(*v) };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::a57c::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// a61: let with a type annotation; struct-variant pattern through a glob.
mod a61 {
    pub mod models {
        pub struct Wire(pub usize);
        pub enum Kind {
            Low,
            High { x: usize },
        }
        use self::Kind::*;
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = { let w: Wire = Wire(*v); let k = if w.0 < 5 { Low } else { High { x: w.0 } }; match k { Low => true, High { x } => x > 100 } };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::a61::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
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
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = { let x: <Wire as HasOut>::Out = *v; let z = std::mem::size_of::<[u8; MAX]>(); x < z };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::a71::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// a72: struct literal of a generic struct, static in a pattern-free use.
mod a72 {
    pub mod models {
        pub static LIM: usize = 5;
        pub struct Pair<T> {
            pub a: T,
        }
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = Pair::<usize> { a: *v }.a < LIM;
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::a72::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// a75: label, break value, loop.
mod a75 {
    pub mod models {
        pub const MAX: usize = 5;
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = 'a: { for i in 0..MAX { if i == *v { break 'a true; } } false };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::a75::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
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
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = W::new(*v).0 < 5;
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::a80::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// a84: a glob import never shadows a closure parameter.
mod a84 {
    pub mod models {
        use std::cmp::Ordering::*;
        use std::cmp::*;
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|max: &usize, _: &()| -> garde::Result {
                let ok: bool = match max.cmp(&5) { Less => true, Equal => false, Greater => false };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::a84::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// a85: an uppercase pattern outside a closure, with external globs.
mod a85 {
    pub mod models {
        use std::cmp::Ordering::*;
        use std::fmt::*;
        pub fn lt(max: usize) -> impl FnOnce(&usize, &()) -> garde::Result {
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
            #[garde(custom(lt(match 5usize.cmp(&5) { Less => 0, Equal => 5, Greater => 9 })))]
            pub n: usize,
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::a85::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// a86: a mut closure parameter beside the imported globs.
mod a86 {
    pub mod models {
        use std::cmp::Ordering::*;
        use std::fmt::*;
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|mut v: &usize, _: &()| -> garde::Result { if false { v = &0; } match v.cmp(&5) { Less => Ok(()), Equal | Greater => Err(garde::Error::new("e")) } }))]
            pub n: usize,
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::a86::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// a88: trait bound and where clause of a block fn; attribute and visibility on block items.
mod a88 {
    pub mod models {
        pub trait Check {
            fn ok(&self) -> bool;
        }
        impl Check for usize {
            fn ok(&self) -> bool {
                *self < 5
            }
        }
        pub mod allow {}
        pub mod inline {}
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = { #[inline] pub(super) fn run<C>(c: &C) -> bool where C: Check { c.ok() } #[allow(dead_code)] pub(crate) struct Loc; run(v) };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::a88::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// b01: a block `use` of a single name, renamed and not.
mod b01 {
    pub mod models {
        pub fn limit() -> usize {
            5
        }
        pub struct Wire(pub usize);
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = { use limit as cap; use Wire; *v < cap() && Wire(1).0 == 1 };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::b01::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// b02: a unit struct in an `if let`.
mod b02 {
    pub mod models {
        pub struct Unit;
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = if let Unit = Unit { *v < 5 } else { false };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::b02::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// b03: an imported tuple struct of another crate as a pattern.
mod b03 {
    pub mod models {
        use std::num::Wrapping;
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = { let Wrapping(x) = Wrapping(*v); x < 5 };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::b03::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// b04: an imported constant of another crate as a pattern.
mod b04 {
    pub mod models {
        use std::u8::MAX as TOP;
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = !matches!((*v as u8).wrapping_add(250), TOP) && TOP == 255;
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::b04::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// b05: a binding named like an imported function of another crate.
mod b05 {
    pub mod models {
        use std::cmp::max;
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = { let m = max(*v, 1); match m { max => max < 5 } };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::b05::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// b06: a block impl of a module trait for a block struct.
mod b06 {
    pub mod models {
        pub trait Check {
            fn ok(&self) -> bool;
        }
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = { struct Loc(usize); impl Check for Loc { fn ok(&self) -> bool { self.0 < 5 } } <Loc as Check>::ok(&Loc(*v)) && Check::ok(&Loc(1)) };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::b06::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// b07: constants nested in reference, tuple, slice, struct and or patterns.
mod b07 {
    pub mod models {
        pub const MAX: usize = 5;
        pub struct Pair {
            pub a: usize,
            pub b: usize,
        }
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = !matches!(v, &MAX) && !matches!((*v, 1), (MAX, _)) && !matches!([*v, 1], [MAX, ..]) && !matches!(Pair { a: *v, b: 1 }, Pair { a: MAX, b }) && !matches!(*v, x @ (MAX | 6)) && *v <= MAX;
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::b07::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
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
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = { fn top<T: HasMax>(_: &T) -> usize { T::MAX } let _ = T; *v < top(v) };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::b08::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// b09: turbofish on a function path and a constructor argument.
mod b09 {
    pub mod models {
        pub const MAX: usize = 5;
        pub struct Wire(pub usize);
        pub fn id<W>(w: W) -> W {
            w
        }
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = id::<Wire>(Wire(*v)).0 < MAX && Vec::<Wire>::with_capacity(MAX).is_empty();
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::b09::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// b10: a const generic parameter of a block fn named like a module const.
mod b10 {
    pub mod models {
        pub const N: usize = 9;
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = { fn top<const N: usize>() -> usize { let a = [0u8; N]; a.len() + N - N } *v < top::<5>() && N == 9 };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::b10::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// b11: uppercase binding and a std variant in one closure.
mod b11 {
    pub mod models {
        use std::cmp::Ordering::*;
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = { let N = 5usize; match v.cmp(&N) { Less => true, _ => false } };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::b11::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// b12: reference parameter pattern beside imported globs.
mod b12 {
    pub mod models {
        use std::cmp::Ordering::*;
        use std::fmt::*;
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|&n: &usize, _: &()| -> garde::Result { match n.cmp(&5) { Less => Ok(()), Equal | Greater => Err(garde::Error::new("e")) } }))]
            pub n: usize,
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::b12::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// b13: shorthand fields that name a constant of the module.
mod b13 {
    pub mod models {
        pub const MAX: usize = 5;
        pub struct Lim {
            pub MAX: usize,
        }
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = { let l = Lim { MAX }; match (Lim { MAX: *v }) { Lim { MAX } => false, Lim { MAX: other } => other < l.MAX } };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::b13::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}
