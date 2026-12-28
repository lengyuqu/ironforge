//! Exact decimals for numeric planning fields. The JSON value is a string so
//! clients and all supported database backends preserve every digit.

use std::{fmt, str::FromStr};

const INTEGER_DIGITS: usize = 18;
const FRACTION_DIGITS: usize = 9;
const SCALE: i128 = 1_000_000_000;

const NUMBER_FORMAT: &str =
    "use a decimal with up to 18 integer digits and 9 fractional digits, such as -12.5";

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct PlanningNumber(i128);

impl FromStr for PlanningNumber {
    type Err = &'static str;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        let (negative, unsigned) = match value.strip_prefix('-') {
            Some(rest) => (true, rest),
            None => (false, value),
        };
        let (whole, fraction) = match unsigned.split_once('.') {
            Some((whole, fraction)) if !fraction.is_empty() => (whole, fraction),
            Some(_) => return Err(NUMBER_FORMAT),
            None => (unsigned, ""),
        };
        if whole.is_empty()
            || whole.len() > INTEGER_DIGITS
            || fraction.len() > FRACTION_DIGITS
            || !whole
                .bytes()
                .chain(fraction.bytes())
                .all(|byte| byte.is_ascii_digit())
        {
            return Err(NUMBER_FORMAT);
        }
        let whole = whole.parse::<i128>().map_err(|_| NUMBER_FORMAT)?;
        let fraction = if fraction.is_empty() {
            0
        } else {
            fraction.parse::<i128>().map_err(|_| NUMBER_FORMAT)?
                * 10_i128.pow((FRACTION_DIGITS - fraction.len()) as u32)
        };
        let scaled = whole * SCALE + fraction;
        Ok(Self(if negative { -scaled } else { scaled }))
    }
}

impl fmt::Display for PlanningNumber {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.0 < 0 {
            formatter.write_str("-")?;
        }
        let whole = self.0.abs() / SCALE;
        let fraction = self.0.abs() % SCALE;
        if fraction == 0 {
            write!(formatter, "{whole}")
        } else {
            let fraction = format!("{fraction:0FRACTION_DIGITS$}");
            write!(formatter, "{whole}.{}", fraction.trim_end_matches('0'))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_without_rounding_and_orders_exactly() {
        for (input, normalized) in [
            ("-000.0000", "0"),
            ("0001.250000", "1.25"),
            ("-0.000000001", "-0.000000001"),
            (
                "999999999999999999.999999999",
                "999999999999999999.999999999",
            ),
        ] {
            assert_eq!(
                input.parse::<PlanningNumber>().unwrap().to_string(),
                normalized
            );
        }
        let sorted = [
            "-999999999999999999.999999999",
            "-10",
            "-2",
            "-0.000000001",
            "0",
            "2",
            "10",
            "999999999999999999.999999998",
            "999999999999999999.999999999",
        ]
        .map(|number| number.parse::<PlanningNumber>().unwrap());
        assert!(sorted.windows(2).all(|pair| pair[0] < pair[1]));
    }

    #[test]
    fn rejects_overflow_excess_precision_and_non_decimals() {
        for invalid in [
            "",
            "+1",
            "NaN",
            "Infinity",
            "-inf",
            " 2",
            "1 ",
            "1e-9",
            ".5",
            "1.",
            "--1",
            "1_000",
            "５",
            "1,5",
            "1000000000000000000",
            "-1000000000000000000",
            "1.2345678900",
            "1..2",
            "1' OR 1=1",
        ] {
            assert!(invalid.parse::<PlanningNumber>().is_err(), "{invalid:?}");
        }
    }
}
