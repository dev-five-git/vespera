//! Gates that mix `test` with what this build decides (a feature, a literal).
//!
//! `cargo build` and `cargo test` write the same document, so `test` is tried
//! both ways: the document describes what a production build serves, whichever
//! build writes it and whether `#[route]` ran before `vespera!` or not.

use std::{
    collections::BTreeSet,
    fmt::Write as _,
    fs,
    path::{Path, PathBuf},
};

use tempfile::TempDir;

use super::*;

/// A `#[cfg]` predicate that knows its own value: the oracle of these tests.
#[derive(Clone, PartialEq)]
enum Gate {
    Test,
    /// `feature = "on"`, enabled in every build here.
    On,
    /// `feature = "off"`, never enabled.
    Off,
    /// What the macro cannot decide.
    Unix,
    Not(Box<Self>),
    All([Box<Self>; 2]),
    Any([Box<Self>; 2]),
}

impl Gate {
    fn not(self) -> Self {
        Self::Not(Box::new(self))
    }

    fn text(&self) -> String {
        match self {
            Self::Test => "test".to_owned(),
            Self::On => "feature = \"on\"".to_owned(),
            Self::Off => "feature = \"off\"".to_owned(),
            Self::Unix => "unix".to_owned(),
            Self::Not(gate) => format!("not({})", gate.text()),
            Self::All([left, right]) => format!("all({}, {})", left.text(), right.text()),
            Self::Any([left, right]) => format!("any({}, {})", left.text(), right.text()),
        }
    }

    /// Whether `build` compiles an item behind the gate.
    fn holds(&self, build: Build) -> bool {
        match self {
            Self::Test => build.test,
            Self::On => true,
            Self::Off => false,
            Self::Unix => build.unix,
            Self::Not(gate) => !gate.holds(build),
            Self::All(gates) => gates.iter().all(|gate| gate.holds(build)),
            Self::Any(gates) => gates.iter().any(|gate| gate.holds(build)),
        }
    }

    /// Whether `cargo build` serves the item on every platform.
    fn served_in_production(&self) -> bool {
        [false, true]
            .into_iter()
            .all(|unix| self.holds(Build { test: false, unix }))
    }
}

/// What the compiler knows about a build besides the features.
#[derive(Clone, Copy, Debug)]
struct Build {
    test: bool,
    unix: bool,
}

/// `test`, an enabled feature, a disabled one and a platform, their negations,
/// and `all` / `any` / `not(all)` / `not(any)` of every two of those (but
/// `unix` with its own negation, which three-valued logic leaves undecided).
fn gates() -> Vec<Gate> {
    let atoms = [Gate::Test, Gate::On, Gate::Off, Gate::Unix];
    let literals: Vec<Gate> = atoms
        .iter()
        .cloned()
        .chain(atoms.iter().cloned().map(Gate::not))
        .collect();
    let mut gates = literals.clone();
    for (index, left) in literals.iter().enumerate() {
        for right in &literals[index + 1..] {
            if *left == Gate::Unix && *right == Gate::Unix.not() {
                continue;
            }
            let pair = [Box::new(left.clone()), Box::new(right.clone())];
            for gate in [Gate::All(pair.clone()), Gate::Any(pair)] {
                gates.push(gate.clone().not());
                gates.push(gate);
            }
        }
    }
    gates
}

/// A crate whose `src/routes` holds `files`, and the compiler arguments of a
/// build of it with the feature `on`.
struct Crate {
    dir: TempDir,
    _env: [crate::env_access::test_env::EnvGuard; 2],
}

impl Crate {
    fn new(files: impl IntoIterator<Item = (String, String)>) -> Self {
        use crate::env_access::{COMPILER_ARGS_KEY, test_env::set_var};
        let dir = TempDir::new().expect("Failed to create temp dir");
        let routes = dir.path().join("src/routes");
        fs::create_dir_all(&routes).unwrap();
        fs::write(dir.path().join("src/lib.rs"), "mod routes;\n").unwrap();
        for (name, content) in files {
            fs::write(routes.join(name), content).unwrap();
        }
        let env = [
            set_var("CARGO_MANIFEST_DIR", dir.path()),
            set_var(
                COMPILER_ARGS_KEY,
                "rustc\n--crate-name\napp\n--cfg\nfeature=\"on\"",
            ),
        ];
        Self { dir, _env: env }
    }

    fn routes(&self) -> PathBuf {
        self.dir.path().join("src/routes")
    }

    /// What `vespera!` collects when `#[route]` stored `storage` before it.
    fn collected(&self, storage: &[StoredRouteInfo]) -> CollectedMetadata {
        crate::schema_macro::file_cache::bump_epoch();
        collect_metadata(&self.routes(), "routes", storage)
            .unwrap()
            .0
    }
}

/// The route files with, for every gate `i`, a handler behind it and a fn that
/// is a handler only behind it beside an ungated handler (`g<i>.rs`), and an
/// ungated handler of a module behind it (`m<i>.rs`).
fn files_of(gates: &[Gate]) -> Vec<(String, String)> {
    let mut root = String::new();
    let mut files = Vec::new();
    for (index, gate) in gates.iter().enumerate() {
        let gate = gate.text();
        let _ = writeln!(root, "pub mod g{index};\n#[cfg({gate})]\npub mod m{index};");
        files.push((
            format!("g{index}.rs"),
            format!(
                "#[route(get)] pub async fn open() {{}}\n\
                 #[cfg({gate})]\n#[route(get, path = \"/gated\")]\npub async fn gated() {{}}\n\
                 #[cfg_attr({gate}, route(get, path = \"/attr\"))]\npub async fn attr() {{}}\n"
            ),
        ));
        files.push((
            format!("m{index}.rs"),
            "#[route(get)] pub async fn list() {}\n".to_owned(),
        ));
    }
    files.push(("mod.rs".to_owned(), root));
    files
}

/// The entries `#[route]` stores in `build`: the handlers it compiles.
fn stored_in(dir: &Path, gates: &[Gate], build: Build) -> Vec<StoredRouteInfo> {
    let stored = |file: String, fn_name: &str, path: Option<&str>| StoredRouteInfo {
        fn_name: fn_name.to_owned(),
        method: Some("get".to_owned()),
        custom_path: path.map(str::to_owned),
        file_path: Some(dir.join(file).display().to_string()),
        ..Default::default()
    };
    let mut entries = Vec::new();
    for (index, gate) in gates.iter().enumerate() {
        entries.push(stored(format!("g{index}.rs"), "open", None));
        if gate.holds(build) {
            entries.push(stored(format!("g{index}.rs"), "gated", Some("/gated")));
            entries.push(stored(format!("g{index}.rs"), "attr", Some("/attr")));
            entries.push(stored(format!("m{index}.rs"), "list", None));
        }
    }
    entries
}

/// The gate of the route at `path` (`None`: the ungated `/g<i>`).
fn gate_at<'a>(gates: &'a [Gate], path: &str) -> Option<&'a Gate> {
    let index = |digits: &str| digits.parse::<usize>().unwrap();
    if let Some(module) = path.strip_prefix("/m") {
        return Some(&gates[index(module)]);
    }
    path.strip_prefix("/g")
        .and_then(|rest| {
            rest.strip_suffix("/gated")
                .or_else(|| rest.strip_suffix("/attr"))
        })
        .map(|digits| &gates[index(digits)])
}

/// Every gate above, on a handler, on its `#[route]` (`cfg_attr`) and on a
/// module: the document lists exactly the routes a production build serves on
/// every platform, in a production and in a test build, read off the stored
/// entries and off the files. And each build mounts exactly what it compiles,
/// each route once.
#[test]
fn the_document_is_what_a_production_build_serves() {
    let gates = gates();
    let app = Crate::new(files_of(&gates));
    let expected: BTreeSet<String> = (0..gates.len())
        .map(|index| format!("/g{index}"))
        .chain(
            gates
                .iter()
                .enumerate()
                .filter(|(_, gate)| gate.served_in_production())
                .flat_map(|(index, _)| {
                    [
                        format!("/g{index}/gated"),
                        format!("/g{index}/attr"),
                        format!("/m{index}"),
                    ]
                }),
        )
        .collect();

    for build in [(false, false), (false, true), (true, false), (true, true)]
        .map(|(test, unix)| Build { test, unix })
    {
        for storage in [Vec::new(), stored_in(&app.routes(), &gates, build)] {
            let from = if storage.is_empty() {
                "files"
            } else {
                "storage"
            };
            let metadata = app.collected(&storage);

            let documented: Vec<String> = test_scope::documented_view(&metadata)
                .routes
                .iter()
                .map(|route| route.path.clone())
                .collect();
            let wrong: Vec<String> = documented
                .iter()
                .cloned()
                .collect::<BTreeSet<_>>()
                .symmetric_difference(&expected)
                .map(|path| {
                    let gate = gate_at(&gates, path).map(Gate::text);
                    format!("{path} behind {gate:?}")
                })
                .collect();
            assert_eq!(wrong, Vec::<String>::new(), "{build:?} from the {from}");
            assert_eq!(documented.len(), expected.len(), "a route documented twice");

            // The expansion of a build without entries is the same whatever
            // the build is, so its ungated calls must compile in all of them.
            let compiled = |path: &str| gate_at(&gates, path).is_none_or(|gate| gate.holds(build));
            let mut mounted: Vec<String> = Vec::new();
            for route in &metadata.routes {
                assert!(
                    compiled(&route.path),
                    "{} is called, not compiled",
                    route.path
                );
                mounted.push(route.path.clone());
            }
            for route in &metadata.cfg_routes {
                let gate = gate_at(&gates, &route.path).expect("an ungated route has no cfg");
                assert_eq!(route.cfg.len(), 1);
                assert_eq!(
                    route.cfg[0].replace(' ', ""),
                    gate.text().replace(' ', ""),
                    "mounted under its own gate"
                );
                if gate.holds(build) {
                    mounted.push(route.path.clone());
                }
            }
            mounted.sort();
            let mut in_build: Vec<String> = (0..gates.len())
                .flat_map(|index| {
                    [
                        format!("/g{index}"),
                        format!("/g{index}/gated"),
                        format!("/g{index}/attr"),
                        format!("/m{index}"),
                    ]
                })
                .filter(|path| compiled(path))
                .collect();
            in_build.sort();
            assert_eq!(mounted, in_build, "{build:?} from the {from}");
        }
    }
}

/// A handler behind up to two gates: one of its module or of its file, and one of
/// its own.
struct Nested {
    /// The `mod` declaration's (`true`) or the file's inner attribute.
    outer: Option<(bool, Gate)>,
    own: Option<Gate>,
}

impl Nested {
    fn gates(&self) -> impl Iterator<Item = &Gate> {
        let outer = self.outer.iter().map(|(_, gate)| gate);
        outer.chain(&self.own)
    }

    /// Every pair of a gate `test` or a build decides, a platform or no gate.
    fn all() -> Vec<Self> {
        let atoms = [Gate::Test, Gate::On, Gate::Off, Gate::Unix];
        let gates: Vec<Gate> = atoms
            .iter()
            .cloned()
            .chain(atoms.iter().cloned().map(Gate::not))
            .collect();
        let own = || std::iter::once(None).chain(gates.iter().cloned().map(Some));
        let outer = own().flat_map(|gate| {
            [true, false].map(|declared| gate.clone().map(|gate| (declared, gate)))
        });
        outer
            .flat_map(|outer| {
                own().map(move |own| Self {
                    outer: outer.clone(),
                    own,
                })
            })
            .collect()
    }
}

/// The document, the key of the route cache (which holds what the document reads
/// off a file, `documented_off_file`) and the router go by one rule, whichever
/// gates are around a handler, in every build and whether `#[route]` stored it or
/// not.
#[test]
fn nested_gates_mean_the_same_to_every_reader() {
    let cases = Nested::all();
    let mut files = Vec::new();
    let mut root = String::new();
    for (index, Nested { outer, own }) in cases.iter().enumerate() {
        let cfg = |inner: &str, gate: &Gate| format!("#{inner}[cfg({})]\n", gate.text());
        let own = own.as_ref().map_or_else(String::new, |own| cfg("", own));
        let mut file = String::new();
        match outer {
            Some((true, gate)) => root.push_str(&cfg("", gate)),
            Some((false, gate)) => file = cfg("!", gate),
            None => {}
        }
        let _ = writeln!(root, "pub mod n{index};");
        file.push_str(&own);
        file.push_str("#[route(get)] pub async fn list() {}\n");
        files.push((format!("n{index}.rs"), file));
    }
    files.push(("mod.rs".to_owned(), root));
    let app = Crate::new(files);
    let scanned: Vec<PathBuf> = (0..cases.len())
        .map(|index| app.routes().join(format!("n{index}.rs")))
        .collect();
    let scanned: Vec<&Path> = scanned.iter().map(PathBuf::as_path).collect();
    let indices = |found: Vec<String>| -> Vec<usize> {
        let index = |name: String| name.trim_start_matches("/n").parse().unwrap();
        let mut found: Vec<usize> = found.into_iter().map(index).collect();
        found.sort_unstable();
        found
    };
    let of_production: Vec<usize> = (0..cases.len())
        .filter(|index| cases[*index].gates().all(Gate::served_in_production))
        .collect();

    for build in [(false, false), (false, true), (true, false), (true, true)]
        .map(|(test, unix)| Build { test, unix })
    {
        let compiled = |index: &usize| cases[*index].gates().all(|gate| gate.holds(build));
        let entries = (0..cases.len())
            .filter(compiled)
            .map(|index| StoredRouteInfo {
                fn_name: "list".to_owned(),
                method: Some("get".to_owned()),
                file_path: Some(scanned[index].display().to_string()),
                own_test_only: cases[index].own == Some(Gate::Test),
                ..Default::default()
            });
        for storage in [Vec::new(), entries.collect()] {
            let metadata = app.collected(&storage);
            let documented = test_scope::documented_view(&metadata);
            let documented = documented.routes.iter().map(|route| route.path.clone());
            let shown = format!("{build:?}, {} stored", storage.len());
            assert_eq!(indices(documented.collect()), of_production, "{shown}");

            let off_file = documented_off_file(&app.routes(), &scanned, &storage);
            let stem = |file: &&Path| format!("/{}", file.file_stem().unwrap().to_string_lossy());
            let unstored = of_production
                .iter()
                .filter(|index| storage.is_empty() || !compiled(index));
            assert_eq!(
                indices(off_file.iter().map(stem).collect()),
                unstored.copied().collect::<Vec<_>>(),
                "{shown}"
            );

            let called = metadata.routes.iter().map(|route| route.path.clone());
            let gated = metadata.cfg_routes.iter().filter(|route| {
                let mut cfg = route.cfg.iter();
                cfg.all(|cfg| match cfg.replace(' ', "").as_str() {
                    "test" => build.test,
                    "not(test)" => !build.test,
                    "unix" => build.unix,
                    "not(unix)" => !build.unix,
                    other => other == "not(feature=\"off\")",
                })
            });
            let mounted = called.chain(gated.map(|route| route.path.clone()));
            assert_eq!(
                indices(mounted.collect()),
                (0..cases.len()).filter(compiled).collect::<Vec<_>>(),
                "{shown}"
            );
        }
    }
}

/// Two handlers of one name and path, told apart by their gates: a stand-in for
/// tests, one for tests and for a `mock` feature, two a feature chooses between,
/// a stand-in for tests that are run with the feature that leaves the real one
/// out.
/// Every build documents the one production serves, with its own signature,
/// whether its file is read off the stored entries or not: `vespera!` may stand
/// above `mod routes;` (nothing stored yet), and a platform gate `beside` the
/// twins sends the file down the slow path whatever is stored.
#[rstest::rstest]
#[case::for_tests("test", "not(test)")]
#[case::for_tests_or_a_feature(
    "any(test, feature = \"mock\")",
    "not(any(test, feature = \"mock\"))"
)]
#[case::by_a_feature("feature = \"mock\"", "not(feature = \"mock\")")]
#[case::for_tests_with_a_feature("test", "not(feature = \"mock\")")]
fn of_two_twins_the_one_production_serves_is_documented(
    #[case] stand_in: &str,
    #[case] gate: &str,
    #[values("", "#[cfg(unix)] #[route(get)] pub async fn on_unix() {}\n")] beside: &str,
) {
    let twin = |gate: &str, summary: &str, id: &str| {
        format!(
            "#[cfg({gate})]\n#[route(post, path = \"/{{id}}\", summary = \"{summary}\")]\n\
             pub async fn send(Path(id): Path<{id}>) {{}}\n"
        )
    };
    let twins = [twin(stand_in, "mock", "String"), twin(gate, "real", "u32")];
    let app = Crate::new([
        ("mod.rs".to_owned(), "pub mod mail;\n".to_owned()),
        ("mail.rs".to_owned(), format!("{}{beside}", twins.concat())),
    ]);
    let file = app.routes().join("mail.rs");
    let [mock, real] = [0, 1].map(|index| {
        let handler: syn::ItemFn = syn::parse_str(&twins[index]).unwrap();
        let sig = &handler.sig;
        StoredRouteInfo {
            fn_name: "send".to_owned(),
            method: Some("post".to_owned()),
            custom_path: Some("/{id}".to_owned()),
            file_path: Some(file.display().to_string()),
            fn_sig_str: quote::quote!(#sig).to_string(),
            summary: Some(["mock", "real"][index].to_owned()),
            own_test_only: test_scope::attrs_test_only(&handler.attrs),
            ..Default::default()
        }
    });
    // Nothing yet, what `cargo build` stores, what `cargo test` stores.
    let in_tests = if gate.contains("test") { &mock } else { &real };
    for storage in [vec![], vec![real.clone()], vec![in_tests.clone()]] {
        crate::schema_macro::file_cache::bump_epoch();
        let (metadata, asts) = collect_metadata(&app.routes(), "routes", &storage).unwrap();
        let document = crate::openapi_generator::try_generate_openapi_doc_with_metadata(
            None,
            None,
            None,
            None,
            &test_scope::documented_view(&metadata),
            Some(asts),
            &storage,
        )
        .unwrap();
        let document = serde_json::to_value(&document).unwrap();
        let operation = &document["paths"]["/mail/{id}"]["post"];
        assert_eq!(operation["summary"], "real", "{storage:?}: {document}");
        let id = &operation["parameters"][0]["schema"]["type"];
        assert_eq!(id, "integer", "{storage:?}: {operation}");
    }
}

/// A type only a test build derives `Schema` for, by its own gate or by the
/// `cfg_attr` around the derive, is no schema of the document `cargo test`
/// writes; with the feature on every build derives it.
#[test]
fn a_schema_only_a_test_build_derives_is_not_documented() {
    let content = "#[cfg(any(test, feature = \"off\"))]\n#[derive(Schema)]\npub struct Fixture {}\n\
         #[cfg_attr(any(test, feature = \"off\"), derive(Schema))]\npub struct Derived {}\n\
         #[cfg(any(test, feature = \"on\"))]\n#[derive(Schema)]\npub struct Kept {}\n\
         #[cfg_attr(any(test, feature = \"on\"), derive(Schema))]\npub struct KeptDerived {}\n";
    let app = Crate::new([("mod.rs".to_owned(), content.to_owned())]);
    let file = app.routes().join("mod.rs").display().to_string();
    let mut metadata = CollectedMetadata::new();
    metadata.structs = [
        ("Fixture", 3),
        ("Derived", 5),
        ("Kept", 8),
        ("KeptDerived", 10),
    ]
    .map(|(name, line)| {
        crate::metadata::StructMetadata::new(name.to_owned(), format!("struct {name} {{}}"))
            .with_source_identity(format!("{file}::{name}@{line}:11"))
    })
    .into();
    let documented: Vec<String> = test_scope::documented_view(&metadata)
        .structs
        .iter()
        .map(|schema| schema.name.clone())
        .collect();
    assert_eq!(documented, ["Kept", "KeptDerived"]);
}
