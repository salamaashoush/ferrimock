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
pub fn name() -> Result<String> {
    text("fake_name", Args::new())
}
#[napi(namespace = "fake")]
pub fn first_name() -> Result<String> {
    text("fake_first_name", Args::new())
}
#[napi(namespace = "fake")]
pub fn last_name() -> Result<String> {
    text("fake_last_name", Args::new())
}
#[napi(namespace = "fake")]
pub fn username() -> Result<String> {
    text("fake_username", Args::new())
}
#[napi(namespace = "fake")]
pub fn password() -> Result<String> {
    text("fake_password", Args::new())
}
#[napi(namespace = "fake")]
pub fn title() -> Result<String> {
    text("fake_title", Args::new())
}
#[napi(namespace = "fake")]
pub fn suffix() -> Result<String> {
    text("fake_suffix", Args::new())
}

// ===== Contact =====
#[napi(namespace = "fake")]
pub fn email() -> Result<String> {
    text("fake_email", Args::new())
}
#[napi(namespace = "fake")]
pub fn free_email() -> Result<String> {
    text("fake_free_email", Args::new())
}
#[napi(namespace = "fake")]
pub fn phone() -> Result<String> {
    text("fake_phone", Args::new())
}
#[napi(namespace = "fake")]
pub fn cell_phone() -> Result<String> {
    text("fake_cell_phone", Args::new())
}

// ===== Location =====
#[napi(namespace = "fake")]
pub fn street() -> Result<String> {
    text("fake_street", Args::new())
}
#[napi(namespace = "fake")]
pub fn street_address() -> Result<String> {
    text("fake_street_address", Args::new())
}
#[napi(namespace = "fake")]
pub fn city() -> Result<String> {
    text("fake_city", Args::new())
}
#[napi(namespace = "fake")]
pub fn state() -> Result<String> {
    text("fake_state", Args::new())
}
#[napi(namespace = "fake")]
pub fn state_abbr() -> Result<String> {
    text("fake_state_abbr", Args::new())
}
#[napi(namespace = "fake")]
pub fn zip() -> Result<String> {
    text("fake_zip", Args::new())
}
#[napi(namespace = "fake")]
pub fn postal_code() -> Result<String> {
    text("fake_postal_code", Args::new())
}
#[napi(namespace = "fake")]
pub fn country() -> Result<String> {
    text("fake_country", Args::new())
}
#[napi(namespace = "fake")]
pub fn country_code() -> Result<String> {
    text("fake_country_code", Args::new())
}
#[napi(namespace = "fake")]
pub fn latitude() -> Result<String> {
    text("fake_latitude", Args::new())
}
#[napi(namespace = "fake")]
pub fn longitude() -> Result<String> {
    text("fake_longitude", Args::new())
}
#[napi(namespace = "fake")]
pub fn building_number() -> Result<String> {
    text("fake_building_number", Args::new())
}
#[napi(namespace = "fake")]
pub fn secondary_address() -> Result<String> {
    text("fake_secondary_address", Args::new())
}

// ===== Company =====
#[napi(namespace = "fake")]
pub fn company() -> Result<String> {
    text("fake_company", Args::new())
}
#[napi(namespace = "fake")]
pub fn company_suffix() -> Result<String> {
    text("fake_company_suffix", Args::new())
}
#[napi(namespace = "fake")]
pub fn job_title() -> Result<String> {
    text("fake_job_title", Args::new())
}
#[napi(namespace = "fake")]
pub fn industry() -> Result<String> {
    text("fake_industry", Args::new())
}
#[napi(namespace = "fake")]
pub fn job_field() -> Result<String> {
    text("fake_job_field", Args::new())
}
#[napi(namespace = "fake")]
pub fn job_position() -> Result<String> {
    text("fake_job_position", Args::new())
}
#[napi(namespace = "fake")]
pub fn job_seniority() -> Result<String> {
    text("fake_job_seniority", Args::new())
}

// ===== Internet =====
#[napi(namespace = "fake")]
pub fn url() -> Result<String> {
    text("fake_url", Args::new())
}
#[napi(namespace = "fake")]
pub fn domain() -> Result<String> {
    text("fake_domain", Args::new())
}
#[napi(namespace = "fake")]
pub fn ipv4() -> Result<String> {
    text("fake_ipv4", Args::new())
}
#[napi(namespace = "fake")]
pub fn ipv6() -> Result<String> {
    text("fake_ipv6", Args::new())
}
#[napi(namespace = "fake")]
pub fn mac_address() -> Result<String> {
    text("fake_mac_address", Args::new())
}
#[napi(namespace = "fake")]
pub fn user_agent() -> Result<String> {
    text("fake_user_agent", Args::new())
}
#[napi(namespace = "fake")]
pub fn user_agent_modern() -> Result<String> {
    text("fake_user_agent_modern", Args::new())
}
#[napi(namespace = "fake")]
pub fn hex_color() -> Result<String> {
    text("fake_hex_color", Args::new())
}
#[napi(namespace = "fake")]
pub fn rgb_color() -> Result<String> {
    text("fake_rgb_color", Args::new())
}
#[napi(namespace = "fake")]
pub fn color() -> Result<String> {
    text("fake_color", Args::new())
}
#[napi(namespace = "fake")]
pub fn pagination_url() -> Result<String> {
    text("fake_pagination_url", Args::new())
}
#[napi(namespace = "fake")]
pub fn pagination_url_offset() -> Result<String> {
    text("fake_pagination_url_offset", Args::new())
}
#[napi(namespace = "fake")]
pub fn search_url() -> Result<String> {
    text("fake_search_url", Args::new())
}
#[napi(namespace = "fake")]
pub fn file_download_url() -> Result<String> {
    text("fake_file_download_url", Args::new())
}
#[napi(namespace = "fake")]
pub fn api_url() -> Result<String> {
    text("fake_api_url", Args::new())
}
#[napi(namespace = "fake")]
pub fn webhook_url() -> Result<String> {
    text("fake_webhook_url", Args::new())
}
#[napi(namespace = "fake")]
pub fn api_endpoint() -> Result<String> {
    text("fake_api_endpoint", Args::new())
}
#[napi(namespace = "fake")]
pub fn resource_path() -> Result<String> {
    text("fake_resource_path", Args::new())
}

// ===== Finance =====
#[napi(namespace = "fake")]
pub fn credit_card() -> Result<String> {
    text("fake_credit_card", Args::new())
}
#[napi(namespace = "fake")]
pub fn currency_code() -> Result<String> {
    text("fake_currency_code", Args::new())
}
#[napi(namespace = "fake")]
pub fn currency_name() -> Result<String> {
    text("fake_currency_name", Args::new())
}
#[napi(namespace = "fake")]
pub fn currency_symbol() -> Result<String> {
    text("fake_currency_symbol", Args::new())
}
#[napi(namespace = "fake")]
pub fn amount() -> Result<String> {
    text("fake_amount", Args::new())
}
#[napi(namespace = "fake")]
pub fn price(min: Option<f64>, max: Option<f64>) -> Result<f64> {
    real(
        "fake_price",
        given([("min", min.map(Into::into)), ("max", max.map(Into::into))]),
    )
}

// ===== Identifiers =====
#[napi(namespace = "fake")]
pub fn uuid() -> Result<String> {
    text("fake_uuid", Args::new())
}
#[napi(namespace = "fake")]
pub fn token() -> Result<String> {
    text("fake_token", Args::new())
}
#[napi(namespace = "fake")]
pub fn etag() -> Result<String> {
    text("fake_etag", Args::new())
}
#[napi(namespace = "fake")]
pub fn numeric_id() -> Result<String> {
    text("fake_numeric_id", Args::new())
}
#[napi(namespace = "fake")]
pub fn short_hash() -> Result<String> {
    text("fake_short_hash", Args::new())
}
#[napi(namespace = "fake")]
pub fn sha256() -> Result<String> {
    text("fake_sha256", Args::new())
}
#[napi(namespace = "fake")]
pub fn md5() -> Result<String> {
    text("fake_md5", Args::new())
}
#[napi(namespace = "fake")]
pub fn base64_data() -> Result<String> {
    text("fake_base64", Args::new())
}
#[napi(namespace = "fake")]
pub fn jwt() -> Result<String> {
    text("fake_jwt", Args::new())
}
#[napi(namespace = "fake")]
pub fn isbn() -> Result<String> {
    text("fake_isbn", Args::new())
}
#[napi(namespace = "fake")]
pub fn isbn13() -> Result<String> {
    text("fake_isbn13", Args::new())
}

// ===== DateTime =====
#[napi(namespace = "fake")]
pub fn date() -> Result<String> {
    text("fake_date", Args::new())
}
#[napi(namespace = "fake")]
pub fn time() -> Result<String> {
    text("fake_time", Args::new())
}
#[napi(namespace = "fake")]
pub fn iso_date() -> Result<String> {
    text("fake_iso_date", Args::new())
}
#[napi(namespace = "fake")]
pub fn unix_timestamp() -> Result<i64> {
    whole("fake_unix_timestamp", Args::new())
}
#[napi(namespace = "fake")]
pub fn relative_time() -> Result<String> {
    text("fake_relative_time", Args::new())
}

// ===== Text =====
#[napi(namespace = "fake")]
pub fn word() -> Result<String> {
    text("fake_word", Args::new())
}
#[napi(namespace = "fake")]
pub fn words(count: Option<u32>) -> Result<String> {
    text("fake_words", given([("count", count.map(Into::into))]))
}
#[napi(namespace = "fake")]
pub fn sentence(word_count: Option<u32>) -> Result<String> {
    text(
        "fake_sentence",
        given([("word_count", word_count.map(Into::into))]),
    )
}
#[napi(namespace = "fake")]
pub fn paragraph(sentence_count: Option<u32>) -> Result<String> {
    text(
        "fake_paragraph",
        given([("sentence_count", sentence_count.map(Into::into))]),
    )
}
#[napi(namespace = "fake")]
pub fn slug() -> Result<String> {
    text("fake_slug", Args::new())
}
#[napi(namespace = "fake")]
pub fn alphanumeric(length: Option<u32>) -> Result<String> {
    text(
        "fake_alphanumeric",
        given([("length", length.map(Into::into))]),
    )
}

// ===== Web =====
#[napi(namespace = "fake")]
pub fn boolean() -> Result<bool> {
    flag("fake_boolean", Args::new())
}
#[napi(namespace = "fake")]
pub fn filename() -> Result<String> {
    text("fake_filename", Args::new())
}
#[napi(namespace = "fake")]
pub fn download_url() -> Result<String> {
    text("fake_download_url", Args::new())
}
#[napi(namespace = "fake")]
pub fn mime_type() -> Result<String> {
    text("fake_mime_type", Args::new())
}
#[napi(namespace = "fake")]
pub fn file_extension() -> Result<String> {
    text("fake_file_extension", Args::new())
}
#[napi(namespace = "fake")]
pub fn status_message() -> Result<String> {
    text("fake_status_message", Args::new())
}
#[napi(namespace = "fake")]
pub fn api_version() -> Result<String> {
    text("fake_api_version", Args::new())
}
#[napi(namespace = "fake")]
pub fn version() -> Result<String> {
    text("fake_version", Args::new())
}
#[napi(namespace = "fake")]
pub fn locale() -> Result<String> {
    text("fake_locale", Args::new())
}
#[napi(namespace = "fake")]
pub fn timezone() -> Result<String> {
    text("fake_timezone", Args::new())
}
#[napi(namespace = "fake")]
pub fn semver() -> Result<String> {
    text("fake_semver", Args::new())
}
#[napi(namespace = "fake")]
pub fn semver_prerelease() -> Result<String> {
    text("fake_semver_prerelease", Args::new())
}
#[napi(namespace = "fake")]
pub fn digit() -> Result<i64> {
    whole("fake_digit", Args::new())
}
#[napi(namespace = "fake")]
pub fn number(min: Option<i64>, max: Option<i64>) -> Result<i64> {
    whole(
        "fake_number",
        given([("min", min.map(Into::into)), ("max", max.map(Into::into))]),
    )
}
#[napi(namespace = "fake")]
pub fn float(min: Option<f64>, max: Option<f64>) -> Result<f64> {
    real(
        "fake_float",
        given([("min", min.map(Into::into)), ("max", max.map(Into::into))]),
    )
}
#[napi(namespace = "fake")]
pub fn file_size(min: Option<i64>, max: Option<i64>) -> Result<i64> {
    whole(
        "fake_file_size",
        given([("min", min.map(Into::into)), ("max", max.map(Into::into))]),
    )
}

// ===== Any generator =====
type Args = std::collections::HashMap<String, serde_json::Value>;

/// What a generator makes that this has a function for, by its name in a template. Its
/// defaults are those of the template, as there is no other place that has them.
fn made(name: &str, args: Args) -> Result<serde_json::Value> {
    let generator = ferrimock::template::fake_data::generator(name)
        .ok_or_else(|| Error::from_reason(format!("there is no generator `{name}`")))?;
    generator(&args).map_err(|error| Error::from_reason(error.to_string()))
}

fn text(name: &str, args: Args) -> Result<String> {
    made(name, args).map(|value| match value {
        serde_json::Value::String(text) => text,
        value => value.to_string(),
    })
}

/// One that makes something else than its function says is named as such, and not
/// answered with a zero.
fn kind<T>(name: &str, value: Option<T>) -> Result<T> {
    value.ok_or_else(|| Error::from_reason(format!("`{name}` made another kind of value")))
}

fn real(name: &str, args: Args) -> Result<f64> {
    kind(name, made(name, args)?.as_f64())
}

fn whole(name: &str, args: Args) -> Result<i64> {
    kind(name, made(name, args)?.as_i64())
}

fn flag(name: &str, args: Args) -> Result<bool> {
    kind(name, made(name, args)?.as_bool())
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
    let generator = ferrimock::services::fake_data::find(&name)
        .ok_or_else(|| Error::from_reason(format!("there is no generator `{name}`")))?;
    generator(&args.unwrap_or_default()).map_err(|error| Error::from_reason(error.to_string()))
}

// ===== Records, money, identifiers and formats =====
/// Somebody whose name, email and username agree.
#[napi(namespace = "fake")]
pub fn person(locale: Option<String>) -> Result<serde_json::Value> {
    made("fake_person", given([("locale", locale.map(Into::into))]))
}
/// An address whose parts belong together.
#[napi(namespace = "fake")]
pub fn address(locale: Option<String>) -> Result<serde_json::Value> {
    made("fake_address", given([("locale", locale.map(Into::into))]))
}
/// An order whose lines, tax and shipping make its total.
#[napi(namespace = "fake")]
pub fn order(items: Option<u32>) -> Result<serde_json::Value> {
    made("fake_order", given([("items", items.map(Into::into))]))
}
#[napi(namespace = "fake")]
pub fn product() -> Result<serde_json::Value> {
    made("fake_product", Args::new())
}
#[napi(namespace = "fake")]
pub fn transaction() -> Result<serde_json::Value> {
    made("fake_transaction", Args::new())
}
#[napi(namespace = "fake")]
pub fn product_name() -> Result<String> {
    text("fake_product_name", Args::new())
}
#[napi(namespace = "fake")]
pub fn sku() -> Result<String> {
    text("fake_sku", Args::new())
}
/// An IBAN with right check digits.
#[napi(namespace = "fake")]
pub fn iban(country: Option<String>) -> Result<String> {
    text("fake_iban", given([("country", country.map(Into::into))]))
}
#[napi(namespace = "fake")]
pub fn bic() -> Result<String> {
    text("fake_bic", Args::new())
}
#[napi(namespace = "fake")]
pub fn card_expiry() -> Result<String> {
    text("fake_card_expiry", Args::new())
}
#[napi(namespace = "fake")]
pub fn cvv() -> Result<String> {
    text("fake_cvv", Args::new())
}
#[napi(namespace = "fake")]
pub fn ulid() -> Result<String> {
    text("fake_ulid", Args::new())
}
#[napi(namespace = "fake")]
pub fn uuid_v7() -> Result<String> {
    text("fake_uuid_v7", Args::new())
}
#[napi(namespace = "fake")]
pub fn nanoid(length: Option<u32>) -> Result<String> {
    text("fake_nanoid", given([("length", length.map(Into::into))]))
}
#[napi(namespace = "fake")]
pub fn ean13() -> Result<String> {
    text("fake_ean13", Args::new())
}
#[napi(namespace = "fake")]
pub fn birthdate(min_age: Option<u32>, max_age: Option<u32>) -> Result<String> {
    text(
        "fake_birthdate",
        given([
            ("min_age", min_age.map(Into::into)),
            ("max_age", max_age.map(Into::into)),
        ]),
    )
}
/// Text that a regular expression matches.
#[napi(namespace = "fake")]
pub fn pattern(pattern: Option<String>) -> Result<String> {
    text(
        "fake_pattern",
        given([("pattern", pattern.map(Into::into))]),
    )
}
/// A table with a generator for each column, such as `id,name,price`.
#[napi(namespace = "fake")]
pub fn csv(columns: Option<String>, rows: Option<u32>) -> Result<String> {
    text(
        "fake_csv",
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
        "fake_xml",
        given([
            ("columns", columns.map(Into::into)),
            ("rows", rows.map(Into::into)),
        ]),
    )
}
#[napi(namespace = "fake")]
pub fn html(paragraphs: Option<u32>) -> Result<String> {
    text(
        "fake_html",
        given([("paragraphs", paragraphs.map(Into::into))]),
    )
}
#[napi(namespace = "fake")]
pub fn markdown(paragraphs: Option<u32>) -> Result<String> {
    text(
        "fake_markdown",
        given([("paragraphs", paragraphs.map(Into::into))]),
    )
}
/// A day from the first to the last of them, each as `2024-03-17`.
#[napi(namespace = "fake")]
pub fn date_between(start: String, end: String) -> Result<String> {
    text(
        "fake_date_between",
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
