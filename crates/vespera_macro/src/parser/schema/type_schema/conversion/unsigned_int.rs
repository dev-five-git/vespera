//! The unsigned-width test behind `NonZero<T>`'s `minimum: 1` (a sidecar of
//! `conversion`, which keeps that file under its line cap).

use syn::Type;
use syn::ext::IdentExt;

use crate::parser::type_groups::strip_type_groups;

/// `true` for the bare unsigned primitive integer idents (`u8`..`u128`, `usize`),
/// looking through `macro_rules!` groups and parentheses (`NonZero<$t>`).
pub(super) fn is_unsigned_int_type(ty: &Type) -> bool {
    matches!(strip_type_groups(ty), Type::Path(type_path)
    if type_path.path.segments.last().is_some_and(|seg| {
        matches!(seg.ident.unraw().to_string().as_str(), "u8" | "u16" | "u32" | "u64" | "u128" | "usize")
    }))
}
