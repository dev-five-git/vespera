//! One schema several modules declare alike.
//!
//! Two route files that each write `struct ListQuery { page: Option<u32> }` for
//! themselves declare one component. The storage keeps the last of them, and
//! `schema_impl::variants` knows them all: a use of another one, followed to the module
//! that declares it, ends at a type the storage does not have, which would make it one
//! nobody documents.

use std::collections::HashMap;

use super::{SharedIdents, declared_ident, registered, tree_module};
use crate::gather::Gather as _;
use crate::metadata::StructMetadata;

impl SharedIdents {
    /// Fills in [`Self::alike`] with the types declared like one of the documented
    /// `structs`. An equal text is not enough: the names it writes must mean the same
    /// types in both modules, where `self` resolves them.
    pub(super) fn find_alike(&mut self, structs: &[&StructMetadata]) {
        let documented: HashMap<&str, &StructMetadata> = structs
            .iter()
            .map(|meta| (meta.name.as_str(), *meta))
            .collect();
        let mut pairs = Vec::new();
        for item in crate::schema_impl::variants::all() {
            let stored = documented.get(item.name.as_str()).copied();
            let stored = stored.filter(|stored| stored.source_identity != item.source_identity);
            let module = item.source_identity.as_deref().and_then(tree_module);
            // The name of any other type is looked up by itself, wherever it is written.
            if let (Some(stored), Some(mut path)) = (stored, module)
                && let Some((registered, _)) = registered(stored)
                && self.paths.contains_key(&registered)
            {
                path.push(declared_ident(&item).to_string());
                let registered = registered.split("::").map(str::to_string).into_list();
                self.alike.insert(path.join("::"), registered);
                pairs.push((path.join("::"), item, stored));
            }
        }
        // Types naming each other are alike together or not at all: all are taken for
        // alike until one of them reads otherwise.
        loop {
            let mut apart = Vec::new();
            pairs.retain(|(path, item, stored)| {
                let alike = self.as_resolved(item) == self.as_resolved(stored);
                if !alike {
                    let documented = self.alike[path].join("::");
                    let schema = &stored.name;
                    self.apart
                        .push(format!("`{path}` (`{documented}` is `{schema}`)"));
                    apart.push(path.clone());
                }
                alike
            });
            self.alike.retain(|path, _| !apart.contains(path));
            if apart.is_empty() {
                return;
            }
        }
    }

    /// The warning for the types written like a documented one that names other types; `None`
    /// when there is no such type.
    pub(super) fn apart_warning(&self) -> Option<String> {
        (!self.apart.is_empty()).then(|| {
            format!(
                "warning: vespera: two types share a schema name and are written alike, but name \
                 different types: {}. The OpenAPI document describes the one in parentheses; \
                 wherever the other is used it is any value (`{{}}`). Give one of them a name \
                 of its own: `#[schema(name = ..)]`.",
                self.apart.join(", ")
            )
        })
    }

    /// The definition of `meta` with the names it writes resolved, and why one of them
    /// is refused.
    fn as_resolved(&self, meta: &StructMetadata) -> (String, Option<String>) {
        let (definition, refused) = self.resolve_definition(meta);
        let definition = definition.unwrap_or_else(|| meta.definition.clone());
        (definition, refused.map(|error| error.to_string()))
    }
}
