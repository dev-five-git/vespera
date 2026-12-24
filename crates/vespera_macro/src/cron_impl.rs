//! Cron attribute macro implementation.
//!
//! This module implements the `#[vespera::cron]` attribute macro that validates
//! and processes functions for cron job registration.
//!
//! # Overview
//!
//! The `#[cron]` attribute is applied to functions to:
//! - Validate that the function is `pub async fn`
//! - Validate that the function takes no parameters
//! - Parse the cron expression string and the optional `tz` / `overlap`
//!   arguments (a `tz` name is checked against the IANA database under the
//!   `cron-tz` feature, and rejected without it)
//! - Mark the function for cron discovery by the `vespera!` macro
//!
//! # Example
//!
//! ```ignore
//! #[vespera::cron("0 */5 * * * *")]
//! pub async fn cleanup_sessions() {
//!     println!("Running cleanup");
//! }
//!
//! #[vespera::cron("0 0 9 * * *", tz = "Asia/Seoul", overlap = "skip")]
//! pub async fn morning_report() {}
//! ```

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, LazyLock, Mutex};

use proc_macro2::LineColumn;

use crate::collector::FileScope;
use crate::macro_storage::{CrateStorage, SourceIdentified};
use crate::metadata::CronOptions;
use crate::schema_macro::crate_layout::{
    call_site_file, item_position, place_at, place_of_call, tell_the_call,
};
use crate::schema_macro::file_cache;

/// Metadata stored by `#[cron]` for later consumption by `vespera!()`.
///
/// Each invocation of `#[cron]` pushes one entry into [`CRON_STORAGE`].
/// The `vespera!()` macro reads this storage to build the cron scheduler.
#[derive(Debug, Clone)]
pub struct StoredCronInfo {
    /// Function name (e.g., `"cleanup_sessions"`)
    pub fn_name: String,
    /// Cron expression (e.g., `"0 */5 * * * *"`)
    pub expression: String,
    /// The file the function's name is written in (`Span::local_file()`).
    pub file_path: Option<String>,
    /// Inline `mod` path inside `file_path` that encloses the function
    /// (`""` = file level, `"a::b"` = `mod a { mod b { … } }`), or `None`
    /// when it could not be located (no file, an IDE buffer that differs from
    /// the file on disk, or no module-level `fn` or macro invocation in the file
    /// names the function).  Part of the storage
    /// key, so same-named jobs in different inline modules of one file do
    /// not replace each other.
    pub inline_module: Option<String>,
    /// The number of the macro call that writes the job, when nothing told where that
    /// is: `file_path` is the file of the macro then.
    pub macro_call: Option<u32>,
    /// Optional `tz` / `overlap` arguments
    pub options: CronOptions,
}

/// Parsed `#[cron("expr", tz = "Area/City", overlap = "allow" | "skip")]`
/// arguments.  Only the expression literal is required; `tz` and `overlap`
/// may appear once each, in any order.
pub struct CronArgs {
    /// The cron expression literal
    pub expression: syn::LitStr,
    /// The `tz = "..."` literal, if any
    pub timezone: Option<syn::LitStr>,
    /// `overlap = "skip"`
    pub skip_overlap: bool,
}

impl CronArgs {
    /// The options to store for `vespera!` code generation.
    pub fn options(&self) -> CronOptions {
        CronOptions {
            timezone: self.timezone.as_ref().map(syn::LitStr::value),
            skip_overlap: self.skip_overlap,
        }
    }
}

impl syn::parse::Parse for CronArgs {
    fn parse(input: syn::parse::ParseStream<'_>) -> syn::Result<Self> {
        let expression: syn::LitStr = input.parse().map_err(|_| {
            syn::Error::new(
                proc_macro2::Span::call_site(),
                "#[cron] attribute: expected a cron expression string. Example: #[cron(\"0 */5 * * * *\")]",
            )
        })?;
        let mut args = Self {
            expression,
            timezone: None,
            skip_overlap: false,
        };
        let mut overlap_seen = false;
        while !input.is_empty() {
            input.parse::<syn::Token![,]>()?;
            if input.is_empty() {
                break;
            }
            let key: syn::Ident = input.parse()?;
            input.parse::<syn::Token![=]>()?;
            let value: syn::LitStr = input.parse()?;
            match key.to_string().as_str() {
                "tz" if args.timezone.is_none() => args.timezone = Some(value),
                "overlap" if !overlap_seen => {
                    overlap_seen = true;
                    args.skip_overlap = parse_overlap(&value)?;
                }
                "tz" | "overlap" => {
                    return Err(syn::Error::new_spanned(
                        &key,
                        format!("#[cron] attribute: duplicate `{key}` argument."),
                    ));
                }
                _ => {
                    return Err(syn::Error::new_spanned(
                        &key,
                        format!(
                            "#[cron] attribute: unknown argument `{key}`. Expected `tz = \"Area/City\"` or `overlap = \"allow\" | \"skip\"`."
                        ),
                    ));
                }
            }
        }
        Ok(args)
    }
}

/// `"skip"` → `true`, `"allow"` → `false`, anything else is an error.
fn parse_overlap(value: &syn::LitStr) -> syn::Result<bool> {
    match value.value().as_str() {
        "skip" => Ok(true),
        "allow" => Ok(false),
        other => Err(syn::Error::new_spanned(
            value,
            format!(
                "#[cron] attribute: unknown overlap policy `{other}`. Expected \"allow\" (default) or \"skip\"."
            ),
        )),
    }
}

/// Per-crate storage for cron metadata collected by `#[cron]` attribute
/// macros, read by `vespera!()` to build the cron scheduler.
///
/// Keyed by [`crate::schema_impl::current_crate_key`] so a long-lived
/// rust-analyzer proc-macro server (one process, many crates) never schedules
/// crate A's cron jobs into crate B. See
/// [`SCHEMA_STORAGE`](crate::schema_impl::SCHEMA_STORAGE) for the rationale.
pub static CRON_STORAGE: CrateStorage<StoredCronInfo> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

impl SourceIdentified for StoredCronInfo {
    fn fn_name(&self) -> &str {
        &self.fn_name
    }
    fn file_path(&self) -> Option<&str> {
        self.file_path.as_deref()
    }
    fn scope(&self) -> Option<&str> {
        self.inline_module.as_deref()
    }
    fn macro_call(&self) -> Option<u32> {
        self.macro_call
    }
}

/// The inline-module path (see [`StoredCronInfo::inline_module`]) enclosing
/// the function `fn_name` whose name token starts at `at` (line and column)
/// in `file`.  The column tells apart two same-named functions on one line.
///
/// Served from the file's [`FnIndex`], built once per content version (one
/// parse per file, not one per handler: `#[route]` asks this for every
/// handler of a route file).
pub fn inline_module_of(file: Option<&str>, fn_name: &str, at: LineColumn) -> Option<String> {
    // Declarations compare unraw: `r#match` (a route's stored name) is the
    // `match` the AST walk sees.
    let fn_name = fn_name.strip_prefix("r#").unwrap_or(fn_name);
    let path = std::path::Path::new(file?);
    let content = file_cache::get_file_content(path)?;
    let content = without_bom(&content);
    // No `mod` anywhere: every item is top-level — skip the index, but only
    // when the file really names the function at `at` (an IDE buffer that
    // differs from the disk file must not place a job at file level).
    if !content.contains("mod") {
        return name_starts_at(content, at, fn_name).then(String::new);
    }
    fn_index(path)?.module_of(fn_name, at)
}

/// `content` without the leading byte order mark. rustc drops the BOM before
/// it counts columns, so a `#[cron]` on line 1 sits at column 0 of the BOM-free
/// text; the raw text would be one column further along.
pub fn without_bom(content: &str) -> &str {
    content.strip_prefix('\u{feff}').unwrap_or(content)
}

/// Whether the identifier `fn_name` (unraw) starts at `at` in `content`, as a
/// whole token (`tick` does not match `ticker`). `r#` before the name is
/// accepted for raw identifiers.
fn name_starts_at(content: &str, at: LineColumn, fn_name: &str) -> bool {
    let Some(line) = at.line.checked_sub(1).and_then(|n| content.lines().nth(n)) else {
        return false;
    };
    let rest: String = line.chars().skip(at.column).collect();
    let rest = rest.strip_prefix("r#").unwrap_or(&rest);
    rest.strip_prefix(fn_name)
        .is_some_and(|after| !after.starts_with(|c: char| c == '_' || c.is_alphanumeric()))
}

/// Plain-data summary of one file's functions, derived from a parse with
/// proc-macro2's fallback forced (only fallback spans carry real line
/// numbers; tokens parsed from a string through the compiler bridge all
/// carry the call-site span).  Only `String`s and lines are kept, so no
/// fallback token is ever mixed with compiler tokens and the index is reused
/// across invocations while the file is unchanged (`file_cache::derived`).
#[derive(Debug, Default)]
pub struct FnIndex {
    /// Module-level functions (the file's items and its inline modules',
    /// depth-first): unraw name, name position, inline-module path.
    module_fns: Vec<(String, LineColumn, String)>,
    /// `(unraw name, position, inline-module path)` of every identifier a
    /// module-level macro invocation passes (`job!(sweep);` in `mod a`): a
    /// `#[cron]` function that a `macro_rules!` expands takes its name from one
    /// of them, at the invocation's position (see [`collect_macro_idents`]).
    macro_idents: Vec<(String, LineColumn, String)>,
    /// Every function declared anywhere other than at module level.
    nested: NestedFns,
}

/// The functions of a file that stand anywhere other than at module level (see
/// [`nested_fns`]).
#[derive(Debug, Default)]
struct NestedFns {
    /// `(unraw name, name position)` of each.
    all: HashSet<(String, LineColumn)>,
    /// The unraw names of those with a `#[route]`.
    routes: HashSet<String>,
}

impl FnIndex {
    fn module_of(&self, fn_name: &str, at: LineColumn) -> Option<String> {
        self.module_fns
            .iter()
            .find(|(name, found_at, _)| name == fn_name && *found_at == at)
            .map(|(_, _, module)| module.clone())
    }

    /// The module a macro invocation passed `fn_name` in, at `at`.
    fn macro_module_of(&self, fn_name: &str, at: LineColumn) -> Option<String> {
        self.macro_idents
            .iter()
            .find(|(name, found_at, _)| name == fn_name && *found_at == at)
            .map(|(_, _, module)| module.clone())
    }
}

/// The inline-module path of a `#[cron]` function (see
/// [`StoredCronInfo::inline_module`]). A function a module-level
/// `macro_rules!` invocation generates (`mod a { job!(sweep); }`) has no
/// declaration to find, so its module is the one the invocation sits in: the
/// stored job would otherwise be placed at the file's module path (R52-MR5-M1).
pub fn cron_inline_module_of(file: Option<&str>, fn_name: &str, at: LineColumn) -> Option<String> {
    inline_module_of(file, fn_name, at).or_else(|| {
        let fn_name = fn_name.strip_prefix("r#").unwrap_or(fn_name);
        fn_index(std::path::Path::new(file?))?.macro_module_of(fn_name, at)
    })
}

/// `file`'s [`FnIndex`] (`syn::parse_file` drops a BOM before it counts
/// columns); `None` when it cannot be read. From a parse of its own, no
/// `file_cache::facet`: it reads the fn bodies the parse of the facets leaves
/// out, and hardly a file has a `#[cron]` function.
fn fn_index(file: &std::path::Path) -> Option<std::rc::Rc<FnIndex>> {
    file_cache::derived(file, |content| {
        file_cache::with_fallback_parse(content, FnIndex::of).unwrap_or_default()
    })
}

impl FnIndex {
    /// The [`FnIndex`] of a file parsed with the fallback forced.
    fn of(ast: &syn::File) -> Self {
        let mut module_fns = Vec::new();
        collect_module_fns(&ast.items, "", &mut module_fns);
        let mut macro_idents = Vec::new();
        collect_macro_idents(&ast.items, "", &mut macro_idents);
        Self {
            module_fns,
            macro_idents,
            nested: nested_fns(&mut ast.items.iter()),
        }
    }
}

/// Whether `file` writes a `#[route]` handler `fn_name` (unraw) in the body of
/// another function (a test's own probe) or in an `impl` / `trait` block, where
/// no path leads `vespera!` to it.
///
/// Of the handlers alone: the route-cache key holds no fn body, but it holds
/// what `#[route]` stored of one written there.
pub fn writes_nested_route(file: &std::path::Path, fn_name: &str) -> bool {
    fn_index(file).is_some_and(|index| index.nested.routes.contains(fn_name))
}

/// Reject a cron function `vespera!` could not call as
/// `crate::module::function`: one declared (its name at `at` in `file`) inside
/// an `impl` / `trait` block or another function's body.  Without this the job
/// fell back to the file's module path and either failed to resolve at the
/// `vespera!` call site or — worse — scheduled a same-named free function.
pub fn check_free_function(
    file: Option<&str>,
    item_fn: &syn::ItemFn,
    at: LineColumn,
) -> syn::Result<()> {
    let fn_name = syn::ext::IdentExt::unraw(&item_fn.sig.ident).to_string();
    let nested = file
        .and_then(|file| fn_index(std::path::Path::new(file)))
        .is_some_and(|index| index.nested.all.contains(&(fn_name, at)));
    if nested {
        return Err(syn::Error::new_spanned(
            &item_fn.sig.ident,
            "#[cron] attribute: a cron job must be a free function of a module, not an associated function or a function inside another function's body: `vespera!` calls it as `crate::module::function`.",
        ));
    }
    Ok(())
}

/// Every function `items` declare anywhere other than at module level: in an
/// `impl` / `trait` block, a function body (also inside nested blocks, closures
/// and `async` blocks) or a `const` / `static` initialiser
/// (`const _: () = { .. };`).
fn nested_fns(items: &mut dyn Iterator<Item = &syn::Item>) -> NestedFns {
    use syn::visit::Visit;

    /// Walks every item and expression; `depth` counts the enclosing scopes
    /// that are not modules.
    #[derive(Default)]
    struct Finder {
        depth: usize,
        found: NestedFns,
    }
    impl Finder {
        fn record(&mut self, attrs: &[syn::Attribute], sig: &syn::Signature) {
            let name = syn::ext::IdentExt::unraw(&sig.ident).to_string();
            if attrs
                .iter()
                .any(|attr| crate::route::check_route_by_meta(&attr.meta))
            {
                self.found.routes.insert(name.clone());
            }
            self.found.all.insert((name, sig.ident.span().start()));
        }
        fn nested(&mut self, visit: impl FnOnce(&mut Self)) {
            self.depth += 1;
            visit(self);
            self.depth -= 1;
        }
    }
    impl<'ast> Visit<'ast> for Finder {
        fn visit_item_fn(&mut self, function: &'ast syn::ItemFn) {
            if self.depth > 0 {
                self.record(&function.attrs, &function.sig);
            }
            self.nested(|this| syn::visit::visit_item_fn(this, function));
        }
        fn visit_impl_item_fn(&mut self, function: &'ast syn::ImplItemFn) {
            self.record(&function.attrs, &function.sig);
            self.nested(|this| syn::visit::visit_impl_item_fn(this, function));
        }
        fn visit_trait_item_fn(&mut self, function: &'ast syn::TraitItemFn) {
            self.record(&function.attrs, &function.sig);
            self.nested(|this| syn::visit::visit_trait_item_fn(this, function));
        }
        // An `impl` / `trait` item macro (`impl S { job!(tick); }`) generates
        // associated items: its identifiers are nested like a fn body's.
        fn visit_impl_item_macro(&mut self, item: &'ast syn::ImplItemMacro) {
            self.nested(|this| syn::visit::visit_impl_item_macro(this, item));
        }
        fn visit_trait_item_macro(&mut self, item: &'ast syn::TraitItemMacro) {
            self.nested(|this| syn::visit::visit_trait_item_macro(this, item));
        }
        fn visit_item_const(&mut self, item: &'ast syn::ItemConst) {
            self.nested(|this| syn::visit::visit_item_const(this, item));
        }
        fn visit_item_static(&mut self, item: &'ast syn::ItemStatic) {
            self.nested(|this| syn::visit::visit_item_static(this, item));
        }
        fn visit_impl_item_const(&mut self, item: &'ast syn::ImplItemConst) {
            self.nested(|this| syn::visit::visit_impl_item_const(this, item));
        }
        fn visit_trait_item_const(&mut self, item: &'ast syn::TraitItemConst) {
            self.nested(|this| syn::visit::visit_trait_item_const(this, item));
        }
        // A macro invocation in a function body may generate a fn
        // (`fn main() { job!(sweep); }`): its identifiers are nested too.
        fn visit_macro(&mut self, mac: &'ast syn::Macro) {
            if self.depth > 0 && !mac.path.is_ident("macro_rules") {
                let mut idents = Vec::new();
                push_ident_tokens(mac.tokens.clone(), "", &mut idents);
                let names = idents.into_iter().map(|(name, at, _)| (name, at));
                self.found.all.extend(names);
            }
        }
    }

    let mut finder = Finder::default();
    for item in items {
        finder.visit_item(item);
    }
    finder.found
}

/// Depth-first collection of the module-level functions of `items` and of
/// the inline modules inside them, each with its inline path.
fn collect_module_fns(
    items: &[syn::Item],
    prefix: &str,
    out: &mut Vec<(String, LineColumn, String)>,
) {
    for item in items {
        match item {
            syn::Item::Fn(function) => out.push((
                syn::ext::IdentExt::unraw(&function.sig.ident).to_string(),
                function.sig.ident.span().start(),
                prefix.to_owned(),
            )),
            syn::Item::Mod(syn::ItemMod {
                ident,
                content: Some((_, inner)),
                ..
            }) => collect_module_fns(inner, &child_module(prefix, ident), out),
            _ => {}
        }
    }
}

/// Depth-first collection of the identifiers each module-level macro
/// invocation passes in its tokens (`job!(sweep);` in `mod a` gives `sweep`
/// in `a`), with the inline path they sit in. A `macro_rules!` definition is
/// not an invocation, so its own tokens are skipped.
fn collect_macro_idents(
    items: &[syn::Item],
    prefix: &str,
    out: &mut Vec<(String, LineColumn, String)>,
) {
    for item in items {
        match item {
            syn::Item::Macro(item) if !item.mac.path.is_ident("macro_rules") => {
                push_ident_tokens(item.mac.tokens.clone(), prefix, out);
            }
            syn::Item::Mod(syn::ItemMod {
                ident,
                content: Some((_, inner)),
                ..
            }) => collect_macro_idents(inner, &child_module(prefix, ident), out),
            _ => {}
        }
    }
}

/// Every identifier of `tokens` (inside its groups too), with its position.
fn push_ident_tokens(
    tokens: proc_macro2::TokenStream,
    prefix: &str,
    out: &mut Vec<(String, LineColumn, String)>,
) {
    for token in tokens {
        match token {
            proc_macro2::TokenTree::Ident(ident) => out.push((
                syn::ext::IdentExt::unraw(&ident).to_string(),
                ident.span().start(),
                prefix.to_owned(),
            )),
            proc_macro2::TokenTree::Group(group) => {
                push_ident_tokens(group.stream(), prefix, out);
            }
            proc_macro2::TokenTree::Punct(_) | proc_macro2::TokenTree::Literal(_) => {}
        }
    }
}

/// The inline path of the module `ident` declared in the module at `prefix`.
fn child_module(prefix: &str, ident: &syn::Ident) -> String {
    let name = syn::ext::IdentExt::unraw(ident).to_string();
    if prefix.is_empty() {
        name
    } else {
        format!("{prefix}::{name}")
    }
}

/// Replace-insert a `#[cron]` metadata entry in the current crate's bucket.
pub fn register_cron(info: StoredCronInfo) {
    crate::macro_storage::register(&CRON_STORAGE, info);
}

/// Snapshot of the current crate's registered cron jobs — a cheap `Arc` clone. A job
/// expanded before the item of its macro call that tells where the call is gets its
/// place here.
#[must_use]
pub fn current_crate_crons() -> Arc<Vec<StoredCronInfo>> {
    let mut jobs = crate::macro_storage::current_crate_items(&CRON_STORAGE);
    if jobs.iter().any(|job| job.macro_call.is_some()) {
        let jobs = Arc::make_mut(&mut jobs);
        for job in &mut *jobs {
            if let Some((file, at)) = job.macro_call.and_then(place_of_call) {
                job.file_path = Some(file.display().to_string());
                job.inline_module = module_of_call(Some(&file), at);
                job.macro_call = None;
            }
        }
        crate::macro_storage::merge_unplaced(jobs);
    }
    jobs
}

/// The path of the inline module around the macro call `at` is in.
fn module_of_call(file: Option<&std::path::Path>, at: LineColumn) -> Option<String> {
    FileScope::of(file?)?.call_module((at.line, at.column))
}

/// Validate cron function - must be pub, async, take no parameters and
/// return `()`.
pub fn validate_cron_fn(item_fn: &syn::ItemFn) -> Result<(), syn::Error> {
    if !matches!(item_fn.vis, syn::Visibility::Public(_)) {
        return Err(syn::Error::new_spanned(
            item_fn.sig.fn_token,
            "#[cron] attribute: function must be public. Add `pub` before `fn`.",
        ));
    }
    if item_fn.sig.asyncness.is_none() {
        return Err(syn::Error::new_spanned(
            item_fn.sig.fn_token,
            "#[cron] attribute: function must be async. Add `async` before `fn`.",
        ));
    }
    if !item_fn.sig.inputs.is_empty() {
        return Err(syn::Error::new_spanned(
            &item_fn.sig.inputs,
            "#[cron] attribute: cron functions must take no parameters.",
        ));
    }
    if !item_fn.sig.generics.params.is_empty() || item_fn.sig.generics.where_clause.is_some() {
        return Err(syn::Error::new_spanned(
            &item_fn.sig.generics,
            "#[cron] attribute: cron functions must not be generic: the scheduler calls them without type arguments.",
        ));
    }
    let returns_unit = match &item_fn.sig.output {
        syn::ReturnType::Default => true,
        syn::ReturnType::Type(_, ty) => {
            matches!(&**ty, syn::Type::Tuple(tuple) if tuple.elems.is_empty())
        }
    };
    if !returns_unit {
        return Err(syn::Error::new_spanned(
            &item_fn.sig.output,
            "#[cron] attribute: cron functions must return `()`: the scheduler awaits the job and discards nothing. Handle (or log) errors inside the job.",
        ));
    }
    if let syn::Safety::Unsafe(unsafety) = &item_fn.sig.safety {
        return Err(syn::Error::new_spanned(
            unsafety,
            "#[cron] attribute: cron functions must not be `unsafe`: the scheduler calls them from safe code.",
        ));
    }
    Ok(())
}

/// Message of the `#[vespera::cron]` stand-in used without vespera's `cron`
/// feature.
pub const FEATURE_DISABLED_MSG: &str = "`#[vespera::cron]` requires vespera's `cron` feature: \
     enable it with vespera = { features = [\"cron\"] }";

/// Expansion of the `#[vespera::cron]` stand-in (vespera's `cron` feature
/// off): the item unchanged plus a compile error naming the feature, spanned
/// on the function name (the whole item when it is not a function). No job
/// is registered, so `vespera!` never references `vespera::cron`.
pub fn feature_disabled_error(item: proc_macro2::TokenStream) -> proc_macro2::TokenStream {
    let error = match syn::parse2::<syn::ItemFn>(item.clone()) {
        Ok(item_fn) => syn::Error::new(item_fn.sig.ident.span(), FEATURE_DISABLED_MSG),
        Err(_) => syn::Error::new_spanned(&item, FEATURE_DISABLED_MSG),
    };
    let mut out = error.to_compile_error();
    out.extend(item);
    out
}

/// The `#[cron]` attribute output: [`process_cron_attribute`]'s expansion, or
/// on rejection its compile error **followed by the original item**.  The
/// module-tree scan (`vespera_impl::cron_discovery`) re-parses the source and
/// may still schedule a job whose attribute failed (an invalid expression or
/// time zone); dropping the function would then add an unresolved-function
/// error inside the `vespera!` expansion next to the real diagnostic.
pub fn cron_attribute(
    attr: proc_macro2::TokenStream,
    item: proc_macro2::TokenStream,
) -> proc_macro2::TokenStream {
    match process_cron_attribute(attr, item.clone()) {
        Ok(tokens) => tokens,
        Err(e) => {
            let mut out = e.to_compile_error();
            out.extend(item);
            out
        }
    }
}

/// Process cron attribute - extracted for testability
pub fn process_cron_attribute(
    attr: proc_macro2::TokenStream,
    item: proc_macro2::TokenStream,
) -> syn::Result<proc_macro2::TokenStream> {
    let args: CronArgs = syn::parse2(attr)?;
    // `inline_module_of` reads the source file through the file cache; a
    // fresh epoch re-checks its mtime (rust-analyzer's long-lived server).
    crate::schema_macro::file_cache::bump_epoch();
    // Compile-time cron-syntax validation (gated by the `cron` feature, enabled
    // transitively by `vespera`'s `cron` feature). A malformed expression is a
    // span-attached compile error here instead of a failure at app startup.
    #[cfg(feature = "cron")]
    validate_cron_expression(&args.expression)?;
    if let Some(timezone) = &args.timezone {
        validate_timezone(timezone)?;
    }
    let item_fn: syn::ItemFn = syn::parse2(item.clone()).map_err(|e| syn::Error::new(e.span(), "#[cron] attribute: can only be applied to functions, not other items. Move or remove the attribute."))?;
    reject_stacked_cron(&item_fn)?;
    validate_cron_fn(&item_fn)?;

    // Unraw: the module-tree scan and the stored-job dedup key on
    // `r#match` as `match` (the generated call path re-adds the `r#`).
    let fn_name = syn::ext::IdentExt::unraw(&item_fn.sig.ident).to_string();
    // Where its name is written, or what else a macro that writes it is given.
    let rest = || {
        let expression = quote::ToTokens::to_token_stream(&args.expression);
        expression.into_iter().chain(item.clone()).collect()
    };
    let name = item_fn.sig.ident.span();
    let told = place_at(name, item_fn.sig.fn_token.span, rest);
    // Only one the call names has something to tell.
    tell_the_call();
    let file = call_site_file();
    let file_path = file.as_ref().map(|path| path.display().to_string());
    let at = item_position(name);
    check_free_function(file_path.as_deref(), &item_fn, at)?;
    let inline_module = if told.is_a_call() {
        module_of_call(file.as_deref(), at)
    } else {
        cron_inline_module_of(file_path.as_deref(), &fn_name, at)
    };
    let stored = StoredCronInfo {
        inline_module,
        fn_name,
        expression: args.expression.value(),
        file_path,
        macro_call: told.unplaced(),
        options: args.options(),
    };
    register_cron(stored);

    let mut output = item;
    output.extend(send_assertion(&item_fn.sig.ident));
    Ok(output)
}

/// Reject a second `#[cron]` on one function (R61-MR5-M1). The first
/// attribute's expansion sees the others on the item: each `#[cron]` registers
/// its own entry under the same function, so the store kept one schedule and
/// the module-tree scan the other. Recognised by the last path segment, so
/// `#[vespera::cron]` and `#[cron]` both count (a renamed import does not).
fn reject_stacked_cron(item_fn: &syn::ItemFn) -> syn::Result<()> {
    let repeated = item_fn.attrs.iter().find(|attr| {
        attr.path()
            .segments
            .last()
            .is_some_and(|last| last.ident == "cron")
    });
    repeated.map_or(Ok(()), |attr| {
        Err(syn::Error::new_spanned(
            attr,
            "#[cron] attribute: a function takes one #[cron] schedule; remove this repeated `#[cron]` (one job per function).",
        ))
    })
}

/// A never-called check that the job's future is `Send`, spanned at the job:
/// the scheduler boxes it as `Pin<Box<dyn Future<Output = ()> + Send>>`, and
/// a non-`Send` future (an `Rc` held across an `.await`) otherwise failed far
/// away, inside the `vespera!` expansion.
fn send_assertion(ident: &syn::Ident) -> proc_macro2::TokenStream {
    quote::quote_spanned! {ident.span()=>
        const _: () = {
            fn __vespera_cron_job_must_be_send<T: ::core::marker::Send>(_: T) {}
            #[allow(dead_code)]
            fn __vespera_cron_send_check() { __vespera_cron_job_must_be_send(#ident()); }
        };
    }
}

/// Validate a cron expression at **compile time** with the exact parser the
/// runtime scheduler uses (`vespera_core::cron`), so a malformed expression is
/// a clean span-attached compile error instead of a startup failure.
#[cfg(feature = "cron")]
fn validate_cron_expression(expression: &syn::LitStr) -> syn::Result<()> {
    let expr = expression.value();
    vespera_core::cron::parse(&expr).map(drop).map_err(|e| {
        // croner's message may end in its own period; the sentence below
        // adds one, so the inner one is trimmed (no doubled "..").
        let reason = e.to_string();
        syn::Error::new_spanned(
            expression,
            format!(
                "#[cron] invalid cron expression `{expr}`: {}. Expected a 6-field \
                 expression `sec min hour day month weekday`, e.g. \"0 */5 * * * *\".",
                reason.trim_end_matches('.')
            ),
        )
    })
}

/// Check a `tz = "..."` name at **compile time** against the IANA database the
/// runtime scheduler resolves it with (`vespera_core::cron::parse_timezone`).
#[cfg(feature = "cron-tz")]
fn validate_timezone(timezone: &syn::LitStr) -> syn::Result<()> {
    let name = timezone.value();
    vespera_core::cron::parse_timezone(&name)
        .map(drop)
        .map_err(|_| {
            syn::Error::new_spanned(
                timezone,
                format!(
                    "#[cron] unknown time zone `{name}`. Expected an IANA name such as \
                 \"Asia/Seoul\", \"America/New_York\" or \"UTC\" (case-sensitive)."
                ),
            )
        })
}

/// Without the `cron-tz` feature there is no time-zone database to evaluate
/// `tz` with, so the argument is rejected instead of silently running in UTC.
#[cfg(not(feature = "cron-tz"))]
fn validate_timezone(timezone: &syn::LitStr) -> syn::Result<()> {
    Err(syn::Error::new_spanned(
        timezone,
        "#[cron] `tz = \"...\"` requires the `cron-tz` feature: \
         vespera = { features = [\"cron\", \"cron-tz\"] }. Without `tz`, jobs run in UTC.",
    ))
}

#[cfg(test)]
mod tests;
