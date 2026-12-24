//! The builtin type names the conversion maps itself. Sidecar of `conversion`.

/// Whether `ident` names a type that this crate already knows how to map to
/// an OpenAPI schema — Rust primitives, `String`/`str`, the chrono/time
/// date-time set, `Uuid`/`Decimal`/`StatusCode`, `FieldData`/`NamedTempFile`
/// (multipart binary), the string-serialized `std::net` addresses / `PathBuf` /
/// `url::Url`, `PhantomData`, and the framework wrapper idents (`Vec`, `Option`,
/// `Box`, `HashSet`, `BTreeSet`, `HashMap`, `BTreeMap`, `HasOne`, `HasMany`,
/// `BelongsTo`, `Result`, `Json`, `Path`, `Query`, `Header`).
///
/// This is the **single source of truth** consulted by both:
///
/// 1. [`super::parse_type_impl`] below — to decide whether the type maps to a
///    specific schema arm (covered by the `matches!` arms at the bottom of
///    the match) or falls through to the unknown-fallback (the any-value
///    schema `{}`).
/// 2. `#[derive(Schema)]` codegen in `schema_impl::derive_schema` —
///    to decide whether a field's leaf type needs a compile-time
///    `T: ::vespera::Schema` assertion (only NON-builtin leaves do).
///
/// Adding a new builtin to the match arms below MUST also add it here, and
/// vice-versa — the [`super::tests_arms::is_builtin_openapi_type_matches_conversion_arms`]
/// test pins the two lists in sync.
#[must_use]
pub const fn is_builtin_openapi_type(ident: &str) -> bool {
    matches!(
        ident.as_bytes(),
        // Signed integers
        b"i8" | b"i16" | b"i32" | b"i64" | b"i128" | b"isize" | b"StatusCode"
        // Unsigned integers
        | b"u8" | b"u16" | b"u32" | b"u64" | b"u128" | b"usize"
        // Floats
        | b"f32" | b"f64"
        // Decimal (rust_decimal / sea_orm re-export — serialized as string)
        | b"Decimal"
        // Bool / char / Uuid
        | b"bool" | b"char" | b"Uuid"
        // String / str
        | b"String" | b"str"
        // Date-time set (chrono + time crates + sea_orm re-exports)
        | b"DateTime"
        | b"NaiveDateTime"
        | b"DateTimeWithTimeZone"
        | b"DateTimeUtc"
        | b"DateTimeLocal"
        | b"OffsetDateTime"
        | b"PrimitiveDateTime"
        | b"NaiveDate" | b"Date"
        | b"NaiveTime" | b"Time"
        | b"Duration"
        // File upload (vespera::multipart / tempfile)
        | b"FieldData" | b"NamedTempFile"
        // std::net / std::path / url — serde writes them as JSON strings
        | b"IpAddr" | b"Ipv4Addr" | b"Ipv6Addr"
        | b"SocketAddr" | b"SocketAddrV4" | b"SocketAddrV6"
        | b"PathBuf" | b"Url"
        // Wrappers / std container types handled BEFORE the leaf match
        // (transparent for schema OR mapped to array/object via generic args).
        | b"Vec" | b"VecDeque" | b"LinkedList" | b"BinaryHeap" | b"HashSet" | b"BTreeSet"
        | b"Option"
        | b"Box" | b"Arc" | b"Rc" | b"Cow"
        | b"HashMap" | b"BTreeMap"
        // std::num::NonZero integers (generic + per-width aliases)
        | b"NonZero"
        | b"NonZeroI8" | b"NonZeroI16" | b"NonZeroI32" | b"NonZeroI64" | b"NonZeroI128"
        | b"NonZeroIsize"
        | b"NonZeroU8" | b"NonZeroU16" | b"NonZeroU32" | b"NonZeroU64" | b"NonZeroU128"
        | b"NonZeroUsize"
        // SeaORM relation wrappers
        | b"HasOne" | b"HasMany" | b"BelongsTo"
        // std::marker — a unit struct to serde
        | b"PhantomData"
        // Result + axum extractor wrappers that have no schema themselves
        // (std::path's `Path` is told by the pointer it is behind)
        | b"Result" | b"Json" | b"Path" | b"Query" | b"Header"
    )
}
