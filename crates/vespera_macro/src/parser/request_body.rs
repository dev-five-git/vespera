use std::collections::{BTreeMap, HashSet};

use syn::{FnArg, PatType, Type, ext::IdentExt};
use vespera_core::route::{MediaType, RequestBody};
use vespera_core::schema::{Schema, SchemaRef, SchemaType};

use super::{extractors::request_extractor, response::Shadows, schema::parse_type_to_schema_ref};
use crate::schema_macro::type_utils::option_inner;

fn is_string_like(ty: &Type) -> bool {
    match ty {
        Type::Path(type_path) => type_path
            .path
            .segments
            .last()
            .is_some_and(|seg| seg.ident.unraw() == "String" || seg.ident.unraw() == "str"),
        Type::Reference(type_ref) => is_string_like(&type_ref.elem),
        _ => false,
    }
}

/// Generic single-type body extractors: `(extractor ident, media type)`.
///
/// Each entry maps `Extractor<T>` to a request body whose only content entry is
/// `media type` holding `T`'s schema.
const GENERIC_BODY_EXTRACTORS: [(&str, &str); 4] = [
    ("Json", "application/json"),
    ("Form", "application/x-www-form-urlencoded"),
    ("TypedMultipart", "multipart/form-data"),
    // `TypedMultipartWithLimits<T, MAX_TOTAL_BYTES, MAX_FIELDS>`: the body
    // type is the first generic argument; the const limits never reach the
    // wire.
    ("TypedMultipartWithLimits", "multipart/form-data"),
];

/// Build a required `RequestBody` carrying exactly one media type entry.
fn single_content_body(media_type: &str, schema: SchemaRef) -> RequestBody {
    let mut content = BTreeMap::new();
    content.insert(
        media_type.to_string(),
        MediaType {
            schema: Some(schema),
            example: None,
            examples: None,
            encoding: None,
        },
    );
    RequestBody {
        description: None,
        required: Some(true),
        content,
    }
}

/// First angle-bracketed generic argument of `segment`, if it is a type.
fn first_generic_type(segment: &syn::PathSegment) -> Option<&Type> {
    let syn::PathArguments::AngleBracketed(args) = &segment.arguments else {
        return None;
    };
    match args.args.first() {
        Some(syn::GenericArgument::Type(inner_ty)) => Some(inner_ty),
        _ => None,
    }
}

/// True for the raw-bytes body extractors (`Bytes`, `BytesMut`, `Body`) —
/// documented as `application/octet-stream` binary. (`Vec<u8>` is not an
/// axum extractor.)
fn is_bytes_extractor(segment: &syn::PathSegment) -> bool {
    matches!(segment.arguments, syn::PathArguments::None)
        && matches!(
            segment.ident.unraw().to_string().as_str(),
            "Bytes" | "BytesMut" | "Body"
        )
}

/// Analyze function signature and extract `RequestBody`
pub fn parse_request_body(
    arg: &FnArg,
    known_schemas: &HashSet<&str>,
    struct_definitions: &std::collections::HashMap<&str, &str>,
) -> Option<RequestBody> {
    match arg {
        FnArg::Receiver(_) => None,
        FnArg::Typed(PatType { ty, .. }) => {
            body_for_type(ty.as_ref(), known_schemas, struct_definitions)
        }
    }
}

fn body_for_type(
    ty: &Type,
    known_schemas: &HashSet<&str>,
    struct_definitions: &std::collections::HashMap<&str, &str>,
) -> Option<RequestBody> {
    let ty = request_extractor(ty);
    // `Option<Json<T>>` (and any optional body extractor) accepts a missing
    // body, so the request body is documented as not required.
    if let Some(inner) = option_inner(ty) {
        let mut body = body_for_type(inner, known_schemas, struct_definitions)?;
        body.required = Some(false);
        return Some(body);
    }
    if let Type::Path(type_path) = ty {
        // Check the last segment (handles both Json<T> and vespera::axum::Json<T>)
        let segment = type_path.path.segments.last()?;
        let ident = &segment.ident;
        // A user type named like an axum wrapper is not the wrapper (an
        // external-rooted path such as `axum::body::Body` still is).
        let shadows = Shadows {
            known_schemas,
            struct_definitions,
        };

        // Json<T> / Form<T> / TypedMultipart<T> → single media-type request body
        if let Some(media_type) = GENERIC_BODY_EXTRACTORS
            .iter()
            .find_map(|(name, media_type)| (ident.unraw() == name).then_some(*media_type))
            && let Some(inner_ty) = first_generic_type(segment)
            && !shadows.names_user_type(ty)
        {
            // Request view: types whose deserialized shape differs reference
            // their `{Name}Input` component (see `schema::request_view`).
            let schema = super::schema::request_view::with_request_view(|| {
                parse_type_to_schema_ref(inner_ty, known_schemas, struct_definitions)
            });
            return Some(single_content_body(media_type, schema));
        }

        // Raw Multipart extractor (untyped) → multipart/form-data with generic object schema
        if ident.unraw() == "Multipart"
            && matches!(segment.arguments, syn::PathArguments::None)
            && !shadows.names_user_type(ty)
        {
            return Some(single_content_body(
                "multipart/form-data",
                SchemaRef::Inline(Box::new(Schema::new(SchemaType::Object))),
            ));
        }

        if is_bytes_extractor(segment) && !shadows.names_user_type(ty) {
            return Some(single_content_body(
                "application/octet-stream",
                SchemaRef::Inline(Box::new(Schema {
                    format: Some("binary".to_string()),
                    ..Schema::string()
                })),
            ));
        }
    }

    if is_string_like(ty) {
        let schema = parse_type_to_schema_ref(ty, known_schemas, struct_definitions);
        return Some(single_content_body("text/plain", schema));
    }
    None
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use insta::{assert_debug_snapshot, with_settings};
    use rstest::rstest;

    use super::*;

    #[rstest]
    #[case("String", true)]
    #[case("str", true)]
    #[case("&String", true)]
    #[case("&str", true)]
    #[case("i32", false)]
    #[case("Vec<String>", false)]
    #[case("!", false)]
    fn test_is_string_like_cases(#[case] ty_src: &str, #[case] expected: bool) {
        let ty: Type = syn::parse_str(ty_src).expect("type parse failed");
        assert_eq!(is_string_like(&ty), expected);
    }

    #[rstest]
    #[case::json("fn test(Json(payload): Json<User>) {}", true, "json")]
    #[case::validated_json(
        "fn test(Validated(Json(payload)): Validated<Json<User>>) {}",
        true,
        "validated_json"
    )]
    #[case::validated_form(
        "fn test(Validated(Form(input)): Validated<Form<User>>) {}",
        true,
        "validated_form"
    )]
    #[case::form("fn test(Form(input): Form<User>) {}", true, "form")]
    #[case::string("fn test(just_string: String) {}", true, "string")]
    #[case::str("fn test(just_str: &str) {}", true, "str")]
    #[case::i32("fn test(just_i32: i32) {}", false, "i32")]
    #[case::vec_string("fn test(just_vec_string: Vec<String>) {}", false, "vec_string")]
    #[case::typed_multipart(
        "fn test(TypedMultipart(req): TypedMultipart<UploadRequest>) {}",
        true,
        "typed_multipart"
    )]
    #[case::typed_multipart_with_limits(
        "fn test(TypedMultipartWithLimits(req): TypedMultipartWithLimits<UploadRequest, { 128 << 20 }, 64>) {}",
        true,
        "typed_multipart_with_limits"
    )]
    #[case::multipart_raw("fn test(multipart: Multipart) {}", true, "multipart_raw")]
    #[case::self_ref("fn test(&self) {}", false, "self_ref")]
    #[case::option_json("fn test(body: Option<Json<User>>) {}", true, "option_json")]
    #[case::option_query("fn test(q: Option<Query<User>>) {}", false, "option_query")]
    #[case::result_json(
        "fn test(body: Result<Json<User>, JsonRejection>) {}",
        true,
        "result_json"
    )]
    #[case::std_result_bytes(
        "fn test(body: std::result::Result<Bytes, BytesRejection>) {}",
        true,
        "std_result_bytes"
    )]
    #[case::result_query(
        "fn test(q: Result<Query<User>, QueryRejection>) {}",
        false,
        "result_query"
    )]
    #[case::bytes("fn test(body: Bytes) {}", true, "bytes")]
    #[case::bytes_mut("fn test(body: axum::body::BytesMut) {}", true, "bytes_mut")]
    #[case::raw_body("fn test(body: Body) {}", true, "raw_body")]
    #[case::generic_bytes("fn test(body: Bytes<u8>) {}", false, "generic_bytes")]
    fn test_parse_request_body_cases(
        #[case] func_src: &str,
        #[case] has_body: bool,
        #[case] suffix: &str,
    ) {
        let func: syn::ItemFn = syn::parse_str(func_src).unwrap();
        let arg = func.sig.inputs.first().unwrap();
        let body = parse_request_body(arg, &HashSet::new(), &HashMap::new());
        assert_eq!(body.is_some(), has_body);
        with_settings!({ snapshot_suffix => format!("req_body_{}", suffix) }, {
            assert_debug_snapshot!(body);
        });
    }

    #[test]
    fn user_type_named_like_a_bytes_extractor_is_not_raw_bytes() {
        let defs = HashMap::from([("Body", "pub struct Body { pub name: String }")]);
        let bare: syn::ItemFn = syn::parse_str("fn test(body: Body) {}").unwrap();
        let qualified: syn::ItemFn = syn::parse_str("fn test(body: axum::body::Body) {}").unwrap();
        let shadowed = parse_request_body(bare.sig.inputs.first().unwrap(), &HashSet::new(), &defs);
        assert!(shadowed.is_none());
        let external = parse_request_body(
            qualified.sig.inputs.first().unwrap(),
            &HashSet::new(),
            &defs,
        );
        assert!(external.is_some());
    }

    /// A `bytes::Bytes` body is the raw bytes extractor even when this crate
    /// defines a `Bytes` struct; the crate's own `models::Bytes` is the struct
    /// (no raw body).
    #[test]
    fn module_qualified_bytes_follow_the_module_not_the_ident() {
        let crate_bytes = HashMap::from([("Bytes", "pub struct Bytes { pub len: u32 }")]);
        let external: syn::ItemFn = syn::parse_str("fn test(body: bytes::Bytes) {}").unwrap();
        let raw = parse_request_body(
            external.sig.inputs.first().unwrap(),
            &HashSet::new(),
            &crate_bytes,
        );
        assert!(raw.is_some_and(|body| body.content.contains_key("application/octet-stream")));
        let own = HashMap::from([("models::Bytes", "pub struct Bytes { pub len: u32 }")]);
        let own_fn: syn::ItemFn = syn::parse_str("fn test(body: models::Bytes) {}").unwrap();
        let shadowed =
            parse_request_body(own_fn.sig.inputs.first().unwrap(), &HashSet::new(), &own);
        assert!(shadowed.is_none());
    }

    /// Round 31: a user type named `Multipart` is not axum's raw extractor
    /// (no `multipart/form-data` body); the qualified axum path still is.
    #[test]
    fn user_type_named_multipart_is_not_the_raw_extractor() {
        let defs = HashMap::from([("Multipart", "pub struct Multipart { pub name: String }")]);
        let bare: syn::ItemFn = syn::parse_str("fn test(upload: Multipart) {}").unwrap();
        let qualified: syn::ItemFn =
            syn::parse_str("fn test(upload: axum::extract::Multipart) {}").unwrap();
        let shadowed = parse_request_body(bare.sig.inputs.first().unwrap(), &HashSet::new(), &defs);
        assert!(shadowed.is_none());
        let external = parse_request_body(
            qualified.sig.inputs.first().unwrap(),
            &HashSet::new(),
            &defs,
        );
        assert!(external.is_some());
    }

    /// Round 37: a user `Json<T>` / `Form<T>` is not axum's wrapper, so it does
    /// not document the wrapper's media type; the qualified axum path still does.
    #[rstest]
    #[case::json("Json", "application/json")]
    #[case::form("Form", "application/x-www-form-urlencoded")]
    fn user_type_named_like_a_generic_body_extractor_is_not_the_wrapper(
        #[case] name: &str,
        #[case] media_type: &str,
    ) {
        let definition = format!("pub struct {name}<T> {{ pub inner: T }}");
        let defs = HashMap::from([(name, definition.as_str())]);
        let bare: syn::ItemFn =
            syn::parse_str(&format!("fn test(body: {name}<Input>) {{}}")).unwrap();
        let qualified: syn::ItemFn =
            syn::parse_str(&format!("fn test(body: axum::{name}<Input>) {{}}")).unwrap();
        let shadowed = parse_request_body(bare.sig.inputs.first().unwrap(), &HashSet::new(), &defs);
        assert!(shadowed.is_none(), "{name}");
        let external = parse_request_body(
            qualified.sig.inputs.first().unwrap(),
            &HashSet::new(),
            &defs,
        )
        .expect("the axum wrapper is a body");
        assert!(external.content.contains_key(media_type), "{name}");
    }

    #[test]
    fn first_generic_type_rejects_bare_and_lifetime_arguments() {
        let bare: Type = syn::parse_quote!(Json);
        let Type::Path(bare_path) = bare else {
            panic!("path")
        };
        assert!(first_generic_type(bare_path.path.segments.last().unwrap()).is_none());

        let lifetime: Type = syn::parse_quote!(Json<'static>);
        let Type::Path(lifetime_path) = lifetime else {
            panic!("path")
        };
        assert!(first_generic_type(lifetime_path.path.segments.last().unwrap()).is_none());
    }
}

#[cfg(test)]
mod tests_raw_idents;
