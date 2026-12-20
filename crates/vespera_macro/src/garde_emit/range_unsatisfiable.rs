//! Checks that a declared range holds a value: a float range whose ends cross
//! (an `f32` compared after its inward rounding), an alias range of two
//! integer literals that cross, and a length window with `min > max`
//! (R83-MR2-M1). The first three return the message of the spanned compile
//! error the emitter reports. An alias pair whose fractional ends cross only
//! once rounded to the field type cannot be seen at compile time, so
//! [`inverted_guard`] emits the runtime check instead. An equal pair is
//! accepted when its bound is representable in the field type (an `f32` bound
//! that rounds past itself is refused, see [`float_range_unsatisfiable`]).

use proc_macro2::TokenStream;
use quote::quote;

use super::{Bound, ExactBounds};

/// The guard `emit_rule_blocks` puts before an alias field's range rule when
/// both documented bounds are present: `range_inverted` rejects a pair that
/// crosses once rounded to the field type. A known numeric type is checked
/// at compile time instead, so it gets no guard (an empty stream).
#[cfg(feature = "validation")]
pub(super) fn inverted_guard(
    kind: Option<&str>,
    minimum: Option<f64>,
    maximum: Option<f64>,
) -> TokenStream {
    let (None, Some(min), Some(max)) = (kind, minimum, maximum) else {
        return TokenStream::new();
    };
    quote! { if let ::std::option::Option::Some(__garde_error) = ::vespera::__validation::range_inverted(__garde_binding, #min, #max) { ::vespera::__validation::report_error(__garde_report, &mut __garde_path, __garde_error); } else }
}

/// The message for a float field (`f32` / `f64`) whose declared interval holds
/// no value. An `f64` is compared as written; an `f32` is compared as the
/// validator sees it, after the inward rounding of [`f32_bound`]. When the
/// declared ends themselves cross (`minimum` above `maximum`) the message says
/// so; when they do not, but the rounded ends do (`minimum = 1.00000001,
/// maximum = 1.00000002` on `f32`, or an equal `16777217` pair, which rounds
/// to `16777218` / `16777216`), the message names the rounding instead. An
/// equal pair whose bound is representable in the field type stays accepted.
#[cfg(feature = "validation")]
pub(super) fn float_range_unsatisfiable(
    kind: Option<&str>,
    minimum: Option<f64>,
    maximum: Option<f64>,
) -> Option<String> {
    let (Some(lower), Some(upper), Some(kind @ ("f32" | "f64"))) = (minimum, maximum, kind) else {
        return None;
    };
    let (low, high) = if kind == "f32" {
        (
            f64::from(f32_bound(lower, Bound::Min)),
            f64::from(f32_bound(upper, Bound::Max)),
        )
    } else {
        (lower, upper)
    };
    (low > high).then(|| {
        if lower > upper {
            format!(
                "`minimum` ({lower}) is above `maximum` ({upper}) for the field type `{kind}`, so no value satisfies the range"
            )
        } else {
            format!(
                "`minimum` ({lower}) and `maximum` ({upper}) leave no `{kind}` value between them once rounded to the field type, so no value satisfies the range"
            )
        }
    })
}

/// The message for an alias field (`type Count = u32`, a type the macro cannot
/// see through) whose two bounds are both integer literals with `minimum`
/// above `maximum`: integer literals compare exactly whatever the alias is, so
/// the interval holds no value. Fractional or float bounds are left to the
/// runtime `range_unsatisfiable` guard.
#[cfg(feature = "validation")]
pub(super) fn literal_range_unsatisfiable(
    kind: Option<&str>,
    exact: &ExactBounds,
) -> Option<String> {
    let (None, Some(lower), Some(upper)) = (kind, exact.minimum.as_ref(), exact.maximum.as_ref())
    else {
        return None;
    };
    (lower > upper).then(|| {
        format!("`minimum` ({lower}) is above `maximum` ({upper}), so no value satisfies the range")
    })
}

/// The message for a length window with no length in it: `min` above `max` of
/// `length::chars` (`min_length` / `max_length`) or `length::simple`
/// (`min_items` / `max_items`).
#[cfg(feature = "validation")]
pub(super) fn inverted_length(
    min: Option<usize>,
    max: Option<usize>,
    min_key: &str,
    max_key: &str,
) -> Option<String> {
    let (Some(lower), Some(upper)) = (min, max) else {
        return None;
    };
    (lower > upper).then(|| {
        format!("`{min_key}` ({lower}) is above `{max_key}` ({upper}), so no value satisfies the length rule")
    })
}

/// The `f32` a float field's bound takes in the emitted validator
/// ([`float_some`]): the nearest `f32` when its shortest decimal is the written
/// bound, else that nearest value stepped inward. Mirrors `float_some`, so the
/// ends compared by [`float_range_unsatisfiable`] are the ones validated.
#[cfg(feature = "validation")]
#[allow(clippy::cast_possible_truncation)]
pub(super) fn f32_bound(v: f64, bound: Bound) -> f32 {
    let nearest = v as f32;
    #[allow(clippy::float_cmp)]
    let round_trips = format!("{nearest}").parse::<f64>() == Ok(v);
    if round_trips {
        return nearest;
    }
    match bound {
        Bound::Min if f64::from(nearest) < v => nearest.next_up(),
        Bound::Max if f64::from(nearest) > v => nearest.next_down(),
        _ => nearest,
    }
}
