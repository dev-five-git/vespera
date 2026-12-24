//! The per-field name sets `generate_type` derives from the source struct
//! before it emits anything.

use std::collections::HashSet;

use proc_macro2::TokenStream;

use crate::parser::schema::extract_serde_skip_flags;
use crate::parser::strip_raw_prefix_owned;
use crate::schema_macro::cfg_eval::{cfg_attr_metas, compiled_out};
use crate::schema_macro::garde_paths::Take;
use crate::schema_macro::input::{PartialMode, SchemaTypeInput};
use crate::schema_macro::module_scope::{Namespace, path_readable_from, readable_from};
use crate::schema_macro::transformation::{build_partial_config, should_wrap_in_option};
use crate::schema_macro::type_utils::{is_option_type, is_seaorm_relation_type};

/// A SeaORM relation the build keeps: a `#[cfg]`-removed one is never read,
/// so it is no relation (no load, no `From` left out, no `partial` wrap).
pub(super) fn is_live_relation(field: &syn::Field) -> bool {
    is_seaorm_relation_type(&field.ty) && !compiled_out(&field.attrs)
}

/// Whether `partial` leaves `field` as it is: an `Option` and, in a form, a repeated
/// part (no part is `[]`, and the `Multipart` derive reads no `Option` of one).
pub(super) fn is_optional(field: &syn::Field, multipart: bool) -> bool {
    is_option_type(&field.ty)
        || (multipart && crate::multipart_impl::is_vec_type(&field.ty) && {
            let skip = extract_serde_skip_flags(&field.attrs);
            !(skip.skip || skip.skip_deserializing)
        })
}

/// The names more than one source field carries (`#[cfg]` twins): their
/// generated helpers are named by field index, the names would collide
/// otherwise. `distinct`: how many names the fields have.
pub(super) fn twin_names(fields: &syn::Fields, distinct: usize) -> HashSet<String> {
    let mut seen = HashSet::new();
    if distinct == fields.len() {
        return seen;
    }
    fields
        .iter()
        .filter_map(|field| field.ident.as_ref())
        .map(|ident| strip_raw_prefix_owned(ident.to_string()))
        .filter(|name| !seen.insert(name.clone()))
        .collect()
}

/// Whether a field carries a `#[garde(..)]`, its own or one of a `cfg_attr`:
/// the DTO then derives `garde::Validate`, and every other field needs a
/// `#[garde(skip)]`.
pub(super) fn any_garde(fields: &syn::Fields) -> bool {
    let named = |meta: &syn::Meta| meta.path().is_ident("garde");
    fields.iter().any(|field| {
        field.attrs.iter().any(|attr| named(&attr.meta))
            || cfg_attr_metas(&field.attrs)
                .iter()
                .any(|(_, meta)| named(meta))
    })
}

/// The source fields `partial` wraps in `Option`, which a garde rule asks for
/// (a wrapped field's `matches(other)` compares two `Option`s): none without
/// `any_garde`.
pub(super) fn wrapped_fields(
    input: &SchemaTypeInput,
    fields: &syn::Fields,
    any_garde: bool,
    partial_set: &HashSet<String>,
) -> HashSet<String> {
    let partial_all = matches!(input.partial, Some(PartialMode::All));
    // Without `partial` no field is wrapped (and no type or attribute read).
    if !any_garde || (!partial_all && partial_set.is_empty()) {
        return HashSet::new();
    }
    fields
        .iter()
        .filter_map(|field| field.ident.as_ref().map(|ident| (field, ident)))
        .map(|(field, ident)| (field, strip_raw_prefix_owned(ident.to_string())))
        // A `#[cfg]`-removed field is never emitted: a same-named live twin is
        // not wrapped by it (R65-SM2-L1).
        .filter(|(field, name)| {
            let optional = is_optional(field, input.multipart);
            let relation = is_live_relation(field);
            !compiled_out(&field.attrs)
                && should_wrap_in_option(name, partial_all, partial_set, optional, relation)
        })
        .map(|(_, name)| name)
        .collect()
}

/// Whether the DTO declared in `call_site` may name the hidden functions of
/// `field`'s `custom(..)` garde rules (`garde_paths::rule_fns`): they are as
/// visible as the field, so the field must be known to be readable there (a
/// `pub` one is; any other needs both modules located), and a relation's rule
/// was written for the relation type, which the DTO replaces.
pub(super) fn names_rule_fn(
    field: &syn::Field,
    source_module: &[String],
    call_site: Option<&[String]>,
) -> bool {
    let located = call_site.is_some() && source_module.first().is_some_and(|root| root == "crate");
    let readable = matches!(field.vis, syn::Visibility::Public(_))
        || (located && readable_from(&field.vis, source_module, call_site));
    readable && !is_live_relation(field)
}

/// Whether every module of the crate can name a struct of visibility `vis`
/// declared in `source_module`: what is readable from the crate root is
/// readable everywhere. A DTO of a DTO copies `custom(<Source>::function)`
/// and must name `Source` from its own module; a source of a private module
/// (or one that is not `pub(crate)`) it reaches through the first DTO's
/// functions instead, so that DTO keeps them (`generate_type`). `true` when
/// the module is not located: nothing says otherwise.
///
/// The struct's own visibility is read first, and a module declared in the
/// crate root is the root's own: only a deeper path opens a module's scope
/// (confirmed against its file once per expansion).
pub(super) fn named_anywhere(source_module: &[String], vis: &syn::Visibility) -> bool {
    if source_module.first().is_none_or(|root| root != "crate") {
        return true;
    }
    let root = Some(&source_module[..1]);
    readable_from(vis, source_module, root)
        && (source_module.len() <= 2 || path_readable_from(source_module, Namespace::Type, root))
}

/// How one `schema_type!` call names the hidden functions of its source's
/// fields ([`Take`]).
pub(super) struct RuleFnNaming<'a> {
    source_module: &'a [String],
    call_site: Option<&'a [String]>,
    /// Whether the DTO keeps functions of its own, which a DTO of this DTO
    /// names: some module of the crate cannot name the source
    /// ([`named_anywhere`]), and a DTO can be made of this one (it derives
    /// `Schema`, or is registered under its `name`). Its derive writes them,
    /// or `schema_type!` itself where nothing is derived ([`Self::own_fns`]).
    pub forwards: bool,
    /// The fields `partial` wraps (`build_partial_config`; read with a rule).
    partial: (bool, HashSet<String>),
    multipart: bool,
}

impl<'a> RuleFnNaming<'a> {
    pub fn new(
        input: &SchemaTypeInput,
        source_module: &'a [String],
        call_site: Option<&'a [String]>,
        source_vis: &syn::Visibility,
        custom_rules: bool,
    ) -> Self {
        // An `ignore`d DTO without a `name` is stored nowhere: no DTO reads it.
        let read = !input.ignore_schema || input.schema_name.is_some();
        Self {
            source_module,
            call_site,
            // Asked only of a source with a rule: the answer opens the scopes
            // of the modules around it (cycle 2 round 11: round 10 asked on
            // every `schema_type!` call).
            forwards: custom_rules && read && !named_anywhere(source_module, source_vis),
            partial: if custom_rules {
                build_partial_config(&input.partial)
            } else {
                (false, HashSet::new())
            },
            multipart: input.multipart,
        }
    }

    /// The functions of a DTO that keeps some and derives nothing (`ignore`
    /// with a `name`, whose stored `definition` a DTO of this DTO reads):
    /// the ones its derive would have written, and their names for the
    /// stored entry. Cycle 2 round 10: such a DTO had none, and a DTO of it
    /// was refused where the closure used to be copied twice.
    pub fn own_fns(
        &self,
        input: &SchemaTypeInput,
        definition: TokenStream,
    ) -> (TokenStream, Vec<String>) {
        if !(self.forwards && input.ignore_schema) {
            return (TokenStream::new(), Vec::new());
        }
        let dto = syn::parse2(definition);
        dto.map(|dto| crate::schema_impl::emit_rule_fns(&dto))
            .unwrap_or_default()
    }

    /// How the functions of `field` are named. A DTO that forwards writes a
    /// function per rule itself (`Take::Forwarded`).
    pub fn of(&self, field: &syn::Field) -> Take {
        if !names_rule_fn(field, self.source_module, self.call_site) {
            return Take::No;
        }
        let (all, set) = &self.partial;
        // Without `partial` no field is wrapped (and no name is read).
        let wrapped = (*all || !set.is_empty()) && {
            let name = field.ident.as_ref().map(ToString::to_string);
            let name = strip_raw_prefix_owned(name.unwrap_or_default());
            // A field this names is no relation, and a removed one has no rule read.
            let optional = is_optional(field, self.multipart);
            should_wrap_in_option(&name, *all, set, optional, false)
        };
        // A wrapped field whose rules stay where they are (`dive` / `skip`,
        // `garde_meta_pins_rules`) hands them the `Option`, which no function
        // written for the source's field takes: the rule is copied, and
        // checked against the DTO's field as it was before the functions
        // (cycle 2 round 12: `#[garde(dive, custom(|_, _| Ok(())))]` under
        // `partial` was E0308).
        if wrapped && pins_rules(field) {
            return Take::No;
        }
        if self.forwards {
            Take::Forwarded
        } else {
            Take::Named
        }
    }
}

/// Whether a `#[garde(..)]` of `field` names `skip` or `dive` among its
/// rules: read off the tokens (no rule is parsed), so it says yes wherever
/// `garde_meta_pins_rules` does.
fn pins_rules(field: &syn::Field) -> bool {
    let garde = field
        .attrs
        .iter()
        .filter(|attr| attr.path().is_ident("garde"));
    let lists = garde.filter_map(|attr| attr.meta.require_list().ok());
    lists.flat_map(|list| list.tokens.clone()).any(|tree| {
        matches!(tree, proc_macro2::TokenTree::Ident(name) if name == "skip" || name == "dive")
    })
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;

    /// A struct the crate root can name needs no function of the DTO; one
    /// behind a private module, or not visible to the root itself, does.
    #[rstest]
    #[case::public_module("crate::open", "pub", true)]
    #[case::private_module_of_the_root("crate::closed", "pub", true)]
    #[case::crate_visible("crate::open", "pub(crate)", true)]
    #[case::visible_to_the_root("crate::open", "pub(super)", true)]
    #[case::the_root_itself("crate", "", true)]
    #[case::public_modules("crate::open::shown", "pub", true)]
    #[case::private_module("crate::open::hidden", "pub", false)]
    #[case::private_struct("crate::open", "", false)]
    #[case::restricted_struct("crate::open::shown", "pub(super)", false)]
    #[case::unknown_modules("crate::elsewhere::deeper", "pub", true)]
    #[case::unlocated("models", "", true)]
    #[case::no_module("", "", true)]
    fn sources_every_module_can_name(
        #[case] module: &str,
        #[case] vis: &str,
        #[case] expected: bool,
    ) {
        let dir = tempfile::TempDir::new().unwrap();
        let src = dir.path().join("src");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(src.join("lib.rs"), "pub mod open; mod closed;").unwrap();
        std::fs::write(src.join("closed.rs"), "").unwrap();
        std::fs::write(src.join("open.rs"), "mod hidden {} pub mod shown {}").unwrap();
        let _guard = crate::env_access::test_env::set_var("CARGO_MANIFEST_DIR", dir.path());
        crate::schema_macro::file_cache::bump_epoch();
        let module: Vec<String> = module
            .split("::")
            .filter(|part| !part.is_empty())
            .map(String::from)
            .collect();
        let vis: syn::Visibility = syn::parse_str(vis).unwrap();
        assert_eq!(named_anywhere(&module, &vis), expected);
    }

    /// A DTO whose source every module can name names the source's
    /// functions; one whose source some module cannot name keeps functions of
    /// its own (unless it derives nothing).
    #[rstest]
    #[case::nameable("crate::open", "", "pub n: u8", Take::Named)]
    #[case::nameable_partial("crate::open", ", partial", "pub n: u8", Take::Named)]
    #[case::private_module("crate::open::hidden", "", "pub n: u8", Take::Forwarded)]
    #[case::private_module_partial(
        "crate::open::hidden",
        ", partial",
        "pub n: u8",
        Take::Forwarded
    )]
    #[case::raw_name_listed(
        "crate::open::hidden",
        ", partial = [\"type\"]",
        "pub r#type: u8",
        Take::Forwarded
    )]
    #[case::not_listed(
        "crate::open::hidden",
        ", partial = [\"m\"]",
        "pub n: u8",
        Take::Forwarded
    )]
    #[case::already_optional(
        "crate::open::hidden",
        ", partial",
        "pub n: Option<u8>",
        Take::Forwarded
    )]
    // `dive` / `skip` keep the rules of a wrapped field where they are: garde
    // hands them the `Option`, which the source's function does not take.
    #[case::pinned_by_dive(
        "crate::open",
        ", partial",
        "#[garde(dive, custom(check))] pub n: u8",
        Take::No
    )]
    #[case::pinned_by_skip_forwarding(
        "crate::open::hidden",
        ", partial",
        "#[garde(custom(check))] #[garde(skip)] pub n: u8",
        Take::No
    )]
    #[case::pinned_not_wrapped(
        "crate::open",
        "",
        "#[garde(dive, custom(check))] pub n: u8",
        Take::Named
    )]
    #[case::pinned_already_optional(
        "crate::open::hidden",
        ", partial",
        "#[garde(dive, custom(check))] pub n: Option<u8>",
        Take::Forwarded
    )]
    #[case::a_rule_that_names_dive(
        "crate::open",
        ", partial",
        "#[garde(custom(dive), length(min = skip))] #[serde(skip)] #[garde] pub n: u8",
        Take::Named
    )]
    // Stored nowhere: no DTO reads it.
    #[case::no_derive("crate::open::hidden", ", partial, ignore", "pub n: u8", Take::Named)]
    #[case::no_derive_under_a_name(
        "crate::open::hidden",
        ", partial, ignore, name = \"Stored\"",
        "pub n: u8",
        Take::Forwarded
    )]
    #[case::unreadable_field("crate::open::hidden", ", partial", "n: u8", Take::No)]
    #[case::relation("crate::open::hidden", "", "pub n: HasOne<Entity>", Take::No)]
    fn how_a_call_names_the_functions_of_a_field(
        #[case] module: &str,
        #[case] options: &str,
        #[case] field: &str,
        #[case] expected: Take,
    ) {
        let dir = tempfile::TempDir::new().unwrap();
        let src = dir.path().join("src");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(src.join("lib.rs"), "pub mod open; pub mod routes;").unwrap();
        std::fs::write(src.join("routes.rs"), "").unwrap();
        std::fs::write(src.join("open.rs"), "mod hidden {}").unwrap();
        let _guard = crate::env_access::test_env::set_var("CARGO_MANIFEST_DIR", dir.path());
        crate::schema_macro::file_cache::bump_epoch();
        let path = |text: &str| -> Vec<String> { text.split("::").map(String::from).collect() };
        let input: SchemaTypeInput =
            syn::parse_str(&format!("Dto from {module}::S{options}")).unwrap();
        let (source, call_site) = (path(module), path("crate::routes"));
        let public: syn::Visibility = syn::parse_quote!(pub);
        let naming = RuleFnNaming::new(&input, &source, Some(&call_site), &public, true);
        let field = syn::parse::Parser::parse_str(syn::Field::parse_named, field).unwrap();
        assert_eq!(naming.of(&field), expected);
        // A source without a rule has no function to forward: nothing is
        // asked about its module.
        let plain = RuleFnNaming::new(&input, &source, Some(&call_site), &public, false);
        assert!(!plain.forwards);
    }

    #[rstest]
    #[case::public("pub n: u8", "crate::models", Some("crate::routes"), true)]
    #[case::public_unlocated("pub n: u8", "", None, true)]
    #[case::crate_visible("pub(crate) n: u8", "crate::models", Some("crate::routes"), true)]
    #[case::private_elsewhere("n: u8", "crate::models", Some("crate::routes"), false)]
    #[case::private_same_module("n: u8", "crate::models", Some("crate::models"), true)]
    #[case::private_unknown_call_site("n: u8", "crate::models", None, false)]
    #[case::private_unknown_source("pub(crate) n: u8", "", Some("crate::routes"), false)]
    #[case::relation("pub n: HasOne<Entity>", "crate::models", Some("crate::routes"), false)]
    fn rule_fns_are_named_where_the_field_is_readable(
        #[case] field: &str,
        #[case] source: &str,
        #[case] call_site: Option<&str>,
        #[case] expected: bool,
    ) {
        let path = |text: &str| -> Vec<String> {
            let segments = text.split("::").filter(|segment| !segment.is_empty());
            segments.map(String::from).collect()
        };
        let field = syn::parse::Parser::parse_str(syn::Field::parse_named, field).unwrap();
        let call_site = call_site.map(path);
        assert_eq!(
            names_rule_fn(&field, &path(source), call_site.as_deref()),
            expected
        );
    }

    /// R65-SM2-L1: a `#[cfg]`-removed `owner: String` that `partial` would wrap
    /// does not wrap the live `owner: Option<String>` beside it, whose garde
    /// `matches(owner)` then compares plain options. Only the live twin counts.
    #[test]
    fn removed_wrapped_twin_does_not_wrap_the_live_one() {
        let source: syn::ItemStruct = syn::parse_quote! {
            pub struct Model {
                #[cfg(any())]
                pub owner: String,
                #[cfg(all())]
                pub owner: Option<String>,
                pub name: String,
            }
        };
        let input = syn::parse_str("Dto from Model, partial = [\"owner\", \"name\"]").unwrap();
        let partial_set = HashSet::from(["owner".to_string(), "name".to_string()]);
        let wrapped = wrapped_fields(&input, &source.fields, true, &partial_set);
        assert_eq!(wrapped, HashSet::from(["name".to_string()]));
        // No garde rule asks.
        assert!(wrapped_fields(&input, &source.fields, false, &partial_set).is_empty());
    }

    /// `partial` leaves a repeated part of a form as it is. It wraps the list of a JSON
    /// body, and one the form never reads.
    #[rstest]
    #[case::form("Dto from Model, multipart, partial", &["name", "cache", "sent"])]
    #[case::json("Dto from Model, partial", &["name", "tags", "cache", "sent"])]
    fn a_repeated_part_is_not_wrapped(#[case] input: &str, #[case] expected: &[&str]) {
        let source: syn::ItemStruct = syn::parse_quote! {
            pub struct Model {
                pub name: String,
                pub tags: Vec<String>,
                pub note: Option<String>,
                #[serde(skip)]
                pub cache: Vec<u8>,
                #[serde(skip_deserializing)]
                pub sent: Vec<u8>,
            }
        };
        let input = syn::parse_str(input).unwrap();
        let wrapped = wrapped_fields(&input, &source.fields, true, &HashSet::new());
        let expected: HashSet<_> = expected.iter().map(ToString::to_string).collect();
        assert_eq!(wrapped, expected);
    }

    /// A rule counts wherever rustc would read one: a nested `cfg_attr` too,
    /// whatever its predicate, but not a `garde` that is no attribute.
    #[rstest]
    #[case::own("#[garde(skip)]", true)]
    #[case::under_cfg_attr("#[cfg_attr(feature = \"v\", garde(length(min = 1)))]", true)]
    #[case::nested("#[cfg_attr(unix, cfg_attr(test, garde(skip)))]", true)]
    #[case::another_attribute("#[serde(rename = \"garde\")]", false)]
    #[case::cfg_attr_of_another("#[cfg_attr(unix, serde(default))]", false)]
    #[case::unparseable_cfg_attr("#[cfg_attr(garde)]", false)]
    fn any_garde_reads_every_attribute(#[case] attr: &str, #[case] expected: bool) {
        let source = format!("struct Model {{ pub plain: i32, {attr} pub name: String }}");
        let source: syn::ItemStruct = syn::parse_str(&source).unwrap();
        assert_eq!(any_garde(&source.fields), expected);
    }
}
