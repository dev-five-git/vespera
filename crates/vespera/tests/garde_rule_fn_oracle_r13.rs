//! Differential oracle for the hidden rule functions
//! (`crates/vespera_macro/src/schema_macro/garde_paths/rule_fns.rs`), the
//! cases of cycle 2 round 13: a DTO of a DTO of a source in a private module
//! whose module glob-imports another crate, chains of three DTOs, and the
//! strings and names of a copied rule that are not the macro's.
//!
//! The shape is `garde_rule_fn_oracle.rs`'s. Every rule here names only
//! items the whole crate can read, so each case compiled when the rules were
//! copied (before the functions): the source is in a private module, which
//! a DTO of the first DTO cannot name, so that DTO compiles only when the
//! first DTO kept a function of its own for each rule.

#![allow(
    unused_variables,
    unused_imports,
    dead_code,
    private_interfaces,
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

pub fn error() -> garde::Error {
    garde::Error::new("e")
}

/// `[0, 0, ..]` of `n` elements.
fn zeros(n: usize) -> String {
    format!("[{}]", vec!["0"; n].join(","))
}

/// Fewer than five elements.
pub fn short<V>(v: &Vec<V>, _: &()) -> garde::Result {
    if v.len() < 5 { Ok(()) } else { Err(error()) }
}

/// [`short`] for a map.
pub fn few<K, V>(v: &std::collections::BTreeMap<K, V>, _: &()) -> garde::Result {
    if v.len() < 5 { Ok(()) } else { Err(error()) }
}

/// [`short`] for a list that may be absent.
pub fn short_opt<V>(v: &Option<Vec<V>>, _: &()) -> garde::Result {
    if v.as_ref().map_or(0, Vec::len) < 5 {
        Ok(())
    } else {
        Err(error())
    }
}

// t01: the source module glob-imports another crate. The closure the first
// DTO writes around the source's function says the type of its value; the
// walker read that type as a name the glob may supply (`Vec`, `u8`, round
// 12's placeholder for a field of a parameter's type) and repeated the glob
// import around the closure, a block the first DTO's derive writes no
// function for: the second DTO was refused ("garde path `hidden::T01` names
// an item private to its module"). The closure is now written by the call,
// with the DTO's own field type, after the walker ran. `BTreeMap` is a name
// only the glob supplies.
mod t01 {
    pub mod first {
        mod hidden {
            use std::collections::*;
            #[derive(
                serde::Serialize, serde::Deserialize, Clone, vespera::Schema, garde::Validate,
            )]
            pub struct T01<T> {
                #[garde(custom(crate::short))]
                pub items: Vec<T>,
                #[garde(custom(crate::few))]
                pub map: BTreeMap<String, T>,
                #[garde(custom(crate::short))]
                pub plain: Vec<u8>,
            }
        }
        vespera::schema_type!(T01First from hidden::T01<u8>, partial);
        #[test]
        fn agrees() {
            crate::agree_on::<hidden::T01<u8>, T01First>(crate::t01::body);
        }
    }
    pub mod second {
        vespera::schema_type!(T01Second from crate::t01::first::T01First);
    }
    /// One of the three fields over the bound for each probe above it.
    fn body(n: usize) -> String {
        let at = |field: usize| if n % 3 == field { n } else { 0 };
        let map: Vec<String> = (0..at(1)).map(|key| format!(r#""k{key}":0"#)).collect();
        format!(
            r#"{{"items":{},"map":{{{}}},"plain":{}}}"#,
            super::zeros(at(0)),
            map.join(","),
            super::zeros(at(2))
        )
    }
    #[test]
    fn agrees() {
        super::agree_on::<first::T01First, second::T01Second>(body);
    }
}

// t02: three DTOs in a row, the first two in modules the third cannot name
// through. The first renames a field and wraps two of four (`partial` with a
// list): a wrapped rule becomes a closure over `Vec<u8>` / `Vec<Vec<u16>>`,
// one that stays outside `inner(..)` (`kept`, and `maybe`, an `Option`
// already) stays a path. The second wraps the rest and names the first's
// functions the same way; the third names the second's.
mod t02 {
    pub mod top {
        mod a {
            mod hidden {
                #[derive(
                    serde::Serialize, serde::Deserialize, Clone, vespera::Schema, garde::Validate,
                )]
                pub struct T02<T, U> {
                    #[garde(custom(crate::short))]
                    pub items: Vec<T>,
                    #[garde(custom(crate::short))]
                    pub nested: Vec<Vec<U>>,
                    #[garde(custom(crate::short_opt))]
                    pub maybe: Option<Vec<T>>,
                    #[garde(custom(crate::short))]
                    pub kept: Vec<T>,
                }
            }
            vespera::schema_type!(
                T02First from hidden::T02<u8, u16>,
                partial = ["items", "nested"],
                rename = [("items", "things")]
            );
            #[test]
            fn agrees() {
                crate::agree_on::<hidden::T02<u8, u16>, T02First>(crate::t02::body);
            }
        }
        vespera::schema_type!(T02Second from a::T02First, partial);
        #[test]
        fn agrees() {
            crate::agree_on::<a::T02First, T02Second>(super::body);
        }
    }
    pub mod third {
        vespera::schema_type!(T02Third from crate::t02::top::T02Second);
    }
    /// One of the four fields over the bound for each probe above it.
    fn body(n: usize) -> String {
        let at = |field: usize| if n % 4 == field { n } else { 0 };
        format!(
            r#"{{"items":{},"nested":[{}],"maybe":{},"kept":{}}}"#,
            super::zeros(at(0)),
            vec!["[]"; at(1)].join(","),
            super::zeros(at(2)),
            super::zeros(at(3))
        )
    }
    #[test]
    fn agrees() {
        super::agree_on::<top::T02Second, third::T02Third>(body);
    }
}

// t03: the closure takes the type the call gives the field, whatever the
// call does to the struct around it: a field left out (`omit`), one added
// (`add`), one renamed, and of two `#[cfg]` twins the one the build keeps
// (the other's rules name functions that do not exist, under its `#[cfg]`).
mod t03 {
    pub mod first {
        mod hidden {
            #[derive(
                serde::Serialize, serde::Deserialize, Clone, vespera::Schema, garde::Validate,
            )]
            pub struct T03<T, U> {
                #[cfg(all())]
                #[garde(custom(crate::short))]
                pub items: Vec<T>,
                #[cfg(any())]
                #[garde(custom(crate::never), custom(crate::never))]
                pub items: Vec<T>,
                #[garde(custom(crate::short))]
                pub fixed: Vec<U>,
                #[garde(custom(crate::short))]
                pub gone: Vec<T>,
            }
        }
        vespera::schema_type!(
            T03First from hidden::T03<u8, u16>,
            partial,
            omit = ["gone"],
            rename = [("fixed", "pinned")],
            add = [("extra": u8)]
        );
    }
    pub mod second {
        vespera::schema_type!(T03Second from crate::t03::first::T03First, omit = ["extra"]);
    }
    fn body(n: usize) -> String {
        let (items, fixed) = if n % 2 == 0 { (n, 0) } else { (0, n) };
        format!(
            r#"{{"items":{},"fixed":{},"extra":0}}"#,
            super::zeros(items),
            super::zeros(fixed)
        )
    }
    #[test]
    fn agrees() {
        super::agree_on::<first::T03First, second::T03Second>(body);
    }
}

// t04: `Self` in the type of a field. The source is private to its module,
// so the first DTO keeps functions of its own; the closure takes the DTO's
// field, where `Self` is spelled as the source.
mod t04 {
    pub mod models {
        #[derive(serde::Serialize, serde::Deserialize, Clone, vespera::Schema, garde::Validate)]
        struct Node {
            #[garde(custom(crate::short))]
            pub children: Vec<Self>,
        }
        vespera::schema_type!(T04First from Node, partial);
        pub mod sub {
            vespera::schema_type!(T04Second from super::T04First);
        }
        fn body(n: usize) -> String {
            format!(
                r#"{{"children":[{}]}}"#,
                vec![r#"{"children":[]}"#; n].join(",")
            )
        }
        #[test]
        fn agrees() {
            crate::agree_on::<Node, T04First>(body);
            crate::agree_on::<T04First, sub::T04Second>(body);
        }
    }
}

// t05: a rule without a function (it reads a sibling field) is copied, and
// every word and string of it is the user's: a type named like round 12's
// placeholder (the placeholder was replaced by the field's type inside every
// rule, E0425 `crate::t05::models::u8`), and strings that start like a
// function's name (one that is no identifier was a panic of the macro).
mod t05 {
    pub mod models {
        #[allow(non_camel_case_types)]
        pub type __vespera_field_type = usize;
        #[derive(serde::Serialize, serde::Deserialize, Clone, vespera::Schema, garde::Validate)]
        pub struct T05 {
            #[garde(custom(|v: &usize, _: &()| if *v < 5 { Ok(()) } else { Err(crate::error()) }))]
            pub a: usize,
            #[garde(custom(|v: &u8, _: &()| {
                let limit: __vespera_field_type = *a;
                let texts = ["__vespera_garde_ no identifier", "__vespera_garde_a_0", "__vespera_garde_b_x"];
                if usize::from(*v) + texts.len() <= limit + 100 { Ok(()) } else { Err(crate::error()) }
            }))]
            pub b: u8,
        }
    }
    pub mod routes {
        vespera::schema_type!(T05Dto from crate::t05::models::T05);
    }
    #[test]
    fn agrees() {
        super::agree_on::<models::T05, routes::T05Dto>(|n| format!(r#"{{"a":{n},"b":1}}"#));
    }
}

// t06: `dive` keeps the rules of a wrapped field outside `inner(..)`, so the
// first DTO copies that rule (round 12) and its derive writes a function for
// the copy, which takes the `Option`; the other field's rule is a closure
// over the source's function. The second DTO names both.
mod t06 {
    pub trait Small {
        fn small(&self) -> bool;
    }
    impl Small for first::Inner {
        fn small(&self) -> bool {
            self.a < 5
        }
    }
    impl Small for Option<first::Inner> {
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
    pub mod first {
        #[derive(serde::Serialize, serde::Deserialize, Clone, vespera::Schema, garde::Validate)]
        pub struct Inner {
            #[garde(skip)]
            pub a: usize,
        }
        mod hidden {
            use super::Inner;
            #[derive(
                serde::Serialize, serde::Deserialize, Clone, vespera::Schema, garde::Validate,
            )]
            pub struct T06 {
                #[garde(dive, custom(crate::t06::small))]
                pub w: Inner,
                #[garde(custom(|v: &usize, _: &()| if *v < 5 { Ok(()) } else { Err(crate::error()) }))]
                pub n: usize,
            }
        }
        vespera::schema_type!(T06First from hidden::T06, partial);
        #[test]
        fn agrees() {
            crate::agree_on::<hidden::T06, T06First>(crate::t06::body);
        }
    }
    pub mod second {
        vespera::schema_type!(T06Second from crate::t06::first::T06First);
    }
    fn body(n: usize) -> String {
        if n % 2 == 0 {
            format!(r#"{{"w":{{"a":{n}}},"n":0}}"#)
        } else {
            format!(r#"{{"w":{{"a":0}},"n":{n}}}"#)
        }
    }
    #[test]
    fn agrees() {
        super::agree_on::<first::T06First, second::T06Second>(body);
    }
}

// t07: a rule outside `inner(..)` beside one under it, on a field nothing
// wraps: both are closures in the first DTO (the one outside over the
// field, the one inside over the element the source's closure names).
mod t07 {
    pub mod first {
        mod hidden {
            #[derive(
                serde::Serialize, serde::Deserialize, Clone, vespera::Schema, garde::Validate,
            )]
            pub struct T07 {
                #[garde(
                    custom(crate::short),
                    inner(custom(|v: &u8, _: &()| if *v < 9 { Ok(()) } else { Err(crate::error()) }))
                )]
                pub items: Vec<u8>,
            }
        }
        vespera::schema_type!(T07First from hidden::T07);
    }
    pub mod second {
        vespera::schema_type!(T07Second from crate::t07::first::T07First);
    }
    fn body(n: usize) -> String {
        if n % 2 == 0 {
            format!(r#"{{"items":{}}}"#, super::zeros(n))
        } else {
            format!(r#"{{"items":[{n}]}}"#)
        }
    }
    #[test]
    fn agrees() {
        super::agree_on::<first::T07First, second::T07Second>(body);
    }
}

// t08: `multipart` DTOs carry the rules too (they compile: a multipart DTO
// is read from a form, not from JSON).
#[cfg(feature = "multipart")]
mod t08 {
    pub fn any<V>(_: &V, _: &()) -> garde::Result {
        Ok(())
    }
    pub mod first {
        mod hidden {
            #[derive(
                serde::Serialize, serde::Deserialize, Clone, vespera::Schema, garde::Validate,
            )]
            pub struct T08<T> {
                #[garde(custom(crate::t08::any))]
                pub name: T,
            }
        }
        vespera::schema_type!(T08First from hidden::T08<String>, partial, multipart);
    }
    pub mod second {
        vespera::schema_type!(T08Second from crate::t08::first::T08First, multipart);
    }
}
