//! Tables that know what is in their columns, and every way to write one.

use std::fmt::Write as _;

use jiff::civil::Date;
use serde_json::{Map, Value, json};

use super::office::{envelope, relations};
use super::pieces::xml;
use super::zip::Zip;
use crate::fake_data::matter::{self, Facts, between, cents, digits, pick, some, whole, word};
use crate::fake_data::{contact, records};

#[derive(Debug, Clone, PartialEq)]
pub(super) enum Cell {
    Empty,
    Text(String),
    Number(f64),
    Money(f64),
    Day(Date),
    Flag(bool),
}

impl Cell {
    fn json(&self) -> Value {
        match self {
            Self::Empty => Value::Null,
            Self::Text(text) => json!(text),
            Self::Number(number) | Self::Money(number) => {
                // A whole number is written as one.
                if number.fract() == 0.0 && number.abs() < 9e15 {
                    json!(*number as i64)
                } else {
                    json!(number)
                }
            }
            Self::Day(day) => json!(day.to_string()),
            Self::Flag(flag) => json!(flag),
        }
    }

    fn plain(&self) -> String {
        match self {
            Self::Empty => String::new(),
            Self::Text(text) => text.clone(),
            Self::Money(amount) => format!("{amount:.2}"),
            Self::Number(number) => format!("{number}"),
            Self::Day(day) => day.to_string(),
            Self::Flag(flag) => flag.to_string(),
        }
    }

    /// What the caller has, for what it is.
    fn of(name: &str, value: &Value) -> Self {
        const AMOUNTS: [&str; 9] = [
            "price", "total", "amount", "cost", "revenue", "balance", "subtotal", "tax", "fee",
        ];
        let name = name.to_lowercase();
        match value {
            Value::Null => Self::Empty,
            Value::Bool(flag) => Self::Flag(*flag),
            Value::Number(number) => {
                let number = number.as_f64().unwrap_or(0.0);
                if AMOUNTS.iter().any(|amount| name.ends_with(amount)) {
                    Self::Money(number)
                } else {
                    Self::Number(number)
                }
            }
            Value::String(text) => match text.parse::<Date>() {
                Ok(day) if text.len() == 10 => Self::Day(day),
                _ => Self::Text(text.clone()),
            },
            nested => Self::Text(nested.to_string()),
        }
    }
}

#[derive(Debug, Clone, Default)]
pub(super) struct Sheet {
    pub name: String,
    pub columns: Vec<String>,
    pub rows: Vec<Vec<Cell>>,
}

/// The subjects that a table can be about.
pub const SUBJECTS: [&str; 7] = [
    "orders",
    "customers",
    "products",
    "transactions",
    "employees",
    "inventory",
    "measurements",
];

fn text(held: impl Into<String>) -> Cell {
    Cell::Text(held.into())
}

/// Tables of the caller's own records, or of `rows` made up ones.
pub(super) fn sheets(facts: &Facts, subject: Option<&str>, rows: Option<usize>) -> Vec<Sheet> {
    match facts.data() {
        Value::Array(held) => vec![given("Data", held)],
        Value::Object(held) => {
            let lists: Vec<Sheet> = held
                .iter()
                .filter_map(|(name, held)| Some((name, held.as_array()?)))
                .filter(|(_, held)| held.iter().all(Value::is_object))
                .map(|(name, held)| given(name, held))
                .collect();
            if lists.is_empty() {
                vec![given("Data", std::slice::from_ref(facts.data()))]
            } else {
                lists
            }
        }
        _ => made(facts, subject.unwrap_or("orders"), rows.unwrap_or(40)),
    }
}

fn given(name: &str, held: &[Value]) -> Sheet {
    let mut columns: Vec<String> = Vec::new();
    for record in held.iter().filter_map(Value::as_object) {
        for name in record.keys() {
            if !columns.contains(name) {
                columns.push(name.clone());
            }
        }
    }
    if columns.is_empty() {
        columns.push("value".into());
    }
    let rows = held
        .iter()
        .map(|record| {
            columns
                .iter()
                .map(|name| match record {
                    Value::Object(record) => record
                        .get(name)
                        .map_or(Cell::Empty, |value| Cell::of(name, value)),
                    value => Cell::of(name, value),
                })
                .collect()
        })
        .collect();
    Sheet {
        name: name.to_string(),
        columns,
        rows,
    }
}

fn made(facts: &Facts, subject: &str, count: usize) -> Vec<Sheet> {
    let sheet = |name: &str, columns: &[&str], rows: Vec<Vec<Cell>>| Sheet {
        name: name.to_string(),
        columns: columns.iter().map(|name| (*name).to_string()).collect(),
        rows,
    };
    let mail = |name: &str| {
        let (first, last) = name.split_once(' ').unwrap_or((name, ""));
        contact::fake_email_of(first, last)
    };
    match subject {
        "customers" => {
            let rows = (0..count).map(|at| {
                let name = facts.person();
                let town = facts.place.town();
                vec![
                    text(format!("C-{:05}", 10_001 + at)),
                    text(name.clone()),
                    text(mail(&name)),
                    text(facts.place.phone()),
                    text(facts.place.street_address()),
                    text(town.city),
                    Cell::Day(facts.days_ago(whole(1, 1500))),
                    Cell::Number(f64::from(whole(0, 48))),
                    Cell::Flag(whole(1, 8) > 1),
                ]
            });
            let columns = [
                "id",
                "name",
                "email",
                "phone",
                "address",
                "city",
                "customer_since",
                "orders",
                "active",
            ];
            vec![sheet("Customers", &columns, rows.collect())]
        }
        "products" | "inventory" => {
            let has_stock = subject == "inventory";
            let rows = (0..count).map(|_| {
                let trade = matter::any_trade();
                let (name, low, high) = pick(trade.goods).unwrap_or(("Item", 1.0, 9.0));
                let price = facts.price(low, high);
                let mut row = vec![
                    text(records::fake_sku()),
                    text(name),
                    text(trade.name),
                    Cell::Money(price),
                ];
                if has_stock {
                    let held = f64::from(whole(0, 240));
                    row.extend([
                        text(format!(
                            "{}-{:02}",
                            word(&["A", "B", "C", "D"]),
                            whole(1, 40)
                        )),
                        Cell::Number(held),
                        Cell::Number(f64::from(whole(1, 8) * 5)),
                        Cell::Money(cents(price * held)),
                    ]);
                } else {
                    row.extend([
                        Cell::Number(f64::from(whole(30, 50)) / 10.0),
                        Cell::Flag(whole(1, 9) > 1),
                    ]);
                }
                row
            });
            let rows = rows.collect();
            vec![if has_stock {
                sheet(
                    "Inventory",
                    &[
                        "sku",
                        "name",
                        "category",
                        "price",
                        "shelf",
                        "in_stock",
                        "reorder_at",
                        "stock_value_total",
                    ],
                    rows,
                )
            } else {
                sheet(
                    "Products",
                    &["sku", "name", "category", "price", "rating", "available"],
                    rows,
                )
            }]
        }
        "transactions" => {
            let mut days: Vec<Date> = (0..count).map(|_| facts.days_ago(whole(0, 90))).collect();
            days.sort_unstable();
            let mut balance = facts.price(1500.0, 6000.0);
            let rows = days.into_iter().map(|day| {
                let is_in = whole(1, 9) == 1;
                let (what, amount) = if is_in {
                    ("Salary", between(1900.0, 3900.0))
                } else {
                    let (name, low, high) = pick(&[
                        ("Groceries", 9.0, 120.0),
                        ("Fuel", 30.0, 85.0),
                        ("Pharmacy", 5.0, 40.0),
                        ("Restaurant", 14.0, 95.0),
                        ("Rail ticket", 3.0, 70.0),
                        ("Electricity", 45.0, 130.0),
                        ("Books", 8.0, 45.0),
                    ])
                    .unwrap_or(("Groceries", 9.0, 120.0));
                    (name, -between(low, high))
                };
                let amount = cents(amount);
                balance = cents(balance + amount);
                vec![
                    text(format!("T-{}", digits(8))),
                    Cell::Day(day),
                    text(what),
                    Cell::Money(amount),
                    text(facts.money.code()),
                    Cell::Money(balance),
                ]
            });
            let columns = ["id", "date", "description", "amount", "currency", "balance"];
            vec![sheet("Transactions", &columns, rows.collect())]
        }
        "employees" => {
            let rows = (0..count).map(|at| {
                let name = facts.person();
                vec![
                    text(format!("E-{:04}", 1001 + at)),
                    text(name.clone()),
                    text(mail(&name)),
                    text(word(facts.trade.roles)),
                    text(facts.place.town().city),
                    Cell::Day(facts.days_ago(whole(20, 4000))),
                    Cell::Money(f64::from(whole(26, 118)) * 1000.0),
                ]
            });
            let columns = [
                "id",
                "name",
                "email",
                "role",
                "office",
                "hired",
                "salary_total",
            ];
            vec![sheet("Employees", &columns, rows.collect())]
        }
        "measurements" => {
            let (mut warm, mut damp) = (between(17.0, 23.0), between(35.0, 60.0));
            let rows = (0..count).map(|at| {
                warm = (warm + between(-0.4, 0.4)).clamp(12.0, 31.0);
                damp = (damp + between(-1.5, 1.5)).clamp(20.0, 90.0);
                let minutes = at * 15;
                let day = facts.days_ago(u32::try_from((count - at) / 96).unwrap_or(0));
                vec![
                    Cell::Day(day),
                    text(format!("{:02}:{:02}", minutes / 60 % 24, minutes % 60)),
                    text(word(&["hall", "roof", "cellar"])),
                    Cell::Number((warm * 10.0).round() / 10.0),
                    Cell::Number(damp.round()),
                ]
            });
            let columns = ["date", "time", "sensor", "temperature_c", "humidity"];
            vec![sheet("Measurements", &columns, rows.collect())]
        }
        _ => {
            let mut lines = Vec::new();
            let mut orders = Vec::new();
            for at in 0..count {
                let number = format!("ORD-{:05}", 20_001 + at);
                let name = facts.person();
                let mut total = 0.0;
                for (what, low, high) in some(facts.trade.goods, whole(1, 4) as usize) {
                    let (each, price) = (f64::from(whole(1, 4)), facts.price(low, high));
                    total = each.mul_add(price, total);
                    lines.push(vec![
                        text(number.clone()),
                        text(what),
                        Cell::Number(each),
                        Cell::Money(price),
                        Cell::Money(cents(each * price)),
                    ]);
                }
                orders.push(vec![
                    text(number),
                    Cell::Day(facts.days_ago(u32::try_from((count - at) / 3).unwrap_or(0))),
                    text(name.clone()),
                    text(mail(&name)),
                    text(word(&[
                        "paid", "paid", "shipped", "shipped", "open", "returned",
                    ])),
                    text(facts.money.code()),
                    Cell::Money(cents(total)),
                ]);
            }
            let columns = [
                "id", "date", "customer", "email", "status", "currency", "total",
            ];
            vec![
                sheet("Orders", &columns, orders),
                sheet(
                    "Lines",
                    &["order_id", "item", "quantity", "price", "total"],
                    lines,
                ),
            ]
        }
    }
}

fn first(sheets: &[Sheet]) -> Sheet {
    sheets.first().cloned().unwrap_or_default()
}

fn delimited(sheet: &Sheet, mark: char) -> String {
    let quoted = |held: &str| {
        if held.contains([mark, '"', '\n', '\r']) {
            format!("\"{}\"", held.replace('"', "\"\""))
        } else {
            held.to_string()
        }
    };
    let mark = mark.to_string();
    let mut out = String::new();
    let head: Vec<String> = sheet.columns.iter().map(|name| quoted(name)).collect();
    let _ = write!(out, "{}\r\n", head.join(&mark));
    for row in &sheet.rows {
        let cells: Vec<String> = row.iter().map(|cell| quoted(&cell.plain())).collect();
        let _ = write!(out, "{}\r\n", cells.join(&mark));
    }
    out
}

fn objects(sheet: &Sheet) -> Vec<Value> {
    sheet
        .rows
        .iter()
        .map(|row| {
            let held: Map<String, Value> = sheet
                .columns
                .iter()
                .cloned()
                .zip(row.iter().map(Cell::json))
                .collect();
            Value::Object(held)
        })
        .collect()
}

/// A name that a tag, a table or a column can have.
fn plain_name(name: &str) -> String {
    let name: String = name
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect();
    if name.starts_with(|c: char| c.is_ascii_digit()) || name.is_empty() {
        format!("_{name}")
    } else {
        name
    }
}

fn sql(sheets: &[Sheet]) -> String {
    let mut out = String::from("BEGIN;\n");
    for sheet in sheets {
        let table = plain_name(&sheet.name).to_lowercase();
        let columns: Vec<String> = sheet.columns.iter().map(|name| plain_name(name)).collect();
        let kinds: Vec<String> = columns
            .iter()
            .enumerate()
            .map(|(at, name)| {
                let held = sheet.rows.iter().filter_map(|row| row.get(at));
                let kind = match held.into_iter().find(|cell| **cell != Cell::Empty) {
                    Some(Cell::Number(_)) => "NUMERIC",
                    Some(Cell::Money(_)) => "NUMERIC(12, 2)",
                    Some(Cell::Day(_)) => "DATE",
                    Some(Cell::Flag(_)) => "BOOLEAN",
                    _ => "TEXT",
                };
                format!("  \"{name}\" {kind}")
            })
            .collect();
        let _ = writeln!(
            out,
            "\nCREATE TABLE \"{table}\" (\n{}\n);",
            kinds.join(",\n")
        );
        for part in sheet.rows.chunks(100) {
            let rows: Vec<String> = part
                .iter()
                .map(|row| {
                    let cells: Vec<String> = row
                        .iter()
                        .map(|cell| match cell {
                            Cell::Empty => "NULL".into(),
                            Cell::Number(_) | Cell::Money(_) => cell.plain(),
                            Cell::Flag(flag) => flag.to_string().to_uppercase(),
                            _ => format!("'{}'", cell.plain().replace('\'', "''")),
                        })
                        .collect();
                    format!("  ({})", cells.join(", "))
                })
                .collect();
            let names: Vec<String> = columns.iter().map(|name| format!("\"{name}\"")).collect();
            let _ = writeln!(
                out,
                "INSERT INTO \"{table}\" ({}) VALUES\n{};",
                names.join(", "),
                rows.join(",\n")
            );
        }
    }
    out.push_str("\nCOMMIT;\n");
    out
}

fn as_xml(sheets: &[Sheet]) -> String {
    let mut out = String::from("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<data>\n");
    for sheet in sheets {
        let table = plain_name(&sheet.name).to_lowercase();
        let one = table.strip_suffix('s').unwrap_or("row");
        let _ = writeln!(out, "  <{table}>");
        for row in &sheet.rows {
            let _ = writeln!(out, "    <{one}>");
            for (name, cell) in sheet.columns.iter().zip(row) {
                let name = plain_name(name);
                let _ = writeln!(out, "      <{name}>{}</{name}>", xml(&cell.plain()));
            }
            let _ = writeln!(out, "    </{one}>");
        }
        let _ = writeln!(out, "  </{table}>");
    }
    out.push_str("</data>\n");
    out
}

/// The tables in a format that is text, if it is one.
pub(super) fn written(format: &str, sheets: &[Sheet]) -> Option<String> {
    let several = || -> Value {
        if let [one] = sheets {
            return objects(one).into();
        }
        let held: Map<String, Value> = sheets
            .iter()
            .map(|sheet| (sheet.name.to_lowercase(), objects(sheet).into()))
            .collect();
        held.into()
    };
    Some(match format {
        "csv" => delimited(&first(sheets), ','),
        "tsv" => delimited(&first(sheets), '\t'),
        "json" => format!("{:#}\n", several()),
        "ndjson" => {
            let lines = objects(&first(sheets)).into_iter();
            lines.map(|line| line.to_string() + "\n").collect()
        }
        "yaml" => crate::yaml::to_string(&several()).unwrap_or_default(),
        "xml" => as_xml(sheets),
        "sql" => sql(sheets),
        _ => return None,
    })
}

/// `A`, `Z`, `AA`: what a spreadsheet calls a column.
fn letters(mut at: usize) -> String {
    let mut out = String::new();
    loop {
        out.insert(0, char::from(b'A' + u8::try_from(at % 26).unwrap_or(0)));
        if at < 26 {
            return out;
        }
        at = at / 26 - 1;
    }
}

pub(super) fn xlsx(sheets: &[Sheet], facts: &Facts, title: &str, accent: &str) -> Vec<u8> {
    const SPACE: &str = "http://schemas.openxmlformats.org/spreadsheetml/2006/main";
    const HEAD: &str = "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n";
    let mut zip = Zip::new(facts.today);
    let kind = "application/vnd.openxmlformats-officedocument.spreadsheetml";
    let mut types =
        format!("<Override PartName=\"/xl/styles.xml\" ContentType=\"{kind}.styles+xml\"/>");
    let mut links = vec![("rId1".to_string(), "styles", "styles.xml".to_string())];
    let mut order = String::new();
    let mut names = String::new();
    for (at, sheet) in sheets.iter().enumerate() {
        let number = at + 1;
        // What Excel refuses in the name of a sheet, or more than it takes.
        let name: String = sheet
            .name
            .chars()
            .map(|c| if "[]:*?/\\'".contains(c) { ' ' } else { c })
            .take(31)
            .collect();
        let _ = write!(
            types,
            "<Override PartName=\"/xl/worksheets/sheet{number}.xml\" ContentType=\"{kind}.worksheet+xml\"/>"
        );
        links.push((
            format!("rId{}", number + 1),
            "worksheet",
            format!("worksheets/sheet{number}.xml"),
        ));
        let _ = write!(
            order,
            "<sheet name=\"{}\" sheetId=\"{number}\" r:id=\"rId{}\"/>",
            xml(&name),
            number + 1
        );

        let last = letters(sheet.columns.len().saturating_sub(1));
        let end = sheet.rows.len() + 1;
        let _ = write!(
            names,
            "<definedName name=\"_xlnm._FilterDatabase\" localSheetId=\"{at}\" hidden=\"1\">'{}'!$A$1:${last}${end}</definedName>",
            xml(&name)
        );
        let mut rows = String::from("<row r=\"1\" ht=\"20\" customHeight=\"1\">");
        let written = |out: &mut String, place: String, style: u8, text: &str| {
            let _ = write!(
                out,
                "<c r=\"{place}\" s=\"{style}\" t=\"inlineStr\"><is><t xml:space=\"preserve\">{}</t></is></c>",
                xml(text)
            );
        };
        for (column, name) in sheet.columns.iter().enumerate() {
            written(&mut rows, format!("{}1", letters(column)), 1, name);
        }
        rows.push_str("</row>");
        for (row, cells) in sheet.rows.iter().enumerate() {
            let line = row + 2;
            let _ = write!(rows, "<row r=\"{line}\">");
            for (column, cell) in cells.iter().enumerate() {
                let place = format!("{}{line}", letters(column));
                match cell {
                    Cell::Empty => {}
                    Cell::Text(text) => written(&mut rows, place, 0, text),
                    Cell::Number(number) => {
                        let _ = write!(rows, "<c r=\"{place}\"><v>{number}</v></c>");
                    }
                    Cell::Money(amount) => {
                        let _ = write!(rows, "<c r=\"{place}\" s=\"2\"><v>{amount}</v></c>");
                    }
                    Cell::Day(day) => {
                        // Days since the last one of 1899, which is where Excel counts from.
                        let since = jiff::civil::date(1899, 12, 30)
                            .until((jiff::Unit::Day, *day))
                            .map_or(0, |span| span.get_days());
                        let _ = write!(rows, "<c r=\"{place}\" s=\"3\"><v>{since}</v></c>");
                    }
                    Cell::Flag(flag) => {
                        let _ = write!(
                            rows,
                            "<c r=\"{place}\" t=\"b\"><v>{}</v></c>",
                            u8::from(*flag)
                        );
                    }
                }
            }
            rows.push_str("</row>");
        }
        let column = |at: usize| sheet.rows.iter().filter_map(move |row| row.get(at));
        // A sum under each amount, but not under a balance, which is one already.
        let sums: Vec<(usize, f64)> = (0..sheet.columns.len())
            .filter(|at| {
                let name = sheet.columns.get(*at).map_or("", String::as_str);
                name.ends_with("total") || name.ends_with("amount")
            })
            .filter(|at| column(*at).any(|cell| matches!(cell, Cell::Money(_))))
            .map(|at| {
                let sum = column(at).map(|cell| {
                    if let Cell::Money(held) = cell {
                        *held
                    } else {
                        0.0
                    }
                });
                (at, cents(sum.sum()))
            })
            .collect();
        if !sums.is_empty() && !sheet.rows.is_empty() {
            let line = end + 1;
            let _ = write!(rows, "<row r=\"{line}\">");
            if sums.iter().all(|(at, _)| *at > 0) {
                written(&mut rows, format!("A{line}"), 4, "Total");
            }
            for (at, sum) in &sums {
                let name = letters(*at);
                let _ = write!(
                    rows,
                    "<c r=\"{name}{line}\" s=\"5\"><f>SUM({name}2:{name}{end})</f><v>{sum}</v></c>"
                );
            }
            rows.push_str("</row>");
        }
        let mut widths = String::new();
        for (at, name) in sheet.columns.iter().enumerate() {
            let wide = column(at)
                .take(200)
                .map(|cell| cell.plain().chars().count())
                .max();
            let wide = wide.unwrap_or(0).max(name.chars().count()).clamp(6, 60) + 4;
            let _ = write!(
                widths,
                "<col min=\"{0}\" max=\"{0}\" width=\"{wide}\" customWidth=\"1\"/>",
                at + 1
            );
        }
        zip.add(
            &format!("xl/worksheets/sheet{number}.xml"),
            format!(
                "{HEAD}<worksheet xmlns=\"{SPACE}\"><sheetViews><sheetView workbookViewId=\"0\"{}><pane ySplit=\"1\" topLeftCell=\"A2\" activePane=\"bottomLeft\" state=\"frozen\"/></sheetView></sheetViews><cols>{widths}</cols><sheetData>{rows}</sheetData><autoFilter ref=\"A1:{last}{end}\"/></worksheet>",
                if at == 0 { " tabSelected=\"1\"" } else { "" }
            ),
        );
    }
    envelope(
        &mut zip,
        ("xl/workbook.xml", &format!("{kind}.sheet.main+xml")),
        &types,
        &[("dc:title", title), ("dc:creator", &facts.person())],
        facts.today,
    );
    zip.add(
        "xl/workbook.xml",
        format!("{HEAD}<workbook xmlns=\"{SPACE}\" xmlns:r=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships\"><bookViews><workbookView/></bookViews><sheets>{order}</sheets><definedNames>{names}</definedNames></workbook>"),
    );
    zip.add("xl/_rels/workbook.xml.rels", relations(&links));
    let money = xml(&facts.money.pattern());
    let edge = "<left/><right/><top/><bottom/><diagonal/>";
    let ways: String = [(0, 0, 0), (0, 1, 2), (164, 0, 0), (14, 0, 0), (0, 2, 0), (164, 2, 0)]
        .iter()
        .map(|(number, font, fill)| {
            format!("<xf numFmtId=\"{number}\" fontId=\"{font}\" fillId=\"{fill}\" borderId=\"0\" xfId=\"0\" applyNumberFormat=\"1\" applyFont=\"1\" applyFill=\"1\"/>")
        })
        .collect::<Vec<_>>()
        .concat();
    zip.add(
        "xl/styles.xml",
        format!(
            "{HEAD}<styleSheet xmlns=\"{SPACE}\"><numFmts count=\"1\"><numFmt numFmtId=\"164\" formatCode=\"{money}\"/></numFmts>\
             <fonts count=\"3\"><font><sz val=\"11\"/><name val=\"Calibri\"/></font><font><b/><sz val=\"11\"/><color rgb=\"FFFFFFFF\"/><name val=\"Calibri\"/></font><font><b/><sz val=\"11\"/><name val=\"Calibri\"/></font></fonts>\
             <fills count=\"3\"><fill><patternFill patternType=\"none\"/></fill><fill><patternFill patternType=\"gray125\"/></fill><fill><patternFill patternType=\"solid\"><fgColor rgb=\"FF{accent}\"/></patternFill></fill></fills>\
             <borders count=\"1\"><border>{edge}</border></borders><cellStyleXfs count=\"1\"><xf numFmtId=\"0\" fontId=\"0\" fillId=\"0\" borderId=\"0\"/></cellStyleXfs>\
             <cellXfs count=\"6\">{ways}</cellXfs><cellStyles count=\"1\"><cellStyle name=\"Normal\" xfId=\"0\" builtinId=\"0\"/></cellStyles></styleSheet>"
        ),
    );
    zip.finish()
}
