//! Formatting of timestamps.

/// Format the given unix time in seconds as human-readable UTC date and time.
pub fn format_unix(secs: i64) -> String {
    let (date, time) = split(secs);
    format!("{date} {time} UTC")
}

/// Format the given unix time in seconds according to ISO 8601.
pub fn format_iso(secs: i64) -> String {
    let (date, time) = split(secs);
    format!("{date}T{time}Z")
}

/// Convert the given unix time in seconds to date and time (UTC).
fn split(secs: i64) -> (String, String) {
    let days = secs.div_euclid(86400);
    let time = secs.rem_euclid(86400);

    // Convert days since 1970-01-01 to a date, with years starting in March so
    // that leap days are at the end. See "days_from_civil" and its inverse at
    // https://howardhinnant.github.io/date_algorithms.html.
    let days = days + 719468;
    let era = days.div_euclid(146097);
    let doe = days.rem_euclid(146097);
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);

    let date = format!("{year:04}-{month:02}-{day:02}");
    let time = format!("{:02}:{:02}:{:02}", time / 3600, time / 60 % 60, time % 60);

    (date, time)
}


#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn test_format() {
        assert_eq!(format_unix(0), "1970-01-01 00:00:00 UTC");
        assert_eq!(format_unix(-1), "1969-12-31 23:59:59 UTC");
        assert_eq!(format_unix(951782400), "2000-02-29 00:00:00 UTC");
        assert_eq!(format_unix(1709251199), "2024-02-29 23:59:59 UTC");
        assert_eq!(format_unix(1790032283), "2026-09-21 23:11:23 UTC");
        assert_eq!(format_iso(1790032283), "2026-09-21T23:11:23Z");
    }
}
