//! Whether the library root declares a module, memoised: asked by every
//! `layout_for` of a library crate (at least once per macro invocation) and by
//! every `src/main.rs` module path, each a full read and parse of `src/lib.rs`.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

use super::file_cache;

/// `(library, module name)` → (epoch the answer was read in, the answer).
type Memo = HashMap<(PathBuf, String), (u64, bool)>;

thread_local! {
    static MEMO: RefCell<Memo> = RefCell::new(HashMap::new());
}

/// Whether the library root `lib` declares a top-level `mod <name>;` the build
/// compiles (a `src/main.rs` declared that way is a module, not a root). An
/// inline `mod <name> { .. }` or a `#[path]` naming another file loads no
/// `src/<name>.rs` (R90-SMA1-L1).
///
/// Memoised per epoch (one macro invocation cannot see the file change), and
/// for the rest of the process under rustc ([`file_cache::sources_stable`]:
/// neither the file nor the compiler's cfg / feature set can change there).
/// Outside rustc an answer of an earlier epoch is never served again, so a
/// long-lived host keeps one generation of answers, not one per name ever asked.
pub fn lib_declares_mod(lib: &Path, name: &str) -> bool {
    let (epoch, stable) = file_cache::epoch_and_stability();
    let key = (lib.to_path_buf(), name.to_string());
    let memo = MEMO.with(|memo| {
        memo.borrow()
            .get(&key)
            .filter(|(at, _)| *at == epoch || stable)
            .map(|(_, declared)| *declared)
    });
    if let Some(declared) = memo {
        return declared;
    }
    let declared = parse_declares_mod(lib, name);
    MEMO.with(|memo| {
        let mut memo = memo.borrow_mut();
        if !stable {
            memo.retain(|_, (at, _)| *at == epoch);
        }
        memo.insert(key, (epoch, declared));
    });
    declared
}

/// The number of memoised answers on this thread (tests).
#[cfg(test)]
fn memo_len() -> usize {
    MEMO.with(|memo| memo.borrow().len())
}

/// [`lib_declares_mod`] computed: the file read through the file cache (an
/// input of an enclosing tracked computation, like every other read; no
/// caller holds the cache borrowed, see `lookups::probe_layout`) and parsed in
/// full (a shallow parse would answer differently for a file with a syntax
/// error in a function body).
fn parse_declares_mod(lib: &Path, name: &str) -> bool {
    file_cache::get_file_content(lib)
        .and_then(|content| {
            file_cache::profile::bump(file_cache::profile::Counter::LayoutParse);
            syn::parse_file(&content).ok()
        })
        .is_some_and(|file| {
            file.items.iter().any(|item| {
                matches!(item, syn::Item::Mod(module)
                    if module.ident == name
                        && module.content.is_none()
                        && loads_own_file(&module.attrs, name)
                        && !crate::schema_macro::cfg_eval::compiled_out(&module.attrs))
            })
        })
}

/// Whether a `mod <name>;` with these attributes loads `<name>.rs` beside the
/// library root: no `#[path]`, or a `#[path]` naming that same file.
fn loads_own_file(attrs: &[syn::Attribute], name: &str) -> bool {
    attrs
        .iter()
        .filter(|attr| attr.path().is_ident("path"))
        .all(|attr| {
            matches!(&attr.meta, syn::Meta::NameValue(named)
                if matches!(&named.value, syn::Expr::Lit(syn::ExprLit { lit: syn::Lit::Str(path), .. })
                    if path.value().trim_start_matches("./") == format!("{name}.rs")))
        })
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;

    /// The answer is reused for the rest of the epoch (an edit is seen by the
    /// next one) and, under rustc, for the rest of the process.
    #[rstest]
    #[case::other_host("target/debug/deps/tests", true)]
    #[case::compiler("rustc\n--crate-name\napp", false)]
    fn memoised_per_epoch_or_process(#[case] args: &str, #[case] sees_edit: bool) {
        let _args =
            crate::env_access::test_env::set_var(crate::env_access::COMPILER_ARGS_KEY, args);
        let temp = tempfile::TempDir::new().unwrap();
        let lib = temp.path().join("lib.rs");
        std::fs::write(&lib, "pub mod main;").unwrap();
        file_cache::bump_epoch();
        assert!(lib_declares_mod(&lib, "main"));
        std::fs::write(&lib, "pub mod other;").unwrap();
        assert!(lib_declares_mod(&lib, "main"), "same epoch: memoised");
        assert!(
            !lib_declares_mod(&lib, "other"),
            "same epoch: another name is read off the file as first read"
        );
        file_cache::bump_epoch();
        assert_eq!(lib_declares_mod(&lib, "main"), !sees_edit);
    }

    /// Outside rustc, a new epoch leaves only its own answers in the memo: a
    /// host asking many names (one per epoch) keeps a bounded memo.
    #[test]
    fn memo_keeps_one_epoch_of_answers_outside_rustc() {
        let temp = tempfile::TempDir::new().unwrap();
        let lib = temp.path().join("lib.rs");
        std::fs::write(&lib, "pub mod main;").unwrap();
        for name in ["a", "b", "c", "d", "e"] {
            file_cache::bump_epoch();
            let _ = lib_declares_mod(&lib, name);
            assert_eq!(memo_len(), 1, "only the current epoch's answer for {name}");
        }
    }
}
