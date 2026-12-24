//! A message that cannot be written must not take the host down.
//!
//! An invalid `VESPERA_*` value is reported once on stderr and the default is
//! used. `eprintln!` panics when stderr cannot be written (a supervisor that
//! closed the read end of the pipe), and it ran inside the knob's `OnceLock`
//! initialiser, so the knob stayed unset and EVERY dispatch panicked again.
//! The other messages of the crate take the same way out.

use std::io::{BufRead, Write};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use axum::Router;
use axum::routing::post;
use vespera_inprocess::{dispatch_from_bytes, register_app};

/// Set only in the child process, whose stderr is closed.
const CHILD: &str = "VESPERA_CLOSED_STDERR_TEST_CHILD";

/// Run `body` in a child process (this binary, only `test`, with `env`) that
/// cannot write to its stderr.
fn without_stderr(test: &str, env: &[(&str, &str)], body: fn()) {
    if std::env::var_os(CHILD).is_some() {
        // A panic message goes to stderr by default: this child has none.
        std::panic::set_hook(Box::new(|panic| println!("{panic}")));
        std::io::stdin()
            .lock()
            .read_line(&mut String::new())
            .unwrap();
        // The premise: this process cannot write to stderr. A process another test is
        // starting right now holds the read end too, until it runs its own program.
        let started = Instant::now();
        while writeln!(std::io::stderr(), "unwritable").is_ok() {
            assert!(
                started.elapsed() < Duration::from_secs(30),
                "stderr is open"
            );
            std::thread::sleep(Duration::from_millis(1));
        }
        return body();
    }
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", test, "--nocapture"])
        .env(CHILD, "1")
        .envs(env.iter().copied())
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

#[test]
fn an_unwritable_warning_does_not_fail_the_dispatch() {
    // One knob per parser: the numeric ones and the boolean one.
    let knobs = [
        ("VESPERA_MAX_REQUEST_BYTES", "10MB"),
        ("VESPERA_DEFAULT_JSON_CONTENT_TYPE", "maybe"),
    ];
    let name = "an_unwritable_warning_does_not_fail_the_dispatch";
    without_stderr(name, &knobs, || {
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
    });
}

/// The shared runtime is built although its worker count is no number, and a
/// hook that panics does not take the next one with it.
#[cfg(feature = "runtime")]
#[test]
fn an_unwritable_warning_does_not_fail_the_shared_runtime() {
    use std::sync::atomic::{AtomicBool, Ordering};
    use vespera_inprocess::runtime::{
        block_on_shared_runtime, on_shared_runtime, start_runtime_for_hooks,
    };

    static SECOND_HOOK_RAN: AtomicBool = AtomicBool::new(false);
    let test = "an_unwritable_warning_does_not_fail_the_shared_runtime";
    without_stderr(test, &[("VESPERA_RUNTIME_WORKERS", "many")], || {
        on_shared_runtime(Box::new(|_| panic!("the first hook")));
        on_shared_runtime(Box::new(|_| SECOND_HOOK_RAN.store(true, Ordering::SeqCst)));
        assert!(start_runtime_for_hooks());
        assert!(SECOND_HOOK_RAN.load(Ordering::SeqCst));
        assert_eq!(block_on_shared_runtime(async { 7 }), Some(7));
    });
}

#[cfg(feature = "ffi")]
#[allow(unsafe_code)]
mod init {
    vespera_inprocess::ffi_app!(axum::Router::new);
}

/// `vespera_init` answers with the reason it could not write.
#[cfg(feature = "ffi")]
#[test]
fn an_unwritable_reason_keeps_the_code_of_a_refused_registration() {
    let test = "an_unwritable_reason_keeps_the_code_of_a_refused_registration";
    without_stderr(test, &[], || {
        // Registering from inside a router factory is refused.
        let outer = vespera_inprocess::try_register_app_named("outer", || {
            let refused = vespera_inprocess::ffi::VESPERA_ERR_REGISTRATION;
            assert_eq!(init::vespera_init(), refused);
            Router::new()
        });
        assert_eq!(outer, Ok(true));
    });
}
