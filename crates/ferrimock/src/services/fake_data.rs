//! Fake data generation service and single-source-of-truth generator catalogue.

use crate::template::fake_data::{Args, Generator};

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
    /// Any other argument of the generator, as a template gives it
    pub args: Args,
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

impl FakeDataInput {
    fn arguments(&self) -> Args {
        let mut args = self.args.clone();
        let mut given = |key: &str, value: Option<serde_json::Value>| {
            if let Some(value) = value {
                args.insert(key.to_owned(), value);
            }
        };
        let number = |value: Option<f64>| {
            // A whole number is one, also for a generator of whole numbers.
            #[allow(clippy::cast_possible_truncation)]
            value.map(|value| match value {
                value if value.fract() == 0.0 && value.abs() < 9e15 => (value as i64).into(),
                value => value.into(),
            })
        };
        given("min", number(self.min));
        given("max", number(self.max));
        for name in ["count", "word_count", "sentence_count"] {
            given(name, self.words.map(serde_json::Value::from));
        }
        given("length", self.length.map(serde_json::Value::from));
        args
    }
}

/// Generate fake data values as text.
///
/// # Errors
///
/// When there is no such generator, or its arguments are not ones it takes.
#[allow(clippy::needless_pass_by_value)] // owned input is the service API boundary
pub fn generate(input: FakeDataInput) -> Result<Vec<String>, crate::FerrimockError> {
    Ok(generate_values(&input)?.iter().map(shown).collect())
}

/// Generate fake data values as the JSON a template has of them.
///
/// # Errors
///
/// When there is no such generator, or its arguments are not ones it takes.
pub fn generate_values(
    input: &FakeDataInput,
) -> Result<Vec<serde_json::Value>, crate::FerrimockError> {
    let generator = find(&input.generator)
        .ok_or_else(|| crate::mp_err!("Unknown generator: {}", input.generator))?;
    let args = input.arguments();
    (0..input.count.max(1)).map(|_| generator(&args)).collect()
}

/// Generate a single fake data value.
///
/// # Errors
///
/// As [`generate`].
pub fn generate_single(
    generator: &str,
    min: Option<f64>,
    max: Option<f64>,
    words: Option<usize>,
    length: Option<usize>,
) -> Result<String, crate::FerrimockError> {
    let values = generate(FakeDataInput {
        generator: generator.to_owned(),
        count: 1,
        min,
        max,
        words,
        length,
        args: Args::default(),
    })?;
    Ok(values.into_iter().next().unwrap_or_default())
}

/// The generator of that name, in any of the spellings it is known by.
#[must_use]
pub fn find(name: &str) -> Option<Generator> {
    let lower = name.to_ascii_lowercase();
    let name = lower.strip_prefix("fake_").unwrap_or(&lower);
    let registry = crate::template::fake_data::registry();
    let named = |name: &str| {
        let full = format!("fake_{name}");
        registry.get(full.as_str()).or_else(|| registry.get(name))
    };
    named(name)
        .or_else(|| named(normalize_generator(name)))
        .copied()
}

/// A value as text: a record as JSON, a price with its cents.
#[must_use]
pub fn shown(value: &serde_json::Value) -> String {
    match value {
        serde_json::Value::String(text) => text.clone(),
        serde_json::Value::Object(_) | serde_json::Value::Array(_) => {
            serde_json::to_string_pretty(value).unwrap_or_default()
        }
        other => other.to_string(),
    }
}

/// Normalize alternate generator spellings (no-underscore, abbreviations) to the
/// canonical name handled by [`generate_single`]. Keeps a single generator table.
fn normalize_generator(generator: &str) -> &str {
    match generator {
        "full_name" => "name",
        "phone_number" => "phone",
        "company_name" => "company",
        "domain_name" => "domain",
        "ip" => "ipv4",
        "mac" | "macaddress" => "mac_address",
        "lat" => "latitude",
        "lng" | "lon" => "longitude",
        "bool" => "boolean",
        "integer" | "int" => "number",
        "decimal" | "double" => "float",
        "swift" => "bic",
        "uuidv7" => "uuid_v7",
        "birthday" | "date_of_birth" => "birthdate",
        "regex" => "pattern",
        "firstname" => "first_name",
        "lastname" => "last_name",
        "freeemail" => "free_email",
        "cellphone" | "mobile" => "cell_phone",
        "companysuffix" => "company_suffix",
        "jobtitle" | "job" => "job_title",
        "jobfield" => "job_field",
        "jobposition" | "position" => "job_position",
        "jobseniority" | "seniority" => "job_seniority",
        "useragent" | "ua" => "user_agent",
        "creditcard" | "cc" => "credit_card",
        "currencycode" => "currency_code",
        "currencyname" => "currency_name",
        "currencysymbol" => "currency_symbol",
        "isodate" => "iso_date",
        "unixtimestamp" => "unix_timestamp",
        "relativetime" => "relative_time",
        "streetaddress" => "street_address",
        "stateabbr" => "state_abbr",
        "zipcode" => "zip",
        "postalcode" => "postal_code",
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
        "datetime" | "date_time" => "date",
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
        generator_info(
            "array",
            "composite",
            "List of what another generator makes",
            "[...]",
            "type, count, unique",
        ),
        generator_info(
            "api_endpoint",
            "web",
            "Path of an endpoint",
            "/api/v2/tasks/6737",
            "",
        ),
        generator_info(
            "api_url",
            "internet",
            "URL of an endpoint",
            "https://api.example.com/v2/documents/6737",
            "",
        ),
        generator_info("api_version", "web", "Version of an API", "v5.1.9", ""),
        generator_info(
            "building_number",
            "location",
            "Number of a house",
            "1548",
            "",
        ),
        generator_info(
            "download_url",
            "internet",
            "Long URL of a download",
            "https://dl.example.com/d/1/...",
            "",
        ),
        generator_info(
            "file_download_url",
            "internet",
            "URL of a file",
            "https://cdn.example.com/files/...",
            "",
        ),
        generator_info(
            "hex",
            "identifiers",
            "Hexadecimal digits",
            "3f2a9c1b",
            "length, upper",
        ),
        generator_info(
            "iso_date_offset",
            "datetime",
            "Day so far from today",
            "2026-03-17",
            "days",
        ),
        generator_info(
            "now_plus",
            "datetime",
            "The moment, and so much later",
            "2026-03-17T09:41:22Z",
            "days, hours, minutes, seconds",
        ),
        generator_info(
            "now_minus",
            "datetime",
            "The moment, and so much earlier",
            "2026-03-17T09:41:22Z",
            "days, hours, minutes, seconds",
        ),
        generator_info(
            "pagination_url",
            "internet",
            "URL of a page",
            "https://api.example.com/v1/items?page=35&limit=31",
            "",
        ),
        generator_info(
            "pagination_url_offset",
            "internet",
            "URL of a page by its offset",
            "https://api.example.com/v1/items?offset=40&limit=20",
            "",
        ),
        generator_info("postal_code", "location", "Postal code", "90210", "locale"),
        generator_info(
            "resource_path",
            "web",
            "Path of a resource",
            "/posts/1586",
            "",
        ),
        generator_info(
            "search_url",
            "internet",
            "URL of a search",
            "https://api.example.com/v1/search?q=harbor",
            "",
        ),
        generator_info(
            "secondary_address",
            "location",
            "Second line of an address",
            "Apt. 42",
            "",
        ),
        generator_info(
            "semver_prerelease",
            "web",
            "Version of a prerelease",
            "1.5.29-rc.8",
            "",
        ),
        generator_info(
            "sha1",
            "identifiers",
            "SHA-1 hash",
            "2fd4e1c67a2d28fced849ee1bb76e7391b93eb12",
            "",
        ),
        generator_info(
            "status_message",
            "web",
            "Message of a status",
            "Unauthorized",
            "",
        ),
        generator_info(
            "timestamp",
            "datetime",
            "Moment, as RFC 3339 has it",
            "2026-03-17T09:41:22Z",
            "format",
        ),
        generator_info(
            "user_agent_modern",
            "internet",
            "User agent of a browser of today",
            "Mozilla/5.0 ...",
            "",
        ),
        generator_info(
            "webhook_url",
            "internet",
            "URL of a webhook",
            "https://webhooks.example.com/callbacks/user.created",
            "",
        ),
        generator_info(
            "person",
            "composite",
            "Somebody: name, email, username, phone and birthdate that agree",
            "{ name, email, username, ... }",
            "locale",
        ),
        generator_info(
            "order",
            "composite",
            "Order with lines, tax and a total that adds up",
            "{ number, items, total, ... }",
            "items",
        ),
        generator_info(
            "product",
            "composite",
            "Product with a price and stock",
            "{ sku, name, price, ... }",
            "",
        ),
        generator_info(
            "transaction",
            "composite",
            "Payment, refund or transfer",
            "{ type, status, amount, ... }",
            "",
        ),
        generator_info(
            "product_name",
            "company",
            "Name of a product",
            "Compact Oak Lamp",
            "",
        ),
        generator_info("sku", "identifiers", "Stock number", "KTR-48213", ""),
        generator_info(
            "iban",
            "finance",
            "IBAN with right check digits",
            "DE75512108001245126199",
            "country, locale",
        ),
        generator_info("bic", "finance", "BIC of a bank", "KRTZDEFF", ""),
        generator_info(
            "card_expiry",
            "finance",
            "Month and year a card ends with",
            "09/29",
            "",
        ),
        generator_info(
            "cvv",
            "finance",
            "Three digits on the back of a card",
            "417",
            "",
        ),
        generator_info(
            "ulid",
            "identifiers",
            "ULID, which sorts by time",
            "01JG2M4W8Z7Q3R5T6V8X9Y0ABC",
            "",
        ),
        generator_info(
            "uuid_v7",
            "identifiers",
            "UUID of version 7, which sorts by time",
            "01941a2e-7c3b-7d1f-9a4e-2b6c8d0e1f3a",
            "",
        ),
        generator_info(
            "nanoid",
            "identifiers",
            "Nano ID",
            "V1StGXR8_Z5jdHi6B-myT",
            "length",
        ),
        generator_info(
            "ean13",
            "identifiers",
            "Number of a product's barcode, with its check digit",
            "4006381333931",
            "",
        ),
        generator_info(
            "birthdate",
            "datetime",
            "Day somebody was born",
            "1987-05-23",
            "min_age, max_age",
        ),
        generator_info(
            "date_between",
            "datetime",
            "Day from one to another",
            "2026-03-17",
            "start, end",
        ),
        generator_info(
            "pattern",
            "text",
            "Text that a regular expression matches",
            "KTR-4821",
            "pattern",
        ),
        generator_info(
            "csv",
            "text",
            "Table as CSV, a generator for each column",
            "id,name,email",
            "columns, rows",
        ),
        generator_info(
            "xml",
            "text",
            "Table as XML",
            "<items><item>...",
            "columns, rows, root, item",
        ),
        generator_info(
            "html",
            "text",
            "Article in HTML",
            "<h1>...</h1>",
            "paragraphs",
        ),
        generator_info(
            "markdown",
            "text",
            "Article in Markdown",
            "# ...",
            "paragraphs",
        ),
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
