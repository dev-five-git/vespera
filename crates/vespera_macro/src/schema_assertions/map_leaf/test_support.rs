//! What the unit tests of `map_leaf` read a source with: the steps of a derive, taken one
//! at a time for a source text or a scratch file (a unit test's call site declares none).

use std::path::Path;
use std::sync::Arc;

use proc_macro2::LineColumn;

use super::collector_memo::collector_at;
use super::inherited::InheritedName;
use super::site::Place;
use super::use_tree::chain;
use super::{BareNames, DeriveSite, ItemSite, ScopeFacts, UseCollector};
use crate::schema_macro::module_scope::FileLines;

/// The bindings of `src` as one file, read off its text and off a parse of it. What is
/// kept beside them, the lines of its types and modules, is held against the parse too.
pub(super) fn collect(src: &str) -> UseCollector {
    let parsed = syn::parse_str::<syn::File>(src).expect("the source parses");
    let read = read(src).expect("the walk cuts the source");
    assert_eq!(shown(&read), shown(&UseCollector::of(&parsed)), "{src}");
    assert_eq!(lines(src), Some(FileLines::of(&parsed)), "{src}");
    read
}

/// The lines of `src` read off its outline alone.
pub(super) fn lines(src: &str) -> Option<FileLines> {
    FileLines::read(&crate::collector::outline(src)?)
}

/// The collector of `src` read off its outline alone.
pub(super) fn read(src: &str) -> Option<UseCollector> {
    UseCollector::read(&crate::collector::outline(src)?)
}

/// A collector as text. The number of a block is only its name: they count from one here, in
/// the order they are met.
pub(super) fn shown(collector: &UseCollector) -> String {
    let printed = format!("{collector:#?}");
    let mut numbers = Vec::new();
    let mut parts = printed.split("{block ");
    let mut text = vec![parts.next().unwrap_or_default().to_owned()];
    text.extend(parts.map(|part| {
        let (number, rest) = part.split_once('}').expect("a marker");
        let index = numbers.iter().position(|known| *known == number);
        let index = index.unwrap_or_else(|| {
            numbers.push(number);
            numbers.len() - 1
        });
        format!("{{block {}}}{rest}", index + 1)
    }));
    text.concat()
}

impl DeriveSite {
    /// A site known by its name alone (no position).
    pub(super) fn named(name: &str) -> Self {
        Self::at(name, None)
    }

    /// The site of the item `name` whose name stands at `at`.
    pub(super) fn at(name: &str, at: Option<LineColumn>) -> Self {
        Self {
            name: name.to_owned(),
            at,
        }
    }
}

impl UseCollector {
    /// The module scopes the derive `site` is declared in (see [`Self::place_of`]):
    /// `None` when the file does not declare it, `Some` of no scope when it is ambiguous.
    pub(super) fn scopes_of(&self, site: &DeriveSite) -> Option<Vec<Vec<String>>> {
        match self.place_of(site) {
            Place::Unknown => None,
            Place::Ambiguous => Some(Vec::new()),
            Place::In(scope) => Some(chain(scope)),
        }
    }
}

/// The scope chain of the derive `Page`, outermost first.
pub(super) fn page_scopes(collector: &UseCollector) -> Vec<Vec<String>> {
    collector
        .scopes_of(&DeriveSite::named("Page"))
        .expect("the derive is declared")
}

/// The facts the derive `site` of the file at `path` reads.
pub(super) fn facts_at(path: &Path, site: &DeriveSite) -> Arc<ScopeFacts> {
    collector_at(Some(path)).facts_of(site)
}

/// Rewrites `input` as the derive of an item of the file at `path` stores it.
pub(super) fn name_the_files_items(input: &mut syn::DeriveInput, path: &Path) {
    let position = Some(input.ident.span().start());
    ItemSite::of(&input.ident.to_string(), position, path).name_the_files_items(input);
}

/// The file-wide crate aliases of the file at `path` (`None`: no file is known).
pub(super) fn crate_aliases_at(path: Option<&Path>) -> Vec<(String, String)> {
    collector_at(path).crate_aliases(None)
}

/// The bare names a derive of the file at `path` reads: in the module declaring `site`, or
/// in all of the file when that is `None`.
pub(super) fn bare_names_at(path: Option<&Path>, site: Option<&DeriveSite>) -> BareNames {
    let collector = collector_at(path);
    let scopes = site.and_then(|site| collector.scopes_of(site));
    BareNames {
        map: collector.imports_serde_json_map(scopes.as_deref()),
        json_value: collector.imports_json_value(scopes.as_deref()),
    }
}

/// One inherited name per `(name, target)` pair.
pub(in crate::schema_assertions) fn inherited_names_of(
    names: &[(&str, &str)],
) -> Vec<InheritedName> {
    names
        .iter()
        .map(|(name, target)| InheritedName {
            name: (*name).to_owned(),
            module: Vec::new(),
            import: format!("{target} as {name}"),
            target: (*target).to_owned(),
            gated: false,
            pair: false,
            decider: false,
        })
        .collect()
}
