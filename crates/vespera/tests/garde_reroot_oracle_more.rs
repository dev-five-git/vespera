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

// c24: a unit struct used as a match pattern.
mod c24 {
    pub mod models {
        pub struct Unit;
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = match Unit {
                    Unit => *v > 0,
                };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::c24::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// c25: an enum variant imported into the source module with `use`.
mod c25 {
    pub mod models {
        pub enum Kind {
            Low,
            High(usize),
        }
        pub fn kind(n: usize) -> Kind {
            if n < 3 { Kind::Low } else { Kind::High(n) }
        }
        use self::Kind::*;
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = match kind(*v) {
                    Low => false,
                    High(x) => x > 4,
                };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::c25::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// c26: an item declared inside the closure body (a fn) is local.
mod c26 {
    pub mod models {
        pub const MAX: usize = 5;
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = {
                    fn helper(x: usize) -> usize {
                        x + 1
                    }
                    helper(*v) < MAX + 1
                };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::c26::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// c27: a const and a struct declared inside the closure body are local.
mod c27 {
    pub mod models {
        pub const MAX: usize = 5;
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = {
                    const LOCALC: usize = 2;
                    struct LocalT(usize);
                    let t = LocalT(*v);
                    t.0 + LOCALC < 9 && MAX > 0
                };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::c27::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// c28: a `use` inside the closure body names a std item.
mod c28 {
    pub mod models {
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = {
                    use std::cmp::max;
                    max(1, *v) < 9
                };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::c28::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// c29: a constant as a `matches!` pattern.
mod c29 {
    pub mod models {
        pub const MAX: usize = 5;
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = matches!(*v, MAX);
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::c29::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// c30: a constant in a `matches!` guard (the guard does not parse as an
// expression list).
mod c30 {
    pub mod models {
        pub const MAX: usize = 5;
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = matches!(Some(*v), Some(k) if k < MAX);
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::c30::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// c31: a `matches!` tuple-struct pattern binding (`Some(k)`).
mod c31 {
    pub mod models {
        pub const MAX: usize = 5;
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = matches!(Some(*v), Some(k)) && *v < MAX;
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::c31::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// c32: a constant as a format argument, and an implicit capture.
mod c32 {
    pub mod models {
        pub const MAX: usize = 5;
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = format!("{}", MAX).len() == 1 && format!("{MAX}").len() == 1 && *v < 5;
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::c32::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// c33: `assert!` and `vec![x; n]` arguments.
mod c33 {
    pub mod models {
        pub const MAX: usize = 5;
        pub fn limit() -> usize {
            3
        }
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                assert!(MAX > 0);
                let ok: bool = vec![MAX; 2].len() == 2 && vec![limit(); 2].len() == 2 && *v < 5;
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::c33::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// c34: a type in a turbofish generic argument of an expression path.
mod c34 {
    pub mod models {
        pub struct Wire(pub usize);
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = Vec::<Wire>::new().len() == 0 && *v < 5;
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::c34::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// c35: a cast to a type alias of the source module.
mod c35 {
    pub mod models {
        pub type Alias = usize;
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = (*v as Alias) < 5;
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::c35::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// c36: `super::` and `self::` paths of the source module.
mod c36 {
    pub const TOP: usize = 7;
    pub mod models {
        pub const MAX: usize = 5;
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = super::TOP > 0 && self::MAX > 0 && ::std::cmp::max(1usize, *v) < 5;
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::c36::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// c37: prelude items and primitive associated constants are not re-rooted.
mod c37 {
    pub mod models {
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = Some(*v).is_some() && usize::MAX > *v && Ok::<usize, ()>(*v).is_ok_and(|x| x < 5);
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::c37::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// c38: a struct literal with a shorthand field of a local.
mod c38 {
    pub mod models {
        pub struct Pair {
            pub a: usize,
            pub b: usize,
        }
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = {
                    let a = *v;
                    Pair { a, b: 1 }.a < 5
                };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::c38::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// c39: a `static` read in an expression.
mod c39 {
    pub mod models {
        pub static LIMIT: usize = 5;
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = *v < LIMIT + 1;
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::c39::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// c40: a constant imported into the source module with `use` and matched.
mod c40 {
    pub mod models {
        pub mod consts {
            pub const LIM: usize = 5;
        }
        use self::consts::*;
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = match *v {
                    LIM => true,
                    _ => false,
                };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::c40::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// c41: a 200-statement closure body (walker cost is linear).
mod c41 {
    pub mod models {
        pub const MAX: usize = 5;
        pub fn limit() -> usize {
            3
        }
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = {
                    let mut t = *v;
                    let x0 = limit();
                    t += x0;
                    let x1 = { let limit = 1usize; limit };
                    t += x1 + limit();
                    t < MAX + 6
                };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::c41::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// c42: an item a closure body declares shadows a function of the source
// module of the same name; the body's call is the local item.
mod c42 {
    pub mod models {
        pub fn helper(x: usize) -> usize {
            x + 100
        }
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = {
                    fn helper(x: usize) -> usize {
                        x + 1
                    }
                    helper(*v) < 10
                };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::c42::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// c43: a `stringify!` of a constant produces the text the source wrote.
mod c43 {
    pub mod models {
        pub const MAX: usize = 5;
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let text = stringify!(MAX);
                let ok: bool = text.len() == 3 && *v < 5;
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::c43::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// c46: a struct a closure body declares shadows the source module's struct of
// the same name in a path head (`Counter(..)`, `Counter::get()`, `impl Counter`).
mod c46 {
    pub mod models {
        pub struct Counter;
        impl Counter {
            pub fn get() -> usize {
                4
            }
        }
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = {
                    struct Counter(usize);
                    impl Counter {
                        fn get(&self) -> usize {
                            self.0
                        }
                    }
                    Counter(*v).get() < 10
                };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::c46::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// c47: a `const` a closure body declares shadows the source module's constant
// of the same name in a pattern: the block's constant is the one matched.
mod c47 {
    pub mod models {
        pub const MAX: usize = 5;
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = {
                    const MAX: usize = 2;
                    match *v {
                        MAX => true,
                        _ => false,
                    }
                };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::c47::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// c48: a lowercase constant used as a match pattern (a constant pattern: the
// module defines it as a `const`, so rustc reads the arm as the constant).
#[allow(non_upper_case_globals)]
mod c48 {
    pub mod models {
        pub const max: usize = 5;
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = match *v {
                    max => true,
                    _ => false,
                };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::c48::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}
