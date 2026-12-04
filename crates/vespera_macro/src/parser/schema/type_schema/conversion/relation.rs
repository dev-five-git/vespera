//! The component a SeaORM relation (`HasOne` / `BelongsTo` / `HasMany`)
//! documents for its `<module>::Entity`. A sidecar of `conversion`.

use std::{
    borrow::Borrow,
    collections::{HashMap, HashSet},
    hash::Hash,
};

use syn::Type;

use super::super::super::serde_attrs::{EntityTarget, entity_schema_path, entity_target};
use super::scoped_component;

/// What a relation's `<module>::Entity` documents: the component of that
/// module's `Schema` when it is a registered module-scoped key (a renamed
/// `Schema` answers to its `#[schema(name)]`, as `crate::models::user::Schema`
/// does, see [`scoped_component`]), else the naming convention of
/// [`entity_target`].
pub(super) fn relation_target(
    ty: &Type,
    known_schemas: &HashSet<impl Borrow<str> + Eq + Hash>,
    struct_definitions: &HashMap<impl Borrow<str> + Eq + Hash, impl AsRef<str>>,
) -> Option<EntityTarget> {
    entity_schema_path(ty)
        .and_then(|path| scoped_component(&path, known_schemas, struct_definitions))
        .map(EntityTarget::Component)
        .or_else(|| entity_target(ty, known_schemas))
}

#[cfg(test)]
mod tests {
    use std::collections::{HashMap, HashSet};

    use super::super::super::super::registry_keys;
    use super::super::parse_type_to_schema_ref;

    /// The registry keys of a `Schema` declared in `crate::models::user`.
    fn user_schema_keys() -> Vec<String> {
        registry_keys(&["models", "user"], "Schema")
    }

    /// `#[schema(name)]` renames the user module's `Schema` to `UserDto`.
    fn renamed_defs() -> HashMap<String, String> {
        user_schema_keys()
            .into_iter()
            .map(|key| {
                (
                    key,
                    r#"#[schema(name = "UserDto")] struct Schema { id: u8 }"#.to_string(),
                )
            })
            .collect()
    }

    fn reference_of(
        ty_src: &str,
        known: &HashSet<String>,
        defs: &HashMap<String, String>,
    ) -> String {
        let ty: syn::Type = syn::parse_str(ty_src).unwrap();
        serde_json::to_string(&parse_type_to_schema_ref(&ty, known, defs)).unwrap()
    }

    /// A relation to a module whose `Schema` is renamed documents the renamed
    /// component (through the module-scoped key, which the naming convention
    /// cannot guess), while the convention stays the fallback for a module
    /// without a registered `Schema`.
    #[test]
    fn relation_to_renamed_module_schema_names_the_renamed_component() {
        let known: HashSet<String> = user_schema_keys().into_iter().collect();
        assert_eq!(
            reference_of("BelongsTo<super::user::Entity>", &known, &renamed_defs()),
            r##"{"anyOf":[{"$ref":"#/components/schemas/UserDto"},{"type":"null"}]}"##
        );
    }

    /// The module-scoped key wins over a conventional `User` component, which
    /// is another component.
    #[test]
    fn renamed_module_schema_beats_the_naming_convention() {
        let mut known: HashSet<String> = user_schema_keys().into_iter().collect();
        known.insert("User".to_string());
        assert_eq!(
            reference_of("HasOne<super::user::Entity>", &known, &renamed_defs()),
            r##"{"anyOf":[{"$ref":"#/components/schemas/UserDto"},{"type":"null"}]}"##
        );
    }

    /// Without a registered module-scoped `Schema`, the naming convention is
    /// unchanged.
    #[test]
    fn relation_without_module_schema_key_keeps_the_convention() {
        let known = HashSet::from(["User".to_string()]);
        assert_eq!(
            reference_of("BelongsTo<super::user::Entity>", &known, &HashMap::new()),
            r##"{"anyOf":[{"$ref":"#/components/schemas/User"},{"type":"null"}]}"##
        );
    }
}
