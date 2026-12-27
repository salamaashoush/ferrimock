//! Generators of records and formats, and those that know a locale

use super::fake_data::{Args, Generator, MOST_ITEMS, size};
use crate::FerrimockError;
use crate::fake_data::{self as fake, Place, formats};
use serde_json::Value;

type Result<T> = std::result::Result<T, FerrimockError>;

fn text_of<'a>(args: &'a Args, key: &str) -> Option<&'a str> {
    args.get(key).and_then(Value::as_str)
}

/// The place that `locale` names, or `None` where it is not given.
fn place(args: &Args) -> Result<Option<&'static Place>> {
    let Some(name) = text_of(args, "locale") else {
        return Ok(None);
    };
    fake::place_in(name).map(Some).ok_or_else(|| {
        let known: Vec<&str> = fake::places().iter().map(|place| place.locale).collect();
        FerrimockError::Template(format!(
            "there are no names for `locale` {name:?}, only for {}",
            known.join(", ")
        ))
    })
}

/// What the place has of something, or what is usual.
fn local(args: &Args, usual: fn() -> String, of: fn(&Place) -> String) -> Result<Value> {
    Ok(Value::from(place(args)?.map_or_else(usual, of)))
}

/// The columns of a table: `id,name,price`, or `sku:pattern` where a column is not called
/// as its generator is.
fn table(args: &Args) -> Result<(Vec<String>, Vec<Vec<String>>)> {
    let columns = text_of(args, "columns").unwrap_or("id,name,email,created_at");
    let mut names = Vec::new();
    let mut generators = Vec::new();
    for column in columns.split(',').map(str::trim) {
        let (name, kind) = column.split_once(':').unwrap_or((column, column));
        let kind = match kind.trim() {
            "created_at" | "updated_at" => "timestamp",
            kind => kind,
        };
        let generator = crate::services::fake_data::find(kind).ok_or_else(|| {
            FerrimockError::Template(format!("there is no generator for the column `{column}`"))
        })?;
        names.push(name.trim().to_owned());
        generators.push(generator);
    }
    let rest: Args = args
        .iter()
        .filter(|(key, _)| !matches!(key.as_str(), "columns" | "rows" | "root" | "item"))
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect();
    let rows = (0..size(args, "rows", 10, MOST_ITEMS)?)
        .map(|_| {
            generators
                .iter()
                .map(|generator| {
                    generator(&rest).map(|value| crate::services::fake_data::shown(&value))
                })
                .collect()
        })
        .collect::<Result<_>>()?;
    Ok((names, rows))
}

pub(super) fn register(register: &mut impl FnMut(&'static str, Generator)) {
    // ========== Of a locale ==========
    register("fake_name", |args| {
        local(args, fake::fake_name, Place::person)
    });
    register("fake_first_name", |args| {
        local(args, fake::fake_first_name, |place| {
            place.names().0.to_owned()
        })
    });
    register("fake_last_name", |args| {
        local(args, fake::fake_last_name, |place| {
            place.names().1.to_owned()
        })
    });
    register("fake_phone", |args| {
        local(args, fake::fake_phone, Place::phone)
    });
    register("fake_cell_phone", |args| {
        local(args, fake::fake_cell_phone, Place::phone)
    });
    register("fake_street_address", |args| {
        local(args, fake::fake_street_address, Place::street_address)
    });
    register("fake_city", |args| {
        local(args, fake::fake_city, Place::city)
    });
    register("fake_state", |args| {
        local(args, fake::fake_state, |place| {
            place.town().region.to_owned()
        })
    });
    register("fake_state_abbr", |args| {
        local(args, fake::fake_state_abbr, |place| {
            place.town().region_code.to_owned()
        })
    });
    register("fake_zip", |args| {
        local(args, fake::fake_zip, Place::postal_code)
    });
    register("fake_postal_code", |args| {
        local(args, fake::fake_postal_code, Place::postal_code)
    });
    register("fake_country", |args| {
        local(args, fake::fake_country, |place| place.country.to_owned())
    });
    register("fake_country_code", |args| {
        local(args, fake::fake_country_code, |place| {
            place.country_code.to_owned()
        })
    });
    register("fake_currency_code", |args| {
        local(args, fake::fake_currency_code, |place| {
            place.currency.to_owned()
        })
    });
    register("fake_timezone", |args| {
        local(args, fake::fake_timezone, |place| place.timezone.to_owned())
    });

    // ========== Records ==========
    register("fake_person", |args| Ok(fake::fake_person(place(args)?)));
    // As it was called before there was a person.
    register("fake_user", |args| {
        let mut user = fake::fake_person(place(args)?);
        if let Some(user) = user.as_object_mut() {
            for extra in ["first_name", "last_name", "phone", "birthdate"] {
                user.remove(extra);
            }
            user.insert("created_at".to_owned(), fake::fake_iso_date().into());
        }
        Ok(user)
    });
    register("fake_address", |args| Ok(fake::fake_address(place(args)?)));
    register("fake_product", |_| Ok(fake::fake_product()));
    register(
        "fake_product_name",
        |_| Ok(fake::fake_product_name().into()),
    );
    register("fake_sku", |_| Ok(fake::fake_sku().into()));
    register("fake_transaction", |_| Ok(fake::fake_transaction()));
    register("fake_order", |args| {
        let items = match args.get("items") {
            Some(_) => Some(size(args, "items", 1, 1000)?),
            None => None,
        };
        Ok(fake::fake_order(items))
    });

    // ========== Money ==========
    register("fake_iban", |args| {
        let country = text_of(args, "country").or(place(args)?.map(|place| place.country_code));
        fake::fake_iban(country).map(Value::from).ok_or_else(|| {
            let country = country.unwrap_or_default();
            FerrimockError::Template(format!("there is no IBAN for the country {country:?}"))
        })
    });
    register("fake_bic", |_| Ok(fake::fake_bic().into()));
    register("fake_card_expiry", |_| Ok(fake::fake_card_expiry().into()));
    register("fake_cvv", |_| Ok(fake::fake_cvv().into()));

    // ========== Identifiers ==========
    register("fake_ulid", |_| Ok(fake::fake_ulid().into()));
    register("fake_uuid_v7", |_| Ok(fake::fake_uuid_v7().into()));
    register("fake_nanoid", |args| {
        Ok(fake::fake_nanoid(size(args, "length", 21, 1000)?).into())
    });
    register("fake_ean13", |_| Ok(fake::fake_ean13().into()));

    // ========== Days ==========
    register("fake_birthdate", |args| {
        let age = |key: &str, usual| args.get(key).and_then(Value::as_i64).unwrap_or(usual);
        Ok(fake::fake_birthdate(age("min_age", 18), age("max_age", 80)).into())
    });
    register("fake_date_between", |args| {
        // Of the last year, where nothing else is asked for.
        let (first, last) = fake::last_year();
        let day = |key: &str, usual| text_of(args, key).map_or(usual, str::to_owned);
        fake::fake_date_between(&day("start", first), &day("end", last)).map(Value::from)
    });

    // ========== Formats ==========
    register("fake_pattern", |args| {
        let pattern = text_of(args, "pattern").unwrap_or(r"[A-Z]{3}-\d{4}");
        fake::fake_pattern(pattern).map(Value::from)
    });
    register("fake_csv", |args| {
        let (names, rows) = table(args)?;
        Ok(formats::csv(&names, &rows).into())
    });
    register("fake_xml", |args| {
        let (names, rows) = table(args)?;
        let root = text_of(args, "root").unwrap_or("items");
        let item = text_of(args, "item").unwrap_or("item");
        let mut elements = names.iter().map(String::as_str).chain([root, item]);
        if let Some(name) = elements.find(|name| !formats::is_element_name(name)) {
            return Err(FerrimockError::Template(format!(
                "{name:?} cannot be the name of an element"
            )));
        }
        Ok(formats::xml(root, item, &names, &rows).into())
    });
    register("fake_html", |args| {
        Ok(fake::fake_html(size(args, "paragraphs", 2, 1000)?).into())
    });
    register("fake_markdown", |args| {
        Ok(fake::fake_markdown(size(args, "paragraphs", 2, 1000)?).into())
    });
}
