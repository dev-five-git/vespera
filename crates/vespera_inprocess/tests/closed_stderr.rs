//! A warning that cannot be written must not take the dispatch down.
//!
//! An invalid `VESPERA_*` value is reported once on stderr and the default is
//! used. `eprintln!` panics when stderr cannot be written (a supervisor that
//! closed the read end of the pipe), and it ran inside the knob's `OnceLock`
//! initialiser, so the knob stayed unset and EVERY dispatch panicked again.

use std::io::{BufRead, Write};
use std::process::{Command, Stdio};

use axum::Router;
use axum::routing::post;
use vespera_inprocess::{dispatch_from_bytes, register_app};

/// Set only in the child process, whose stderr is closed.
const CHILD: &str = "VESPERA_CLOSED_STDERR_TEST_CHILD";

#[test]
fn an_unwritable_warning_does_not_fail_the_dispatch() {
    if std::env::var_os(CHILD).is_some() {
        return dispatch_with_invalid_knobs();
    }
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "an_unwritable_warning_does_not_fail_the_dispatch",
        ])
        .arg("--nocapture")
        .env(CHILD, "1")
        // One knob per parser: the numeric ones and the boolean one.
        .env("VESPERA_MAX_REQUEST_BYTES", "10MB")
        .env("VESPERA_DEFAULT_JSON_CONTENT_TYPE", "maybe")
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

fn dispatch_with_invalid_knobs() {
    // A panic message goes to stderr by default: this child has none.
    std::panic::set_hook(Box::new(|panic| println!("{panic}")));
    std::io::stdin()
        .lock()
        .read_line(&mut String::new())
        .unwrap();
    // The premise: this process cannot write to stderr.
    assert!(writeln!(std::io::stderr(), "unwritable").is_err());

    register_app(|| Router::new().route("/", post(|body: String| async { body })));
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    let header = br#"{"v":1,"method":"POST","path":"/"}"#;
    let mut wire = u32::try_from(header.len()).unwrap().to_be_bytes().to_vec();
    wire.extend_from_slice(header);
    wire.extend_from_slice(b"hello");
    for _ in 0..2 {
        let response = dispatch_from_bytes(wire.clone(), &runtime);
        let text = String::from_utf8_lossy(&response);
        assert!(text.contains(r#""status":200"#), "{text}");
        assert!(text.ends_with("hello"), "{text}");
    }
}
