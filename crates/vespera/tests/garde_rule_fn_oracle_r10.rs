//! Differential oracle for the hidden rule functions
//! (`crates/vespera_macro/src/schema_macro/garde_paths/rule_fns.rs`), the
//! cases of cycle 2 round 10: a DTO of a DTO whose rules stand under
//! `inner(..)` (in the source, or because the first DTO is `partial`), rules
//! that read what only garde's function gives them in a spelling round 9 did
//! not know (`<Self>::Context`, a context name that is not one word), a
//! struct a `macro_rules!` writes from fragments, and a rule that declares a
//! macro with a metavariable (the derive pastes each function through a
//! `macro_rules!` macro).
//!
//! The shape is `garde_rule_fn_oracle.rs`'s. Every source keeps what its rule
//! names private wherever a function stands for the rule: the walker would
//! refuse the DTO ("names an item private to its module"), so a case that
//! compiles took the function.

#![allow(
    unused_variables,
    unused_imports,
    dead_code,
    clippy::all,
    clippy::pedantic,
    clippy::nursery
)]

use serde::de::DeserializeOwned;

/// The DTO and the source accept or reject every probe input alike under the
/// context `ctx`, and the source accepts some of them and rejects others.
/// `body` writes the JSON of the probe `n`.
fn agree_on<S, D, C>(ctx: &C, body: impl Fn(usize) -> String)
where
    S: DeserializeOwned + garde::Validate<Context = C>,
    D: DeserializeOwned + garde::Validate<Context = C>,
{
    let mut seen = [false; 2];
    for n in [0usize, 1, 2, 3, 4, 5, 6, 7, 9, 50] {
        let body = body(n);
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

/// [`agree_on`] for `{"n": n}` without a context.
fn agree<S, D>()
where
    S: DeserializeOwned + garde::Validate<Context = ()>,
    D: DeserializeOwned + garde::Validate<Context = ()>,
{
    agree_on::<S, D, ()>(&(), |n| format!(r#"{{"n":{n}}}"#));
}

/// [`agree_on`] for `{"n": [n]}` without a context.
fn agree_on_elements<S, D>()
where
    S: DeserializeOwned + garde::Validate<Context = ()>,
    D: DeserializeOwned + garde::Validate<Context = ()>,
{
    agree_on::<S, D, ()>(&(), |n| format!(r#"{{"n":[{n}]}}"#));
}

fn error() -> garde::Error {
    garde::Error::new("e")
}

// t01: a DTO of a `partial` DTO whose source the second module cannot name.
// `partial` moves the rule under `inner(..)`, where the first DTO's derive
// writes a function only for a closure that says the element's type: the
// first DTO writes that closure around the source's function, its derive a
// function for it, and the second DTO names that one. Round 9 left the path
// there, the derive wrote nothing, and the second DTO was refused ("garde
// path `hidden::T01` names an item private to its module"); before the
// functions existed the closure was copied twice.
mod t01 {
    pub mod first {
        mod hidden {
            const MAX: usize = 5;
            #[derive(
                serde::Serialize, serde::Deserialize, Clone, vespera::Schema, garde::Validate,
            )]
            pub struct T01 {
                #[garde(custom(|v: &usize, _: &()| if *v < MAX { Ok(()) } else { Err(crate::error()) }))]
                pub n: usize,
            }
        }
        vespera::schema_type!(T01First from hidden::T01, partial);
        #[test]
        fn agrees() {
            crate::agree::<hidden::T01, T01First>();
        }
    }
    pub mod second {
        vespera::schema_type!(T01Second from crate::t01::first::T01First);
        vespera::schema_type!(T01Third from T01Second, partial, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<first::T01First, second::T01Second>();
        super::agree::<first::T01First, second::T01Third>();
    }
}

// t02: the same chain for a rule the source writes under `inner(..)`: the
// element's type is the one the source's closure says.
mod t02 {
    pub mod first {
        mod hidden {
            const MAX: usize = 5;
            #[derive(
                serde::Serialize, serde::Deserialize, Clone, vespera::Schema, garde::Validate,
            )]
            pub struct T02 {
                #[garde(inner(custom(|v: &usize, _: &()| if *v < MAX { Ok(()) } else { Err(crate::error()) })))]
                pub n: Vec<usize>,
            }
        }
        vespera::schema_type!(T02First from hidden::T02);
        vespera::schema_type!(T02Partial from hidden::T02, partial);
        #[test]
        fn agrees() {
            crate::agree_on_elements::<hidden::T02, T02First>();
            crate::agree_on_elements::<hidden::T02, T02Partial>();
        }
    }
    pub mod second {
        vespera::schema_type!(T02Second from crate::t02::first::T02First);
        vespera::schema_type!(T02Third from crate::t02::first::T02Partial, ignore);
    }
    #[test]
    fn agrees() {
        super::agree_on_elements::<first::T02First, second::T02Second>();
        super::agree_on_elements::<first::T02First, second::T02Third>();
    }
}

// t03: `<Self>::Context` is `Self::Context`, the associated type of garde's
// impl: the inherent impl a hidden function sits in has none (E0223), so the
// rule has no function. The rule beside it has one.
mod t03 {
    pub mod models {
        const MAX: usize = 5;
        fn under(v: &usize, _: &()) -> garde::Result {
            if *v < MAX {
                Ok(())
            } else {
                Err(crate::error())
            }
        }
        #[derive(serde::Deserialize, Clone, vespera::Schema, garde::Validate)]
        pub struct T03 {
            #[garde(custom(|v: &usize, c: &&&<Self>::Context| under(v, c)))]
            pub own: usize,
            #[garde(custom(under))]
            pub n: usize,
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::t03::models::T03, pick = ["n"], ignore);
    }
    #[test]
    fn agrees() {
        use garde::Validate;
        super::agree_on::<models::T03, routes::Dto, ()>(&(), |n| format!(r#"{{"own":1,"n":{n}}}"#));
        let own: models::T03 = serde_json::from_str(r#"{"own":9,"n":1}"#).unwrap();
        assert!(own.validate().is_err());
    }
}

// t04: a context name that is not one word of letters, digits and `_`
// (U+00B7 continues an identifier), read by a format string. The rule reads
// what garde binds, so it has no function (round 9 cut the string into
// words, found no name, and the function had no `l·l`: E0425).
mod t04 {
    pub mod models {
        fn under(v: &usize, max: &usize) -> garde::Result {
            if *v < *max {
                Ok(())
            } else {
                Err(crate::error())
            }
        }
        #[derive(serde::Deserialize, Clone, vespera::Schema, garde::Validate)]
        #[garde(context(usize as l·l))]
        pub struct T04 {
            #[garde(custom(|v: &usize, _: &usize| if format!("{l·l}").len() < 3 { under(v, l·l) } else { Ok(()) }))]
            pub read: usize,
            #[garde(custom(under))]
            pub n: usize,
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::t04::models::T04, pick = ["n"], ignore);
    }
    #[test]
    fn agrees() {
        use garde::Validate;
        super::agree_on::<models::T04, routes::Dto, usize>(&5, |n| {
            format!(r#"{{"read":1,"n":{n}}}"#)
        });
        let read: models::T04 = serde_json::from_str(r#"{"read":9,"n":1}"#).unwrap();
        assert!(read.validate_with(&5).is_err());
        assert!(read.validate_with(&500).is_ok());
    }
}

// t05: a struct a `macro_rules!` writes from fragments. A fragment arrives
// at the derive as a group without delimiters: the whole rule, a closure's
// parameter, a type and an operand of the body.
mod t05 {
    pub mod models {
        const MAX: usize = 5;
        macro_rules! source {
            ($name:ident, $ty:ty, $rule:expr, $pat:pat, $body:expr, $max:expr) => {
                #[derive(serde::Deserialize, Clone, vespera::Schema, garde::Validate)]
                pub struct $name {
                    #[garde(custom($rule))]
                    pub n: $ty,
                    #[garde(custom(|$pat, _: &()| $body))]
                    pub m: $ty,
                    #[garde(inner(custom(|v: &$ty, _: &()| if *v < $max { Ok(()) } else { Err(crate::error()) })))]
                    pub k: Vec<$ty>,
                }
            };
        }
        source!(
            T05,
            usize,
            |v: &usize, _: &()| if *v < MAX {
                Ok(())
            } else {
                Err(crate::error())
            },
            &value,
            if value < MAX + 1 {
                Ok(())
            } else {
                Err(crate::error())
            },
            MAX + 1
        );
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::t05::models::T05, ignore);
    }
    #[test]
    fn agrees() {
        for field in ["n", "m", "k"] {
            super::agree_on::<models::T05, routes::Dto, ()>(&(), |n| {
                let (first, other, element) = match field {
                    "n" => (n, 0, 0),
                    "m" => (0, n, 0),
                    _ => (0, 0, n),
                };
                format!(r#"{{"n":{first},"m":{other},"k":[{element}]}}"#)
            });
        }
    }
}

// t07: the first DTO derives nothing (`ignore`) and is registered under a
// `name`, so a DTO can still be made of it. It keeps functions of its own
// like t01's, which `schema_type!` writes for it; without them the second
// DTO was refused like t01's.
mod t07 {
    pub mod first {
        mod hidden {
            const MAX: usize = 5;
            #[derive(
                serde::Serialize, serde::Deserialize, Clone, vespera::Schema, garde::Validate,
            )]
            pub struct T07 {
                #[garde(custom(|v: &usize, _: &()| if *v < MAX { Ok(()) } else { Err(crate::error()) }))]
                pub n: usize,
            }
        }
        vespera::schema_type!(T07First from hidden::T07, ignore, name = "T07FirstNamed");
        vespera::schema_type!(T07Partial from hidden::T07, partial, ignore, name = "T07PartialNamed");
        #[test]
        fn agrees() {
            crate::agree::<hidden::T07, T07First>();
            crate::agree::<hidden::T07, T07Partial>();
        }
    }
    pub mod second {
        vespera::schema_type!(T07Second from crate::t07::first::T07First, ignore);
        vespera::schema_type!(T07Third from crate::t07::first::T07Partial, name = "T07ThirdNamed");
    }
    #[test]
    fn agrees() {
        super::agree::<first::T07First, second::T07Second>();
        super::agree::<first::T07First, second::T07Third>();
    }
}

// t06: a rule that declares a macro with a metavariable. The derive pastes
// each function through a `macro_rules!` macro of its own, which hands the
// `$max` on as it is.
mod t06 {
    pub mod models {
        const MAX: usize = 5;
        #[derive(serde::Deserialize, Clone, vespera::Schema, garde::Validate)]
        pub struct T06 {
            #[garde(custom(|v: &usize, _: &()| {
                macro_rules! under {
                    ($value:expr, $max:expr) => {
                        if $value < $max { Ok(()) } else { Err(crate::error()) }
                    };
                }
                under!(*v, MAX)
            }))]
            pub n: usize,
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::t06::models::T06, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::T06, routes::Dto>();
    }
}
