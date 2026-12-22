//! Differential oracle for the `#[garde(..)]` re-rooting walker
//! (`crates/vespera_macro/src/schema_macro/garde_paths.rs`), round 6 of the
//! cycle-2 audit. This file: the imports written around a rule (a name under a
//! block's glob import, an imported item whose kind cannot be read, the glob
//! imports of the source module that cannot be read), where rustc reads the
//! name itself.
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
mod e1 {
    pub mod models {
        pub const MAX: usize = 50;
        pub mod inner {
            pub const MAX: usize = 5;
        }
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = { use self::inner::*; match *v { MAX => false, n => n < MAX } };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }

    pub mod routes {
        vespera::schema_type!(Dto from crate::e1::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// e2: a block glob that does not supply the name: the module's constant.
mod e2 {
    pub mod models {
        pub const MAX: usize = 5;
        pub mod inner {
            pub const OTHER: usize = 50;
        }
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = { use self::inner::*; *v < MAX && OTHER == 50 };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }

    pub mod routes {
        vespera::schema_type!(Dto from crate::e2::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// e3: a variant of the module's glob-imported enum under a block glob.
mod e3 {
    pub mod models {
        use self::Kind::*;
        pub enum Kind {
            Low,
            High,
        }
        pub fn kind(n: usize) -> Kind {
            if n < 5 { Low } else { High }
        }
        pub mod inner {
            pub const OTHER: usize = 50;
        }
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = { use self::inner::*; match kind(*v) { Low => OTHER == 50, High => false } };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }

    pub mod routes {
        vespera::schema_type!(Dto from crate::e3::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// e4: a block glob beside the module's external glob import.
mod e4 {
    pub mod models {
        use std::cmp::Ordering::*;
        pub const MAX: usize = 5;
        pub mod inner {
            pub const OTHER: usize = 50;
        }
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = { use self::inner::*; match v.cmp(&MAX) { Less => OTHER == 50, _ => false } };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }

    pub mod routes {
        vespera::schema_type!(Dto from crate::e4::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// e5: a closure parameter named like an imported function of another crate.
mod e5 {
    pub mod models {
        use std::cmp::max;

        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|max: &usize, _: &()| -> garde::Result {
                let ok: bool = *max < 5 && std::cmp::max(1, 2) == 2;
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }

    pub mod routes {
        vespera::schema_type!(Dto from crate::e5::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// e9: the imports around a rule of a field `partial` wraps in `Option`.
mod e9 {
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

    pub mod routes {
        vespera::schema_type!(Dto from crate::e9::models::Src, partial, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// e12: a closure parameter named like a function an external glob exports.
mod e12 {
    pub mod models {
        use std::cmp::*;

        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|min: &usize, _: &()| -> garde::Result {
                let ok: bool = *min < 5 && max(1, 2) == 2;
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }

    pub mod routes {
        vespera::schema_type!(Dto from crate::e12::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// e17: a glob import in a block `fn`.
mod e17 {
    pub mod models {
        pub const MAX: usize = 50;
        pub mod inner {
            pub const MAX: usize = 5;
        }
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = { fn under(x: usize) -> bool { use self::inner::*; x < MAX } under(*v) && MAX == 50 };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }

    pub mod routes {
        vespera::schema_type!(Dto from crate::e17::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// e18: a const generic argument under a block glob.
mod e18 {
    pub mod models {
        pub const MAX: usize = 5;
        pub struct Buf<const N: usize>;
        impl<const N: usize> Buf<N> {
            pub const fn n() -> usize {
                N
            }
        }
        pub mod inner {
            pub const OTHER: usize = 50;
        }
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = { use self::inner::*; *v < Buf::<MAX>::n() && OTHER == 50 };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }

    pub mod routes {
        vespera::schema_type!(Dto from crate::e18::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// e19: an inline format capture under a block glob.
mod e19 {
    pub mod models {
        pub const MAX: usize = 50;
        pub mod inner {
            pub const MAX: usize = 5;
        }
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = { use self::inner::*; format!("{MAX}") == "5" && *v < MAX };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }

    pub mod routes {
        vespera::schema_type!(Dto from crate::e19::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// e20: the DTO's module names a constant like the variant an external glob exports.
mod e20 {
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

    pub mod routes {
        pub const Less: std::cmp::Ordering = std::cmp::Ordering::Greater;
        pub const MAX: usize = 1000;
        vespera::schema_type!(Dto from crate::e20::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// e21: a block glob ends with its block; the DTO's module names the constant too.
mod e21 {
    pub mod models {
        pub const MAX: usize = 5;
        pub mod inner {
            pub const MAX: usize = 50;
        }
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        pub struct Src {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = { let ok = *v < MAX; let other = { use self::inner::*; MAX }; ok && other == 50 };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
            pub n: usize,
        }
    }

    pub mod routes {
        pub const MAX: usize = 1000;
        vespera::schema_type!(Dto from crate::e21::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}

// f1: a variant of another crate's enum through the crate's own prelude.
mod f1 {
    pub mod prelude {
        pub use std::cmp::Ordering::*;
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
        vespera::schema_type!(Dto from crate::f1::models::Src, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::Src, routes::Dto>();
    }
}
