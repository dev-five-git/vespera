//! Differential oracle for the `#[garde(..)]` re-rooting walker
//! (`crates/vespera_macro/src/schema_macro/garde_paths.rs`).
//!
//! Every case `cNN` is a source module (`models`) with a bounded
//! `#[garde(custom(|v, _| { .. }))]` rule and a `schema_type!` DTO in another
//! module (`routes`). The DTO must compile, and on the same inputs its
//! validator must agree with the source struct's validator: rustc is the
//! oracle for the names, the source struct is the oracle for the meaning.

// Each case is a source shape the walker must read as written: the lints below
// would rewrite the shape (`match x { .. }` for `if let`, `for` for a `while
// let`) and so change what is under test.
#![allow(
    unused_unsafe,
    unused_variables,
    unused_must_use,
    dead_code,
    irrefutable_let_patterns,
    clippy::assertions_on_constants,
    clippy::ignored_unit_patterns,
    clippy::let_and_return,
    clippy::len_zero,
    clippy::match_like_matches_macro,
    clippy::match_single_binding,
    clippy::no_effect_underscore_binding,
    clippy::option_if_let_else,
    clippy::toplevel_ref_arg,
    clippy::uninlined_format_args,
    clippy::while_let_on_iterator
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

// c01: a `let` ends with its block; a use after the block is a path again.
mod c01 {
    pub mod models {
        pub const MAX: usize = 5;
        pub fn limit() -> usize {
            3
        }
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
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
        vespera::schema_type!(Dto from crate::c01::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// c02: a `let` initialiser sees the outer name.
mod c02 {
    pub mod models {
        pub const MAX: usize = 5;
        pub fn limit() -> usize {
            3
        }
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = { let limit = limit() + *v; limit > 3 };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::c02::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// c03: a name used before a `let` of the same name in the same block.
mod c03 {
    pub mod models {
        pub const MAX: usize = 5;
        pub fn limit() -> usize {
            3
        }
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = {
                    let before = limit();
                    let limit = 4usize;
                    before > 0 && limit > *v
                };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::c03::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// c04: `let .. else`.
mod c04 {
    pub mod models {
        pub const MAX: usize = 5;
        pub fn limit() -> usize {
            3
        }
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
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
        vespera::schema_type!(Dto from crate::c04::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// c05: match arms bind per arm.
mod c05 {
    pub mod models {
        pub const MAX: usize = 5;
        pub fn limit() -> usize {
            3
        }
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = match *v {
                    0 => limit() > 0,
                    limit => limit > 2 && MAX > 0,
                };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::c05::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// c06: a match guard sees its arm's binding; the other arm does not.
mod c06 {
    pub mod models {
        pub const MAX: usize = 5;
        pub fn limit() -> usize {
            3
        }
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = match *v {
                    limit if limit > MAX => false,
                    _ => limit() > 0,
                };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::c06::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// c07: or-patterns bind the same names in every alternative.
mod c07 {
    pub mod models {
        pub const MAX: usize = 5;
        pub fn limit() -> usize {
            3
        }
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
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
        vespera::schema_type!(Dto from crate::c07::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// c08: nested matches.
mod c08 {
    pub mod models {
        pub const MAX: usize = 5;
        pub fn limit() -> usize {
            3
        }
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = match *v {
                    x => match x {
                        0 => limit() > 0,
                        _ => limit() + x < MAX + 2,
                    },
                };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::c08::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// c09: `if let .. else if let .. else`.
mod c09 {
    pub mod models {
        pub const MAX: usize = 5;
        pub fn limit() -> usize {
            3
        }
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = if let Some(limit) = None::<usize> {
                    limit > 0
                } else if let Some(k) = Some(*v) {
                    k < MAX && limit() > 0
                } else {
                    limit() > 1
                };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::c09::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// c10: let chains (edition 2024).
mod c10 {
    pub mod models {
        pub const MAX: usize = 5;
        pub fn limit() -> usize {
            3
        }
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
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
        vespera::schema_type!(Dto from crate::c10::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// c11: `while let` binds in its body; the name after the loop is a path.
mod c11 {
    pub mod models {
        pub const MAX: usize = 5;
        pub fn limit() -> usize {
            3
        }
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = {
                    let mut it = [1usize, 2].into_iter();
                    let mut t = *v;
                    while let Some(limit) = it.next() {
                        t += limit;
                    }
                    t < 9 && limit() > 0
                };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::c11::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// c12: the iterated expression of `for` is outside the loop pattern's scope.
mod c12 {
    pub mod models {
        pub const MAX: usize = 5;
        pub fn limit() -> usize {
            3
        }
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = {
                    let mut t = 0usize;
                    for limit in [limit(), *v] {
                        t += limit;
                    }
                    t < 9
                };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::c12::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// c13: a closure parameter shadows a function of the module inside its body.
mod c13 {
    pub mod models {
        pub const MAX: usize = 5;
        pub fn limit() -> usize {
            3
        }
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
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
        vespera::schema_type!(Dto from crate::c13::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// c14: nested closures, each with its own parameters.
mod c14 {
    pub mod models {
        pub const MAX: usize = 5;
        pub fn limit() -> usize {
            3
        }
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = {
                    let g = |a: usize| {
                        let h = |limit: usize| limit + a;
                        h(1) + limit()
                    };
                    g(*v) < 9 && MAX > 0
                };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::c14::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// c15: labeled block and labeled loop.
mod c15 {
    pub mod models {
        pub const MAX: usize = 5;
        pub fn limit() -> usize {
            3
        }
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = {
                    let r = 'blk: {
                        if *v > MAX {
                            break 'blk false;
                        }
                        limit() > 0
                    };
                    let mut i = 0usize;
                    'outer: loop {
                        i += 1;
                        if i > limit() {
                            break 'outer;
                        }
                    }
                    r && i > 0
                };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::c15::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// c16: const, async (not run) and unsafe blocks.
mod c16 {
    pub mod models {
        pub const MAX: usize = 5;
        pub fn limit() -> usize {
            3
        }
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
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
        vespera::schema_type!(Dto from crate::c16::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// c17: struct literal and struct pattern (the path is a type; the fields and
// the shorthand binding are not paths).
mod c17 {
    pub mod models {
        pub const MAX: usize = 5;
        pub fn limit() -> usize {
            3
        }
        pub struct Pair {
            pub a: usize,
            pub b: usize,
        }
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = {
                    let Pair { a, b: other } = Pair { a: *v, b: 2 };
                    a < MAX && other > 0 && limit() > 0
                };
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

// c18 (gated: the tuple-struct constructor `Wire(*v)` is not re-rooted): tuple-struct patterns (`Wire(w)`, `Some(Wire(w))`).
mod c18 {
    pub mod models {
        pub const MAX: usize = 5;
        pub fn limit() -> usize {
            3
        }
        pub struct Wire(pub usize);
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = {
                    let r = if let Wire(w) = Wire(*v) { w < MAX } else { false };
                    let s = if let Some(Wire(w)) = Some(Wire(*v)) { w > 0 } else { true };
                    r && s && limit() > 0
                };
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

// c19: `mut` and `ref` bindings shadow a function.
mod c19 {
    pub mod models {
        pub const MAX: usize = 5;
        pub fn limit() -> usize {
            3
        }
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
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
        vespera::schema_type!(Dto from crate::c19::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// c20: slice patterns.
mod c20 {
    pub mod models {
        pub const MAX: usize = 5;
        pub fn limit() -> usize {
            3
        }
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = match [*v, 2usize].as_slice() {
                    [first, rest @ ..] => *first < MAX && rest.len() == 1 && limit() > 0,
                    [] => false,
                };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::c20::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// c21: a range pattern with a constant bound.
mod c21 {
    pub mod models {
        pub const MAX: usize = 5;
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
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
        vespera::schema_type!(Dto from crate::c21::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// c22: `x @ CONST`.
mod c22 {
    pub mod models {
        pub const MAX: usize = 5;
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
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
        vespera::schema_type!(Dto from crate::c22::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// c23: a constant used as a match pattern (no binding of that name).
mod c23 {
    pub mod models {
        pub const MAX: usize = 5;
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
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
        vespera::schema_type!(Dto from crate::c23::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}
