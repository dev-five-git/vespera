use std::collections::{BTreeMap, btree_map::Entry};

use proc_macro2::Span;
use vespera_core::{openapi::OpenApi, schema::SecurityScheme};

use crate::{
    error::MacroResult,
    metadata::{CollectedMetadata, StructMetadata},
};

/// Tracks component definitions (schemas and security schemes) and their
/// source while exported apps are folded into a parent document.
pub(super) struct SchemaMergeGuard {
    metadata: CollectedMetadata,
    /// Security scheme name -> (serialized definition, origin of the first
    /// definition). `OpenApi::merge` keeps the first entry per name, so a
    /// later different definition would otherwise vanish silently.
    security_schemes: BTreeMap<String, (String, String)>,
}

impl SchemaMergeGuard {
    pub(super) fn new(parent: &OpenApi) -> MacroResult<Self> {
        let mut guard = Self {
            metadata: CollectedMetadata::new(),
            security_schemes: BTreeMap::new(),
        };
        guard.record(parent, "the parent app", Span::call_site())?;
        Ok(guard)
    }

    /// Reject a child whose component name is already attached to a different
    /// JSON Schema. Equal definitions are intentionally retained as normal
    /// deduplication.
    pub(super) fn check_child(
        &mut self,
        child: &OpenApi,
        child_origin: &str,
        span: Span,
    ) -> MacroResult<()> {
        self.record(child, child_origin, span)
    }

    fn record(&mut self, document: &OpenApi, origin: &str, span: Span) -> MacroResult<()> {
        let components = document.components.as_ref();
        self.record_security_schemes(
            components.and_then(|components| components.security_schemes.as_ref()),
            origin,
            span,
        )?;
        let Some(schemas) = components.and_then(|components| components.schemas.as_ref()) else {
            return Ok(());
        };

        for (name, schema) in schemas {
            let definition = super::json::to_string(schema).map_err(|error| {
                syn::Error::new(
                    span,
                    format!(
                        "OpenAPI merge: failed to compare schema `{name}` from {origin}. Error: {error}."
                    ),
                )
            })?;

            self.metadata.structs.push(
                StructMetadata::new(name.clone(), definition)
                    .with_source_identity(origin.to_string()),
            );
        }

        self.metadata
            .check_duplicate_schema_names()
            .map_err(|message| syn::Error::new(span, format!("OpenAPI merge: {message}")))
    }

    /// Security schemes follow the same rule as schemas: one name, one
    /// definition across the parent and every child. Identical definitions
    /// deduplicate; a different one is a spanned error naming both origins.
    fn record_security_schemes(
        &mut self,
        schemes: Option<&BTreeMap<String, SecurityScheme>>,
        origin: &str,
        span: Span,
    ) -> MacroResult<()> {
        for (name, scheme) in schemes.into_iter().flatten() {
            let definition = super::json::to_string(scheme).map_err(|error| syn::Error::new(span, format!("OpenAPI merge: failed to compare security scheme `{name}` from {origin}. Error: {error}.")))?;
            match self.security_schemes.entry(name.clone()) {
                Entry::Vacant(slot) => {
                    slot.insert((definition, origin.to_string()));
                }
                Entry::Occupied(slot) => {
                    let (first_definition, first_origin) = slot.get();
                    if *first_definition != definition {
                        return Err(syn::Error::new(
                            span,
                            format!(
                                "OpenAPI merge: security scheme `{name}` has conflicting definitions: it comes from {first_origin} and from {origin}. Rename one of the schemes or declare it identically in every app."
                            ),
                        ));
                    }
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn document(schema: &serde_json::Value) -> OpenApi {
        serde_json::from_value(serde_json::json!({
            "openapi": "3.1.0",
            "info": { "title": "test", "version": "1.0.0" },
            "paths": {},
            "components": { "schemas": { "ExampleItem": schema } }
        }))
        .unwrap()
    }

    #[test]
    fn different_same_named_schemas_are_rejected_with_both_origins() {
        let parent = document(&serde_json::json!({
            "type": "object",
            "properties": { "id": { "type": "string" } }
        }));
        let child = document(&serde_json::json!({
            "type": "object",
            "properties": { "collisionMarker": { "type": "boolean" } }
        }));
        let mut guard = SchemaMergeGuard::new(&parent).unwrap();

        let error = guard
            .check_child(&child, "merged app `plugin_b::PluginB`", Span::call_site())
            .expect_err("different definitions must fail");
        let message = error.to_string();

        assert!(message.contains("Duplicate OpenAPI schema name 'ExampleItem'"));
        assert!(message.contains("plugin_b::PluginB"));
        assert!(message.contains("parent app"));
    }

    #[test]
    fn identical_same_named_schemas_are_accepted() {
        let schema = serde_json::json!({
            "type": "object",
            "properties": {
                "error": { "type": "string" },
                "code": { "type": "integer" }
            },
            "required": ["error", "code"]
        });
        let parent = document(&schema);
        let child = document(&schema);
        let mut guard = SchemaMergeGuard::new(&parent).unwrap();

        guard
            .check_child(&child, "merged app `plugin::Plugin`", Span::call_site())
            .expect("identical definitions should deduplicate");
    }

    #[test]
    fn a_schema_defined_once_is_unaffected() {
        let parent = document(&serde_json::json!({ "type": "string" }));

        SchemaMergeGuard::new(&parent).expect("one definition should be accepted");
    }

    /// `/api/users` and `/users` both derive the `Users` namespace (the `api`
    /// segment is dropped), so their `ExampleItem` components collide as
    /// `UsersExampleItem`. Different bodies are a spanned error naming both
    /// apps and the component; the same body from both is deduplicated.
    #[test]
    fn colliding_export_namespaces_with_different_bodies_are_rejected() {
        use crate::router_codegen::{namespace_export_schemas, schema_namespace_from_prefix};

        let namespaced = |prefix: &str, body: serde_json::Value| {
            let mut doc = document(&body);
            namespace_export_schemas(
                &mut doc,
                &CollectedMetadata::new(),
                &schema_namespace_from_prefix(prefix),
            )
            .unwrap();
            doc
        };
        let id_body =
            serde_json::json!({ "type": "object", "properties": { "id": { "type": "integer" } } });
        let email_body = serde_json::json!({ "type": "object", "properties": { "email": { "type": "string" } } });
        let empty: OpenApi = serde_json::from_value(serde_json::json!({
            "openapi": "3.1.0",
            "info": { "title": "test", "version": "1.0.0" },
            "paths": {}
        }))
        .unwrap();
        let mut guard = SchemaMergeGuard::new(&empty).unwrap();
        guard
            .check_child(
                &namespaced("/api/users", id_body),
                "merged app `users_api`",
                Span::call_site(),
            )
            .unwrap();

        let error = guard
            .check_child(
                &namespaced("/users", email_body),
                "merged app `users`",
                Span::call_site(),
            )
            .expect_err("two namespaces with one name and different bodies must fail")
            .to_string();

        assert!(error.contains("'UsersExampleItem'"), "{error}");
        assert!(error.contains("merged app `users_api`"), "{error}");
        assert!(error.contains("merged app `users`"), "{error}");

        let mut same = SchemaMergeGuard::new(&empty).unwrap();
        let shared = serde_json::json!({ "type": "string" });
        same.check_child(
            &namespaced("/api/users", shared.clone()),
            "a",
            Span::call_site(),
        )
        .unwrap();
        same.check_child(&namespaced("/users", shared), "b", Span::call_site())
            .expect("identical namespaced definitions deduplicate");
    }

    #[test]
    fn child_to_child_conflict_reports_the_first_child() {
        let empty: OpenApi = serde_json::from_value(serde_json::json!({
            "openapi": "3.1.0",
            "info": { "title": "test", "version": "1.0.0" },
            "paths": {}
        }))
        .unwrap();
        let first = document(&serde_json::json!({ "type": "string" }));
        let second = document(&serde_json::json!({ "type": "integer" }));
        let mut guard = SchemaMergeGuard::new(&empty).unwrap();
        guard
            .check_child(&first, "merged app `plugin_a::PluginA`", Span::call_site())
            .unwrap();

        let error = guard
            .check_child(&second, "merged app `plugin_b::PluginB`", Span::call_site())
            .expect_err("the later child must conflict with the first");
        let message = error.to_string();

        assert!(message.contains("plugin_a::PluginA"));
        assert!(message.contains("plugin_b::PluginB"));
    }

    fn document_with_security_scheme(scheme: &serde_json::Value) -> OpenApi {
        serde_json::from_value(serde_json::json!({
            "openapi": "3.1.0",
            "info": { "title": "test", "version": "1.0.0" },
            "paths": {},
            "components": { "securitySchemes": { "bearerAuth": scheme } }
        }))
        .unwrap()
    }

    /// A child's `bearerAuth` must not silently lose to the parent's: the
    /// child operations would be documented with the parent's scheme.
    #[test]
    fn same_named_security_schemes_with_different_definitions_are_rejected() {
        let parent = document_with_security_scheme(
            &serde_json::json!({ "type": "http", "scheme": "bearer" }),
        );
        let child = document_with_security_scheme(
            &serde_json::json!({ "type": "apiKey", "name": "X-Api-Key", "in": "header" }),
        );
        let mut guard = SchemaMergeGuard::new(&parent).unwrap();

        let message = guard
            .check_child(&child, "merged app `plugin_b::PluginB`", Span::call_site())
            .expect_err("different security schemes must fail")
            .to_string();

        assert!(
            message.contains("security scheme `bearerAuth`"),
            "{message}"
        );
        assert!(message.contains("parent app"), "{message}");
        assert!(message.contains("plugin_b::PluginB"), "{message}");
    }

    #[test]
    fn identical_security_schemes_are_accepted() {
        let scheme = serde_json::json!({ "type": "http", "scheme": "bearer" });
        let parent = document_with_security_scheme(&scheme);
        let child = document_with_security_scheme(&scheme);
        let mut guard = SchemaMergeGuard::new(&parent).unwrap();

        guard
            .check_child(&child, "merged app `plugin::Plugin`", Span::call_site())
            .expect("identical security schemes should deduplicate");
    }

    /// Two children with the same `oauth2` scheme name but different scopes
    /// are a conflict too; the second child is the one reported.
    #[test]
    fn child_to_child_security_scheme_conflict_names_both_children() {
        let empty: OpenApi = serde_json::from_value(serde_json::json!({
            "openapi": "3.1.0",
            "info": { "title": "test", "version": "1.0.0" },
            "paths": {}
        }))
        .unwrap();
        let oauth = |scope: &str| {
            document_with_security_scheme(&serde_json::json!({
                "type": "oauth2",
                "flows": { "implicit": {
                    "authorizationUrl": "https://auth.example/authorize",
                    "scopes": { (scope): "scope" }
                } }
            }))
        };
        let mut guard = SchemaMergeGuard::new(&empty).unwrap();
        guard
            .check_child(&oauth("read:users"), "merged app `a::A`", Span::call_site())
            .unwrap();

        let message = guard
            .check_child(
                &oauth("write:users"),
                "merged app `b::B`",
                Span::call_site(),
            )
            .expect_err("differing oauth2 scopes must conflict")
            .to_string();

        assert!(message.contains("merged app `a::A`"), "{message}");
        assert!(message.contains("merged app `b::B`"), "{message}");
    }
}
