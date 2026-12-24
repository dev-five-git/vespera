use super::*;

#[rstest::rstest]
#[case::plain("pub async fn get_user() {}", "get_user", true)]
#[case::newline("fn\n  get_user()", "get_user", true)]
#[case::raw("pub fn r#type() {}", "r#type", true)]
#[case::unraw_name_of_raw_fn("pub async fn r#match() {}", "match", true)]
#[case::raw_without_space("pub fnr#match() {}", "match", false)]
#[case::at_start_of_file("fn a() {}", "a", true)]
#[case::renamed("pub async fn get_user_v2() {}", "get_user", false)]
#[case::prefix_ident("pub async fn my_get_user() {}", "get_user", false)]
#[case::not_a_declaration("let get_user = 1; get_user();", "get_user", false)]
#[case::fn_suffix_of_ident("pub async fnx get_user() {}", "get_user", false)]
#[case::no_space("fn(get_user)", "get_user", false)]
#[case::absent("", "get_user", false)]
fn declares_fn_matches_whole_declarations(
    #[case] content: &str,
    #[case] name: &str,
    #[case] expected: bool,
) {
    assert_eq!(declares_fn(content, name), expected);
}

/// A renamed handler's old entry is dropped; entries without a readable
/// file are kept, and nothing is cloned when nothing is stale.
#[test]
fn retain_declared_drops_entries_whose_function_is_gone() {
    let temp = tempfile::TempDir::new().unwrap();
    let file = temp.path().join("users.rs");
    std::fs::write(&file, "pub async fn renamed() {}").unwrap();
    crate::schema_macro::file_cache::bump_epoch();
    let path = file.display().to_string();
    let items = vec![
        entry("old_name", &path, "stale"),
        entry("renamed", &path, "live"),
        entry("anything", "missing/file.rs", "unreadable"),
        TestEntry {
            file_path: None,
            ..entry("pathless", "", "pathless")
        },
    ];
    let kept = retain_declared_if(&items, true);
    assert!(matches!(kept, std::borrow::Cow::Owned(_)));
    let payloads: Vec<_> = kept.iter().map(|item| item.payload).collect();
    assert_eq!(payloads, ["live", "unreadable", "pathless"]);
    let live = retain_declared_if(&items[1..], true);
    assert!(matches!(live, std::borrow::Cow::Borrowed(_)));
    // Outside the IDE (rustc, this test binary) nothing is filtered: a
    // `macro_rules!`-generated function has no literal `fn name`.
    assert!(matches!(retain_declared(&items), std::borrow::Cow::Borrowed(all) if all.len() == 4));
}

/// An entry a `macro_rules!` expansion may generate is kept even without a
/// literal `fn <name>` (the IDE filter must not drop it).
#[test]
fn retain_declared_keeps_entries_a_macro_may_generate() {
    let temp = tempfile::TempDir::new().unwrap();
    let file = temp.path().join("generated_routes.rs");
    std::fs::write(
        &file,
        "macro_rules! handler { ($n:ident) => { pub async fn $n() {} } }\nhandler!(list);\n",
    )
    .unwrap();
    crate::schema_macro::file_cache::bump_epoch();
    let path = file.display().to_string();
    let items = vec![
        entry("list", &path, "generated"),
        entry("gone", &path, "stale"),
    ];
    let kept = retain_declared_if(&items, true);
    let payloads: Vec<_> = kept.iter().map(|item| item.payload).collect();
    assert_eq!(payloads, ["generated"]);
}

#[test]
fn retain_declared_drops_a_name_only_a_string_or_a_non_invocation_mentions() {
    let temp = tempfile::TempDir::new().unwrap();
    let file = temp.path().join("renamed_routes.rs");
    std::fs::write(
        &file,
        "#[route(get)]\npub async fn list_all() {}\ntracing::info!(\"list_users called\");\ntracing::info!(\"say \\\"list_users\\\"\");\nlet done = list_users != other;\n",
    )
    .unwrap();
    crate::schema_macro::file_cache::bump_epoch();
    let path = file.display().to_string();
    let items = vec![entry("list_users", &path, "stale")];
    assert!(retain_declared_if(&items, true).is_empty());
}

/// A char literal `'"'` does not open a string, so the invocation after it
/// on the same line still names the generated `list`.
#[test]
fn retain_declared_sees_an_invocation_after_a_char_literal_quote() {
    let temp = tempfile::TempDir::new().unwrap();
    let file = temp.path().join("generated_routes.rs");
    std::fs::write(&file, "let q = '\"'; gen!(list);\n").unwrap();
    crate::schema_macro::file_cache::bump_epoch();
    let path = file.display().to_string();
    let items = vec![entry("list", &path, "generated")];
    assert_eq!(retain_declared_if(&items, true).len(), 1);
}

/// A handler named by a `paste!` / `concat_idents!` fragment has no
/// literal `fn` text, so the IDE filter keeps its entry (round-39 MR2-L2).
#[rstest::rstest]
#[case::paste_fragment("paste::paste! { pub async fn [<get_ $x>]() {} }")]
#[case::concat_idents("concat_idents!(get_, list)")]
fn retain_declared_keeps_entries_a_fragment_built_name_may_have(#[case] source: &str) {
    let temp = tempfile::TempDir::new().unwrap();
    let file = temp.path().join("pasted_routes.rs");
    std::fs::write(
        &file,
        format!(
            "{source}
"
        ),
    )
    .unwrap();
    crate::schema_macro::file_cache::bump_epoch();
    let path = file.display().to_string();
    let items = vec![entry("get_list", &path, "pasted")];
    assert_eq!(retain_declared_if(&items, true).len(), 1);
}

/// Only the argument group of an `ident!` invocation may generate the
/// name: a negation, a `!=`, or a call that follows the invocation on the
/// same line does not.
#[rstest::rstest]
#[case::paren_invocation("gen!(list);", true)]
#[case::bracket_invocation("gen![list];", true)]
#[case::brace_invocation("gen! { list }", true)]
#[case::space_before_group("gen! (list);", true)]
#[case::space_before_bang("gen ! (list);", true)]
#[case::nested_group("gen!(a(list));", true)]
#[case::group_running_past_the_line("gen!(list,", true)]
#[case::negated_group("if !(list()) {}", false)]
#[case::call_after_invocation("log!(x); list();", false)]
#[case::not_equal("let d = list != (other);", false)]
#[case::bang_after_space("if ! (list()) {}", false)]
#[case::group_over_several_lines("gen!(\n    list,\n);", true)]
#[case::call_after_multi_line_group("gen!(\n    x,\n); list();", false)]
#[case::keyword_if_no_space("if!(list());", false)]
#[case::keyword_while("while!(list());", false)]
#[case::keyword_match("match!(list);", false)]
#[case::keyword_return("return!(list);", false)]
#[case::keyword_in("in!(list);", false)]
#[case::name_ending_in_keyword("gen_if!(list);", true)]
// A char literal's bracket and a `//` comment's bracket do not end the
// group (round-40 MR2-L1): the list still lies inside the invocation.
#[case::char_paren_before_list("gen!(')', list);", true)]
#[case::char_paren_then_call("log!('('); list();", false)]
#[case::line_comment_before_list("gen!( // )\n list);", true)]
#[case::line_comment_after_group("gen!(x); // list", false)]
// R70-MR2-L1: a block comment is no code (rustc drops it), so a stale
// invocation left inside one does not keep the removed handler's entry.
#[case::block_comment("/* gen!(list); */", false)]
#[case::nested_block_comment("/* a /* gen!(list); */ */", false)]
#[case::block_comment_over_lines("/* gen!(\n    list,\n); */", false)]
#[case::invocation_after_block_comment("/* x */ gen!(list);", true)]
fn may_come_from_macro_names_only_invocation_arguments(#[case] line: &str, #[case] expected: bool) {
    assert_eq!(may_come_from_macro(line, "list"), expected);
}

#[rstest::rstest]
#[case::plain_string(r#"say("list")"#, r#"say("")"#)]
#[case::escaped_quote(r#"say("a\"b") x"#, r#"say("") x"#)]
#[case::char_quote(r#"let q = '"'; gen!(list);"#, r"let q = ''; gen!(list);")]
#[case::escaped_char(r"let q = '\''; x", r"let q = ''; x")]
#[case::unicode_char(r"let c = '\u{1F600}'; x", r"let c = ''; x")]
#[case::char_paren(r"gen!(')', list);", r"gen!('', list);")]
#[case::line_comment(r"gen!(list); // ) x", r"gen!(list); ")]
#[case::line_comment_at_start(r#"// say("list")"#, "")]
#[case::slashes_in_string(r#"say("//") x"#, r#"say("") x"#)]
#[case::char_escape_at_end(r"let c = '\", r"let c = '\")]
#[case::lifetime(r"fn f<'a>(x: &'a str) {}", r"fn f<'a>(x: &'a str) {}")]
#[case::raw_string_backslash(r#"let p = r"C:\"; x"#, r#"let p = r""; x"#)]
#[case::byte_raw_string_backslash(
    r#"let p = br"C:\"; gen!(list);"#,
    r#"let p = br""; gen!(list);"#
)]
#[case::byte_raw_string_hashes(r##"br#"a"b"# x"##, "br#\"\"# x")]
#[case::ident_ending_in_b_is_not_a_prefix(r#"nb"x" y"#, r#"nb"" y"#)]
#[case::raw_string_hashes(r##"r#"a "q" b"# x"##, "r#\"\"# x")]
#[case::raw_ident(r"let r#type = 1;", r"let r#type = 1;")]
#[case::r_inside_word(r"for x in y {}", r"for x in y {}")]
#[case::unterminated(r#"say("list"#, r#"say(""#)]
fn code_only_keeps_code_and_quotes(#[case] line: &str, #[case] expected: &str) {
    assert_eq!(code_only(line), expected);
}

#[rstest::rstest]
#[case::server(Some("rust-analyzer-proc-macro-srv"), true)]
#[case::exe(Some("rust-analyzer.exe"), true)]
#[case::rustc(Some("rustc"), false)]
#[case::unknown(None, false)]
fn is_rust_analyzer_matches_the_server_exe(#[case] exe: Option<&str>, #[case] expected: bool) {
    assert_eq!(is_rust_analyzer(exe.map(std::path::Path::new)), expected);
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct TestEntry {
    fn_name: String,
    file_path: Option<String>,
    payload: &'static str,
    scope: Option<&'static str>,
    macro_call: Option<u32>,
}

impl SourceIdentified for TestEntry {
    fn fn_name(&self) -> &str {
        &self.fn_name
    }
    fn file_path(&self) -> Option<&str> {
        self.file_path.as_deref()
    }
    fn scope(&self) -> Option<&str> {
        self.scope
    }
    fn macro_call(&self) -> Option<u32> {
        self.macro_call
    }
}

static TEST_STORAGE: CrateStorage<TestEntry> = LazyLock::new(|| Mutex::new(HashMap::new()));

fn entry(fn_name: &str, file_path: &str, payload: &'static str) -> TestEntry {
    TestEntry {
        fn_name: fn_name.to_string(),
        file_path: Some(file_path.to_string()),
        payload,
        scope: None,
        macro_call: None,
    }
}

fn scoped(scope: Option<&'static str>, payload: &'static str) -> TestEntry {
    TestEntry {
        scope,
        ..entry("__scoped", "C:/vespera/jobs.rs", payload)
    }
}

/// Known scopes must match. An unknown scope never replaces a known one (it
/// is a different function of that name, kept beside it), but inside the IDE
/// two unknown scopes of one item replace each other (under rustc they stay).
#[test]
fn register_keys_by_scope_when_both_know_it() {
    let _ide = test_ide::force();
    register(&TEST_STORAGE, scoped(Some("a"), "a1"));
    register(&TEST_STORAGE, scoped(Some("b"), "b1"));
    assert_eq!(payloads_for("__scoped"), vec!["a1", "b1"]);
    register(&TEST_STORAGE, scoped(Some("b"), "b2"));
    assert_eq!(payloads_for("__scoped"), vec!["a1", "b2"]);
    register(&TEST_STORAGE, scoped(None, "unknown"));
    assert_eq!(payloads_for("__scoped"), vec!["a1", "b2", "unknown"]);
    register(&TEST_STORAGE, scoped(None, "unknown-again"));
    assert_eq!(payloads_for("__scoped"), vec!["a1", "b2", "unknown-again"]);
}

fn payloads_for(fn_name: &str) -> Vec<&'static str> {
    current_crate_items(&TEST_STORAGE)
        .iter()
        .filter(|found| found.fn_name == fn_name)
        .map(|found| found.payload)
        .collect()
}

/// Two unknown-scope entries of one function are replaced only inside the IDE
/// (the stale-buffer case). The switch is on here, since rustc keeps both.
#[test]
fn register_replaces_same_fn_with_separator_equivalent_path() {
    let _ide = test_ide::force();
    // `\` vs `/` must compare equal, so the second registration REPLACES.
    register(
        &TEST_STORAGE,
        entry("__replace_me", r"C:\vespera\routes\a.rs", "before"),
    );
    register(
        &TEST_STORAGE,
        entry("__replace_me", "C:/vespera/routes/a.rs", "after"),
    );

    assert_eq!(payloads_for("__replace_me"), vec!["after"]);
}

/// The functions of two macro calls are two while nothing tells where the calls are.
/// In the end the last one of a name, file and known scope is left, as of a function
/// expanded twice.
#[test]
fn entries_of_two_macro_calls_stay_until_they_are_merged() {
    let of_call =
        |call: Option<u32>, scope: Option<&'static str>, payload: &'static str| TestEntry {
            macro_call: call,
            scope,
            ..entry("__two_calls", "C:/vespera/macros.rs", payload)
        };
    for entry in [
        of_call(Some(1), Some(""), "first"),
        of_call(None, Some(""), "placed"),
        of_call(Some(2), Some(""), "second"),
        of_call(Some(2), Some(""), "second again"),
        of_call(Some(3), None, "of no known scope"),
        of_call(Some(4), None, "nor this one"),
        of_call(Some(5), Some("a"), "in a module"),
    ] {
        register(&TEST_STORAGE, entry);
    }
    let kept = ["of no known scope", "nor this one", "in a module"];
    let expected = [&["first", "placed", "second again"][..], &kept].concat();
    assert_eq!(payloads_for("__two_calls"), expected);

    let items = current_crate_items(&TEST_STORAGE);
    let of_name = items.iter().filter(|item| item.fn_name == "__two_calls");
    let mut items: Vec<TestEntry> = of_name.cloned().collect();
    merge_unplaced(&mut items);
    let payloads: Vec<_> = items.iter().map(|item| item.payload).collect();
    assert_eq!(payloads, [&["placed", "second again"][..], &kept].concat());
}

/// Under rustc two unknown-scope entries of one name and file are two
/// `macro_rules!`-generated functions in sibling inline modules (`job!(sweep)`
/// in `a` and in `b`): both stay, so the cron scan can report them as
/// ambiguous instead of one silently replacing the other (R51-MR2-L1).
#[test]
fn rustc_keeps_two_unknown_scope_entries_of_one_name() {
    let (_temp, path) = write_source(
        "rustc_macro_twins.rs",
        "macro_rules! job { ($n:ident) => { pub async fn $n() {} } }\nmod a { job!(twin_sweep); }\nmod b { job!(twin_sweep); }\n",
    );
    register(&TEST_STORAGE, located("twin_sweep", &path, None, "in-a"));
    register(&TEST_STORAGE, located("twin_sweep", &path, None, "in-b"));
    assert_eq!(payloads_for("twin_sweep"), vec!["in-a", "in-b"]);
}

#[test]
fn register_pushes_different_fn_name_at_same_path() {
    register(
        &TEST_STORAGE,
        entry("__push_first", "C:/vespera/routes/b.rs", "first"),
    );
    register(
        &TEST_STORAGE,
        entry("__push_second", "C:/vespera/routes/b.rs", "second"),
    );

    assert_eq!(payloads_for("__push_first"), vec!["first"]);
    assert_eq!(payloads_for("__push_second"), vec!["second"]);
}

fn located(
    fn_name: &str,
    file_path: &str,
    scope: Option<&'static str>,
    payload: &'static str,
) -> TestEntry {
    TestEntry {
        scope,
        ..entry(fn_name, file_path, payload)
    }
}

/// `src/<name>.rs` holding `text`, with the file cache refreshed.
fn write_source(name: &str, text: &str) -> (tempfile::TempDir, String) {
    let temp = tempfile::TempDir::new().unwrap();
    let file = temp.path().join(name);
    std::fs::write(&file, text).unwrap();
    crate::schema_macro::file_cache::bump_epoch();
    let path = file.display().to_string();
    (temp, path)
}

/// Edit without save: the IDE expands the buffer's `ide_list` with an
/// unknown scope, then the saved file registers it with a known scope.
/// The stale twin is gone, and so is a later unknown re-expansion.
#[test]
fn ide_stale_unknown_scope_entry_does_not_twin_the_saved_one() {
    let (_temp, path) = write_source("ide_once.rs", "pub async fn ide_list() {}");
    let _ide = test_ide::force();
    register(
        &TEST_STORAGE,
        located("ide_list", &path, None, "stale-buffer"),
    );
    register(&TEST_STORAGE, located("ide_list", &path, Some(""), "saved"));
    assert_eq!(payloads_for("ide_list"), vec!["saved"]);
    register(&TEST_STORAGE, located("ide_list", &path, None, "again"));
    assert_eq!(payloads_for("ide_list"), vec!["saved"]);
}

/// When the file declares the name twice, an unknown scope may be the
/// other declaration: both entries stay (IDE).
#[test]
fn ide_unknown_scope_entry_is_kept_when_the_name_is_declared_twice() {
    let (_temp, path) = write_source(
        "ide_twice.rs",
        "pub fn twice_list() {}\nmod inner { pub fn twice_list() {} }",
    );
    let _ide = test_ide::force();
    register(&TEST_STORAGE, located("twice_list", &path, None, "unknown"));
    register(
        &TEST_STORAGE,
        located("twice_list", &path, Some(""), "known"),
    );
    assert_eq!(payloads_for("twice_list"), vec!["unknown", "known"]);
}

/// Outside the IDE (rustc) the unknown-scope entry is never dropped.
#[test]
fn rustc_keeps_unknown_scope_entry_beside_the_known_one() {
    let (_temp, path) = write_source("rustc_once.rs", "pub fn rustc_list() {}");
    register(&TEST_STORAGE, located("rustc_list", &path, None, "unknown"));
    register(
        &TEST_STORAGE,
        located("rustc_list", &path, Some(""), "known"),
    );
    assert_eq!(payloads_for("rustc_list"), vec!["unknown", "known"]);
}

/// A handler moved from inline module `a` to `b` in the IDE buffer: the
/// entry of the module it left is a stale view once the file declares the
/// name once, in `b`; the entry of `b` stays (round-37 MR2-L3).
#[test]
fn ide_entry_of_the_module_a_handler_left_is_dropped() {
    let (_temp, path) = write_source("ide_moved.rs", "mod b { pub async fn moved_list() {} }");
    let _ide = test_ide::force();
    register(
        &TEST_STORAGE,
        located("moved_list", &path, Some("a"), "old"),
    );
    register(
        &TEST_STORAGE,
        located("moved_list", &path, Some("b"), "new"),
    );
    let items = current_crate_items(&TEST_STORAGE);
    let kept: Vec<&str> = retain_declared(items.as_slice())
        .iter()
        .filter(|found| found.fn_name == "moved_list")
        .map(|found| found.payload)
        .collect();
    assert_eq!(kept, vec!["new"]);
}

/// A `macro_rules!` definition in `b` that mentions `sweep` only defines a
/// macro: `b` invokes nothing, so its entry is a stale view of the `fn sweep`
/// that moved to `a` (R98-MR2-L1).
#[test]
fn ide_macro_rules_definition_does_not_count_as_an_invocation() {
    let (_temp, path) = write_source(
        "ide_macro_def.rs",
        "mod a { pub async fn def_sweep() {} }
mod b { macro_rules! sweep_gen { () => { def_sweep() } } }",
    );
    let _ide = test_ide::force();
    register(
        &TEST_STORAGE,
        located("def_sweep", &path, Some("b"), "stale-b"),
    );
    let items = current_crate_items(&TEST_STORAGE);
    let kept: Vec<&str> = retain_declared(items.as_slice())
        .iter()
        .filter(|found| found.fn_name == "def_sweep")
        .map(|found| found.payload)
        .collect();
    assert!(kept.is_empty(), "{kept:?}");
}

/// R99-S-3: a `macro_rules!` body in `b` that invokes a macro naming `sweep`
/// (`mk!` expanding to `job!(sweep)`) generates `b::sweep`, so the entry of `b`
/// is the macro's output and stays, while the one textual `fn sweep` is in `a`.
#[test]
fn ide_macro_rules_body_invoking_a_macro_that_names_the_fn_keeps_the_entry() {
    let (_temp, path) = write_source(
        "ide_macro_invoke_body.rs",
        "mod a { pub async fn sweep() {} }
mod b { pub fn helper() {} macro_rules! mk { () => { job!(sweep); } } mk!(); }",
    );
    let _ide = test_ide::force();
    register(
        &TEST_STORAGE,
        located("sweep", &path, Some("b"), "generated-b"),
    );
    let items = current_crate_items(&TEST_STORAGE);
    let kept: Vec<&str> = retain_declared(items.as_slice())
        .iter()
        .filter(|found| found.fn_name == "sweep")
        .map(|found| found.payload)
        .collect();
    assert_eq!(kept, vec!["generated-b"]);
}

/// `mod b { job!(sweep); }` generates `b::sweep` while the one textual
/// `fn sweep` sits in `a`: both known entries stay in the IDE, the `b` one
/// is the macro's output, not a stale view (R58-MR2-2).
#[test]
fn ide_macro_generated_entry_of_the_invoking_module_stays() {
    let (_temp, path) = write_source(
        "ide_macro_sweep.rs",
        "macro_rules! job { ($n:ident) => { pub async fn $n() {} } }
mod a { pub async fn macro_sweep() {} }
mod b { job!(macro_sweep); }",
    );
    let _ide = test_ide::force();
    register(
        &TEST_STORAGE,
        located("macro_sweep", &path, Some("a"), "in-a"),
    );
    register(
        &TEST_STORAGE,
        located("macro_sweep", &path, Some("b"), "generated-in-b"),
    );
    let items = current_crate_items(&TEST_STORAGE);
    let kept: Vec<&str> = retain_declared(items.as_slice())
        .iter()
        .filter(|found| found.fn_name == "macro_sweep")
        .map(|found| found.payload)
        .collect();
    assert_eq!(kept, vec!["in-a", "generated-in-b"]);
}

/// The invocation sits in module `c`, not in `b`: the `b` entry is still a
/// stale view of the function that moved to `a` (R58-MR2-2 keeps it narrow).
#[test]
fn ide_entry_is_dropped_when_only_another_module_invokes_the_name() {
    let (_temp, path) = write_source(
        "ide_other_invoker.rs",
        "macro_rules! job { ($n:ident) => { pub async fn $n() {} } }
mod a { pub async fn elsewhere_sweep() {} }
mod b {}
mod c { job!(elsewhere_sweep); }",
    );
    let _ide = test_ide::force();
    register(
        &TEST_STORAGE,
        located("elsewhere_sweep", &path, Some("b"), "stale-b"),
    );
    let items = current_crate_items(&TEST_STORAGE);
    let kept: Vec<&str> = retain_declared(items.as_slice())
        .iter()
        .filter(|found| found.fn_name == "elsewhere_sweep")
        .map(|found| found.payload)
        .collect();
    assert!(kept.is_empty(), "{kept:?}");
}

/// The same name declared in two modules is not a move: both known scopes
/// stay, and so does a top-level entry of a top-level declaration.
#[test]
fn ide_known_scopes_stay_when_the_name_is_declared_twice() {
    let (_temp, path) = write_source(
        "ide_moved_twice.rs",
        "mod b { pub async fn twice_moved() {} }\nmod c { pub async fn twice_moved() {} }\npub async fn top_once() {}",
    );
    let _ide = test_ide::force();
    register(
        &TEST_STORAGE,
        located("twice_moved", &path, Some("a"), "old"),
    );
    register(
        &TEST_STORAGE,
        located("twice_moved", &path, Some("b"), "new"),
    );
    register(&TEST_STORAGE, located("top_once", &path, Some(""), "top"));
    let items = current_crate_items(&TEST_STORAGE);
    let kept = retain_declared(items.as_slice());
    let payloads = |name: &str| -> Vec<&str> {
        kept.iter()
            .filter(|found| found.fn_name == name)
            .map(|found| found.payload)
            .collect()
    };
    assert_eq!(payloads("twice_moved"), vec!["old", "new"]);
    assert_eq!(payloads("top_once"), vec!["top"]);
}

/// A name the file declares once, but not as a module-level function, or
/// a text that does not parse, names no module: the known-scope entry is
/// kept (round-37 MR2-L3).
#[rstest::rstest]
#[case::nested_in_a_body("fn host() { pub async fn nested_moved() {} }")]
#[case::unparsable("pub async fn broken_moved( {")]
fn ide_entry_is_kept_when_the_declaring_module_is_unknown(#[case] text: &str) {
    let name = if text.contains("nested_moved") {
        "nested_moved"
    } else {
        "broken_moved"
    };
    let (_temp, path) = write_source(&format!("{name}.rs"), text);
    let _ide = test_ide::force();
    register(&TEST_STORAGE, located(name, &path, Some("a"), "known"));
    let items = current_crate_items(&TEST_STORAGE);
    let kept = retain_declared(items.as_slice());
    assert!(kept.iter().any(|found| found.fn_name == name), "{name}");
}

/// R63-MR2-L1: an impl method of the handler's name is not a second
/// declaration of the handler, so the saved file still declares it once and
/// the IDE's stale unknown-scope entry is not kept beside the saved one.
#[test]
fn ide_stale_entry_is_dropped_beside_an_impl_method_of_the_same_name() {
    let (_temp, path) = write_source(
        "ide_impl_twin.rs",
        "pub struct Repo;\nimpl Repo { fn impl_list(&self) {} }\n#[route(get)]\npub async fn impl_list() {}\n",
    );
    let _ide = test_ide::force();
    register(
        &TEST_STORAGE,
        located("impl_list", &path, None, "stale-buffer"),
    );
    register(
        &TEST_STORAGE,
        located("impl_list", &path, Some(""), "saved"),
    );
    assert_eq!(payloads_for("impl_list"), vec!["saved"]);
}

/// R63-MR2-L1: the same for a moved handler: an impl method of the name in
/// the module the handler left does not make the stale entry of that module
/// a live one, so `retain_declared` drops it.
#[test]
fn ide_moved_entry_is_dropped_when_an_impl_method_shares_the_name() {
    let (_temp, path) = write_source(
        "ide_moved_impl.rs",
        "mod b { pub struct Repo;\nimpl Repo { fn moved_impl(&self) {} }\npub async fn moved_impl() {} }\n",
    );
    let _ide = test_ide::force();
    register(
        &TEST_STORAGE,
        located("moved_impl", &path, Some("a"), "old"),
    );
    register(
        &TEST_STORAGE,
        located("moved_impl", &path, Some("b"), "new"),
    );
    let items = current_crate_items(&TEST_STORAGE);
    let kept: Vec<&str> = retain_declared(items.as_slice())
        .iter()
        .filter(|found| found.fn_name == "moved_impl")
        .map(|found| found.payload)
        .collect();
    assert_eq!(kept, vec!["new"]);
}

/// R64-MR2-M1: a raw-named handler (`#[route(get)] pub async fn r#type()`) is
/// stored as `r#type`. Its saved declaration makes the unknown-scope twin of
/// the stale buffer go, as it does for a plain name.
#[test]
fn ide_stale_entry_of_a_raw_named_handler_does_not_twin_the_saved_one() {
    let (_temp, path) = write_source("ide_raw.rs", "pub async fn r#type() {}");
    let _ide = test_ide::force();
    register(
        &TEST_STORAGE,
        located("r#type", &path, None, "stale-buffer"),
    );
    register(&TEST_STORAGE, located("r#type", &path, Some(""), "saved"));
    assert_eq!(payloads_for("r#type"), vec!["saved"]);
}

/// R64-MR2-L1: a raw-named handler moved from inline module `a` to `b` in the
/// IDE buffer leaves no live entry at `a`.
#[test]
fn ide_entry_of_a_raw_named_handler_moved_away_is_dropped() {
    let (_temp, path) = write_source(
        "ide_raw_moved.rs",
        "mod b { pub async fn r#moved_raw() {} }",
    );
    let _ide = test_ide::force();
    register(
        &TEST_STORAGE,
        located("r#moved_raw", &path, Some("a"), "old"),
    );
    register(
        &TEST_STORAGE,
        located("r#moved_raw", &path, Some("b"), "new"),
    );
    let items = current_crate_items(&TEST_STORAGE);
    let kept: Vec<&str> = retain_declared(items.as_slice())
        .iter()
        .filter(|found| found.fn_name == "r#moved_raw")
        .map(|found| found.payload)
        .collect();
    assert_eq!(kept, vec!["new"]);
}

#[test]
fn current_crate_items_is_empty_for_unused_storage() {
    static EMPTY_STORAGE: CrateStorage<TestEntry> = LazyLock::new(|| Mutex::new(HashMap::new()));
    assert!(current_crate_items(&EMPTY_STORAGE).is_empty());
}
