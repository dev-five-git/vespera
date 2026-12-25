use std::collections::{HashMap, HashSet};
use syn::ext::IdentExt;

use syn::{FnArg, Pat, PatType};
use vespera_core::route::Parameter;

use super::extractors::request_extractor;

mod header;
mod path;
mod query;
mod shared;

pub(super) use header::known_typed_header_name;
pub(super) use path::{
    is_any_value_schema, is_string_schema, path_extractor_parameters, path_parameter,
    string_path_schema,
};

/// Analyze function parameter and convert to OpenAPI parameter(s).
pub fn parse_function_parameter(
    arg: &FnArg,
    path_params: &[String],
    path_param_set: &HashSet<&str>,
    known_schemas: &HashSet<&str>,
    struct_definitions: &HashMap<&str, &str>,
) -> Option<Vec<Parameter>> {
    match arg {
        FnArg::Receiver(_) => None,
        FnArg::Typed(PatType { pat, ty, .. }) => {
            let ty = request_extractor(ty.as_ref());
            // `Query<Struct>` documents the struct's fields, so it never needs
            // the binding name: `Query(Pagination { page, per_page })`, `_`
            // and `Query(_)` patterns all resolve here.
            if let Some(parameters) =
                query::parse_query_struct_extractor(ty, known_schemas, struct_definitions)
            {
                return Some(parameters);
            }
            // `TypedHeader<T>` is named after `T`, whatever the pattern.
            if let Some(parameters) = header::parse_typed_header(ty) {
                return Some(parameters);
            }
            // `Path<T>` is named after the path segments, so `_: Path<T>` works too.
            if let Some(parameters) =
                path::parse_path_extractor(ty, path_params, known_schemas, struct_definitions)
            {
                return Some(parameters);
            }
            // The name is only needed for the scalar / header fallbacks below.
            let param_name = extract_param_name(pat.as_ref())?;
            if let Some(parameters) =
                query::parse_query_extractor(&param_name, ty, known_schemas, struct_definitions)
            {
                return Some(parameters);
            }
            if let Some(parameters) =
                header::parse_header_extractor(&param_name, ty, known_schemas, struct_definitions)
            {
                return Some(parameters);
            }

            path::parse_bare_path_parameter(
                &param_name,
                ty,
                path_param_set,
                known_schemas,
                struct_definitions,
            )
        }
    }
}

/// The binding name of an argument pattern, without a raw identifier's `r#`
/// (`r#type: T` documents / matches the `{type}` segment).
fn extract_param_name(pat: &Pat) -> Option<String> {
    match pat {
        Pat::Ident(ident) => Some(crate::parser::strip_raw_prefix_owned(
            ident.ident.unraw().to_string(),
        )),
        Pat::TupleStruct(tuple_struct) if tuple_struct.elems.len() == 1 => {
            extract_param_name(&tuple_struct.elems[0])
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use std::collections::{HashMap, HashSet};

    use insta::{assert_debug_snapshot, with_settings};
    use rstest::rstest;
    use vespera_core::route::ParameterLocation;

    use super::*;

    fn setup_test_data(
        func_src: &str,
    ) -> (HashSet<&'static str>, HashMap<&'static str, &'static str>) {
        let mut struct_definitions = HashMap::new();
        let mut known_schemas = HashSet::new();

        if func_src.contains("QueryParams") {
            known_schemas.insert("QueryParams");
            struct_definitions.insert(
                "QueryParams",
                r"pub struct QueryParams { pub page: i32, pub limit: Option<i32> }",
            );
        }

        if func_src.contains("User") {
            known_schemas.insert("User");
            struct_definitions.insert("User", r"pub struct User { pub id: i32, pub name: String }");
        }

        if func_src.contains("PathIds") {
            struct_definitions.insert(
                "PathIds",
                r#"#[serde(rename_all = "camelCase")] pub struct PathIds {
                    /// The user
                    pub user_id: u64,
                    #[serde(rename = "post_id")] pub post: Uuid,
                }"#,
            );
        }

        (known_schemas, struct_definitions)
    }

    #[rstest]
    #[case("fn test(params: Path<(String, i32)>) {}", vec!["user_id".to_string(), "count".to_string()], vec![vec![ParameterLocation::Path, ParameterLocation::Path]], "path_tuple")]
    #[case("fn show(Path(id): Path<i32>) {}", vec!["item_id".to_string()], vec![vec![ParameterLocation::Path]], "path_single")]
    #[case("fn test(id: Path<i32>) {}", vec!["user_id".to_string(), "post_id".to_string()], vec![vec![ParameterLocation::Path, ParameterLocation::Path]], "path_scalar_multi")]
    #[case("fn test(Path(ids): Path<PathIds>) {}", vec!["userId".to_string(), "post_id".to_string(), "missing".to_string()], vec![vec![ParameterLocation::Path, ParameterLocation::Path, ParameterLocation::Path]], "path_struct")]
    #[case("fn test(Query(params): Query<HashMap<String, String>>) {}", vec![], vec![vec![]], "query_hashmap")]
    #[case("fn test(TypedHeader(user_agent): TypedHeader<UserAgent>, count: i32) {}", vec![], vec![vec![ParameterLocation::Header], vec![]], "typed_header_and_arg")]
    #[case("fn test(TypedHeader(user_agent): TypedHeader<UserAgent>, content_type: Option<TypedHeader<ContentType>>, authorization: Option<TypedHeader<Authorization<Bearer>>>) {}", vec![], vec![vec![ParameterLocation::Header], vec![], vec![]], "typed_header_multi")]
    #[case("fn test(user_agent: TypedHeader<UserAgent>, count: i32) {}", vec![], vec![vec![ParameterLocation::Header], vec![]], "header_value_and_arg")]
    #[case("fn test(&self, id: i32) {}", vec![], vec![vec![], vec![]], "method_receiver")]
    #[case("fn test(Path((a, b)): Path<(i32, String)>) {}", vec![], vec![vec![]], "path_tuple_destructure")]
    #[case("fn test(params: Query<QueryParams>) {}", vec![], vec![vec![ParameterLocation::Query, ParameterLocation::Query]], "query_struct")]
    #[case("fn test(Validated(Query(params)): Validated<Query<QueryParams>>) {}", vec![], vec![vec![ParameterLocation::Query, ParameterLocation::Query]], "validated_query_struct")]
    #[case("fn test(Validated(Path(id)): Validated<Path<i32>>) {}", vec!["item_id".to_string()], vec![vec![ParameterLocation::Path]], "validated_path_single")]
    #[case("fn test(body: Json<User>) {}", vec![], vec![vec![]], "json_body")]
    #[case("fn test(params: Query<UnknownType>) {}", vec![], vec![vec![]], "query_unknown")]
    #[case("fn test(params: Query<BTreeMap<String, String>>) {}", vec![], vec![vec![]], "query_map")]
    #[case("fn test(user: Query<User>) {}", vec![], vec![vec![ParameterLocation::Query, ParameterLocation::Query]], "query_user")]
    #[case("fn test(custom: Header<CustomHeader>) {}", vec![], vec![vec![ParameterLocation::Header]], "header_custom")]
    #[case("fn test(input: Form<User>) {}", vec![], vec![vec![]], "form_body")]
    #[case("fn test(upload: TypedMultipart<UploadRequest>) {}", vec![], vec![vec![]], "typed_multipart_body")]
    #[case("fn test(multipart: Multipart) {}", vec![], vec![vec![]], "raw_multipart_body")]
    #[case("fn test(user_agent: Option<TypedHeader<UserAgent>>, page: Option<i32>) {}", vec![], vec![vec![ParameterLocation::Header], vec![]], "optional_typed_header")]
    #[case("fn test(q: Result<Query<QueryParams>, QueryRejection>) {}", vec![], vec![vec![ParameterLocation::Query, ParameterLocation::Query]], "result_query_struct")]
    #[case("fn test(id: core::result::Result<Path<i32>, PathRejection>) {}", vec!["item_id".to_string()], vec![vec![ParameterLocation::Path]], "result_path_single")]
    #[case("fn test(custom: Result<Header<CustomHeader>, HeaderRejection>) {}", vec![], vec![vec![ParameterLocation::Header]], "result_header")]
    fn parse_function_parameter_cases(
        #[case] func_src: &str,
        #[case] path_params: Vec<String>,
        #[case] expected_locations: Vec<Vec<ParameterLocation>>,
        #[case] suffix: &str,
    ) {
        let func: syn::ItemFn = syn::parse_str(func_src).unwrap();
        let (known_schemas, struct_definitions) = setup_test_data(func_src);
        let path_param_set: HashSet<&str> = path_params.iter().map(String::as_str).collect();
        let mut parameters = Vec::new();

        for (idx, arg) in func.sig.inputs.iter().enumerate() {
            let result = parse_function_parameter(
                arg,
                &path_params,
                &path_param_set,
                &known_schemas,
                &struct_definitions,
            );
            let expected = expected_locations
                .get(idx)
                .unwrap_or_else(|| expected_locations.last().unwrap());

            if expected.is_empty() {
                assert!(
                    result.is_none(),
                    "Expected None at arg index {idx}, func: {func_src}"
                );
                continue;
            }

            let params = result.as_ref().expect("Expected Some parameters");
            let got_locs: Vec<ParameterLocation> = params.iter().map(|p| p.r#in).collect();
            assert_eq!(
                got_locs, *expected,
                "Location mismatch at arg index {idx}, func: {func_src}"
            );
            parameters.extend(params.clone());
        }
        with_settings!({ snapshot_path => "snapshots", snapshot_suffix => format!("params_{suffix}") }, {
            assert_debug_snapshot!(parameters);
        });
    }

    #[rstest]
    #[case("fn test(id: Query<i32>) {}", vec![])]
    #[case("fn test(auth: Header<String>) {}", vec![])]
    #[case("fn test(params: Query<Vec<i32>>) {}", vec![])]
    #[case("fn test(params: Query<Option<String>>) {}", vec![])]
    #[case("fn test(Path([a]): Path<[i32; 1]>) {}", vec![])]
    #[case("fn test((x, y): (i32, i32)) {}", vec![])]
    fn parse_function_parameter_wrong_cases(
        #[case] func_src: &str,
        #[case] path_params: Vec<String>,
    ) {
        let func: syn::ItemFn = syn::parse_str(func_src).unwrap();
        let (mut known_schemas, mut struct_definitions) = setup_test_data(func_src);
        struct_definitions.insert("User", "pub struct User { pub id: i32 }");
        known_schemas.insert("CustomHeader");
        let path_param_set: HashSet<&str> = path_params.iter().map(String::as_str).collect();

        for (idx, arg) in func.sig.inputs.iter().enumerate() {
            let result = parse_function_parameter(
                arg,
                &path_params,
                &path_param_set,
                &known_schemas,
                &struct_definitions,
            );
            assert!(
                result.is_none(),
                "Expected None at arg index {idx}, func: {func_src}, got: {result:?}"
            );
        }
    }

    /// A `Path<T>` argument documents its path parameters whatever its pattern:
    /// `_: Path<T>` is not a name, so it used to be skipped.
    #[test]
    fn wildcard_path_pattern_still_documents_path_parameters() {
        let func: syn::ItemFn =
            syn::parse_str("fn test(_: Path<(u64, String)>, Path(_): Path<i32>) {}").unwrap();
        let path_params = vec!["user_id".to_string(), "slug".to_string()];
        let path_param_set: HashSet<&str> = path_params.iter().map(String::as_str).collect();
        let (known_schemas, struct_definitions) = (HashSet::new(), HashMap::new());
        let mut args = func.sig.inputs.iter();
        let tuple = parse_function_parameter(
            args.next().unwrap(),
            &path_params,
            &path_param_set,
            &known_schemas,
            &struct_definitions,
        )
        .expect("`_: Path<T>` documents the path parameters");
        let names: Vec<&str> = tuple.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, ["user_id", "slug"]);
        assert!(tuple.iter().all(|p| p.r#in == ParameterLocation::Path));
        let single = parse_function_parameter(
            args.next().unwrap(),
            &["id".to_string()],
            &HashSet::from(["id"]),
            &known_schemas,
            &struct_definitions,
        )
        .expect("`Path(_): Path<T>` documents the path parameter");
        assert_eq!(single.len(), 1);
        assert_eq!(single[0].name, "id");
    }
}

#[cfg(test)]
mod tests_shapes;

#[cfg(test)]
mod tests_groups;
