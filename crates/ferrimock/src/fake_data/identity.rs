//! Identity and personal data generators

use super::rng::rng;
use fake::Fake;
use fake::faker::name::en::*;
use rand::RngExt;
use rand::seq::{IndexedRandom, SliceRandom};

/// Generate a random full name
pub fn fake_name() -> String {
    Name().fake_with_rng(&mut rng())
}

/// Generate a random first name
pub fn fake_first_name() -> String {
    FirstName().fake_with_rng(&mut rng())
}

/// Generate a random last name
pub fn fake_last_name() -> String {
    LastName().fake_with_rng(&mut rng())
}

/// Generate a random username
pub fn fake_username() -> String {
    use fake::faker::internet::en::Username;
    Username().fake_with_rng(&mut rng())
}

/// Generate a random password (8-16 characters) that the usual rules accept: both cases, a
/// digit and a sign
pub fn fake_password() -> String {
    // None that a JSON string, a URL or a shell in quotes would take for its own.
    const KINDS: [&[u8]; 4] = [
        b"abcdefghijkmnopqrstuvwxyz",
        b"ABCDEFGHJKLMNPQRSTUVWXYZ",
        b"23456789",
        b"!*-_.@",
    ];
    let length = rng().random_range(8..=16);
    let mut password: Vec<u8> = (0..length)
        .filter_map(|at| {
            // One of each, and then of any.
            let kind = KINDS.get(at).or_else(|| KINDS.choose(&mut rng()))?;
            kind.choose(&mut rng()).copied()
        })
        .collect();
    password.shuffle(&mut rng());
    password.into_iter().map(char::from).collect()
}

/// Generate a random title (Mr., Mrs., Dr., etc.)
pub fn fake_title() -> String {
    Title().fake_with_rng(&mut rng())
}

/// Generate a random suffix (Jr., Sr., III, etc.)
pub fn fake_suffix() -> String {
    Suffix().fake_with_rng(&mut rng())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_fake_name() {
        let name = fake_name();
        assert!(!name.is_empty());
        assert!(name.contains(' '));
    }

    #[test]
    fn test_fake_first_name() {
        let name = fake_first_name();
        assert!(!name.is_empty());
    }

    #[test]
    fn test_fake_last_name() {
        let name = fake_last_name();
        assert!(!name.is_empty());
    }

    #[test]
    fn test_fake_username() {
        let username = fake_username();
        assert!(!username.is_empty());
    }

    #[test]
    fn test_fake_password() {
        let password = fake_password();
        assert!(password.len() >= 8);
        assert!(password.len() <= 16);
    }

    #[test]
    fn test_fake_title() {
        let title = fake_title();
        assert!(!title.is_empty());
    }
}
