//! Fields of one object that have to agree
//!
//! A name, an email and a username that are drawn one by one are of three people. Where an
//! object has more than one part of a person or of an address, they come from one.

use super::types::{EmitContext, child_path};
use crate::type_detector::FieldType;
use rustc_hash::FxHashMap;
use serde_json::Value as JsonValue;
use std::fmt::Write as _;

/// What each part is called in an API, and in `fake_person()` or `fake_address()`.
const PERSON: [(&str, &[&str]); 6] = [
    ("name", &["name", "full_name", "display_name", "real_name"]),
    ("first_name", &["first_name", "given_name"]),
    ("last_name", &["last_name", "family_name", "surname"]),
    ("email", &["email", "email_address", "mail"]),
    (
        "username",
        &["username", "user_name", "login", "handle", "screen_name"],
    ),
    ("phone", &["phone", "phone_number", "telephone", "mobile"]),
];
const ADDRESS: [(&str, &[&str]); 7] = [
    (
        "street",
        &["street", "street_address", "address_line1", "address1"],
    ),
    ("city", &["city", "town"]),
    ("state", &["state", "province", "region"]),
    ("state_code", &["state_code", "province_code"]),
    (
        "zip",
        &["zip", "zip_code", "zipcode", "postal_code", "postcode"],
    ),
    ("country", &["country", "country_name"]),
    ("country_code", &["country_code"]),
];

/// The fields of an object that are parts of the same thing.
#[derive(Default)]
pub(super) struct Together {
    preamble: String,
    expressions: FxHashMap<String, String>,
}

impl Together {
    pub(super) fn of(
        varying: &[(String, FieldType)],
        constant: &[(String, JsonValue)],
        path: &str,
        ctx: EmitContext<'_>,
    ) -> Self {
        let mut together = Self::default();
        let free = |field: &str| ctx.echo(&child_path(path, field)).is_none();
        together.take("person", &PERSON, "", varying, |part, field, kind| {
            free(field)
                && match kind {
                    FieldType::Name => part == "name",
                    FieldType::Generated(generator) => {
                        matches!(
                            (part, *generator),
                            ("first_name", "fake_first_name") | ("last_name", "fake_last_name")
                        )
                    }
                    FieldType::Email => part == "email",
                    FieldType::Username => part == "username",
                    FieldType::PhoneNumber => part == "phone",
                    _ => false,
                }
        });
        // The recording says where, if that never varied.
        let place = constant
            .iter()
            .filter(|(field, _)| known_as(&ADDRESS, field) == Some("country_code"))
            .find_map(|(_, code)| code.as_str())
            .and_then(crate::fake_data::place_in)
            .map_or_else(String::new, |place| format!("locale='{}'", place.locale));
        together.take("address", &ADDRESS, &place, varying, |_, field, kind| {
            free(field)
                && matches!(
                    kind,
                    FieldType::Generated(_)
                        | FieldType::Name
                        | FieldType::RandomString
                        | FieldType::Categorical { .. }
                        | FieldType::PostalCode
                        | FieldType::NumericStringId
                        | FieldType::CountryCode
                        | FieldType::Stringified(_)
                )
        });
        together
    }

    fn take(
        &mut self,
        what: &str,
        parts: &[(&'static str, &[&str])],
        arguments: &str,
        varying: &[(String, FieldType)],
        fits: impl Fn(&str, &str, &FieldType) -> bool,
    ) {
        let mut taken: Vec<(&'static str, &String)> = Vec::new();
        for (field, kind) in varying {
            if let Some(part) = known_as(parts, field)
                && taken.iter().all(|(known, _)| *known != part)
                && fits(part, field, kind)
            {
                taken.push((part, field));
            }
        }
        // A state alone is as likely one of a machine, and so is a name one of a thing.
        if taken.len() < 2 {
            return;
        }
        let _ = write!(
            self.preamble,
            "{{% set {what} = fake_{what}({arguments}) %}}"
        );
        self.expressions
            .extend(taken.into_iter().map(|(part, field)| {
                (
                    field.clone(),
                    format!("{{{{ {what}.{part} | json_encode }}}}"),
                )
            }));
    }

    /// What has to stand before the object.
    pub(super) fn preamble(&self) -> &str {
        &self.preamble
    }

    pub(super) fn expression(&self, field: &str) -> Option<String> {
        self.expressions.get(field).cloned()
    }
}

/// The part that a field of that name is.
fn known_as(parts: &[(&'static str, &[&str])], field: &str) -> Option<&'static str> {
    parts
        .iter()
        .find(|(_, names)| crate::type_detector::semantic::matches_any_field_name(field, names))
        .map(|(part, _)| *part)
}
