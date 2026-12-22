//! What a name written in a `#[garde(..)]` rule means in its source module:
//! the crate-wide path a path re-roots to, whether an identifier pattern is a
//! constant of the module or a binding, and the imports of the source module
//! a rule needs around it where the macro cannot tell.

use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;

use proc_macro2::TokenStream;
use quote::quote;
use syn::ext::IdentExt;

use super::super::module_scope::{
    ModuleScope, Namespace, Resolved, ValueKind, module_scope, resolve_name, resolve_value_name,
    segment_ident,
};
use super::super::transformation::glob_supplied;
use crate::parser::strip_raw_prefix_owned;

/// A re-rooted path the DTO's module must be able to read: `written` is the
/// source's spelling, `item` the crate-wide path of the item named in `ns` (the
/// enum, for a variant: a variant is readable where its enum is).
pub(super) struct Check {
    pub written: String,
    pub item: Vec<String>,
    pub ns: Namespace,
}

/// What an item is to an identifier pattern of its name.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    /// A constant, a unit struct or a variant: the pattern is that item.
    Constant,
    /// A tuple struct: a value of its name is its constructor.
    Constructor,
    /// A function, a static, a type or a module: the pattern is a binding.
    Other,
    /// An item of another crate, or of a module that cannot be read.
    Unknown,
}

/// What an identifier pattern is in the source module.
#[derive(Clone)]
enum Reading {
    /// The constant, unit struct or variant at this path.
    Item(Rc<[String]>),
    /// An item the module imports whose kind cannot be read: the import is
    /// repeated around the rule, where rustc reads the pattern itself.
    Import(Rc<[String]>),
    /// A name the crate does not name, in a module with glob imports that
    /// cannot be read: they are repeated around the rule.
    Globs,
    /// A binding.
    Binding,
}

/// A glob import of the source module whose names cannot be listed, as the
/// DTO's module names it, with the `#[cfg(..)]`s it is written under.
#[derive(PartialEq, Eq)]
struct OpaqueGlob {
    path: Vec<String>,
    cfgs: Vec<String>,
}

/// The glob imports of the source module: the ones of the crate (an enum's
/// variants, a module's names) and the ones that cannot be read.
#[derive(Default)]
struct Globs {
    of_crate: Vec<Vec<String>>,
    opaque: Vec<OpaqueGlob>,
}

impl Globs {
    /// The glob imports that cannot be read among the ones `importer` reads
    /// names through by `glob` (written under `cfgs`): `glob` itself when it
    /// is another crate's, an enum another crate defines that the crate
    /// re-exports (`pub use std::cmp::Ordering;`) by that crate's path, and
    /// the same for every glob import a glob-imported module re-exports to
    /// `importer` (a crate prelude that globs another crate's). `seen` ends a
    /// cycle of glob imports. One glob written twice is imported once.
    fn read(
        &mut self,
        glob: &[String],
        cfgs: Vec<String>,
        importer: &[String],
        seen: &mut Vec<Vec<String>>,
    ) {
        let module = module_scope(glob).filter(|_| !is_external(glob));
        let path = match enum_at(glob, &mut Vec::new()) {
            EnumAt::External(path) if module.is_none() => path,
            _ => Vec::new(),
        };
        if let Some(module) = module.filter(|_| !seen.iter().any(|known| known == glob)) {
            seen.push(glob.to_vec());
            for (inner, inner_cfgs) in module.globs_readable_from(importer) {
                let cfgs = cfgs.iter().chain(inner_cfgs).cloned().collect();
                self.read(inner, cfgs, importer, seen);
            }
        }
        let opaque = OpaqueGlob { path, cfgs };
        if !opaque.path.is_empty() && !self.opaque.contains(&opaque) {
            self.opaque.push(opaque);
        }
    }
}

/// The names of one source module, each looked up once per walked rule list.
pub(super) struct Resolver {
    module: Vec<String>,
    scope: Option<Arc<ModuleScope>>,
    /// A path per namespace (`true`: a value): where it re-roots to, and
    /// whether that is a guess (the one external glob import of the module).
    memo: HashMap<(bool, String), Option<Rerooted>>,
    patterns: HashMap<String, Reading>,
    globs: Option<Rc<Globs>>,
    /// The re-rooted paths, in the order they were first met.
    pub checks: Vec<Check>,
    /// The names imported around the expression being walked.
    imports: Vec<(String, Rc<[String]>)>,
    /// The expression being walked reads a name through the glob imports of
    /// the module that cannot be read.
    needs_globs: bool,
}

impl Resolver {
    pub fn new(module: &[String]) -> Self {
        Self {
            module: module.to_vec(),
            scope: module_scope(module),
            memo: HashMap::new(),
            patterns: HashMap::new(),
            globs: None,
            checks: Vec::new(),
            imports: Vec::new(),
            needs_globs: false,
        }
    }

    /// `path` resolved in the source module (its last segment in `ns`), when
    /// the module knows it; its generic arguments stay on their segments.
    /// Whether it was re-rooted.
    pub fn reroot(&mut self, path: &mut syn::Path, ns: Namespace) -> bool {
        if path.leading_colon.is_some() {
            return false;
        }
        let rerooted = self
            .lookup(ns, &segments_of(path))
            .and_then(|(resolved, _)| with_arguments(&resolved, path));
        rerooted.is_some_and(|rerooted| {
            *path = rerooted;
            true
        })
    }

    /// `path` (no `crate` / `self` / `super` root) under a glob import of a
    /// block, which may name its head: the path stays as written, and what
    /// the source module names by that head is imported around the rule, where
    /// the block's glob shadows it as it does in the source module.
    pub fn keep(&mut self, path: &syn::Path, ns: Namespace) {
        let segments = segments_of(path);
        match self.lookup(ns, &segments) {
            Some((resolved, false)) => {
                // The written segments after the head end the resolved path.
                let head = resolved.len().saturating_sub(segments.len() - 1).max(1);
                self.import(&segments[0], resolved[..head].into());
            }
            _ => self.read_globs(),
        }
    }

    /// The path `ident` names as a value (a constant, a function).
    pub fn value(&mut self, ident: &syn::Ident) -> Option<syn::Path> {
        let (resolved, _) = self.lookup(Namespace::Value, &[ident.unraw().to_string()])?;
        Some(path_of(&resolved))
    }

    /// The constant, unit struct or variant the identifier pattern `ident`
    /// names; `None` when it is a binding, or when rustc reads it itself
    /// through what is imported around the rule: an imported item whose kind
    /// cannot be read, a name only a glob import that cannot be read can make
    /// an item, and any item under a block's glob import (`shadowed`).
    pub fn pattern(&mut self, ident: &syn::Ident, shadowed: bool) -> Option<syn::Path> {
        let name = ident.unraw().to_string();
        let reading = if let Some(reading) = self.patterns.get(&name) {
            reading.clone()
        } else {
            let reading = self.read_pattern(&name);
            self.patterns.insert(name.clone(), reading.clone());
            reading
        };
        match reading {
            Reading::Item(path) if !shadowed => return Some(path_of(&path)),
            Reading::Item(path) | Reading::Import(path) => self.import(&name, path),
            Reading::Globs => self.read_globs(),
            Reading::Binding if shadowed => self.read_globs(),
            Reading::Binding => {}
        }
        None
    }

    /// The path of `ident` when the module names it as a value and not as a
    /// type: a generic argument `MAX` parses as a type.
    pub fn const_argument(&mut self, ident: &syn::Ident) -> Option<syn::Path> {
        let name = [ident.unraw().to_string()];
        if self.explicit(&name, Namespace::Type).is_some() {
            return None;
        }
        self.explicit(&name, Namespace::Value)?;
        self.value(ident)
    }

    /// The imports the walked expression needs around it (`None`: none), for
    /// the names rustc has to read itself: `use path as name;` for each name
    /// kept as written, then the glob imports of the module that cannot be
    /// read, under their `#[cfg(..)]`s. In one block an import by name shadows
    /// a glob import, as in the source module.
    pub fn take_imports(&mut self) -> Option<TokenStream> {
        let imports = std::mem::take(&mut self.imports);
        let globs = std::mem::take(&mut self.needs_globs).then(|| self.globs());
        if imports.is_empty() && globs.is_none() {
            return None;
        }
        let imports = imports.iter().map(|(name, path)| {
            let (name, path) = (segment_ident(name), path_of(path));
            quote!(#[allow(unused_imports)] use #path as #name;)
        });
        let globs = globs.iter().flat_map(|globs| &globs.opaque).map(|glob| {
            let cfgs = glob.cfgs.iter().filter_map(|cfg| cfg.parse().ok());
            let cfgs: Vec<TokenStream> = cfgs.collect();
            let path = path_of(&glob.path);
            quote!(#(#cfgs)* #[allow(unused_imports)] use #path::*;)
        });
        Some(quote!(#(#imports)* #(#globs)*))
    }

    /// `name` is imported around the walked expression as `path`.
    fn import(&mut self, name: &str, path: Rc<[String]>) {
        let known = |(known, at): &(String, Rc<[String]>)| known == name && *at == path;
        if !self.imports.iter().any(known) {
            self.imports.push((name.to_string(), path));
        }
    }

    /// The walked expression reads a name the module's glob imports that
    /// cannot be read may supply.
    fn read_globs(&mut self) {
        self.needs_globs |= !self.globs().opaque.is_empty();
    }

    /// The module's glob imports, sorted once per walk. The head of a glob the
    /// module names (`use super::*; use kinds::Shape::*;`) is the crate's.
    fn globs(&mut self) -> Rc<Globs> {
        if let Some(globs) = &self.globs {
            return Rc::clone(globs);
        }
        let mut globs = Globs::default();
        let scope = self.scope.clone();
        for (glob, cfgs) in scope.iter().flat_map(|scope| scope.globs_with_cfgs()) {
            let named = glob.split_first().and_then(|(head, rest)| {
                let head = self.explicit(std::slice::from_ref(head), Namespace::Type)?;
                Some(head.into_iter().chain(rest.iter().cloned()).collect())
            });
            let glob: Vec<String> = named.unwrap_or_else(|| glob.clone());
            globs.read(&glob, cfgs.to_vec(), &self.module, &mut Vec::new());
            if !is_external(&glob) {
                globs.of_crate.push(glob);
            }
        }
        let globs = Rc::new(globs);
        self.globs = Some(Rc::clone(&globs));
        globs
    }

    /// The crate-wide path of `segments` (its last one in `ns`), looked up
    /// once, and whether it is the guess of [`glob_supplied`]: a single name
    /// the module does not name in `ns` is a tuple or unit struct used as a
    /// value (`Wire(x)`, `Unit`), then a variant of an enum the module
    /// glob-imports (`High(x)`), then a name only one external glob import can
    /// supply.
    fn lookup(&mut self, ns: Namespace, segments: &[String]) -> Option<Rerooted> {
        let key = (ns == Namespace::Value, segments.join("::"));
        if let Some(known) = self.memo.get(&key) {
            return known.clone();
        }
        let found = self.item(segments, ns).map(|found| (found, false));
        let found = found.or_else(|| {
            let path = glob_supplied(segments, &self.module)?;
            Some(((path.clone(), path, ns), true))
        });
        let resolved = found.map(|((path, item, ns), guessed)| {
            self.check(&key.1, item, ns);
            (Rc::from(path), guessed)
        });
        self.memo.insert(key, resolved.clone());
        resolved
    }

    fn check(&mut self, written: &str, item: Vec<String>, ns: Namespace) {
        self.checks.push(Check {
            written: written.to_string(),
            item,
            ns,
        });
    }

    /// `segments` as the module's imports, items and crate glob imports name
    /// it, its last segment in `ns`.
    fn explicit(&self, segments: &[String], ns: Namespace) -> Option<Vec<String>> {
        let resolved = match ns {
            Namespace::Type => resolve_name(segments, &self.module),
            Namespace::Value => resolve_value_name(segments, &self.module),
        };
        match resolved {
            Resolved::Path(path) => Some(path),
            Resolved::Unknown => None,
        }
    }

    /// A path of the crate: the path, the item its readability is checked by
    /// and that item's namespace.
    fn item(&mut self, segments: &[String], ns: Namespace) -> Option<Found> {
        if let Some(path) = self.explicit(segments, ns) {
            return Some((path.clone(), path, ns));
        }
        let [name] = segments else {
            return None;
        };
        if ns == Namespace::Value
            && let Some(path) = self.explicit(segments, Namespace::Type)
            && item_kind(&path, &mut Vec::new()) != Kind::Other
        {
            return Some((path.clone(), path, Namespace::Type));
        }
        self.variant(name)
    }

    /// rustc reads an identifier pattern as the constant, unit struct or
    /// variant of that name in scope, and as a binding otherwise (a function of
    /// that name does not count). The module's own scope decides for the items
    /// of the crate. A type of that name names no value, so a variant the
    /// module glob-imports beside it is still the pattern (`struct User { .. }`
    /// beside `enum Kind { User, .. }`).
    fn read_pattern(&mut self, name: &str) -> Reading {
        let single = [name.to_string()];
        for ns in [Namespace::Value, Namespace::Type] {
            let Some(path) = self.explicit(&single, ns) else {
                continue;
            };
            match item_kind(&path, &mut Vec::new()) {
                Kind::Constant | Kind::Constructor => {
                    self.check(name, path.clone(), ns);
                    return Reading::Item(path.into());
                }
                Kind::Unknown => {
                    self.check(name, path.clone(), ns);
                    return Reading::Import(path.into());
                }
                Kind::Other if ns == Namespace::Value => return Reading::Binding,
                Kind::Other => {}
            }
        }
        if let Some((path, item, ns)) = self.variant(name) {
            self.check(name, item, ns);
            return Reading::Item(path.into());
        }
        if self.globs().opaque.is_empty() {
            Reading::Binding
        } else {
            Reading::Globs
        }
    }

    /// The variant `name` of an enum the module glob-imports from the crate
    /// (`use self::Kind::*;`).
    fn variant(&mut self, name: &str) -> Option<Found> {
        let globs = self.globs();
        let mut direct = globs.of_crate.iter();
        let enum_path = glob_variant(&mut direct, name, &self.module, &mut Vec::new())?;
        let path = enum_path.iter().cloned().chain([name.to_string()]);
        Some((path.collect(), enum_path, Namespace::Type))
    }
}

/// Where a path re-roots to, and whether that is a guess.
type Rerooted = (Rc<[String]>, bool);

/// A resolved path, the item its readability is checked by, and the
/// namespace that item is read in.
type Found = (Vec<String>, Vec<String>, Namespace);

/// Whether a glob import's base is outside the crate.
fn is_external(glob: &[String]) -> bool {
    let root = glob.iter().find(|segment| !segment.is_empty());
    root.is_some_and(|root| !matches!(root.as_str(), "crate" | "self" | "super"))
}

/// The enum (as the glob names it) with a variant `name` among `globs`: a
/// glob of the enum itself, or of a module that glob-imports it in turn where
/// `importer` can read that import. `seen` are the modules already searched: a
/// cycle of glob imports ends, and a module many reach is read once.
fn glob_variant(
    globs: &mut dyn Iterator<Item = &Vec<String>>,
    name: &str,
    importer: &[String],
    seen: &mut Vec<Vec<String>>,
) -> Option<Vec<String>> {
    for glob in globs.filter(|glob| glob.first().is_some_and(|root| root == "crate")) {
        if matches!(enum_at(glob, &mut Vec::new()), EnumAt::Found(scope, of) if scope.has_variant(&of, name))
        {
            return Some(glob.clone());
        }
        if seen.contains(glob) {
            continue;
        }
        seen.push(glob.clone());
        let nested = module_scope(glob).and_then(|nested| {
            let mut globs = nested.globs_readable_from(importer).map(|(glob, _)| glob);
            glob_variant(&mut globs, name, importer, seen)
        });
        if nested.is_some() {
            return nested;
        }
    }
    None
}

/// What the crate path of an enum leads to.
enum EnumAt {
    /// The module that defines it, and its name there.
    Found(Arc<ModuleScope>, String),
    /// A path outside the crate (`pub use std::cmp::Ordering;`).
    External(Vec<String>),
    /// Nothing that can be read.
    Unknown,
}

/// The enum the path `path` names, through the re-exports of its name (`pub
/// use inner::Kind;`), however many: `seen` ends a cycle of them.
fn enum_at(path: &[String], seen: &mut Vec<Vec<String>>) -> EnumAt {
    if is_external(path) {
        return EnumAt::External(path.to_vec());
    }
    let Some((name, parent)) = path.split_last() else {
        return EnumAt::Unknown;
    };
    let Some(scope) = module_scope(parent) else {
        return EnumAt::Unknown;
    };
    if scope.is_enum(name) {
        return EnumAt::Found(scope, name.clone());
    }
    match re_export(&scope, name, parent, Namespace::Type) {
        Some(next) if !seen.contains(&next) => {
            seen.push(next.clone());
            enum_at(&next, seen)
        }
        _ => EnumAt::Unknown,
    }
}

/// The path the module `parent` (whose scope is `scope`) re-exports `name`
/// from, when it does not define `name` itself.
fn re_export(
    scope: &ModuleScope,
    name: &str,
    parent: &[String],
    ns: Namespace,
) -> Option<Vec<String>> {
    if scope.defines(name, Namespace::Type) || scope.defines(name, Namespace::Value) {
        return None;
    }
    let single = [name.to_string()];
    let resolved = match ns {
        Namespace::Type => resolve_name(&single, parent),
        Namespace::Value => resolve_value_name(&single, parent),
    };
    match resolved {
        Resolved::Path(next) if next.split_last() != Some((&single[0], parent)) => Some(next),
        _ => None,
    }
}

/// What the item at the crate path `path` is, through the re-exports of its
/// name, however many: `seen` ends a cycle of them.
fn item_kind(path: &[String], seen: &mut Vec<Vec<String>>) -> Kind {
    let (Some("crate"), Some((name, parent))) =
        (path.first().map(String::as_str), path.split_last())
    else {
        return Kind::Unknown;
    };
    let Some(scope) = module_scope(parent) else {
        // Not a module: `Kind::Low`, the variant of an enum.
        return match enum_at(parent, &mut Vec::new()) {
            EnumAt::Found(scope, of) if scope.has_variant(&of, name) => Kind::Constant,
            _ => Kind::Unknown,
        };
    };
    match scope.value_kind(name) {
        Some(ValueKind::Const | ValueKind::UnitStruct) => Kind::Constant,
        Some(ValueKind::TupleStruct) => Kind::Constructor,
        Some(ValueKind::Fn | ValueKind::Static) => Kind::Other,
        None if scope.defines(name, Namespace::Type) => Kind::Other,
        None => [Namespace::Value, Namespace::Type]
            .into_iter()
            .find_map(|ns| re_export(&scope, name, parent, ns))
            .filter(|next| !seen.contains(next))
            .map_or(Kind::Unknown, |next| {
                seen.push(next.clone());
                item_kind(&next, seen)
            }),
    }
}

/// The unraw segment names of `path`, as every scope keys them.
fn segments_of(path: &syn::Path) -> Vec<String> {
    path.segments
        .iter()
        .map(|segment| strip_raw_prefix_owned(segment.ident.to_string()))
        .collect()
}

/// `segments` as a path (`""` first: a leading `::`); keywords are raw again.
fn path_of(segments: &[String]) -> syn::Path {
    let leading = segments.first().is_some_and(String::is_empty);
    syn::Path {
        leading_colon: leading.then(Default::default),
        segments: segments
            .iter()
            .filter(|segment| !segment.is_empty())
            .map(|segment| syn::PathSegment::from(segment_ident(segment)))
            .collect(),
    }
}

/// `resolved` with the generic arguments of `written`, counted from the end:
/// `self::` / `super::` (never generic) collapse and an import expands the
/// first segment into several, so the written segments keep their place at the
/// end.
fn with_arguments(resolved: &[String], written: &syn::Path) -> Option<syn::Path> {
    let mut rerooted = path_of(resolved);
    let (before, total) = (written.segments.len(), rerooted.segments.len());
    for (index, segment) in written.segments.iter().enumerate() {
        if !segment.arguments.is_none() {
            let target = (total + index).checked_sub(before)?;
            rerooted.segments[target].arguments = segment.arguments.clone();
        }
    }
    Some(rerooted)
}
