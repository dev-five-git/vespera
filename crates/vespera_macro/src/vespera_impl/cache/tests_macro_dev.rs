//! The record of the macro sources' content hash (`macro-dev.hash`): read by
//! every rustc process after the first instead of hashing the sources again.

use std::fs;

use super::*;

/// The hash is computed once per metadata fingerprint and read back after
/// that; another fingerprint (edited sources, a checkout) computes its own, a
/// packaged macro and a missing or unreadable record compute without one.
#[test]
fn the_content_hash_is_recorded_per_fingerprint() {
    let temp = tempfile::TempDir::new().unwrap();
    let record = temp.path().join("vespera").join("macro-dev.hash");
    let ask = |fingerprint: u64, computed: u64| {
        recorded_content_hash(Some(&record), fingerprint, || computed)
    };

    assert_eq!(ask(7, 41), 41, "computed, then recorded");
    assert_eq!(fs::read_to_string(&record).unwrap().trim().len(), 33);
    assert_eq!(
        recorded_content_hash(Some(&record), 7, || panic!("recorded")),
        41
    );

    assert_eq!(ask(8, 42), 42, "another fingerprint is another content");
    assert_eq!(ask(7, 43), 43, "one fingerprint is recorded at a time");

    // A packaged macro has no fingerprint: nothing is read or recorded.
    let before = fs::read_to_string(&record).unwrap();
    assert_eq!(ask(0, 0), 0);
    assert_eq!(fs::read_to_string(&record).unwrap(), before);

    for corrupt in [
        "",
        "not a record",
        "0000000000000007 zz",
        "zz 0000000000000001",
    ] {
        fs::write(&record, corrupt).unwrap();
        assert_eq!(ask(7, 5), 5, "{corrupt:?}");
        assert_eq!(ask(7, 6), 5, "rewritten");
    }
    assert_eq!(
        recorded_content_hash(None, 7, || 9),
        9,
        "no build directory"
    );
}

/// The process-wide answer is the hash of this macro's own sources, whichever
/// way it was obtained.
#[test]
fn the_process_hash_is_the_sources_hash() {
    assert_eq!(
        macro_dev_content_hash(),
        macro_dev_content_for(Path::new(env!("CARGO_MANIFEST_DIR")))
    );
}
