use rstest::rstest;

use super::*;
use crate::collector::test_scope::tests::crate_with;
use crate::route_impl::StoredRouteInfo;

/// The `struct`s of `file` as a build that read its text `models` stores them,
/// each under its name and how many of that name came before it.
fn schemas(file: &Path, models: &str) -> HashMap<String, StructMetadata> {
    let mut schemas = HashMap::new();
    for (at, _) in models.match_indices("struct ") {
        let at = at + "struct ".len();
        let name: String = models[at..]
            .chars()
            .take_while(|c| c.is_alphanumeric())
            .collect();
        let line = models[..at].matches('\n').count() + 1;
        let column = at - models[..at].rfind('\n').map_or(0, |end| end + 1);
        let identity = format!("{}::{name}@{line}:{column}", file.display());
        let nth = schemas
            .keys()
            .filter(|key: &&String| key.starts_with(&name))
            .count();
        schemas.insert(
            format!("{name}{nth}"),
            StructMetadata::new(name, String::new()).with_source_identity(identity),
        );
    }
    schemas
}

const MODELS: &str = "use a::B;\nstruct Top;\nmod v1 {\n    struct User;\n}\nmod v2 {\n    struct User;\n}\nfn f() {\n    struct Local;\n}\n";

/// The hash moves with what the document reads off a position, and not with
/// the position.
#[rstest]
#[case::the_same("", "", true)]
#[case::moved_down("use a::B;\n", "use a::B;\nuse c::D;\n// One.\n\n", true)]
#[case::moved_right("struct Top;", "pub(crate) struct Top;", true)]
#[case::other_module("mod v1", "mod v3", false)]
#[case::other_modules("mod v1 {", "mod v0 { mod v1 {", false)]
#[case::gated("struct Top;", "#[cfg(test)] struct Top;", false)]
#[case::gated_module("mod v2", "#[cfg(test)]\nmod v2", false)]
#[case::gated_by_a_feature("struct Top;", "#[cfg(feature = \"test\")] struct Top;", true)]
fn the_verdict_hash_follows_the_modules_and_the_gates(
    #[case] from: &str,
    #[case] to: &str,
    #[case] same: bool,
) {
    // The type in the fn body is looked at below.
    let models = MODELS.replace("struct Local;", "");
    let mut edited = models.replacen(from, to, 1);
    if to.starts_with("mod v0") {
        edited.push('}');
    }
    let (before, after) = hashes(&models, &edited);
    assert_eq!(before == after, same, "{edited}");
}

/// The hashes of `models.rs` before and after an edit.
fn hashes(before: &str, after: &str) -> (u64, u64) {
    let krate = crate_with(&[("lib.rs", "mod models;\n"), ("models.rs", before)]);
    let _manifest = crate::env_access::test_env::set_var("CARGO_MANIFEST_DIR", krate.path());
    let file = krate.path().join("src/models.rs");
    let first = verdict_hash(&schemas(&file, before), &[]);
    std::fs::write(&file, after).unwrap();
    file_cache::bump_epoch();
    (first, verdict_hash(&schemas(&file, after), &[]))
}

/// Two types of one name in two modules are told apart: which of them each
/// stored entry is, not only that both exist.
#[test]
fn swapped_modules_are_another_hash() {
    let swapped = MODELS
        .replace("mod v1", "mod v0")
        .replace("mod v2", "mod v1")
        .replace("mod v0", "mod v2");
    let (before, after) = hashes(MODELS, &swapped);
    assert_ne!(before, after);
}

/// The walk does not place a type in a fn body, or in a file it cannot read:
/// there the position and the text of the file decide, as they did for every
/// type.
#[test]
fn an_unplaced_type_is_read_with_its_file() {
    let (before, after) = hashes(MODELS, &format!("\n{MODELS}"));
    assert_ne!(before, after, "`Local` moved");
    let (before, after) = hashes(MODELS, &MODELS.replace("use a::B", "use a::C"));
    assert_ne!(before, after, "its file changed");

    let auto = "auto trait A {}\nstruct Top;\n";
    let (before, after) = hashes(auto, &format!("\n{auto}"));
    assert_ne!(before, after, "only the parser reads the file");
}

/// The verdict of a type the walk does not place is the parse's.
#[test]
fn an_unplaced_type_is_gated_as_the_parse_says() {
    let models = "#[test]\nfn t() {\n    struct Local;\n}\nfn f() { struct Other; }\n";
    let krate = crate_with(&[("lib.rs", "mod models;\n"), ("models.rs", models)]);
    let src = krate.path().join("src");
    let file = src.join("models.rs").display().to_string();
    let local = format!("{file}::Local@3:11");
    let other = format!("{file}::Other@5:16");
    let mut types = StoredTypes::of(TestScope::new(Some(&src)));
    assert!(types.test_only(&local));
    assert!(!types.test_only(&other));
    assert!(!types.test_only("no position"));
    assert!(!types.test_only("models.rs::A@tokens:12ab"));
}

/// An identity without a position is all there is to hash, and a file that is
/// only declared under `cfg(test)` gates its types and handlers.
#[test]
fn whole_files_and_bare_identities() {
    let krate = crate_with(&[("lib.rs", "mod models;\n"), ("models.rs", "struct Top;")]);
    let _manifest = crate::env_access::test_env::set_var("CARGO_MANIFEST_DIR", krate.path());
    let src = krate.path().join("src");
    let bare = |tokens: &str| {
        let top = StructMetadata::new("Top".to_owned(), String::new())
            .with_source_identity(format!("models.rs::Top@tokens:{tokens}"));
        verdict_hash(&HashMap::from([("Top".to_owned(), top)]), &[])
    };
    assert_ne!(bare("1"), bare("2"));

    let schemas = schemas(&src.join("models.rs"), "struct Top;");
    let routes = [StoredRouteInfo {
        file_path: Some(src.join("models.rs").display().to_string()),
        ..StoredRouteInfo::default()
    }];
    let hashes = || {
        (
            verdict_hash(&schemas, &[]),
            verdict_hash(&HashMap::new(), &routes),
        )
    };
    let before = hashes();
    std::fs::write(src.join("lib.rs"), "#[cfg(test)]\nmod models;\n").unwrap();
    file_cache::bump_epoch();
    let after = hashes();
    assert_ne!(before.0, after.0);
    assert_ne!(before.1, after.1);
}

/// One edit of one file is one walk over its text, however many types the file
/// has, and no parse.
#[test]
fn an_edit_is_walked_and_never_parsed() {
    let models = |note: &str| {
        let types: Vec<String> = (0..300).map(|n| format!("struct Type{n}x;")).collect();
        let types = types.join("\n");
        format!("// {note}, latest test of the model.\nmod inner {{\n{types}\n}}\n")
    };
    let krate = crate_with(&[("lib.rs", "mod models;\n"), ("models.rs", &models("a"))]);
    let _manifest = crate::env_access::test_env::set_var("CARGO_MANIFEST_DIR", krate.path());
    let file = krate.path().join("src/models.rs");
    let first = verdict_hash(&schemas(&file, &models("a")), &[]);
    std::fs::write(&file, models("another")).unwrap();
    file_cache::bump_epoch();
    let before = (
        file_cache::ast_parse_count(),
        file_cache::derived_computes(),
    );
    let second = verdict_hash(&schemas(&file, &models("another")), &[]);
    assert_eq!(first, second);
    assert_eq!(file_cache::ast_parse_count(), before.0, "no parse");
    assert_eq!(
        file_cache::derived_computes() - before.1,
        1,
        "one file read"
    );
}
