use super::Schema;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// `OpenAPI` Components (reusable components)
///
/// `x-*` extension keys are dropped on load (see the `extensions` module docs).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Components {
    /// Schema definitions
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::extensions::refuse_duplicate_keys"
    )]
    pub schemas: Option<BTreeMap<String, Schema>>,
    /// Response definitions
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::extensions::refuse_duplicate_keys"
    )]
    pub responses: Option<BTreeMap<String, crate::route::Response>>,
    /// Parameter definitions
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::extensions::refuse_duplicate_keys"
    )]
    pub parameters: Option<BTreeMap<String, crate::route::Parameter>>,
    /// Example definitions
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::extensions::refuse_duplicate_keys"
    )]
    pub examples: Option<BTreeMap<String, crate::route::Example>>,
    /// Request body definitions
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::extensions::refuse_duplicate_keys"
    )]
    pub request_bodies: Option<BTreeMap<String, crate::route::RequestBody>>,
    /// Header definitions
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::extensions::refuse_duplicate_keys"
    )]
    pub headers: Option<BTreeMap<String, crate::route::Header>>,
    /// Security scheme definitions
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::extensions::refuse_duplicate_keys"
    )]
    pub security_schemes: Option<BTreeMap<String, SecurityScheme>>,
    /// Link definitions
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::extensions::refuse_duplicate_link_keys"
    )]
    pub links: Option<BTreeMap<String, crate::route::Link>>,
    /// Callback definitions
    /// (each Callback Object's `x-*` extension keys are skipped on deserialize)
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::extensions::skip_callback_extension_keys"
    )]
    pub callbacks: Option<BTreeMap<String, crate::route::Callback>>,
    /// Reusable Path Item definitions (OpenAPI 3.1)
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::extensions::refuse_duplicate_keys"
    )]
    pub path_items: Option<BTreeMap<String, crate::route::PathItem>>,
}

/// One OpenAPI Security Requirement Object: security scheme name → the
/// scopes (OAuth2 / OpenID Connect) or role names it requires.
///
/// Every entry of one requirement must be satisfied together (AND); the
/// `security` arrays of an operation / document list alternatives (OR). An
/// empty requirement (`{}`) makes authentication optional.
pub type SecurityRequirement = BTreeMap<String, Vec<String>>;

/// Security scheme type
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SecuritySchemeType {
    ApiKey,
    Http,
    /// OpenAPI's canonical wire name is `mutualTLS` (not the `camelCase`
    /// `mutualTls` the container rule would produce).
    #[serde(rename = "mutualTLS")]
    MutualTls,
    /// OpenAPI's canonical wire name is `oauth2`; the `camelCase` container
    /// rule would otherwise lowercase only the leading char and emit the
    /// invalid `oAuth2`.
    #[serde(rename = "oauth2")]
    OAuth2,
    OpenIdConnect,
}

/// Security scheme definition (inline only: a `$ref` key is refused, see
/// [`crate::route`]'s Reference Objects note).
///
/// `x-*` extension keys are dropped on load (see the `extensions` module docs).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", remote = "Self")]
pub struct SecurityScheme {
    /// Security scheme type
    pub r#type: SecuritySchemeType,
    /// Description
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Name (for API Key)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Location (for API Key: query, header, cookie)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub r#in: Option<String>,
    /// Scheme (for HTTP: bearer, basic, etc.)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scheme: Option<String>,
    /// Bearer format (for HTTP Bearer)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bearer_format: Option<String>,
    /// OAuth2 flows (for OAuth2 security schemes).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub flows: Option<OAuthFlows>,
    /// OpenID Connect discovery URL (for OpenID Connect security schemes).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub open_id_connect_url: Option<String>,
}

crate::route::inline_only_serde!(SecurityScheme);

/// OAuth2 flow definitions for OpenAPI security schemes.
///
/// `x-*` extension keys are dropped on load (see the `extensions` module docs).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OAuthFlows {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub implicit: Option<OAuthFlow>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub password: Option<OAuthFlow>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub client_credentials: Option<OAuthFlow>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub authorization_code: Option<OAuthFlow>,
}

impl OAuthFlows {
    /// Every flow this object configures, in OpenAPI field order.
    fn configured(&self) -> impl Iterator<Item = &OAuthFlow> {
        [
            self.implicit.as_ref(),
            self.password.as_ref(),
            self.client_credentials.as_ref(),
            self.authorization_code.as_ref(),
        ]
        .into_iter()
        .flatten()
    }

    /// Whether any configured flow declares `scope`.
    #[must_use]
    pub fn declares_scope(&self, scope: &str) -> bool {
        self.configured()
            .any(|flow| flow.scopes.contains_key(scope))
    }

    /// The union of the scopes declared by every configured flow, sorted.
    #[must_use]
    pub fn scope_names(&self) -> std::collections::BTreeSet<&str> {
        self.configured()
            .flat_map(|flow| flow.scopes.keys().map(String::as_str))
            .collect()
    }
}

/// OAuth2 flow definition.
///
/// `x-*` extension keys are dropped on load (see the `extensions` module docs).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OAuthFlow {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub authorization_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub token_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub refresh_url: Option<String>,
    pub scopes: BTreeMap<String, String>,
}
