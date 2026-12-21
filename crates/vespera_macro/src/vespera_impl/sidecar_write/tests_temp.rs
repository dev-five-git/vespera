//! Sidecar of `sidecar_write.rs`: the temp file names (per-process token,
//! exclusive creation), the rename retry and the once-per-process sweep.

use std::fs;

use rstest::rstest;
use tempfile::TempDir;

use super::*;

/// A temp file is created under a name with the process token: the name is
/// ours (`is_pid_and_counter` sweeps it), and the token is one per process.
#[test]
fn temp_files_carry_the_process_token_and_are_created_exclusively() {
    let temp = TempDir::new().unwrap();
    let target = temp.path().join("spec.json");
    let (name, file) = create_temp(&target, "spec.json").unwrap();
    drop(file);
    let name = name.file_name().unwrap().to_string_lossy().into_owned();
    let rest = name
        .strip_prefix(".spec.json.")
        .and_then(|rest| rest.strip_suffix(".tmp"))
        .unwrap();
    assert!(is_pid_and_counter(rest), "{name}");
    assert!(
        rest.contains(&format!("{:016x}", process_token())),
        "{name}"
    );
    assert_eq!(process_token(), process_token(), "one token per process");
}

#[rstest]
#[case::current("123-0123456789abcdef-4", true)]
#[case::legacy("123-4", true)]
#[case::token_not_hex("123-0123456789abcdeg-4", false)]
#[case::token_wrong_length("123-0123-4", false)]
#[case::four_parts("1-0123456789abcdef-2-3", false)]
#[case::not_numbers("x-4", false)]
#[case::empty_counter("123-", false)]
fn only_our_temp_name_shapes_are_swept(#[case] text: &str, #[case] ours: bool) {
    assert_eq!(is_pid_and_counter(text), ours);
}

/// A rename that keeps failing is reported after its attempts: here a
/// non-empty directory cannot be replaced by a file, and it is left intact.
#[test]
fn a_rename_that_keeps_failing_is_reported() {
    let temp = TempDir::new().unwrap();
    let from = temp.path().join("from");
    let to = temp.path().join("to");
    fs::write(&from, "x").unwrap();
    fs::create_dir(&to).unwrap();
    fs::write(to.join("inner"), "").unwrap();
    assert!(rename_over(&from, &to).is_err());
    assert!(to.join("inner").exists());
}

/// A failure that can pass is retried for every attempt, then reported; one
/// that cannot is reported at once, without the waits (100 ms in all).
#[test]
fn only_a_failure_that_can_pass_is_retried() {
    let temp = TempDir::new().unwrap();
    let from = temp.path().join("from");
    let to = temp.path().join("to");
    fs::write(&from, "x").unwrap();
    fs::create_dir(&to).unwrap();
    fs::write(to.join("inner"), "").unwrap();

    let started = std::time::Instant::now();
    assert!(rename_retrying(&from, &to, |_| true).is_err());
    assert!(
        started.elapsed() >= Duration::from_millis(100),
        "every attempt was made"
    );

    let started = std::time::Instant::now();
    assert!(rename_retrying(&from, &to, |_| false).is_err());
    assert!(started.elapsed() < Duration::from_millis(100), "no wait");
    assert!(from.exists() && to.join("inner").exists());
}

/// The sweep of a target runs once per process: the second call on the same
/// target is refused, another target is not.
#[test]
fn the_sweep_of_a_target_runs_once_per_process() {
    let temp = TempDir::new().unwrap();
    let first = temp.path().join("a.json");
    let second = temp.path().join("b.json");
    assert!(first_sweep_of(&first));
    assert!(!first_sweep_of(&first));
    assert!(first_sweep_of(&second));
}

/// A later write of a target this process already swept does not sweep again:
/// an old interrupted temp file of its name stays. (The first write of a
/// target sweeps it, see `write_atomic_sweeps_old_interrupted_temps_of_its_own_target`.)
#[test]
fn a_later_write_does_not_repeat_the_sweep() {
    let temp = TempDir::new().unwrap();
    let path = temp.path().join("routes-once.cache");
    replace_record(&path, "one").unwrap();
    let leftover = temp.path().join(".routes-once.cache.1-2.tmp");
    fs::write(&leftover, "x").unwrap();
    fs::File::options()
        .write(true)
        .open(&leftover)
        .unwrap()
        .set_modified(SystemTime::now() - Duration::from_secs(60 * 60))
        .unwrap();
    replace_record(&path, "two").unwrap();
    assert!(leftover.exists(), "the target was swept already");
    assert_eq!(fs::read_to_string(&path).unwrap(), "two");
}

/// When every candidate name is taken, `create_temp` gives up after its
/// attempts and reports the last `AlreadyExists`, and no temp file is taken
/// over. The counter is process-wide, so the test takes the next counter
/// values from a probe and fills a range of names well past the attempts.
#[test]
fn create_temp_gives_up_when_every_attempted_name_is_taken() {
    let temp = TempDir::new().unwrap();
    let target = temp.path().join("spec.json");
    let (probe, probe_file) = create_temp(&target, "spec.json").unwrap();
    let probe_name = probe.file_name().unwrap().to_string_lossy().into_owned();
    let next: u64 = probe_name
        .strip_suffix(".tmp")
        .and_then(|rest| rest.rsplit('-').next())
        .and_then(|counter| counter.parse::<u64>().ok())
        .unwrap()
        + 1;
    drop(probe_file);
    fs::remove_file(&probe).unwrap();
    let pid = std::process::id();
    let process_tag = process_token();
    let taken: Vec<PathBuf> = (next..next + 512)
        .map(|counter| {
            let name = temp
                .path()
                .join(format!(".spec.json.{pid}-{process_tag:016x}-{counter}.tmp"));
            fs::write(&name, "held").unwrap();
            name
        })
        .collect();

    let error = create_temp(&target, "spec.json").unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::AlreadyExists, "{error}");
    for name in &taken {
        assert_eq!(fs::read_to_string(name).unwrap(), "held", "{name:?}");
    }
}
