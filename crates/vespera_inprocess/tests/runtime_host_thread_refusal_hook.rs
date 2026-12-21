//! What a panic hook sees of a dispatch refused inside another
//! current-thread runtime's `block_on` (`FOREIGN_CURRENT_THREAD_MSG`).
//!
//! The refusal used to be preceded by a probe panic of Tokio's
//! (`block_in_place`, caught): harmless under the default hook, which only
//! printed a second, misleading message, but a host whose hook ends the
//! process at the first panic — or a library built with `panic = "abort"` —
//! died on Tokio's message and never showed this crate's.  The block_on is
//! now found without a panic, so the refusal is the one panic of the
//! dispatch.
//!
//! The scenario runs in a child process (the hook is process-global and ends
//! the process).
#![cfg(feature = "runtime")]

use std::process::Command;

use vespera_inprocess::runtime::{FOREIGN_CURRENT_THREAD_MSG, block_on_shared_runtime};

/// Set only in the child run.
const CHILD: &str = "VESPERA_REFUSAL_HOOK_CHILD";
/// Prefix of the line the child's hook writes per panic.
const HOOK: &str = "hook saw: ";

#[test]
fn a_refused_dispatch_panics_once_with_its_own_message() {
    if std::env::var_os(CHILD).is_some() {
        return refused_under_a_hook_that_ends_the_process();
    }
    let output = Command::new(std::env::current_exe().expect("test executable"))
        .args([
            "--exact",
            "a_refused_dispatch_panics_once_with_its_own_message",
            "--nocapture",
        ])
        .env(CHILD, "1")
        .output()
        .expect("child run");
    let stderr = String::from_utf8_lossy(&output.stderr);
    let seen: Vec<&str> = stderr
        .lines()
        .filter_map(|line| line.strip_prefix(HOOK))
        .collect();
    assert_eq!(seen, [FOREIGN_CURRENT_THREAD_MSG], "stderr:\n{stderr}");
    assert_eq!(output.status.code(), Some(HOOK_EXIT), "stderr:\n{stderr}");
}

/// Exit code of a child ended by its hook.
const HOOK_EXIT: i32 = 86;

/// Child: a host whose panic hook reports the panic and ends the process (no
/// unwinding, no second panic), dispatching from inside another
/// current-thread runtime's `block_on`.
fn refused_under_a_hook_that_ends_the_process() {
    std::panic::set_hook(Box::new(|info| {
        let payload = info.payload();
        let message = payload
            .downcast_ref::<String>()
            .map(String::as_str)
            .or_else(|| payload.downcast_ref::<&str>().copied())
            .unwrap_or("a payload that is no string");
        eprintln!("{HOOK}{message}");
        // `exit`, not `abort`: the coverage run keeps what the child executed.
        std::process::exit(HOOK_EXIT);
    }));
    // A host thread that dispatched before stays entered…
    assert_eq!(block_on_shared_runtime(async { 1 }), Some(1));
    let single = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    // …and this dispatch waits on a task only the `block_on` it blocks could
    // run: refused once it has waited the patience.
    single.block_on(async { block_on_shared_runtime(async { tokio::spawn(async {}).await }) });
}
