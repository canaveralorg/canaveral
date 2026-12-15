//! Values written the way the interface shows them.

const MONTHS: [&str; 12] = [
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
];

/// A Unix time as a date in UTC, such as "15 December 2026".
pub fn date(unix_seconds: u64) -> String {
    // Howard Hinnant's days-to-civil algorithm, for days since 1970-01-01.
    let days = (unix_seconds / 86_400) as i64 + 719_468;
    let era = days.div_euclid(146_097);
    let day_of_era = days.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted_month = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * shifted_month + 2) / 5 + 1;
    let month = if shifted_month < 10 {
        shifted_month + 3
    } else {
        shifted_month - 9
    };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    format!("{day} {} {year}", MONTHS[month as usize - 1])
}

/// A Unix time as a date and a time of day in UTC, such as
/// "15 December 2026, 14:05 UTC".
pub fn moment(unix_seconds: u64) -> String {
    let minutes = unix_seconds / 60 % 1_440;
    format!(
        "{}, {:02}:{:02} UTC",
        date(unix_seconds),
        minutes / 60,
        minutes % 60
    )
}

/// A size in bytes, in binary units above a kibibyte, such as "2.0 MiB".
pub fn bytes(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["KiB", "MiB", "GiB", "TiB", "PiB"];
    if bytes < 1024 {
        return match bytes {
            1 => "1 byte".into(),
            bytes => format!("{bytes} bytes"),
        };
    }
    let mut value = bytes as f64 / 1024.0;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    format!("{value:.1} {}", UNITS[unit])
}

/// A length of time in its two largest units, such as "1 day 2 hours".
pub fn duration(seconds: u64) -> String {
    let parts = [
        (seconds / 86_400, "day", "days"),
        (seconds / 3_600 % 24, "hour", "hours"),
        (seconds / 60 % 60, "minute", "minutes"),
        (seconds % 60, "second", "seconds"),
    ];
    let Some(first) = parts.iter().position(|(count, ..)| *count > 0) else {
        return "0 seconds".into();
    };
    parts[first..]
        .iter()
        .take(2)
        .filter(|(count, ..)| *count > 0)
        .map(|(count, one, many)| match count {
            1 => format!("1 {one}"),
            count => format!("{count} {many}"),
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Processor capacity in millicores, as CPUs, such as "1.5 CPUs".
pub fn cpu(millicores: u64) -> String {
    let (whole, part) = (millicores / 1000, millicores % 1000);
    if part == 0 {
        return match whole {
            1 => "1 CPU".into(),
            whole => format!("{whole} CPUs"),
        };
    }
    let part = format!("{part:03}");
    format!("{whole}.{} CPUs", part.trim_end_matches('0'))
}

/// The binary units that a size may be written in, from the largest.
const SIZE_UNITS: [(&str, u64); 5] = [
    ("PiB", 1 << 50),
    ("TiB", 1 << 40),
    ("GiB", 1 << 30),
    ("MiB", 1 << 20),
    ("KiB", 1 << 10),
];

/// The largest size the API accepts, 2^53 - 1 bytes.
pub const MAX_AMOUNT: u64 = 9_007_199_254_740_991;

/// A size in bytes, exactly, in the largest binary unit that divides it, such
/// as "8 GiB" or "1536 bytes". [`parse_bytes`] reads it back.
pub fn exact_bytes(bytes: u64) -> String {
    if bytes > 0 {
        for (unit, size) in SIZE_UNITS {
            if bytes.is_multiple_of(size) {
                return format!("{} {unit}", bytes / size);
            }
        }
    }
    match bytes {
        1 => "1 byte".into(),
        bytes => format!("{bytes} bytes"),
    }
}

/// A size that a person typed: a whole number of bytes, or a number with a
/// binary unit, such as "8 GiB", "1.5 MiB" or "512". The unit's case does not
/// matter. `None` for anything else, for a size that is not a whole number of
/// bytes, and for one larger than the API accepts.
pub fn parse_bytes(text: &str) -> Option<u64> {
    let text = text.trim();
    let split = text
        .find(|character: char| !(character.is_ascii_digit() || character == '.'))
        .unwrap_or(text.len());
    let (number, unit) = (&text[..split], text[split..].trim());
    let size = match unit.to_ascii_lowercase().as_str() {
        "" | "b" | "byte" | "bytes" => 1,
        unit => {
            SIZE_UNITS
                .iter()
                .find(|(name, _)| name.to_ascii_lowercase() == unit)?
                .1
        }
    };
    let (whole, part) = number.split_once('.').unwrap_or((number, ""));
    if whole.is_empty() || number.ends_with('.') || part.len() > 18 {
        return None;
    }
    let whole: u128 = whole.parse().ok()?;
    let (part, scale) = if part.is_empty() {
        (0, 1)
    } else {
        (part.parse::<u128>().ok()?, 10u128.pow(part.len() as u32))
    };
    let size = u128::from(size);
    // Only a whole number of bytes.
    if part * size % scale != 0 {
        return None;
    }
    let bytes = whole.checked_mul(size)? + part * size / scale;
    u64::try_from(bytes)
        .ok()
        .filter(|bytes| *bytes <= MAX_AMOUNT)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_use_binary_units() {
        assert_eq!(bytes(0), "0 bytes");
        assert_eq!(bytes(1), "1 byte");
        assert_eq!(bytes(1023), "1023 bytes");
        assert_eq!(bytes(1536), "1.5 KiB");
        assert_eq!(bytes(2 * 1024 * 1024), "2.0 MiB");
        assert_eq!(bytes(3 << 50), "3.0 PiB");
    }

    #[test]
    fn durations_name_their_two_largest_units() {
        assert_eq!(duration(0), "0 seconds");
        assert_eq!(duration(1), "1 second");
        assert_eq!(duration(61), "1 minute 1 second");
        assert_eq!(duration(3_600), "1 hour");
        assert_eq!(duration(93_784), "1 day 2 hours");
        assert_eq!(duration(86_400 + 59), "1 day");
    }

    #[test]
    fn dates_are_written_out_in_utc() {
        assert_eq!(date(0), "1 January 1970");
        assert_eq!(date(951_782_400), "29 February 2000");
        assert_eq!(date(1_765_756_800), "15 December 2025");
        assert_eq!(date(1_798_761_599), "31 December 2026");
        assert_eq!(date(1_798_761_600), "1 January 2027");
        assert_eq!(moment(1_765_756_800), "15 December 2025, 00:00 UTC");
        assert_eq!(moment(1_765_843_199), "15 December 2025, 23:59 UTC");
    }

    #[test]
    fn processors_are_counted_in_cpus() {
        assert_eq!(cpu(0), "0 CPUs");
        assert_eq!(cpu(1000), "1 CPU");
        assert_eq!(cpu(4000), "4 CPUs");
        assert_eq!(cpu(1500), "1.5 CPUs");
        assert_eq!(cpu(250), "0.25 CPUs");
        assert_eq!(cpu(1), "0.001 CPUs");
    }

    #[test]
    fn exact_sizes_read_back() {
        for (bytes, text) in [
            (0, "0 bytes"),
            (1, "1 byte"),
            (1536, "1536 bytes"),
            (8 << 30, "8 GiB"),
            (3 << 20, "3 MiB"),
            (5 << 50, "5 PiB"),
        ] {
            assert_eq!(exact_bytes(bytes), text);
            assert_eq!(parse_bytes(text), Some(bytes), "{text}");
        }
    }

    #[test]
    fn typed_sizes_take_binary_units() {
        assert_eq!(parse_bytes("512"), Some(512));
        assert_eq!(parse_bytes(" 8 gib "), Some(8 << 30));
        assert_eq!(parse_bytes("8GiB"), Some(8 << 30));
        assert_eq!(parse_bytes("1.5 MiB"), Some(1536 << 10));
        assert_eq!(parse_bytes("2 KiB"), Some(2048));
        assert_eq!(parse_bytes("9007199254740991"), Some(MAX_AMOUNT));
        for text in [
            "",
            "GiB",
            "8 GB",
            "-1",
            "1.5",
            "0.1 KiB",
            "8.",
            "1.2.3 MiB",
            "9007199254740992",
            "8 PiB 1",
        ] {
            assert_eq!(parse_bytes(text), None, "{text}");
        }
    }
}
