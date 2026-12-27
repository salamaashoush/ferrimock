//! A drawing that can be written as pixels or as SVG.
//!
//! Shapes are kept as they are drawn, with smooth edges in either form. What
//! only pixels have, such as grain, is laid over the picture afterwards by
//! whoever wants it.

// `mul_add` is a call into libm wherever the target is not built with FMA, and
// hides a sum that is right to a thousandth of a pixel.
#![allow(clippy::suboptimal_flops)]

use std::fmt::Write as _;

use image::{Rgba, RgbaImage};
use swash::zeno::{
    Cap, Command, Join, Mask, PathBuilder as _, Placement, Point, Stroke, Style, Transform, Vector,
};

use super::font::Font;

pub type Color = [u8; 3];

/// How a shape is filled.
#[derive(Debug, Clone, PartialEq)]
pub enum Paint {
    Flat(Color, f32),
    /// From one point to another.
    Linear((f32, f32), (f32, f32), Vec<(f32, Color, f32)>),
    /// From the middle outwards.
    Radial((f32, f32), f32, Vec<(f32, Color, f32)>),
}

impl From<Color> for Paint {
    fn from(color: Color) -> Self {
        Self::Flat(color, 1.0)
    }
}

impl Paint {
    /// From the top of a height to its bottom.
    pub fn down(top: f32, bottom: f32, from: Color, to: Color) -> Self {
        Self::Linear(
            (0.0, top),
            (0.0, bottom),
            vec![(0.0, from, 1.0), (1.0, to, 1.0)],
        )
    }

    pub fn see_through(color: Color, alpha: f32) -> Self {
        Self::Flat(color, alpha)
    }

    fn at(&self, x: f32, y: f32) -> (Color, f32) {
        match self {
            Self::Flat(color, alpha) => (*color, *alpha),
            Self::Linear(from, to, stops) => {
                let (dx, dy) = (to.0 - from.0, to.1 - from.1);
                let length = dx.mul_add(dx, dy * dy).max(f32::EPSILON);
                stop_at(stops, (x - from.0).mul_add(dx, (y - from.1) * dy) / length)
            }
            Self::Radial(middle, radius, stops) => {
                let far = (x - middle.0).hypot(y - middle.1);
                stop_at(stops, far / radius.max(f32::EPSILON))
            }
        }
    }
}

fn stop_at(stops: &[(f32, Color, f32)], at: f32) -> (Color, f32) {
    let Some(first) = stops.first() else {
        return ([0; 3], 0.0);
    };
    let mut before = first;
    for stop in stops {
        if at <= stop.0 {
            let span = stop.0 - before.0;
            let share = if span <= 0.0 {
                1.0
            } else {
                ((at - before.0) / span).clamp(0.0, 1.0)
            };
            return (
                mixed(before.1, stop.1, share),
                (stop.2 - before.2).mul_add(share, before.2),
            );
        }
        before = stop;
    }
    (before.1, before.2)
}

#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "a channel is clamped"
)]
pub fn mixed(from: Color, to: Color, share: f32) -> Color {
    let of = |a: u8, b: u8| {
        (f32::from(b) - f32::from(a))
            .mul_add(share, f32::from(a))
            .round()
            .clamp(0.0, 255.0) as u8
    };
    [of(from[0], to[0]), of(from[1], to[1]), of(from[2], to[2])]
}

/// Lighter for a positive share, darker for a negative one.
pub fn shade(color: Color, share: f32) -> Color {
    if share >= 0.0 {
        mixed(color, [255; 3], share)
    } else {
        mixed(color, [0; 3], -share)
    }
}

/// A colour by its hue in degrees, saturation and lightness.
#[allow(clippy::many_single_char_names)]
pub fn hsl(hue: f32, saturation: f32, lightness: f32) -> Color {
    let a = saturation * lightness.min(1.0 - lightness);
    let channel = |n: f32| {
        let k = (n + hue / 30.0).rem_euclid(12.0);
        a.mul_add(-(k - 3.0).min(9.0 - k).clamp(-1.0, 1.0), lightness)
    };
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "a channel is clamped"
    )]
    let byte = |value: f32| (value * 255.0).round().clamp(0.0, 255.0) as u8;
    [byte(channel(0.0)), byte(channel(8.0)), byte(channel(4.0))]
}

/// Black or white, whichever can be read on it.
pub fn readable_on(color: Color) -> Color {
    let [r, g, b] = color.map(f32::from);
    if 0.299f32.mul_add(r, 0.587f32.mul_add(g, 0.114 * b)) > 150.0 {
        [24, 28, 36]
    } else {
        [255; 3]
    }
}

/// The outline of a shape.
#[derive(Debug, Clone, Default)]
pub struct Path(Vec<Command>);

impl Path {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn go(mut self, x: f32, y: f32) -> Self {
        self.0.move_to(Vector::new(x, y));
        self
    }

    pub fn line(mut self, x: f32, y: f32) -> Self {
        self.0.line_to(Vector::new(x, y));
        self
    }

    pub fn curve(mut self, one: (f32, f32), two: (f32, f32), to: (f32, f32)) -> Self {
        self.0.curve_to(
            Vector::new(one.0, one.1),
            Vector::new(two.0, two.1),
            Vector::new(to.0, to.1),
        );
        self
    }

    pub fn bend(mut self, by: (f32, f32), to: (f32, f32)) -> Self {
        self.0
            .quad_to(Vector::new(by.0, by.1), Vector::new(to.0, to.1));
        self
    }

    pub fn close(mut self) -> Self {
        self.0.close();
        self
    }

    pub fn through(points: &[(f32, f32)]) -> Self {
        let mut path = Self::new();
        for (at, (x, y)) in points.iter().enumerate() {
            path = if at == 0 {
                path.go(*x, *y)
            } else {
                path.line(*x, *y)
            };
        }
        path
    }

    /// Through the points without corners.
    pub fn smooth(points: &[(f32, f32)]) -> Self {
        let mut path = Self::new();
        let mut before: Option<(f32, f32)> = None;
        for (x, y) in points {
            path = match before {
                None => path.go(*x, *y),
                Some((from_x, from_y)) => {
                    let half = (from_x + x) / 2.0;
                    path.curve((half, from_y), (half, *y), (*x, *y))
                }
            };
            before = Some((*x, *y));
        }
        path
    }

    pub fn rect(x: f32, y: f32, width: f32, height: f32) -> Self {
        Self::through(&[
            (x, y),
            (x + width, y),
            (x + width, y + height),
            (x, y + height),
        ])
        .close()
    }

    pub fn round(x: f32, y: f32, width: f32, height: f32, radius: f32) -> Self {
        let r = radius.min(width / 2.0).min(height / 2.0).max(0.0);
        let k = r * 0.447_7;
        let (right, bottom) = (x + width, y + height);
        Self::new()
            .go(x + r, y)
            .line(right - r, y)
            .curve((right - k, y), (right, y + k), (right, y + r))
            .line(right, bottom - r)
            .curve(
                (right, bottom - k),
                (right - k, bottom),
                (right - r, bottom),
            )
            .line(x + r, bottom)
            .curve((x + k, bottom), (x, bottom - k), (x, bottom - r))
            .line(x, y + r)
            .curve((x, y + k), (x + k, y), (x + r, y))
            .close()
    }

    pub fn ellipse(x: f32, y: f32, across: f32, down: f32) -> Self {
        let (kx, ky) = (across * 0.552_3, down * 0.552_3);
        Self::new()
            .go(x + across, y)
            .curve((x + across, y + ky), (x + kx, y + down), (x, y + down))
            .curve((x - kx, y + down), (x - across, y + ky), (x - across, y))
            .curve((x - across, y - ky), (x - kx, y - down), (x, y - down))
            .curve((x + kx, y - down), (x + across, y - ky), (x + across, y))
            .close()
    }

    pub fn circle(x: f32, y: f32, radius: f32) -> Self {
        Self::ellipse(x, y, radius, radius)
    }

    /// A slice of a ring, with angles in turns from twelve o'clock.
    pub fn slice(x: f32, y: f32, inner: f32, outer: f32, from: f32, to: f32) -> Self {
        let steps = ((to - from) * 90.0).ceil().max(2.0) as u16;
        let mut points = Vec::new();
        let mut arc = |radius: f32, back: bool| {
            for step in 0..=steps {
                let step = if back { steps - step } else { step };
                let share = f32::from(step) / f32::from(steps);
                let angle = (to - from).mul_add(share, from) * std::f32::consts::TAU;
                points.push((
                    angle.sin().mul_add(radius, x),
                    angle.cos().mul_add(-radius, y),
                ));
            }
        };
        arc(outer, false);
        if inner > 0.0 {
            arc(inner, true);
        } else {
            points.push((x, y));
        }
        Self::through(&points).close()
    }

    fn svg(&self) -> String {
        let mut d = String::new();
        let p = |v: &Point| format!("{:.1} {:.1}", v.x, v.y);
        for command in &self.0 {
            let _ = match command {
                Command::MoveTo(to) => write!(d, "M{}", p(to)),
                Command::LineTo(to) => write!(d, "L{}", p(to)),
                Command::QuadTo(by, to) => write!(d, "Q{} {}", p(by), p(to)),
                Command::CurveTo(one, two, to) => write!(d, "C{} {} {}", p(one), p(two), p(to)),
                Command::Close => write!(d, "Z"),
            };
        }
        d
    }
}

/// Which end of a text is where it is put.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Anchor {
    Start,
    Middle,
    End,
}

#[derive(Debug, Clone)]
enum Shape {
    Fill(Path, Paint),
    Stroke(Path, Paint, f32),
    /// The text, where its line begins, its size, and how it is turned.
    Text(String, (f32, f32), f32, Color, Anchor, bool),
}

/// A drawing of a size.
#[derive(Debug, Clone)]
pub struct Canvas {
    pub width: f32,
    pub height: f32,
    shapes: Vec<Shape>,
}

#[allow(clippy::cast_precision_loss, reason = "the size of a picture")]
impl Canvas {
    pub fn new(width: u32, height: u32) -> Self {
        Self {
            width: width as f32,
            height: height as f32,
            shapes: Vec::new(),
        }
    }

    pub fn fill(&mut self, path: Path, paint: impl Into<Paint>) {
        self.shapes.push(Shape::Fill(path, paint.into()));
    }

    /// Put another drawing on this one, with its corner there.
    pub fn place(&mut self, drawing: Self, x: f32, y: f32) {
        let moved = Transform::translation(x, y);
        let shifted = |paint: Paint| match paint {
            Paint::Flat(..) => paint,
            Paint::Linear(from, to, stops) => {
                Paint::Linear((from.0 + x, from.1 + y), (to.0 + x, to.1 + y), stops)
            }
            Paint::Radial(middle, radius, stops) => {
                Paint::Radial((middle.0 + x, middle.1 + y), radius, stops)
            }
        };
        let there = |path: Path| {
            Path(
                path.0
                    .iter()
                    .map(|command| command.transform(&moved))
                    .collect(),
            )
        };
        self.shapes
            .extend(drawing.shapes.into_iter().map(|shape| match shape {
                Shape::Fill(path, paint) => Shape::Fill(there(path), shifted(paint)),
                Shape::Stroke(path, paint, width) => {
                    Shape::Stroke(there(path), shifted(paint), width)
                }
                Shape::Text(text, at, size, color, anchor, bold) => {
                    Shape::Text(text, (at.0 + x, at.1 + y), size, color, anchor, bold)
                }
            }));
    }

    pub fn background(&mut self, paint: impl Into<Paint>) {
        self.fill(Path::rect(0.0, 0.0, self.width, self.height), paint);
    }

    pub fn stroke(&mut self, path: Path, width: f32, paint: impl Into<Paint>) {
        self.shapes.push(Shape::Stroke(path, paint.into(), width));
    }

    /// Write `text` with its baseline at `y`. `size` is the height of the em.
    pub fn text(&mut self, text: &str, x: f32, y: f32, size: f32, color: Color, anchor: Anchor) {
        self.shapes.push(Shape::Text(
            text.to_string(),
            (x, y),
            size,
            color,
            anchor,
            false,
        ));
    }

    pub fn bold(&mut self, text: &str, x: f32, y: f32, size: f32, color: Color, anchor: Anchor) {
        self.shapes.push(Shape::Text(
            text.to_string(),
            (x, y),
            size,
            color,
            anchor,
            true,
        ));
    }

    /// `text` in lines that fit, and how far down they go.
    pub fn paragraph(
        &mut self,
        text: &str,
        (x, y): (f32, f32),
        width: f32,
        size: f32,
        color: Color,
        most: usize,
    ) -> f32 {
        let mut lines: Vec<String> = Vec::new();
        let mut line = String::new();
        for word in text.split_whitespace() {
            let longer = if line.is_empty() {
                word.to_string()
            } else {
                format!("{line} {word}")
            };
            if text_width(&longer, size) > width && !line.is_empty() {
                lines.push(std::mem::replace(&mut line, word.to_string()));
            } else {
                line = longer;
            }
        }
        lines.push(line);
        let is_cut = lines.len() > most;
        lines.truncate(most);
        if is_cut && let Some(last) = lines.last_mut() {
            last.push('…');
        }
        let mut at = y;
        for line in &lines {
            self.text(line, x, at, size, color, Anchor::Start);
            at += size * 1.45;
        }
        at
    }

    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "the size of a picture"
    )]
    pub fn pixels(&self) -> RgbaImage {
        let mut image = RgbaImage::from_pixel(
            self.width as u32,
            self.height as u32,
            Rgba([255, 255, 255, 255]),
        );
        self.draw_on(&mut image);
        image
    }

    /// Draw it over what is there already.
    pub fn draw_on(&self, image: &mut RgbaImage) {
        let font = Font::embedded();
        for shape in &self.shapes {
            match shape {
                Shape::Fill(path, paint) => lay(image, path, paint, None),
                Shape::Stroke(path, paint, width) => lay(image, path, paint, Some(*width)),
                Shape::Text(text, (x, y), size, color, anchor, bold) => {
                    let Some(font) = &font else { continue };
                    let width = font.width_of(text, *size);
                    let x = match anchor {
                        Anchor::Start => *x,
                        Anchor::Middle => x - width / 2.0,
                        Anchor::End => x - width,
                    };
                    font.write(image, *color, (x, *y), *size, text, *bold);
                }
            }
        }
    }

    pub fn svg(&self) -> String {
        let mut out = format!(
            "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{0:.0}\" height=\"{1:.0}\" viewBox=\"0 0 {0:.0} {1:.0}\">\n",
            self.width, self.height
        );
        let mut defs = String::new();
        let mut body = String::new();
        let mut known = 0;
        let mut painted = |paint: &Paint, name: &str| -> String {
            match paint {
                Paint::Flat(color, alpha) => {
                    let mut text = format!("{name}=\"{}\"", hex(*color));
                    if *alpha < 1.0 {
                        let _ = write!(text, " {name}-opacity=\"{alpha:.2}\"");
                    }
                    text
                }
                Paint::Linear(from, to, stops) => {
                    known += 1;
                    let _ = write!(
                        defs,
                        "<linearGradient id=\"g{known}\" gradientUnits=\"userSpaceOnUse\" x1=\"{:.1}\" y1=\"{:.1}\" x2=\"{:.1}\" y2=\"{:.1}\">{}</linearGradient>",
                        from.0,
                        from.1,
                        to.0,
                        to.1,
                        svg_stops(stops)
                    );
                    format!("{name}=\"url(#g{known})\"")
                }
                Paint::Radial(middle, radius, stops) => {
                    known += 1;
                    let _ = write!(
                        defs,
                        "<radialGradient id=\"g{known}\" gradientUnits=\"userSpaceOnUse\" cx=\"{:.1}\" cy=\"{:.1}\" r=\"{radius:.1}\">{}</radialGradient>",
                        middle.0,
                        middle.1,
                        svg_stops(stops)
                    );
                    format!("{name}=\"url(#g{known})\"")
                }
            }
        };
        for shape in &self.shapes {
            let _ = match shape {
                Shape::Fill(path, paint) => {
                    writeln!(
                        body,
                        "<path d=\"{}\" {}/>",
                        path.svg(),
                        painted(paint, "fill")
                    )
                }
                Shape::Stroke(path, paint, width) => writeln!(
                    body,
                    "<path d=\"{}\" fill=\"none\" stroke-width=\"{width:.1}\" stroke-linecap=\"round\" stroke-linejoin=\"round\" {}/>",
                    path.svg(),
                    painted(paint, "stroke")
                ),
                Shape::Text(text, (x, y), size, color, anchor, bold) => writeln!(
                    body,
                    "<text x=\"{x:.1}\" y=\"{y:.1}\" font-family=\"Noto Sans, Helvetica, Arial, sans-serif\" font-size=\"{size:.1}\" fill=\"{}\"{}{}>{}</text>",
                    hex(*color),
                    match anchor {
                        Anchor::Start => "",
                        Anchor::Middle => " text-anchor=\"middle\"",
                        Anchor::End => " text-anchor=\"end\"",
                    },
                    if *bold { " font-weight=\"700\"" } else { "" },
                    escaped(text)
                ),
            };
        }
        if !defs.is_empty() {
            let _ = writeln!(out, "<defs>{defs}</defs>");
        }
        out.push_str(&body);
        out.push_str("</svg>\n");
        out
    }
}

pub fn text_width(text: &str, size: f32) -> f32 {
    Font::embedded().map_or(0.0, |font| font.width_of(text, size))
}

fn hex(color: Color) -> String {
    format!("#{:02x}{:02x}{:02x}", color[0], color[1], color[2])
}

fn svg_stops(stops: &[(f32, Color, f32)]) -> String {
    use std::fmt::Write as _;

    let mut all = String::new();
    for (at, color, alpha) in stops {
        let _ = write!(
            all,
            "<stop offset=\"{at:.3}\" stop-color=\"{}\"",
            hex(*color)
        );
        if *alpha < 1.0 {
            let _ = write!(all, " stop-opacity=\"{alpha:.2}\"");
        }
        all.push_str("/>");
    }
    all
}

pub fn escaped(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// Fill a path, or draw along it.
fn lay(image: &mut RgbaImage, path: &Path, paint: &Paint, width: Option<f32>) {
    let mut mask = Mask::new(&path.0);
    let mut stroke;
    if let Some(width) = width {
        stroke = Stroke::new(width);
        stroke.cap(Cap::Round).join(Join::Round);
        mask.style(Style::Stroke(stroke));
    }
    mask.transform(Some(Transform::IDENTITY));
    let (coverage, placement) = mask.render();
    cover(image, &coverage, placement, paint);
}

/// Mix a paint into the pixels that something covers, by how much it does.
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss,
    clippy::cast_possible_wrap,
    reason = "the size of a picture"
)]
fn cover(image: &mut RgbaImage, coverage: &[u8], placement: Placement, paint: &Paint) {
    let width = placement.width as usize;
    if width == 0 {
        return;
    }
    let (across, down) = (image.width() as i32, image.height() as i32);
    for (row, line) in coverage.chunks(width).enumerate() {
        let y = placement.top + row as i32;
        if y < 0 || y >= down {
            continue;
        }
        for (column, covered) in line.iter().enumerate() {
            let x = placement.left + column as i32;
            if *covered == 0 || x < 0 || x >= across {
                continue;
            }
            let (color, opacity) = paint.at(x as f32 + 0.5, y as f32 + 0.5);
            let share = f32::from(*covered) / 255.0 * opacity;
            let pixel = image.get_pixel_mut(x as u32, y as u32);
            let [red, green, blue, _] = pixel.0;
            let [red, green, blue] = mixed([red, green, blue], color, share);
            *pixel = Rgba([red, green, blue, 255]);
        }
    }
}
