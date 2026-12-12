//! Text forms of the capture-time correction: offsets (`+0:05:12`, `-1 d 2:00:00`, `5m 12s`) and
//! date-times (`2024-05-01 10:00:00`, `10:00:00`). Pure and tested; times are camera-local Unix ms.

const SEC_MS: i64 = 1000;
const DAY_MS: i64 = 86_400_000;
/// Largest offset the text parser accepts (about 100 years): a camera whose clock was reset still fits.
pub const MAX_OFFSET_MS: i64 = 100 * 366 * DAY_MS;

/// Days since 1970-01-01 of a proleptic Gregorian date.
fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (i64::from(m) + 9) % 12;
    let doy = (153 * mp + 2) / 5 + i64::from(d) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// (year, month, day, hour, minute, second) of a time in ms since 1970-01-01.
pub fn civil(ms: i64) -> (i64, u32, u32, u32, u32, u32) {
    let secs = ms.div_euclid(SEC_MS);
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400) as u32;
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d, rem / 3600, rem % 3600 / 60, rem % 60)
}

fn days_in_month(y: i64, m: u32) -> u32 {
    match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        _ if (y % 4 == 0 && y % 100 != 0) || y % 400 == 0 => 29,
        _ => 28,
    }
}

/// Ms since 1970-01-01 of a calendar date and time; `None` for an impossible one.
pub fn from_civil(y: i64, m: u32, d: u32, h: u32, mi: u32, s: u32) -> Option<i64> {
    if !(1..=9999).contains(&y) || !(1..=12).contains(&m) || d == 0 || d > days_in_month(y, m) || h > 23 || mi > 59 || s > 59 {
        return None;
    }
    Some(days_from_civil(y, m, d) * DAY_MS + (i64::from(h) * 3600 + i64::from(mi) * 60 + i64::from(s)) * SEC_MS)
}

/// `2024-05-01 10:00:00`.
pub fn format_datetime(ms: i64) -> String {
    let (y, mo, d, h, mi, s) = civil(ms);
    format!("{y:04}-{mo:02}-{d:02} {h:02}:{mi:02}:{s:02}")
}

/// `2024:05:01 10:00:00`, the EXIF form.
pub fn format_exif(ms: i64) -> String {
    format_datetime(ms).replacen('-', ":", 2)
}

/// `10:00:00`.
pub fn format_time(ms: i64) -> String {
    let (_, _, _, h, mi, s) = civil(ms);
    format!("{h:02}:{mi:02}:{s:02}")
}

/// `+0:05:12`, `-1 d 2:00:00` (milliseconds as `.mmm` only when there are some).
pub fn format_offset(ms: i64) -> String {
    let sign = if ms < 0 { '-' } else { '+' };
    let a = ms.unsigned_abs();
    let frac = a % 1000;
    let s = a / 1000;
    let (d, h, m, sec) = (s / 86_400, s % 86_400 / 3600, s % 3600 / 60, s % 60);
    let mut out = String::from(sign);
    if d > 0 {
        out.push_str(&format!("{d} d "));
    }
    out.push_str(&format!("{h}:{m:02}:{sec:02}"));
    if frac > 0 {
        out.push_str(&format!(".{frac:03}"));
    }
    out
}

/// `+5 min 12 s`, `-1 d 2 h`, `0 s`: the offset in words for a status line.
pub fn offset_words(ms: i64) -> String {
    if ms == 0 {
        return "0 s".to_owned();
    }
    let a = ms.unsigned_abs();
    let s = a / 1000;
    let (d, h, m, sec) = (s / 86_400, s % 86_400 / 3600, s % 3600 / 60, s % 60);
    let mut parts = Vec::new();
    for (v, unit) in [(d, "d"), (h, "h"), (m, "min"), (sec, "s")] {
        if v > 0 {
            parts.push(format!("{v} {unit}"));
        }
    }
    if parts.is_empty() {
        parts.push(format!("{} ms", a % 1000));
    }
    format!("{}{}", if ms < 0 { '-' } else { '+' }, parts.join(" "))
}

fn number_ms(text: &str, unit_ms: i64) -> Option<i64> {
    let v: f64 = text.parse().ok()?;
    (v.is_finite() && v >= 0.0).then(|| (v * unit_ms as f64).round() as i64)
}

/// `h:mm:ss` or `m:ss` (seconds may have decimals) in ms.
fn clock_ms(run: &str) -> Option<i64> {
    let parts: Vec<&str> = run.split(':').collect();
    if parts.iter().any(|p| p.is_empty()) {
        return None;
    }
    let whole = |p: &str| if p.bytes().all(|b| b.is_ascii_digit()) { p.parse::<i64>().ok() } else { None };
    match parts[..] {
        [m, s] => Some(whole(m)? * 60_000 + number_ms(s, SEC_MS)?),
        [h, m, s] => Some(whole(h)? * 3_600_000 + whole(m)? * 60_000 + number_ms(s, SEC_MS)?),
        _ => None,
    }
}

fn unit_ms(unit: &str) -> Option<i64> {
    match unit.to_ascii_lowercase().as_str() {
        "d" | "day" | "days" => Some(DAY_MS),
        "h" | "hr" | "hrs" | "hour" | "hours" => Some(3_600_000),
        "m" | "min" | "mins" | "minute" | "minutes" => Some(60_000),
        "s" | "sec" | "secs" | "second" | "seconds" => Some(SEC_MS),
        "ms" => Some(1),
        _ => None,
    }
}

/// Reads an offset: `+0:05:12`, `-1 d 2:00:00`, `1d 2h 3m 4s`, `5 min 12 s`, `90` (seconds).
/// `None` for nonsense or an offset beyond about 100 years.
pub fn parse_offset(text: &str) -> Option<i64> {
    let t = text.trim();
    let (neg, rest) = if let Some(r) = t.strip_prefix('-').or_else(|| t.strip_prefix('\u{2212}')) {
        (true, r)
    } else {
        (false, t.strip_prefix('+').unwrap_or(t))
    };
    let chars: Vec<char> = rest.trim().chars().collect();
    if chars.is_empty() {
        return None;
    }
    let (mut i, mut total, mut parts) = (0usize, 0i64, 0usize);
    while i < chars.len() {
        if chars[i].is_whitespace() {
            i += 1;
            continue;
        }
        let start = i;
        while i < chars.len() && (chars[i].is_ascii_digit() || chars[i] == ':' || chars[i] == '.') {
            i += 1;
        }
        let run: String = chars[start..i].iter().collect();
        if run.is_empty() {
            return None;
        }
        let value = if run.contains(':') {
            clock_ms(&run)?
        } else {
            while i < chars.len() && chars[i] == ' ' {
                i += 1;
            }
            let ustart = i;
            while i < chars.len() && chars[i].is_ascii_alphabetic() {
                i += 1;
            }
            let unit: String = chars[ustart..i].iter().collect();
            if unit.is_empty() {
                // A bare number is seconds, but only when it is the whole text.
                if parts > 0 || i < chars.len() {
                    return None;
                }
                number_ms(&run, SEC_MS)?
            } else {
                number_ms(&run, unit_ms(&unit)?)?
            }
        };
        total = total.checked_add(value)?;
        parts += 1;
    }
    (total <= MAX_OFFSET_MS).then_some(if neg { -total } else { total })
}

/// `HH:MM[:SS[.fff]]` as ms of the day.
fn time_of_day_ms(text: &str) -> Option<i64> {
    let parts: Vec<&str> = text.split(':').collect();
    let (h, m, s) = match parts[..] {
        [h, m] => (h, m, "0"),
        [h, m, s] => (h, m, s),
        _ => return None,
    };
    let (h, m): (u32, u32) = (h.parse().ok()?, m.parse().ok()?);
    let s = number_ms(s, SEC_MS)?;
    (h < 24 && m < 60 && s < 60_000).then_some(i64::from(h) * 3_600_000 + i64::from(m) * 60_000 + s)
}

/// Days since 1970 of `YYYY-MM-DD`, `YYYY:MM:DD`, `YYYY/MM/DD` or `DD.MM.YYYY`.
fn date_days(text: &str) -> Option<i64> {
    let parts: Vec<&str> = text.split(['-', '/', ':', '.']).collect();
    let [a, b, c] = parts[..] else { return None };
    let (a, b, c): (i64, i64, i64) = (a.parse().ok()?, b.parse().ok()?, c.parse().ok()?);
    let (y, m, d) = if a > 31 { (a, b, c) } else if c > 31 { (c, b, a) } else { return None };
    let ms = from_civil(y, u32::try_from(m).ok()?, u32::try_from(d).ok()?, 0, 0, 0)?;
    Some(ms / DAY_MS)
}

/// Reads the actual time typed for a photo whose camera time is `camera_ms`: a full date-time
/// (`2024-05-01 10:00:05`, EXIF `2024:05:01 10:00:05`, a `T` between the parts) or just a time of day,
/// which takes the date of the camera time (the nearest day, so 23:59:50 on the camera and 00:00:10 on
/// the watch is the next day).
pub fn parse_actual(text: &str, camera_ms: i64) -> Option<i64> {
    let t = text.trim().replace('T', " ");
    let mut it = t.split_whitespace();
    let first = it.next()?;
    let second = it.next();
    if it.next().is_some() {
        return None;
    }
    match second {
        Some(time) => Some(date_days(first)? * DAY_MS + time_of_day_ms(time)?),
        None => {
            let tod = time_of_day_ms(first)?;
            let day = camera_ms.div_euclid(DAY_MS);
            (day - 1..=day + 1).map(|d| d * DAY_MS + tod).min_by_key(|c| (c - camera_ms).abs())
        }
    }
}

/// Reads a full date-time (the Fixed mode field); a bare time of day is refused.
pub fn parse_datetime(text: &str) -> Option<i64> {
    let t = text.trim();
    if t.contains(|c: char| c.is_whitespace() || c == 'T') { parse_actual(t, 0) } else { None }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(y: i64, mo: u32, d: u32, h: u32, mi: u32, s: u32) -> i64 {
        from_civil(y, mo, d, h, mi, s).unwrap()
    }

    #[test]
    fn civil_round_trips() {
        assert_eq!(civil(0), (1970, 1, 1, 0, 0, 0));
        assert_eq!(civil(at(2024, 2, 29, 23, 59, 58)), (2024, 2, 29, 23, 59, 58));
        assert_eq!(civil(at(1969, 12, 31, 1, 2, 3)), (1969, 12, 31, 1, 2, 3));
        assert!(from_civil(2023, 2, 29, 0, 0, 0).is_none());
        assert!(from_civil(2024, 13, 1, 0, 0, 0).is_none());
        assert_eq!(format_datetime(at(2024, 5, 1, 9, 3, 7)), "2024-05-01 09:03:07");
        assert_eq!(format_time(at(2024, 5, 1, 9, 3, 7)), "09:03:07");
        assert_eq!(format_exif(at(2024, 5, 1, 9, 3, 7)), "2024:05:01 09:03:07");
    }

    #[test]
    fn offsets_parse_both_forms() {
        assert_eq!(parse_offset("+0:05:12"), Some(312_000));
        assert_eq!(parse_offset("-0:05:12"), Some(-312_000));
        assert_eq!(parse_offset("-1 d 2:00:00"), Some(-(DAY_MS + 7_200_000)));
        assert_eq!(parse_offset("1d 2h 3m 4s"), Some(DAY_MS + 7_200_000 + 180_000 + 4000));
        assert_eq!(parse_offset("5 min 12 s"), Some(312_000));
        assert_eq!(parse_offset("5m12s"), Some(312_000));
        assert_eq!(parse_offset("\u{2212}2:30"), Some(-150_000));
        assert_eq!(parse_offset("90"), Some(90_000));
        assert_eq!(parse_offset("1.5 s"), Some(1500));
        assert_eq!(parse_offset("0"), Some(0));
    }

    #[test]
    fn offsets_reject_nonsense() {
        for bad in ["", "+", "abc", "5 x", "1:2:3:4", "1:", "5 5", "10 s 7", "99999 d"] {
            assert_eq!(parse_offset(bad), None, "{bad}");
        }
    }

    #[test]
    fn offsets_format_and_round_trip() {
        assert_eq!(format_offset(312_000), "+0:05:12");
        assert_eq!(format_offset(-(DAY_MS + 7_200_000)), "-1 d 2:00:00");
        assert_eq!(format_offset(0), "+0:00:00");
        assert_eq!(format_offset(1500), "+0:00:01.500");
        for ms in [0, 1500, -312_000, DAY_MS * 3 + 61_000, -7_200_000] {
            assert_eq!(parse_offset(&format_offset(ms)), Some(ms));
        }
        assert_eq!(offset_words(312_000), "+5 min 12 s");
        assert_eq!(offset_words(-(DAY_MS + 7_200_000)), "-1 d 2 h");
        assert_eq!(offset_words(0), "0 s");
    }

    #[test]
    fn actual_time_with_and_without_date() {
        let cam = at(2024, 5, 1, 13, 58, 10);
        assert_eq!(parse_actual("14:03:22", cam), Some(at(2024, 5, 1, 14, 3, 22)));
        assert_eq!(parse_actual("14:03", cam), Some(at(2024, 5, 1, 14, 3, 0)));
        assert_eq!(parse_actual("2024-05-02 01:00:00", cam), Some(at(2024, 5, 2, 1, 0, 0)));
        assert_eq!(parse_actual("2024:05:01 14:03:22", cam), Some(at(2024, 5, 1, 14, 3, 22)));
        assert_eq!(parse_actual("2024-05-01T14:03:22", cam), Some(at(2024, 5, 1, 14, 3, 22)));
        assert_eq!(parse_actual("01.05.2024 14:03:22", cam), Some(at(2024, 5, 1, 14, 3, 22)));
        assert_eq!(parse_actual("25:00:00", cam), None);
        assert_eq!(parse_actual("2024-02-30 10:00:00", cam), None);
        assert_eq!(parse_actual("noon", cam), None);
        assert_eq!(parse_actual("", cam), None);
    }

    #[test]
    fn actual_time_of_day_spills_to_the_nearest_day() {
        let late = at(2024, 5, 1, 23, 59, 50);
        assert_eq!(parse_actual("00:00:10", late), Some(at(2024, 5, 2, 0, 0, 10)));
        let early = at(2024, 5, 1, 0, 0, 5);
        assert_eq!(parse_actual("23:59:58", early), Some(at(2024, 4, 30, 23, 59, 58)));
    }

    #[test]
    fn full_date_time_field_needs_a_date() {
        assert_eq!(parse_datetime("2024-05-01 10:00:00"), Some(at(2024, 5, 1, 10, 0, 0)));
        assert_eq!(parse_datetime("10:00:00"), None);
    }
}
