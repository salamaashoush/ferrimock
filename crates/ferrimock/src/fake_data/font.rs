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
