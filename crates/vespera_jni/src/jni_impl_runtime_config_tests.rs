use super::{runtime_worker_threads, set_runtime_worker_threads};

/// One test owns the process-global `OnceLock`: setter wins,
/// clamping applies, and later writes are rejected.
///
/// Runs in a CHILD process: the worker-count `OnceLock` is process-global, and
/// another in-process test (or a future one) that sets it first would make the
/// first-set assertion order-dependent. The child runs only this test.
#[test]
fn setter_fixes_clamped_value_first_wins() {
    const CHILD_ENV: &str = "VESPERA_JNI_RUNTIME_CONFIG_TEST_CHILD";
    if std::env::var_os(CHILD_ENV).is_none() {
        let output = std::process::Command::new(
            std::env::current_exe().expect("current unit-test executable"),
        )
        .args([
            "--exact",
            "jni_impl::runtime_config_tests::setter_fixes_clamped_value_first_wins",
            "--nocapture",
        ])
        .env(CHILD_ENV, "1")
        .output()
        .expect("run isolated runtime-config child test");
        assert!(
            output.status.success() && String::from_utf8_lossy(&output.stdout).contains("1 passed"),
            "isolated runtime-config test failed:\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }

    assert!(set_runtime_worker_threads(99_999), "first set must win");
    assert_eq!(
        runtime_worker_threads(),
        Some(1024),
        "value must clamp to the upper bound"
    );
    assert!(
        !set_runtime_worker_threads(4),
        "second set must be rejected once fixed"
    );
    assert_eq!(runtime_worker_threads(), Some(1024));
}
