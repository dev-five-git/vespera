//! The structs a `Path<Struct>` check may look up in a handler's file, read
//! once per content version.
//!
//! Every `#[route]` handler with a `Path<Struct>` extractor looked its struct
//! up in a fresh parse of its file. The answers of [`super::struct_in_module`]
//! for every module and name are plain data, so they are computed from one
//! parse and kept while the file is unchanged (`file_cache::derived`): the
//! token string of the one struct a name resolves to, re-parsed per lookup
//! (a `syn` value cannot outlive the invocation that parsed it).

use crate::gather::Gather as _;
use std::collections::HashMap;
use std::path::Path;

use crate::schema_macro::field_attrs::field_cfgs;
use crate::schema_macro::file_cache;

/// Inline module path (unraw'd names, `[]` = the file's top level) -> struct
/// name (unraw'd) -> the token string of the one ungated struct of that name,
/// `None` when the name is ambiguous or gated there. A module path missing
/// from the map is not reachable (no such inline module, or two of a name on
/// the way).
#[derive(Default)]
struct StructIndex(HashMap<Vec<String>, HashMap<String, Option<String>>>);

/// [`super::struct_in_module`] of `file`'s items, from its cached index;
/// `None` when the file cannot be read or parsed, or never spells
/// `deny_unknown_fields`: no struct of it can fail the check then
/// (`struct_mismatch`), and none is parsed.
pub(super) fn struct_in_file(file: &Path, scope: &str, name: &str) -> Option<syn::ItemStruct> {
    let index = file_cache::derived(file, |content| {
        let mut index = StructIndex::default();
        if content.contains("deny_unknown_fields")
            && let Some(ast) = file_cache::parse_content_shallow(content)
        {
            collect(&ast.items, &mut Vec::new(), &mut index);
        }
        index
    })?;
    let module: Vec<String> = scope
        .split("::")
        .filter(|segment| !segment.is_empty())
        .map(str::to_owned)
        .into_list();
    let found = index
        .0
        .get(&module)?
        .get(name.trim_start_matches("r#"))?
        .as_deref()?;
    syn::parse_str(found).ok()
}

/// Index the structs of `items` (the module `module`) and of every inline
/// module below it whose name is unique at its level.
fn collect(items: &[syn::Item], module: &mut Vec<String>, index: &mut StructIndex) {
    let mut structs: HashMap<String, Option<String>> = HashMap::new();
    let mut modules: HashMap<String, Option<&[syn::Item]>> = HashMap::new();
    for item in items {
        match item {
            syn::Item::Struct(item) => {
                let name = syn::ext::IdentExt::unraw(&item.ident).to_string();
                structs
                    .entry(name)
                    // A second struct of the name: ambiguous.
                    .and_modify(|found| *found = None)
                    .or_insert_with(|| {
                        // A gated struct is not checked (see `struct_in_module`).
                        field_cfgs(&item.attrs)
                            .is_empty()
                            .then(|| quote::quote!(#item).to_string())
                    });
            }
            syn::Item::Mod(syn::ItemMod {
                ident,
                content: Some((_, inner)),
                ..
            }) => {
                modules
                    .entry(syn::ext::IdentExt::unraw(ident).to_string())
                    // A second inline module of the name: neither is read.
                    .and_modify(|found| *found = None)
                    .or_insert(Some(inner.as_slice()));
            }
            _ => {}
        }
    }
    index.0.insert(module.clone(), structs);
    for (name, inner) in modules {
        if let Some(inner) = inner {
            module.push(name);
            collect(inner, module, index);
            module.pop();
        }
    }
}
