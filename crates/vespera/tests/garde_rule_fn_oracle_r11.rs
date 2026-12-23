//! Differential oracle for the hidden rule functions
//! (`crates/vespera_macro/src/schema_macro/garde_paths/rule_fns.rs`), the
//! cases of cycle 2 round 11: a DTO of a DTO of a GENERIC source the second
//! module cannot name, and structs whose functions are pasted where a
//! `macro_rules!` of the same name is already declared (a function body, two
//! structs of one module).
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

// t01: a DTO of a `partial` DTO of a generic source in a private module.
// `partial` moves the rule under `inner(..)`, where the first DTO's derive
// writes a function only for a closure that says the element's type. The
// type of `n` names no parameter of the source, so the closure is written
// (round 10 wrote none for a generic source: the second DTO was refused,
// "garde path `hidden::T01` names an item private to its module", where the
// closure used to be copied twice).
mod t01 {
    pub mod first {
        mod hidden {
            const MAX: usize = 5;
            #[derive(
                serde::Serialize, serde::Deserialize, Clone, vespera::Schema, garde::Validate,
            )]
            pub struct T01<T> {
                #[garde(custom(|v: &usize, _: &()| if *v < MAX { Ok(()) } else { Err(crate::error()) }))]
                pub n: usize,
                #[garde(skip)]
                pub t: T,
            }
        }
        vespera::schema_type!(T01First from hidden::T01<u8>, partial);
        #[test]
        fn agrees() {
            crate::agree_on::<hidden::T01<u8>, T01First>(|n| format!(r#"{{"n":{n},"t":1}}"#));
        }
    }
    pub mod second {
        vespera::schema_type!(T01Second from crate::t01::first::T01First);
    }
    #[test]
    fn agrees() {
        super::agree_on::<first::T01First, second::T01Second>(|n| format!(r#"{{"n":{n},"t":1}}"#));
    }
}

// t02: the same chain for a rule the generic source writes under
// `inner(..)`: the element's type is the one the source's closure says.
mod t02 {
    pub mod first {
        mod hidden {
            const MAX: usize = 5;
            #[derive(
                serde::Serialize, serde::Deserialize, Clone, vespera::Schema, garde::Validate,
            )]
            pub struct T02<T> {
                #[garde(inner(custom(|v: &usize, _: &()| if *v < MAX { Ok(()) } else { Err(crate::error()) })))]
                pub n: Vec<usize>,
                #[garde(skip)]
                pub t: T,
            }
        }
        vespera::schema_type!(T02First from hidden::T02<u8>);
        #[test]
        fn agrees() {
            crate::agree_on::<hidden::T02<u8>, T02First>(|n| format!(r#"{{"n":[{n}],"t":1}}"#));
        }
    }
    pub mod second {
        vespera::schema_type!(T02Second from crate::t02::first::T02First);
    }
    #[test]
    fn agrees() {
        super::agree_on::<first::T02First, second::T02Second>(|n| {
            format!(r#"{{"n":[{n}],"t":1}}"#)
        });
    }
}

// t03: each derive declares its pasting macro in an unnamed constant of its
// own: two structs of one module, and a struct declared in a function body
// (whose `impl` in that constant is local to the function: no
// `non_local_definitions`), do not see each other's.
mod t03 {
    #![deny(non_local_definitions, unused_macros, unused_macro_rules)]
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
        #[garde(custom(under))]
        pub n: usize,
    }
    #[derive(serde::Deserialize, Clone, vespera::Schema, garde::Validate)]
    pub struct T03Twin {
        #[garde(custom(|v: &usize, c: &()| {
            macro_rules! __vespera_rule_fn { ($v:expr, $c:expr) => { under($v, $c) }; }
            __vespera_rule_fn!(v, c)
        }))]
        pub n: usize,
    }
    pub mod routes {
        vespera::schema_type!(Dto from crate::t03::T03, ignore);
        vespera::schema_type!(TwinDto from crate::t03::T03Twin, ignore);
    }
    #[test]
    fn agrees() {
        use garde::Validate;
        super::agree_on::<T03, routes::Dto>(|n| format!(r#"{{"n":{n}}}"#));
        super::agree_on::<T03Twin, routes::TwinDto>(|n| format!(r#"{{"n":{n}}}"#));

        #[derive(serde::Deserialize, vespera::Schema, garde::Validate)]
        struct Local {
            #[garde(custom(under))]
            n: usize,
        }
        assert!(Local { n: 1 }.validate().is_ok());
        assert!(Local::__vespera_garde_n_0(&9, &&&()).is_err());
    }
}
