//! Isolated child-process runs for unit tests that pin process-global state
//! (`OnceLock` setters, the shared runtime's shutdown).
//!
//! The parent re-runs its own test binary with `--exact <test>` and a marker
//! env var set; the child then runs the real assertions.  libtest exits 0
//! when a filter matches nothing, so the parent also insists that the child
//! reports `1 passed`: a renamed or moved test then fails loudly instead of
//! silently skipping its assertions.  A child that never exits (a deadlock in
//! the code under test) is killed at a deadline, so the parent fails instead
//! of hanging until the CI job times out.

use std::io::Read;
use std::process::{Command, Stdio};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// How long a child may run before it is killed and the parent fails.
const CHILD_DEADLINE: Duration = Duration::from_secs(60);

/// How often the parent polls the child for exit while waiting.
const POLL_INTERVAL: Duration = Duration::from_millis(20);

/// Re-run `test` (its full `module::path::name`) alone in a child process,
/// with `marker` set, `set` env vars applied and `removed` env vars cleared.
/// Panics unless the child exits successfully and ran exactly that one test.
pub fn run_isolated(test: &str, marker: &str, set: &[(&str, &str)], removed: &[&str]) {
    run_isolated_within(test, marker, set, removed, CHILD_DEADLINE);
}

/// [`run_isolated`] with an explicit deadline. A child still running at the
/// deadline is killed, and the parent panics with the output it produced.
fn run_isolated_within(
    test: &str,
    marker: &str,
    set: &[(&str, &str)],
    removed: &[&str],
    deadline: Duration,
) {
    let mut cmd = Command::new(std::env::current_exe().expect("current unit-test executable"));
    cmd.args(["--exact", test, "--nocapture"])
        .env(marker, "1")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (key, value) in set {
        cmd.env(key, value);
    }
    for key in removed {
        cmd.env_remove(key);
    }
    let mut child = cmd.spawn().expect("spawn isolated child test");
    // Drain both pipes while the child runs: a child that fills a pipe
    // buffer would otherwise block on write and never exit.
    let stdout = drain(child.stdout.take().expect("piped stdout"));
    let stderr = drain(child.stderr.take().expect("piped stderr"));
    let started = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait().expect("poll isolated child test") {
            break status;
        }
        if started.elapsed() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!(
                "isolated test `{test}` did not finish within {deadline:?}:\nstdout:\n{}\nstderr:\n{}",
                join(stdout),
                join(stderr)
            );
        }
        std::thread::sleep(POLL_INTERVAL);
    };
    let stdout = join(stdout);
    assert!(
        status.success() && stdout.contains("1 passed"),
        "isolated test `{test}` did not run its one test:\nstdout:\n{stdout}\nstderr:\n{}",
        join(stderr)
    );
}

/// Read a child's pipe to its end on a helper thread.
fn drain<R: Read + Send + 'static>(mut pipe: R) -> JoinHandle<String> {
    std::thread::spawn(move || {
        let mut bytes = Vec::new();
        // A read error only truncates the captured text for the message.
        let _ = pipe.read_to_end(&mut bytes);
        String::from_utf8_lossy(&bytes).into_owned()
    })
}

/// The text a [`drain`] thread captured (empty if it panicked).
fn join(reader: JoinHandle<String>) -> String {
    reader.join().unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::{run_isolated, run_isolated_within};
    use std::time::Duration;

    /// Marker for the sleeping child below; set only inside a child run.
    const SLEEP_MARKER: &str = "VESPERA_TEST_CHILD_SLEEP_MARKER";

    /// A name that matches no test used to pass vacuously (exit 0, `0 passed`).
    #[test]
    #[cfg_attr(miri, ignore = "re-executes the test binary as a child process")]
    #[should_panic(expected = "did not run its one test")]
    fn a_child_that_runs_no_test_fails_the_parent() {
        run_isolated(
            "test_child::tests::no_such_test_anywhere",
            "VESPERA_TEST_CHILD_MISSING_MARKER",
            &[],
            &[],
        );
    }

    /// Runs only inside a child started with [`SLEEP_MARKER`]; in the parent
    /// it returns at once. It stands in for a child that never exits.
    #[test]
    #[cfg_attr(miri, ignore = "re-executes the test binary as a child process")]
    fn sleeps_only_inside_a_child() {
        if std::env::var_os(SLEEP_MARKER).is_some() {
            std::thread::sleep(Duration::from_secs(3600));
        }
    }

    /// A child still running at the deadline is killed and the parent fails
    /// with a message, instead of waiting for the child forever.
    #[test]
    #[cfg_attr(miri, ignore = "re-executes the test binary as a child process")]
    #[should_panic(expected = "did not finish within")]
    fn a_hung_child_is_killed_at_the_deadline() {
        run_isolated_within(
            "test_child::tests::sleeps_only_inside_a_child",
            SLEEP_MARKER,
            &[],
            &[],
            Duration::from_millis(500),
        );
    }
}
