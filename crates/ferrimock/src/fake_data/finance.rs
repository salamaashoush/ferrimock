//! Finance and commerce generators

use super::rng::rng;
use rand::RngExt;
use rand::seq::IndexedRandom;

/// Currencies in circulation: the code of ISO 4217, the name and how it is written.
const CURRENCIES: [(&str, &str, &str); 40] = [
    ("USD", "US Dollar", "$"),
    ("EUR", "Euro", "€"),
    ("GBP", "British Pound", "£"),
    ("JPY", "Japanese Yen", "¥"),
    ("CNY", "Chinese Yuan", "¥"),
    ("CHF", "Swiss Franc", "CHF"),
    ("CAD", "Canadian Dollar", "CA$"),
    ("AUD", "Australian Dollar", "A$"),
    ("NZD", "New Zealand Dollar", "NZ$"),
    ("SEK", "Swedish Krona", "kr"),
    ("NOK", "Norwegian Krone", "kr"),
    ("DKK", "Danish Krone", "kr"),
    ("PLN", "Polish Zloty", "zł"),
    ("CZK", "Czech Koruna", "Kč"),
    ("HUF", "Hungarian Forint", "Ft"),
    ("RON", "Romanian Leu", "lei"),
    ("TRY", "Turkish Lira", "₺"),
    ("ILS", "Israeli New Shekel", "₪"),
    ("AED", "UAE Dirham", "د.إ"),
    ("SAR", "Saudi Riyal", "ر.س"),
    ("EGP", "Egyptian Pound", "E£"),
    ("ZAR", "South African Rand", "R"),
    ("NGN", "Nigerian Naira", "₦"),
    ("KES", "Kenyan Shilling", "KSh"),
    ("INR", "Indian Rupee", "₹"),
    ("PKR", "Pakistani Rupee", "₨"),
    ("BDT", "Bangladeshi Taka", "৳"),
    ("THB", "Thai Baht", "฿"),
    ("VND", "Vietnamese Dong", "₫"),
    ("IDR", "Indonesian Rupiah", "Rp"),
    ("MYR", "Malaysian Ringgit", "RM"),
    ("SGD", "Singapore Dollar", "S$"),
    ("HKD", "Hong Kong Dollar", "HK$"),
    ("TWD", "New Taiwan Dollar", "NT$"),
    ("KRW", "South Korean Won", "₩"),
    ("PHP", "Philippine Peso", "₱"),
    ("BRL", "Brazilian Real", "R$"),
    ("MXN", "Mexican Peso", "MX$"),
    ("CLP", "Chilean Peso", "CLP$"),
    ("COP", "Colombian Peso", "COP$"),
];

fn currency() -> (&'static str, &'static str, &'static str) {
    let drawn = CURRENCIES.choose(&mut rng()).copied();
    drawn.unwrap_or(("USD", "US Dollar", "$"))
}

/// Generate a random credit card number: of Visa, Mastercard, Discover or American
/// Express, as long as theirs are, and with the check digit that it has to have
pub fn fake_credit_card() -> String {
    let (prefix, length) = match rng().random_range(0..10) {
        0..=4 => (4, 16),
        5..=7 => (rng().random_range(51..=55), 16),
        8 => (6011, 16),
        _ => ([34, 37].choose(&mut rng()).copied().unwrap_or(37), 15),
    };
    let mut number: String = prefix.to_string();
    while number.len() < length - 1 {
        number.push(char::from(b'0' + rng().random_range(0..10_u8)));
    }
    let doubled = number.bytes().rev().enumerate().map(|(at, digit)| {
        let digit = u32::from(digit - b'0');
        match digit * 2 {
            _ if at % 2 == 1 => digit,
            twice @ 10.. => twice - 9,
            twice => twice,
        }
    });
    let check = (10 - doubled.sum::<u32>() % 10) % 10;
    format!("{number}{check}")
}

/// Generate a random currency code (USD, EUR, GBP, etc.)
pub fn fake_currency_code() -> String {
    currency().0.to_string()
}

/// Generate a random currency name
pub fn fake_currency_name() -> String {
    currency().1.to_string()
}

/// Generate a random currency symbol
pub fn fake_currency_symbol() -> String {
    currency().2.to_string()
}

/// Generate a random price between min and max, in cents as prices are
pub fn fake_price(min: f64, max: f64) -> f64 {
    let (min, max) = if min <= max { (min, max) } else { (max, min) };
    let price = rng().random_range(min..=max);
    // To the nearest cent, unless there is none between the two.
    let cents = (price * 100.0).round() / 100.0;
    if (min..=max).contains(&cents) {
        cents
    } else {
        price
    }
}

/// Generate a random amount with 2 decimal places and commas between the thousands
pub fn fake_amount() -> String {
    let cents = rng().random_range(100..=9_999_999);
    let (whole, rest) = (cents / 100, cents % 100);
    if whole < 1000 {
        return format!("{whole}.{rest:02}");
    }
    format!("{},{:03}.{rest:02}", whole / 1000, whole % 1000)
}

/// The countries there is an IBAN for, and what theirs is made of: letters of the bank, and
/// the digits behind them.
const IBANS: [(&str, usize, usize); 8] = [
    ("DE", 0, 18),
    ("GB", 4, 14),
    ("NL", 4, 10),
    ("FR", 0, 23),
    ("ES", 0, 20),
    ("AT", 0, 16),
    ("CH", 0, 17),
    ("IE", 4, 14),
];

/// Generate an IBAN whose check digits are right, of one of those countries or of any.
/// `None` when there is none for the country.
pub fn fake_iban(country: Option<&str>) -> Option<String> {
    let (country, letters, digits) = match country {
        Some(country) => IBANS
            .iter()
            .find(|(known, ..)| known.eq_ignore_ascii_case(country))
            .copied()?,
        None => IBANS.choose(&mut rng()).copied()?,
    };
    let mut account: String = (0..letters)
        .map(|_| char::from(rng().random_range(b'A'..=b'Z')))
        .collect();
    account.extend((0..digits).map(|_| char::from(rng().random_range(b'0'..=b'9'))));
    // As ISO 13616 has it: the country goes behind, letters count from 10, and all of it
    // leaves 1 when divided by 97.
    let left = format!("{account}{country}00")
        .chars()
        .filter_map(|letter| letter.to_digit(36))
        .fold(0, |left, value| {
            (left * if value < 10 { 10 } else { 100 } + value) % 97
        });
    Some(format!("{country}{:02}{account}", 98 - left))
}

/// Generate the code of a bank, such as `KRTZDEFF`
pub fn fake_bic() -> String {
    let letters = |count: usize| -> String {
        (0..count)
            .map(|_| char::from(rng().random_range(b'A'..=b'Z')))
            .collect()
    };
    let (bank, place) = (letters(4), letters(2));
    let country = IBANS
        .choose(&mut rng())
        .map_or("DE", |(country, ..)| country);
    format!("{bank}{country}{place}")
}

/// Generate the month and year a card ends with, within the next five years
pub fn fake_card_expiry() -> String {
    let today = jiff::Timestamp::now().to_zoned_datetime(jiff::tz::TimeZone::UTC);
    let year = today.year() % 100 + rng().random_range(1..=5);
    format!("{:02}/{year:02}", rng().random_range(1..=12))
}

/// Generate the three digits on the back of a card
pub fn fake_cvv() -> String {
    format!("{:03}", rng().random_range(0..1000))
}

#[cfg(test)]
#[allow(clippy::indexing_slicing)]
mod tests {
    use super::*;

    #[test]
    fn test_fake_credit_card() {
        let card = fake_credit_card();
        assert!(!card.is_empty());
    }

    #[test]
    fn test_fake_currency_code() {
        let code = fake_currency_code();
        assert_eq!(code.len(), 3);
    }

    #[test]
    fn test_fake_currency_name() {
        let name = fake_currency_name();
        assert!(!name.is_empty());
    }

    #[test]
    fn test_fake_price() {
        let price = fake_price(10.0, 100.0);
        assert!((10.0..=100.0).contains(&price));
    }

    #[test]
    fn test_fake_amount() {
        let amount = fake_amount();
        assert!(amount.contains('.'));
        let parts: Vec<&str> = amount.split('.').collect();
        assert_eq!(parts[1].len(), 2);
    }
}
