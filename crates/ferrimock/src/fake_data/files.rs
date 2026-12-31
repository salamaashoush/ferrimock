//! File generation (PDF, PNG, JPEG)

use super::pictures;
use super::rng::rng;
use image::Rgba;
use rand::RngExt;
use rand::seq::IndexedRandom;

use super::font::Font;

/// The PDF document model lives in [`super::document`]; these aliases keep the
/// paths callers already import.
pub use super::document::{Extras as PdfExtras, PdfPreset, PdfSpec, fake_pdf_document};

/// Generate a fake PDF document with optional text content and page count
/// Returns base64-encoded PDF data
///
/// Long lines wrap to the text column rather than running off the page.
#[must_use]
pub fn fake_pdf(text: Option<&str>, pages: Option<u32>) -> String {
    fake_pdf_document(&PdfSpec {
        pages: pages.unwrap_or(1).max(1),
        text: text.map(ToString::to_string),
        ..PdfSpec::default()
    })
    .base64
}

pub(crate) fn solid_pixels(
    width: Option<u32>,
    height: Option<u32>,
    color: Option<&str>,
) -> image::RgbImage {
    let rgb = parse_color_or_random(color);
    image::RgbImage::from_pixel(width.unwrap_or(800), height.unwrap_or(600), image::Rgb(rgb))
}

/// Generate a fake PNG image with specified dimensions and optional color
/// Returns base64-encoded PNG data
///
/// # Panics
/// Panics if image encoding fails or if dimensions are invalid
pub fn fake_png(width: Option<u32>, height: Option<u32>, color: Option<&str>) -> String {
    let img = solid_pixels(width, height, color);

    // Encode to PNG and then base64
    let mut png_bytes = Vec::new();
    if img
        .write_to(
            &mut std::io::Cursor::new(&mut png_bytes),
            image::ImageFormat::Png,
        )
        .is_err()
    {
        return String::new();
    }

    base64::Engine::encode(&base64::engine::general_purpose::STANDARD, &png_bytes)
}

/// Generate a fake JPEG image with specified dimensions and optional color
/// Returns base64-encoded JPEG data
///
/// # Panics
/// Panics if image encoding fails or if dimensions are invalid
pub fn fake_jpeg(
    width: Option<u32>,
    height: Option<u32>,
    color: Option<&str>,
    quality: Option<u8>,
) -> String {
    let q = quality.unwrap_or(85);
    let img = solid_pixels(width, height, color);
    let (w, h) = img.dimensions();

    // Encode to JPEG with quality setting
    let mut jpeg_bytes = Vec::new();
    let mut encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg_bytes, q);
    if encoder
        .encode(img.as_raw(), w, h, image::ExtendedColorType::Rgb8)
        .is_err()
    {
        return String::new();
    }

    base64::Engine::encode(&base64::engine::general_purpose::STANDARD, &jpeg_bytes)
}

/// Generate a fake PDF as a data URI
pub fn fake_pdf_data_uri(text: Option<&str>, pages: Option<u32>) -> String {
    let base64_data = fake_pdf(text, pages);
    format!("data:application/pdf;base64,{base64_data}")
}

/// Generate a fake PNG as a data URI
pub fn fake_png_data_uri(width: Option<u32>, height: Option<u32>, color: Option<&str>) -> String {
    let base64_data = fake_png(width, height, color);
    format!("data:image/png;base64,{base64_data}")
}

/// Generate a fake JPEG as a data URI
pub fn fake_jpeg_data_uri(
    width: Option<u32>,
    height: Option<u32>,
    color: Option<&str>,
    quality: Option<u8>,
) -> String {
    let base64_data = fake_jpeg(width, height, color, quality);
    format!("data:image/jpeg;base64,{base64_data}")
}

/// Convert a base64-encoded PNG to base64-encoded JPEG
///
/// Takes a PNG image (as base64 string) and converts it to JPEG format.
/// Useful for converting any PNG-generating function output to JPEG.
///
/// # Arguments
/// * `png_base64` - Base64-encoded PNG image data
/// * `quality` - JPEG quality (1-100), defaults to 85
///
/// # Returns
/// Base64-encoded JPEG image data, or the original PNG if conversion fails
pub fn png_to_jpeg(png_base64: &str, quality: Option<u8>) -> String {
    let q = quality.unwrap_or(85).clamp(1, 100);

    // Decode base64 PNG
    let Ok(png_bytes) =
        base64::Engine::decode(&base64::engine::general_purpose::STANDARD, png_base64)
    else {
        return png_base64.to_string();
    };

    // Load image from PNG bytes
    let decoded = image::codecs::png::PngDecoder::new(std::io::Cursor::new(&png_bytes))
        .and_then(image::DynamicImage::from_decoder);
    let Ok(img) = decoded else {
        return png_base64.to_string();
    };

    // Encode to JPEG
    let mut jpeg_bytes = Vec::new();
    let mut encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg_bytes, q);
    if encoder.encode_image(&img).is_err() {
        return png_base64.to_string();
    }

    base64::Engine::encode(&base64::engine::general_purpose::STANDARD, &jpeg_bytes)
}

/// Generate a PNG image with text overlay
///
/// # Panics
/// Panics if image encoding fails or if dimensions are invalid
pub fn fake_image_with_text(
    text: Option<&str>,
    width: Option<u32>,
    height: Option<u32>,
    bg_color: Option<&str>,
    text_color: Option<&str>,
    font_size: Option<f32>,
) -> String {
    encode_png(&text_pixels(
        text, width, height, bg_color, text_color, font_size,
    ))
}

pub(crate) fn text_pixels(
    text: Option<&str>,
    width: Option<u32>,
    height: Option<u32>,
    bg_color: Option<&str>,
    text_color: Option<&str>,
    font_size: Option<f32>,
) -> image::RgbaImage {
    use image::ImageBuffer;

    let width = width.unwrap_or(400);
    let height = height.unwrap_or(300);
    let text = text.unwrap_or("Sample Image");
    let bg_color = parse_color(bg_color.unwrap_or("#CCCCCC"));
    let text_color = parse_color(text_color.unwrap_or("#333333"));
    let font_size = font_size.unwrap_or(24.0);

    // Create image with background color
    let mut img = ImageBuffer::from_pixel(width, height, bg_color);

    let Some(font) = Font::embedded() else {
        return img;
    };

    // Calculate text position (centered)
    let text_width = font.width(text, font_size);
    let x = ((width as f32 - text_width) / 2.0).max(10.0) as i32;
    let y = ((height as f32 - font_size) / 2.0).max(10.0) as i32;

    // Draw text
    font.draw(&mut img, text_color, x, y, font_size, text);

    img
}

/// Generate a PNG image with a gradient pattern
///
/// # Panics
/// Panics if image encoding fails or if dimensions are invalid
pub fn fake_image_gradient(
    width: Option<u32>,
    height: Option<u32>,
    start_color: Option<&str>,
    end_color: Option<&str>,
    direction: Option<&str>,
) -> String {
    encode_png(&gradient_pixels(
        width,
        height,
        start_color,
        end_color,
        direction,
    ))
}

pub(crate) fn gradient_pixels(
    width: Option<u32>,
    height: Option<u32>,
    start_color: Option<&str>,
    end_color: Option<&str>,
    direction: Option<&str>,
) -> image::RgbaImage {
    use image::ImageBuffer;

    let width = width.unwrap_or(400);
    let height = height.unwrap_or(300);
    let start = parse_color(start_color.unwrap_or("#FF0000"));
    let end = parse_color(end_color.unwrap_or("#0000FF"));
    let direction = direction.unwrap_or("horizontal");

    // Helper to interpolate between two u8 colors
    let interpolate = |start: u8, end: u8, factor: f32| -> u8 {
        let start_f = f32::from(start);
        let end_f = f32::from(end);
        let result = (end_f - start_f).mul_add(factor, start_f).round();
        // Safe: clamped to [0.0, 255.0], so sign is always positive and value fits in u8
        #[allow(clippy::cast_sign_loss, clippy::cast_possible_truncation)]
        {
            result.clamp(0.0, 255.0) as u8
        }
    };

    ImageBuffer::from_fn(width, height, |x, y| {
        let factor = match direction {
            "vertical" => y as f32 / height as f32,
            "diagonal" => ((x + y) as f32) / ((width + height) as f32),
            _ => x as f32 / width as f32,
        };

        Rgba([
            interpolate(start[0], end[0], factor),
            interpolate(start[1], end[1], factor),
            interpolate(start[2], end[2], factor),
            255,
        ])
    })
}

/// Generate an image with a checkerboard pattern
///
/// # Panics
/// Panics if image encoding fails or if dimensions are invalid
pub fn fake_image_checkerboard(
    width: Option<u32>,
    height: Option<u32>,
    color1: Option<&str>,
    color2: Option<&str>,
    square_size: Option<u32>,
) -> String {
    encode_png(&checkerboard_pixels(
        width,
        height,
        color1,
        color2,
        square_size,
    ))
}

pub(crate) fn checkerboard_pixels(
    width: Option<u32>,
    height: Option<u32>,
    color1: Option<&str>,
    color2: Option<&str>,
    square_size: Option<u32>,
) -> image::RgbaImage {
    use image::ImageBuffer;

    let width = width.unwrap_or(400);
    let height = height.unwrap_or(300);
    let color1 = parse_color(color1.unwrap_or("#000000"));
    let color2 = parse_color(color2.unwrap_or("#FFFFFF"));
    let square_size = square_size.unwrap_or(20);

    ImageBuffer::from_fn(width, height, |x, y| {
        let checker_x = (x / square_size) % 2;
        let checker_y = (y / square_size) % 2;
        if (checker_x + checker_y).is_multiple_of(2) {
            color1
        } else {
            color2
        }
    })
}

/// Generate an image with random noise pattern
///
/// # Panics
/// Panics if image encoding fails or if dimensions are invalid
pub fn fake_image_noise(width: Option<u32>, height: Option<u32>, colored: Option<bool>) -> String {
    encode_png(&noise_pixels(width, height, colored))
}

pub(crate) fn noise_pixels(
    width: Option<u32>,
    height: Option<u32>,
    colored: Option<bool>,
) -> image::RgbaImage {
    use image::ImageBuffer;

    let width = width.unwrap_or(400);
    let height = height.unwrap_or(300);
    let colored = colored.unwrap_or(false);
    let mut rng = rng();

    ImageBuffer::from_fn(width, height, |_x, _y| {
        use rand::RngExt;
        if colored {
            Rgba([
                rng.random::<u8>(),
                rng.random::<u8>(),
                rng.random::<u8>(),
                255,
            ])
        } else {
            let gray = rng.random::<u8>();
            Rgba([gray, gray, gray, 255])
        }
    })
}

/// Generate an image with striped pattern
///
/// # Panics
/// Panics if image encoding fails or if dimensions are invalid
pub fn fake_image_stripes(
    width: Option<u32>,
    height: Option<u32>,
    color1: Option<&str>,
    color2: Option<&str>,
    stripe_width: Option<u32>,
    direction: Option<&str>,
) -> String {
    encode_png(&stripes_pixels(
        width,
        height,
        color1,
        color2,
        stripe_width,
        direction,
    ))
}

pub(crate) fn stripes_pixels(
    width: Option<u32>,
    height: Option<u32>,
    color1: Option<&str>,
    color2: Option<&str>,
    stripe_width: Option<u32>,
    direction: Option<&str>,
) -> image::RgbaImage {
    use image::ImageBuffer;

    let width = width.unwrap_or(400);
    let height = height.unwrap_or(300);
    let color1 = parse_color(color1.unwrap_or("#FF0000"));
    let color2 = parse_color(color2.unwrap_or("#0000FF"));
    let stripe_width = stripe_width.unwrap_or(20);
    let direction = direction.unwrap_or("horizontal");

    ImageBuffer::from_fn(width, height, |x, y| {
        let pos = match direction {
            "vertical" => x,
            _ => y,
        };
        if (pos / stripe_width).is_multiple_of(2) {
            color1
        } else {
            color2
        }
    })
}

/// Generate a placeholder image with centered text
pub fn fake_placeholder(
    width: Option<u32>,
    height: Option<u32>,
    text: Option<&str>,
    bg_color: Option<&str>,
    text_color: Option<&str>,
) -> String {
    encode_png(&placeholder_pixels(
        width, height, text, bg_color, text_color,
    ))
}

pub(crate) fn placeholder_pixels(
    width: Option<u32>,
    height: Option<u32>,
    text: Option<&str>,
    bg_color: Option<&str>,
    text_color: Option<&str>,
) -> image::RgbaImage {
    let width = width.unwrap_or(400);
    let height = height.unwrap_or(300);
    let text = text.map_or_else(
        || format!("{width}x{height}"),
        std::string::ToString::to_string,
    );

    text_pixels(
        Some(&text),
        Some(width),
        Some(height),
        bg_color,
        text_color,
        Some(32.0),
    )
}

/// Generate an avatar placeholder with initials
pub fn fake_avatar(
    initials: Option<&str>,
    size: Option<u32>,
    bg_color: Option<&str>,
    text_color: Option<&str>,
) -> String {
    encode_png(&avatar_pixels(initials, size, bg_color, text_color))
}

pub(crate) fn avatar_pixels(
    initials: Option<&str>,
    size: Option<u32>,
    bg_color: Option<&str>,
    text_color: Option<&str>,
) -> image::RgbaImage {
    let mut rng = rng();

    let size = size.unwrap_or(200);
    let default_initials = "AB";
    let initials = initials.unwrap_or(default_initials);

    // Generate random pastel background color if not provided
    let bg_color = bg_color.unwrap_or_else(|| {
        let colors = [
            "#FF6B6B", "#4ECDC4", "#45B7D1", "#FFA07A", "#98D8C8", "#F7DC6F", "#BB8FCE",
        ];
        colors.choose(&mut rng).copied().unwrap_or("#4ECDC4")
    });

    text_pixels(
        Some(initials),
        Some(size),
        Some(size),
        Some(bg_color),
        text_color,
        Some(size as f32 * 0.4),
    )
}

// Helper functions

/// Helper to parse color string or return random color
fn parse_color_or_random(color: Option<&str>) -> [u8; 3] {
    match color {
        Some(c) => {
            if let Some(hex) = c.strip_prefix('#') {
                if hex.len() == 6 {
                    let r =
                        u8::from_str_radix(hex.get(0..2).unwrap_or_default(), 16).unwrap_or(128);
                    let g =
                        u8::from_str_radix(hex.get(2..4).unwrap_or_default(), 16).unwrap_or(128);
                    let b =
                        u8::from_str_radix(hex.get(4..6).unwrap_or_default(), 16).unwrap_or(128);
                    return [r, g, b];
                } else if hex.len() == 3 {
                    let r = u8::from_str_radix(&hex.get(0..1).unwrap_or_default().repeat(2), 16)
                        .unwrap_or(128);
                    let g = u8::from_str_radix(&hex.get(1..2).unwrap_or_default().repeat(2), 16)
                        .unwrap_or(128);
                    let b = u8::from_str_radix(&hex.get(2..3).unwrap_or_default().repeat(2), 16)
                        .unwrap_or(128);
                    return [r, g, b];
                }
            }
            random_color_rgb()
        }
        None => random_color_rgb(),
    }
}

/// Generate random RGB color
fn random_color_rgb() -> [u8; 3] {
    let mut rng = rng();
    [
        rng.random_range(0..=255),
        rng.random_range(0..=255),
        rng.random_range(0..=255),
    ]
}

/// Helper to parse hex color to RGBA
fn parse_color(hex: &str) -> image::Rgba<u8> {
    use image::Rgba;

    let hex = hex.trim_start_matches('#');
    let r = u8::from_str_radix(hex.get(0..2).unwrap_or_default(), 16).unwrap_or(0);
    let g = u8::from_str_radix(hex.get(2..4).unwrap_or_default(), 16).unwrap_or(0);
    let b = u8::from_str_radix(hex.get(4..6).unwrap_or_default(), 16).unwrap_or(0);
    Rgba([r, g, b, 255])
}

// ---------------------------------------------------------------------------
// Structured imagery
//
// The generators above draw flat patterns. These draw the things a fixture
// usually stands in for: a photograph, a scanned page, a chart, a screenshot.
// All of them are deterministic under a seed, and none of them reaches the
// network or the disk.
// ---------------------------------------------------------------------------

/// Encode an RGBA buffer as base64 PNG, the shape every generator here returns.
pub(super) fn encode_png(img: &image::RgbaImage) -> String {
    png_bytes(img).map_or_else(String::new, |png| {
        base64::Engine::encode(&base64::engine::general_purpose::STANDARD, png)
    })
}

pub(super) fn png_bytes(img: &image::RgbaImage) -> Option<Vec<u8>> {
    let mut png = std::io::Cursor::new(Vec::new());
    img.write_to(&mut png, image::ImageFormat::Png).ok()?;
    Some(png.into_inner())
}

fn lerp(from: f64, to: f64, at: f64) -> f64 {
    (to - from).mul_add(at.clamp(0.0, 1.0), from)
}

fn channel(value: f64) -> u8 {
    value.clamp(0.0, 255.0) as u8
}

fn mix(from: [u8; 3], to: [u8; 3], at: f64) -> Rgba<u8> {
    Rgba([
        channel(lerp(f64::from(from[0]), f64::from(to[0]), at)),
        channel(lerp(f64::from(from[1]), f64::from(to[1]), at)),
        channel(lerp(f64::from(from[2]), f64::from(to[2]), at)),
        255,
    ])
}

/// A smooth multi-frequency colour field: the closest thing to a photograph
/// that no asset on disk can produce.
///
/// `octaves` sets how much fine detail rides on the broad shapes. Each channel
/// gets its own phase, which is what keeps the result coloured rather than a
/// grey wash: summing octaves into one value and ramping it averages to mud.
#[must_use]
pub fn fake_image_plasma(
    width: Option<u32>,
    height: Option<u32>,
    octaves: Option<u32>,
    palette: Option<&str>,
) -> String {
    encode_png(&plasma_pixels(width, height, octaves, palette))
}

pub(crate) fn plasma_pixels(
    width: Option<u32>,
    height: Option<u32>,
    octaves: Option<u32>,
    palette: Option<&str>,
) -> image::RgbaImage {
    let width = width.unwrap_or(640).max(1);
    let height = height.unwrap_or(480).max(1);
    let octaves = octaves.unwrap_or(4).clamp(1, 8);
    let tint = palette.map(|hex| parse_color_or_random(Some(hex)));
    let mut rng = rng();

    // Three independent phase sets, one per channel, plus a per-channel
    // rotation of the (u, v) plane so the channels do not line up into grey.
    let channels: Vec<Vec<(f64, f64, f64, f64)>> = (0..3)
        .map(|_| {
            (0..octaves)
                .map(|_| {
                    (
                        rng.random_range(0.0..std::f64::consts::TAU),
                        rng.random_range(0.0..std::f64::consts::TAU),
                        rng.random_range(0.0..std::f64::consts::TAU),
                        rng.random_range(0.0..std::f64::consts::TAU),
                    )
                })
                .collect()
        })
        .collect();

    let sample = |phases: &[(f64, f64, f64, f64)], u: f64, v: f64| -> f64 {
        let mut value = 0.0;
        let mut amplitude = 1.0;
        let mut total = 0.0;
        for (octave, (px, py, pd, rotation)) in phases.iter().enumerate() {
            let frequency = f64::from(1_u32 << octave as u32) * std::f64::consts::PI;
            let (ru, rv) = (
                u.mul_add(rotation.cos(), -(v * rotation.sin())),
                u.mul_add(rotation.sin(), v * rotation.cos()),
            );
            value = f64::mul_add(
                amplitude,
                ru.mul_add(frequency, *px).sin()
                    + rv.mul_add(frequency, *py).sin()
                    + (ru + rv).mul_add(frequency * 0.7, *pd).sin(),
                value,
            );
            total = f64::mul_add(amplitude, 3.0, total);
            amplitude *= 0.55;
        }
        f64::midpoint(value / total, 1.0)
    };

    image::RgbaImage::from_fn(width, height, |x, y| {
        let u = f64::from(x) / f64::from(width);
        let v = f64::from(y) / f64::from(height);
        let channel_at = |index: usize| {
            channels
                .get(index)
                .map_or(0.5, |phases| sample(phases, u, v))
        };
        // Widen around the midpoint: the sum of sines clusters near 0.5, which
        // is what made the first version a flat wash.
        let stretch = |value: f64| (value - 0.5).mul_add(1.9, 0.5).clamp(0.0, 1.0);
        let mut rgb = [
            stretch(channel_at(0)),
            stretch(channel_at(1)),
            stretch(channel_at(2)),
        ];
        if let Some(tint) = tint {
            for (channel, level) in rgb.iter_mut().enumerate() {
                let towards = f64::from(tint.get(channel).copied().unwrap_or(128)) / 255.0;
                *level = level.mul_add(0.55, towards * 0.45);
            }
        }
        Rgba([
            channel(rgb.first().copied().unwrap_or(0.5) * 255.0),
            channel(rgb.get(1).copied().unwrap_or(0.5) * 255.0),
            channel(rgb.get(2).copied().unwrap_or(0.5) * 255.0),
            255,
        ])
    })
}

/// A four-corner gradient mesh, bilinearly interpolated.
#[must_use]
pub fn fake_image_mesh(width: Option<u32>, height: Option<u32>) -> String {
    encode_png(&mesh_pixels(width, height))
}

pub(crate) fn mesh_pixels(width: Option<u32>, height: Option<u32>) -> image::RgbaImage {
    let width = width.unwrap_or(640).max(1);
    let height = height.unwrap_or(480).max(1);
    let corners = [
        random_color_rgb(),
        random_color_rgb(),
        random_color_rgb(),
        random_color_rgb(),
    ];

    image::RgbaImage::from_fn(width, height, |x, y| {
        let u = f64::from(x) / f64::from(width.saturating_sub(1).max(1));
        let v = f64::from(y) / f64::from(height.saturating_sub(1).max(1));
        let corner = |index: usize| corners.get(index).copied().unwrap_or([128, 128, 128]);
        let top = mix(corner(0), corner(1), u);
        let bottom = mix(corner(2), corner(3), u);
        mix(
            [top[0], top[1], top[2]],
            [bottom[0], bottom[1], bottom[2]],
            v,
        )
    })
}

/// A symmetric block identicon derived from `seed`, the avatar a service shows
/// before anyone uploads a picture.
#[must_use]
pub fn fake_image_identicon(seed: Option<&str>, size: Option<u32>, cells: Option<u32>) -> String {
    encode_png(&identicon_pixels(seed, size, cells))
}

pub(crate) fn identicon_pixels(
    seed: Option<&str>,
    size: Option<u32>,
    cells: Option<u32>,
) -> image::RgbaImage {
    let size = size.unwrap_or(256).max(8);
    let cells = cells.unwrap_or(5).clamp(3, 12);
    let half = cells.div_ceil(2);

    // Hash the seed rather than drawing, so the same name always gives the same
    // identicon whether or not a seed is installed.
    let hash = seed.map_or_else(
        || {
            let mut rng = rng();
            rng.random_range(0..u64::MAX)
        },
        |value| {
            let mut hash = 0xcbf2_9ce4_8422_2325_u64;
            for byte in value.as_bytes() {
                hash ^= u64::from(*byte);
                hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
            }
            hash
        },
    );

    let foreground = [
        channel(f64::mul_add(f64::from((hash >> 16) as u8), 0.6, 40.0)),
        channel(f64::mul_add(f64::from((hash >> 24) as u8), 0.6, 40.0)),
        channel(f64::mul_add(f64::from((hash >> 32) as u8), 0.6, 40.0)),
    ];
    let scale = f64::from(size) / f64::from(cells);

    image::RgbaImage::from_fn(size, size, |x, y| {
        let cx = ((f64::from(x) / scale).floor() as u32).min(cells - 1);
        let cy = ((f64::from(y) / scale).floor() as u32).min(cells - 1);
        // Mirror the left half onto the right, which is what makes it read as
        // an identicon rather than noise.
        let mirrored = if cx >= half { cells - 1 - cx } else { cx };
        let bit = (mirrored * cells + cy) % 64;
        if (hash >> bit) & 1 == 1 {
            Rgba([foreground[0], foreground[1], foreground[2], 255])
        } else {
            Rgba([244, 244, 246, 255])
        }
    })
}

/// Draw `text` centred horizontally with its top at `top`, in the embedded font.
pub(super) fn draw_centred_text(img: &mut image::RgbaImage, text: &str, top: f64, size: f32) {
    let Some(font) = Font::embedded() else {
        return;
    };
    let x = (img.width() as f32 - font.width(text, size)) / 2.0;
    font.draw(
        img,
        Rgba([20, 20, 20, 255]),
        x as i32,
        top as i32,
        size,
        text,
    );
}

/// A drawn picture of a kind as base64 PNG.
fn drawn(kind: &str, wanted: &pictures::Wanted) -> String {
    pictures::draw(kind, wanted).map_or_else(String::new, |picture| encode_png(&picture.pixels()))
}

fn sized(width: Option<u32>, height: Option<u32>, usual: (u32, u32)) -> pictures::Wanted {
    pictures::Wanted {
        width: width.unwrap_or(usual.0).clamp(1, 10_000),
        height: height.unwrap_or(usual.1).clamp(1, 10_000),
        ..pictures::Wanted::default()
    }
}

/// A landscape.
pub fn fake_image_photo(width: Option<u32>, height: Option<u32>) -> String {
    drawn("photo", &sized(width, height, (800, 600)))
}

pub(crate) fn photo_pixels(width: u32, height: u32) -> image::RgbaImage {
    pictures::draw("photo", &sized(Some(width), Some(height), (800, 600)))
        .map_or_else(image::RgbaImage::default, pictures::Picture::pixels)
}

/// A page of text as a scanner sees it.
pub fn fake_image_scan(width: Option<u32>, height: Option<u32>, _lines: Option<u32>) -> String {
    let wanted = sized(width, height, (595, 842));
    let page = super::document::first_page(
        &PdfSpec {
            preset: PdfPreset::Letter,
            ..PdfSpec::default()
        },
        wanted.width,
        wanted.height,
        true,
    );
    encode_png(&page)
}

/// A chart of `kind`, a bar chart if that is none.
pub fn fake_image_chart(
    width: Option<u32>,
    height: Option<u32>,
    kind: Option<&str>,
    points: Option<u32>,
    color: Option<&str>,
) -> String {
    let wanted = pictures::Wanted {
        style: kind.map(str::to_ascii_lowercase),
        points: points.and_then(|count| usize::try_from(count).ok()),
        color: color
            .and_then(super::pdf::Rgb::parse)
            .map(super::pdf::Rgb::bytes),
        ..sized(width, height, (640, 360))
    };
    drawn("chart", &wanted)
}

/// A screen of an application.
pub fn fake_image_screenshot(
    width: Option<u32>,
    height: Option<u32>,
    dark: Option<bool>,
) -> String {
    let wanted = pictures::Wanted {
        dark: dark.unwrap_or(false),
        ..sized(width, height, (1280, 800))
    };
    drawn("screenshot", &wanted)
}

/// A grid of values, `columns` weeks of days.
pub fn fake_image_heatmap(
    width: Option<u32>,
    height: Option<u32>,
    columns: Option<u32>,
    _rows: Option<u32>,
) -> String {
    let wanted = pictures::Wanted {
        points: columns.and_then(|count| usize::try_from(count).ok()),
        ..sized(width, height, (640, 200))
    };
    drawn("heatmap", &wanted)
}

/// A sound over time.
pub fn fake_image_waveform(width: Option<u32>, height: Option<u32>, color: Option<&str>) -> String {
    let wanted = pictures::Wanted {
        color: color
            .and_then(super::pdf::Rgb::parse)
            .map(super::pdf::Rgb::bytes),
        ..sized(width, height, (800, 200))
    };
    drawn("waveform", &wanted)
}

/// Streets, blocks and water, with a marker in the middle.
pub fn fake_image_map(width: Option<u32>, height: Option<u32>) -> String {
    drawn("map", &sized(width, height, (640, 480)))
}

/// A technical drawing on grid paper.
pub fn fake_image_blueprint(width: Option<u32>, height: Option<u32>) -> String {
    drawn("blueprint", &sized(width, height, (900, 600)))
}

#[cfg(test)]
#[allow(clippy::indexing_slicing, clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn test_fake_pdf() {
        let pdf = fake_pdf(None, None);
        assert!(!pdf.is_empty());
        assert!(
            pdf.chars()
                .all(|c| c.is_alphanumeric() || c == '+' || c == '/' || c == '=')
        );

        let custom_pdf = fake_pdf(Some("Test content"), None);
        assert!(!custom_pdf.is_empty());
        assert_ne!(pdf, custom_pdf);
    }

    #[test]
    fn test_fake_pdf_multipage() {
        let single_page = fake_pdf(None, Some(1));
        assert!(!single_page.is_empty());

        let multi_page = fake_pdf(None, Some(5));
        assert!(!multi_page.is_empty());
        assert!(multi_page.len() > single_page.len());

        let custom_multi = fake_pdf(Some("Page content"), Some(3));
        assert!(!custom_multi.is_empty());

        let zero_pages = fake_pdf(None, Some(0));
        assert!(!zero_pages.is_empty());
    }

    #[test]
    fn test_fake_png() {
        let png = fake_png(None, None, None);
        assert!(!png.is_empty());
        assert!(
            png.chars()
                .all(|c| c.is_alphanumeric() || c == '+' || c == '/' || c == '=')
        );

        let custom_png = fake_png(Some(100), Some(100), Some("#FF0000"));
        assert!(!custom_png.is_empty());
    }

    #[test]
    fn test_fake_jpeg() {
        let jpeg = fake_jpeg(None, None, None, None);
        assert!(!jpeg.is_empty());
        assert!(
            jpeg.chars()
                .all(|c| c.is_alphanumeric() || c == '+' || c == '/' || c == '=')
        );

        let custom_jpeg = fake_jpeg(Some(200), Some(150), Some("#00FF00"), Some(90));
        assert!(!custom_jpeg.is_empty());
    }

    #[test]
    fn test_fake_pdf_data_uri() {
        let uri = fake_pdf_data_uri(None, None);
        assert!(uri.starts_with("data:application/pdf;base64,"));
        assert!(uri.len() > 30);

        let custom_uri = fake_pdf_data_uri(Some("Custom PDF text"), None);
        assert!(custom_uri.starts_with("data:application/pdf;base64,"));

        let multi_uri = fake_pdf_data_uri(None, Some(3));
        assert!(multi_uri.starts_with("data:application/pdf;base64,"));
        assert!(multi_uri.len() > uri.len());
    }

    #[test]
    fn test_fake_png_data_uri() {
        let uri = fake_png_data_uri(None, None, None);
        assert!(uri.starts_with("data:image/png;base64,"));
        assert!(uri.len() > 30);

        let custom_uri = fake_png_data_uri(Some(50), Some(50), Some("#0000FF"));
        assert!(custom_uri.starts_with("data:image/png;base64,"));
    }

    #[test]
    fn test_fake_jpeg_data_uri() {
        let uri = fake_jpeg_data_uri(None, None, None, None);
        assert!(uri.starts_with("data:image/jpeg;base64,"));
        assert!(uri.len() > 30);

        let custom_uri = fake_jpeg_data_uri(Some(100), Some(100), Some("#FFFF00"), Some(80));
        assert!(custom_uri.starts_with("data:image/jpeg;base64,"));
    }

    #[test]
    fn test_parse_color_hex_6digit() {
        let rgb = parse_color_or_random(Some("#FF0000"));
        assert_eq!(rgb, [255, 0, 0]);

        let rgb = parse_color_or_random(Some("#00FF00"));
        assert_eq!(rgb, [0, 255, 0]);

        let rgb = parse_color_or_random(Some("#0000FF"));
        assert_eq!(rgb, [0, 0, 255]);
    }

    #[test]
    fn test_parse_color_hex_3digit() {
        let rgb = parse_color_or_random(Some("#F00"));
        assert_eq!(rgb, [255, 0, 0]);

        let rgb = parse_color_or_random(Some("#0F0"));
        assert_eq!(rgb, [0, 255, 0]);

        let rgb = parse_color_or_random(Some("#00F"));
        assert_eq!(rgb, [0, 0, 255]);
    }

    #[test]
    fn test_parse_color_invalid() {
        // Invalid color should fall back to random RGB values
        let rgb = parse_color_or_random(Some("invalid"));
        // Just verify it returns a valid array (u8 values are always 0-255)
        assert_eq!(rgb.len(), 3);

        let rgb = parse_color_or_random(Some("#GG00FF"));
        assert_eq!(rgb.len(), 3);
    }

    #[test]
    fn test_random_color_rgb() {
        // Verify random_color_rgb returns a valid RGB array
        let rgb = random_color_rgb();
        // Just verify it returns a valid array (u8 values are always 0-255)
        assert_eq!(rgb.len(), 3);
    }

    #[test]
    fn test_fake_image_with_text() {
        let result = fake_image_with_text(Some("Test"), Some(200), Some(100), None, None, None);
        assert!(
            !result.is_empty(),
            "fake_image_with_text should return non-empty base64"
        );

        // Decode and verify PNG magic bytes
        let bytes = base64::Engine::decode(&base64::engine::general_purpose::STANDARD, &result)
            .expect("Should be valid base64");
        assert_eq!(
            &bytes[0..8],
            &[137, 80, 78, 71, 13, 10, 26, 10],
            "Should be a valid PNG"
        );
    }

    #[test]
    fn test_fake_avatar() {
        let result = fake_avatar(Some("SA"), Some(100), Some("#FF0000"), Some("#FFFFFF"));
        assert!(
            !result.is_empty(),
            "fake_avatar should return non-empty base64"
        );

        let bytes = base64::Engine::decode(&base64::engine::general_purpose::STANDARD, &result)
            .expect("Should be valid base64");
        assert_eq!(
            &bytes[0..8],
            &[137, 80, 78, 71, 13, 10, 26, 10],
            "Should be a valid PNG"
        );
    }

    #[test]
    fn test_fake_placeholder() {
        let result = fake_placeholder(Some(300), Some(200), None, None, None);
        assert!(
            !result.is_empty(),
            "fake_placeholder should return non-empty base64"
        );

        let bytes = base64::Engine::decode(&base64::engine::general_purpose::STANDARD, &result)
            .expect("Should be valid base64");
        assert_eq!(
            &bytes[0..8],
            &[137, 80, 78, 71, 13, 10, 26, 10],
            "Should be a valid PNG"
        );
    }
}
