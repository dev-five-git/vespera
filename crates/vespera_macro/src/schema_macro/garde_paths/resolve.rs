//! What a name written in a `#[garde(..)]` rule means in its source module:
//! the crate-wide path a path re-roots to, and whether an identifier pattern
//! is a constant of the module or a binding.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;

use syn::ext::IdentExt;

use super::super::module_scope::{
    ModuleScope, Namespace, Resolved, ValueKind, module_scope, resolve_name, resolve_value_name,
    segment_ident,
};
use super::super::transformation::glob_supplied;
use crate::parser::strip_raw_prefix_owned;

/// The re-exports followed from a name to the item it names (`pub use
/// inner::MAX;`), and the glob imports followed to a variant.
const HOPS: usize = 4;

/// A re-rooted path the DTO's module must be able to read: `written` is the
/// source's spelling, `item` the crate-wide path of the item named in `ns` (the
/// enum, for a variant: a variant is readable where its enum is).
pub(super) struct Check {
    pub written: String,
    pub item: Vec<String>,
    pub ns: Namespace,
}

/// How a path is used, which decides where its last segment is looked up.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Use {
    Type,
    Value,
    Pattern,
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

/// The names of one source module, each looked up once per walked rule list.
pub(super) struct Resolver {
    module: Vec<String>,
    scope: Option<Arc<ModuleScope>>,
    memo: HashMap<(Use, String), Option<Rc<[String]>>>,
    /// The re-rooted paths, in the order they were first met.
    pub checks: Vec<Check>,
    /// The uppercase identifier patterns the crate does not name, in a module
    /// with external glob imports: one of those may name them.
    unnamed: HashSet<String>,
    /// One of [`Self::unnamed`] was met since the flag was last taken.
    pub needs_globs: bool,
}

impl Resolver {
    pub fn new(module: &[String]) -> Self {
        Self {
            module: module.to_vec(),
            scope: module_scope(module),
            memo: HashMap::new(),
            checks: Vec::new(),
            unnamed: HashSet::new(),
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
        let usage = match ns {
            Namespace::Type => Use::Type,
            Namespace::Value => Use::Value,
        };
        let rerooted = self
            .lookup(usage, &segments_of(path))
            .and_then(|resolved| with_arguments(&resolved, path));
        rerooted.is_some_and(|rerooted| {
            *path = rerooted;
            true
        })
    }

    /// The path `ident` names as a value (a constant, a function).
    pub fn value(&mut self, ident: &syn::Ident) -> Option<syn::Path> {
        self.single(Use::Value, ident)
    }

    /// The constant, unit struct or variant the identifier pattern `ident`
    /// names; `None` when it is a binding. A name only an external glob import
    /// can make an item asks for those globs ([`Self::needs_globs`]) in every
    /// expression that has it.
    pub fn pattern(&mut self, ident: &syn::Ident) -> Option<syn::Path> {
        let path = self.single(Use::Pattern, ident);
        self.needs_globs |= self.unnamed.contains(&ident.unraw().to_string());
        path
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

    /// The module's external glob imports (`use std::cmp::Ordering::*;`), as
    /// the paths the DTO's module names them by.
    pub fn external_globs(&self) -> Vec<syn::Path> {
        let globs = self.scope.iter().flat_map(|scope| &scope.globs);
        globs
            .filter(|glob| is_external(glob))
            .map(|glob| path_of(glob))
            .collect()
    }

    fn single(&mut self, usage: Use, ident: &syn::Ident) -> Option<syn::Path> {
        let resolved = self.lookup(usage, &[ident.unraw().to_string()])?;
        Some(path_of(&resolved))
    }

    /// The crate-wide path of `segments`, looked up once per `usage`.
    fn lookup(&mut self, usage: Use, segments: &[String]) -> Option<Rc<[String]>> {
        let key = (usage, segments.join("::"));
        if let Some(known) = self.memo.get(&key) {
            return known.clone();
        }
        let found = match usage {
            Use::Pattern => self.constant(&segments[0]),
            Use::Type => self.item(segments, Namespace::Type),
            Use::Value => self.item(segments, Namespace::Value),
        };
        let resolved = found.map(|(path, item, ns)| {
            self.checks.push(Check {
                written: key.1.clone(),
                item,
                ns,
            });
            Rc::from(path)
        });
        self.memo.insert(key, resolved.clone());
        resolved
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

    /// A path of the module: the path, the item its readability is checked by
    /// and that item's namespace. A single name the module does not name in
    /// `ns` is a tuple or unit struct used as a value (`Wire(x)`, `Unit`), then
    /// a variant of an enum the module glob-imports (`High(x)`), then a name
    /// only one external glob import can supply.
    fn item(&self, segments: &[String], ns: Namespace) -> Option<Found> {
        if let Some(path) = self.explicit(segments, ns) {
            return Some((path.clone(), path, ns));
        }
        if let [name] = segments {
            if ns == Namespace::Value
                && let Some(path) = self.explicit(segments, Namespace::Type)
                && item_kind(&path, HOPS) != Kind::Other
            {
                return Some((path.clone(), path, Namespace::Type));
            }
            if let Some(found) = self.variant(name) {
                return Some(found);
            }
        }
        let path = glob_supplied(segments, &self.module)?;
        Some((path.clone(), path, ns))
    }

    /// rustc reads an identifier pattern as the constant, unit struct or
    /// variant of that name in scope, and as a binding otherwise (a function of
    /// that name does not count). The module's own scope decides for the items
    /// of the crate; an item whose kind cannot be read (another crate's, a
    /// module that is not found) is taken as a constant when its name is
    /// uppercase, the convention rustc lints on.
    fn constant(&mut self, name: &str) -> Option<Found> {
        let uppercase = name.starts_with(char::is_uppercase);
        let single = [name.to_string()];
        for ns in [Namespace::Value, Namespace::Type] {
            if let Some(path) = self.explicit(&single, ns) {
                let constant = match item_kind(&path, HOPS) {
                    Kind::Constant | Kind::Constructor => true,
                    Kind::Other => false,
                    Kind::Unknown => uppercase,
                };
                return constant.then(|| (path.clone(), path, ns));
            }
        }
        if let Some(found) = self.variant(name) {
            return Some(found);
        }
        // Only an external glob import can name it: its items cannot be read,
        // so the identifier stays as written and the globs are imported where
        // the rule is emitted, which then reads it as the source module does.
        let scope = self.scope.as_ref()?;
        if uppercase && scope.globs.iter().any(|glob| is_external(glob)) {
            self.unnamed.insert(name.to_string());
        }
        None
    }

    /// The variant `name` of an enum the module glob-imports from the crate
    /// (`use self::Kind::*;`).
    fn variant(&self, name: &str) -> Option<Found> {
        let scope = self.scope.as_ref()?;
        let enum_path = glob_variant(scope.globs.iter(), name, &self.module, HOPS)?;
        let path = enum_path.iter().cloned().chain([name.to_string()]);
        Some((path.collect(), enum_path, Namespace::Type))
    }
}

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
/// `importer` can read that import.
fn glob_variant<'a>(
    globs: impl Iterator<Item = &'a Vec<String>>,
    name: &str,
    importer: &[String],
    hops: usize,
) -> Option<Vec<String>> {
    globs
        .filter(|glob| glob.first().is_some_and(|root| root == "crate"))
        .find_map(|glob| {
            if has_variant(glob, name, HOPS) {
                return Some(glob.clone());
            }
            let nested = module_scope(glob).filter(|_| hops > 0)?;
            glob_variant(
                nested.globs_readable_from(importer),
                name,
                importer,
                hops - 1,
            )
        })
}

/// Whether the crate path `enum_path` names an enum with a variant `variant`,
/// through the re-exports of its name (`pub use inner::Kind;`).
fn has_variant(enum_path: &[String], variant: &str, hops: usize) -> bool {
    enum_path.split_last().is_some_and(|(name, parent)| {
        module_scope(parent).is_some_and(|scope| {
            scope.has_variant(name, variant)
                || re_export(&scope, name, parent, Namespace::Type, hops)
                    .is_some_and(|next| has_variant(&next, variant, hops - 1))
        })
    })
}

/// The path the module `parent` (whose scope is `scope`) re-exports `name`
/// from, when it does not define `name` itself.
fn re_export(
    scope: &ModuleScope,
    name: &str,
    parent: &[String],
    ns: Namespace,
    hops: usize,
) -> Option<Vec<String>> {
    if hops == 0 || scope.defines(name, Namespace::Type) || scope.defines(name, Namespace::Value) {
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

/// What the item at the crate path `path` is.
fn item_kind(path: &[String], hops: usize) -> Kind {
    let (Some("crate"), Some((name, parent))) =
        (path.first().map(String::as_str), path.split_last())
    else {
        return Kind::Unknown;
    };
    let Some(scope) = module_scope(parent) else {
        // Not a module: `Kind::Low`, the variant of an enum.
        return if has_variant(parent, name, hops) {
            Kind::Constant
        } else {
            Kind::Unknown
        };
    };
    match scope.value_kind(name) {
        Some(ValueKind::Const | ValueKind::UnitStruct) => Kind::Constant,
        Some(ValueKind::TupleStruct) => Kind::Constructor,
        Some(ValueKind::Fn | ValueKind::Static) => Kind::Other,
        None if scope.defines(name, Namespace::Type) => Kind::Other,
        None => [Namespace::Value, Namespace::Type]
            .into_iter()
            .find_map(|ns| re_export(&scope, name, parent, ns, hops))
            .map_or(Kind::Unknown, |next| item_kind(&next, hops - 1)),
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
