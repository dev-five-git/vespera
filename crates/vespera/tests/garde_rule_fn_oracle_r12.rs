//! Differential oracle for the hidden rule functions
//! (`crates/vespera_macro/src/schema_macro/garde_paths/rule_fns.rs`), the
//! cases of cycle 2 round 12: a DTO of a `partial` DTO of a generic source
//! whose rule stands on a field of a parameter's type, and a rule `partial`
//! leaves outside `inner(..)`.
//!
//! The shape is `garde_rule_fn_oracle.rs`'s. A source in a private module
//! keeps what its rule names private: the walker would refuse the DTO
//! ("names an item private to its module"), so a case that compiles took the
//! function.

#![allow(
    unused_variables,
    unused_imports,
    dead_code,
    clippy::all,
    clippy::pedantic,
    clippy::nursery
)]

use serde::de::DeserializeOwned;

/// The DTO and the source accept or reject every probe input alike, and the
/// source accepts some of them and rejects others. `body` writes the JSON of
/// the probe `n`.
fn agree_on<S, D>(body: impl Fn(usize) -> String)
where
    S: DeserializeOwned + garde::Validate<Context = ()>,
    D: DeserializeOwned + garde::Validate<Context = ()>,
{
    let mut seen = [false; 2];
    for n in [0usize, 1, 2, 3, 4, 5, 6, 7, 9, 50] {
        let body = body(n);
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

fn error() -> garde::Error {
    garde::Error::new("e")
}

/// `[0, 0, ..]` of `n` elements.
fn zeros(n: usize) -> String {
    format!("[{}]", vec!["0"; n].join(","))
}

// t01: a rule on a field whose type names the source's parameter. `partial`
// moves it under `inner(..)`, where the first DTO's derive writes a function
// only for a closure that says the element's type: the field's own type in
// the DTO (`Vec<u8>`), which the source's text (`Vec<T>`) cannot say. Round
// 11 left the rule a path, and the second DTO was refused ("garde path
// `hidden::T01` names an item private to its module") where the rule used
// to be copied twice.
mod t01 {
    pub mod first {
        mod hidden {
            const MAX: usize = 5;
            fn short<V>(v: &Vec<V>, _: &()) -> garde::Result {
                if v.len() < MAX {
                    Ok(())
                } else {
                    Err(crate::error())
                }
            }
            #[derive(
                serde::Serialize, serde::Deserialize, Clone, vespera::Schema, garde::Validate,
            )]
            pub struct T01<T> {
                #[garde(custom(short))]
                pub items: Vec<T>,
            }
        }
        vespera::schema_type!(T01First from hidden::T01<u8>, partial);
        #[test]
        fn agrees() {
            crate::agree_on::<hidden::T01<u8>, T01First>(|n| {
                format!(r#"{{"items":{}}}"#, crate::zeros(n))
            });
        }
    }
    pub mod second {
        vespera::schema_type!(T01Second from crate::t01::first::T01First);
    }
    #[test]
    fn agrees() {
        super::agree_on::<first::T01First, second::T01Second>(|n| {
            format!(r#"{{"items":{}}}"#, super::zeros(n))
        });
    }
}

// t02: the same chain for a closure that says no type, two rules on one
// field, a parameter with a default the call leaves out, and a type argument
// only the call site imports (`Local`): the closure's type is written where
// the call is, after the rule's own names were rooted at the source.
mod t02 {
    pub mod first {
        use crate::t02::Element as Local;
        mod hidden {
            const MAX: usize = 5;
            fn short<V>(v: &Vec<V>, _: &()) -> garde::Result {
                if v.len() < MAX {
                    Ok(())
                } else {
                    Err(crate::error())
                }
            }
            #[derive(
                serde::Serialize, serde::Deserialize, Clone, vespera::Schema, garde::Validate,
            )]
            pub struct T02<T, U = u8> {
                #[garde(custom(|v, c| short(v, c)), custom(short))]
                pub items: Vec<T>,
                #[garde(custom(short))]
                pub more: Vec<U>,
                #[garde(custom(|v: &usize, _: &()| if *v < MAX { Ok(()) } else { Err(crate::error()) }))]
                pub n: usize,
            }
        }
        vespera::schema_type!(T02First from hidden::T02<Local>, partial);
        #[test]
        fn agrees() {
            crate::agree_on::<hidden::T02<Local>, T02First>(|n| crate::t02::body(n));
        }
    }
    #[derive(serde::Serialize, serde::Deserialize, Clone, vespera::Schema)]
    pub struct Element(pub u8);
    pub mod second {
        vespera::schema_type!(T02Second from crate::t02::first::T02First);
    }
    /// One of the three fields over the bound for each probe above it.
    fn body(n: usize) -> String {
        let (items, more, plain) = match n % 3 {
            0 => (n, 0, 0),
            1 => (0, n, 0),
            _ => (0, 0, n),
        };
        format!(
            r#"{{"items":{},"more":{},"n":{plain}}}"#,
            super::zeros(items),
            super::zeros(more)
        )
    }
    #[test]
    fn agrees() {
        super::agree_on::<first::T02First, second::T02Second>(body);
    }
}

// t03: `dive` keeps the rules of a field `partial` wraps where they are, so
// garde hands `custom(..)` the `Option`, not the field the source's function
// takes: the rule is copied, as before the functions (it named the function,
// E0308).
mod t03 {
    pub trait Small {
        fn small(&self) -> bool;
    }
    impl Small for models::Inner {
        fn small(&self) -> bool {
            self.a < 5
        }
    }
    impl Small for Option<models::Inner> {
        fn small(&self) -> bool {
            self.as_ref().is_none_or(Small::small)
        }
    }
    pub fn small<V: Small>(v: &V, _: &()) -> garde::Result {
        if v.small() {
            Ok(())
        } else {
            Err(crate::error())
        }
    }
    pub mod models {
        #[derive(serde::Serialize, serde::Deserialize, Clone, vespera::Schema, garde::Validate)]
        pub struct Inner {
            #[garde(skip)]
            pub a: usize,
        }
        #[derive(serde::Serialize, serde::Deserialize, Clone, vespera::Schema, garde::Validate)]
        pub struct T03 {
            #[garde(dive, custom(crate::t03::small))]
            pub w: Inner,
        }
    }
    pub mod routes {
        vespera::schema_type!(T03Dto from crate::t03::models::T03, partial);
    }
    #[test]
    fn agrees() {
        super::agree_on::<models::T03, routes::T03Dto>(|n| format!(r#"{{"w":{{"a":{n}}}}}"#));
    }
}
