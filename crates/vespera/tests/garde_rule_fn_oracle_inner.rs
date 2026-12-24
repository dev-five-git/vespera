//! Differential oracle for the hidden rule functions
//! (`crates/vespera_macro/src/schema_macro/garde_paths/rule_fns.rs`): rules
//! under `inner(..)`, whose value the field's type shows, and the one string
//! in a rule that is the macro's.
//!
//! The shape is `garde_rule_fn_oracle_r13.rs`'s: a source in a private module,
//! a DTO of it, and a DTO of that DTO, which cannot name the source and
//! compiles only when the first DTO kept a function of its own for each rule.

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

/// The DTO and the source report the same failures for every probe input, and
/// the source accepts some of them and rejects others. `body` writes the JSON
/// of the probe `n`.
fn agree_on<S, D>(body: impl Fn(usize) -> String)
where
    S: DeserializeOwned + garde::Validate<Context = ()>,
    D: DeserializeOwned + garde::Validate<Context = ()>,
{
    let failures =
        |report: Result<(), garde::Report>| report.err().map(|report| report.to_string());
    let mut seen = [false; 2];
    for n in [0usize, 1, 2, 3, 4, 5, 6, 7, 8, 9, 50] {
        let body = body(n);
        let source: S = serde_json::from_str(&body).unwrap();
        let dto: D = serde_json::from_str(&body).unwrap();
        let expected = failures(source.validate());
        seen[usize::from(expected.is_none())] = true;
        assert_eq!(expected, failures(dto.validate()), "n = {n}: {body}");
    }
    assert_eq!(
        seen, [true; 2],
        "the probe inputs do not straddle the bound"
    );
}

/// Less than five.
pub fn small<V: Copy + Into<u64>>(v: &V) -> garde::Result {
    let v: u64 = (*v).into();
    if v < 5 {
        Ok(())
    } else {
        Err(garde::Error::new(format!("{v} is not small")))
    }
}

// e01: every way to write a rule under `inner(..)`, in a module that is
// private and glob-imports another crate. The annotated closure came with that
// glob import around it, so the first DTO kept no function for it and the
// second was refused ("garde path `hidden::E01` names an item private to its
// module"); a path and a closure without an annotation had no function at all,
// so the private names they read (`check`, `MAX`) refused the first DTO too.
mod e01 {
    pub mod first {
        mod hidden {
            use std::collections::*;
            const MAX: u8 = 5;
            fn check(v: &u8, _: &()) -> garde::Result {
                if *v < MAX {
                    Ok(())
                } else {
                    Err(garde::Error::new("not below MAX"))
                }
            }
            #[derive(
                serde::Serialize, serde::Deserialize, Clone, vespera::Schema, garde::Validate,
            )]
            pub struct E01 {
                #[garde(inner(custom(|v: &u8, _: &()| check(v, &()))))]
                pub annotated: Vec<u8>,
                #[garde(inner(custom(check)))]
                pub path: Option<u8>,
                #[garde(inner(inner(custom(|v, _| if MAX > 9 { Ok(()) } else { check(v, &()) }))))]
                pub nested: Option<[u8; 2]>,
                #[garde(length(max = 3), inner(custom(move |v, _| check(v, &()))))]
                pub boxed: Box<[u8]>,
            }
        }
        vespera::schema_type!(E01First from hidden::E01, partial);
        #[test]
        fn agrees() {
            crate::agree_on::<hidden::E01, E01First>(crate::e01::body);
        }
    }
    pub mod second {
        vespera::schema_type!(E01Second from crate::e01::first::E01First, omit = ["boxed"]);
    }
    pub mod third {
        vespera::schema_type!(E01Third from crate::e01::second::E01Second, partial);
    }
    /// One of the four fields holds the probe.
    fn body(n: usize) -> String {
        let at = |field: usize| if n % 4 == field { n } else { 0 };
        format!(
            r#"{{"annotated":[0,{}],"path":{},"nested":[{},0],"boxed":[{}]}}"#,
            at(0),
            at(1),
            at(2),
            at(3)
        )
    }
    /// [`body`] with nothing wrong in the field the second DTO leaves out.
    fn shared(n: usize) -> String {
        body(if n % 4 == 3 { 0 } else { n })
    }
    #[test]
    fn agrees() {
        super::agree_on::<first::E01First, second::E01Second>(shared);
        super::agree_on::<second::E01Second, third::E01Third>(shared);
    }
}

// e02: the type of the field is an alias, so only the closure says what an
// element is: the first DTO repeats that type, which it names by its path
// (the glob import may supply `u16` as little as `Tag`).
mod e02 {
    pub mod first {
        #[derive(serde::Serialize, serde::Deserialize, Clone, vespera::Schema)]
        pub struct Tag {
            pub n: u16,
        }
        pub type Tags = Vec<Tag>;
        pub type Counts = Vec<u16>;
        mod hidden {
            use super::{Counts, Tag, Tags};
            use std::collections::*;
            #[derive(
                serde::Serialize, serde::Deserialize, Clone, vespera::Schema, garde::Validate,
            )]
            pub struct E02 {
                #[garde(inner(custom(|v: &Tag, _: &()| crate::small(&v.n))))]
                #[schema(value_type = Vec<Tag>)]
                pub tags: Tags,
                #[garde(inner(custom(|v: &u16, _| crate::small(v))))]
                #[schema(value_type = Vec<u16>)]
                pub counts: Counts,
            }
        }
        vespera::schema_type!(E02First from hidden::E02, partial);
        #[test]
        fn agrees() {
            crate::agree_on::<hidden::E02, E02First>(crate::e02::body);
        }
    }
    pub mod second {
        vespera::schema_type!(E02Second from crate::e02::first::E02First);
    }
    fn body(n: usize) -> String {
        let (tag, count) = if n % 2 == 0 { (n, 0) } else { (0, n) };
        format!(r#"{{"tags":[{{"n":0}},{{"n":{tag}}}],"counts":[{count},0]}}"#)
    }
    #[test]
    fn agrees() {
        super::agree_on::<first::E02First, second::E02Second>(body);
    }
}

// e03: a generic source whose closure names its parameter. The first DTO is
// declared for `u8`, where `&T` means nothing: it named the function of the
// source by its path, for which its own derive wrote none.
mod e03 {
    pub mod first {
        mod hidden {
            #[derive(
                serde::Serialize, serde::Deserialize, Clone, vespera::Schema, garde::Validate,
            )]
            pub struct E03<T: Copy + Into<u64>> {
                #[garde(inner(custom(|v: &T, _: &()| crate::small(v))))]
                pub items: Vec<T>,
                #[garde(inner(inner(custom(|v: &T, _| crate::small(v)))))]
                pub nested: Vec<Option<T>>,
            }
        }
        vespera::schema_type!(E03First from hidden::E03<u8>, partial = ["items"]);
        #[test]
        fn agrees() {
            crate::agree_on::<hidden::E03<u8>, E03First>(crate::e03::body);
        }
    }
    pub mod second {
        vespera::schema_type!(E03Second from crate::e03::first::E03First, partial);
    }
    fn body(n: usize) -> String {
        let (item, nested) = if n % 2 == 0 { (n, 0) } else { (0, n) };
        format!(r#"{{"items":[{item}],"nested":[null,{nested}]}}"#)
    }
    #[test]
    fn agrees() {
        super::agree_on::<first::E03First, second::E03Second>(body);
    }
}

// e04: a rule that is copied (it reads a sibling field) hands a function of
// the user's the very name of a hidden function of its own field. The string
// was replaced by a path to that function, which exists for no such rule
// (E0599), and the message of the failure would have been another one.
mod e04 {
    pub mod models {
        pub fn below(v: &usize, max: usize, message: &str) -> garde::Result {
            if *v < max {
                Ok(())
            } else {
                Err(garde::Error::new(message.to_string()))
            }
        }
        #[derive(serde::Serialize, serde::Deserialize, Clone, vespera::Schema, garde::Validate)]
        pub struct E04 {
            #[garde(custom(|v: &usize, _: &()| below(v, *max, "__vespera_garde_n_0")))]
            #[garde(custom(|v: &usize, _: &()| below(v, 9, "__vespera_garde_n_1")))]
            pub n: usize,
            #[garde(range(min = 5))]
            pub max: usize,
        }
    }
    pub mod routes {
        vespera::schema_type!(E04Dto from crate::e04::models::E04);
    }
    #[test]
    fn agrees() {
        super::agree_on::<models::E04, routes::E04Dto>(|n| format!(r#"{{"n":{n},"max":5}}"#));
    }
}
