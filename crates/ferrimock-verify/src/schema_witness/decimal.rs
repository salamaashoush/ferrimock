//! Exact base-10 numbers for JSON Schema arithmetic.

use std::cmp::Ordering;

use serde_json::{Number as JsonNumber, Value as JsonValue};

/// `mantissa * 10^exponent`, normalized so that equal numbers are equal values.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Decimal {
    mantissa: i128,
    exponent: i32,
}

impl Decimal {
    pub const ZERO: Self = Self {
        mantissa: 0,
        exponent: 0,
    };

    #[must_use]
    pub fn new(mantissa: i128, exponent: i32) -> Self {
        if mantissa == 0 {
            return Self::ZERO;
        }
        let (mut m, mut e) = (mantissa, exponent);
        while m % 10 == 0 {
            let Some(next) = e.checked_add(1) else { break };
            m /= 10;
            e = next;
        }
        Self {
            mantissa: m,
            exponent: e,
        }
    }

    #[must_use]
    pub fn int(value: i64) -> Self {
        Self::new(i128::from(value), 0)
    }

    /// Parse a JSON number literal. `None` when it has more digits than fit.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        let (mantissa_text, exponent) = match text.split_once(['e', 'E']) {
            Some((m, e)) => (m, e.strip_prefix('+').unwrap_or(e).parse::<i32>().ok()?),
            None => (text, 0),
        };
        let (negative, digits) = match mantissa_text.strip_prefix('-') {
            Some(rest) => (true, rest),
            None => (false, mantissa_text),
        };
        let (whole, fraction) = digits.split_once('.').unwrap_or((digits, ""));
        let mut mantissa = 0i128;
        let mut shift = 0i32;
        let mut pending_zeros = 0u32;
        for (index, ch) in whole.chars().chain(fraction.chars()).enumerate() {
            let digit = i128::from(ch.to_digit(10)?);
            if index >= whole.len() {
                shift = shift.checked_add(1)?;
            }
            if digit == 0 {
                pending_zeros = pending_zeros.checked_add(1)?;
                continue;
            }
            if mantissa != 0 {
                mantissa = mantissa.checked_mul(10i128.checked_pow(pending_zeros)?)?;
            }
            pending_zeros = 0;
            mantissa = mantissa.checked_mul(10)?.checked_add(digit)?;
        }
        let zeros = i32::try_from(pending_zeros).ok()?;
        let exponent = exponent.checked_sub(shift)?.checked_add(zeros)?;
        Some(Self::new(
            if negative { -mantissa } else { mantissa },
            exponent,
        ))
    }

    #[must_use]
    pub fn from_number(number: &JsonNumber) -> Option<Self> {
        Self::parse(&number.to_string())
    }

    /// The shortest decimal that reads back as `value`.
    #[must_use]
    pub fn from_f64(value: f64) -> Option<Self> {
        value
            .is_finite()
            .then(|| Self::parse(&format!("{value:e}")))
            .flatten()
    }

    #[must_use]
    pub fn to_json(self) -> Option<JsonValue> {
        let text = if (0..=30).contains(&self.exponent) {
            let zeros = usize::try_from(self.exponent).ok()?;
            format!("{}{}", self.mantissa, "0".repeat(zeros))
        } else if (-30..0).contains(&self.exponent) {
            let places = usize::try_from(-self.exponent).ok()?;
            let digits = format!(
                "{:0>width$}",
                self.mantissa.unsigned_abs(),
                width = places + 1
            );
            let (whole, fraction) = digits.split_at_checked(digits.len() - places)?;
            let sign = if self.mantissa < 0 { "-" } else { "" };
            format!("{sign}{whole}.{fraction}")
        } else {
            format!("{}e{}", self.mantissa, self.exponent)
        };
        serde_json::from_str::<JsonNumber>(&text)
            .ok()
            .map(JsonValue::Number)
    }

    #[must_use]
    pub const fn is_integer(self) -> bool {
        self.exponent >= 0
    }

    /// `None` when the exact quotient does not fit the arithmetic used here.
    #[must_use]
    pub fn is_multiple_of(self, divisor: Self) -> Option<bool> {
        if self.mantissa == 0 {
            return Some(true);
        }
        if divisor.mantissa == 0 {
            return Some(false);
        }
        let value = self.mantissa.unsigned_abs();
        let modulus = divisor.mantissa.unsigned_abs();
        let shift = i64::from(self.exponent) - i64::from(divisor.exponent);
        if shift < 0 {
            let scale = u32::try_from(-shift)
                .ok()
                .and_then(|power| 10u128.checked_pow(power))
                .and_then(|power| modulus.checked_mul(power));
            // A divisor too large to represent exceeds the value it would divide.
            return Some(scale.is_some_and(|scale| value.is_multiple_of(scale)));
        }
        if modulus > u128::from(u64::MAX) {
            return None;
        }
        let mut power = u64::try_from(shift).ok()?;
        let mut base = 10 % modulus;
        let mut remainder = value % modulus;
        while power > 0 {
            if power & 1 == 1 {
                remainder = remainder * base % modulus;
            }
            base = base * base % modulus;
            power >>= 1;
        }
        Some(remainder == 0)
    }

    #[must_use]
    pub fn checked_add(self, other: Self) -> Option<Self> {
        let (a, b, exponent) = self.aligned(other)?;
        Some(Self::new(a.checked_add(b)?, exponent))
    }

    #[must_use]
    pub fn negated(self) -> Self {
        Self {
            mantissa: -self.mantissa,
            exponent: self.exponent,
        }
    }

    #[must_use]
    pub fn midpoint(self, other: Self) -> Option<Self> {
        let sum = self.checked_add(other)?;
        Some(Self::new(
            sum.mantissa.checked_mul(5)?,
            sum.exponent.checked_sub(1)?,
        ))
    }

    /// Smallest multiple of `step` that is `>= self`; `step` has to be positive.
    #[must_use]
    pub fn ceil_to(self, step: Self) -> Option<Self> {
        let (value, unit, exponent) = self.aligned(step)?;
        if unit <= 0 {
            return None;
        }
        let quotient = value.div_euclid(unit) + i128::from(value.rem_euclid(unit) != 0);
        Some(Self::new(quotient.checked_mul(unit)?, exponent))
    }

    #[must_use]
    pub fn floor_to(self, step: Self) -> Option<Self> {
        self.negated().ceil_to(step).map(Self::negated)
    }

    /// Least common multiple of two positive numbers.
    #[must_use]
    pub fn lcm(self, other: Self) -> Option<Self> {
        let (a, b, exponent) = self.aligned(other)?;
        if a <= 0 || b <= 0 {
            return None;
        }
        let (mut x, mut y) = (a, b);
        while y != 0 {
            (x, y) = (y, x % y);
        }
        Some(Self::new((a / x).checked_mul(b)?, exponent))
    }

    #[must_use]
    pub const fn is_positive(self) -> bool {
        self.mantissa > 0
    }

    fn aligned(self, other: Self) -> Option<(i128, i128, i32)> {
        let exponent = self.exponent.min(other.exponent);
        let scale = |value: Self| {
            let shift = u32::try_from(value.exponent.checked_sub(exponent)?).ok()?;
            value.mantissa.checked_mul(10i128.checked_pow(shift)?)
        };
        // Zero carries exponent 0, which must not force the other side to scale.
        if self.mantissa == 0 {
            return Some((0, other.mantissa, other.exponent));
        }
        if other.mantissa == 0 {
            return Some((self.mantissa, 0, self.exponent));
        }
        Some((scale(self)?, scale(other)?, exponent))
    }

    fn magnitude_cmp(self, other: Self) -> Ordering {
        let (a, b) = (
            self.mantissa.unsigned_abs().to_string(),
            other.mantissa.unsigned_abs().to_string(),
        );
        let order = |digits: &str, exponent: i32| {
            i64::try_from(digits.len()).unwrap_or(i64::MAX) + i64::from(exponent)
        };
        order(&a, self.exponent)
            .cmp(&order(&b, other.exponent))
            .then_with(|| {
                let width = a.len().max(b.len());
                format!("{a:0<width$}").cmp(&format!("{b:0<width$}"))
            })
    }
}

impl PartialOrd for Decimal {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Decimal {
    fn cmp(&self, other: &Self) -> Ordering {
        match self.mantissa.signum().cmp(&other.mantissa.signum()) {
            Ordering::Equal if self.mantissa == 0 => Ordering::Equal,
            Ordering::Equal if self.mantissa > 0 => self.magnitude_cmp(*other),
            Ordering::Equal => other.magnitude_cmp(*self),
            unequal => unequal,
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn d(text: &str) -> Decimal {
        Decimal::parse(text).unwrap()
    }

    #[test]
    fn equal_numbers_are_equal_values_and_order_is_exact() {
        assert_eq!(d("1"), d("1.0"));
        assert_eq!(d("100"), d("1e2"));
        assert_eq!(d("0.010"), d("1e-2"));
        assert_eq!(d("-0"), Decimal::ZERO);
        assert!(d("9007199254740993") > d("9007199254740992"));
        assert!(d("1e400") > d("99999999999999999999"));
        assert!(d("-1e400") < d("-1"));
        assert!(d("0.02") < d("0.025"));
        assert!(d("-0.02") > d("-0.025"));
    }

    #[test]
    fn multiples_are_exact() {
        assert_eq!(d("0.07").is_multiple_of(d("0.01")), Some(true));
        assert_eq!(d("0.075").is_multiple_of(d("0.01")), Some(false));
        assert_eq!(d("1e-10").is_multiple_of(d("1")), Some(false));
        assert_eq!(d("1e300").is_multiple_of(d("7")), Some(false));
        assert_eq!(d("7e300").is_multiple_of(d("7")), Some(true));
        assert_eq!(d("2003").lcm(d("2011")), Some(d("4028033")));
        assert_eq!(d("0.3").lcm(d("0.2")), Some(d("0.6")));
        assert_eq!(d("-0.5").ceil_to(d("1")), Some(Decimal::ZERO));
        assert_eq!(d("7.1").floor_to(d("3")), Some(d("6")));
    }

    #[test]
    fn json_round_trip() {
        for text in ["0", "-12.5", "0.001", "100000", "9007199254740993"] {
            let json = d(text).to_json().unwrap();
            let number = json.as_number().unwrap();
            assert_eq!(Decimal::from_number(number), Some(d(text)));
        }
        assert_eq!(Decimal::from_f64(0.01), Some(d("0.01")));
        assert_eq!(Decimal::from_f64(1e20), Some(d("1e20")));
    }
}
