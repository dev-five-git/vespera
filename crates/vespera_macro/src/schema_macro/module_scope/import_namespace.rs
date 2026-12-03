//! Which of a name's `use` imports a namespace uses (R72-SM4-L1): one module
//! may import `Status` as a struct from one module and as a fn from another,
//! and each path must answer the namespace it is used in.

use super::{ModuleScope, Namespace, module_scope};

impl ModuleScope {
    /// The import of `name` that `ns` resolves to. A name imported more than
    /// once goes to the import whose target module defines `name` in `ns`
    /// (`use crate::types::Status;` a struct beside `use crate::defaults::Status;`
    /// a fn). When no import's target defines it there, or the targets cannot be
    /// read (an external crate, a file that does not resolve), the last import
    /// of the name is kept: the choice made before namespaces were told apart.
    pub(in crate::schema_macro) fn import_in(
        &self,
        name: &str,
        ns: Namespace,
    ) -> Option<&Vec<String>> {
        match self.imports.get(name)?.as_slice() {
            [only] => Some(only),
            paths => paths
                .iter()
                .rev()
                .find(|path| target_defines(path, ns))
                .or_else(|| paths.last()),
        }
    }
}

/// Whether the item `path` names (`crate::types::Status`) is defined in `ns`
/// by its own module. `false` when that module cannot be read.
fn target_defines(path: &[String], ns: Namespace) -> bool {
    path.split_last()
        .and_then(|(name, module)| Some(module_scope(module)?.defines(name, ns)))
        .unwrap_or(false)
}
