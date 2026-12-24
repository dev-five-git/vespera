//! `serde_repr` detection for `#[derive(Schema)]` enums.
//!
//! rustc hands a derive macro its item WITHOUT the `#[derive(..)]` attribute
//! that invoked it, so in `#[derive(Serialize_repr, Deserialize_repr, Schema)]`
//! the `serde_repr` derives are invisible to `Schema`. They decide the wire
//! shape (the integer discriminant instead of the variant name), so the
//! enum's derive attributes are looked up in its source file and the
//! `serde_repr` ones are copied into the stored definition, where the schema
//! parser reads them (`enum_schema::unit::derives_serde_repr`).
//!
//! Known limit (R48-SM0-L2): the declarations index reads only the file's
//! syntactic items. A declaration written only inside a `macro_rules!` body
//! (`#[derive(Serialize_repr, Deserialize_repr, Schema)]` produced by a macro)
//! has no entry, so its `serde_repr` derives and `Multipart` bare `Vec`
//! defaults are not seen: the stored schema then documents the variant names
//! and a required part. Write such a declaration out in the source file.

use crate::gather::Gather as _;
use proc_macro2::{LineColumn, Span, TokenTree};

use super::checked::SerdeKeys;
use crate::schema_assertions::ItemSite;
use crate::tree_walk::{Node, Reader, walk};

const SERDE_REPR_DERIVES: [&str; 2] = ["Serialize_repr", "Deserialize_repr"];

/// Writes into `input` what the derives of its source declaration (at `site`, invisible to
/// `Schema`) mean for its wire shape. `keys` are the serde keys of its container.
///
/// - An enum gets the `serde_repr` derives the declaration carries
///   (`#[derive(Serialize_repr)]` / `#[derive(Deserialize_repr)]`).
/// - A struct gets the `serde::Serialize` one: its response view reads it
///   (`extract::derives_serialize`).
/// - The `Vec<T>` fields of a `#[derive(Multipart)]` struct without a default of their own
///   get `#[form_data(default)]`. The Multipart derive reads "no parts" as `[]`, so the
///   request schema must not list them as `required` (the schema parser reads that
///   attribute). A container `#[serde(default)]` / `default = "fn"` fills a missing part
///   with its own value instead (R62-SMB0-1), so no field twin is stored then: a
///   `schema_type!` copy of one would default the part to `[]`, and the container default
///   already keeps the parts optional.
pub(super) fn add_source_derives(input: &mut syn::DeriveInput, keys: SerdeKeys, site: &ItemSite) {
    let Some(source) = source_declaration(input, site) else {
        return;
    };
    let copied: &[&str] = match &mut input.data {
        syn::Data::Struct(data) => {
            let container_default = || {
                keys.has(SerdeKeys::DEFAULT)
                    && crate::parser::extract_default(&input.attrs).is_some()
            };
            if source.derives("Multipart") && !container_default() {
                default_vec_parts(&mut data.fields);
            }
            &["Serialize"]
        }
        syn::Data::Enum(_) => &SERDE_REPR_DERIVES,
        syn::Data::Union(_) => &[],
    };
    for name in copied {
        if source.derives(name) && !derives(&input.attrs, name) {
            input.attrs.push(derive_attribute(name));
        }
    }
}

/// Gives the `Vec` parts of a Multipart struct their `#[form_data(default)]` (see
/// [`add_source_derives`]).
fn default_vec_parts(fields: &mut syn::Fields) {
    for field in fields {
        if crate::multipart_impl::is_vec_type(&field.ty)
            && crate::parser::extract_default(&field.attrs).is_none()
            && !crate::multipart_impl::has_form_data_default(&field.attrs)
        {
            // Inserted first: the first `default` key wins, so an explicit
            // `#[form_data(default = false)]` (R35-SM-L1) cannot keep the field
            // required while the derive never requires a `Vec` part.
            field
                .attrs
                .insert(0, syn::parse_quote!(#[form_data(default)]));
        }
    }
}

/// `#[derive(name)]`, made of its nodes: nearly every struct gets one, and a quoted
/// attribute is parsed back from the tokens of these.
fn derive_attribute(name: &str) -> syn::Attribute {
    let ident = |name: &str| syn::Ident::new(name, Span::call_site());
    syn::Attribute {
        pound_token: syn::token::Pound::default(),
        style: syn::AttrStyle::Outer,
        bracket_token: syn::token::Bracket::default(),
        meta: syn::Meta::List(syn::MetaList {
            path: ident("derive").into(),
            delimiter: syn::MacroDelimiter::Paren(syn::token::Paren::default()),
            tokens: TokenTree::Ident(ident(name)).into(),
        }),
    }
}

/// The error for an input whose source declaration cannot be picked out: its
/// span reports no line (`ident_position` is `None`, see there), and
/// its file holds other same-named declarations whose serde / Multipart
/// derives differ (R23-SM1). Copying one candidate's derives would silently
/// give the wrong wire shape, so the derive refuses instead. Same-named items
/// with equal derives are not an error (one answer serves them all).
pub(super) fn ambiguous_declaration(
    input: &syn::DeriveInput,
    site: &ItemSite,
) -> Option<syn::Error> {
    if site.position().is_some() {
        return None;
    }
    let ident = input.ident.to_string();
    let mut candidates = candidates(input, &ident, site);
    let first = candidates.next()?;
    candidates
        .any(|candidate| candidate.derives != first.derives)
        .then(|| {
            syn::Error::new(
                input.ident.span(),
                format!(
                    "`{ident}` is declared more than once in this file with different serde / Multipart derives, and the compiler does not report which declaration this is: give the declarations distinct names, or move them to separate files"
                ),
            )
        })
}

/// The declarations of the file of `site` that may be `input`'s: those of its kind and
/// name (`ident`).
fn candidates<'s>(
    input: &syn::DeriveInput,
    ident: &str,
    site: &'s ItemSite,
) -> impl Iterator<Item = &'s Declaration> {
    let is_struct = is_struct(input);
    site.declarations()
        .iter()
        .filter(move |declaration| declaration.is(is_struct, ident))
}

const fn is_struct(input: &syn::DeriveInput) -> bool {
    matches!(input.data, syn::Data::Struct(_))
}

/// THE source declaration of `input`, `None` for one a `macro_rules!` body produced (it is
/// not in the index, the known limit in the module docs, R48-SM0-L2).
///
/// Same-named enums may live in different inline `mod`s (or fn bodies) of one
/// file, so the declaration is matched by the ident's position; when no
/// declaration sits there (the item moved under a long-lived proc-macro
/// server), a single same-named enum is still unambiguous.  Several candidates
/// and no positional match → `None` (never borrow another enum's derives). Without
/// a reported position, several still give one answer when they agree on the
/// derives (see [`ambiguous_declaration`]).
fn source_declaration<'s>(input: &syn::DeriveInput, site: &'s ItemSite) -> Option<&'s Declaration> {
    let declarations = site.declarations();
    let ident = input.ident.to_string();
    let position = site.position();
    // The usual case, found by position: the declarations are in source order.
    if let Some(at) = position
        && let Ok(index) = declarations.binary_search_by_key(&at, |found| found.position)
        && declarations[index].is(is_struct(input), &ident)
    {
        return Some(&declarations[index]);
    }
    let mut found = candidates(input, &ident, site);
    let first = found.next()?;
    let mut others = found.peekable();
    let unambiguous = others.peek().is_none()
        || (position.is_none() && others.all(|other| other.derives == first.derives));
    unambiguous.then_some(first)
}

/// Every derive a [`Declaration`] records.
const KNOWN_DERIVES: [&str; 4] = [
    "Serialize_repr",
    "Deserialize_repr",
    "Multipart",
    "Serialize",
];

/// One enum / struct declaration of a file.
#[cfg_attr(test, derive(Debug))]
pub struct Declaration {
    is_struct: bool,
    ident: String,
    /// The ident's position.
    position: LineColumn,
    /// Its derives among [`KNOWN_DERIVES`], in that order.
    derives: Vec<&'static str>,
}

impl Declaration {
    /// The struct (else enum) `ident` whose name stands at `position`, with the derives
    /// `for_each` hands over.
    pub fn new(
        is_struct: bool,
        ident: &str,
        position: LineColumn,
        for_each: impl FnOnce(&mut dyn FnMut(&str)),
    ) -> Self {
        let mut listed: Vec<&str> = Vec::new();
        for_each(&mut |derive| {
            listed.extend(KNOWN_DERIVES.iter().filter(|known| derive == **known));
        });
        let known = KNOWN_DERIVES.into_iter();
        Self {
            is_struct,
            ident: ident.to_owned(),
            position,
            derives: known.filter(|known| listed.contains(known)).into_list(),
        }
    }

    /// The position of its name.
    pub const fn position(&self) -> LineColumn {
        self.position
    }

    /// Whether it declares a struct (else an enum) called `ident`.
    fn is(&self, is_struct: bool, ident: &str) -> bool {
        self.is_struct == is_struct && self.ident == ident
    }

    /// Whether it derives `name`.
    fn derives(&self, name: &str) -> bool {
        self.derives.contains(&name)
    }
}

/// Every enum / struct declaration of `items` (a parse with proc-macro2's fallback
/// forced, so its spans carry real positions: compiler spans of re-parsed text all
/// point at the call site), at any depth, with its [`KNOWN_DERIVES`]; `place` gives the
/// position in the file of one in the parsed text.
///
/// They are kept with the file's bindings (`schema_assertions`, `collector_memo`) while
/// the file is unchanged: every enum / `Multipart` struct derive of a file otherwise
/// read it again.
pub fn declarations_of(
    items: &[syn::Item],
    place: &dyn Fn(LineColumn) -> LineColumn,
) -> Vec<Declaration> {
    let mut finder = Finder(Vec::new(), place);
    for item in items {
        finder.read(Node::Item(item));
    }
    finder.0
}

/// The declarations [`declarations_of`] has found, and its `place`.
struct Finder<'a>(Vec<Declaration>, &'a dyn Fn(LineColumn) -> LineColumn);

impl Finder<'_> {
    fn record(&mut self, ident: &syn::Ident, attrs: &[syn::Attribute], is_struct: bool) {
        let position = (self.1)(ident.span().start());
        let declaration = Declaration::new(is_struct, &ident.to_string(), position, |visit| {
            for_each_derive(attrs, visit);
        });
        self.0.push(declaration);
    }
}

impl Reader<'_> for Finder<'_> {
    fn read(&mut self, node: Node<'_>) {
        if let Node::Item(syn::Item::Enum(item)) = node {
            self.record(&item.ident, &item.attrs, false);
        } else if let Node::Item(syn::Item::Struct(item)) = node {
            self.record(&item.ident, &item.attrs, true);
        }
        walk(self, node);
    }
}

/// Whether a `#[derive(..)]` among `attrs` names `name` (see [`for_each_derive`]).
fn derives(attrs: &[syn::Attribute], name: &str) -> bool {
    let mut found = false;
    for_each_derive(attrs, &mut |derive| found |= derive == name);
    found
}

/// Hands `visit` the name of every derive `attrs` list (the last segment of its path),
/// also inside a `#[cfg_attr(pred, derive(..))]` whose predicate is not known to
/// be false (M2, round 18: such a derive used to be missed).
pub fn for_each_derive(attrs: &[syn::Attribute], visit: &mut dyn FnMut(&str)) {
    for attr in attrs {
        for_each_meta_derive(&attr.meta, visit);
    }
}

/// [`for_each_derive`] for one attribute body (`derive(..)` / `cfg_attr(..)`).
fn for_each_meta_derive(meta: &syn::Meta, visit: &mut dyn FnMut(&str)) {
    let syn::Meta::List(list) = meta else {
        return;
    };
    if list.path.is_ident("derive") {
        let _ = list.parse_nested_meta(|meta| {
            if let Some(last) = meta.path.segments.last() {
                visit(&last.ident.to_string());
            }
            Ok(())
        });
    } else if list.path.is_ident("cfg_attr")
        && let Ok((predicate, metas)) = list.parse_args_with(parse_cfg_attr)
        && !crate::schema_macro::cfg_eval::statically_false(&predicate)
    {
        for meta in &metas {
            for_each_meta_derive(meta, visit);
        }
    }
}

/// The `pred, a, b` of a `cfg_attr(..)`.
fn parse_cfg_attr(
    input: syn::parse::ParseStream<'_>,
) -> syn::Result<(
    crate::schema_macro::cfg_eval::Predicate,
    syn::punctuated::Punctuated<syn::Meta, syn::Token![,]>,
)> {
    let predicate = input.parse()?;
    input.parse::<syn::Token![,]>()?;
    let metas = syn::punctuated::Punctuated::parse_terminated(input)?;
    Ok((predicate, metas))
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use rstest::rstest;

    use super::*;

    /// The site of `input` in the file at `path`.
    fn site(input: &syn::DeriveInput, path: Option<&Path>) -> ItemSite {
        path.map_or_else(ItemSite::default, |path| {
            let position = crate::schema_impl::ident_position(&input.ident);
            ItemSite::of(&input.ident.to_string(), position, path)
        })
    }

    /// `input` with what the file at `path` adds to it, `None` when that is nothing.
    fn added(input: &syn::DeriveInput, path: Option<&Path>) -> Option<syn::DeriveInput> {
        let mut copy = input.clone();
        add_source_derives(&mut copy, SerdeKeys::of(&input.attrs), &site(input, path));
        (copy != *input).then_some(copy)
    }

    #[rstest]
    #[case::both(
        "#[derive(Serialize_repr, Deserialize_repr, Schema)] #[repr(u8)] enum E { A }",
        &["Serialize_repr", "Deserialize_repr"]
    )]
    #[case::qualified_serialize_only(
        "#[derive(serde_repr::Serialize_repr, Schema)] #[repr(u8)] enum E { A }",
        &["Serialize_repr"]
    )]
    #[case::in_inline_module(
        "struct S; mod m { #[derive(Deserialize_repr, Schema)] #[repr(u8)] enum E { A } }",
        &["Deserialize_repr"]
    )]
    #[case::plain_serde(
        "#[derive(Serialize, Schema)] #[repr(u8)] enum E { A }",
        &[]
    )]
    // M2 (round 18): a `cfg_attr` derive list is read unless its predicate
    // is known to be false; nested `cfg_attr`s too.
    #[case::cfg_attr_derive(
        "#[derive(Schema)] #[non_exhaustive] #[cfg_attr(feature = \"serde\", derive(Serialize_repr, Deserialize_repr))] #[repr(u8)] enum E { A }",
        &["Serialize_repr", "Deserialize_repr"]
    )]
    #[case::nested_cfg_attr_derive(
        "#[derive(Schema)] #[cfg_attr(unix, cfg_attr(all(), derive(Deserialize_repr)))] #[repr(u8)] enum E { A }",
        &["Deserialize_repr"]
    )]
    #[case::false_cfg_attr_derive(
        "#[derive(Schema)] #[cfg_attr(any(), derive(Serialize_repr))] #[cfg_attr(broken_repr)] #[cfg_attr(unix, serde(rename_all = \"x\"))] #[repr(u8)] enum E { A }",
        &[]
    )]
    fn copies_serde_repr_derives_from_source(#[case] source: &str, #[case] expected: &[&str]) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("lib.rs");
        std::fs::write(&path, source).unwrap();
        let input: syn::DeriveInput = syn::parse_str("#[repr(u8)] enum E { A }").unwrap();
        let found: Vec<&str> = added(&input, Some(&path))
            .map(|input| {
                SERDE_REPR_DERIVES
                    .into_iter()
                    .filter(|name| derives(&input.attrs, name))
                    .collect()
            })
            .unwrap_or_default();
        assert_eq!(found, expected);
    }

    /// A derive the input already shows (listed in a later `#[derive]`)
    /// is not added twice.
    #[test]
    fn visible_serde_repr_derive_is_not_duplicated() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("lib.rs");
        std::fs::write(
            &path,
            "#[derive(Schema)] #[derive(Serialize_repr)] #[repr(u8)] enum E { A }",
        )
        .unwrap();
        let input: syn::DeriveInput =
            syn::parse_str("#[derive(Serialize_repr)] #[repr(u8)] enum E { A }").unwrap();
        assert!(added(&input, Some(&path)).is_none());
    }

    /// A struct's `Serialize` derive (invisible to `Schema`) is copied from its
    /// source declaration, and only for a struct that declares it there.
    #[rstest]
    #[case::serialize(
        "#[derive(Serialize, Schema)] struct S { a: u8 }",
        "struct S { a: u8 }",
        true
    )]
    #[case::qualified(
        "#[derive(serde::Serialize, Multipart)] struct S { a: u8 }",
        "struct S { a: u8 }",
        true
    )]
    #[case::deserialize_only(
        "#[derive(Deserialize, Schema)] struct S { a: u8 }",
        "struct S { a: u8 }",
        false
    )]
    #[case::serialize_on_another_struct(
        "#[derive(Serialize, Schema)] struct Other {} struct S { a: u8 }",
        "struct S { a: u8 }",
        false
    )]
    #[case::no_matching_declaration(
        "#[derive(Serialize, Schema)] struct T { a: u8 }",
        "struct S { a: u8 }",
        false
    )]
    #[case::enum_input("#[derive(Serialize, Schema)] enum S { A }", "enum S { A }", false)]
    #[case::union_input(
        "#[derive(Serialize, Schema)] enum S { A }",
        "union S { a: u8 }",
        false
    )]
    #[case::already_derived(
        "#[derive(Serialize, Schema)] struct S { a: u8 }",
        "#[derive(Serialize)] struct S { a: u8 }",
        false
    )]
    fn copies_serialize_derive_from_source(
        #[case] source: &str,
        #[case] input: &str,
        #[case] expected: bool,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("lib.rs");
        std::fs::write(&path, source).unwrap();
        let input: syn::DeriveInput = syn::parse_str(input).unwrap();
        let copied = added(&input, Some(&path));
        assert_eq!(copied.is_some(), expected);
        if let Some(copied) = copied {
            assert!(derives(&copied.attrs, "Serialize"));
        }
    }

    #[test]
    fn serialize_derive_needs_a_call_site_file() {
        let input: syn::DeriveInput = syn::parse_str("struct S { a: u8 }").unwrap();
        assert!(added(&input, None).is_none());
    }

    /// The enum `nth` (0-based) named `E` in `source`, as a derive input whose
    /// ident keeps its source position.
    fn enum_at(source: &str, nth: usize) -> syn::DeriveInput {
        struct Collect(Vec<syn::ItemEnum>);
        impl Reader<'_> for Collect {
            fn read(&mut self, node: Node<'_>) {
                if let Node::Item(syn::Item::Enum(item)) = node {
                    self.0.push(item.clone());
                }
                walk(self, node);
            }
        }
        let mut collect = Collect(Vec::new());
        collect.read(Node::File(&syn::parse_file(source).unwrap()));
        let mut item = collect.0.swap_remove(nth);
        // rustc hands the derive its item without the invoking `#[derive]`.
        item.attrs.retain(|attr| !attr.path().is_ident("derive"));
        syn::parse2(quote::quote!(#item)).unwrap()
    }

    /// L4: same-named enums in different scopes — each derive input gets
    /// the `serde_repr` derives of ITS declaration (matched by position),
    /// never those of the first same-named enum.
    #[rstest]
    #[case::second_has_no_repr(
        "mod a { #[derive(Serialize_repr, Schema)] #[repr(u8)] enum E { A } }\nmod b { #[derive(Serialize, Schema)] enum E { A } }",
        1,
        &[]
    )]
    #[case::second_has_repr(
        "mod a { #[derive(Serialize, Schema)] enum E { A } }\nfn f() { #[derive(Deserialize_repr, Schema)] #[repr(u8)] enum E { A } }",
        1,
        &["Deserialize_repr"]
    )]
    #[case::first_has_repr(
        "mod a { #[derive(Serialize_repr, Schema)] #[repr(u8)] enum E { A } }\nmod b { enum E { A } }",
        0,
        &["Serialize_repr"]
    )]
    fn same_named_enums_are_matched_by_position(
        #[case] source: &str,
        #[case] nth: usize,
        #[case] expected: &[&str],
    ) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("lib.rs");
        std::fs::write(&path, source).unwrap();
        let input = enum_at(source, nth);
        let found: Vec<&str> = added(&input, Some(&path))
            .map(|input| {
                SERDE_REPR_DERIVES
                    .into_iter()
                    .filter(|name| derives(&input.attrs, name))
                    .collect()
            })
            .unwrap_or_default();
        assert_eq!(found, expected);
    }

    /// Several same-named enums and none at the input's position (the item
    /// moved, or the file is unparseable): nothing is borrowed.
    #[rstest]
    #[case::ambiguous_disagreeing(
        "mod a { #[derive(Serialize_repr)] #[repr(u8)] enum E { A } }\nmod b { enum E { A } }"
    )]
    #[case::unparseable("#[derive(Serialize_repr)] enum E {")]
    fn ambiguous_or_unparseable_source_adds_nothing(#[case] source: &str) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("lib.rs");
        std::fs::write(&path, source).unwrap();
        let input: syn::DeriveInput = syn::parse_str("#[repr(u8)] enum E { A }").unwrap();
        assert!(added(&input, Some(&path)).is_none());
    }

    /// R62-SMB0-BOM (pin, not a fix): a leading BOM does not move the
    /// declarations' columns, so the first same-named enum, at the input's
    /// position, keeps its derives. The fallback parse's columns (what
    /// `declarations` records) and rustc's (the input's ident) both leave the
    /// BOM out, unlike the raw-text column compares of `export_names` and
    /// `cron_impl`, so no strip is needed here.
    #[test]
    fn bom_prefixed_source_matches_declarations_by_position() {
        let source =
            "#[derive(Serialize_repr, Schema)] #[repr(u8)] enum E { A }\nmod b { enum E { A } }";
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("lib.rs");
        std::fs::write(&path, format!("\u{feff}{source}")).unwrap();
        let input = enum_at(source, 0);
        let found = added(&input, Some(&path))
            .expect("the BOM-prefixed source still names the first enum's derives");
        assert!(derives(&found.attrs, "Serialize_repr"));
    }

    /// R23-SM1: without a reported position, same-named enums whose derives
    /// AGREE give one answer, which is copied (it is the same for each of
    /// them). Their input is also not an [`ambiguous_declaration`].
    #[test]
    fn agreeing_same_named_enums_share_one_answer() {
        let _positions = crate::schema_impl::hide_positions();
        let source = "mod a { #[derive(Serialize_repr)] #[repr(u8)] enum E { A } }\nmod b { #[derive(Serialize_repr)] #[repr(u8)] enum E { B } }";
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("lib.rs");
        std::fs::write(&path, source).unwrap();
        let input: syn::DeriveInput = syn::parse_str("#[repr(u8)] enum E { A }").unwrap();
        assert!(ambiguous_declaration(&input, &site(&input, Some(&path))).is_none());
        let copied = added(&input, Some(&path)).expect("copied");
        assert!(derives(&copied.attrs, "Serialize_repr"));
    }

    /// R24-SM0-L1: a positionless input the file never declares finds no
    /// candidate, so nothing is borrowed (the empty candidate list used to be
    /// indexed, a proc-macro panic).
    #[test]
    fn positionless_input_missing_from_the_file_adds_nothing() {
        let _positions = crate::schema_impl::hide_positions();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("lib.rs");
        std::fs::write(&path, "#[derive(Serialize_repr)] enum Other { A }").unwrap();
        let input: syn::DeriveInput = syn::parse_str("#[repr(u8)] enum Missing { A }").unwrap();
        assert!(added(&input, Some(&path)).is_none());
    }

    /// R23-SM1: the same ambiguity WITH derives that differ is a compile error
    /// at the derive (the copy would come from the wrong declaration), while a
    /// unique declaration or a positioned input is never an error.
    #[rstest]
    #[case::disagreeing_positionless(
        "mod a { #[derive(Serialize_repr)] #[repr(u8)] enum E { A } }\nmod b { enum E { A } }",
        false,
        true
    )]
    #[case::unique_positionless("#[derive(Serialize_repr)] #[repr(u8)] enum E { A }", false, false)]
    #[case::positioned_input(
        "mod a { #[derive(Serialize_repr)] #[repr(u8)] enum E { A } }\nmod b { enum E { A } }",
        true,
        false
    )]
    fn differing_same_named_declarations_are_an_error(
        #[case] source: &str,
        #[case] positioned: bool,
        #[case] expected: bool,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("lib.rs");
        std::fs::write(&path, source).unwrap();
        let _positions = (!positioned).then(crate::schema_impl::hide_positions);
        let input = if positioned {
            enum_at(source, 0)
        } else {
            syn::parse_str("#[repr(u8)] enum E { A }").unwrap()
        };
        assert_eq!(
            ambiguous_declaration(&input, &site(&input, Some(&path))).is_some(),
            expected
        );
    }

    /// L9 (round 12): the Multipart derive fills an absent `Vec<T>` part with
    /// `[]`, so its fields (without a default of their own) are stored with
    /// `#[form_data(default)]`: the request schema used to require them.
    #[rstest]
    #[case::multipart(
        "#[derive(Multipart, Schema)] struct U { files: Vec<FieldData<u8>>, tags: std::vec::Vec<String>, \
         #[serde(default)] own: Vec<u8>, #[form_data(default)] kept: Vec<u8>, name: String, opt: Option<Vec<u8>> }",
        Some(vec!["files", "tags"])
    )]
    // L1 (round 13): the derive's own predicate decides: `alloc::vec::Vec`
    // is a repeated part, another crate's `Vec` a single (required) one.
    #[case::shared_vec_predicate(
        "#[derive(Multipart)] struct U { files: alloc::vec::Vec<u8>, fixed: heapless::Vec<u32, 8> }",
        Some(vec!["files"])
    )]
    #[case::qualified_derive("#[derive(vespera::Multipart)] struct U { files: Vec<u8> }", Some(vec!["files"]))]
    #[case::cfg_attr_derive(
        "#[derive(Schema)] #[cfg_attr(feature = \"mp\", derive(Multipart))] struct U { files: Vec<u8> }",
        Some(vec!["files"])
    )]
    #[case::no_vec_field("#[derive(Multipart)] struct U { name: String }", None)]
    #[case::not_multipart(
        "#[derive(Schema)] struct U { files: Vec<u8> } struct Multipart;",
        None
    )]
    #[case::other_struct("#[derive(Multipart)] struct V { files: Vec<u8> }", None)]
    // R35-SM-L1: an explicit `default = false` does not make a `Vec` required.
    #[case::explicit_false_default(
        "#[derive(Multipart)] struct U { #[form_data(default = false)] files: Vec<u8> }",
        Some(vec!["files"])
    )]
    // R62-SMB0-1: a container default fills a missing part itself, so no
    // field twin is stored for its bare `Vec` fields (bare or with a fn).
    #[case::container_default(
        "#[derive(Multipart)] #[serde(default)] struct U { files: Vec<u8>, tags: Vec<String> }",
        None
    )]
    #[case::container_default_fn(
        "#[derive(Multipart)] #[serde(default = \"defaults\")] struct U { files: Vec<u8> }",
        None
    )]
    fn multipart_vec_fields_get_a_form_data_default(
        #[case] source: &str,
        #[case] expected: Option<Vec<&str>>,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("lib.rs");
        std::fs::write(&path, source).unwrap();
        crate::schema_macro::file_cache::bump_epoch();
        let file = syn::parse_file(source).unwrap();
        let item = file
            .items
            .iter()
            .find_map(|item| match item {
                syn::Item::Struct(item) if item.ident == "U" => Some(item.clone()),
                _ => None,
            })
            .unwrap_or_else(|| {
                syn::parse_quote!(
                    struct U {
                        files: Vec<u8>,
                    }
                )
            });
        let mut input: syn::DeriveInput = item.into();
        input.attrs.retain(|attr| !attr.path().is_ident("derive"));
        let defaulted = added(&input, Some(&path)).map(|input| {
            let syn::Data::Struct(data) = input.data else {
                unreachable!()
            };
            data.fields
                .iter()
                .filter(|field| {
                    field
                        .attrs
                        .first()
                        .is_some_and(|attr| attr.path().is_ident("form_data"))
                        && crate::multipart_impl::has_form_data_default(&field.attrs)
                        && field.ident.as_ref().is_some_and(|ident| ident != "kept")
                })
                .map(|field| field.ident.as_ref().unwrap().to_string())
                .collect::<Vec<_>>()
        });
        assert_eq!(
            defaulted,
            expected.map(|names| names.into_iter().map(String::from).collect())
        );
    }

    /// R62-SMB0-1: a container-defaulted multipart struct is stored as written
    /// (no `form_data(default)` for its `Vec` parts, which a `schema_type!`
    /// copy would turn into `[]`), and its request schema keeps every part
    /// optional through the container default.
    #[test]
    fn container_default_multipart_struct_is_stored_as_written() {
        let source = "#[derive(Multipart, Schema)] #[serde(default)] struct Upload { files: Vec<u8>, tags: Vec<String>, title: String }";
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("lib.rs");
        std::fs::write(&path, source).unwrap();
        crate::schema_macro::file_cache::bump_epoch();
        let item: syn::ItemStruct = syn::parse_str(source).unwrap();
        let input: syn::DeriveInput = item.clone().into();
        assert!(added(&input, Some(&path)).is_none());
        let schema = crate::parser::schema::request_view::with_request_view(|| {
            crate::parser::schema::parse_struct_to_schema(
                &item,
                &std::collections::HashSet::<String>::new(),
                &std::collections::HashMap::<String, String>::new(),
            )
        });
        // The container default makes every request field optional, `title`
        // included: no `required` list at all.
        assert_eq!(schema.required, None);
    }

    #[test]
    fn multipart_vec_defaults_need_a_struct_and_a_file() {
        let input: syn::DeriveInput = syn::parse_str("enum E { A }").unwrap();
        assert!(added(&input, Some(Path::new("missing.rs"))).is_none());
        let input: syn::DeriveInput = syn::parse_str("struct S { v: Vec<u8> }").unwrap();
        assert!(added(&input, None).is_none());
        assert!(added(&input, Some(Path::new("missing.rs"))).is_none());
    }

    #[test]
    fn structs_and_missing_files_are_untouched() {
        let input: syn::DeriveInput = syn::parse_str("struct S;").unwrap();
        assert!(added(&input, Some(Path::new("missing.rs"))).is_none());
        let input: syn::DeriveInput = syn::parse_str("enum E { A }").unwrap();
        assert!(added(&input, None).is_none());
    }
}
