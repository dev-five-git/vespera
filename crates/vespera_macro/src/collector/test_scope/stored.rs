//! What the source identities of the stored types say, without where they say
//! it.
//!
//! An identity ends in the line and the column of the type's name. The document
//! reads two things off that position: the inline modules around the type (a
//! module-qualified reference resolves through them) and whether only a
//! `cfg(test)` build has it. An edit above a type moves it and changes neither,
//! so the storage key holds these two and not the position: with the position in
//! it, one more line in a handler was a miss of the whole route cache.

use crate::gather::Gather as _;
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::path::Path;
use std::sync::Arc;

use super::{GatedItems, Position, TestScope, gated_items, parse_identity};
use crate::collector::{file_facts, item_scan::Place};
use crate::metadata::StructMetadata;
use crate::schema_macro::file_cache;

/// The stored types of one expansion, each of their files asked once.
pub(super) struct StoredTypes<'a> {
    scope: TestScope,
    /// By file, as the identities write it.
    files: HashMap<&'a str, StoredFile>,
}

struct StoredFile {
    /// Whether the file itself is in `cfg(test)` builds alone.
    test_only: bool,
    facts: Option<Arc<file_facts::FileFacts>>,
    /// The test-only items of a parse, for a type the walk does not place.
    gated: Option<Arc<GatedItems>>,
}

impl StoredFile {
    /// Where the type `ident` at `position` sits, as far as the walk over
    /// `file` tells, and whether it is test-only.
    fn at(&mut self, file: &str, ident: &str, position: Position) -> (Option<Place>, bool) {
        let place = self
            .facts
            .as_ref()
            .and_then(|facts| facts.places.as_ref()?.at(position));
        let test_only = self.test_only
            || place.as_ref().map_or_else(
                || {
                    let gated = || gated_items(Path::new(file));
                    let gated = self.gated.get_or_insert_with(gated);
                    gated.contains(ident, position)
                },
                |place| place.test_only,
            );
        (place, test_only)
    }
}

impl<'a> StoredTypes<'a> {
    pub(super) fn of(scope: TestScope) -> Self {
        Self {
            scope,
            files: HashMap::new(),
        }
    }

    fn file(&mut self, file: &'a str) -> &mut StoredFile {
        let scope = &mut self.scope;
        self.files.entry(file).or_insert_with(|| {
            let path = Path::new(file);
            StoredFile {
                test_only: scope.file_test_only(path),
                facts: file_facts::of(path),
                gated: None,
            }
        })
    }

    /// Whether the type with `identity` is test-only (its file or the item
    /// itself).
    pub(super) fn test_only(&mut self, identity: &'a str) -> bool {
        parse_identity(identity)
            .is_some_and(|(file, ident, position)| self.file(file).at(file, ident, position).1)
    }

    /// Feeds `hasher` what the document can read off the position of
    /// `identity`. Where the walk cannot say (a type in a fn body, a file only
    /// the parser can read), that is the position itself and the text it is a
    /// position in.
    fn feed(&mut self, identity: &'a str, hasher: &mut impl Hasher) {
        let Some((file, ident, position)) = parse_identity(identity) else {
            identity.hash(hasher);
            return;
        };
        let (place, test_only) = self.file(file).at(file, ident, position);
        test_only.hash(hasher);
        if let Some(place) = place {
            Some(place.modules).hash(hasher);
        } else {
            (None::<Vec<String>>, position).hash(hasher);
            file_cache::content_hash(Path::new(file)).hash(hasher);
        }
    }
}

/// Hash of what the document reads off the position of each stored type and of
/// the test-only verdict of each stored route file's declarer chain. Both come
/// from files outside the route folder too (`src/lib.rs`, `src/routes.rs`, a
/// type's own file), which the route-file fingerprints never cover, so the route
/// cache folds this in: gating `mod fixtures;` on `cfg(test)` must invalidate
/// every build variant's cache, not only the one whose storage changed.
pub fn verdict_hash(
    schemas: &HashMap<String, StructMetadata>,
    routes: &[crate::route_impl::StoredRouteInfo],
) -> u64 {
    let mut types = StoredTypes::of(TestScope::current());
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    // By key, so that the types of one identity up to its position (`User` in
    // `mod a` and in `mod b` of one file) keep apart.
    let mut keys: Vec<&String> = schemas.keys().into_list();
    keys.sort_unstable();
    for key in keys {
        if let Some(identity) = schemas[key].source_identity.as_deref() {
            key.hash(&mut hasher);
            types.feed(identity, &mut hasher);
        }
    }
    let mut files: Vec<&str> = routes
        .iter()
        .filter_map(|route| route.file_path.as_deref())
        .into_list();
    files.sort_unstable();
    files.dedup();
    for file in files {
        (file, types.file(file).test_only).hash(&mut hasher);
    }
    hasher.finish()
}

#[cfg(test)]
mod tests;
