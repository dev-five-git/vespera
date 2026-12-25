use super::Schema;
use std::collections::BTreeMap;

/// `OpenAPI` Components (reusable components)
///
/// `x-*` extension keys are dropped on load (see the `extensions` module docs).
#[derive(Debug, Clone, Default)]
pub struct Components {
    /// Schema definitions
    pub schemas: Option<BTreeMap<String, Schema>>,
    /// Response definitions
    pub responses: Option<BTreeMap<String, crate::route::Response>>,
    /// Parameter definitions
    pub parameters: Option<BTreeMap<String, crate::route::Parameter>>,
    /// Example definitions
    pub examples: Option<BTreeMap<String, crate::route::Example>>,
    /// Request body definitions
    pub request_bodies: Option<BTreeMap<String, crate::route::RequestBody>>,
    /// Header definitions
    pub headers: Option<BTreeMap<String, crate::route::Header>>,
    /// Security scheme definitions
    pub security_schemes: Option<BTreeMap<String, SecurityScheme>>,
    /// Link definitions
    pub links: Option<BTreeMap<String, crate::route::Link>>,
    /// Callback definitions
    /// (each Callback Object's `x-*` extension keys are skipped on deserialize)
    pub callbacks: Option<BTreeMap<String, crate::route::Callback>>,
    /// Reusable Path Item definitions (OpenAPI 3.1)
    pub path_items: Option<BTreeMap<String, crate::route::PathItem>>,
}

crate::record!(Components {
    schemas: "schemas" some by Once,
    responses: "responses" some by Once,
    parameters: "parameters" some by Once,
    examples: "examples" some by Once,
    request_bodies: "requestBodies" some by Once,
    headers: "headers" some by Once,
    security_schemes: "securitySchemes" some by Once,
    links: "links" some by Links,
    callbacks: "callbacks" some by Callbacks,
    path_items: "pathItems" some by Once,
});

/// One OpenAPI Security Requirement Object: security scheme name → the
/// scopes (OAuth2 / OpenID Connect) or role names it requires.
///
/// Every entry of one requirement must be satisfied together (AND); the
/// `security` arrays of an operation / document list alternatives (OR). An
/// empty requirement (`{}`) makes authentication optional.
pub type SecurityRequirement = BTreeMap<String, Vec<String>>;

/// Security scheme type
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SecuritySchemeType {
    ApiKey,
    Http,
    /// OpenAPI's canonical wire name is `mutualTLS`, not `mutualTls`.
    MutualTls,
    /// OpenAPI's canonical wire name is `oauth2`, not `oAuth2`.
    OAuth2,
    OpenIdConnect,
}

crate::record::names!(
    SecuritySchemeType = ApiKey {
        ApiKey: "apiKey",
        Http: "http",
        MutualTls: "mutualTLS",
        OAuth2: "oauth2",
        OpenIdConnect: "openIdConnect",
    }
);

/// Security scheme definition (inline only: a `$ref` key is refused, see
/// [`crate::route`]'s Reference Objects note).
///
/// `x-*` extension keys are dropped on load (see the `extensions` module docs).
#[derive(Debug, Clone)]
pub struct SecurityScheme {
    /// Security scheme type
    pub r#type: SecuritySchemeType,
    /// Description
    pub description: Option<String>,
    /// Name (for API Key)
    pub name: Option<String>,
    /// Location (for API Key: query, header, cookie)
    pub r#in: Option<String>,
    /// Scheme (for HTTP: bearer, basic, etc.)
    pub scheme: Option<String>,
    /// Bearer format (for HTTP Bearer)
    pub bearer_format: Option<String>,
    /// OAuth2 flows (for OAuth2 security schemes).
    pub flows: Option<OAuthFlows>,
    /// OpenID Connect discovery URL (for OpenID Connect security schemes).
    pub open_id_connect_url: Option<String>,
}

crate::record!(SecurityScheme inline {
    r#type: "type" required,
    description: "description" some,
    name: "name" some,
    r#in: "in" some,
    scheme: "scheme" some,
    bearer_format: "bearerFormat" some,
    flows: "flows" some,
    open_id_connect_url: "openIdConnectUrl" some,
});

/// OAuth2 flow definitions for OpenAPI security schemes.
///
/// `x-*` extension keys are dropped on load (see the `extensions` module docs).
#[derive(Debug, Clone)]
pub struct OAuthFlows {
    pub implicit: Option<OAuthFlow>,
    pub password: Option<OAuthFlow>,
    pub client_credentials: Option<OAuthFlow>,
    pub authorization_code: Option<OAuthFlow>,
}

crate::record!(OAuthFlows {
    implicit: "implicit" some,
    password: "password" some,
    client_credentials: "clientCredentials" some,
    authorization_code: "authorizationCode" some,
});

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
#[derive(Debug, Clone)]
pub struct OAuthFlow {
    pub authorization_url: Option<String>,
    pub token_url: Option<String>,
    pub refresh_url: Option<String>,
    pub scopes: BTreeMap<String, String>,
}

crate::record!(OAuthFlow {
    authorization_url: "authorizationUrl" some,
    token_url: "tokenUrl" some,
    refresh_url: "refreshUrl" some,
    scopes: "scopes" required,
});

crate::record::serde!(Components SecurityScheme OAuthFlows OAuthFlow);
