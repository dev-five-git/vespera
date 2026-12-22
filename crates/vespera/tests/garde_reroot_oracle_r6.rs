//! Differential oracle for the `#[garde(..)]` re-rooting walker
//! (`crates/vespera_macro/src/schema_macro/garde_paths.rs`), round 6 of the
//! cycle-2 audit: what the round-5 walker read wrong. A variant beside a type
//! of its name, a glob import in a block, re-exports and glob imports the
//! walker could not follow, and the imports written around a rule.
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

// c1: a unit variant named like a braced struct of the module, own-enum glob.
mod c1 {
    pub mod models {
        pub struct User {
            pub a: usize,
        }
        pub enum Kind {
            User,
            Admin,
        }
        use self::Kind::*;
        pub fn kind(n: usize) -> Kind {
            if n < 5 { Admin } else { User }
        }
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = match kind(*v) { User => false, Admin => true };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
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

// c3: a block glob of a child module shadows the module's own constant.
mod c3 {
    pub mod models {
        pub const MAX: usize = 50;
        pub mod inner {
            pub const MAX: usize = 5;
        }
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = { use self::inner::*; *v < MAX };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::c3::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// c3b: a block glob of another crate's module shadows the module's constant.
mod c3b {
    pub mod models {
        pub const MIN: usize = 5;
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = { use std::usize::*; *v > MIN };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::c3b::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// c5: variants of an enum re-exported through five modules.
mod c5 {
    pub mod h1 {
        pub use super::h2::Hk;
    }
    pub mod h2 {
        pub use super::h3::Hk;
    }
    pub mod h3 {
        pub use super::h4::Hk;
    }
    pub mod h4 {
        pub use super::h5::Hk;
    }
    pub mod h5 {
        pub use super::h6::Hk;
    }
    pub mod h6 {
        pub enum Hk {
            Ha,
            Hb,
        }
    }
    pub mod models {
        use super::h1::Hk::*;
        pub fn hk(n: usize) -> super::h6::Hk {
            if n < 5 { Hb } else { Ha }
        }
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = match hk(*v) { Ha => false, Hb => true };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::c5::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// c6: variants of another crate's enum the crate re-exports.
mod c6 {
    pub mod kinds {
        pub use std::cmp::Ordering;
    }
    pub mod models {
        use super::kinds::Ordering::*;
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
        vespera::schema_type!(Dto from crate::c6::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// c7: a lowercase constant a macro generates, imported by name.
mod c7 {
    macro_rules! mk {
        () => {
            pub const lim: usize = 5;
        };
    }
    pub mod generated {
        mk!();
    }
    pub mod models {
        use super::generated::lim;
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = matches!(*v, lim);
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::c7::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// c11: two external globs that export the same names beside the enum's.
mod c11 {
    pub mod models {
        use std::cmp::Ordering::*;
        use std::fmt::*;
        use std::io::*;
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
        vespera::schema_type!(Dto from crate::c11::models::Src, ignore);
    }
    pub mod other {
        pub mod deep {
            vespera::schema_type!(Dto from crate::c11::models::Src, ignore);
        }
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
        super::agree::<models::Src, other::deep::Dto>();
    }
}

// c13: move, `?`, an early return and a label inside the imported globs.
mod c13 {
    pub mod models {
        use std::cmp::Ordering::*;
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(move |&v: &usize, _: &()| -> garde::Result {
                let w: usize = Some(v).ok_or_else(|| garde::Error::new("none"))?;
                'outer: loop {
                    match w.cmp(&5) { Less => break 'outer, _ => return Err(garde::Error::new("e")) }
                }
                Ok(())
            }))]
            pub n: usize,
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::c13::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// c16: format strings: the second argument of `write!`, a width capture.
mod c16 {
    pub mod models {
        pub const MAX: usize = 5;
        pub const WIDTH: usize = 5;
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = { use std::fmt::Write; let mut s = String::new(); write!(s, "{MAX}{:>WIDTH$}{0}", 1).unwrap(); *v < s.len() - 2 && format!("{MAX}", MAX = 1) == "1" && format_args!("{MAX}").to_string() == "5" };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::c16::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// c17: one name in two namespaces: a fn beside a module, a fn beside a struct.
mod c17 {
    pub mod models {
        pub fn max() -> usize {
            5
        }
        pub mod max {
            pub const TOP: usize = 5;
        }
        pub struct Wire {
            pub a: usize,
        }
        pub fn Wire(a: usize) -> Wire {
            Wire { a }
        }
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = { let Wire { a } = Wire(*v); let max = max() + max::TOP - 5; a < max };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::c17::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// c18: an import by name beats a glob that exports the same name.
mod c18 {
    pub mod a {
        pub const X: usize = 5;
    }
    pub mod b {
        pub const X: usize = 50;
        pub const Y: usize = 1;
    }
    pub mod models {
        use super::a::X;
        use super::b::*;
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = match *v { X => false, n => n < X && Y == 1 };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::c18::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// c21: an inline prelude module globbed, itself globbing an inline module.
mod c21 {
    pub mod prelude {
        pub mod consts {
            pub const MAX: usize = 5;
            pub enum Side {
                Left,
                Right,
            }
        }
        pub use self::consts::Side::*;
        pub use self::consts::*;
    }
    pub mod models {
        use super::prelude::*;
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = match if *v < MAX { Left } else { Right } { Left => true, Right => false };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::c21::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// c22: item-scoped generics: a GAT, a where clause, a higher-ranked bound.
mod c22 {
    pub mod models {
        pub const MAX: usize = 5;
        pub trait Cap {
            fn cap(&self) -> usize;
        }
        pub struct W(pub usize);
        impl AsRef<usize> for W {
            fn as_ref(&self) -> &usize {
                &self.0
            }
        }
        impl Cap for W {
            fn cap(&self) -> usize {
                MAX
            }
        }
        impl Cap for usize {
            fn cap(&self) -> usize {
                MAX
            }
        }
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = {
                    trait Lend { type Out<'x>; fn lend<'x>(&'x self) -> &'x usize; }
                    struct Holder<T>(T);
                    impl<T: Cap> Lend for Holder<T> where T: AsRef<usize> { type Out<'x> = &'x usize; fn lend<'x>(&'x self) -> &'x usize { self.0.as_ref() } }
                    fn apply<F>(f: F, x: &usize) -> usize where F: for<'z> Fn(&'z usize) -> &'z usize { *f(x) }
                    fn top<const MAX: usize, C: Cap>(c: &C) -> usize { c.cap() + MAX }
                    apply(|x| x, v) < top::<0, usize>(Holder(W(MAX)).lend())
                };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::c22::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// c2: a tuple variant named like a braced struct of the module, own-enum glob.
mod c2 {
    pub mod models {
        use self::Shape::*;
        pub struct Circle {
            pub r: usize,
        }
        pub enum Shape {
            Circle(Circle),
            Dot,
        }
        pub fn shape(n: usize) -> Shape {
            if n < 5 { Dot } else { Circle(Circle { r: n }) }
        }
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = match shape(*v) { Circle(c) => c.r > 100, Dot => true };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::c2::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// c4: a block in a closure parameter's type beside the imported globs.
mod c4 {
    pub mod models {
        use std::cmp::Ordering::*;

        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|v: &<[usize; { let x = 1; x }] as IntoIterator>::Item, _: &()| -> garde::Result {
                let ok: bool = match v.cmp(&5) { Less => true, _ => false };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::c4::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// c8: an external glob under a `#[cfg]` the macro cannot decide.
mod c8 {
    pub mod models {
        use std::cmp::Ordering::*;
        #[cfg(target_os = "none")]
        use std::no_such_module::*;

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
        vespera::schema_type!(Dto from crate::c8::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// c16b: whitespace after a captured name in a format string.
mod c16b {
    pub mod models {
        pub const MAX: usize = 5;
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = *v < format!("{MAX }").parse::<usize>().unwrap();
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::c16b::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// d3: a glob import shadows the prelude: `Result` is `std::fmt::Result`.
mod d3 {
    pub mod models {
        use std::cmp::Ordering::*;
        use std::fmt::*;

        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = { fn show(x: &usize, out: &mut String) -> Result { write!(out, "{x}") } let mut s = String::new(); show(v, &mut s).is_ok() && s.len() < 2 && *v < 5 };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }

    pub mod routes {
        vespera::schema_type!(Dto from crate::d3::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// d4: an uppercase binding named like an imported type of another crate.
mod d4 {
    pub mod models {
        use std::cmp::Ordering;
        pub fn side(n: usize) -> Ordering {
            n.cmp(&5)
        }
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = { let Ordering = *v; Ordering < 5 && side(Ordering) == Ordering::Less };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }

    pub mod routes {
        vespera::schema_type!(Dto from crate::d4::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// d9: a constant imported by name beats the variant a glob import names.
mod d9 {
    pub mod models {
        use self::Kind::*;
        use self::consts::Low;
        pub enum Kind {
            Low,
            High,
        }
        pub mod consts {
            pub const Low: usize = 5;
        }
        pub fn kind() -> Kind {
            High
        }
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = match *v { Low => false, n => n < Low && matches!(kind(), High) };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }

    pub mod routes {
        vespera::schema_type!(Dto from crate::d9::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// d10: variants through glob imports that import each other.
mod d10 {
    pub mod a {
        pub use super::b::*;
    }
    pub mod b {
        pub use super::a::*;
        pub enum E {
            X,
            Y,
        }
        pub use self::E::*;
    }
    pub mod models {
        use super::a::*;
        pub fn pick(n: usize) -> super::b::E {
            if n < 5 {
                super::b::E::X
            } else {
                super::b::E::Y
            }
        }
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = match pick(*v) { X => true, Y => false };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }

    pub mod routes {
        vespera::schema_type!(Dto from crate::d10::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// d19: format strings of `assert!`, `assert_eq!`, `todo!`, `panic!`; escapes and a raw string.
mod d19 {
    pub mod models {
        pub const MAX: usize = 5;
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = { assert_eq!(1, 1, "{MAX}"); assert!(MAX == 5, "{MAX}"); if false { todo!("{MAX}") } if false { panic!("{MAX:?}") } format!("{{MAX}}") == "{MAX}" && format!(r#"{MAX}"#) == "5" && format!("{0}{MAX}", 1) == "15" && *v < MAX };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }

    pub mod routes {
        vespera::schema_type!(Dto from crate::d19::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// d27: a type only one of two external globs names, in a closure.
mod d27 {
    pub mod models {
        use std::cmp::*;
        use std::fmt::*;

        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = { let o: Ordering = v.cmp(&5); o == Ordering::Less };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }

    pub mod routes {
        vespera::schema_type!(Dto from crate::d27::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// d22: the imports around a rule raise no lint where the DTO denies them, and
// carry no `allow` where it forbids the lint (E0453). `deny(warnings)` alone
// could not see either: this file allows `unused_imports`, which `warnings`
// then no longer covers.
mod d22 {
    pub mod models {
        use std::cmp::Ordering::*;

        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = match v.cmp(&5) { Less => true, _ => false };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }
    #[forbid(unused_imports)]
    #[deny(warnings, clippy::all)]
    pub mod routes {
        vespera::schema_type!(Dto from crate::d22::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// d21: one rule text in two source modules that name different constants.
mod d21 {
    pub mod low {
        pub const MAX: usize = 5;
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                if *v < MAX { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }
    pub mod high {
        pub const MAX: usize = 50;
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                if *v < MAX { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }
    pub mod routes {
        vespera::schema_type!(Low from crate::d21::low::Src, ignore);
        vespera::schema_type!(High from crate::d21::high::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<low::Src, routes::Low>();
        super::agree::<high::Src, routes::High>();
    }
}
