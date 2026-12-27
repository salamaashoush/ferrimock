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
    StateName().fake_with_rng(&mut rng())
}

/// Generate a random state abbreviation
pub fn fake_state_abbr() -> String {
    StateAbbr().fake_with_rng(&mut rng())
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
const STATES: [(&str, u16, u16); 50] = [
    ("Alabama", 350, 369),
    ("Alaska", 995, 999),
    ("Arizona", 850, 865),
    ("Arkansas", 716, 729),
    ("California", 900, 961),
    ("Colorado", 800, 816),
    ("Connecticut", 60, 69),
    ("Delaware", 197, 199),
    ("Florida", 320, 349),
    ("Georgia", 300, 319),
    ("Hawaii", 967, 968),
    ("Idaho", 832, 838),
    ("Illinois", 600, 629),
    ("Indiana", 460, 479),
    ("Iowa", 500, 528),
    ("Kansas", 660, 679),
    ("Kentucky", 400, 427),
    ("Louisiana", 700, 714),
    ("Maine", 39, 49),
    ("Maryland", 206, 219),
    ("Massachusetts", 10, 27),
    ("Michigan", 480, 499),
    ("Minnesota", 550, 567),
    ("Mississippi", 386, 397),
    ("Missouri", 630, 658),
    ("Montana", 590, 599),
    ("Nebraska", 680, 693),
    ("Nevada", 889, 898),
    ("New Hampshire", 30, 38),
    ("New Jersey", 70, 89),
    ("New Mexico", 870, 884),
    ("New York", 100, 149),
    ("North Carolina", 270, 289),
    ("North Dakota", 580, 588),
    ("Ohio", 430, 459),
    ("Oklahoma", 730, 749),
    ("Oregon", 970, 979),
    ("Pennsylvania", 150, 196),
    ("Rhode Island", 28, 29),
    ("South Carolina", 290, 299),
    ("South Dakota", 570, 577),
    ("Tennessee", 370, 385),
    ("Texas", 750, 799),
    ("Utah", 840, 847),
    ("Vermont", 50, 59),
    ("Virginia", 220, 246),
    ("Washington", 980, 994),
    ("West Virginia", 247, 268),
    ("Wisconsin", 530, 549),
    ("Wyoming", 820, 831),
];

/// Generate a state and a ZIP code of that state
pub fn fake_state_and_zip() -> (&'static str, String) {
    let mut source = rng();
    let (state, first, last) = STATES
        .choose(&mut source)
        .copied()
        .unwrap_or(("Ohio", 430, 459));
    let area = source.random_range(first..=last);
    (
        state,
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
