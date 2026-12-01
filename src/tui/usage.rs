//! Compact Usage and Cost presentation shared by Session surfaces.

pub(super) use shaman_client_model::figures::{
    compact_cost, compact_count, compact_dollars, grouped_count,
};

#[cfg(test)]
mod tests {
    use super::compact_cost;
    use crate::protocol::Cost;

    #[test]
    fn cost_always_has_two_decimal_places() {
        for (usd, expected) in [(0.001, "$0.00"), (1.2, "$1.20"), (10.0, "$10.00")] {
            assert_eq!(compact_cost(Cost::from_usd(usd).unwrap()), expected);
        }
    }

    #[test]
    fn dollars_group_their_thousands_as_counts_do() {
        for (usd, expected) in [
            (999.99, "$999.99"),
            (1_104.0, "$1,104.00"),
            (1_234_567.891, "$1,234,567.89"),
            (999_999.999, "$1,000,000.00"),
        ] {
            assert_eq!(compact_cost(Cost::from_usd(usd).unwrap()), expected);
        }
    }
}
