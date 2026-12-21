use std::collections::HashMap;
use std::fs;

use super::*;
use crate::schema_macro::file_cache::bump_epoch;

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
    fn verdicts(&self) -> u64 {
        bump_epoch();
        storage_verdicts(&self.record, &HashMap::new(), &self.routes, &self.folder)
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
    assert!(!stored.canonical.is_empty(), "the src dir is canonicalized");

    krate.plant("value", 42.into());
    assert_eq!(krate.verdicts(), 42, "unchanged inputs: reused");

    fs::write(&krate.users, "pub async fn list() { /* edited */ }\n").unwrap();
    assert_eq!(krate.verdicts(), computed, "an edited input: recomputed");

    krate.plant("value", 42.into());
    let mut other = krate.routes.clone();
    other.push(StoredRouteInfo {
        file_path: Some(krate.folder.join("mod.rs").display().to_string()),
        ..StoredRouteInfo::default()
    });
    bump_epoch();
    assert_ne!(
        storage_verdicts(&krate.record, &HashMap::new(), &other, &krate.folder),
        42,
        "another key: recomputed"
    );

    krate.verdicts();
    let mut record: serde_json::Value =
        serde_json::from_slice(&fs::read(&krate.record).unwrap()).unwrap();
    record["files"][0][1] = serde_json::json!([0, 2_000_000_000u32, 0]);
    record["value"] = 42.into();
    fs::write(&krate.record, record.to_string()).unwrap();
    assert_eq!(
        krate.verdicts(),
        computed,
        "a corrupt fingerprint: recomputed"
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
    let key = || record_key(&HashMap::new(), &krate.routes, &krate.folder);
    let without = key();
    let _args = crate::env_access::test_env::set_var(
        crate::env_access::COMPILER_ARGS_KEY,
        "rustc\n--crate-name\napp\n--cfg\nfeature=\"x\"",
    );
    assert_ne!(key(), without);
}

/// A listing input is recorded with its fingerprint.
#[test]
fn listings_are_recorded() {
    let record = record_of(1, 2, &[PlainDep::Dir(PathBuf::from("src"), 7)], Vec::new()).unwrap();
    assert_eq!(record.dirs, [(PathBuf::from("src"), 7)]);
    assert_eq!(record.files.len(), 0);
}
