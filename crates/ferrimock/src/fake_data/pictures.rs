//! Pictures of things.
//!
//! What an application shows a picture of is mostly one of these: somebody, a
//! place, something to buy, a brand, a screen, a chart, a page. Each is drawn
//! anew for each seed, from parts that go together, and looks like one of its
//! kind at the size of a thumbnail as well as on a whole screen.

// This is the arithmetic of drawings. `x`, `y`, `w`, `h` and `r` are what these
// are called there. `mul_add` is a call into libm wherever the target is not
// built with FMA, and hides a sum that is right to a thousandth of a pixel. A
// loop over a width in steps of a width compares floats, and always ends.
#![allow(
    clippy::many_single_char_names,
    clippy::suboptimal_flops,
    clippy::while_float
)]

use image::{Rgba, RgbaImage};
use rand::RngExt as _;
use serde_json::Value;

use super::canvas::{
    Anchor, Canvas, Color, Paint, Path, hsl, mixed, readable_on, shade, text_width,
};
use super::matter::{self, Facts, between, digits, pick, whole, word};
use super::rng;

/// What is asked of a picture. Each kind takes what it has a use for.
#[derive(Debug, Clone, Default)]
pub struct Wanted {
    pub width: u32,
    pub height: u32,
    /// What it says, or whom or what it is of.
    pub text: Option<String>,
    pub title: Option<String>,
    pub color: Option<[u8; 3]>,
    pub background: Option<[u8; 3]>,
    /// Which one of a kind: `sea` of a photo, `donut` of a chart.
    pub style: Option<String>,
    pub dark: bool,
    pub points: Option<usize>,
    pub values: Vec<f64>,
    pub labels: Vec<String>,
}

/// A picture as it was drawn.
pub(crate) enum Picture {
    Drawn(Canvas),
    /// With what only pixels have.
    Pixels(RgbaImage),
}

impl Picture {
    pub fn pixels(self) -> RgbaImage {
        match self {
            Self::Drawn(canvas) => canvas.pixels(),
            Self::Pixels(image) => image,
        }
    }
}

/// The kinds that are drawn here, and the styles that some come in.
pub(crate) const KINDS: &[(&str, &[&str])] = &[
    ("person", &[]),
    (
        "photo",
        &["mountains", "sea", "city", "forest", "desert", "night"],
    ),
    (
        "product",
        &[
            "bottle", "mug", "lamp", "box", "chair", "phone", "shoe", "book",
        ],
    ),
    ("food", &["pizza", "salad", "soup", "cake"]),
    ("logo", &["rings", "blocks", "wave", "leaf", "letter"]),
    ("icon", &[]),
    ("banner", &[]),
    ("cover", &[]),
    ("chart", CHARTS),
    (
        "screenshot",
        &["dashboard", "table", "login", "chat", "editor", "phone"],
    ),
    ("code", &[]),
    ("terminal", &[]),
    ("diagram", &[]),
    ("map", &[]),
    ("floorplan", &[]),
    ("blueprint", &[]),
    ("heatmap", &["activity", "matrix"]),
    ("card", &[]),
    ("badge", &[]),
    ("signature", &[]),
    ("waveform", &[]),
    ("pattern", &["dots", "waves", "triangles", "grid"]),
    ("empty", &[]),
];

pub(crate) const CHARTS: &[&str] = &[
    "bar",
    "grouped",
    "stacked",
    "line",
    "area",
    "pie",
    "donut",
    "scatter",
    "radar",
    "gauge",
    "candlestick",
    "funnel",
    "sparkline",
];

const INK: Color = [31, 41, 55];
const MUTED: Color = [107, 114, 128];
const FAINT: Color = [229, 231, 235];
const PAPER: Color = [255, 255, 255];

/// Colours that go with one another, with the first in the lead.
fn palette(lead: Option<Color>) -> [Color; 5] {
    const HUES: [f32; 8] = [214.0, 12.0, 160.0, 262.0, 34.0, 190.0, 336.0, 142.0];
    let hue = pick(&HUES).unwrap_or(214.0);
    let first = lead.unwrap_or_else(|| hsl(hue, 0.68, 0.48));
    [
        first,
        hsl(hue + 38.0, 0.62, 0.56),
        hsl(hue + 150.0, 0.45, 0.48),
        hsl(hue - 32.0, 0.7, 0.62),
        hsl(hue + 200.0, 0.5, 0.6),
    ]
}

fn chance(one_in: u32) -> bool {
    whole(1, one_in) == 1
}

fn near(low: f32, high: f32) -> f32 {
    rng::rng().random_range(low..high.max(low + 0.001))
}

/// Draw one. `None` for a kind that there is not.
pub(crate) fn draw(kind: &str, wanted: &Wanted) -> Option<Picture> {
    let style = wanted.style.as_deref();
    let (_, styles) = KINDS.iter().find(|(name, _)| *name == kind)?;
    let style = style
        .filter(|style| styles.contains(style))
        .or_else(|| match kind {
            // The usual one, and not any of them.
            "chart" => Some("bar"),
            "screenshot" => Some("dashboard"),
            "heatmap" => Some("activity"),
            _ => pick(styles),
        })
        .unwrap_or("");
    let mut canvas = Canvas::new(wanted.width.max(1), wanted.height.max(1));
    let c = &mut canvas;
    match kind {
        "person" => person(c, wanted),
        "photo" => return Some(Picture::Pixels(photo(wanted, style))),
        "product" => product(c, wanted, style),
        "food" => food(c, wanted, style),
        "logo" => logo(c, wanted, style),
        "icon" => icon(c, wanted),
        "banner" => banner(c, wanted),
        "cover" => cover(c, wanted),
        "chart" => chart(c, wanted, style),
        "screenshot" => screenshot(c, wanted, style),
        "code" => code(c, wanted),
        "terminal" => terminal(c, wanted),
        "diagram" => diagram(c, wanted),
        "map" => map(c, wanted),
        "floorplan" => floorplan(c, wanted),
        "blueprint" => blueprint(c, wanted),
        "heatmap" => heatmap(c, wanted, style),
        "card" => card(c, wanted),
        "badge" => badge(c, wanted),
        "signature" => signature(c, wanted),
        "waveform" => waveform(c, wanted),
        "pattern" => pattern(c, wanted, style),
        "empty" => empty(c, wanted),
        _ => return None,
    }
    Some(Picture::Drawn(canvas))
}

// ----- People -----

const SKIN: [Color; 6] = [
    [255, 224, 199],
    [244, 201, 168],
    [224, 172, 132],
    [187, 128, 88],
    [141, 89, 56],
    [94, 58, 38],
];
const HAIR: [Color; 7] = [
    [38, 28, 26],
    [74, 46, 32],
    [122, 78, 48],
    [176, 124, 70],
    [218, 180, 120],
    [150, 62, 40],
    [176, 176, 180],
];

fn person(c: &mut Canvas, wanted: &Wanted) {
    let ground = wanted
        .background
        .unwrap_or_else(|| hsl(near(0.0, 360.0), 0.5, 0.84));
    c.background(ground);
    let size = c.width.min(c.height);
    let (x, y) = (c.width / 2.0, c.height / 2.0);
    portrait(c, x, y, size, wanted.color);
}

/// Head and shoulders in a square of `size` around a point.
fn portrait(c: &mut Canvas, x: f32, y: f32, size: f32, clothes: Option<Color>) {
    let u = size / 100.0;
    let skin = pick(&SKIN).unwrap_or(SKIN[1]);
    let hair = pick(&HAIR).unwrap_or(HAIR[0]);
    let clothes = clothes.unwrap_or_else(|| hsl(near(0.0, 360.0), 0.45, 0.45));
    let shadow = shade(skin, -0.14);
    let style = whole(0, 5);
    let at = |dx: f32, dy: f32| (dx.mul_add(u, x), dy.mul_add(u, y));
    let bottom = c.height.max(50.0f32.mul_add(u, y));

    // What is behind the head comes first.
    if style == 1 || style == 4 {
        let (left, top) = at(-24.0, -26.0);
        c.fill(
            Path::round(
                left,
                top,
                48.0 * u,
                if style == 1 { 56.0 } else { 44.0 } * u,
                22.0 * u,
            ),
            hair,
        );
    }
    let (sx, sy) = at(0.0, 24.0);
    c.fill(
        Path::new()
            .go(38.0f32.mul_add(-u, sx), bottom)
            .curve(
                (36.0f32.mul_add(-u, sx), 6.0f32.mul_add(u, sy)),
                (20.0f32.mul_add(-u, sx), 2.0f32.mul_add(u, sy)),
                (9.0f32.mul_add(-u, sx), sy),
            )
            .line(9.0f32.mul_add(u, sx), sy)
            .curve(
                (20.0f32.mul_add(u, sx), 2.0f32.mul_add(u, sy)),
                (36.0f32.mul_add(u, sx), 6.0f32.mul_add(u, sy)),
                (38.0f32.mul_add(u, sx), bottom),
            )
            .close(),
        clothes,
    );
    let (nx, ny) = at(-7.5, 10.0);
    c.fill(Path::round(nx, ny, 15.0 * u, 20.0 * u, 7.0 * u), shadow);
    if chance(2) {
        // A collar.
        let (kx, ky) = at(0.0, 34.0);
        c.fill(
            Path::through(&[at(-11.0, 23.0), (kx, ky), at(-6.0, 38.0), at(-15.0, 26.0)]).close(),
            shade(clothes, 0.55),
        );
        c.fill(
            Path::through(&[at(11.0, 23.0), (kx, ky), at(6.0, 38.0), at(15.0, 26.0)]).close(),
            shade(clothes, 0.55),
        );
    }

    let (hx, hy) = at(0.0, -6.0);
    for side in [-1.0_f32, 1.0] {
        c.fill(
            Path::ellipse(
                side.mul_add(19.0 * u, hx),
                2.0f32.mul_add(u, hy),
                4.0 * u,
                5.5 * u,
            ),
            shadow,
        );
    }
    c.fill(Path::ellipse(hx, hy, 19.0 * u, 23.0 * u), skin);

    // Hair over the forehead.
    let top = |dx: f32, dy: f32| at(dx, dy - 6.0);
    match style {
        5 => {}
        2 => {
            for step in 0..9_i16 {
                let share = f32::from(step) / 8.0;
                let (cx, cy) = top(
                    (share - 0.5).mul_add(40.0, 0.0),
                    ((share - 0.5) * 2.0).powi(2).mul_add(13.0, -20.0),
                );
                c.fill(Path::circle(cx, cy, 7.5 * u), hair);
            }
        }
        3 => c.fill(
            Path::new()
                .go(top(-19.5, -2.0).0, top(-19.5, -2.0).1)
                .curve(top(-22.0, -30.0), top(22.0, -30.0), top(19.5, -2.0))
                .curve(top(16.0, -14.0), top(4.0, -15.0), top(-8.0, -15.0))
                .curve(top(-14.0, -14.0), top(-18.0, -8.0), top(-19.5, -2.0))
                .close(),
            hair,
        ),
        _ => c.fill(
            Path::new()
                .go(top(-20.0, 2.0).0, top(-20.0, 2.0).1)
                .curve(top(-25.0, -32.0), top(25.0, -32.0), top(20.0, 2.0))
                .curve(top(17.0, -10.0), top(10.0, -13.0), top(2.0, -16.0))
                .curve(top(-6.0, -9.0), top(-15.0, -8.0), top(-20.0, 2.0))
                .close(),
            hair,
        ),
    }

    let glasses = chance(3);
    for side in [-1.0_f32, 1.0] {
        let (ex, ey) = at(side * 7.5, -5.0);
        c.fill(Path::ellipse(ex, ey, 3.3 * u, 2.4 * u), PAPER);
        c.fill(Path::circle(ex, ey, 1.75 * u), [52, 40, 36]);
        c.stroke(
            Path::new()
                .go(3.6f32.mul_add(-u, ex), 5.0f32.mul_add(-u, ey))
                .bend(
                    (ex, 6.6f32.mul_add(-u, ey)),
                    (3.6f32.mul_add(u, ex), 5.0f32.mul_add(-u, ey)),
                ),
            1.3 * u,
            shade(hair, -0.2),
        );
        if glasses {
            c.stroke(
                Path::round(
                    5.6f32.mul_add(-u, ex),
                    4.6f32.mul_add(-u, ey),
                    11.2 * u,
                    9.4 * u,
                    4.0 * u,
                ),
                1.1 * u,
                INK,
            );
        }
    }
    if glasses {
        c.stroke(
            Path::through(&[at(-1.9, -5.0), at(1.9, -5.0)]),
            1.1 * u,
            INK,
        );
    }
    c.stroke(
        Path::new()
            .go(at(0.6, -3.0).0, at(0.6, -3.0).1)
            .bend(at(3.2, 3.0), at(-0.4, 3.0)),
        1.1 * u,
        shadow,
    );
    if !matches!(style, 1 | 4) && chance(3) {
        c.fill(
            Path::new()
                .go(at(-17.0, 0.0).0, at(-17.0, 0.0).1)
                .curve(at(-15.0, 24.0), at(15.0, 24.0), at(17.0, 0.0))
                .curve(at(12.0, 5.0), at(8.0, 4.0), at(0.0, 5.0))
                .curve(at(-8.0, 4.0), at(-12.0, 5.0), at(-17.0, 0.0))
                .close(),
            shade(hair, 0.06),
        );
    }
    c.stroke(
        Path::new()
            .go(at(-5.0, 8.0).0, at(-5.0, 8.0).1)
            .bend(at(0.0, 12.5), at(5.0, 8.0)),
        1.5 * u,
        [168, 72, 70],
    );
}

// ----- Places -----

/// Heights along a line, rough near by and smooth far off.
#[allow(clippy::cast_precision_loss)]
fn ridge(width: f32, base: f32, tall: f32, rough: usize) -> Vec<(f32, f32)> {
    let mut heights = vec![near(0.2, 0.9), near(0.2, 0.9)];
    let mut swing = 0.5;
    for _ in 0..rough {
        let mut next = Vec::with_capacity(heights.len() * 2);
        for pair in heights.windows(2) {
            if let [one, two] = pair {
                next.push(*one);
                next.push(f32::midpoint(*one, *two) + near(-swing, swing));
            }
        }
        next.extend(heights.last());
        heights = next;
        swing *= 0.52;
    }
    let steps = (heights.len() - 1).max(1) as f32;
    heights
        .iter()
        .enumerate()
        .map(|(at, height)| {
            (
                at as f32 / steps * width,
                tall.mul_add(-height.clamp(0.0, 1.2), base),
            )
        })
        .collect()
}

fn down_to(mut line: Vec<(f32, f32)>, width: f32, floor: f32) -> Path {
    line.push((width, floor));
    line.push((0.0, floor));
    Path::through(&line).close()
}

#[allow(clippy::too_many_lines, clippy::cast_precision_loss)]
fn photo(wanted: &Wanted, style: &str) -> RgbaImage {
    let mut c = Canvas::new(wanted.width.max(1), wanted.height.max(1));
    let (w, h) = (c.width, c.height);
    let (high, low): (Color, Color) = match style {
        "night" => ([10, 16, 44], [58, 62, 110]),
        "desert" => ([96, 148, 196], [250, 214, 160]),
        "city" => pick(&[
            ([44, 62, 110], [250, 166, 120]),
            ([92, 140, 200], [214, 228, 240]),
        ])
        .unwrap_or(([92, 140, 200], [214, 228, 240])),
        _ => pick(&[
            ([62, 124, 190], [206, 226, 240]),
            ([70, 84, 140], [250, 178, 130]),
            ([104, 150, 196], [244, 224, 206]),
        ])
        .unwrap_or(([62, 124, 190], [206, 226, 240])),
    };
    let horizon = h * match style {
        "sea" => near(0.5, 0.6),
        "city" => 0.86,
        _ => near(0.62, 0.74),
    };
    c.background(Paint::down(0.0, horizon, high, low));

    let sun = (near(w * 0.18, w * 0.82), near(h * 0.14, h * 0.4));
    let radius = w.min(h) * 0.045;
    if style == "night" {
        for _ in 0..whole(70, 150) {
            c.fill(
                Path::circle(
                    near(0.0, w),
                    near(0.0, horizon),
                    near(0.3, 1.0) * w.min(h) / 420.0,
                ),
                Paint::see_through([255, 250, 235], near(0.3, 1.0)),
            );
        }
        c.fill(Path::circle(sun.0, sun.1, radius * 1.3), [244, 240, 222]);
        c.fill(
            Path::circle(
                radius.mul_add(0.55, sun.0),
                radius.mul_add(-0.25, sun.1),
                radius * 1.15,
            ),
            mixed(high, low, sun.1 / horizon),
        );
    } else {
        c.fill(
            Path::circle(sun.0, sun.1, radius * 7.0),
            Paint::Radial(
                sun,
                radius * 7.0,
                vec![
                    (0.0, [255, 246, 220], 0.75),
                    (0.3, [255, 232, 190], 0.28),
                    (1.0, [255, 232, 190], 0.0),
                ],
            ),
        );
        c.fill(Path::circle(sun.0, sun.1, radius), [255, 249, 230]);
        for _ in 0..whole(2, 5) {
            let (cx, cy, size) = (
                near(0.0, w),
                near(h * 0.06, horizon * 0.62),
                near(0.05, 0.13) * w,
            );
            for _ in 0..7 {
                let (dx, r) = (near(-size, size), near(0.18, 0.42) * size);
                c.fill(
                    Path::ellipse(cx + dx, r.mul_add(-0.25, cy), r * 1.7, r * 0.62),
                    Paint::see_through([255; 3], 0.24),
                );
            }
        }
    }

    match style {
        "sea" => {
            let deep: Color = mixed([14, 74, 104], high, 0.25);
            c.fill(
                Path::rect(0.0, horizon, w, h - horizon),
                Paint::down(horizon, h, mixed(deep, low, 0.55), deep),
            );
            c.fill(
                down_to(ridge(w, horizon + 1.0, h * 0.09, 5), w, horizon + 1.0),
                mixed([70, 92, 120], low, 0.45),
            );
            // Light on the water, wider the nearer it is.
            for step in 0..70 {
                let share = (step as f32 / 70.0).powf(1.4);
                let y = (h - horizon).mul_add(share, horizon);
                let spread = radius.mul_add(1.0, share * w * 0.16);
                c.fill(
                    Path::ellipse(
                        sun.0 + near(-spread, spread),
                        y,
                        near(0.4, 1.4) * spread.mul_add(0.32, 2.0),
                        share.mul_add(h * 0.004, 0.6),
                    ),
                    Paint::see_through([255, 240, 205], 0.5),
                );
            }
            for step in 0..26 {
                let share = (step as f32 / 26.0).powi(2);
                let y = (h - horizon).mul_add(share, horizon);
                let x = near(0.0, w);
                c.stroke(
                    Path::new()
                        .go(x, y)
                        .bend((x + w * 0.04, h.mul_add(-0.004, y)), (x + w * 0.08, y)),
                    share.mul_add(h * 0.004, 0.5),
                    Paint::see_through([255; 3], 0.22),
                );
            }
        }
        "city" => {
            for (row, tall) in [(0, 0.62), (1, 0.48), (2, 0.34)] {
                let color = mixed(
                    mixed(high, low, 0.75),
                    [22, 28, 46],
                    0.35 + row as f32 * 0.25,
                );
                let mut x = -w * 0.03;
                while x < w {
                    let across = near(0.045, 0.1) * w;
                    let up = near(0.45, 1.0) * tall * h;
                    c.fill(Path::rect(x, h - up, across, up), color);
                    if chance(4) {
                        c.stroke(
                            Path::through(&[
                                (x + across / 2.0, h - up),
                                (x + across / 2.0, h.mul_add(-0.05, h - up)),
                            ]),
                            w / 500.0,
                            color,
                        );
                    }
                    let cell = (w / 110.0).max(3.0);
                    let mut wy = cell.mul_add(1.4, h - up);
                    while wy < h {
                        let mut wx = cell.mul_add(0.8, x);
                        while wx < cell.mul_add(-0.8, x + across) {
                            if chance(3) {
                                c.fill(
                                    Path::rect(wx, wy, cell * 0.55, cell * 0.8),
                                    Paint::see_through([255, 224, 150], 0.35 + row as f32 * 0.2),
                                );
                            }
                            wx += cell * 1.25;
                        }
                        wy += cell * 1.7;
                    }
                    x += across + near(0.0, 0.006) * w;
                }
            }
        }
        _ => {
            let (far, close): (Color, Color) = match style {
                "desert" => ([222, 170, 120], [176, 108, 62]),
                "night" => ([46, 52, 92], [10, 14, 30]),
                "forest" => ([104, 140, 132], [22, 52, 40]),
                _ => ([128, 150, 176], [44, 72, 58]),
            };
            let layers = 5;
            for layer in 0..layers {
                let share = layer as f32 / (layers - 1) as f32;
                let base = (h * 1.02 - horizon).mul_add(share, horizon);
                let tall = h * match style {
                    "desert" => 0.12,
                    "mountains" => share.mul_add(-0.22, 0.42),
                    _ => 0.26,
                };
                let rough = match style {
                    "desert" => 2,
                    "mountains" => 7,
                    _ => 5,
                };
                let line = ridge(w, base, tall, rough);
                let color = mixed(mixed(far, low, 0.35 * (1.0 - share)), close, share);
                let path = if style == "desert" {
                    let mut path = Path::smooth(&line);
                    path = path.line(w, h).line(0.0, h).close();
                    path
                } else {
                    down_to(line.clone(), w, h)
                };
                let top = line.iter().map(|(_, y)| *y).fold(h, f32::min);
                c.fill(
                    path,
                    Paint::down(top, h, shade(color, 0.1), shade(color, -0.12)),
                );
                if style == "mountains" && layer < 2 {
                    // Snow on what is highest.
                    let snow = (top - base).mul_add(-0.36, top);
                    for pair in line.windows(3) {
                        if let [one, two, three] = pair
                            && two.1 < snow
                        {
                            c.fill(
                                Path::through(&[
                                    *one,
                                    *two,
                                    *three,
                                    (two.0, two.1 + (snow - two.1) * 0.7),
                                ])
                                .close(),
                                Paint::see_through([246, 249, 252], 0.8),
                            );
                        }
                    }
                }
                if matches!(style, "forest" | "mountains") && layer >= 2 {
                    let tree = h * share.mul_add(0.11, 0.015);
                    let mut x = 0.0;
                    while x < w {
                        let at = line
                            .iter()
                            .rev()
                            .find(|(lx, _)| *lx <= x)
                            .map_or(base, |(_, y)| *y);
                        let tall = tree * near(0.7, 1.25);
                        let foot = tall.mul_add(0.25, at);
                        for part in 0..3 {
                            let up = part as f32 * tall * 0.27;
                            let wide = tall * 0.055f32.mul_add(-(part as f32), 0.23);
                            c.fill(
                                Path::through(&[
                                    (x - wide, foot - up),
                                    (x, tall.mul_add(-0.46, foot - up)),
                                    (x + wide, foot - up),
                                ])
                                .close(),
                                shade(color, near(-0.26, -0.06)),
                            );
                        }
                        x += tree * near(0.2, 0.52);
                    }
                }
            }
        }
    }

    let mut image = c.pixels();
    finish(&mut image, 7.0, 0.32);
    image
}

/// What a lens and a sensor add: darker corners and grain.
#[allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss
)]
fn finish(image: &mut RgbaImage, grain: f32, corners: f32) {
    let (w, h) = (image.width() as f32, image.height() as f32);
    let mut source = rng::rng();
    for (x, y, pixel) in image.enumerate_pixels_mut() {
        let far = ((x as f32 / w - 0.5) * 2.0).hypot((y as f32 / h - 0.5) * 2.0)
            / std::f32::consts::SQRT_2;
        let light = far.powi(3).mul_add(-corners, 1.0);
        let noise = source.random_range(-grain..grain.max(-grain + 0.001));
        for channel in pixel.0.iter_mut().take(3) {
            *channel = f32::from(*channel).mul_add(light, noise).clamp(0.0, 255.0) as u8;
        }
    }
}

// ----- Things -----

fn stage(c: &mut Canvas, wanted: &Wanted) -> (f32, f32, f32, Color) {
    let ground = wanted
        .background
        .unwrap_or_else(|| hsl(near(0.0, 360.0), 0.18, 0.93));
    c.background(Paint::Radial(
        (c.width / 2.0, c.height * 0.42),
        c.width.max(c.height) * 0.75,
        vec![
            (0.0, shade(ground, 0.45), 1.0),
            (1.0, shade(ground, -0.07), 1.0),
        ],
    ));
    let u = c.width.min(c.height) / 100.0;
    let color = wanted
        .color
        .unwrap_or_else(|| hsl(near(0.0, 360.0), 0.5, 0.45));
    (c.width / 2.0, c.height / 2.0, u, color)
}

/// Light from the left on something round.
fn turned(left: f32, width: f32, color: Color) -> Paint {
    Paint::Linear(
        (left, 0.0),
        (left + width, 0.0),
        vec![
            (0.0, shade(color, -0.22), 1.0),
            (0.28, shade(color, 0.3), 1.0),
            (0.55, color, 1.0),
            (1.0, shade(color, -0.38), 1.0),
        ],
    )
}

fn shadow(c: &mut Canvas, x: f32, y: f32, across: f32) {
    for step in 0..5_i16 {
        let grow = f32::from(step).mul_add(0.09, 0.7);
        c.fill(
            Path::ellipse(x, y, across * grow, across * grow * 0.13),
            Paint::see_through([20, 24, 32], 0.07),
        );
    }
}

#[allow(clippy::too_many_lines)]
fn product(c: &mut Canvas, wanted: &Wanted, style: &str) {
    let (x, y, u, color) = stage(c, wanted);
    let floor = 34.0f32.mul_add(u, y);
    let brand = wanted
        .text
        .clone()
        .unwrap_or_else(|| word(&["NORD", "Mira", "Plain", "OAK", "Halden"]).to_string());
    let dark: Color = [44, 48, 56];
    match style {
        "bottle" => {
            shadow(c, x, floor, 17.0 * u);
            c.fill(
                Path::round(
                    4.0f32.mul_add(-u, x),
                    38.0f32.mul_add(-u, y),
                    8.0 * u,
                    12.0 * u,
                    1.5 * u,
                ),
                turned(4.0f32.mul_add(-u, x), 8.0 * u, dark),
            );
            c.fill(
                Path::new()
                    .go(4.0f32.mul_add(-u, x), 27.0f32.mul_add(-u, y))
                    .line(4.0f32.mul_add(u, x), 27.0f32.mul_add(-u, y))
                    .curve(
                        (5.0f32.mul_add(u, x), 18.0f32.mul_add(-u, y)),
                        (13.0f32.mul_add(u, x), 18.0f32.mul_add(-u, y)),
                        (13.0f32.mul_add(u, x), 8.0f32.mul_add(-u, y)),
                    )
                    .line(13.0f32.mul_add(u, x), 3.0f32.mul_add(-u, floor))
                    .bend(
                        (13.0f32.mul_add(u, x), floor),
                        (10.0f32.mul_add(u, x), floor),
                    )
                    .line(10.0f32.mul_add(-u, x), floor)
                    .bend(
                        (13.0f32.mul_add(-u, x), floor),
                        (13.0f32.mul_add(-u, x), 3.0f32.mul_add(-u, floor)),
                    )
                    .line(13.0f32.mul_add(-u, x), 8.0f32.mul_add(-u, y))
                    .curve(
                        (13.0f32.mul_add(-u, x), 18.0f32.mul_add(-u, y)),
                        (5.0f32.mul_add(-u, x), 18.0f32.mul_add(-u, y)),
                        (4.0f32.mul_add(-u, x), 27.0f32.mul_add(-u, y)),
                    )
                    .close(),
                turned(13.0f32.mul_add(-u, x), 26.0 * u, color),
            );
            c.fill(
                Path::rect(
                    13.0f32.mul_add(-u, x),
                    0.0f32.mul_add(u, y),
                    26.0 * u,
                    20.0 * u,
                ),
                turned(13.0f32.mul_add(-u, x), 26.0 * u, [246, 243, 236]),
            );
            c.bold(
                &brand,
                x,
                10.0f32.mul_add(u, y),
                6.0 * u,
                INK,
                Anchor::Middle,
            );
            c.text(
                "500 ml",
                x,
                16.0f32.mul_add(u, y),
                3.0 * u,
                MUTED,
                Anchor::Middle,
            );
        }
        "mug" => {
            shadow(c, 3.0f32.mul_add(u, x), floor, 27.0 * u);
            c.stroke(
                Path::ellipse(
                    24.0f32.mul_add(u, x),
                    6.0f32.mul_add(u, y),
                    9.0 * u,
                    12.0 * u,
                ),
                5.0 * u,
                shade(color, -0.12),
            );
            c.fill(
                Path::round(
                    22.0f32.mul_add(-u, x),
                    16.0f32.mul_add(-u, y),
                    44.0 * u,
                    50.0 * u,
                    7.0 * u,
                ),
                turned(22.0f32.mul_add(-u, x), 44.0 * u, color),
            );
            c.fill(
                Path::ellipse(x, 16.0f32.mul_add(-u, y), 22.0 * u, 5.0 * u),
                shade(color, 0.25),
            );
            c.fill(
                Path::ellipse(x, 15.4f32.mul_add(-u, y), 19.5 * u, 3.9 * u),
                [66, 40, 26],
            );
            c.bold(
                &brand,
                x,
                12.0f32.mul_add(u, y),
                7.0 * u,
                readable_on(color),
                Anchor::Middle,
            );
        }
        "lamp" => {
            c.fill(
                Path::ellipse(x, 6.0f32.mul_add(u, y), 40.0 * u, 34.0 * u),
                Paint::Radial(
                    (x, 2.0f32.mul_add(-u, y)),
                    42.0 * u,
                    vec![(0.0, [255, 240, 200], 0.8), (1.0, [255, 240, 200], 0.0)],
                ),
            );
            shadow(c, x, floor, 20.0 * u);
            c.fill(
                Path::rect(
                    1.2f32.mul_add(-u, x),
                    6.0f32.mul_add(-u, y),
                    2.4 * u,
                    floor - y + 4.0 * u,
                ),
                dark,
            );
            c.fill(Path::ellipse(x, floor, 15.0 * u, 2.8 * u), dark);
            c.fill(
                Path::through(&[
                    (13.0f32.mul_add(-u, x), 38.0f32.mul_add(-u, y)),
                    (13.0f32.mul_add(u, x), 38.0f32.mul_add(-u, y)),
                    (24.0f32.mul_add(u, x), 6.0f32.mul_add(-u, y)),
                    (24.0f32.mul_add(-u, x), 6.0f32.mul_add(-u, y)),
                ])
                .close(),
                turned(24.0f32.mul_add(-u, x), 48.0 * u, color),
            );
            c.fill(
                Path::ellipse(x, 6.0f32.mul_add(-u, y), 24.0 * u, 3.0 * u),
                [255, 246, 214],
            );
        }
        "chair" => {
            shadow(c, x, floor, 26.0 * u);
            for (from, to) in [(-15.0, -19.0), (15.0, 19.0), (-9.0, -11.0), (9.0, 11.0)] {
                c.stroke(
                    Path::through(&[
                        (f32::mul_add(from, u, x), 8.0f32.mul_add(u, y)),
                        (f32::mul_add(to, u, x), floor),
                    ]),
                    2.4 * u,
                    [168, 122, 78],
                );
            }
            c.fill(
                Path::round(
                    18.0f32.mul_add(-u, x),
                    36.0f32.mul_add(-u, y),
                    36.0 * u,
                    34.0 * u,
                    11.0 * u,
                ),
                turned(18.0f32.mul_add(-u, x), 36.0 * u, color),
            );
            c.fill(
                Path::round(
                    21.0f32.mul_add(-u, x),
                    3.0f32.mul_add(-u, y),
                    42.0 * u,
                    11.0 * u,
                    5.0 * u,
                ),
                Paint::down(
                    3.0f32.mul_add(-u, y),
                    8.0f32.mul_add(u, y),
                    shade(color, 0.25),
                    shade(color, -0.25),
                ),
            );
        }
        "phone" => {
            shadow(c, x, floor, 18.0 * u);
            c.fill(
                Path::round(
                    17.0f32.mul_add(-u, x),
                    38.0f32.mul_add(-u, y),
                    34.0 * u,
                    71.0 * u,
                    5.0 * u,
                ),
                [26, 28, 34],
            );
            c.fill(
                Path::round(
                    15.6f32.mul_add(-u, x),
                    36.6f32.mul_add(-u, y),
                    31.2 * u,
                    68.2 * u,
                    4.0 * u,
                ),
                Paint::Linear(
                    (x, 36.0f32.mul_add(-u, y)),
                    (x + 20.0 * u, floor),
                    vec![
                        (0.0, shade(color, 0.35), 1.0),
                        (1.0, shade(color, -0.35), 1.0),
                    ],
                ),
            );
            c.fill(
                Path::round(
                    5.0f32.mul_add(-u, x),
                    34.6f32.mul_add(-u, y),
                    10.0 * u,
                    2.8 * u,
                    1.4 * u,
                ),
                [16, 18, 22],
            );
            c.text(
                &format!("{}:{:02}", whole(8, 21), whole(0, 59)),
                x,
                16.0f32.mul_add(-u, y),
                9.0 * u,
                PAPER,
                Anchor::Middle,
            );
            for row in 0..2_i16 {
                for column in 0..4_i16 {
                    c.fill(
                        Path::round(
                            f32::from(column).mul_add(7.2 * u, 13.2f32.mul_add(-u, x)),
                            f32::from(row).mul_add(7.4 * u, 14.0f32.mul_add(u, y)),
                            5.4 * u,
                            5.4 * u,
                            1.4 * u,
                        ),
                        Paint::see_through(PAPER, 0.75),
                    );
                }
            }
        }
        "shoe" => {
            let floor = 16.0f32.mul_add(u, y);
            shadow(c, x, 5.0f32.mul_add(u, floor), 38.0 * u);
            let at = |dx: f32, dy: f32| (dx.mul_add(u, x), dy.mul_add(u, y));
            c.fill(
                Path::new()
                    .go(at(-33.0, 14.0).0, at(-33.0, 14.0).1)
                    .curve(at(-36.0, -4.0), at(-33.0, -14.0), at(-28.0, -19.0))
                    .curve(at(-22.0, -12.0), at(-12.0, -14.0), at(-7.0, -19.0))
                    .curve(at(4.0, -4.0), at(14.0, 0.0), at(27.0, 2.0))
                    .curve(at(36.0, 4.0), at(37.0, 9.0), at(36.0, 14.0))
                    .close(),
                Paint::down(
                    at(0.0, -19.0).1,
                    at(0.0, 14.0).1,
                    shade(color, 0.22),
                    shade(color, -0.22),
                ),
            );
            c.fill(
                Path::round(
                    at(-35.0, 13.0).0,
                    at(0.0, 13.0).1,
                    72.0 * u,
                    7.0 * u,
                    3.5 * u,
                ),
                [246, 246, 244],
            );
            for step in 0..4_i16 {
                let dx = f32::from(step).mul_add(6.0, -5.0);
                c.stroke(
                    Path::through(&[
                        at(dx, f32::from(step).mul_add(3.4, -13.0)),
                        at(dx + 5.0, f32::from(step).mul_add(3.0, -17.0)),
                    ]),
                    1.6 * u,
                    PAPER,
                );
            }
            c.stroke(
                Path::new().go(at(-20.0, 8.0).0, at(-20.0, 8.0).1).curve(
                    at(-8.0, 6.0),
                    at(-2.0, 0.0),
                    at(2.0, -8.0),
                ),
                3.0 * u,
                shade(color, 0.6),
            );
        }
        "book" => {
            shadow(c, x, floor, 24.0 * u);
            c.fill(
                Path::rect(
                    20.0f32.mul_add(-u, x),
                    33.0f32.mul_add(-u, y),
                    43.0 * u,
                    65.0 * u,
                ),
                [240, 236, 226],
            );
            c.fill(
                Path::rect(
                    22.0f32.mul_add(-u, x),
                    35.0f32.mul_add(-u, y),
                    43.0 * u,
                    67.0 * u,
                ),
                Paint::Linear(
                    (22.0f32.mul_add(-u, x), 0.0),
                    (21.0f32.mul_add(u, x), 0.0),
                    vec![
                        (0.0, shade(color, -0.3), 1.0),
                        (0.08, shade(color, 0.12), 1.0),
                        (1.0, color, 1.0),
                    ],
                ),
            );
            let ink = readable_on(color);
            let title = wanted
                .text
                .clone()
                .unwrap_or_else(|| "The Slow Loaf".into());
            c.paragraph(
                &title,
                (16.0f32.mul_add(-u, x), 18.0f32.mul_add(-u, y)),
                34.0 * u,
                6.6 * u,
                ink,
                4,
            );
            c.text(
                &Facts::new(None, None).person(),
                16.0f32.mul_add(-u, x),
                25.0f32.mul_add(u, y),
                3.2 * u,
                ink,
                Anchor::Start,
            );
        }
        _ => {
            shadow(c, x, floor, 32.0 * u);
            let (left, right, back) = (shade(color, 0.12), shade(color, -0.2), shade(color, 0.35));
            let at = |dx: f32, dy: f32| (dx.mul_add(u, x), dy.mul_add(u, y));
            c.fill(
                Path::through(&[
                    at(0.0, -28.0),
                    at(30.0, -14.0),
                    at(0.0, 0.0),
                    at(-30.0, -14.0),
                ])
                .close(),
                back,
            );
            c.fill(
                Path::through(&[
                    at(-30.0, -14.0),
                    at(0.0, 0.0),
                    at(0.0, 34.0),
                    at(-30.0, 18.0),
                ])
                .close(),
                left,
            );
            c.fill(
                Path::through(&[at(30.0, -14.0), at(0.0, 0.0), at(0.0, 34.0), at(30.0, 18.0)])
                    .close(),
                right,
            );
            c.fill(
                Path::through(&[
                    at(-19.0, -8.9),
                    at(11.0, -22.9),
                    at(16.0, -20.5),
                    at(-14.0, -6.5),
                ])
                .close(),
                Paint::see_through([255, 244, 214], 0.75),
            );
            c.bold(
                &brand,
                at(-15.0, 13.0).0,
                at(0.0, 13.0).1,
                6.0 * u,
                readable_on(left),
                Anchor::Middle,
            );
        }
    }
}

/// Things that lie about at random within a circle.
fn strew(
    c: &mut Canvas,
    (x, y): (f32, f32),
    count: u32,
    most: f32,
    draw: &dyn Fn(&mut Canvas, f32, f32),
) {
    for _ in 0..count {
        let angle = near(0.0, std::f32::consts::TAU);
        let far = near(0.0, 1.0).sqrt() * most;
        draw(c, angle.cos().mul_add(far, x), angle.sin().mul_add(far, y));
    }
}

fn food(c: &mut Canvas, wanted: &Wanted, style: &str) {
    let table = wanted.background.unwrap_or([172, 126, 88]);
    c.background(table);
    let (w, h) = (c.width, c.height);
    for _ in 0..26 {
        let y = near(0.0, h);
        c.stroke(
            Path::new().go(0.0, y).curve(
                (w * 0.3, y + near(-6.0, 6.0)),
                (w * 0.6, y + near(-6.0, 6.0)),
                (w, y),
            ),
            near(0.5, 2.5),
            Paint::see_through(shade(table, -0.35), 0.35),
        );
    }
    let (x, y, r) = (w / 2.0, h / 2.0, w.min(h) * 0.4);
    c.fill(
        Path::circle(r.mul_add(0.05, x), r.mul_add(0.07, y), r * 1.03),
        Paint::see_through([20, 14, 10], 0.3),
    );
    c.fill(
        Path::circle(x, y, r),
        Paint::Radial(
            (x, y),
            r,
            vec![
                (0.0, [250, 249, 246], 1.0),
                (0.8, [240, 238, 232], 1.0),
                (0.84, [214, 211, 204], 1.0),
                (0.88, [252, 251, 248], 1.0),
                (1.0, [226, 223, 216], 1.0),
            ],
        ),
    );
    let r = r * 0.8;
    match style {
        "pizza" => {
            c.fill(
                Path::circle(x, y, r),
                Paint::Radial(
                    (x, y),
                    r,
                    vec![
                        (0.0, [246, 206, 112], 1.0),
                        (0.84, [238, 178, 84], 1.0),
                        (0.88, [196, 122, 58], 1.0),
                        (1.0, [220, 160, 92], 1.0),
                    ],
                ),
            );
            strew(
                c,
                (x, y),
                16,
                r * 0.76,
                &|c: &mut Canvas, px: f32, py: f32| {
                    c.fill(
                        Path::ellipse(px, py, r * near(0.07, 0.13), r * near(0.06, 0.1)),
                        [252, 240, 204],
                    );
                },
            );
            strew(
                c,
                (x, y),
                11,
                r * 0.7,
                &|c: &mut Canvas, px: f32, py: f32| {
                    c.fill(Path::circle(px, py, r * 0.1), [176, 44, 34]);
                    c.fill(Path::circle(px, py, r * 0.082), [208, 66, 48]);
                },
            );
            strew(
                c,
                (x, y),
                9,
                r * 0.72,
                &|c: &mut Canvas, px: f32, py: f32| {
                    let turn = near(0.0, 6.0);
                    let (dx, dy) = (turn.cos() * r * 0.09, turn.sin() * r * 0.09);
                    c.fill(
                        Path::new()
                            .go(px - dx, py - dy)
                            .bend((px - dy, py + dx), (px + dx, py + dy))
                            .bend((px + dy, py - dx), (px - dx, py - dy))
                            .close(),
                        [58, 122, 58],
                    );
                },
            );
            for step in 0..4_i16 {
                let angle = f32::from(step) * std::f32::consts::FRAC_PI_4;
                c.stroke(
                    Path::through(&[
                        (angle.cos().mul_add(r, x), angle.sin().mul_add(r, y)),
                        (angle.cos().mul_add(-r, x), angle.sin().mul_add(-r, y)),
                    ]),
                    r * 0.012,
                    Paint::see_through([120, 66, 26], 0.6),
                );
            }
        }
        "salad" => {
            strew(
                c,
                (x, y),
                120,
                r * 0.86,
                &(|c: &mut Canvas, px: f32, py: f32| {
                    let turn = near(0.0, 6.3);
                    let size = r * near(0.12, 0.24);
                    let (dx, dy) = (turn.cos() * size, turn.sin() * size);
                    let green = hsl(near(86.0, 122.0), near(0.4, 0.62), near(0.3, 0.56));
                    c.fill(
                        Path::new()
                            .go(px - dx, py - dy)
                            .curve(
                                (dy.mul_add(-0.9, px), dx.mul_add(0.9, py)),
                                (dy.mul_add(-0.5, px + dx), dx.mul_add(0.5, py + dy)),
                                (px + dx, py + dy),
                            )
                            .curve(
                                (dy.mul_add(0.9, px), dx.mul_add(-0.9, py)),
                                (dy.mul_add(0.5, px - dx), dx.mul_add(-0.5, py - dy)),
                                (px - dx, py - dy),
                            )
                            .close(),
                        green,
                    );
                }),
            );
            strew(
                c,
                (x, y),
                9,
                r * 0.7,
                &(|c: &mut Canvas, px: f32, py: f32| {
                    c.fill(Path::circle(px, py, r * 0.1), [204, 50, 38]);
                    c.fill(
                        Path::circle(r.mul_add(-0.03, px), r.mul_add(-0.03, py), r * 0.03),
                        Paint::see_through(PAPER, 0.6),
                    );
                }),
            );
            strew(
                c,
                (x, y),
                7,
                r * 0.7,
                &(|c: &mut Canvas, px: f32, py: f32| {
                    c.fill(Path::rect(px, py, r * 0.12, r * 0.12), [250, 247, 236]);
                }),
            );
        }
        "soup" => {
            let color = wanted.color.unwrap_or([214, 92, 44]);
            c.fill(
                Path::circle(x, y, r),
                Paint::Radial(
                    (r.mul_add(-0.2, x), r.mul_add(-0.2, y)),
                    r * 1.3,
                    vec![
                        (0.0, shade(color, 0.18), 1.0),
                        (1.0, shade(color, -0.2), 1.0),
                    ],
                ),
            );
            let swirl: Vec<(f32, f32)> = (0..70_i16)
                .map(|step| {
                    let turn = f32::from(step) * 0.19;
                    (
                        turn.cos().mul_add(turn * r * 0.05, x),
                        turn.sin().mul_add(turn * r * 0.05, y),
                    )
                })
                .collect();
            c.stroke(
                Path::through(&swirl),
                r * 0.035,
                Paint::see_through([255, 246, 230], 0.85),
            );
            strew(
                c,
                (x, y),
                8,
                r * 0.5,
                &(|c: &mut Canvas, px: f32, py: f32| {
                    c.fill(Path::ellipse(px, py, r * 0.05, r * 0.03), [70, 128, 62]);
                }),
            );
        }
        _ => {
            let cream: Color = [252, 236, 226];
            c.fill(
                Path::circle(x, y, r * 0.92),
                Paint::Radial(
                    (x, y),
                    r,
                    vec![
                        (0.0, shade(cream, 0.3), 1.0),
                        (1.0, shade(cream, -0.1), 1.0),
                    ],
                ),
            );
            for step in 0..12_i16 {
                let angle = f32::from(step) / 12.0 * std::f32::consts::TAU;
                let (px, py) = (
                    angle.cos().mul_add(r * 0.7, x),
                    angle.sin().mul_add(r * 0.7, y),
                );
                c.fill(Path::circle(px, py, r * 0.15), shade(cream, 0.6));
                c.fill(Path::circle(px, py, r * 0.08), [196, 34, 56]);
            }
            c.fill(
                Path::slice(x, y, 0.0, r * 0.94, 0.02, 0.13),
                [244, 242, 236],
            );
        }
    }
}

// ----- Brands -----

fn mark(c: &mut Canvas, style: &str, name: &str, (x, y, r): (f32, f32, f32), colors: [Color; 5]) {
    let [one, two, three, ..] = colors;
    match style {
        "rings" => {
            c.stroke(Path::circle(r.mul_add(-0.32, x), y, r * 0.58), r * 0.2, one);
            c.stroke(
                Path::circle(r.mul_add(0.32, x), y, r * 0.58),
                r * 0.2,
                Paint::see_through(two, 0.88),
            );
        }
        "blocks" => {
            let s = r * 0.86;
            c.fill(Path::round(x - s, y - s, s * 0.94, s * 0.94, s * 0.2), one);
            c.fill(
                Path::round(s.mul_add(0.06, x), y - s, s * 0.94, s * 0.94, s * 0.47),
                two,
            );
            c.fill(
                Path::round(x - s, s.mul_add(0.06, y), s * 0.94, s * 0.94, s * 0.47),
                three,
            );
            c.fill(
                Path::round(
                    s.mul_add(0.06, x),
                    s.mul_add(0.06, y),
                    s * 0.94,
                    s * 0.94,
                    s * 0.2,
                ),
                one,
            );
        }
        "wave" => {
            c.fill(Path::circle(x, y, r), one);
            for (step, alpha) in [(0.0, 0.35), (0.34, 0.6), (0.68, 0.9)] {
                let level = (step - 0.2f32).mul_add(r, y);
                let half = (r * r - (level - y).powi(2)).max(0.0).sqrt();
                c.stroke(
                    Path::new().go(x - half * 0.86, level).curve(
                        (half.mul_add(-0.3, x), r.mul_add(-0.34, level)),
                        (half.mul_add(0.3, x), r.mul_add(0.34, level)),
                        (half.mul_add(0.86, x), level),
                    ),
                    r * 0.13,
                    Paint::see_through(PAPER, alpha),
                );
            }
        }
        "leaf" => {
            c.fill(
                Path::new()
                    .go(r.mul_add(-0.8, x), r.mul_add(0.8, y))
                    .curve(
                        (r.mul_add(-1.0, x), r.mul_add(-0.6, y)),
                        (r.mul_add(0.1, x), r.mul_add(-1.0, y)),
                        (r.mul_add(0.85, x), r.mul_add(-0.85, y)),
                    )
                    .curve(
                        (r.mul_add(1.0, x), r.mul_add(0.2, y)),
                        (r.mul_add(0.5, x), r.mul_add(0.95, y)),
                        (r.mul_add(-0.8, x), r.mul_add(0.8, y)),
                    )
                    .close(),
                Paint::Linear(
                    (x - r, y + r),
                    (x + r, y - r),
                    vec![(0.0, one, 1.0), (1.0, shade(one, 0.3), 1.0)],
                ),
            );
            c.stroke(
                Path::new().go(r.mul_add(-0.8, x), r.mul_add(0.8, y)).bend(
                    (r.mul_add(-0.1, x), r.mul_add(0.1, y)),
                    (r.mul_add(0.5, x), r.mul_add(-0.5, y)),
                ),
                r * 0.09,
                PAPER,
            );
        }
        _ => {
            c.fill(
                Path::round(x - r, y - r, r * 2.0, r * 2.0, r * 0.5),
                Paint::Linear(
                    (x - r, y - r),
                    (x + r, y + r),
                    vec![(0.0, one, 1.0), (1.0, two, 1.0)],
                ),
            );
            let first: String = name
                .chars()
                .next()
                .into_iter()
                .flat_map(char::to_uppercase)
                .collect();
            c.bold(
                &first,
                x,
                r.mul_add(0.46, y),
                r * 1.3,
                PAPER,
                Anchor::Middle,
            );
        }
    }
}

fn logo(c: &mut Canvas, wanted: &Wanted, style: &str) {
    if wanted.dark {
        c.background([17, 24, 39]);
    } else {
        c.background(wanted.background.unwrap_or(PAPER));
    }
    let name = wanted.text.clone().unwrap_or_else(|| {
        word(&[
            "Northwind",
            "Halden",
            "Lumen",
            "Terra",
            "Fable",
            "Kestrel",
            "Orbit",
            "Mosaic",
        ])
        .to_string()
    });
    let ink = if wanted.dark { PAPER } else { INK };
    let colors = palette(wanted.color);
    let (w, h) = (c.width, c.height);
    if w > h * 1.4 {
        let r = h * 0.2;
        let mut size = h * 0.24;
        let room = w * 0.84 - r * 2.7;
        size *= (room / text_width(&name, size).max(1.0)).min(1.0);
        let whole = r.mul_add(2.7, text_width(&name, size));
        let left = (w - whole) / 2.0;
        mark(c, style, &name, (left + r, h / 2.0, r), colors);
        c.bold(
            &name,
            r.mul_add(2.7, left),
            size.mul_add(0.36, h / 2.0),
            size,
            ink,
            Anchor::Start,
        );
    } else {
        let r = w.min(h) * 0.22;
        mark(c, style, &name, (w / 2.0, h * 0.4, r), colors);
        let size = (r * 0.62).min(r * 0.62 * w * 0.86 / text_width(&name, r * 0.62).max(1.0));
        c.bold(&name, w / 2.0, h * 0.8, size, ink, Anchor::Middle);
    }
}

fn icon(c: &mut Canvas, wanted: &Wanted) {
    let size = c.width.min(c.height);
    let (x, y) = (c.width / 2.0, c.height / 2.0);
    let [one, two, ..] = palette(wanted.color);
    let r = size / 2.0;
    c.background(wanted.background.unwrap_or(PAPER));
    c.fill(
        Path::round(x - r, y - r, size, size, size * 0.23),
        Paint::Linear(
            (x, y - r),
            (x, y + r),
            vec![
                (0.0, shade(one, 0.25), 1.0),
                (1.0, mixed(one, two, 0.4), 1.0),
            ],
        ),
    );
    let white = |c: &mut Canvas, path: Path| c.fill(path, PAPER);
    match whole(0, 5) {
        0 => white(
            c,
            Path::new()
                .go(x - r * 0.42, r.mul_add(-0.3, y))
                .line(r.mul_add(0.42, x), r.mul_add(-0.3, y))
                .line(r.mul_add(0.42, x), r.mul_add(0.26, y))
                .line(r.mul_add(-0.06, x), r.mul_add(0.26, y))
                .line(r.mul_add(-0.28, x), r.mul_add(0.48, y))
                .line(r.mul_add(-0.28, x), r.mul_add(0.26, y))
                .line(r.mul_add(-0.42, x), r.mul_add(0.26, y))
                .close(),
        ),
        1 => white(
            c,
            Path::through(&[
                (r.mul_add(-0.24, x), r.mul_add(-0.42, y)),
                (r.mul_add(0.48, x), y),
                (r.mul_add(-0.24, x), r.mul_add(0.42, y)),
            ])
            .close(),
        ),
        2 => {
            c.stroke(
                Path::circle(r.mul_add(-0.08, x), r.mul_add(-0.08, y), r * 0.34),
                r * 0.13,
                PAPER,
            );
            c.stroke(
                Path::through(&[
                    (r.mul_add(0.18, x), r.mul_add(0.18, y)),
                    (r.mul_add(0.46, x), r.mul_add(0.46, y)),
                ]),
                r * 0.15,
                PAPER,
            );
        }
        3 => {
            for (step, tall) in [(-0.4, 0.4), (-0.1, 0.72), (0.2, 0.55)] {
                white(
                    c,
                    Path::round(
                        f32::mul_add(step, r, x),
                        r.mul_add(0.42, y) - tall * r,
                        r * 0.2,
                        tall * r,
                        r * 0.06,
                    ),
                );
            }
        }
        4 => c.stroke(
            Path::through(&[
                (r.mul_add(-0.4, x), r.mul_add(0.04, y)),
                (r.mul_add(-0.1, x), r.mul_add(0.34, y)),
                (r.mul_add(0.44, x), r.mul_add(-0.32, y)),
            ]),
            r * 0.17,
            PAPER,
        ),
        _ => {
            let name = wanted.text.clone().unwrap_or_else(|| "A".into());
            let first: String = name
                .chars()
                .next()
                .into_iter()
                .flat_map(char::to_uppercase)
                .collect();
            c.bold(&first, x, r.mul_add(0.4, y), r * 1.1, PAPER, Anchor::Middle);
        }
    }
}

/// Large soft circles, which make a ground that text can stand on.
fn blobs(c: &mut Canvas, colors: [Color; 5]) {
    let (w, h) = (c.width, c.height);
    c.background(Paint::Linear(
        (0.0, 0.0),
        (w, h),
        vec![
            (0.0, shade(colors[0], -0.25), 1.0),
            (1.0, shade(colors[1], -0.3), 1.0),
        ],
    ));
    for color in colors.into_iter().skip(1) {
        let (x, y, r) = (near(0.0, w), near(0.0, h), near(0.3, 0.6) * w.max(h));
        c.fill(
            Path::circle(x, y, r),
            Paint::Radial((x, y), r, vec![(0.0, color, 0.65), (1.0, color, 0.0)]),
        );
    }
}

fn banner(c: &mut Canvas, wanted: &Wanted) {
    let colors = palette(wanted.color);
    blobs(c, colors);
    let (w, h) = (c.width, c.height);
    let pad = w.min(h) * 0.11;
    let title = wanted
        .title
        .clone()
        .or_else(|| wanted.text.clone())
        .unwrap_or_else(|| {
            word(&[
                "How we made the search ten times faster",
                "A field guide to the office plant",
                "What we learned from 40,000 forms",
                "Shipping on Fridays, and other habits",
            ])
            .to_string()
        });
    let size = (h * 0.12).min(w * 0.075);
    c.paragraph(&title, (pad, pad + size), w - pad * 2.0, size, PAPER, 3);
    let facts = Facts::new(None, None);
    let r = h * 0.055;
    let foot = h - pad - r;
    c.fill(Path::circle(pad + r, foot, r * 1.12), PAPER);
    c.fill(
        Path::circle(pad + r, foot, r),
        hsl(near(0.0, 360.0), 0.4, 0.75),
    );
    let who = facts.person();
    c.text(
        &initials(&who),
        pad + r,
        r.mul_add(0.34, foot),
        r * 0.9,
        INK,
        Anchor::Middle,
    );
    c.bold(
        &who,
        r.mul_add(2.7, pad),
        r.mul_add(-0.12, foot),
        r * 0.8,
        PAPER,
        Anchor::Start,
    );
    c.text(
        &format!("{} min read", whole(3, 14)),
        r.mul_add(2.7, pad),
        r.mul_add(0.86, foot),
        r * 0.66,
        Paint::down(0.0, 1.0, PAPER, PAPER).flat(),
        Anchor::Start,
    );
}

impl Paint {
    /// The colour of a paint that is one colour.
    fn flat(&self) -> Color {
        match self {
            Self::Flat(color, _) => *color,
            Self::Linear(_, _, stops) | Self::Radial(_, _, stops) => {
                stops.first().map_or([0; 3], |stop| stop.1)
            }
        }
    }
}

#[must_use]
pub fn initials(name: &str) -> String {
    name.split_whitespace()
        .filter_map(|part| part.chars().next())
        .take(2)
        .flat_map(char::to_uppercase)
        .collect()
}

#[allow(clippy::cast_precision_loss)]
fn cover(c: &mut Canvas, wanted: &Wanted) {
    let colors = palette(wanted.color);
    let (w, h) = (c.width, c.height);
    blobs(c, colors);
    match whole(0, 2) {
        0 => {
            for step in 0..9 {
                c.stroke(
                    Path::circle(
                        w * 0.5,
                        h * 0.44,
                        (step as f32).mul_add(w * 0.035, w * 0.04),
                    ),
                    w * 0.008,
                    Paint::see_through(PAPER, 0.8),
                );
            }
        }
        1 => {
            for step in 0..24 {
                let y = (step as f32).mul_add(h * 0.021, h * 0.2);
                let bump = near(0.02, 0.13) * h;
                c.fill(
                    Path::new()
                        .go(w * 0.14, y)
                        .curve((w * 0.36, y), (w * 0.4, y - bump), (w * 0.5, y - bump))
                        .curve((w * 0.6, y - bump), (w * 0.64, y), (w * 0.86, y))
                        .close(),
                    shade(colors[0], -0.55),
                );
                c.stroke(
                    Path::new()
                        .go(w * 0.14, y)
                        .curve((w * 0.36, y), (w * 0.4, y - bump), (w * 0.5, y - bump))
                        .curve((w * 0.6, y - bump), (w * 0.64, y), (w * 0.86, y)),
                    w * 0.004,
                    PAPER,
                );
            }
        }
        _ => {
            for color in colors {
                let r = near(0.08, 0.22) * w;
                c.fill(
                    Path::circle(near(0.2, 0.8) * w, near(0.18, 0.62) * h, r),
                    Paint::see_through(shade(color, 0.3), 0.85),
                );
            }
        }
    }
    let title = wanted
        .title
        .clone()
        .or_else(|| wanted.text.clone())
        .unwrap_or_else(|| {
            word(&[
                "Evening Hours",
                "Slow Weather",
                "The Second Floor",
                "Paper Boats",
            ])
            .to_string()
        });
    let size = (w * 0.09).min(w * 0.09 * w * 0.84 / text_width(&title, w * 0.09).max(1.0));
    c.bold(&title, w * 0.07, h * 0.86, size, PAPER, Anchor::Start);
    c.text(
        &Facts::new(None, None).person(),
        w * 0.07,
        h * 0.93,
        w * 0.042,
        [226, 230, 240],
        Anchor::Start,
    );
}

// ----- Charts -----

struct Series {
    labels: Vec<String>,
    values: Vec<f64>,
}

/// The caller's numbers, or some that tell a story.
#[allow(clippy::cast_precision_loss)]
fn series(wanted: &Wanted, usual: usize) -> Series {
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let values: Vec<f64> = if wanted.values.is_empty() {
        let count = wanted.points.unwrap_or(usual).clamp(2, 60);
        let (start, growth) = (between(40.0, 90.0), between(-0.01, 0.06));
        (0..count)
            .map(|at| {
                (start * (1.0 + growth).powi(i32::try_from(at).unwrap_or(0)) * between(0.86, 1.14))
                    .round()
            })
            .collect()
    } else {
        wanted.values.clone()
    };
    let labels = (0..values.len())
        .map(|at| {
            wanted.labels.get(at).cloned().unwrap_or_else(|| {
                if values.len() <= 12 {
                    MONTHS.get(at).copied().unwrap_or("").to_string()
                } else {
                    (at + 1).to_string()
                }
            })
        })
        .collect();
    Series { labels, values }
}

/// A round number at or above, and how far its steps are.
pub(super) fn axis(most: f64) -> (f64, f64) {
    let most = most.max(1e-9);
    let size = 10.0_f64.powf(most.log10().floor());
    let step = [0.2, 0.25, 0.5, 1.0, 2.0, 2.5]
        .into_iter()
        .map(|part| part * size)
        .find(|step| most / step <= 5.0)
        .unwrap_or(size * 2.5);
    ((most / step).ceil() * step, step)
}

pub(super) fn number(value: f64) -> String {
    let size = value.abs();
    if size >= 1e6 {
        format!("{:.1}M", value / 1e6)
    } else if size >= 1e4 {
        format!("{:.0}k", value / 1e3)
    } else if size >= 1e3 {
        format!("{:.1}k", value / 1e3)
    } else if value.fract().abs() < 1e-9 {
        format!("{value:.0}")
    } else {
        format!("{value:.1}")
    }
}

#[allow(
    clippy::too_many_lines,
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation
)]
fn chart(c: &mut Canvas, wanted: &Wanted, style: &str) {
    let (ink, muted, grid) = if wanted.dark {
        c.background([17, 24, 39]);
        ([243, 244, 246], [156, 163, 175], [55, 65, 81])
    } else {
        c.background(wanted.background.unwrap_or(PAPER));
        (INK, MUTED, FAINT)
    };
    let colors = palette(wanted.color);
    let (w, h) = (c.width, c.height);
    let u = w.min(h * 1.5);
    let small = (u * 0.026).max(6.0);
    let pad = u * 0.06;
    let mut top = pad;
    if style != "sparkline" {
        let title = wanted
            .title
            .clone()
            .or_else(|| wanted.text.clone())
            .unwrap_or_else(|| {
                match style {
                    "pie" | "donut" => "Revenue by region",
                    "radar" => "Team assessment",
                    "gauge" => "Capacity used",
                    "candlestick" => "Share price",
                    "funnel" => "From visit to order",
                    "scatter" => "Price and distance",
                    _ => "Orders per month",
                }
                .to_string()
            });
        c.bold(
            &title,
            pad,
            small.mul_add(1.3, pad),
            small * 1.5,
            ink,
            Anchor::Start,
        );
        top = small.mul_add(3.2, pad);
    }
    let left = pad + small * 2.6;
    let (right, bottom) = (w - pad, small.mul_add(-2.0, h - pad));
    let (across, down) = (right - left, bottom - top);
    if across <= 0.0 || down <= 0.0 {
        return;
    }

    let lines = |c: &mut Canvas, most: f64, step: f64| {
        let mut level = 0.0;
        while level <= most + step * 0.01 {
            let y = bottom - (level / most) as f32 * down;
            c.stroke(
                Path::through(&[(left, y), (right, y)]),
                (u * 0.0016).max(0.5),
                grid,
            );
            c.text(
                &number(level),
                small.mul_add(-0.5, left),
                small.mul_add(0.35, y),
                small,
                muted,
                Anchor::End,
            );
            level += step;
        }
    };
    let names = |c: &mut Canvas, labels: &[String], at: &dyn Fn(usize) -> f32| {
        // As many as fit beside each other.
        let widest = labels
            .iter()
            .map(|label| text_width(label, small))
            .fold(1.0, f32::max);
        let every = ((widest + small) * labels.len() as f32 / across)
            .ceil()
            .max(1.0) as usize;
        for (index, label) in labels.iter().enumerate().step_by(every) {
            c.text(
                label,
                at(index),
                small.mul_add(1.6, bottom),
                small,
                muted,
                Anchor::Middle,
            );
        }
    };
    let legend = |c: &mut Canvas, held: &[(String, Color)]| {
        let mut x = right;
        for (name, color) in held.iter().rev() {
            x -= text_width(name, small);
            c.text(
                name,
                x,
                small.mul_add(1.2, pad),
                small,
                muted,
                Anchor::Start,
            );
            x -= small * 1.2;
            c.fill(
                Path::round(
                    x,
                    small.mul_add(0.4, pad),
                    small * 0.85,
                    small * 0.85,
                    small * 0.2,
                ),
                *color,
            );
            x -= small * 1.2;
        }
    };

    match style {
        "bar" | "grouped" | "stacked" => {
            let held = series(wanted, 9);
            let sets = if style == "bar" { 1 } else { 2 };
            let second: Vec<f64> = held
                .values
                .iter()
                .map(|value| (value * between(0.45, 0.9)).round())
                .collect();
            let most = held
                .values
                .iter()
                .zip(&second)
                .map(|(one, two)| if style == "stacked" { one + two } else { *one })
                .fold(0.0, f64::max);
            let (most, step) = axis(most);
            lines(c, most, step);
            let slot = across / held.values.len() as f32;
            let tall = |value: f64| (value.max(0.0) / most) as f32 * down;
            for (index, value) in held.values.iter().enumerate() {
                let x = (index as f32).mul_add(slot, left);
                let other = second.get(index).copied().unwrap_or(0.0);
                match style {
                    "grouped" => {
                        let wide = slot * 0.34;
                        c.fill(
                            Path::round(
                                slot.mul_add(0.14, x),
                                bottom - tall(*value),
                                wide,
                                tall(*value),
                                wide * 0.14,
                            ),
                            colors[0],
                        );
                        c.fill(
                            Path::round(
                                slot.mul_add(0.52, x),
                                bottom - tall(other),
                                wide,
                                tall(other),
                                wide * 0.14,
                            ),
                            colors[3],
                        );
                    }
                    "stacked" => {
                        let wide = slot * 0.62;
                        c.fill(
                            Path::rect(
                                slot.mul_add(0.19, x),
                                bottom - tall(*value),
                                wide,
                                tall(*value),
                            ),
                            colors[0],
                        );
                        c.fill(
                            Path::rect(
                                slot.mul_add(0.19, x),
                                bottom - tall(*value) - tall(other),
                                wide,
                                tall(other),
                            ),
                            colors[3],
                        );
                    }
                    _ => {
                        let wide = slot * 0.62;
                        c.fill(
                            Path::round(
                                slot.mul_add(0.19, x),
                                bottom - tall(*value),
                                wide,
                                tall(*value),
                                wide * 0.1,
                            ),
                            colors[0],
                        );
                    }
                }
            }
            if sets == 2 {
                legend(
                    c,
                    &[("Online".into(), colors[0]), ("In shops".into(), colors[3])],
                );
            }
            names(c, &held.labels, &|index| {
                (index as f32 + 0.5).mul_add(slot, left)
            });
        }
        "line" | "area" | "sparkline" => {
            let held = series(wanted, if style == "sparkline" { 24 } else { 12 });
            let (left, right, top, bottom) = if style == "sparkline" {
                (0.0, w, h * 0.12, h * 0.9)
            } else {
                (left, right, top, bottom)
            };
            let (most, step) = axis(held.values.iter().copied().fold(0.0, f64::max));
            if style != "sparkline" {
                lines(c, most, step);
            }
            let gap = (right - left) / (held.values.len().max(2) - 1) as f32;
            let points: Vec<(f32, f32)> = held
                .values
                .iter()
                .enumerate()
                .map(|(at, value)| {
                    (
                        (at as f32).mul_add(gap, left),
                        (value / most) as f32 * -(bottom - top) + bottom,
                    )
                })
                .collect();
            if style != "line" {
                c.fill(
                    Path::smooth(&points)
                        .line(right, bottom)
                        .line(left, bottom)
                        .close(),
                    Paint::Linear(
                        (0.0, top),
                        (0.0, bottom),
                        vec![(0.0, colors[0], 0.42), (1.0, colors[0], 0.03)],
                    ),
                );
            }
            c.stroke(Path::smooth(&points), (u * 0.0055).max(1.2), colors[0]);
            if style != "sparkline" {
                for (x, y) in &points {
                    c.fill(Path::circle(*x, *y, u * 0.008), colors[0]);
                    c.fill(
                        Path::circle(*x, *y, u * 0.0042),
                        if wanted.dark { [17, 24, 39] } else { PAPER },
                    );
                }
                names(c, &held.labels, &|index| (index as f32).mul_add(gap, left));
            }
        }
        "pie" | "donut" => {
            let labels: Vec<String> = if wanted.labels.is_empty() {
                ["North", "South", "East", "West", "Online"]
                    .map(str::to_string)
                    .to_vec()
            } else {
                wanted.labels.clone()
            };
            let values: Vec<f64> = if wanted.values.is_empty() {
                labels.iter().map(|_| between(8.0, 40.0).round()).collect()
            } else {
                wanted.values.clone()
            };
            let sum: f64 = values
                .iter()
                .map(|value| value.max(0.0))
                .sum::<f64>()
                .max(1e-9);
            let r = (down * 0.52).min(w * 0.27);
            let (x, y) = (
                pad + r + w * 0.05,
                small.mul_add(0.6, f32::midpoint(top, bottom)),
            );
            let mut turn = 0.0;
            for (index, value) in values.iter().enumerate() {
                let share = (value.max(0.0) / sum) as f32;
                let color = colors.get(index % 5).copied().unwrap_or(INK);
                let color = shade(color, (index / 5) as f32 * 0.25);
                c.fill(
                    Path::slice(
                        x,
                        y,
                        if style == "donut" { r * 0.6 } else { 0.0 },
                        r,
                        turn,
                        turn + share,
                    ),
                    color,
                );
                let line = (index as f32).mul_add(
                    small * 2.1,
                    small.mul_add(values.len() as f32 * -1.05, y) + small,
                );
                let start = r.mul_add(1.0, x) + w * 0.08;
                c.fill(
                    Path::round(start, small.mul_add(-0.8, line), small, small, small * 0.2),
                    color,
                );
                c.text(
                    labels.get(index).map_or("", String::as_str),
                    small.mul_add(1.8, start),
                    line,
                    small * 1.1,
                    ink,
                    Anchor::Start,
                );
                c.text(
                    &format!("{:.0}%", share * 100.0),
                    w - pad,
                    line,
                    small * 1.1,
                    muted,
                    Anchor::End,
                );
                turn += share;
            }
            if style == "donut" {
                c.bold(
                    &number(sum),
                    x,
                    small.mul_add(0.7, y),
                    r * 0.3,
                    ink,
                    Anchor::Middle,
                );
            }
        }
        "scatter" => {
            let (most, step) = axis(100.0);
            lines(c, most, step);
            for (color, (cx, cy)) in colors.iter().step_by(3).zip([(0.3, 0.35), (0.62, 0.68)]) {
                for _ in 0..wanted.points.unwrap_or(70) / 2 {
                    let spread = || (near(-1.0, 1.0) + near(-1.0, 1.0)) * 0.13;
                    let (x, y) = (
                        (cx + spread()).clamp(0.01, 0.99),
                        (cy + spread()).clamp(0.01, 0.99),
                    );
                    c.fill(
                        Path::circle(
                            x.mul_add(across, left),
                            y.mul_add(-down, bottom),
                            u * 0.0085,
                        ),
                        Paint::see_through(*color, 0.65),
                    );
                }
            }
            names(
                c,
                &["0", "25", "50", "75", "100"].map(str::to_string),
                &|index| (index as f32 / 4.0).mul_add(across, left),
            );
        }
        "radar" => {
            let labels: Vec<String> = if wanted.labels.is_empty() {
                ["Speed", "Quality", "Cost", "Service", "Safety", "Range"]
                    .map(str::to_string)
                    .to_vec()
            } else {
                wanted.labels.clone()
            };
            let (x, y) = (w / 2.0, small.mul_add(0.8, f32::midpoint(top, bottom)));
            let r = (down * 0.46).min(w * 0.32);
            let most = wanted.values.iter().copied().fold(1.0, f64::max);
            let at = |index: usize, share: f32| {
                let angle = index as f32 / labels.len() as f32 * std::f32::consts::TAU;
                (
                    angle.sin().mul_add(r * share, x),
                    angle.cos().mul_add(-r * share, y),
                )
            };
            for ring in 1..=4 {
                let points: Vec<_> = (0..labels.len())
                    .map(|index| at(index, ring as f32 / 4.0))
                    .collect();
                c.stroke(Path::through(&points).close(), (u * 0.0018).max(0.5), grid);
            }
            for (index, label) in labels.iter().enumerate() {
                c.stroke(
                    Path::through(&[(x, y), at(index, 1.0)]),
                    (u * 0.0018).max(0.5),
                    grid,
                );
                let (lx, ly) = at(index, 1.16);
                c.text(
                    label,
                    lx,
                    small.mul_add(0.35, ly),
                    small,
                    muted,
                    Anchor::Middle,
                );
            }
            for (color, first) in [(colors[0], true), (colors[2], false)] {
                if !first && !wanted.values.is_empty() {
                    continue;
                }
                let points: Vec<_> = (0..labels.len())
                    .map(|index| {
                        at(
                            index,
                            wanted
                                .values
                                .get(index)
                                .map_or_else(|| near(0.42, 0.96), |value| (value / most) as f32),
                        )
                    })
                    .collect();
                c.fill(
                    Path::through(&points).close(),
                    Paint::see_through(color, 0.25),
                );
                c.stroke(Path::through(&points).close(), (u * 0.005).max(1.0), color);
            }
        }
        "gauge" => {
            let value = wanted
                .values
                .first()
                .copied()
                .unwrap_or_else(|| between(18.0, 94.0).round())
                .clamp(0.0, 100.0);
            let r = down.min(w * 0.4);
            let (x, y) = (w / 2.0, r.mul_add(0.5, f32::midpoint(top, bottom)));
            c.fill(Path::slice(x, y, r * 0.72, r, -0.25, 0.25), grid);
            let color = if value > 85.0 {
                [220, 68, 60]
            } else if value > 65.0 {
                [232, 160, 40]
            } else {
                [46, 160, 100]
            };
            c.fill(
                Path::slice(x, y, r * 0.72, r, -0.25, (value / 200.0) as f32 - 0.25),
                color,
            );
            c.bold(
                &format!("{value:.0}%"),
                x,
                r.mul_add(-0.08, y),
                r * 0.34,
                ink,
                Anchor::Middle,
            );
        }
        "candlestick" => {
            let count = wanted.points.unwrap_or(26);
            let mut price = between(60.0, 180.0);
            let days: Vec<(f64, f64, f64, f64)> = (0..count)
                .map(|_| {
                    let (open, close) = (price, price * between(0.965, 1.04));
                    price = close;
                    (
                        open,
                        close,
                        open.max(close) * between(1.001, 1.02),
                        open.min(close) * between(0.98, 0.999),
                    )
                })
                .collect();
            let (low, high) = days.iter().fold((f64::MAX, 0.0_f64), |(low, high), day| {
                (low.min(day.3), high.max(day.2))
            });
            let y = |value: f64| bottom - ((value - low) / (high - low).max(1e-9)) as f32 * down;
            for part in 0..=4 {
                let value = (high - low).mul_add(f64::from(part) / 4.0, low);
                c.stroke(
                    Path::through(&[(left, y(value)), (right, y(value))]),
                    (u * 0.0016).max(0.5),
                    grid,
                );
                c.text(
                    &format!("{value:.0}"),
                    small.mul_add(-0.5, left),
                    small.mul_add(0.35, y(value)),
                    small,
                    muted,
                    Anchor::End,
                );
            }
            let slot = across / count as f32;
            for (index, (open, close, top, floor)) in days.into_iter().enumerate() {
                let x = (index as f32 + 0.5).mul_add(slot, left);
                let color = if close >= open {
                    [38, 150, 104]
                } else {
                    [214, 68, 64]
                };
                c.stroke(
                    Path::through(&[(x, y(top)), (x, y(floor))]),
                    (u * 0.002).max(0.7),
                    color,
                );
                let (a, b) = (y(open.max(close)), y(open.min(close)));
                c.fill(
                    Path::rect(slot.mul_add(-0.32, x), a, slot * 0.64, (b - a).max(1.0)),
                    color,
                );
            }
        }
        _ => {
            let steps: Vec<(String, f64)> = if wanted.values.is_empty() {
                let mut left = 10_000.0;
                [
                    "Visits",
                    "Product viewed",
                    "In the basket",
                    "At the checkout",
                    "Ordered",
                ]
                .into_iter()
                .map(|name| {
                    let held = left;
                    left = (left * between(0.35, 0.72)).round();
                    (name.to_string(), held)
                })
                .collect()
            } else {
                wanted
                    .values
                    .iter()
                    .enumerate()
                    .map(|(at, value)| {
                        (
                            wanted
                                .labels
                                .get(at)
                                .cloned()
                                .unwrap_or_else(|| format!("Step {}", at + 1)),
                            *value,
                        )
                    })
                    .collect()
            };
            let most = steps.iter().map(|(_, value)| *value).fold(1e-9, f64::max);
            let tall = (small.mul_add(2.0, down)) / steps.len() as f32;
            for (index, (name, value)) in steps.iter().enumerate() {
                let y = (index as f32).mul_add(tall, top);
                let start = w * 0.31;
                let wide = (value / most) as f32 * (w - pad - start);
                c.text(
                    name,
                    pad,
                    small.mul_add(0.35, tall.mul_add(0.42, y)),
                    small * 1.1,
                    ink,
                    Anchor::Start,
                );
                c.fill(
                    Path::round(
                        start,
                        tall.mul_add(0.08, y),
                        wide.max(2.0),
                        tall * 0.68,
                        tall * 0.1,
                    ),
                    shade(colors[0], index as f32 * 0.13),
                );
                let inside = wide > small * 5.0;
                let (at, color) = if inside {
                    (
                        small.mul_add(0.8, start),
                        readable_on(shade(colors[0], index as f32 * 0.13)),
                    )
                } else {
                    (small.mul_add(0.6, start + wide), muted)
                };
                c.text(
                    &number(*value),
                    at,
                    small.mul_add(0.35, tall.mul_add(0.42, y)),
                    small * 1.1,
                    color,
                    Anchor::Start,
                );
            }
        }
    }
}

#[allow(clippy::cast_precision_loss)]
fn heatmap(c: &mut Canvas, wanted: &Wanted, style: &str) {
    let ground = if wanted.dark { [17, 24, 39] } else { PAPER };
    c.background(wanted.background.unwrap_or(ground));
    let lead = wanted.color.unwrap_or([34, 134, 84]);
    let (w, h) = (c.width, c.height);
    let pad = w.min(h) * 0.07;
    let empty = if wanted.dark {
        [31, 41, 55]
    } else {
        [235, 238, 242]
    };
    if style == "matrix" {
        let count = wanted.points.unwrap_or(8).clamp(2, 24);
        let cell = (w.min(h) - pad * 2.0) / count as f32;
        let (left, top) = (
            (w - cell * count as f32) / 2.0,
            (h - cell * count as f32) / 2.0,
        );
        for row in 0..count {
            for column in 0..=row {
                let share = if row == column { 1.0 } else { near(-0.7, 0.95) };
                let color = if share >= 0.0 {
                    mixed(empty, lead, share)
                } else {
                    mixed(empty, [204, 84, 64], -share)
                };
                for (x, y) in [(column, row), (row, column)] {
                    let (px, py) = (
                        (x as f32).mul_add(cell, left),
                        (y as f32).mul_add(cell, top),
                    );
                    c.fill(Path::rect(px, py, cell * 0.96, cell * 0.96), color);
                    if cell > 26.0 {
                        c.text(
                            &format!("{share:.1}"),
                            cell.mul_add(0.48, px),
                            cell.mul_add(0.58, py),
                            cell * 0.28,
                            readable_on(color),
                            Anchor::Middle,
                        );
                    }
                }
            }
        }
        return;
    }
    // A year of days: weeks with more to do, and weekends with less.
    let weeks = wanted.points.unwrap_or(26).clamp(4, 53);
    let cell = ((w - pad * 2.0) / weeks as f32).min((h - pad * 2.0) / 7.0);
    let (left, top) = ((w - cell * weeks as f32) / 2.0, (h - cell * 7.0) / 2.0);
    let mut busy = 0.5;
    for week in 0..weeks {
        busy = (busy + near(-0.25, 0.25)).clamp(0.05, 1.0);
        for day in 0..7_u8 {
            let share = if day == 0 || day == 6 {
                busy * near(0.0, 0.4)
            } else {
                busy * near(0.2, 1.1)
            };
            let level = (share * 4.0).round().clamp(0.0, 4.0) / 4.0;
            let color = if level == 0.0 {
                empty
            } else {
                mixed(mixed(empty, lead, 0.25), lead, level)
            };
            c.fill(
                Path::round(
                    (week as f32).mul_add(cell, left),
                    f32::from(day).mul_add(cell, top),
                    cell * 0.84,
                    cell * 0.84,
                    cell * 0.18,
                ),
                color,
            );
        }
    }
}

// ----- Screens -----

struct Screen {
    ground: Color,
    panel: Color,
    ink: Color,
    muted: Color,
    line: Color,
    lead: Color,
}

impl Screen {
    fn of(wanted: &Wanted) -> Self {
        let [lead, ..] = palette(wanted.color);
        if wanted.dark {
            Self {
                ground: [15, 20, 31],
                panel: [26, 33, 48],
                ink: [236, 240, 246],
                muted: [146, 156, 172],
                line: [48, 57, 76],
                lead: shade(lead, 0.15),
            }
        } else {
            Self {
                ground: [245, 247, 250],
                panel: PAPER,
                ink: INK,
                muted: MUTED,
                line: FAINT,
                lead,
            }
        }
    }
}

/// A window with its bar. Returns where its content begins.
fn window(c: &mut Canvas, look: &Screen, title: &str, u: f32) -> f32 {
    c.background(look.ground);
    let bar = 3.4 * u;
    c.fill(Path::rect(0.0, 0.0, c.width, bar), look.panel);
    for (at, color) in [
        (1.6, [255, 95, 86]),
        (3.1, [255, 189, 46]),
        (4.6, [39, 201, 63]),
    ] {
        c.fill(Path::circle(at * u, bar / 2.0, 0.55 * u), color);
    }
    c.text(
        title,
        c.width / 2.0,
        bar * 0.64,
        1.25 * u,
        look.muted,
        Anchor::Middle,
    );
    c.stroke(
        Path::through(&[(0.0, bar), (c.width, bar)]),
        0.1 * u,
        look.line,
    );
    bar
}

/// What two people say to each other in a screen of a chat.
const TALK: [(bool, &str); 8] = [
    (false, "Did the parcel arrive?"),
    (true, "Yes, this morning. One of the mugs is broken though."),
    (false, "Oh no. I will send you a new one today."),
    (true, "Thank you! No hurry."),
    (false, "Could you take a photo for the carrier?"),
    (true, "Sure, give me a minute."),
    (false, "Perfect. Same address as last time?"),
    (true, "Same address. The bell does not work, please knock."),
];

#[allow(clippy::too_many_lines, clippy::cast_precision_loss)]
fn screenshot(c: &mut Canvas, wanted: &Wanted, style: &str) {
    let look = Screen::of(wanted);
    let facts = Facts::new(None, None);
    let (w, h) = (c.width, c.height);
    let u = (w / 100.0).max(0.5);
    let app = wanted
        .title
        .clone()
        .or_else(|| wanted.text.clone())
        .unwrap_or_else(|| word(&["Halden", "Lumen", "Kestrel"]).to_string());
    let side = |c: &mut Canvas, top: f32, active: usize| -> f32 {
        let wide = 17.0 * u;
        c.fill(Path::rect(0.0, top, wide, h - top), look.panel);
        c.fill(
            Path::round(1.8 * u, 1.8f32.mul_add(u, top), 2.6 * u, 2.6 * u, 0.7 * u),
            look.lead,
        );
        c.bold(
            &app,
            5.4 * u,
            3.7f32.mul_add(u, top),
            1.6 * u,
            look.ink,
            Anchor::Start,
        );
        for (at, name) in [
            "Overview",
            "Orders",
            "Customers",
            "Products",
            "Reports",
            "Settings",
        ]
        .into_iter()
        .enumerate()
        {
            let y = (at as f32).mul_add(3.3 * u, 8.0f32.mul_add(u, top));
            if y > h {
                break;
            }
            if at == active {
                c.fill(
                    Path::round(1.0 * u, 2.05f32.mul_add(-u, y), 15.0 * u, 3.0 * u, 0.6 * u),
                    Paint::see_through(look.lead, 0.14),
                );
            }
            let color = if at == active { look.lead } else { look.muted };
            c.fill(
                Path::round(2.0 * u, 1.2f32.mul_add(-u, y), 1.3 * u, 1.3 * u, 0.3 * u),
                color,
            );
            c.text(name, 4.4 * u, y, 1.25 * u, color, Anchor::Start);
        }
        c.stroke(Path::through(&[(wide, top), (wide, h)]), 0.1 * u, look.line);
        wide
    };
    match style {
        "dashboard" => {
            let top = window(c, &look, &format!("{app} - Overview"), u);
            let left = side(c, top, 0) + 2.0 * u;
            let room = w - left - 2.0 * u;
            c.bold(
                "Overview",
                left,
                4.2f32.mul_add(u, top),
                2.1 * u,
                look.ink,
                Anchor::Start,
            );
            let cards = [
                (
                    "Revenue",
                    facts.money.of(between(12_000.0, 96_000.0).round()),
                ),
                ("Orders", whole(240, 3900).to_string()),
                ("New customers", whole(20, 460).to_string()),
                ("Refunds", format!("{:.1}%", between(0.4, 3.9))),
            ];
            let wide = (room - 3.0 * 1.5 * u) / 4.0;
            let y = 6.2f32.mul_add(u, top);
            for (at, (name, value)) in cards.iter().enumerate() {
                let x = (at as f32).mul_add(wide + 1.5 * u, left);
                c.fill(Path::round(x, y, wide, 9.4 * u, 0.9 * u), look.panel);
                c.stroke(
                    Path::round(x, y, wide, 9.4 * u, 0.9 * u),
                    0.1 * u,
                    look.line,
                );
                c.text(
                    name,
                    1.4f32.mul_add(u, x),
                    2.6f32.mul_add(u, y),
                    1.15 * u,
                    look.muted,
                    Anchor::Start,
                );
                c.bold(
                    value,
                    1.4f32.mul_add(u, x),
                    5.4f32.mul_add(u, y),
                    2.0 * u,
                    look.ink,
                    Anchor::Start,
                );
                let up = !chance(4);
                c.text(
                    &format!("{}{:.1}%", if up { "+" } else { "-" }, between(0.5, 14.0)),
                    1.4f32.mul_add(u, x),
                    7.9f32.mul_add(u, y),
                    1.1 * u,
                    if up { [38, 150, 104] } else { [214, 68, 64] },
                    Anchor::Start,
                );
            }
            let y = 17.2f32.mul_add(u, top);
            let tall = (h - y - 2.0 * u).max(4.0 * u);
            let mut inner = Canvas::new(1, 1);
            (inner.width, inner.height) = (room * 0.64, tall);
            chart(
                &mut inner,
                &Wanted {
                    dark: wanted.dark,
                    color: Some(look.lead),
                    background: Some(look.panel),
                    title: Some("Revenue".into()),
                    ..Wanted::default()
                },
                "area",
            );
            c.place(inner, left, y);
            let x = room.mul_add(0.64, left) + 1.5 * u;
            let wide = room * 0.36 - 1.5 * u;
            c.fill(Path::round(x, y, wide, tall, 0.9 * u), look.panel);
            c.bold(
                "Latest orders",
                1.4f32.mul_add(u, x),
                3.0f32.mul_add(u, y),
                1.4 * u,
                look.ink,
                Anchor::Start,
            );
            let mut line = 6.4f32.mul_add(u, y);
            while line < y + tall - 1.5 * u {
                let who = facts.person();
                c.fill(
                    Path::circle(2.6f32.mul_add(u, x), 0.45f32.mul_add(-u, line), 1.15 * u),
                    hsl(near(0.0, 360.0), 0.42, 0.74),
                );
                c.text(
                    &who,
                    4.6f32.mul_add(u, x),
                    line,
                    1.15 * u,
                    look.ink,
                    Anchor::Start,
                );
                c.text(
                    &facts.money.of(facts.price(9.0, 420.0)),
                    x + wide - 1.4 * u,
                    line,
                    1.15 * u,
                    look.muted,
                    Anchor::End,
                );
                line += 3.4 * u;
            }
        }
        "table" => {
            let top = window(c, &look, &format!("{app} - Customers"), u);
            let left = side(c, top, 2) + 2.0 * u;
            let right = w - 2.0 * u;
            c.bold(
                "Customers",
                left,
                4.2f32.mul_add(u, top),
                2.1 * u,
                look.ink,
                Anchor::Start,
            );
            c.fill(
                Path::round(
                    right - 13.0 * u,
                    1.9f32.mul_add(u, top),
                    13.0 * u,
                    3.4 * u,
                    0.7 * u,
                ),
                look.lead,
            );
            c.text(
                "Add customer",
                right - 6.5 * u,
                4.1f32.mul_add(u, top),
                1.25 * u,
                readable_on(look.lead),
                Anchor::Middle,
            );
            let y = 7.0f32.mul_add(u, top);
            c.fill(
                Path::round(left, y, right - left, h - y - 2.0 * u, 0.9 * u),
                look.panel,
            );
            let room = right - left;
            let columns = [
                (0.02, "Name"),
                (0.3, "Email"),
                (0.62, "Orders"),
                (0.75, "Spent"),
                (0.89, "Status"),
            ];
            for (at, name) in columns {
                c.text(
                    name,
                    f32::mul_add(at, room, left),
                    2.6f32.mul_add(u, y),
                    1.1 * u,
                    look.muted,
                    Anchor::Start,
                );
            }
            let mut line = 3.9f32.mul_add(u, y);
            while line < h - 5.6 * u {
                c.stroke(
                    Path::through(&[(left, line), (right, line)]),
                    0.08 * u,
                    look.line,
                );
                let base = 2.4f32.mul_add(u, line);
                let (first, last) = facts.place.names();
                let status = pick(&[
                    ("Active", [38, 150, 104]),
                    ("Active", [38, 150, 104]),
                    ("Invited", [202, 138, 4]),
                    ("Blocked", [214, 68, 64]),
                ])
                .unwrap_or(("Active", [38, 150, 104]));
                let cells = [
                    format!("{first} {last}"),
                    super::contact::fake_email_of(first, last),
                    whole(1, 64).to_string(),
                    facts.money.of(facts.price(20.0, 4200.0)),
                    status.0.to_string(),
                ];
                for ((at, _), cell) in columns.iter().zip(&cells) {
                    let color = if *cell == status.0 {
                        status.1
                    } else {
                        look.ink
                    };
                    c.text(
                        cell,
                        at.mul_add(room, left),
                        base,
                        1.15 * u,
                        color,
                        Anchor::Start,
                    );
                }
                line += 3.8 * u;
            }
        }
        "login" => {
            let top = window(c, &look, &app, u);
            let (wide, tall) = ((40.0 * u).min(w * 0.8), (44.0 * u).min((h - top) * 0.92));
            let (x, y) = ((w - wide) / 2.0, top + (h - top - tall) / 2.0);
            let v = tall / 44.0;
            c.fill(Path::round(x, y, wide, tall, 1.4 * v), look.panel);
            c.stroke(Path::round(x, y, wide, tall, 1.4 * v), 0.1 * v, look.line);
            mark(
                c,
                "letter",
                &app,
                (w / 2.0, 5.6f32.mul_add(v, y), 2.6 * v),
                [
                    look.lead,
                    shade(look.lead, -0.2),
                    look.lead,
                    look.lead,
                    look.lead,
                ],
            );
            c.bold(
                &format!("Sign in to {app}"),
                w / 2.0,
                12.6f32.mul_add(v, y),
                2.2 * v,
                look.ink,
                Anchor::Middle,
            );
            let (first, last) = facts.place.names();
            for (at, name, value) in [
                (15.8, "Email", super::contact::fake_email_of(first, last)),
                (23.4, "Password", "••••••••••".to_string()),
            ] {
                let at = f32::mul_add(at, v, y);
                c.text(
                    name,
                    4.0f32.mul_add(v, x),
                    at,
                    1.3 * v,
                    look.muted,
                    Anchor::Start,
                );
                c.stroke(
                    Path::round(
                        4.0f32.mul_add(v, x),
                        0.8f32.mul_add(v, at),
                        wide - 8.0 * v,
                        4.0 * v,
                        0.7 * v,
                    ),
                    0.14 * v,
                    look.line,
                );
                c.text(
                    &value,
                    5.4f32.mul_add(v, x),
                    3.3f32.mul_add(v, at),
                    1.45 * v,
                    look.ink,
                    Anchor::Start,
                );
            }
            c.fill(
                Path::round(
                    4.0f32.mul_add(v, x),
                    31.4f32.mul_add(v, y),
                    wide - 8.0 * v,
                    4.4 * v,
                    0.7 * v,
                ),
                look.lead,
            );
            c.bold(
                "Sign in",
                w / 2.0,
                34.2f32.mul_add(v, y),
                1.6 * v,
                readable_on(look.lead),
                Anchor::Middle,
            );
            c.text(
                "Forgot your password?",
                w / 2.0,
                39.6f32.mul_add(v, y),
                1.3 * v,
                look.lead,
                Anchor::Middle,
            );
        }
        "editor" => code_in(c, wanted, u, true),
        _ => {
            // A conversation, on a phone or in a window.
            let on_phone = style == "phone";
            let (x, y, wide, tall, v) = if on_phone {
                c.background(shade(look.lead, 0.7));
                let tall = h * 0.92;
                let wide = (tall * 0.48).min(w * 0.94);
                let (x, y) = ((w - wide) / 2.0, (h - tall) / 2.0);
                let v = wide / 40.0;
                c.fill(
                    Path::round(
                        x - v,
                        y - v,
                        2.0f32.mul_add(v, wide),
                        2.0f32.mul_add(v, tall),
                        5.0 * v,
                    ),
                    [22, 24, 30],
                );
                c.fill(Path::round(x, y, wide, tall, 4.0 * v), look.ground);
                c.fill(
                    Path::round(
                        x + wide / 2.0 - 5.0 * v,
                        0.9f32.mul_add(v, y),
                        10.0 * v,
                        2.2 * v,
                        1.1 * v,
                    ),
                    [22, 24, 30],
                );
                (x, 3.0f32.mul_add(v, y), wide, tall - 3.0 * v, v)
            } else {
                let top = window(c, &look, &format!("{app} - Messages"), u);
                (0.0, top, w, h - top, w / 80.0)
            };
            let who = facts.person();
            c.fill(
                Path::rect(x, 0.6f32.mul_add(v, y), wide, 5.6 * v),
                look.panel,
            );
            portrait_in(c, 4.4f32.mul_add(v, x), 3.4f32.mul_add(v, y), 1.9 * v);
            c.bold(
                &who,
                7.6f32.mul_add(v, x),
                3.2f32.mul_add(v, y),
                1.6 * v,
                look.ink,
                Anchor::Start,
            );
            c.text(
                "online",
                7.6f32.mul_add(v, x),
                5.2f32.mul_add(v, y),
                1.2 * v,
                look.muted,
                Anchor::Start,
            );
            let mut at = 9.4f32.mul_add(v, y);
            for (mine, text) in TALK {
                let size = 1.45 * v;
                let most = wide * 0.62;
                let long = text_width(text, size);
                let rows = (long / (most - 3.0 * v)).ceil().max(1.0);
                let (bw, bh) = (
                    3.0f32.mul_add(v, long.min(most - 3.0 * v)) + 0.6 * v,
                    rows.mul_add(size * 1.45, 1.5 * v),
                );
                if at + bh > y + tall - 6.0 * v {
                    break;
                }
                let bx = if mine {
                    x + wide - bw - 2.0 * v
                } else {
                    2.0f32.mul_add(v, x)
                };
                let color = if mine { look.lead } else { look.panel };
                c.fill(Path::round(bx, at, bw, bh, 1.5 * v), color);
                c.paragraph(
                    text,
                    (1.5f32.mul_add(v, bx), 2.0f32.mul_add(v, at)),
                    0.5f32.mul_add(v, bw - 3.0 * v),
                    size,
                    if mine {
                        readable_on(look.lead)
                    } else {
                        look.ink
                    },
                    6,
                );
                at += bh + 1.2 * v;
            }
            let foot = y + tall - 5.0 * v;
            c.fill(
                Path::round(2.0f32.mul_add(v, x), foot, wide - 4.0 * v, 3.6 * v, 1.8 * v),
                look.panel,
            );
            c.text(
                "Message",
                4.0f32.mul_add(v, x),
                2.3f32.mul_add(v, foot),
                1.35 * v,
                look.muted,
                Anchor::Start,
            );
        }
    }
}

fn portrait_in(c: &mut Canvas, x: f32, y: f32, r: f32) {
    c.fill(Path::circle(x, y, r), hsl(near(0.0, 360.0), 0.45, 0.72));
}

/// Source that does something, in the colours of an editor.
const SOURCE: &str = r#"import { http, HttpResponse } from "ferrimock";

type Order = { id: number; total: number };

// Orders above this are checked by hand.
const LIMIT = 500;

export async function approve(order: Order) {
  if (order.total > LIMIT) {
    return { approved: false, reason: "too large" };
  }
  const answer = await fetch(`/orders/${order.id}`, {
    method: "PATCH",
    body: JSON.stringify({ status: "approved" }),
  });
  if (!answer.ok) {
    throw new Error(`failed with ${answer.status}`);
  }
  return { approved: true };
}

export const handlers = [
  http.patch("/orders/:id", ({ params }) =>
    HttpResponse.json({ id: Number(params.id) })
  ),
];"#;

fn code(c: &mut Canvas, wanted: &Wanted) {
    let u = (c.width / 100.0).max(0.5);
    code_in(c, wanted, u, false);
}

#[allow(clippy::cast_precision_loss)]
fn code_in(c: &mut Canvas, wanted: &Wanted, u: f32, files: bool) {
    const WORDS: [&str; 15] = [
        "import", "from", "type", "const", "export", "async", "function", "if", "return", "await",
        "throw", "new", "let", "true", "false",
    ];
    let look = Screen {
        ground: [30, 32, 44],
        panel: [24, 26, 36],
        ink: [220, 224, 236],
        muted: [110, 118, 142],
        line: [44, 47, 62],
        lead: [122, 162, 247],
    };
    let top = window(c, &look, wanted.title.as_deref().unwrap_or("orders.ts"), u);
    let mut left = 2.0 * u;
    if files {
        let wide = 18.0 * u;
        c.fill(Path::rect(0.0, top, wide, c.height), look.panel);
        for (at, (deep, name)) in [
            (0.0, "src"),
            (1.0, "api"),
            (2.0, "orders.ts"),
            (2.0, "customers.ts"),
            (1.0, "pages"),
            (2.0, "index.tsx"),
            (0.0, "tests"),
            (0.0, "package.json"),
            (0.0, "README.md"),
        ]
        .into_iter()
        .enumerate()
        {
            let y = (at as f32).mul_add(2.7 * u, 3.4f32.mul_add(u, top));
            if name == "orders.ts" {
                c.fill(
                    Path::rect(0.0, 1.8f32.mul_add(-u, y), wide, 2.6 * u),
                    look.line,
                );
            }
            c.text(
                name,
                f32::mul_add(deep, 1.6 * u, 1.8 * u),
                y,
                1.25 * u,
                if name == "orders.ts" {
                    look.ink
                } else {
                    look.muted
                },
                Anchor::Start,
            );
        }
        left = wide + 1.6 * u;
    }
    let size = 1.45 * u;
    let source = wanted.text.as_deref().unwrap_or(SOURCE);
    let mut y = 3.4f32.mul_add(u, top);
    for (at, line) in source.lines().enumerate() {
        if y > c.height + size {
            break;
        }
        c.text(
            &(at + 1).to_string(),
            2.2f32.mul_add(u, left),
            y,
            size,
            look.muted,
            Anchor::End,
        );
        let mut x = 3.6f32.mul_add(u, left);
        let mut rest = line;
        while !rest.is_empty() {
            let first = rest.chars().next().unwrap_or(' ');
            let length = if rest.starts_with("//") {
                rest.len()
            } else if matches!(first, '"' | '`') {
                rest.get(1..)
                    .and_then(|after| after.find(first))
                    .map_or(rest.len(), |end| end + 2)
            } else if first.is_alphanumeric() {
                rest.find(|ch: char| !ch.is_alphanumeric() && ch != '_')
                    .unwrap_or(rest.len())
            } else {
                first.len_utf8()
            };
            let (part, after) = rest.split_at(length);
            let color = if part.starts_with("//") {
                look.muted
            } else if matches!(first, '"' | '`') {
                [158, 206, 106]
            } else if WORDS.contains(&part) {
                [187, 154, 247]
            } else if first.is_ascii_digit() {
                [255, 158, 100]
            } else if after.starts_with('(') {
                look.lead
            } else {
                look.ink
            };
            // Every letter is as wide as every other one here.
            let step = size * 0.58;
            for ch in part.chars() {
                if ch != ' ' {
                    c.text(
                        &ch.to_string(),
                        step.mul_add(0.5, x),
                        y,
                        size,
                        color,
                        Anchor::Middle,
                    );
                }
                x += step;
            }
            rest = after;
        }
        y += size * 1.62;
    }
}

fn terminal(c: &mut Canvas, wanted: &Wanted) {
    let u = (c.width / 100.0).max(0.5);
    let look = Screen {
        ground: [18, 20, 28],
        panel: [32, 35, 46],
        ink: [222, 226, 236],
        muted: [128, 136, 156],
        line: [32, 35, 46],
        lead: [120, 220, 150],
    };
    let top = window(c, &look, wanted.title.as_deref().unwrap_or("zsh"), u);
    let passed = whole(40, 460);
    let usual = format!(
        "$ git pull\nAlready up to date.\n$ npm test\n\n PASS  tests/orders.test.ts\n PASS  tests/customers.test.ts\n PASS  tests/search.test.ts\n\nTests:  {passed} passed, {passed} total\nTime:   {:.2} s\n$ npm run deploy\nBuilding... done\nUploading 14 files... done\nLive at https://app.example.com\n$ _",
        between(1.2, 19.0)
    );
    let text = wanted.text.clone().unwrap_or(usual);
    let mut y = 4.0f32.mul_add(u, top);
    for line in text.lines() {
        let color = if line.starts_with('$') {
            look.ink
        } else if line.contains("PASS") || line.contains("done") {
            look.lead
        } else {
            look.muted
        };
        let mut x = 2.4 * u;
        for ch in line.chars() {
            if ch != ' ' {
                c.text(
                    &ch.to_string(),
                    0.5f32.mul_add(u, x),
                    y,
                    1.6 * u,
                    color,
                    Anchor::Middle,
                );
            }
            x += 0.95 * u;
        }
        y += 2.6 * u;
    }
}

// ----- Plans -----

fn arrow(c: &mut Canvas, from: (f32, f32), to: (f32, f32), width: f32, color: Color) {
    let (dx, dy) = (to.0 - from.0, to.1 - from.1);
    let long = dx.hypot(dy).max(0.001);
    let (dx, dy) = (dx / long, dy / long);
    let head = width * 4.6;
    let neck = (dx.mul_add(-head, to.0), dy.mul_add(-head, to.1));
    c.stroke(Path::through(&[from, neck]), width, color);
    c.fill(
        Path::through(&[
            to,
            (
                dy.mul_add(-head * 0.5, neck.0),
                dx.mul_add(head * 0.5, neck.1),
            ),
            (
                dy.mul_add(head * 0.5, neck.0),
                dx.mul_add(-head * 0.5, neck.1),
            ),
        ])
        .close(),
        color,
    );
}

fn diagram(c: &mut Canvas, wanted: &Wanted) {
    c.background(wanted.background.unwrap_or(PAPER));
    let colors = palette(wanted.color);
    let (w, h) = (c.width, c.height);
    let usual = ["Browser", "API", "Queue", "Worker", "Database", "Cache"];
    let name = |at: usize| {
        wanted
            .labels
            .get(at)
            .cloned()
            .unwrap_or_else(|| usual.get(at).copied().unwrap_or("").to_string())
    };
    let (bw, bh) = (w * 0.2, h * 0.17);
    let spots = [
        (0.14, 0.32),
        (0.5, 0.32),
        (0.86, 0.32),
        (0.86, 0.74),
        (0.5, 0.74),
        (0.14, 0.74),
    ];
    let at = |index: usize| spots.get(index).map_or((0.0, 0.0), |(x, y)| (x * w, y * h));
    let line = (w * 0.004).max(1.0);
    for (from, to) in [(0, 1), (1, 2), (3, 4), (1, 5)] {
        let ((x1, y1), (x2, y2)) = (at(from), at(to));
        if from == 1 && to == 5 {
            arrow(
                c,
                (bw.mul_add(-0.3, x1), y1 + bh / 2.0),
                (bw.mul_add(0.3, x2), y2 - bh / 2.0),
                line,
                MUTED,
            );
        } else {
            let side = (x2 - x1).signum() * bw / 2.0;
            arrow(c, (x1 + side, y1), (x2 - side, y2), line, MUTED);
        }
    }
    let ((x1, y1), (_, y2)) = (at(2), at(3));
    arrow(c, (x1, y1 + bh / 2.0), (x1, y2 - bh / 2.0), line, MUTED);
    let ((x1, y1), (_, y2)) = (at(1), at(4));
    arrow(c, (x1, y1 + bh / 2.0), (x1, y2 - bh / 2.0), line, MUTED);
    for index in 0..6 {
        let (x, y) = at(index);
        let color = colors.get(index % 5).copied().unwrap_or(INK);
        c.fill(
            Path::round(x - bw / 2.0, y - bh / 2.0, bw, bh, bh * 0.18),
            shade(color, 0.82),
        );
        c.stroke(
            Path::round(x - bw / 2.0, y - bh / 2.0, bw, bh, bh * 0.18),
            line,
            color,
        );
        let label = name(index);
        let size = (bh * 0.28).min(bh * 0.28 * bw * 0.88 / text_width(&label, bh * 0.28).max(1.0));
        c.text(
            &label,
            x,
            size.mul_add(0.36, y),
            size,
            shade(color, -0.5),
            Anchor::Middle,
        );
    }
    let title = wanted
        .title
        .clone()
        .or_else(|| wanted.text.clone())
        .unwrap_or_else(|| "How a request is answered".into());
    c.bold(&title, w * 0.04, h * 0.1, h * 0.05, INK, Anchor::Start);
}

#[allow(clippy::cast_precision_loss)]
fn map(c: &mut Canvas, wanted: &Wanted) {
    let (ground, street, major, water, park) = if wanted.dark {
        (
            [36, 42, 54],
            [58, 66, 82],
            [92, 100, 118],
            [28, 50, 78],
            [36, 62, 52],
        )
    } else {
        (
            [240, 237, 230],
            [255, 255, 255],
            [252, 214, 130],
            [166, 206, 232],
            [200, 226, 184],
        )
    };
    c.background(wanted.background.unwrap_or(ground));
    let (w, h) = (c.width, c.height);
    let u = w.max(h) / 100.0;
    for _ in 0..whole(3, 6) {
        let (x, y) = (near(0.0, w), near(0.0, h));
        c.fill(
            Path::round(x, y, near(9.0, 22.0) * u, near(7.0, 16.0) * u, 2.0 * u),
            park,
        );
    }
    let bank: Vec<(f32, f32)> = (0..6_i16)
        .map(|step| {
            (
                f32::from(step) / 5.0 * w * 1.1 - w * 0.05,
                near(0.25, 0.8) * h,
            )
        })
        .collect();
    c.stroke(Path::smooth(&bank), near(4.5, 8.0) * u, water);
    // Streets lie across each other, all turned by the same amount.
    let turn = near(-0.32, 0.32);
    let (sin, cos) = turn.sin_cos();
    let spot = |a: f32, b: f32| {
        (
            a.mul_add(cos, -b * sin) + w / 2.0,
            a.mul_add(sin, b * cos) + h / 2.0,
        )
    };
    let far = w.max(h);
    for across in [false, true] {
        let mut at = -far;
        while at < far {
            let ends = if across {
                [spot(-far, at), spot(far, at)]
            } else {
                [spot(at, -far), spot(at, far)]
            };
            c.stroke(Path::through(&ends), 0.9 * u, street);
            at += near(4.5, 8.5) * u;
        }
    }
    for across in [false, true] {
        let at = near(-0.2, 0.2) * far;
        let (one, two) = if across {
            (spot(-far, at), spot(far, at))
        } else {
            (spot(at, -far), spot(at, far))
        };
        c.stroke(Path::through(&[one, two]), 2.4 * u, shade(major, -0.18));
        c.stroke(Path::through(&[one, two]), 1.9 * u, major);
    }
    let ink = if wanted.dark {
        [190, 198, 212]
    } else {
        [96, 92, 86]
    };
    let place = super::place::usual();
    for _ in 0..4 {
        if let Some(name) = pick(place.streets) {
            let (x, y) = (near(0.12, 0.88) * w, near(0.1, 0.92) * h);
            c.text(name, x, y, 1.7 * u, ink, Anchor::Middle);
        }
    }
    let (x, y) = (w / 2.0, h / 2.0);
    let r = 3.2 * u;
    let lead = wanted.color.unwrap_or([222, 60, 52]);
    c.fill(
        Path::ellipse(x, y, r * 0.6, r * 0.2),
        Paint::see_through([0; 3], 0.25),
    );
    c.fill(
        Path::new()
            .go(x, y)
            .curve(
                (r.mul_add(-0.3, x), r.mul_add(-0.9, y)),
                (r.mul_add(-1.0, x), r.mul_add(-1.1, y)),
                (x - r, r.mul_add(-1.9, y)),
            )
            .curve(
                (x - r, r.mul_add(-3.2, y)),
                (x + r, r.mul_add(-3.2, y)),
                (x + r, r.mul_add(-1.9, y)),
            )
            .curve(
                (r.mul_add(1.0, x), r.mul_add(-1.1, y)),
                (r.mul_add(0.3, x), r.mul_add(-0.9, y)),
                (x, y),
            )
            .close(),
        lead,
    );
    c.fill(Path::circle(x, r.mul_add(-1.9, y), r * 0.4), PAPER);
    if let Some(label) = &wanted.text {
        let size = 2.2 * u;
        let wide = 2.0f32.mul_add(u, text_width(label, size));
        c.fill(
            Path::round(
                x - wide / 2.0,
                r.mul_add(-3.5, y) - 2.0 * u,
                wide,
                3.8 * u,
                0.8 * u,
            ),
            PAPER,
        );
        c.bold(
            label,
            x,
            0.6f32.mul_add(u, r.mul_add(-3.5, y)),
            size,
            INK,
            Anchor::Middle,
        );
    }
}

/// Rooms in a rectangle of ten by seven, with where each of them is.
const ROOMS: [(&str, f32, f32, f32, f32); 6] = [
    ("Living room", 0.0, 0.0, 5.2, 4.2),
    ("Kitchen", 5.2, 0.0, 2.6, 4.2),
    ("Bath", 7.8, 0.0, 2.2, 2.6),
    ("Hall", 7.8, 2.6, 2.2, 4.4),
    ("Bedroom", 0.0, 4.2, 4.3, 2.8),
    ("Study", 4.3, 4.2, 3.5, 2.8),
];

fn plan(c: &mut Canvas, (ink, ground, soft): (Color, Option<Color>, Color), pad: f32) {
    let u = ((c.width - pad * 2.0) / 10.0).min((c.height - pad * 2.0) / 7.0);
    let (left, top) = ((c.width - u * 10.0) / 2.0, (c.height - u * 7.0) / 2.0);
    let at = |x: f32, y: f32| (x.mul_add(u, left), y.mul_add(u, top));
    let wall = u * 0.13;
    let scale = near(0.92, 1.25);
    for (name, x, y, wide, tall) in ROOMS {
        let (px, py) = at(x, y);
        if let Some(ground) = ground {
            c.fill(
                Path::rect(px, py, wide * u, tall * u),
                if matches!(name, "Bath" | "Kitchen") {
                    soft
                } else {
                    ground
                },
            );
        }
        c.stroke(Path::rect(px, py, wide * u, tall * u), wall, ink);
        let (mx, my) = at(x + wide / 2.0, y + tall / 2.0);
        c.text(name, mx, my, u * 0.27, ink, Anchor::Middle);
        c.text(
            &format!("{:.1} m²", wide * tall * scale),
            mx,
            u.mul_add(0.36, my),
            u * 0.21,
            ink,
            Anchor::Middle,
        );
    }
    // Doors, with the way they open.
    let gap = ground.unwrap_or(soft);
    for (x, y, across) in [
        (7.8, 5.0, false),
        (5.2, 3.2, false),
        (7.8, 1.6, false),
        (2.6, 4.2, true),
        (5.4, 4.2, true),
    ] {
        let (px, py) = at(x, y);
        let door = u * 0.8;
        if across {
            c.stroke(Path::through(&[(px, py), (px + door, py)]), wall * 1.3, gap);
            c.stroke(
                Path::new()
                    .go(px + door, py)
                    .curve(
                        (px + door, door.mul_add(0.55, py)),
                        (door.mul_add(0.55, px), py + door),
                        (px, py + door),
                    )
                    .line(px, py),
                wall * 0.3,
                ink,
            );
        } else {
            c.stroke(Path::through(&[(px, py), (px, py + door)]), wall * 1.3, gap);
            c.stroke(
                Path::new()
                    .go(px, py + door)
                    .curve(
                        (door.mul_add(-0.55, px), py + door),
                        (px - door, door.mul_add(0.55, py)),
                        (px - door, py),
                    )
                    .line(px, py),
                wall * 0.3,
                ink,
            );
        }
    }
    for (x, y, long, across) in [
        (1.2, 0.0, 2.6, true),
        (5.8, 0.0, 1.4, true),
        (1.0, 7.0, 2.0, true),
        (5.0, 7.0, 1.8, true),
        (0.0, 1.2, 1.8, false),
    ] {
        let (px, py) = at(x, y);
        let to = if across {
            (long * u + px, py)
        } else {
            (px, long * u + py)
        };
        c.stroke(Path::through(&[(px, py), to]), wall * 0.75, gap);
        c.stroke(Path::through(&[(px, py), to]), wall * 0.25, ink);
    }
    // How long the sides are.
    let away = u * 0.42;
    for (from, to, label) in [
        (at(0.0, 0.0), at(10.0, 0.0), 10.0 * scale),
        (at(0.0, 0.0), at(0.0, 7.0), 7.0 * scale),
    ] {
        let is_top = (from.1 - to.1).abs() < 0.1;
        let (one, two) = if is_top {
            ((from.0, from.1 - away), (to.0, to.1 - away))
        } else {
            ((from.0 - away, from.1), (to.0 - away, to.1))
        };
        c.stroke(Path::through(&[one, two]), wall * 0.25, ink);
        for end in [one, two] {
            let tick = u * 0.09;
            c.stroke(
                Path::through(&[(end.0 - tick, end.1 + tick), (end.0 + tick, end.1 - tick)]),
                wall * 0.3,
                ink,
            );
        }
        let middle = (f32::midpoint(one.0, two.0), f32::midpoint(one.1, two.1));
        let text = format!("{label:.2} m");
        let (x, y) = if is_top {
            (middle.0, u.mul_add(-0.12, middle.1))
        } else {
            (u.mul_add(-0.1, middle.0), middle.1)
        };
        c.text(
            &text,
            x,
            y,
            u * 0.22,
            ink,
            if is_top { Anchor::Middle } else { Anchor::End },
        );
    }
}

fn floorplan(c: &mut Canvas, wanted: &Wanted) {
    c.background(wanted.background.unwrap_or([250, 250, 248]));
    let pad = c.width.min(c.height) * 0.13;
    plan(
        c,
        (wanted.color.unwrap_or(INK), Some(PAPER), [230, 240, 246]),
        pad,
    );
}

fn blueprint(c: &mut Canvas, wanted: &Wanted) {
    let ground = wanted.background.unwrap_or([24, 72, 128]);
    c.background(ground);
    let (w, h) = (c.width, c.height);
    let u = w.max(h) / 60.0;
    let mut at = 0.0;
    let mut count = 0_u8;
    while at < w.max(h) {
        let (wide, alpha) = if count.is_multiple_of(5) {
            (0.09 * u, 0.3)
        } else {
            (0.045 * u, 0.18)
        };
        c.stroke(
            Path::through(&[(at, 0.0), (at, h)]),
            wide,
            Paint::see_through(PAPER, alpha),
        );
        c.stroke(
            Path::through(&[(0.0, at), (w, at)]),
            wide,
            Paint::see_through(PAPER, alpha),
        );
        at += u;
        count = count.wrapping_add(1);
    }
    let ink: Color = [232, 242, 252];
    c.stroke(
        Path::rect(u, u, 2.0f32.mul_add(-u, w), 2.0f32.mul_add(-u, h)),
        0.14 * u,
        ink,
    );
    plan(c, (ink, None, ground), w.min(h) * 0.17);
    let (bw, bh) = (15.0 * u, 4.4 * u);
    let (x, y) = (w - u - bw, h - u - bh);
    c.fill(Path::rect(x, y, bw, bh), ground);
    c.stroke(Path::rect(x, y, bw, bh), 0.12 * u, ink);
    c.stroke(
        Path::through(&[(x, y + bh / 2.0), (x + bw, y + bh / 2.0)]),
        0.08 * u,
        ink,
    );
    let title = wanted.text.clone().unwrap_or_else(|| "Ground floor".into());
    c.text(
        &title,
        0.5f32.mul_add(u, x),
        1.5f32.mul_add(u, y),
        1.1 * u,
        ink,
        Anchor::Start,
    );
    c.text(
        &format!("Drg. {}   1:50", digits(4)),
        0.5f32.mul_add(u, x),
        3.6f32.mul_add(u, y),
        0.9 * u,
        ink,
        Anchor::Start,
    );
}

// ----- Cards and papers -----

fn card(c: &mut Canvas, wanted: &Wanted) {
    c.background(wanted.background.unwrap_or(PAPER));
    let colors = palette(wanted.color);
    let u = (c.width / 88.0).min(c.height / 56.0);
    let (x, y) = ((c.width - 85.6 * u) / 2.0, (c.height - 54.0 * u) / 2.0);
    c.fill(
        Path::round(x, y, 85.6 * u, 54.0 * u, 3.2 * u),
        Paint::Linear(
            (x, y),
            (85.6f32.mul_add(u, x), 54.0f32.mul_add(u, y)),
            vec![
                (0.0, shade(colors[0], -0.1), 1.0),
                (1.0, shade(colors[1], -0.45), 1.0),
            ],
        ),
    );
    c.fill(
        Path::new()
            .go(40.0f32.mul_add(u, x), 54.0f32.mul_add(u, y))
            .curve(
                (50.0f32.mul_add(u, x), 30.0f32.mul_add(u, y)),
                (70.0f32.mul_add(u, x), 34.0f32.mul_add(u, y)),
                (85.6f32.mul_add(u, x), 12.0f32.mul_add(u, y)),
            )
            .line(85.6f32.mul_add(u, x), 50.8f32.mul_add(u, y))
            .bend(
                (85.6f32.mul_add(u, x), 54.0f32.mul_add(u, y)),
                (82.4f32.mul_add(u, x), 54.0f32.mul_add(u, y)),
            )
            .close(),
        Paint::see_through(PAPER, 0.08),
    );
    c.bold(
        "Halden Bank",
        6.0f32.mul_add(u, x),
        9.5f32.mul_add(u, y),
        4.2 * u,
        PAPER,
        Anchor::Start,
    );
    c.fill(
        Path::round(
            6.0f32.mul_add(u, x),
            17.0f32.mul_add(u, y),
            11.0 * u,
            8.6 * u,
            1.4 * u,
        ),
        [222, 190, 112],
    );
    for line in [2.9, 5.7] {
        c.stroke(
            Path::through(&[
                (
                    6.0f32.mul_add(u, x),
                    f32::mul_add(line, u, 17.0f32.mul_add(u, y)),
                ),
                (
                    17.0f32.mul_add(u, x),
                    f32::mul_add(line, u, 17.0f32.mul_add(u, y)),
                ),
            ]),
            0.25 * u,
            [150, 120, 60],
        );
    }
    // The numbers that payment providers keep for tests.
    let number = word(&[
        "4242 4242 4242 4242",
        "5555 5555 5555 4444",
        "4000 0566 5566 5556",
    ]);
    c.text(
        number,
        6.0f32.mul_add(u, x),
        34.5f32.mul_add(u, y),
        6.0 * u,
        PAPER,
        Anchor::Start,
    );
    c.text(
        &format!("{:02}/{}", whole(1, 12), whole(28, 33)),
        6.0f32.mul_add(u, x),
        41.0f32.mul_add(u, y),
        3.2 * u,
        [226, 232, 240],
        Anchor::Start,
    );
    let name = wanted
        .text
        .clone()
        .unwrap_or_else(|| Facts::new(None, None).person());
    c.text(
        &name.to_uppercase(),
        6.0f32.mul_add(u, x),
        48.0f32.mul_add(u, y),
        3.6 * u,
        PAPER,
        Anchor::Start,
    );
    c.fill(
        Path::circle(71.0f32.mul_add(u, x), 45.0f32.mul_add(u, y), 5.0 * u),
        Paint::see_through([235, 72, 60], 0.95),
    );
    c.fill(
        Path::circle(77.0f32.mul_add(u, x), 45.0f32.mul_add(u, y), 5.0 * u),
        Paint::see_through([246, 172, 48], 0.85),
    );
}

fn badge(c: &mut Canvas, wanted: &Wanted) {
    c.background(wanted.background.unwrap_or([232, 236, 242]));
    let [lead, ..] = palette(wanted.color);
    let facts = Facts::new(None, None);
    let u = (c.width / 90.0).min(c.height / 58.0);
    let (x, y) = ((c.width - 85.6 * u) / 2.0, (c.height - 54.0 * u) / 2.0);
    c.fill(Path::round(x, y, 85.6 * u, 54.0 * u, 3.0 * u), PAPER);
    c.fill(Path::round(x, y, 85.6 * u, 12.0 * u, 3.0 * u), lead);
    c.fill(Path::rect(x, 6.0f32.mul_add(u, y), 85.6 * u, 6.0 * u), lead);
    c.bold(
        "IDENTITY CARD",
        5.0f32.mul_add(u, x),
        7.8f32.mul_add(u, y),
        4.2 * u,
        readable_on(lead),
        Anchor::Start,
    );
    c.text(
        "SPECIMEN",
        80.6f32.mul_add(u, x),
        7.8f32.mul_add(u, y),
        3.6 * u,
        readable_on(lead),
        Anchor::End,
    );
    let (px, py) = (5.0f32.mul_add(u, x), 16.0f32.mul_add(u, y));
    c.fill(Path::rect(px, py, 22.0 * u, 28.0 * u), [214, 222, 232]);
    let mut inner = Canvas::new(1, 1);
    (inner.width, inner.height) = (22.0 * u, 28.0 * u);
    portrait(&mut inner, 11.0 * u, 15.0 * u, 26.0 * u, None);
    c.place(inner, px, py);
    let (first, last) = facts.place.names();
    let name = wanted
        .text
        .clone()
        .unwrap_or_else(|| format!("{first} {last}"));
    let (given, family) = name.rsplit_once(' ').unwrap_or((&name, ""));
    let held = [
        ("Surname", family.to_string()),
        ("Given names", given.to_string()),
        ("Date of birth", facts.short(facts.born(19, 70))),
        (
            "Valid until",
            facts.short(facts.days_ahead(whole(400, 3000))),
        ),
        ("Number", format!("{}{}", word(&["X", "L", "C"]), digits(8))),
    ];
    let mut at = 18.4f32.mul_add(u, y);
    for (label, value) in held {
        c.text(
            label,
            31.0f32.mul_add(u, x),
            at,
            2.0 * u,
            MUTED,
            Anchor::Start,
        );
        c.text(
            &value,
            31.0f32.mul_add(u, x),
            3.1f32.mul_add(u, at),
            3.0 * u,
            INK,
            Anchor::Start,
        );
        at += 5.9 * u;
    }
    let flat = |text: &str| -> String {
        text.to_uppercase()
            .chars()
            .map(|ch| if ch.is_ascii_alphabetic() { ch } else { '<' })
            .collect()
    };
    c.text(
        &format!("ID<<{}<<{}<<<<<<<<<<<<", flat(family), flat(given)),
        5.0f32.mul_add(u, x),
        50.0f32.mul_add(u, y),
        2.9 * u,
        INK,
        Anchor::Start,
    );
}

#[allow(clippy::cast_precision_loss)]
fn signature(c: &mut Canvas, wanted: &Wanted) {
    c.background(wanted.background.unwrap_or(PAPER));
    let name = wanted
        .text
        .clone()
        .unwrap_or_else(|| Facts::new(None, None).person());
    let ink = wanted.color.unwrap_or([24, 38, 98]);
    let letters = name
        .chars()
        .filter(|ch| ch.is_alphabetic())
        .count()
        .clamp(4, 18);
    let (w, h) = (c.width, c.height);
    let step = w * 0.76 / letters as f32;
    let base = h * 0.58;
    let slant = near(0.15, 0.35);
    let mut points = vec![(w * 0.1, base)];
    let mut x = w * 0.1;
    for (at, ch) in name
        .chars()
        .filter(|ch| ch.is_alphabetic())
        .take(18)
        .enumerate()
    {
        // Some letters go up, some go down, and all lean the same way.
        let up = if ch.is_uppercase() || at == 0 {
            near(0.3, 0.4)
        } else if "bdfhklt".contains(ch) {
            near(0.2, 0.28)
        } else {
            near(0.05, 0.1)
        } * h;
        let down = if "gjpqy".contains(ch) {
            near(0.14, 0.24)
        } else {
            near(-0.01, 0.03)
        } * h;
        points.push((step.mul_add(0.45, x) + up * slant, base - up));
        points.push((step.mul_add(0.62, x) - down * slant, base + down));
        x += step * near(0.8, 1.1);
    }
    points.push((x + step, near(-0.1, 0.04).mul_add(h, base)));
    let mut path = Path::new();
    for (at, point) in points.iter().enumerate() {
        let before = at.checked_sub(1).and_then(|at| points.get(at));
        path = if let Some(before) = before {
            let bend = (point.1 - before.1).abs() * 0.4 + step * 0.2;
            path.curve(
                (before.0 + bend, before.1),
                (point.0 - bend * 0.6, point.1),
                *point,
            )
        } else {
            path.go(point.0, point.1)
        };
    }
    c.stroke(path, (h * 0.014).max(1.0), ink);
    c.stroke(
        Path::new().go(w * 0.16, h.mul_add(0.2, base)).curve(
            (w * 0.4, h.mul_add(0.13, base)),
            (w * 0.7, h.mul_add(0.17, base)),
            (w * 0.88, h.mul_add(0.08, base)),
        ),
        (h * 0.01).max(0.8),
        ink,
    );
}

#[allow(clippy::cast_precision_loss)]
fn waveform(c: &mut Canvas, wanted: &Wanted) {
    c.background(
        wanted
            .background
            .unwrap_or(if wanted.dark { [17, 24, 39] } else { PAPER }),
    );
    let [lead, ..] = palette(wanted.color);
    let (w, h) = (c.width, c.height);
    let slot = (w / 90.0).max(3.0);
    let count = (w * 0.94 / slot) as usize;
    let played = near(0.25, 0.7);
    // Words, with pauses between them.
    let mut loud: f32 = 0.5;
    let mut left = 0;
    for at in 0..count {
        if left == 0 {
            loud = if loud < 0.1 {
                near(0.45, 1.0)
            } else {
                near(0.02, 0.07)
            };
            left = if loud < 0.1 {
                whole(1, 3)
            } else {
                whole(4, 13)
            };
        }
        left -= 1;
        let tall = (loud * near(0.4, 1.0) * h * 0.82).max(slot * 0.5);
        let x = (at as f32).mul_add(slot, w * 0.03);
        let color = if (at as f32) < count as f32 * played {
            lead
        } else {
            mixed(lead, if wanted.dark { [17, 24, 39] } else { PAPER }, 0.65)
        };
        c.fill(
            Path::round(x, (h - tall) / 2.0, slot * 0.6, tall, slot * 0.3),
            color,
        );
    }
}

fn pattern(c: &mut Canvas, wanted: &Wanted, style: &str) {
    let [lead, second, ..] = palette(wanted.color);
    let ground = wanted.background.unwrap_or_else(|| shade(lead, 0.82));
    c.background(ground);
    let (w, h) = (c.width, c.height);
    let step = w.min(h) / 8.0;
    let mut y = 0.0;
    let mut row = 0_u32;
    while y < h + step {
        let mut x = if row.is_multiple_of(2) {
            0.0
        } else {
            step / 2.0
        };
        while x < w + step {
            match style {
                "dots" => c.fill(
                    Path::circle(x, y, step * 0.17),
                    if chance(5) { second } else { lead },
                ),
                "waves" => c.stroke(
                    Path::new().go(x - step / 2.0, y).curve(
                        (step.mul_add(-0.25, x), step.mul_add(-0.4, y)),
                        (step.mul_add(0.25, x), step.mul_add(0.4, y)),
                        (x + step / 2.0, y),
                    ),
                    step * 0.08,
                    lead,
                ),
                "triangles" => c.fill(
                    Path::through(&[
                        (x - step / 2.0, y + step),
                        (x, y),
                        (x + step / 2.0, y + step),
                    ])
                    .close(),
                    Paint::see_through(if chance(3) { second } else { lead }, near(0.35, 1.0)),
                ),
                _ => c.stroke(
                    Path::round(
                        step.mul_add(-0.4, x),
                        step.mul_add(-0.4, y),
                        step * 0.8,
                        step * 0.8,
                        step * 0.16,
                    ),
                    step * 0.06,
                    lead,
                ),
            }
            x += step;
        }
        y += step;
        row += 1;
    }
}

fn empty(c: &mut Canvas, wanted: &Wanted) {
    c.background(
        wanted
            .background
            .unwrap_or(if wanted.dark { [17, 24, 39] } else { PAPER }),
    );
    let [lead, ..] = palette(wanted.color);
    let (w, h) = (c.width, c.height);
    let u = w.min(h) / 100.0;
    let (x, y) = (w / 2.0, h * 0.4);
    c.fill(
        Path::ellipse(x, y, 34.0 * u, 26.0 * u),
        shade(lead, if wanted.dark { -0.65 } else { 0.86 }),
    );
    c.fill(
        Path::round(
            17.0f32.mul_add(-u, x),
            18.0f32.mul_add(-u, y),
            34.0 * u,
            40.0 * u,
            2.4 * u,
        ),
        PAPER,
    );
    c.stroke(
        Path::round(
            17.0f32.mul_add(-u, x),
            18.0f32.mul_add(-u, y),
            34.0 * u,
            40.0 * u,
            2.4 * u,
        ),
        0.7 * u,
        shade(lead, 0.35),
    );
    for (at, long) in [(-10.0, 18.0), (-4.0, 24.0), (2.0, 14.0)] {
        c.fill(
            Path::round(
                12.0f32.mul_add(-u, x),
                f32::mul_add(at, u, y),
                long * u,
                2.4 * u,
                1.2 * u,
            ),
            shade(lead, 0.65),
        );
    }
    let (gx, gy) = (13.0f32.mul_add(u, x), 14.0f32.mul_add(u, y));
    c.fill(
        Path::circle(gx, gy, 9.0 * u),
        Paint::see_through(shade(lead, 0.75), 0.9),
    );
    c.stroke(Path::circle(gx, gy, 9.0 * u), 2.0 * u, lead);
    c.stroke(
        Path::through(&[
            (6.8f32.mul_add(u, gx), 6.8f32.mul_add(u, gy)),
            (14.0f32.mul_add(u, gx), 14.0f32.mul_add(u, gy)),
        ]),
        3.2 * u,
        lead,
    );
    let (title, text) = (
        wanted
            .title
            .clone()
            .unwrap_or_else(|| "Nothing here yet".into()),
        wanted
            .text
            .clone()
            .unwrap_or_else(|| "What you add shows up on this page.".into()),
    );
    c.bold(
        &title,
        x,
        44.0f32.mul_add(u, y),
        6.0 * u,
        if wanted.dark { PAPER } else { INK },
        Anchor::Middle,
    );
    c.text(
        &text,
        x,
        51.5f32.mul_add(u, y),
        3.6 * u,
        MUTED,
        Anchor::Middle,
    );
}

/// Numbers and labels out of what a caller has: `[1, 2]`, `{"a": 1}`, or
/// `[{"label": "a", "value": 1}]`.
pub(crate) fn read_values(value: &Value) -> (Vec<String>, Vec<f64>) {
    let mut labels = Vec::new();
    let mut values = Vec::new();
    match value {
        Value::Object(fields) => {
            for (name, held) in fields {
                if let Some(held) = held.as_f64() {
                    labels.push(name.clone());
                    values.push(held);
                }
            }
        }
        Value::Array(items) => {
            for item in items {
                if let Some(held) = item.as_f64() {
                    values.push(held);
                    continue;
                }
                let of = |names: &[&str]| names.iter().find_map(|name| matter::field(item, name));
                if let Some(held) =
                    of(&["value", "count", "total", "amount", "y"]).and_then(Value::as_f64)
                {
                    values.push(held);
                    labels.push(
                        of(&["label", "name", "key", "date", "month", "x"])
                            .and_then(matter::text_of)
                            .unwrap_or_default(),
                    );
                }
            }
        }
        _ => {}
    }
    (labels, values)
}

/// A page as a scanner sees it: a little turned, on paper that is not white.
#[allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss
)]
pub(super) fn scanned(page: &RgbaImage) -> RgbaImage {
    let (w, h) = (page.width(), page.height());
    let turn = near(-0.014, 0.014);
    let (sin, cos) = turn.sin_cos();
    let (mx, my) = (w as f32 / 2.0, h as f32 / 2.0);
    let mut out = RgbaImage::from_pixel(w, h, Rgba([238, 235, 226, 255]));
    let warm = [1.0, 0.985, 0.95];
    let edge = near(0.03, 0.09);
    let mut source = rng::rng();
    for (x, y, pixel) in out.enumerate_pixels_mut() {
        let (dx, dy) = (x as f32 - mx, y as f32 - my);
        let (sx, sy) = (
            dx.mul_add(cos, dy * sin) + mx,
            dx.mul_add(-sin, dy * cos) + my,
        );
        let ink = if sx >= 0.0 && sy >= 0.0 && sx < w as f32 - 1.0 && sy < h as f32 - 1.0 {
            let (px, py) = (sx as u32, sy as u32);
            let (fx, fy) = (sx.fract(), sy.fract());
            let mut sum = [0.0_f32; 3];
            for (ox, oy, share) in [
                (0, 0, (1.0 - fx) * (1.0 - fy)),
                (1, 0, fx * (1.0 - fy)),
                (0, 1, (1.0 - fx) * fy),
                (1, 1, fx * fy),
            ] {
                let held = page.get_pixel(px + ox, py + oy);
                for (sum, channel) in sum.iter_mut().zip(held.0) {
                    *sum += f32::from(channel) * share;
                }
            }
            sum
        } else {
            [205.0; 3]
        };
        let light = (1.0 - (x as f32 / w as f32 / edge).min(1.0)).mul_add(-0.22, 1.0);
        let noise = source.random_range(-5.0..5.0_f32);
        for ((channel, ink), warm) in pixel.0.iter_mut().zip(ink).zip(warm) {
            *channel = (ink.mul_add(0.9, 18.0) * warm)
                .mul_add(light, noise)
                .clamp(0.0, 255.0) as u8;
        }
    }
    out
}
