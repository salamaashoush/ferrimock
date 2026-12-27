//! Where a record is, and everything that follows from it.
//!
//! Fields inside a record were mutually independent, because every value
//! derived from `(seed, entity, ordinal, path)` and nothing else — so a user
//! in Tokyo got a French name, a `+44` phone and an `America/Bogota`
//! timezone. None of those is individually implausible and the combination is
//! impossible.
//!
//! A place is the honest form of a per-record latent: a *discrete*
//! confounder, where conditional independence given the place is the real
//! generative structure rather than an approximation of one. A continuous
//! shared factor would trade "every correlation is zero" for "every
//! correlation is equal" — rank-one with a flat residual spectrum, which is
//! its own signature — and only loadings fitted from a recording remove that.

use super::rng::rng;
use rand::RngExt;

/// How a postal code is written where a record is.
#[derive(Debug, Clone, Copy)]
pub enum PostalShape {
    /// `94107`
    Digits(usize),
    /// `060-0042`: so many digits, and as many behind a dash
    Dashed(usize, usize),
    /// `SW1A 2AA`
    UkOutwardInward,
    /// `1015 CJ`
    DigitsThenLetters,
}

/// A city, and what an address in it has to agree with.
#[derive(Debug, Clone, Copy)]
pub struct Town {
    pub city: &'static str,
    pub region: &'static str,
    pub region_code: &'static str,
    /// What the postal codes of the city begin with.
    pub postal: &'static str,
    /// Latitude and longitude of its middle.
    pub center: (f64, f64),
}

const fn town(
    city: &'static str,
    region: &'static str,
    region_code: &'static str,
    postal: &'static str,
    center: (f64, f64),
) -> Town {
    Town {
        city,
        region,
        region_code,
        postal,
        center,
    }
}

/// One place, and the values that have to agree with it.
#[derive(Debug, Clone, Copy)]
pub struct Place {
    pub locale: &'static str,
    pub country: &'static str,
    pub country_code: &'static str,
    pub currency: &'static str,
    pub timezone: &'static str,
    pub calling_code: &'static str,
    pub towns: &'static [Town],
    pub streets: &'static [&'static str],
    /// Whether the number stands before the street.
    pub number_first: bool,
    pub given: &'static [&'static str],
    pub family: &'static [&'static str],
    pub postal: PostalShape,
}

impl Place {
    #[must_use]
    pub fn person(&self) -> String {
        let (given, family) = self.names();
        format!("{given} {family}")
    }

    /// A given and a family name.
    #[must_use]
    pub fn names(&self) -> (&'static str, &'static str) {
        let mut source = rng();
        (
            pick(self.given, &mut source),
            pick(self.family, &mut source),
        )
    }

    #[must_use]
    pub fn city(&self) -> String {
        self.town().city.to_string()
    }

    #[must_use]
    pub fn town(&self) -> &Town {
        let at = rng().random_range(0..self.towns.len().max(1));
        self.towns.get(at).unwrap_or(&NOWHERE)
    }

    #[must_use]
    pub fn street_address(&self) -> String {
        let street = pick(self.streets, &mut rng());
        let number = rng().random_range(1..200);
        if self.number_first {
            format!("{number} {street}")
        } else {
            format!("{street} {number}")
        }
    }

    /// The line of an address that has the town in it.
    #[must_use]
    pub fn town_line(&self, town: &Town) -> String {
        let code = self.postal_code_in(town);
        match self.country_code {
            "US" => format!("{}, {} {code}", town.city, town.region_code),
            "GB" => format!("{} {code}", town.city),
            _ => format!("{code} {}", town.city),
        }
    }

    #[must_use]
    pub fn phone(&self) -> String {
        let mut source = rng();
        // The numbers that these two keep for examples.
        match self.country_code {
            "US" => {
                let area = super::contact::area_code();
                return format!("+1 {area} 555 01{:02}", source.random_range(0..100));
            }
            "GB" => return format!("+44 20 7946 0{:03}", source.random_range(0..1000)),
            _ => {}
        }
        let area = source.random_range(100..999);
        let line = source.random_range(1000..9999);
        let tail = source.random_range(100..999);
        format!("{} {area} {tail} {line}", self.calling_code)
    }

    #[must_use]
    pub fn postal_code(&self) -> String {
        self.postal_code_in(self.town())
    }

    /// A postal code of that town.
    #[must_use]
    pub fn postal_code_in(&self, town: &Town) -> String {
        const LETTERS: &[u8] = b"ABCDEFGHJLNPRSTUWXYZ";
        let mut source = rng();
        let mut digits = |known: &str, width: usize| {
            let mut code = known.to_owned();
            while code.len() < width {
                code.push(char::from(source.random_range(b'0'..=b'9')));
            }
            code
        };
        match self.postal {
            PostalShape::Digits(width) => digits(town.postal, width),
            PostalShape::Dashed(first, second) => {
                format!("{}-{}", digits(town.postal, first), digits("", second))
            }
            shape => {
                let numbers = match shape {
                    PostalShape::UkOutwardInward => format!(
                        "{}{} {}",
                        town.postal,
                        source.random_range(1..20),
                        source.random_range(1..10)
                    ),
                    _ => format!("{} ", digits(town.postal, 4)),
                };
                let letter = || {
                    let at = rng().random_range(0..LETTERS.len());
                    char::from(LETTERS.get(at).copied().unwrap_or(b'A'))
                };
                format!("{numbers}{}{}", letter(), letter())
            }
        }
    }
}

fn pick(from: &'static [&'static str], source: &mut impl rand::Rng) -> &'static str {
    if from.is_empty() {
        return "";
    }
    from.get(source.random_range(0..from.len()))
        .copied()
        .unwrap_or("")
}

/// Every place a record can be.
#[must_use]
pub fn places() -> &'static [Place] {
    const PLACES: [Place; 8] = [
        Place {
            locale: "en-US",
            country: "United States",
            country_code: "US",
            currency: "USD",
            timezone: "America/New_York",
            calling_code: "+1",
            towns: &[
                town("Austin", "Texas", "TX", "787", (30.2672, -97.7431)),
                town("Denver", "Colorado", "CO", "802", (39.7392, -104.9903)),
                town("Portland", "Oregon", "OR", "972", (45.5152, -122.6784)),
                town("Boston", "Massachusetts", "MA", "021", (42.3601, -71.0589)),
                town("Atlanta", "Georgia", "GA", "303", (33.7490, -84.3880)),
            ],
            streets: &[
                "Harbor Lane",
                "Maple Street",
                "Juniper Avenue",
                "Mill Road",
                "Summit Drive",
                "Orchard Court",
            ],
            number_first: true,
            given: &[
                "Ava", "Marcus", "Priya", "Devon", "Rosa", "Elliot", "Naomi", "Cole",
            ],
            family: &[
                "Whitfield",
                "Alvarez",
                "Okafor",
                "Brennan",
                "Nakamura",
                "Delgado",
                "Hollis",
                "Barnett",
            ],
            postal: PostalShape::Digits(5),
        },
        Place {
            locale: "en-GB",
            country: "United Kingdom",
            country_code: "GB",
            currency: "GBP",
            timezone: "Europe/London",
            calling_code: "+44",
            towns: &[
                town("Bristol", "England", "ENG", "BS", (51.4545, -2.5879)),
                town("Leeds", "England", "ENG", "LS", (53.8008, -1.5491)),
                town("Glasgow", "Scotland", "SCT", "G", (55.8642, -4.2518)),
                town("Cardiff", "Wales", "WLS", "CF", (51.4816, -3.1791)),
                town("Sheffield", "England", "ENG", "S", (53.3811, -1.4701)),
            ],
            streets: &[
                "Station Road",
                "Church Lane",
                "Victoria Street",
                "Mill Close",
                "Queens Terrace",
                "Elm Grove",
            ],
            number_first: true,
            given: &[
                "Imogen", "Rhys", "Aisha", "Callum", "Freya", "Dermot", "Nia", "Oscar",
            ],
            family: &[
                "Ashworth",
                "Pemberton",
                "Kaur",
                "Lockhart",
                "Okonjo",
                "Fairweather",
                "Hollingood",
                "Mackay",
            ],
            postal: PostalShape::UkOutwardInward,
        },
        Place {
            locale: "fr-FR",
            country: "France",
            country_code: "FR",
            currency: "EUR",
            timezone: "Europe/Paris",
            calling_code: "+33",
            towns: &[
                town(
                    "Lyon",
                    "Auvergne-Rhône-Alpes",
                    "ARA",
                    "6900",
                    (45.7640, 4.8357),
                ),
                town(
                    "Nantes",
                    "Pays de la Loire",
                    "PDL",
                    "4400",
                    (47.2184, -1.5536),
                ),
                town("Toulouse", "Occitanie", "OCC", "3100", (43.6047, 1.4442)),
                town("Rennes", "Bretagne", "BRE", "3500", (48.1173, -1.6778)),
                town("Strasbourg", "Grand Est", "GES", "6700", (48.5734, 7.7521)),
            ],
            streets: &[
                "rue des Lilas",
                "avenue de la Gare",
                "rue du Moulin",
                "boulevard Carnot",
                "place du Marché",
                "rue des Tilleuls",
            ],
            number_first: true,
            given: &[
                "Camille", "Thibault", "Alizee", "Mathis", "Solene", "Gaspard", "Amina", "Lucien",
            ],
            family: &[
                "Beaulieu",
                "Marchand",
                "Devaux",
                "Fontaine",
                "Perrin",
                "Lemoine",
                "Traore",
                "Chevalier",
            ],
            postal: PostalShape::Digits(5),
        },
        Place {
            locale: "de-DE",
            country: "Germany",
            country_code: "DE",
            currency: "EUR",
            timezone: "Europe/Berlin",
            calling_code: "+49",
            towns: &[
                town("Leipzig", "Sachsen", "SN", "041", (51.3397, 12.3731)),
                town(
                    "Freiburg",
                    "Baden-Württemberg",
                    "BW",
                    "791",
                    (47.9990, 7.8421),
                ),
                town("Bremen", "Bremen", "HB", "281", (53.0793, 8.8017)),
                town(
                    "Aachen",
                    "Nordrhein-Westfalen",
                    "NW",
                    "520",
                    (50.7753, 6.0839),
                ),
                town(
                    "Rostock",
                    "Mecklenburg-Vorpommern",
                    "MV",
                    "180",
                    (54.0924, 12.0991),
                ),
            ],
            streets: &[
                "Lindenstraße",
                "Bahnhofstraße",
                "Gartenweg",
                "Schillerstraße",
                "Am Markt",
                "Mühlenweg",
            ],
            number_first: false,
            given: &[
                "Lena",
                "Jonas",
                "Mirjam",
                "Tobias",
                "Annika",
                "Florian",
                "Katharina",
                "Sven",
            ],
            family: &[
                "Brandt",
                "Hofmann",
                "Kellner",
                "Reinhardt",
                "Vogel",
                "Ziegler",
                "Ackermann",
                "Sauer",
            ],
            postal: PostalShape::Digits(5),
        },
        Place {
            locale: "es-ES",
            country: "Spain",
            country_code: "ES",
            currency: "EUR",
            timezone: "Europe/Madrid",
            calling_code: "+34",
            towns: &[
                town(
                    "Valencia",
                    "Comunidad Valenciana",
                    "VC",
                    "460",
                    (39.4699, -0.3763),
                ),
                town("Sevilla", "Andalucía", "AN", "410", (37.3891, -5.9845)),
                town("Bilbao", "País Vasco", "PV", "480", (43.2630, -2.9350)),
                town("Granada", "Andalucía", "AN", "180", (37.1773, -3.5986)),
                town("Zaragoza", "Aragón", "AR", "500", (41.6488, -0.8891)),
            ],
            streets: &[
                "Calle Mayor",
                "Avenida del Puerto",
                "Calle de la Luna",
                "Plaza Nueva",
                "Calle del Olmo",
                "Paseo del Río",
            ],
            number_first: false,
            given: &[
                "Lucia", "Alvaro", "Nuria", "Iker", "Carmen", "Sergio", "Elena", "Bruno",
            ],
            family: &[
                "Iglesias", "Carrasco", "Mendoza", "Bautista", "Solana", "Quintero", "Rivas",
                "Aguirre",
            ],
            postal: PostalShape::Digits(5),
        },
        Place {
            locale: "ja-JP",
            country: "Japan",
            country_code: "JP",
            currency: "JPY",
            timezone: "Asia/Tokyo",
            calling_code: "+81",
            towns: &[
                town("Sapporo", "Hokkaido", "01", "060", (43.0618, 141.3545)),
                town("Fukuoka", "Fukuoka", "40", "810", (33.5902, 130.4017)),
                town("Sendai", "Miyagi", "04", "980", (38.2682, 140.8694)),
                town("Nagoya", "Aichi", "23", "460", (35.1815, 136.9066)),
                town("Kanazawa", "Ishikawa", "17", "920", (36.5613, 136.6562)),
            ],
            streets: &[
                "Sakura-dori",
                "Honmachi",
                "Midori-cho",
                "Asahi-machi",
                "Chuo-dori",
                "Minami-machi",
            ],
            number_first: false,
            given: &[
                "Haruka", "Sota", "Yuina", "Kenji", "Mio", "Takumi", "Nanami", "Riku",
            ],
            family: &[
                "Nakamura",
                "Fujimoto",
                "Ishikawa",
                "Watanabe",
                "Kobayashi",
                "Sakamoto",
                "Uehara",
                "Morita",
            ],
            postal: PostalShape::Dashed(3, 4),
        },
        Place {
            locale: "pt-BR",
            country: "Brazil",
            country_code: "BR",
            currency: "BRL",
            timezone: "America/Sao_Paulo",
            calling_code: "+55",
            towns: &[
                town("Curitiba", "Paraná", "PR", "80", (-25.4284, -49.2733)),
                town("Recife", "Pernambuco", "PE", "50", (-8.0476, -34.8770)),
                town("Salvador", "Bahia", "BA", "40", (-12.9777, -38.5016)),
                town("Fortaleza", "Ceará", "CE", "60", (-3.7319, -38.5267)),
                town("Manaus", "Amazonas", "AM", "690", (-3.1190, -60.0217)),
            ],
            streets: &[
                "Rua das Flores",
                "Avenida Brasil",
                "Rua do Sol",
                "Rua da Praia",
                "Travessa São José",
                "Avenida das Palmeiras",
            ],
            number_first: false,
            given: &[
                "Beatriz", "Thiago", "Larissa", "Rafael", "Juliana", "Caio", "Renata", "Vinicius",
            ],
            family: &[
                "Cardoso",
                "Nascimento",
                "Barbosa",
                "Teixeira",
                "Moreira",
                "Fonseca",
                "Rocha",
                "Batista",
            ],
            postal: PostalShape::Dashed(5, 3),
        },
        Place {
            locale: "nl-NL",
            country: "Netherlands",
            country_code: "NL",
            currency: "EUR",
            timezone: "Europe/Amsterdam",
            calling_code: "+31",
            towns: &[
                town("Utrecht", "Utrecht", "UT", "35", (52.0907, 5.1214)),
                town("Eindhoven", "Noord-Brabant", "NB", "56", (51.4416, 5.4697)),
                town("Groningen", "Groningen", "GR", "97", (53.2194, 6.5665)),
                town("Haarlem", "Noord-Holland", "NH", "20", (52.3874, 4.6462)),
                town("Delft", "Zuid-Holland", "ZH", "26", (52.0116, 4.3571)),
            ],
            streets: &[
                "Dorpsstraat",
                "Molenweg",
                "Kerkstraat",
                "Lindelaan",
                "Stationsweg",
                "Julianalaan",
            ],
            number_first: false,
            given: &[
                "Sanne", "Bram", "Fenna", "Joost", "Maaike", "Ruben", "Lotte", "Daan",
            ],
            family: &[
                "Vermeulen",
                "Kuiper",
                "Bakhuis",
                "Verhoeven",
                "Hendriks",
                "Dijkstra",
                "Wolters",
                "Molenaar",
            ],
            postal: PostalShape::DigitsThenLetters,
        },
    ];
    &PLACES
}

/// Which place one derived word lands in.
#[must_use]
pub fn place_of(derived: u64) -> &'static Place {
    let held = places();
    let at = usize::try_from(derived % held.len() as u64).unwrap_or(0);
    held.get(at).unwrap_or_else(|| {
        // A static table with entries always has a first one; this is the
        // borrow checker's price for saying so.
        held.first().unwrap_or(&PLACELESS)
    })
}

const NOWHERE: Town = town("Springfield", "Illinois", "IL", "627", (39.7817, -89.6501));

/// The place that is meant where nobody says one.
#[must_use]
pub fn usual() -> &'static Place {
    place_in("en-US").unwrap_or_else(|| place_of(0))
}

/// The place that a locale, a language or a country names: `de-DE`, `de_DE`, `de`, `DE`.
#[must_use]
pub fn place_in(name: &str) -> Option<&'static Place> {
    let same = |known: &str| known.eq_ignore_ascii_case(&name.replace('_', "-"));
    let find = |is_it: &dyn Fn(&Place) -> bool| places().iter().find(|place| is_it(place));
    find(&|place| same(place.locale))
        .or_else(|| find(&|place| name == place.country_code))
        .or_else(|| find(&|place| place.locale.split('-').next().is_some_and(same)))
        .or_else(|| find(&|place| same(place.country_code)))
}

/// The fallback a table with no entries would need, which the table above
/// never is.
static PLACELESS: Place = Place {
    locale: "en-US",
    country: "United States",
    country_code: "US",
    currency: "USD",
    timezone: "UTC",
    calling_code: "+1",
    towns: &[NOWHERE],
    streets: &["Main Street"],
    number_first: true,
    given: &["Alex"],
    family: &["Doe"],
    postal: PostalShape::Digits(5),
};

#[cfg(test)]
mod tests;
