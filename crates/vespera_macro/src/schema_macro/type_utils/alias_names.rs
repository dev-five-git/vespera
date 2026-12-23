//! The names of the SeaORM / chrono / multipart aliases the type resolver
//! converts, and of what `sea_orm::prelude` exports.

/// Aliases converted whatever path spells them (`sea_orm::prelude::DateTimeUtc`).
pub(super) const SEA_ORM_PATH_ALIASES: &[&str] = &[
    "DateTimeWithTimeZone",
    "DateTimeUtc",
    "DateTimeLocal",
    "FieldData",
    "NamedTempFile",
];

/// The crates whose paths may spell one of [`SEA_ORM_PATH_ALIASES`].
pub(super) const ALIAS_CRATES: &[&str] =
    &["sea_orm", "vespera", "axum_typed_multipart", "tempfile"];

/// chrono names the bare alias maps to `vespera::chrono` whatever the globs
/// import: no other crate's common type carries them (R24-SM4-L1).
pub(super) const CHRONO_ONLY_NAMES: &[&str] =
    &["NaiveDate", "NaiveDateTime", "NaiveTime", "FixedOffset"];

/// The names sea-orm's `prelude` exports that a bare SeaORM-glob name can
/// resolve to (the aliases above, `Uuid`, `Decimal`, ..). The feature-gated
/// ones (`Date` / `Time` / `DateTime` behind `with-chrono`, `TimeDateTime`
/// behind `with-time`, `IpNetwork` behind `with-ipnetwork`, ...) are exported
/// only with their feature, which the macro cannot see, so they are taken as
/// exported (R43-SM4-M1: `IpNetwork` and `TimeDateTime` were routed to an
/// external glob, which does not export them).
pub(super) const SEA_ORM_PRELUDE_NAMES: &[&str] = &[
    "Value",
    "Json",
    "Date",
    "Time",
    "DateTime",
    "DateTimeWithTimeZone",
    "DateTimeUtc",
    "DateTimeLocal",
    "ChronoDate",
    "ChronoTime",
    "ChronoDateTime",
    "ChronoDateTimeWithTimeZone",
    "ChronoDateTimeUtc",
    "ChronoUtc",
    "ChronoDateTimeLocal",
    "ChronoUnixTimestamp",
    "ChronoUnixTimestampMillis",
    "TimeDate",
    "TimeTime",
    "TimeDateTime",
    "TimeDateTimeWithTimeZone",
    "TimeUnixTimestamp",
    "TimeUnixTimestampMillis",
    "Uuid",
    "TextUuid",
    "Decimal",
    "BigDecimal",
    "IpNetwork",
    "PgVector",
];
