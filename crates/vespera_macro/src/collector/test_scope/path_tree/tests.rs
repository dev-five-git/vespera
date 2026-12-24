use super::*;

/// Writes `files` (relative path, content) under a fresh temp dir.
fn source_tree(files: &[(&str, &str)]) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    for (path, content) in files {
        let file = dir.path().join(path);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, content).unwrap();
    }
    file_cache::bump_epoch();
    dir
}

/// A directory link `link` -> `target`, or the reason the platform refused it.
/// Windows uses a junction, which needs no privilege.
#[cfg(unix)]
pub(in crate::collector) fn link_dir(target: &Path, link: &Path) -> std::io::Result<()> {
    std::os::unix::fs::symlink(target, link)
}

#[cfg(windows)]
pub(in crate::collector) fn link_dir(target: &Path, link: &Path) -> std::io::Result<()> {
    let status = std::process::Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(link)
        .arg(target)
        .stdout(std::process::Stdio::null())
        .status()?;
    if status.success() {
        Ok(())
    } else {
        Err(std::io::Error::other("mklink /J failed"))
    }
}

/// `src/routes/loop_back` links back to `src/routes`, and `routes/mod.rs`
/// declares both the link (`mod loop_back;`) and a `#[path]` module. Returns
/// `None` when the platform refuses the link (skipped locally, fatal in CI, as
/// in `module_tree`'s directory loop test).
fn looped_routes() -> Option<tempfile::TempDir> {
    let dir = source_tree(&[
        ("src/lib.rs", "pub mod routes;"),
        (
            "src/routes/mod.rs",
            "pub mod loop_back;\n#[path = \"extra.rs\"]\npub mod extra;",
        ),
        ("src/routes/extra.rs", ""),
    ]);
    let routes = dir.path().join("src").join("routes");
    if let Err(error) = link_dir(&routes, &routes.join("loop_back")) {
        assert!(
            crate::env_access::var_os("CI").is_none(),
            "cannot create directory links in CI, the symlink loop went unchecked: {error}"
        );
        eprintln!("skipping directory symlink loop test: cannot create directory links: {error}");
        return None;
    }
    file_cache::bump_epoch();
    Some(dir)
}

/// A directory loop lists the looped file's `#[path]` declaration once, not
/// once per trip around the loop (R83-MR1-L1).
#[test]
fn path_declarations_lists_a_looped_file_once() {
    let Some(dir) = looped_routes() else {
        return;
    };
    let src = dir.path().join("src");
    let decls = finishes(move || walk_crate(&src, None).path_decls);
    let routes_mod = Path::new("routes").join("mod.rs");
    let looped: Vec<&PathDecl> = decls
        .iter()
        .filter(|decl| decl.declarer.ends_with(&routes_mod))
        .collect();
    assert_eq!(looped.len(), 1, "one #[path] declaration, listed once");
}

/// The walk over a directory loop ends and finds the looped file. (A by-name
/// child that does not exist is a candidate, as `tree_of` always lists them.)
#[test]
fn tree_of_terminates_on_a_directory_loop() {
    let Some(dir) = looped_routes() else {
        return;
    };
    let src = dir.path().join("src");
    let routes_mod = src.join("routes").join("mod.rs");
    let target = routes_mod.clone();
    let found = finishes(move || tree_of(&TreeRoot::File(target), Reach::Any));
    // The walk's whole answer: the looped mod-rs file, its `#[path]` child, and
    // the by-name candidate `loop_back` (a missing file, keyed lexically).
    let expected: HashSet<PathBuf> = [
        routes_mod,
        src.join("routes").join("extra.rs"),
        src.join("routes").join("loop_back.rs"),
    ]
    .iter()
    .map(|path| same_spelling_key(path).unwrap_or_else(|| path.clone()))
    .collect();
    assert_eq!(found, expected);
}

/// Runs `walk` on a spawned thread and returns its result, failing the test
/// (instead of hanging the whole run) when a regressed cycle guard never ends.
fn finishes<T: Send + 'static>(walk: impl FnOnce() -> T + Send + 'static) -> T {
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = sender.send(walk());
    });
    receiver
        .recv_timeout(std::time::Duration::from_secs(10))
        .expect("the directory-loop walk did not terminate")
}

/// The declarations are kept while the files the walk read are unchanged, and
/// walked again once one of them changes (a `#[path]` module added in place,
/// as rust-analyzer's long-lived server sees an edit).
#[test]
fn path_declarations_are_kept_until_a_file_changes() {
    let dir = source_tree(&[
        ("src/lib.rs", "mod routes;\n"),
        ("src/routes.rs", "pub fn plain() {}\n"),
    ]);
    let src = dir.path().join("src");
    let first = crate_walk(&src, None);
    assert!(first.path_decls.is_empty());
    file_cache::bump_epoch();
    let again = crate_walk(&src, None);
    assert!(std::rc::Rc::ptr_eq(&first, &again), "unchanged files: kept");
    std::fs::write(
        src.join("routes.rs"),
        "#[path = \"elsewhere/extra.rs\"]\nmod extra;\npub fn plain() {}\n",
    )
    .unwrap();
    file_cache::bump_epoch();
    let edited = &crate_walk(&src, None).path_decls;
    assert_eq!(edited.len(), 1, "the new `#[path]` module is found");
    assert!(edited[0].declarer.ends_with("routes.rs"));
}
