//! Differential oracle of the `garde::Validate` impl `#[derive(Schema)]` writes from
//! `#[schema(..)]` rules: every struct `V<n>` below has a twin `G<n>` with the same fields
//! whose rules are written as `#[garde(..)]` and checked by garde's own derive. For the
//! same random values both report the same errors: the same paths (the wire names) and the
//! same messages. The structs are a random slice (rules, field types, serde names, `flatten`,
//! nested `dive`) taken from a fixed seed.
#![cfg(feature = "validation")]
#![allow(clippy::all, clippy::pedantic, clippy::nursery, unused)]

use ::garde::Validate;
use ::vespera::Schema;

/// splitmix64: the values are the same on every run.
pub struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
    fn below(&mut self, n: usize) -> usize {
        usize::try_from(self.next() % n as u64).unwrap()
    }
}

fn same<T: Clone>(value: T) -> (T, T) {
    (value.clone(), value)
}

fn opt<A, B>(r: &mut Rng, f: impl Fn(&mut Rng) -> (A, B)) -> (Option<A>, Option<B>) {
    if r.below(4) == 0 {
        (None, None)
    } else {
        let (a, b) = f(r);
        (Some(a), Some(b))
    }
}

fn list<A, B>(r: &mut Rng, f: impl Fn(&mut Rng) -> (A, B)) -> (Vec<A>, Vec<B>) {
    (0..r.below(6)).map(|_| f(r)).unzip()
}

type Map<T> = std::collections::BTreeMap<String, T>;

fn map<A, B>(r: &mut Rng, f: impl Fn(&mut Rng) -> (A, B)) -> (Map<A>, Map<B>) {
    let (a, b) = list(r, f);
    let key = |i: usize| ["k", "a.b", "", "é", "x y", "0"][i].to_owned();
    let a = a
        .into_iter()
        .enumerate()
        .map(|(i, a)| (key(i), a))
        .collect();
    (
        a,
        b.into_iter()
            .enumerate()
            .map(|(i, b)| (key(i), b))
            .collect(),
    )
}

/// A text of about `min` to `max` characters, or one a format or pattern rule accepts.
fn text(r: &mut Rng, min: usize, max: usize) -> String {
    const POOL: [&str; 16] = [
        "",
        "foo",
        "bar",
        "a_1",
        "12",
        "user@example.com",
        "a@b",
        "https://example.com/x?y=1",
        "mailto:a@b.c",
        "/relative",
        "127.0.0.1",
        "256.0.0.1",
        "::1",
        "2001:db8::ff00:42:8329",
        " ",
        "Foo-1",
    ];
    const CHARS: [&str; 7] = ["a", "0", "_", "é", "한", "👍", " "];
    if r.below(2) == 0 {
        return POOL[r.below(POOL.len())].to_owned();
    }
    let around = if r.below(2) == 0 { min } else { max };
    let (length, uniform) = ((around + r.below(3)).saturating_sub(1), r.below(2) == 0);
    let first = r.below(CHARS.len());
    (0..length)
        .map(|_| CHARS[if uniform { first } else { r.below(CHARS.len()) }])
        .collect()
}

/// A bound, a neighbour of one, or an end of the type.
fn int<T: Copy>(
    r: &mut Rng,
    bounds: &[T],
    min: T,
    max: T,
    add: impl Fn(T, T) -> Option<T>,
    sub: impl Fn(T, T) -> Option<T>,
) -> T
where
    T: From<bool>,
{
    let (one, bound) = (T::from(true), bounds[r.below(bounds.len())]);
    let options = [
        Some(bound),
        add(bound, one),
        sub(bound, one),
        Some(min),
        Some(max),
        Some(T::from(false)),
        Some(one),
    ];
    options[r.below(options.len())].unwrap_or(bound)
}

macro_rules! near {
    ($name:ident, $ty:ident) => {
        fn $name(r: &mut Rng, bounds: &[$ty]) -> $ty {
            let bound = bounds[r.below(bounds.len())];
            [
                bound,
                bound.next_up(),
                bound.next_down(),
                0.0,
                -0.0,
                $ty::MIN,
                $ty::MAX,
                $ty::MIN_POSITIVE,
                bound + 1.0,
                bound - 1.0,
            ][r.below(10)]
        }
    };
}
near!(f32_near, f32);
near!(f64_near, f64);

/// The sorted `path: message` lines of a report (garde checks the fields by name, vespera
/// as declared).
fn lines(value: &impl Validate<Context = ()>, path: impl Fn(&str) -> String) -> Vec<String> {
    let report = value.validate().err();
    let mut lines: Vec<String> = report
        .iter()
        .flat_map(|report| report.iter())
        .map(|(at, error)| format!("{}: {error}", path(&at.to_string())))
        .collect();
    lines.sort();
    lines
}

/// The path of a twin's error as vespera reports it. garde names a field by its identifier
/// whatever its `rename(..)` says, so the fields of the twins are numbered and `WIRE` gives
/// the wire name of each: `~` for a flattened one, a level the wire does not have.
fn on_the_wire(path: &str) -> String {
    let parts = path.split_inclusive(['.', '[', ']']).map(|part| {
        let name = part.trim_end_matches(['.', '[', ']']);
        let mut entries = WIRE.split('|');
        match entries.find_map(|entry| entry.strip_prefix(name)?.strip_prefix('=')) {
            Some(wire) => part.replacen(name, wire, 1),
            None => part.to_owned(),
        }
    });
    let path = parts.collect::<String>().replace(".~", "");
    let path = path.strip_prefix('~').unwrap_or(&path);
    path.strip_prefix('.').unwrap_or(path).to_owned()
}

fn agree<V, G>(seen: &mut [usize; 2], n: u64, make: impl Fn(&mut Rng) -> (V, G))
where
    V: Validate<Context = ()>,
    G: Validate<Context = ()>,
{
    let mut r = Rng(n);
    for _ in 0..ROUNDS {
        let (v, g) = make(&mut r);
        let expected = lines(&g, on_the_wire);
        assert_eq!(lines(&v, str::to_owned), expected, "struct {n}");
        seen[usize::from(expected.is_empty())] += 1;
    }
}

const ROUNDS: usize = 200;

const WIRE: &str = "g0_0=HTTP2-URL|g0_1=VESPERA|g0_2=FN|g0_3=CORE|g0_4=näme4|g0_5=X|g0_6=A-B|g1_0=näme0|\
g1_1=X|g1_2=PAGE-SIZE|g2_0=std|g2_1=result|g2_2=x.y2|g2_3=fn|g2_4=title|g3_0=a_b|\
g3_1=long_field_name_2|g3_2=x|g3_3=report|g3_4=garde|g4_0=LongFieldName2|g4_1=Report|\
g5_0=value|g5_1=name|g5_2=Wire Name2|g5_3=ok|g5_4=err|g5_5=result|g6_0=fn|g6_1=page_size|\
g6_2=path|g7_0=~|g7_1=a_b|g7_2=vespera|g7_3=core|g7_4=wire-name4|g8_0=vespera|\
g8_1=user_id|g8_2=wire-name2|g8_3=~|g8_4=value|g9_0=err|g9_1=path|g9_2=title|g9_3=std|\
g9_4=Wire Name4|g10_0=fn|g10_1=match|g10_2=result|g10_3=x.y3|g11_0=fn|g11_1=http2_url|\
g11_2=x";

#[derive(Schema, serde::Deserialize)]
#[serde(rename_all = "SCREAMING-KEBAB-CASE")]
pub struct V0 {
    #[schema(max_items = 1)]
    pub http2_url: Vec<u8>,
    #[schema(maximum = 0.5)]
    pub vespera: Option<i64>,
    #[schema(minimum = 4.5, maximum = 100.5)]
    pub r#fn: usize,
    #[schema(max_items = 2)]
    pub core: Option<std::collections::BTreeMap<String, u8>>,
    #[schema(min_items = 2, max_items = 2)]
    #[serde(rename = "näme4")]
    pub r#match: Option<std::collections::BTreeMap<String, u8>>,
    #[schema(min_items = 0, max_items = 2)]
    pub x: std::collections::VecDeque<u8>,
    #[schema(max_length = 14, format = "ipv4")]
    pub a_b: String,
}
#[derive(garde::Validate)]
pub struct G0 {
    #[garde(length(simple, max = 1))]
    pub g0_0: Vec<u8>,
    #[garde(range(max = 0))]
    pub g0_1: Option<i64>,
    #[garde(range(min = 5, max = 100))]
    pub g0_2: usize,
    #[garde(length(max = 2))]
    pub g0_3: Option<std::collections::BTreeMap<String, u8>>,
    #[garde(length(min = 2, max = 2))]
    pub g0_4: Option<std::collections::BTreeMap<String, u8>>,
    #[garde(length(min = 0, max = 2))]
    pub g0_5: std::collections::VecDeque<u8>,
    #[garde(length(chars, max = 14), ipv4)]
    pub g0_6: String,
}
fn make0(r: &mut Rng) -> (V0, G0) {
    let (v0, g0): (Vec<u8>, Vec<u8>) = list(r, |r| same(r.below(200) as u8));
    let (v1, g1): (Option<i64>, Option<i64>) = opt(r, |r| {
        same(int(
            r,
            &[-1, 0],
            i64::MIN,
            i64::MAX,
            |v, by| v.checked_add(by),
            |v, by| v.checked_sub(by),
        ))
    });
    let (v2, g2): (usize, usize) = same(int(
        r,
        &[5, 100],
        usize::MIN,
        usize::MAX,
        |v, by| v.checked_add(by),
        |v, by| v.checked_sub(by),
    ));
    let (v3, g3): (
        Option<std::collections::BTreeMap<String, u8>>,
        Option<std::collections::BTreeMap<String, u8>>,
    ) = opt(r, |r| map(r, |r| same(r.below(200) as u8)));
    let (v4, g4): (
        Option<std::collections::BTreeMap<String, u8>>,
        Option<std::collections::BTreeMap<String, u8>>,
    ) = opt(r, |r| map(r, |r| same(r.below(200) as u8)));
    let (v5, g5): (
        std::collections::VecDeque<u8>,
        std::collections::VecDeque<u8>,
    ) = {
        let (a, b) = list(r, |r| same(r.below(200) as u8));
        (a.into(), b.into())
    };
    let (v6, g6): (String, String) = same({
        let v = text(r, 3, 14);
        v
    });
    (
        V0 {
            http2_url: v0,
            vespera: v1,
            r#fn: v2,
            core: v3,
            r#match: v4,
            x: v5,
            a_b: v6,
        },
        G0 {
            g0_0: g0,
            g0_1: g1,
            g0_2: g2,
            g0_3: g3,
            g0_4: g4,
            g0_5: g5,
            g0_6: g6,
        },
    )
}
#[derive(Schema, serde::Deserialize)]
#[serde(rename_all = "SCREAMING-KEBAB-CASE")]
pub struct V1 {
    #[schema(pattern = "^[^ ]{1,4}$")]
    #[serde(rename(serialize = "out0", deserialize = "näme0"))]
    pub report: std::borrow::Cow<'static, str>,
    #[schema(min_items = 1, max_items = 1, dive)]
    pub x: Vec<V0>,
    #[schema(min_length = 4, max_length = 11, format = "date-time")]
    pub page_size: String,
}
#[derive(garde::Validate)]
pub struct G1 {
    #[garde(pattern("^[^ ]{1,4}$"))]
    pub g1_0: std::borrow::Cow<'static, str>,
    #[garde(length(min = 1, max = 1), dive)]
    pub g1_1: Vec<G0>,
    #[garde(length(chars, min = 4, max = 11))]
    pub g1_2: String,
}
fn make1(r: &mut Rng) -> (V1, G1) {
    let (v0, g0): (
        std::borrow::Cow<'static, str>,
        std::borrow::Cow<'static, str>,
    ) = same({
        let v = text(r, 0, 3);
        v.into()
    });
    let (v1, g1): (Vec<V0>, Vec<G0>) = list(r, |r| make0(r));
    let (v2, g2): (String, String) = same({
        let v = text(r, 4, 11);
        v
    });
    (
        V1 {
            report: v0,
            x: v1,
            page_size: v2,
        },
        G1 {
            g1_0: g0,
            g1_1: g1,
            g1_2: g2,
        },
    )
}
#[derive(Schema, serde::Deserialize)]
pub struct V2 {
    #[schema(pattern = "^[a-z0-9_]+$")]
    pub std: std::borrow::Cow<'static, str>,
    #[schema(minimum = 3, maximum = 100.5)]
    pub result: Option<f64>,
    #[schema(min_length = 2, max_length = 13, format = "email")]
    #[serde(rename(serialize = "out2", deserialize = "x.y2"))]
    pub garde: String,
    #[schema(min_length = 3, format = "ipv6")]
    pub r#fn: String,
    #[schema(min_length = 2, pattern = "[0-9]{2}", format = "email")]
    pub title: std::borrow::Cow<'static, str>,
}
#[derive(garde::Validate)]
pub struct G2 {
    #[garde(pattern("^[a-z0-9_]+$"))]
    pub g2_0: std::borrow::Cow<'static, str>,
    #[garde(range(min = 3.0, max = 100.5))]
    pub g2_1: Option<f64>,
    #[garde(length(chars, min = 2, max = 13), email)]
    pub g2_2: String,
    #[garde(length(chars, min = 3), ipv6)]
    pub g2_3: String,
    #[garde(length(chars, min = 2), pattern("[0-9]{2}"), email)]
    pub g2_4: std::borrow::Cow<'static, str>,
}
fn make2(r: &mut Rng) -> (V2, G2) {
    let (v0, g0): (
        std::borrow::Cow<'static, str>,
        std::borrow::Cow<'static, str>,
    ) = same({
        let v = text(r, 0, 3);
        v.into()
    });
    let (v1, g1): (Option<f64>, Option<f64>) = opt(r, |r| same(f64_near(r, &[3.0, 100.5])));
    let (v2, g2): (String, String) = same({
        let v = text(r, 2, 13);
        v
    });
    let (v3, g3): (String, String) = same({
        let v = text(r, 3, 9);
        v
    });
    let (v4, g4): (
        std::borrow::Cow<'static, str>,
        std::borrow::Cow<'static, str>,
    ) = same({
        let v = text(r, 2, 5);
        v.into()
    });
    (
        V2 {
            std: v0,
            result: v1,
            garde: v2,
            r#fn: v3,
            title: v4,
        },
        G2 {
            g2_0: g0,
            g2_1: g1,
            g2_2: g2,
            g2_3: g3,
            g2_4: g4,
        },
    )
}
#[derive(Schema, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub struct V3 {
    #[schema(maximum = 100.5)]
    pub a_b: i128,
    #[schema(max_items = 0)]
    pub long_field_name_2: Option<std::collections::BTreeSet<u8>>,
    #[schema(min_length = 4, pattern = "^\\p{L}*$")]
    pub x: std::borrow::Cow<'static, str>,
    #[schema(max_length = 4)]
    pub report: Option<Option<String>>,
    #[schema(dive)]
    pub garde: Option<Vec<V0>>,
}
#[derive(garde::Validate)]
pub struct G3 {
    #[garde(range(max = 100))]
    pub g3_0: i128,
    #[garde(length(max = 0))]
    pub g3_1: Option<std::collections::BTreeSet<u8>>,
    #[garde(length(chars, min = 4), pattern("^\\p{L}*$"))]
    pub g3_2: std::borrow::Cow<'static, str>,
    #[garde(length(chars, max = 4))]
    pub g3_3: Option<Option<String>>,
    #[garde(dive)]
    pub g3_4: Option<Vec<G0>>,
}
fn make3(r: &mut Rng) -> (V3, G3) {
    let (v0, g0): (i128, i128) = same(int(
        r,
        &[-7, 100],
        i128::MIN,
        i128::MAX,
        |v, by| v.checked_add(by),
        |v, by| v.checked_sub(by),
    ));
    let (v1, g1): (
        Option<std::collections::BTreeSet<u8>>,
        Option<std::collections::BTreeSet<u8>>,
    ) = opt(r, |r| {
        let (a, _) = list(r, |r| same(r.below(200) as u8));
        same(a.into_iter().collect())
    });
    let (v2, g2): (
        std::borrow::Cow<'static, str>,
        std::borrow::Cow<'static, str>,
    ) = same({
        let v = text(r, 4, 12);
        v.into()
    });
    let (v3, g3): (Option<Option<String>>, Option<Option<String>>) = opt(r, |r| {
        opt(r, |r| {
            same({
                let v = text(r, 0, 4);
                v
            })
        })
    });
    let (v4, g4): (Option<Vec<V0>>, Option<Vec<G0>>) = opt(r, |r| list(r, |r| make0(r)));
    (
        V3 {
            a_b: v0,
            long_field_name_2: v1,
            x: v2,
            report: v3,
            garde: v4,
        },
        G3 {
            g3_0: g0,
            g3_1: g1,
            g3_2: g2,
            g3_3: g3,
            g3_4: g4,
        },
    )
}
#[derive(Schema, serde::Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct V4 {
    #[schema(min_items = 1, max_items = 1)]
    pub long_field_name_2: Option<std::collections::BTreeMap<String, u8>>,
    #[schema(max_length = 7, pattern = "^\\p{L}*$", format = "email")]
    pub report: String,
}
#[derive(garde::Validate)]
pub struct G4 {
    #[garde(length(simple, min = 1, max = 1))]
    pub g4_0: Option<std::collections::BTreeMap<String, u8>>,
    #[garde(length(chars, max = 7), pattern("^\\p{L}*$"), email)]
    pub g4_1: String,
}
fn make4(r: &mut Rng) -> (V4, G4) {
    let (v0, g0): (
        Option<std::collections::BTreeMap<String, u8>>,
        Option<std::collections::BTreeMap<String, u8>>,
    ) = opt(r, |r| map(r, |r| same(r.below(200) as u8)));
    let (v1, g1): (String, String) = same({
        let v = text(r, 3, 7);
        v
    });
    (
        V4 {
            long_field_name_2: v0,
            report: v1,
        },
        G4 { g4_0: g0, g4_1: g1 },
    )
}
#[derive(Schema, serde::Deserialize)]
pub struct V5 {
    #[schema(dive)]
    pub value: Option<std::collections::VecDeque<V0>>,
    #[schema(maximum = 0.5)]
    pub name: f32,
    #[schema(min_length = 0, pattern = "^\\p{L}*$")]
    #[serde(rename = "Wire Name2")]
    pub x: std::borrow::Cow<'static, str>,
    #[schema(min_length = 5, pattern = "^[^ ]{1,4}$")]
    pub ok: String,
    #[schema(min_length = 0, max_length = 10, format = "uuid")]
    pub err: Box<str>,
    #[schema(minimum = 0)]
    pub result: Option<i8>,
}
#[derive(garde::Validate)]
pub struct G5 {
    #[garde(dive)]
    pub g5_0: Option<std::collections::VecDeque<G0>>,
    #[garde(range(max = 0.5))]
    pub g5_1: f32,
    #[garde(length(chars, min = 0), pattern("^\\p{L}*$"))]
    pub g5_2: std::borrow::Cow<'static, str>,
    #[garde(length(chars, min = 5), pattern("^[^ ]{1,4}$"))]
    pub g5_3: String,
    #[garde(length(chars, min = 0, max = 10))]
    pub g5_4: Box<str>,
    #[garde(range(min = 0))]
    pub g5_5: Option<i8>,
}
fn make5(r: &mut Rng) -> (V5, G5) {
    let (v0, g0): (
        Option<std::collections::VecDeque<V0>>,
        Option<std::collections::VecDeque<G0>>,
    ) = opt(r, |r| {
        let (a, b) = list(r, |r| make0(r));
        (a.into(), b.into())
    });
    let (v1, g1): (f32, f32) = same(f32_near(r, &[0.001, 0.5]));
    let (v2, g2): (
        std::borrow::Cow<'static, str>,
        std::borrow::Cow<'static, str>,
    ) = same({
        let v = text(r, 0, 5);
        v.into()
    });
    let (v3, g3): (String, String) = same({
        let v = text(r, 5, 15);
        v
    });
    let (v4, g4): (Box<str>, Box<str>) = same({
        let v = text(r, 0, 10);
        v.into()
    });
    let (v5, g5): (Option<i8>, Option<i8>) = opt(r, |r| {
        same(int(
            r,
            &[0, 126],
            i8::MIN,
            i8::MAX,
            |v, by| v.checked_add(by),
            |v, by| v.checked_sub(by),
        ))
    });
    (
        V5 {
            value: v0,
            name: v1,
            x: v2,
            ok: v3,
            err: v4,
            result: v5,
        },
        G5 {
            g5_0: g0,
            g5_1: g1,
            g5_2: g2,
            g5_3: g3,
            g5_4: g4,
            g5_5: g5,
        },
    )
}
#[derive(Schema, serde::Deserialize)]
pub struct V6 {
    #[schema(minimum = 0)]
    pub r#fn: Option<Option<usize>>,
    #[schema(max_length = 9)]
    #[serde(skip)]
    pub page_size: std::borrow::Cow<'static, str>,
    #[schema(max_length = 0)]
    pub path: String,
}
#[derive(garde::Validate)]
pub struct G6 {
    #[garde(range(min = 0))]
    pub g6_0: Option<Option<usize>>,
    #[garde(skip)]
    pub g6_1: std::borrow::Cow<'static, str>,
    #[garde(length(chars, max = 0))]
    pub g6_2: String,
}
fn make6(r: &mut Rng) -> (V6, G6) {
    let (v0, g0): (Option<Option<usize>>, Option<Option<usize>>) = opt(r, |r| {
        opt(r, |r| {
            same(int(
                r,
                &[0, 5],
                usize::MIN,
                usize::MAX,
                |v, by| v.checked_add(by),
                |v, by| v.checked_sub(by),
            ))
        })
    });
    let (v1, g1): (
        std::borrow::Cow<'static, str>,
        std::borrow::Cow<'static, str>,
    ) = same({
        let v = text(r, 1, 9);
        v.into()
    });
    let (v2, g2): (String, String) = same({
        let v = text(r, 0, 0);
        v
    });
    (
        V6 {
            r#fn: v0,
            page_size: v1,
            path: v2,
        },
        G6 {
            g6_0: g0,
            g6_1: g1,
            g6_2: g2,
        },
    )
}
#[derive(Schema, serde::Deserialize)]
pub struct V7 {
    #[schema(dive)]
    #[serde(flatten)]
    pub r#match: V3,
    #[schema(maximum = 4294967294)]
    pub a_b: Option<u32>,
    #[schema(minimum = 0, maximum = 5)]
    pub vespera: u128,
    #[schema(max_length = 5, format = "uri")]
    pub core: String,
    #[schema(max_items = 3)]
    #[serde(rename(serialize = "out4", deserialize = "wire-name4"))]
    pub http2_url: std::collections::BTreeSet<u8>,
}
#[derive(garde::Validate)]
pub struct G7 {
    #[garde(dive)]
    pub g7_0: G3,
    #[garde(range(max = 4294967294))]
    pub g7_1: Option<u32>,
    #[garde(range(min = 0, max = 5))]
    pub g7_2: u128,
    #[garde(length(chars, max = 5), url)]
    pub g7_3: String,
    #[garde(length(simple, max = 3))]
    pub g7_4: std::collections::BTreeSet<u8>,
}
fn make7(r: &mut Rng) -> (V7, G7) {
    let (v0, g0): (V3, G3) = make3(r);
    let (v1, g1): (Option<u32>, Option<u32>) = opt(r, |r| {
        same(int(
            r,
            &[0, 4294967294],
            u32::MIN,
            u32::MAX,
            |v, by| v.checked_add(by),
            |v, by| v.checked_sub(by),
        ))
    });
    let (v2, g2): (u128, u128) = same(int(
        r,
        &[0, 5],
        u128::MIN,
        u128::MAX,
        |v, by| v.checked_add(by),
        |v, by| v.checked_sub(by),
    ));
    let (v3, g3): (String, String) = same({
        let v = text(r, 5, 5);
        v
    });
    let (v4, g4): (
        std::collections::BTreeSet<u8>,
        std::collections::BTreeSet<u8>,
    ) = {
        let (a, _) = list(r, |r| same(r.below(200) as u8));
        same(a.into_iter().collect())
    };
    (
        V7 {
            r#match: v0,
            a_b: v1,
            vespera: v2,
            core: v3,
            http2_url: v4,
        },
        G7 {
            g7_0: g0,
            g7_1: g1,
            g7_2: g2,
            g7_3: g3,
            g7_4: g4,
        },
    )
}
#[derive(Schema, serde::Deserialize)]
pub struct V8 {
    #[schema(dive)]
    #[serde(skip_deserializing)]
    pub vespera: Option<Box<V5>>,
    #[schema(minimum = 1.25)]
    pub user_id: f32,
    #[schema(maximum = 100)]
    #[serde(rename = "wire-name2")]
    pub page_size: usize,
    #[schema(dive)]
    #[serde(flatten)]
    pub path: std::collections::BTreeMap<String, V2>,
    #[schema(format = "uuid")]
    pub value: Box<str>,
}
#[derive(garde::Validate)]
pub struct G8 {
    #[garde(skip)]
    pub g8_0: Option<Box<G5>>,
    #[garde(range(min = 1.25))]
    pub g8_1: f32,
    #[garde(range(max = 100))]
    pub g8_2: usize,
    #[garde(dive)]
    pub g8_3: std::collections::BTreeMap<String, G2>,
    #[garde(skip)]
    pub g8_4: Box<str>,
}
fn make8(r: &mut Rng) -> (V8, G8) {
    let (v0, g0): (Option<Box<V5>>, Option<Box<G5>>) = opt(r, |r| {
        let (a, b) = make5(r);
        (Box::new(a), Box::new(b))
    });
    let (v1, g1): (f32, f32) = same(f32_near(r, &[1.25, 3.0]));
    let (v2, g2): (usize, usize) = same(int(
        r,
        &[1, 100],
        usize::MIN,
        usize::MAX,
        |v, by| v.checked_add(by),
        |v, by| v.checked_sub(by),
    ));
    let (v3, g3): (
        std::collections::BTreeMap<String, V2>,
        std::collections::BTreeMap<String, G2>,
    ) = map(r, |r| make2(r));
    let (v4, g4): (Box<str>, Box<str>) = same({
        let v = text(r, 0, 3);
        v.into()
    });
    (
        V8 {
            vespera: v0,
            user_id: v1,
            page_size: v2,
            path: v3,
            value: v4,
        },
        G8 {
            g8_0: g0,
            g8_1: g1,
            g8_2: g2,
            g8_3: g3,
            g8_4: g4,
        },
    )
}
#[derive(Schema, serde::Deserialize)]
pub struct V9 {
    #[schema(minimum = 1.25, maximum = 100.5)]
    pub err: f64,
    #[schema(minimum = 1)]
    pub path: u16,
    #[schema(pattern = "^\\p{L}*$")]
    pub title: String,
    #[schema(max_items = 3, dive)]
    pub std: Option<std::collections::BTreeMap<String, V1>>,
    #[schema(minimum = 0)]
    #[serde(rename = "Wire Name4")]
    pub http2_url: i128,
}
#[derive(garde::Validate)]
pub struct G9 {
    #[garde(range(min = 1.25, max = 100.5))]
    pub g9_0: f64,
    #[garde(range(min = 1))]
    pub g9_1: u16,
    #[garde(pattern("^\\p{L}*$"))]
    pub g9_2: String,
    #[garde(length(max = 3), dive)]
    pub g9_3: Option<std::collections::BTreeMap<String, G1>>,
    #[garde(range(min = 0))]
    pub g9_4: i128,
}
fn make9(r: &mut Rng) -> (V9, G9) {
    let (v0, g0): (f64, f64) = same(f64_near(r, &[1.25, 100.5]));
    let (v1, g1): (u16, u16) = same(int(
        r,
        &[1, 1],
        u16::MIN,
        u16::MAX,
        |v, by| v.checked_add(by),
        |v, by| v.checked_sub(by),
    ));
    let (v2, g2): (String, String) = same({
        let v = text(r, 0, 3);
        v
    });
    let (v3, g3): (
        Option<std::collections::BTreeMap<String, V1>>,
        Option<std::collections::BTreeMap<String, G1>>,
    ) = opt(r, |r| map(r, |r| make1(r)));
    let (v4, g4): (i128, i128) = same(int(
        r,
        &[0, 1],
        i128::MIN,
        i128::MAX,
        |v, by| v.checked_add(by),
        |v, by| v.checked_sub(by),
    ));
    (
        V9 {
            err: v0,
            path: v1,
            title: v2,
            std: v3,
            http2_url: v4,
        },
        G9 {
            g9_0: g0,
            g9_1: g1,
            g9_2: g2,
            g9_3: g3,
            g9_4: g4,
        },
    )
}
#[derive(Schema, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct V10 {
    #[schema(min_items = 1, max_items = 2, dive)]
    pub r#fn: Option<Vec<V9>>,
    #[schema(max_items = 2)]
    pub r#match: Vec<u8>,
    #[schema(dive)]
    pub result: Option<Vec<V7>>,
    #[schema(min_items = 0, max_items = 2, dive)]
    #[serde(rename(serialize = "out3", deserialize = "x.y3"))]
    pub self_ref: Option<Vec<V3>>,
}
#[derive(garde::Validate)]
pub struct G10 {
    #[garde(length(min = 1, max = 2), dive)]
    pub g10_0: Option<Vec<G9>>,
    #[garde(length(max = 2))]
    pub g10_1: Vec<u8>,
    #[garde(dive)]
    pub g10_2: Option<Vec<G7>>,
    #[garde(length(simple, min = 0, max = 2), dive)]
    pub g10_3: Option<Vec<G3>>,
}
fn make10(r: &mut Rng) -> (V10, G10) {
    let (v0, g0): (Option<Vec<V9>>, Option<Vec<G9>>) = opt(r, |r| list(r, |r| make9(r)));
    let (v1, g1): (Vec<u8>, Vec<u8>) = list(r, |r| same(r.below(200) as u8));
    let (v2, g2): (Option<Vec<V7>>, Option<Vec<G7>>) = opt(r, |r| list(r, |r| make7(r)));
    let (v3, g3): (Option<Vec<V3>>, Option<Vec<G3>>) = opt(r, |r| list(r, |r| make3(r)));
    (
        V10 {
            r#fn: v0,
            r#match: v1,
            result: v2,
            self_ref: v3,
        },
        G10 {
            g10_0: g0,
            g10_1: g1,
            g10_2: g2,
            g10_3: g3,
        },
    )
}
#[derive(Schema, serde::Deserialize)]
pub struct V11 {
    #[schema(min_length = 2, max_length = 3, pattern = "^[a-z0-9_]+$")]
    pub r#fn: Option<String>,
    #[schema(minimum = -1, maximum = 5)]
    pub http2_url: Option<Option<i64>>,
    #[schema(minimum = 100, maximum = 32766)]
    pub x: Option<i16>,
}
#[derive(garde::Validate)]
pub struct G11 {
    #[garde(length(chars, min = 2, max = 3), pattern("^[a-z0-9_]+$"))]
    pub g11_0: Option<String>,
    #[garde(range(min = -1, max = 5))]
    pub g11_1: Option<Option<i64>>,
    #[garde(range(min = 100, max = 32766))]
    pub g11_2: Option<i16>,
}
fn make11(r: &mut Rng) -> (V11, G11) {
    let (v0, g0): (Option<String>, Option<String>) = opt(r, |r| {
        same({
            let v = text(r, 2, 3);
            v
        })
    });
    let (v1, g1): (Option<Option<i64>>, Option<Option<i64>>) = opt(r, |r| {
        opt(r, |r| {
            same(int(
                r,
                &[-1, 5],
                i64::MIN,
                i64::MAX,
                |v, by| v.checked_add(by),
                |v, by| v.checked_sub(by),
            ))
        })
    });
    let (v2, g2): (Option<i16>, Option<i16>) = opt(r, |r| {
        same(int(
            r,
            &[100, 32766],
            i16::MIN,
            i16::MAX,
            |v, by| v.checked_add(by),
            |v, by| v.checked_sub(by),
        ))
    });
    (
        V11 {
            r#fn: v0,
            http2_url: v1,
            x: v2,
        },
        G11 {
            g11_0: g0,
            g11_1: g1,
            g11_2: g2,
        },
    )
}
#[test]
fn agree_with_garde() {
    let mut seen = [0; 2];
    agree(&mut seen, 0, make0);
    agree(&mut seen, 1, make1);
    agree(&mut seen, 2, make2);
    agree(&mut seen, 3, make3);
    agree(&mut seen, 4, make4);
    agree(&mut seen, 5, make5);
    agree(&mut seen, 6, make6);
    agree(&mut seen, 7, make7);
    agree(&mut seen, 8, make8);
    agree(&mut seen, 9, make9);
    agree(&mut seen, 10, make10);
    agree(&mut seen, 11, make11);
    // Both verdicts turn up again and again: the values straddle the bounds.
    assert!(seen.iter().all(|times| *times > ROUNDS / 4), "{seen:?}");
}
