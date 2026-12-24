use quote::quote;

use super::*;

#[test]
fn feature_disabled_stand_in_keeps_the_item_and_names_the_feature() {
    let item = quote!(
        pub async fn job() {}
    );
    let out = feature_disabled_error(item.clone()).to_string();
    assert!(out.starts_with(":: core :: compile_error !"), "{out}");
    assert!(
        out.contains(r#"vespera = { features = [\"cron\"] }"#),
        "{out}"
    );
    assert!(out.ends_with(&item.to_string()), "{out}");
    // Not a function: still an error (spanned on the item), item kept.
    let out = feature_disabled_error(quote!(
        struct S;
    ))
    .to_string();
    assert!(out.contains("compile_error"), "{out}");
    assert!(out.ends_with("struct S ;"), "{out}");
}

/// The arguments of a job a `macro_rules!` writes are fragments, in invisible groups.
#[test]
fn arguments_are_read_out_of_the_fragments_of_a_macro() {
    let arguments = quote!("0 0 * * * *", tz = "Asia/Seoul", overlap = "skip");
    let arguments = crate::parser::test_support::literals_in_groups(arguments, false);
    let arguments: CronArgs = syn::parse2(arguments).unwrap();
    assert_eq!(arguments.expression.value(), "0 0 * * * *");
    let options = arguments.options();
    assert_eq!(options.timezone.as_deref(), Some("Asia/Seoul"));
    assert!(options.skip_overlap);
}

// ========== Tests for validate_cron_fn ==========

#[test]
fn test_validate_cron_fn_not_public() {
    let item: syn::ItemFn = syn::parse_quote! {
        async fn private_job() {
            println!("job");
        }
    };
    let result = validate_cron_fn(&item);
    assert!(result.is_err());
    assert!(
        result
            .unwrap_err()
            .to_string()
            .contains("function must be public")
    );
}

#[test]
fn test_validate_cron_fn_not_async() {
    let item: syn::ItemFn = syn::parse_quote! {
        pub fn sync_job() {
            println!("job");
        }
    };
    let result = validate_cron_fn(&item);
    assert!(result.is_err());
    assert!(
        result
            .unwrap_err()
            .to_string()
            .contains("function must be async")
    );
}

/// The scheduler awaits a `()` future: any other return type is rejected at
/// the job (it failed with an `Output` mismatch inside `vespera!`).
#[rstest::rstest]
#[case::result(syn::parse_quote!(pub async fn sync() -> Result<(), String> {}), Some("must return `()`"))]
#[case::value(syn::parse_quote!(pub async fn count() -> usize { 0 }), Some("must return `()`"))]
#[case::explicit_unit(syn::parse_quote!(pub async fn unit() -> () {}), None)]
#[case::default_unit(syn::parse_quote!(pub async fn plain() {}), None)]
fn test_validate_cron_fn_return_type(#[case] item: syn::ItemFn, #[case] message: Option<&str>) {
    let error = validate_cron_fn(&item).err().map(|e| e.to_string());
    match message {
        Some(message) => assert!(
            error.as_deref().is_some_and(|e| e.contains(message)),
            "{error:?}"
        ),
        None => assert_eq!(error, None),
    }
}

#[test]
fn test_validate_cron_fn_has_params() {
    let item: syn::ItemFn = syn::parse_quote! {
        pub async fn job_with_params(x: i32) {
            println!("{}", x);
        }
    };
    let result = validate_cron_fn(&item);
    assert!(result.is_err());
    assert!(
        result
            .unwrap_err()
            .to_string()
            .contains("must take no parameters")
    );
}

#[rstest::rstest]
#[case::generic(syn::parse_quote!(pub async fn job<T>() {}), "must not be generic")]
#[case::where_clause(syn::parse_quote!(pub async fn job() where u8: Copy {}), "must not be generic")]
#[case::unsafe_fn(syn::parse_quote!(pub async unsafe fn job() {}), "must not be `unsafe`")]
fn test_validate_cron_fn_rejects_uncallable_signatures(
    #[case] item: syn::ItemFn,
    #[case] message: &str,
) {
    let error = validate_cron_fn(&item).unwrap_err().to_string();
    assert!(error.contains(message), "{error}");
}

/// A cron function in an `impl` / `trait` block or a function body has
/// no `crate::module::function` path; a free one (top level or in an
/// inline module) is fine, and an unreadable file is not checked.
/// Statements and items that declare no function are passed over; a
/// `const` / `static` initialiser, a closure, an inner block and an
/// `async` block are function-local scopes too.
#[rstest::rstest]
#[case::top_level(2, 0, true)]
#[case::inline_module(3, 0, true)]
#[case::impl_method(5, 0, false)]
#[case::trait_default(8, 0, false)]
#[case::nested_in_fn(11, 0, false)]
#[case::nested_in_method(15, 0, false)]
#[case::nested_in_trait_default(20, 0, false)]
#[case::const_initialiser(25, 0, false)]
#[case::static_initialiser(26, 0, false)]
#[case::closure_body(27, 0, false)]
#[case::inner_block(28, 0, false)]
#[case::async_block(29, 0, false)]
#[case::module_after_items(30, 0, true)]
// Two `tick`s on one line: only the second is nested (round-27 macrorest-1 L4).
#[case::same_line_top_level(31, 0, true)]
#[case::same_line_nested(31, 1, false)]
// Associated `const` initialisers are function-local scopes too (round-37 MR1-L1).
#[case::impl_const_initialiser(32, 0, false)]
#[case::trait_const_initialiser(33, 0, false)]
fn test_check_free_function(#[case] line: usize, #[case] nth: usize, #[case] free: bool) {
    let dir = tempfile::TempDir::new().unwrap();
    let file = dir.path().join("jobs.rs");
    std::fs::write(&file, FREE_FN_FILE).unwrap();
    crate::schema_macro::file_cache::bump_epoch();
    let item: syn::ItemFn = syn::parse_quote!(
        pub async fn tick() {}
    );
    let file = file.display().to_string();
    let at = name_position(FREE_FN_FILE, line, nth, "tick");
    assert_eq!(check_free_function(Some(&file), &item, at).is_ok(), free);
    assert!(check_free_function(None, &item, at).is_ok());
}

/// R61-MR5-M1: a function takes one `#[cron]`. The attribute that repeats is
/// rejected; other attributes (and no attribute) are left alone.
#[rstest::rstest]
#[case::repeated_vespera_cron(syn::parse_quote! { #[vespera::cron("0 30 * * * *")] pub async fn tick() {} }, true)]
#[case::repeated_bare_cron(syn::parse_quote! { #[cron("0 30 * * * *")] pub async fn tick() {} }, true)]
#[case::other_attribute(syn::parse_quote! { #[inline] pub async fn tick() {} }, false)]
#[case::no_attribute(syn::parse_quote! { pub async fn tick() {} }, false)]
fn test_reject_stacked_cron(#[case] item: syn::ItemFn, #[case] rejected: bool) {
    assert_eq!(reject_stacked_cron(&item).is_err(), rejected);
}

/// The fixture of [`test_check_free_function`]; `tick` is declared on the
/// lines the cases name.
const FREE_FN_FILE: &str = "\npub async fn tick() {}\nmod a { pub async fn tick() {} }\nimpl S {\n    pub async fn tick() {}\n}\ntrait T {\n    async fn tick() {}\n}\npub fn outer() {\n    let _x = 1; pub async fn tick() {}\n}\nimpl S {\n    pub fn method() {\n        pub async fn tick() {}\n    }\n}\ntrait U {\n    fn provided() {\n        pub async fn tick() {}\n    }\n    fn required();\n}\npub struct S;\nconst _: () = { pub async fn tick() {} };\nstatic X: () = { pub async fn tick() {} };\npub fn closure() { let _c = || { pub async fn tick() {} }; }\npub fn blocky() { { pub async fn tick() {} } }\npub fn asyncb() { let _f = async { pub async fn tick() {} }; }\nmod late { pub async fn tick() {} }\npub async fn tick() {} pub fn one_line() { pub async fn tick() {} }\nimpl S { const X: () = { pub async fn tick() {} }; }\ntrait W { const Y: () = { pub async fn tick() {} }; }\n";

/// Position of the `nth` occurrence of `name` on the 1-based `line` of
/// `content`: the position `proc_macro2` reports for that name token.
fn name_position(content: &str, line: usize, nth: usize, name: &str) -> LineColumn {
    let text = content.lines().nth(line - 1).expect("fixture line");
    let (column, _) = text
        .match_indices(name)
        .nth(nth)
        .expect("fixture name occurrence");
    LineColumn { line, column }
}

#[test]
fn test_validate_cron_fn_valid() {
    let item: syn::ItemFn = syn::parse_quote! {
        pub async fn valid_job() {
            println!("job");
        }
    };
    let result = validate_cron_fn(&item);
    assert!(result.is_ok());
}

// ========== Tests for process_cron_attribute ==========

#[test]
fn test_process_cron_attribute_valid() {
    let attr = quote!("0 */5 * * * *");
    let item = quote!(
        pub async fn my_job() {
            println!("running");
        }
    );
    let result = process_cron_attribute(attr, item.clone());
    let output = result.unwrap().to_string();
    // The item is kept, followed by the spanned `Send` check of its future.
    assert!(output.starts_with(&item.to_string()), "{output}");
    assert!(
        output.ends_with(
            "const _ : () = { fn __vespera_cron_job_must_be_send < T : :: core :: marker :: Send > (_ : T) { } # [allow (dead_code)] fn __vespera_cron_send_check () { __vespera_cron_job_must_be_send (my_job ()) ; } } ;"
        ),
        "{output}"
    );
}

/// A rejected `#[cron]` keeps the function next to its error: the module
/// scan may still schedule it, and a dropped function would add an
/// unresolved-name error inside the `vespera!` expansion.
#[test]
fn rejected_cron_keeps_the_item() {
    let item = quote!(
        pub async fn job() {}
    );
    let output = cron_attribute(quote!("0 * * * * *", overlap = "queue"), item).to_string();
    assert!(output.starts_with(":: core :: compile_error !"), "{output}");
    assert!(output.ends_with("pub async fn job () { }"), "{output}");
}

#[test]
fn accepted_cron_emits_the_expansion() {
    let output = cron_attribute(
        quote!("0 * * * * *"),
        quote!(
            pub async fn accepted_job() {}
        ),
    )
    .to_string();
    assert!(
        output.starts_with("pub async fn accepted_job () { }"),
        "{output}"
    );
    assert!(output.contains("__vespera_cron_send_check"), "{output}");
}

#[test]
fn test_process_cron_attribute_invalid_expression() {
    let attr = quote!(123);
    let item = quote!(
        pub async fn my_job() {
            println!("running");
        }
    );
    let result = process_cron_attribute(attr, item);
    assert!(result.is_err());
    let err = result.unwrap_err().to_string();
    assert!(err.contains("expected a cron expression string"));
}

#[test]
fn test_process_cron_attribute_not_function() {
    let attr = quote!("0 * * * * *");
    let item = quote!(
        struct NotAFunction;
    );
    let result = process_cron_attribute(attr, item);
    assert!(result.is_err());
    let err = result.unwrap_err().to_string();
    assert!(err.contains("can only be applied to functions"));
}

#[test]
fn test_process_cron_attribute_not_public() {
    let attr = quote!("0 * * * * *");
    let item = quote!(
        async fn private_job() {
            println!("job");
        }
    );
    let result = process_cron_attribute(attr, item);
    assert!(result.is_err());
    let err = result.unwrap_err().to_string();
    assert!(err.contains("function must be public"));
}

#[test]
fn test_process_cron_attribute_not_async() {
    let attr = quote!("0 * * * * *");
    let item = quote!(
        pub fn sync_job() {
            println!("job");
        }
    );
    let result = process_cron_attribute(attr, item);
    assert!(result.is_err());
    let err = result.unwrap_err().to_string();
    assert!(err.contains("function must be async"));
}

#[test]
fn test_process_cron_attribute_with_params() {
    let attr = quote!("0 * * * * *");
    let item = quote!(
        pub async fn job(x: i32) {
            println!("{}", x);
        }
    );
    let result = process_cron_attribute(attr, item);
    assert!(result.is_err());
    let err = result.unwrap_err().to_string();
    assert!(err.contains("must take no parameters"));
}

#[test]
fn test_register_cron_replaces_same_file_and_function() {
    // The file is unreadable, so the scope is unknown: a re-expansion replaces
    // only inside the IDE (under rustc both stay, see `macro_storage::register`).
    let _ide = crate::macro_storage::test_ide::force();
    let file_path = Some("/tmp/vespera/tasks/replaced.rs".to_string());
    let fn_name = "__test_replace_cron".to_string();
    register_cron(StoredCronInfo {
        fn_name: fn_name.clone(),
        expression: "0 */5 * * * *".to_string(),
        file_path: file_path.clone(),
        inline_module: None,
        macro_call: None,
        options: CronOptions::default(),
    });
    register_cron(StoredCronInfo {
        fn_name: fn_name.clone(),
        expression: "0 */10 * * * *".to_string(),
        file_path,
        inline_module: None,
        macro_call: None,
        options: CronOptions::default(),
    });

    let matches: Vec<_> = current_crate_crons()
        .iter()
        .filter(|entry| entry.fn_name == fn_name)
        .cloned()
        .collect();
    assert_eq!(matches.len(), 1, "same source cron should replace");
    assert_eq!(matches[0].expression, "0 */10 * * * *");
}

/// Same file + function name but different inline modules are two jobs;
/// an unknown inline module still replaces (IDE re-expansion).
#[test]
fn test_register_cron_keys_by_inline_module() {
    let file_path = Some("/tmp/vespera/tasks/clash.rs".to_string());
    let fn_name = "__test_clash_cron".to_string();
    let entry = |inline: Option<&str>, expression: &str| StoredCronInfo {
        fn_name: fn_name.clone(),
        expression: expression.to_string(),
        file_path: file_path.clone(),
        inline_module: inline.map(str::to_string),
        macro_call: None,
        options: CronOptions::default(),
    };
    let expressions = || -> Vec<(Option<String>, String)> {
        current_crate_crons()
            .iter()
            .filter(|entry| entry.fn_name == fn_name)
            .map(|entry| (entry.inline_module.clone(), entry.expression.clone()))
            .collect()
    };
    register_cron(entry(Some("a"), "1 * * * * *"));
    register_cron(entry(Some("b"), "2 * * * * *"));
    register_cron(entry(Some("a"), "3 * * * * *"));
    assert_eq!(
        expressions(),
        vec![
            (Some("a".to_string()), "3 * * * * *".to_string()),
            (Some("b".to_string()), "2 * * * * *".to_string()),
        ]
    );
    // An unknown scope may be a different `tick` (a `macro_rules!` expansion
    // in another module): it is kept beside the known scopes, never replacing
    // them, so no job is silently dropped.
    register_cron(entry(None, "4 * * * * *"));
    assert_eq!(
        expressions(),
        vec![
            (Some("a".to_string()), "3 * * * * *".to_string()),
            (Some("b".to_string()), "2 * * * * *".to_string()),
            (None, "4 * * * * *".to_string()),
        ]
    );
}

#[rstest::rstest]
#[case::file_level("tick", 2, "tick", Some(""))]
#[case::inline_a("tick", 5, "tick", Some("a"))]
#[case::nested_raw_b("tick", 9, "tick", Some("b::inner"))]
#[case::wrong_line("tick", 3, "tick", None)]
#[case::unknown_fn("tock", 5, "tick", None)]
#[case::raw_name("r#match", 13, "r#match", Some("c"))]
#[case::unraw_name("match", 13, "r#match", Some("c"))]
fn test_inline_module_of_locates_the_declaration(
    #[case] fn_name: &str,
    #[case] line: usize,
    #[case] needle: &str,
    #[case] expected: Option<&str>,
) {
    let dir = tempfile::TempDir::new().unwrap();
    let file = dir.path().join("jobs.rs");
    std::fs::write(&file, INLINE_MODULE_FILE).unwrap();
    let file = file.display().to_string();
    // `wrong_line` names a line with no `tick`: any column there is wrong.
    let column = INLINE_MODULE_FILE
        .lines()
        .nth(line - 1)
        .and_then(|text| text.find(needle))
        .unwrap_or(0);
    let at = LineColumn { line, column };
    assert_eq!(
        inline_module_of(Some(&file), fn_name, at),
        expected.map(str::to_string)
    );
}

const INLINE_MODULE_FILE: &str = "\n#[cron(\"0 * * * * *\")] pub async fn tick() {}\nmod a {\n    pub fn other() {}\n    #[cron(\"1 * * * * *\")] pub async fn tick() {}\n}\nmod r#b {\n    mod inner {\n        #[cron(\"2 * * * * *\")] pub async fn tick() {}\n    }\n    mod external;\n}\nmod c { pub async fn r#match() {} }\n";

/// Two same-named functions on one line of one module are told apart by
/// column (round-27 macrorest-1 L4): the second is the one at its column.
#[test]
fn test_inline_module_of_same_line_by_column() {
    let dir = tempfile::TempDir::new().unwrap();
    let file = dir.path().join("jobs.rs");
    std::fs::write(
        &file,
        "pub async fn tick() {} mod a { pub async fn tick() {} }\n",
    )
    .unwrap();
    let file = file.display().to_string();
    let top = LineColumn {
        line: 1,
        column: 13,
    };
    let inner = LineColumn {
        line: 1,
        column: 44,
    };
    assert_eq!(
        inline_module_of(Some(&file), "tick", top).as_deref(),
        Some("")
    );
    assert_eq!(
        inline_module_of(Some(&file), "tick", inner).as_deref(),
        Some("a")
    );
}

/// A BOM on line 1 of a file with `mod`s: the index's columns and the caller's
/// (rustc's, BOM-free) agree, so the function inside `mod a` is found at 25.
#[test]
fn test_inline_module_of_bom_on_line_one_in_a_module_file() {
    let dir = tempfile::TempDir::new().unwrap();
    let file = dir.path().join("jobs.rs");
    std::fs::write(&file, "\u{feff}pub mod a { pub async fn tick() {} }\n").unwrap();
    let file = file.display().to_string();
    let at = LineColumn {
        line: 1,
        column: 25,
    };
    assert_eq!(
        inline_module_of(Some(&file), "tick", at).as_deref(),
        Some("a")
    );
}

#[rstest::rstest]
#[case::no_file(None)]
#[case::missing_file(Some("/definitely/not/here/jobs.rs"))]
fn test_inline_module_of_without_a_readable_file(#[case] file: Option<&str>) {
    let at = LineColumn { line: 1, column: 0 };
    assert_eq!(inline_module_of(file, "tick", at), None);
}

/// A file with no `mod` is all top-level, but the name must really start at
/// `at`: a `#[cron]` whose name is not in the file (an unsaved buffer that
/// differs from the disk file) is not placed at file level (R60-MR1-L1).
#[rstest::rstest]
#[case::named_at_position("pub async fn tick() {}\n", 1, 13, "tick", Some(""))]
#[case::raw_named_at_position("pub async fn r#match() {}\n", 1, 13, "match", Some(""))]
#[case::other_name_at_position("pub async fn tick() {}\n", 1, 13, "tock", None)]
#[case::name_is_a_prefix("pub async fn ticker() {}\n", 1, 13, "tick", None)]
#[case::wrong_line("\npub async fn tick() {}\n", 1, 13, "tick", None)]
#[case::past_the_end("pub async fn tick() {}\n", 1, 99, "tick", None)]
#[case::line_zero("pub async fn tick() {}\n", 0, 13, "tick", None)]
#[case::bom_named_at_rustc_column("\u{feff}pub async fn tick() {}\n", 1, 13, "tick", Some(""))]
#[case::bom_is_not_a_column_of_its_own("\u{feff}pub async fn tick() {}\n", 1, 14, "tick", None)]
fn test_inline_module_of_mod_free_file_names_the_function(
    #[case] content: &str,
    #[case] line: usize,
    #[case] column: usize,
    #[case] fn_name: &str,
    #[case] expected: Option<&str>,
) {
    let dir = tempfile::TempDir::new().unwrap();
    let file = dir.path().join("flat.rs");
    std::fs::write(&file, content).unwrap();
    let at = LineColumn { line, column };
    assert_eq!(
        inline_module_of(Some(&file.display().to_string()), fn_name, at).as_deref(),
        expected
    );
}

#[test]
fn test_inline_module_of_unparsable_file() {
    let dir = tempfile::TempDir::new().unwrap();
    let file = dir.path().join("broken.rs");
    std::fs::write(&file, "mod {{{").unwrap();
    let at = LineColumn { line: 1, column: 0 };
    assert_eq!(
        inline_module_of(Some(&file.display().to_string()), "tick", at),
        None
    );
}

/// A `macro_rules!` job in two inline modules and at file level, invoked as
/// `job!(name)`: the generated function has no declaration in the file.
const MACRO_JOB_FILE: &str = "macro_rules! job { ($n:ident) => { #[cron(\"0 * * * * *\")] pub async fn $n() {} } }\npub mod a { job!(sweep); }\npub mod b { job!(sweep); }\njob!(top);\npub fn create_app() {}\npub mod d { noise!(\"text\", (keep)); }\n";

fn macro_job_file() -> (tempfile::TempDir, String) {
    let dir = tempfile::TempDir::new().unwrap();
    let file = dir.path().join("jobs.rs");
    std::fs::write(&file, MACRO_JOB_FILE).unwrap();
    (dir, file.display().to_string())
}

/// The premise (R52-MR5-M1): the declaration lookup finds no macro-generated
/// function, so `inline_module_of` alone cannot place it.
#[test]
fn macro_generated_function_has_no_declaration_to_locate() {
    let (_dir, file) = macro_job_file();
    // `sweep` starts at column 17 of `pub mod a { job!(sweep); }`.
    let at = LineColumn {
        line: 2,
        column: 17,
    };
    assert_eq!(inline_module_of(Some(&file), "sweep", at), None);
}

/// R55-MR1-L1: a function a macro invocation generates inside a fn body is
/// nested (no `crate::module::function` path), so it is rejected rather than
/// scheduled as a same-named module-level job; the same invocation at module
/// level stays a free function.
#[test]
fn macro_generated_fn_inside_a_fn_body_is_not_a_free_function() {
    let content = "macro_rules! job { ($n:ident) => { #[cron(\"0 * * * * *\")] pub async fn $n() {} } }\npub fn main() { job!(sweep); }\npub mod a { job!(sweep); }\n";
    let dir = tempfile::TempDir::new().unwrap();
    let file = dir.path().join("jobs.rs");
    std::fs::write(&file, content).unwrap();
    crate::schema_macro::file_cache::bump_epoch();
    let file = file.display().to_string();
    let item: syn::ItemFn = syn::parse_quote!(
        pub async fn sweep() {}
    );
    // `sweep` starts at column 21 of `pub fn main() { job!(sweep); }`.
    let in_main = LineColumn {
        line: 2,
        column: 21,
    };
    // `sweep` starts at column 17 of `pub mod a { job!(sweep); }`.
    let in_mod = LineColumn {
        line: 3,
        column: 17,
    };
    assert!(check_free_function(Some(&file), &item, in_main).is_err());
    assert!(check_free_function(Some(&file), &item, in_mod).is_ok());
}

/// R61-MR1-L2: a macro invocation in an `impl` / `trait` block generates an
/// associated function, so its identifier is not a free function even when a
/// free `tick` of the same name exists in the file.
#[test]
fn macro_generated_fn_in_an_impl_or_trait_block_is_not_a_free_function() {
    let content = "macro_rules! job { ($n:ident) => { #[cron(\"0 * * * * *\")] pub async fn $n() {} } }\npub async fn tick() {}\nimpl S { job!(tick); }\ntrait T { job!(tick); }\n";
    let dir = tempfile::TempDir::new().unwrap();
    let file = dir.path().join("jobs.rs");
    std::fs::write(&file, content).unwrap();
    crate::schema_macro::file_cache::bump_epoch();
    let file = file.display().to_string();
    let item: syn::ItemFn = syn::parse_quote!(
        pub async fn tick() {}
    );
    let in_impl = name_position(content, 3, 0, "tick");
    let in_trait = name_position(content, 4, 0, "tick");
    assert!(check_free_function(Some(&file), &item, in_impl).is_err());
    assert!(check_free_function(Some(&file), &item, in_trait).is_err());
}

/// R52-MR5-M1: a macro-generated function takes the module its invocation sits
/// in, so `mod a` and `mod b` jobs of one `macro_rules!` are told apart.
#[rstest::rstest]
#[case::in_a("sweep", 2, Some("a"))]
#[case::in_b("sweep", 3, Some("b"))]
#[case::file_level("top", 4, Some(""))]
#[case::raw_name("r#top", 4, Some(""))]
#[case::other_name("tock", 2, None)]
#[case::not_on_that_line("sweep", 5, None)]
// Inside a token group of the invocation: the walk descends into it.
#[case::inside_a_group("keep", 6, Some("d"))]
fn cron_inline_module_of_places_a_macro_generated_function(
    #[case] fn_name: &str,
    #[case] line: usize,
    #[case] expected: Option<&str>,
) {
    let (_dir, file) = macro_job_file();
    let needle = fn_name.trim_start_matches("r#");
    // `other_name` and `not_on_that_line` name no token there: any column is wrong.
    let column = MACRO_JOB_FILE
        .lines()
        .nth(line - 1)
        .and_then(|text| text.find(needle))
        .unwrap_or(0);
    let at = LineColumn { line, column };
    assert_eq!(
        cron_inline_module_of(Some(&file), fn_name, at).as_deref(),
        expected
    );
}

const FN_INDEX_FILE: &str = "mod a { pub async fn x() {} }\npub async fn y() {}\n";

/// Every handler of one file shares ONE parse: `#[route]` asks for each
/// handler's inline module, `#[cron]` additionally checks it is free — the
/// file's function index is built once per content version, and an edit
/// rebuilds it.
#[test]
fn test_fn_index_parses_each_file_version_once() {
    let dir = tempfile::TempDir::new().unwrap();
    let path = dir.path().join("routes.rs");
    std::fs::write(&path, FN_INDEX_FILE).unwrap();
    let file = path.display().to_string();
    crate::schema_macro::file_cache::bump_epoch();
    let before = crate::schema_macro::file_cache::derived_computes();
    let item: syn::ItemFn = syn::parse_quote!(
        pub async fn y() {}
    );
    for _ in 0..3 {
        crate::schema_macro::file_cache::bump_epoch();
        // `x` in `mod a { pub async fn x() {} }` is column 21; `y` on line 2
        // is column 13 (a `name_position` search would match the `y` of `async`).
        let x_at = LineColumn {
            line: 1,
            column: 21,
        };
        let y_at = LineColumn {
            line: 2,
            column: 13,
        };
        assert_eq!(
            inline_module_of(Some(&file), "x", x_at).as_deref(),
            Some("a")
        );
        assert_eq!(
            inline_module_of(Some(&file), "y", y_at).as_deref(),
            Some("")
        );
        assert!(check_free_function(Some(&file), &item, y_at).is_ok());
    }
    assert_eq!(
        crate::schema_macro::file_cache::derived_computes() - before,
        1
    );

    std::fs::write(
        &path,
        "pub async fn y() {}\nmod bb { pub async fn x() {} }\n",
    )
    .unwrap();
    crate::schema_macro::file_cache::bump_epoch();
    // `x` on line 2 of `mod bb { pub async fn x() {} }`: column 22.
    let x_at = LineColumn {
        line: 2,
        column: 22,
    };
    assert_eq!(
        inline_module_of(Some(&file), "x", x_at).as_deref(),
        Some("bb")
    );
    assert_eq!(
        crate::schema_macro::file_cache::derived_computes() - before,
        2
    );
}

// ===== Compile-time cron-syntax validation (gated by the `cron` feature) =====

#[cfg(feature = "cron")]
#[test]
fn test_process_cron_attribute_valid_cron_syntax_passes() {
    for expr in [
        quote!("0 */5 * * * *"),
        quote!("1/10 * * * * *"),
        quote!("0 0 0 * * *"),
        quote!("0 30 9 * * Mon-Fri"),
    ] {
        let item = quote!(
            pub async fn my_job() {}
        );
        assert!(
            process_cron_attribute(expr.clone(), item).is_ok(),
            "expected valid cron `{expr}` to pass"
        );
    }
}

#[cfg(feature = "cron")]
#[test]
fn test_process_cron_attribute_invalid_cron_syntax_is_compile_error() {
    // Each is rejected at compile time (was a runtime scheduler failure):
    // 1-field, 5-field (missing seconds), out-of-range minute, garbage token.
    for bad in [
        quote!("invalid"),
        quote!("* * * * *"),
        quote!("0 99 * * * *"),
        quote!("not a cron at all"),
    ] {
        let item = quote!(
            pub async fn my_job() {}
        );
        let result = process_cron_attribute(bad.clone(), item);
        assert!(result.is_err(), "expected invalid cron `{bad}` to error");
        let message = result.unwrap_err().to_string();
        assert!(
            message.contains("invalid cron expression"),
            "expected `invalid cron expression` message for `{bad}`"
        );
        // croner's own period is not doubled before the "Expected ..." sentence.
        assert!(!message.contains(".."), "doubled period in `{message}`");
    }
}

// ===== `tz` / `overlap` arguments =====

/// The optional arguments parse in any order, with a trailing comma.
#[rstest::rstest]
#[case::expression_only(quote!("0 * * * * *"), CronOptions::default())]
#[case::trailing_comma(quote!("0 * * * * *",), CronOptions::default())]
#[case::overlap_allow(quote!("0 * * * * *", overlap = "allow"), CronOptions::default())]
#[case::overlap_skip(
    quote!("0 * * * * *", overlap = "skip"),
    CronOptions { timezone: None, skip_overlap: true }
)]
#[case::tz_and_overlap(
    quote!("0 * * * * *", overlap = "skip", tz = "Asia/Seoul",),
    CronOptions { timezone: Some("Asia/Seoul".to_owned()), skip_overlap: true }
)]
fn cron_args_parse_optional_arguments(
    #[case] attr: proc_macro2::TokenStream,
    #[case] expected: CronOptions,
) {
    let args: CronArgs = syn::parse2(attr).expect("valid arguments");
    assert_eq!(args.expression.value(), "0 * * * * *");
    assert_eq!(args.options(), expected);
}

/// Malformed optional arguments are span-attached compile errors.
#[rstest::rstest]
#[case::unknown_key(quote!("0 * * * * *", zone = "UTC"), "unknown argument `zone`")]
#[case::duplicate_tz(quote!("0 * * * * *", tz = "UTC", tz = "UTC"), "duplicate `tz` argument")]
#[case::duplicate_overlap(
    quote!("0 * * * * *", overlap = "skip", overlap = "skip"),
    "duplicate `overlap` argument"
)]
#[case::unknown_overlap(quote!("0 * * * * *", overlap = "queue"), "unknown overlap policy `queue`")]
#[case::missing_comma(quote!("0 * * * * *" tz = "UTC"), "expected `,`")]
#[case::missing_equals(quote!("0 * * * * *", tz "UTC"), "expected `=`")]
#[case::non_literal_value(quote!("0 * * * * *", tz = UTC), "expected string literal")]
fn cron_args_reject_malformed_arguments(
    #[case] attr: proc_macro2::TokenStream,
    #[case] message: &str,
) {
    let error = syn::parse2::<CronArgs>(attr)
        .err()
        .expect("malformed arguments must fail")
        .to_string();
    assert!(error.contains(message), "{error}");
}

/// `process_cron_attribute` stores the parsed options for `vespera!`.
#[test]
fn process_cron_attribute_stores_overlap_policy() {
    let item = quote!(
        pub async fn __test_overlap_skip_job() {}
    );
    process_cron_attribute(quote!("0 * * * * *", overlap = "skip"), item).expect("valid");
    let stored = current_crate_crons()
        .iter()
        .find(|entry| entry.fn_name == "__test_overlap_skip_job")
        .cloned()
        .expect("registered");
    assert!(stored.options.skip_overlap);
    assert_eq!(stored.options.timezone, None);
}

/// A raw-identifier job is stored unraw (`match`), the name the
/// module-tree scan and `inline_module_of` use: otherwise the stored and
/// the scanned copy of one job never match and it is scheduled twice.
#[test]
fn process_cron_attribute_stores_raw_identifiers_unraw() {
    let item = quote!(
        pub async fn r#__test_raw_job() {}
    );
    process_cron_attribute(quote!("0 * * * * *"), item).expect("valid");
    assert!(
        current_crate_crons()
            .iter()
            .any(|entry| entry.fn_name == "__test_raw_job")
    );
    let dir = tempfile::TempDir::new().unwrap();
    let file = dir.path().join("jobs.rs");
    std::fs::write(
        &file,
        "mod a {
pub async fn r#match() {}
}
",
    )
    .unwrap();
    assert_eq!(
        // `r#match` on line 2 starts at its `r`: column 13.
        inline_module_of(
            Some(&file.display().to_string()),
            "match",
            LineColumn {
                line: 2,
                column: 13
            },
        ),
        Some("a".to_owned())
    );
}

#[cfg(feature = "cron-tz")]
#[rstest::rstest]
#[case::known("Asia/Seoul", None)]
#[case::utc("UTC", None)]
#[case::wrong_case("asia/seoul", Some("unknown time zone `asia/seoul`"))]
#[case::unknown("Mars/Olympus_Mons", Some("unknown time zone `Mars/Olympus_Mons`"))]
fn process_cron_attribute_validates_time_zones(
    #[case] timezone: &str,
    #[case] error: Option<&str>,
) {
    let item = quote!(
        pub async fn my_job() {}
    );
    let result = process_cron_attribute(quote!("0 0 9 * * *", tz = #timezone), item);
    match error {
        None => assert!(result.is_ok(), "{timezone}"),
        Some(message) => {
            let error = result.expect_err("unknown zone must fail").to_string();
            assert!(error.contains(message), "{error}");
        }
    }
}

#[cfg(not(feature = "cron-tz"))]
#[test]
fn tz_without_cron_tz_feature_is_a_compile_error() {
    let item = quote!(
        pub async fn my_job() {}
    );
    let error = process_cron_attribute(quote!("0 0 9 * * *", tz = "Asia/Seoul"), item)
        .expect_err("tz needs the cron-tz feature")
        .to_string();
    assert!(error.contains("requires the `cron-tz` feature"), "{error}");
}

/// So it does when the other item is a job whose name the call gives.
#[test]
fn a_job_named_by_the_call_tells_the_others() {
    use crate::schema_macro::crate_layout::test_call_site::expand_at;
    let dir = tempfile::TempDir::new().unwrap();
    let _manifest = crate::env_access::test_env::set_var("CARGO_MANIFEST_DIR", dir.path());
    let macros = dir.path().join("macros.rs");
    let calls = dir.path().join("jobs.rs");
    std::fs::write(
        &macros,
        "macro_rules! jobs { ($n:ident) => { fn daily() {} }; }\n",
    )
    .unwrap();
    std::fs::write(&calls, "pub mod nightly {\n    jobs!(sweep);\n}\n").unwrap();
    for name in ["daily", "sweep"] {
        let _site = expand_at(macros.clone(), 1)
            .with_token_of(7_300_011, "daily", &macros, "fn ")
            .with_token("sweep", &calls, "jobs!(")
            .in_call(7_300_011);
        file_cache::bump_epoch();
        let item = format!("pub async fn {name}() {{}}");
        process_cron_attribute(quote!("0 0 * * * *"), item.parse().unwrap()).unwrap();
    }
    let jobs = current_crate_crons();
    let daily = jobs.iter().find(|job| job.fn_name == "daily").unwrap();
    assert_eq!(daily.file_path.as_deref(), calls.to_str());
    assert_eq!(daily.inline_module.as_deref(), Some("nightly"));
}

/// A job a macro of another file writes stands in the module of the macro call, told by
/// what the macro is given or, later, by another item of the same call.
#[test]
fn a_job_stands_in_the_module_of_the_macro_call() {
    use crate::schema_macro::crate_layout::test_call_site::expand_at;
    let dir = tempfile::TempDir::new().unwrap();
    let _manifest = crate::env_access::test_env::set_var("CARGO_MANIFEST_DIR", dir.path());
    let file = |name: &str, text: &str| {
        let file = dir.path().join(name);
        std::fs::write(&file, text).unwrap();
        file
    };
    let macros = "macro_rules! jobs {\n    ($at:literal) => {\n        #[cron(\"0 0 * * * *\")] pub async fn hourly() {}\n        #[cron($at)] pub async fn given() {}\n    };\n}\n";
    let macros = file("macros.rs", macros);
    let calls = file(
        "jobs.rs",
        "pub mod nightly {\n    jobs!(\"0 0 3 * * *\");\n}\n",
    );
    let expand = |attribute: &str, name: &str| {
        let _site = expand_at(macros.clone(), 3)
            .with_token_of(7_300_001, "hourly", &macros, "async fn ")
            .with_token("\"0 0 3 * * *\"", &calls, "jobs!")
            .in_call(7_300_001);
        file_cache::bump_epoch();
        let item = format!("pub async fn {name}() {{}}");
        process_cron_attribute(attribute.parse().unwrap(), item.parse().unwrap()).unwrap();
    };
    let stored = || -> Vec<(String, bool, Option<String>, Option<u32>)> {
        let jobs = current_crate_crons();
        let jobs = jobs.iter().map(|job| {
            let in_macros = job.file_path.as_deref() == macros.to_str();
            (
                job.fn_name.clone(),
                in_macros,
                job.inline_module.clone(),
                job.macro_call,
            )
        });
        jobs.collect()
    };
    expand("\"0 0 * * * *\"", "hourly");
    assert_eq!(
        stored(),
        [(
            "hourly".to_string(),
            true,
            Some(String::new()),
            Some(7_300_001)
        )]
    );
    expand("\"0 0 3 * * *\"", "given");
    let nightly = Some("nightly".to_string());
    assert_eq!(
        stored(),
        [
            ("hourly".to_string(), false, nightly.clone(), None),
            ("given".to_string(), false, nightly, None)
        ]
    );
    assert_eq!(
        module_of_call(None, LineColumn { line: 1, column: 0 }),
        None
    );
}
