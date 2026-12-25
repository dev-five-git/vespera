//! What a name written in a `#[garde(..)]` rule means in its source module:
//! the crate-wide path a path re-roots to, whether an identifier pattern is a
//! constant of the module or a binding, and the imports of the source module
//! a rule needs around it where the macro cannot tell.

use crate::gather::Gather as _;
use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::rc::Rc;
use std::sync::Arc;

use proc_macro2::TokenStream;
use quote::quote;
use syn::ext::IdentExt;

use super::super::crate_layout::{CrateLayout, crate_layout};
use super::super::file_cache::{Tracked, TrackedMemo};
use super::super::file_lookup::is_extern_crate;
use super::super::module_scope::{
    ModuleScope, Namespace, Resolved, ValueKind, module_scope, resolve_name, resolve_value_name,
    segment_ident,
};
use super::super::transformation::glob_supplied;
use super::super::type_utils::{is_prelude_name, is_std_resolved};
use super::walker::Walker;
use crate::parser::strip_raw_prefix_owned;
use crate::tree_walk::{NodeMut, Rewriter as _};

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

/// Whether what is read under the conditions `cfgs` is read under `weaker`
/// too: every condition of `weaker` is one of `cfgs`.
fn implied(weaker: &[String], cfgs: &[String]) -> bool {
    weaker.iter().all(|cfg| cfgs.contains(cfg))
}

/// The glob imports of the source module: the variants the crate's enums
/// bring in through them (each with its enum, as the first glob that brings it
/// in names it), and the glob imports that cannot be read.
#[derive(Default)]
struct Globs {
    variants: HashMap<String, Vec<String>>,
    opaque: Vec<OpaqueGlob>,
}

/// The glob-imported modules already read, each with the conditions it was
/// read under.
type Seen = Vec<(Vec<String>, Vec<String>)>;

/// How many sets of conditions one glob-imported module is read under, the
/// weakest first. Every way to reach a module through conditional glob
/// imports is a set of its own, and modules that glob-import each other under
/// conditions have more ways than can be read: among eight such modules the
/// last one has 1957, which took 14 s to read and wrote as many imports
/// around every rule. A prelude is reached in a few (without a `#[cfg]`, and
/// under one feature or two).
const CONDITIONS_READ: usize = 8;

impl Globs {
    /// The glob imports of the module at `module`, read once per module while
    /// every file that decides them is unchanged (`file_cache::Tracked`): each
    /// rule list of a module asks. The head of a glob the module names (`use
    /// super::*; use kinds::Shape::*;`) is the crate's.
    fn of(module: &[String]) -> Rc<Self> {
        type Key = (Option<CrateLayout>, Vec<String>);
        thread_local! {
            // Swept like every path-keyed cache (`file_cache::sweep`).
            static GLOBS: RefCell<TrackedMemo<Key, Rc<Globs>>> = RefCell::new(TrackedMemo::new());
        }
        let key: Key = (crate_layout(), module.to_vec());
        if let Some(globs) = GLOBS.with(|memo| memo.borrow_mut().get(&key)) {
            return globs;
        }
        let entry = Tracked::compute(|| {
            let mut globs = Self::default();
            let scope = module_scope(module);
            for (glob, cfgs) in scope.iter().flat_map(|scope| scope.globs_with_cfgs()) {
                let named = glob.split_first().and_then(|(head, rest)| {
                    let head = explicit(std::slice::from_ref(head), Namespace::Type, module)?;
                    Some(head.into_iter().chain(rest.iter().cloned()).into_list())
                });
                let glob: Vec<String> = named.unwrap_or_else(|| glob.clone());
                globs.read(glob, cfgs.to_vec(), module);
            }
            Rc::new(globs)
        });
        let globs = Rc::clone(entry.peek());
        GLOBS.with(|memo| memo.borrow_mut().insert(key, entry));
        globs
    }

    /// What `importer` reads through the glob import `glob` (written under
    /// `cfgs`): the variants of an enum of the crate, through the re-exports
    /// of its name; `glob` itself when it is another crate's, or an enum
    /// another crate defines that the crate re-exports (`pub use
    /// std::cmp::Ordering;`) by that crate's path; and the same for every glob
    /// import a glob-imported module re-exports to `importer` (a crate prelude
    /// that globs another crate's), under the conditions of both. A module
    /// already read under conditions these imply (`seen`) is not read again,
    /// which ends a cycle of glob imports; one reached again under other
    /// conditions is (a prelude globbed twice, once under a `#[cfg]`: the
    /// names it brings in are there without that `#[cfg]` too), up to
    /// [`CONDITIONS_READ`] times. The modules are read from lists, one per
    /// number of conditions: the fewest conditions first (a module is then
    /// read under its weakest conditions before any they imply), and among
    /// as many in the order of the imports, depth first. A long chain of glob
    /// imports costs no stack.
    fn read(&mut self, glob: Vec<String>, cfgs: Vec<String>, importer: &[String]) {
        let mut seen: Seen = Vec::new();
        let mut unread: BTreeMap<usize, Seen> = BTreeMap::new();
        unread.insert(cfgs.len(), vec![(glob, cfgs)]);
        while let Some(mut fewest) = unread.first_entry() {
            let Some((glob, cfgs)) = fewest.get_mut().pop() else {
                fewest.remove();
                continue;
            };
            let module = module_scope(&glob).filter(|_| !is_external(&glob));
            match enum_at(&glob, &mut Vec::new()) {
                EnumAt::Found(scope, of) => {
                    for variant in scope.variants(&of) {
                        let enum_path = || glob.clone();
                        self.variants
                            .entry(variant.clone())
                            .or_insert_with(enum_path);
                    }
                }
                EnumAt::External(path) if module.is_none() => self.read_opaque(path, cfgs.clone()),
                _ => {}
            }
            let read = || seen.iter().filter(|(known, _)| *known == glob);
            let known = read().any(|(_, under)| implied(under, &cfgs));
            if module.is_none() || known || read().count() >= CONDITIONS_READ {
                continue;
            }
            let inner = module
                .iter()
                .flat_map(|module| module.globs_readable_from(importer))
                .map(|(inner, inner_cfgs)| {
                    let more = inner_cfgs.iter().filter(|cfg| !cfgs.contains(cfg));
                    (inner.clone(), cfgs.iter().chain(more).cloned().into_list())
                });
            // Last in, first out: the module's first glob import is read
            // before the others under as many conditions.
            let inner: Seen = inner.into_list();
            for (inner, cfgs) in inner.into_iter().rev() {
                unread.entry(cfgs.len()).or_default().push((inner, cfgs));
            }
            seen.push((glob, cfgs));
        }
    }

    /// The glob import `path` cannot be read and is written under `cfgs`: kept
    /// once, under its weakest conditions (one glob written twice is imported
    /// once, and one also read without a `#[cfg]` is imported without it).
    fn read_opaque(&mut self, path: Vec<String>, cfgs: Vec<String>) {
        let weaker = |known: &OpaqueGlob| known.path == path && implied(&known.cfgs, &cfgs);
        if self.opaque.iter().any(weaker) {
            return;
        }
        self.opaque
            .retain(|known| !(known.path == path && implied(&cfgs, &known.cfgs)));
        self.opaque.push(OpaqueGlob { path, cfgs });
    }
}

/// The imports a walked expression needs around it
/// ([`Resolver::take_imports`]): `outer` starts the block the expression is
/// the value of; `inner`, when not empty, starts a block of its own inside it.
/// `bound` are the names garde binds that the expression reads: a glob import
/// of a block shadows a binding made outside the block, so they are bound
/// again after the imports.
pub(super) struct Imports {
    pub outer: TokenStream,
    pub inner: TokenStream,
    pub bound: Vec<syn::Ident>,
}

/// A name imported around a walked expression: `path` as `name`, which the
/// expression reads as a value (`value`) or as a type or module.
pub(super) struct Import {
    name: String,
    path: Rc<[String]>,
    value: bool,
}

/// The names of one source module, each looked up once per walked rule list.
pub(super) struct Resolver {
    module: Vec<String>,
    /// A path per namespace (`true`: a value): where it re-roots to.
    memo: HashMap<(bool, String), Option<Rc<[String]>>>,
    patterns: HashMap<String, Reading>,
    globs: Option<Rc<Globs>>,
    /// The re-rooted paths, in the order they were first met.
    pub checks: Vec<Check>,
    /// The names imported around the expression being walked.
    imports: Vec<Import>,
    /// The expression being walked reads a name through the glob imports of
    /// the module that cannot be read.
    needs_globs: bool,
    /// The names garde binds around the rule list (the context, the fields of
    /// the source struct): a value of that name is the binding, whatever the
    /// module names.
    locals: Vec<String>,
    /// The ones of `locals` the expression being walked reads.
    bound: Vec<String>,
    /// A name of the type being walked stayed as written and may be an item
    /// of the source module ([`Self::reroot_annotation`]).
    unplaced: bool,
}

impl Resolver {
    pub fn new(module: &[String], locals: &[String]) -> Self {
        Self {
            module: module.to_vec(),
            memo: HashMap::new(),
            patterns: HashMap::new(),
            globs: None,
            checks: Vec::new(),
            imports: Vec::new(),
            needs_globs: false,
            locals: locals.to_vec(),
            bound: Vec::new(),
            unplaced: false,
        }
    }

    /// Whether the value `ident` is a name garde binds around the rule (the
    /// expression then reads that binding).
    pub fn local(&mut self, ident: &syn::Ident) -> bool {
        let name = ident.unraw().to_string();
        let local = self.locals.contains(&name);
        if local && !self.bound.contains(&name) {
            self.bound.push(name);
        }
        local
    }

    /// Whether garde binds the value `ident` around the rule.
    pub fn binds(&self, ident: &syn::Ident) -> bool {
        self.locals.contains(&ident.unraw().to_string())
    }

    /// `path` resolved in the source module (its last segment in `ns`), when
    /// the crate names it there; its generic arguments stay on their segments.
    /// Whether it was re-rooted.
    pub fn reroot(&mut self, path: &mut syn::Path, ns: Namespace) -> bool {
        if path.leading_colon.is_some() {
            return false;
        }
        let rerooted = self
            .lookup(ns, &segments_of(path))
            .and_then(|resolved| with_arguments(&resolved, path));
        rerooted.is_some_and(|rerooted| {
            *path = rerooted;
            true
        })
    }

    /// [`Self::reroot`] for a path nothing can be imported around (a type of
    /// `context(..)`, a module of `adapt(..)`, a `value_type`): a name the
    /// crate does not name is taken from the one glob import of the module
    /// that cannot be read ([`glob_supplied`]), a guess.
    pub fn reroot_or_guess(&mut self, path: &mut syn::Path, ns: Namespace) -> bool {
        if self.reroot(path, ns) {
            return true;
        }
        let segments = segments_of(path);
        let unrooted = path.leading_colon.is_none();
        let supplied = unrooted.then(|| glob_supplied(&segments, &self.module));
        let rerooted = supplied.flatten().and_then(|supplied| {
            let rerooted = with_arguments(&supplied, path)?;
            self.check(&segments.join("::"), supplied, ns);
            Some(rerooted)
        });
        self.unplaced |= rerooted.is_none() && unrooted && !named_everywhere(&segments[0]);
        rerooted.is_some_and(|rerooted| {
            *path = rerooted;
            true
        })
    }

    /// `ty`, what a rule's closure calls its parameter, re-rooted like any
    /// type outside an expression. Whether every name of it is placed: one the
    /// crate does not name (an item of a macro, or of one of several glob
    /// imports that cannot be read) stays as written.
    pub fn reroot_annotation(&mut self, ty: &mut syn::Type) -> bool {
        self.unplaced = false;
        Walker::of_type(self).rewrite(NodeMut::Type(ty));
        !self.unplaced
    }

    /// `path` (no `crate` / `self` / `super` root) under a glob import of a
    /// block, which may name its head: the path stays as written, and what
    /// the source module names by that head is imported around the rule, where
    /// the block's glob shadows it as it does in the source module.
    pub fn keep(&mut self, path: &syn::Path, ns: Namespace) {
        let segments = segments_of(path);
        let Some(resolved) = self.lookup(ns, &segments) else {
            self.read_globs();
            return;
        };
        // The written segments after the head end the resolved path.
        let head = resolved.len().saturating_sub(segments.len() - 1).max(1);
        let value = ns == Namespace::Value && segments.len() == 1;
        self.import(&segments[0], resolved[..head].into(), value);
    }

    /// The path `ident` names as a value (a constant, a function).
    pub fn value(&mut self, ident: &syn::Ident) -> Option<syn::Path> {
        let resolved = self.lookup(Namespace::Value, &[ident.unraw().to_string()])?;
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
            Reading::Item(path) | Reading::Import(path) => self.import(&name, path, true),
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
        if explicit(&name, Namespace::Type, &self.module).is_some() {
            return None;
        }
        explicit(&name, Namespace::Value, &self.module)?;
        self.value(ident)
    }

    /// The imports the walked expression needs around it (`None`: none), for
    /// the names rustc has to read itself: `use path as name;` for each name
    /// kept as written, then the glob imports of the module that cannot be
    /// read, under their `#[cfg(..)]`s. In one block an import by name shadows
    /// a glob import, as in the source module. A name the source module reads
    /// as one item in the value namespace and as another in the type namespace
    /// (a `fn` beside a module of its name, a variant beside a struct) is
    /// imported twice: the type's in a block of its own inside the other's,
    /// where it shadows that namespace only (one block cannot import a name
    /// twice, E0252). No `#[allow(unused_imports)]`: the imports are read back
    /// from text where the rule is emitted, so they are the macro's, which
    /// rustc reports no lint in, and an `allow` is an error where the crate
    /// forbids the lint (E0453). With them come the names garde binds that
    /// the expression reads ([`Self::local`]).
    pub fn take_imports(&mut self) -> Option<Imports> {
        let imports = std::mem::take(&mut self.imports);
        let bound = std::mem::take(&mut self.bound);
        let globs = std::mem::take(&mut self.needs_globs).then(|| self.globs());
        if imports.is_empty() && globs.is_none() {
            return None;
        }
        let (outer, inner) = import_items(&imports, globs.as_deref());
        Some(Imports {
            outer,
            inner,
            bound: bound.iter().map(|name| segment_ident(name)).into_list(),
        })
    }

    /// A `mod` of a block that glob-imports the source module is walked next
    /// ([`Self::leave_mod`]): the imports the expression needs so far are set
    /// aside and returned.
    pub fn enter_mod(&mut self) -> (Vec<Import>, bool) {
        let imports = std::mem::take(&mut self.imports);
        (imports, std::mem::take(&mut self.needs_globs))
    }

    /// The imports the `mod` walked since [`Self::enter_mod`] (which returned
    /// `around`) needs, as its items: its glob import of the source module
    /// brings what that module names, and where the rule is emitted it brings
    /// neither the names the module imports for itself nor its glob imports
    /// that cannot be read, which are all written out. A name of two
    /// namespaces is imported once, as a value (one module cannot import a
    /// name twice).
    pub fn leave_mod(&mut self, around: (Vec<Import>, bool)) -> TokenStream {
        let imports = std::mem::replace(&mut self.imports, around.0);
        self.needs_globs = around.1;
        import_items(&imports, Some(&self.globs())).0
    }

    /// `name` is imported around the walked expression as `path`.
    fn import(&mut self, name: &str, path: Rc<[String]>, value: bool) {
        let known = |known: &Import| known.name == name && known.path == path;
        if !self.imports.iter().any(known) {
            self.imports.push(Import {
                name: name.to_string(),
                path,
                value,
            });
        }
    }

    /// The walked expression reads a name the module's glob imports that
    /// cannot be read may supply.
    pub fn read_globs(&mut self) {
        self.needs_globs |= !self.globs().opaque.is_empty();
    }

    /// The module's glob imports, asked for once per walk.
    fn globs(&mut self) -> Rc<Globs> {
        let globs = self.globs.take().unwrap_or_else(|| Globs::of(&self.module));
        self.globs = Some(Rc::clone(&globs));
        globs
    }

    /// The crate-wide path of `segments` (its last one in `ns`), looked up
    /// once: a single name the module does not name in `ns` is a tuple or unit
    /// struct used as a value (`Wire(x)`, `Unit`), then a variant of an enum
    /// the module glob-imports (`High(x)`). `None` for a name the crate does
    /// not name: it stays as written.
    fn lookup(&mut self, ns: Namespace, segments: &[String]) -> Option<Rc<[String]>> {
        let key = (ns == Namespace::Value, segments.join("::"));
        if let Some(known) = self.memo.get(&key) {
            return known.clone();
        }
        let resolved = self.item(segments, ns).map(|(path, item, ns)| {
            self.check(&key.1, item, ns);
            Rc::from(path)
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

    /// A path of the crate: the path, the item its readability is checked by
    /// and that item's namespace.
    fn item(&mut self, segments: &[String], ns: Namespace) -> Option<Found> {
        if let Some(path) = explicit(segments, ns, &self.module) {
            return Some((path.clone(), path, ns));
        }
        let [name] = segments else {
            return None;
        };
        if ns == Namespace::Value
            && let Some(path) = explicit(segments, Namespace::Type, &self.module)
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
            let Some(path) = explicit(&single, ns, &self.module) else {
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
    /// (`use self::Kind::*;`), or through a module of the crate that
    /// glob-imports it in turn where the module can read that import.
    fn variant(&mut self, name: &str) -> Option<Found> {
        let enum_path = self.globs().variants.get(name)?.clone();
        let path = enum_path.iter().cloned().chain([name.to_string()]);
        Some((path.into_list(), enum_path, Namespace::Type))
    }
}

/// `imports` and the glob imports of `globs` that cannot be read as `use`
/// items: the ones of the block around an expression, and the ones of a
/// block inside it ([`Resolver::take_imports`]).
fn import_items(imports: &[Import], globs: Option<&Globs>) -> (TokenStream, TokenStream) {
    let other = |import: &Import| {
        let twin = |twin: &Import| twin.name == import.name && twin.path != import.path;
        !import.value && imports.iter().any(twin)
    };
    let named = |inner: bool| {
        let block = imports.iter().filter(move |import| other(import) == inner);
        block.map(|import| {
            let (name, path) = (segment_ident(&import.name), path_of(&import.path));
            quote!(use #path as #name;)
        })
    };
    let globs = globs.iter().flat_map(|globs| &globs.opaque).map(|glob| {
        let cfgs = glob.cfgs.iter().filter_map(|cfg| cfg.parse().ok());
        let cfgs: Vec<TokenStream> = cfgs.into_list();
        let path = path_of(&glob.path);
        quote!(#(#cfgs)* use #path::*;)
    });
    let (outer, inner) = (named(false), named(true));
    (quote!(#(#outer)* #(#globs)*), quote!(#(#inner)*))
}

/// A resolved path, the item its readability is checked by, and the
/// namespace that item is read in.
type Found = (Vec<String>, Vec<String>, Namespace);

/// `segments` as the imports, items and crate glob imports of the module at
/// `module` name it, its last segment in `ns`.
fn explicit(segments: &[String], ns: Namespace, module: &[String]) -> Option<Vec<String>> {
    let resolved = match ns {
        Namespace::Type => resolve_name(segments, module),
        Namespace::Value => resolve_value_name(segments, module),
    };
    match resolved {
        Resolved::Path(path) => Some(path),
        Resolved::Unknown => None,
    }
}

/// Whether `head` starts a path that names the same item in every module: a
/// name of the std prelude, a crate, `Self`.
fn named_everywhere(head: &str) -> bool {
    is_prelude_name(head) || is_std_resolved(head) || is_extern_crate(head)
}

/// Whether a glob import's base is outside the crate.
fn is_external(glob: &[String]) -> bool {
    let root = glob.iter().find(|segment| !segment.is_empty());
    root.is_some_and(|root| !matches!(root.as_str(), "crate" | "self" | "super"))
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
        .into_list()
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
