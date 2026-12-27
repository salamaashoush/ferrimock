//! Direct fake data generators — mirrors everything registered in the Tera template system.
//!
//! ```ts
//! import { fake } from 'ferrimock'
//! fake.name()     // "John Doe"
//! fake.email()    // "john@example.com"
//! fake.uuid()     // "550e8400-..."
//! ```

use napi::bindgen_prelude::*;
use napi_derive::napi;

// ===== Identity =====
#[napi(namespace = "fake")]
pub fn name() -> String {
    ferrimock::fake_data::fake_name()
}
#[napi(namespace = "fake")]
pub fn first_name() -> String {
    ferrimock::fake_data::fake_first_name()
}
#[napi(namespace = "fake")]
pub fn last_name() -> String {
    ferrimock::fake_data::fake_last_name()
}
#[napi(namespace = "fake")]
pub fn username() -> String {
    ferrimock::fake_data::fake_username()
}
#[napi(namespace = "fake")]
pub fn password() -> String {
    ferrimock::fake_data::fake_password()
}
#[napi(namespace = "fake")]
pub fn title() -> String {
    ferrimock::fake_data::fake_title()
}
#[napi(namespace = "fake")]
pub fn suffix() -> String {
    ferrimock::fake_data::fake_suffix()
}

// ===== Contact =====
#[napi(namespace = "fake")]
pub fn email() -> String {
    ferrimock::fake_data::fake_email()
}
#[napi(namespace = "fake")]
pub fn free_email() -> String {
    ferrimock::fake_data::fake_free_email()
}
#[napi(namespace = "fake")]
pub fn phone() -> String {
    ferrimock::fake_data::fake_phone()
}
#[napi(namespace = "fake")]
pub fn cell_phone() -> String {
    ferrimock::fake_data::fake_cell_phone()
}

// ===== Location =====
#[napi(namespace = "fake")]
pub fn street() -> String {
    ferrimock::fake_data::fake_street()
}
#[napi(namespace = "fake")]
pub fn street_address() -> String {
    ferrimock::fake_data::fake_street_address()
}
#[napi(namespace = "fake")]
pub fn city() -> String {
    ferrimock::fake_data::fake_city()
}
#[napi(namespace = "fake")]
pub fn state() -> String {
    ferrimock::fake_data::fake_state()
}
#[napi(namespace = "fake")]
pub fn state_abbr() -> String {
    ferrimock::fake_data::fake_state_abbr()
}
#[napi(namespace = "fake")]
pub fn zip() -> String {
    ferrimock::fake_data::fake_zip()
}
#[napi(namespace = "fake")]
pub fn postal_code() -> String {
    ferrimock::fake_data::fake_postal_code()
}
#[napi(namespace = "fake")]
pub fn country() -> String {
    ferrimock::fake_data::fake_country()
}
#[napi(namespace = "fake")]
pub fn country_code() -> String {
    ferrimock::fake_data::fake_country_code()
}
#[napi(namespace = "fake")]
pub fn latitude() -> String {
    ferrimock::fake_data::fake_latitude()
}
#[napi(namespace = "fake")]
pub fn longitude() -> String {
    ferrimock::fake_data::fake_longitude()
}
#[napi(namespace = "fake")]
pub fn building_number() -> String {
    ferrimock::fake_data::fake_building_number()
}
#[napi(namespace = "fake")]
pub fn secondary_address() -> String {
    ferrimock::fake_data::fake_secondary_address()
}

// ===== Company =====
#[napi(namespace = "fake")]
pub fn company() -> String {
    ferrimock::fake_data::fake_company()
}
#[napi(namespace = "fake")]
pub fn company_suffix() -> String {
    ferrimock::fake_data::fake_company_suffix()
}
#[napi(namespace = "fake")]
pub fn job_title() -> String {
    ferrimock::fake_data::fake_job_title()
}
#[napi(namespace = "fake")]
pub fn industry() -> String {
    ferrimock::fake_data::fake_industry()
}
#[napi(namespace = "fake")]
pub fn job_field() -> String {
    ferrimock::fake_data::fake_job_field()
}
#[napi(namespace = "fake")]
pub fn job_position() -> String {
    ferrimock::fake_data::fake_job_position()
}
#[napi(namespace = "fake")]
pub fn job_seniority() -> String {
    ferrimock::fake_data::fake_job_seniority()
}

// ===== Internet =====
#[napi(namespace = "fake")]
pub fn url() -> String {
    ferrimock::fake_data::fake_url()
}
#[napi(namespace = "fake")]
pub fn domain() -> String {
    ferrimock::fake_data::fake_domain()
}
#[napi(namespace = "fake")]
pub fn ipv4() -> String {
    ferrimock::fake_data::fake_ipv4()
}
#[napi(namespace = "fake")]
pub fn ipv6() -> String {
    ferrimock::fake_data::fake_ipv6()
}
#[napi(namespace = "fake")]
pub fn mac_address() -> String {
    ferrimock::fake_data::fake_mac_address()
}
#[napi(namespace = "fake")]
pub fn user_agent() -> String {
    ferrimock::fake_data::fake_user_agent()
}
#[napi(namespace = "fake")]
pub fn user_agent_modern() -> String {
    ferrimock::fake_data::fake_user_agent_modern()
}
#[napi(namespace = "fake")]
pub fn hex_color() -> String {
    ferrimock::fake_data::fake_hex_color()
}
#[napi(namespace = "fake")]
pub fn rgb_color() -> String {
    ferrimock::fake_data::fake_rgb_color()
}
#[napi(namespace = "fake")]
pub fn color() -> String {
    ferrimock::fake_data::fake_color()
}
#[napi(namespace = "fake")]
pub fn pagination_url() -> String {
    ferrimock::fake_data::fake_pagination_url()
}
#[napi(namespace = "fake")]
pub fn pagination_url_offset() -> String {
    ferrimock::fake_data::fake_pagination_url_offset()
}
#[napi(namespace = "fake")]
pub fn search_url() -> String {
    ferrimock::fake_data::fake_search_url()
}
#[napi(namespace = "fake")]
pub fn file_download_url() -> String {
    ferrimock::fake_data::fake_file_download_url()
}
#[napi(namespace = "fake")]
pub fn api_url() -> String {
    ferrimock::fake_data::fake_api_url()
}
#[napi(namespace = "fake")]
pub fn webhook_url() -> String {
    ferrimock::fake_data::fake_webhook_url()
}
#[napi(namespace = "fake")]
pub fn api_endpoint() -> String {
    ferrimock::fake_data::fake_api_endpoint()
}
#[napi(namespace = "fake")]
pub fn resource_path() -> String {
    ferrimock::fake_data::fake_resource_path()
}

// ===== Finance =====
#[napi(namespace = "fake")]
pub fn credit_card() -> String {
    ferrimock::fake_data::fake_credit_card()
}
#[napi(namespace = "fake")]
pub fn currency_code() -> String {
    ferrimock::fake_data::fake_currency_code()
}
#[napi(namespace = "fake")]
pub fn currency_name() -> String {
    ferrimock::fake_data::fake_currency_name()
}
#[napi(namespace = "fake")]
pub fn currency_symbol() -> String {
    ferrimock::fake_data::fake_currency_symbol()
}
#[napi(namespace = "fake")]
pub fn amount() -> String {
    ferrimock::fake_data::fake_amount()
}
#[napi(namespace = "fake")]
pub fn price(min: Option<f64>, max: Option<f64>) -> f64 {
    let (min, max) = ferrimock::fake_data::range::between(min, max, (1.0, 9999.99));
    ferrimock::fake_data::fake_price(min, max)
}

// ===== Identifiers =====
#[napi(namespace = "fake")]
pub fn uuid() -> String {
    ferrimock::fake_data::fake_uuid()
}
#[napi(namespace = "fake")]
pub fn token() -> String {
    ferrimock::fake_data::fake_token()
}
#[napi(namespace = "fake")]
pub fn etag() -> String {
    ferrimock::fake_data::fake_etag()
}
#[napi(namespace = "fake")]
pub fn numeric_id() -> String {
    ferrimock::fake_data::fake_numeric_id()
}
#[napi(namespace = "fake")]
pub fn short_hash() -> String {
    ferrimock::fake_data::fake_short_hash()
}
#[napi(namespace = "fake")]
pub fn sha256() -> String {
    ferrimock::fake_data::fake_sha256()
}
#[napi(namespace = "fake")]
pub fn md5() -> String {
    ferrimock::fake_data::fake_md5()
}
#[napi(namespace = "fake")]
pub fn base64_data() -> String {
    ferrimock::fake_data::fake_base64()
}
#[napi(namespace = "fake")]
pub fn jwt() -> String {
    ferrimock::fake_data::fake_jwt()
}
#[napi(namespace = "fake")]
pub fn isbn() -> String {
    ferrimock::fake_data::fake_isbn()
}
#[napi(namespace = "fake")]
pub fn isbn13() -> String {
    ferrimock::fake_data::fake_isbn13()
}

// ===== DateTime =====
#[napi(namespace = "fake")]
pub fn date() -> String {
    ferrimock::fake_data::fake_date()
}
#[napi(namespace = "fake")]
pub fn time() -> String {
    ferrimock::fake_data::fake_time()
}
#[napi(namespace = "fake")]
pub fn iso_date() -> String {
    ferrimock::fake_data::fake_iso_date()
}
#[napi(namespace = "fake")]
pub fn unix_timestamp() -> i64 {
    ferrimock::fake_data::fake_unix_timestamp()
}
#[napi(namespace = "fake")]
pub fn relative_time() -> String {
    ferrimock::fake_data::fake_relative_time()
}

// ===== Text =====
#[napi(namespace = "fake")]
pub fn word() -> String {
    ferrimock::fake_data::fake_word()
}
#[napi(namespace = "fake")]
pub fn words(count: Option<u32>) -> String {
    ferrimock::fake_data::fake_words(count.unwrap_or(5) as usize)
}
#[napi(namespace = "fake")]
pub fn sentence(word_count: Option<u32>) -> String {
    ferrimock::fake_data::fake_sentence(word_count.unwrap_or(5) as usize)
}
#[napi(namespace = "fake")]
pub fn paragraph(sentence_count: Option<u32>) -> String {
    ferrimock::fake_data::fake_paragraph(sentence_count.unwrap_or(3) as usize)
}
#[napi(namespace = "fake")]
pub fn slug() -> String {
    ferrimock::fake_data::fake_slug()
}
#[napi(namespace = "fake")]
pub fn alphanumeric(length: Option<u32>) -> String {
    ferrimock::fake_data::fake_alphanumeric(length.unwrap_or(10) as usize)
}

// ===== Web =====
#[napi(namespace = "fake")]
pub fn boolean() -> bool {
    ferrimock::fake_data::fake_boolean()
}
#[napi(namespace = "fake")]
pub fn filename() -> String {
    ferrimock::fake_data::fake_filename()
}
#[napi(namespace = "fake")]
pub fn download_url() -> String {
    ferrimock::fake_data::fake_download_url()
}
#[napi(namespace = "fake")]
pub fn mime_type() -> String {
    ferrimock::fake_data::fake_mime_type()
}
#[napi(namespace = "fake")]
pub fn file_extension() -> String {
    ferrimock::fake_data::fake_file_extension()
}
#[napi(namespace = "fake")]
pub fn status_message() -> String {
    ferrimock::fake_data::fake_status_message()
}
#[napi(namespace = "fake")]
pub fn api_version() -> String {
    ferrimock::fake_data::fake_api_version()
}
#[napi(namespace = "fake")]
pub fn version() -> String {
    ferrimock::fake_data::fake_version()
}
#[napi(namespace = "fake")]
pub fn locale() -> String {
    ferrimock::fake_data::fake_locale()
}
#[napi(namespace = "fake")]
pub fn timezone() -> String {
    ferrimock::fake_data::fake_timezone()
}
#[napi(namespace = "fake")]
pub fn semver() -> String {
    ferrimock::fake_data::fake_semver()
}
#[napi(namespace = "fake")]
pub fn semver_prerelease() -> String {
    ferrimock::fake_data::fake_semver_prerelease()
}
#[napi(namespace = "fake")]
pub fn digit() -> i64 {
    ferrimock::fake_data::fake_digit()
}
#[napi(namespace = "fake")]
pub fn number(min: Option<i64>, max: Option<i64>) -> i64 {
    let (min, max) = ferrimock::fake_data::range::between_whole(min, max, (1, 1000));
    ferrimock::fake_data::fake_number(min, max)
}
#[napi(namespace = "fake")]
pub fn float(min: Option<f64>, max: Option<f64>) -> f64 {
    let (min, max) = ferrimock::fake_data::range::between(min, max, (0.0, 1.0));
    ferrimock::fake_data::fake_float(min, max)
}
#[napi(namespace = "fake")]
pub fn file_size(min: Option<i64>, max: Option<i64>) -> i64 {
    let (min, max) = ferrimock::fake_data::range::between_whole(min, max, (1024, 1_048_576));
    ferrimock::fake_data::fake_file_size(min, max)
}

// ===== Any generator =====
type Args = std::collections::HashMap<String, serde_json::Value>;

fn made(name: &str, args: Args) -> Result<serde_json::Value> {
    let generator = ferrimock::services::fake_data::find(name)
        .ok_or_else(|| Error::from_reason(format!("there is no generator `{name}`")))?;
    generator(&args).map_err(|error| Error::from_reason(error.to_string()))
}

fn text(name: &str, args: Args) -> Result<String> {
    made(name, args).map(|value| ferrimock::services::fake_data::shown(&value))
}

/// The arguments that were given.
fn given<const N: usize>(all: [(&str, Option<serde_json::Value>); N]) -> Args {
    all.into_iter()
        .filter_map(|(name, value)| Some((name.to_owned(), value?)))
        .collect()
}

/// What the generator of that name makes, with the arguments it takes in a template:
/// `fake.generate('name', { locale: 'de-DE' })`. `services.listGenerators()` has them all.
#[napi(
    namespace = "fake",
    ts_args_type = "name: string, args?: Record<string, unknown>"
)]
pub fn generate(name: String, args: Option<Args>) -> Result<serde_json::Value> {
    made(&name, args.unwrap_or_default())
}

// ===== Records, money, identifiers and formats =====
/// Somebody whose name, email and username agree.
#[napi(namespace = "fake")]
pub fn person(locale: Option<String>) -> Result<serde_json::Value> {
    made("person", given([("locale", locale.map(Into::into))]))
}
/// An address whose parts belong together.
#[napi(namespace = "fake")]
pub fn address(locale: Option<String>) -> Result<serde_json::Value> {
    made("address", given([("locale", locale.map(Into::into))]))
}
/// An order whose lines, tax and shipping make its total.
#[napi(namespace = "fake")]
pub fn order(items: Option<u32>) -> Result<serde_json::Value> {
    made("order", given([("items", items.map(Into::into))]))
}
#[napi(namespace = "fake")]
pub fn product() -> Result<serde_json::Value> {
    made("product", Args::new())
}
#[napi(namespace = "fake")]
pub fn transaction() -> Result<serde_json::Value> {
    made("transaction", Args::new())
}
#[napi(namespace = "fake")]
pub fn product_name() -> Result<String> {
    text("product_name", Args::new())
}
#[napi(namespace = "fake")]
pub fn sku() -> Result<String> {
    text("sku", Args::new())
}
/// An IBAN with right check digits.
#[napi(namespace = "fake")]
pub fn iban(country: Option<String>) -> Result<String> {
    text("iban", given([("country", country.map(Into::into))]))
}
#[napi(namespace = "fake")]
pub fn bic() -> Result<String> {
    text("bic", Args::new())
}
#[napi(namespace = "fake")]
pub fn card_expiry() -> Result<String> {
    text("card_expiry", Args::new())
}
#[napi(namespace = "fake")]
pub fn cvv() -> Result<String> {
    text("cvv", Args::new())
}
#[napi(namespace = "fake")]
pub fn ulid() -> Result<String> {
    text("ulid", Args::new())
}
#[napi(namespace = "fake")]
pub fn uuid_v7() -> Result<String> {
    text("uuid_v7", Args::new())
}
#[napi(namespace = "fake")]
pub fn nanoid(length: Option<u32>) -> Result<String> {
    text("nanoid", given([("length", length.map(Into::into))]))
}
#[napi(namespace = "fake")]
pub fn ean13() -> Result<String> {
    text("ean13", Args::new())
}
#[napi(namespace = "fake")]
pub fn birthdate(min_age: Option<u32>, max_age: Option<u32>) -> Result<String> {
    text(
        "birthdate",
        given([
            ("min_age", min_age.map(Into::into)),
            ("max_age", max_age.map(Into::into)),
        ]),
    )
}
/// Text that a regular expression matches.
#[napi(namespace = "fake")]
pub fn pattern(pattern: Option<String>) -> Result<String> {
    text("pattern", given([("pattern", pattern.map(Into::into))]))
}
/// A table with a generator for each column, such as `id,name,price`.
#[napi(namespace = "fake")]
pub fn csv(columns: Option<String>, rows: Option<u32>) -> Result<String> {
    text(
        "csv",
        given([
            ("columns", columns.map(Into::into)),
            ("rows", rows.map(Into::into)),
        ]),
    )
}
/// A table as XML, with a generator for each column.
#[napi(namespace = "fake")]
pub fn xml(columns: Option<String>, rows: Option<u32>) -> Result<String> {
    text(
        "xml",
        given([
            ("columns", columns.map(Into::into)),
            ("rows", rows.map(Into::into)),
        ]),
    )
}
#[napi(namespace = "fake")]
pub fn html(paragraphs: Option<u32>) -> Result<String> {
    text("html", given([("paragraphs", paragraphs.map(Into::into))]))
}
#[napi(namespace = "fake")]
pub fn markdown(paragraphs: Option<u32>) -> Result<String> {
    text(
        "markdown",
        given([("paragraphs", paragraphs.map(Into::into))]),
    )
}
/// A day from the first to the last of them, each as `2024-03-17`.
#[napi(namespace = "fake")]
pub fn date_between(start: String, end: String) -> Result<String> {
    text(
        "date_between",
        given([("start", Some(start.into())), ("end", Some(end.into()))]),
    )
}

// ===== Determinism =====

/// Seed every generator so a run reproduces byte-for-byte. `null` restores
/// entropy. Each mock draws from its own derived stream, so responses stay
/// stable regardless of how requests from other mocks interleave.
#[napi(namespace = "fake")]
pub fn set_seed(seed: Option<i64>) {
    #[allow(clippy::cast_sign_loss)]
    ferrimock::fake_data::rng::set_global_seed(seed.map(|s| s as u64));
}

/// The active seed, or `null` when generators draw from entropy.
#[napi(namespace = "fake")]
pub fn get_seed() -> Option<i64> {
    #[allow(clippy::cast_possible_wrap)]
    ferrimock::fake_data::rng::global_seed().map(|s| s as i64)
}

/// Restart every derived stream without changing the seed — call between
/// tests so each starts from the same point.
#[napi(namespace = "fake")]
pub fn reset_seed_streams() {
    ferrimock::fake_data::rng::reset_streams();
}
