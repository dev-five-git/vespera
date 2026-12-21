//! The `(method, path)` pairs one router claims, and the overlaps axum rejects
//! while building it.
//!
//! axum (matchit) panics on these overlaps:
//!
//! * the same method on the same path — whatever the parameter names
//!   (`GET /users/{id}` twice);
//! * one path *shape* spelled with different parameter names at the same
//!   position — `/users/{id}` next to `/users/{user_id}` — **regardless of the
//!   method**: both strings are inserted into one matchit tree, which refuses
//!   the second spelling;
//! * a parameter and a catch-all at the same position — `/files/{name}` next
//!   to `/files/{*path}`, `/{id}` next to `/{*rest}`, `/cmd/{tool}/{sub}` next
//!   to `/cmd/{*path}` — again regardless of the method;
//! * anything after a catch-all (`/files/{*path}/raw`).
//!
//! [`RouteClaims`] detects all of them, so the overlap is a compile error instead of
//! a panic on the first `Router` build.

use std::collections::HashMap;

use crate::parser::openapi_path_template;

/// The shape of an axum path (`{name}` → `{}`, `{*name}` → `{*}`) and its
/// parameter names in order.  `{{` / `}}` escapes become `%7B` / `%7D`, the
/// spelling a merged child's OpenAPI template carries.
pub fn path_shape(path: &str) -> (String, Vec<String>) {
    let mut shape = String::with_capacity(path.len());
    let mut names = Vec::new();
    let mut chars = path.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '{' if chars.next_if_eq(&'{').is_some() => shape.push_str("%7B"),
            '}' if chars.next_if_eq(&'}').is_some() => shape.push_str("%7D"),
            '{' => {
                let catch_all = chars.next_if_eq(&'*').is_some();
                names.push(chars.by_ref().take_while(|&c| c != '}').collect());
                shape.push_str(if catch_all { "{*}" } else { "{}" });
            }
            c => shape.push(c),
        }
    }
    (shape, names)
}

/// The kind of wildcard at one position of a path shape.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WildcardKind {
    /// `{name}`.
    Param,
    /// `{*name}`.
    CatchAll,
    /// A path-final `{name}` of a merged child's OpenAPI template: the
    /// template dropped the `*`, so it may have been either.
    Unknown,
}

/// Every wildcard of `shape` (see [`path_shape`]) as (static shape prefix
/// before it, kind); `None` when something follows a catch-all.
fn wildcard_positions(shape: &str, template: bool) -> Option<Vec<(String, WildcardKind)>> {
    let mut positions = Vec::new();
    let mut prefix = String::with_capacity(shape.len());
    let mut chars = shape.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '{' {
            prefix.push(c);
            continue;
        }
        let catch_all = chars.next_if_eq(&'*').is_some();
        chars.next_if_eq(&'}');
        let last = chars.peek().is_none();
        let kind = if catch_all {
            if !last {
                return None;
            }
            WildcardKind::CatchAll
        } else if template && last {
            WildcardKind::Unknown
        } else {
            WildcardKind::Param
        };
        positions.push((prefix.clone(), kind));
        prefix.push_str(if catch_all { "{*}" } else { "{}" });
    }
    Some(positions)
}

/// Why [`RouteClaims::claim`] refused a route.
#[derive(Debug, PartialEq, Eq)]
pub enum RouteConflict {
    /// The same method and path are already served by `previous`.
    Duplicate {
        /// Upper-case HTTP method.
        method: String,
        /// Owner of the earlier claim.
        previous: String,
    },
    /// `previous_path` is another spelling of the same OpenAPI `template`: axum
    /// serves both (an escaped `{{x}}` brace and a literal `%7Bx%7D` are
    /// different request paths), but one OpenAPI document has one entry per
    /// path template, so only one of them could be documented.
    OpenApiCollision {
        /// The earlier spelling.
        previous_path: String,
        /// Owner of the earlier spelling.
        previous: String,
        /// The OpenAPI path template both spellings document as.
        template: String,
    },
    /// `previous_path` has the same shape but other parameter names.
    ParamNames {
        /// The earlier spelling of the shape.
        previous_path: String,
        /// Owner of the earlier spelling.
        previous: String,
    },
    /// `previous_path` has a parameter where this path has a catch-all (or
    /// the other way round) at the same position.
    WildcardKind {
        /// The earlier path.
        previous_path: String,
        /// Owner of the earlier path.
        previous: String,
    },
    /// The path continues after a catch-all.
    CatchAllNotLast,
}

impl RouteConflict {
    /// The diagnostic for `owner` claiming `method path`.
    pub fn message(&self, path: &str, owner: &str) -> String {
        match self {
            Self::Duplicate { method, previous } => format!(
                "duplicate route: `{method} {path}` is defined by both `{previous}` and \
                 `{owner}` — each (method, path) pair must map to exactly one handler"
            ),
            Self::OpenApiCollision {
                previous_path,
                previous,
                template,
            } => format!(
                "OpenAPI path collision: `{path}` (`{owner}`) and `{previous_path}` \
                 (`{previous}`) are both documented as `{template}` — axum serves them as \
                 two paths, but an OpenAPI document has one entry per path; give one of \
                 them another path"
            ),
            Self::ParamNames {
                previous_path,
                previous,
            } => format!(
                "conflicting route parameters: `{path}` (`{owner}`) and `{previous_path}` \
                 (`{previous}`) are the same route with different parameter names — axum \
                 panics on them when the router is built; use the same parameter names"
            ),
            Self::WildcardKind {
                previous_path,
                previous,
            } => format!(
                "conflicting route wildcards: `{path}` (`{owner}`) and `{previous_path}` \
                 (`{previous}`) put a parameter and a catch-all at the same position — axum \
                 panics on them when the router is built; use one kind of wildcard there"
            ),
            Self::CatchAllNotLast => format!(
                "invalid route: `{path}` (`{owner}`) continues after a catch-all — a \
                 `{{*name}}` parameter must end the path; axum panics on it when the router \
                 is built"
            ),
        }
    }
}

/// The spelling of an axum path with the `*` of its catch-alls dropped. A
/// catch-all `{*rest}` and a merged child's template `{rest}` are one route
/// (their kind is the wildcard check's business), so only a difference in the
/// escaped braces (`{{x}}` against `%7Bx%7D`) makes two spellings of one
/// OpenAPI template (R95-MR3-L1).
pub(super) fn spelling(path: &str) -> String {
    let mut out = String::with_capacity(path.len());
    let mut chars = path.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '{' if chars.next_if_eq(&'{').is_some() => out.push_str("{{"),
            '{' => {
                chars.next_if_eq(&'*');
                out.push('{');
            }
            c => out.push(c),
        }
    }
    out
}

/// Every path one router serves, keyed both exactly and by shape.
#[derive(Clone, Default)]
pub struct RouteClaims {
    /// `(METHOD, OpenAPI path template)` → (first spelling, owner).
    exact: HashMap<(String, String), (String, String)>,
    /// OpenAPI path template → (first spelling, owner), whatever the method:
    /// every other spelling of the template is an `OpenApiCollision`.
    templates: HashMap<String, (String, String)>,
    /// Path shape → (first spelling, its parameter names, owner).
    shapes: HashMap<String, (String, Vec<String>, String)>,
    /// Shape prefix before a wildcard → (its kind, its parameter name, first
    /// path, owner).
    wildcards: HashMap<String, (WildcardKind, String, String, String)>,
}

/// A claim [`RouteClaims::check`] found free: what [`RouteClaims::commit`]
/// records, computed once.
struct ClaimPlan {
    method: String,
    shape: String,
    names: Vec<String>,
    positions: Vec<(String, WildcardKind)>,
    template: String,
}

impl RouteClaims {
    /// Claim `method path` for `owner`; `path` is an axum path (catch-alls
    /// spelled `{*name}`).
    pub fn claim(&mut self, method: &str, path: &str, owner: &str) -> Result<(), RouteConflict> {
        let plan = self.plan(method, path, false)?;
        self.commit(plan, path, owner);
        Ok(())
    }

    /// Claim an OpenAPI template from a merged child's spec: the template
    /// dropped the `*` of a catch-all, so a path-final parameter may be
    /// either kind and never makes a wildcard-kind conflict.
    pub fn claim_template(
        &mut self,
        method: &str,
        path: &str,
        owner: &str,
    ) -> Result<(), RouteConflict> {
        let plan = self.plan(method, path, true)?;
        self.commit(plan, path, owner);
        Ok(())
    }

    /// Whether [`claim`](Self::claim) would accept `method path`, without
    /// claiming it: the same verdict (and the same conflict), the claims left
    /// untouched. Checking a route against a set of claims no longer needs a
    /// clone of the whole set per route.
    pub fn check(&self, method: &str, path: &str) -> Result<(), RouteConflict> {
        self.plan(method, path, false).map(drop)
    }

    /// The checks of a claim (`template`: a merged child's OpenAPI template);
    /// nothing is recorded, so [`commit`](Self::commit) records a plan only
    /// once every check passed.
    fn plan(&self, method: &str, path: &str, template: bool) -> Result<ClaimPlan, RouteConflict> {
        let method = method.to_ascii_uppercase();
        let (shape, names) = path_shape(path);
        let positions =
            wildcard_positions(&shape, template).ok_or(RouteConflict::CatchAllNotLast)?;
        if let Some((previous_path, previous_names, previous)) = self.shapes.get(&shape)
            && *previous_names != names
        {
            return Err(RouteConflict::ParamNames {
                previous_path: previous_path.clone(),
                previous: previous.clone(),
            });
        }
        for ((prefix, kind), name) in positions.iter().zip(&names) {
            let Some((previous_kind, previous_name, previous_path, previous)) =
                self.wildcards.get(prefix)
            else {
                continue;
            };
            let kinds = [*kind, *previous_kind];
            if !kinds.contains(&WildcardKind::Unknown) && previous_kind != kind {
                return Err(RouteConflict::WildcardKind {
                    previous_path: previous_path.clone(),
                    previous: previous.clone(),
                });
            }
            // A template's final `{rest}` may be a catch-all `{*rest}`: then
            // matchit refuses a differently named catch-all at that prefix.
            if kinds.contains(&WildcardKind::Unknown)
                && kinds.contains(&WildcardKind::CatchAll)
                && previous_name != name
            {
                return Err(RouteConflict::ParamNames {
                    previous_path: previous_path.clone(),
                    previous: previous.clone(),
                });
            }
        }
        // One OpenAPI template documents one spelling, whatever the methods: a
        // different spelling of it collides even under another method (R95-MR3-L1).
        let template = openapi_path_template(path);
        if let Some((previous_path, previous)) = self.templates.get(&template)
            && spelling(previous_path) != spelling(path)
        {
            return Err(RouteConflict::OpenApiCollision {
                previous_path: previous_path.clone(),
                previous: previous.clone(),
                template,
            });
        }
        // The key is probed by reference: a free claim moves both parts into
        // the plan.
        let key = (method, template);
        if let Some((previous_path, previous)) = self.exact.get(&key) {
            return Err(if previous_path == path {
                RouteConflict::Duplicate {
                    method: key.0,
                    previous: previous.clone(),
                }
            } else {
                RouteConflict::OpenApiCollision {
                    previous_path: previous_path.clone(),
                    previous: previous.clone(),
                    template: key.1,
                }
            });
        }
        let (method, template) = key;
        Ok(ClaimPlan {
            method,
            shape,
            names,
            positions,
            template,
        })
    }

    /// Record the checked `plan` of `path` for `owner`.
    fn commit(&mut self, plan: ClaimPlan, path: &str, owner: &str) {
        let ClaimPlan {
            method,
            shape,
            names,
            positions,
            template,
        } = plan;
        self.templates
            .entry(template.clone())
            .or_insert_with(|| (path.to_owned(), owner.to_owned()));
        for ((prefix, kind), name) in positions.into_iter().zip(&names) {
            let claim = || (kind, name.clone(), path.to_owned(), owner.to_owned());
            let entry = self.wildcards.entry(prefix).or_insert_with(claim);
            if entry.0 == WildcardKind::Unknown {
                *entry = claim();
            }
        }
        self.shapes
            .entry(shape)
            .or_insert_with(|| (path.to_owned(), names, owner.to_owned()));
        self.exact
            .insert((method, template), (path.to_owned(), owner.to_owned()));
    }
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;

    #[rstest]
    #[case::static_path("/users", "/users", &[])]
    #[case::param("/users/{id}", "/users/{}", &["id"])]
    #[case::catch_all("/files/{*rest}", "/files/{*}", &["rest"])]
    #[case::partial_segment("/f/{name}.json", "/f/{}.json", &["name"])]
    #[case::escaped_braces("/a/{{x}}/{id}", "/a/%7Bx%7D/{}", &["id"])]
    fn shapes_hide_parameter_names(
        #[case] path: &str,
        #[case] shape: &str,
        #[case] names: &[&str],
    ) {
        let (got_shape, got_names) = path_shape(path);
        assert_eq!(got_shape, shape);
        assert_eq!(got_names, names);
    }

    #[rstest]
    #[case::other_method_same_names(&[("get", "/u/{id}"), ("delete", "/u/{id}")], None)]
    #[case::static_next_to_param(&[("get", "/u/me"), ("get", "/u/{id}")], None)]
    #[case::param_vs_catch_all(
        &[("get", "/u/{id}"), ("post", "/u/{*rest}")],
        Some("conflicting route wildcards: `/u/{*rest}` (`second`) and `/u/{id}` (`first`) put a parameter and a catch-all at the same position — axum panics on them when the router is built; use one kind of wildcard there")
    )]
    #[case::catch_all_vs_param_same_method(
        &[("get", "/src/{*filepath}"), ("get", "/src/{file}")],
        Some("conflicting route wildcards: `/src/{file}` (`second`) and `/src/{*filepath}` (`first`) put a parameter and a catch-all at the same position — axum panics on them when the router is built; use one kind of wildcard there")
    )]
    #[case::deeper_param_vs_catch_all(
        &[("get", "/cmd/{tool}/{sub}"), ("get", "/cmd/{*path}")],
        Some("conflicting route wildcards: `/cmd/{*path}` (`second`) and `/cmd/{tool}/{sub}` (`first`) put a parameter and a catch-all at the same position — axum panics on them when the router is built; use one kind of wildcard there")
    )]
    #[case::root_param_vs_catch_all(
        &[("get", "/{id}"), ("delete", "/{*filepath}")],
        Some("conflicting route wildcards: `/{*filepath}` (`second`) and `/{id}` (`first`) put a parameter and a catch-all at the same position — axum panics on them when the router is built; use one kind of wildcard there")
    )]
    #[case::param_vs_catch_all_other_prefix(&[("get", "/a/{id}"), ("get", "/b/{*rest}")], None)]
    #[case::static_next_to_catch_all(&[("get", "/src/x{id}"), ("get", "/src/{*rest}")], None)]
    #[case::escaped_brace_is_static(&[("get", "/a/{{x}}"), ("get", "/a/{*rest}")], None)]
    #[case::text_after_catch_all(
        &[("get", "/u"), ("get", "/f/{*rest}/raw")],
        Some("invalid route: `/f/{*rest}/raw` (`second`) continues after a catch-all — a `{*name}` parameter must end the path; axum panics on it when the router is built")
    )]
    #[case::escaped_brace_and_literal_percent_collide_in_openapi(
        &[("get", "/a/{{x}}"), ("get", "/a/%7Bx%7D")],
        Some("OpenAPI path collision: `/a/%7Bx%7D` (`second`) and `/a/{{x}}` (`first`) are both documented as `/a/%7Bx%7D` — axum serves them as two paths, but an OpenAPI document has one entry per path; give one of them another path")
    )]
    #[case::escaped_brace_and_literal_percent_collide_across_methods(
        &[("get", "/a/{{x}}"), ("post", "/a/%7Bx%7D")],
        Some("OpenAPI path collision: `/a/%7Bx%7D` (`second`) and `/a/{{x}}` (`first`) are both documented as `/a/%7Bx%7D` — axum serves them as two paths, but an OpenAPI document has one entry per path; give one of them another path")
    )]
    #[case::same_spelling_other_method_is_allowed(&[("get", "/a/{{x}}"), ("post", "/a/{{x}}")], None)]
    #[case::same_method_same_path(
        &[("get", "/u/{id}"), ("GET", "/u/{id}")],
        Some("duplicate route: `GET /u/{id}` is defined by both `first` and `second` — each (method, path) pair must map to exactly one handler")
    )]
    #[case::param_names_differ_other_method(
        &[("get", "/u/{id}"), ("delete", "/u/{user_id}")],
        Some("conflicting route parameters: `/u/{user_id}` (`second`) and `/u/{id}` (`first`) are the same route with different parameter names — axum panics on them when the router is built; use the same parameter names")
    )]
    #[case::catch_all_names_differ(
        &[("get", "/f/{*a}"), ("get", "/f/{*b}")],
        Some("conflicting route parameters: `/f/{*b}` (`second`) and `/f/{*a}` (`first`) are the same route with different parameter names — axum panics on them when the router is built; use the same parameter names")
    )]
    fn claims_reject_what_axum_rejects(
        #[case] routes: &[(&str, &str)],
        #[case] expected: Option<&str>,
    ) {
        let mut claims = RouteClaims::default();
        let (method, path) = routes[0];
        claims.claim(method, path, "first").unwrap();
        let (method, path) = routes[1];
        // `check` gives `claim`'s verdict without claiming anything: checking
        // twice answers alike, and the claim that follows still decides.
        let checked = claims
            .check(method, path)
            .err()
            .map(|conflict| conflict.message(path, "second"));
        assert_eq!(checked.as_deref(), expected);
        assert_eq!(claims.check(method, path).is_ok(), expected.is_none());
        let got = claims
            .claim(method, path, "second")
            .err()
            .map(|conflict| conflict.message(path, "second"));
        assert_eq!(got.as_deref(), expected);
    }
}

#[cfg(test)]
mod template_tests {
    use rstest::rstest;

    use super::*;

    /// A merged child's template spells the `{{x}}` escape `%7Bx%7D`: both
    /// are one shape, so different parameter names next to it still conflict.
    #[rstest]
    #[case::parent_first("/a/{{x}}/{id}", "/a/%7Bx%7D/{user_id}", true)]
    #[case::child_first("/a/%7Bx%7D/{user_id}", "/a/{{x}}/{id}", false)]
    fn escaped_braces_match_percent_escapes(
        #[case] first: &str,
        #[case] second: &str,
        #[case] parent_first: bool,
    ) {
        let mut claims = RouteClaims::default();
        let result = if parent_first {
            claims.claim("get", first, "first").unwrap();
            claims.claim_template("post", second, "second")
        } else {
            claims.claim_template("get", first, "first").unwrap();
            claims.claim("post", second, "second")
        };
        assert!(
            matches!(result, Err(RouteConflict::ParamNames { .. })),
            "{result:?}"
        );
    }

    /// The same method on one template whose catch-all `*` is spelled in only one
    /// of the two paths is the same route up to that `*`: the exact entry names
    /// the first spelling, so the second is an OpenAPI collision (not a duplicate).
    #[test]
    fn same_method_hit_on_a_template_names_the_other_spelling() {
        let mut claims = RouteClaims::default();
        claims.claim_template("get", "/f/{*rest}", "first").unwrap();
        let result = claims.claim_template("get", "/f/{rest}", "second");
        assert!(
            matches!(result, Err(RouteConflict::OpenApiCollision { .. })),
            "{result:?}"
        );
    }

    /// R95-MR3-L1: a merged child's template is claimed by its OpenAPI spelling,
    /// so the other spelling collides with it under any method, in either order;
    /// the same spelling under another method stays allowed.
    #[test]
    fn different_spelling_of_one_template_collides_across_methods() {
        let mut claims = RouteClaims::default();
        claims.claim("get", "/a/{{x}}", "first").unwrap();
        let result = claims.claim_template("post", "/a/%7Bx%7D", "child");
        assert!(
            matches!(result, Err(RouteConflict::OpenApiCollision { .. })),
            "{result:?}"
        );

        let mut claims = RouteClaims::default();
        claims.claim_template("get", "/a/%7Bx%7D", "child").unwrap();
        let result = claims.claim("post", "/a/{{x}}", "first");
        assert!(
            matches!(result, Err(RouteConflict::OpenApiCollision { .. })),
            "{result:?}"
        );
        claims
            .claim_template("post", "/a/%7Bx%7D", "child")
            .unwrap();
    }

    /// A merged child's template drops the `*`, so its path-final parameter is
    /// compatible with either kind; a non-final one is still a parameter.
    #[rstest]
    #[case::final_template_param_vs_catch_all("/f/{*rest}", "/f/{rest}", true)]
    #[case::final_template_param_vs_param("/f/{id}", "/f/{id}", true)]
    #[case::template_first_then_catch_all("/f/{rest}", "/f/{*rest}", true)]
    #[case::non_final_template_param_vs_catch_all("/f/{*rest}", "/f/{id}/x", false)]
    #[case::final_template_param_vs_other_catch_all("/f/{*path}", "/f/{rest}", false)]
    #[case::template_first_then_other_catch_all("/f/{rest}", "/f/{*path}", false)]
    fn template_wildcards(#[case] first: &str, #[case] second: &str, #[case] compatible: bool) {
        let mut claims = RouteClaims::default();
        if first.contains('*') {
            claims.claim("get", first, "first").unwrap();
            let result = claims.claim_template("post", second, "second");
            assert_eq!(result.is_ok(), compatible, "{result:?}");
        } else {
            claims.claim_template("get", first, "first").unwrap();
            assert_eq!(claims.claim("post", second, "second").is_ok(), compatible);
            // The real kind replaced the unknown one: a parameter now conflicts.
            if compatible && second.contains('*') {
                assert!(matches!(
                    claims.claim("put", "/f/{rest}", "third"),
                    Err(RouteConflict::WildcardKind { .. })
                ));
            }
        }
    }
}
