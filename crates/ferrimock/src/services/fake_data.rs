//! Fake data generation service and single-source-of-truth generator catalogue.

/// Input for generating fake data.
#[derive(Debug, Clone, Default)]
pub struct FakeDataInput {
    /// Generator name (e.g., "email", "name", "uuid")
    pub generator: String,
    /// Number of values to generate
    pub count: usize,
    /// Minimum value (for numeric generators)
    pub min: Option<f64>,
    /// Maximum value (for numeric generators)
    pub max: Option<f64>,
    /// Word count (for text generators)
    pub words: Option<usize>,
    /// Length (for alphanumeric/token generators)
    pub length: Option<usize>,
}

/// Information about a fake data generator.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct GeneratorInfo {
    /// Generator name
    pub name: String,
    /// Category (`identity`, `contact`, `company`, `internet`, `finance`,
    /// `datetime`, `location`, `text`, `identifiers`, `web`, `composite`,
    /// and with `fake-media`: `image`, `pdf`)
    pub category: String,
    /// Short description
    pub description: String,
    /// Example output
    pub example: String,
    /// Parameter / option hint (empty if the generator takes no extra options)
    #[serde(default)]
    pub params: String,
}

/// Generate fake data values.
#[allow(clippy::needless_pass_by_value)] // owned input is the service API boundary
pub fn generate(input: FakeDataInput) -> Result<Vec<String>, crate::FerrimockError> {
    let count = input.count.max(1);
    let mut values = Vec::with_capacity(count);

    for _ in 0..count {
        let value = generate_single(
            &input.generator,
            input.min,
            input.max,
            input.words,
            input.length,
        )?;
        values.push(value);
    }

    Ok(values)
}

/// Generate a single fake data value.
#[allow(clippy::too_many_lines, clippy::cast_possible_truncation)]
pub fn generate_single(
    generator: &str,
    min: Option<f64>,
    max: Option<f64>,
    words: Option<usize>,
    length: Option<usize>,
) -> Result<String, crate::FerrimockError> {
    use crate::fake_data::range::{between, between_whole};
    use crate::fake_data::*;

    let whole = |given: Option<f64>| given.map(|given| given as i64);

    let lower = generator.to_ascii_lowercase();
    let result = match normalize_generator(&lower) {
        // Identity
        "name" | "full_name" => fake_name(),
        "first_name" => fake_first_name(),
        "last_name" => fake_last_name(),
        "username" => fake_username(),
        "password" => fake_password(),
        "title" => fake_title(),
        "suffix" => fake_suffix(),

        // Contact
        "email" => fake_email(),
        "free_email" => fake_free_email(),
        "phone" | "phone_number" => fake_phone(),
        "cell_phone" => fake_cell_phone(),

        // Company
        "company" | "company_name" => fake_company(),
        "company_suffix" => fake_company_suffix(),
        "job_title" => fake_job_title(),
        "industry" => fake_industry(),
        "job_field" => fake_job_field(),
        "job_position" => fake_job_position(),
        "job_seniority" => fake_job_seniority(),

        // Internet
        "url" => fake_url(),
        "domain" | "domain_name" => fake_domain(),
        "ipv4" | "ip" => fake_ipv4(),
        "ipv6" => fake_ipv6(),
        "mac_address" | "mac" => fake_mac_address(),
        "user_agent" => fake_user_agent(),
        "color" | "hex_color" => fake_hex_color(),
        "rgb_color" => fake_rgb_color(),

        // Finance
        "credit_card" => fake_credit_card(),
        "currency_code" => fake_currency_code(),
        "currency_name" => fake_currency_name(),
        "currency_symbol" => fake_currency_symbol(),
        "amount" => fake_amount(),

        // DateTime
        "date" | "datetime" | "date_time" => fake_date(),
        "time" => fake_time(),
        "iso_date" => fake_iso_date(),
        "unix_timestamp" => fake_unix_timestamp().to_string(),
        "relative_time" => fake_relative_time(),

        // Identifiers
        "uuid" | "uuid_v4" => fake_uuid(),
        "token" => fake_token(),
        "etag" => fake_etag(),
        "numeric_id" => fake_numeric_id(),
        "short_hash" => fake_short_hash(),
        "sha256" => fake_sha256(),
        "md5" => fake_md5(),
        "base64" => fake_base64(),
        "jwt" => fake_jwt(),
        "isbn" => fake_isbn(),
        "isbn13" => fake_isbn13(),

        // Text
        "word" => fake_word(),
        "words" => fake_words(words.unwrap_or(3)),
        "sentence" => fake_sentence(words.unwrap_or(6)),
        "paragraph" => fake_paragraph(words.unwrap_or(3)),
        "slug" => fake_slug(),
        "alphanumeric" => fake_alphanumeric(length.unwrap_or(32)),

        // Location
        "city" => fake_city(),
        "country" => fake_country(),
        "country_code" => fake_country_code(),
        "timezone" => fake_timezone(),
        "latitude" | "lat" => fake_latitude(),
        "longitude" | "lng" | "lon" => fake_longitude(),

        // Web
        "boolean" | "bool" => fake_boolean().to_string(),
        "filename" => fake_filename(),
        "mime_type" => fake_mime_type(),
        "file_extension" => fake_file_extension(),
        "version" => fake_version(),
        "locale" => fake_locale(),
        "digit" => fake_digit().to_string(),

        // Numbers
        "number" | "integer" | "int" => {
            let (min, max) = between_whole(whole(min), whole(max), (0, 1000));
            fake_number(min, max).to_string()
        }
        "float" | "decimal" => {
            let (min, max) = between(min, max, (0.0, 1000.0));
            fake_float(min, max).to_string()
        }

        // Location (extended)
        "street" => fake_street(),
        "street_address" => fake_street_address(),
        "state" => fake_state(),
        "state_abbr" => fake_state_abbr(),
        "zip" => fake_zip(),
        "building_number" => fake_building_number(),

        // Finance / web (extended)
        "price" => {
            let (min, max) = between(min, max, (1.0, 999.99));
            format!("{:.2}", fake_price(min, max))
        }
        "file_size" => {
            let (min, max) = between_whole(whole(min), whole(max), (1024, 1_048_576));
            fake_file_size(min, max).to_string()
        }

        // Composite objects
        "user" => {
            let (first, last) = (fake_first_name(), fake_last_name());
            serde_json::to_string_pretty(&serde_json::json!({
                "id": fake_uuid(),
                "name": format!("{first} {last}"),
                "email": fake_email_of(&first, &last),
                "username": fake_username_of(&first, &last),
                "created_at": fake_iso_date(),
            }))?
        }
        "address" => {
            let (state, zip) = fake_state_and_zip();
            serde_json::to_string_pretty(&serde_json::json!({
                "street": fake_street_address(),
                "city": fake_city(),
                "state": state,
                "zip": zip,
                "country": "United States",
            }))?
        }

        other => crate::mp_bail!("Unknown generator: {other}"),
    };

    Ok(result)
}

/// Normalize alternate generator spellings (no-underscore, abbreviations) to the
/// canonical name handled by [`generate_single`]. Keeps a single generator table.
fn normalize_generator(generator: &str) -> &str {
    match generator {
        "firstname" => "first_name",
        "lastname" => "last_name",
        "freeemail" => "free_email",
        "cellphone" | "mobile" => "cell_phone",
        "companysuffix" => "company_suffix",
        "jobtitle" | "job" => "job_title",
        "jobfield" => "job_field",
        "jobposition" | "position" => "job_position",
        "jobseniority" | "seniority" => "job_seniority",
        "macaddress" => "mac_address",
        "useragent" | "ua" => "user_agent",
        "creditcard" | "cc" => "credit_card",
        "currencycode" => "currency_code",
        "currencyname" => "currency_name",
        "currencysymbol" => "currency_symbol",
        "isodate" => "iso_date",
        "unixtimestamp" | "timestamp" => "unix_timestamp",
        "relativetime" => "relative_time",
        "streetaddress" => "street_address",
        "stateabbr" => "state_abbr",
        "zipcode" | "postal_code" | "postalcode" => "zip",
        "countrycode" => "country_code",
        "buildingnumber" => "building_number",
        "alphanum" => "alphanumeric",
        "guid" => "uuid",
        "id" | "numericid" => "numeric_id",
        "shorthash" | "hash" => "short_hash",
        "filesize" => "file_size",
        "mimetype" | "mime" => "mime_type",
        "fileextension" | "ext" => "file_extension",
        "semver" => "version",
        "hexcolor" => "hex_color",
        "rgbcolor" => "rgb_color",
        "tz" => "timezone",
        "double" => "float",
        "datetime" => "date",
        other => other,
    }
}

/// List all available generators, optionally filtered by category and/or search substring.
///
/// This is the canonical generator catalogue shared by the library, CLI, and NAPI bindings.
pub fn list_generators(category: Option<&str>, search: Option<&str>) -> Vec<GeneratorInfo> {
    let all = all_generators();
    let search_lower = search.map(str::to_lowercase);

    all.into_iter()
        .filter(|g| category.is_none_or(|c| g.category.eq_ignore_ascii_case(c)))
        .filter(|g| {
            search_lower.as_deref().is_none_or(|s| {
                g.name.to_lowercase().contains(s)
                    || g.description.to_lowercase().contains(s)
                    || g.category.to_lowercase().contains(s)
            })
        })
        .collect()
}

/// Return the full catalogue of generators compiled into this build.
pub fn all_generators() -> Vec<GeneratorInfo> {
    #[cfg_attr(not(feature = "fake-media"), allow(unused_mut))]
    let mut generators = scalar_and_composite_generators();
    #[cfg(feature = "fake-media")]
    {
        generators.extend(image_generators());
        generators.extend(pdf_preset_generators());
    }
    generators
}

fn scalar_and_composite_generators() -> Vec<GeneratorInfo> {
    vec![
        // Identity
        generator_info(
            "name",
            "identity",
            "Full name (first + last)",
            "John Smith",
            "",
        ),
        generator_info("first_name", "identity", "First name only", "John", ""),
        generator_info("last_name", "identity", "Last name only", "Smith", ""),
        generator_info("username", "identity", "Username", "john_smith42", ""),
        generator_info("password", "identity", "Random password", "xK9*mP2_vL", ""),
        generator_info("title", "identity", "Title (Mr., Mrs., Dr.)", "Mr.", ""),
        generator_info(
            "suffix",
            "identity",
            "Name suffix (Jr., Sr., III)",
            "Jr.",
            "",
        ),
        // Contact
        generator_info(
            "email",
            "contact",
            "Email address",
            "john.smith@example.com",
            "",
        ),
        generator_info(
            "free_email",
            "contact",
            "Free email (gmail, yahoo)",
            "john.smith@gmail.com",
            "",
        ),
        generator_info("phone", "contact", "Phone number", "(415) 555-0137", ""),
        generator_info(
            "cell_phone",
            "contact",
            "Cell phone number",
            "(628) 555-0184",
            "",
        ),
        // Company
        generator_info(
            "company",
            "company",
            "Company name",
            "TechCorp Industries",
            "",
        ),
        generator_info("company_suffix", "company", "Company suffix", "Inc.", ""),
        generator_info(
            "job_title",
            "company",
            "Job title/profession",
            "Software Engineer",
            "",
        ),
        generator_info("industry", "company", "Industry name", "Technology", ""),
        generator_info("job_field", "company", "Job field", "Engineering", ""),
        generator_info(
            "job_position",
            "company",
            "Job position level",
            "Manager",
            "",
        ),
        generator_info("job_seniority", "company", "Seniority level", "Senior", ""),
        // Internet
        generator_info(
            "url",
            "internet",
            "Full URL",
            "https://harbor.example.com/north-summit",
            "",
        ),
        generator_info(
            "domain",
            "internet",
            "Domain name",
            "harbor.example.com",
            "",
        ),
        generator_info("ipv4", "internet", "IPv4 address", "192.168.1.1", ""),
        generator_info(
            "ipv6",
            "internet",
            "IPv6 address",
            "2001:db8:85a3:8d3:1319:8a2e:370:7348",
            "",
        ),
        generator_info(
            "mac_address",
            "internet",
            "MAC address",
            "00:1A:2B:3C:4D:5E",
            "",
        ),
        generator_info(
            "user_agent",
            "internet",
            "Browser user agent",
            "Mozilla/5.0...",
            "",
        ),
        generator_info("color", "internet", "Hex color code", "#FF5722", ""),
        // Finance
        generator_info(
            "credit_card",
            "finance",
            "Credit card number",
            "4532015112830366",
            "",
        ),
        generator_info("currency_code", "finance", "Currency code", "USD", ""),
        generator_info("currency_name", "finance", "Currency name", "US Dollar", ""),
        generator_info("currency_symbol", "finance", "Currency symbol", "$", ""),
        generator_info("price", "finance", "Random price", "42.99", "--min, --max"),
        generator_info("amount", "finance", "Formatted amount", "1,234.56", ""),
        // DateTime
        generator_info(
            "date",
            "datetime",
            "Full datetime (RFC3339)",
            "2024-01-15T10:30:45Z",
            "",
        ),
        generator_info("time", "datetime", "Time only", "10:30:45", ""),
        generator_info("iso_date", "datetime", "ISO date only", "2024-01-15", ""),
        generator_info(
            "unix_timestamp",
            "datetime",
            "Unix timestamp",
            "1705318245",
            "",
        ),
        generator_info(
            "relative_time",
            "datetime",
            "Relative time string",
            "2 hours ago",
            "",
        ),
        // Location
        generator_info("street", "location", "Street name", "Main Street", ""),
        generator_info(
            "street_address",
            "location",
            "Full street address",
            "4821 Harbor Lane",
            "",
        ),
        generator_info("city", "location", "City name", "New York", ""),
        generator_info("state", "location", "State name", "California", ""),
        generator_info("state_abbr", "location", "State abbreviation", "CA", ""),
        generator_info("zip", "location", "ZIP code", "90210", ""),
        generator_info("country", "location", "Country name", "United States", ""),
        generator_info("country_code", "location", "Country code", "US", ""),
        generator_info(
            "latitude",
            "location",
            "Geographic latitude",
            "40.712800",
            "",
        ),
        generator_info(
            "longitude",
            "location",
            "Geographic longitude",
            "-74.006000",
            "",
        ),
        // Text
        generator_info("word", "text", "Single word", "lorem", ""),
        generator_info(
            "words",
            "text",
            "Multiple words",
            "lorem ipsum dolor",
            "--words",
        ),
        generator_info(
            "sentence",
            "text",
            "Sentence",
            "Lorem ipsum dolor sit amet.",
            "--words",
        ),
        generator_info(
            "paragraph",
            "text",
            "Paragraph",
            "Lorem ipsum dolor sit amet...",
            "--words (sentences)",
        ),
        generator_info("slug", "text", "URL-friendly slug", "lorem-ipsum-dolor", ""),
        generator_info(
            "alphanumeric",
            "text",
            "Random alphanumeric string",
            "a1b2c3d4e5",
            "--length",
        ),
        // Identifiers
        generator_info(
            "uuid",
            "identifiers",
            "UUID v4",
            "550e8400-e29b-41d4-a716-446655440000",
            "",
        ),
        generator_info(
            "token",
            "identifiers",
            "32-char token",
            "a1b2c3d4e5f6g7h8i9j0k1l2m3n4o5p6",
            "",
        ),
        generator_info(
            "numeric_id",
            "identifiers",
            "Numeric ID (10-13 digits)",
            "1234567890123",
            "",
        ),
        generator_info(
            "short_hash",
            "identifiers",
            "Short hash (git-style)",
            "a1b2c3d",
            "",
        ),
        generator_info(
            "sha256",
            "identifiers",
            "SHA-256 hash",
            "3f78c4d0f5e6a7b8...",
            "",
        ),
        generator_info("md5", "identifiers", "MD5 hash", "d41d8cd98f00b204...", ""),
        generator_info(
            "base64",
            "identifiers",
            "Base64 string",
            "SGVsbG8gV29ybGQ=",
            "",
        ),
        generator_info(
            "jwt",
            "identifiers",
            "JSON Web Token that decodes",
            "eyJhbGciOi...",
            "",
        ),
        generator_info("isbn", "identifiers", "ISBN-10", "0-306-40615-2", ""),
        generator_info("isbn13", "identifiers", "ISBN-13", "978-0-123-45678-6", ""),
        generator_info(
            "etag",
            "identifiers",
            "Opaque part of an HTTP ETag",
            "3f2a9c1be07d4456",
            "",
        ),
        // Web
        generator_info("boolean", "web", "Random boolean", "true", ""),
        generator_info(
            "filename",
            "web",
            "Filename with extension",
            "document.pdf",
            "",
        ),
        generator_info(
            "file_size",
            "web",
            "File size in bytes",
            "1048576",
            "--min, --max",
        ),
        generator_info("mime_type", "web", "MIME type", "application/json", ""),
        generator_info("file_extension", "web", "File extension", "pdf", ""),
        generator_info("version", "web", "Semantic version", "1.2.3", ""),
        generator_info("semver", "web", "Semantic version", "1.2.3", ""),
        generator_info("hex_color", "web", "Hex color", "#FF5722", ""),
        generator_info("rgb_color", "web", "RGB color", "rgb(255, 87, 34)", ""),
        generator_info("locale", "web", "Locale code", "en-US", ""),
        generator_info("timezone", "web", "Timezone name", "America/New_York", ""),
        generator_info("number", "web", "Random integer", "42", "--min, --max"),
        generator_info("float", "web", "Random float", "3.14159", "--min, --max"),
        generator_info("digit", "web", "Single digit (0-9)", "7", ""),
        // Composite types
        generator_info(
            "user",
            "composite",
            "User object (name, email, id)",
            "{name, email, id, created_at}",
            "",
        ),
        generator_info(
            "address",
            "composite",
            "Address object",
            "{street, city, state, zip, country}",
            "",
        ),
    ]
}

#[cfg(feature = "fake-media")]
fn image_generators() -> Vec<GeneratorInfo> {
    vec![
        generator_info(
            "placeholder",
            "image",
            "Size label on a flat panel",
            "300x200 grey PNG",
            "width, height, text, bg_color, text_color",
        ),
        generator_info(
            "avatar",
            "image",
            "Initials on a coloured disc",
            "JS on teal",
            "initials, size, bg_color, text_color",
        ),
        generator_info(
            "gradient",
            "image",
            "Two-stop linear gradient",
            "red to blue",
            "width, height, start, end, direction",
        ),
        generator_info(
            "mesh",
            "image",
            "Four-corner gradient mesh",
            "four random corners",
            "width, height",
        ),
        generator_info(
            "checkerboard",
            "image",
            "Alternating squares",
            "black and white",
            "width, height, bg_color, text_color",
        ),
        generator_info(
            "noise",
            "image",
            "Per-pixel noise",
            "grey or coloured static",
            "width, height, colored",
        ),
        generator_info(
            "stripes",
            "image",
            "Banded stripes",
            "black on white",
            "width, height, direction",
        ),
        generator_info(
            "text",
            "image",
            "Centred text on a panel",
            "centred sample text",
            "text, width, height, bg_color",
        ),
        generator_info(
            "solid",
            "image",
            "One flat colour",
            "a single fill",
            "width, height, bg_color",
        ),
        generator_info(
            "plasma",
            "image",
            "Smooth multi-frequency colour field",
            "photo-like colour",
            "width, height, octaves, color",
        ),
        generator_info(
            "photo",
            "image",
            "Landscape: sky, sun and layered hills",
            "a stand-in photograph",
            "width, height",
        ),
        generator_info(
            "scan",
            "image",
            "A scanned page: ruled text, speckle, vignette",
            "looks like a scan",
            "width, height, cells",
        ),
        generator_info(
            "chart",
            "image",
            "Bar, line or area chart",
            "six bars on a grid",
            "width, height, kind, points",
        ),
        generator_info(
            "qr",
            "image",
            "QR code that scans, of a text or an example URL",
            "https://harbor.example.com",
            "size, cells, text",
        ),
        generator_info(
            "barcode",
            "image",
            "Code 128 label that scans, of a text or a number",
            "12 digits",
            "width, height, points, text",
        ),
        generator_info(
            "identicon",
            "image",
            "Symmetric block avatar from a seed",
            "stable per seed",
            "id-seed, size, cells",
        ),
        generator_info(
            "screenshot",
            "image",
            "Window chrome, sidebar and cards",
            "light or dark",
            "width, height, dark",
        ),
        generator_info(
            "heatmap",
            "image",
            "Cell grid over a blue-to-red ramp",
            "16 by 10 cells",
            "width, height, cells, rows",
        ),
        generator_info(
            "waveform",
            "image",
            "Mirrored audio envelope",
            "speech-shaped",
            "width, height, color",
        ),
        generator_info(
            "map",
            "image",
            "Abstract streets, blocks and a river",
            "road network",
            "width, height",
        ),
        generator_info(
            "blueprint",
            "image",
            "Technical drawing on grid paper",
            "dimensioned rectangle",
            "width, height",
        ),
    ]
}

/// The PDF presets, read directly off `PdfPreset::ALL` so new presets appear automatically.
#[cfg(feature = "fake-media")]
pub fn pdf_preset_generators() -> Vec<GeneratorInfo> {
    crate::fake_data::document::PdfPreset::ALL
        .iter()
        .map(|preset| {
            generator_info(
                preset.name(),
                "pdf",
                preset.description(),
                "a composed PDF, base64",
                "pages, title, page-size, orientation, font, accent, watermark",
            )
        })
        .collect()
}

fn generator_info(
    name: &str,
    category: &str,
    description: &str,
    example: &str,
    params: &str,
) -> GeneratorInfo {
    GeneratorInfo {
        name: name.into(),
        category: category.into(),
        description: description.into(),
        example: example.into(),
        params: params.into(),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn every_non_media_catalogue_entry_generates_a_value() {
        let all = list_generators(None, None);
        assert!(
            all.len() >= 70,
            "expected full catalogue, got {}",
            all.len()
        );

        for entry in &all {
            if matches!(entry.category.as_str(), "image" | "pdf") {
                continue;
            }
            let generated = generate_single(&entry.name, None, None, None, None);
            assert!(
                generated.is_ok(),
                "catalogue entry '{}' (category '{}') failed to generate: {:?}",
                entry.name,
                entry.category,
                generated.err()
            );
        }
    }

    #[cfg(feature = "fake-media")]
    #[test]
    fn media_catalogue_includes_all_21_images_and_all_pdf_presets() {
        let images = list_generators(Some("image"), None);
        assert_eq!(images.len(), crate::services::fake_image::IMAGE_TYPES.len());
        for (name, _) in crate::services::fake_image::IMAGE_TYPES {
            assert!(
                images.iter().any(|g| g.name == name),
                "missing image generator '{name}' from catalogue"
            );
        }

        let pdfs = list_generators(Some("pdf"), None);
        assert_eq!(pdfs.len(), crate::fake_data::document::PdfPreset::ALL.len());
        for preset in crate::fake_data::document::PdfPreset::ALL {
            assert!(
                pdfs.iter().any(|g| g.name == preset.name()),
                "missing pdf preset '{}' from catalogue",
                preset.name()
            );
        }
    }
}
