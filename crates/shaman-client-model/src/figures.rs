//! How the model writes a figure in the words a reader is shown, where a
//! reading carries it already written, as a Collapsed Paste's label or a
//! Context Breakdown's counts do.

use shaman_protocol::{Cost, SessionTimestamp};

/// `value` written compactly for figures shown beside others (`999`, `1.25K`,
/// `12.3K`, `200K`, `1.5M`, `2B`, `3T`).
pub fn compact_count(value: u64) -> String {
    if value < 1_000 {
        return value.to_string();
    }
    let (divisor, suffix) = if value >= 1_000_000_000_000 {
        (1_000_000_000_000.0, "T")
    } else if value >= 1_000_000_000 {
        (1_000_000_000.0, "B")
    } else if value >= 1_000_000 {
        (1_000_000.0, "M")
    } else {
        (1_000.0, "K")
    };
    let scaled = value as f64 / divisor;
    let precision = if scaled < 10.0 {
        2
    } else if scaled < 100.0 {
        1
    } else {
        0
    };
    format!(
        "{}{suffix}",
        trim_fractional_zeros(format!("{scaled:.precision$}"))
    )
}

fn trim_fractional_zeros(mut value: String) -> String {
    if value.contains('.') {
        while value.ends_with('0') {
            value.pop();
        }
        if value.ends_with('.') {
            value.pop();
        }
    }
    value
}

/// `value` written whole, its thousands grouped by commas: `1,213`. It states
/// a count a reader may want exactly, where a figure rounded to fit beside
/// others would not do.
pub fn grouped_count(value: u64) -> String {
    let digits = value.to_string();
    let mut grouped = String::with_capacity(digits.len() + digits.len() / 3);
    for (place, digit) in digits.chars().enumerate() {
        if place > 0 && (digits.len() - place).is_multiple_of(3) {
            grouped.push(',');
        }
        grouped.push(digit);
    }
    grouped
}

/// `cost` written to the cent with thousands grouped: `$1,104.00`.
pub fn compact_cost(cost: Cost) -> String {
    compact_dollars(cost.nano_usd())
}

/// `nano_usd` billionths of a dollar, written as every dollar figure is —
/// a Cost's, and an estimate that is none — to the cent, its whole dollars'
/// thousands grouped as [`grouped_count`] groups a count's: `$1,104.00`.
pub fn compact_dollars(nano_usd: u64) -> String {
    let cents = format!("{:.2}", Cost::from_nano_usd(nano_usd).as_usd());
    let (dollars, cents) = cents.split_once('.').unwrap_or((&cents, "00"));
    let dollars = dollars
        .parse()
        .map_or_else(|_| dollars.to_owned(), grouped_count);
    format!("${dollars}.{cents}")
}

/// How long before `now` something was `at`, in its largest whole unit up to a
/// day: `just now`, `1 minute ago`, `3 hours ago`.
pub fn ago(at: SessionTimestamp, now: SessionTimestamp) -> String {
    let minutes = now.0.saturating_sub(at.0) / 60_000;
    let (count, unit) = match minutes {
        0 => return "just now".to_owned(),
        1..=59 => (minutes, "minute"),
        60..=1439 => (minutes / 60, "hour"),
        _ => (minutes / 1440, "day"),
    };
    let plural = if count == 1 { "" } else { "s" };
    format!("{count} {unit}{plural} ago")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compact_cost_formats_to_cents_and_groups_thousands() {
        for (usd, expected) in [
            (0.001, "$0.00"),
            (1.2, "$1.20"),
            (10.0, "$10.00"),
            (999.99, "$999.99"),
            (1_104.0, "$1,104.00"),
            (1_234_567.891, "$1,234,567.89"),
            (999_999.999, "$1,000,000.00"),
        ] {
            assert_eq!(compact_cost(Cost::from_usd(usd).unwrap()), expected);
        }
    }

    #[test]
    fn compact_counts_scale_and_trim_trailing_zeros() {
        for (value, expected) in [
            (0, "0"),
            (999, "999"),
            (1_000, "1K"),
            (1_250, "1.25K"),
            (12_300, "12.3K"),
            (200_000, "200K"),
            (1_500_000, "1.5M"),
            (2_000_000_000, "2B"),
            (3_000_000_000_000, "3T"),
        ] {
            assert_eq!(compact_count(value), expected);
        }
    }

    #[test]
    fn a_grouped_count_puts_a_comma_between_each_three_digits() {
        for (value, expected) in [
            (0, "0"),
            (999, "999"),
            (1_000, "1,000"),
            (1_213, "1,213"),
            (12_345_678, "12,345,678"),
            (u64::MAX, "18,446,744,073,709,551,615"),
        ] {
            assert_eq!(grouped_count(value), expected);
        }
    }
}
