//! Private re-export module used by `vespera_macro`-generated code.
//!
//! When the `validation` feature is enabled, `#[derive(vespera::Schema)]`
//! emits an `impl ::vespera::__validation::garde::Validate` block.  The
//! impl body is a chain on [`Rules`](crate::__validation::Rules) with a call
//! per rule: it applies garde's rule to the field and reports what it says at
//! the field's path.
//!
//! Going through this `__validation` facade keeps two guarantees:
//!
//! 1. **Users never name `garde`.**  A single
//!    `vespera = { features = ["validation"] }` is all the user needs;
//!    the macro never produces `::garde::...` paths in user code, so the
//!    user's `Cargo.toml` doesn't need a `garde` dependency.
//!
//! 2. **Reversibility.**  Should we ever swap the runtime validator (or
//!    build our own), only this module changes — the emitted call sites
//!    stay the same.  Macro expansions in user crates are insulated from
//!    the swap.
//!
//! This module is `pub` because the macro must emit absolute paths
//! through it, but it lives behind `#[doc(hidden)]` and is not part of
//! the stable surface.  External callers must use [`crate::Validated`].

pub use ::garde;

pub use crate::validated::validation_error_body;

/// Compile-time check emitted by `#[route]` for the payload `U` of every
/// `Validated<E<U>>` / `ValidatedWith<C, E<U>>` argument.
///
/// Implemented for every `garde::Validate` type, so it never constrains
/// anything the extractor itself does not; it exists only so a missing impl is
/// reported with vespera's message (attached to a trait vespera owns) instead
/// of an opaque `Handler` trait-bound error at the router.
#[diagnostic::on_unimplemented(
    message = "`{Self}` cannot be validated by `Validated` / `ValidatedWith`: it does not implement `garde::Validate`",
    label = "this payload type has no `garde::Validate` impl",
    note = "`#[derive(Schema)]` generates `garde::Validate` only for a struct with named fields and at least one runtime `#[schema(...)]` rule (e.g. `#[schema(min_length = 1)]`); enums, tuple structs and rule-less structs get none",
    note = "add a `#[schema(...)]` rule, `#[derive(garde::Validate)]` the type yourself, or drop the `Validated` wrapper and take the plain extractor"
)]
pub trait AssertValidate {}

impl<T: garde::Validate + ?Sized> AssertValidate for T {}

/// The payload of a `Validated<E<T>>` argument. To name it is to assert its
/// [`AssertValidate`] impl.
pub struct Payload<T: AssertValidate + ?Sized>(pub core::marker::PhantomData<T>);

/// Conversion of a fractional `#[schema(minimum / maximum)]` bound to a field
/// type the macro cannot see through (`type Count = u32`).
///
/// An integer type rounds inward — `minimum = 0.5` on a `u32` is `1`, never a
/// truncated `0` that would accept a value the document's `minimum: 0.5`
/// excludes — saturating at the type's range (a bound no value reaches is
/// caught first by [`range_unsatisfiable`]); a float type keeps the value,
/// except that an `f32` steps the nearest `f32` to the inside of the bound
/// when it rounds across it (judged on the decimal the document states, so the
/// documented `0.1` stays `0.1f32`).
///
/// [`RangeBound::exact`] carries an integer-literal bound: an integer target
/// takes the literal in its own type (so an out-of-range literal is still the
/// compiler's `overflowing_literals` error), a float target takes it as an
/// `i128` (an unsuffixed `0` never infers as `f64`).
pub trait RangeBound: Sized + PartialOrd {
    /// The type an integer-literal bound is written in for this target.
    type Literal;
    /// The value of the lower bound `bound`.
    fn min(bound: f64) -> Self;
    /// The value of the upper bound `bound`.
    fn max(bound: f64) -> Self;
    /// The value of the integer-literal bound `literal`.
    fn exact(literal: Self::Literal) -> Self;
    /// The value of the integer-literal bound `literal`, loosened to the
    /// documented `bound` (`f64`) when that is looser: past 2^53 the OpenAPI
    /// document can only carry the rounded value, and a client sending that
    /// advertised bound must not be rejected. `lower` names the bound's side
    /// (`minimum` when `true`).
    fn exact_within(literal: Self::Literal, bound: f64, lower: bool) -> Self;
    /// Whether some value of the type satisfies the lower bound `bound`
    /// (an integer type cannot reach `minimum = 300.5` on a `u8`, which
    /// [`RangeBound::min`] would saturate to an admitting `255`).
    fn admits_min(bound: f64) -> bool;
    /// Whether some value of the type satisfies the upper bound `bound`.
    fn admits_max(bound: f64) -> bool;
}

/// The body of a `#[derive(Schema)]` `Validate` impl: a chain with a call per rule, each
/// of which reports a failure at the path of its field.
///
/// rustc checks that body for every type that has a rule, in every build and whether a
/// handler takes the type or not, so a call says no more than it has to: the rule, the
/// field and the bounds. The calls hand the chain on by value: it is what rustc keeps the
/// least about (a `&mut self` is reborrowed by each of them).
pub struct Rules<'a> {
    report: &'a mut garde::Report,
    parent: &'a mut dyn FnMut() -> garde::Path,
    /// See [`Rules::flattened`].
    flattened: bool,
}

/// The [`Rules`] of the value at `parent`.
pub fn rules<'a>(
    report: &'a mut garde::Report,
    parent: &'a mut dyn FnMut() -> garde::Path,
) -> Rules<'a> {
    Rules {
        report,
        parent,
        flattened: false,
    }
}

/// The methods of [`Rules`] that apply the garde rule of their field to its arguments.
macro_rules! rules_of_garde {
    ($($(#[$doc:meta])* $name:ident: $bound:ident of $($module:ident)::+ ($($arg:ident: $ty:ty),*) => $args:expr;)*) => {
        // The value of the last call is dropped: `must_use` would warn in the user's crate.
        #[allow(clippy::return_self_not_must_use)]
        impl Rules<'_> {$(
            $(#[$doc])*
            #[inline]
            pub fn $name<T: garde::rules::$($module)::+::$bound>(
                self,
                name: &'static str,
                value: &T,
                $($arg: $ty),*
            ) -> Self {
                self.checked(name, garde::rules::$($module)::+::apply(value, $args))
            }
        )*}
    };
}

rules_of_garde! {
    /// `min_length` / `max_length`.
    chars: Chars of length::chars (min: usize, max: usize) => (min, max);
    /// `min_length` alone.
    min_chars: Chars of length::chars (min: usize) => (min, usize::MAX);
    /// `min_items` / `max_items`.
    items: Simple of length::simple (min: usize, max: usize) => (min, max);
    /// `min_items` alone.
    min_items: Simple of length::simple (min: usize) => (min, usize::MAX);
    /// `minimum` and `maximum` of an integer.
    range: Bounds of range (min: T::Size, max: T::Size) => (Some(min), Some(max));
    /// The `minimum` of an integer.
    minimum: Bounds of range (min: T::Size) => (Some(min), None);
    /// The `maximum` of an integer.
    maximum: Bounds of range (max: T::Size) => (None, Some(max));
    /// `pattern`.
    pattern: Pattern of pattern (pattern: &'static Pattern) => (pattern,);
    /// `format = "email"`.
    email: Email of email () => ();
    /// `format = "uri"` / `"url"`.
    url: Url of url () => ();
    /// `format = "ipv4"`.
    ipv4: Ip of ip () => (garde::rules::ip::IpKind::V4,);
    /// `format = "ipv6"`.
    ipv6: Ip of ip () => (garde::rules::ip::IpKind::V6,);
    /// `format = "ip"`.
    ip: Ip of ip () => (garde::rules::ip::IpKind::Any,);
}

#[allow(clippy::return_self_not_must_use)] // see `rules_of_garde`
impl Rules<'_> {
    /// Whether the rules that follow report at the parent's own path: those of a flattened
    /// field, and of the field of a transparent struct.
    #[inline]
    pub fn flattened(self, flattened: bool) -> Self {
        Self { flattened, ..self }
    }

    /// Reports what a rule says about the field `name`: passing is one test here, failing
    /// is out of line and cold (`append`). That takes the parts, not `self`: nothing
    /// takes the address of the chain, so it stays in registers.
    #[inline]
    pub fn checked(self, name: &'static str, checked: garde::Result) -> Self {
        if let Err(error) = checked {
            let name = (!self.flattened).then_some(name);
            append(self.report, self.parent, name, error);
        }
        self
    }

    /// `dive`: the rules of the value itself, whose errors stand below the field.
    ///
    /// garde implements `Validate` for `Option`, `Vec` and the maps of such a value, and
    /// adds what leads to it (`[0]`, `["key"]`) to the path.
    #[inline]
    pub fn dive<T: garde::Validate>(
        self,
        name: &'static str,
        value: &T,
        context: &T::Context,
    ) -> Self {
        if self.flattened {
            value.validate_into(context, self.parent, self.report);
        } else {
            // Built by the first error below the field, then kept for the others.
            let mut path = None;
            let mut path = || {
                path.get_or_insert_with(|| (self.parent)().join(name))
                    .clone()
            };
            value.validate_into(context, &mut path, self.report);
        }
        self
    }
}

/// The failure branch of every rule. Non-generic (a `dyn` path builder), so one copy
/// serves every field.
#[cold]
#[inline(never)]
fn append(
    report: &mut garde::Report,
    parent: &mut dyn FnMut() -> garde::Path,
    name: Option<&'static str>,
    error: garde::Error,
) {
    let mut path = parent();
    if let Some(name) = name {
        path = path.join(name);
    }
    report.append(path, error);
}

/// `refusal` when a check that comes before a rule has one, else what the rule says.
#[inline]
pub fn refused_first(refusal: Option<garde::Error>, checked: garde::Result) -> garde::Result {
    refusal.map_or(checked, Err)
}

// The regex of a `#[schema(pattern = "...")]` rule: built by the builder the
// macro checked it with (`vespera_core::pattern::build`: ECMA-262 classes,
// shared limits), on the first value it checks, once per distinct pattern; a
// compile failure does not panic.
mod pattern;
pub use pattern::{PATTERN_DFA_SIZE_LIMIT, Pattern, compile_pattern, ecma_pattern};

/// The error for a fractional `minimum` / `maximum` no value of the field's
/// (aliased) type can satisfy, checked before `garde`'s `range` rule so the
/// saturated bound never admits a value the document excludes; `None` when
/// both bounds are reachable.
///
/// Generic over `garde`'s range `Bounds` like the `range` rule itself, so the
/// field may be an `Option` (any depth, also behind an alias such as
/// `type MaybeCount = Option<u32>`): the bound type is its `Bounds::Size`.
/// Like that rule, an absent value (`None` at any layer) passes: an omitted
/// optional property is valid whatever its bounds.
pub fn range_unsatisfiable<T>(value: &T, min: Option<f64>, max: Option<f64>) -> Option<garde::Error>
where
    T: garde::rules::range::Bounds,
    T::Size: RangeBound,
{
    // The inverted bounds `[MAX, MIN]` reject every present value and pass
    // only `None`, so this is "is a value present" for any `Option` depth.
    if value.validate_bounds(T::MAX, T::MIN).is_ok() {
        return None;
    }
    if let Some(min) = min.filter(|&min| !<T::Size as RangeBound>::admits_min(min)) {
        return Some(garde::Error::new(format!("lower than {min}")));
    }
    max.filter(|&max| !<T::Size as RangeBound>::admits_max(max))
        .map(|max| garde::Error::new(format!("greater than {max}")))
}

/// The error for an alias field whose documented `minimum` / `maximum` pair
/// crosses once rounded to the field type (`minimum = 2.5, maximum = 2.7` on
/// `type Count = u32` is `3..=2`): no value of the type lies in the declared
/// interval, so `garde`'s `range` rule would reject every present value. Checked
/// on the bounds after [`RangeBound`] conversion, after
/// [`range_unsatisfiable`]; `None` when the pair holds a value. An absent value
/// passes, like `garde`'s rule. The pair is the documented `f64` values, so an
/// alias float pair (`2.5..2.7`) that holds `2.6` is accepted.
pub fn range_inverted<T>(value: &T, min: f64, max: f64) -> Option<garde::Error>
where
    T: garde::rules::range::Bounds,
    T::Size: RangeBound,
{
    if value.validate_bounds(T::MAX, T::MIN).is_ok() {
        return None;
    }
    (<T::Size as RangeBound>::min(min) > <T::Size as RangeBound>::max(max)).then(|| {
        garde::Error::new(format!(
            "no value of the field's type lies in [{min}, {max}]"
        ))
    })
}

/// The error for a non-finite value of a float field with a
/// `#[schema(minimum / maximum)]` bound, checked before `garde`'s `range`
/// rule: every comparison with `NaN` is false, so that rule admits `NaN`
/// whatever the bounds (`str::parse::<f64>` behind `Query` / `Form` / `Path`
/// accepts `NaN` and `inf`), while the document's `type: number` excludes it.
///
/// Generic over `garde`'s range `Bounds` like [`range_unsatisfiable`]: an
/// absent value (`None` at any layer) passes, an integer value never fails.
pub fn non_finite<T: garde::rules::range::Bounds>(value: &T) -> Option<garde::Error> {
    // `NaN` is unordered even against itself (`Option`'s order compares the
    // inner value); an infinity lies outside the type's finite `[MIN, MAX]`.
    #[allow(clippy::eq_op)]
    let nan = value.partial_cmp(value).is_none();
    (nan || value.validate_bounds(T::MIN, T::MAX).is_err())
        .then(|| garde::Error::new("not a finite number"))
}

macro_rules! integer_range_bound {
    ($($ty:ty),*) => {$(
        impl RangeBound for $ty {
            type Literal = Self;
            fn exact(literal: Self) -> Self {
                literal
            }
            fn exact_within(literal: Self, bound: f64, lower: bool) -> Self {
                if lower {
                    Ord::min(literal, <Self as RangeBound>::min(bound))
                } else {
                    Ord::max(literal, <Self as RangeBound>::max(bound))
                }
            }
            // `MAX as f64 + 1.0` is exact up to 32 bits and rounds to the
            // power of two `MAX + 1` beyond, so `<` is the exact test.
            #[allow(clippy::cast_precision_loss, clippy::cast_lossless)]
            fn admits_min(bound: f64) -> bool {
                bound.ceil() < Self::MAX as f64 + 1.0
            }
            // `MIN` is zero or a power of two: exact as `f64`.
            #[allow(clippy::cast_precision_loss, clippy::cast_lossless)]
            fn admits_max(bound: f64) -> bool {
                bound.floor() >= Self::MIN as f64
            }
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            fn min(bound: f64) -> Self {
                bound.ceil() as Self
            }
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            fn max(bound: f64) -> Self {
                bound.floor() as Self
            }
        }
    )*};
}

integer_range_bound!(
    i8, i16, i32, i64, i128, isize, u8, u16, u32, u64, u128, usize
);

impl RangeBound for f64 {
    type Literal = i128;
    fn admits_min(_bound: f64) -> bool {
        true
    }
    fn admits_max(_bound: f64) -> bool {
        true
    }
    #[allow(clippy::cast_precision_loss)]
    fn exact(literal: i128) -> Self {
        literal as Self
    }
    // The looser of the literal and the documented `bound`, as for `f32`:
    // past 2^53 the literal rounds to the nearest `f64` and the document's
    // rounded bound can sit on either side of that value.
    #[allow(clippy::cast_precision_loss)]
    fn exact_within(literal: i128, bound: f64, lower: bool) -> Self {
        let literal = literal as Self;
        if lower {
            literal.min(bound)
        } else {
            literal.max(bound)
        }
    }
    fn min(bound: f64) -> Self {
        bound
    }
    fn max(bound: f64) -> Self {
        bound
    }
}

/// Steps the nearest `f32` `value` to the inside of the documented `f64`
/// `bound`: a lower bound is never undershot, an upper bound never overshot.
/// Without the step a bound such as `16777217` or `0.099_999_997_01` rounds to
/// the wrong side of the document, the same error the integer impls avoid by
/// rounding inward.
///
/// The comparison is on the decimal the document states, not the binary value
/// of the nearest `f32`: when the shortest decimal of `value` parses back to
/// `bound` (`0.1` is `0.1f32`), `value` is the documented bound and is kept, so
/// a client sending the documented `0.1` is not rejected by `maximum = 0.1`.
fn inward_f32(value: f32, bound: f64, lower: bool) -> f32 {
    // Cheap test first: a `value` already on the inside is kept whatever its
    // decimal says, so only a `value` on the wrong side is formatted.
    let outside = if lower {
        f64::from(value) < bound
    } else {
        f64::from(value) > bound
    };
    if !outside || shortest_decimal_is(value, bound) {
        value
    } else if lower {
        value.next_up()
    } else {
        value.next_down()
    }
}

/// Whether the shortest decimal of `value` (its `Display`) parses back to
/// `bound`.  Formatted into a stack buffer: an `f32`'s `Display` (never in
/// exponent form) is at most 48 bytes (`-0.` + 45 digits for the smallest
/// subnormal), so the 64-byte buffer always holds it.  Were it ever to
/// overflow, the answer is `false`: the value is then nudged inward, the
/// stricter side.
fn shortest_decimal_is(value: f32, bound: f64) -> bool {
    struct StackBuf {
        buf: [u8; 64],
        len: usize,
    }
    impl std::fmt::Write for StackBuf {
        fn write_str(&mut self, s: &str) -> std::fmt::Result {
            let end = self.len.checked_add(s.len()).ok_or(std::fmt::Error)?;
            self.buf
                .get_mut(self.len..end)
                .ok_or(std::fmt::Error)?
                .copy_from_slice(s.as_bytes());
            self.len = end;
            Ok(())
        }
    }
    let mut out = StackBuf {
        buf: [0; 64],
        len: 0,
    };
    // Only whole `&str`s are copied in, so the prefix is valid UTF-8.
    std::fmt::Write::write_fmt(&mut out, format_args!("{value}")).is_ok()
        && std::str::from_utf8(&out.buf[..out.len]).map(str::parse::<f64>) == Ok(Ok(bound))
}

impl RangeBound for f32 {
    type Literal = i128;
    // A bound past the finite `f32` range saturates to an infinity in
    // `min` / `max`, which would reject every value with "lower than inf".
    fn admits_min(bound: f64) -> bool {
        bound <= f64::from(Self::MAX)
    }
    fn admits_max(bound: f64) -> bool {
        bound >= f64::from(Self::MIN)
    }
    #[allow(clippy::cast_precision_loss)]
    fn exact(literal: i128) -> Self {
        literal as Self
    }
    // The looser of the literal and the documented `bound`, as for the
    // integer impls, rounded to the nearest `f32` and then stepped inward
    // against that value.
    #[allow(clippy::cast_precision_loss, clippy::cast_possible_truncation)]
    fn exact_within(literal: i128, bound: f64, lower: bool) -> Self {
        let literal = literal as f64;
        let looser = if lower {
            literal.min(bound)
        } else {
            literal.max(bound)
        };
        inward_f32(looser as Self, looser, lower)
    }
    #[allow(clippy::cast_possible_truncation)]
    fn min(bound: f64) -> Self {
        inward_f32(bound as Self, bound, true)
    }
    #[allow(clippy::cast_possible_truncation)]
    fn max(bound: f64) -> Self {
        inward_f32(bound as Self, bound, false)
    }
}

#[cfg(test)]
mod tests {
    use super::RangeBound;

    /// Where a rule's error is reported: under the field, at the parent's own path for a
    /// flattened one, and under the field once more for a value below it.
    #[test]
    fn a_failed_rule_is_reported_at_its_path() {
        use garde::{Error, Path, Report};
        struct Line(&'static str);
        impl garde::Validate for Line {
            type Context = ();
            fn validate_into(&self, (): &(), path: &mut dyn FnMut() -> Path, to: &mut Report) {
                super::rules(to, path).chars("sku", &self.0, 1, 9);
            }
        }
        let mut report = Report::new();
        let mut asked = 0;
        let mut parent = || {
            asked += 1;
            Path::new("order")
        };
        super::rules(&mut report, &mut parent)
            .checked("id", Ok(()))
            .checked("id", Err(Error::new("one")))
            .flattened(true)
            .checked("rest", Ok(()))
            .checked("rest", Err(Error::new("two")))
            .dive("rest", &Line(""), &())
            .flattened(false)
            .dive("lines", &vec![Line("a"), Line("")], &())
            .dive("last", &Some(Line("")), &());
        assert_eq!(asked, 5, "a passing rule builds no path");
        let sku = "length is lower than 1";
        assert_eq!(
            report.to_string(),
            format!(
                "order.id: one\norder: two\norder.sku: {sku}\norder.lines[1].sku: {sku}\norder.last.sku: {sku}\n"
            )
        );
    }

    #[test]
    fn a_refusal_comes_before_what_the_rule_says() {
        use garde::Error;
        let (refusal, error) = (|| Some(Error::new("refused")), || Err(Error::new("rule")));
        let says = |refusal, checked| {
            super::refused_first(refusal, checked).map_err(|error| error.to_string())
        };
        assert_eq!(says(None, Ok(())), Ok(()));
        assert_eq!(says(None, error()), Err("rule".to_owned()));
        assert_eq!(says(refusal(), Ok(())), Err("refused".to_owned()));
        assert_eq!(says(refusal(), error()), Err("refused".to_owned()));
    }

    /// Integers round inward (saturating), floats keep the bound.
    #[test]
    fn range_bounds_round_integers_inward() {
        assert_eq!(<u32 as RangeBound>::min(0.5), 1);
        assert_eq!(<u32 as RangeBound>::max(2.5), 2);
        assert_eq!(<i8 as RangeBound>::min(-0.5), 0);
        assert_eq!(<i8 as RangeBound>::max(-0.5), -1);
        assert_eq!(<u8 as RangeBound>::max(300.5), u8::MAX);
        assert_eq!(<u16 as RangeBound>::min(-3.5), 0);
        assert!((<f64 as RangeBound>::min(0.5) - 0.5).abs() < f64::EPSILON);
        assert!((<f64 as RangeBound>::max(2.5) - 2.5).abs() < f64::EPSILON);
        assert!((<f32 as RangeBound>::min(0.5) - 0.5).abs() < f32::EPSILON);
        assert!((<f32 as RangeBound>::max(2.5) - 2.5).abs() < f32::EPSILON);
        assert_eq!(<u8 as RangeBound>::exact(7), 7);
        assert!(<u8 as RangeBound>::admits_min(254.5));
        assert!(!<u8 as RangeBound>::admits_min(255.5));
        assert!(!<u32 as RangeBound>::admits_max(-0.5));
        assert!(<i8 as RangeBound>::admits_max(-127.5));
        assert!(!<i8 as RangeBound>::admits_max(-128.5));
        assert!(!<u64 as RangeBound>::admits_min(
            18_446_744_073_709_551_615.5
        ));
        assert!(<f64 as RangeBound>::admits_min(1e300) && <f64 as RangeBound>::admits_max(-1e300));
        assert!(!<f32 as RangeBound>::admits_min(1e300));
        assert!(!<f32 as RangeBound>::admits_max(-1e300));
        assert!(<f32 as RangeBound>::admits_min(1.0) && <f32 as RangeBound>::admits_max(-1.0));
        assert!(<f32 as RangeBound>::admits_min(f64::from(f32::MAX)));
        assert!(<f32 as RangeBound>::admits_max(f64::from(f32::MIN)));
        assert!(super::range_unsatisfiable(&0u8, Some(1.5), Some(2.5)).is_none());
        // `2.5..2.7` holds no `u32` (`3..=2` once rounded) but holds the `f64` 2.6.
        assert!(super::range_inverted(&0u32, 2.5, 2.7).is_some());
        assert_eq!(
            super::range_inverted(&0u32, 2.5, 2.7).map(|e| e.to_string()),
            Some("no value of the field's type lies in [2.5, 2.7]".to_owned())
        );
        assert!(super::range_inverted(&2.6f64, 2.5, 2.7).is_none());
        assert!(super::range_inverted(&2.7f64, 2.8, 2.5).is_some());
        assert!(super::range_inverted(&2.5f64, 2.5, 2.5).is_none());
        assert!(super::range_inverted(&Some(Some(3u32)), 2.5, 3.5).is_none());
        assert!(super::range_inverted(&None::<u32>, 2.5, 2.7).is_none());
        assert!(super::range_inverted(&2.6f32, 2.5, 2.7).is_none());
        assert!(super::range_inverted(&0u8, 300.5, 2.7).is_some());
        // `Option` layers range as their innermost type, like `garde`'s rule.
        assert!(super::range_unsatisfiable(&Some(Some(0u8)), Some(300.5), None).is_some());
        assert!(super::range_unsatisfiable(&None::<u8>, None, Some(2.5)).is_none());
        // An absent value passes an unsatisfiable bound, like `garde`'s rule.
        assert!(super::range_unsatisfiable(&None::<u8>, Some(300.5), None).is_none());
        assert!(super::range_unsatisfiable(&Some(None::<u32>), None, Some(-0.5)).is_none());
        assert!(super::range_unsatisfiable(&Some(u8::MAX), Some(300.5), None).is_some());
        assert_eq!(
            super::range_unsatisfiable(&0u8, Some(300.5), None).map(|e| e.to_string()),
            Some("lower than 300.5".to_owned())
        );
        assert_eq!(
            super::range_unsatisfiable(&0u32, None, Some(-0.5)).map(|e| e.to_string()),
            Some("greater than -0.5".to_owned())
        );
        assert!(super::non_finite(&f64::NAN).is_some());
        assert!(super::non_finite(&Some(Some(f32::NEG_INFINITY))).is_some());
        assert!(super::non_finite(&None::<f64>).is_none());
        assert!(super::non_finite(&f64::MAX).is_none() && super::non_finite(&u8::MAX).is_none());
        assert!((<f64 as RangeBound>::exact(-3) + 3.0).abs() < f64::EPSILON);
        assert!((<f32 as RangeBound>::exact(100) - 100.0).abs() < f32::EPSILON);
    }

    /// An `f32` bound never lands on the outside of the documented `f64`
    /// bound: the nearest `f32` steps to the inward neighbour when it rounds
    /// across the bound (`16777217` and `0.099_999_997_01` are not `f32` values).
    #[test]
    fn f32_bounds_round_inward() {
        // 16777216 is the nearest f32 to the minimum 16777217: below it, so
        // the bound steps up to 16777218. The maximum keeps 16777216.
        assert_eq!(
            <f32 as RangeBound>::exact_within(16_777_217, 16_777_217.0, true),
            16_777_218.0
        );
        assert_eq!(
            <f32 as RangeBound>::exact_within(16_777_217, 16_777_217.0, false),
            16_777_216.0
        );
        assert_eq!(<f32 as RangeBound>::min(16_777_217.0), 16_777_218.0);
        // 0.09999999404 is the nearest f32 to the minimum 0.099_999_997_01, below
        // it, so the bound steps up to 0.1f32 (0.100000001490116).
        let minimum = <f32 as RangeBound>::min(0.099_999_997_01);
        assert_eq!(minimum, f32::from_bits(0x3DCC_CCCD));
        assert!(f64::from(minimum) >= 0.099_999_997_01);
        // Above the maximum 0.100_000_000_1, 0.1f32 steps down to 0.09999999404.
        // (Its shortest decimal `0.1` is not the documented bound, so the step
        // still applies.)
        let maximum = <f32 as RangeBound>::max(0.100_000_000_1);
        assert_eq!(maximum, f32::from_bits(0x3DCC_CCCC));
        assert!(f64::from(maximum) <= 0.100_000_000_1);
        // A bound that is exact in f32 is kept as it is.
        assert_eq!(<f32 as RangeBound>::max(2.5), 2.5);
        assert_eq!(<f32 as RangeBound>::exact_within(7, 7.0, true), 7.0);
    }

    /// A documented decimal bound whose nearest `f32` is above it (`0.1`
    /// rounds to `0.100000001490116`) keeps that `f32`: the value a client
    /// sends for the documented `0.1` is the bound, not beyond it.
    #[test]
    fn f32_decimal_bounds_keep_the_documented_value() {
        let decimal_tenth = f32::from_bits(0x3DCC_CCCD);
        assert_eq!(<f32 as RangeBound>::max(0.1), decimal_tenth);
        assert_eq!(<f32 as RangeBound>::min(0.1), decimal_tenth);
        assert_eq!(
            <f32 as RangeBound>::exact_within(0, 0.1, false),
            decimal_tenth
        );
        assert_eq!(<f32 as RangeBound>::exact_within(0, 0.1, true), 0.0);
        // The integer-literal rule is unchanged: 16777217 is not an f32, and
        // its minimum is still stepped above the rounded 16777216.
        assert_eq!(<f32 as RangeBound>::min(16_777_217.0), 16_777_218.0);
        assert_eq!(<f32 as RangeBound>::max(16_777_217.0), 16_777_216.0);
        // A decimal whose nearest f32 sits on the inside is untouched.
        assert_eq!(<f32 as RangeBound>::min(0.5), 0.5);
    }

    /// An integer-literal bound keeps the literal, unless the documented
    /// value is looser (past 2^53 the document rounds it).
    #[test]
    fn exact_bounds_loosen_to_the_documented_value() {
        let past_2_pow_53 = 9_007_199_254_740_993_u64;
        let documented = 9_007_199_254_740_992.0;
        assert_eq!(
            <u64 as RangeBound>::exact_within(past_2_pow_53, documented, true),
            9_007_199_254_740_992
        );
        assert_eq!(
            <u64 as RangeBound>::exact_within(past_2_pow_53, documented, false),
            past_2_pow_53
        );
        assert_eq!(<i64 as RangeBound>::exact_within(5, 3.0, true), 3);
        assert_eq!(<i64 as RangeBound>::exact_within(3, 5.0, true), 3);
        assert_eq!(<u8 as RangeBound>::exact_within(5, 7.0, false), 7);
        assert_eq!(<u8 as RangeBound>::exact_within(9, 7.0, false), 9);
        // A float target takes the looser of the literal and the documented
        // bound too: the minimum `0.0` is looser than the literal `7`.
        assert!((<f64 as RangeBound>::exact_within(7, 0.0, true)).abs() < f64::EPSILON);
        assert!((<f64 as RangeBound>::exact_within(7, 0.0, false) - 7.0).abs() < f64::EPSILON);
        // Past 2^53 the literal is the rounded `...992`; the document's
        // `...994` (one ulp up) is the looser maximum and must be admitted.
        let documented = 9_007_199_254_740_994.0;
        assert_eq!(
            <f64 as RangeBound>::exact_within(9_007_199_254_740_993, documented, false),
            documented
        );
        assert_eq!(
            <f64 as RangeBound>::exact_within(-9_007_199_254_740_993, -documented, true),
            -documented
        );
        assert!((<f32 as RangeBound>::exact_within(7, 0.0, false) - 7.0).abs() < f32::EPSILON);
    }
}
