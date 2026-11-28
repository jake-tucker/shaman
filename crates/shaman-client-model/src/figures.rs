//! How the model writes a figure in the words a reader is shown, where a
//! reading carries it already written, as a Collapsed Paste's label does.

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
