//! Text on generated images, in the font compiled into the crate.

use image::{Rgba, RgbaImage};
use swash::scale::{Render, ScaleContext, Source};
use swash::zeno::{Format, Placement};
use swash::{FontRef, Metrics};

static NOTO_SANS: &[u8] = include_bytes!("../../assets/NotoSans-Regular.ttf");

pub(super) struct Font(FontRef<'static>);

impl Font {
    pub fn embedded() -> Option<Self> {
        FontRef::from_index(NOTO_SANS, 0).map(Self)
    }

    /// `size` is the height of a line, so the em is a little smaller.
    fn em(&self, size: f32) -> f32 {
        let Metrics {
            ascent,
            descent,
            units_per_em,
            ..
        } = self.0.metrics(&[]);
        size * f32::from(units_per_em) / (ascent + descent)
    }

    /// Width of `text` on one line.
    pub fn width(&self, text: &str, size: f32) -> f32 {
        let glyphs = self.0.glyph_metrics(&[]).scale(self.em(size));
        let charmap = self.0.charmap();
        text.chars()
            .map(|c| glyphs.advance_width(charmap.map(c)))
            .sum()
    }

    /// Draw `text` with the upper left corner of its line at `x`, `y`. What
    /// does not fit the image is cut off.
    pub fn draw(
        &self,
        image: &mut RgbaImage,
        color: Rgba<u8>,
        x: i32,
        y: i32,
        size: f32,
        text: &str,
    ) {
        let em = self.em(size);
        let baseline = y as f32 + self.0.metrics(&[]).scale(em).ascent;
        let glyphs = self.0.glyph_metrics(&[]).scale(em);
        let charmap = self.0.charmap();
        let mut context = ScaleContext::new();
        let mut scaler = context.builder(self.0).size(em).build();
        let mut pen = x as f32;
        for character in text.chars() {
            let glyph = charmap.map(character);
            let drawn = Render::new(&[Source::Outline])
                .format(Format::Alpha)
                .render(&mut scaler, glyph);
            if let Some(drawn) = drawn {
                blend(image, color, &drawn.data, drawn.placement, (pen, baseline));
            }
            pen += glyphs.advance_width(glyph);
        }
    }
}

/// Text by the size of its em and where its baseline is, as drawings have it.
impl Font {
    pub fn width_of(&self, text: &str, em: f32) -> f32 {
        let glyphs = self.0.glyph_metrics(&[]).scale(em);
        let charmap = self.0.charmap();
        text.chars()
            .map(|c| glyphs.advance_width(charmap.map(c)))
            .sum()
    }

    pub fn write(
        &self,
        image: &mut RgbaImage,
        color: [u8; 3],
        (x, baseline): (f32, f32),
        em: f32,
        text: &str,
        bold: bool,
    ) {
        let glyphs = self.0.glyph_metrics(&[]).scale(em);
        let charmap = self.0.charmap();
        let mut context = ScaleContext::new();
        let mut scaler = context.builder(self.0).size(em).build();
        let mut pen = x;
        let [r, g, b] = color;
        for character in text.chars() {
            let glyph = charmap.map(character);
            let drawn = Render::new(&[Source::Outline])
                .format(Format::Alpha)
                .embolden(if bold { em * 0.035 } else { 0.0 })
                .render(&mut scaler, glyph);
            if let Some(drawn) = drawn {
                blend(
                    image,
                    Rgba([r, g, b, 255]),
                    &drawn.data,
                    drawn.placement,
                    (pen, baseline),
                );
            }
            pen += glyphs.advance_width(glyph);
        }
    }
}

/// What a document needs that has the font in it.
impl Font {
    pub fn glyph(&self, c: char) -> u16 {
        self.0.charmap().map(c)
    }

    /// How wide a glyph is, in thousandths of the em.
    #[allow(clippy::cast_possible_truncation, reason = "a width is a small number")]
    pub fn advance(&self, glyph: u16) -> i64 {
        self.0
            .glyph_metrics(&[])
            .scale(1000.0)
            .advance_width(glyph)
            .round() as i64
    }

    #[allow(
        clippy::cast_possible_truncation,
        reason = "a height is a small number"
    )]
    pub fn heights(&self) -> (i64, i64) {
        let metrics = self.0.metrics(&[]).scale(1000.0);
        (
            metrics.ascent.round() as i64,
            -metrics.descent.abs().round() as i64,
        )
    }

    /// The font with the outlines of these glyphs only, under the numbers they
    /// have. The whole one is two megabytes, and a page uses forty of them.
    pub fn subset(glyphs: impl Iterator<Item = u16>) -> Option<Vec<u8>> {
        let data = NOTO_SANS;
        let short = |at: usize| Some(u16::from_be_bytes(data.get(at..at + 2)?.try_into().ok()?));
        let long =
            |at: usize| Some(u32::from_be_bytes(data.get(at..at + 4)?.try_into().ok()?) as usize);
        let count = usize::from(short(4)?);
        let table = |name: &[u8]| {
            (0..count).find_map(|at| {
                let entry = 12 + at * 16;
                (data.get(entry..entry + 4)? == name).then_some(())?;
                data.get(long(entry + 8)?..long(entry + 8)? + long(entry + 12)?)
            })
        };
        let (head, loca, glyf) = (table(b"head")?, table(b"loca")?, table(b"glyf")?);
        let is_long = head.get(51) == Some(&1);
        let place = |glyph: usize| -> Option<usize> {
            if is_long {
                Some(
                    u32::from_be_bytes(loca.get(glyph * 4..glyph * 4 + 4)?.try_into().ok()?)
                        as usize,
                )
            } else {
                Some(
                    usize::from(u16::from_be_bytes(
                        loca.get(glyph * 2..glyph * 2 + 2)?.try_into().ok()?,
                    )) * 2,
                )
            }
        };
        let outline =
            |glyph: u16| glyf.get(place(usize::from(glyph))?..place(usize::from(glyph) + 1)?);

        // An accented letter is made of the letter and the accent.
        let mut wanted = std::collections::BTreeSet::from([0]);
        let mut pending: Vec<u16> = glyphs.collect();
        while let Some(glyph) = pending.pop() {
            if !wanted.insert(glyph) {
                continue;
            }
            let held = outline(glyph).unwrap_or_default();
            if held.first().is_none_or(|sign| sign & 0x80 == 0) {
                continue;
            }
            let mut at = 10;
            while let (Some(flags), Some(part)) = (held.get(at..at + 2), held.get(at + 2..at + 4)) {
                let flags = u16::from_be_bytes([*flags.first()?, *flags.get(1)?]);
                pending.push(u16::from_be_bytes([*part.first()?, *part.get(1)?]));
                at += 4 + if flags & 1 == 0 { 2 } else { 4 };
                at += if flags & 0x80 != 0 {
                    8
                } else if flags & 0x40 != 0 {
                    4
                } else if flags & 8 != 0 {
                    2
                } else {
                    0
                };
                if flags & 0x20 == 0 {
                    break;
                }
            }
        }

        let total = loca.len() / if is_long { 4 } else { 2 };
        let (mut outlines, mut places) = (Vec::new(), Vec::new());
        for glyph in 0..total {
            places.extend(u32::try_from(outlines.len()).ok()?.to_be_bytes());
            let glyph = u16::try_from(glyph).unwrap_or(u16::MAX);
            if wanted.contains(&glyph) {
                outlines.extend_from_slice(outline(glyph).unwrap_or_default());
                while !outlines.len().is_multiple_of(4) {
                    outlines.push(0);
                }
            }
        }
        let mut head = head.to_vec();
        *head.get_mut(51)? = 1;
        head.get_mut(8..12)?.fill(0);

        let mut tables: Vec<(&[u8; 4], Vec<u8>)> =
            vec![(b"glyf", outlines), (b"head", head), (b"loca", places)];
        for name in [b"cvt ", b"fpgm", b"hhea", b"hmtx", b"maxp", b"prep"] {
            tables.extend(table(name).map(|held| (name, held.to_vec())));
        }
        tables.sort_by_key(|(name, _)| **name);
        let held = u16::try_from(tables.len()).ok()?;
        let power = held.ilog2();
        let mut out = vec![0, 1, 0, 0];
        for number in [
            held,
            16 << power,
            u16::try_from(power).ok()?,
            held * 16 - (16 << power),
        ] {
            out.extend(number.to_be_bytes());
        }
        let mut at = 12 + tables.len() * 16;
        for (name, held) in &tables {
            let sum = held.chunks(4).fold(0_u32, |sum, part| {
                let mut word = [0; 4];
                word.iter_mut().zip(part).for_each(|(to, from)| *to = *from);
                sum.wrapping_add(u32::from_be_bytes(word))
            });
            out.extend_from_slice(*name);
            for number in [
                sum,
                u32::try_from(at).ok()?,
                u32::try_from(held.len()).ok()?,
            ] {
                out.extend(number.to_be_bytes());
            }
            at += held.len().next_multiple_of(4);
        }
        for (_, held) in tables {
            out.extend(held);
            while !out.len().is_multiple_of(4) {
                out.push(0);
            }
        }
        Some(out)
    }
}

/// Mix `color` into the pixels a glyph covers, by how much it covers them.
#[allow(clippy::cast_possible_truncation)] // image coordinates
fn blend(
    image: &mut RgbaImage,
    color: Rgba<u8>,
    coverage: &[u8],
    placement: Placement,
    (pen, baseline): (f32, f32),
) {
    let left = pen.round() as i32 + placement.left;
    let top = baseline.round() as i32 - placement.top;
    let width = placement.width.max(1) as usize;
    for (row, line) in (0i32..).zip(coverage.chunks(width)) {
        for (column, covered) in (0i32..).zip(line) {
            let (Ok(px), Ok(py)) = (u32::try_from(left + column), u32::try_from(top + row)) else {
                continue;
            };
            let Some(pixel) = image.get_pixel_mut_checked(px, py) else {
                continue;
            };
            let covered = u32::from(*covered);
            for (old, new) in pixel.0.iter_mut().zip(color.0) {
                let mixed = u32::from(new) * covered + u32::from(*old) * (255 - covered);
                *old = u8::try_from((mixed + 127) / 255).unwrap_or(u8::MAX);
            }
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    const WHITE: Rgba<u8> = Rgba([255, 255, 255, 255]);
    const BLACK: Rgba<u8> = Rgba([0, 0, 0, 255]);

    /// The smallest rectangle that holds everything drawn.
    fn inked(image: &RgbaImage) -> Option<(u32, u32, u32, u32)> {
        let marks = || image.enumerate_pixels().filter(|(_, _, p)| p.0[0] < 128);
        Some((
            marks().map(|(x, ..)| x).min()?,
            marks().map(|(_, y, _)| y).min()?,
            marks().map(|(x, ..)| x).max()?,
            marks().map(|(_, y, _)| y).max()?,
        ))
    }

    #[test]
    fn text_is_drawn_where_it_was_asked_for() {
        let font = Font::embedded().unwrap();
        let mut image = RgbaImage::from_pixel(300, 100, WHITE);
        font.draw(&mut image, BLACK, 40, 30, 32.0, "Hxgj");
        let (left, top, right, bottom) = inked(&image).unwrap();
        let end = 40.0 + font.width("Hxgj", 32.0);
        assert!((40..46).contains(&left), "{left}");
        assert!(
            (right as f32) < end && right as f32 > end - 8.0,
            "{right} {end}"
        );
        assert!(top >= 30 && bottom <= 62, "{top} {bottom}");
    }

    #[test]
    fn text_outside_the_image_is_cut_off() {
        let font = Font::embedded().unwrap();
        let mut image = RgbaImage::from_pixel(20, 10, WHITE);
        font.draw(&mut image, BLACK, -15, -10, 40.0, "Wide \u{1f600} text");
        font.draw(&mut image, BLACK, 500, 500, 12.0, "gone");
        assert!(inked(&image).is_some());
    }
}
