//! Location and address generators

use super::rng::rng;
use fake::Fake;
use fake::faker::address::en::*;
use rand::RngExt;
use rand::seq::IndexedRandom;

/// Generate a random street name
pub fn fake_street() -> String {
    StreetName().fake_with_rng(&mut rng())
}

/// Generate a random street address, such as `4821 Harbor Lane`
pub fn fake_street_address() -> String {
    format!("{} {}", fake_building_number(), fake_street())
}

/// Generate a random city name
pub fn fake_city() -> String {
    CityName().fake_with_rng(&mut rng())
}

/// Generate a random state name
pub fn fake_state() -> String {
    fake_state_and_zip().0.to_owned()
}

/// Generate a random state abbreviation
pub fn fake_state_abbr() -> String {
    fake_state_and_zip().1.to_owned()
}

/// Generate a random ZIP code of five digits
pub fn fake_zip() -> String {
    // The first and the last that the postal service has given out.
    format!("{:05}", rng().random_range(501..=99_950))
}

/// Generate a random postal code (alias for fake_zip)
pub fn fake_postal_code() -> String {
    fake_zip()
}

/// Generate a random country name
pub fn fake_country() -> String {
    CountryName().fake_with_rng(&mut rng())
}

/// Generate a random country code (US, GB, etc.)
pub fn fake_country_code() -> String {
    CountryCode().fake_with_rng(&mut rng())
}

/// Generate a random latitude, to a tenth of a metre
pub fn fake_latitude() -> String {
    format!("{:.6}", rng().random_range(-90.0..=90.0))
}

/// Generate a random longitude, to a tenth of a metre
pub fn fake_longitude() -> String {
    format!("{:.6}", rng().random_range(-180.0..=180.0))
}

/// Generate a random building number
pub fn fake_building_number() -> String {
    rng().random_range(1..=9999).to_string()
}

/// Generate a random secondary address (Apt 4, Suite 200, etc.)
pub fn fake_secondary_address() -> String {
    let kind = ["Apt.", "Suite"].choose(&mut rng()).copied();
    format!("{} {}", kind.unwrap_or("Apt."), rng().random_range(1..=999))
}

/// Each state, and the first three digits of the ZIP codes in it, from and to.
const STATES: [(&str, &str, u16, u16); 50] = [
    ("Alabama", "AL", 350, 369),
    ("Alaska", "AK", 995, 999),
    ("Arizona", "AZ", 850, 865),
    ("Arkansas", "AR", 716, 729),
    ("California", "CA", 900, 961),
    ("Colorado", "CO", 800, 816),
    ("Connecticut", "CT", 60, 69),
    ("Delaware", "DE", 197, 199),
    ("Florida", "FL", 320, 349),
    ("Georgia", "GA", 300, 319),
    ("Hawaii", "HI", 967, 968),
    ("Idaho", "ID", 832, 838),
    ("Illinois", "IL", 600, 629),
    ("Indiana", "IN", 460, 479),
    ("Iowa", "IA", 500, 528),
    ("Kansas", "KS", 660, 679),
    ("Kentucky", "KY", 400, 427),
    ("Louisiana", "LA", 700, 714),
    ("Maine", "ME", 39, 49),
    ("Maryland", "MD", 206, 219),
    ("Massachusetts", "MA", 10, 27),
    ("Michigan", "MI", 480, 499),
    ("Minnesota", "MN", 550, 567),
    ("Mississippi", "MS", 386, 397),
    ("Missouri", "MO", 630, 658),
    ("Montana", "MT", 590, 599),
    ("Nebraska", "NE", 680, 693),
    ("Nevada", "NV", 889, 898),
    ("New Hampshire", "NH", 30, 38),
    ("New Jersey", "NJ", 70, 89),
    ("New Mexico", "NM", 870, 884),
    ("New York", "NY", 100, 149),
    ("North Carolina", "NC", 270, 289),
    ("North Dakota", "ND", 580, 588),
    ("Ohio", "OH", 430, 459),
    ("Oklahoma", "OK", 730, 749),
    ("Oregon", "OR", 970, 979),
    ("Pennsylvania", "PA", 150, 196),
    ("Rhode Island", "RI", 28, 29),
    ("South Carolina", "SC", 290, 299),
    ("South Dakota", "SD", 570, 577),
    ("Tennessee", "TN", 370, 385),
    ("Texas", "TX", 750, 799),
    ("Utah", "UT", 840, 847),
    ("Vermont", "VT", 50, 59),
    ("Virginia", "VA", 220, 246),
    ("Washington", "WA", 980, 994),
    ("West Virginia", "WV", 247, 268),
    ("Wisconsin", "WI", 530, 549),
    ("Wyoming", "WY", 820, 831),
];

/// Generate a state, its abbreviation and a ZIP code of it
pub fn fake_state_and_zip() -> (&'static str, &'static str, String) {
    let mut source = rng();
    let (state, code, first, last) = STATES
        .choose(&mut source)
        .copied()
        .unwrap_or(("Ohio", "OH", 430, 459));
    let area = source.random_range(first..=last);
    (
        state,
        code,
        format!("{area:03}{:02}", source.random_range(1..=99)),
    )
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn test_fake_street() {
        let street = fake_street();
        assert!(!street.is_empty());
    }

    #[test]
    fn test_fake_city() {
        let city = fake_city();
        assert!(!city.is_empty());
    }

    #[test]
    fn test_fake_state() {
        let state = fake_state();
        assert!(!state.is_empty());
    }

    #[test]
    fn test_fake_state_abbr() {
        let abbr = fake_state_abbr();
        assert!(!abbr.is_empty());
        assert!(abbr.len() <= 3);
    }

    #[test]
    fn test_fake_zip() {
        let zip = fake_zip();
        assert!(!zip.is_empty());
    }

    #[test]
    fn test_fake_country() {
        let country = fake_country();
        assert!(!country.is_empty());
    }

    #[test]
    fn test_fake_country_code() {
        let code = fake_country_code();
        assert!(!code.is_empty());
        assert!(code.len() <= 3);
    }

    #[test]
    fn test_fake_latitude() {
        let lat = fake_latitude();
        assert!(!lat.is_empty());
        let lat_f: f64 = lat.parse().expect("latitude should parse to f64");
        assert!((-90.0..=90.0).contains(&lat_f));
    }

    #[test]
    fn test_fake_longitude() {
        let lon = fake_longitude();
        assert!(!lon.is_empty());
        let _lon_f: f64 = lon.parse().expect("longitude should parse to f64");
    }
}
