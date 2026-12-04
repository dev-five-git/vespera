//! A fractional `minimum` / `maximum` pair on a type alias the macro cannot see
//! through. Rounded to an integer alias, `2.5..2.7` is `3..=2`: no `u32`
//! lies in it, so every present value is rejected with the crossing message
//! (the range rule alone rejected it with an unexplained "lower than" /
//! "greater than"). The same pair on a float alias keeps its interval and
//! accepts `2.6`.

#![cfg(feature = "validation")]

use ::vespera::__validation::garde::Validate;
use ::vespera::Schema;

type Count = u32;
type Ratio = f64;
type MaybeCount = Option<u32>;

#[derive(Schema, serde::Deserialize)]
#[allow(dead_code)]
struct Crossed {
    #[schema(value_type = u32, minimum = 2.5, maximum = 2.7)]
    count: Count,
}

#[derive(Schema, serde::Deserialize)]
#[allow(dead_code)]
struct CrossedOptional {
    #[schema(value_type = u32, minimum = 2.5, maximum = 2.7)]
    count: MaybeCount,
}

#[derive(Schema, serde::Deserialize)]
#[allow(dead_code)]
struct FloatPair {
    #[schema(value_type = f64, minimum = 2.5, maximum = 2.7)]
    ratio: Ratio,
}

fn messages(report: &::vespera::__validation::garde::Report) -> Vec<String> {
    report
        .iter()
        .map(|(path, e)| format!("{path}: {e}"))
        .collect()
}

/// No `u32` lies in `[2.5, 2.7]`, so each present value is rejected with the
/// crossing message, whatever the value (both ends of the type included).
#[test]
fn an_integer_alias_pair_that_crosses_once_rounded_rejects_every_value() {
    for count in [0, 2, 3, u32::MAX] {
        let report = Crossed { count }.validate().unwrap_err();
        assert_eq!(
            messages(&report),
            ["count: no value of the field's type lies in [2.5, 2.7]"],
            "count = {count}"
        );
    }
}

/// The crossing guard ranges over the innermost type of an `Option` alias: an
/// absent value passes (as `garde`'s range rule does), a present one is rejected.
#[test]
fn an_optional_integer_alias_pair_rejects_present_values_only() {
    assert!(CrossedOptional { count: None }.validate().is_ok());
    let report = CrossedOptional { count: Some(2) }.validate().unwrap_err();
    assert_eq!(
        messages(&report),
        ["count: no value of the field's type lies in [2.5, 2.7]"]
    );
}

/// An `f64` alias keeps `2.5..2.7` as written: `2.6` is inside, and the
/// fractional ends still bound the value.
#[test]
fn a_float_alias_pair_keeps_its_interval() {
    let valid = |ratio| FloatPair { ratio }.validate().is_ok();
    assert!(valid(2.6));
    assert!(valid(2.5));
    assert!(valid(2.7));
    assert!(!valid(2.4), "2.4 < minimum 2.5");
    assert!(!valid(2.75), "2.75 > maximum 2.7");
}
