//! Contact information generators

use super::rng::rng;
use fake::Fake;
use fake::faker::internet::en::*;
use rand::RngExt;
use rand::seq::IndexedRandom;

/// Generate a random safe email address
pub fn fake_email() -> String {
    SafeEmail().fake_with_rng(&mut rng())
}

/// Generate the email address of somebody with that name
pub fn fake_email_of(first_name: &str, last_name: &str) -> String {
    let end = ["com", "net", "org"].choose(&mut rng()).copied();
    format!(
        "{}.{}@example.{}",
        plain(first_name),
        plain(last_name),
        end.unwrap_or("com")
    )
}

/// Generate a username of somebody with that name
pub fn fake_username_of(first_name: &str, last_name: &str) -> String {
    let number = rng().random_range(1..=99);
    format!("{}_{}{number}", plain(first_name), plain(last_name))
}

/// A name in small letters, and without the apostrophe of `O'Hara`.
fn plain(name: &str) -> String {
    name.chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|letter| letter.to_ascii_lowercase())
        .collect()
}

/// Generate a random free email address (gmail, yahoo, etc.)
pub fn fake_free_email() -> String {
    FreeEmail().fake_with_rng(&mut rng())
}

/// Generate a random phone number of North America that rings nobody: 555-0100 to
/// 555-0199 are kept for this in every area
pub fn fake_phone() -> String {
    format!("({}) 555-01{:02}", area_code(), rng().random_range(0..100))
}

/// Generate a random cell phone number, which in North America looks as any other
pub fn fake_cell_phone() -> String {
    fake_phone()
}

/// Three digits that can be one: no `0` or `1` first, no `9` in the middle, and none of
/// the services such as `911`.
pub(super) fn area_code() -> u16 {
    let first = rng().random_range(2..=9);
    let middle = rng().random_range(0..=8);
    let last = rng().random_range(if middle == 1 { 2 } else { 0 }..=9);
    first * 100 + middle * 10 + last
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_fake_email() {
        let email = fake_email();
        assert!(email.contains('@'));
        assert!(email.contains('.'));
    }

    #[test]
    fn test_fake_free_email() {
        let email = fake_free_email();
        assert!(email.contains('@'));
        assert!(email.contains('.'));
    }

    #[test]
    fn test_fake_phone() {
        let phone = fake_phone();
        assert!(!phone.is_empty());
    }
}
