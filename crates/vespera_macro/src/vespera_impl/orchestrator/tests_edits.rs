//! The incremental expansion against one from scratch, after each of a fixed
//! sequence of random edits of a small crate: the router, the error and
//! `openapi.json` must be the same.
//!
//! Every build runs on a thread of its own (a later rustc process) and is given
//! what `#[derive(Schema)]` / `#[route]` store in it. The files are aged or left
//! inside the racy window (`crate::trust`), and what the incremental build
//! keeps is deleted, cut off, overwritten or put back from an earlier build now
//! and then.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, SystemTime};

use quote::ToTokens as _;
use tempfile::TempDir;

use super::*;
use crate::env_access::{COMPILER_ARGS_KEY, test_env};
use crate::trust::test_support::set_mtime;

/// The files of the crate. `⟦a¦b¦c⟧` is a place an edit changes: it reads `a`,
/// `b` or `c`. A file that reads `<absent>` does not exist.
const SOURCES: [(&str, &str); 10] = [
    (
        "src/lib.rs",
        r#"⟦¦//! Docs.
⟧pub mod models;
⟦pub mod util;¦// Moved.

pub mod util;⟧
⟦pub mod routes;¦#[cfg(test)]
pub mod routes;⟧
⟦¦#[path = "routes/extra.rs"]
mod outside;¦#[path = "routes/extra.rs"]
mod inside;¦#[cfg(feature = "extra")]
#[path = "routes/extra.rs"]
mod outside;⟧
⟦pub mod jobs;¦#[cfg(not(test))]
pub mod jobs;¦#[path = "work.rs"]
pub mod jobs;¦¦mod jobs;⟧
⟦¦pub use models::Kind as Shown;¦pub use util::Shown;⟧
"#,
    ),
    (
        "src/jobs.rs",
        r##"⟦use vespera::cron;¦use vespera::cron as every;¦use vespera as v;⟧
⟦¦#[cfg(test)]
¦#[cfg(feature = "extra")]
⟧⟦#[cron("0 * * * * *")]¦#[vespera::cron("1 * * * * *")]¦#[every("2 * * * * *")]¦#[v::cron("3 * * * * *")]¦// None.⟧
pub async fn ⟦tick¦tock⟧() {⟦¦ let text = "#[cron]"; ⟧}
⟦¦pub mod nightly { #[vespera::cron("4 * * * * *")] pub async fn sweep() {} }¦#[path = "work.rs"]
pub mod work;⟧
"##,
    ),
    (
        "src/work.rs",
        r#"⟦¦<absent>⟧#[vespera::cron("⟦5¦6⟧ * * * * *")]
pub async fn work() {}
"#,
    ),
    (
        "src/util.rs",
        r"⟦¦

⟧#[derive(vespera::Schema)]
pub struct Problem { pub message: ⟦String¦&'static str⟧ }
pub type Reply<T> = ⟦Result<Json<T>, Problem>¦Json<T>¦Result<Json<Vec<T>>, Problem>⟧;
pub fn size() -> u32 { ⟦10¦20⟧ }
pub fn unused(value: u32) -> u32 { ⟦value¦value + 1⟧ }
⟦¦pub struct User { pub other: bool }
¦pub use crate::models::User;
⟧⟦¦pub struct Shown { pub own: bool }
¦pub type Shown = crate::models::Kind;
¦pub use crate::models::Kind as Shown;
⟧",
    ),
    (
        "src/models.rs",
        r#"⟦¦#![cfg(test)]
⟧⟦¦// One line.
¦/* Two
lines. */
⟧use vespera::Schema;

⟦¦/// Somebody.
⟧⟦¦#[cfg(test)]
¦#[cfg(feature = "extra")]
⟧#[derive(Clone, Schema)]
⟦¦#[serde(rename_all = "camelCase")]
⟧pub struct User {
    pub id: ⟦u32¦u64¦i64⟧,
    ⟦¦/// The name.
    ¦#[serde(rename = "other")]
    ⟧pub full_name: ⟦String¦Option<String>¦Vec<String>⟧,
    #[serde(default = "⟦size¦crate::util::size⟧")]
    pub size: u32,⟦¦
    pub item: v2::Item,¦ pub item: Option<Kind>,¦ pub item: Option<crate::util::Shown>,⟧
}
⟦¦pub struct Between;
⟧#[derive(Schema)]
pub enum Kind { One, ⟦Two¦Three¦Two(u8)⟧ }

⟦pub mod v1¦pub mod v3¦#[cfg(test)]
pub mod v1¦mod v1⟧ {
    use super::*;
    #[derive(Schema)]
    #[schema(name = "ItemOne")]
    pub struct Item { pub a: ⟦u8¦i8⟧ }
}
pub mod v2 {⟦¦
    #![cfg(test)]¦

⟧
    ⟦#[derive(vespera::Schema)] pub struct Item { pub b: bool }¦/* Out. */⟧
}

fn size() -> u32 { ⟦1¦2⟧ }
fn local(value: u32) -> u32 { ⟦¦let value = "}";

⟧struct Local; ⟦1¦22⟧ }
"#,
    ),
    (
        "src/routes/mod.rs",
        r#"⟦¦#![cfg(feature = "extra")]
⟧pub mod users;
⟦pub mod admin;¦#[cfg(test)]
pub mod admin;¦#[cfg(feature = "extra")]
pub mod admin;¦#[path = "panel.rs"]
pub mod admin;¦#[cfg(not(test))]
pub mod admin;¦⟧
⟦¦#[vespera::route(get)]
pub async fn index() {}⟧
"#,
    ),
    (
        "src/routes/users.rs",
        r#"⟦¦// A comment.
⟧use vespera::axum::⟦Json¦{Json, Json as Body}⟧;
use crate::models::{⟦User¦User as Account⟧, ⟦v1::Item¦v2::Item⟧};
⟦¦use crate::models::Kind as Sort;
⟧⟦¦use crate::Shown;
¦use crate::util::Shown;
¦type Shown = Item;
⟧⟦¦pub struct Kind { pub local: u8 }
⟧
⟦¦/// Lists.
¦/// Lists
///
/// every one.
⟧#[vespera::route(⟦get¦post¦get, path = "/all"¦get, tags = ["people"]¦get, deprecated¦get, responses = [(404, crate::util::Shown)]⟧)]
pub async fn ⟦list¦find⟧(⟦¦Json(_user): Json<crate::models::User>⟧) -> ⟦Json<Vec<Item>>¦Json<Item>¦crate::util::Reply<Item>¦Json<crate::models::Kind>¦Json<Kind>¦Json<Shown>¦Body<crate::Shown>¦Json<super::super::util::User>⟧ {⟦¦
    #![allow(unused)]⟧
    ⟦todo!()¦unimplemented!()¦// One.

    todo!()¦let text = "}"; struct User; todo!()⟧
}

⟦¦#[cfg(test)]
¦#[cfg(not(test))]
⟧#[vespera::route(⟦delete¦put⟧, path = "/{id}")]
pub async fn change(_id: Path<⟦u32¦u64⟧>) ⟦{}¦-> Json<Page> { todo!() }⟧

#[derive(vespera::Schema)]
pub struct Page {
    #[serde(default = "⟦first¦Page::start⟧")]
    pub number: u32,⟦¦ pub items: Vec<Item>,⟧
}
impl Page {
    fn start() -> u32 { ⟦3¦4⟧ }
    fn next(&self) -> u32 { ⟦5¦6⟧ }
}
fn first() -> u32 { ⟦1¦2⟧ }
⟦¦fn helper() -> u8 { 1 }¦fn helper() -> u8 { 2 }⟧

#[cfg(test)]
mod tests {
    use super::*;
    #[derive(vespera::Schema)]
    pub struct Fixture { pub a: ⟦u8¦u16⟧ }
    #[test]
    fn lists() { ⟦assert!(true);¦⟧ }
}
"#,
    ),
    (
        "src/routes/admin.rs",
        r#"⟦¦<absent>⟧use vespera::axum::Json;
#[cfg(⟦test¦feature = "extra"⟧)]
#[vespera::route(get)]
pub async fn stats() -> Json<⟦u8¦u16⟧> { todo!() }
#[cfg(⟦not(test)¦not(feature = "extra")⟧)]
#[vespera::route(get)]
pub async fn stats() -> ⟦Json¦crate::util::Reply⟧<String> { todo!() }
"#,
    ),
    (
        "src/routes/panel.rs",
        r#"⟦<absent>¦⟧#[vespera::route(get, path = "/⟦a¦b⟧")]
pub async fn panel() -> &'static str { "⟦x¦y⟧" }
"#,
    ),
    (
        "src/routes/extra.rs",
        r"⟦<absent>¦¦<absent>⟧⟦¦#![cfg(test)]
⟧#[vespera::route(get)]
pub async fn extra() -> String { String::new() }
⟦¦struct Broken { a: }
¦#[vespera::route(get)] pub async fn extra_two() {}
⟧",
    ),
];

/// splitmix64: the same sequence on every machine.
struct Random(u64);

impl Random {
    fn below(&mut self, end: usize) -> usize {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mixed = (self.0 ^ (self.0 >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        let mixed = (mixed ^ (mixed >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        usize::try_from((mixed ^ (mixed >> 31)) % end as u64).unwrap()
    }

    fn one_in(&mut self, times: usize) -> bool {
        self.below(times) == 0
    }
}

/// One template cut at its places: the fixed text before each and its readings.
fn places(template: &'static str) -> (Vec<(&'static str, Vec<&'static str>)>, &'static str) {
    let mut rest = template;
    let mut places = Vec::new();
    while let Some((before, from)) = rest.split_once('⟦') {
        let (readings, after) = from.split_once('⟧').expect("closed");
        places.push((before, readings.split('¦').collect()));
        rest = after;
    }
    (places, rest)
}

/// The build a set of attributes and modules is compiled in.
#[derive(Clone, Copy, PartialEq, Debug)]
struct Mode {
    test: bool,
    extra: bool,
    /// `vespera!` stands above the modules: nothing is stored yet.
    first: bool,
}

impl Mode {
    /// Whether rustc keeps an item with `attrs`.
    fn keeps(self, attrs: &[syn::Attribute]) -> bool {
        let cfgs = attrs.iter().filter(|attr| attr.path().is_ident("cfg"));
        cfgs.map(|attr| attr.meta.require_list().unwrap().tokens.to_string())
            .all(|predicate| match predicate.as_str() {
                "test" => self.test,
                "not (test)" => !self.test,
                "feature = \"extra\"" => self.extra,
                "not (feature = \"extra\")" => !self.extra,
                other => panic!("{other}"),
            })
    }

    fn compiler_args(self) -> String {
        let mut args = "rustc\n--crate-name\nedits".to_owned();
        if self.test {
            args.push_str("\n--test");
        }
        if self.extra {
            args.push_str("\n--cfg\nfeature=\"extra\"");
        }
        args
    }
}

/// What the attribute macros of a build store before its `vespera!`.
#[derive(Default)]
struct Stored {
    schemas: HashMap<String, StructMetadata>,
    routes: Vec<StoredRouteInfo>,
}

impl Stored {
    /// Whether a file defines a handler twice in this build, which rustc
    /// refuses.
    fn defines_twice(&self) -> bool {
        let mut seen = std::collections::HashSet::new();
        let mut handlers = self.routes.iter();
        !handlers.all(|route| seen.insert((&route.file_path, &route.fn_name)))
    }

    /// The macros of `file` and of the files it declares.
    fn read_file(&mut self, file: &Path, mode: Mode) {
        let Ok(parsed) = syn::parse_file(&fs::read_to_string(file).unwrap_or_default()) else {
            return;
        };
        if mode.keeps(&parsed.attrs) {
            self.read_items(file, &parsed.items, "", mode);
        }
    }

    fn read_items(&mut self, file: &Path, items: &[syn::Item], module: &str, mode: Mode) {
        for item in items {
            match item {
                syn::Item::Mod(item) if mode.keeps(&item.attrs) => {
                    let name = item.ident.to_string();
                    if let Some((_, items)) = &item.content {
                        let module = format!("{module}::{name}");
                        let module = module.trim_start_matches("::");
                        self.read_items(file, items, module, mode);
                    } else {
                        self.read_file(&declared_file(file, &name, &item.attrs), mode);
                    }
                }
                syn::Item::Struct(_) | syn::Item::Enum(_) => self.derive(file, item, mode),
                syn::Item::Fn(item) if mode.keeps(&item.attrs) => self.route(file, item, module),
                _ => {}
            }
        }
    }

    fn derive(&mut self, file: &Path, item: &syn::Item, mode: Mode) {
        let mut input: syn::DeriveInput = syn::parse2(item.to_token_stream()).unwrap();
        let derives = |attr: &syn::Attribute| attr.path().is_ident("derive");
        let schema = input.attrs.iter().find(|attr| derives(attr));
        if !schema.is_some_and(|attr| attr.to_token_stream().to_string().contains("Schema"))
            || !mode.keeps(&input.attrs)
        {
            return;
        }
        input
            .attrs
            .retain(|attr| !derives(attr) && !attr.path().is_ident("cfg"));
        let (metadata, _) = crate::schema_impl::process_derive_schema(&input);
        let start = input.ident.span().start();
        let identity = format!(
            "{}::{}@{}:{}",
            file.display(),
            input.ident,
            start.line,
            start.column
        );
        let mut metadata = metadata.unwrap().with_source_identity(identity);
        metadata.field_defaults =
            crate::schema_impl::extract_field_defaults_from_path(&input, file);
        // A second type of a name is refused by its derive.
        self.schemas
            .entry(metadata.name.clone())
            .or_insert(metadata);
    }

    fn route(&mut self, file: &Path, item: &syn::ItemFn, module: &str) {
        let is_route =
            |attr: &&syn::Attribute| attr.path().segments.last().unwrap().ident == "route";
        let Some(attr) = item.attrs.iter().find(is_route) else {
            return;
        };
        let args = attr.meta.require_list().unwrap().tokens.clone();
        let mut handler = item.clone();
        handler.attrs.retain(|attr| !is_route(&attr));
        crate::route_impl::process_route_attribute(args, handler.to_token_stream()).unwrap();
        // A unit test has no call-site file: what `#[route]` reads off it is
        // filled in here.
        let mut all = crate::route_impl::ROUTE_STORAGE.lock().unwrap();
        let stored = all.remove(&crate::schema_impl::current_crate_key());
        drop(all);
        let mut route = stored.unwrap().first().unwrap().clone();
        let sig = crate::route_impl::stored_signature(&item.sig, Some(file));
        route.fn_sig_str = quote!(#sig).to_string();
        route.inline_module = Some(module.to_owned());
        route.file_path = Some(file.display().to_string());
        self.routes.push(route);
    }
}

/// The file `mod name;` in `file` loads.
fn declared_file(file: &Path, name: &str, attrs: &[syn::Attribute]) -> PathBuf {
    let dir = file.parent().unwrap();
    let path = attrs.iter().find(|attr| attr.path().is_ident("path"));
    if let Some(path) = path {
        let syn::Expr::Lit(literal) = &path.meta.require_name_value().unwrap().value else {
            panic!("a literal");
        };
        let syn::Lit::Str(literal) = &literal.lit else {
            panic!("a string");
        };
        return dir.join(literal.value());
    }
    let flat = dir.join(format!("{name}.rs"));
    if name == "routes" {
        dir.join("routes/mod.rs")
    } else {
        flat
    }
}

/// What a build produces: the expansion or its error, `openapi.json` after a
/// build that succeeded, and what it counted.
type Built = (Result<String, String>, String, String);

fn build(root: &Path, target: &str, mode: Mode) -> Built {
    build_with(root, target, mode, |_| ())
}

/// How many times this thread has parsed a file.
fn parses() -> usize {
    use crate::schema_macro::file_cache::{ast_parse_count, facet_parses};
    ast_parse_count() + facet_parses()
}

/// The builds there were: each is a process, which starts with empty tables
/// (`file_cache::Shared`).
static BUILDS: AtomicUsize = AtomicUsize::new(0);

/// [`build`] with what the attribute macros stored put through `change`.
fn build_with(
    root: &Path,
    target: &str,
    mode: Mode,
    change: impl FnOnce(&mut Stored) + Send,
) -> Built {
    let _manifest = test_env::set_var("CARGO_MANIFEST_DIR", root);
    let _target = test_env::set_var("VESPERA_TARGET_DIR", root.join(target));
    let _args = test_env::set_var(COMPILER_ARGS_KEY, mode.compiler_args());
    let build = BUILDS.fetch_add(1, Ordering::Relaxed).to_string();
    let _process = test_env::set_var("VESPERA_TEST_PROCESS", build);
    let env = test_env::snapshot();
    let openapi = root.join("openapi.json");
    let expand = || {
        test_env::install(env);
        crate::schema_macro::file_cache::bump_epoch();
        let mut stored = Stored::default();
        if !mode.first {
            stored.read_file(&root.join("src/lib.rs"), mode);
        }
        change(&mut stored);
        crate::schema_macro::file_cache::bump_epoch();
        let input = ProcessedVesperaInput {
            folder_name: "routes".to_owned(),
            openapi_file_names: vec![openapi.display().to_string()],
            docs_url: Some("/docs".to_owned()),
            title: Some("Edits".to_owned()),
            ..ProcessedVesperaInput::default()
        };
        let parsed = parses();
        let expanded =
            process_vespera_macro(&input, &stored.schemas, &stored.routes, Span::call_site());
        let parsed = parses() - parsed;
        let counters = crate::vespera_impl::profile::take_summary();
        let counters = format!("{counters} parses={parsed}");
        let expanded = expanded
            .map(|tokens| tokens.to_string().replace(target, "target"))
            .map_err(|error| error.to_string());
        (expanded, counters)
    };
    let (expanded, counters) =
        std::thread::scope(|scope| scope.spawn(expand).join().expect("never panics"));
    let document = expanded
        .as_ref()
        .map_or_else(|_| String::new(), |_| fs::read_to_string(&openapi).unwrap());
    (expanded, document, counters)
}

/// The crate on disk while it is edited.
struct Edited {
    dir: TempDir,
    random: Random,
    /// The reading of every place, by file.
    state: Vec<Vec<usize>>,
    /// The mtime the next aged file gets.
    clock: SystemTime,
    /// Whether the files have the line ends of a checkout on Windows.
    crlf: bool,
}

impl Edited {
    fn new(seed: u64) -> Self {
        let state = SOURCES
            .iter()
            .map(|(_, template)| vec![0; places(template).0.len()])
            .collect();
        Self {
            dir: TempDir::new().unwrap(),
            random: Random(seed),
            state,
            clock: SystemTime::now() - Duration::from_secs(1_000_000),
            crlf: seed % 2 == 1,
        }
    }

    fn text(&self, file: usize) -> String {
        let (places, rest) = places(SOURCES[file].1);
        let mut text = String::new();
        for ((before, readings), &chosen) in places.iter().zip(&self.state[file]) {
            text.push_str(before);
            text.push_str(readings[chosen]);
        }
        text.push_str(rest);
        if self.crlf {
            text = text.replace('\n', "\r\n");
        }
        text
    }

    /// Let the place of `file` that can read `reading` read it.
    fn choose(&mut self, file: &str, reading: &str) {
        let file = SOURCES.iter().position(|(path, _)| *path == file).unwrap();
        for (place, (_, readings)) in places(SOURCES[file].1).0.iter().enumerate() {
            if let Some(chosen) = readings.iter().position(|it| *it == reading) {
                self.state[file][place] = chosen;
                return;
            }
        }
        panic!("no place reads {reading}");
    }

    /// Change one place somewhere; a place near its first reading more often,
    /// so most states expand.
    fn edit(&mut self) {
        let file = self.random.below(SOURCES.len());
        let place = self.random.below(self.state[file].len());
        let readings = places(SOURCES[file].1).0[place].1.len();
        self.state[file][place] = if self.random.one_in(2) {
            0
        } else {
            self.random.below(readings)
        };
    }

    /// Write the files that read differently now: aged, fresh, or with the time
    /// they had while a record of them could not have trusted it.
    fn write(&mut self) {
        for (file, (path, _)) in SOURCES.iter().enumerate() {
            let path = self.dir.path().join(path);
            let text = self.text(file);
            if text.contains("<absent>") {
                let _ = fs::remove_file(&path);
                continue;
            }
            if fs::read_to_string(&path).is_ok_and(|old| old == text) {
                if self.random.one_in(20) {
                    self.age(&path);
                }
                continue;
            }
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            let before = fs::metadata(&path).and_then(|metadata| metadata.modified());
            fs::write(&path, text).unwrap();
            let racy = before.ok().filter(|before| {
                let age = SystemTime::now().duration_since(*before);
                age.is_ok_and(|age| age < Duration::from_millis(1_500))
            });
            // Drawn whatever the clock says: a seed is one sequence of edits.
            let (same, aged) = (self.random.one_in(2), self.random.one_in(2));
            match racy {
                Some(before) if same => set_mtime(&path, before),
                _ if aged => self.age(&path),
                _ => {}
            }
        }
    }

    /// The whole crate, for a failure to show.
    fn sources(&self) -> String {
        let files = SOURCES.iter().enumerate();
        files.fold(String::new(), |all, (file, (path, _))| {
            format!("{all}\n// {path}\n{}", self.text(file))
        })
    }

    fn age(&mut self, path: &Path) {
        self.clock += Duration::from_secs(10);
        set_mtime(path, self.clock);
    }

    /// Do something to what the incremental build keeps, or to its output.
    fn disturb(&mut self) {
        let root = self.dir.path().to_path_buf();
        let kept = root.join("target-kept/vespera");
        let mut files: Vec<PathBuf> = fs::read_dir(&kept)
            .map(|entries| entries.map(|entry| entry.unwrap().path()).collect())
            .unwrap_or_default();
        files.sort();
        if files.is_empty() {
            return;
        }
        let file = &files[self.random.below(files.len())];
        let earlier = root.join("earlier");
        match self.random.below(14) {
            0 => fs::remove_file(file).unwrap(),
            1 => {
                let bytes = fs::read(file).unwrap();
                fs::write(file, &bytes[..self.random.below(bytes.len().max(1))]).unwrap();
            }
            2 => fs::write(file, "garbage").unwrap(),
            3 => {
                let _ = fs::remove_file(root.join("openapi.json"));
            }
            4 => fs::write(root.join("openapi.json"), "{}").unwrap(),
            5 | 6 => {
                let _ = fs::remove_dir_all(&earlier);
                copy_files(&files, &earlier);
            }
            7 | 8 => {
                let earlier = fs::read_dir(&earlier).into_iter().flatten();
                copy_files(
                    &earlier.map(|e| e.unwrap().path()).collect::<Vec<_>>(),
                    &kept,
                );
            }
            _ => {}
        }
    }
}

fn copy_files(files: &[PathBuf], dir: &Path) {
    fs::create_dir_all(dir).unwrap();
    for file in files {
        fs::copy(file, dir.join(file.file_name().unwrap())).unwrap();
    }
}

/// Whether a build with these counters was served from the route cache: it
/// serialises its own header at most.
fn is_hit(counters: &str) -> bool {
    counters.contains("spec_serialize=0 ") || counters.contains("spec_serialize=1 ")
}

/// `steps` edits from `seed`; how many builds were served from the cache, and
/// how many were not.
fn run(seed: u64, steps: usize) -> (usize, usize) {
    let mut krate = Edited::new(seed);
    let mut mode = PLAIN;
    let (mut hits, mut misses) = (0, 0);
    for step in 0..steps {
        if step > 0 {
            for _ in 0..=krate.random.below(3) / 2 {
                krate.edit();
            }
        }
        krate.write();
        krate.disturb();
        if krate.random.one_in(12) {
            mode.test = !mode.test;
        }
        if krate.random.one_in(12) {
            mode.extra = !mode.extra;
        }
        if krate.random.one_in(12) {
            mode.first = !mode.first;
        }
        let root = krate.dir.path();
        let kept = build(root, "target-kept", mode);
        let _ = fs::remove_dir_all(root.join("target-none"));
        let scratch = build(root, "target-none", mode);
        let state = || format!("seed {seed}, step {step}, {mode:?}{}", krate.sources());
        assert_eq!(kept.0, scratch.0, "{}", state());
        assert_eq!(kept.1, scratch.1, "{}", state());
        if kept.0.is_ok() {
            if is_hit(&kept.2) {
                hits += 1;
            } else {
                misses += 1;
            }
        }
    }
    (hits, misses)
}

#[rstest::rstest]
#[case(1)]
#[case(2)]
#[case(3)]
fn an_incremental_build_is_the_build_from_scratch(#[case] seed: u64) {
    let (hits, misses) = run(seed, 40);
    assert!(hits > 5 && misses > 5, "{hits} hits, {misses} misses");
}

/// A handler `#[route]` has not stored yet (its module stands below the
/// `vespera!`, the types above it) is read off its file: the document is the
/// one of the stored handlers, and so is the router, but for the routes behind
/// a gate the macro cannot decide, which it mounts under that gate (and does not
/// check against each other: two that clash are refused when they are stored).
#[rstest::rstest]
#[case(1)]
#[case(2)]
fn a_handler_not_stored_yet_is_read_off_its_file(#[case] seed: u64) {
    compare_unstored(seed, 40);
}

fn compare_unstored(seed: u64, steps: usize) {
    each_state(seed, steps, |root, mode, state| {
        let stored = build(root, "target-stored", mode);
        let mut refused = false;
        let clear = |stored: &mut Stored| {
            // A crate whose plain build is refused is none to test.
            let mut plain = Stored::default();
            let test = false;
            plain.read_file(&root.join("src/lib.rs"), Mode { test, ..mode });
            refused = stored.defines_twice() || plain.defines_twice();
            stored.routes.clear();
        };
        let unstored = build_with(root, "target-unstored", mode, clear);
        if refused {
            return;
        }
        let gated = |router: &String| router.contains("let __vespera_router");
        if !unstored.0.as_ref().is_ok_and(gated) {
            assert_eq!(stored.0, unstored.0, "{state}");
        }
        if stored.0.is_ok() {
            assert_eq!(stored.1, unstored.1, "{state}");
        }
    });
}

/// Handlers that share a name under opposite `#[cfg]`s in a module below the
/// `vespera!`: the one of this build is documented, of `test` twins the
/// production one.
#[rstest::rstest]
#[case::test_twins(["test", "not(test)"], false, "string")]
#[case::feature_off(["feature = \"extra\"", "not(feature = \"extra\")"], false, "string")]
#[case::feature_on(["feature = \"extra\"", "not(feature = \"extra\")"], true, "integer")]
fn twin_handlers_not_stored_yet_are_documented(
    #[case] gates: [&str; 2],
    #[case] extra: bool,
    #[case] documented: &str,
) {
    let mut krate = Edited::new(0);
    for gate in gates {
        krate.choose("src/routes/admin.rs", gate);
    }
    krate.write();
    let mode = Mode {
        extra,
        first: true,
        ..PLAIN
    };
    let (_, document, _) = build(krate.dir.path(), "target-none", mode);
    let document: serde_json::Value = serde_json::from_str(&document).unwrap();
    let answer = &document["paths"]["/admin"]["get"]["responses"]["200"]["content"];
    assert_eq!(answer["application/json"]["schema"]["type"], documented);
}

/// `#[cfg(test)] mod routes;` in the crate root: no production build has a
/// handler of the folder, so no build documents one, a `not(test)` one
/// included, whether `#[route]` stored them before the `vespera!` ran or not.
/// An edit of the gate is seen though it is in no route file.
#[rstest::rstest]
#[case::plain(false, false)]
#[case::stored(true, false)]
#[case::not_stored_yet(true, true)]
fn a_test_only_route_folder_is_not_documented(#[case] test: bool, #[case] first: bool) {
    let mut krate = Edited::new(0);
    krate.choose("src/routes/users.rs", "#[cfg(not(test))]\n");
    let mode = Mode {
        test,
        first,
        ..PLAIN
    };
    let mut paths = |folder: &str| {
        krate.choose("src/lib.rs", folder);
        krate.write();
        let (router, document, _) = build(krate.dir.path(), "target-kept", mode);
        assert!(router.unwrap().contains("users :: list"));
        let document: serde_json::Value = serde_json::from_str(&document).unwrap();
        document["paths"].as_object().unwrap().len()
    };
    assert_eq!(paths("pub mod routes;"), 3);
    assert_eq!(paths("#[cfg(test)]\npub mod routes;"), 0);
    assert_eq!(paths("pub mod routes;"), 3);
}

/// The test build documents a `not(test)` handler off its file, the alias it
/// returns expanded: an edit of the alias, which no stored entry and no route
/// file shows, is seen.
#[test]
fn the_alias_of_a_handler_the_test_build_leaves_out_is_an_input() {
    let mut krate = Edited::new(0);
    krate.choose("src/routes/admin.rs", "crate::util::Reply");
    let mode = Mode {
        test: true,
        ..PLAIN
    };
    let mut document = |alias: &str| {
        krate.choose("src/util.rs", alias);
        krate.write();
        let kept = build(krate.dir.path(), "target-kept", mode);
        let scratch = build(krate.dir.path(), "target-none", mode);
        assert_eq!(kept.1, scratch.1, "{alias}");
        kept.1
    };
    let before = document("Result<Json<T>, Problem>");
    assert_ne!(document("Json<T>"), before);
}

/// `cargo test` writes the `openapi.json` `cargo build` writes.
#[rstest::rstest]
#[case(1)]
#[case(2)]
fn a_test_build_writes_the_same_document(#[case] seed: u64) {
    compare_test_build(seed, 40);
}

fn compare_test_build(seed: u64, steps: usize) {
    each_state(seed, steps, |root, mode, state| {
        let mut refused = false;
        let mut note = |stored: &mut Stored| refused |= stored.defines_twice();
        let built = build_with(root, "target-built", mode, &mut note);
        let test = !mode.test;
        let tested = build_with(root, "target-tested", Mode { test, ..mode }, &mut note);
        if !refused && built.0.is_ok() && tested.0.is_ok() {
            assert_eq!(built.1, tested.1, "{state}");
        }
    });
}

/// Hands `compare` the crate after each of `steps` edits from `seed`, a build
/// of it and what a failure shows.
fn each_state(seed: u64, steps: usize, compare: impl Fn(&Path, Mode, &str)) {
    let mut krate = Edited::new(seed);
    for step in 0..steps {
        krate.edit();
        krate.write();
        let mode = Mode {
            test: krate.random.one_in(3),
            extra: krate.random.one_in(3),
            first: false,
        };
        let state = format!("seed {seed}, step {step}, {mode:?}{}", krate.sources());
        compare(krate.dir.path(), mode, &state);
    }
}

/// The crate as every place reads first, as a build found it that recorded
/// everything it can trust. Two of its types share a name when `shared`.
fn settled(mode: Mode, shared: bool) -> Edited {
    let mut krate = Edited::new(0);
    if !shared {
        krate.choose("src/models.rs", "/* Out. */");
    }
    for (file, (path, _)) in SOURCES.iter().enumerate() {
        let (path, text) = (krate.dir.path().join(path), krate.text(file));
        if !text.contains("<absent>") {
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }
    }
    build(krate.dir.path(), "target-kept", mode).0.unwrap();
    crate::trust::test_support::backdate_tree(krate.dir.path());
    build(krate.dir.path(), "target-kept", mode).0.unwrap();
    krate
}

const PLAIN: Mode = Mode {
    test: false,
    extra: false,
    first: false,
};

/// The edits of a normal day: the build after one is a hit and serialises
/// nothing but its own header, if anything. It parses no file but, where two
/// types share a name, an edited crate root: the attribute macros have parsed
/// the files their items are in.
#[rstest::rstest]
#[case::a_handler_body("src/routes/users.rs", "todo!()", "let text = \"}\"; todo!()")]
#[case::a_test("src/routes/users.rs", "assert!(true);", "assert!(1 < 2);")]
#[case::a_comment_of_a_route_file("src/routes/users.rs", "use vespera", "// One.\nuse vespera")]
#[case::lines_above_a_type(
    "src/models.rs",
    "use vespera::Schema;",
    "/* a\nb */ use vespera::Schema;"
)]
#[case::a_fn_beside_types("src/models.rs", "fn local(", "fn other() {}\nfn local(")]
#[case::a_fn_no_route_reads("src/util.rs", "{ value }", "{ value + 2 }")]
#[case::the_crate_root("src/lib.rs", "pub mod models;", "pub mod models;\nmod later {}")]
fn an_edit_that_shows_nowhere_is_a_hit_without_a_parse(
    #[case] file: &str,
    #[case] old: &str,
    #[case] new: &str,
    #[values(false, true)] shared: bool,
) {
    let krate = settled(PLAIN, shared);
    let root = krate.dir.path();
    let before = build(root, "target-kept", PLAIN);
    let text = fs::read_to_string(root.join(file)).unwrap();
    assert!(text.contains(old));
    fs::write(root.join(file), text.replacen(old, new, 1)).unwrap();
    let after = build(root, "target-kept", PLAIN);
    let scratch = build(root, "target-none", PLAIN);
    assert_eq!((&after.0, &after.1), (&before.0, &before.1));
    assert_eq!((&after.0, &after.1), (&scratch.0, &scratch.1));
    assert!(is_hit(&after.2), "{}", after.2);
    let parses = format!(" parses={}", u8::from(shared && file == "src/lib.rs"));
    assert!(after.2.ends_with(&parses), "{}", after.2);
}

/// `#[cfg_attr(staging, route(get, path = "/s"))]` under `--cfg staging`, or an
/// attribute macro that writes the `#[route]`: the stored entry says what no
/// file shows.
#[test]
fn what_route_stored_is_an_input_beside_the_files() {
    let krate = settled(PLAIN, true);
    let root = krate.dir.path();
    let moved = |stored: &mut Stored| stored.routes[0].custom_path = Some("/moved".to_owned());
    let before = build(root, "target-kept", PLAIN);
    let kept = build_with(root, "target-kept", PLAIN, moved);
    let scratch = build_with(root, "target-none", PLAIN, moved);
    assert!(scratch.1.contains("/users/moved") && !before.1.contains("/users/moved"));
    assert_eq!((kept.0, kept.1), (scratch.0, scratch.1));
}

/// The same for as long as it takes to visit most pairs of edits.
#[test]
#[ignore = "takes minutes: run it after a change of what the caches are keyed by"]
fn many_incremental_builds_are_the_builds_from_scratch() {
    for seed in 100..140 {
        let (hits, misses) = run(seed, 200);
        eprintln!("seed {seed}: {hits} hits, {misses} misses");
        compare_unstored(seed, 100);
        compare_test_build(seed, 100);
    }
}
