//! RFC 3339 date-times compared as instants (R69-SMB1-L2). A SQL-function
//! default's documented `1970-01-01T00:00:00+00:00` names the same value as
//! the generated `1970-01-01T00:00:00Z`. The macro crate has no date-time
//! dependency, so the few fields are read here. Only the spellings a documented
//! `#[schema(default)]` takes are read: anything else is not an instant.

/// Whether both texts are RFC 3339 date-times naming one instant (the offset's
/// spelling and the fraction's trailing zeros aside).
pub(super) fn same_instant(documented: &str, serde: &str) -> bool {
    matches!(
        (rfc3339_instant(documented), rfc3339_instant(serde)),
        (Some(a), Some(b)) if a == b
    )
}

/// The instant `text` names: its Unix seconds and its fraction digits without
/// trailing zeros. `None` unless `text` is `YYYY-MM-DD`, `T` (or `t` / a space),
/// `HH:MM:SS`, an optional `.fraction`, then `Z` / `z` or `+HH:MM` / `-HH:MM`.
pub(super) fn rfc3339_instant(text: &str) -> Option<(i64, String)> {
    let separators_ok = [(4, "-"), (7, "-"), (13, ":"), (16, ":")]
        .iter()
        .all(|&(at, sep)| text.get(at..at + 1) == Some(sep));
    if !separators_ok || !matches!(text.get(10..11), Some("T" | "t" | " ")) {
        return None;
    }
    let (year, month, day) = (
        digits(text.get(0..4)?)?,
        digits(text.get(5..7)?)?,
        digits(text.get(8..10)?)?,
    );
    let (hour, minute, second) = (
        digits(text.get(11..13)?)?,
        digits(text.get(14..16)?)?,
        digits(text.get(17..19)?)?,
    );
    let date_ok = (1..=12).contains(&month) && (1..=days_in_month(year, month)).contains(&day);
    if !date_ok || hour > 23 || minute > 59 || second > 59 {
        return None;
    }

    let mut rest = text.get(19..)?;
    let mut fraction = "";
    if let Some(after) = rest.strip_prefix('.') {
        let length = after.bytes().take_while(u8::is_ascii_digit).count();
        if length == 0 {
            return None;
        }
        fraction = after.get(..length)?.trim_end_matches('0');
        rest = after.get(length..)?;
    }
    let offset = if matches!(rest, "Z" | "z") {
        0
    } else {
        let bytes = rest.as_bytes();
        if bytes.len() != 6 || bytes[3] != b':' {
            return None;
        }
        let sign = match bytes[0] {
            b'+' => 1,
            b'-' => -1,
            _ => return None,
        };
        let (offset_hour, offset_minute) = (digits(rest.get(1..3)?)?, digits(rest.get(4..6)?)?);
        if offset_hour > 23 || offset_minute > 59 {
            return None;
        }
        sign * (offset_hour * 3_600 + offset_minute * 60)
    };

    let days = days_from_civil(year, month, day);
    let seconds = days * 86_400 + hour * 3_600 + minute * 60 + second - offset;
    Some((seconds, fraction.to_string()))
}

/// `text` as a number when it is one or more ASCII digits (no sign).
fn digits(text: &str) -> Option<i64> {
    if text.is_empty() || !text.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    text.parse().ok()
}

/// The days in `month` of `year` (Gregorian leap years).
fn days_in_month(year: i64, month: i64) -> i64 {
    match month {
        2 if year % 4 == 0 && (year % 100 != 0 || year % 400 == 0) => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

/// Days since 1970-01-01 of a proleptic Gregorian date (civil-from-days inverse,
/// Howard Hinnant's algorithm).
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let year_of_era = year - era * 400;
    let day_of_year = (153 * ((month + 9) % 12) + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}
