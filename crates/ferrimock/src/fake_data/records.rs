//! Records whose fields agree with each other

use super::place::Place;
use super::rng::rng;
use super::{contact, datetime, identifiers, identity, location, text};
use rand::RngExt;
use rand::seq::IndexedRandom;
use serde_json::{Value, json};

/// Somebody, by one name everywhere.
#[must_use]
pub fn fake_person(place: Option<&Place>) -> Value {
    let (first, last) = match place {
        Some(place) => {
            let (first, last) = place.names();
            (first.to_owned(), last.to_owned())
        }
        None => (identity::fake_first_name(), identity::fake_last_name()),
    };
    json!({
        "id": super::rng::uuid_v4().to_string(),
        "name": format!("{first} {last}"),
        "email": contact::fake_email_of(&first, &last),
        "username": contact::fake_username_of(&first, &last),
        "phone": place.map_or_else(contact::fake_phone, Place::phone),
        "birthdate": datetime::fake_birthdate(18, 80),
        "first_name": first,
        "last_name": last,
    })
}

/// An address whose city, region, postal code and country belong together.
#[must_use]
pub fn fake_address(place: Option<&Place>) -> Value {
    let Some(place) = place else {
        let (state, state_code, zip) = location::fake_state_and_zip();
        return json!({
            "street": location::fake_street_address(),
            "city": location::fake_city(),
            "state": state,
            "state_code": state_code,
            "zip": zip,
            "country": "United States",
            "country_code": "US",
        });
    };
    let town = place.town();
    json!({
        "street": place.street_address(),
        "city": town.city,
        "state": town.region,
        "state_code": town.region_code,
        "zip": place.postal_code_in(town),
        "country": place.country,
        "country_code": place.country_code,
    })
}

fn one_of(from: &[&'static str]) -> &'static str {
    from.choose(&mut rng()).copied().unwrap_or_default()
}

/// An amount in cents as a number of the currency.
#[allow(clippy::cast_precision_loss)] // No price is that large.
fn money(cents: i64) -> f64 {
    cents as f64 / 100.0
}

/// The name of something that a shop could sell, such as `Compact Oak Lamp`.
#[must_use]
pub fn fake_product_name() -> String {
    const KINDS: &[&str] = &[
        "Compact", "Classic", "Foldable", "Modern", "Slim", "Sturdy", "Everyday", "Portable",
    ];
    const OF: &[&str] = &[
        "Oak", "Steel", "Linen", "Ceramic", "Bamboo", "Wool", "Glass", "Leather",
    ];
    const THINGS: &[&str] = &[
        "Lamp", "Chair", "Backpack", "Mug", "Desk", "Blanket", "Bottle", "Notebook",
    ];
    format!("{} {} {}", one_of(KINDS), one_of(OF), one_of(THINGS))
}

/// A stock number, such as `KTR-48213`.
#[must_use]
pub fn fake_sku() -> String {
    let mut source = rng();
    let letters: String = (0..3)
        .map(|_| char::from(source.random_range(b'A'..=b'Z')))
        .collect();
    format!("{letters}-{:05}", source.random_range(0..100_000))
}

#[must_use]
pub fn fake_product() -> Value {
    let cents = rng().random_range(499..50_000);
    let stock = rng().random_range(0..500);
    json!({
        "id": super::rng::uuid_v4().to_string(),
        "sku": fake_sku(),
        "name": fake_product_name(),
        "description": text::fake_sentence(10),
        "category": one_of(&["Home", "Office", "Outdoor", "Kitchen", "Travel"]),
        "price": money(cents),
        "currency": "USD",
        "stock": stock,
        "in_stock": stock > 0,
    })
}

/// An order whose lines, tax and shipping make its total.
#[must_use]
pub fn fake_order(items: Option<usize>) -> Value {
    let count = items.unwrap_or_else(|| rng().random_range(1..=4));
    let mut subtotal = 0;
    let lines: Vec<Value> = (0..count)
        .map(|_| {
            let (cents, quantity) = (rng().random_range(499..20_000), rng().random_range(1..=3));
            subtotal += cents * quantity;
            json!({
                "sku": fake_sku(),
                "name": fake_product_name(),
                "quantity": quantity,
                "unit_price": money(cents),
                "total": money(cents * quantity),
            })
        })
        .collect();
    let tax = (subtotal * 8 + 50) / 100;
    let shipping = if subtotal > 10_000 { 0 } else { 599 };
    let customer = fake_person(None);
    let of_customer = |field: &str| customer.get(field).cloned();
    json!({
        "id": super::rng::uuid_v4().to_string(),
        "number": format!("ORD-{:06}", rng().random_range(0..1_000_000)),
        "status": one_of(&["pending", "paid", "shipped", "delivered", "cancelled"]),
        "customer": {
            "id": of_customer("id"),
            "name": of_customer("name"),
            "email": of_customer("email"),
        },
        "items": lines,
        "currency": "USD",
        "subtotal": money(subtotal),
        "tax": money(tax),
        "shipping": money(shipping),
        "total": money(subtotal + tax + shipping),
        "created_at": datetime::fake_timestamp(),
    })
}

#[must_use]
pub fn fake_transaction() -> Value {
    let kind = one_of(&["payment", "payment", "payment", "refund", "transfer"]);
    let cents: i64 = rng().random_range(100..200_000);
    json!({
        "id": super::rng::uuid_v4().to_string(),
        "reference": identifiers::fake_ulid(),
        "type": kind,
        "status": one_of(&["succeeded", "succeeded", "pending", "failed"]),
        "amount": money(if kind == "refund" { -cents } else { cents }),
        "currency": "USD",
        "description": text::fake_sentence(4),
        "created_at": datetime::fake_timestamp(),
    })
}
