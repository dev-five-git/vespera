//! What the `[..]` arguments and the examples of a `#[route]` hold.

use crate::gather::Gather as _;
/// An HTTP status code literal of `#[route]` (`error_status` / `responses`):
/// an integer inside `range` (`100..=599` for `responses`, the range an
/// OpenAPI response key can name; `400..=599` for `error_status`, the range
/// `args.rs` enforces). Anything else (`0`, `999`, `70_000`) is a compile
/// error with `message`.
fn status_code_literal(
    elem: &syn::Expr,
    lit_int: &syn::LitInt,
    range: &std::ops::RangeInclusive<u16>,
    message: &str,
) -> syn::Result<u16> {
    lit_int
        .base10_parse::<u16>()
        .ok()
        .filter(|code| range.contains(code))
        .ok_or_else(|| syn::Error::new_spanned(elem, message))
}

/// Extract the `u16` error status codes of `error_status = [...]`.
///
/// Every entry must be an integer literal that names an HTTP error status
/// code (`400..=599`, the same rule `args.rs` enforces on the attribute). A
/// dropped entry (a named constant, an out-of-range status) would leave its
/// response undocumented with no diagnostic, so it is a compile error instead.
pub fn extract_error_status_codes(arr: &syn::ExprArray) -> syn::Result<Option<Vec<u16>>> {
    let codes = arr
        .elems
        .iter()
        .map(|elem| match elem {
            syn::Expr::Lit(syn::ExprLit {
                lit: syn::Lit::Int(lit_int),
                ..
            }) => status_code_literal(
                elem,
                lit_int,
                &(400..=599),
                "#[route] `error_status` entries must be HTTP error status codes (integer literals in 400..=599)",
            ),
            _ => Err(syn::Error::new_spanned(
                elem,
                "#[route] `error_status` entries must be integer literals, e.g. `error_status = [400, 404]`",
            )),
        })
        .collect::<syn::Result<Vec<u16>>>()?;
    Ok((!codes.is_empty()).then_some(codes))
}

/// Reject any non-string-literal element of a `[...]` attribute array with a
/// spanned compile error instead of silently dropping it.  A typo such as
/// `security = [bearerAuth]` (missing quotes) or `tags = [users]` would
/// otherwise vanish — and for `security` that silently documents a PROTECTED
/// route as unauthenticated, so this guard is security-relevant.
fn require_string_literal_elems(arr: &syn::ExprArray, attr_name: &str) -> syn::Result<()> {
    for elem in &arr.elems {
        if !matches!(
            elem,
            syn::Expr::Lit(syn::ExprLit {
                lit: syn::Lit::Str(_),
                ..
            })
        ) {
            return Err(syn::Error::new_spanned(
                elem,
                format!(
                    "#[route] `{attr_name}` entries must be string literals, e.g. `{attr_name} = [\"name\"]`"
                ),
            ));
        }
    }
    Ok(())
}

/// Collect every `syn::Lit::Str` value from a validated array.  Call only after
/// [`require_string_literal_elems`] so non-string elements cannot slip through.
pub(super) fn collect_string_literal_values(arr: &syn::ExprArray) -> Vec<String> {
    arr.elems
        .iter()
        .filter_map(|elem| {
            if let syn::Expr::Lit(syn::ExprLit {
                lit: syn::Lit::Str(lit_str),
                ..
            }) = elem
            {
                Some(lit_str.value())
            } else {
                None
            }
        })
        .into_list()
}

/// Extract `String` tags from a `syn::ExprArray`, erroring on any non-string
/// entry.  An all-empty / no-string array yields `None`.
pub fn extract_tag_strings(arr: &syn::ExprArray) -> syn::Result<Option<Vec<String>>> {
    require_string_literal_elems(arr, "tags")?;
    let tags = collect_string_literal_values(arr);
    Ok(if tags.is_empty() { None } else { Some(tags) })
}

pub(super) fn parse_example_string(lit: &syn::LitStr) -> serde_json::Value {
    let value = lit.value();
    serde_json::from_str(&value).unwrap_or(serde_json::Value::String(value))
}

/// Extract typed response status/schema pairs from `responses = [(404, NotFoundError)]`.
///
/// Every entry must be a `(status literal, schema path)` tuple: a malformed
/// entry is a compile error, not a response the document silently lacks.
pub fn extract_typed_responses(arr: &syn::ExprArray) -> syn::Result<Option<Vec<(u16, String)>>> {
    // A status listed twice would keep only the last schema: a compile error,
    // not a documented response that silently disappears.
    let mut seen = std::collections::HashSet::new();
    let responses = arr
        .elems
        .iter()
        .map(|elem| {
            let (status, schema) = typed_response_entry(elem)?;
            if !seen.insert(status) {
                return Err(syn::Error::new_spanned(
                    elem,
                    format!("#[route] `responses` lists status {status} more than once"),
                ));
            }
            Ok((status, schema))
        })
        .collect::<syn::Result<Vec<(u16, String)>>>()?;
    Ok((!responses.is_empty()).then_some(responses))
}

/// One `(status, schema)` entry of `responses = [...]`.
fn typed_response_entry(elem: &syn::Expr) -> syn::Result<(u16, String)> {
    const EXPECTED: &str = "#[route] `responses` entries must be `(status, SchemaType)` pairs, e.g. `responses = [(404, NotFoundError)]`";
    let syn::Expr::Tuple(tuple) = elem else {
        return Err(syn::Error::new_spanned(elem, EXPECTED));
    };
    // The arity is part of the shape: a third element would be dropped.
    if tuple.elems.len() != 2 {
        return Err(syn::Error::new_spanned(elem, EXPECTED));
    }
    let status = match tuple.elems.first() {
        Some(syn::Expr::Lit(syn::ExprLit {
            lit: syn::Lit::Int(lit_int),
            ..
        })) => status_code_literal(
            elem,
            lit_int,
            &(100..=599),
            "#[route] `responses` status codes must be integer literals in 100..=599",
        )?,
        _ => return Err(syn::Error::new_spanned(elem, EXPECTED)),
    };
    let schema_name = match tuple.elems.get(1) {
        Some(syn::Expr::Path(path)) => crate::route::response_type_path(&path.path),
        _ => None,
    }
    .ok_or_else(|| syn::Error::new_spanned(elem, EXPECTED))?;
    Ok((status, schema_name))
}
