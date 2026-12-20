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

use std::path::Path;

const SERDE_REPR_DERIVES: [&str; 2] = ["Serialize_repr", "Deserialize_repr"];

/// `input` with the `serde_repr` derives its source declaration carries
/// (`#[derive(Serialize_repr)]` / `#[derive(Deserialize_repr)]`) appended
/// to its attributes, or `None` when there is nothing to add.
pub(super) fn with_serde_repr_derives(
    input: &syn::DeriveInput,
    call_site_file: Option<&Path>,
) -> Option<syn::DeriveInput> {
    if !matches!(input.data, syn::Data::Enum(_)) {
        return None;
    }
    let path = call_site_file?;
    let file = crate::schema_macro::file_cache::get_file_content(path)?;
    if !file.contains("_repr") {
        return None;
    }
    let source_derives = source_derives(path, &input.ident, &SERDE_REPR_DERIVES, false)?;
    let missing: Vec<&str> = source_derives
        .into_iter()
        .filter(|name| !derives(&input.attrs, name))
        .collect();
    if missing.is_empty() {
        return None;
    }
    let mut input = input.clone();
    for name in missing {
        let ident = syn::Ident::new(name, proc_macro2::Span::call_site());
        input.attrs.push(syn::parse_quote!(#[derive(#ident)]));
    }
    Some(input)
}

/// `input` (a struct) with the `serde::Serialize` derive its source
/// declaration carries appended to its attributes, or `None` when there is
/// nothing to add. The response view of a struct reads its `Serialize` derive
/// (`extract::derives_serialize`), which `Schema` cannot see either.
pub(super) fn with_serialize_derive(
    input: &syn::DeriveInput,
    call_site_file: Option<&Path>,
) -> Option<syn::DeriveInput> {
    if !matches!(input.data, syn::Data::Struct(_)) || derives(&input.attrs, "Serialize") {
        return None;
    }
    let path = call_site_file?;
    let file = crate::schema_macro::file_cache::get_file_content(path)?;
    if !file.contains("Serialize")
        || source_derives(path, &input.ident, &["Serialize"], true)?.is_empty()
    {
        return None;
    }
    let mut input = input.clone();
    input.attrs.push(syn::parse_quote!(#[derive(Serialize)]));
    Some(input)
}

/// A `#[derive(Multipart)]` struct (that derive is as invisible to `Schema`
/// as `serde_repr`'s): its `Vec<T>` fields without a default of their own
/// get `#[form_data(default)]` in the stored definition. The Multipart
/// derive reads "no parts" as `[]`, so the request schema must not list
/// them as `required` (the schema parser reads that attribute). A container
/// `#[serde(default)]` / `default = "fn"` fills a missing part with its own
/// value instead (R62-SMB0-1), so no field twin is stored then: a
/// `schema_type!` copy of one would default the part to `[]`, and the
/// container default already keeps the parts optional.
pub(super) fn with_multipart_vec_defaults(
    input: &syn::DeriveInput,
    call_site_file: Option<&Path>,
) -> Option<syn::DeriveInput> {
    let syn::Data::Struct(data) = &input.data else {
        return None;
    };
    if crate::parser::extract_default(&input.attrs).is_some() {
        return None;
    }
    let path = call_site_file?;
    let file = crate::schema_macro::file_cache::get_file_content(path)?;
    if !file.contains("Multipart")
        || source_derives(path, &input.ident, &["Multipart"], true)?.is_empty()
    {
        return None;
    }
    let mut data = data.clone();
    let mut changed = false;
    for field in data.fields.iter_mut().filter(|field| {
        crate::multipart_impl::is_vec_type(&field.ty)
            && crate::parser::extract_default(&field.attrs).is_none()
            && !crate::multipart_impl::has_form_data_default(&field.attrs)
    }) {
        // Inserted first: the first `default` key wins, so an explicit
        // `#[form_data(default = false)]` (R35-SM-L1) cannot keep the field
        // required while the derive never requires a `Vec` part.
        field
            .attrs
            .insert(0, syn::parse_quote!(#[form_data(default)]));
        changed = true;
    }
    changed.then(|| syn::DeriveInput {
        data: syn::Data::Struct(data),
        ..input.clone()
    })
}

/// The error for an input whose source declaration cannot be picked out: its
/// span reports no line (`ident_position` is `None`, see there), and
/// its file holds other same-named declarations whose serde / Multipart
/// derives differ (R23-SM1). Copying one candidate's derives would silently
/// give the wrong wire shape, so the derive refuses instead. Same-named items
/// with equal derives are not an error (one answer serves them all).
pub(super) fn ambiguous_declaration(
    input: &syn::DeriveInput,
    call_site_file: Option<&Path>,
) -> Option<syn::Error> {
    let path = call_site_file?;
    if super::ident_position(&input.ident).is_some() {
        return None;
    }
    let is_struct = matches!(input.data, syn::Data::Struct(_));
    let declarations = declarations(path)?;
    let ident = input.ident.to_string();
    let candidates: Vec<&Declaration> = declarations
        .iter()
        .filter(|declaration| declaration.is_struct == is_struct && declaration.ident == ident)
        .collect();
    let first = candidates.first()?;
    candidates
        .iter()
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

/// A declaration produced by a `macro_rules!` body is not in the index and
/// yields `None` here (the known limit in the module docs, R48-SM0-L2).
/// The derives among `names` of THE source declaration of the enum (or,
/// with `is_struct`, the struct) `ident`.
///
/// Same-named enums may live in different inline `mod`s (or fn bodies) of one
/// file, so the declaration is matched by the ident's `line:column`; when no
/// declaration sits there (the item moved under a long-lived proc-macro
/// server), a single same-named enum is still unambiguous.  Several candidates
/// and no positional match → `None` (never borrow another enum's derives).
///
/// The declarations come from the file's [`Declarations`] index, read off a
/// parse with proc-macro2's fallback forced so its spans carry real
/// positions (compiler spans of re-parsed text all point at the call site)
/// and kept while the file is unchanged: every enum / `Multipart` struct
/// derive of a file otherwise re-parsed it.
fn source_derives(
    file: &Path,
    ident: &syn::Ident,
    names: &[&'static str],
    is_struct: bool,
) -> Option<Vec<&'static str>> {
    let declarations = declarations(file)?;
    let position = super::ident_position(ident);
    let ident = ident.to_string();
    let found: Vec<&Declaration> = declarations
        .iter()
        .filter(|declaration| declaration.is_struct == is_struct && declaration.ident == ident)
        .collect();
    // Without a reported position, several candidates still give one answer
    // when they agree on the derives (see `ambiguous_declaration`).
    let agree = found
        .windows(2)
        .all(|pair| pair[0].derives == pair[1].derives);
    let index = found
        .iter()
        .position(|declaration| Some(declaration.position) == position)
        .or_else(|| (found.len() == 1 || (position.is_none() && agree)).then_some(0))?;
    // `agree` holds vacuously for no candidate at all: `get` keeps that case
    // a `None` instead of an index panic (R24-SM0-L1).
    let declaration = found.get(index)?;
    Some(
        names
            .iter()
            .copied()
            .filter(|name| declaration.derives.contains(name))
            .collect(),
    )
}

/// Every derive [`source_derives`] can be asked about.
const KNOWN_DERIVES: [&str; 4] = [
    "Serialize_repr",
    "Deserialize_repr",
    "Multipart",
    "Serialize",
];

/// One enum / struct declaration of a file.
pub(crate) struct Declaration {
    is_struct: bool,
    ident: String,
    /// The ident's `(line, column)`.
    position: (usize, usize),
    /// Its derives among [`KNOWN_DERIVES`].
    derives: Vec<&'static str>,
}

/// The declarations of the file at `file` (`None`: it cannot be read or does not
/// parse). They are read off the call-site file's binding index
/// (`schema_assertions::call_site_declarations`): that one fallback parse per
/// file version serves both, where each kept a parse of its own.
fn declarations(file: &Path) -> Option<std::rc::Rc<Vec<Declaration>>> {
    crate::schema_assertions::file_declarations(file)
}

/// Every enum / struct declaration of `file` (a parse with proc-macro2's fallback
/// forced, so its spans carry real positions: compiler spans of re-parsed text all
/// point at the call site), with its [`KNOWN_DERIVES`].
pub(crate) fn declarations_of(file: &syn::File) -> Vec<Declaration> {
    #[derive(Default)]
    struct Finder(Vec<Declaration>);
    impl Finder {
        fn record(&mut self, ident: &syn::Ident, attrs: &[syn::Attribute], is_struct: bool) {
            let start = ident.span().start();
            self.0.push(Declaration {
                is_struct,
                ident: ident.to_string(),
                position: (start.line, start.column),
                derives: KNOWN_DERIVES
                    .iter()
                    .copied()
                    .filter(|name| derives(attrs, name))
                    .collect(),
            });
        }
    }
    impl<'ast> syn::visit::Visit<'ast> for Finder {
        fn visit_item_enum(&mut self, item: &'ast syn::ItemEnum) {
            self.record(&item.ident, &item.attrs, false);
            syn::visit::visit_item_enum(self, item);
        }
        fn visit_item_struct(&mut self, item: &'ast syn::ItemStruct) {
            self.record(&item.ident, &item.attrs, true);
            syn::visit::visit_item_struct(self, item);
        }
    }
    let mut finder = Finder::default();
    syn::visit::Visit::visit_file(&mut finder, file);
    finder.0
}

/// Whether a `#[derive(..)]` among `attrs` names `name` (by any path), also
/// inside a `#[cfg_attr(pred, derive(..))]` whose predicate is not known to
/// be false (M2, round 18: such a derive used to be missed).
fn derives(attrs: &[syn::Attribute], name: &str) -> bool {
    attrs.iter().any(|attr| meta_derives(&attr.meta, name))
}

/// [`derives`] for one attribute body (`derive(..)` / `cfg_attr(..)`).
fn meta_derives(meta: &syn::Meta, name: &str) -> bool {
    let Ok(list) = meta.require_list() else {
        return false;
    };
    if list.path.is_ident("cfg_attr") {
        return list
            .parse_args_with(parse_cfg_attr)
            .is_ok_and(|(predicate, metas)| {
                !crate::schema_macro::cfg_eval::statically_false(&predicate)
                    && metas.iter().any(|meta| meta_derives(meta, name))
            });
    }
    let mut found = false;
    if list.path.is_ident("derive") {
        let _ = list.parse_nested_meta(|meta| {
            found |= meta
                .path
                .segments
                .last()
                .is_some_and(|seg| seg.ident == name);
            Ok(())
        });
    }
    found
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
    use rstest::rstest;

    use super::*;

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
        let found: Vec<&str> = with_serde_repr_derives(&input, Some(&path))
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
        assert!(with_serde_repr_derives(&input, Some(&path)).is_none());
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
        let copied = with_serialize_derive(&input, Some(&path));
        assert_eq!(copied.is_some(), expected);
        if let Some(copied) = copied {
            assert!(derives(&copied.attrs, "Serialize"));
        }
    }

    #[test]
    fn serialize_derive_needs_a_call_site_file() {
        let input: syn::DeriveInput = syn::parse_str("struct S { a: u8 }").unwrap();
        assert!(with_serialize_derive(&input, None).is_none());
    }

    /// The enum `nth` (0-based) named `E` in `source`, as a derive input whose
    /// ident keeps its source position.
    fn enum_at(source: &str, nth: usize) -> syn::DeriveInput {
        struct Collect(Vec<syn::ItemEnum>);
        impl<'ast> syn::visit::Visit<'ast> for Collect {
            fn visit_item_enum(&mut self, item: &'ast syn::ItemEnum) {
                self.0.push(item.clone());
            }
        }
        let mut collect = Collect(Vec::new());
        syn::visit::Visit::visit_file(&mut collect, &syn::parse_file(source).unwrap());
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
        let found: Vec<&str> = with_serde_repr_derives(&input, Some(&path))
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
        assert!(with_serde_repr_derives(&input, Some(&path)).is_none());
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
        let found = with_serde_repr_derives(&input, Some(&path))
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
        assert!(ambiguous_declaration(&input, Some(&path)).is_none());
        let copied = with_serde_repr_derives(&input, Some(&path)).expect("copied");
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
        assert!(with_serde_repr_derives(&input, Some(&path)).is_none());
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
            ambiguous_declaration(&input, Some(&path)).is_some(),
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
        let defaulted = with_multipart_vec_defaults(&input, Some(&path)).map(|input| {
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
        assert!(with_multipart_vec_defaults(&input, Some(&path)).is_none());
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
        assert!(with_multipart_vec_defaults(&input, Some(Path::new("missing.rs"))).is_none());
        let input: syn::DeriveInput = syn::parse_str("struct S { v: Vec<u8> }").unwrap();
        assert!(with_multipart_vec_defaults(&input, None).is_none());
        assert!(with_multipart_vec_defaults(&input, Some(Path::new("missing.rs"))).is_none());
    }

    #[test]
    fn structs_and_missing_files_are_untouched() {
        let input: syn::DeriveInput = syn::parse_str("struct S;").unwrap();
        assert!(with_serde_repr_derives(&input, Some(Path::new("missing.rs"))).is_none());
        let input: syn::DeriveInput = syn::parse_str("enum E { A }").unwrap();
        assert!(with_serde_repr_derives(&input, None).is_none());
    }
}
