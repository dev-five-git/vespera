//! The names garde binds around the rules of a struct. A rule reads them
//! before anything its module names: they are locals of the function the
//! derive writes, which the rule's expression is pasted into.

use crate::gather::Gather as _;
use proc_macro2::TokenTree;
use syn::ext::IdentExt;

use super::super::cfg_eval::cfg_attr_metas;
use super::{Rule, meta_rules, parse_context};

/// Where a rule list was written: its module, and the names garde binds
/// around it.
pub type RuleScope<'a> = (&'a [String], &'a [String]);

/// The [`RuleScope`]s of a source struct: garde binds the context of
/// `context(Ctx as ctx)` around every rule, and around the rules of a field
/// each field it checks (it destructures `self` into them; a field it skips
/// is not bound).
pub struct GardeSource<'a> {
    module: &'a [String],
    container: Vec<String>,
    fields: Vec<String>,
}

impl<'a> GardeSource<'a> {
    /// The scopes of `source`, a struct of the module at `module`. A context
    /// or a field garde reads only under a `cfg_attr` is not listed: a rule
    /// that names it is read as before, by what its module names.
    pub fn of(module: &'a [String], source: &syn::ItemStruct) -> Self {
        let garde = |attr: &&syn::Attribute| attr.path().is_ident("garde");
        let rules = source.attrs.iter().filter(garde);
        let mut rules = rules.filter_map(|attr| meta_rules(&attr.meta)).flatten();
        let context = rules.find_map(|rule| match rule {
            Rule::List(name, args) if name == "context" => {
                let (_, binding) = syn::parse::Parser::parse2(parse_context, args).ok()?;
                Some(binding?.unraw().to_string())
            }
            _ => None,
        });
        let checked = source.fields.iter().filter(|field| {
            let mut plain = field.attrs.iter().filter(garde).peekable();
            plain.peek().is_some()
                && !plain.any(|attr| skips(&attr.meta))
                && !conditionally_skipped(&field.attrs)
        });
        let checked = checked.filter_map(|field| Some(field.ident.as_ref()?.unraw().to_string()));
        let container: Vec<String> = context.into_iter().into_list();
        Self {
            module,
            fields: container.iter().cloned().chain(checked).into_list(),
            container,
        }
    }

    /// The scope of a rule of the struct itself.
    pub fn container(&self) -> RuleScope<'_> {
        (self.module, &self.container)
    }

    /// The scope of a rule of one of its fields.
    pub fn field(&self) -> RuleScope<'_> {
        (self.module, &self.fields)
    }
}

/// Whether a `garde(..)` meta has the rule `skip`, read from its tokens alone
/// (the rule list is not parsed for it: every `schema_type!` of a source asks
/// for every field).
fn skips(meta: &syn::Meta) -> bool {
    let syn::Meta::List(list) = meta else {
        return false;
    };
    let mut first = true;
    let mut tokens = list.tokens.clone().into_iter().peekable();
    while let Some(token) = tokens.next() {
        let alone = first && tokens.peek().is_none_or(is_comma);
        if alone && matches!(&token, TokenTree::Ident(name) if name == "skip") {
            return true;
        }
        first = is_comma(&token);
    }
    false
}

fn is_comma(token: &TokenTree) -> bool {
    matches!(token, TokenTree::Punct(punct) if punct.as_char() == ',')
}

/// Whether a `cfg_attr(.., garde(..))` of `attrs` has the rule `skip`.
fn conditionally_skipped(attrs: &[syn::Attribute]) -> bool {
    let metas = cfg_attr_metas(attrs);
    let mut garde = metas
        .iter()
        .filter(|(_, meta)| meta.path().is_ident("garde"));
    garde.any(|(_, meta)| skips(meta))
}
