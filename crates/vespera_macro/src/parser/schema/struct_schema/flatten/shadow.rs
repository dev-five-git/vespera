//! The request view of a non-optional flattened enum whose keys the object's
//! own fields or a later taker decide (sidecar of `flatten`).
//!
//! serde matches an own named field before any flattened member reads the
//! buffer, so a key an own field declares is gone when the enum reads it
//! (R84-P2-M1). The enum then cannot take the variant that key names:
//! - an externally tagged enum takes the FIRST buffered variant key it can
//!   read: each branch whose key is shadowed is dropped and the key is no
//!   longer listed. With every branch shadowed the enum is unsatisfiable;
//! - an adjacently tagged enum needs its tag in every variant, so a shadowed
//!   tag is unsatisfiable. A shadowed content key is needed only by the
//!   variants with a payload (a unit variant, or an `Option` payload, reads it
//!   as absent): those branches are dropped and the others lose the key;
//! - an internally tagged enum needs its tag, so a shadowed tag is
//!   unsatisfiable.
//!
//! An externally tagged enum takes only ONE key, the first buffered one, so a
//! later non-optional taker that REQUIRES a key the enum lists never sees it
//! whenever the enum took another key first (R84-P3-M3). serde then refuses a
//! body holding only that key. [`relax_required`] makes every such branch
//! require another listed key too: a body with just the taker's key is
//! refused, while a serde-valid body (which holds another variant key) is
//! accepted. The over-approximation covers the bodies with several variant keys
//! that serde's order-dependent choice refuses.
//!
//! An OPTIONAL enum is `None` instead of failing (serde turns its failure into
//! `None`), so [`shadowed`] is not applied to it: its branches stay, and the
//! caller relaxes them through [`relax_required`] and `keyed::needs_another_key`
//! instead (see `opaque::opaque_member`).

use crate::gather::Gather as _;
use std::collections::BTreeSet;

use vespera_core::schema::{Schema, SchemaRef};

use super::{leaving::never_present, variant_keys};

/// Whether an own field (`pinned`) makes the non-optional enum unsatisfiable.
/// Otherwise the shadowed variants (and, for an adjacently tagged enum, the
/// pinned content key) are removed from `schema` and `listed`. `tag` /
/// `content` are the enum's tag and content key, `definition` its own schema
/// (see `FlatPart::Opaque`).
pub(super) fn shadowed(
    schema: &mut SchemaRef,
    listed: &mut Vec<(String, SchemaRef)>,
    tag: Option<&str>,
    content: Option<&str>,
    pinned: &BTreeSet<String>,
    definition: Option<&Schema>,
) -> bool {
    if tag.is_some_and(|tag| pinned.contains(tag)) {
        return true;
    }
    let content = content.filter(|content| pinned.contains(*content));
    if content.is_none() && !listed.iter().any(|(key, _)| pinned.contains(key)) {
        return false;
    }
    // A `$ref` kept as it is hides its variants: the content key is shadowed
    // through the enum's own schema (no closed object is in it, see `flatten_part`).
    if let (Some(definition), true) = (
        definition,
        content.is_some() && matches!(schema, SchemaRef::Ref(_)),
    ) {
        *schema = SchemaRef::Inline(Box::new(definition.clone()));
    }
    listed.retain(|(key, _)| !pinned.contains(key));
    let had_keys = !variant_keys(schema).is_empty();
    if let SchemaRef::Inline(root) = schema {
        for branches in [&mut root.one_of, &mut root.any_of].into_iter().flatten() {
            branches.retain_mut(|branch| keeps_branch(branch, pinned, content));
        }
        if let Some(properties) = &mut root.properties {
            properties.retain(|key, _| !pinned.contains(key));
        }
    }
    had_keys && variant_keys(schema).is_empty()
}

/// Whether the variant `branch` survives the shadowing (see [`shadowed`]). With
/// a pinned `content` key the branch survives unless it needs that key; it
/// loses the key otherwise. Without one, it survives unless every key it
/// names is pinned.
fn keeps_branch(branch: &mut SchemaRef, pinned: &BTreeSet<String>, content: Option<&str>) -> bool {
    if let Some(content) = content {
        if let SchemaRef::Inline(inline) = branch {
            if inline.required.iter().flatten().any(|key| key == content) {
                return false;
            }
            if let Some(properties) = &mut inline.properties {
                properties.remove(content);
            }
        }
        return true;
    }
    let keys = variant_keys(branch);
    keys.is_empty() || !keys.iter().all(|(key, _)| pinned.contains(key))
}

/// Makes each branch of a listed key that a later taker REQUIRES (`required`)
/// also need another listed key (see the module doc). A branch that is the
/// enum's only key becomes unsatisfiable. Returns whether any listed key is
/// required, so the caller uses `anyOf` for the branches (a `oneOf` would refuse
/// the two-key bodies serde accepts).
pub(super) fn relax_required(
    schema: &mut SchemaRef,
    listed: &[(String, SchemaRef)],
    required: &BTreeSet<String>,
) -> bool {
    if !listed.iter().any(|(key, _)| required.contains(key)) {
        return false;
    }
    let keys: Vec<String> = listed.iter().map(|(key, _)| key.clone()).into_list();
    if let SchemaRef::Inline(root) = schema {
        for branches in [&mut root.one_of, &mut root.any_of].into_iter().flatten() {
            for branch in branches.iter_mut() {
                relax_branch(branch, &keys, required);
            }
        }
    }
    true
}

/// One variant branch of [`relax_required`]: a branch naming a required key
/// requires one of the other listed keys (`anyOf`), or is unsatisfiable when
/// it names every listed key.
fn relax_branch(branch: &mut SchemaRef, keys: &[String], required: &BTreeSet<String>) {
    let own: Vec<String> = variant_keys(branch)
        .into_iter()
        .map(|(key, _)| key)
        .into_list();
    if !own.iter().any(|key| required.contains(key)) {
        return;
    }
    let others: Vec<String> = keys
        .iter()
        .filter(|key| !own.contains(key))
        .cloned()
        .into_list();
    if others.is_empty() {
        *branch = never_present();
    } else if let SchemaRef::Inline(inline) = branch {
        inline.any_of = Some(
            others
                .into_iter()
                .map(|key| {
                    SchemaRef::Inline(Box::new(Schema {
                        required: Some(vec![key]),
                        ..Schema::default()
                    }))
                })
                .into_list(),
        );
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

    /// An inline enum root whose variant keys are its `properties` (an
    /// externally tagged enum): an own field shadowing one of them removes that
    /// key from the root, and the enum stays satisfiable through the other one.
    #[test]
    fn a_shadowed_key_leaves_the_inline_enum_root_properties() {
        let root = Schema {
            properties: Some(BTreeMap::from([
                ("a".to_string(), SchemaRef::Inline(Box::default())),
                ("b".to_string(), SchemaRef::Inline(Box::default())),
            ])),
            ..Schema::default()
        };
        let mut schema = SchemaRef::Inline(Box::new(root));
        let mut listed = vec![
            ("a".to_string(), SchemaRef::Inline(Box::default())),
            ("b".to_string(), SchemaRef::Inline(Box::default())),
        ];
        let pinned = BTreeSet::from(["a".to_string()]);

        let unsatisfiable = shadowed(&mut schema, &mut listed, None, None, &pinned, None);

        assert!(!unsatisfiable);
        let SchemaRef::Inline(root) = &schema else {
            panic!("the enum root stays inline");
        };
        let keys: Vec<&str> = root
            .properties
            .as_ref()
            .expect("the root keeps its properties")
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(keys, ["b"]);
        let listed_keys: Vec<&str> = listed.iter().map(|(key, _)| key.as_str()).collect();
        assert_eq!(listed_keys, ["b"]);
    }
}
