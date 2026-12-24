//! What a path written in one module means in another: `schema_type!` writes the
//! field types of its source again where the DTO stands, so each has to name
//! there what rustc makes of it in the module of the source.
//!
//! The compiler is the oracle. Every module of `tree` has a `Kind` (or `Round`)
//! of its own, and the generated `From` moves each field of the source into the
//! DTO: a type picked from the wrong module is a type error (E0308), a path to
//! nothing an unresolved name.

// Types no DTO names and glob imports, redundant ones too, are part of what is
// resolved.
#![allow(dead_code, unused_imports, clippy::wildcard_imports)]

use serde::{Serialize, de::DeserializeOwned};
use vespera::schema_type;

#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub struct Kind(pub i8);

pub mod tree {
    #[derive(Clone, serde::Serialize, serde::Deserialize)]
    pub struct Kind(pub u8);

    pub mod shapes {
        #[derive(Clone, serde::Serialize, serde::Deserialize)]
        pub struct Kind(pub u16);
        #[derive(Clone, serde::Serialize, serde::Deserialize)]
        pub struct Round(pub u16);
        pub mod r#type {
            #[derive(Clone, serde::Serialize, serde::Deserialize)]
            pub struct Kind(pub u32);
        }
    }

    /// Functions named like the crate, the modules and the types the module
    /// reads: the head of a path is never a function.
    pub mod handlers {
        use super::shapes;
        use nested::Round;
        use serde_json::Number;
        use shapes::r#type as raw;

        pub mod nested {
            #[derive(Clone, serde::Serialize, serde::Deserialize)]
            pub struct Kind(pub u64);
            #[derive(Clone, serde::Serialize, serde::Deserialize)]
            pub struct Round(pub u64);
        }

        pub fn serde_json() -> u8 {
            1
        }
        pub fn nested() -> u8 {
            2
        }
        pub fn shapes() -> u8 {
            4
        }
        pub fn raw() -> u8 {
            8
        }

        #[derive(Clone, serde::Serialize, serde::Deserialize)]
        pub struct Source {
            pub imported: Number,
            pub written: serde_json::Value,
            pub round: Round,
            pub nested: nested::Kind,
            pub shape: shapes::Kind,
            pub ring: Option<shapes::Round>,
            pub raw: raw::Kind,
            pub parent: super::Kind,
            pub around: self::super::Kind,
            pub root: self::super::super::Kind,
            pub listed: Vec<Option<super::shapes::r#type::Kind>>,
        }
    }

    /// Names that come in through globs, under their name and another one.
    pub mod globbed {
        use super::shapes::*;
        use Kind as Sort;
        use r#type::Kind as Deep;

        #[derive(Clone, serde::Serialize, serde::Deserialize)]
        pub struct Source {
            pub kind: Kind,
            pub sort: Sort,
            pub deep: Deep,
            pub below: r#type::Kind,
        }
    }

    /// An explicit import and an item of the module hide a glob's names.
    pub mod shadowed {
        use super::handlers::nested::Kind;
        use super::shapes::*;

        #[derive(Clone, serde::Serialize, serde::Deserialize)]
        pub struct Round(pub i64);

        #[derive(Clone, serde::Serialize, serde::Deserialize)]
        pub struct Source {
            pub kind: Kind,
            pub round: Round,
            pub below: r#type::Kind,
        }
    }

    /// Modules that glob-import each other.
    pub mod ring {
        pub mod a {
            pub use super::b::*;
            pub use super::c::*;

            #[derive(Clone, serde::Serialize, serde::Deserialize)]
            pub struct Source {
                pub kind: Kind,
                pub round: Round,
            }
        }
        pub mod b {
            pub use super::a::*;
            pub use super::c::*;

            #[derive(Clone, serde::Serialize, serde::Deserialize)]
            pub struct Kind(pub i16);
        }
        pub mod c {
            pub use super::a::*;
            pub use super::b::*;

            #[derive(Clone, serde::Serialize, serde::Deserialize)]
            pub struct Round(pub i16);
        }
    }

    /// A module that hands out the items of another one, under their name and
    /// under a new one.
    pub mod front {
        pub use inner::{Kind, deep::Round as Loop};

        pub(crate) mod inner {
            #[derive(Clone, serde::Serialize, serde::Deserialize)]
            pub struct Kind(pub i32);
            pub mod deep {
                #[derive(Clone, serde::Serialize, serde::Deserialize)]
                pub struct Round(pub i32);
            }
        }

        #[derive(Clone, serde::Serialize, serde::Deserialize)]
        pub struct Source {
            pub kind: Kind,
            pub turn: Loop,
        }
        pub use super::handlers::Source as Renamed;
    }
}

schema_type!(Handlers from crate::tree::handlers::Source, ignore);
schema_type!(Renamed from crate::tree::front::Renamed, ignore);
schema_type!(Globbed from crate::tree::globbed::Source, ignore);
schema_type!(Shadowed from crate::tree::shadowed::Source, ignore);
schema_type!(Ring from crate::tree::ring::a::Source, ignore);
schema_type!(RingAround from crate::tree::ring::b::Source, ignore);
schema_type!(Front from crate::tree::front::Source, ignore);

/// The DTO `D` of the source `S` serializes as `S` does. (That it is made of
/// the fields of `S` as they are is what compiling this file proves.)
fn same<S: DeserializeOwned, D: From<S> + Serialize>(json: &str) {
    let source: S = serde_json::from_str(json).unwrap();
    let expected: serde_json::Value = serde_json::from_str(json).unwrap();
    assert_eq!(serde_json::to_value(D::from(source)).unwrap(), expected);
}

#[test]
fn a_field_keeps_the_type_its_module_gives_it() {
    use tree::{front, globbed, handlers, ring::a as ring, shadowed};
    let fields = r#"{"imported": 1, "written": {"two": 2}, "round": 3, "nested": 4, "shape": 5,
        "ring": 11, "raw": 6, "parent": 7, "around": 8, "root": 9, "listed": [10, null]}"#;
    same::<handlers::Source, Handlers>(fields);
    same::<front::Renamed, Renamed>(fields);
    same::<globbed::Source, Globbed>(r#"{"kind": 1, "sort": 2, "deep": 3, "below": 4}"#);
    same::<shadowed::Source, Shadowed>(r#"{"kind": 1, "round": 2, "below": 3}"#);
    same::<ring::Source, Ring>(r#"{"kind": 1, "round": 2}"#);
    same::<ring::Source, RingAround>(r#"{"kind": 1, "round": 2}"#);
    same::<front::Source, Front>(r#"{"kind": 1, "turn": 2}"#);
    let called = [
        handlers::serde_json(),
        handlers::nested(),
        handlers::shapes(),
        handlers::raw(),
    ];
    assert_eq!(called, [1, 2, 4, 8]);
}
