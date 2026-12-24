//! What the module-tree walk reads off one file: its `mod` items, its `use`
//! decisions and the functions that may carry a cron attribute, derived from
//! one parse and kept while the file is unchanged (`file_cache::derived`).

use crate::gather::Gather as _;
use std::path::Path;

use quote::ToTokens;
use syn::ext::IdentExt;
use syn::parse::ParseStream;
use syn::punctuated::Punctuated;
use vespera_core::record::{Field, Items, Parts, Read, Slot, View, Write};

use crate::cron_impl::{CronArgs, validate_cron_fn};
use crate::schema_macro::cfg_eval::{Predicate, compiled_out, statically_active, statically_false};
use crate::schema_macro::field_attrs::field_cfgs;
use crate::schema_macro::file_cache;

use super::CRON_ATTR_MARKER;
use super::imports::{ModuleImports, cron_imports, in_module_form};

/// The `#[cfg]` gate of an item the scan reads, as [`CronMetadata::cfg`]
/// needs it: `dead` when a predicate is statically false (rustc never compiles
/// the item), else the predicates still undecided (a statically true one holds
/// and is dropped). Nested gates combine with [`CfgGate::inside`].
#[derive(Clone, Default)]
pub(super) struct CfgGate {
    pub(super) dead: bool,
    /// Token text of each undecided predicate, outermost first.
    pub(super) predicates: Vec<String>,
}

vespera_core::record!(CfgGate {
    dead: "dead" required,
    predicates: "predicates" required,
});

impl CfgGate {
    pub(super) fn of(attrs: &[syn::Attribute]) -> Self {
        let predicates = field_cfgs(attrs)
            .iter()
            .filter_map(|attr| attr.parse_args::<Predicate>().ok())
            .filter(|predicate| !statically_active(predicate))
            .map(|predicate| predicate.to_token_stream().to_string())
            .into_list();
        Self {
            dead: compiled_out(attrs),
            predicates,
        }
    }

    /// This item's gate inside `outer`, the gate of the enclosing module: both
    /// must hold, so the job is dead if either is.
    pub(super) fn inside(&self, outer: &Self) -> Self {
        Self {
            dead: self.dead || outer.dead,
            predicates: outer
                .predicates
                .iter()
                .chain(&self.predicates)
                .cloned()
                .into_list(),
        }
    }
}

/// A schedulable job's expression, options and registration `cfg` predicates
/// (see [`cron_candidates`]).
pub(super) type CronJob = (String, crate::metadata::CronOptions, Vec<String>);

/// What the module-tree walk reads off one file: its items (cron functions
/// only when the file can hold jobs: the name `cron` or a `use` occurs in it).
/// Plain data derived from one parse, kept while the file is unchanged
/// (`file_cache::derived`): every `vespera!` walks the whole crate,
/// route-cache hits included.
pub(super) struct FileSummary {
    pub(super) module: ModuleSummary,
}

vespera_core::record!(FileSummary {
    module: "module" required,
});

/// The items of one module (a file or an inline `mod`) and its `use` decisions.
pub(super) struct ModuleSummary {
    pub(super) imports: ModuleImports,
    pub(super) items: Vec<ItemSummary>,
    /// The file's own inner `#![cfg(..)]` gate (empty for an inline `mod`,
    /// whose gate is on its declaration).
    pub(super) gate: CfgGate,
}

vespera_core::record!(ModuleSummary {
    imports: "imports" required,
    items: "items" required,
    gate: "gate" required,
});

/// One item the walk reads: a `mod` or a function carrying a cron attribute.
pub(super) enum ItemSummary {
    Mod(ModItem),
    Cron(CronItem),
}

pub(super) struct ModItem {
    /// Unraw name.
    pub(super) name: String,
    /// Its `#[cfg]` gate.
    pub(super) gate: CfgGate,
    /// Its `#[path = "…"]`.
    pub(super) path: Option<String>,
    /// The items of an inline `mod m { .. }`.
    pub(super) inline: Option<Box<ModuleSummary>>,
}

vespera_core::record!(ModItem {
    name: "name" required,
    gate: "gate" required,
    path: "path" always,
    inline: "inline" always,
});

pub(super) struct CronItem {
    /// Unraw name.
    pub(super) name: String,
    /// Its `#[cfg]` gate.
    pub(super) gate: CfgGate,
    /// The attributes of the fn that may name vespera's `cron`, in source
    /// order (see [`cron_attrs`]).
    pub(super) attrs: Vec<CronAttr>,
}

vespera_core::record!(CronItem {
    name: "name" required,
    gate: "gate" required,
    attrs: "attrs" required,
});

/// Kept as a map of one entry, the item under the name of its kind.
impl Field for ItemSummary {
    fn blank() -> Self {
        Self::Cron(CronItem::blank())
    }

    fn slot(&mut self) -> Slot<'_> {
        Slot::Map(self)
    }

    fn view(&self) -> View<'_> {
        View::Object(self)
    }
}

impl Parts for ItemSummary {
    fn each(&self, write: &mut Write<'_>) -> bool {
        match self {
            Self::Mod(item) => write("Mod", item.view()),
            Self::Cron(item) => write("Cron", item.view()),
        }
    }
}

impl Items for ItemSummary {
    fn add(&mut self, kind: String, _: bool, read: &mut Read<'_>) -> Result<bool, String> {
        if kind == "Mod" {
            *self = Self::Mod(ModItem::blank());
        }
        Ok(read(
            &kind,
            match self {
                Self::Mod(item) => item.slot(),
                Self::Cron(item) => item.slot(),
            },
        ))
    }
}

/// One attribute of a fn that may be a `#[cron]`, whichever path it is spelled
/// with: which of them is one depends on the imports of the module the fn is
/// in, so that is decided at walk time.
pub(super) struct CronAttr {
    /// The path the attribute is spelled with (`cron`, `job`, `v::cron`).
    pub(super) segments: Vec<String>,
    /// Its job when its arguments parse and the fn is schedulable (see
    /// [`cron_attrs`]).
    pub(super) job: Option<CronJob>,
}

vespera_core::record!(CronAttr {
    segments: "segments" required,
    job: "job" always,
});

impl CronAttr {
    /// Written bare (`#[cron]`, not `#[vespera::cron]`), or as the module's own
    /// name (`#[self::cron]`, and `#[crate::cron]` in the crate root).
    pub(super) fn is_bare(&self, at_root: bool) -> bool {
        matches!(in_module_form(&self.segments, at_root), [name] if name == "cron")
    }
}

/// The cached [`FileSummary`]: `None` for a file with no `mod`, `use` or cron
/// attribute (nothing to contribute, never parsed) or one that does not
/// parse.
struct CachedSummary(Option<std::rc::Rc<FileSummary>>);

pub(super) fn file_summary(file: &Path) -> Option<std::rc::Rc<FileSummary>> {
    file_cache::derived(file, |content| {
        // A file that imports a name (`use super::job;`, a glob, or a `use` split
        // over lines) may use a cron alias of its enclosing module without
        // spelling `cron` itself (see [`CronImports::inheriting`]), so every `use`
        // keyword is parsed, whatever whitespace follows it (R55-MR5-L1). An
        // attribute may name a job the same way (`#[super::job("..")]` with the
        // parent's `use vespera::cron as job;`), so any `#` (every attribute
        // has one) also qualifies: the parse decides what is a job.
        let collect_jobs =
            content.contains(CRON_ATTR_MARKER) || content.contains("use") || content.contains('#');
        CachedSummary(
            (content.contains("mod") || collect_jobs)
                .then(|| {
                    super::super::profile::bump(super::super::profile::Counter::CronParse);
                    crate::collector::job_file(content)
                })
                .flatten()
                .map(|ast| {
                    let mut module = summarize(&ast.items, collect_jobs);
                    // The file's own inner `#![cfg(..)]` gates every job in it,
                    // as its declaration's `#[cfg(..)]` does.
                    module.gate = CfgGate::of(&ast.attrs);
                    std::rc::Rc::new(FileSummary { module })
                }),
        )
    })?
    .0
    .clone()
}

fn summarize(items: &[syn::Item], collect_jobs: bool) -> ModuleSummary {
    let imports = cron_imports(items);
    let items = items
        .iter()
        .filter_map(|item| match item {
            syn::Item::Mod(module) => Some(ItemSummary::Mod(ModItem {
                name: module.ident.unraw().to_string(),
                gate: CfgGate::of(&module.attrs),
                path: path_attr(&module.attrs),
                inline: module
                    .content
                    .as_ref()
                    .map(|(_, inner)| Box::new(summarize(inner, collect_jobs))),
            })),
            syn::Item::Fn(function)
                if collect_jobs
                    && function
                        .attrs
                        .iter()
                        .any(|attr| !cron_candidates(attr).is_empty()) =>
            {
                Some(ItemSummary::Cron(CronItem {
                    name: function.sig.ident.unraw().to_string(),
                    gate: CfgGate::of(&function.attrs),
                    attrs: cron_attrs(function),
                }))
            }
            _ => None,
        })
        .into_list();
    ModuleSummary {
        imports,
        items,
        gate: CfgGate::default(),
    }
}

/// The [`CronAttr`]s of a fn that may be a `#[cron]` (see [`cron_candidates`]).
/// A fn that is not schedulable (the attribute macro reports its malformed
/// attributes itself) keeps its candidates, so the walk still indexes it as it
/// always did, but none of them has a job.
fn cron_attrs(function: &syn::ItemFn) -> Vec<CronAttr> {
    let schedulable = validate_cron_fn(function).is_ok();
    function
        .attrs
        .iter()
        .flat_map(cron_candidates)
        .map(|mut attr| {
            if !schedulable {
                attr.job = None;
            }
            attr
        })
        .into_list()
}

/// The [`CronAttr`]s one attribute of a fn may carry: itself, or the metas of a
/// `cfg_attr(p, ..)`. A path with at most two segments (`cron`, `job`,
/// `v::cron`) may name vespera's `cron` through an import, which only the
/// walk knows ([`CronImports::is_cron_segments`]). The compiler keeps the
/// `cfg_attr` metas unless `p` is statically false, so the scan drops them
/// then. A `p` that is statically true makes a meta a plain job; an undecided
/// `p` (`windows`, `test`, `target_*`, ..) keeps the job too, registered under
/// `#[cfg(p)]` (see [`CronMetadata::cfg`]) so rustc decides exactly as it does
/// for the attribute.
pub(super) fn cron_candidates(attr: &syn::Attribute) -> Vec<CronAttr> {
    if !attr.path().is_ident("cfg_attr") {
        return if may_name_cron(attr.path()) {
            vec![cron_attr(attr.path(), attr.parse_args::<CronArgs>(), &[])]
        } else {
            Vec::new()
        };
    }
    let Ok((predicate, metas)) = attr.parse_args_with(cfg_attr_parts) else {
        return Vec::new();
    };
    if statically_false(&predicate) {
        return Vec::new();
    }
    let gate = if statically_active(&predicate) {
        Vec::new()
    } else {
        vec![predicate.to_token_stream().to_string()]
    };
    metas
        .iter()
        .filter(|meta| may_name_cron(meta.path()))
        .map(|meta| {
            let args = meta
                .require_list()
                .and_then(syn::MetaList::parse_args::<CronArgs>);
            cron_attr(meta.path(), args, &gate)
        })
        .into_list()
}

/// Whether `path` could be vespera's `cron` spelled through an import: at most
/// two segments (`cron`, a local alias, `v::cron`).
fn may_name_cron(path: &syn::Path) -> bool {
    path.segments.len() <= 2
}

/// `cfg_attr(predicate, a, b, ..)`: the predicate and the attributes it adds.
fn cfg_attr_parts(
    input: ParseStream<'_>,
) -> syn::Result<(Predicate, Punctuated<syn::Meta, syn::Token![,]>)> {
    let predicate: Predicate = input.parse()?;
    input.parse::<syn::Token![,]>()?;
    Ok((predicate, Punctuated::parse_terminated(input)?))
}

fn cron_attr(path: &syn::Path, args: syn::Result<CronArgs>, gate: &[String]) -> CronAttr {
    CronAttr {
        segments: path
            .segments
            .iter()
            // `#[r#cron(..)]` is the `cron` attribute: compare the unraw name.
            .map(|segment| segment.ident.unraw().to_string())
            .into_list(),
        job: args
            .ok()
            .map(|args| (args.expression.value(), args.options(), gate.to_vec())),
    }
}

/// The value of a `#[path = "…"]` attribute.
pub(super) fn path_attr(attrs: &[syn::Attribute]) -> Option<String> {
    attrs.iter().find_map(|attr| match &attr.meta {
        syn::Meta::NameValue(syn::MetaNameValue {
            path,
            value:
                syn::Expr::Lit(syn::ExprLit {
                    lit: syn::Lit::Str(value),
                    ..
                }),
            ..
        }) if path.is_ident("path") => Some(value.value()),
        _ => None,
    })
}
