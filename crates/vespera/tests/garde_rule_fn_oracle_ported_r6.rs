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

// The cases of `garde_reroot_oracle_r6.rs`.
mod r6 {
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
            #[derive(serde::Deserialize, Clone, garde::Validate, vespera::Schema)]
            pub struct SrcR6C1 {
                #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = match kind(*v) { User => false, Admin => true };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
                pub n: usize,
            }
        }
        pub mod routes {
            vespera::schema_type!(Dto from crate::r6::c1::models::SrcR6C1, ignore);
        }
        #[test]
        fn agrees() {
            super::agree::<models::SrcR6C1, routes::Dto>();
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
            #[derive(serde::Deserialize, Clone, garde::Validate, vespera::Schema)]
            pub struct SrcR6C5 {
                #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = match hk(*v) { Ha => false, Hb => true };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
                pub n: usize,
            }
        }
        pub mod routes {
            vespera::schema_type!(Dto from crate::r6::c5::models::SrcR6C5, ignore);
        }
        #[test]
        fn agrees() {
            super::agree::<models::SrcR6C5, routes::Dto>();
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
            #[derive(serde::Deserialize, Clone, garde::Validate, vespera::Schema)]
            pub struct SrcR6C7 {
                #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = matches!(*v, lim);
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
                pub n: usize,
            }
        }
        pub mod routes {
            vespera::schema_type!(Dto from crate::r6::c7::models::SrcR6C7, ignore);
        }
        #[test]
        fn agrees() {
            super::agree::<models::SrcR6C7, routes::Dto>();
        }
    }

    // c11: two external globs that export the same names beside the enum's.
    mod c11 {
        pub mod models {
            use std::cmp::Ordering::*;
            use std::fmt::*;
            use std::io::*;
            #[derive(serde::Deserialize, Clone, garde::Validate, vespera::Schema)]
            pub struct SrcR6C11 {
                #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = match v.cmp(&5) { Less => true, _ => false };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
                pub n: usize,
            }
        }
        pub mod routes {
            vespera::schema_type!(Dto from crate::r6::c11::models::SrcR6C11, ignore);
        }
        pub mod other {
            pub mod deep {
                vespera::schema_type!(Dto from crate::r6::c11::models::SrcR6C11, ignore);
            }
        }
        #[test]
        fn agrees() {
            super::agree::<models::SrcR6C11, routes::Dto>();
            super::agree::<models::SrcR6C11, other::deep::Dto>();
        }
    }

    // c16: format strings: the second argument of `write!`, a width capture.
    mod c16 {
        pub mod models {
            pub const MAX: usize = 5;
            pub const WIDTH: usize = 5;
            #[derive(serde::Deserialize, Clone, garde::Validate, vespera::Schema)]
            pub struct SrcR6C16 {
                #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = { use std::fmt::Write; let mut s = String::new(); write!(s, "{MAX}{:>WIDTH$}{0}", 1).unwrap(); *v < s.len() - 2 && format!("{MAX}", MAX = 1) == "1" && format_args!("{MAX}").to_string() == "5" };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
                pub n: usize,
            }
        }
        pub mod routes {
            vespera::schema_type!(Dto from crate::r6::c16::models::SrcR6C16, ignore);
        }
        #[test]
        fn agrees() {
            super::agree::<models::SrcR6C16, routes::Dto>();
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
            #[derive(serde::Deserialize, Clone, garde::Validate, vespera::Schema)]
            pub struct SrcR6C17 {
                #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = { let Wire { a } = Wire(*v); let max = max() + max::TOP - 5; a < max };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
                pub n: usize,
            }
        }
        pub mod routes {
            vespera::schema_type!(Dto from crate::r6::c17::models::SrcR6C17, ignore);
        }
        #[test]
        fn agrees() {
            super::agree::<models::SrcR6C17, routes::Dto>();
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
            #[derive(serde::Deserialize, Clone, garde::Validate, vespera::Schema)]
            pub struct SrcR6C21 {
                #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = match if *v < MAX { Left } else { Right } { Left => true, Right => false };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
                pub n: usize,
            }
        }
        pub mod routes {
            vespera::schema_type!(Dto from crate::r6::c21::models::SrcR6C21, ignore);
        }
        #[test]
        fn agrees() {
            super::agree::<models::SrcR6C21, routes::Dto>();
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
            #[derive(serde::Deserialize, Clone, garde::Validate, vespera::Schema)]
            pub struct SrcR6C22 {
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
            vespera::schema_type!(Dto from crate::r6::c22::models::SrcR6C22, ignore);
        }
        #[test]
        fn agrees() {
            super::agree::<models::SrcR6C22, routes::Dto>();
        }
    }

    // c8: an external glob under a `#[cfg]` the macro cannot decide.
    mod c8 {
        pub mod models {
            use std::cmp::Ordering::*;
            #[cfg(target_os = "none")]
            use std::no_such_module::*;

            #[derive(serde::Deserialize, Clone, garde::Validate, vespera::Schema)]
            pub struct SrcR6C8 {
                #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = match v.cmp(&5) { Less => true, _ => false };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
                pub n: usize,
            }
        }
        pub mod routes {
            vespera::schema_type!(Dto from crate::r6::c8::models::SrcR6C8, ignore);
        }
        #[test]
        fn agrees() {
            super::agree::<models::SrcR6C8, routes::Dto>();
        }
    }

    // d4: an uppercase binding named like an imported type of another crate.
    mod d4 {
        pub mod models {
            use std::cmp::Ordering;
            pub fn side(n: usize) -> Ordering {
                n.cmp(&5)
            }
            #[derive(serde::Deserialize, Clone, garde::Validate, vespera::Schema)]
            pub struct SrcR6D4 {
                #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = { let Ordering = *v; Ordering < 5 && side(Ordering) == Ordering::Less };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
                pub n: usize,
            }
        }

        pub mod routes {
            vespera::schema_type!(Dto from crate::r6::d4::models::SrcR6D4, ignore);
        }
        #[test]
        fn agrees() {
            super::agree::<models::SrcR6D4, routes::Dto>();
        }
    }

    // d19: format strings of `assert!`, `assert_eq!`, `todo!`, `panic!`; escapes and a raw string.
    mod d19 {
        pub mod models {
            pub const MAX: usize = 5;
            #[derive(serde::Deserialize, Clone, garde::Validate, vespera::Schema)]
            pub struct SrcR6D19 {
                #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = { assert_eq!(1, 1, "{MAX}"); assert!(MAX == 5, "{MAX}"); if false { todo!("{MAX}") } if false { panic!("{MAX:?}") } format!("{{MAX}}") == "{MAX}" && format!(r#"{MAX}"#) == "5" && format!("{0}{MAX}", 1) == "15" && *v < MAX };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
                pub n: usize,
            }
        }

        pub mod routes {
            vespera::schema_type!(Dto from crate::r6::d19::models::SrcR6D19, ignore);
        }
        #[test]
        fn agrees() {
            super::agree::<models::SrcR6D19, routes::Dto>();
        }
    }

    // d21: one rule text in two source modules that name different constants.
    mod d21 {
        pub mod low {
            pub const MAX: usize = 5;
            #[derive(serde::Deserialize, Clone, garde::Validate, vespera::Schema)]
            pub struct SrcR6D21 {
                #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                if *v < MAX { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
                pub n: usize,
            }
        }
        pub mod high {
            pub const MAX: usize = 50;
            #[derive(serde::Deserialize, Clone, garde::Validate, vespera::Schema)]
            pub struct SrcR6D21 {
                #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                if *v < MAX { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
                pub n: usize,
            }
        }
        pub mod routes {
            vespera::schema_type!(Low from crate::r6::d21::low::SrcR6D21, ignore);
            vespera::schema_type!(High from crate::r6::d21::high::SrcR6D21, ignore);
        }
        #[test]
        fn agrees() {
            super::agree::<low::SrcR6D21, routes::Low>();
            super::agree::<high::SrcR6D21, routes::High>();
        }
    }
}

// The cases of `garde_reroot_oracle_r6_imports.rs`.
mod imports {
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
            #[derive(serde::Deserialize, Clone, garde::Validate, vespera::Schema)]
            pub struct SrcImportsE1 {
                #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = { use self::inner::*; match *v { MAX => false, n => n < MAX } };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
                pub n: usize,
            }
        }

        pub mod routes {
            vespera::schema_type!(Dto from crate::imports::e1::models::SrcImportsE1, ignore);
        }
        #[test]
        fn agrees() {
            super::agree::<models::SrcImportsE1, routes::Dto>();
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
            #[derive(serde::Deserialize, Clone, garde::Validate, vespera::Schema)]
            pub struct SrcImportsE4 {
                #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = { use self::inner::*; match v.cmp(&MAX) { Less => OTHER == 50, _ => false } };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
                pub n: usize,
            }
        }

        pub mod routes {
            vespera::schema_type!(Dto from crate::imports::e4::models::SrcImportsE4, ignore);
        }
        #[test]
        fn agrees() {
            super::agree::<models::SrcImportsE4, routes::Dto>();
        }
    }

    // e9: the imports around a rule of a field `partial` wraps in `Option`.
    mod e9 {
        pub mod models {
            use std::cmp::Ordering::*;

            #[derive(serde::Deserialize, Clone, garde::Validate, vespera::Schema)]
            pub struct SrcImportsE9 {
                #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = match v.cmp(&5) { Less => true, _ => false };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
                pub n: usize,
            }
        }

        pub mod routes {
            vespera::schema_type!(Dto from crate::imports::e9::models::SrcImportsE9, partial, ignore);
        }
        #[test]
        fn agrees() {
            super::agree::<models::SrcImportsE9, routes::Dto>();
        }
    }

    // e12: a closure parameter named like a function an external glob exports.
    mod e12 {
        pub mod models {
            use std::cmp::*;

            #[derive(serde::Deserialize, Clone, garde::Validate, vespera::Schema)]
            pub struct SrcImportsE12 {
                #[garde(custom(|min: &usize, _: &()| -> garde::Result {
                let ok: bool = *min < 5 && max(1, 2) == 2;
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
                pub n: usize,
            }
        }

        pub mod routes {
            vespera::schema_type!(Dto from crate::imports::e12::models::SrcImportsE12, ignore);
        }
        #[test]
        fn agrees() {
            super::agree::<models::SrcImportsE12, routes::Dto>();
        }
    }

    // e19: an inline format capture under a block glob.
    mod e19 {
        pub mod models {
            pub const MAX: usize = 50;
            pub mod inner {
                pub const MAX: usize = 5;
            }
            #[derive(serde::Deserialize, Clone, garde::Validate, vespera::Schema)]
            pub struct SrcImportsE19 {
                #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = { use self::inner::*; format!("{MAX}") == "5" && *v < MAX };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
                pub n: usize,
            }
        }

        pub mod routes {
            vespera::schema_type!(Dto from crate::imports::e19::models::SrcImportsE19, ignore);
        }
        #[test]
        fn agrees() {
            super::agree::<models::SrcImportsE19, routes::Dto>();
        }
    }

    // f1: a variant of another crate's enum through the crate's own prelude.
    mod f1 {
        pub mod prelude {
            pub use std::cmp::Ordering::*;
        }
        pub mod models {
            use super::prelude::*;

            #[derive(serde::Deserialize, Clone, garde::Validate, vespera::Schema)]
            pub struct SrcImportsF1 {
                #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                let ok: bool = match v.cmp(&5) { Less => true, _ => false };
                if ok { Ok(()) } else { Err(garde::Error::new("e")) }
            }))]
                pub n: usize,
            }
        }

        pub mod routes {
            vespera::schema_type!(Dto from crate::imports::f1::models::SrcImportsF1, ignore);
        }
        #[test]
        fn agrees() {
            super::agree::<models::SrcImportsF1, routes::Dto>();
        }
    }
}
