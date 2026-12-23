//! Differential oracle for the hidden rule functions
//! (`crates/vespera_macro/src/schema_macro/garde_paths/rule_fns.rs`), second
//! file: the shapes of rule (a path, a call, a closure with and without
//! parameter types, `Self`, `inner(..)`, `if(..)`, several on one field), of
//! source (a context, generics, a raw field name, `#[cfg]` twins, a private
//! field, a derive the module imports) and of `schema_type!` call (`partial`,
//! `rename`, a DTO that derives `Schema` itself, a call written before its
//! source), and the rules that are still copied beside them (one that reads
//! a sibling field or the context garde binds, one under a `cfg_attr`, one
//! of a source whose derive is conditional).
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

fn error() -> garde::Error {
    garde::Error::new("e")
}

// s01: a path to a private function, a path through a private module and a
// call that returns the rule.
mod s01 {
    pub mod models {
        fn under_nine(v: &usize, _: &()) -> garde::Result {
            if *v < 9 { Ok(()) } else { Err(crate::error()) }
        }
        mod checks {
            pub fn odd(v: &usize, _: &()) -> garde::Result {
                if *v % 2 == 1 {
                    Ok(())
                } else {
                    Err(crate::error())
                }
            }
        }
        fn at_least(min: usize) -> impl Fn(&usize, &()) -> garde::Result {
            move |v, _| {
                if *v >= min {
                    Ok(())
                } else {
                    Err(crate::error())
                }
            }
        }
        #[derive(serde::Deserialize, Clone, vespera::Schema, garde::Validate)]
        pub struct S01 {
            #[garde(custom(under_nine), custom(checks::odd))]
            #[garde(custom(at_least(3)))]
            pub n: usize,
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::s01::models::S01, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::S01, routes::Dto>();
    }
}

// s02: a closure without parameter types takes garde's own (`&usize`,
// `&&&()`), which a function it calls then decides.
mod s02 {
    pub mod models {
        fn small<C>(v: &usize, _: &C) -> garde::Result {
            if *v < 5 { Ok(()) } else { Err(crate::error()) }
        }
        #[derive(serde::Deserialize, Clone, vespera::Schema, garde::Validate)]
        pub struct S02 {
            #[garde(custom(|v, c| small(v, c)))]
            pub n: usize,
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::s02::models::S02, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::S02, routes::Dto>();
    }
}

// s03: a context. The rule that reads it through its parameter has a
// function; the one that reads the name garde binds (`limits`) is copied.
mod s03 {
    pub mod models {
        const FLOOR: usize = 1;
        pub struct Limits {
            pub max: usize,
        }
        #[derive(serde::Deserialize, Clone, vespera::Schema, garde::Validate)]
        #[garde(context(Limits as limits))]
        pub struct S03 {
            #[garde(
                custom(|v: &usize, c: &Limits| -> garde::Result {
                    if *v > FLOOR && *v < c.max { Ok(()) } else { Err(crate::error()) }
                }),
                custom(|v: &usize, _: &Limits| -> garde::Result {
                    if *v != limits.max - 2 { Ok(()) } else { Err(crate::error()) }
                })
            )]
            pub n: usize,
        }
    }
    pub mod routes {
        pub use crate::s03::models::Limits;
        vespera::schema_type!(Dto from crate::s03::models::S03, ignore);
    }
    #[test]
    fn agrees() {
        let limits = models::Limits { max: 7 };
        super::agree_on::<models::S03, routes::Dto, _>(&limits, |n| format!(r#"{{"n":{n}}}"#));
    }
}

// s04: rules under `inner(..)`, on the elements and on the elements'
// elements; the closure says what an element is.
mod s04 {
    pub mod models {
        const MAX: usize = 5;
        #[derive(serde::Deserialize, Clone, vespera::Schema, garde::Validate)]
        pub struct S04 {
            #[garde(
                length(min = 1),
                inner(custom(|v: &Vec<usize>, _: &()| -> garde::Result {
                    if v.len() < MAX { Ok(()) } else { Err(crate::error()) }
                }), inner(custom(|v: &usize, _: &()| -> garde::Result {
                    if *v < MAX { Ok(()) } else { Err(crate::error()) }
                })))
            )]
            pub n: Vec<Vec<usize>>,
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::s04::models::S04, ignore);
    }
    #[test]
    fn agrees() {
        super::agree_on::<models::S04, routes::Dto, ()>(&(), |n| {
            format!(r#"{{"n":[[{n}],[0,1]]}}"#)
        });
    }
}

// s05: `partial` moves the rule under `inner(..)`: the function still takes
// the source's field.
mod s05 {
    pub mod models {
        const MAX: usize = 5;
        #[derive(serde::Deserialize, Clone, vespera::Schema, garde::Validate)]
        pub struct S05 {
            #[garde(custom(|v: &usize, _: &()| if *v < MAX { Ok(()) } else { Err(crate::error()) }))]
            pub n: usize,
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::s05::models::S05, partial, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::S05, routes::Dto>();
        let absent: routes::Dto = serde_json::from_str("{}").unwrap();
        assert!(garde::Validate::validate(&absent).is_ok());
    }
}

// s06: generic sources, with a type and with a constant parameter: the
// functions are written for every argument, and the DTO names them with the
// call's.
mod s06 {
    pub mod models {
        const STEP: u8 = 1;
        #[derive(serde::Deserialize, Clone, vespera::Schema, garde::Validate)]
        pub struct S06<T: Clone + PartialOrd + From<u8>> {
            #[garde(custom(|v: &T, _: &()| -> garde::Result {
                if *v < T::from(4 + STEP) { Ok(()) } else { Err(crate::error()) }
            }))]
            pub n: T,
        }
        #[derive(serde::Deserialize, Clone, vespera::Schema, garde::Validate)]
        pub struct S06Max<const MAX: usize> {
            #[garde(custom(|v: &usize, _: &()| -> garde::Result {
                if *v + usize::from(STEP) < MAX { Ok(()) } else { Err(crate::error()) }
            }))]
            pub n: usize,
        }
        #[derive(serde::Deserialize, Clone, vespera::Schema, garde::Validate)]
        pub struct S06Borrowed<'a> {
            #[garde(custom(|v: &&'a str, _: &()| -> garde::Result {
                if v.len() < 4 + usize::from(STEP) { Ok(()) } else { Err(crate::error()) }
            }))]
            pub n: &'a str,
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::s06::models::S06<usize>, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::S06<usize>, routes::Dto>();
        // `schema_type!` takes no source with a constant or lifetime
        // parameter; the derive writes their functions all the same.
        let call = models::S06Max::<6>::__vespera_garde_n_0;
        assert!(call(&4, &&&()).is_ok() && call(&5, &&&()).is_err());
        let call = models::S06Borrowed::<'static>::__vespera_garde_n_0;
        assert!(call(&"four", &&&()).is_ok() && call(&"seven", &&&()).is_err());
    }
}

// s07: `Self` at the head of a rule and inside it is the source struct.
mod s07 {
    pub mod models {
        #[derive(serde::Deserialize, Clone, vespera::Schema, garde::Validate)]
        pub struct S07 {
            #[garde(custom(Self::under), custom(|v: &usize, _: &()| -> garde::Result {
                if *v >= Self::MIN { Ok(()) } else { Err(crate::error()) }
            }))]
            pub n: usize,
        }
        impl S07 {
            const MIN: usize = 2;
            fn under(v: &usize, _: &()) -> garde::Result {
                if *v < 6 { Ok(()) } else { Err(crate::error()) }
            }
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::s07::models::S07, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::S07, routes::Dto>();
    }
}

// s08: a renamed field and a raw field name: the functions are named after
// the source's fields.
mod s08 {
    pub mod models {
        const MAX: usize = 5;
        #[derive(serde::Deserialize, Clone, vespera::Schema, garde::Validate)]
        pub struct S08 {
            #[garde(custom(|v: &usize, _: &()| if *v < MAX { Ok(()) } else { Err(crate::error()) }))]
            pub n: usize,
            #[serde(default)]
            #[garde(custom(|v: &usize, _: &()| if *v < MAX { Ok(()) } else { Err(crate::error()) }))]
            pub r#type: usize,
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::s08::models::S08, rename = [("n", "count")], ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::S08, routes::Dto>();
        super::agree_on::<models::S08, routes::Dto, ()>(&(), |n| {
            format!(r#"{{"n":0,"type":{n}}}"#)
        });
        let dto: routes::Dto = serde_json::from_str(r#"{"n":1}"#).unwrap();
        assert_eq!((dto.count, dto.r#type), (1, 0));
    }
}

// s09: a DTO that derives `Schema` itself, in a module that names the source
// by an import, and a second DTO of the same source.
mod s09 {
    pub mod models {
        const MAX: usize = 5;
        #[derive(serde::Serialize, serde::Deserialize, Clone, vespera::Schema, garde::Validate)]
        pub struct S09 {
            #[garde(custom(|v: &usize, _: &()| if *v < MAX { Ok(()) } else { Err(crate::error()) }))]
            pub n: usize,
        }
    }
    pub mod routes {
        use super::models::S09;
        vespera::schema_type!(S09Dto from S09);
        vespera::schema_type!(S09Patch from S09, partial, name = "S09PatchBody");
    }
    #[test]
    fn agrees() {
        super::agree::<models::S09, routes::S09Dto>();
        super::agree::<models::S09, routes::S09Patch>();
    }
}

// s10: `if(cond = .., ..)` around a rule, and an `Option` field.
mod s10 {
    pub mod models {
        const MAX: usize = 5;
        pub const STRICT: bool = true;
        #[derive(serde::Deserialize, Clone, vespera::Schema, garde::Validate)]
        pub struct S10 {
            #[garde(if(cond = STRICT, custom(|v: &Option<usize>, _: &()| -> garde::Result {
                if v.is_some_and(|v| v < MAX) { Ok(()) } else { Err(crate::error()) }
            })))]
            pub n: Option<usize>,
        }
    }
    pub mod routes {
        pub use crate::s10::models::STRICT;
        vespera::schema_type!(Dto from crate::s10::models::S10, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::S10, routes::Dto>();
    }
}

// s11: `#[cfg]` twins share a field name, and so the name of their
// functions: the derive writes the kept twin's.
mod s11 {
    pub mod models {
        const MAX: usize = 5;
        #[derive(serde::Deserialize, Clone, vespera::Schema, garde::Validate)]
        pub struct S11 {
            #[cfg(any())]
            #[garde(custom(|v: &String, _: &()| Ok(())))]
            pub n: String,
            #[cfg(all())]
            #[garde(custom(|v: &usize, _: &()| if *v < MAX { Ok(()) } else { Err(crate::error()) }))]
            pub n: usize,
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::s11::models::S11, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::S11, routes::Dto>();
    }
}

// s12: a private field. Its function is as private: a DTO of the same
// module names it, a DTO of another module copies the rule.
mod s12 {
    pub mod models {
        const MAX: usize = 5;
        pub const PUBLIC_MAX: usize = 5;
        #[derive(serde::Deserialize, Clone, vespera::Schema, garde::Validate)]
        pub struct S12 {
            #[garde(custom(|v: &usize, _: &()| if *v < MAX { Ok(()) } else { Err(crate::error()) }))]
            n: usize,
        }
        #[derive(serde::Deserialize, Clone, vespera::Schema, garde::Validate)]
        pub struct S12Far {
            #[garde(custom(|v: &usize, _: &()| if *v < PUBLIC_MAX { Ok(()) } else { Err(crate::error()) }))]
            n: usize,
        }
        vespera::schema_type!(Near from S12, ignore);
    }
    pub mod routes {
        vespera::schema_type!(Far from crate::s12::models::S12Far, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::S12, models::Near>();
        super::agree::<models::S12Far, routes::Far>();
    }
}

// s13: a derive the module imports, under another name too; and a call
// written before its source (the derive has not run yet: the text of the
// struct says it will).
mod s13 {
    pub mod routes {
        vespera::schema_type!(Dto from crate::s13::models::S13, ignore);
        vespera::schema_type!(Other from crate::s13::models::S13Renamed, ignore);
    }
    pub mod models {
        use vespera::Schema;
        use vespera::Schema as Described;
        const MAX: usize = 5;
        #[derive(serde::Deserialize, Clone, Schema, garde::Validate)]
        pub struct S13 {
            #[garde(custom(|v: &usize, _: &()| if *v < MAX { Ok(()) } else { Err(crate::error()) }))]
            pub n: usize,
        }
        #[derive(serde::Deserialize, Clone, garde::Validate, Described)]
        pub struct S13Renamed {
            #[garde(custom(|v: &usize, _: &()| if *v < MAX { Ok(()) } else { Err(crate::error()) }))]
            pub n: usize,
        }
    }
    #[test]
    fn agrees() {
        super::agree::<models::S13, routes::Dto>();
        super::agree::<models::S13Renamed, routes::Other>();
    }
}

// s14: rules that are still copied beside one that has a function: one that
// reads a sibling field, one under a `cfg_attr`, and every rule of a source
// whose derive is conditional. What they name is readable from the DTO.
mod s14 {
    pub mod models {
        const MAX: usize = 9;
        pub const FLOOR: usize = 1;
        pub fn odd(v: &usize, _: &()) -> garde::Result {
            if *v % 2 == 1 {
                Ok(())
            } else {
                Err(crate::error())
            }
        }
        #[derive(serde::Deserialize, Clone, vespera::Schema, garde::Validate)]
        pub struct S14 {
            #[garde(
                custom(|v: &usize, _: &()| if *v < MAX { Ok(()) } else { Err(crate::error()) }),
                custom(|v: &usize, _: &()| if *v > *floor + FLOOR { Ok(()) } else { Err(crate::error()) })
            )]
            pub n: usize,
            #[serde(default)]
            #[garde(range(max = 9))]
            pub floor: usize,
        }
        #[derive(serde::Deserialize, Clone, vespera::Schema, garde::Validate)]
        pub struct S14Conditional {
            #[cfg_attr(all(), garde(custom(odd)))]
            #[garde(range(max = 6))]
            pub n: usize,
        }
        #[derive(serde::Deserialize, Clone, garde::Validate)]
        #[cfg_attr(all(), derive(vespera::Schema))]
        pub struct S14Maybe {
            #[garde(custom(odd), range(max = 6))]
            pub n: usize,
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::s14::models::S14, ignore);
        vespera::schema_type!(Conditional from crate::s14::models::S14Conditional, ignore);
        vespera::schema_type!(Maybe from crate::s14::models::S14Maybe, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::S14, routes::Dto>();
        super::agree::<models::S14Conditional, routes::Conditional>();
        super::agree::<models::S14Maybe, routes::Maybe>();
    }
}

// s15: a rule whose `Ok` type is not `()`, as garde's derive accepts it.
mod s15 {
    pub mod models {
        fn half(v: &usize, _: &()) -> Result<usize, garde::Error> {
            if *v < 5 {
                Ok(*v / 2)
            } else {
                Err(crate::error())
            }
        }
        #[derive(serde::Deserialize, Clone, vespera::Schema, garde::Validate)]
        pub struct S15 {
            #[garde(custom(half))]
            pub n: usize,
        }
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::s15::models::S15, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<models::S15, routes::Dto>();
    }
}

// s16: a DTO of a DTO whose source the second module cannot name (a struct
// of a module private to the first DTO's). The first DTO names the source's
// function; the second cannot copy that path (`hidden` is private to
// `first`), so the first DTO keeps functions of its own, which call the
// source's, and the second names those. Before the functions existed the
// second DTO copied the copied closure.
mod s16 {
    pub mod first {
        mod hidden {
            const MAX: usize = 5;
            #[derive(
                serde::Serialize, serde::Deserialize, Clone, vespera::Schema, garde::Validate,
            )]
            pub struct S16 {
                #[garde(custom(|v: &usize, _: &()| if *v < MAX { Ok(()) } else { Err(crate::error()) }))]
                pub n: usize,
            }
        }
        vespera::schema_type!(S16First from hidden::S16);
        #[test]
        fn agrees() {
            crate::agree::<hidden::S16, S16First>();
        }
    }
    pub mod second {
        vespera::schema_type!(S16Second from crate::s16::first::S16First);
        vespera::schema_type!(S16Third from S16Second, ignore);
    }
    #[test]
    fn agrees() {
        super::agree::<first::S16First, second::S16Second>();
        super::agree::<first::S16First, second::S16Third>();
    }
}
