//! A diagnostic that cannot be written must not take its reporter down.
//!
//! `eprintln!` panics when stderr cannot be written (a supervisor that closed
//! the read end of the pipe). A cron job's scheduler reports a skipped run, so
//! that panic ended the schedule; a validation pattern is compiled inside a
//! `LazyLock`, which it poisoned: every later request panicked. (With `tracing`
//! the diagnostics are events and nothing is written.)
#![cfg(all(feature = "cron", feature = "validation"))]

use std::io::{BufRead, Write};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};

use vespera::cron::CronJob;

/// Set only in the child process, whose stderr is closed.
const CHILD: &str = "VESPERA_CLOSED_STDERR_TEST_CHILD";

/// Panics of the child process.
static PANICS: AtomicUsize = AtomicUsize::new(0);

#[test]
fn an_unwritable_diagnostic_is_dropped() {
    if std::env::var_os(CHILD).is_some() {
        return report_without_stderr();
    }
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "an_unwritable_diagnostic_is_dropped",
            "--nocapture",
        ])
        .env(CHILD, "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // Close the read end first, then let the child go on.
    drop(child.stderr.take());
    child.stdin.take().unwrap().write_all(b"go\n").unwrap();
    let output = child.wait_with_output().unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "the child failed:\n{stdout}");
    assert!(stdout.contains("1 passed"), "no test ran:\n{stdout}");
}

fn report_without_stderr() {
    // A panic message goes to stderr by default: this child has none.
    std::panic::set_hook(Box::new(|panic| {
        PANICS.fetch_add(1, Ordering::SeqCst);
        println!("{panic}");
    }));
    std::io::stdin()
        .lock()
        .read_line(&mut String::new())
        .unwrap();
    // The premise: this process cannot write to stderr.
    assert!(writeln!(std::io::stderr(), "unwritable").is_err());

    let nothing = vespera::__validation::compile_pattern("(");
    assert!(!nothing.is_match(""));

    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    runtime.block_on(async {
        // Its scheduler reports the expression once and ends.
        vespera::cron::start([CronJob::new("no expression", || Box::pin(async {}))]);
        tokio::task::yield_now().await;
    });
    assert_eq!(PANICS.load(Ordering::SeqCst), 0);
}
