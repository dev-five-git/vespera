//! The lints of what `schema_type!` writes around a copied `#[garde(..)]`
//! rule (round 8 of the cycle-2 audit). Round 7 took `#[allow(unused_imports)]`
//! off the imports on the claim that rustc reports no lint in them. Round 8
//! measured it: every token of an emitted rule is read back from text, so it
//! carries the span of the `schema_type!` call with the macro's own expansion
//! mark, and rustc (stable and nightly) and clippy report nothing there,
//! wherever the source struct is and whether the macro is called directly or
//! from a `macro_rules!`.
//!
//! The rules below add what round 8 writes: the names garde binds (the
//! context, a sibling field) kept in a tuple and bound again after the
//! imports, a glob import nothing reads, an import by name nothing reads
//! (`SHADOWED`, which the block's glob import supplies), and a `mod` that gets
//! the module's imports. This file forbids the import lint and denies every
//! warning, so it stops compiling should a lint ever be reported there.

#![forbid(unused_imports)]
#![deny(warnings, unused, unused_qualifications)]

pub mod models {
    use std::cmp::Ordering::*;
    use std::mem::*;

    pub const MAX: usize = 5;
    pub const SHADOWED: usize = 1;
    pub mod inner {
        pub const OTHER: usize = 50;
        pub const SHADOWED: usize = 9;
    }

    pub fn is_less(n: usize) -> bool {
        let (mut a, mut b) = (n, MAX);
        swap(&mut a, &mut b);
        b.cmp(&a) == Less
    }

    pub struct Ctx {
        pub cap: usize,
    }

    #[derive(serde::Deserialize, Clone, garde::Validate)]
    #[garde(context(Ctx as ctx))]
    pub struct Src {
        // Reads the context and a variant through the glob import.
        #[garde(custom(|v: &usize, _: &Ctx| -> garde::Result {
            match v.cmp(&ctx.cap) { Less => Ok(()), _ => Err(garde::Error::new("n")) }
        }))]
        pub n: usize,
        // Reads nothing through it, and a sibling field as it is.
        #[garde(custom(|v: &usize, _: &Ctx| -> garde::Result {
            let under = |low: &usize| is_less(*v) && *low <= *v;
            if under(n) { Ok(()) } else { Err(garde::Error::new("m")) }
        }))]
        pub m: usize,
        // A block's glob import, and a `mod` that glob-imports the module.
        #[garde(custom(|v: &usize, _: &Ctx| -> garde::Result {
            mod at_most {
                use super::*;
                pub fn max(v: usize) -> bool {
                    !matches!(v.cmp(&MAX), Greater)
                }
            }
            let ok = { use self::inner::*; *v < MAX + OTHER + SHADOWED };
            if ok && at_most::max(*n) { Ok(()) } else { Err(garde::Error::new("k")) }
        }))]
        pub k: usize,
        // No closure: the context, a sibling field and a glob's function.
        #[garde(range(max = ctx.cap + *n + size_of::<u8>()))]
        pub r: usize,
    }
}

pub mod routes {
    vespera::schema_type!(Dto from crate::models::Src, ignore);

    macro_rules! dto {
        ($name:ident) => {
            vespera::schema_type!($name from crate::models::Src, ignore);
        };
    }
    pub mod from_a_macro {
        dto!(Dto);
    }
}

#[test]
fn the_dto_agrees_with_the_source() {
    use garde::Validate;
    let ctx = models::Ctx { cap: 5 };
    let mut seen = [false; 2];
    for (n, m, k, r) in [
        (1, 1, 1, 1),
        (5, 1, 1, 1),
        (1, 5, 1, 1),
        (2, 1, 1, 1),
        (1, 1, 63, 1),
        (1, 1, 64, 1),
        (1, 1, 1, 7),
        (1, 1, 1, 8),
        (4, 4, 63, 10),
    ] {
        let body = format!(r#"{{"n":{n},"m":{m},"k":{k},"r":{r}}}"#);
        let source: models::Src = serde_json::from_str(&body).unwrap();
        let dto: routes::Dto = serde_json::from_str(&body).unwrap();
        let from_a_macro: routes::from_a_macro::Dto = serde_json::from_str(&body).unwrap();
        let expected = source.validate_with(&ctx).is_ok();
        seen[usize::from(expected)] = true;
        for dto in [dto.validate_with(&ctx), from_a_macro.validate_with(&ctx)] {
            assert_eq!(
                expected,
                dto.is_ok(),
                "n = {n}, m = {m}, k = {k}, r = {r}: the DTO validator disagrees with the source"
            );
        }
    }
    assert_eq!(
        seen, [true; 2],
        "the probe inputs do not straddle the bounds"
    );
}
