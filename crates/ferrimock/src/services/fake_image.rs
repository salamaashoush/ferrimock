//! Fake images: every kind there is, in every format.

use base64::Engine as _;

use crate::fake_data::pictures::{self, Picture, Wanted};

/// Every kind of image, with what it is.
pub const IMAGE_TYPES: [(&str, &str); 38] = [
    (
        "person",
        "an illustrated portrait, the same for the same `text`",
    ),
    ("photo", "a landscape"),
    ("product", "something to buy, on a plain ground"),
    ("food", "a dish from above"),
    ("logo", "a mark with the name of a company"),
    ("icon", "an application icon"),
    ("banner", "a card for sharing a page, with title and author"),
    ("cover", "the cover of an album or a book"),
    ("chart", "a chart with axes and labels"),
    ("screenshot", "a screen of an application"),
    ("code", "source code in an editor"),
    ("terminal", "a terminal session"),
    ("diagram", "boxes and arrows"),
    ("map", "streets, blocks, water and a marker"),
    ("floorplan", "the rooms of a flat, with sizes"),
    ("blueprint", "a technical drawing on grid paper"),
    ("heatmap", "a grid of values"),
    ("card", "a payment card with a test number"),
    ("badge", "an identity card with portrait and code"),
    ("signature", "a handwritten signature"),
    ("waveform", "a sound over time"),
    ("pattern", "a tile that repeats"),
    ("empty", "an illustration for a page without content"),
    (
        "document",
        "a page of a document, by `style` such as `invoice`",
    ),
    ("scan", "the same as a scanner sees it"),
    ("placeholder", "a plain area with its size on it"),
    ("avatar", "the initials of somebody"),
    ("identicon", "a pattern of blocks that a name always gives"),
    ("qr", "a QR code that scans"),
    ("barcode", "a Code 128 barcode that scans"),
    ("gradient", "from one color to another"),
    ("mesh", "soft colors that run into each other"),
    ("plasma", "clouds of color"),
    ("noise", "random pixels"),
    ("checkerboard", "squares in two colors"),
    ("stripes", "stripes in two colors"),
    ("text", "your text on a plain area"),
    ("solid", "one color"),
];

/// Input for generating a single fake image (backward-compatible subset).
#[derive(Debug, Clone)]
pub struct FakeImageInput {
    /// Image type: any of the kinds listed in [`IMAGE_TYPES`].
    pub image_type: String,
    pub width: u32,
    pub height: u32,
    pub bg_color: Option<String>,
    pub text_color: Option<String>,
    pub text: Option<String>,
    pub initials: Option<String>,
    pub start_color: Option<String>,
    pub end_color: Option<String>,
    pub direction: String,
    pub image_format: String,
    pub quality: u8,
    pub colored: bool,
}

impl Default for FakeImageInput {
    fn default() -> Self {
        Self {
            image_type: "placeholder".into(),
            width: 200,
            height: 200,
            bg_color: None,
            text_color: None,
            text: None,
            initials: None,
            start_color: None,
            end_color: None,
            direction: "horizontal".into(),
            image_format: "png".into(),
            quality: 85,
            colored: false,
        }
    }
}

/// Full fake image generation request covering all image kinds, per-kind
/// tuning parameters, output format/quality, and batch count.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct FakeImageRequest {
    /// Image kind: any of the kinds listed in [`IMAGE_TYPES`].
    #[serde(alias = "image_type")]
    pub image_type: String,
    pub width: u32,
    pub height: u32,
    #[serde(alias = "bg_color", skip_serializing_if = "Option::is_none")]
    pub bg_color: Option<String>,
    #[serde(alias = "text_color", skip_serializing_if = "Option::is_none")]
    pub text_color: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub initials: Option<String>,
    #[serde(alias = "start_color", skip_serializing_if = "Option::is_none")]
    pub start_color: Option<String>,
    #[serde(alias = "end_color", skip_serializing_if = "Option::is_none")]
    pub end_color: Option<String>,
    pub direction: String,
    #[serde(alias = "image_format")]
    pub image_format: String,
    pub quality: u8,
    pub colored: bool,
    /// Detail octaves for `plasma`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub octaves: Option<u32>,
    /// Grid or module count for `qr`, `heatmap`, `identicon`, `scan`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cells: Option<u32>,
    /// Row count for `heatmap`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rows: Option<u32>,
    /// Chart shape for `chart`: `bar`, `line`, or `area`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    /// Data points for `chart`, digits for `barcode`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub points: Option<u32>,
    /// Seed string for `identicon`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub seed: Option<String>,
    /// Dark chrome for `screenshot`.
    pub dark: bool,
    /// Which one of its kind: `sea` of a photo, `login` of a screenshot.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub style: Option<String>,
    /// Heading of a chart, a screen or a card.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Numbers of a chart: `[3, 5]`, `{"May": 3}` or `[{"label": "May", "value": 3}]`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<serde_json::Value>,
    /// Number of images to generate (clamped to >= 1).
    pub count: usize,
}

impl Default for FakeImageRequest {
    fn default() -> Self {
        Self {
            image_type: "placeholder".into(),
            width: 200,
            height: 200,
            bg_color: None,
            text_color: None,
            text: None,
            initials: None,
            start_color: None,
            end_color: None,
            direction: "horizontal".into(),
            image_format: "png".into(),
            quality: 85,
            colored: false,
            octaves: None,
            cells: None,
            rows: None,
            kind: None,
            points: None,
            seed: None,
            dark: false,
            style: None,
            title: None,
            data: None,
            count: 1,
        }
    }
}

impl From<FakeImageInput> for FakeImageRequest {
    fn from(input: FakeImageInput) -> Self {
        Self {
            image_type: input.image_type,
            width: input.width,
            height: input.height,
            bg_color: input.bg_color,
            text_color: input.text_color,
            text: input.text,
            initials: input.initials,
            start_color: input.start_color,
            end_color: input.end_color,
            direction: input.direction,
            image_format: input.image_format,
            quality: input.quality,
            colored: input.colored,
            ..Self::default()
        }
    }
}

/// Structured result of generating a single fake image.
#[derive(Debug, Clone)]
pub struct FakeImageResult {
    pub base64: String,
    pub mime_type: String,
    pub bytes: Vec<u8>,
}

/// Alias for structured image generation output returned by batch and single generators.
pub type FakeImageOutput = FakeImageResult;

/// Render one image of the requested kind as base64-encoded PNG.
pub fn render_png_base64(request: &FakeImageRequest) -> Result<String, crate::FerrimockError> {
    let request = FakeImageRequest {
        image_format: "png".into(),
        ..request.clone()
    };
    generate_one(&request).map(|image| image.base64)
}

/// The formats an image can be written in, with their media types.
pub const IMAGE_FORMATS: [(&str, &str); 7] = [
    ("png", "image/png"),
    ("jpeg", "image/jpeg"),
    ("webp", "image/webp"),
    ("gif", "image/gif"),
    ("bmp", "image/bmp"),
    ("ico", "image/x-icon"),
    ("svg", "image/svg+xml"),
];

/// A side longer than this is no picture that anybody looks at.
const LONGEST_SIDE: u32 = 10_000;

/// The size of a kind of image where nobody says one, or only one side of it.
#[must_use]
pub fn size_of(kind: &str, width: Option<u32>, height: Option<u32>) -> (u32, u32) {
    let (wide, high) = match kind {
        "photo" | "food" | "map" | "floorplan" => (800, 600),
        "chart" | "diagram" | "empty" | "card" | "badge" => (640, 400),
        "screenshot" | "mesh" | "blueprint" => (1280, 800),
        "banner" => (1200, 630),
        "code" | "terminal" => (900, 560),
        "heatmap" => (640, 200),
        "waveform" => (800, 200),
        "signature" => (480, 180),
        "barcode" => (320, 120),
        "document" | "scan" => (595, 842),
        "person" | "product" | "logo" | "icon" | "cover" | "pattern" => (512, 512),
        _ => (200, 200),
    };
    let other = |side: u32, of: u32, to: u32| {
        let side = u64::from(side) * u64::from(to) / u64::from(of);
        u32::try_from(side).unwrap_or(u32::MAX).max(1)
    };
    match (width, height) {
        (Some(width), Some(height)) => (width, height),
        (Some(width), None) => (width, other(width, wide, high)),
        (None, Some(height)) => (other(height, high, wide), height),
        (None, None) => (wide, high),
    }
}

/// The request in the arguments of `fake_image(…)`, or of `fake_image_<kind>(…)`.
///
/// A misspelt argument is an error: it would otherwise be a picture that is not
/// what was asked for, and nobody sees why.
pub fn request_from(
    kind: Option<&str>,
    args: &crate::template::fake_data::Args,
) -> Result<FakeImageRequest, crate::FerrimockError> {
    use serde_json::Value;

    let mut held = serde_json::Map::new();
    for (name, value) in args {
        let name = match name.as_str() {
            "kind" | "type" if kind.is_none() => "imageType",
            "kind" => "style",
            "format" => "imageFormat",
            "color" | "text_color" => "textColor",
            "background" | "bg_color" => "bgColor",
            "from" | "start_color" => "startColor",
            "to" | "end_color" => "endColor",
            "columns" | "digits" => "points",
            "modules" => "cells",
            // The lines of a scan, which are as many as fit since it is of a real page.
            "lines" => continue,
            "size" => {
                held.insert("width".into(), value.clone());
                "height"
            }
            name @ ("width" | "height" | "text" | "initials" | "direction" | "quality"
            | "colored" | "octaves" | "cells" | "rows" | "points" | "seed" | "dark"
            | "style" | "title" | "data") => name,
            other => crate::mp_bail!("an image has no argument {other:?}"),
        };
        // A template writes `5.0` where it calculated.
        let value = match value.as_f64() {
            Some(number) if number.fract() == 0.0 => format!("{number:.0}")
                .parse::<u64>()
                .map_or_else(|_| value.clone(), Value::from),
            _ => value.clone(),
        };
        if !value.is_null() {
            held.insert(name.into(), value);
        }
    }
    let kind = kind.map_or_else(
        || {
            held.get("imageType")
                .and_then(Value::as_str)
                .unwrap_or("photo")
                .to_string()
        },
        ToString::to_string,
    );
    let side = |name: &str| {
        let side = held.get(name).and_then(Value::as_u64)?;
        Some(u32::try_from(side).unwrap_or(u32::MAX))
    };
    let (width, height) = size_of(&kind, side("width"), side("height"));
    held.insert("width".into(), width.into());
    held.insert("height".into(), height.into());
    held.insert("imageType".into(), kind.into());
    serde_json::from_value(Value::Object(held))
        .map_err(|e| crate::mp_err!("arguments of an image: {e}"))
}

fn picture_of(request: &FakeImageRequest) -> Result<Picture, crate::FerrimockError> {
    use crate::fake_data as fake;

    let kind = request.image_type.to_ascii_lowercase();
    if request.width == 0 || request.height == 0 {
        crate::mp_bail!("an image is at least one pixel wide and high");
    }
    if request.width.max(request.height) > LONGEST_SIDE {
        crate::mp_bail!("an image is at most {LONGEST_SIDE} pixels wide and high");
    }
    let color = |held: &Option<String>| {
        held.as_deref()
            .map(|text| {
                fake::pdf::Rgb::parse(text)
                    .map(fake::pdf::Rgb::bytes)
                    .ok_or_else(|| crate::mp_err!("a colour is written as `#1e293b`, not {text:?}"))
            })
            .transpose()
    };
    let (labels, values) = request.data.as_ref().map_or_default(pictures::read_values);
    let (width, height) = (Some(request.width), Some(request.height));
    let (first, second) = (request.bg_color.as_deref(), request.text_color.as_deref());
    let text = request.text.as_deref();
    let side = Some(request.width.min(request.height));

    // Charts, screens and people have a ground and a colour of their own.
    let (ground, lead) = (color(&request.bg_color)?, color(&request.text_color)?);
    let has_lead = kind == "chart" || kind == "waveform";
    let wanted = Wanted {
        width: request.width,
        height: request.height,
        text: request.text.clone(),
        title: request.title.clone(),
        color: lead.or(if has_lead { ground } else { None }),
        background: if has_lead { None } else { ground },
        style: request.style.clone().or_else(|| request.kind.clone()),
        dark: request.dark,
        points: request
            .points
            .or(request.cells)
            .and_then(|count| usize::try_from(count).ok()),
        values,
        labels,
    };
    if let Some(style) = &wanted.style
        && let Some((_, styles)) = pictures::KINDS.iter().find(|(name, _)| *name == kind)
        && !styles.contains(&style.as_str())
    {
        crate::mp_bail!(
            "{kind} has no style {style:?}. Available: {}",
            styles.join(", ")
        );
    }
    let name = request
        .seed
        .as_deref()
        .or(if kind == "person" { text } else { None });
    // The same name has the same face.
    let _same = name
        .filter(|_| kind == "person")
        .map(|name| fake::rng::scope_seeded(fake::rng::derive_seed(0, name, 0)));
    if let Some(picture) = pictures::draw(&kind, &wanted) {
        return Ok(picture);
    }

    let png = match kind.as_str() {
        "placeholder" => fake::fake_placeholder(
            width,
            height,
            Some(text.unwrap_or(&format!("{} x {}", request.width, request.height))),
            first,
            second,
        ),
        "avatar" => {
            let initials = request
                .initials
                .clone()
                .or_else(|| text.map(fake::pictures::initials));
            let initials = initials.unwrap_or_else(|| fake::pictures::initials(&fake::fake_name()));
            fake::fake_avatar(Some(&initials), side, first, second)
        }
        "gradient" => fake::fake_image_gradient(
            width,
            height,
            request.start_color.as_deref(),
            request.end_color.as_deref(),
            Some(&request.direction),
        ),
        "checkerboard" | "checker" => fake::fake_image_checkerboard(
            width,
            height,
            first.or(Some("#FFFFFF")),
            second.or(Some("#000000")),
            Some(20),
        ),
        "noise" => fake::fake_image_noise(width, height, Some(request.colored)),
        "stripes" => fake::fake_image_stripes(
            width,
            height,
            first.or(Some("#FFFFFF")),
            second.or(Some("#000000")),
            Some(20),
            Some(&request.direction),
        ),
        "text" => fake::fake_image_with_text(
            text.or(Some("Sample Text")),
            width,
            height,
            first,
            second,
            None,
        ),
        "solid" | "color" => fake::fake_png(width, height, first),
        "mesh" => fake::fake_image_mesh(width, height),
        "plasma" => fake::fake_image_plasma(width, height, request.octaves, first),
        "document" | "scan" => {
            let spec = fake::PdfSpec {
                preset: request
                    .style
                    .as_deref()
                    .unwrap_or("letter")
                    .parse()
                    .map_err(|e: String| crate::mp_err!("{e}"))?,
                data: request.data.clone(),
                title: request.title.clone(),
                text: request.text.clone(),
                ..fake::PdfSpec::default()
            };
            let page =
                fake::document::first_page(&spec, request.width, request.height, kind == "scan");
            return Ok(Picture::Pixels(page));
        }
        "qr" => fake::fake_image_qr(side, request.cells, text)?,
        "barcode" => fake::fake_image_barcode(width, height, request.points, text)?,
        "identicon" => {
            fake::fake_image_identicon(request.seed.as_deref().or(text), side, request.cells)
        }
        other => {
            let names: Vec<&str> = IMAGE_TYPES.iter().map(|(name, _)| *name).collect();
            crate::mp_bail!(
                "Unknown image type {other:?}. Available: {}",
                names.join(", ")
            );
        }
    };
    let png = base64::engine::general_purpose::STANDARD
        .decode(&png)
        .map_err(|e| crate::mp_err!("Failed to decode image: {e}"))?;
    let image = image::load_from_memory(&png).map_err(|e| crate::mp_err!("{e}"))?;
    Ok(Picture::Pixels(image.to_rgba8()))
}

/// The styles that a kind of image comes in.
#[must_use]
pub fn image_styles(kind: &str) -> &'static [&'static str] {
    pictures::KINDS
        .iter()
        .find(|(name, _)| *name == kind)
        .map_or(&[], |(_, styles)| styles)
}

/// Generate a single image from a full [`FakeImageRequest`], in the format it
/// asks for.
pub fn generate_one(request: &FakeImageRequest) -> Result<FakeImageOutput, crate::FerrimockError> {
    let format = match request.image_format.to_ascii_lowercase().as_str() {
        "jpg" => "jpeg".to_string(),
        other => other.to_string(),
    };
    let Some((_, mime_type)) = IMAGE_FORMATS.iter().find(|(name, _)| *name == format) else {
        let names: Vec<&str> = IMAGE_FORMATS.iter().map(|(name, _)| *name).collect();
        crate::mp_bail!(
            "Unknown image format {format:?}. Available: {}",
            names.join(", ")
        );
    };
    let picture = picture_of(request)?;
    let bytes = if format == "svg" {
        match picture {
            Picture::Drawn(canvas) => canvas.svg().into_bytes(),
            // What was never drawn as shapes is put in as it is.
            Picture::Pixels(image) => {
                let (width, height) = image.dimensions();
                let png =
                    base64::engine::general_purpose::STANDARD.encode(encoded(&image, "png", 100)?);
                format!("<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{width}\" height=\"{height}\" viewBox=\"0 0 {width} {height}\"><image width=\"{width}\" height=\"{height}\" href=\"data:image/png;base64,{png}\"/></svg>\n").into_bytes()
            }
        }
    } else {
        encoded(&picture.pixels(), &format, request.quality)?
    };
    Ok(FakeImageOutput {
        base64: base64::engine::general_purpose::STANDARD.encode(&bytes),
        mime_type: (*mime_type).to_string(),
        bytes,
    })
}

fn encoded(
    image: &image::RgbaImage,
    format: &str,
    quality: u8,
) -> Result<Vec<u8>, crate::FerrimockError> {
    use image::ImageFormat;

    let mut bytes = std::io::Cursor::new(Vec::new());
    let failed = |e: image::ImageError| crate::mp_err!("could not write {format}: {e}");
    let held = image::DynamicImage::ImageRgba8(image.clone());
    match format {
        "jpeg" => {
            let quality = quality.clamp(1, 100);
            image::codecs::jpeg::JpegEncoder::new_with_quality(&mut bytes, quality)
                .encode_image(&held.to_rgb8())
                .map_err(failed)?;
        }
        // No icon is larger than this.
        "ico" => {
            use image::codecs::ico::{IcoEncoder, IcoFrame};

            // An icon has the sizes that tabs, taskbars and shortcuts want.
            let most = held.width().max(held.height()).min(256);
            let frames: Result<Vec<_>, _> = [most, 48, 32, 16]
                .into_iter()
                .enumerate()
                .filter(|(at, side)| *at == 0 || *side < most)
                .map(|(_, side)| {
                    let small = held.resize(side, side, image::imageops::FilterType::Lanczos3);
                    let small = small.to_rgba8();
                    let (width, height) = small.dimensions();
                    IcoFrame::as_png(&small, width, height, image::ExtendedColorType::Rgba8)
                })
                .collect();
            IcoEncoder::new(&mut bytes)
                .encode_images(&frames.map_err(failed)?)
                .map_err(failed)?;
        }
        "webp" => held
            .write_to(&mut bytes, ImageFormat::WebP)
            .map_err(failed)?,
        "gif" => held
            .write_to(&mut bytes, ImageFormat::Gif)
            .map_err(failed)?,
        "bmp" => held
            .write_to(&mut bytes, ImageFormat::Bmp)
            .map_err(failed)?,
        _ => image::DynamicImage::ImageRgb8(held.to_rgb8())
            .write_to(&mut bytes, ImageFormat::Png)
            .map_err(failed)?,
    }
    Ok(bytes.into_inner())
}

/// Generate `request.count.max(1)` images and return structured outputs for each.
pub fn generate_images(
    request: &FakeImageRequest,
) -> Result<Vec<FakeImageOutput>, crate::FerrimockError> {
    let count = request.count.max(1);
    let mut outputs = Vec::with_capacity(count);
    for _ in 0..count {
        outputs.push(generate_one(request)?);
    }
    Ok(outputs)
}

/// Generate a single fake image from [`FakeImageInput`].
#[allow(clippy::needless_pass_by_value)] // owned input is the service API boundary
pub fn generate(input: FakeImageInput) -> Result<FakeImageResult, crate::FerrimockError> {
    let request = FakeImageRequest::from(input);
    generate_one(&request)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn every_kind_is_drawn() {
        for &(kind, _) in &IMAGE_TYPES {
            let out = generate_one(&FakeImageRequest {
                image_type: kind.to_string(),
                width: 96,
                height: 64,
                ..FakeImageRequest::default()
            })
            .expect("image kind should render");
            assert_eq!(out.mime_type, "image/png");
            assert!(
                out.bytes.starts_with(&[0x89, b'P', b'N', b'G']),
                "image kind '{kind}' did not produce PNG signature"
            );
        }
    }

    #[test]
    fn generate_images_supports_jpeg_and_batch_count() {
        let outputs = generate_images(&FakeImageRequest {
            image_type: "gradient".into(),
            width: 64,
            height: 64,
            image_format: "jpeg".into(),
            quality: 80,
            count: 3,
            ..FakeImageRequest::default()
        })
        .expect("jpeg batch");
        assert_eq!(outputs.len(), 3);
        for out in outputs {
            assert_eq!(out.mime_type, "image/jpeg");
            assert!(
                out.bytes.starts_with(&[0xFF, 0xD8]),
                "expected JPEG SOI header"
            );
        }
    }

    fn asked(
        kind: &str,
        args: serde_json::Value,
    ) -> Result<FakeImageRequest, crate::FerrimockError> {
        let args = serde_json::from_value(args).unwrap();
        request_from(Some(kind), &args)
    }

    #[test]
    fn every_style_is_drawn_in_every_format() {
        for (kind, styles) in pictures::KINDS {
            for style in styles
                .iter()
                .map(|style| Some((*style).to_string()))
                .chain([None])
            {
                let picture = generate_one(&FakeImageRequest {
                    image_type: (*kind).to_string(),
                    style: style.clone(),
                    width: 97,
                    height: 61,
                    ..FakeImageRequest::default()
                });
                let picture = picture.unwrap();
                let read = image::load_from_memory(&picture.bytes).unwrap();
                assert_eq!((read.width(), read.height()), (97, 61), "{kind} {style:?}");
            }
        }
        for (format, media) in IMAGE_FORMATS {
            let request =
                asked("logo", serde_json::json!({ "format": format, "size": 48 })).unwrap();
            let picture = generate_one(&request).unwrap();
            assert_eq!(picture.mime_type, media);
            if format == "svg" {
                assert!(
                    String::from_utf8(picture.bytes)
                        .unwrap()
                        .starts_with("<svg ")
                );
            } else {
                let read = image::load_from_memory(&picture.bytes).unwrap();
                assert_eq!((read.width(), read.height()), (48, 48), "{format}");
            }
        }
    }

    #[test]
    fn a_chart_shows_the_numbers_it_was_given() {
        let request = asked(
            "chart",
            serde_json::json!({
                "style": "donut", "title": "Orders & returns", "format": "svg",
                "data": { "Lisbon": 30, "Porto": 10 },
            }),
        );
        let picture = generate_one(&request.unwrap()).unwrap();
        let svg = String::from_utf8(picture.bytes).unwrap();
        for said in [
            "Orders &amp; returns",
            "Lisbon",
            "75%",
            "Porto",
            "25%",
            ">40<",
        ] {
            assert!(svg.contains(said), "{said} is not in {svg}");
        }
    }

    #[test]
    fn the_same_name_has_the_same_face() {
        let face = |name: &str| {
            let request = asked("person", serde_json::json!({ "text": name, "size": 64 }));
            generate_one(&request.unwrap()).unwrap().bytes
        };
        assert_eq!(face("Ada"), face("Ada"));
        assert_ne!(face("Ada"), face("Grace"));
    }

    #[test]
    fn one_side_gives_the_other() {
        assert_eq!(size_of("photo", Some(400), None), (400, 300));
        assert_eq!(size_of("photo", None, Some(1200)), (1600, 1200));
        assert_eq!(size_of("photo", Some(5), Some(9)), (5, 9));
    }

    #[test]
    fn what_there_is_no_such_thing_of_is_said() {
        let of = |kind: &str, args: serde_json::Value| {
            let made = asked(kind, args).and_then(|request| generate_one(&request));
            made.unwrap_err().to_string()
        };
        assert!(of("photo", serde_json::json!({ "style": "moon" })).contains("mountains"));
        assert!(of("photo", serde_json::json!({ "colour": 3 })).contains("colour"));
        assert!(of("hologram", serde_json::json!({})).contains("screenshot"));
        assert!(of("photo", serde_json::json!({ "format": "psd" })).contains("webp"));
        assert!(of("photo", serde_json::json!({ "width": 4_000_000 })).contains("10000"));
    }
}
