#![allow(clippy::unwrap_used, clippy::panic, clippy::indexing_slicing)]
//! What a generator answers has to be one of what it is named for: a client that parses or
//! validates it takes it, and none of it belongs to anybody.

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use ferrimock::template::fake_data::generator;
use regex::Regex;
use serde_json::Value;
use std::collections::HashMap;

const DRAWS: usize = 400;

fn draws(name: &str) -> Vec<Value> {
    let generate = generator(name).unwrap_or_else(|| panic!("no {name}"));
    let args = HashMap::new();
    (0..DRAWS).map(|_| generate(&args).unwrap()).collect()
}

fn each(name: &str, rule: impl Fn(&str) -> bool) {
    for value in draws(name) {
        let text = value
            .as_str()
            .map_or_else(|| value.to_string(), str::to_owned);
        assert!(rule(&text), "{name}: {text}");
    }
}

#[test]
fn texts_are_written_as_they_are_in_life() {
    let rules = [
        (
            "fake_uuid",
            r"[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}",
        ),
        ("fake_email", r"[a-z0-9._'-]+@example\.(com|net|org)"),
        ("fake_phone", r"\([2-9][0-8]\d\) 555-01\d\d"),
        ("fake_cell_phone", r"\([2-9][0-8]\d\) 555-01\d\d"),
        ("fake_street_address", r"[1-9]\d{0,3} [A-Z][\w']+ [A-Z]\w+"),
        ("fake_building_number", r"[1-9]\d{0,3}"),
        ("fake_secondary_address", r"(Apt\.|Suite) [1-9]\d*"),
        ("fake_zip", r"\d{5}"),
        ("fake_postal_code", r"\d{5}"),
        ("fake_state_abbr", r"[A-Z]{2}"),
        ("fake_country_code", r"[A-Z]{2}"),
        ("fake_domain", r"[a-z]+\.example\.(com|net|org)"),
        (
            "fake_url",
            r"https://[a-z]+\.example\.(com|net|org)/[a-z0-9-]+",
        ),
        (
            "fake_search_url",
            r"https://api\.example\.com/v1/search\?q=[a-z]+&[a-z]+=[a-z]+",
        ),
        ("fake_mac_address", r"([0-9A-F]{2}:){5}[0-9A-F]{2}"),
        ("fake_color", r"#[0-9a-f]{6}"),
        (
            "fake_user_agent",
            r"Mozilla/5\.0 \(.+\) AppleWebKit/.+ Safari/[\d.]+( Edg/[\d.]+)?",
        ),
        ("fake_job_title", r"([A-Z][\w'-]*)( [A-Z][\w'-]*)*"),
        ("fake_sentence", r"[A-Z][a-z]*( [a-z]+){4}\."),
        ("fake_paragraph", r"([A-Z][a-z]*( [a-z]+){4,11}\. ?){3}"),
        ("fake_amount", r"[1-9]\d{0,2}(,\d{3})?\.\d\d"),
        ("fake_currency_code", r"[A-Z]{3}"),
        ("fake_isbn", r"[01]-\d{3}-\d{5}-[\dX]"),
        ("fake_isbn13", r"97[89]-[\d-]+-\d"),
        ("fake_etag", r"[0-9a-f]{16}"),
        ("fake_short_hash", r"[0-9a-f]{7}"),
        ("fake_sha256", r"[0-9a-f]{64}"),
        ("fake_password", r"[A-Za-z0-9!*_.@-]{8,16}"),
        ("fake_semver", r"\d+\.\d+\.\d+"),
        ("fake_locale", r"[a-z]{2}-[A-Z]{2}"),
    ];
    for (name, rule) in rules {
        let rule = Regex::new(&format!("^(?:{rule})$")).unwrap();
        each(name, |text| rule.is_match(text));
    }
}

#[test]
fn numbers_are_where_they_can_be() {
    each("fake_latitude", |text| {
        text.parse::<f64>().unwrap().abs() <= 90.0
    });
    each("fake_longitude", |text| {
        text.parse::<f64>().unwrap().abs() <= 180.0
    });
    each("fake_price", |text| {
        let price: f64 = text.parse().unwrap();
        ((price * 100.0).round() / 100.0 - price).abs() < f64::EPSILON && price > 0.0
    });
    each("fake_ipv4", |text| {
        let address: std::net::Ipv4Addr = text.parse().unwrap();
        let first = address.octets()[0];
        (1..=223).contains(&first) && !address.is_loopback() && !address.is_link_local()
    });
    each("fake_ipv6", |text| {
        let address: std::net::Ipv6Addr = text.parse().unwrap();
        address.segments()[..2] == [0x2001, 0x0db8] && address.to_string() == text
    });
    each("fake_timezone", |text| {
        jiff::tz::TimeZone::get(text).is_ok()
    });
    each("fake_date", |text| text.parse::<jiff::Timestamp>().is_ok());
    each("fake_iso_date", |text| {
        text.parse::<jiff::civil::Date>().is_ok()
    });
}

#[test]
fn check_digits_check() {
    each("fake_credit_card", |text| {
        let sum: u32 = text
            .bytes()
            .rev()
            .enumerate()
            .map(|(at, digit)| match (at % 2, u32::from(digit - b'0') * 2) {
                (0, twice) => twice / 2,
                (_, twice) => twice / 10 + twice % 10,
            })
            .sum();
        let length = if text.starts_with('3') { 15 } else { 16 };
        sum % 10 == 0 && text.len() == length
    });
    each("fake_isbn", |text| {
        let digits = text.chars().filter(|c| *c != '-');
        let values = digits.map(|c| c.to_digit(10).unwrap_or(10));
        (1..=10)
            .rev()
            .zip(values)
            .map(|(weight, digit)| weight * digit)
            .sum::<u32>()
            % 11
            == 0
    });
    each("fake_isbn13", |text| {
        let digits = text.chars().filter_map(|c| c.to_digit(10));
        let sum: u32 = digits
            .zip([1, 3].into_iter().cycle())
            .map(|(digit, weight)| digit * weight)
            .sum();
        sum % 10 == 0
    });
}

#[test]
fn a_token_decodes() {
    each("fake_jwt", |text| {
        let parts: Vec<Vec<u8>> = text
            .split('.')
            .map(|part| URL_SAFE_NO_PAD.decode(part).unwrap())
            .collect();
        let header: Value = serde_json::from_slice(&parts[0]).unwrap();
        let claims: Value = serde_json::from_slice(&parts[1]).unwrap();
        parts.len() == 3
            && header["alg"] == "HS256"
            && claims["exp"].as_i64() > claims["iat"].as_i64()
            && parts[2].len() == 32
    });
}

#[test]
fn a_password_passes_the_usual_rules() {
    each("fake_password", |text| {
        [
            char::is_lowercase as fn(char) -> bool,
            char::is_uppercase,
            char::is_numeric,
        ]
        .iter()
        .all(|kind| text.chars().any(kind))
            && text.contains(|c: char| c.is_ascii_punctuation())
    });
}

#[test]
fn a_range_with_one_end_keeps_to_it() {
    let one = |name: &str, key: &str, value: f64| {
        let args = HashMap::from([(key.to_owned(), serde_json::json!(value))]);
        generator(name).unwrap()(&args).unwrap().as_f64().unwrap()
    };
    for name in ["fake_number", "fake_float", "fake_price", "fake_file_size"] {
        for _ in 0..200 {
            assert!(one(name, "min", 5_000_000.0) >= 5_000_000.0, "{name}");
            assert!(one(name, "max", -7.0) <= -7.0, "{name}");
        }
    }
}

#[test]
fn an_array_is_of_any_generator_and_says_which_it_does_not_know() {
    let array = |kind: &str| {
        let args = [("type", kind.into()), ("count", 3.into())];
        generator("fake_array").unwrap()(
            &args
                .map(|(key, value): (&str, Value)| (key.to_owned(), value))
                .into(),
        )
    };
    for kind in ["email", "fake_email", "isbn", "date", "price"] {
        assert_eq!(array(kind).unwrap().as_array().unwrap().len(), 3, "{kind}");
    }
    assert!(
        array("nothing")
            .unwrap_err()
            .to_string()
            .contains("`nothing`")
    );
    assert!(array("array").is_err());
}

/// A template or a script may pass anything. No generator takes the server down for it.
#[test]
fn any_argument_is_borne() {
    let odd = [
        serde_json::json!(-1),
        serde_json::json!(0),
        serde_json::json!(1e300),
        serde_json::json!(u64::MAX),
        serde_json::json!("text"),
        serde_json::json!(null),
        serde_json::json!(true),
        serde_json::json!([]),
    ];
    let names = [
        "min",
        "max",
        "count",
        "word_count",
        "sentence_count",
        "length",
        "days",
        "offset",
        "type",
    ];
    let skipped = [
        "png",
        "jpeg",
        "pdf",
        "image",
        "document",
        "avatar",
        "placeholder",
    ];
    for (name, generate) in ferrimock::template::fake_data::registry() {
        if skipped.iter().any(|media| name.contains(media)) {
            continue;
        }
        for one in &odd {
            for other in &odd {
                for pair in names.windows(2) {
                    let args = [(pair[0], one), (pair[1], other)];
                    let args = args
                        .map(|(key, value)| (key.to_owned(), value.clone()))
                        .into();
                    if let Ok(value) = generate(&args) {
                        assert!(value.to_string().len() < 20_000_000, "{name} {args:?}");
                    }
                }
            }
        }
    }
}

/// The parts of a record are of one person, or of one place.
#[test]
fn a_record_agrees_with_itself() {
    use ferrimock::services::fake_data::generate_single;
    let record = |name| -> serde_json::Value {
        serde_json::from_str(&generate_single(name, None, None, None, None).unwrap()).unwrap()
    };
    let digits = |zip: &str| zip.len() == 5 && zip.bytes().all(|digit| digit.is_ascii_digit());
    for _ in 0..500 {
        let user = record("user");
        let name = user["name"]
            .as_str()
            .unwrap()
            .to_lowercase()
            .replace('\'', "");
        let (first, last) = name.split_once(' ').unwrap();
        let email = user["email"].as_str().unwrap();
        assert!(
            email.starts_with(&format!("{first}.{last}@example.")),
            "{user}"
        );
        let username = user["username"].as_str().unwrap();
        assert!(username.starts_with(&format!("{first}_{last}")), "{user}");

        let address = record("address");
        let zip = address["zip"].as_str().unwrap();
        assert!(digits(zip), "{address}");
        assert_eq!(address["country"], "United States");
        match address["state"].as_str().unwrap() {
            "Alaska" => assert!(zip.starts_with("99"), "{address}"),
            "Texas" => assert!(zip.starts_with('7'), "{address}"),
            "Vermont" => assert!(zip.starts_with("05"), "{address}"),
            _ => {}
        }
    }
}

fn made(name: &str, args: &[(&str, Value)]) -> Result<Value, ferrimock::FerrimockError> {
    let args = args
        .iter()
        .map(|(key, value)| ((*key).to_owned(), value.clone()))
        .collect();
    generator(name).unwrap_or_else(|| panic!("no {name}"))(&args)
}

#[test]
fn numbers_of_banks_and_goods_have_right_check_digits() {
    each("fake_iban", |iban| {
        let (head, account) = iban.split_at(4);
        let left = format!("{account}{head}").chars().fold(0, |left, letter| {
            let value = letter.to_digit(36).unwrap();
            (left * if value < 10 { 10 } else { 100 } + value) % 97
        });
        left == 1
    });
    for (country, length) in [("DE", 22), ("GB", 22), ("NL", 18), ("FR", 27)] {
        let iban = made("fake_iban", &[("country", country.into())]).unwrap();
        let iban = iban.as_str().unwrap();
        assert!(iban.starts_with(country) && iban.len() == length, "{iban}");
    }
    assert!(made("fake_iban", &[("country", "US".into())]).is_err());
    each("fake_ean13", |code| {
        let digits = code
            .bytes()
            .map(|digit| u32::from(digit - b'0'))
            .enumerate();
        code.len() == 13
            && digits
                .map(|(at, digit)| digit * if at % 2 == 0 { 1 } else { 3 })
                .sum::<u32>()
                % 10
                == 0
    });
}

#[test]
fn the_new_identifiers_and_formats_are_written_as_they_are() {
    let rules = [
        ("fake_bic", r"[A-Z]{4}[A-Z]{2}[A-Z0-9]{2}"),
        ("fake_card_expiry", r"(0[1-9]|1[0-2])/\d\d"),
        ("fake_cvv", r"\d{3}"),
        ("fake_ulid", r"[0-7][0-9A-HJKMNP-TV-Z]{25}"),
        (
            "fake_uuid_v7",
            r"[0-9a-f]{8}-[0-9a-f]{4}-7[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}",
        ),
        ("fake_nanoid", r"[A-Za-z0-9_-]{21}"),
        ("fake_sku", r"[A-Z]{3}-\d{5}"),
        ("fake_pattern", r"[A-Z]{3}-\d{4}"),
        ("fake_birthdate", r"(19|20)\d\d-[01]\d-[0-3]\d"),
        ("fake_date_between", r"20\d\d-[01]\d-[0-3]\d"),
        ("fake_product_name", r"([A-Z][a-z]+ ){2}[A-Z][a-z]+"),
    ];
    for (name, rule) in rules {
        let rule = Regex::new(&format!("^(?:{rule})$")).unwrap();
        each(name, |text| rule.is_match(text));
    }
}

#[test]
fn a_text_matches_the_pattern_it_was_made_of() {
    for pattern in [
        r"[A-Z]{3}-\d{4}",
        r"^(red|green)-(shoe|hat)s?$",
        r"[^a-z\s]{5}",
        r"\w+@acme\.(com|org)",
        r"(ab*c){2,3}",
        "",
    ] {
        let rule = Regex::new(&format!("^(?:{pattern})$")).unwrap();
        for _ in 0..DRAWS {
            let text = made("fake_pattern", &[("pattern", pattern.into())]).unwrap();
            assert!(rule.is_match(text.as_str().unwrap()), "{pattern}: {text}");
        }
    }
    for pattern in ["(", "a{100000}", "(((a{100}){100}){100}){100}"] {
        assert!(
            made("fake_pattern", &[("pattern", pattern.into())]).is_err(),
            "{pattern}"
        );
    }
}

#[test]
fn days_are_in_the_range_that_is_asked_for() {
    let ends = [("start", "2024-02-28".into()), ("end", "2024-03-01".into())];
    let mut seen: Vec<String> = (0..DRAWS)
        .map(|_| {
            made("fake_date_between", &ends)
                .unwrap()
                .as_str()
                .unwrap()
                .to_owned()
        })
        .collect();
    seen.sort_unstable();
    seen.dedup();
    assert_eq!(seen, ["2024-02-28", "2024-02-29", "2024-03-01"]);
    assert!(made("fake_date_between", &[("start", "soon".into())]).is_err());

    let today = jiff::Timestamp::now()
        .to_zoned_datetime(jiff::tz::TimeZone::UTC)
        .date();
    for _ in 0..DRAWS {
        let ages = [("min_age", 20.into()), ("max_age", 20.into())];
        let born = made("fake_birthdate", &ages).unwrap();
        let born: jiff::civil::Date = born.as_str().unwrap().parse().unwrap();
        let had_a_birthday = (today.month(), today.day()) >= (born.month(), born.day());
        assert_eq!(
            today.year() - born.year() - i16::from(!had_a_birthday),
            20,
            "{born}"
        );
    }
}

/// What is asked for of a country is of that country, together and one by one.
#[test]
fn a_locale_holds_for_all_of_a_record() {
    for place in ferrimock::fake_data::places() {
        let of = |name: &str| made(name, &[("locale", place.locale.into())]).unwrap();
        for _ in 0..50 {
            let address = of("fake_address");
            assert_eq!(address["country"], place.country);
            let town = place
                .towns
                .iter()
                .find(|town| address["city"] == town.city)
                .unwrap();
            assert_eq!(address["state"], town.region);
            assert!(
                address["zip"].as_str().unwrap().starts_with(town.postal),
                "{address}"
            );
            assert_eq!(of("fake_currency_code"), place.currency);
            let person = of("fake_person");
            assert!(
                place
                    .given
                    .contains(&person["first_name"].as_str().unwrap()),
                "{person}"
            );
            assert!(
                person["phone"]
                    .as_str()
                    .unwrap()
                    .starts_with(place.calling_code)
            );
            assert!(person["email"].as_str().unwrap().is_ascii());
        }
    }
    assert!(made("fake_name", &[("locale", "xx-XX".into())]).is_err());
    assert!(made("fake_name", &[("locale", "de".into())]).is_ok());
}

#[test]
fn an_order_adds_up() {
    let cents = |value: &Value| {
        #[allow(clippy::cast_possible_truncation)]
        let cents = (value.as_f64().unwrap() * 100.0).round() as i64;
        cents
    };
    for order in draws("fake_order") {
        let lines = order["items"].as_array().unwrap();
        for line in lines {
            assert_eq!(
                cents(&line["unit_price"]) * line["quantity"].as_i64().unwrap(),
                cents(&line["total"])
            );
        }
        let subtotal: i64 = lines.iter().map(|line| cents(&line["total"])).sum();
        assert_eq!(subtotal, cents(&order["subtotal"]));
        let total = subtotal + cents(&order["tax"]) + cents(&order["shipping"]);
        assert_eq!(total, cents(&order["total"]), "{order}");
    }
    assert_eq!(
        made("fake_order", &[("items", 7.into())]).unwrap()["items"]
            .as_array()
            .unwrap()
            .len(),
        7
    );
}

#[test]
fn a_table_has_its_columns_in_each_format() {
    let columns = [
        ("columns", "id:uuid,company,price".into()),
        ("rows", 30.into()),
    ];
    let csv = made("fake_csv", &columns).unwrap();
    let lines: Vec<&str> = csv.as_str().unwrap().lines().collect();
    assert_eq!((lines[0], lines.len()), ("id,company,price", 31));
    let xml = made("fake_xml", &columns).unwrap();
    let xml = xml.as_str().unwrap();
    assert_eq!(xml.matches("<item>").count(), 30);
    assert_eq!(xml.matches("</company>").count(), 30);
    assert!(made("fake_csv", &[("columns", "id,nonsense".into())]).is_err());
    assert!(made("fake_xml", &[("root", "a b".into())]).is_err());
    let cells = [vec!["a,b".to_owned(), "say \"hi\"".to_owned()]];
    let csv = ferrimock::fake_data::formats::csv(&["x".to_owned(), "y".to_owned()], &cells);
    assert_eq!(csv, "x,y\r\n\"a,b\",\"say \"\"hi\"\"\"\r\n");
}

#[test]
fn a_list_may_be_of_values_that_differ() {
    let few = [
        ("type", "digit".into()),
        ("count", 10.into()),
        ("unique", true.into()),
    ];
    let mut digits: Vec<String> = made("fake_array", &few)
        .unwrap()
        .as_array()
        .unwrap()
        .iter()
        .map(ToString::to_string)
        .collect();
    digits.sort_unstable();
    digits.dedup();
    assert_eq!(digits.len(), 10);
    let more = [
        ("type", "digit".into()),
        ("count", 11.into()),
        ("unique", true.into()),
    ];
    assert!(made("fake_array", &more).is_err());
}

#[test]
fn a_choice_goes_by_its_weights_and_a_value_may_be_null() {
    use ferrimock::template::render_template;
    let request = ferrimock::types::RequestContext::new();
    let count = |template: &str, wanted: &str| {
        (0..2000)
            .filter(|_| render_template(template, &request).unwrap() == wanted)
            .count()
    };
    let paid = count(
        "{{ ['paid', 'failed', 'never'] | random_choice(weights=[9, 1, 0]) }}",
        "paid",
    );
    assert!((1700..1900).contains(&paid), "{paid}");
    assert_eq!(
        count("{{ ['a', 'b'] | random_choice(weights=[0, 1]) }}", "a"),
        0
    );
    let nulls = count("{{ 'x' | or_null(chance=0.1) | json_encode }}", "null");
    assert!((120..290).contains(&nulls), "{nulls}");
    for wrong in ["[1]", "[0, 0]", "[-1, 2]"] {
        let template = format!("{{{{ ['a', 'b'] | random_choice(weights={wrong}) }}}}");
        assert!(render_template(&template, &request).is_err(), "{wrong}");
    }
}

/// The command line, Node and the docs go by the catalogue, and templates by the registry.
#[test]
fn the_catalogue_has_every_generator() {
    let catalogue = ferrimock::services::fake_data::list_generators(None, None);
    let mut missing: Vec<&str> = ferrimock::template::fake_data::registry()
        .keys()
        .map(|name| name.strip_prefix("fake_").unwrap_or(name))
        // Files are in it by what is on them: `qr`, `invoice`.
        .filter(|name| {
            !["image_", "document", "pdf", "png", "jpeg"]
                .iter()
                .any(|file| name.starts_with(file))
        })
        .filter(|name| {
            !name.starts_with("image_") && catalogue.iter().all(|known| known.name != *name)
        })
        .collect();
    missing.sort_unstable();
    assert_eq!(missing, Vec::<&str>::new());
}
