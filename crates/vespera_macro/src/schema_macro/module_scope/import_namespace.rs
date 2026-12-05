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
        let paths = self.imports.get(name)?;
        paths.get(self.import_index_in(name, ns)?)
    }

    /// The position, among the imports of `name`, of the import `ns` resolves
    /// to (see [`Self::import_in`]); its read scope sits at the same index.
    pub(super) fn import_index_in(&self, name: &str, ns: Namespace) -> Option<usize> {
        let paths = self.imports.get(name)?;
        match paths.as_slice() {
            [_] => Some(0),
            _ => paths
                .iter()
                .rposition(|path| target_defines(path, ns) == Some(true))
                .or_else(|| paths.len().checked_sub(1)),
        }
    }
}

/// Whether the item `path` names (`crate::types::Status`) is defined in `ns`
/// by its own module; `None` when that module cannot be read.
pub(super) fn target_defines(path: &[String], ns: Namespace) -> Option<bool> {
    let (name, module) = path.split_last()?;
    Some(module_scope(module)?.defines(name, ns))
}
