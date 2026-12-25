//! FastAPI-style request views: `{Name}Input` components.
//!
//! A component schema describes what a type SERIALIZES to (the response
//! view). serde can deserialize the same type from a different shape: a
//! `#[serde(default)]` field may be omitted, a `skip_deserializing` field is
//! never read, a `skip_serializing` field is read but never written, and
//! `rename(deserialize = "..")` changes the key. When a type's request view
//! differs from its response view, vespera emits a second component
//! `{Name}Input` and request bodies reference it; the response component is
//! unchanged.
//!
//! A type's request view differs when (directly):
//! - the container or any named field has `#[serde(default)]`,
//! - a field has `skip_deserializing` or `skip_serializing` (but not both),
//! - a field's or the container's `rename(deserialize = ..)` /
//!   `rename_all(deserialize = ..)` differs from the serialize side,
//! - the container is documented through a different type per direction
//!   (`#[serde(into = "A")]` and/or `from` / `try_from = "B"`, see
//!   `wire_override`), or through one that differs itself like a field's,
//! - a field's `with` / `serialize_with` / `deserialize_with` codec documents
//!   a different type per side (without `#[schema(value_type)]`, see
//!   `codec_differs`: only when the two sides' documented shapes differ),
//!   or is an `Option` with `skip_serializing_if` read through a custom
//!   deserializer (the response may omit the key, while serde requires it on
//!   input; without `skip_serializing_if` the response always writes it and
//!   both views require it, so they agree),
//! - a field has `#[serde(alias)]` names (accepted keys), a non-`Option`
//!   `skip_serializing_if` field without `default` (optional on output,
//!   required on input), or an `Option` field without `skip_serializing_if`
//!   (always written, as `null` when `None`, so required on output; optional
//!   on input, unless a custom deserializer reads it: serde then requires it
//!   on input too, see `field_codec_differs`) or with
//!   `skip_serializing_if = "Option::is_none"` (never `null` on output;
//!   nullable on input), or an `Option` with `#[garde(required)]` (garde
//!   refuses `null` and a missing key on input, a response may have both),
//! - a tuple position is skipped / custom-converted on one side only, or a
//!   tuple of two or more fields has a `#[serde(default)]` position (or
//!   container `default`): trailing items may be omitted, or a
//!   `skip_serializing_if` position (omitted, and the rest shifted, on output
//!   only),
//! - a field's type is a `HashSet` / `BTreeSet` (`uniqueItems` on output
//!   only), a `std::time::Duration` (also read from `[secs, nanos]`) or a
//!   `Decimal` (also read from a JSON number),
//! - an externally tagged enum mixes unit and data variants (a unit variant
//!   is also read from the map form `{"Name": null}`),
//! - a `#[serde(flatten)]` field is an `Option` (its keys accept anything,
//!   failing values make it `None`), follows a flattened map (which also
//!   reads its keys), is a type parameter (it may be either), or leaves its
//!   keys in serde's buffer ([`flat_read`]: a struct with a flatten field
//!   of its own, an internally tagged / untagged enum) under
//!   `deny_unknown_fields` (which then rejects them) or before a flattened
//!   map (which then reads them) — seen through its `value_type` and
//!   `Box` / `Arc` / `Rc` / `Cow` / `&`, like the schema builder sees it,
//! - an enum variant is aliased, is the `#[serde(other)]` catch-all, or has
//!   a one-sided variant-level `serialize_with` / `deserialize_with`, or is
//!   an adjacently tagged `Option` newtype without a variant-level
//!   `deserialize_with` and not skipped on input (its content key may be
//!   omitted),
//!
//! or (transitively) when it names a type whose request view differs: a
//! `CreateOrder { items: Vec<LineItem> }` references `LineItemInput` from
//! `CreateOrderInput`.
//!
//! The input component is named `{Name}Input`; when that name is already
//! taken (a real `UserInput` type, or another input), `{Name}Input2`,
//! `{Name}Input3`, ... — the first free one, in component-name order.
//!
//! Like `generic_instances`, the state is thread-local: the document
//! generator installs the input-name map before building schemas, workers
//! receive a copy ([`snapshot`] / [`install`]), and request bodies are built
//! inside [`with_request_view`].

use crate::gather::Gather as _;
use std::{
    cell::{Cell, RefCell},
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

use quote::ToTokens;

use super::{
    enum_schema::derives_serde_repr,
    ident_text::ident_text,
    schema_attrs::extract_schema_constraints,
    scoped_ident::lookup_key,
    serde_attrs::{SerdeEnumRepr, SerdeSide, derives_serialize},
    struct_schema::{peel, reads_missing_as_none},
    wire_override::documented_tokens,
};
use crate::parser::type_groups::strip_type_groups;
use crate::schema_macro::type_utils::{is_option_type, option_inner};
use crate::tree_walk::{Node, Reader, walk};

use super::type_schema::{
    is_external_crate_path, is_external_crate_root, is_external_json_value, with_default_arguments,
};

/// The bare ident a module-qualified registry key falls back to (`b::Foo` →
/// `Foo`). `None` for a path under an external crate: `serde_json::Value` is not
/// a crate-local `Value`, so the bare name must not decide its view.
fn bare_fallback(key: &str) -> Option<&str> {
    let (module, bare) = key.rsplit_once("::")?;
    let root = module.split("::").next()?;
    (!is_external_crate_root(root)).then_some(bare)
}

/// [`InputMap`] shared between the threads that build schemas.
pub type InputNames = Arc<InputMap>;

thread_local! {
    static REQUEST_VIEW: Cell<bool> = const { Cell::new(false) };
    static INPUT_NAMES: RefCell<InputNames> = RefCell::new(Arc::default());
}

/// Whether schemas are currently being built for a request body.
pub fn in_request_view() -> bool {
    REQUEST_VIEW.with(Cell::get)
}

/// The serde direction of the view being built.
pub fn current_side() -> SerdeSide {
    if in_request_view() {
        SerdeSide::Deserialize
    } else {
        SerdeSide::Serialize
    }
}

/// Restores the request-view mode it was created with when dropped, so a panic
/// inside [`with_request_view`] cannot leave request-view mode on for the
/// schemas built later on this thread.
struct RequestViewGuard(bool);

impl Drop for RequestViewGuard {
    fn drop(&mut self) {
        REQUEST_VIEW.with(|mode| mode.set(self.0));
    }
}

/// Run `build` producing the request view (restores the previous mode).
pub fn with_request_view<R>(build: impl FnOnce() -> R) -> R {
    let _restore = RequestViewGuard(REQUEST_VIEW.with(|mode| mode.replace(true)));
    build()
}

/// The input component for `component` while building a request view.
pub fn input_component(component: &str) -> Option<String> {
    in_request_view().then(|| input_name(component)).flatten()
}

/// Whether `component` has an input view (regardless of the current mode).
pub fn has_input(component: &str) -> bool {
    input_name(component).is_some()
}

/// The input component name of `component` (regardless of the current mode).
pub fn input_name(component: &str) -> Option<String> {
    INPUT_NAMES.with(|names| names.borrow().get(component).cloned())
}

/// The component whose input component is `input`, if `input` is one.
pub fn component_of_input(input: &str) -> Option<String> {
    INPUT_NAMES.with(|names| names.borrow().owners.get(input).cloned())
}

/// Whether any type named inside `types` has an input view.
pub fn mentions_input<'a>(types: impl IntoIterator<Item = &'a syn::Type>) -> bool {
    let mut idents = BTreeSet::new();
    for ty in types {
        collect_idents(ty, &mut idents);
    }
    INPUT_NAMES.with(|names| {
        let names = names.borrow();
        idents.iter().any(|ident| {
            // A registered key decides alone; the bare ident stands in only for
            // a module-scoped key nothing registers (as `owner` does).
            names.contains_key(ident)
                || (!names.registered.contains(ident)
                    && bare_fallback(ident).is_some_and(|bare| names.contains_key(bare)))
        })
    })
}

/// The installed input-name map (for handing to worker threads).
pub fn snapshot() -> InputNames {
    INPUT_NAMES.with(|names| Arc::clone(&names.borrow()))
}

/// Install `names` on this thread.
pub fn install(names: InputNames) {
    INPUT_NAMES.with(|slot| *slot.borrow_mut() = names);
}

/// One documented type, as seen by [`compute_input_names`].
pub struct ViewSource<'a> {
    /// Component name.
    pub name: &'a str,
    /// Rust ident when it differs from `name` (`#[schema(name = ..)]`).
    pub rust_ident: Option<&'a str>,
    /// `module::Ident` key of a renamed type whose declaring module is known
    /// (see `parser::schema::definition_key`).
    pub scoped_keys: Vec<&'a str>,
    /// The parsed definition.
    pub item: &'a syn::Item,
}

/// Decide which types get an input view and name their components.
///
/// `taken` holds every existing component name (inputs never shadow one).
pub fn compute_input_names(sources: &[ViewSource<'_>], taken: &BTreeSet<String>) -> InputNames {
    // Ident (component name or Rust ident) → component name.
    let mut component_of: BTreeMap<&str, &str> = BTreeMap::new();
    for source in sources {
        component_of.insert(source.name, source.name);
        for ident in source
            .rust_ident
            .into_iter()
            .chain(source.scoped_keys.iter().copied())
        {
            component_of.entry(ident).or_insert(source.name);
        }
    }
    // `b::Foo` resolves through its scoped key when one is registered, else
    // through the bare ident (as `definition_key` does), but never for an
    // external-crate path (see `bare_fallback`).
    let owner = |ident: &str| {
        component_of
            .get(ident)
            .or_else(|| bare_fallback(ident).and_then(|bare| component_of.get(bare)))
    };
    let filled = named_alone(sources);
    let facts = facts_of(sources, &filled);
    let flat = FlatKinds::of(sources, &filled, &facts);
    // (Only a struct or enum has anything to read.)
    let types = || {
        let named = sources.iter().zip(&facts);
        named.filter_map(|(source, facts)| Some((source.name, facts.as_ref()?)))
    };
    let mut differs: BTreeSet<&str> = types()
        .filter(|(_, facts)| directly_differs(facts, &flat))
        .map(|(name, _)| name)
        .into_set();
    let referenced: Vec<(&str, BTreeSet<String>)> = types()
        .map(|(name, facts)| (name, referenced_idents(facts, taken)))
        .into_list();
    loop {
        let before = differs.len();
        for (name, idents) in &referenced {
            if idents
                .iter()
                .filter_map(|ident| owner(ident))
                .any(|component| differs.contains(component))
            {
                differs.insert(name);
            }
        }
        if differs.len() == before {
            break;
        }
    }

    let mut used = taken.clone();
    let mut names = BTreeMap::new();
    let mut owners = BTreeMap::new();
    for name in differs {
        let input = free_input_name(name, &used);
        used.insert(input.clone());
        if !name.contains("::") {
            owners.insert(input.clone(), name.to_string());
        }
        names.insert(name.to_string(), input);
    }
    for source in sources {
        for ident in source
            .rust_ident
            .into_iter()
            .chain(source.scoped_keys.iter().copied())
        {
            if component_of
                .get(ident)
                .is_none_or(|owner| *owner == source.name)
                && let Some(input) = names.get(source.name).cloned()
            {
                names.entry(ident.to_string()).or_insert(input);
            }
        }
    }
    let registered = component_of.keys().map(|key| (*key).to_string()).into_set();
    Arc::new(InputMap {
        names,
        owners,
        registered,
    })
}

/// The definition a use of each of `sources` without arguments means, where it is
/// not the one written ([`with_default_arguments`]): what its component documents.
fn named_alone(sources: &[ViewSource<'_>]) -> Vec<Option<Box<syn::Item>>> {
    let filled = |source: &ViewSource<'_>| with_default_arguments(source.item).map(Box::new);
    sources.iter().map(filled).into_list()
}

/// The facts of `sources` as their components document them ([`named_alone`]).
fn facts_of<'a>(
    sources: &[ViewSource<'a>],
    filled: &'a [Option<Box<syn::Item>>],
) -> Vec<Option<ItemFacts<'a>>> {
    let items = sources.iter().zip(filled);
    items
        .map(|(source, filled)| ItemFacts::of(filled.as_deref().unwrap_or(source.item)))
        .into_list()
}

/// `{name}Input`, or `{name}Input2`, `{name}Input3`, ... when taken.
fn free_input_name(name: &str, used: &BTreeSet<String>) -> String {
    let base = format!("{name}Input");
    if !used.contains(&base) {
        return base;
    }
    // `used.len() + 2` candidates cannot all be taken.
    (2..=used.len() + 2)
        .map(|n| format!("{base}{n}"))
        .find(|candidate| !used.contains(candidate))
        .unwrap_or(base)
}

/// The container is documented through a different type per direction
/// (`#[serde(into = "A")]` without a matching `from` / `try_from`, …), or through
/// one whose schema differs per side.
fn container_override_differs(item: &ItemFacts<'_>, flat: &FlatKinds) -> bool {
    match (
        item.container_override(SerdeSide::Serialize),
        item.container_override(SerdeSide::Deserialize),
    ) {
        (None, None) => false,
        (Some(output), Some(input)) => {
            output.to_token_stream().to_string() != input.to_token_stream().to_string()
                || type_view_differs(input, &|path| flat.claims(path))
        }
        _ => true,
    }
}

/// The field's documented schema or `required`-ness differs per direction
/// because of a custom serde function: its documented shape differs per side
/// (see [`codec_differs`]), or an `Option` with `skip_serializing_if` read
/// through a custom function is required on input (serde no longer defaults
/// it to `None` when absent) while the response may omit it. Without a skip
/// the response always writes the `Option`, so both views require it.
fn field_codec_differs(field: &FieldFacts<'_>, absent_is_none: bool) -> bool {
    codec_differs(field)
        || (field.keys.codec.deserialize && field.keys.skip.skip_serializing_if && absent_is_none)
}

/// A field's custom serde codec documents a different type per side: no
/// `value_type` overrides it and the response and request views document
/// different types (see `wire_override::codec_wire`).
fn codec_differs(field: &FieldFacts<'_>) -> bool {
    let codec = field.keys.codec;
    // Without a custom function on either side both views document the Rust
    // type itself (`codec_wire` is `RustType` on both): the same tokens.
    if !(codec.serialize || codec.deserialize) {
        return false;
    }
    // `#[schema(any)]` documents `{}` on both sides, whatever the codec.
    field.value_type.is_none()
        && !field.any
        && documented_tokens(field.field, codec, SerdeSide::Serialize)
            != documented_tokens(field.field, codec, SerdeSide::Deserialize)
}

/// The type's own attributes make its request view differ. `flat` classifies
/// the types a flattened member may name (see [`FlatKinds`]).
fn directly_differs(item: &ItemFacts<'_>, flat: &FlatKinds) -> bool {
    container_override_differs(item, flat)
        || match &item.members {
            Members::Struct { fields, facts } => struct_differs(item, fields, facts, flat),
            Members::Enum(variants) => enum_differs(item, variants, flat),
        }
}

/// What a flattened member does with the keys serde buffered for it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum FlatKind {
    /// Reads EVERY buffered key: a map, or a struct flattening one.
    Map,
    /// Reads only its own keys but leaves them in the buffer (see
    /// [`FlatRead::Leaves`]); `known_keys` as there.
    Leaves { known_keys: bool },
    /// Takes ONE of its keys (an externally tagged enum's variant key, or the
    /// tag and content of an adjacently tagged one) and leaves the rest of
    /// the buffer: under `deny_unknown_fields` the request view lists those
    /// keys (see `struct_schema::flatten`).
    Variant,
}

/// How a generic item reads its own type parameter `position` (counted among
/// its type and const parameters): a newtype / transparent wrapper reads like
/// its argument (`W<X>` reads like `X`); a named struct flattening the
/// parameter reads every key when its argument does, and otherwise leaves them
/// in the buffer (`named`).
#[derive(Clone, Copy)]
struct ParamUse {
    position: usize,
    named: bool,
}

/// The [`FlatKind`] of every documented item whose flattened form reads every
/// buffered key or leaves its keys behind — directly, through a flattened
/// member (a struct flattening a map reads every key), or through a newtype /
/// transparent wrapper (transitively).
///
/// Items are indexed by their position among the sources. A type path names
/// an item the way `definition_key` resolves a type: its scoped key when one
/// item claims it, else its bare ident. A key or ident claimed by several
/// items names none of them, so two documented types sharing a Rust ident
/// never trade kinds.
struct FlatKinds {
    /// Kind of each item (by source index) that reads its flattened keys in
    /// one of these ways.
    kinds: Vec<Option<FlatKind>>,
    /// Generic items over one of their own type parameters (by source index),
    /// see [`ParamUse`].
    param_of: BTreeMap<usize, ParamUse>,
    /// Items serde reads as another type (by source index), see
    /// [`read_in_place`](super::struct_schema::read_in_place).
    read_as: BTreeMap<usize, syn::Type>,
    /// Item index claimed by each scoped key (`b::Foo`, `crate::b::Foo`);
    /// `None` when several items claim it.
    scoped: BTreeMap<String, Option<usize>>,
    /// Item index claimed by each bare Rust ident; `None` when several items
    /// declare it.
    bare: BTreeMap<String, Option<usize>>,
}

/// Record that the item at `index` claims `key`; a second claimant by another
/// item makes the key ambiguous.
fn claim(claims: &mut BTreeMap<String, Option<usize>>, key: &str, index: usize) {
    claims
        .entry(key.to_string())
        .and_modify(|claimed| {
            if *claimed != Some(index) {
                *claimed = None;
            }
        })
        .or_insert(Some(index));
}

/// The Rust ident of a struct or enum (the only items that read keys).
fn item_ident(item: &syn::Item) -> Option<String> {
    match item {
        syn::Item::Struct(item) => Some(ident_text(&item.ident)),
        syn::Item::Enum(item) => Some(ident_text(&item.ident)),
        _ => None,
    }
}

impl FlatKinds {
    /// The kinds of `sources`, whose `facts` were read once: of the `filled`
    /// definition where the parameters have defaults.
    fn of(
        sources: &[ViewSource<'_>],
        filled: &[Option<Box<syn::Item>>],
        facts: &[Option<ItemFacts<'_>>],
    ) -> Self {
        let mut flat = Self {
            kinds: vec![None; sources.len()],
            param_of: BTreeMap::new(),
            read_as: BTreeMap::new(),
            scoped: BTreeMap::new(),
            bare: BTreeMap::new(),
        };
        for (index, (source, facts)) in sources.iter().zip(facts).enumerate() {
            for key in &source.scoped_keys {
                claim(&mut flat.scoped, key, index);
            }
            if let Some(ident) = item_ident(source.item) {
                claim(&mut flat.bare, &ident, index);
            }
            // What arguments of a use change is read off the definition as written.
            let written = filled[index].as_ref();
            let written = written.and_then(|_| ItemFacts::of(source.item));
            let written = written.as_ref().or(facts.as_ref());
            if let Some(param) = written.and_then(own_param) {
                flat.param_of.insert(index, param);
            }
            if let Some(ty) = written.and_then(ItemFacts::read_in_place) {
                flat.read_as.insert(index, ty.clone());
            }
        }
        loop {
            let mut changed = false;
            for (index, facts) in facts.iter().enumerate() {
                let Some(kind) = facts.as_ref().and_then(|facts| flat.item_kind(facts)) else {
                    continue;
                };
                // Monotone: a kind, once found, only ever grows to `Map`, so a
                // cycle or a collision cannot make the fixpoint oscillate.
                let slot = &mut flat.kinds[index];
                if slot.is_none() || (kind == FlatKind::Map && *slot != Some(FlatKind::Map)) {
                    *slot = Some(kind);
                    changed = true;
                }
            }
            if !changed {
                return flat;
            }
        }
    }

    /// The item a type path names (see the type docs). The bare ident is not
    /// consulted for an external-crate path (as [`Self::claims`] does).
    fn resolve(&self, path: &syn::Path) -> Option<usize> {
        let scoped = lookup_key(path).and_then(|key| self.scoped.get(&key).copied().flatten());
        scoped.or_else(|| {
            if is_external_crate_path(path) {
                return None;
            }
            let ident = ident_text(&path.segments.last()?.ident);
            self.bare.get(&ident).copied().flatten()
        })
    }

    /// Whether a documented item claims the name `path` names (its scoped
    /// key, or its bare ident, even when several items claim it).
    fn claims(&self, path: &syn::Path) -> bool {
        lookup_key(path).is_some_and(|key| self.scoped.contains_key(&key))
            || (!is_external_crate_path(path)
                && path
                    .segments
                    .last()
                    .is_some_and(|segment| self.bare.contains_key(&ident_text(&segment.ident))))
    }

    /// Whether serde reads a missing `ty` as `None`.
    fn absent_is_none(&self, ty: &syn::Type) -> bool {
        reads_missing_as_none(ty, &|path| self.claims(path), &|path| {
            // (The path is resolved only when there is an item to find.)
            let items = (!self.read_as.is_empty()).then_some(&self.read_as)?;
            items.get(&self.resolve(path)?).cloned()
        })
    }

    /// An item's kind: a struct is a map when any flattened member reads
    /// every key.
    /// (Only a struct or enum reads keys, see [`ItemFacts::of`]; its own type
    /// parameters are opaque.)
    fn item_kind(&self, facts: &ItemFacts<'_>) -> Option<FlatKind> {
        if facts
            .flattened()
            .any(|field| self.type_kind(field.member().0, facts.generics) == Some(FlatKind::Map))
        {
            return Some(FlatKind::Map);
        }
        match facts.read() {
            FlatRead::Takes => {
                matches!(facts.members, Members::Enum(_)).then_some(FlatKind::Variant)
            }
            FlatRead::Leaves { known_keys } => Some(FlatKind::Leaves { known_keys }),
            FlatRead::Through(ty) => self.type_kind(ty, facts.generics),
        }
    }

    /// The kind of `ty`, written in the scope of `generics`: a bare name that is
    /// one of those type parameters is opaque (never a documented item of that
    /// name).
    fn type_kind(&self, ty: &syn::Type, generics: &syn::Generics) -> Option<FlatKind> {
        // serde reads an `Option` through the buffer too (`visit_some` on the
        // flat deserializer), so `Option<X>` reads what `X` reads. Wrappers and
        // options nest (`Box<Option<Box<X>>>`, `Option<Option<X>>`), so both
        // are peeled to a fixpoint.
        let mut ty = ty;
        while let Some(inner) = option_inner(peel(ty)) {
            ty = inner;
        }
        let ty = peel(ty);
        if is_type_param(ty, generics) {
            return None;
        }
        let syn::Type::Path(path) = ty else {
            return None;
        };
        // A documented item claiming the name is that item, not the std map of
        // the same name (a local `struct Map` is no `HashMap`).
        if !self.claims(&path.path) && is_map_type(ty) {
            return Some(FlatKind::Map);
        }
        // `serde_json::Value` reads through `deserialize_any`, which leaves every
        // buffered key in place (`FlatRead::Leaves`).
        if is_external_json_value(&path.path) {
            return Some(FlatKind::Leaves { known_keys: false });
        }
        let index = self.resolve(&path.path)?;
        if let Some(&param) = self.param_of.get(&index)
            && let syn::PathArguments::AngleBracketed(args) = &path.path.segments.last()?.arguments
        {
            // `W<X>` over its own parameter reads what `X` reads (see `ParamUse`).
            // A const argument (`3`, or an identifier parsed as a type) still
            // takes a position: only lifetimes are left out of the list.
            let argument = args
                .args
                .iter()
                .filter(|arg| !matches!(arg, syn::GenericArgument::Lifetime(_)))
                .nth(param.position)
                .and_then(|arg| {
                    if let syn::GenericArgument::Type(ty) = arg {
                        Some(ty)
                    } else {
                        None
                    }
                })?;
            let kind = self.type_kind(argument, generics);
            return if param.named {
                // Its flattened parameter is the only member read from the
                // buffer: every key is read only when `X` reads every key.
                Some(if kind == Some(FlatKind::Map) {
                    FlatKind::Map
                } else {
                    FlatKind::Leaves { known_keys: true }
                })
            } else {
                kind
            };
        }
        self.kinds.get(index).copied().flatten()
    }
}

/// The type parameter a generic item's flattened read goes through: the field
/// of a newtype / transparent wrapper, or the one flattened member typed by a
/// parameter of a named struct (`struct Holds<T> { id: u8, #[serde(flatten)] x:
/// T }`, also with another flattened member beside it).
fn own_param(item: &ItemFacts<'_>) -> Option<ParamUse> {
    match item.read() {
        FlatRead::Through(ty) => type_param_index(ty, item.generics).map(|position| ParamUse {
            position,
            named: false,
        }),
        FlatRead::Leaves { known_keys: true } => {
            // The one flattened member typed by a parameter. Other read members
            // (`Base` beside `T`) take their own keys, and the parameter reads
            // the rest; two parameter members have no single argument.
            let mut params = item
                .flattened()
                .filter_map(|field| type_param_index(field.member().0, item.generics));
            let (Some(position), None) = (params.next(), params.next()) else {
                return None;
            };
            Some(ParamUse {
                position,
                named: true,
            })
        }
        FlatRead::Takes | FlatRead::Leaves { known_keys: false } => None,
    }
}

/// A struct reads differently than it writes (container `default`, sided
/// `rename_all`, or a field that differs).
fn struct_differs(
    item: &ItemFacts<'_>,
    fields: &syn::Fields,
    facts: &[FieldFacts<'_>],
    flat: &FlatKinds,
) -> bool {
    match fields {
        syn::Fields::Named(_) => {}
        syn::Fields::Unnamed(_) => return tuple_differs(facts, item.keys.default.is_some(), flat),
        syn::Fields::Unit => return false,
    }
    // serde writes a struct `tag` but never reads it (see `struct_schema`);
    // a serialize-side `value_type` / `into` hides it from the response view.
    if item.keys.tag.is_some() && item.container_override(SerdeSide::Serialize).is_none() {
        return true;
    }
    if facts.is_empty() {
        return false;
    }
    let owner_serializes = derives_serialize(item.attrs);
    // The response view names fields as the struct's `Serialize` writes them
    // (see `struct_schema`): serde's own `rename_all` when it derives it.
    let response_rename_all = if owner_serializes {
        item.keys.serde_rename_all(SerdeSide::Serialize)
    } else {
        item.keys.rename_all(SerdeSide::Serialize)
    };
    if item.keys.default.is_some()
        || response_rename_all != item.keys.rename_all(SerdeSide::Deserialize)
    {
        return true;
    }
    facts
        .iter()
        .any(|field| field_differs(field, owner_serializes, flat))
        || flatten_differs(facts, item.generics, item.keys.deny_unknown_fields, flat)
}

/// A named field reads differently than it writes.
fn field_differs(facts: &FieldFacts<'_>, owner_serializes: bool, flat: &FlatKinds) -> bool {
    let (field, keys) = (facts.field, &facts.keys);
    let skip = keys.skip;
    if skip.fully_skipped() {
        return false;
    }
    if skip.skip_deserializing || skip.skip_serializing {
        return true;
    }
    // serde fills the missing key with `None` (unless a codec reads it).
    let absent_is_none = flat.absent_is_none(&field.ty);
    field_codec_differs(facts, absent_is_none)
            || field_type_differs(facts, flat)
            || keys.default.is_some()
            || crate::multipart_impl::has_form_data_default(&field.attrs)
            || !keys.aliases.is_empty()
            || facts.refuses_none
            // `required` differs: a `skip_serializing_if` field may be
            // omitted from output but is a required key on input (serde has
            // no default to fill it in), and an `Option` is always written
            // (as `null`) but may be omitted on input — unless a custom
            // deserializer reads it (serde then requires it, see
            // [`field_codec_differs`]). An `Option` with a predicate is
            // optional on both sides — and with `Option::is_none` never `null`
            // on output, while input accepts `null`. A flattened `Option` has
            // no key of its own (see [`flatten_differs`]).
            || (skip.skip_serializing_if && (keys.flatten || !absent_is_none))
            || (absent_is_none
                && (!skip.skip_serializing_if
                    || (keys.skips_none && is_option_type(strip_type_groups(&field.ty))))
                && !keys.codec.deserialize
                && !keys.flatten)
            || sided_differs(|side| keys.field_rename(side, owner_serializes))
}

/// A tuple-struct / tuple-variant position reads differently than it
/// writes: skipped on one side only (the array length differs), a
/// serialize-side custom serde function, a type whose schema differs per side,
/// or an `Option` garde refuses as `None`.
fn positional_differs(field: &FieldFacts<'_>, flat: &FlatKinds) -> bool {
    let skip = field.keys.skip;
    !skip.fully_skipped()
        && (skip.skip_serializing != skip.skip_deserializing
            || codec_differs(field)
            || field.refuses_none
            || field_type_differs(field, flat))
}

/// A tuple struct / tuple variant reads differently than it writes: a
/// position differs, or — for a real tuple (two or more declared fields;
/// serde reads one field as a newtype, never as an array) — a position (or
/// the tuple struct, `container_default`) has a `#[serde(default)]`, which
/// lets the trailing array items be omitted, or a `skip_serializing_if`
/// (the response omits that item and shifts the rest left; serde still
/// reads every position, see `struct_schema::tuple_fields_schema`).
fn tuple_differs(fields: &[FieldFacts<'_>], container_default: bool, flat: &FlatKinds) -> bool {
    fields.iter().any(|field| positional_differs(field, flat))
        || (fields.len() > 1
            && (container_default
                || fields.iter().any(|field| {
                    let skip = field.keys.skip;
                    field.read_on_input()
                        && (field.keys.default.is_some()
                            || (skip.skip_serializing_if && !skip.skip_serializing))
                })))
}

/// A one-sided variant-level `serialize_with` / `deserialize_with`
/// without `#[schema(value_type)]`.
fn one_sided_codec(variant: &VariantFacts<'_>) -> bool {
    let codec = variant.keys.codec;
    codec.serialize != codec.deserialize
        && extract_schema_constraints(&variant.variant.attrs)
            .value_type
            .is_none()
}

/// The schema the field documents differs per side. A `value_type` decides it
/// alone (the Rust type is not read at all); `#[schema(any)]` documents `{}` on
/// both sides; otherwise the field's own type decides.
fn field_type_differs(field: &FieldFacts<'_>, flat: &FlatKinds) -> bool {
    let local = |path: &syn::Path| flat.claims(path);
    field.value_type.as_ref().map_or_else(
        || !field.any && type_view_differs(&field.field.ty, &local),
        |value_type| type_view_differs(&value_type.0, &local),
    )
}

/// Whether `ty` names a std type whose schema differs per side:
/// `HashSet` / `BTreeSet` (`uniqueItems` only on output — serde silently
/// drops duplicates when reading), `std::time::Duration` (also read from
/// a `[secs, nanos]` array) and `Decimal` (also read from a JSON number).
/// `local` tells whether a documented item claims a path's name: such a path
/// is that item, so the std-name heuristic does not apply to it. `Duration`
/// is matched by its full `std::time` path only.
pub fn type_view_differs(ty: &syn::Type, local: &dyn Fn(&syn::Path) -> bool) -> bool {
    struct Visitor<'a> {
        differs: bool,
        local: &'a dyn Fn(&syn::Path) -> bool,
    }
    impl Reader<'_> for Visitor<'_> {
        fn read(&mut self, node: Node<'_>) {
            if let Node::Path(path) = node {
                let std_name = path.segments.last().is_some_and(|segment| {
                    matches!(
                        ident_text(&segment.ident).as_str(),
                        "HashSet" | "BTreeSet" | "Decimal"
                    )
                });
                self.differs |= (std_name && !(self.local)(path))
                    || super::type_schema::is_std_duration_path(path);
            }
            walk(self, node);
        }
    }
    let mut visitor = Visitor {
        differs: false,
        local,
    };
    visitor.read(Node::Type(ty));
    visitor.differs
}

/// `extract` yields a different value per serde direction.
fn sided_differs<T: PartialEq>(extract: impl Fn(SerdeSide) -> T) -> bool {
    extract(SerdeSide::Serialize) != extract(SerdeSide::Deserialize)
}

/// An enum reads differently than it writes: one-sided `rename_all` /
/// `rename_all_fields` / `serde_repr`, a variant that is only skipped in one
/// direction, renamed per direction, aliased, a `#[serde(other)]` catch-all
/// (any unknown name reads as it), converted by a one-sided custom serde
/// function, a variant field (or flattened member) that differs like a
/// struct's does, or an adjacently tagged `Option` newtype variant (its
/// content key may be omitted on input, see
/// `representations::parse_adjacently_tagged_enum`).
fn enum_differs(item: &ItemFacts<'_>, variants: &[VariantFacts<'_>], flat: &FlatKinds) -> bool {
    if sided_differs(|side| item.keys.rename_all(side))
        || item.keys.rename_all_fields.differs()
        || sided_differs(|side| derives_serde_repr(item.attrs, side))
    {
        return true;
    }
    let repr = item.keys.enum_repr();
    let adjacently_tagged = matches!(repr, SerdeEnumRepr::AdjacentlyTagged { .. });
    if matches!(repr, SerdeEnumRepr::ExternallyTagged) && mixes_unit_and_data(variants) {
        return true;
    }
    variants.iter().any(|variant| {
        let VariantFacts { keys, fields, .. } = variant;
        let skip = keys.skip;
        // A variant skipped in both directions is in neither view: its renames,
        // aliases and fields cannot make the enum differ.
        !skip.fully_skipped()
            && (skip.skip_serializing != skip.skip_deserializing
                || skip.other
                || !keys.aliases.is_empty()
                || one_sided_codec(variant)
                || sided_differs(|side| keys.field_rename(side, false))
                || sided_differs(|side| keys.rename_all(side))
                || match &variant.variant.fields {
                    syn::Fields::Named(_) => {
                        // Enum variant fields: the enum's own `Serialize` derive
                        // is not read here (see `variant::WireVariant::struct_fields`).
                        fields.iter().any(|field| field_differs(field, false, flat))
                            || flatten_differs(
                                fields,
                                item.generics,
                                item.keys.deny_unknown_fields,
                                flat,
                            )
                    }
                    syn::Fields::Unnamed(_) => {
                        // A newtype skipped on input is a unit there: no content key.
                        tuple_differs(fields, false, flat)
                            || (adjacently_tagged
                                && fields.len() == 1
                                && !keys.codec.deserialize
                                && fields[0].read_on_input()
                                && flat.absent_is_none(&fields[0].field.ty))
                    }
                    // A content key a unit variant with a `deserialize_with` may omit.
                    syn::Fields::Unit => adjacently_tagged && keys.codec.deserialize,
                })
    })
}

/// The externally tagged variants serde reads (not `#[serde(untagged)]`,
/// not skipped on input) mix unit and data variants: the request view then
/// also accepts each unit variant in the map form `{"Name": null}`
/// (`representations::parse_externally_tagged_enum`), which the response
/// view never writes. An all-unit enum stays a plain string enum in both
/// views (see `unit::parse_unit_enum_to_schema`).
fn mixes_unit_and_data(variants: &[VariantFacts<'_>]) -> bool {
    let (mut unit, mut data) = (false, false);
    for variant in variants {
        let keys = &variant.keys;
        if keys.skip.skipped_on(SerdeSide::Deserialize) || keys.untagged {
            continue;
        }
        // A unit variant with a `deserialize_with` is read as a newtype, and a
        // newtype skipped on input is read as a unit (serde's `effective_style`).
        let unit_style = match &variant.variant.fields {
            syn::Fields::Unit => true,
            syn::Fields::Unnamed(_) => {
                variant.fields.len() == 1 && !variant.fields[0].read_on_input()
            }
            syn::Fields::Named(_) => false,
        };
        if unit_style && !keys.codec.deserialize {
            unit = true;
        } else {
            data = true;
        }
    }
    unit && data
}

mod facts;
use facts::{FieldFacts, ItemFacts, Members, VariantFacts};
mod flat_keys;
pub(in crate::parser::schema) use flat_keys::{FlatRead, flat_read};
use flat_keys::{flatten_differs, is_map_type, is_type_param, type_param_index};
mod idents;
use idents::{collect_idents, referenced_idents};
mod input_map;
pub use input_map::InputMap;

#[cfg(test)]
mod test_support;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_external;
#[cfg(test)]
mod tests_groups;
#[cfg(test)]
mod tests_raw;

#[cfg(test)]
mod tests_relation_scoped;

#[cfg(test)]
mod tests_field_type;
#[cfg(test)]
mod tests_flat_params;
