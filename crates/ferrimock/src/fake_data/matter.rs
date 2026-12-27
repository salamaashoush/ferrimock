//! What documents are about: things with real names and prices, people who
//! belong to a company, amounts that add up, in the money and the manner of a
//! country.
//!
//! What a caller knows already comes first. An invoice for the order that an
//! API just answered with has its customer, its lines and its total, under
//! whatever names that API has for them.

use jiff::ToSpan as _;
use jiff::civil::Date;
use rand::RngExt as _;
use rand::seq::IndexedRandom as _;
use serde_json::{Value, json};

use super::place::{self, Place};
use super::{contact, datetime, rng};

pub(super) fn pick<T: Copy>(from: &[T]) -> Option<T> {
    from.choose(&mut rng::rng()).copied()
}

/// One of these words, which there is always one of.
pub(super) fn word(from: &[&'static str]) -> &'static str {
    pick(from).unwrap_or("")
}

/// `count` different ones, in the order they are written.
pub(super) fn some<T: Copy>(from: &[T], count: usize) -> Vec<T> {
    let mut left: Vec<(usize, T)> = from.iter().copied().enumerate().collect();
    let mut source = rng::rng();
    while left.len() > count {
        let at = source.random_range(0..left.len());
        left.remove(at);
    }
    left.into_iter().map(|(_, held)| held).collect()
}

pub(super) fn between(low: f64, high: f64) -> f64 {
    rng::rng().random_range(low..high.max(low + 0.01))
}

pub(super) fn whole(low: u32, high: u32) -> u32 {
    rng::rng().random_range(low..=high.max(low))
}

pub(super) fn digits(count: usize) -> String {
    let mut source = rng::rng();
    (0..count)
        .map(|at| {
            let least = u32::from(at == 0);
            char::from_digit(source.random_range(least..10), 10).unwrap_or('1')
        })
        .collect()
}

pub(super) fn cents(amount: f64) -> f64 {
    (amount * 100.0).round() / 100.0
}

/// Amounts as one country writes them.
#[derive(Debug, Clone)]
pub(super) struct Money {
    code: String,
    thousands: &'static str,
    point: &'static str,
    after: bool,
}

impl Money {
    fn new(code: &str, locale: &str) -> Self {
        let (thousands, point, after) = match locale.get(..2).unwrap_or_default() {
            "de" | "es" | "nl" | "it" => (".", ",", locale.get(..2) != Some("nl")),
            "pt" => (".", ",", false),
            "fr" => ("\u{a0}", ",", true),
            _ => (",", ".", false),
        };
        Self {
            code: code.to_ascii_uppercase(),
            thousands,
            point,
            after,
        }
    }

    fn symbol(&self) -> Option<&'static str> {
        Some(match self.code.as_str() {
            "USD" => "$",
            "GBP" => "£",
            "EUR" => "€",
            "JPY" | "CNY" => "¥",
            "BRL" => "R$",
            "CAD" => "CA$",
            "AUD" => "A$",
            _ => return None,
        })
    }

    pub fn code(&self) -> &str {
        &self.code
    }

    /// The same for a spreadsheet, which has its own way to say it.
    pub fn pattern(&self) -> String {
        let digits = if matches!(self.code.as_str(), "JPY" | "KRW") {
            "#,##0"
        } else {
            "#,##0.00"
        };
        let symbol = self.symbol().unwrap_or(&self.code);
        if self.after {
            format!("{digits} \"{symbol}\"")
        } else {
            format!("\"{symbol}\"{digits}")
        }
    }

    pub fn of(&self, amount: f64) -> String {
        let has_cents = !matches!(self.code.as_str(), "JPY" | "KRW");
        let sign = if amount < -0.004 { "-" } else { "" };
        let written = if has_cents {
            format!("{:.2}", amount.abs())
        } else {
            format!("{:.0}", amount.abs())
        };
        let (units, rest) = written.split_once('.').unwrap_or((&written, ""));
        let mut number = String::new();
        for (at, digit) in units.chars().enumerate() {
            if at > 0 && (units.len() - at).is_multiple_of(3) {
                number.push_str(self.thousands);
            }
            number.push(digit);
        }
        if has_cents {
            number.push_str(self.point);
            number.push_str(rest);
        }
        match self.symbol() {
            Some(symbol) if self.after => format!("{sign}{number}\u{a0}{symbol}"),
            Some(symbol) => format!("{sign}{symbol}{number}"),
            None => format!("{sign}{}\u{a0}{number}", self.code),
        }
    }
}

/// A kind of business: what it sells, whom it employs, and what is said of it.
pub(super) struct Trade {
    pub name: &'static str,
    /// Endings that make a name into that of such a company.
    pub firms: &'static [&'static str],
    /// What it sells, with the least and the most that one costs.
    pub goods: &'static [(&'static str, f64, f64)],
    pub roles: &'static [&'static str],
    pub skills: &'static [&'static str],
    pub projects: &'static [&'static str],
    /// What somebody got done, with `{}` for a number.
    pub feats: &'static [&'static str],
}

pub(super) static TRADES: [Trade; 6] = [
    Trade {
        name: "Software",
        firms: &["Software", "Systems", "Labs", "Cloud", "Data"],
        goods: &[
            ("Team plan, annual subscription", 480.0, 2400.0),
            ("Additional seats, 12 months", 60.0, 180.0),
            ("Priority support, per month", 150.0, 900.0),
            ("Onboarding workshop, one day", 900.0, 1800.0),
            ("Data migration, fixed price", 1200.0, 5200.0),
            ("API usage, 1M requests", 18.0, 75.0),
            ("Security review", 1500.0, 4800.0),
            ("Custom integration, per day", 780.0, 1250.0),
            ("Backup storage, 1 TB", 19.0, 45.0),
        ],
        roles: &[
            "Senior Software Engineer",
            "Software Engineer",
            "Junior Developer",
            "Product Manager",
            "Site Reliability Engineer",
            "Data Analyst",
        ],
        skills: &[
            "TypeScript",
            "Rust",
            "PostgreSQL",
            "Kubernetes",
            "AWS",
            "React",
            "GraphQL",
            "CI/CD",
            "Observability",
            "System design",
            "Mentoring",
            "Incident response",
        ],
        projects: &[
            "Billing rewrite",
            "Mobile app",
            "Single sign-on",
            "Search",
            "Data export",
            "Internal tools",
        ],
        feats: &[
            "Cut the median response time of the public API by {}% by moving reports out of the request path.",
            "Led a team of {} through the move from one service to eight, without a day of downtime.",
            "Wrote the deployment pipeline that takes a change to production in {} minutes.",
            "Reduced hosting costs by {}% in two quarters.",
            "Introduced contract tests between {} services, which ended a class of weekend incidents.",
        ],
    },
    Trade {
        name: "Construction",
        firms: &[
            "Construction",
            "Builders",
            "Joinery",
            "Roofing",
            "Contractors",
        ],
        goods: &[
            ("Site survey and drawings", 350.0, 1200.0),
            ("Concrete C25/30, per m³", 95.0, 140.0),
            ("Plasterboard 12.5 mm, 2.4 x 1.2 m", 7.5, 14.0),
            ("Labour, carpenter, per day", 240.0, 380.0),
            ("Roof tiles, clay, per 100", 85.0, 160.0),
            ("Scaffolding hire, per week", 180.0, 520.0),
            ("Double-glazed window 120 x 100 cm", 210.0, 460.0),
            ("Skip hire, 6 m³", 160.0, 290.0),
            ("Copper pipe 15 mm, 3 m", 9.0, 21.0),
        ],
        roles: &[
            "Site Manager",
            "Quantity Surveyor",
            "Project Engineer",
            "Carpenter",
            "Health and Safety Officer",
        ],
        skills: &[
            "Site supervision",
            "AutoCAD",
            "Cost control",
            "Tendering",
            "Risk assessment",
            "Scheduling",
            "Building regulations",
            "Subcontractor management",
            "First aid",
            "Quality inspection",
        ],
        projects: &[
            "Mill Lane extension",
            "School roof",
            "Station car park",
            "Riverside flats",
            "Clinic refit",
        ],
        feats: &[
            "Delivered {} homes on a constrained site, two weeks ahead of the programme.",
            "Kept {} subcontractors to one schedule and closed the job {}% under budget.",
            "Ran a site of {} people for eighteen months without a reportable accident.",
            "Renegotiated material contracts and saved {}% on steel and timber.",
        ],
    },
    Trade {
        name: "Office supplies",
        firms: &[
            "Supplies",
            "Office Group",
            "Stationers",
            "Trading",
            "Wholesale",
        ],
        goods: &[
            ("Copier paper A4, 80 g, 5 reams", 18.0, 32.0),
            ("Desk chair, adjustable, black", 95.0, 340.0),
            ("Height-adjustable desk 160 x 80 cm", 310.0, 720.0),
            ("Toner cartridge, black", 42.0, 118.0),
            ("Whiteboard 120 x 90 cm", 48.0, 130.0),
            ("Ballpoint pens, box of 50", 7.9, 19.5),
            ("Monitor arm, dual", 58.0, 145.0),
            ("LED desk lamp", 24.0, 79.0),
            ("Lever arch files, pack of 10", 14.0, 29.0),
        ],
        roles: &[
            "Account Manager",
            "Purchasing Officer",
            "Office Manager",
            "Warehouse Lead",
            "Sales Assistant",
        ],
        skills: &[
            "Negotiation",
            "Supplier management",
            "Excel",
            "SAP",
            "Forecasting",
            "Inventory control",
            "Customer service",
            "Budgeting",
            "Contract renewal",
        ],
        projects: &[
            "Spring catalogue",
            "Warehouse move",
            "Framework tender",
            "Returns desk",
            "Web shop",
        ],
        feats: &[
            "Grew the regional account base by {}% in a flat market.",
            "Brought stock-outs down from {} a month to two.",
            "Moved {} product lines to a new warehouse over one weekend.",
            "Consolidated {} suppliers into nine and saved a full-time post.",
        ],
    },
    Trade {
        name: "Catering",
        firms: &["Kitchen", "Catering", "Foods", "Bakery", "Coffee Roasters"],
        goods: &[
            ("Flat white", 3.2, 4.6),
            ("Sourdough toast with butter", 3.5, 5.5),
            ("Tomato soup and bread", 5.9, 8.5),
            ("Chicken Caesar salad", 8.9, 13.5),
            ("Margherita pizza", 9.5, 14.0),
            ("Sparkling water 0.5 l", 2.2, 3.9),
            ("Lemon tart", 4.2, 6.9),
            ("House lager 0.4 l", 4.4, 6.4),
            ("Grilled salmon, seasonal greens", 15.5, 23.0),
        ],
        roles: &[
            "Head Chef",
            "Sous Chef",
            "Restaurant Manager",
            "Barista",
            "Events Coordinator",
        ],
        skills: &[
            "Menu planning",
            "Food hygiene level 3",
            "Stock control",
            "Rota planning",
            "Allergen management",
            "Event service",
            "Cost per cover",
            "Training new staff",
        ],
        projects: &[
            "Summer menu",
            "Wedding season",
            "Second site",
            "Delivery kitchen",
            "Staff training",
        ],
        feats: &[
            "Took food waste down by {}% with a menu that shares its ingredients.",
            "Served {} covers a night with a brigade of six.",
            "Kept the top hygiene rating through {} inspections.",
            "Trained {} apprentices, four of whom now run their own section.",
        ],
    },
    Trade {
        name: "Healthcare",
        firms: &["Medical", "Clinic", "Health", "Diagnostics", "Care"],
        goods: &[
            ("Consultation, 30 minutes", 60.0, 140.0),
            ("Blood panel, complete", 45.0, 120.0),
            ("X-ray, two views", 80.0, 190.0),
            ("Nitrile gloves, box of 200", 9.0, 18.0),
            ("Digital thermometer", 12.0, 39.0),
            ("Physiotherapy session", 45.0, 85.0),
            ("Vaccination, seasonal influenza", 18.0, 35.0),
            ("Wound dressing set", 6.0, 14.0),
            ("Follow-up by telephone", 25.0, 50.0),
        ],
        roles: &[
            "Ward Sister",
            "Practice Manager",
            "Physiotherapist",
            "Biomedical Scientist",
            "Medical Secretary",
        ],
        skills: &[
            "Patient assessment",
            "Clinical records",
            "Infection control",
            "Triage",
            "Venepuncture",
            "Audit",
            "Safeguarding",
            "Rota planning",
            "Life support",
        ],
        projects: &[
            "Waiting times audit",
            "Flu clinic",
            "Records migration",
            "Night rota",
            "Triage pilot",
        ],
        feats: &[
            "Shortened the average wait for a first appointment by {} days.",
            "Coordinated care for a ward of {} beds.",
            "Led the audit that brought missed follow-ups down by {}%.",
            "Set up a walk-in clinic that sees {} patients a week.",
        ],
    },
    Trade {
        name: "Logistics",
        firms: &["Logistics", "Freight", "Transport", "Couriers", "Shipping"],
        goods: &[
            ("Pallet delivery, next day", 48.0, 130.0),
            ("Container haulage, 40 ft", 420.0, 980.0),
            ("Storage, per pallet and week", 3.2, 7.8),
            ("Customs declaration", 35.0, 90.0),
            ("Temperature-controlled transport", 280.0, 760.0),
            ("Parcel up to 10 kg", 6.5, 15.0),
            ("Return collection", 9.0, 24.0),
            ("Fuel surcharge", 12.0, 60.0),
            ("Tail-lift delivery", 25.0, 65.0),
        ],
        roles: &[
            "Fleet Manager",
            "Transport Planner",
            "Warehouse Supervisor",
            "Customs Clerk",
            "Driver",
        ],
        skills: &[
            "Route planning",
            "Customs procedures",
            "Warehouse management systems",
            "Forklift licence",
            "Tachograph analysis",
            "KPI reporting",
            "Dangerous goods",
            "Shift planning",
        ],
        projects: &[
            "Northern hub",
            "Night line",
            "Fleet renewal",
            "Customs backlog",
            "Parcel lockers",
        ],
        feats: &[
            "Raised on-time delivery from {}% to 98% within a year.",
            "Replanned {} routes and took a tenth off the fuel bill.",
            "Opened a depot with {} staff in eleven weeks.",
            "Cleared a backlog of {} customs entries before the deadline.",
        ],
    },
];

pub(super) fn any_trade() -> &'static Trade {
    let at = usize::try_from(whole(0, 5)).unwrap_or(0);
    TRADES.get(at).unwrap_or(&TRADES[0])
}

/// Somebody a document is from or to.
#[derive(Debug, Clone, Default)]
pub(super) struct Party {
    pub name: String,
    pub email: String,
    pub address: Vec<String>,
}

impl Party {
    /// Name and address, one under the other.
    pub fn block(&self) -> String {
        let mut lines = vec![self.name.clone()];
        lines.extend(self.address.iter().cloned());
        lines.join(", ")
    }
}

/// A line of an order, whatever it is called there.
#[derive(Debug, Clone)]
pub(super) struct Line {
    pub sku: String,
    pub name: String,
    pub quantity: f64,
    pub price: f64,
}

impl Line {
    pub fn total(&self) -> f64 {
        cents(self.quantity * self.price)
    }

    pub fn count(&self) -> String {
        if self.quantity.fract() == 0.0 {
            format!("{:.0}", self.quantity)
        } else {
            format!("{:.2}", self.quantity)
        }
    }
}

/// What was bought, and what it comes to.
#[derive(Debug, Clone)]
pub(super) struct Order {
    pub number: String,
    pub seller: Party,
    pub buyer: Party,
    pub lines: Vec<Line>,
    pub discount: f64,
    pub shipping: f64,
    pub tax: f64,
    pub tax_name: String,
    pub total: f64,
    pub issued: Date,
    pub due: Date,
}

impl Order {
    pub fn subtotal(&self) -> f64 {
        cents(self.lines.iter().map(Line::total).sum())
    }

    /// The order as an API has it, from which another document says the same.
    pub fn data(&self, currency: &str) -> Value {
        let party = |held: &Party| json!({ "name": held.name, "email": held.email, "address": held.address.join(", ") });
        let items: Vec<Value> = self
            .lines
            .iter()
            .map(|line| {
                json!({
                    "sku": line.sku, "name": line.name,
                    "quantity": line.quantity, "price": line.price,
                })
            })
            .collect();
        json!({
            "number": self.number, "issued": self.issued.to_string(), "due": self.due.to_string(),
            "currency": currency, "seller": party(&self.seller), "customer": party(&self.buyer),
            "items": items, "discount": self.discount, "shipping": self.shipping,
            "tax": self.tax, "total": self.total,
        })
    }
}

/// Everything there is to say, from the caller or made up.
pub(super) struct Facts {
    pub place: &'static Place,
    pub today: Date,
    data: Value,
    pub trade: &'static Trade,
    pub money: Money,
}

impl Facts {
    pub fn new(locale: Option<&str>, data: Option<Value>) -> Self {
        let data = data.unwrap_or(Value::Null);
        let place = locale
            .and_then(place::place_in)
            .unwrap_or_else(place::usual);
        let trade = any_trade();
        let mut facts = Self {
            place,
            today: jiff::tz::Offset::UTC.to_datetime(datetime::anchor()).date(),
            data,
            trade,
            money: Money::new(place.currency, place.locale),
        };
        if let Some(code) = facts.text(&["currency", "currency_code"]) {
            facts.money = Money::new(&code, place.locale);
        }
        facts
    }

    pub fn in_trade(mut self, name: &str) -> Self {
        if let Some(trade) = TRADES.iter().find(|trade| trade.name == name) {
            self.trade = trade;
        }
        self
    }

    pub fn data(&self) -> &Value {
        &self.data
    }

    /// The first of these fields that the caller gave, however it is spelled.
    pub fn given(&self, names: &[&str]) -> Option<&Value> {
        names.iter().find_map(|name| field(&self.data, name))
    }

    pub fn text(&self, names: &[&str]) -> Option<String> {
        self.given(names).and_then(text_of)
    }

    pub fn number(&self, names: &[&str]) -> Option<f64> {
        self.given(names).and_then(number_of)
    }

    pub fn date(&self, names: &[&str]) -> Option<Date> {
        self.text(names).and_then(|text| date_of(&text))
    }

    pub fn person(&self) -> String {
        self.place.person()
    }

    pub fn firm(&self) -> String {
        let family = pick(self.place.family).unwrap_or("Acme");
        let kind = word(self.trade.firms);
        match whole(0, 2) {
            0 => format!("{family} {kind}"),
            1 => {
                let other = pick(self.place.family).unwrap_or("Partner");
                if other == family {
                    format!("{family} {kind}")
                } else {
                    format!("{family} & {other} {kind}")
                }
            }
            _ => {
                let town = self.place.town().city;
                format!("{town} {kind}")
            }
        }
    }

    pub fn address(&self) -> Vec<String> {
        let town = self.place.town();
        vec![self.place.street_address(), self.place.town_line(town)]
    }

    fn party(&self, names: &[&str], makes: impl FnOnce() -> String) -> Party {
        let given = self.given(names);
        let name = match given {
            Some(Value::Object(_)) => given.and_then(|held| {
                first_text(
                    held,
                    &["name", "full_name", "company", "company_name", "title"],
                )
                .or_else(|| {
                    let first = first_text(held, &["first_name"])?;
                    let last = first_text(held, &["last_name"]).unwrap_or_default();
                    Some(format!("{first} {last}").trim().to_string())
                })
            }),
            Some(held) => text_of(held),
            None => None,
        };
        let name = name.unwrap_or_else(makes);
        let email = given
            .and_then(|held| first_text(held, &["email", "email_address", "mail"]))
            .unwrap_or_else(|| {
                let (first, last) = name.split_once(' ').unwrap_or((&name, ""));
                contact::fake_email_of(first, last)
            });
        let address = given
            .and_then(|held| field(held, "address").or_else(|| field(held, "billing_address")))
            .or_else(|| self.given(&["billing_address", "shipping_address", "address"]))
            .and_then(address_of)
            .unwrap_or_else(|| self.address());
        Party {
            name,
            email,
            address,
        }
    }

    pub fn seller(&self) -> Party {
        self.party(
            &[
                "seller", "vendor", "supplier", "merchant", "from", "company", "store", "bank",
                "employer",
            ],
            || self.firm(),
        )
    }

    pub fn buyer(&self) -> Party {
        self.party(
            &[
                "customer",
                "buyer",
                "client",
                "billed_to",
                "bill_to",
                "recipient",
                "to",
                "user",
                "account_holder",
            ],
            || self.person(),
        )
    }

    /// The other side of an agreement between companies.
    pub fn party_firm(&self) -> Party {
        self.party(
            &["customer", "client", "counterparty", "buyer", "recipient"],
            || self.firm(),
        )
    }

    fn lines(&self, least: u32, most: u32) -> Vec<Line> {
        let given = self
            .given(&[
                "items",
                "lines",
                "line_items",
                "products",
                "order_items",
                "positions",
                "entries",
            ])
            .and_then(Value::as_array);
        if let Some(given) = given {
            return given
                .iter()
                .map(|item| {
                    let of = |names: &[&str]| {
                        names
                            .iter()
                            .find_map(|name| field(item, name))
                            .and_then(number_of)
                    };
                    let quantity =
                        of(&["quantity", "qty", "count", "amount_ordered"]).unwrap_or(1.0);
                    let price = of(&["unit_price", "price", "unit_amount", "rate", "cost"])
                        .or_else(|| {
                            Some(of(&["total", "amount", "line_total"])? / quantity.max(1.0))
                        })
                        .unwrap_or(0.0);
                    let named = field(item, "product")
                        .filter(|held| held.is_object())
                        .unwrap_or(item);
                    Line {
                        sku: first_text(item, &["sku", "code", "product_id", "id"])
                            .unwrap_or_else(super::records::fake_sku),
                        name: first_text(
                            named,
                            &["name", "title", "description", "label", "product", "sku"],
                        )
                        .unwrap_or_else(|| "Item".to_string()),
                        quantity,
                        price,
                    }
                })
                .collect();
        }
        let count = usize::try_from(whole(least, most)).unwrap_or(4);
        some(self.trade.goods, count)
            .into_iter()
            .map(|(name, low, high)| Line {
                sku: super::records::fake_sku(),
                name: name.to_string(),
                quantity: if high > 400.0 {
                    1.0
                } else {
                    f64::from(whole(1, 6))
                },
                price: self.price(low, high),
            })
            .collect()
    }

    /// A price as shops write them.
    pub fn price(&self, low: f64, high: f64) -> f64 {
        let price = between(low, high);
        if self.money.code() == "JPY" {
            return (price * 15.0).round() * 10.0;
        }
        match whole(0, 3) {
            0 => price.floor() + 0.99,
            1 if price > 20.0 => price.round(),
            2 => (price * 2.0).round() / 2.0,
            _ => (price * 10.0).round() / 10.0,
        }
    }

    pub fn order(&self, prefix: &str, least: u32, most: u32) -> Order {
        let lines = self.lines(least, most);
        let subtotal = cents(lines.iter().map(Line::total).sum());
        let discount = self
            .number(&["discount", "discount_total"])
            .unwrap_or(0.0)
            .abs();
        let shipping = self
            .number(&["shipping", "shipping_cost", "delivery", "shipping_total"])
            .unwrap_or(0.0);
        let (tax_name, rate) = match self.place.locale {
            "en-US" => ("Sales tax 8.25%", 0.0825),
            "en-GB" => ("VAT 20%", 0.2),
            "fr-FR" => ("TVA 20%", 0.2),
            "de-DE" => ("USt. 19%", 0.19),
            "es-ES" => ("IVA 21%", 0.21),
            "nl-NL" => ("Btw 21%", 0.21),
            "ja-JP" => ("Consumption tax 10%", 0.1),
            _ => ("Tax 10%", 0.1),
        };
        let stated = self.number(&[
            "total",
            "grand_total",
            "amount_due",
            "amount",
            "total_amount",
        ]);
        let tax_given = self.number(&["tax", "vat", "tax_amount", "tax_total"]);
        // A total that the caller states is what the document says, and the tax
        // is what is left of it.
        let tax = match (tax_given, stated) {
            (Some(tax), _) => tax,
            (None, Some(total)) => cents(total - subtotal - shipping + discount).max(0.0),
            (None, None) => cents((subtotal - discount) * rate),
        };
        let tax_name = if tax_given.is_some() || stated.is_some() {
            tax_name
                .split(' ')
                .take_while(|part| !part.contains('%'))
                .collect::<Vec<_>>()
                .join(" ")
        } else {
            tax_name.to_string()
        };
        let issued = self
            .date(&[
                "issued",
                "issued_at",
                "date",
                "created_at",
                "order_date",
                "invoice_date",
                "created",
            ])
            .unwrap_or_else(|| self.days_ago(whole(0, 20)));
        Order {
            number: self
                .text(&[
                    "number",
                    "invoice_number",
                    "order_number",
                    "reference",
                    "order_id",
                    "id",
                ])
                .unwrap_or_else(|| format!("{prefix}-{}", digits(6))),
            seller: self.seller(),
            buyer: self.buyer(),
            total: stated.unwrap_or_else(|| cents(subtotal - discount + shipping + tax)),
            lines,
            discount,
            shipping,
            tax,
            tax_name,
            due: self
                .date(&["due", "due_date", "due_at", "valid_until", "expires_at"])
                .unwrap_or_else(|| issued.checked_add(30.days()).unwrap_or(issued)),
            issued,
        }
    }

    pub fn days_ago(&self, days: u32) -> Date {
        self.today
            .checked_sub(i64::from(days).days())
            .unwrap_or(self.today)
    }

    pub fn days_ahead(&self, days: u32) -> Date {
        self.today
            .checked_add(i64::from(days).days())
            .unwrap_or(self.today)
    }

    /// The day somebody of an age was born.
    pub fn born(&self, least: u32, most: u32) -> Date {
        let years = i64::from(whole(least, most));
        self.today
            .checked_sub(years.years().days(i64::from(whole(1, 360))))
            .unwrap_or(self.today)
    }

    /// `14 March 2026`, or the other way round where that is said.
    pub fn long(&self, date: Date) -> String {
        if self.place.locale == "en-US" {
            date.strftime("%B %-d, %Y").to_string()
        } else {
            date.strftime("%-d %B %Y").to_string()
        }
    }

    pub fn short(&self, date: Date) -> String {
        match self.place.locale {
            "en-US" => date.strftime("%m/%d/%Y"),
            "de-DE" => date.strftime("%d.%m.%Y"),
            "ja-JP" => date.strftime("%Y/%m/%d"),
            "nl-NL" => date.strftime("%d-%m-%Y"),
            _ => date.strftime("%d/%m/%Y"),
        }
        .to_string()
    }

    /// Something that somebody got done, with numbers that could be true.
    pub fn feats(&self, count: usize) -> Vec<String> {
        some(self.trade.feats, count)
            .into_iter()
            .map(|feat| {
                let mut text = feat.to_string();
                while let Some(at) = text.find("{}") {
                    text.replace_range(at..at + 2, &whole(6, 38).to_string());
                }
                text
            })
            .collect()
    }
}

fn flat(name: &str) -> String {
    name.chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

/// A field by its name, however an API writes that. `null` is not given.
pub(super) fn field<'v>(value: &'v Value, name: &str) -> Option<&'v Value> {
    let wanted = flat(name);
    value
        .as_object()?
        .iter()
        .find(|(known, _)| flat(known) == wanted)
        .map(|(_, held)| held)
        .filter(|held| !held.is_null())
}

fn first_text(value: &Value, names: &[&str]) -> Option<String> {
    names
        .iter()
        .find_map(|name| field(value, name))
        .and_then(text_of)
}

pub(super) fn text_of(value: &Value) -> Option<String> {
    match value {
        Value::String(text) if !text.is_empty() => Some(text.clone()),
        Value::Number(number) => Some(number.to_string()),
        Value::Bool(held) => Some(if *held { "Yes" } else { "No" }.to_string()),
        Value::Object(_) => first_text(value, &["name", "title", "label", "id"]),
        _ => None,
    }
}

/// `12.5`, `"12.50"`, and the `{ "amount": 1250, "currency": "USD" }` kind.
fn number_of(value: &Value) -> Option<f64> {
    match value {
        Value::Number(number) => number.as_f64(),
        Value::String(text) => text
            .trim_start_matches(|c: char| !c.is_ascii_digit() && c != '-')
            .replace(',', "")
            .parse()
            .ok(),
        Value::Object(_) => ["amount", "value"]
            .iter()
            .find_map(|name| field(value, name))
            .and_then(number_of),
        _ => None,
    }
}

fn date_of(text: &str) -> Option<Date> {
    text.get(..10)?.parse().ok()
}

fn address_of(value: &Value) -> Option<Vec<String>> {
    if let Some(text) = value.as_str() {
        return Some(
            text.split(['\n', ','])
                .map(|line| line.trim().to_string())
                .collect(),
        );
    }
    let street = first_text(
        value,
        &["street", "line1", "street_address", "address1", "address"],
    )?;
    let town: Vec<String> = [
        &["city", "town"][..],
        &["state_code", "state", "region"],
        &["zip", "postal_code", "postcode"],
    ]
    .iter()
    .filter_map(|names| first_text(value, names))
    .collect();
    let mut lines = vec![street, town.join(" ")];
    lines.extend(first_text(value, &["country"]));
    lines.retain(|line| !line.is_empty());
    Some(lines)
}
