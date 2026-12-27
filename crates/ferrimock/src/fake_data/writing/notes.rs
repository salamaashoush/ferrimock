//! What programs hand each other as text: calendars, contacts, mail, tracks,
//! subtitles and logs.

use std::fmt::Write as _;

use base64::Engine as _;
use jiff::ToSpan as _;
use jiff::civil::DateTime;
use serde_json::{Value, json};

use super::pieces::xml;
use crate::fake_data::matter::{Facts, between, digits, field, pick, some, text_of, whole, word};
use crate::fake_data::{contact, identifiers, internet};

/// The records that the caller has, or how many to make up.
fn records<T>(
    facts: &Facts,
    names: &[&str],
    count: usize,
    mut make: impl FnMut(&Facts, usize) -> T,
) -> Vec<T> {
    let given = match facts.data() {
        Value::Array(held) => Some(held),
        _ => facts.given(names).and_then(Value::as_array),
    };
    if let Some(given) = given {
        return given
            .iter()
            .enumerate()
            .map(|(at, held)| {
                let own = Facts::new(Some(facts.place.locale), Some(held.clone()));
                make(&own, at)
            })
            .collect();
    }
    if facts.data().is_object() {
        return vec![make(facts, 0)];
    }
    (0..count).map(|at| make(facts, at)).collect()
}

/// Lines as calendars and contacts have them: no longer than 75 bytes, and
/// carried on after a blank.
fn lines_of(held: &[String]) -> String {
    let mut out = String::new();
    for line in held {
        let mut room = 75;
        for c in line.chars() {
            if c.len_utf8() > room {
                out.push_str("\r\n ");
                room = 74;
            }
            room -= c.len_utf8();
            out.push(c);
        }
        out.push_str("\r\n");
    }
    out
}

fn escaped(text: &str) -> String {
    text.replace('\\', "\\\\")
        .replace(';', "\\;")
        .replace(',', "\\,")
        .replace('\n', "\\n")
}

fn moment_of(facts: &Facts, names: &[&str]) -> Option<DateTime> {
    let text = facts.text(names)?;
    text.parse::<jiff::Timestamp>()
        .map(|moment| jiff::tz::Offset::UTC.to_datetime(moment))
        .or_else(|_| text.parse::<DateTime>())
        .ok()
}

pub(super) fn ics(facts: &Facts, count: usize) -> String {
    let stamp = |moment: DateTime| moment.strftime("%Y%m%dT%H%M%SZ").to_string();
    let mut held: Vec<String> = [
        "BEGIN:VCALENDAR",
        "VERSION:2.0",
        "PRODID:-//ferrimock//EN",
        "CALSCALE:GREGORIAN",
    ]
    .map(ToString::to_string)
    .to_vec();
    let now = facts.today.at(9, 0, 0, 0);
    let events = records(
        facts,
        &["events", "meetings", "appointments"],
        count,
        |own, at| {
            let start = moment_of(own, &["start", "starts_at", "start_time", "begin", "date"])
                .unwrap_or_else(|| {
                    let days = u32::try_from(at).unwrap_or(0) + whole(0, 2);
                    let hour = i8::try_from(whole(8, 16)).unwrap_or(9);
                    let minute = pick(&[0, 0, 15, 30]).unwrap_or(0);
                    facts.days_ahead(days).at(hour, minute, 0, 0)
                });
            let long = i64::from(whole(1, 4)) * 30;
            let end = moment_of(own, &["end", "ends_at", "end_time"])
                .unwrap_or_else(|| start.checked_add(long.minutes()).unwrap_or(start));
            let title = own
                .text(&["title", "summary", "name", "subject"])
                .unwrap_or_else(|| {
                    let what = word(&[
                        "Review",
                        "Planning",
                        "Kick-off",
                        "Demo",
                        "Handover",
                        "Interview",
                    ]);
                    format!("{what}: {}", word(facts.trade.projects))
                });
            let place = own.text(&["location", "place", "room"]).unwrap_or_else(|| {
                format!("Room {}, {}", whole(1, 9), facts.place.street_address())
            });
            let (host, guest) = (facts.person(), facts.person());
            let mail = |name: &str| {
                let (first, last) = name.split_once(' ').unwrap_or((name, ""));
                contact::fake_email_of(first, last)
            };
            let mut out = vec![
                "BEGIN:VEVENT".to_string(),
                format!("UID:{}@example.com", identifiers::fake_uuid()),
                format!("DTSTAMP:{}", stamp(now)),
                format!("DTSTART:{}", stamp(start)),
                format!("DTEND:{}", stamp(end)),
                format!("SUMMARY:{}", escaped(&title)),
                format!("LOCATION:{}", escaped(&place)),
            ];
            let about = own.text(&["description", "notes", "body"]);
            let about = about
                .unwrap_or_else(|| "Please read the notes of last time before you come.".into());
            out.push(format!("DESCRIPTION:{}", escaped(&about)));
            out.push(format!("ORGANIZER;CN={host}:mailto:{}", mail(&host)));
            out.push(format!(
                "ATTENDEE;CN={guest};PARTSTAT={}:mailto:{}",
                word(&["ACCEPTED", "TENTATIVE", "NEEDS-ACTION"]),
                mail(&guest)
            ));
            out.push("STATUS:CONFIRMED".into());
            for line in [
                "BEGIN:VALARM",
                "ACTION:DISPLAY",
                "DESCRIPTION:Reminder",
                "TRIGGER:-PT15M",
                "END:VALARM",
                "END:VEVENT",
            ] {
                out.push(line.into());
            }
            out
        },
    );
    held.extend(events.into_iter().flatten());
    held.push("END:VCALENDAR".into());
    lines_of(&held)
}

pub(super) fn vcf(facts: &Facts, count: usize) -> String {
    let cards = records(
        facts,
        &["contacts", "people", "users", "customers"],
        count,
        |own, _| {
            let name = own
                .text(&["name", "full_name", "display_name"])
                .or_else(|| {
                    let first = own.text(&["first_name"])?;
                    Some(
                        format!("{first} {}", own.text(&["last_name"]).unwrap_or_default())
                            .trim()
                            .to_string(),
                    )
                });
            let name = name.unwrap_or_else(|| facts.person());
            let (first, last) = name.rsplit_once(' ').unwrap_or((&name, ""));
            let mail = own
                .text(&["email", "mail"])
                .unwrap_or_else(|| contact::fake_email_of(first, last));
            let phone = own
                .text(&["phone", "telephone", "mobile"])
                .unwrap_or_else(|| facts.place.phone());
            let firm = own
                .text(&["company", "organization", "employer"])
                .unwrap_or_else(|| facts.firm());
            let role = own
                .text(&["title", "role", "job_title"])
                .unwrap_or_else(|| word(facts.trade.roles).into());
            let town = facts.place.town();
            vec![
                "BEGIN:VCARD".to_string(),
                "VERSION:3.0".into(),
                format!("N:{};{};;;", escaped(last), escaped(first)),
                format!("FN:{}", escaped(&name)),
                format!("ORG:{}", escaped(&firm)),
                format!("TITLE:{}", escaped(&role)),
                format!("EMAIL;TYPE=WORK:{mail}"),
                format!("TEL;TYPE=CELL:{phone}"),
                format!(
                    "ADR;TYPE=WORK:;;{};{};;{};{}",
                    escaped(&facts.place.street_address()),
                    escaped(town.city),
                    escaped(&facts.place.postal_code_in(town)),
                    escaped(facts.place.country)
                ),
                format!("UID:urn:uuid:{}", identifiers::fake_uuid()),
                "END:VCARD".into(),
            ]
        },
    );
    lines_of(&cards.concat())
}

/// A file that a message brings: its name, its type and what is in it.
pub(super) type Attached = (String, &'static str, Vec<u8>);

/// A message with its text twice, as mail programs send it, and its files.
pub(super) fn eml(
    facts: &Facts,
    plain: &str,
    html: &str,
    subject: &str,
    files: &[Attached],
) -> String {
    let (from, to) = (facts.seller(), facts.buyer());
    let engine = base64::engine::general_purpose::STANDARD;
    let in_lines = |bytes: &[u8]| {
        let coded = engine.encode(bytes);
        let mut out = String::with_capacity(coded.len() + coded.len() / 38);
        for (at, c) in coded.chars().enumerate() {
            if at > 0 && at % 76 == 0 {
                out.push_str("\r\n");
            }
            out.push(c);
        }
        out
    };
    // A header is ASCII, and says what is not in a way of its own.
    let said = |text: &str| {
        if text.is_ascii() {
            text.to_string()
        } else {
            format!("=?UTF-8?B?{}?=", engine.encode(text))
        }
    };
    let day = facts.date(&["date", "sent_at"]).unwrap_or(facts.today);
    let mark = digits(16);
    let mut out = format!(
        "From: {} <{}>\r\nTo: {} <{}>\r\nSubject: {}\r\nDate: {}\r\nMessage-ID: <{}@example.com>\r\nMIME-Version: 1.0\r\n",
        said(&from.name),
        from.email,
        said(&to.name),
        to.email,
        said(subject),
        day.strftime("%a, %d %b %Y 09:14:07 +0000"),
        identifiers::fake_uuid(),
    );
    let both = format!(
        "Content-Type: multipart/alternative; boundary=\"text-{mark}\"\r\n\r\n\
         --text-{mark}\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Transfer-Encoding: base64\r\n\r\n{}\r\n\
         --text-{mark}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Transfer-Encoding: base64\r\n\r\n{}\r\n\
         --text-{mark}--\r\n",
        in_lines(plain.as_bytes()),
        in_lines(html.as_bytes()),
    );
    if files.is_empty() {
        out.push_str(&both);
        return out;
    }
    let _ = write!(
        out,
        "Content-Type: multipart/mixed; boundary=\"file-{mark}\"\r\n\r\n--file-{mark}\r\n{both}"
    );
    for (name, media, bytes) in files {
        let _ = write!(
            out,
            "\r\n--file-{mark}\r\nContent-Type: {media}; name=\"{name}\"\r\nContent-Disposition: attachment; filename=\"{name}\"\r\nContent-Transfer-Encoding: base64\r\n\r\n{}\r\n",
            in_lines(bytes)
        );
    }
    let _ = write!(out, "--file-{mark}--\r\n");
    out
}

/// A way through a town: longitude, latitude and height, a step at a time.
fn walk(facts: &Facts, count: usize) -> Vec<(f64, f64, f64)> {
    let town = facts.place.town();
    let (mut east, mut north) = (
        between(-0.01, 0.01) + town.center.1,
        between(-0.01, 0.01) + town.center.0,
    );
    let (mut way, mut height) = (between(0.0, std::f64::consts::TAU), between(5.0, 220.0));
    (0..count.max(2))
        .map(|_| {
            way += between(-0.5, 0.5);
            east = way.cos().mul_add(0.0004, east);
            north = way.sin().mul_add(0.0003, north);
            height = (height + between(-1.5, 1.5)).max(0.0);
            let round = |number: f64, by: f64| (number * by).round() / by;
            (round(east, 1e6), round(north, 1e6), round(height, 10.0))
        })
        .collect()
}

pub(super) fn geojson(facts: &Facts, count: usize) -> String {
    let places = records(
        facts,
        &["places", "locations", "stores", "items"],
        count,
        |own, _| {
            let of = |names: &[&str]| own.number(names);
            let near = walk(facts, 2).last().copied().unwrap_or_default();
            let point = [
                of(&["longitude", "lng", "lon"]).unwrap_or(near.0),
                of(&["latitude", "lat"]).unwrap_or(near.1),
            ];
            let named = if own.data().is_object() {
                own.data().clone()
            } else {
                json!({
                    "name": facts.firm(),
                    "address": facts.place.street_address(),
                    "category": facts.trade.name,
                })
            };
            json!({
                "type": "Feature",
                "geometry": { "type": "Point", "coordinates": point },
                "properties": named,
            })
        },
    );
    format!(
        "{:#}\n",
        json!({ "type": "FeatureCollection", "features": places })
    )
}

pub(super) fn gpx(facts: &Facts, count: usize) -> String {
    let start = facts.today.at(7, 30, 0, 0);
    let mut out = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<gpx version=\"1.1\" creator=\"ferrimock\" xmlns=\"http://www.topografix.com/GPX/1/1\">\n<trk><name>Morning run, {}</name><trkseg>\n",
        xml(facts.place.town().city)
    );
    for (at, (east, north, height)) in walk(facts, count).into_iter().enumerate() {
        let seconds = i64::try_from(at).unwrap_or(0) * 12;
        let when = start.checked_add(seconds.seconds()).unwrap_or(start);
        let _ = writeln!(
            out,
            "<trkpt lat=\"{north}\" lon=\"{east}\"><ele>{height}</ele><time>{}</time></trkpt>",
            when.strftime("%Y-%m-%dT%H:%M:%SZ")
        );
    }
    out.push_str("</trkseg></trk>\n</gpx>\n");
    out
}

pub(super) fn kml(facts: &Facts, count: usize) -> String {
    let mut out = String::from(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<kml xmlns=\"http://www.opengis.net/kml/2.2\"><Document>\n",
    );
    for (east, north, _) in walk(facts, count) {
        let _ = writeln!(
            out,
            "<Placemark><name>{}</name><description>{}</description><Point><coordinates>{east},{north}</coordinates></Point></Placemark>",
            xml(&facts.firm()),
            xml(&facts.place.street_address())
        );
    }
    out.push_str("</Document></kml>\n");
    out
}

pub(super) fn subtitles(facts: &Facts, count: usize, is_web: bool) -> String {
    const TALK: [&str; 10] = [
        "We only have until Thursday.",
        "Then we start with the part that nobody likes.",
        "Has anybody told the others?",
        "They know. They have known for weeks.",
        "Look at this.\nIt was not there yesterday.",
        "Say that again, slowly.",
        "I left the key where you said.",
        "[a door closes]",
        "So that is what it was all about.",
        "Let's go. The last train is at eleven.",
    ];
    let given: Vec<String> = match facts.data() {
        Value::Array(held) => held.iter().filter_map(text_of).collect(),
        _ => Vec::new(),
    };
    let count = if given.is_empty() { count } else { given.len() };
    let point = if is_web { '.' } else { ',' };
    let clock = |at: u32| {
        format!(
            "{:02}:{:02}:{:02}{point}{:03}",
            at / 3_600_000,
            at / 60_000 % 60,
            at / 1000 % 60,
            at % 1000
        )
    };
    let mut out = String::from(if is_web { "WEBVTT\n\n" } else { "" });
    let mut at = whole(400, 1500);
    for number in 0..count {
        let text = given.get(number).map(String::as_str);
        let text = text
            .or_else(|| TALK.get(number % TALK.len()).copied())
            .unwrap_or("");
        // Fifteen letters a second is what people read.
        let long = (u32::try_from(text.len()).unwrap_or(20) * 66).clamp(1200, 6000);
        let _ = write!(
            out,
            "{}\n{} --> {}\n{text}\n\n",
            number + 1,
            clock(at),
            clock(at + long)
        );
        at += long + whole(120, 1800);
    }
    out
}

/// What a web server writes down of each request.
pub(super) fn log(facts: &Facts, count: usize) -> String {
    let start = facts.today.at(6, 0, 0, 0);
    let mut seconds = 0;
    let mut out = String::new();
    let visitors: Vec<(String, String)> = (0..6)
        .map(|_| (internet::fake_ipv4(), internet::fake_user_agent()))
        .collect();
    for _ in 0..count {
        seconds += i64::from(whole(0, 40));
        let when = start.checked_add(seconds.seconds()).unwrap_or(start);
        let (method, path) = some(
            &[
                ("GET", "/"),
                ("GET", "/products"),
                ("GET", "/products/42"),
                ("GET", "/assets/app.js"),
                ("GET", "/favicon.ico"),
                ("POST", "/api/login"),
                ("POST", "/api/orders"),
                ("GET", "/api/orders?page=2"),
                ("DELETE", "/api/cart/3"),
            ],
            1,
        )
        .first()
        .copied()
        .unwrap_or(("GET", "/"));
        let status = match (whole(1, 40), method) {
            (1, _) => 500,
            (2..=3, _) => 404,
            (4, _) => 302,
            (5, "POST") => 422,
            (_, "POST") => 201,
            (_, "DELETE") => 204,
            _ => 200,
        };
        let size = if status == 204 { 0 } else { whole(180, 48_000) };
        let (address, agent) = some(&visitors.iter().collect::<Vec<_>>(), 1)
            .first()
            .map_or(("192.0.2.1", "-"), |(address, agent)| {
                (address.as_str(), agent.as_str())
            });
        let _ = writeln!(
            out,
            "{address} - - [{}] \"{method} {path} HTTP/1.1\" {status} {size} \"-\" \"{agent}\"",
            when.strftime("%d/%b/%Y:%H:%M:%S +0000"),
        );
    }
    out
}

/// Whether the caller's data is about somebody or something of one's own.
pub(super) fn title_of(facts: &Facts) -> Option<String> {
    field(facts.data(), "subject")
        .or_else(|| field(facts.data(), "title"))
        .and_then(text_of)
}
