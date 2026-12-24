//! The implicit captures of a format string (`format!("{MAX_NAME}")`): names
//! of the source module written inside a string literal, where no path can be
//! re-rooted.

use crate::gather::Gather as _;
use syn::punctuated::Punctuated;

/// The macros that take a format string, and the position of that argument
/// (`write!(out, "..")`, `assert!(cond, "..")`, `assert_eq!(a, b, "..")`): a
/// string literal anywhere else is a value (`assert_eq!(text, "{MAX}")`).
const FORMAT_MACROS: &[(&str, usize)] = &[
    ("format", 0),
    ("format_args", 0),
    ("print", 0),
    ("println", 0),
    ("eprint", 0),
    ("eprintln", 0),
    ("panic", 0),
    ("unreachable", 0),
    ("todo", 0),
    ("unimplemented", 0),
    ("write", 1),
    ("writeln", 1),
    ("assert", 1),
    ("debug_assert", 1),
    ("assert_eq", 2),
    ("assert_ne", 2),
    ("debug_assert_eq", 2),
    ("debug_assert_ne", 2),
];

/// The implicit captures of the format string of the macro `name` (`{name}` /
/// `{name:spec}` / `{:width$}`); none for any other macro.
pub(super) fn format_captures(
    name: &str,
    args: &Punctuated<syn::Expr, syn::Token![,]>,
) -> Vec<String> {
    let position = FORMAT_MACROS
        .iter()
        .find(|(format_macro, _)| *format_macro == name)
        .map(|(_, position)| *position);
    match position.and_then(|position| args.iter().nth(position)) {
        Some(syn::Expr::Lit(syn::ExprLit {
            lit: syn::Lit::Str(format),
            ..
        })) => implicit_captures(&format.value()),
        _ => Vec::new(),
    }
}

/// The identifier a `name = value` format argument names.
pub(super) fn named_arg(arg: &syn::Expr) -> Option<String> {
    match arg {
        syn::Expr::Assign(assign) => ident_of(&assign.left),
        _ => None,
    }
}

/// The single-identifier path `expr` is (`MAX` in `MAX as usize`'s operand).
pub(super) fn ident_of(expr: &syn::Expr) -> Option<String> {
    match expr {
        syn::Expr::Path(path) if path.qself.is_none() => {
            path.path.get_ident().map(ToString::to_string)
        }
        _ => None,
    }
}

/// The implicit named captures of a format string: `{name}` and
/// `{name:spec}` plus the `name$` width / precision references of a spec.
/// Escaped braces (`{{`), positional placeholders (`{}`, `{0}`) and
/// `name$` references to positions (`0$`) are not captures.
fn implicit_captures(format: &str) -> Vec<String> {
    let mut captures = Vec::new();
    let mut rest = format;
    while let Some(open) = rest.find('{') {
        rest = &rest[open + 1..];
        if let Some(escaped) = rest.strip_prefix('{') {
            rest = escaped;
            continue;
        }
        let Some(close) = rest.find('}') else {
            break;
        };
        let (placeholder, after) = rest.split_at(close);
        rest = &after[1..];
        let (arg, spec) = placeholder.split_once(':').unwrap_or((placeholder, ""));
        // Whitespace may follow the argument (`{MAX }`).
        captures.extend(identifier(arg.trim_end()));
        // Every `$`-terminated word of the spec is a reference (`width$`).
        let mut parts: Vec<&str> = spec.split('$').into_list();
        parts.pop();
        captures.extend(parts.into_iter().filter_map(|part| {
            identifier(
                part.rsplit(|c: char| !is_ident_char(c))
                    .next()
                    .unwrap_or_default(),
            )
        }));
    }
    captures
}

fn is_ident_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

/// `text` when it is a plain identifier (not a position like `0`).
fn identifier(text: &str) -> Option<String> {
    let starts = text.chars().next().is_some_and(|c| !c.is_ascii_digit());
    (starts && text.chars().all(is_ident_char)).then(|| text.to_string())
}
