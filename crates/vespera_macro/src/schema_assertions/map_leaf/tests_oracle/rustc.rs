//! The rustc side of the oracle (test-only): the fake `serde_json` and `sea_orm`
//! crates, one type-check of a batch per build, and the mapping of its errors back
//! to the source lines.

use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

/// The fake extern crates a batch is checked against.
pub(super) struct Fakes {
    /// The directory holding the rlibs (the `-L` path of their own dependencies).
    pub(super) dir: PathBuf,
    pub(super) serde_json: PathBuf,
    pub(super) sea_orm: PathBuf,
}

/// `serde_json`: a map and a value type, enough for the probes to tell them apart.
const SERDE_JSON: &str = "pub struct Map<K, V> { pub key: Option<K>, pub value: Option<V> }\n\
pub enum Value {}\n\
pub mod map { pub use crate::Map; }\n";

/// `sea_orm`: its `JsonValue` alias of `serde_json::Value` and the prelude that re-exports it.
const SEA_ORM: &str = "pub type JsonValue = serde_json::Value;\n\
pub mod prelude { pub use crate::JsonValue; }\n";

/// One error rustc reported in the batch, with the line of its primary span.
#[derive(Debug)]
pub(super) struct ErrorAt {
    pub(super) line: usize,
    pub(super) code: Option<String>,
    pub(super) message: String,
}

/// Builds the fake crates into `dir`.
pub(super) fn build_fakes(rustc: &OsStr, dir: &Path) -> Result<Fakes, String> {
    fs::create_dir_all(dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    let serde_src = dir.join("serde_json.rs");
    fs::write(&serde_src, SERDE_JSON).map_err(|e| e.to_string())?;
    let sea_src = dir.join("sea_orm.rs");
    fs::write(&sea_src, SEA_ORM).map_err(|e| e.to_string())?;
    let serde_json = dir.join("libserde_json.rlib");
    let output = Command::new(rustc)
        .args([
            "--edition",
            "2024",
            "--crate-type",
            "lib",
            "--crate-name",
            "serde_json",
        ])
        .arg("--out-dir")
        .arg(dir)
        .arg(&serde_src)
        .output()
        .map_err(|e| format!("cannot run rustc: {e}"))?;
    check_status(&output, "fake serde_json")?;
    let output = Command::new(rustc)
        .args([
            "--edition",
            "2024",
            "--crate-type",
            "lib",
            "--crate-name",
            "sea_orm",
        ])
        .arg("--extern")
        .arg(extern_arg("serde_json", &serde_json))
        .arg("-L")
        .arg(format!("dependency={}", dir.display()))
        .arg("--out-dir")
        .arg(dir)
        .arg(&sea_src)
        .output()
        .map_err(|e| format!("cannot run rustc: {e}"))?;
    check_status(&output, "fake sea_orm")?;
    Ok(Fakes {
        dir: dir.to_path_buf(),
        serde_json,
        sea_orm: dir.join("libsea_orm.rlib"),
    })
}

fn check_status(output: &Output, what: &str) -> Result<(), String> {
    if output.status.success() {
        Ok(())
    } else {
        Err(format!(
            "{what} did not build: {}",
            String::from_utf8_lossy(&output.stderr)
        ))
    }
}

fn extern_arg(name: &str, path: &Path) -> String {
    format!("{name}={}", path.display())
}

/// Type-checks the batch `src` in one build (`test_build` sets `--cfg test`) and
/// returns its errors. An error rustc reports outside `src` is an `Err`: the oracle
/// cannot place it.
pub(super) fn compile(
    rustc: &OsStr,
    dir: &Path,
    src: &Path,
    fakes: &Fakes,
    test_build: bool,
) -> Result<Vec<ErrorAt>, String> {
    let out = dir.join(if test_build {
        "test-build"
    } else {
        "plain-build"
    });
    fs::create_dir_all(&out).map_err(|e| e.to_string())?;
    let mut command = Command::new(rustc);
    command
        .args([
            "--edition",
            "2024",
            "--crate-type",
            "lib",
            "--crate-name",
            "oracle_batch",
            "--emit=metadata",
            "--error-format=json",
            "-A",
            "warnings",
        ])
        .arg("--out-dir")
        .arg(&out)
        .arg("--extern")
        .arg(extern_arg("serde_json", &fakes.serde_json))
        .arg("--extern")
        .arg(extern_arg("sea_orm", &fakes.sea_orm))
        .arg("-L")
        .arg(format!("dependency={}", fakes.dir.display()));
    if test_build {
        command.args(["--cfg", "test"]);
    }
    let output = command
        .arg(src)
        .output()
        .map_err(|e| format!("cannot run rustc: {e}"))?;
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    let errors = parse_errors(&stderr, src)?;
    if !output.status.success() && errors.is_empty() {
        return Err(format!("rustc failed without a diagnostic: {stderr}"));
    }
    Ok(errors)
}

/// The error diagnostics of rustc's JSON output (one object per line).
fn parse_errors(stderr: &str, src: &Path) -> Result<Vec<ErrorAt>, String> {
    let mut errors = Vec::new();
    for text in stderr.lines() {
        let Ok(diag) = serde_json::from_str::<serde_json::Value>(text) else {
            continue;
        };
        if diag["level"] != "error" {
            continue;
        }
        let message = diag["message"].as_str().unwrap_or_default().to_owned();
        if is_summary(&message) {
            continue;
        }
        let primary = diag["spans"]
            .as_array()
            .and_then(|spans| spans.iter().find(|span| span["is_primary"] == true));
        let line = primary
            .filter(|span| same_file(span["file_name"].as_str(), src))
            .and_then(|span| span["line_start"].as_u64())
            .and_then(|line| usize::try_from(line).ok());
        let Some(line) = line else {
            return Err(format!("rustc error outside the batch: {message}"));
        };
        errors.push(ErrorAt {
            line,
            code: diag["code"]["code"].as_str().map(str::to_owned),
            message,
        });
    }
    Ok(errors)
}

fn is_summary(message: &str) -> bool {
    message.starts_with("aborting due to")
        || message.starts_with("Some errors have detailed explanations")
        || message.starts_with("For more information")
}

fn same_file(name: Option<&str>, src: &Path) -> bool {
    name.is_some_and(|name| Path::new(name).file_name() == src.file_name())
}
