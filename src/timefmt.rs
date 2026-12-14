//! Human-readable durations and RFC 3339 timestamps.
//!
//! The duration syntax is a downstream surface: reviewers write it in their
//! registry's `timeout` field, and `bastion clean --older-than` takes it on the
//! command line. It is a sequence of `<number><unit>` terms, optionally separated
//! by whitespace and summed (`90s`, `15m`, `1h 30m`, `1.5h`). The units are listed
//! in [`unit_nanos`]. The grammar is what the `humantime` crate accepted when
//! Bastion used it, minus two of its surprises, which are now errors: a bare `M`
//! (which `humantime` read as *months*, so a mistyped `timeout: 15M` became a
//! fifteen-month bound) and a unitless number before another term (`5 1h`, which
//! `humantime` read as 51 hours).
//!
//! The timestamp is the attestation bundle's `attested_at`, which is only ever
//! displayed, never parsed back.

use std::time::Duration;

const NANOS_PER_SECOND: u128 = 1_000_000_000;
const SECONDS_PER_DAY: u64 = 86_400;

/// Parse a human-written duration such as `90s`, `15m`, or `1h 30m`.
///
/// # Errors
///
/// Returns a message naming the problem when the input is empty, a term is not a
/// number followed by a known unit, or the total does not fit in a [`Duration`].
pub(crate) fn parse_duration(input: &str) -> Result<Duration, String> {
    let mut rest = input.trim();
    if rest.is_empty() {
        return Err("a duration cannot be empty; write it like `90s` or `15m`".to_string());
    }
    // The one unitless value: zero means the same thing in every unit.
    if rest == "0" {
        return Ok(Duration::ZERO);
    }
    let mut total: u128 = 0;
    while !rest.is_empty() {
        let number_len = rest
            .find(|c: char| !(c.is_ascii_digit() || c == '.'))
            .unwrap_or(rest.len());
        let (number, after_number) = rest.split_at(number_len);
        if number.is_empty() {
            return Err(format!(
                "expected a number at {rest:?} in duration {input:?}"
            ));
        }
        let after_number = after_number.trim_start();
        let unit_len = after_number
            .find(|c: char| !c.is_alphabetic())
            .unwrap_or(after_number.len());
        let (unit, after_unit) = after_number.split_at(unit_len);

        let per_unit = unit_nanos(unit).map_err(|problem| match problem {
            UnitProblem::Missing => {
                format!("{number:?} needs a unit, like `{number}s` or `{number}m`")
            }
            UnitProblem::AmbiguousMonth => {
                "`M` is ambiguous; write `m` for minutes or `month` for months".to_string()
            }
            UnitProblem::Unknown => format!(
                "unknown time unit {unit:?}; use ns, us, ms, s, m, h, d, w, month, or y \
                 (or their spelled-out forms)"
            ),
        })?;
        let term = term_nanos(number, per_unit)
            .ok_or_else(|| format!("{number:?} is not a valid number in duration {input:?}"))?;
        total = total
            .checked_add(term)
            .ok_or_else(|| format!("duration {input:?} is too large"))?;
        rest = after_unit.trim_start();
    }
    let seconds = u64::try_from(total / NANOS_PER_SECOND)
        .map_err(|_| format!("duration {input:?} is too large"))?;
    // The remainder is below one billion, so it always fits in a u32.
    let subsec = (total % NANOS_PER_SECOND) as u32;
    Ok(Duration::new(seconds, subsec))
}

/// Why a unit string did not name a unit.
enum UnitProblem {
    /// No unit followed the number.
    Missing,
    /// The bare `M`, which reads as minutes to some people and months to others.
    AmbiguousMonth,
    /// Anything else.
    Unknown,
}

/// The length of one `unit` in nanoseconds. Units are case-sensitive. A month is
/// 30.44 days and a year 365.25 days, the fixed lengths `humantime` used.
fn unit_nanos(unit: &str) -> Result<u128, UnitProblem> {
    let seconds: u128 = match unit {
        "ns" | "nsec" | "nanos" => return Ok(1),
        "us" | "\u{b5}s" | "usec" => return Ok(1_000),
        "ms" | "msec" | "millis" => return Ok(1_000_000),
        "s" | "sec" | "secs" | "second" | "seconds" => 1,
        "m" | "min" | "mins" | "minute" | "minutes" => 60,
        "h" | "hr" | "hrs" | "hour" | "hours" => 3_600,
        "d" | "day" | "days" => 86_400,
        "w" | "wk" | "wks" | "week" | "weeks" => 7 * 86_400,
        "month" | "months" => 2_630_016,
        "y" | "yr" | "yrs" | "year" | "years" => 31_557_600,
        "" => return Err(UnitProblem::Missing),
        "M" => return Err(UnitProblem::AmbiguousMonth),
        _ => return Err(UnitProblem::Unknown),
    };
    Ok(seconds * NANOS_PER_SECOND)
}

/// The nanoseconds in `number` (digits, optionally with a decimal fraction) of a
/// unit `per_unit` nanoseconds long, or `None` when `number` is malformed or the
/// product overflows. Fractions finer than a nanosecond are truncated.
fn term_nanos(number: &str, per_unit: u128) -> Option<u128> {
    let (whole, fraction) = number.split_once('.').unwrap_or((number, ""));
    let digits_only = |s: &str| s.bytes().all(|b| b.is_ascii_digit());
    // `1.` is malformed, as is a leading `.` or a second one.
    if whole.is_empty() || !digits_only(whole) || !digits_only(fraction) || number.ends_with('.') {
        return None;
    }
    let mut nanos = whole.parse::<u128>().ok()?.checked_mul(per_unit)?;
    if !fraction.is_empty() {
        // 18 digits keep `fraction * per_unit` inside u128 for every unit while
        // staying far finer than a nanosecond of the largest one.
        let kept = &fraction[..fraction.len().min(18)];
        let scale = 10u128.pow(u32::try_from(kept.len()).ok()?);
        nanos = nanos.checked_add(kept.parse::<u128>().ok()? * per_unit / scale)?;
    }
    Some(nanos)
}

/// The canonical form of `duration`, which [`parse_duration`] reads back exactly:
/// whole days, hours, minutes, seconds, milliseconds, microseconds, and
/// nanoseconds, largest first, with zero parts left out (`1d 2h 30m`, `1m 30s`,
/// `300ms`). Zero is `0s`.
pub(crate) fn format_duration(duration: Duration) -> String {
    let seconds = duration.as_secs();
    let nanos = duration.subsec_nanos();
    let parts = [
        (seconds / SECONDS_PER_DAY, "d"),
        (seconds % SECONDS_PER_DAY / 3_600, "h"),
        (seconds % 3_600 / 60, "m"),
        (seconds % 60, "s"),
        (u64::from(nanos / 1_000_000), "ms"),
        (u64::from(nanos / 1_000 % 1_000), "us"),
        (u64::from(nanos % 1_000), "ns"),
    ];
    let terms: Vec<String> = parts
        .iter()
        .filter(|(value, _)| *value > 0)
        .map(|(value, unit)| format!("{value}{unit}"))
        .collect();
    if terms.is_empty() {
        "0s".to_string()
    } else {
        terms.join(" ")
    }
}

/// Format seconds since the Unix epoch as an RFC 3339 UTC timestamp at seconds
/// precision, such as `2026-12-14T19:33:55Z`.
pub(crate) fn format_rfc3339_seconds(unix_seconds: u64) -> String {
    let (year, month, day) = civil_from_days(unix_seconds / SECONDS_PER_DAY);
    let time_of_day = unix_seconds % SECONDS_PER_DAY;
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        time_of_day / 3_600,
        time_of_day % 3_600 / 60,
        time_of_day % 60,
    )
}

/// The proleptic Gregorian `(year, month, day)` of a count of days since
/// 1970-01-01. This is Howard Hinnant's `civil_from_days`
/// (<https://howardhinnant.github.io/date_algorithms.html#civil_from_days>),
/// restricted to non-negative input: it counts in 400-year eras starting on
/// March 1st, so the leap day falls at the end of each computed year.
fn civil_from_days(days_since_epoch: u64) -> (u64, u64, u64) {
    // Shift the epoch to 0000-03-01, the start of an era.
    let days = days_since_epoch + 719_468;
    let era = days / 146_097;
    let day_of_era = days % 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    // Months counted from March: 0 is March, 11 is February.
    let shifted_month = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * shifted_month + 2) / 5 + 1;
    let month = if shifted_month < 10 {
        shifted_month + 3
    } else {
        shifted_month - 9
    };
    let year = era * 400 + year_of_era + u64::from(month <= 2);
    (year, month, day)
}

#[cfg(test)]
mod tests {
    use super::*;

    const MINUTE: u64 = 60;
    const HOUR: u64 = 3_600;
    const DAY: u64 = 86_400;

    #[test]
    fn accepts_the_documented_and_common_forms() {
        let cases: &[(&str, Duration)] = &[
            // Every value the docs and tests use.
            ("45s", Duration::from_secs(45)),
            ("90s", Duration::from_secs(90)),
            ("15m", Duration::from_secs(15 * MINUTE)),
            ("2m", Duration::from_secs(2 * MINUTE)),
            ("12h", Duration::from_secs(12 * HOUR)),
            ("7d", Duration::from_secs(7 * DAY)),
            ("300ms", Duration::from_millis(300)),
            ("500ms", Duration::from_millis(500)),
            // Compound terms, with or without spaces, in any order.
            ("1h 30m", Duration::from_secs(HOUR + 30 * MINUTE)),
            ("1h30m", Duration::from_secs(HOUR + 30 * MINUTE)),
            ("30m 1h", Duration::from_secs(HOUR + 30 * MINUTE)),
            ("1h 1h", Duration::from_secs(2 * HOUR)),
            ("1s 500ms", Duration::from_millis(1_500)),
            // Fractions.
            ("1.5h", Duration::from_secs(HOUR + 30 * MINUTE)),
            ("4.2s", Duration::from_millis(4_200)),
            ("0.5m", Duration::from_secs(30)),
            // Spelled-out units and a space before the unit.
            ("30 seconds", Duration::from_secs(30)),
            ("10 minutes", Duration::from_secs(10 * MINUTE)),
            ("2 hours", Duration::from_secs(2 * HOUR)),
            ("2 weeks", Duration::from_secs(14 * DAY)),
            ("10mins", Duration::from_secs(10 * MINUTE)),
            ("2hrs", Duration::from_secs(2 * HOUR)),
            ("1day", Duration::from_secs(DAY)),
            ("1wk", Duration::from_secs(7 * DAY)),
            // Sub-second units, including the micro sign.
            ("100us", Duration::from_micros(100)),
            ("100\u{b5}s", Duration::from_micros(100)),
            ("100ns", Duration::from_nanos(100)),
            ("100millis", Duration::from_millis(100)),
            // Months and years keep humantime's fixed lengths.
            ("1month", Duration::from_secs(2_630_016)),
            ("3months", Duration::from_secs(3 * 2_630_016)),
            ("1y", Duration::from_secs(31_557_600)),
            ("1year", Duration::from_secs(31_557_600)),
            // Zero, and surrounding whitespace.
            ("0", Duration::ZERO),
            ("0s", Duration::ZERO),
            (" 15m ", Duration::from_secs(15 * MINUTE)),
        ];
        for (input, expected) in cases {
            assert_eq!(parse_duration(input), Ok(*expected), "parsing {input:?}");
        }
    }

    #[test]
    fn rejects_malformed_input() {
        for input in [
            "",
            "   ",
            "15",
            "15M",
            "1M",
            "15H",
            "15S",
            "15Min",
            "1mo",
            "1h, 30m",
            "1h and 30m",
            "-5m",
            "+5m",
            "PT15M",
            "1_000s",
            ".5s",
            "1.s",
            "1..5s",
            "1.2.3s",
            "s",
            // humantime joined digits across whitespace, reading this as 51h.
            "5 1h",
        ] {
            assert!(parse_duration(input).is_err(), "{input:?} should not parse");
        }
    }

    #[test]
    fn a_bare_capital_m_points_at_both_meanings() {
        let message = parse_duration("15M").unwrap_err();
        assert!(message.contains("`m` for minutes"), "{message}");
        assert!(message.contains("`month`"), "{message}");
    }

    #[test]
    fn rejects_durations_that_do_not_fit() {
        assert!(parse_duration("18446744073709551616s").is_err());
        assert!(parse_duration("999999999999y").is_err());
        assert_eq!(
            parse_duration("18446744073709551615s"),
            Ok(Duration::from_secs(u64::MAX))
        );
    }

    #[test]
    fn formats_the_canonical_form() {
        let cases: &[(Duration, &str)] = &[
            (Duration::ZERO, "0s"),
            (Duration::from_secs(45), "45s"),
            (Duration::from_secs(90), "1m 30s"),
            (Duration::from_secs(15 * MINUTE), "15m"),
            (Duration::from_secs(HOUR + 30 * MINUTE), "1h 30m"),
            (Duration::from_secs(DAY + 2 * HOUR), "1d 2h"),
            (Duration::from_millis(300), "300ms"),
            (Duration::new(1, 2_003_004), "1s 2ms 3us 4ns"),
        ];
        for (duration, expected) in cases {
            assert_eq!(format_duration(*duration), *expected);
        }
    }

    #[test]
    fn the_canonical_form_parses_back_exactly() {
        for seconds in (0..10 * 366 * DAY).step_by(997_331) {
            let duration = Duration::new(seconds, (seconds % 1_000_000_000) as u32);
            assert_eq!(
                parse_duration(&format_duration(duration)),
                Ok(duration),
                "round-tripping {duration:?}"
            );
        }
    }

    #[test]
    fn formats_rfc3339_timestamps() {
        let cases: &[(u64, &str)] = &[
            (0, "1970-01-01T00:00:00Z"),
            (951_782_400, "2000-02-29T00:00:00Z"),
            (951_868_800, "2000-03-01T00:00:00Z"),
            (1_735_689_599, "2024-12-31T23:59:59Z"),
            (4_107_542_399, "2100-02-28T23:59:59Z"),
            (4_107_542_400, "2100-03-01T00:00:00Z"),
            (253_402_300_799, "9999-12-31T23:59:59Z"),
        ];
        for (seconds, expected) in cases {
            assert_eq!(format_rfc3339_seconds(*seconds), *expected);
        }
    }

    #[test]
    fn consecutive_days_advance_the_calendar_by_one() {
        // Walk every day from 1970 to 2200 and check each step moves the date by
        // exactly one day, rolling months and years over (leap days included).
        let days_in_month = |year: u64, month: u64| match month {
            1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
            4 | 6 | 9 | 11 => 30,
            _ if year.is_multiple_of(4)
                && (!year.is_multiple_of(100) || year.is_multiple_of(400)) =>
            {
                29
            }
            _ => 28,
        };
        let mut previous = civil_from_days(0);
        assert_eq!(previous, (1970, 1, 1));
        for day in 1..84_000 {
            let (year, month, date) = previous;
            let expected = if date < days_in_month(year, month) {
                (year, month, date + 1)
            } else if month < 12 {
                (year, month + 1, 1)
            } else {
                (year + 1, 1, 1)
            };
            let actual = civil_from_days(day);
            assert_eq!(actual, expected, "day {day}");
            previous = actual;
        }
    }
}
