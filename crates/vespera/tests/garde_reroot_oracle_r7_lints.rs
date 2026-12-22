//! The lints of the imports `schema_type!` writes around a copied
//! `#[garde(..)]` rule (round 7 of the cycle-2 audit). Round 6 wrote
//! `#[allow(unused_imports)]` on each import, and wrote the imports around
//! every closure of a module with an external glob import: a crate that
//! forbids the lint no longer compiled (E0453, `allow` under `forbid`).
//!
//! The imports carry no attribute now. They are read back from text where the
//! rule is emitted, so they are the macro's own tokens, which rustc reports no
//! lint in: this file denies every warning and forbids the lint, with a rule
//! that reads a name through the glob import, one that reads nothing through
//! it, and one whose imports a block's glob shadows. Should rustc ever report
//! the lint there, this file stops compiling.

#![forbid(unused_imports)]
#![deny(warnings, unused_qualifications)]

pub mod models {
    use std::cmp::Ordering::*;

    pub const MAX: usize = 5;
    pub mod inner {
        pub const OTHER: usize = 50;
    }

    pub fn is_less(n: usize) -> bool {
        n.cmp(&MAX) == Less
    }

    #[derive(serde::Deserialize, Clone, garde::Validate)]
    pub struct Src {
        // Reads a variant through the glob import.
        #[garde(custom(|v: &usize, (): &()| -> garde::Result {
            match v.cmp(&MAX) { Less => Ok(()), _ => Err(garde::Error::new("n")) }
        }))]
        pub n: usize,
        // Reads nothing through it.
        #[garde(custom(|v: &usize, (): &()| -> garde::Result {
            if is_less(*v) { Ok(()) } else { Err(garde::Error::new("m")) }
        }))]
        pub m: usize,
        // A block's glob import: the module's names are imported around the
        // rule, and `OTHER` is read through the block's.
        #[garde(custom(|v: &usize, (): &()| -> garde::Result {
            let ok = { use self::inner::*; *v < MAX + OTHER };
            if ok { Ok(()) } else { Err(garde::Error::new("k")) }
        }))]
        pub k: usize,
    }
}

pub mod routes {
    vespera::schema_type!(Dto from crate::models::Src, ignore);
}

#[test]
fn the_dto_agrees_with_the_source() {
    use garde::Validate;
    let mut seen = [false; 2];
    for (n, m, k) in [
        (1, 1, 1),
        (5, 1, 1),
        (1, 5, 1),
        (1, 1, 54),
        (1, 1, 55),
        (4, 4, 54),
    ] {
        let body = format!(r#"{{"n":{n},"m":{m},"k":{k}}}"#);
        let source: models::Src = serde_json::from_str(&body).unwrap();
        let dto: routes::Dto = serde_json::from_str(&body).unwrap();
        seen[usize::from(source.validate().is_ok())] = true;
        assert_eq!(
            source.validate().is_ok(),
            dto.validate().is_ok(),
            "n = {n}, m = {m}, k = {k}: the DTO validator disagrees with the source"
        );
    }
    assert_eq!(
        seen, [true; 2],
        "the probe inputs do not straddle the bounds"
    );
}
