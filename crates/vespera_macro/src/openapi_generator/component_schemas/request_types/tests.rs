//! [`request_types`]: the types it reaches, the views that are built for them,
//! and that a document never depends on it (it may only save work).

use std::collections::BTreeMap;

use rstest::rstest;
use serde_json::json;

use super::*;
use crate::metadata::{RouteMetadata, StructMetadata};
use crate::openapi_generator::component_schemas::VIEWS_BUILT;
use crate::openapi_generator::try_generate_openapi_doc_with_metadata;
use crate::parser::schema::SerdeSide;

/// `signature` is a stored route's, which holds its return type.
#[rstest]
#[case::returning(
    "async fn a (Json (b) : Json < B >) -> Json < C >",
    "async fn a (Json (b) : Json < B >) "
)]
#[case::returning_nothing("async fn a (b : Json < B >)", "async fn a (b : Json < B >)")]
#[case::an_arrow_among_the_parameters(
    "async fn a (State (f) : State < fn (u8) -> F > , Json (b) : Json < B >)",
    "async fn a (State (f) : State < fn (u8) -> F > , Json (b) : Json < B >)"
)]
#[case::both(
    "async fn a (State (f) : State < fn () -> F >) -> (StatusCode , Json < C >)",
    "async fn a (State (f) : State < fn () -> F >) "
)]
#[case::an_arrow_in_the_return_type(
    "async fn a (b : B) -> impl Fn (u8) -> C",
    "async fn a (b : B) -> impl Fn (u8) "
)]
fn a_signature_is_taken_without_its_return_type(#[case] signature: &str, #[case] expected: &str) {
    assert_eq!(before_return(signature), expected);
}

fn stored(signature: &str) -> StoredRouteInfo {
    StoredRouteInfo {
        fn_name: "handler".to_string(),
        method: Some("post".to_string()),
        fn_sig_str: signature.to_string(),
        ..Default::default()
    }
}

fn structs(definitions: &[(&str, &str)]) -> CollectedMetadata {
    let mut metadata = CollectedMetadata::new();
    metadata.structs = definitions
        .iter()
        .map(|(name, definition)| {
            StructMetadata::new((*name).to_string(), (*definition).to_string())
        })
        .collect();
    metadata
}

/// The names of the types `parameters` reach, in storage order.
fn reached<'a>(metadata: &'a CollectedMetadata, parameters: &[Cow<'_, str>]) -> Vec<&'a str> {
    let shared = SharedIdents::of_metadata(metadata, &[]);
    let reached = request_types(metadata, parameters, &shared);
    let types = metadata.structs.iter().zip(reached);
    types
        .filter_map(|(meta, reached)| reached.then_some(meta.name.as_str()))
        .collect()
}

/// Every type a reached definition names is reached, however it names it; a
/// type only a response names is not.
#[test]
fn a_type_is_reached_through_every_definition_that_names_it() {
    let metadata = structs(&[
        ("Body", "struct Body { a : Vec < Field > , b : Café }"),
        (
            "Field",
            "# [serde (from = \"crate :: wire :: Wire\")] struct Field { a : u8 }",
        ),
        ("Wire", "enum Wire { One (Page < Item >) }"),
        (
            "Page",
            "struct Page < T > { items : Vec < T > , next : Option < Box < Page < T > > > }",
        ),
        ("Item", "struct Item ;"),
        ("Café", "struct Café ;"),
        ("Out", "struct Out { body : Body , only : Only }"),
        ("Only", "struct Only ;"),
    ]);
    let parameters = [Cow::Borrowed("async fn a (Json (b) : Json < Body >) ")];
    assert_eq!(
        reached(&metadata, &parameters),
        ["Body", "Field", "Wire", "Page", "Item", "Café"]
    );
    assert_eq!(reached(&metadata, &[]), Vec::<&str>::new());
}

/// Two types may answer to one written name: both are reached. A type is
/// reached by its schema name and by its Rust ident.
#[test]
fn every_type_a_name_may_mean_is_reached() {
    let mut metadata = structs(&[
        ("User", "struct UserDto ;"),
        ("UserRow", "struct User ;"),
        ("Other", "struct Other ;"),
    ]);
    metadata.structs[0].rust_ident = Some("UserDto".to_string());
    metadata.structs[1].rust_ident = Some("User".to_string());
    let of = |text: &'static str| reached(&metadata, &[Cow::Borrowed(text)]);
    assert_eq!(of("(b : User)"), ["User", "UserRow"]);
    assert_eq!(of("(b : UserDto)"), ["User"]);
    assert_eq!(of("(b : crate :: rows :: User)"), ["User", "UserRow"]);
}

/// `<module>::Entity` and `<module>::Schema` stand for a component named after
/// the module, or for a `Schema`.
#[rstest]
#[case::entity("(b : super :: blog_post :: Entity)")]
#[case::schema("(b : super :: blog_post :: Schema)")]
fn a_module_stands_for_its_conventional_components(#[case] text: &str) {
    let names = [
        "BlogPost",
        "BlogPostSchema",
        "Blog_post",
        "Blog_postSchema",
        "blog_postSchema",
        "Schema",
        "Post",
    ];
    let definitions: Vec<(&str, &str)> = names.iter().map(|name| (*name, "struct X ;")).collect();
    let metadata = structs(&definitions);
    assert_eq!(reached(&metadata, &[Cow::Borrowed(text)]), names[..6]);
}

/// A handler nothing stored is read off its file: the functions named like a
/// route, their parameters only.
#[test]
fn a_parsed_handler_gives_its_parameters() {
    let mut metadata = CollectedMetadata::new();
    metadata.routes.push(route("create", "/create"));
    let file = "pub async fn create(Json(b): Json<Body>) -> Json<Out> { todo!() }\n\
                pub async fn helper(Json(b): Json<Other>) {}";
    let files = HashMap::from([("r.rs".to_string(), syn::parse_file(file).unwrap())]);
    let stored = [stored("async fn a (b : Json < B >) -> Json < C >")];
    let parameters = handler_parameters(&metadata, &files, &stored);
    assert_eq!(
        parameters,
        ["async fn a (b : Json < B >) ", "Json (b) : Json < Body >"]
    );
}

fn route(name: &str, path: &str) -> RouteMetadata {
    serde_json::from_value(json!({
        "method": "post", "path": path, "function_name": name,
        "module_path": "routes", "file_path": "src/routes/mod.rs",
    }))
    .unwrap()
}

/// The document of `metadata` with the routes `signatures`, or why it is
/// refused, and how often each view was built for it.
fn document(
    metadata: &CollectedMetadata,
    signatures: &[String],
    every_type: bool,
) -> (String, BTreeMap<(String, bool), usize>) {
    let mut metadata = metadata.clone();
    let mut storage = Vec::new();
    for (index, signature) in signatures.iter().enumerate() {
        let name = format!("h{index}");
        metadata.routes.push(route(&name, &format!("/{name}")));
        // The operation id is the function's name.
        let own = signature.replacen("fn h ", &format!("fn {name} "), 1);
        let mut handler = stored(&own);
        handler.fn_name = name;
        handler.file_path = Some("src/routes/mod.rs".to_string());
        storage.push(handler);
    }
    VIEWS_BUILT.with(|built| built.borrow_mut().clear());
    EVERY_TYPE.set(every_type);
    let generated =
        try_generate_openapi_doc_with_metadata(None, None, None, None, &metadata, None, &storage);
    EVERY_TYPE.set(false);
    let mut views = BTreeMap::new();
    for (name, side) in VIEWS_BUILT.with(|built| std::mem::take(&mut *built.borrow_mut())) {
        *views
            .entry((name, side == SerdeSide::Deserialize))
            .or_default() += 1;
    }
    let document = generated.map_or_else(
        |error| error.to_string(),
        |document| serde_json::to_string_pretty(&document).unwrap(),
    );
    (document, views)
}

/// A request view is built only for a type a request reaches, and the response
/// views once, also when an input that turns out identical starts the request
/// views over (`Same`: `Holder` names it, so both are built again without it).
#[test]
fn views_are_built_for_what_needs_them() {
    let metadata = structs(&[
        (
            "Holder",
            "struct Holder { a : Option < u8 > , same : Same }",
        ),
        (
            "Same",
            "struct Same { # [serde (default , skip_serializing_if = \"z\")] x : u8 }",
        ),
        (
            "Out",
            "struct Out { # [serde (skip_deserializing)] id : u8 }",
        ),
    ]);
    let signatures = ["async fn h (Json (b) : Json < Holder >) -> Json < Out >".to_string()];
    let count = |views: &BTreeMap<(String, bool), usize>, name: &str, request: bool| {
        views
            .get(&(name.to_string(), request))
            .copied()
            .unwrap_or(0)
    };
    let (document_built, views) = document(&metadata, &signatures, false);
    for (name, requests) in [("Holder", 2), ("Same", 1), ("Out", 0)] {
        assert_eq!(count(&views, name, false), 1, "{name}: the response view");
        assert_eq!(count(&views, name, true), requests, "{name}: request views");
    }
    let (every, views) = document(&metadata, &signatures, true);
    assert_eq!(count(&views, "Out", true), 2);
    assert_eq!(document_built, every);
}

/// `my-page.v1` (its request view differs), returned by every handler here, and a
/// type standing for the component `named`.
fn page_and_alias(named: &str) -> CollectedMetadata {
    let mut metadata = structs(&[
        (
            "my-page.v1",
            "# [schema (name = \"my-page.v1\")] \
             struct Page { # [serde (skip_deserializing)] id : u8 , n : u8 }",
        ),
        (
            "Alias",
            &format!("# [schema (ref = \"{named}\")] struct Alias ;"),
        ),
    ]);
    metadata.structs[0].rust_ident = Some("Page".to_string());
    metadata.structs[1].include_in_openapi = false;
    metadata
}

/// A component a `#[schema(ref = "..")]` type names is documented as it is in a
/// request too, whatever characters its name holds: it needs no request view for
/// that. A type naming a request view itself finds it.
#[rstest]
#[case::the_component("my-page.v1", &["my-page.v1"])]
#[case::its_request_view("my-page.v1Input", &["my-page.v1", "my-page.v1Input"])]
fn a_ref_override_names_a_component_as_it_is(#[case] named: &str, #[case] components: &[&str]) {
    let metadata = page_and_alias(named);
    let signatures = ["async fn h (Json (b) : Json < Alias >) -> Json < Page >".to_string()];
    let (built, _) = document(&metadata, &signatures, false);
    assert_eq!(built, document(&metadata, &signatures, true).0);
    let built: serde_json::Value = serde_json::from_str(&built).unwrap();
    let body = &built["paths"]["/h0"]["post"]["requestBody"]["content"]["application/json"];
    assert_eq!(
        body["schema"]["$ref"],
        format!("#/components/schemas/{named}"),
        "{built}"
    );
    let schemas = built["components"]["schemas"].as_object().unwrap();
    assert_eq!(schemas.keys().collect::<Vec<_>>(), components, "{built}");
}

/// Only a name no type declares may be a request view: every type then keeps its
/// view, as the name does not tell whose it is.
#[test]
fn a_ref_override_of_a_declared_input_type_reaches_nothing() {
    let mut metadata = page_and_alias("PageInput");
    assert_eq!(reached(&metadata, &[]), ["my-page.v1", "Alias"]);
    let declared = StructMetadata::new("PageInput".to_string(), "struct PageInput ;".to_string());
    metadata.structs.push(declared);
    assert_eq!(reached(&metadata, &[]), Vec::<&str>::new());
}

/// A fixed pseudo-random sequence.
struct Sequence(u64);

impl Sequence {
    fn below(&mut self, count: usize) -> usize {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        usize::try_from(self.0 >> 33).unwrap() % count
    }

    fn pick<'a>(&mut self, from: &[&'a str]) -> &'a str {
        from[self.below(from.len())]
    }

    /// `text` in `percent` of the calls, else nothing.
    fn sometimes(&mut self, percent: usize, text: &str) -> String {
        if self.below(100) < percent {
            format!("{text} ")
        } else {
            String::new()
        }
    }

    /// A type naming one of `types` (`Page` and `Tree` are generic) or a scalar.
    /// Inside a generic (`T` is one of `types`) a generic takes `T` as it is: one
    /// whose arguments grow with every instance has no end.
    fn ty(&mut self, types: &[&str], depth: usize) -> String {
        if depth > 2 || self.below(3) == 0 {
            return self.pick(&["u8", "String", "f64", "Decimal"]).to_string();
        }
        let named = self.pick(types);
        let named = if matches!(named, "Page" | "Tree") {
            let argument = if types.contains(&"T") {
                "T".to_string()
            } else {
                self.ty(types, depth + 1)
            };
            format!("{named} < {argument} >")
        } else {
            named.to_string()
        };
        match self.below(8) {
            0 => format!("Option < {named} >"),
            1 => format!("Vec < {named} >"),
            2 => format!("HashMap < String , Box < {named} > >"),
            3 => format!("Option < Vec < {} > >", self.ty(types, depth + 1)),
            _ => named,
        }
    }

    /// The named fields of a definition whose own parameters are `types` too.
    fn fields(&mut self, types: &[&str]) -> String {
        let count = 1 + self.below(4);
        (0..count)
            .map(|index| {
                let mut field = self.sometimes(20, "# [serde (default)]");
                field += &self.sometimes(8, "# [serde (skip_serializing)]");
                field += &self.sometimes(8, "# [serde (skip_deserializing)]");
                field += &self.sometimes(8, "# [serde (rename (deserialize = \"input\"))]");
                field += &self.sometimes(8, "# [serde (flatten)]");
                let given = self.ty(types, 1);
                field += &self.sometimes(6, &format!("# [schema (value_type = {given})]"));
                format!("{field}f{index} : {}", self.ty(types, 0))
            })
            .collect::<Vec<_>>()
            .join(" , ")
    }

    /// A few types naming each other, some renamed, some called like the input
    /// view of another.
    fn types(&mut self) -> CollectedMetadata {
        const IDENTS: [&str; 9] = [
            "Item",
            "User",
            "Page",
            "Tree",
            "Kind",
            "UserInput",
            "ItemInput",
            "Order",
            "Money",
        ];
        let mut metadata = CollectedMetadata::new();
        for ident in IDENTS {
            let generic = matches!(ident, "Page" | "Tree");
            let mut own = IDENTS.to_vec();
            if generic {
                own.extend(["T", "T", "T"]);
            }
            let head = if generic {
                format!("{ident} < T >")
            } else {
                ident.to_string()
            };
            let renamed = self.below(5) == 0;
            let mut meta = StructMetadata::new(ident.to_string(), String::new());
            let mut definition = String::new();
            if renamed {
                meta.name = format!("{ident}.v2");
                meta.rust_ident = Some(ident.to_string());
                definition = format!("# [schema (name = \"{ident}.v2\")] ");
            }
            definition += &self.sometimes(15, "# [serde (rename_all = \"camelCase\")]");
            definition += &self.sometimes(6, "# [serde (from = \"Money\")]");
            definition += &self.sometimes(6, "# [serde (into = \"Order\")]");
            let item = match self.below(5) {
                0 => format!(
                    "enum {head} {{ A , B ({}) , C {{ {} }} }}",
                    self.ty(&own, 0),
                    self.fields(&own)
                ),
                1 => format!("struct {head} (pub {}) ;", self.ty(&own, 0)),
                _ => format!(
                    "{}struct {head} {{ {} }}",
                    self.sometimes(10, "# [serde (default)]"),
                    self.fields(&own)
                ),
            };
            meta.definition = definition + &item;
            metadata.structs.push(meta);
        }
        metadata
    }

    fn signature(&mut self) -> String {
        const TYPES: [&str; 8] = [
            "Item",
            "User",
            "Page",
            "Tree",
            "Kind",
            "UserInput",
            "Order",
            "Money",
        ];
        let body = self.ty(&TYPES, 0);
        let extractor = self.pick(&[
            "Json",
            "Json",
            "Form",
            "Query",
            "Path",
            "TypedMultipart",
            "State",
        ]);
        let argument = format!("{extractor} (b) : {extractor} < {body} >");
        let argument = self.sometimes(80, &argument);
        format!("async fn h ({argument}) -> Json < {} >", self.ty(&TYPES, 0))
    }
}

/// Whatever the types and the handlers are, the document is the one of a
/// generation that builds a request view for every type.
#[test]
fn the_document_does_not_depend_on_the_types_reached() {
    let (mut spared, mut inputs) = (0, 0);
    for seed in 0..120 {
        let mut sequence = Sequence(seed);
        let metadata = sequence.types();
        let signatures: Vec<String> = (0..3).map(|_| sequence.signature()).collect();
        let (document_built, views) = document(&metadata, &signatures, false);
        let (every, every_view) = document(&metadata, &signatures, true);
        assert_eq!(
            document_built, every,
            "seed {seed}: {signatures:?} {metadata:?}"
        );
        spared += usize::from(views != every_view);
        inputs += usize::from(document_built.contains("Input\": {"));
    }
    assert!(spared > 40 && inputs > 20, "{spared} {inputs}");
}
