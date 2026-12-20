use syn::{GenericArgument, PathArguments, Type, punctuated::Punctuated, token::Comma};

use super::type_groups::strip_type_groups;
use crate::parser::{ident_is, ident_text};

/// The extractor a handler argument documents: `ty` with every
/// `Validated<E>` / `ValidatedWith<C, E>`, `Result<E, Rejection>`,
/// `axum_extra::extract::WithRejection<E, R>` and
/// `axum_extra::extract::Cached<E>` wrapper removed (in any nesting). A
/// `Result` / `WithRejection` argument only changes how the rejection is
/// answered and `Cached` only memoizes the extraction: the request still
/// carries — and is documented with — what `E` extracts. `Option<E>` is kept:
/// it changes requiredness, so each caller unwraps it itself.
pub fn request_extractor(mut ty: &Type) -> &Type {
    ty = strip_type_groups(ty);
    while let Some(inner) = peel_wrapper(ty, true) {
        ty = strip_type_groups(inner);
    }
    ty
}

/// The last path segment of `ty` (groups stripped) with its unraw'd name,
/// read with one `to_string` (every wrapper check of a type shares it).
fn last_segment(ty: &Type) -> Option<(&syn::TypePath, &syn::PathSegment, String)> {
    let Type::Path(type_path) = strip_type_groups(ty) else {
        return None;
    };
    let segment = type_path.path.segments.last()?;
    Some((type_path, segment, ident_text(&segment.ident)))
}

/// The angle-bracketed arguments of `segment`.
fn segment_args(segment: &syn::PathSegment) -> Option<&Punctuated<GenericArgument, Comma>> {
    match &segment.arguments {
        PathArguments::AngleBracketed(args) => Some(&args.args),
        _ => None,
    }
}

/// What one wrapper of `ty` hands on: the extractor of `Validated<E>` /
/// `ValidatedWith<C, E>` (when `validated`), else `E` of a [`transparent_inner`]
/// wrapper. The wrapper is told by the last segment's name, read once.
fn peel_wrapper(ty: &Type, validated: bool) -> Option<&Type> {
    let (type_path, segment, name) = last_segment(ty)?;
    let args = segment_args(segment)?;
    match name.as_str() {
        "Validated" if validated => as_type(args.first()),
        "ValidatedWith" if validated => as_type(args.last()),
        "Result" => is_prelude_result(type_path)
            .then_some(args)
            .filter(|args| args.len() == 2)
            .and_then(|args| as_type(args.first())),
        "WithRejection" | "Cached" => as_type(args.first()),
        _ => None,
    }
}

/// `E` of a wrapper that extracts exactly what `E` extracts: `Result<E, _>`,
/// `WithRejection<E, R>` and `Cached<E>` (their FIRST type argument).
#[cfg(feature = "validation")]
fn transparent_inner(ty: &Type) -> Option<&Type> {
    peel_wrapper(ty, false)
}

/// `ty` with every [`transparent_inner`] wrapper removed (`Validated` kept).
#[cfg(feature = "validation")]
fn strip_transparent(mut ty: &Type) -> &Type {
    while let Some(inner) = transparent_inner(ty) {
        ty = inner;
    }
    ty
}

/// Whether the path whose last segment is `Result` is the prelude `Result`:
/// a bare `Result` or `std::result::Result` / `core::result::Result` (a
/// one-argument `io::Result<T>`-style alias is not, see the callers' argument
/// count check).
fn is_prelude_result(type_path: &syn::TypePath) -> bool {
    if type_path.qself.is_some() {
        return false;
    }
    let segments = &type_path.path.segments;
    match segments.len() {
        1 => type_path.path.leading_colon.is_none(),
        3 => {
            let krate = ident_text(&segments[0].ident);
            (krate == "std" || krate == "core") && ident_is(&segments[1].ident, "result")
        }
        _ => false,
    }
}

/// Return true when the type is a `Validated<...>` or `ValidatedWith<..., ...>`
/// extractor wrapper, also behind `Cached<..>` (which passes the validation
/// rejection — the `422` — through unchanged). `Option<Validated<..>>` is not
/// an extractor: `Validated` has no `Optional*` impl, so it never compiles.
pub(super) fn is_validated_type(mut ty: &Type) -> bool {
    while let Some(inner) = extractor_inner_type(ty, "Cached") {
        ty = inner;
    }
    validated_inner_type(ty).is_some()
}

/// The extractor wrapped by `Validated<T>` (its first generic argument) or by
/// `ValidatedWith<C, T>` (its LAST generic argument — the first one is the
/// validation context, which never reaches the wire).
pub(super) fn validated_inner_type(ty: &Type) -> Option<&Type> {
    let (_, segment, name) = last_segment(ty)?;
    let args = segment_args(segment)?;
    match name.as_str() {
        "Validated" => as_type(args.first()),
        "ValidatedWith" => as_type(args.last()),
        _ => None,
    }
}

/// Payload-carrying extractors that `vespera::Validated` / `ValidatedWith`
/// support out of the box (`ValidatePayloadWith` impls in `vespera`).
#[cfg(feature = "validation")]
const PAYLOAD_EXTRACTORS: [&str; 6] = [
    "Json",
    "Form",
    "Query",
    "Path",
    "TypedMultipart",
    "TypedMultipartWithLimits",
];

/// The validated payload `U` of a `Validated<E<U>>` / `ValidatedWith<C, E<U>>`
/// argument, where `E` is one of the built-in payload extractors. A custom
/// extractor (the user's own `ValidatePayload` impl) yields `None` — its
/// payload type cannot be named syntactically.
#[cfg(feature = "validation")]
pub fn validated_payload_type(ty: &Type) -> Option<&Type> {
    // `Result<Validated<E<U>>, _>` / `WithRejection<Validated<E<U>>, R>` still
    // validate `U` (only the rejection is answered differently).
    let extractor = validated_inner_type(strip_transparent(ty))?;
    let (_, segment, name) = last_segment(extractor)?;
    PAYLOAD_EXTRACTORS
        .contains(&name.as_str())
        .then(|| as_type(segment_args(segment)?.first()))
        .flatten()
}

/// Extract the first generic type argument from an extractor by final path segment.
pub(super) fn extractor_inner_type<'a>(ty: &'a Type, extractor: &str) -> Option<&'a Type> {
    as_type(extractor_args(ty, extractor)?.first())
}

/// The angle-bracketed generic arguments of `ty` when its final path segment
/// is `extractor`.
fn extractor_args<'a>(
    ty: &'a Type,
    extractor: &str,
) -> Option<&'a Punctuated<GenericArgument, Comma>> {
    let Type::Path(type_path) = strip_type_groups(ty) else {
        return None;
    };
    let segment = type_path.path.segments.last()?;
    if !ident_is(&segment.ident, extractor) {
        return None;
    }
    segment_args(segment)
}

/// `Some(ty)` when `arg` is a type argument (not a lifetime / const).
const fn as_type(arg: Option<&GenericArgument>) -> Option<&Type> {
    match arg {
        Some(GenericArgument::Type(inner_ty)) => Some(inner_ty),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;

    #[rstest]
    #[case::validated("vespera::Validated<axum::Json<User>>", "axum :: Json < User >")]
    #[case::validated_with("ValidatedWith<Ctx, Json<User>>", "Json < User >")]
    #[case::validated_with_qualified(
        "vespera::ValidatedWith<crate::Ctx, axum::extract::Query<Filter>>",
        "axum :: extract :: Query < Filter >"
    )]
    fn unwraps_validated_inner_extractor(#[case] src: &str, #[case] expected: &str) {
        let ty: Type = syn::parse_str(src).unwrap();
        assert!(is_validated_type(&ty));
        let inner = request_extractor(&ty);
        assert_eq!(quote::quote!(#inner).to_string(), expected);
    }

    #[rstest]
    #[case::result("Result<Json<User>, JsonRejection>", "Json < User >")]
    #[case::std_result("std::result::Result<Query<F>, R>", "Query < F >")]
    #[case::core_result("::core::result::Result<Path<u32>, R>", "Path < u32 >")]
    #[case::result_validated("Result<Validated<Json<U>>, R>", "Json < U >")]
    #[case::validated_result("Validated<Result<Json<U>, R>>", "Json < U >")]
    #[case::option_kept("Option<Json<U>>", "Option < Json < U > >")]
    #[case::one_argument_alias("io::Result<Json<U>>", "io :: Result < Json < U > >")]
    #[case::bare_one_argument("Result<Json<U>>", "Result < Json < U > >")]
    #[case::leading_colon_bare("::Result<Json<U>, R>", ":: Result < Json < U > , R >")]
    #[case::other_crate(
        "my::result::Result<Json<U>, R>",
        "my :: result :: Result < Json < U > , R >"
    )]
    #[case::qself(
        "<T as Tr>::Result<Json<U>, R>",
        "< T as Tr > :: Result < Json < U > , R >"
    )]
    #[case::lifetime_first("Result<'a, R>", "Result < 'a , R >")]
    #[case::reference("&Json<U>", "& Json < U >")]
    #[case::with_rejection("WithRejection<Json<U>, ApiError>", "Json < U >")]
    #[case::with_rejection_qualified(
        "axum_extra::extract::WithRejection<Query<F>, ApiError>",
        "Query < F >"
    )]
    #[case::cached("axum_extra::extract::Cached<Path<u32>>", "Path < u32 >")]
    #[case::cached_with_rejection_validated(
        "Cached<WithRejection<Validated<Form<U>>, R>>",
        "Form < U >"
    )]
    #[case::bare_with_rejection("WithRejection", "WithRejection")]
    #[case::cached_lifetime("Cached<'a>", "Cached < 'a >")]
    fn request_extractor_unwraps_result_and_validated(#[case] src: &str, #[case] expected: &str) {
        let ty: Type = syn::parse_str(src).unwrap();
        let inner = request_extractor(&ty);
        assert_eq!(quote::quote!(#inner).to_string(), expected);
    }

    #[cfg(feature = "validation")]
    #[rstest]
    #[case::result_validated_json("Result<Validated<Json<User>>, R>", Some("User"))]
    #[case::json("Validated<Json<User>>", Some("User"))]
    #[case::form("Validated<axum::Form<User>>", Some("User"))]
    #[case::query("ValidatedWith<Ctx, Query<Filter>>", Some("Filter"))]
    #[case::path("Validated<Path<(i64, String)>>", Some("(i64 , String)"))]
    #[case::multipart("Validated<TypedMultipart<Upload>>", Some("Upload"))]
    #[case::multipart_with_limits(
        "Validated<TypedMultipartWithLimits<Upload, 1024, 8>>",
        Some("Upload")
    )]
    #[case::custom_extractor("Validated<MyExtractor<User>>", None)]
    #[case::with_rejection_validated("WithRejection<Validated<Json<User>>, R>", Some("User"))]
    #[case::cached_result_validated("Cached<Result<Validated<Query<F>>, R>>", Some("F"))]
    #[case::not_validated("Json<User>", None)]
    fn finds_validated_payload(#[case] src: &str, #[case] expected: Option<&str>) {
        let ty: Type = syn::parse_str(src).unwrap();
        let payload = validated_payload_type(&ty).map(|p| quote::quote!(#p).to_string());
        assert_eq!(payload.as_deref(), expected);
    }

    #[rstest]
    #[case::reference("&str")]
    #[case::bare("Validated")]
    #[case::lifetime("Validated<'static>")]
    #[case::bare_with("ValidatedWith")]
    #[case::with_lifetime_last("ValidatedWith<Ctx, 'static>")]
    #[case::with_empty("ValidatedWith<>")]
    #[case::plain_json("Json<User>")]
    fn rejects_non_validated_shapes(#[case] src: &str) {
        let ty: Type = syn::parse_str(src).unwrap();
        assert!(validated_inner_type(&ty).is_none());
        assert!(!is_validated_type(&ty));
        assert!(std::ptr::eq(request_extractor(&ty), &raw const ty));
    }

    /// `Cached` passes the `Validated` rejection (`422`) through; `Option`
    /// cannot wrap `Validated` (no `Optional*` impl), so it is not unwrapped.
    #[rstest]
    #[case::cached("Cached<Validated<Query<F>>>", true)]
    #[case::option("Option<Validated<Query<F>>>", false)]
    #[case::nested_cached("Cached<Cached<ValidatedWith<C, Query<F>>>>", true)]
    #[case::cached_plain("Cached<Query<F>>", false)]
    fn validated_behind_cached(#[case] src: &str, #[case] expected: bool) {
        let ty: Type = syn::parse_str(src).unwrap();
        assert_eq!(is_validated_type(&ty), expected);
    }
}
