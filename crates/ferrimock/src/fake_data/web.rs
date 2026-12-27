//! Web-specific generators (files, MIME types, etc.)

use super::rng::{self, rng};
use fake::Fake;
use fake::faker::lorem::en::Word;
use rand::RngExt;
use rand::seq::IndexedRandom;

/// Generate a random boolean value
/// Draw a flag written the way the field wrote it.
///
/// The JSON spelling is the bare `true`; every other spelling is text, and a
/// client parsing `"1"` will not accept `"true"` in its place.
pub fn fake_boolean_spelled(spelling: crate::type_detector::BooleanSpelling) -> String {
    let (falsy, truthy) = spelling.pair();
    if fake_boolean() { truthy } else { falsy }.to_string()
}

/// A flag, drawn the way a real one falls.
///
/// Never an even split. Half of an API's users are not administrators and half
/// of its files are not archived, so a field that comes back 50/50 over a
/// thousand records is one of the plainest tells there is — which is why the
/// entity world stopped drawing them that way, and why `world doctor` has a
/// check that fires on it. A template calling this got the fair coin the world
/// had already abandoned.
///
/// Which way it leans is a fact about the run rather than about the call site:
/// a template has no field identity to derive one from, and "in this world,
/// most sessions are expired" is the shape being modelled anyway. So the chance
/// comes from the seed and the draw comes from the stream, which keeps a seeded
/// run reproducible without caching anything across a `set_global_seed`.
pub fn fake_boolean() -> bool {
    use super::distribution::{falls_within, lopsided_chance};

    let seed = rng::global_seed().unwrap_or(0);
    let chance = lopsided_chance(rng::derive_seed(seed, "fake_boolean#chance", 0));
    falls_within(chance, rng().random::<u64>())
}

/// Generate a random filename with extension
pub fn fake_filename() -> String {
    let name: String = Word().fake_with_rng(&mut rng());
    let exts = ["pdf", "docx", "xlsx", "png", "jpg", "txt", "mp4", "zip"];
    let ext = exts.choose(&mut rng()).copied().unwrap_or("pdf");
    format!("{name}.{ext}")
}

/// Generate a random file size in bytes (min, max)
pub fn fake_file_size(min: i64, max: i64) -> i64 {
    rng().random_range(min.min(max)..=max.max(min))
}

/// Generate a realistic long download URL
pub fn fake_download_url() -> String {
    let token = super::rng::uuid_v4().to_string().replace('-', "");
    format!(
        "https://dl.example.com/d/1/{}/?token={}&expires={}",
        token.get(..16).unwrap_or(&token),
        token.get(16..).unwrap_or_default(),
        super::datetime::anchor().as_second() + 3600
    )
}

/// Generate a common MIME type
pub fn fake_mime_type() -> String {
    let types = [
        "application/json",
        "application/pdf",
        "application/xml",
        "text/html",
        "text/plain",
        "image/png",
        "image/jpeg",
        "video/mp4",
        "audio/mpeg",
    ];
    types
        .choose(&mut rng())
        .copied()
        .unwrap_or("application/json")
        .to_string()
}

/// Generate a random file extension
pub fn fake_file_extension() -> String {
    let exts = [
        "pdf", "doc", "docx", "xls", "xlsx", "ppt", "pptx", "txt", "jpg", "png", "gif", "mp4",
        "mp3", "zip",
    ];
    exts.choose(&mut rng())
        .copied()
        .unwrap_or("pdf")
        .to_string()
}

/// Generate a random HTTP status message
pub fn fake_status_message() -> String {
    let messages = [
        "OK",
        "Created",
        "Accepted",
        "No Content",
        "Bad Request",
        "Unauthorized",
        "Forbidden",
        "Not Found",
    ];
    messages
        .choose(&mut rng())
        .copied()
        .unwrap_or("OK")
        .to_string()
}

/// Generate a random API version string
pub fn fake_api_version() -> String {
    use rand::RngExt;
    let mut rng = rng();
    format!(
        "v{}.{}.{}",
        rng.random_range(0..=9),
        rng.random_range(0..=9),
        rng.random_range(0..=9)
    )
}

/// Generate a random semver version string
pub fn fake_version() -> String {
    use rand::RngExt;
    let mut rng = rng();
    format!(
        "{}.{}.{}",
        rng.random_range(0..=9),
        rng.random_range(0..=9),
        rng.random_range(0..=9)
    )
}

/// Generate a random hex color code
pub fn fake_hex_color() -> String {
    format!("#{:06x}", rng().random_range(0..0x00FF_FFFF))
}

/// Generate a random RGB color string
pub fn fake_rgb_color() -> String {
    format!(
        "rgb({}, {}, {})",
        rng().random_range(0..=255),
        rng().random_range(0..=255),
        rng().random_range(0..=255)
    )
}

/// Generate a random locale code (en-US, fr-FR, etc.)
pub fn fake_locale() -> String {
    let locales = [
        "en-US", "en-GB", "en-CA", "en-AU", "en-NZ", "en-IE", "fr-FR", "fr-CA", "fr-BE", "fr-CH",
        "de-DE", "de-AT", "de-CH", "es-ES", "es-MX", "es-AR", "es-CL", "es-CO", "it-IT", "pt-BR",
        "pt-PT", "ja-JP", "zh-CN", "zh-TW", "zh-HK", "ko-KR", "ru-RU", "nl-NL", "nl-BE", "pl-PL",
        "tr-TR", "ar-SA", "ar-EG", "hi-IN", "th-TH", "vi-VN", "id-ID", "sv-SE", "no-NO", "da-DK",
        "fi-FI",
    ];
    locales
        .choose(&mut rng())
        .copied()
        .unwrap_or("en-US")
        .to_string()
}

/// Generate a random timezone
pub fn fake_timezone() -> String {
    let timezones = [
        "America/New_York",
        "America/Chicago",
        "America/Denver",
        "America/Los_Angeles",
        "America/Toronto",
        "America/Vancouver",
        "America/Montreal",
        "America/Mexico_City",
        "America/Bogota",
        "America/Lima",
        "America/Santiago",
        "America/Sao_Paulo",
        "America/Buenos_Aires",
        "America/Caracas",
        "Europe/London",
        "Europe/Paris",
        "Europe/Berlin",
        "Europe/Madrid",
        "Europe/Rome",
        "Europe/Amsterdam",
        "Europe/Brussels",
        "Europe/Vienna",
        "Europe/Stockholm",
        "Europe/Copenhagen",
        "Europe/Oslo",
        "Europe/Helsinki",
        "Europe/Warsaw",
        "Europe/Prague",
        "Europe/Athens",
        "Europe/Istanbul",
        "Asia/Tokyo",
        "Asia/Shanghai",
        "Asia/Hong_Kong",
        "Asia/Seoul",
        "Asia/Singapore",
        "Asia/Bangkok",
        "Asia/Jakarta",
        "Asia/Manila",
        "Asia/Dubai",
        "Asia/Kolkata",
        "Asia/Karachi",
        "Asia/Tehran",
        "Australia/Sydney",
        "Australia/Melbourne",
        "Australia/Brisbane",
        "Australia/Perth",
        "Pacific/Auckland",
        "Pacific/Honolulu",
        "Pacific/Fiji",
        "Africa/Cairo",
        "Africa/Johannesburg",
        "Africa/Lagos",
        "Africa/Nairobi",
    ];
    timezones
        .choose(&mut rng())
        .copied()
        .unwrap_or("America/New_York")
        .to_string()
}

/// Generate a semantic version string
pub fn fake_semver() -> String {
    let major = rng().random_range(0..=5);
    let minor = rng().random_range(0..=20);
    let patch = rng().random_range(0..=50);
    format!("{major}.{minor}.{patch}")
}

/// Generate a semantic version with pre-release tag
pub fn fake_semver_prerelease() -> String {
    let base = fake_semver();
    let tags = ["alpha", "beta", "rc"];
    let tag = tags.choose(&mut rng()).copied().unwrap_or("alpha");
    let num = rng().random_range(1..=10);
    format!("{base}-{tag}.{num}")
}

/// Generate a random digit (0-9)
pub fn fake_digit() -> i64 {
    rng().random_range(0..=9)
}

/// Generate a random integer between min and max (inclusive)
pub fn fake_number(min: i64, max: i64) -> i64 {
    rng().random_range(min.min(max)..=max.max(min))
}

/// Generate a random float between min and max
pub fn fake_float(min: f64, max: f64) -> f64 {
    rng().random_range(min.min(max)..=max.max(min))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The check `world doctor` runs on a boolean, run on the generator a
    /// template calls. It has to fail against a fair coin and pass against
    /// this one, or it is not measuring anything.
    #[test]
    fn a_template_flag_is_not_a_fair_coin_either() {
        const DRAWS: usize = 4000;

        fn z_against_fair(trues: usize, total: usize) -> f64 {
            #[allow(clippy::cast_precision_loss)]
            let n = total as f64;
            #[allow(clippy::cast_precision_loss)]
            let seen = trues as f64;
            (seen - n / 2.0) / (n.sqrt() / 2.0)
        }

        rng::set_global_seed(Some(42));
        let drawn = (0..DRAWS).filter(|_| fake_boolean()).count();
        let z = z_against_fair(drawn, DRAWS);
        assert!(
            z.abs() > 1.96,
            "{drawn} true of {DRAWS} is an even split, z = {z:.2}"
        );

        // A real coin over the same draws is what the assertion above would
        // have passed on before, so it is what proves the assertion can fail.
        let fair = (0..DRAWS).filter(|_| rng().random_bool(0.5)).count();
        assert!(
            z_against_fair(fair, DRAWS).abs() <= 1.96,
            "a fair coin should read as one: {fair} of {DRAWS}"
        );
        rng::set_global_seed(None);
    }

    #[test]
    fn test_fake_filename() {
        let filename = fake_filename();
        assert!(filename.contains('.'));
    }

    #[test]
    fn test_fake_file_size() {
        let size = fake_file_size(1000, 10000);
        assert!((1000..=10000).contains(&size));
    }

    #[test]
    fn test_fake_download_url() {
        let url = fake_download_url();
        assert!(url.starts_with("https://"));
        assert!(url.contains("token="));
        assert!(url.contains("expires="));
    }

    #[test]
    fn test_fake_mime_type() {
        let mime = fake_mime_type();
        assert!(mime.contains('/'));
    }

    #[test]
    fn test_fake_file_extension() {
        let ext = fake_file_extension();
        assert!(!ext.is_empty());
        assert!(!ext.contains('.'));
    }

    #[test]
    fn test_fake_status_message() {
        let msg = fake_status_message();
        assert!(!msg.is_empty());
    }

    #[test]
    fn test_fake_api_version() {
        let version = fake_api_version();
        assert!(version.starts_with('v'));
    }

    #[test]
    fn test_fake_version() {
        let version = fake_version();
        assert!(version.contains('.'));
    }

    #[test]
    fn test_fake_hex_color() {
        let color = fake_hex_color();
        assert!(color.starts_with('#'));
        assert_eq!(color.len(), 7);
    }

    #[test]
    fn test_fake_rgb_color() {
        let color = fake_rgb_color();
        assert!(color.starts_with("rgb("));
        assert!(color.ends_with(')'));
    }

    #[test]
    fn test_fake_locale() {
        let locale = fake_locale();
        assert!(locale.contains('-'));
    }

    #[test]
    fn test_fake_timezone() {
        let tz = fake_timezone();
        assert!(!tz.is_empty());
    }

    #[test]
    fn test_fake_semver() {
        let version = fake_semver();
        assert!(version.contains('.'));
        let parts: Vec<&str> = version.split('.').collect();
        assert_eq!(parts.len(), 3);
        assert!(parts.iter().all(|p| p.parse::<i32>().is_ok()));
    }

    #[test]
    fn test_fake_semver_prerelease() {
        let version = fake_semver_prerelease();
        assert!(version.contains('.'));
        assert!(version.contains('-'));
    }

    #[test]
    fn test_fake_number() {
        let num = fake_number(1, 100);
        assert!((1..=100).contains(&num));
    }

    #[test]
    fn test_fake_float() {
        let num = fake_float(1.0, 10.0);
        assert!((1.0..=10.0).contains(&num));
    }

    #[test]
    fn test_fake_digit() {
        let digit = fake_digit();
        assert!((0..=9).contains(&digit));
    }
}
