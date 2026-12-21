use chrono::{DateTime, Datelike, Duration, NaiveDate, TimeZone, Timelike, Utc};
use std::collections::BTreeSet;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FieldKind {
    Numeric,
    Month,
    DayOfWeek,
}

#[derive(Debug, Clone)]
pub struct CronSchedule {
    seconds: BTreeSet<u32>,
    minutes: BTreeSet<u32>,
    hours: BTreeSet<u32>,
    days_of_month: BTreeSet<u32>,
    months: BTreeSet<u32>,
    days_of_week: BTreeSet<u32>,
    dom_wildcard: bool,
    dow_wildcard: bool,
    has_seconds: bool,
    every: Option<Duration>,
    source: String,
}

impl CronSchedule {
    pub fn parse(expression: &str) -> Result<Self, String> {
        let trimmed = expression.trim();
        if trimmed.is_empty() {
            return Err("cron expression is empty".into());
        }
        if trimmed.starts_with('@') {
            return Self::parse_descriptor(trimmed);
        }
        let fields = trimmed.split_whitespace().collect::<Vec<_>>();
        let (has_seconds, spec) = match fields.len() {
            5 => (
                false,
                vec!["0", fields[0], fields[1], fields[2], fields[3], fields[4]],
            ),
            6 => (true, fields.clone()),
            _ => {
                return Err("cron expression must contain five or six fields".into());
            }
        };
        let seconds = parse_field(spec[0], 0, 59, FieldKind::Numeric)
            .map_err(|error| format!("invalid seconds field: {error}"))?;
        let minutes = parse_field(spec[1], 0, 59, FieldKind::Numeric)
            .map_err(|error| format!("invalid minutes field: {error}"))?;
        let hours = parse_field(spec[2], 0, 23, FieldKind::Numeric)
            .map_err(|error| format!("invalid hours field: {error}"))?;
        let days_of_month = parse_field(spec[3], 1, 31, FieldKind::Numeric)
            .map_err(|error| format!("invalid day-of-month field: {error}"))?;
        let months = parse_field(spec[4], 1, 12, FieldKind::Month)
            .map_err(|error| format!("invalid month field: {error}"))?;
        let days_of_week = parse_field(spec[5], 0, 7, FieldKind::DayOfWeek)
            .map_err(|error| format!("invalid day-of-week field: {error}"))?;
        Ok(Self {
            seconds,
            minutes,
            hours,
            days_of_month,
            months,
            days_of_week,
            dom_wildcard: is_wildcard(spec[3]),
            dow_wildcard: is_wildcard(spec[5]),
            has_seconds,
            every: None,
            source: trimmed.to_owned(),
        })
    }

    fn parse_descriptor(expression: &str) -> Result<Self, String> {
        let lower = expression.trim().to_ascii_lowercase();
        if let Some(rest) = lower.strip_prefix("@every") {
            let rest = rest.trim();
            if rest.is_empty() {
                return Err("@every requires a duration".into());
            }
            let every = parse_duration(rest)?;
            if every <= Duration::zero() {
                return Err("@every duration must be positive".into());
            }
            let mut schedule = Self::parse("0 * * * * *")?;
            schedule.every = Some(every);
            schedule.source = expression.trim().to_owned();
            return Ok(schedule);
        }
        let expanded = match lower.as_str() {
            "@yearly" | "@annually" => "0 0 0 1 1 *",
            "@monthly" => "0 0 0 1 * *",
            "@weekly" => "0 0 0 * * 0",
            "@daily" | "@midnight" => "0 0 0 * * *",
            "@hourly" => "0 0 * * * *",
            _ => return Err(format!("unsupported cron descriptor: {expression}")),
        };
        let mut schedule = Self::parse(expanded)?;
        schedule.source = expression.trim().to_owned();
        Ok(schedule)
    }

    pub fn source(&self) -> &str {
        &self.source
    }

    pub fn next_after(&self, from: DateTime<Utc>) -> Result<DateTime<Utc>, String> {
        if let Some(delay) = self.every {
            return from
                .checked_add_signed(delay)
                .ok_or_else(|| "next run time overflows".to_string());
        }
        let mut candidate = from
            .with_nanosecond(0)
            .ok_or_else(|| "invalid start timestamp".to_string())?
            + Duration::seconds(1);
        if !self.has_seconds {
            let second = candidate.second();
            if second != 0 {
                candidate += Duration::seconds(i64::from(60 - second));
            }
        }
        let limit = from + Duration::days(366 * 8);
        while candidate <= limit {
            if !self.months.contains(&candidate.month()) {
                candidate = start_of_next_month(candidate)?;
                continue;
            }
            if !self.day_matches(&candidate) {
                candidate = start_of_next_day(candidate)?;
                continue;
            }
            if !self.hours.contains(&candidate.hour()) {
                candidate = start_of_next_hour(candidate)?;
                continue;
            }
            if !self.minutes.contains(&candidate.minute()) {
                candidate = start_of_next_minute(candidate)?;
                continue;
            }
            if !self.seconds.contains(&candidate.second()) {
                candidate += Duration::seconds(1);
                continue;
            }
            return Ok(candidate);
        }
        Err("no matching run time found within eight years".into())
    }

    fn day_matches(&self, candidate: &DateTime<Utc>) -> bool {
        let day = candidate.day();
        let dow = candidate.weekday().num_days_from_sunday();
        let dom_match = self.days_of_month.contains(&day);
        let dow_match = self.days_of_week.contains(&dow);
        if self.dom_wildcard || self.dow_wildcard {
            dom_match && dow_match
        } else {
            dom_match || dow_match
        }
    }
}

fn is_wildcard(field: &str) -> bool {
    field.starts_with('*') || field.starts_with('?')
}

fn parse_field(field: &str, min: u32, max: u32, kind: FieldKind) -> Result<BTreeSet<u32>, String> {
    let field = field.trim();
    if field.is_empty() {
        return Err("empty field".into());
    }
    let mut values = BTreeSet::new();
    for part in field.split(',') {
        let part = part.trim();
        if part.is_empty() {
            return Err("empty list entry".into());
        }
        let (base, step) = match part.split_once('/') {
            Some((base, step)) => {
                let step = step
                    .parse::<u32>()
                    .map_err(|_| format!("invalid step '{step}'"))?;
                if step == 0 {
                    return Err(format!("step must be greater than zero: '{part}'"));
                }
                (base, step)
            }
            None => (part, 1),
        };
        let (start, end) = if base == "*" || base == "?" {
            (min, max)
        } else if let Some((left, right)) = base.split_once('-') {
            (
                parse_value(left.trim(), kind)?,
                parse_value(right.trim(), kind)?,
            )
        } else {
            let value = parse_value(base, kind)?;
            if step == 1 {
                (value, value)
            } else {
                (value, max)
            }
        };
        if start < min || start > max || end < min || end > max {
            return Err(format!("value out of range [{min}-{max}] in '{part}'"));
        }
        let mut current = start;
        let mut index = 0u32;
        let span = if start <= end {
            end - start
        } else {
            (max - start) + (end - min)
        };
        loop {
            if index.is_multiple_of(step) {
                values.insert(normalize_value(current, kind));
            }
            if current == end || index >= span {
                break;
            }
            current += 1;
            if current > max {
                current = min;
            }
            index += 1;
        }
    }
    if values.is_empty() {
        return Err("field produced no values".into());
    }
    Ok(values)
}

fn normalize_value(value: u32, kind: FieldKind) -> u32 {
    if kind == FieldKind::DayOfWeek && value == 7 {
        0
    } else {
        value
    }
}

fn parse_value(token: &str, kind: FieldKind) -> Result<u32, String> {
    if token.is_empty() {
        return Err("missing value".into());
    }
    let lower = token.to_ascii_lowercase();
    match kind {
        FieldKind::Numeric => lower
            .parse::<u32>()
            .map_err(|_| format!("invalid number '{token}'")),
        FieldKind::Month => match month_value(&lower) {
            Some(value) => Ok(value),
            None => lower
                .parse::<u32>()
                .map_err(|_| format!("invalid month '{token}'")),
        },
        FieldKind::DayOfWeek => match weekday_value(&lower) {
            Some(value) => Ok(value),
            None => lower
                .parse::<u32>()
                .map_err(|_| format!("invalid day of week '{token}'")),
        },
    }
}

fn month_value(token: &str) -> Option<u32> {
    Some(match token {
        "jan" | "january" => 1,
        "feb" | "february" => 2,
        "mar" | "march" => 3,
        "apr" | "april" => 4,
        "may" => 5,
        "jun" | "june" => 6,
        "jul" | "july" => 7,
        "aug" | "august" => 8,
        "sep" | "sept" | "september" => 9,
        "oct" | "october" => 10,
        "nov" | "november" => 11,
        "dec" | "december" => 12,
        _ => return None,
    })
}

fn weekday_value(token: &str) -> Option<u32> {
    Some(match token {
        "sun" | "sunday" => 0,
        "mon" | "monday" => 1,
        "tue" | "tues" | "tuesday" => 2,
        "wed" | "wednesday" => 3,
        "thu" | "thur" | "thurs" | "thursday" => 4,
        "fri" | "friday" => 5,
        "sat" | "saturday" => 6,
        _ => return None,
    })
}

fn parse_duration(input: &str) -> Result<Duration, String> {
    let mut rest = input.trim();
    if rest.is_empty() {
        return Err("duration is empty".into());
    }
    let mut total_seconds = 0.0f64;
    while !rest.is_empty() {
        let digits = rest
            .find(|ch: char| !ch.is_ascii_digit() && ch != '.')
            .unwrap_or(rest.len());
        if digits == 0 {
            return Err(format!("invalid duration near '{rest}'"));
        }
        let number = rest[..digits]
            .parse::<f64>()
            .map_err(|_| format!("invalid duration number near '{rest}'"))?;
        rest = &rest[digits..];
        let unit_end = rest
            .find(|ch: char| ch.is_ascii_digit() || ch == '.')
            .unwrap_or(rest.len());
        if unit_end == 0 {
            return Err(format!("missing duration unit near '{rest}'"));
        }
        let unit = &rest[..unit_end];
        rest = &rest[unit_end..];
        let multiplier = match unit {
            "ns" => 1e-9,
            "us" | "µs" => 1e-6,
            "ms" => 1e-3,
            "s" => 1.0,
            "m" => 60.0,
            "h" => 3600.0,
            "d" => 86400.0,
            _ => return Err(format!("unsupported duration unit '{unit}'")),
        };
        total_seconds += number * multiplier;
    }
    if !total_seconds.is_finite() || total_seconds <= 0.0 {
        return Err("duration must be finite and positive".into());
    }
    let nanos = (total_seconds * 1_000_000_000.0).round();
    if nanos > (i64::MAX / 2) as f64 {
        return Err("duration is too large".into());
    }
    Ok(Duration::nanoseconds(nanos as i64))
}

fn start_of_next_minute(candidate: DateTime<Utc>) -> Result<DateTime<Utc>, String> {
    let truncated = candidate
        .with_second(0)
        .and_then(|value| value.with_nanosecond(0))
        .ok_or_else(|| "invalid timestamp".to_string())?;
    Ok(truncated + Duration::minutes(1))
}

fn start_of_next_hour(candidate: DateTime<Utc>) -> Result<DateTime<Utc>, String> {
    let truncated = candidate
        .with_minute(0)
        .and_then(|value| value.with_second(0))
        .and_then(|value| value.with_nanosecond(0))
        .ok_or_else(|| "invalid timestamp".to_string())?;
    Ok(truncated + Duration::hours(1))
}

fn start_of_next_day(candidate: DateTime<Utc>) -> Result<DateTime<Utc>, String> {
    let date = candidate.date_naive() + chrono::Days::new(1);
    midnight_utc(date)
}

fn start_of_next_month(candidate: DateTime<Utc>) -> Result<DateTime<Utc>, String> {
    let (year, month) = if candidate.month() == 12 {
        (candidate.year() + 1, 1)
    } else {
        (candidate.year(), candidate.month() + 1)
    };
    let date = NaiveDate::from_ymd_opt(year, month, 1)
        .ok_or_else(|| "failed to compute next month".to_string())?;
    midnight_utc(date)
}

fn midnight_utc(date: NaiveDate) -> Result<DateTime<Utc>, String> {
    let naive = date
        .and_hms_opt(0, 0, 0)
        .ok_or_else(|| "failed to compute midnight".to_string())?;
    Utc.from_local_datetime(&naive)
        .single()
        .ok_or_else(|| "ambiguous local timestamp".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn utc(year: i32, month: u32, day: u32, hour: u32, minute: u32, second: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(year, month, day, hour, minute, second)
            .single()
            .expect("valid timestamp")
    }

    #[test]
    fn parses_five_field_expression_and_advances_to_next_minute() {
        let schedule = CronSchedule::parse("*/5 * * * *").expect("valid cron");
        let next = schedule
            .next_after(utc(2026, 1, 1, 10, 2, 30))
            .expect("next run");
        assert_eq!(next, utc(2026, 1, 1, 10, 5, 0));
    }

    #[test]
    fn parses_six_field_expression_with_seconds() {
        let schedule = CronSchedule::parse("*/10 * * * * *").expect("valid cron");
        let next = schedule
            .next_after(utc(2026, 1, 1, 10, 0, 1))
            .expect("next run");
        assert_eq!(next, utc(2026, 1, 1, 10, 0, 10));
    }

    #[test]
    fn parses_weekday_names_and_ranges() {
        let schedule = CronSchedule::parse("0 9 * * MON-FRI").expect("valid cron");
        let friday = utc(2026, 1, 2, 10, 0, 0);
        let next = schedule.next_after(friday).expect("next run");
        assert_eq!(next, utc(2026, 1, 5, 9, 0, 0));
    }

    #[test]
    fn day_of_month_and_weekday_use_cron_or_semantics() {
        let schedule = CronSchedule::parse("0 0 1 * 1").expect("valid cron");
        let next = schedule
            .next_after(utc(2026, 1, 2, 0, 0, 0))
            .expect("next run");
        assert_eq!(next, utc(2026, 1, 5, 0, 0, 0));
    }

    #[test]
    fn weekday_seven_maps_to_sunday() {
        let schedule = CronSchedule::parse("0 0 * * 7").expect("valid cron");
        let next = schedule
            .next_after(utc(2026, 1, 3, 12, 0, 0))
            .expect("next run");
        assert_eq!(next, utc(2026, 1, 4, 0, 0, 0));
    }

    #[test]
    fn supports_wrapped_ranges() {
        let schedule = CronSchedule::parse("0 22-2 * * *").expect("valid cron");
        let next = schedule
            .next_after(utc(2026, 1, 1, 10, 0, 0))
            .expect("next run");
        assert_eq!(next, utc(2026, 1, 1, 22, 0, 0));
        let after_midnight = schedule
            .next_after(utc(2026, 1, 1, 23, 30, 0))
            .expect("next run");
        assert_eq!(after_midnight, utc(2026, 1, 2, 0, 0, 0));
    }

    #[test]
    fn supports_descriptors_and_every_duration() {
        let daily = CronSchedule::parse("@daily").expect("valid descriptor");
        let next = daily
            .next_after(utc(2026, 1, 1, 10, 30, 0))
            .expect("next run");
        assert_eq!(next, utc(2026, 1, 2, 0, 0, 0));

        let every = CronSchedule::parse("@every 1h30m").expect("valid descriptor");
        let next = every
            .next_after(utc(2026, 1, 1, 10, 0, 0))
            .expect("next run");
        assert_eq!(next, utc(2026, 1, 1, 11, 30, 0));
    }

    #[test]
    fn rejects_invalid_expressions() {
        for expression in [
            "",
            "* * *",
            "61 * * * *",
            "*/0 * * * *",
            "* 25 * * *",
            "0 0 0 * *",
            "@unknown",
            "@every",
            "@every 0s",
        ] {
            assert!(
                CronSchedule::parse(expression).is_err(),
                "expected invalid cron: {expression}"
            );
        }
    }
}
