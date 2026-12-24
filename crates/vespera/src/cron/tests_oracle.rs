//! [`Schedule::next_after`] against a model that shares nothing with croner:
//! a table of every minute of a year with the local time a zone shows at it,
//! searched minute by minute for the documented rules (a fixed-time job
//! runs once in a repeated hour and right after a gap it falls into; any other
//! job runs whenever the clock on the wall matches).

use chrono::{Datelike, NaiveDate, NaiveDateTime, Timelike, Weekday};
use rstest::rstest;

use super::*;

/// xorshift64: the same cases on every run.
struct Rng(u64);

impl Rng {
    fn below(&mut self, n: u32) -> u32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        u32::try_from((self.0 >> 32) % u64::from(n)).unwrap()
    }
}

/// One field of an expression: its text and the values it stands for.
struct Field {
    text: String,
    values: u64,
    /// One value, spelled as such: three of them make a fixed-time job.
    single: bool,
}

impl Field {
    fn new(text: String, values: impl Iterator<Item = u32>) -> Self {
        Self {
            text,
            values: values.fold(0, |set, value| set | 1 << value),
            single: false,
        }
    }

    fn generate(rng: &mut Rng, min: u32, max: u32) -> Self {
        let mut value = |from: u32| from + rng.below(max - from + 1);
        let first = value(min);
        let last = value(first);
        let step = value(1).max(2);
        match value(min) % 7 {
            0 => Self::new("*".to_owned(), min..=max),
            1 | 2 => Self {
                single: true,
                ..Self::new(first.to_string(), first..=first)
            },
            3 if last > first => Self::new(format!("{last},{first}"), [first, last].into_iter()),
            4 if last > first => Self::new(format!("{first}-{last}"), first..=last),
            5 => Self::new(format!("*/{step}"), (min..=max).step_by(step as usize)),
            _ => Self::new(
                format!("{first}-{max}/{step}"),
                (first..=max).step_by(step as usize),
            ),
        }
    }

    const fn has(&self, value: u32) -> bool {
        self.values >> value & 1 == 1
    }
}

fn month_len(date: NaiveDate) -> u32 {
    (28..=31)
        .rev()
        .find(|&day| date.with_day(day).is_some())
        .unwrap()
}

/// The weekday nearest to `day` of the month of `date`, within that month.
fn nearest_weekday(date: NaiveDate, day: u32) -> u32 {
    match date.with_day(day).unwrap().weekday() {
        Weekday::Sat if day == 1 => 3,
        Weekday::Sat => day - 1,
        Weekday::Sun if day == month_len(date) => day - 2,
        Weekday::Sun => day + 1,
        _ => day,
    }
}

/// The day fields: a plain pair, or one of the special spellings.
enum Days {
    Plain { day: Field, weekday: Field },
    LastDay,
    LastWeekday,
    NearestWeekday(u32),
    LastOf(u32),
    NthOf(u32, u32),
}

impl Days {
    fn generate(rng: &mut Rng) -> Self {
        match rng.below(12) {
            0 => Self::LastDay,
            1 => Self::LastWeekday,
            2 => Self::NearestWeekday(1 + rng.below(28)),
            3 => Self::LastOf(rng.below(7)),
            4 => Self::NthOf(rng.below(7), 1 + rng.below(5)),
            _ => Self::Plain {
                day: Field::generate(rng, 1, 31),
                weekday: Field::generate(rng, 0, 6),
            },
        }
    }

    fn text(&self) -> (String, String) {
        let any = || "*".to_owned();
        match self {
            Self::Plain { day, weekday } => (day.text.clone(), weekday.text.clone()),
            Self::LastDay => ("L".to_owned(), any()),
            Self::LastWeekday => ("LW".to_owned(), any()),
            Self::NearestWeekday(day) => (format!("{day}W"), any()),
            Self::LastOf(weekday) => (any(), format!("{weekday}L")),
            Self::NthOf(weekday, nth) => (any(), format!("{weekday}#{nth}")),
        }
    }

    fn has(&self, date: NaiveDate) -> bool {
        let day = date.day();
        let weekday = date.weekday().num_days_from_sunday();
        let len = month_len(date);
        match self {
            Self::Plain {
                day: days,
                weekday: weekdays,
            } => days.has(day) && weekdays.has(weekday),
            Self::LastDay => day == len,
            Self::LastWeekday => day == nearest_weekday(date, len),
            Self::NearestWeekday(near) => day == nearest_weekday(date, *near),
            Self::LastOf(of) => weekday == *of && day + 7 > len,
            Self::NthOf(of, nth) => weekday == *of && (day - 1) / 7 + 1 == *nth,
        }
    }
}

struct Expression {
    second: u32,
    minute: Field,
    hour: Field,
    days: Days,
    month: Field,
}

impl Expression {
    fn generate(rng: &mut Rng) -> Self {
        Self {
            second: [0, 0, 1, 59][rng.below(4) as usize],
            minute: Field::generate(rng, 0, 59),
            hour: Field::generate(rng, 0, 23),
            days: Days::generate(rng),
            month: Field::generate(rng, 1, 12),
        }
    }

    fn text(&self) -> String {
        let (day, weekday) = self.days.text();
        format!(
            "{} {} {} {day} {} {weekday}",
            self.second, self.minute.text, self.hour.text, self.month.text
        )
    }

    fn date_has(&self, date: NaiveDate) -> bool {
        self.month.has(date.month()) && self.days.has(date)
    }

    fn has(&self, local: NaiveDateTime) -> bool {
        self.minute.has(local.minute())
            && self.hour.has(local.hour())
            && self.date_has(local.date())
    }

    const fn is_fixed_time(&self) -> bool {
        self.minute.single && self.hour.single
    }
}

/// What the clock on the wall shows at one minute.
struct Minute {
    local: NaiveDateTime,
    /// It showed this before (a clock set back).
    repeated: bool,
    /// The minutes it never showed right before this one (a clock set forward).
    skipped: i64,
}

/// Every minute of one year.
struct Table {
    start: DateTime<Utc>,
    minutes: Vec<Minute>,
}

impl Table {
    fn new(zone: &str, year: i32) -> Self {
        let zone = resolve_zone(Some(zone)).unwrap();
        let start = utc(year);
        let mut latest = NaiveDateTime::MIN;
        let minutes = (0..(utc(year + 1) - start).num_minutes())
            .map(|at| {
                let local = (start + TimeDelta::minutes(at))
                    .with_timezone(&zone)
                    .naive_local();
                let ahead = (local - latest).num_minutes();
                latest = latest.max(local);
                Minute {
                    local,
                    repeated: ahead <= 0,
                    skipped: if at == 0 { 0 } else { (ahead - 1).max(0) },
                }
            })
            .collect();
        Self { start, minutes }
    }

    fn at(&self, minute: usize) -> DateTime<Utc> {
        self.start + TimeDelta::minutes(i64::try_from(minute).unwrap())
    }

    /// The first occurrence after `after`, by looking at every minute.
    fn next_after(&self, of: &Expression, after: DateTime<Utc>) -> Option<DateTime<Utc>> {
        let from = usize::try_from((after - self.start).num_minutes()).unwrap();
        let second = TimeDelta::seconds(i64::from(of.second));
        let fixed = of.is_fixed_time();
        (from..self.minutes.len()).find_map(|at| {
            let Minute {
                local,
                repeated,
                skipped,
            } = self.minutes[at];
            let after_gap = fixed
                && (1..=skipped).any(|ago| of.has(local - TimeDelta::minutes(ago)))
                && of.date_has(local.date());
            let regular = of.has(local) && !(fixed && repeated);
            [
                after_gap.then(|| self.at(at)),
                regular.then(|| self.at(at) + second),
            ]
            .into_iter()
            .flatten()
            .find(|&next| next > after)
        })
    }
}

fn utc(year: i32) -> DateTime<Utc> {
    NaiveDate::from_ymd_opt(year, 1, 1)
        .unwrap()
        .and_hms_opt(0, 0, 0)
        .unwrap()
        .and_utc()
}

/// Generated expressions from generated starting points, half of them close to
/// a clock change; the zones have changes of an hour, of half an hour and of
/// two, at midnight (the skipped hour starts the day), and a skipped day.
#[rstest]
#[case::utc("UTC", 2028)]
#[case::new_york("America/New_York", 2028)]
#[case::lord_howe("Australia/Lord_Howe", 2028)]
#[case::troll("Antarctica/Troll", 2028)]
#[case::havana("America/Havana", 2028)]
#[case::apia("Pacific/Apia", 2011)]
fn next_after_agrees_with_a_minute_by_minute_model(#[case] zone: &'static str, #[case] year: i32) {
    const EXPRESSIONS: usize = 60;
    let table = Table::new(zone, year);
    let changes: Vec<usize> = (1..table.minutes.len())
        .filter(|&at| table.minutes[at].skipped > 0 || table.minutes[at].repeated)
        .collect();
    let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
    for _ in 0..EXPRESSIONS {
        let expression = Expression::generate(&mut rng);
        let text: &'static str = expression.text().leak();
        let schedule =
            Schedule::new(&CronJob::new(text, || Box::pin(async {})).with_timezone(zone)).unwrap();
        for _ in 0..4 {
            let len = u32::try_from(table.minutes.len()).unwrap();
            let minute = if changes.is_empty() || rng.below(2) == 0 {
                rng.below(len) as usize
            } else {
                let change = changes[rng.below(u32::try_from(changes.len()).unwrap()) as usize];
                (change + rng.below(400) as usize).saturating_sub(200)
            };
            let after = table.at(minute) + TimeDelta::seconds(i64::from(rng.below(60)));
            let expected = table.next_after(&expression, after);
            let next = schedule
                .next_after(after)
                .filter(|&next| next < table.at(table.minutes.len()));
            assert_eq!(next, expected, "`{text}` in {zone} after {after}");
        }
    }
}
