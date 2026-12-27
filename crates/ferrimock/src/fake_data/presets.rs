//! What each kind of document says.
//!
//! A preset is read by people who test an upload, a parser or a preview. It
//! has to hold up when they look at it: the lines make the total, the dates
//! follow each other, a clause says something, and a patient is not born last
//! week.

use jiff::ToSpan as _;
use serde_json::Value;

use super::document::PdfPreset;
use super::identifiers;
use super::matter::{self, Facts, Line, Order, between, cents, digits, some, text_of, whole, word};
use super::pdf::{
    self, Align, Block, Chart, ChartKind, Face, Family, Meta, Orientation, Rgb, Table,
};

/// The furniture and blocks a preset chose, before the caller overrides it.
pub(super) struct Composition {
    pub blocks: Vec<Block>,
    pub header: Option<String>,
    pub footer: Option<String>,
    pub orientation: Orientation,
    pub family: Family,
    /// A receipt, a certificate and a one-page letter are not paginated.
    pub page_numbers: bool,
    pub meta: Meta,
}

impl Composition {
    pub fn new(blocks: Vec<Block>) -> Self {
        Self {
            blocks,
            header: None,
            footer: None,
            orientation: Orientation::Portrait,
            family: Family::Helvetica,
            page_numbers: true,
            meta: Meta::default(),
        }
    }

    fn titled(mut self, title: impl Into<String>, subject: &str) -> Self {
        self.meta.title = Some(title.into());
        self.meta.subject = Some(subject.to_string());
        self
    }

    fn between(mut self, header: impl Into<String>, footer: impl Into<String>) -> Self {
        let kept = |text: String| (!text.is_empty()).then_some(text);
        self.header = kept(header.into());
        self.footer = kept(footer.into());
        self
    }
}

pub(super) fn compose(preset: PdfPreset, facts: Facts, accent: Rgb) -> Composition {
    match preset {
        PdfPreset::Plain => plain(&facts),
        PdfPreset::Record => record(&facts),
        PdfPreset::Invoice => invoice(&facts, Bill::Invoice),
        PdfPreset::Quote => invoice(&facts, Bill::Quote),
        PdfPreset::CreditNote => invoice(&facts, Bill::Credit),
        PdfPreset::Contract => contract(&facts),
        PdfPreset::Report => report(&facts, accent),
        PdfPreset::Letter => letter(&facts),
        PdfPreset::Resume => resume(&facts),
        PdfPreset::Payslip => payslip(&facts),
        PdfPreset::Statement => statement(&facts, accent),
        PdfPreset::Receipt => receipt(&facts.in_trade("Catering")),
        PdfPreset::Menu => menu(&facts.in_trade("Catering")),
        PdfPreset::PurchaseOrder => purchase_order(&facts),
        PdfPreset::Form => form(&facts),
        PdfPreset::Memo => memo(&facts),
        PdfPreset::Minutes => minutes(&facts),
        PdfPreset::Newsletter => newsletter(&facts),
        PdfPreset::Manual => manual(&facts, accent),
        PdfPreset::Certificate => certificate(&facts),
        PdfPreset::Timesheet => timesheet(&facts),
        PdfPreset::PackingSlip => packing_slip(&facts),
        PdfPreset::LabReport => lab_report(&facts),
        PdfPreset::Prescription => prescription(&facts.in_trade("Healthcare")),
        PdfPreset::Nda => nda(&facts),
        PdfPreset::Policy => policy(&facts),
        PdfPreset::Slides => slides(&facts, accent),
        PdfPreset::Paper => paper(&facts, accent),
        PdfPreset::Book => book(&facts),
        PdfPreset::Itinerary => itinerary(&facts),
        PdfPreset::Ticket => ticket(&facts),
    }
}

// ----- The parts they are made of -----

fn heading(text: impl Into<String>, level: u8) -> Block {
    Block::Heading {
        text: text.into(),
        level,
    }
}

fn say(text: impl Into<String>) -> Block {
    Block::Paragraph(text.into())
}

fn small(text: impl Into<String>, align: Align) -> Block {
    Block::Styled {
        text: text.into(),
        face: Face::REGULAR,
        size: 9.0,
        color: Rgb::MUTED,
        align,
    }
}

fn large(text: impl Into<String>, size: f64, align: Align) -> Block {
    Block::Styled {
        text: text.into(),
        face: Face::BOLD,
        size,
        color: Rgb::TEXT,
        align,
    }
}

fn pairs<const N: usize>(held: [(&str, String); N]) -> Block {
    Block::KeyValues(
        held.into_iter()
            .filter(|(_, value)| !value.is_empty())
            .map(|(label, value)| (label.to_string(), value))
            .collect(),
    )
}

fn list(items: impl IntoIterator<Item = String>) -> Block {
    Block::List {
        items: items.into_iter().collect(),
        ordered: false,
    }
}

fn numbered(items: impl IntoIterator<Item = String>) -> Block {
    Block::List {
        items: items.into_iter().collect(),
        ordered: true,
    }
}

fn note(title: &str, body: impl Into<String>) -> Block {
    Block::Callout {
        title: Some(title.to_string()),
        body: body.into(),
        tint: Rgb::gray(0.955),
    }
}

/// `columns` are a name, how wide it is, and whether it holds numbers.
fn table(columns: &[(&str, f64, bool)], rows: Vec<Vec<String>>) -> Table {
    let mut table = Table::new(
        columns
            .iter()
            .map(|(name, ..)| (*name).to_string())
            .collect(),
        rows,
    );
    table.weights = columns.iter().map(|(_, weight, _)| *weight).collect();
    table.align = columns
        .iter()
        .map(|(.., is_number)| {
            if *is_number {
                Align::Right
            } else {
                Align::Left
            }
        })
        .collect();
    table.zebra = true;
    table
}

const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

/// The names of the last `count` months, up to the one before `facts.today`.
fn last_months(facts: &Facts, count: usize) -> Vec<String> {
    let this = usize::try_from(facts.today.month()).unwrap_or(1) - 1;
    (0..count)
        .map(|at| {
            let back = count - at;
            let month = (this + 12 * (back / 12 + 1) - back) % 12;
            MONTHS.get(month).copied().unwrap_or("Jan").to_string()
        })
        .collect()
}

/// Figures that go somewhere, as those of a business do, and do not jump about.
fn trend(count: usize, start: f64, growth: f64, noise: f64) -> Vec<f64> {
    let mut level = start;
    (0..count)
        .map(|_| {
            let held = level * between(1.0 - noise, 1.0 + noise);
            level *= 1.0 + growth;
            held.round()
        })
        .collect()
}

fn chart(
    kind: ChartKind,
    title: impl Into<String>,
    labels: Vec<String>,
    values: Vec<f64>,
    accent: Rgb,
) -> Block {
    Block::Chart(Chart {
        kind,
        title: Some(title.into()),
        labels,
        values,
        height: 150.0,
        accent,
    })
}

// ----- What is bought and sold -----

#[derive(Clone, Copy, PartialEq, Eq)]
enum Bill {
    Invoice,
    Quote,
    Credit,
}

fn order_table(facts: &Facts, order: &Order) -> Block {
    let row = |line: &Line| {
        vec![
            line.name.clone(),
            line.count(),
            facts.money.of(line.price),
            facts.money.of(line.total()),
        ]
    };
    Block::Table(table(
        &[
            ("Description", 3.2, false),
            ("Qty", 0.6, true),
            ("Unit price", 1.1, true),
            ("Amount", 1.1, true),
        ],
        order.lines.iter().map(row).collect(),
    ))
}

fn sums(facts: &Facts, order: &Order, total: &str) -> Block {
    let money = &facts.money;
    let when = |amount: f64, text: String| {
        if amount.abs() < 0.005 {
            String::new()
        } else {
            text
        }
    };
    let mut rows = vec![
        ("Subtotal".to_string(), money.of(order.subtotal())),
        (
            "Discount".to_string(),
            when(order.discount, money.of(-order.discount)),
        ),
        (
            "Shipping".to_string(),
            when(order.shipping, money.of(order.shipping)),
        ),
        (order.tax_name.clone(), money.of(order.tax)),
        (total.to_string(), money.of(order.total)),
    ];
    rows.retain(|(_, value)| !value.is_empty());
    let mut table = Table::new(
        Vec::new(),
        rows.into_iter()
            .map(|(label, value)| vec![String::new(), label, value])
            .collect(),
    );
    table.grid = false;
    table.weights = vec![3.0, 1.5, 1.3];
    table.align = vec![Align::Left, Align::Left, Align::Right];
    Block::Table(table)
}

fn invoice(facts: &Facts, bill: Bill) -> Composition {
    let (name, prefix) = match bill {
        Bill::Invoice => ("Invoice", "INV"),
        Bill::Quote => ("Quotation", "Q"),
        Bill::Credit => ("Credit note", "CN"),
    };
    let order = facts.order(prefix, 3, 7);
    let number = order.number.clone();
    let mut blocks = vec![
        heading(format!("{name} {number}"), 1),
        pairs([
            ("From", order.seller.block()),
            (
                if bill == Bill::Quote {
                    "Prepared for"
                } else {
                    "Billed to"
                },
                order.buyer.block(),
            ),
            ("Date", facts.short(order.issued)),
            (
                match bill {
                    Bill::Invoice => "Due",
                    Bill::Quote => "Valid until",
                    Bill::Credit => "Refers to",
                },
                if bill == Bill::Credit {
                    facts
                        .text(&["invoice", "invoice_number"])
                        .unwrap_or_else(|| format!("INV-{}", digits(6)))
                } else {
                    facts.short(order.due)
                },
            ),
            (
                "Status",
                facts
                    .text(&["status", "payment_status"])
                    .unwrap_or_default(),
            ),
        ]),
        Block::Spacer(6.0),
        order_table(facts, &order),
        sums(
            facts,
            &order,
            match bill {
                Bill::Invoice => "Total due",
                Bill::Quote => "Total",
                Bill::Credit => "Total credit",
            },
        ),
    ];
    blocks.push(match bill {
        Bill::Invoice => note(
            "Payment",
            format!(
                "Please pay {} by {} and quote {number}. Questions about this invoice: {}.",
                facts.money.of(order.total),
                facts.long(order.due),
                order.seller.email
            ),
        ),
        Bill::Quote => note(
            "Terms",
            format!(
                "Prices hold until {}. Work starts within ten working days of a written order.",
                facts.long(order.due)
            ),
        ),
        Bill::Credit => note(
            "Reason",
            "Goods returned in their original packaging. The amount is set against your next invoice, or paid back on request.",
        ),
    });
    if let Some(text) = facts.text(&["notes", "note", "comment", "memo"]) {
        blocks.push(note("Note", text));
    }
    if bill == Bill::Quote {
        blocks.push(Block::Signature(vec!["Accepted by".into(), "Date".into()]));
    }
    let seller = order.seller;
    Composition::new(blocks)
        .titled(format!("{name} {number}"), name)
        .between(
            seller.name.clone(),
            format!("{} - {}", seller.name, seller.email),
        )
}

fn receipt(facts: &Facts) -> Composition {
    let order = facts.order("R", 2, 6);
    let merchant = order.seller.name.clone();
    let rows = order.lines.iter().map(|line| {
        let count = line.count();
        let name = if count == "1" {
            line.name.clone()
        } else {
            format!("{count} x {}", line.name)
        };
        vec![name, facts.money.of(line.total())]
    });
    let mut items = Table::new(Vec::new(), rows.collect());
    items.grid = false;
    items.weights = vec![3.0, 1.0];
    items.align = vec![Align::Left, Align::Right];

    let mut composition = Composition::new(vec![
        large(merchant, 15.0, Align::Center),
        small(order.seller.address.join(", "), Align::Center),
        small(
            format!(
                "{} {:02}:{:02}   Till {}   No. {}",
                facts.short(order.issued),
                whole(8, 21),
                whole(0, 59),
                whole(1, 6),
                order.number
            ),
            Align::Center,
        ),
        Block::Rule,
        Block::Table(items),
        Block::Rule,
        sums(facts, &order, "TOTAL"),
        small(
            format!(
                "{} **** {}   Approved {}",
                word(&["Visa", "Mastercard", "Amex"]),
                digits(4),
                digits(6)
            ),
            Align::Center,
        ),
        Block::Spacer(8.0),
        small(
            "Thank you. Goods can be returned within 28 days with this receipt.",
            Align::Center,
        ),
    ])
    .titled(format!("Receipt {}", order.number), "Receipt");
    composition.family = Family::Courier;
    composition.page_numbers = false;
    composition
}

fn purchase_order(facts: &Facts) -> Composition {
    let order = facts.order("PO", 4, 8);
    let number = order.number.clone();
    let rows = order.lines.iter().enumerate().map(|(at, line)| {
        vec![
            (at + 1).to_string(),
            line.sku.clone(),
            line.name.clone(),
            line.count(),
            facts.money.of(line.price),
            facts.money.of(line.total()),
        ]
    });
    let buyer = facts.firm();
    Composition::new(vec![
        heading(format!("Purchase order {number}"), 1),
        pairs([
            ("Buyer", buyer.clone()),
            ("Supplier", order.seller.block()),
            ("Deliver to", facts.address().join(", ")),
            ("Ordered", facts.short(order.issued)),
            ("Required by", facts.short(order.due)),
            ("Delivery terms", "DAP, duties paid".into()),
        ]),
        Block::Spacer(6.0),
        Block::Table(table(
            &[
                ("Line", 0.5, true),
                ("Part no.", 1.1, false),
                ("Description", 2.8, false),
                ("Qty", 0.6, true),
                ("Unit price", 1.1, true),
                ("Amount", 1.1, true),
            ],
            rows.collect(),
        )),
        sums(facts, &order, "Order total"),
        note(
            "Conditions",
            format!("Quote {number} on the delivery note and the invoice. Tell us before you deliver in parts or after the date above."),
        ),
        Block::Signature(vec!["Authorised by".into()]),
    ])
    .titled(format!("Purchase order {number}"), "Purchase order")
    .between(format!("{buyer} - {number}"), "")
}

fn packing_slip(facts: &Facts) -> Composition {
    let order = facts.order("ORD", 4, 8);
    let shipment = facts
        .text(&["shipment", "shipment_id", "tracking_number"])
        .unwrap_or_else(|| format!("SHP-{}", digits(7)));
    let mut open = 0.0;
    let mut weight = 0.0;
    let rows: Vec<Vec<String>> = order
        .lines
        .iter()
        .map(|line| {
            // Most of it is there, and one thing now and then is not.
            let missing = if whole(0, 5) == 0 {
                1.0_f64.min(line.quantity)
            } else {
                0.0
            };
            open += missing;
            weight = line.quantity.mul_add(between(0.2, 4.0), weight);
            vec![
                line.sku.clone(),
                line.name.clone(),
                line.count(),
                format!("{:.0}", line.quantity - missing),
                if missing > 0.0 {
                    "1".into()
                } else {
                    "-".into()
                },
            ]
        })
        .collect();
    Composition::new(vec![
        heading(format!("Packing slip {shipment}"), 1),
        pairs([
            ("Order", order.number),
            ("Ship to", order.buyer.block()),
            ("From", order.seller.name),
            (
                "Carrier",
                word(&["Parcel Post", "Northline Express", "City Couriers"]).into(),
            ),
            (
                "Tracking",
                format!("{}{}", word(&["NL", "PX", "CC"]), digits(12)),
            ),
            ("Packed", facts.short(facts.today)),
            ("Parcels", format!("{} of 1, {weight:.1} kg", 1)),
        ]),
        Block::Spacer(6.0),
        Block::Table(table(
            &[
                ("SKU", 1.1, false),
                ("Item", 3.0, false),
                ("Ordered", 0.8, true),
                ("Packed", 0.8, true),
                ("To follow", 0.8, true),
            ],
            rows,
        )),
        say(if open > 0.0 {
            "What is to follow is sent as soon as it is in stock, at no extra cost."
        } else {
            "Everything you ordered is in this parcel."
        }),
        small(
            "This is not an invoice. Check the contents against this slip within three days.",
            Align::Left,
        ),
    ])
    .titled(format!("Packing slip {shipment}"), "Packing slip")
    .between(shipment, "")
}

/// A name, what is in it, and from what price to what.
type Dish = (&'static str, &'static str, f64, f64);

fn menu(facts: &Facts) -> Composition {
    const COURSES: [(&str, &[Dish]); 4] = [
        (
            "To start",
            &[
                ("Tomato soup", "basil oil, toasted sourdough", 6.0, 9.0),
                ("Burrata", "roasted peppers, hazelnut", 9.0, 13.0),
                ("Salt-baked beetroot", "goat's curd, walnuts (n)", 7.5, 11.0),
                ("Cured trout", "cucumber, dill, rye", 9.5, 14.0),
            ],
        ),
        (
            "Mains",
            &[
                (
                    "Grilled salmon",
                    "seasonal greens, lemon butter",
                    17.0,
                    24.0,
                ),
                (
                    "Braised beef cheek",
                    "celeriac, red wine, shallots",
                    19.0,
                    27.0,
                ),
                ("Mushroom risotto", "aged parmesan, thyme (v)", 14.0, 19.0),
                ("Half roast chicken", "potatoes, tarragon sauce", 16.0, 22.0),
                (
                    "Aubergine and chickpea stew",
                    "flatbread, yoghurt (v)",
                    13.0,
                    18.0,
                ),
            ],
        ),
        (
            "Desserts",
            &[
                ("Lemon tart", "crème fraîche", 6.0, 9.0),
                ("Chocolate mousse", "sea salt, olive oil", 6.5, 9.5),
                ("Three cheeses", "quince, oat biscuits", 9.0, 13.0),
            ],
        ),
        (
            "Drinks",
            &[
                ("House lager", "0.4 l", 4.5, 6.5),
                ("Glass of white", "Loire, 175 ml", 6.0, 9.0),
                ("Elderflower soda", "", 3.5, 5.0),
            ],
        ),
    ];
    let name = facts.seller().name;
    let mut blocks = vec![
        large(name.clone(), 26.0, Align::Center),
        small(
            word(&["Lunch and dinner", "Dinner menu", "Seasonal menu"]),
            Align::Center,
        ),
        Block::Spacer(10.0),
    ];
    for (course, dishes) in COURSES {
        blocks.push(heading(course, 2));
        let count = dishes.len().saturating_sub(1).max(3);
        let mut dishes = Table::new(
            Vec::new(),
            some(dishes, count)
                .into_iter()
                .map(|(dish, with, low, high)| {
                    let dish = if with.is_empty() {
                        dish.to_string()
                    } else {
                        format!("{dish} - {with}")
                    };
                    vec![dish, facts.money.of(facts.price(low, high))]
                })
                .collect(),
        );
        dishes.grid = false;
        dishes.weights = vec![5.0, 1.0];
        dishes.align = vec![Align::Left, Align::Right];
        blocks.push(Block::Table(dishes));
    }
    blocks.push(Block::Spacer(10.0));
    blocks.push(small(
        "(v) vegetarian  (n) contains nuts. Tell us about allergies before you order.",
        Align::Center,
    ));
    let mut composition = Composition::new(blocks).titled(format!("{name} - menu"), "Menu");
    composition.family = Family::Times;
    composition.page_numbers = false;
    composition
}

// ----- Money and work -----

fn payslip(facts: &Facts) -> Composition {
    let money = &facts.money;
    let employer = facts.seller();
    let employee = facts
        .text(&["employee", "name"])
        .unwrap_or_else(|| facts.person());
    let gross = facts
        .number(&["gross", "gross_pay", "salary"])
        .unwrap_or_else(|| facts.price(2600.0, 7800.0));
    let month = f64::from(facts.today.month());
    let overtime = if whole(0, 1) == 0 {
        0.0
    } else {
        cents(gross * 0.04)
    };
    let tax = cents((gross + overtime) * between(0.17, 0.27));
    let insurance = cents((gross + overtime) * 0.08);
    let pension = cents(gross * 0.05);
    let net = cents(gross + overtime - tax - insurance - pension);
    let row = |label: &str, amount: f64| {
        vec![
            label.to_string(),
            money.of(amount),
            money.of(cents(amount * month)),
        ]
    };
    let mut rows = vec![row("Basic pay", gross)];
    if overtime > 0.0 {
        rows.push(row("Overtime", overtime));
    }
    rows.extend([
        row("Income tax", -tax),
        row("Social insurance", -insurance),
        row("Pension", -pension),
        row("Net pay", net),
    ]);
    let period = facts.today.strftime("%B %Y").to_string();
    Composition::new(vec![
        heading(format!("Payslip - {period}"), 1),
        pairs([
            ("Employer", employer.name.clone()),
            ("Employee", employee.clone()),
            ("Job title", word(facts.trade.roles).into()),
            ("Payroll number", digits(6)),
            ("Paid on", facts.short(facts.today)),
        ]),
        Block::Spacer(6.0),
        Block::Table(table(
            &[
                ("", 2.4, false),
                ("This month", 1.2, true),
                ("This year", 1.2, true),
            ],
            rows,
        )),
        note(
            "Net pay",
            format!(
                "{} paid to the account ending in {}.",
                money.of(net),
                digits(4)
            ),
        ),
        small(
            "Keep this statement. It is your record of what was paid and deducted.",
            Align::Left,
        ),
    ])
    .titled(format!("Payslip {period} - {employee}"), "Payslip")
    .between(employer.name, "Confidential")
}

fn statement(facts: &Facts, accent: Rgb) -> Composition {
    const OUT: [(&str, f64, f64); 12] = [
        ("Groceries, Corner Market", 14.0, 96.0),
        ("Rent, standing order", 780.0, 1350.0),
        ("Electricity, direct debit", 48.0, 130.0),
        ("Coffee, Station Kiosk", 2.8, 6.4),
        ("Monthly rail pass", 62.0, 145.0),
        ("Phone and internet", 25.0, 59.0),
        ("Cash withdrawal", 20.0, 200.0),
        ("Pharmacy", 6.0, 38.0),
        ("Restaurant, The Mill", 24.0, 92.0),
        ("Book shop", 9.0, 41.0),
        ("Petrol station", 38.0, 84.0),
        ("Gym membership", 22.0, 48.0),
    ];
    let money = &facts.money;
    let bank = facts
        .text(&["bank", "bank_name"])
        .unwrap_or_else(|| format!("{} Bank", facts.place.town().city));
    let holder = facts.buyer();
    let mut balance = facts
        .number(&["opening_balance", "balance"])
        .unwrap_or_else(|| cents(between(900.0, 5200.0)));
    let opening = balance;
    let given = facts
        .given(&["transactions", "entries", "movements"])
        .and_then(Value::as_array)
        .cloned();
    let mut moves: Vec<(jiff::civil::Date, String, f64)> = if let Some(given) = given {
        given
            .iter()
            .map(|held| {
                let own = Facts::new(Some(facts.place.locale), Some(held.clone()));
                (
                    own.date(&["date", "created_at", "booked_at"])
                        .unwrap_or(facts.today),
                    own.text(&["description", "name", "merchant", "reference", "type"])
                        .unwrap_or_default(),
                    own.number(&["amount", "value"]).unwrap_or(0.0),
                )
            })
            .collect()
    } else {
        let mut made = vec![(
            facts.days_ago(whole(20, 28)),
            format!("Salary, {}", facts.firm()),
            cents(between(2100.0, 4300.0)),
        )];
        for _ in 0..whole(14, 22) {
            if let Some((name, low, high)) = matter::pick(&OUT) {
                // Nobody pays the rent twice a month.
                if low > 700.0 && made.iter().any(|(_, known, _)| known == name) {
                    continue;
                }
                made.push((
                    facts.days_ago(whole(1, 30)),
                    name.to_string(),
                    -cents(between(low, high)),
                ));
            }
        }
        made
    };
    moves.sort_by_key(|(date, ..)| *date);
    let mut line = vec![opening];
    let rows: Vec<Vec<String>> = moves
        .iter()
        .map(|(date, name, amount)| {
            balance = cents(balance + amount);
            line.push(balance);
            let of = |held: bool| {
                if held {
                    money.of(amount.abs())
                } else {
                    String::new()
                }
            };
            vec![
                facts.short(*date),
                name.clone(),
                of(*amount < 0.0),
                of(*amount >= 0.0),
                money.of(balance),
            ]
        })
        .collect();
    let first = moves.first().map_or(facts.today, |(date, ..)| *date);
    let last = moves.last().map_or(facts.today, |(date, ..)| *date);
    let labels = std::iter::once("Start".to_string())
        .chain(moves.iter().map(|(date, ..)| date.day().to_string()))
        .collect();
    Composition::new(vec![
        heading("Account statement", 1),
        pairs([
            ("Account holder", holder.block()),
            ("Account", format!("**** **** {}", digits(4))),
            (
                "Period",
                format!("{} to {}", facts.short(first), facts.short(last)),
            ),
            ("Opening balance", money.of(opening)),
            ("Closing balance", money.of(balance)),
        ]),
        Block::Spacer(6.0),
        Block::Table(table(
            &[
                ("Date", 1.0, false),
                ("Details", 2.8, false),
                ("Paid out", 1.0, true),
                ("Paid in", 1.0, true),
                ("Balance", 1.1, true),
            ],
            rows,
        )),
        chart(
            ChartKind::Line,
            "Balance over the period",
            labels,
            line,
            accent,
        ),
    ])
    .titled(format!("Statement - {}", holder.name), "Account statement")
    .between(
        bank.clone(),
        format!("{bank} is authorised and regulated. Report errors within 60 days."),
    )
}

fn timesheet(facts: &Facts) -> Composition {
    const DAYS: [&str; 7] = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];
    let person = facts
        .text(&["employee", "name", "user"])
        .unwrap_or_else(|| facts.person());
    let projects = some(facts.trade.projects, 4);
    let mut hours = vec![[0.0_f64; 7]; projects.len()];
    // A day has seven to nine hours, however many things were done in it.
    for day in 0..5 {
        let mut left = whole(14, 18);
        while left > 0 {
            let halves = whole(1, 9).min(left);
            let spent = f64::from(halves) / 2.0;
            let on = usize::try_from(whole(0, 3)).unwrap_or(0);
            if let Some(spent_on) = hours.get_mut(on).and_then(|row| row.get_mut(day)) {
                *spent_on += spent;
            }
            left -= halves;
        }
    }
    let show = |held: f64| {
        if held == 0.0 {
            "-".to_string()
        } else {
            format!("{held:.1}")
        }
    };
    let line = |name: &str, row: &[f64; 7]| {
        let mut cells = vec![name.to_string()];
        cells.extend(row.iter().copied().map(show));
        cells.push(show(row.iter().sum()));
        cells
    };
    let mut rows: Vec<Vec<String>> = projects
        .iter()
        .zip(&hours)
        .map(|(name, row)| line(name, row))
        .collect();
    let mut total = [0.0; 7];
    for row in &hours {
        for (sum, held) in total.iter_mut().zip(row) {
            *sum += held;
        }
    }
    rows.push(line("Total", &total));
    let mut columns = vec![("Project", 2.6, false)];
    columns.extend(DAYS.iter().map(|day| (*day, 0.7, true)));
    columns.push(("Total", 0.9, true));
    let weekday = i64::from(facts.today.weekday().to_sunday_zero_offset());
    let ending = facts
        .today
        .checked_sub(weekday.days())
        .unwrap_or(facts.today);
    let mut composition = Composition::new(vec![
        heading("Weekly timesheet", 1),
        pairs([
            ("Name", person.clone()),
            ("Job title", word(facts.trade.roles).into()),
            ("Week ending", facts.short(ending)),
            ("Approved by", facts.person()),
        ]),
        Block::Spacer(6.0),
        Block::Table(table(&columns, rows)),
        Block::Signature(vec!["Employee".into(), "Approver".into()]),
    ])
    .titled(format!("Timesheet - {person}"), "Timesheet")
    .between(facts.firm(), "");
    composition.orientation = Orientation::Landscape;
    composition
}

// ----- What is agreed -----

fn contract(facts: &Facts) -> Composition {
    let (supplier, customer) = (facts.seller(), facts.party_firm());
    let days = [14, 30, 45]
        .get(usize::try_from(whole(0, 2)).unwrap_or(1))
        .copied()
        .unwrap_or(30);
    let notice = whole(1, 3) * 30;
    let start = facts.days_ahead(whole(5, 30));
    let fee = facts.money.of(facts.price(4000.0, 28000.0).round());
    let clauses: [(&str, String); 10] = [
        ("Services", format!("The Supplier provides the services in Schedule 1 with reasonable skill and care, from {}. A change to them is agreed in writing before work on it starts.", facts.long(start))),
        ("Fees and payment", format!("The Customer pays {fee} per quarter, in advance. Invoices are due within {days} days. The Supplier may charge interest of 4% a year above the base rate on what is late.")),
        ("Term", format!("This agreement runs for twelve months and renews for the same period unless either party gives {notice} days' written notice before the end of a term.")),
        ("Customer's duties", "The Customer gives the Supplier the access, information and decisions that the services need, in time. Dates move by as long as those are missing.".into()),
        ("Confidentiality", "Each party keeps the other's confidential information secret, uses it for this agreement only, and returns or destroys it on request. This duty lasts for three years after the agreement ends.".into()),
        ("Data protection", "Where the Supplier processes personal data for the Customer, it does so on documented instructions, keeps the data secure, and reports a breach within 48 hours of finding it.".into()),
        ("Intellectual property", "Each party keeps what it had before. The Customer owns what is made for it under this agreement once it has paid for it.".into()),
        ("Liability", "Neither party is liable for loss of profit or for indirect loss. Each party's total liability in a contract year is limited to the fees paid in that year. Nothing here limits liability for death, injury or fraud.".into()),
        ("Termination", format!("Either party may end this agreement at once if the other commits a serious breach and does not put it right within {days} days of being told, or becomes insolvent.")),
        ("Governing law", format!("The law of {} applies, and its courts have jurisdiction.", the_country(facts.place.country))),
    ];
    let mut blocks = vec![
        heading("Master Services Agreement", 1),
        say(format!(
            "This agreement is made on {} between {} (the Supplier) and {} (the Customer).",
            facts.long(facts.today),
            supplier.block(),
            customer.block()
        )),
    ];
    clause_blocks(&mut blocks, clauses);
    blocks.push(heading("Schedule 1: Services", 2));
    blocks.push(list(
        some(facts.trade.projects, 4)
            .into_iter()
            .map(|name| format!("{name}: planning, delivery and support")),
    ));
    blocks.push(Block::Signature(vec![
        format!("For {}: {}", supplier.name, facts.person()),
        format!("For {}: {}", customer.name, facts.person()),
    ]));
    let mut composition = Composition::new(blocks)
        .titled("Master Services Agreement", "Contract")
        .between(
            "",
            format!("{} / {} - confidential", supplier.name, customer.name),
        );
    composition.family = Family::Times;
    composition
}

fn clause_blocks<const N: usize>(blocks: &mut Vec<Block>, clauses: [(&str, String); N]) {
    for (at, (title, text)) in clauses.into_iter().enumerate() {
        blocks.push(heading(format!("{}. {title}", at + 1), 3));
        blocks.push(say(text));
    }
}

fn nda(facts: &Facts) -> Composition {
    let (one, other) = (facts.seller(), facts.party_firm());
    let years = whole(2, 5);
    let purpose = word(facts.trade.projects).to_lowercase();
    let mut blocks = vec![
        heading("Mutual Non-Disclosure Agreement", 1),
        say(format!(
            "Dated {}, between {} and {}.",
            facts.long(facts.today),
            one.block(),
            other.block()
        )),
        heading("Background", 2),
        numbered([
            format!(
                "The parties are considering working together on the project \"{purpose}\" (the Purpose)."
            ),
            "For that they will show each other information that is not public.".into(),
            "Each wants to be sure that the other keeps it to itself.".into(),
        ]),
    ];
    clause_blocks(&mut blocks, [
        ("Confidential information", "This is everything one party gives the other for the Purpose, in any form, that is marked confidential or that a reasonable person would take to be so. It includes the fact that the parties are talking.".into()),
        ("What is not covered", "Information that is or becomes public without a breach, that the receiving party had already, that it worked out by itself, or that somebody else gave it who was free to.".into()),
        ("Permitted use", "The receiving party uses the information for the Purpose only, and shows it only to employees and advisers who need it and are bound to the same secrecy.".into()),
        ("Disclosure required by law", "Where a court or an authority demands disclosure, the receiving party tells the other first if it may, and discloses no more than it must.".into()),
        ("Term", format!("This agreement applies to what is disclosed within one year of its date. The duty of confidence lasts for {years} years after that.")),
        ("Return and destruction", "On request the receiving party returns or destroys the information within ten working days, apart from backups that are overwritten in the ordinary course.".into()),
        ("No licence", "Nothing here transfers any right in the information, or obliges either party to go on with the Purpose.".into()),
        ("Governing law", format!("The law of {} applies.", the_country(facts.place.country))),
    ]);
    blocks.push(Block::Signature(vec![
        format!("For {}", one.name),
        format!("For {}", other.name),
    ]));
    let mut composition = Composition::new(blocks)
        .titled("Mutual Non-Disclosure Agreement", "NDA")
        .between("", "Confidential");
    composition.family = Family::Times;
    composition
}

fn policy(facts: &Facts) -> Composition {
    let money = &facts.money;
    let insurer = facts
        .text(&["insurer", "company"])
        .unwrap_or_else(|| format!("{} Mutual Insurance", facts.place.town().city));
    let holder = facts.buyer();
    let number = facts
        .text(&["policy_number", "number", "id"])
        .unwrap_or_else(|| format!("HH-{}-{}", digits(4), digits(4)));
    let premium = facts
        .number(&["premium"])
        .unwrap_or_else(|| facts.price(180.0, 640.0));
    let cover = |name: &str, amount: f64, excess: f64| {
        vec![name.to_string(), money.of(amount), money.of(excess)]
    };
    Composition::new(vec![
        heading("Home insurance schedule", 1),
        pairs([
            ("Policy number", number.clone()),
            ("Policyholder", holder.block()),
            ("Period of cover", format!("{} to {}", facts.short(facts.today), facts.short(facts.days_ahead(365)))),
            ("Annual premium", format!("{}, insurance tax included", money.of(premium))),
        ]),
        Block::Spacer(6.0),
        Block::Table(table(
            &[("What is covered", 2.6, false), ("Up to", 1.2, true), ("Excess", 1.0, true)],
            vec![
                cover("Buildings", 500_000.0, 250.0),
                cover("Contents", 75_000.0, 150.0),
                cover("Valuables, single item", 2_500.0, 150.0),
                cover("Bicycles away from home", 1_000.0, 100.0),
                cover("Liability to others", 2_000_000.0, 0.0),
            ],
        )),
        heading("What is not covered", 2),
        list([
            "Wear and tear, and damage that builds up over time.".into(),
            "Theft without signs of a break-in while the home is let.".to_string(),
            "Loss while the home is empty for more than 60 days in a row.".into(),
        ]),
        heading("Making a claim", 2),
        say(format!("Call us as soon as you can and quote {number}. Take photographs, keep what is damaged, and do not have it repaired before we agree, except to prevent more damage.")),
    ])
    .titled(format!("Policy {number}"), "Insurance policy")
    .between(insurer.clone(), insurer)
}

// ----- What people write to each other -----

fn letter(facts: &Facts) -> Composition {
    let (sender, reader) = (facts.seller(), facts.buyer());
    let family = reader
        .name
        .rsplit(' ')
        .next()
        .unwrap_or(&reader.name)
        .to_string();
    let project = word(facts.trade.projects);
    let day = facts.long(facts.days_ahead(whole(10, 25)));
    let (subject, body): (&str, Vec<String>) = match whole(0, 3) {
        0 => ("Your appointment", vec![
            format!("Thank you for your enquiry of {}. We can offer you an appointment on {day} at {}:30.", facts.long(facts.days_ago(whole(3, 9))), whole(9, 15)),
            "Please bring a form of identification and the reference at the top of this letter. The meeting takes about 45 minutes, and there is parking behind the building.".into(),
            format!("If the time does not suit you, write to {} by the day before and we will find another.", sender.email),
        ]),
        1 => ("A change to our prices", vec![
            format!("From {day} our prices go up by {}%. This is the first change in two years, and it follows the rise in what we pay for energy and materials.", whole(3, 7)),
            "Orders that reach us before then are charged at the old price, whenever we deliver them. Your discount and your terms of payment stay as they are.".into(),
            "We know that nobody likes to read this. If you would like to go through your account with us, we are glad to do that by telephone or in person.".into(),
        ]),
        2 => ("Your complaint about our delivery", vec![
            format!("You told us that the delivery for \"{project}\" arrived late and incomplete. You are right, and we are sorry."),
            "The van was loaded before the last pallet had been checked, and nobody noticed until the evening. Two people now sign for each load, which should have been so before.".into(),
            format!("The missing items leave us tomorrow, and we have credited {} to your account for the trouble.", facts.money.of(facts.price(40.0, 180.0))),
        ]),
        _ => ("Confirmation of our agreement", vec![
            format!("This is to confirm what we agreed on the telephone: we start on \"{project}\" on {day}, and it takes about {} weeks.", whole(3, 12)),
            format!("The price is {}, half of it when we start and half when you have accepted the work. {} is your contact throughout.", facts.money.of(facts.price(1800.0, 9000.0).round()), facts.person()),
            "Please sign the enclosed copy and send it back to us this week.".into(),
        ]),
    };
    let mut blocks = vec![large(sender.name.clone(), 13.0, Align::Left)];
    blocks.extend(sender.address.iter().cloned().map(Block::Line));
    blocks.extend([
        Block::Spacer(18.0),
        Block::Line(facts.long(facts.today)),
        Block::Spacer(14.0),
        Block::Line(reader.name.clone()),
    ]);
    blocks.extend(reader.address.iter().cloned().map(Block::Line));
    blocks.extend([
        Block::Spacer(14.0),
        large(
            facts
                .text(&["subject", "title"])
                .unwrap_or_else(|| subject.to_string()),
            11.0,
            Align::Left,
        ),
        Block::Spacer(6.0),
        Block::Line(format!("Dear {} {family},", word(&["Mr", "Ms"]))),
        Block::Spacer(6.0),
    ]);
    match facts.text(&["body", "message", "text"]) {
        Some(own) => blocks.extend(own.split("\n\n").map(say)),
        None => blocks.extend(body.into_iter().map(say)),
    }
    blocks.extend([
        Block::Spacer(12.0),
        Block::Line("Yours sincerely,".into()),
        Block::Spacer(28.0),
        Block::Line(facts.person()),
        small(word(facts.trade.roles), Align::Left),
    ]);
    let mut composition =
        Composition::new(blocks).titled(format!("Letter from {}", sender.name), "Letter");
    composition.family = Family::Times;
    composition.page_numbers = false;
    composition
}

fn memo(facts: &Facts) -> Composition {
    let project = word(facts.trade.projects);
    let deadline = facts.long(facts.days_ahead(whole(12, 40)));
    let (from, to) = (facts.person(), facts.person());
    Composition::new(vec![
        large("MEMORANDUM", 16.0, Align::Left),
        Block::Rule,
        pairs([
            ("To", format!("{to}, {}", word(facts.trade.roles))),
            ("From", format!("{from}, {}", word(facts.trade.roles))),
            ("Date", facts.long(facts.today)),
            ("Subject", facts.text(&["subject", "title"]).unwrap_or_else(|| format!("{project}: where we stand"))),
        ]),
        Block::Rule,
        say(format!("\"{project}\" is {} weeks behind the plan. The cause is not the work itself: two of the five people on it were called away in the last month, and the supplier delivered late.", whole(2, 5))),
        say(format!("We can still finish by {deadline} if we decide this week what to leave out of the first version. I propose the three points below, and would like your view before the meeting on Thursday.")),
        heading("Actions", 2),
        numbered([
            format!("Freeze the scope of \"{project}\" and move open requests to the next quarter."),
            format!("{} joins the team until the end of the month.", facts.person()),
            "Ask the supplier for a delivery date in writing, with a penalty.".into(),
            format!("Report on {} whether the new plan holds.", facts.long(facts.days_ahead(9))),
        ]),
    ])
    .titled(format!("Memo - {project}"), "Memorandum")
    .between("", "Internal")
}

fn minutes(facts: &Facts) -> Composition {
    let people: Vec<String> = (0..5).map(|_| facts.person()).collect();
    let who = |at: usize| people.get(at).cloned().unwrap_or_default();
    let projects = some(facts.trade.projects, 3);
    let topic = |at: usize| projects.get(at).copied().unwrap_or("Budget");
    let action = |what: String, at: usize, days: u32| {
        vec![what, who(at), facts.short(facts.days_ahead(days))]
    };
    Composition::new(vec![
        heading(facts.text(&["title", "subject"]).unwrap_or_else(|| "Minutes of the monthly meeting".into()), 1),
        pairs([
            ("Date", format!("{}, 10:00 to 11:{:02}", facts.long(facts.today), whole(10, 55))),
            ("Place", format!("Room {}, and by video", whole(1, 9))),
            ("Present", people.iter().take(4).cloned().collect::<Vec<_>>().join(", ")),
            ("Apologies", who(4)),
        ]),
        heading("1. Minutes of the last meeting", 2),
        say("Approved without changes."),
        heading(format!("2. {}", topic(0)), 2),
        say(format!("{} reported that the first stage is complete and {}% of the budget is spent. The group agreed to start the second stage without waiting for the final report.", who(1), whole(35, 60))),
        heading(format!("3. {}", topic(1)), 2),
        say(format!("There were two offers. {} explained the difference in price, which comes from the length of the contract. Decision: take the shorter one, by {} votes to one.", who(2), whole(2, 3))),
        heading("4. Any other business", 2),
        say(format!("{} asked for a second screen in the meeting room. No objections.", who(3))),
        heading("Actions", 2),
        Block::Table(table(
            &[("What", 3.4, false), ("Who", 1.4, false), ("By", 1.0, false)],
            vec![
                action(format!("Send the plan for stage two of \"{}\"", topic(0)), 1, 7),
                action("Sign the contract and tell the other bidder".into(), 2, 5),
                action("Order the screen".into(), 3, 14),
                action("Circulate these minutes".into(), 0, 2),
            ],
        )),
        say(format!("Next meeting: {}, 10:00.", facts.long(facts.days_ahead(28)))),
    ])
    .titled("Minutes", "Minutes of a meeting")
    .between(facts.firm(), "")
}

// ----- What is known -----

fn report(facts: &Facts, accent: Rgb) -> Composition {
    let money = &facts.money;
    let firm = facts.seller().name;
    let quarter = (facts.today.month() + 1) / 3;
    let quarter = if quarter == 0 { 4 } else { quarter };
    let title = facts
        .text(&["title", "name"])
        .unwrap_or_else(|| format!("Quarterly review, Q{quarter}"));
    let start = between(60_000.0, 240_000.0);
    let revenue = trend(9, start, between(0.005, 0.045), 0.05);
    let sum = |from: usize| -> f64 { revenue.iter().skip(from).take(3).sum() };
    let (now, before) = (sum(6), sum(3));
    let change = (now / before - 1.0) * 100.0;
    let direction = if change >= 0.0 { "up" } else { "down" };
    let parts = some(facts.trade.goods, 5);
    let mut left = 100.0_f64;
    let shares: Vec<f64> = (0..parts.len())
        .map(|at| {
            let share = if at + 1 == parts.len() {
                left
            } else {
                (left * between(0.28, 0.45)).round()
            };
            left -= share;
            share
        })
        .collect();
    let rows = parts
        .iter()
        .zip(&shares)
        .map(|((name, ..), share)| {
            vec![
                (*name).to_string(),
                money.of((now * share / 100.0).round()),
                format!("{share:.0}%"),
                format!("{:+.1}%", between(-6.0, 14.0)),
            ]
        })
        .collect();
    let biggest = parts.first().map_or("", |(name, ..)| *name);
    let first = shares.first().copied().unwrap_or(0.0);
    let costs = between(0.62, 0.81);
    Composition::new(vec![
        heading(title.clone(), 1),
        small(format!("{firm} - {}", facts.long(facts.today)), Align::Left),
        say(format!(
            "Revenue was {} this quarter, {direction} {:.1}% on the quarter before. Costs took {:.0}% of it, which leaves an operating result of {}.",
            money.of(now),
            change.abs(),
            costs * 100.0,
            money.of((now * (1.0 - costs)).round())
        )),
        heading("Revenue", 2),
        chart(ChartKind::Bar, "Revenue by month", last_months(facts, 9), revenue.clone(), accent),
        say(format!("The months follow the usual course of the year. {biggest} is still the largest line with {first:.0}% of the total.")),
        heading("Where it comes from", 2),
        Block::Table(table(
            &[("Line", 2.8, false), ("Revenue", 1.2, true), ("Share", 0.8, true), ("Change", 0.8, true)],
            rows,
        )),
        heading("What went well, and what did not", 2),
        list(facts.feats(3)),
        Block::Callout {
            title: Some("Recommendation".into()),
            body: format!("Hold prices until the end of the year, and put the money set aside for \"{}\" into \"{}\", where customers are waiting.", facts.trade.projects.first().unwrap_or(&""), facts.trade.projects.last().unwrap_or(&"")),
            tint: accent.tint(0.88),
        },
        heading("Outlook", 2),
        chart(
            ChartKind::Area,
            "Forecast for the next six months",
            (1..=6).map(|ahead| MONTHS.get((usize::try_from(facts.today.month()).unwrap_or(1) + ahead - 2) % 12).copied().unwrap_or("Jan").to_string()).collect(),
            trend(6, revenue.last().copied().unwrap_or(start), 0.02, 0.01),
            accent,
        ),
        say("The forecast assumes that no large customer leaves, and that the orders already placed are delivered on time. Without them it would be about a tenth lower."),
    ])
    .titled(title.clone(), "Report")
    .between(title, firm)
}

fn slides(facts: &Facts, accent: Rgb) -> Composition {
    let firm = facts.seller().name;
    let title = facts
        .text(&["title", "name"])
        .unwrap_or_else(|| "Where we go next year".into());
    let customers = trend(6, between(800.0, 4000.0), 0.06, 0.02);
    let (first, last) = (
        customers.first().copied().unwrap_or(1.0),
        customers.last().copied().unwrap_or(1.0),
    );
    let mut blocks = vec![
        Block::Spacer(130.0),
        large(title.clone(), 34.0, Align::Center),
        Block::Spacer(12.0),
        small(
            format!("{firm} - {}", facts.long(facts.today)),
            Align::Center,
        ),
    ];
    let slide = |blocks: &mut Vec<Block>, title: &str, held: Vec<Block>| {
        blocks.push(Block::PageBreak);
        blocks.push(heading(title, 1));
        blocks.push(Block::Spacer(14.0));
        blocks.extend(held);
    };
    slide(
        &mut blocks,
        "What we did this year",
        vec![list(facts.feats(3))],
    );
    slide(
        &mut blocks,
        "More customers, every month",
        vec![
            chart(
                ChartKind::Line,
                "Active customers",
                last_months(facts, 6),
                customers,
                accent,
            ),
            say(format!(
                "{:.0}% more than half a year ago.",
                (last / first - 1.0) * 100.0
            )),
        ],
    );
    slide(
        &mut blocks,
        "Three things for next year",
        vec![numbered(some(facts.trade.projects, 3).into_iter().map(
            |name| format!("{name}: finish what we started, and stop at that."),
        ))],
    );
    slide(
        &mut blocks,
        "What we need",
        vec![pairs([
            (
                "People",
                format!(
                    "{} new colleagues, two of them in the first quarter",
                    whole(3, 9)
                ),
            ),
            (
                "Money",
                facts.money.of(facts.price(80_000.0, 400_000.0).round()),
            ),
            (
                "Time",
                format!("A decision by {}", facts.long(facts.days_ahead(21))),
            ),
        ])],
    );
    slide(&mut blocks, "Questions?", vec![say(facts.seller().email)]);
    let mut composition = Composition::new(blocks)
        .titled(title.clone(), "Presentation")
        .between("", title);
    composition.orientation = Orientation::Landscape;
    composition
}

fn resume(facts: &Facts) -> Composition {
    let person = facts.buyer();
    let name = facts.text(&["name", "full_name"]).unwrap_or(person.name);
    let (given, family) = name.split_once(' ').unwrap_or((&name, ""));
    let email = facts
        .text(&["email"])
        .unwrap_or_else(|| super::contact::fake_email_of(given, family));
    let years = whole(6, 16);
    let role = |at: usize| facts.trade.roles.get(at).copied().unwrap_or("Assistant");
    let mut blocks = vec![
        heading(name.clone(), 1),
        small(
            format!(
                "{email}   {}   {}",
                facts.place.phone(),
                facts.place.town().city
            ),
            Align::Left,
        ),
        say(format!(
            "{} with {years} years in {}. I like work that can be measured, plain language, and teams that finish things.",
            role(0),
            facts.trade.name.to_lowercase()
        )),
        heading("Experience", 2),
    ];
    // Each job ends where the next begins, and the first of them is the last.
    let mut end = facts.today;
    let mut feats = facts.feats(5).into_iter();
    for at in 0..3 {
        let months = whole(20, 20 + years * 3);
        let start = end.checked_sub(i64::from(months).months()).unwrap_or(end);
        blocks.push(heading(format!("{}, {}", role(at), facts.firm()), 3));
        blocks.push(small(
            format!(
                "{} to {}",
                start.strftime("%B %Y"),
                if at == 0 {
                    "today".to_string()
                } else {
                    end.strftime("%B %Y").to_string()
                }
            ),
            Align::Left,
        ));
        blocks.push(list(feats.by_ref().take(2)));
        end = start;
    }
    blocks.push(heading("Education", 2));
    blocks.push(pairs([(
        &format!("{} to {}", end.year() - 3, end.year()),
        format!(
            "{}, University of {}",
            word(&[
                "BSc Business and Management",
                "BA Economics",
                "BSc Computer Science",
                "BEng Engineering",
                "Diploma in Operations"
            ]),
            facts.place.town().city
        ),
    )]));
    blocks.push(heading("Skills", 2));
    blocks.push(say(some(facts.trade.skills, 8).join(", ")));
    blocks.push(heading("Languages", 2));
    blocks.push(say(format!(
        "English (fluent), {} (working knowledge)",
        word(&["German", "French", "Spanish", "Dutch", "Portuguese"])
    )));
    let mut composition =
        Composition::new(blocks).titled(format!("{name} - CV"), "Curriculum vitae");
    composition.meta.author = Some(name.clone());
    composition.footer = Some(name);
    composition
}

fn lab_report(facts: &Facts) -> Composition {
    const TESTS: [(&str, &str, f64, f64, usize); 12] = [
        ("Haemoglobin", "g/dL", 12.0, 17.0, 1),
        ("White cell count", "10^9/L", 4.0, 11.0, 1),
        ("Platelets", "10^9/L", 150.0, 400.0, 0),
        ("Sodium", "mmol/L", 135.0, 145.0, 0),
        ("Potassium", "mmol/L", 3.5, 5.3, 1),
        ("Creatinine", "umol/L", 60.0, 110.0, 0),
        ("Glucose, fasting", "mmol/L", 3.9, 5.6, 1),
        ("ALT", "U/L", 7.0, 56.0, 0),
        ("Total cholesterol", "mmol/L", 3.0, 5.2, 1),
        ("HDL cholesterol", "mmol/L", 1.0, 2.2, 1),
        ("Ferritin", "ug/L", 30.0, 300.0, 0),
        ("TSH", "mU/L", 0.4, 4.0, 2),
    ];
    let mut flags: Vec<String> = Vec::new();
    let rows = some(&TESTS, 9)
        .into_iter()
        .map(|(name, unit, low, high, decimals)| {
            let span = high - low;
            // Most people are well in most ways.
            let value = match whole(0, 6) {
                0 => span.mul_add(between(0.02, 0.25), high),
                1 if low > span * 0.2 => span.mul_add(-between(0.02, 0.12), low),
                _ => between(span.mul_add(0.1, low), span.mul_add(-0.1, high)),
            };
            let flag = if value < low {
                "Low"
            } else if value > high {
                "High"
            } else {
                ""
            };
            if !flag.is_empty() {
                flags.push(format!(
                    "{} is {}",
                    name.to_lowercase(),
                    flag.to_lowercase()
                ));
            }
            vec![
                name.to_string(),
                format!("{value:.decimals$}"),
                unit.to_string(),
                format!("{low:.decimals$} - {high:.decimals$}"),
                flag.to_string(),
            ]
        })
        .collect();
    let patient = facts
        .text(&["patient", "name"])
        .unwrap_or_else(|| facts.person());
    let sample = facts
        .text(&["sample", "sample_id", "id"])
        .unwrap_or_else(|| format!("S-{}", digits(8)));
    let laboratory = format!("{} Diagnostics", facts.place.town().city);
    let comment = if flags.is_empty() {
        "All results are within their reference ranges.".to_string()
    } else {
        format!(
            "Outside the reference range: {}. Repeat the test in four to six weeks, or sooner if there are symptoms.",
            flags.join(", ")
        )
    };
    Composition::new(vec![
        heading("Laboratory report", 1),
        pairs([
            ("Patient", patient),
            (
                "Date of birth",
                facts.short(
                    facts
                        .date(&["date_of_birth", "birthdate", "dob"])
                        .unwrap_or_else(|| facts.born(19, 84)),
                ),
            ),
            ("Sample", format!("{sample}, venous blood")),
            (
                "Collected",
                format!(
                    "{} {:02}:{:02}",
                    facts.short(facts.days_ago(1)),
                    whole(7, 11),
                    whole(0, 59)
                ),
            ),
            ("Reported", facts.short(facts.today)),
            ("Requested by", format!("Dr {}", facts.place.names().1)),
        ]),
        Block::Spacer(6.0),
        Block::Table(table(
            &[
                ("Test", 2.2, false),
                ("Result", 0.9, true),
                ("Unit", 0.9, false),
                ("Reference range", 1.4, false),
                ("Flag", 0.7, false),
            ],
            rows,
        )),
        note("Comment", comment),
        small(
            format!(
                "Validated by {}. Results apply to the sample as it was received.",
                facts.person()
            ),
            Align::Left,
        ),
    ])
    .titled(format!("Laboratory report {sample}"), "Laboratory report")
    .between(laboratory.clone(), laboratory)
}

fn prescription(facts: &Facts) -> Composition {
    const MEDICINES: [(&str, &str, &str); 6] = [
        (
            "Amoxicillin 500 mg capsules",
            "One capsule three times a day for seven days",
            "21 capsules",
        ),
        (
            "Ibuprofen 400 mg tablets",
            "One tablet up to three times a day, with food",
            "24 tablets",
        ),
        (
            "Metformin 500 mg tablets",
            "One tablet twice a day, with meals",
            "56 tablets",
        ),
        (
            "Salbutamol 100 microgram inhaler",
            "Two puffs when needed, up to four times a day",
            "1 inhaler",
        ),
        (
            "Omeprazole 20 mg capsules",
            "One capsule in the morning, before food",
            "28 capsules",
        ),
        ("Cetirizine 10 mg tablets", "One tablet a day", "30 tablets"),
    ];
    let practice = facts.seller();
    let patient = facts.buyer();
    let rows = some(&MEDICINES, usize::try_from(whole(1, 3)).unwrap_or(2))
        .into_iter()
        .map(|(name, how, much)| vec![name.to_string(), how.to_string(), much.to_string()])
        .collect();
    let mut composition = Composition::new(vec![
        large(practice.name.clone(), 14.0, Align::Left),
        small(practice.address.join(", "), Align::Left),
        Block::Rule,
        pairs([
            ("Patient", patient.block()),
            ("Date of birth", facts.short(facts.born(19, 84))),
            ("Date", facts.short(facts.today)),
        ]),
        Block::Spacer(6.0),
        Block::Table(table(
            &[
                ("Medicine", 2.2, false),
                ("Directions", 2.8, false),
                ("Quantity", 1.0, false),
            ],
            rows,
        )),
        say(format!(
            "Repeat: {}. Valid until {}.",
            whole(0, 3),
            facts.short(facts.days_ahead(180))
        )),
        Block::Signature(vec![format!(
            "Dr {}, registration {}",
            facts.place.names().1,
            digits(7)
        )]),
        small("SPECIMEN - not valid for dispensing", Align::Center),
    ])
    .titled("Prescription", "Prescription");
    composition.page_numbers = false;
    composition
}

// ----- What is read -----

fn plain(facts: &Facts) -> Composition {
    let topic = STORIES
        .get(usize::try_from(whole(0, 3)).unwrap_or(0))
        .unwrap_or(&STORIES[0]);
    let mut blocks = vec![heading(topic.0, 1)];
    blocks.extend(topic.1.iter().map(|text| say(*text)));
    let _ = facts;
    Composition::new(blocks).titled(topic.0, "Document")
}

/// Things to read that are about something.
const STORIES: [(&str, &[&str]); 5] = [
    (
        "How the library got its evening hours",
        &[
            "For eleven years the library on Mill Lane closed at five. The people who worked in the town could use it on Saturdays, and most of them did not.",
            "The change came from a survey that asked the wrong question. It asked what books were missing. The answers were about time: \"I am never here when you are.\" A volunteer counted them and put the number on a sheet of paper on the door of the director.",
            "The trial was meant to last six weeks, with two evenings a week and one member of staff. On the first evening nine people came. On the last there were seventy, and somebody had brought soup.",
            "What surprised everybody was who came. A third of the evening visitors had never held a card before. They did not come for novels but for the tables, the light and the quiet.",
            "The evening hours are permanent now. They cost less than the heating of the old reading room did, which is closed in winter.",
        ],
    ),
    (
        "Why the bridge sings",
        &[
            "On windy days in autumn the footbridge over the canal makes a sound like a wet finger on a glass. It has done so since the railings were replaced, and people have written to the council about it, some to complain and some to ask for more.",
            "The new railings have hollow posts with a slot near the top. Wind across the slot sets the air inside swinging, in the way that breath does over the mouth of a bottle. Forty posts of the same length swing at the same pitch.",
            "The engineers offered to fill the slots with foam. It would take a day. The council held a meeting, to which more people came than to the one about the budget.",
            "In the end half of the posts were filled, on the side where the flats are. The bridge still sings, a little lower, and mostly for those who cross it.",
        ],
    ),
    (
        "A field guide to the office plant",
        &[
            "There is a plant on the second floor that nobody owns. It stands between the printer and the window and has outlived three managers and one reorganisation.",
            "Plants in offices die of kindness. Each person who passes gives them the last of a glass of water, and by Thursday the roots are drowning. The one on the second floor lives because it looks dead, so everybody assumes that it is somebody else's problem.",
            "If you want to keep one alive, write a name on the pot. Water it when the soil is dry to the second knuckle, and not on Mondays because it is Monday. Turn it by a quarter once a month.",
            "And if it dies all the same, replace it at night. Nobody will notice, and somebody will say how well it is doing.",
        ],
    ),
    (
        "The town that measured its potholes",
        &[
            "Every spring the roads department filled the holes that people rang up about. The streets with many telephones were smooth.",
            "Then somebody put a phone in the glove box of the refuse lorry. It goes down every street once a week, and it knows when it is shaken. After a month there was a map, and the map did not look like the list of calls at all.",
            "The worst street in the town had never been reported. The people there thought that it was meant to be so.",
            "The department now repairs by the map, and spends less than before, because small holes are cheaper than large ones. The number of calls has gone up. People ring to say thank you, and to report the next one.",
        ],
    ),
    (
        "Bread, and other slow things",
        &[
            "A loaf needs flour, water, salt and time, and only one of them cannot be bought. That is why bread that is made quickly has so many other things in it.",
            "The dough at the bakery by the station rests for eighteen hours. In that time yeast and bacteria take the flour apart, and the baker does nothing, which is the hardest part to teach.",
            "Apprentices want to help it along. They put it by the oven, or knead it once more. The result is a loaf with a good crust and no taste, and it goes on a shelf where they have to look at it for the rest of the day.",
            "After a year they stop touching it. Then they get the keys.",
        ],
    ),
];

fn story(at: usize) -> (&'static str, &'static [&'static str]) {
    *STORIES.get(at % STORIES.len()).unwrap_or(&STORIES[0])
}

fn newsletter(facts: &Facts) -> Composition {
    let town = facts.place.town().city;
    let masthead = facts
        .text(&["title", "name"])
        .unwrap_or_else(|| format!("The {town} Courier"));
    let first = usize::try_from(whole(0, 4)).unwrap_or(0);
    let (lead, second) = (story(first), story(first + 1));
    let mut composition = Composition::new(vec![
        Block::Styled {
            text: masthead.clone(),
            face: Face::BOLD.in_family(Family::Times),
            size: 26.0,
            color: Rgb::TEXT,
            align: Align::Center,
        },
        small(format!("Issue {} - {}", whole(12, 240), facts.long(facts.today)), Align::Center),
        Block::Rule,
        heading(lead.0, 2),
        Block::Image {
            png_base64: super::files::fake_image_photo(Some(1200), Some(420)),
            width: pdf::body_width(),
            align: Align::Center,
            caption: Some(format!("{town} this week. Photograph: {}", facts.person())),
        },
        Block::Columns {
            columns: 2,
            text: lead.1.join(" "),
        },
        heading(second.0, 2),
        Block::Columns {
            columns: 3,
            text: second.1.join(" "),
        },
        note("What is on", format!(
            "Farmers' market, Saturday 9 to 13, Market Square. Choir practice, Tuesday 19:30, St Mary's Hall. Repair café, {}, bring your own lamp.",
            facts.long(facts.days_ahead(12))
        )),
    ])
    .titled(masthead.clone(), "Newsletter")
    .between(masthead, "");
    composition.family = Family::Times;
    composition
}

fn book(facts: &Facts) -> Composition {
    let author = facts.text(&["author"]).unwrap_or_else(|| facts.person());
    let title = facts.text(&["title", "name"]).unwrap_or_else(|| {
        word(&[
            "Small Towns, Long Evenings",
            "What the Bridge Said",
            "The Slow Loaf",
            "Second Floor, by the Window",
        ])
        .to_string()
    });
    let mut blocks = vec![
        Block::Spacer(170.0),
        large(title.clone(), 30.0, Align::Center),
        Block::Spacer(10.0),
        large(author.clone(), 14.0, Align::Center),
        Block::PageBreak,
        heading("Contents", 2),
        numbered(STORIES.iter().map(|(title, _)| (*title).to_string())),
    ];
    for (at, (title, text)) in STORIES.iter().enumerate() {
        blocks.push(Block::PageBreak);
        blocks.push(small(format!("Chapter {}", at + 1), Align::Left));
        blocks.push(heading(*title, 1));
        blocks.extend(text.iter().map(|text| say(*text)));
    }
    let mut composition = Composition::new(blocks)
        .titled(title.clone(), "Book")
        .between(title, "");
    composition.meta.author = Some(author);
    composition.family = Family::Times;
    composition
}

fn paper(facts: &Facts, accent: Rgb) -> Composition {
    let people: Vec<String> = (0..3).map(|_| facts.person()).collect();
    let n = whole(40, 220);
    let effect = between(8.0, 27.0);
    let steps = trend(6, between(20.0, 30.0), 0.12, 0.03);
    let group = |name: &str, count: u32, mean: f64| {
        vec![
            name.to_string(),
            count.to_string(),
            format!("{mean:.1}"),
            format!("{:.1}", between(2.0, 5.0)),
        ]
    };
    let base = between(40.0, 60.0);
    let title = facts
        .text(&["title", "name"])
        .unwrap_or_else(|| "Shorter forms are finished more often: a controlled trial".into());
    let mut composition = Composition::new(vec![
        large(title.clone(), 18.0, Align::Center),
        Block::Spacer(6.0),
        small(people.join(", "), Align::Center),
        small(format!("University of {}", facts.place.town().city), Align::Center),
        Block::Spacer(8.0),
        Block::Callout {
            title: Some("Abstract".into()),
            body: format!("Long forms are abandoned. We asked {n} volunteers to complete a form of twelve or of twenty-four questions and recorded how far they came. Those with the short form finished {effect:.0}% more often (p < 0.01). Asking for less is cheaper than asking twice."),
            tint: Rgb::gray(0.96),
        },
        heading("1 Introduction", 2),
        say("That length discourages is folklore among people who design forms, and rarely measured. Earlier work compares forms that differ in more than their length [1, 2], so that the effect of layout and of topic cannot be told from it."),
        heading("2 Method", 2),
        say(format!("The {n} participants were assigned at random to one of two groups. Both saw the same layout and the same first twelve questions. We counted a form as finished when it was sent.")),
        heading("3 Results", 2),
        Block::Table(table(
            &[("Group", 2.0, false), ("n", 0.7, true), ("Finished (%)", 1.1, true), ("SE", 0.7, true)],
            vec![group("24 questions", n / 2, base), group("12 questions", n - n / 2, base + effect)],
        )),
        chart(ChartKind::Line, "Figure 1: Abandoned forms (%) by question", (1..=6).map(|at| format!("Q{}", at * 4)).collect(), steps, accent),
        heading("4 Discussion", 2),
        say("The loss is not even. Most of those who give up do so within three questions of being asked for something they have to look up. A form can therefore be long and still be finished, if what is hard comes last."),
        say("Our participants volunteered. People who have to complete a form may bear more, or complain more; we did not measure either."),
        heading("References", 2),
        numbered([
            format!("{}, {}. On asking. Journal of Forms, {}, {}-{}.", facts.place.names().1, facts.place.names().1, whole(3, 30), whole(10, 90), whole(91, 140)),
            format!("{}. The patience of strangers. Proceedings of the Survey Conference, {}.", facts.place.names().1, i32::from(facts.today.year()) - 4),
        ]),
    ])
    .titled(title, "Research paper");
    composition.meta.author = Some(people.join(", "));
    composition.family = Family::Times;
    composition
}

fn manual(facts: &Facts, accent: Rgb) -> Composition {
    let product = facts
        .text(&["product", "name", "title"])
        .unwrap_or_else(|| {
            format!(
                "{} {}",
                word(&[
                    "Coffee machine",
                    "Dehumidifier",
                    "Stand mixer",
                    "Vacuum cleaner",
                    "Air purifier",
                    "Bread maker"
                ]),
                whole(2, 9) * 100
            )
        });
    let model = format!("{}-{}", word(&["KX", "LM", "TR"]), whole(100, 999));
    let warning = |text: &str| Block::Callout {
        title: Some("Warning".into()),
        body: text.into(),
        tint: Rgb::new(0.99, 0.94, 0.80),
    };
    Composition::new(vec![
        heading(product.clone(), 1),
        small(format!("Operating manual, model {model}"), Align::Left),
        heading("Contents", 2),
        numbered(["Before you start", "Setting up", "Daily use", "Cleaning", "When something is wrong", "Technical data"].map(str::to_string)),
        heading("1. Before you start", 2),
        say("Read this manual before you use the appliance, and keep it. Pass it on with the appliance if you give it away."),
        warning("Never put the appliance or its cable in water. Unplug it before you clean it. It is not a toy, and children under eight may not use it."),
        heading("2. Setting up", 2),
        numbered([
            "Remove the packaging and the film on the display.".into(),
            "Put the appliance on a dry, level surface, at least 10 cm from the wall.".to_string(),
            "Let it stand for an hour if it comes from the cold.".into(),
            "Plug it in. The light flashes twice and then stays on.".into(),
        ]),
        heading("3. Daily use", 2),
        say("Press the button for one second to switch on, and for three seconds to switch off. Turn the dial to choose a mode. The appliance remembers the last one."),
        Block::Table(table(
            &[("Mode", 1.0, false), ("Use it for", 2.6, false), ("Power", 0.8, true)],
            vec![
                vec!["Eco".into(), "Every day".into(), "40%".into()],
                vec!["Normal".into(), "Larger amounts".into(), "70%".into()],
                vec!["Boost".into(), "Ten minutes at most, then it goes back to Normal".into(), "100%".into()],
            ],
        )),
        heading("4. Cleaning", 2),
        say("Wipe the housing with a damp cloth. Rinse the filter under running water once a month and let it dry for a day before you put it back."),
        warning("Do not use solvents or scouring powder. They damage the surface and the seals."),
        heading("5. When something is wrong", 2),
        Block::Table(table(
            &[("What you see", 1.6, false), ("Why", 1.6, false), ("What to do", 2.2, false)],
            vec![
                vec!["The light stays off".into(), "No power".into(), "Try another socket and check the fuse.".into()],
                vec!["The light flashes red".into(), "The filter is blocked".into(), "Clean the filter and switch off and on.".into()],
                vec!["It is loud".into(), "It does not stand level".into(), "Move it to a level surface.".into()],
                vec!["Error E4".into(), "It is too hot".into(), "Let it cool for 30 minutes. Call us if it comes back.".into()],
            ],
        )),
        heading("6. Technical data", 2),
        pairs([
            ("Voltage", "220-240 V, 50/60 Hz".into()),
            ("Power", format!("{} W", whole(4, 22) * 100)),
            ("Size", format!("{} x {} x {} cm", whole(18, 42), whole(15, 35), whole(20, 45))),
            ("Weight", format!("{:.1} kg", between(1.2, 8.0))),
            ("Noise", format!("{} dB(A)", whole(42, 68))),
        ]),
        chart(ChartKind::Bar, "Power by mode (%)", ["Eco", "Normal", "Boost"].map(str::to_string).to_vec(), vec![40.0, 70.0, 100.0], accent),
    ])
    .titled(format!("{product} - manual"), "Manual")
    .between(format!("{product}, {model}"), format!("Doc {}-{} rev. {}", model, facts.today.year(), word(&["A", "B", "C"])))
}

// ----- What is filled in, awarded or shown at a door -----

/// What a field asks, and the names that the answer has in the data.
type Question = (&'static str, &'static [&'static str]);

fn form(facts: &Facts) -> Composition {
    const SECTIONS: [(&str, &[Question]); 4] = [
        (
            "1. About you",
            &[
                ("Full name", &["name", "full_name"]),
                ("Date of birth", &["date_of_birth", "birthdate", "dob"]),
                ("Nationality", &["nationality", "country"]),
            ],
        ),
        (
            "2. How to reach you",
            &[
                ("Street and number", &["street", "address"]),
                ("Postal code and town", &["city", "zip"]),
                ("Telephone", &["phone", "telephone"]),
                ("Email", &["email"]),
            ],
        ),
        (
            "3. Your work",
            &[
                ("Employer", &["employer", "company"]),
                ("Job title", &["job_title", "role", "position"]),
                ("Employed since", &["since", "start_date"]),
            ],
        ),
        (
            "4. Your request",
            &[
                (
                    "What are you applying for?",
                    &["request", "purpose", "type"],
                ),
                ("Amount or duration", &["amount", "duration"]),
            ],
        ),
    ];
    let title = facts.text(&["title", "form"]).unwrap_or_else(|| {
        word(&[
            "Application for membership",
            "Request for leave",
            "Application for a parking permit",
            "Registration form",
        ])
        .to_string()
    });
    let mut blocks = vec![
        heading(title.clone(), 1),
        small(
            "Fill in every field in capitals, sign, and hand in with a copy of your identification.",
            Align::Left,
        ),
    ];
    for (section, fields) in SECTIONS {
        blocks.push(heading(section, 2));
        for (label, names) in fields {
            blocks.push(Block::Field {
                label: (*label).to_string(),
                value: facts.text(names).unwrap_or_default(),
            });
        }
    }
    blocks.push(Block::Check(
        "I confirm that what I have written is complete and true.".into(),
    ));
    blocks.push(Block::Check(
        "I agree that my data is used to deal with this request.".into(),
    ));
    blocks.push(Block::Signature(vec!["Signature".into(), "Date".into()]));
    Composition::new(blocks).titled(title, "Form").between(
        "",
        format!(
            "Form {}-{} rev. {}",
            word(&["A", "F", "M"]),
            whole(10, 99),
            whole(1, 9)
        ),
    )
}

fn certificate(facts: &Facts) -> Composition {
    let recipient = facts.buyer().name;
    let issuer = facts.seller().name;
    let course = facts
        .text(&["course", "title", "achievement", "award"])
        .unwrap_or_else(|| {
            word(&[
                "Project Management Foundations",
                "First Aid at Work",
                "Advanced Customer Service",
                "Safe Working at Height",
                "Introduction to Data Analysis",
            ])
            .to_string()
        });
    let centred = |text: String, size: f64, face: Face, color: Rgb| Block::Styled {
        text,
        face: face.in_family(Family::Times),
        size,
        color,
        align: Align::Center,
    };
    let mut composition = Composition::new(vec![
        Block::Spacer(56.0),
        centred(
            "Certificate of Completion".into(),
            32.0,
            Face::BOLD,
            Rgb::TEXT,
        ),
        Block::Spacer(22.0),
        centred(
            "This is to certify that".into(),
            13.0,
            Face::ITALIC,
            Rgb::MUTED,
        ),
        Block::Spacer(8.0),
        centred(recipient.clone(), 26.0, Face::BOLD, Rgb::TEXT),
        Block::Spacer(8.0),
        centred(
            "has successfully completed".into(),
            13.0,
            Face::ITALIC,
            Rgb::MUTED,
        ),
        Block::Spacer(6.0),
        centred(course.clone(), 17.0, Face::BOLD, Rgb::TEXT),
        Block::Spacer(6.0),
        centred(
            format!(
                "{} hours of instruction, passed with {}%",
                whole(2, 12) * 5,
                whole(78, 99)
            ),
            12.0,
            Face::REGULAR,
            Rgb::MUTED,
        ),
        Block::Spacer(34.0),
        centred(
            format!("{}   -   No. {}", facts.long(facts.today), digits(8)),
            10.5,
            Face::REGULAR,
            Rgb::MUTED,
        ),
        Block::Signature(vec![format!("{}, {issuer}", facts.person())]),
    ])
    .titled(format!("{course} - {recipient}"), "Certificate");
    composition.orientation = Orientation::Landscape;
    composition.family = Family::Times;
    composition.page_numbers = false;
    composition
}

/// A code that a scanner at a door reads.
fn code(text: &str, width: f64) -> Option<Block> {
    super::codes::fake_image_qr(Some(420), None, Some(text))
        .ok()
        .map(|png_base64| Block::Image {
            png_base64,
            width,
            align: Align::Center,
            caption: Some(text.to_string()),
        })
}

fn ticket(facts: &Facts) -> Composition {
    let order = facts
        .text(&["code", "ticket", "ticket_number", "number", "id"])
        .unwrap_or_else(identifiers::fake_ulid);
    let event = facts.text(&["event", "title", "name"]).unwrap_or_else(|| {
        word(&[
            "An Evening of Chamber Music",
            "The Long Weekend: Live",
            "City Light Festival",
            "Comedy in the Cellar",
        ])
        .to_string()
    });
    let mut blocks = vec![
        heading(event.clone(), 1),
        pairs([
            (
                "Date",
                format!(
                    "{}, {}:30",
                    facts.long(
                        facts
                            .date(&["date", "starts_at"])
                            .unwrap_or_else(|| facts.days_ahead(whole(8, 90)))
                    ),
                    whole(18, 20)
                ),
            ),
            ("Doors open", "One hour before".into()),
            (
                "Venue",
                facts.text(&["venue", "location"]).unwrap_or_else(|| {
                    format!(
                        "{} Hall, {}",
                        facts.place.names().1,
                        facts.address().join(", ")
                    )
                }),
            ),
            (
                "Seat",
                facts.text(&["seat"]).unwrap_or_else(|| {
                    format!(
                        "Row {}, seat {}",
                        word(&["A", "C", "F", "H", "M"]),
                        whole(1, 32)
                    )
                }),
            ),
            ("Name", facts.buyer().name),
            (
                "Price",
                facts.money.of(facts
                    .number(&["price", "amount", "total"])
                    .unwrap_or_else(|| facts.price(18.0, 95.0))),
            ),
        ]),
        Block::Spacer(16.0),
    ];
    blocks.extend(code(&order, 170.0));
    blocks.push(Block::Spacer(10.0));
    blocks.push(small(
        "Admits one. The code is valid once. Refunds until seven days before the event.",
        Align::Center,
    ));
    let mut composition = Composition::new(blocks).titled(format!("Ticket - {event}"), "Ticket");
    composition.page_numbers = false;
    composition
}

fn itinerary(facts: &Facts) -> Composition {
    const AIRPORTS: [(&str, &str); 8] = [
        ("Amsterdam", "AMS"),
        ("London Heathrow", "LHR"),
        ("New York JFK", "JFK"),
        ("Tokyo Haneda", "HND"),
        ("Lisbon", "LIS"),
        ("Berlin", "BER"),
        ("Madrid", "MAD"),
        ("Singapore", "SIN"),
    ];
    let traveller = facts.buyer().name;
    let booking = facts
        .text(&["booking", "reference", "pnr", "id"])
        .unwrap_or_else(|| {
            (0..6)
                .map(|_| {
                    word(&[
                        "A", "C", "E", "H", "K", "M", "P", "R", "T", "X", "2", "4", "7", "9",
                    ])
                })
                .collect()
        });
    let stops = some(&AIRPORTS, 2);
    let (home, away) = match stops.as_slice() {
        [home, away, ..] => (*home, *away),
        _ => (AIRPORTS[0], AIRPORTS[1]),
    };
    let leave = facts.days_ahead(whole(14, 70));
    let nights = whole(3, 12);
    let back = leave.checked_add(i64::from(nights).days()).unwrap_or(leave);
    let flight = |day: jiff::civil::Date, from: (&str, &str), to: (&str, &str)| {
        let hour = whole(6, 17);
        vec![
            facts.short(day),
            format!("{}{}", word(&["FX", "QN", "ZT"]), whole(100, 989)),
            format!("{} ({}) {hour:02}:{:02}", from.0, from.1, whole(0, 11) * 5),
            format!(
                "{} ({}) {:02}:{:02}",
                to.0,
                to.1,
                hour + whole(2, 5),
                whole(0, 11) * 5
            ),
            format!("{}{}", whole(4, 38), word(&["A", "C", "D", "F"])),
        ]
    };
    let mut blocks = vec![
        heading(format!("Your trip to {}", away.0), 1),
        pairs([
            ("Traveller", traveller.clone()),
            ("Booking reference", booking.clone()),
            (
                "Travel dates",
                format!("{} to {}", facts.long(leave), facts.long(back)),
            ),
        ]),
        heading("Flights", 2),
        Block::Table(table(
            &[
                ("Date", 1.0, false),
                ("Flight", 0.8, false),
                ("Departure", 2.0, false),
                ("Arrival", 2.0, false),
                ("Seat", 0.6, false),
            ],
            vec![flight(leave, home, away), flight(back, away, home)],
        )),
        heading("Hotel", 2),
        pairs([
            (
                "Hotel",
                format!(
                    "{} {}",
                    word(&["Harbour", "Garden", "Station", "Old Town"]),
                    word(&["Hotel", "Inn", "House"])
                ),
            ),
            (
                "Stay",
                format!("{nights} nights, double room, breakfast included"),
            ),
            ("Check-in", format!("{} from 15:00", facts.short(leave))),
            ("Check-out", format!("{} until 11:00", facts.short(back))),
        ]),
        note(
            "Before you go",
            "Check in online from 24 hours before departure. Be at the gate 40 minutes before the flight leaves. Your passport has to be valid for six months after your return.",
        ),
    ];
    blocks.extend(code(&booking, 110.0));
    Composition::new(blocks)
        .titled(format!("Itinerary {booking} - {traveller}"), "Itinerary")
        .between("", format!("Booking {booking}"))
}

/// Whatever the caller has, as a document: what an object says is a list of
/// labels, and a list of objects is a table.
fn record(facts: &Facts) -> Composition {
    let data = facts.data();
    let title = facts
        .text(&["title", "name", "number", "id"])
        .unwrap_or_else(|| "Record".to_string());
    let mut blocks = vec![heading(title.clone(), 1)];
    describe(data, 2, &mut blocks);
    if blocks.len() == 1 {
        blocks.push(say("There is nothing in it."));
    }
    Composition::new(blocks).titled(title, "Record")
}

/// `unit_price` and `unitPrice` are `Unit price`.
fn label_of(name: &str) -> String {
    let mut words = String::new();
    let mut after_small = false;
    for c in name.chars() {
        if c == '_' || c == '-' || c == '.' {
            words.push(' ');
            after_small = false;
            continue;
        }
        if c.is_uppercase() && after_small {
            words.push(' ');
            words.extend(c.to_lowercase());
        } else {
            words.push(c);
        }
        after_small = c.is_lowercase();
    }
    let mut letters = words.chars();
    letters.next().map_or_else(String::new, |first| {
        first.to_uppercase().chain(letters).collect()
    })
}

fn describe(value: &Value, level: u8, blocks: &mut Vec<Block>) {
    match value {
        Value::Object(fields) => {
            let mut own = Vec::new();
            for (name, held) in fields {
                if let Some(text) = text_of(held).filter(|_| !held.is_object()) {
                    own.push((label_of(name), text));
                }
            }
            if !own.is_empty() {
                blocks.push(Block::KeyValues(own));
            }
            for (name, held) in fields {
                if held.is_object() || held.as_array().is_some_and(|items| !items.is_empty()) {
                    blocks.push(heading(label_of(name), level.min(3)));
                    describe(held, level + 1, blocks);
                }
            }
        }
        Value::Array(items) => {
            let mut names: Vec<&String> = Vec::new();
            for name in items
                .iter()
                .filter_map(Value::as_object)
                .flat_map(|item| item.keys())
            {
                if !names.contains(&name) {
                    names.push(name);
                }
            }
            // More columns than this are not read on paper.
            names.truncate(7);
            if names.is_empty() {
                blocks.push(list(items.iter().filter_map(text_of)));
                return;
            }
            let columns: Vec<(String, bool)> = names
                .iter()
                .map(|name| {
                    let numbers = items
                        .iter()
                        .all(|item| item.get(name.as_str()).is_none_or(Value::is_number));
                    (label_of(name), numbers)
                })
                .collect();
            let columns: Vec<(&str, f64, bool)> = columns
                .iter()
                .map(|(name, numbers)| (name.as_str(), 1.0, *numbers))
                .collect();
            let rows = items
                .iter()
                .map(|item| {
                    names
                        .iter()
                        .map(|name| {
                            item.get(name.as_str())
                                .and_then(text_of)
                                .unwrap_or_default()
                        })
                        .collect()
                })
                .collect();
            blocks.push(Block::Table(table(&columns, rows)));
        }
        other => blocks.extend(text_of(other).map(say)),
    }
}

/// A country in a sentence: "the United States", but "Germany".
fn the_country(country: &str) -> String {
    let plural = [
        "United",
        "Netherlands",
        "Philippines",
        "Czech Republic",
        "Maldives",
    ];
    if plural.iter().any(|name| country.starts_with(name)) {
        format!("the {country}")
    } else {
        country.to_string()
    }
}
