//! How the model writes a figure in the words a reader is shown, where a
//! reading carries it already written, as a Collapsed Paste's label or a
//! Context Breakdown's counts do.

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

#[cfg(test)]
mod tests {
    use super::*;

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
