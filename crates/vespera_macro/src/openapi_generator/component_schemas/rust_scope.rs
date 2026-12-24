//! The declaring module of a `#[derive(Schema)]` type, from its source identity.
//!
//! A type is registered under its full crate-relative module path so that a
//! module-qualified reference resolves to the declaration it names, not to
//! another type that merely shares the leaf module name (see
//! `parser::schema::scoped_ident`).

use crate::gather::Gather as _;
use std::{
    borrow::Cow,
    path::{Component, Path, PathBuf},
    rc::Rc,
};

use crate::schema_macro::cfg_eval::compiled_out;
use crate::schema_macro::crate_layout::{crate_layout, same_path};
use crate::schema_macro::file_cache::is_file;
use crate::schema_macro::module_scope::InlineChains;

/// The crate-relative module path and Rust ident of the type a derive source
/// identity (`file::Ident@line:column`) names.
///
/// The module path is the file's own module chain under its crate root
/// ([`modules_of`]), followed by the
/// inline `mod`s around that line. Empty for a crate-root type. `None` for an
/// unparseable identity, a file outside any crate root, or a file whose inline
/// `mod` chain cannot be read (unreadable or unparseable): the type is then not
/// placed under its file's module path either, a deliberate trade-off (a type
/// placed under a module it may not be in is worse than an unqualified ident).
pub(super) fn crate_path(source_identity: &str) -> Option<(Vec<String>, &str)> {
    CratePaths::default().of(source_identity)
}

/// [`crate_path`] of many types: what their file decides is looked up once for
/// the types one file declares in a row (every type of the crate is asked for,
/// in the order they were stored).
#[derive(Default)]
pub(super) struct CratePaths<'a> {
    file: &'a str,
    of_file: Option<(Vec<String>, InlineChains)>,
}

impl<'a> CratePaths<'a> {
    /// The [`crate_path`] of `source_identity`.
    pub(super) fn of(&mut self, source_identity: &'a str) -> Option<(Vec<String>, &'a str)> {
        let (base, position) = source_identity.rsplit_once('@')?;
        let (file, ident) = base.rsplit_once("::")?;
        let line = position.split_once(':')?.0.parse().ok()?;
        if file != self.file {
            self.file = file;
            let file = Path::new(file);
            // An unreadable or unparseable file has no inline-module chain to
            // name, so its types are not placed under a module they may not be
            // in: they fall back to the bare ident (`None`), like any identity
            // this cannot place.
            self.of_file =
                modules_of(file).and_then(|modules| Some((modules, InlineChains::of(file)?)));
        }
        let (modules, inline) = self.of_file.as_ref()?;
        let modules = modules.iter().cloned().chain(inline.at(line));
        Some((modules.into_list(), ident.trim_start_matches("r#")))
    }
}

/// The modules `file` stands in below the root of the crate being compiled.
///
/// In a package's library or main binary its place on disk tells them, for a few probes
/// ([`file_modules`]). A test, an example, a `src/bin/` binary and any target with a
/// `path` of its own have another root, and a `#[path]` may load a file of another
/// package: there the module tree is asked. (No type of such a target had a module
/// before: a name it was imported under was documented as any value.)
fn modules_of(file: &Path) -> Option<Vec<String>> {
    let on_disk = file_modules(file);
    let Some(layout) = crate_layout() else {
        return on_disk?.1;
    };
    let own = |root: &Path| *root == *layout.module_dir || same_path(root, &layout.module_dir);
    if let Some((root, modules)) = &on_disk
        && own(root)
    {
        return modules.clone();
    }
    let in_tree = layout.loaded_module_of(file);
    in_tree.map_or_else(|| on_disk?.1, |module| Some(module[1..].to_vec()))
}

/// Whether `dir` can be a crate root: the `src` directory of a cargo package
/// or the package directory itself (the one holding `Cargo.toml`). A module
/// directory that happens to hold a module file named `main.rs` or `lib.rs`
/// (`src/api/main.rs`, declared as `mod main;`) is not one.
fn is_crate_root_dir(dir: &Path) -> bool {
    dir.file_name().is_some_and(|name| name == "src") || is_file(&dir.join("Cargo.toml"))
}

/// A crate root, and the modules of a file below it (`None`: a crate of its own).
type Rooted = (Rc<Path>, Option<Vec<String>>);

/// The modules a source file declares under its crate root: its path below
/// the root, with `mod.rs` naming its directory and `lib.rs` / `main.rs` at
/// the root naming nothing. The root is the nearest ancestor that is a crate
/// root by [`is_crate_root_dir`] and holds a `lib.rs` or `main.rs`.
///
/// Memoised per file: every struct of a file asks, on every `vespera!` and
/// every `schema!`, and the answer probes up to three files per ancestor
/// directory. The probes are not file-cache reads, so the memo lives for the
/// current epoch only, or for the whole process when the sources are stable
/// (`file_cache::sources_stable`: a compiler run, never rust-analyzer).
fn file_modules(file: &Path) -> Option<Rooted> {
    type Memo = (
        u64,
        std::collections::HashMap<(PathBuf, Option<PathBuf>), Option<Rooted>>,
    );
    thread_local! {
        static MEMO: std::cell::RefCell<Memo> = std::cell::RefCell::new((u64::MAX, std::collections::HashMap::new()));
    }
    use crate::schema_macro::file_cache;
    // A relative file resolves against the working directory: part of the key.
    let cwd = file
        .is_relative()
        .then(|| std::env::current_dir().ok())
        .flatten();
    let key = (file.to_path_buf(), cwd);
    let epoch = file_cache::current_epoch();
    let stable = file_cache::sources_stable();
    let hit = MEMO.with(|memo| {
        let mut memo = memo.borrow_mut();
        if memo.0 != epoch && !stable {
            memo.1.clear();
        }
        memo.0 = epoch;
        memo.1.get(&key).cloned()
    });
    if let Some(modules) = hit {
        return modules;
    }
    let modules = file_modules_with(file, || key.1.clone());
    MEMO.with(|memo| memo.borrow_mut().1.insert(key, modules.clone()));
    modules
}

/// [`file_modules`] with the working directory supplied lazily: it is read
/// only for a relative file, so an absolute path never depends on the cwd (a
/// cwd that cannot be read only makes a relative file unresolvable).
fn file_modules_with(file: &Path, cwd: impl FnOnce() -> Option<PathBuf>) -> Option<Rooted> {
    let cwd = if file.is_relative() {
        cwd()?
    } else {
        PathBuf::new()
    };
    file_modules_from(file, &cwd)
}

/// [`file_modules`] with the directory a relative file name is anchored to.
/// Cargo runs rustc in the package root, so a bare `models.rs` names the
/// package root's own file: anchoring it there finds that root. A `..` path
/// stays relative, since anchoring would hide the parent components.
fn file_modules_from(file: &Path, cwd: &Path) -> Option<Rooted> {
    let anchored;
    let file = if file.is_relative() && !file.components().any(|c| c == Component::ParentDir) {
        anchored = cwd.join(file);
        anchored.as_path()
    } else {
        file
    };
    let root = file.ancestors().skip(1).find(|dir| {
        !dir.as_os_str().is_empty()
            && (is_file(&dir.join("lib.rs")) || is_file(&dir.join("main.rs")))
            && is_crate_root_dir(dir)
    })?;
    Some((Rc::from(root), modules_below(root, file)))
}

/// The modules of `file` below the crate root `root`.
fn modules_below(root: &Path, file: &Path) -> Option<Vec<String>> {
    let mut modules = Vec::new();
    for component in file.strip_prefix(root).ok()?.components() {
        if let Component::Normal(name) = component {
            modules.push(name.to_str()?.to_owned());
        }
    }
    // Cargo's binary targets (`src/bin/*.rs`, under a `src` root) and its
    // example / test / bench targets (beside `src`) are crates of their own,
    // not modules of the library: they have no module path here. A crate
    // root that declares `mod bin;` makes `src/bin/` a module of the crate.
    let root_is_src = root.file_name().is_some_and(|name| name == "src");
    let target_crate = match modules.first().map(String::as_str) {
        Some("bin") => root_is_src && !root_declares_bin(root),
        Some("examples" | "tests" | "benches") => !root_is_src,
        _ => false,
    };
    if target_crate {
        return None;
    }
    let file_name = modules.pop()?;
    match Path::new(&file_name).file_stem()?.to_str()? {
        "mod" => {}
        "lib" | "main" if modules.is_empty() => {}
        stem => modules.push(stem.to_owned()),
    }
    Some(modules)
}

/// Whether the crate root (`lib.rs`, else `main.rs`) of `root` declares a
/// top-level `mod bin;`: its `src/bin/` files are then modules of the crate.
fn root_declares_bin(root: &Path) -> bool {
    let lib = root.join("lib.rs");
    let crate_root = if is_file(&lib) {
        lib
    } else {
        root.join("main.rs")
    };
    crate::schema_macro::file_cache::get_file_content(&crate_root)
        .and_then(|content| crate::schema_macro::file_cache::parse_content(&content))
        .is_some_and(|file| {
            file.items
                .iter()
                .any(|item| matches!(item, syn::Item::Mod(module) if module.ident == "bin"))
        })
}

/// Names of the inline `mod`s whose braces enclose `line` of `file`, outermost
/// first; `None` when the file cannot be read or parsed. Read off the module
/// scope's cached line index (one fallback parse per content version, with real
/// line positions): every schema of a file asks, once per `vespera!` expansion.
fn get_inline_modules(file: &Path, line: usize) -> Option<Vec<String>> {
    crate::schema_macro::module_scope::inline_chain_in(file, line)
}

/// The inline `mod` chain a source identity sits in, outermost first (empty
/// at a file's top level). `None` for an unparseable identity.
pub(super) fn inline_chain(source_identity: &str) -> Option<Vec<String>> {
    let (base, position) = source_identity.rsplit_once('@')?;
    let (file, _) = base.rsplit_once("::")?;
    let line = position.split_once(':')?.0.parse().ok()?;
    get_inline_modules(Path::new(file), line)
}

/// The file a struct's `#[serde(default = "fn")]` functions resolve in: the
/// file itself for a top-level struct, or just the functions of the inline
/// module the struct sits in (a same-named top-level fn belongs to another
/// module). `None` when that module cannot be found in `file`, and when the
/// identity names no line (the token-hash form): its inline module is unknown,
/// so the file-level functions are not its scope either (R46-MR2-L1).
pub(super) fn default_scope<'a>(
    file: &'a syn::File,
    source_identity: Option<&str>,
) -> Option<Cow<'a, syn::File>> {
    let chain = match source_identity {
        Some(identity) => inline_chain(identity)?,
        None => Vec::new(),
    };
    if chain.is_empty() {
        return Some(Cow::Borrowed(file));
    }
    let items = nested_items(&file.items, &chain)?;
    // An empty parse gives a `syn::File` without naming its (version-specific)
    // fields; only the functions of the module are kept.
    let mut scoped: syn::File = syn::parse_str("").ok()?;
    scoped.items = items
        .iter()
        .filter(|item| matches!(item, syn::Item::Fn(_)))
        .cloned()
        .into_list();
    Some(Cow::Owned(scoped))
}

/// The items of the inline module `chain` names under `items`. A module of
/// that name is picked the way `schema_impl`'s derive-side lookup picks it:
/// among the statically active twins, exactly one (two active twins, or none,
/// resolve to nothing), so a cfg-off twin is never the one read.
fn nested_items<'a>(items: &'a [syn::Item], chain: &[String]) -> Option<&'a [syn::Item]> {
    let Some((first, rest)) = chain.split_first() else {
        return Some(items);
    };
    let mut modules = items.iter().filter_map(|item| match item {
        syn::Item::Mod(module)
            if syn::ext::IdentExt::unraw(&module.ident) == first.as_str()
                && !compiled_out(&module.attrs) =>
        {
            Some(module)
        }
        _ => None,
    });
    let module = modules.next()?;
    if modules.next().is_some() {
        return None;
    }
    let (_, inner) = module.content.as_ref()?;
    nested_items(inner, rest)
}

#[cfg(test)]
mod tests {
    use std::fs;

    use rstest::rstest;

    use super::*;
    use crate::env_access::test_env::set_var;
    use crate::schema_macro::crate_layout::test_call_site::expand_at;

    /// The modules of a file by its place on disk.
    fn on_disk(found: Option<Rooted>) -> Option<Vec<String>> {
        found?.1
    }

    /// A type of a crate that is not the package's library is placed in the module tree
    /// of its own crate, and a file from another package where a `#[path]` loads it.
    /// Where the tree does not know a file either, its place on disk stands.
    #[rstest]
    #[case::a_test("tests/api.rs", "tests/models.rs", &["models"])]
    #[case::test_in_a_directory("tests/api.rs", "tests/api/user.rs", &["user"])]
    #[case::root_of_an_example("examples/api.rs", "examples/api.rs", &[])]
    #[case::binary("src/bin/api/main.rs", "src/bin/api/models.rs", &["models"])]
    #[case::library("src/lib.rs", "src/models.rs", &["models"])]
    #[case::library_from_a_package("src/lib.rs", "../other/src/models.rs", &["shared"])]
    #[case::unknown_from_a_package("src/lib.rs", "../other/src/user.rs", &["user"])]
    fn a_file_is_placed_in_the_crate_being_compiled(
        #[case] root: &str,
        #[case] file: &str,
        #[case] expected: &[&str],
    ) {
        let dir = tempfile::tempdir().unwrap();
        let package = dir.path().join("package");
        for (name, text) in [
            ("package/Cargo.toml", ""),
            (
                "package/src/lib.rs",
                "mod models;\n#[path = \"../../other/src/models.rs\"]\nmod shared;",
            ),
            ("package/src/models.rs", ""),
            ("package/src/bin/api/main.rs", "mod models;"),
            ("package/src/bin/api/models.rs", ""),
            (
                "package/tests/api.rs",
                "mod models;\n#[path = \"api/user.rs\"]\nmod user;",
            ),
            ("package/tests/models.rs", ""),
            ("package/tests/api/user.rs", ""),
            ("package/examples/api.rs", ""),
            ("other/Cargo.toml", ""),
            ("other/src/lib.rs", "mod models;\nmod user;"),
            ("other/src/models.rs", ""),
            ("other/src/user.rs", ""),
        ] {
            let file = dir.path().join(name);
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(file, text).unwrap();
        }
        let _manifest = set_var("CARGO_MANIFEST_DIR", &package);
        let _crate = set_var("CARGO_CRATE_NAME", "api");
        let _bin = root
            .contains("/bin/")
            .then(|| set_var("CARGO_BIN_NAME", "api"));
        let _site = expand_at(package.join(root), 1);
        crate::schema_macro::file_cache::bump_epoch();
        let folded = file.strip_prefix("../").map(|file| dir.path().join(file));
        let file = folded.unwrap_or_else(|| package.join(file));
        assert_eq!(modules_of(&file).unwrap(), expected);
    }

    /// Outside of a build nothing but the place on disk tells.
    #[test]
    fn without_a_crate_the_place_on_disk_tells() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir_all(dir.path().join("src")).unwrap();
        fs::write(dir.path().join("src/lib.rs"), "").unwrap();
        let _gone = crate::env_access::test_env::remove_var("CARGO_MANIFEST_DIR");
        crate::schema_macro::file_cache::bump_epoch();
        let models = dir.path().join("src/models.rs");
        assert_eq!(modules_of(&models).unwrap(), ["models"]);
        assert_eq!(modules_of(&dir.path().join("models.rs")), None);
    }

    const SOURCE: &str = "struct Top;\nmod a {\n    struct Foo;\n    mod r#inner {\n        struct Foo;\n    }\n}\nstruct After;\n";

    #[rstest]
    #[case::top_level(1, &[])]
    #[case::inline(3, &["a"])]
    #[case::nested_raw(5, &["a", "inner"])]
    #[case::after_module(8, &[])]
    fn inline_module_chain_by_line(#[case] line: usize, #[case] expected: &[&str]) {
        assert_eq!(inline_modules(SOURCE, line).unwrap(), expected);
    }

    /// [`get_inline_modules`] of `content` written to a file.
    fn inline_modules(content: &str, line: usize) -> Option<Vec<String>> {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("source.rs");
        fs::write(&file, content).unwrap();
        crate::schema_macro::file_cache::bump_epoch();
        get_inline_modules(&file, line)
    }

    /// A platform twin pair of one inline module: the active twin's functions
    /// are the scope, and a pair with both twins active resolves to nothing.
    #[rstest]
    #[case::cfg_off_twin_first(
        "#[cfg(any())] mod platform { fn off() {} } #[cfg(all())] mod platform { fn on() {} }",
        Some("on")
    )]
    #[case::cfg_off_twin_last(
        "#[cfg(all())] mod platform { fn on() {} } #[cfg(any())] mod platform { fn off() {} }",
        Some("on")
    )]
    #[case::two_active_twins(
        "#[cfg(all())] mod platform { fn a() {} } #[cfg(all())] mod platform { fn b() {} }",
        None
    )]
    fn inline_module_twin_resolves_to_its_active_side(
        #[case] source: &str,
        #[case] expected: Option<&str>,
    ) {
        let items = syn::parse_file(source).unwrap().items;
        let chain = ["platform".to_string()];
        let found = nested_items(&items, &chain).map(|items| {
            items
                .iter()
                .filter_map(|item| match item {
                    syn::Item::Fn(func) => Some(func.sig.ident.to_string()),
                    _ => None,
                })
                .collect::<Vec<_>>()
        });
        assert_eq!(found, expected.map(|name| vec![name.to_string()]));
    }

    #[test]
    fn unparseable_source_has_no_inline_module() {
        assert_eq!(inline_modules("mod a {", 1), None);
    }

    /// A crate `src/` holding `lib.rs`: each file's chain is its path below
    /// `src/`, `mod.rs` naming its directory and `lib.rs` naming nothing.
    #[rstest]
    #[case::plain("models/b.rs", &["models", "b"])]
    #[case::mod_rs("models/b/mod.rs", &["models", "b"])]
    #[case::lib("lib.rs", &[])]
    #[case::main("main.rs", &[])]
    fn file_module_chains(#[case] path: &str, #[case] expected: &[&str]) {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("src");
        fs::create_dir_all(src.join("models/b")).unwrap();
        fs::write(src.join("lib.rs"), "").unwrap();
        let file = src.join(path);
        fs::write(&file, "").unwrap();
        assert_eq!(on_disk(file_modules(&file)).unwrap(), expected);
    }

    /// A module directory holding a `main.rs` / `lib.rs` module file is not a
    /// crate root: `src/api/user.rs` is `api::user`, under `src/`.
    #[test]
    fn module_dir_holding_a_main_rs_is_not_a_crate_root() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("src");
        fs::create_dir_all(src.join("api")).unwrap();
        fs::write(src.join("lib.rs"), "").unwrap();
        fs::write(src.join("api").join("main.rs"), "").unwrap();
        let file = src.join("api").join("user.rs");
        fs::write(&file, "").unwrap();
        assert_eq!(on_disk(file_modules(&file)).unwrap(), ["api", "user"]);
    }

    /// `src/bin/tool.rs` and `examples/demo.rs` are crates of their own: no
    /// module path, so they cannot shadow a library `tool::Foo`. A library
    /// module that merely shares the name (`src/tests/helper.rs`) keeps its.
    #[test]
    fn cargo_target_files_have_no_library_module_path() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("src");
        fs::create_dir_all(src.join("bin")).unwrap();
        fs::create_dir_all(src.join("tests")).unwrap();
        fs::create_dir_all(dir.path().join("examples")).unwrap();
        fs::write(dir.path().join("Cargo.toml"), "").unwrap();
        fs::write(dir.path().join("main.rs"), "").unwrap();
        fs::write(src.join("lib.rs"), "").unwrap();
        for file in [
            src.join("bin").join("tool.rs"),
            dir.path().join("examples").join("demo.rs"),
        ] {
            fs::write(&file, "").unwrap();
            assert_eq!(on_disk(file_modules(&file)), None, "{}", file.display());
        }
        let helper = src.join("tests").join("helper.rs");
        fs::write(&helper, "").unwrap();
        assert_eq!(on_disk(file_modules(&helper)).unwrap(), ["tests", "helper"]);
    }

    /// A crate root declaring `mod bin;` makes `src/bin/` a module of the
    /// library (`bin::tool`), not a cargo binary target of its own.
    #[test]
    fn src_bin_is_a_module_when_the_root_declares_it() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("src");
        fs::create_dir_all(src.join("bin")).unwrap();
        fs::write(dir.path().join("Cargo.toml"), "").unwrap();
        fs::write(src.join("lib.rs"), "pub mod bin;").unwrap();
        let file = src.join("bin").join("tool.rs");
        fs::write(&file, "").unwrap();
        assert_eq!(on_disk(file_modules(&file)).unwrap(), ["bin", "tool"]);
    }

    /// A package with `lib.rs` and `models.rs` at its root (no `src/`): the
    /// bare relative name `models.rs` is the root's own file, so it is
    /// `models`. A `..` path is not anchored and never reaches the cwd root.
    #[test]
    fn bare_relative_file_at_the_package_root_has_a_module() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("Cargo.toml"), "").unwrap();
        fs::write(dir.path().join("lib.rs"), "").unwrap();
        assert_eq!(
            on_disk(file_modules_from(Path::new("models.rs"), dir.path())).unwrap(),
            ["models"]
        );
        assert_eq!(
            on_disk(file_modules_from(Path::new("lib.rs"), dir.path())).unwrap(),
            Vec::<String>::new()
        );
        assert_eq!(
            on_disk(file_modules_from(Path::new("../models.rs"), dir.path())),
            None
        );
    }

    /// An absolute source file resolves without reading the working directory
    /// (a deleted or unreadable cwd must not hide `#[derive(Schema)]` modules).
    #[test]
    fn absolute_file_modules_never_read_the_working_directory() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("src");
        fs::create_dir_all(src.join("api")).unwrap();
        fs::write(src.join("lib.rs"), "").unwrap();
        let file = src.join("api").join("user.rs");
        fs::write(&file, "").unwrap();
        assert!(file.is_absolute());
        assert_eq!(
            on_disk(file_modules_with(&file, || panic!(
                "cwd read for an absolute file"
            ))),
            Some(vec!["api".to_string(), "user".to_string()])
        );
    }

    /// A relative file is anchored to the working directory it is handed, and
    /// an unreadable one leaves it unresolvable.
    #[test]
    fn relative_file_modules_are_anchored_to_the_working_directory() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("Cargo.toml"), "").unwrap();
        fs::write(dir.path().join("lib.rs"), "").unwrap();
        assert_eq!(
            on_disk(file_modules_with(Path::new("models.rs"), || Some(
                dir.path().to_path_buf()
            ))),
            Some(vec!["models".to_string()])
        );
        assert_eq!(
            on_disk(file_modules_with(Path::new("models.rs"), || None)),
            None
        );
    }

    #[test]
    fn file_outside_a_crate_root_has_no_module() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("loose.rs");
        assert_eq!(on_disk(file_modules(&file)), None);
    }

    /// The identity's line adds the inline modules around it; the file adds
    /// its own chain under the crate root; the crate root and malformed
    /// identities give no path.
    #[test]
    fn crate_path_from_source_identity() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("Cargo.toml"), "").unwrap();
        fs::write(dir.path().join("lib.rs"), "").unwrap();
        let models = dir.path().join("models.rs");
        fs::write(&models, "mod b {\n    struct Foo;\n}\nstruct Foo;\n").unwrap();
        let lib = dir.path().join("lib.rs");
        // The same shape, but unparseable: its `mod b` cannot be read, so the
        // struct must not be claimed under `crate::broken` (`None`).
        let broken = dir.path().join("broken.rs");
        fs::write(
            &broken,
            "mod b {
    struct Foo;
}
fn broken( {
",
        )
        .unwrap();
        let identity = |file: &Path, line: usize| format!("{}::Foo@{line}:11", file.display());
        assert_eq!(crate_path(&identity(&broken, 2)), None);
        assert_eq!(
            crate_path(&identity(&models, 2)),
            Some((vec!["models".to_owned(), "b".to_owned()], "Foo"))
        );
        assert_eq!(
            crate_path(&identity(&models, 4)),
            Some((vec!["models".to_owned()], "Foo"))
        );
        assert_eq!(
            crate_path(&format!("{}::r#Foo@4:11", models.display())),
            Some((vec!["models".to_owned()], "Foo"))
        );
        assert_eq!(crate_path(&identity(&lib, 1)), Some((Vec::new(), "Foo")));
        for malformed in ["no-position", "Foo@1:2", "f.rs::Foo@x", "f.rs::Foo@x:1"] {
            assert_eq!(crate_path(malformed), None, "{malformed}");
        }
    }

    /// A file's module list is kept within an epoch (the second struct of a
    /// file reuses it) and worked out again in the next one, where a crate
    /// root created meanwhile is seen (rust-analyzer's long-lived server).
    #[test]
    fn file_modules_are_kept_for_one_epoch() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("Cargo.toml"), "").unwrap();
        fs::write(dir.path().join("lib.rs"), "").unwrap();
        let nested = dir.path().join("api").join("v1");
        fs::create_dir_all(&nested).unwrap();
        let file = nested.join("users.rs");
        fs::write(&file, "").unwrap();
        crate::schema_macro::file_cache::bump_epoch();
        let modules = || on_disk(file_modules(&file)).unwrap();
        assert_eq!(modules(), ["api", "v1", "users"]);
        // `api/` becomes a package of its own: the cached answer stands for
        // the rest of this epoch only.
        fs::write(dir.path().join("api").join("Cargo.toml"), "").unwrap();
        fs::write(dir.path().join("api").join("lib.rs"), "").unwrap();
        assert_eq!(modules(), ["api", "v1", "users"]);
        crate::schema_macro::file_cache::bump_epoch();
        assert_eq!(modules(), ["v1", "users"]);
    }

    /// A struct whose identity names no line (the token-hash form) may sit in
    /// an inline module, so the file's top-level `serde(default)` functions are
    /// not its scope either: no scope at all (R46-MR2-L1). Only a struct with no
    /// identity at all keeps the whole file.
    #[test]
    fn default_scope_without_a_line_is_no_scope() {
        let file =
            syn::parse_file("fn limit() -> u32 { 10 }\nmod v2 { fn limit() -> u32 { 50 } }\n")
                .unwrap();
        assert!(default_scope(&file, Some("items.rs::Query@tokens:1a2b")).is_none());
        assert!(default_scope(&file, Some("no-position")).is_none());
        assert_eq!(
            default_scope(&file, None).unwrap().items.len(),
            file.items.len()
        );
    }
}
