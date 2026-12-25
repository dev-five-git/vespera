use std::collections::HashMap;
use std::fs;

use super::*;
use crate::schema_macro::file_cache::bump_epoch;

vespera_core::record_serde!(Record);

/// A crate with one route file, its storage and the record path.
struct Crate {
    _temp: tempfile::TempDir,
    folder: PathBuf,
    users: PathBuf,
    record: PathBuf,
    routes: Vec<StoredRouteInfo>,
}

fn new_crate() -> Crate {
    let temp = tempfile::TempDir::new().unwrap();
    let src = temp.path().join("src");
    let folder = src.join("routes");
    fs::create_dir_all(&folder).unwrap();
    fs::write(src.join("lib.rs"), "pub mod routes;\n").unwrap();
    fs::write(folder.join("mod.rs"), "pub mod users;\n").unwrap();
    let users = folder.join("users.rs");
    fs::write(&users, "pub async fn list() {}\n").unwrap();
    let routes = vec![StoredRouteInfo {
        fn_name: "list".to_owned(),
        file_path: Some(users.display().to_string()),
        ..StoredRouteInfo::default()
    }];
    Crate {
        record: temp.path().join("target/vespera/routes-app.verdicts"),
        folder,
        users,
        routes,
        _temp: temp,
    }
}

impl Crate {
    /// The verdicts as a later rustc process computes them: on a fresh thread
    /// (no file read of an earlier one is cached), with the caller's
    /// environment overrides.
    fn verdicts(&self) -> u64 {
        self.verdicts_and_reads().0
    }

    /// [`Self::verdicts`] with the number of files that process read.
    fn verdicts_and_reads(&self) -> (u64, usize) {
        let env = crate::env_access::test_env::snapshot();
        std::thread::scope(|scope| {
            scope
                .spawn(|| {
                    crate::env_access::test_env::install(env);
                    bump_epoch();
                    let value = storage_verdicts(
                        &self.record,
                        &HashMap::new(),
                        &self.routes,
                        &self.folder,
                        &[],
                    );
                    (value, file_cache::read_attempt_count())
                })
                .join()
                .unwrap()
        })
    }

    /// Rewrite one field of the stored record.
    fn plant(&self, field: &str, value: serde_json::Value) {
        let mut record: serde_json::Value =
            serde_json::from_slice(&fs::read(&self.record).unwrap()).unwrap();
        record[field] = value;
        fs::write(&self.record, record.to_string()).unwrap();
    }
}

/// The recorded hash is served while its key and every input read the same:
/// a planted value comes back. An edited input, a changed key, a corrupt
/// fingerprint or another canonical answer recompute it.
#[test]
fn the_record_is_reused_until_an_input_or_the_key_changes() {
    let krate = new_crate();
    let _manifest = crate::env_access::test_env::set_var(
        "CARGO_MANIFEST_DIR",
        krate.folder.parent().unwrap().parent().unwrap(),
    );
    let computed = krate.verdicts();
    let stored: Record = serde_json::from_slice(&fs::read(&krate.record).unwrap()).unwrap();
    assert!(
        stored.files.iter().any(|(path, _)| *path == krate.users),
        "the route file is an input"
    );
    let absent = krate.folder.with_file_name("main.rs");
    assert!(
        stored.files.contains(&(absent, None)),
        "so is a file that is not there"
    );
    assert!(!stored.canonical.is_empty(), "the src dir is canonicalized");

    krate.plant("value", 42.into());
    assert_eq!(krate.verdicts(), 42, "unchanged inputs: reused");

    fs::write(&krate.users, "pub async fn list() { /* edited */ }\n").unwrap();
    assert_eq!(krate.verdicts(), computed, "an edited input: recomputed");

    // A file the walk probed and found missing (`src/main.rs`) comes into
    // being: the record no longer describes the crate.
    krate.plant("value", 42.into());
    let main = krate.folder.parent().unwrap().join("main.rs");
    fs::write(&main, "").unwrap();
    assert_ne!(krate.verdicts(), 42, "a created input: recomputed");
    fs::remove_file(&main).unwrap();
    krate.verdicts();

    krate.plant("value", 42.into());
    let mut other = krate.routes.clone();
    other.push(StoredRouteInfo {
        file_path: Some(krate.folder.join("mod.rs").display().to_string()),
        ..StoredRouteInfo::default()
    });
    bump_epoch();
    assert_ne!(
        storage_verdicts(&krate.record, &HashMap::new(), &other, &krate.folder, &[]),
        42,
        "another key: recomputed"
    );

    krate.verdicts();
    let mut record: serde_json::Value =
        serde_json::from_slice(&fs::read(&krate.record).unwrap()).unwrap();
    let file = record["files"]
        .as_array()
        .unwrap()
        .iter()
        .position(|file| !file[1].is_null())
        .expect("a file that exists");
    record["files"][file][1] = serde_json::json!([[0, 2_000_000_000u32, 0, 0, true], null]);
    record["value"] = 42.into();
    fs::write(&krate.record, record.to_string()).unwrap();
    assert_eq!(
        krate.verdicts(),
        computed,
        "a corrupt fingerprint and no content hash: recomputed"
    );

    let mut record: serde_json::Value =
        serde_json::from_slice(&fs::read(&krate.record).unwrap()).unwrap();
    record["canonical"][0][1] = serde_json::json!("/nowhere/at/all");
    record["value"] = 42.into();
    fs::write(&krate.record, record.to_string()).unwrap();
    assert_eq!(
        krate.verdicts(),
        computed,
        "another canonical answer: recomputed"
    );
}

/// A directory listing input is reused while the listing is unchanged.
#[test]
fn listing_inputs_are_revalidated() {
    let krate = new_crate();
    let _manifest = crate::env_access::test_env::set_var(
        "CARGO_MANIFEST_DIR",
        krate.folder.parent().unwrap().parent().unwrap(),
    );
    let computed = krate.verdicts();
    bump_epoch();
    let ((), deps) = file_cache::tracked(|| {
        file_cache::list_rs_files(&krate.folder);
    });
    let listing = match deps.plain().unwrap().as_slice() {
        [PlainDep::Dir(_, listing)] => *listing,
        _ => panic!("one listing input"),
    };
    krate.plant("dirs", serde_json::json!([[krate.folder, listing]]));
    krate.plant("value", 42.into());
    assert_eq!(krate.verdicts(), 42);
    krate.plant(
        "dirs",
        serde_json::json!([[krate.folder, listing.wrapping_add(1)]]),
    );
    assert_eq!(krate.verdicts(), computed);
}

/// The key covers the cfg feature set (`None` outside rustc).
#[test]
fn the_key_covers_the_feature_set() {
    let krate = new_crate();
    let key = || record_key(&HashMap::new(), &krate.routes, &krate.folder, &[]);
    let without = key();
    let _args = crate::env_access::test_env::set_var(
        crate::env_access::COMPILER_ARGS_KEY,
        "rustc\n--crate-name\napp\n--cfg\nfeature=\"x\"",
    );
    assert_ne!(key(), without);
}

/// A listing input is recorded with its fingerprint; a file that can be
/// recorded neither by metadata nor by content leaves no record.
#[test]
fn listings_are_recorded() {
    let record = record_of(1, 2, &[PlainDep::Dir(PathBuf::from("src"), 7)]).unwrap();
    assert_eq!(record.dirs, [(PathBuf::from("src"), 7)]);
    assert_eq!(record.files.len(), 0);

    // A directory read as a file: racy by its own (fresh) mtime if it were a
    // file, and nothing to hash. Its fingerprint holds no time, so it is
    // recorded; a racy file that cannot be read is not.
    let temp = tempfile::TempDir::new().unwrap();
    bump_epoch();
    let dir = file_cache::get_file_fingerprint(temp.path()).unwrap();
    let deps = [PlainDep::File(temp.path().to_path_buf(), Some(dir))];
    let record = record_of(1, 2, &deps).unwrap();
    assert!(matches!(&record.files[0].1, Some((Some(_), None))));
    let gone = temp.path().join("gone.rs");
    fs::write(&gone, "x").unwrap();
    let racy = file_cache::get_file_fingerprint(&gone).unwrap();
    fs::remove_file(&gone).unwrap();
    assert!(record_of(1, 2, &[PlainDep::File(gone, Some(racy))]).is_none());
}

/// Every file of the crate, dated an hour back (its metadata is then trusted
/// by a record written now).
fn backdate_all(krate: &Crate) {
    let src = krate.folder.parent().unwrap();
    for file in [
        src.join("lib.rs"),
        krate.folder.join("mod.rs"),
        krate.users.clone(),
    ] {
        crate::trust::test_support::backdate(&file);
    }
}

/// The stamp the stored record keeps for the route file.
fn users_stamp(krate: &Crate) -> FileStamp {
    let stored: Record = serde_json::from_slice(&fs::read(&krate.record).unwrap()).unwrap();
    let (_, stamp) = stored
        .files
        .into_iter()
        .find(|(path, _)| *path == krate.users)
        .unwrap();
    stamp.unwrap()
}

/// M1, racy window: a file modified right before the record was written is
/// recorded without a fingerprint, so rewriting it with the same length and
/// restoring its mtime — a stat that reads exactly as before — is still seen.
#[test]
fn a_same_length_rewrite_inside_the_racy_window_recomputes() {
    let krate = new_crate();
    let _manifest = crate::env_access::test_env::set_var(
        "CARGO_MANIFEST_DIR",
        krate.folder.parent().unwrap().parent().unwrap(),
    );
    crate::trust::test_support::make_racy(&krate.users);
    let computed = krate.verdicts();
    assert_eq!(users_stamp(&krate).0, None, "racy: no trusted fingerprint");
    krate.plant("value", 42.into());
    assert_eq!(krate.verdicts(), 42, "unchanged content: verified by hash");

    let modified = fs::metadata(&krate.users).unwrap().modified().unwrap();
    fs::write(&krate.users, "pub async fn LIST() {}\n").unwrap();
    crate::trust::test_support::set_mtime(&krate.users, modified);
    assert_eq!(krate.verdicts(), computed, "same stat, other content");
}

/// M1, outside the window: an aged file is trusted by its metadata (the hit
/// reads nothing). A pure metadata change is verified by content and the
/// record restamped, not recomputed. A same-length rewrite with the mtime
/// restored is seen through the change time where the platform has one
/// (Unix), and everywhere under `VESPERA_CACHE_VERIFY=content`.
#[test]
fn aged_files_are_trusted_by_metadata_and_verified_by_content_when_it_changes() {
    let krate = new_crate();
    let _manifest = crate::env_access::test_env::set_var(
        "CARGO_MANIFEST_DIR",
        krate.folder.parent().unwrap().parent().unwrap(),
    );
    backdate_all(&krate);
    let computed = krate.verdicts();
    let stamp = users_stamp(&krate);
    assert!(stamp.0.is_some(), "aged: trusted fingerprint");
    krate.plant("value", 42.into());
    assert_eq!(krate.verdicts_and_reads(), (42, 0), "a stat-only hit");

    // Touched: another mtime, the same content.
    let aged = fs::metadata(&krate.users).unwrap().modified().unwrap();
    let touched = aged - std::time::Duration::from_secs(60);
    crate::trust::test_support::set_mtime(&krate.users, touched);
    assert_eq!(krate.verdicts(), 42, "verified by content, not recomputed");
    let restamped = users_stamp(&krate);
    assert_ne!(restamped.0, stamp.0, "the record holds the new fingerprint");
    assert_eq!(restamped.1, stamp.1);
    assert_eq!(krate.verdicts_and_reads(), (42, 0), "stat-only again");

    // Rewritten with the same length, the mtime restored.
    fs::write(&krate.users, "pub async fn LIST() {}\n").unwrap();
    crate::trust::test_support::set_mtime(&krate.users, touched);
    assert_eq!(
        krate.verdicts() == computed,
        cfg!(unix),
        "the change time tells where the platform exposes it"
    );
    let _mode = crate::env_access::test_env::set_var("VESPERA_CACHE_VERIFY", "content");
    assert_eq!(krate.verdicts(), computed, "content mode reads every file");
    assert_eq!(users_stamp(&krate).0, None, "and trusts no fingerprint");
    krate.plant("value", 42.into());
    assert_eq!(krate.verdicts(), 42, "unchanged content");
}

/// L2: a record built on a value an earlier computation of the process left
/// in a `Tracked` memo (the path-declaration walk) lists the canonical answers
/// that value depends on, not only the ones asked while it was written.
#[test]
fn a_record_built_on_a_cached_walk_keeps_its_canonical_answers() {
    let krate = new_crate();
    let _manifest = crate::env_access::test_env::set_var(
        "CARGO_MANIFEST_DIR",
        krate.folder.parent().unwrap().parent().unwrap(),
    );
    let read = || -> Record { serde_json::from_slice(&fs::read(&krate.record).unwrap()).unwrap() };
    bump_epoch();
    let compute = || {
        storage_verdicts(
            &krate.record,
            &HashMap::new(),
            &krate.routes,
            &krate.folder,
            &[],
        )
    };
    let computed = compute();
    let first = read();
    assert!(!first.canonical.is_empty(), "the walk canonicalized");
    // Same epoch: every memo of the first computation is served as is.
    fs::remove_file(&krate.record).unwrap();
    assert_eq!(compute(), computed);
    assert_eq!(read().canonical, first.canonical);
    assert_eq!(read().files.len(), first.files.len());
}

/// L1: two builds writing the record at once never leave a file that parses
/// as neither (a plain write of two different lengths can interleave).
#[test]
fn concurrent_writers_never_tear_the_record() {
    let temp = tempfile::TempDir::new().unwrap();
    let path = temp.path().join("vespera").join("app.verdicts");
    let record = |value: u64, files: usize| Record {
        format: FORMAT,
        key: 1,
        value,
        files: (0..files)
            .map(|n| (PathBuf::from(format!("src/routes/file{n}.rs")), None))
            .collect(),
        dirs: Vec::new(),
        canonical: Vec::new(),
    };
    let (small, large) = (record(1, 1), record(2, 2_000));
    write_record(&path, &small);
    std::thread::scope(|scope| {
        for record in [&small, &large] {
            scope.spawn(|| {
                for _ in 0..40 {
                    write_record(&path, record);
                }
            });
        }
        for _ in 0..200 {
            if let Ok(bytes) = fs::read(&path) {
                let read: Record = serde_json::from_slice(&bytes).expect("a whole record");
                assert!(read.files.len() == 1 || read.files.len() == 2_000);
            }
        }
    });
}

/// The `mod` table of a route file the crate root loads through `#[path]` is
/// read off the crate root: the record keeps that file as an input, so
/// renaming the declaration recomputes the hash, and the key covers the
/// scanned files (the same folder scanned with another file is another record).
#[test]
fn a_crate_root_path_declaration_is_an_input_and_the_scan_is_keyed() {
    let krate = new_crate();
    let src = krate.folder.parent().unwrap();
    let lib = src.join("lib.rs");
    let admin = krate.folder.join("admin.rs");
    fs::write(&admin, "pub async fn panel() {}\n").unwrap();
    fs::write(
        &lib,
        "pub mod routes;\n#[path = \"routes/admin.rs\"]\nmod admin;\n",
    )
    .unwrap();
    let _manifest =
        crate::env_access::test_env::set_var("CARGO_MANIFEST_DIR", src.parent().unwrap());
    let scanned = [(krate.users.clone(), 0), (admin.clone(), 0)];
    let verdicts = |scanned: &[(PathBuf, u64)]| {
        let env = crate::env_access::test_env::snapshot();
        std::thread::scope(|scope| {
            let run = || {
                crate::env_access::test_env::install(env);
                bump_epoch();
                storage_verdicts(
                    &krate.record,
                    &HashMap::new(),
                    &krate.routes,
                    &krate.folder,
                    scanned,
                )
            };
            scope.spawn(run).join().unwrap()
        })
    };

    let first = verdicts(&scanned);
    let record: Record = serde_json::from_slice(&fs::read(&krate.record).unwrap()).unwrap();
    assert!(
        record.files.iter().any(|(path, _)| *path == lib),
        "the crate root is an input"
    );
    assert_eq!(verdicts(&scanned), first, "unchanged: served");

    fs::write(
        &lib,
        "pub mod routes;\n#[path = \"routes/admin.rs\"]\nmod panel;\n",
    )
    .unwrap();
    assert_ne!(verdicts(&scanned), first, "the declaration names it anew");

    // Another scan of the folder is another key, and another table.
    let without_admin = [(krate.users.clone(), 0)];
    assert_ne!(verdicts(&without_admin), first);
}

/// Two documented types sharing a Rust name are part of the key (which of
/// them a bare use means is part of the hash); a crate without such a pair
/// keys nothing for it but which type stands where.
#[test]
fn the_key_covers_the_types_sharing_a_rust_name() {
    let krate = new_crate();
    let src = krate.folder.parent().unwrap();
    let key = |shared: bool, definition: &str| {
        let schema = |module: &str, name: &str| {
            let file = src.join(format!("{module}.rs"));
            fs::write(&file, "pub struct Page;\n").unwrap();
            let ident = if shared { "Page" } else { name };
            let meta = StructMetadata::new(name.to_string(), definition.to_string())
                .with_source_identity(format!("{}::{ident}@1:1", file.display()));
            (name.to_string(), meta)
        };
        bump_epoch();
        let storage = HashMap::from([schema("a", "Page"), schema("b", "RowPage")]);
        record_key(&storage, &krate.routes, &krate.folder, &[])
    };
    let apart = key(false, "pub struct Page ;");
    assert_eq!(
        key(false, "pub struct Page { a : u8 }"),
        apart,
        "nothing shared: no definition is keyed"
    );
    assert_ne!(key(true, "pub struct Page ;"), apart);
}

/// Modules that declare one type alike share a schema, of which the storage keeps
/// one: which modules do is part of the key.
#[test]
fn the_key_covers_the_modules_that_declare_a_type_alike() {
    const PAGE: &str = "pub struct Page { pub no: u32 }";
    let krate = new_crate();
    let src = krate.folder.parent().unwrap();
    let root = src.parent().unwrap();
    let _crate = crate::env_access::test_env::set_var("CARGO_MANIFEST_DIR", root);
    fs::write(src.join("lib.rs"), "mod a;\nmod b;\nmod routes;\n").unwrap();
    let key_with = |module: &str| {
        let file = src.join(format!("{module}.rs"));
        fs::write(&file, PAGE).unwrap();
        bump_epoch();
        let page = StructMetadata::new("Page".to_string(), PAGE.to_string())
            .with_source_identity(format!("{}::Page@1:11", file.display()));
        crate::schema_impl::register_schema("Page".to_string(), page).unwrap();
        record_key(&HashMap::new(), &krate.routes, &krate.folder, &[])
    };
    let alone = key_with("a");
    assert_eq!(key_with("a"), alone);
    assert_ne!(key_with("b"), alone);
}

/// Which handlers are stored is part of the key: a `--cfg` or an attribute
/// macro can change it, no file does.
#[test]
fn the_key_covers_the_stored_handlers() {
    let krate = new_crate();
    let key = |fn_name: &str, own_test_only: bool| {
        let route = StoredRouteInfo {
            fn_name: fn_name.to_owned(),
            own_test_only,
            ..krate.routes[0].clone()
        };
        record_key(&HashMap::new(), &[route], &krate.folder, &[])
    };
    assert_eq!(key("list", false), key("list", false));
    assert_ne!(key("list", false), key("find", false));
    assert_ne!(key("list", false), key("list", true));
}

/// Which stored type stands where is part of the key: two types that swapped
/// their places are not the same crate, documented or not.
#[test]
fn the_key_covers_which_type_stands_where() {
    let krate = new_crate();
    let key = |a: &str, b: &str, documented: bool| {
        let schema = |name: &str, position: &str| {
            let mut meta = StructMetadata::new(name.to_string(), "struct A ;".to_string())
                .with_source_identity(format!("src/models.rs::A@{position}"));
            meta.include_in_openapi = documented;
            (name.to_string(), meta)
        };
        let storage = HashMap::from([schema("A", a), schema("B", b)]);
        record_key(&storage, &krate.routes, &krate.folder, &[])
    };
    for documented in [true, false] {
        assert_eq!(key("1:7", "2:7", documented), key("1:7", "2:7", documented));
        assert_ne!(key("1:7", "2:7", documented), key("2:7", "1:7", documented));
        assert_ne!(key("1:7", "2:7", documented), key("1:7", "3:7", documented));
    }
}

/// A `vespera!` expanded before its route modules documents their handlers
/// from the files, expanding a return-type alias through its definition
/// outside the route folder: that definition is part of the hash. Once
/// `#[route]` stored the file's handlers, their stored (expanded) signatures
/// are keyed with the storage instead, and nothing is asked here.
#[test]
fn the_alias_of_an_unstored_handler_is_part_of_the_hash() {
    let krate = new_crate();
    let src = krate.folder.parent().unwrap();
    let error = src.join("error.rs");
    fs::write(src.join("lib.rs"), "pub mod error;\npub mod routes;\n").unwrap();
    fs::write(&error, "pub type ApiResult<T> = Result<Json<T>, String>;\n").unwrap();
    fs::write(
        &krate.users,
        "use crate::error::ApiResult;\n#[vespera::route(get)]\n\
         pub async fn list() -> ApiResult<u32> { todo!() }\n",
    )
    .unwrap();
    let _manifest =
        crate::env_access::test_env::set_var("CARGO_MANIFEST_DIR", src.parent().unwrap());
    let scanned = [(krate.users.clone(), 0)];
    let verdicts = |routes: &[StoredRouteInfo]| {
        let env = crate::env_access::test_env::snapshot();
        std::thread::scope(|scope| {
            let run = || {
                crate::env_access::test_env::install(env);
                bump_epoch();
                let storage = HashMap::new();
                storage_verdicts(&krate.record, &storage, routes, &krate.folder, &scanned)
            };
            scope.spawn(run).join().unwrap()
        })
    };

    let stored = verdicts(&krate.routes);
    fs::remove_file(&krate.record).unwrap();
    let unstored = verdicts(&[]);
    // The alias lookup compares the names of every source file by value; the
    // record keeps the files they were read from, so the hash is recorded
    // (and a hit of this crate does not compute it again).
    assert!(krate.record.exists(), "recorded");
    krate.plant("value", 42.into());
    assert_eq!(verdicts(&[]), 42, "unchanged: the record is reused");
    fs::write(
        &error,
        "pub type ApiResult<T> = Result<Json<Vec<T>>, String>;\n",
    )
    .unwrap();
    let edited = verdicts(&[]);
    assert!(
        edited != 42 && edited != unstored,
        "the alias names another type: its file is an input of the record"
    );
    assert_eq!(verdicts(&krate.routes), stored, "stored: keyed elsewhere");

    // A route module behind a `cfg` this build cannot count on is unstored in
    // every build and documented in none: with the handler-less `mod.rs` and
    // an unreadable file it asks for nothing, so the hash is recorded.
    let admin = krate.folder.join("admin.rs");
    fs::write(&admin, fs::read_to_string(&krate.users).unwrap()).unwrap();
    fs::write(
        krate.folder.join("mod.rs"),
        "pub mod users;\n#[cfg(feature = \"admin\")]\npub mod admin;\n",
    )
    .unwrap();
    let files = ["users.rs", "admin.rs", "mod.rs", "gone.rs"];
    let scanned: Vec<(PathBuf, u64)> = files.map(|file| (krate.folder.join(file), 0)).into();
    let gated = {
        let env = crate::env_access::test_env::snapshot();
        let run = || {
            crate::env_access::test_env::install(env);
            bump_epoch();
            let storage = HashMap::new();
            storage_verdicts(
                &krate.record,
                &storage,
                &krate.routes,
                &krate.folder,
                &scanned,
            )
        };
        std::thread::scope(|scope| scope.spawn(run).join().unwrap())
    };
    assert!(krate.record.exists(), "recorded");
    krate.plant("value", 42.into());
    assert_ne!(gated, 42);
}
