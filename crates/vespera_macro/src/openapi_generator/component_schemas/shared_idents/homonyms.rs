//! Documented names an undocumented type goes by too.
//!
//! The type conversion looks a path up by its last segment, which finds the type
//! the path means as long as the documented one is alone in having that name. A
//! handler returning `Json<Page>` after `use shared::Page;` (another crate's), or
//! `Json<db::User>` (a type without a schema), was documented with the fields of
//! the crate's documented `Page` or `User`.
//!
//! Such a name is looked for where a use takes its types from: the imports and
//! `type` aliases of the route files and of the files of the documented types, the
//! types the route files declare, the paths the stored signatures, `responses`
//! types and definitions write, those in the text of a file with a handler nothing is
//! stored of, and every name of the `type` aliases they use (`aliases`). Each path is
//! followed through the imports of the modules it names. A name found here is only
//! resolved with more care (`SharedIdents::meaning`): one found for nothing changes
//! nothing, one missed keeps the lookup by name. Missed is what a glob import (`use
//! shared::*;`) or a macro brings in.

use crate::gather::Gather as _;
use std::cell::OnceCell;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::ops::Range;
use std::path::Path;
use std::sync::Arc;

use super::aliases::Aliases;
use super::{declared_ident, is_foreign_root, source_file};
use crate::collector::{FileScope, Import};
use crate::metadata::StructMetadata;
use crate::openapi_generator::component_schemas::request_types::{Words, is_word};
use crate::openapi_generator::component_schemas::rust_scope::CratePaths;
use crate::route_impl::StoredRouteInfo;
use crate::schema_macro::file_cache::get_file_content;
use crate::schema_macro::module_scope::{file_module, inline_chain_in, module_scope};

/// Where the handlers of a crate are written.
pub(super) struct Written<'a> {
    /// The files of all of them.
    route_files: &'a BTreeSet<&'a Path>,
    pub(super) routes: &'a [StoredRouteInfo],
    /// The files with a handler none of `routes` stands for, and their texts: it is
    /// documented off its file.
    pub(super) off_file: Vec<(&'a Path, Arc<String>)>,
}

impl<'a> Written<'a> {
    /// `scopes`: the `route_files` among others.
    pub(super) fn of(
        scopes: &[Scope<'a>],
        route_files: &'a BTreeSet<&'a Path>,
        routes: &'a [StoredRouteInfo],
    ) -> Self {
        let stored = routes.iter().filter(|route| !route.own_test_only);
        let stored: HashSet<(&str, &str)> = stored
            .filter_map(|route| {
                let name = route.fn_name.trim_start_matches("r#");
                Some((route.file_path.as_deref()?, name))
            })
            .collect();
        let unstored = scopes.iter().filter(|scope| {
            // A stored file is called as the entries call it.
            let file = scope.file.to_str().unwrap_or_default();
            route_files.contains(scope.file)
                && (scope.names.handlers()).any(|handler| !stored.contains(&(file, handler)))
        });
        Self {
            route_files,
            routes,
            off_file: unstored
                .filter_map(|scope| Some((scope.file, get_file_content(scope.file)?)))
                .into_list(),
        }
    }
}

/// The names of `structs` undocumented types go by too, sorted, each with the
/// documented type of that name. `idents` holds each Rust ident with the index of
/// a type declared with it; `scopes` are the files the handlers are `written` in,
/// those of the documented types and those of the `aliases`.
pub(super) fn homonyms<'a>(
    structs: &[&'a StructMetadata],
    idents: HashMap<&'a str, usize>,
    scopes: &[Scope<'_>],
    written: &Written<'_>,
    aliases: &Aliases,
) -> Vec<(&'a str, &'a StructMetadata)> {
    let mut names = idents;
    // The schema name of a renamed type is looked up like an ident.
    for (index, meta) in structs.iter().enumerate() {
        if meta.rust_ident.is_some() {
            names.entry(&meta.name).or_insert(index);
        }
    }
    let mut finder = Finder {
        structs,
        names,
        crate_paths: CratePaths::default(),
        followed: HashMap::new(),
        found: BTreeMap::new(),
    };
    for scope in scopes {
        for import in scope.imports() {
            if import.path.is_empty() {
                // A `type` alias: the resolution follows it.
                finder.note(&import.name);
            } else {
                finder.check(&import.name, &import.path, scope, &import.chain);
            }
        }
        // A handler names the types its own file declares.
        if written.route_files.contains(scope.file) {
            finder.check_declared(scope);
        }
    }
    let scopes: HashMap<&Path, &Scope<'_>> =
        scopes.iter().map(|scope| (scope.file, scope)).collect();
    for (file, content) in &written.off_file {
        finder.check_written(content, scopes[file], &[]);
    }
    for route in written.routes {
        let file = route.file_path.as_deref().map(Path::new);
        let Some(scope) = file.and_then(|file| scopes.get(file)) else {
            continue;
        };
        finder.check_written(&route.fn_sig_str, scope, &[]);
        for (_, ty) in route.typed_responses.iter().flatten() {
            finder.check_written(ty, scope, &[]);
        }
    }
    for meta in structs {
        // Few definitions write a path.
        if next_path(&meta.definition, 0).is_some()
            && let Some(scope) = source_file(meta).and_then(|file| scopes.get(Path::new(file)))
        {
            let chain = line_of(meta).and_then(|line| scope.modules_at(line));
            finder.check_written(&meta.definition, scope, &chain.unwrap_or_default());
        }
    }
    // An alias a glob brings in is in no import of the file that names it.
    for name in aliases.names.keys() {
        finder.note(name);
    }
    for alias in &aliases.declared {
        if let Some(scope) = scopes.get(alias.file.as_path()) {
            for text in &alias.texts {
                finder.check_names(text, scope, &alias.chain);
            }
        }
    }
    let found = finder.found.into_iter();
    found
        .map(|(name, index)| (name, structs[index]))
        .into_list()
}

/// The line of a struct's source identity (`file::Ident@line:column`).
fn line_of(meta: &StructMetadata) -> Option<usize> {
    let (_, position) = meta.source_identity.as_deref()?.rsplit_once('@')?;
    position.split_once(':')?.0.parse().ok()
}

/// What the paths written in one file start at.
pub(super) struct Scope<'a> {
    pub(super) file: &'a Path,
    pub(super) names: FileScope,
    module: OnceCell<Option<Vec<String>>>,
}

impl<'a> Scope<'a> {
    /// `None` for a file that cannot be read.
    pub(super) fn of(file: &'a Path) -> Option<Self> {
        Some(Self {
            file,
            names: FileScope::of(file)?,
            module: OnceCell::new(),
        })
    }

    /// What the `use` items and `type` aliases of the file bind.
    pub(super) fn imports(&self) -> &[Import] {
        self.names.imports()
    }

    /// The inline modules whose braces hold `line` of the file, outermost first;
    /// `None` when it cannot be parsed.
    fn modules_at(&self, line: usize) -> Option<Vec<String>> {
        let walked = self.names.modules_at(line);
        walked.or_else(|| inline_chain_in(self.file, line))
    }

    /// The module the file is; `None` without a crate layout.
    pub(super) fn module(&self) -> Option<&Vec<String>> {
        let module = self.module.get_or_init(|| file_module(self.file));
        module.as_ref()
    }

    /// `path`, written in the inline module `chain` of the file, from the crate
    /// root, or as it is when it is another crate's. `None` without a crate
    /// layout.
    pub(super) fn absolute(&self, path: &[String], chain: &[String]) -> Option<Vec<String>> {
        let mut path = path.to_vec();
        // An import the first segment names stands for it; `use api::dto; use
        // crate::api;` takes a step for each.
        for _ in self.imports() {
            let mut imports = self.imports().iter();
            let import = imports.find(|import| import.name == path[0] && import.chain == chain);
            let named = |import: &&Import| import.path.first().is_some_and(|root| *root != path[0]);
            let Some(import) = import.filter(named) else {
                break;
            };
            drop(path.splice(..1, import.path.iter().cloned()));
        }
        if path[0] == "crate" || is_foreign_root(&path[0]) {
            return Some(path);
        }
        let mut module: Vec<String> = self.module()?.iter().chain(chain).cloned().into_list();
        for segment in path {
            match segment.as_str() {
                "self" => {}
                "super" => {
                    module.pop();
                }
                _ => module.push(segment),
            }
        }
        Some(module)
    }
}

struct Finder<'a, 's> {
    structs: &'s [&'a StructMetadata],
    /// The type the lookup by name finds for each name, by its index.
    names: HashMap<&'a str, usize>,
    crate_paths: CratePaths<'a>,
    /// Whether a path leads to another type than the one of that index.
    followed: HashMap<(usize, Vec<String>), bool>,
    found: BTreeMap<&'a str, usize>,
}

impl Finder<'_, '_> {
    /// Notes `name`, when a type is documented under it.
    fn note(&mut self, name: &str) {
        if let Some((&name, &index)) = self.names.get_key_value(name) {
            self.found.insert(name, index);
        }
    }

    /// Notes the documented `name` when `path`, which the inline module `chain`
    /// of a file writes for it, leads to another type.
    fn check(&mut self, name: &str, path: &[String], scope: &Scope<'_>, chain: &[String]) {
        let Some((&name, &index)) = self.names.get_key_value(name) else {
            return;
        };
        let meta = self.structs[index];
        let identity = meta.source_identity.as_deref();
        let place = identity.and_then(|identity| self.crate_paths.of(identity));
        // A type whose place is not known (an editor's expansion) tells nothing.
        let Some(((modules, _), path)) = place.zip(scope.absolute(path, chain)) else {
            return;
        };
        let documented: Vec<&str> = std::iter::once("crate")
            .chain(modules.iter().map(String::as_str))
            .chain([declared_ident(meta)])
            .into_list();
        if path == documented || self.found.contains_key(name) {
            return;
        }
        let followed = self.followed.entry((index, path));
        if *followed.or_insert_with_key(|(_, path)| leads_elsewhere(path, &documented)) {
            self.found.insert(name, index);
        }
    }

    /// [`Self::check`] of the types the file of `scope` declares outside its
    /// inline modules. Most are the documented type of their name, which its own
    /// place in the file tells.
    fn check_declared(&mut self, scope: &Scope<'_>) {
        for name in scope.names.types() {
            let Some(&index) = self.names.get(name.as_str()) else {
                continue;
            };
            let meta = self.structs[index];
            let itself = source_file(meta).is_some_and(|file| Path::new(file) == scope.file)
                && line_of(meta)
                    .and_then(|line| scope.modules_at(line))
                    .is_some_and(|chain| chain.is_empty());
            if !itself {
                self.check(name, &["self".to_string(), name.clone()], scope, &[]);
            }
        }
    }

    /// [`Self::check`] of every name `text` writes, alone or at the end of a path.
    fn check_names(&mut self, text: &str, scope: &Scope<'_>, chain: &[String]) {
        for name in Words(text) {
            if self.names.contains_key(name) {
                self.check(name, &["self".to_owned(), name.to_owned()], scope, chain);
            }
        }
        self.check_written(text, scope, chain);
    }

    /// [`Self::check`] of every path `text` writes.
    fn check_written(&mut self, text: &str, scope: &Scope<'_>, chain: &[String]) {
        let mut at = 0;
        while let Some((segments, written)) = next_path(text, at) {
            at = written.end;
            if let Some(name) = segments.last()
                && self.names.contains_key(*name)
            {
                let path: Vec<String> = segments.iter().map(ToString::to_string).into_list();
                self.check(name, &path, scope, chain);
            }
        }
    }
}

/// Whether `path` leads to another type than the one at `documented`: out of the
/// crate, or to an item of a module that is not that type. A name its module has
/// from a glob or a macro is taken for the documented one.
fn leads_elsewhere(path: &[String], documented: &[&str]) -> bool {
    let mut path = path.to_vec();
    let mut seen = HashSet::new();
    // Two `use`s naming each other end at the path seen twice.
    while path != documented && seen.insert(path.clone()) {
        if path.first().is_some_and(|root| is_foreign_root(root)) {
            return true;
        }
        let owned = path.split_last();
        let Some(named) = owned.and_then(|(name, owner)| module_scope(owner)?.type_path(name))
        else {
            return false;
        };
        // The module declares it itself.
        if named == path {
            return true;
        }
        path = named;
    }
    false
}

/// The next path of two or more segments `text` writes from byte `at` on (`a ::
/// b :: C`, with or without the spaces), and where. A path starting with `::` has
/// an empty first segment.
pub fn next_path(text: &str, mut at: usize) -> Option<(Vec<&str>, Range<usize>)> {
    let bytes = text.as_bytes();
    loop {
        let colon = at + text[at..].find("::")?;
        let before = text[..colon].trim_end();
        let start = before
            .bytes()
            .rev()
            .take_while(|byte| is_word(*byte))
            .count();
        let start = before.len() - start;
        let mut segments = vec![&before[start..]];
        at = colon;
        while text[at..].starts_with("::") {
            let mut name = at + 2;
            while bytes.get(name).is_some_and(u8::is_ascii_whitespace) {
                name += 1;
            }
            let length = bytes[name..]
                .iter()
                .take_while(|byte| is_word(**byte))
                .count();
            if length == 0 {
                break;
            }
            segments.push(&text[name..name + length]);
            at = name + length;
            while bytes.get(at).is_some_and(u8::is_ascii_whitespace) {
                at += 1;
            }
        }
        if segments.len() > 1 {
            return Some((segments, start..at));
        }
        at = colon + 2;
    }
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;

    /// Every path a text writes, however it is spaced; a single `:` and a turbofish
    /// are none, and an empty first segment is a leading `::`.
    #[rstest]
    #[case::spaced("fn f (a : m :: A) -> Json < b :: c :: D >", &["m|A", "b|c|D"])]
    #[case::joined("Json<m::A<n::B>>", &["m|A", "n|B"])]
    #[case::leading("a : :: k :: A", &["|k|A"])]
    #[case::leading_after_a_bracket("Json < :: k :: A >", &["|k|A"])]
    #[case::raw("r#type :: A", &["type|A"])]
    #[case::none("struct A { a : u8 , b : :: }", &[])]
    #[case::turbofish("Vec :: < A > :: new", &["|new"])]
    #[case::at_the_end("a ::", &[])]
    fn paths_of_a_text(#[case] text: &str, #[case] expected: &[&str]) {
        let mut found = Vec::new();
        let mut at = 0;
        while let Some((segments, written)) = next_path(text, at) {
            assert!(written.end > at);
            assert!(text[written.clone()].starts_with(segments[0]));
            at = written.end;
            found.push(segments.join("|"));
        }
        assert_eq!(found, expected);
    }
}
