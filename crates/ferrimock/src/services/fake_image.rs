//! Fake image generation service — single source of truth for all 21 procedural image kinds.

use base64::Engine as _;

/// Every supported procedural image kind and its short description.
pub const IMAGE_TYPES: [(&str, &str); 21] = [
    ("placeholder", "size label on a flat panel"),
    ("avatar", "initials on a coloured disc"),
    ("gradient", "two-stop linear gradient"),
    ("mesh", "four-corner gradient mesh"),
    ("checkerboard", "alternating squares"),
    ("noise", "per-pixel noise, grey or coloured"),
    ("stripes", "banded stripes"),
    ("text", "centred text on a panel"),
    ("solid", "one flat colour"),
    ("plasma", "smooth multi-frequency colour field"),
    ("photo", "landscape: sky, sun and layered hills"),
    ("scan", "a scanned page: ruled text, speckle, vignette"),
    ("chart", "bar, line or area chart"),
    ("qr", "QR-shaped module matrix with finders"),
    ("barcode", "Code 128-shaped bars and a number"),
    ("identicon", "symmetric block avatar from a seed"),
    ("screenshot", "window chrome, sidebar and cards"),
    ("heatmap", "cell grid over a blue-to-red ramp"),
    ("waveform", "mirrored audio envelope"),
    ("map", "abstract streets, blocks and a river"),
    ("blueprint", "technical drawing on grid paper"),
];

/// Input for generating a single fake image (backward-compatible subset).
#[derive(Debug, Clone)]
pub struct FakeImageInput {
    /// Image type: any of the 21 kinds listed in [`IMAGE_TYPES`].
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

/// Full fake image generation request covering all 21 image kinds, per-kind
/// tuning parameters, output format/quality, and batch count.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct FakeImageRequest {
    /// Image kind: any of the 21 kinds listed in [`IMAGE_TYPES`].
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
    use crate::fake_data::*;

    let width = request.width;
    let height = request.height;
    let bg_color = request.bg_color.as_deref();
    let text_color = request.text_color.as_deref();
    let text = request.text.as_deref();
    let direction = request.direction.as_str();
    let colored = request.colored;

    let base64_data = match request.image_type.to_ascii_lowercase().as_str() {
        "placeholder" => {
            let display_text = text.map_or_else(|| format!("{width}x{height}"), String::from);
            fake_placeholder(
                Some(width),
                Some(height),
                Some(&display_text),
                bg_color,
                text_color,
            )
        }
        "avatar" => {
            let init = request.initials.as_deref().unwrap_or("??");
            fake_avatar(Some(init), Some(width), bg_color, text_color)
        }
        "gradient" => {
            let start = request.start_color.as_deref().unwrap_or("#FF0000");
            let end = request.end_color.as_deref().unwrap_or("#0000FF");
            fake_image_gradient(
                Some(width),
                Some(height),
                Some(start),
                Some(end),
                Some(direction),
            )
        }
        "checkerboard" | "checker" => {
            let c1 = bg_color.unwrap_or("#FFFFFF");
            let c2 = text_color.unwrap_or("#000000");
            fake_image_checkerboard(Some(width), Some(height), Some(c1), Some(c2), Some(20))
        }
        "noise" => fake_image_noise(Some(width), Some(height), Some(colored)),
        "stripes" => {
            let c1 = bg_color.unwrap_or("#FFFFFF");
            let c2 = text_color.unwrap_or("#000000");
            fake_image_stripes(
                Some(width),
                Some(height),
                Some(c1),
                Some(c2),
                Some(20),
                Some(direction),
            )
        }
        "text" => {
            let display_text = text.unwrap_or("Sample Text");
            fake_image_with_text(
                Some(display_text),
                Some(width),
                Some(height),
                bg_color,
                text_color,
                Some(24.0),
            )
        }
        "solid" | "color" => fake_png(Some(width), Some(height), bg_color),
        "mesh" => fake_image_mesh(Some(width), Some(height)),
        "plasma" => fake_image_plasma(Some(width), Some(height), request.octaves, bg_color),
        "photo" => fake_image_photo(Some(width), Some(height)),
        "scan" => fake_image_scan(Some(width), Some(height), request.cells),
        "chart" => fake_image_chart(
            Some(width),
            Some(height),
            request.kind.as_deref(),
            request.points,
            bg_color,
        ),
        "qr" => fake_image_qr(Some(width.min(height)), request.cells, text)?,
        "barcode" => fake_image_barcode(Some(width), Some(height), request.points, text)?,
        "identicon" => fake_image_identicon(
            request.seed.as_deref(),
            Some(width.min(height)),
            request.cells,
        ),
        "screenshot" => fake_image_screenshot(Some(width), Some(height), Some(request.dark)),
        "heatmap" => fake_image_heatmap(Some(width), Some(height), request.cells, request.rows),
        "waveform" => fake_image_waveform(Some(width), Some(height), bg_color),
        "map" => fake_image_map(Some(width), Some(height)),
        "blueprint" => fake_image_blueprint(Some(width), Some(height)),
        other => {
            let names: Vec<&str> = IMAGE_TYPES.iter().map(|(name, _)| *name).collect();
            crate::mp_bail!(
                "Unknown image type {other:?}. Available: {}",
                names.join(", ")
            );
        }
    };

    Ok(base64_data)
}

/// Generate a single image from a full [`FakeImageRequest`], applying PNG/JPEG
/// encoding as requested.
pub fn generate_one(request: &FakeImageRequest) -> Result<FakeImageOutput, crate::FerrimockError> {
    let png_base64 = render_png_base64(request)?;
    let fmt = request.image_format.to_ascii_lowercase();
    let is_jpeg = fmt == "jpeg" || fmt == "jpg";

    let final_base64 = if is_jpeg {
        crate::fake_data::png_to_jpeg(&png_base64, Some(request.quality))
    } else {
        png_base64
    };

    let bytes = base64::engine::general_purpose::STANDARD
        .decode(&final_base64)
        .map_err(|e| crate::mp_err!("Failed to decode image: {e}"))?;

    let mime_type = if is_jpeg {
        "image/jpeg".into()
    } else {
        "image/png".into()
    };

    Ok(FakeImageOutput {
        base64: final_base64,
        mime_type,
        bytes,
    })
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
    fn all_21_image_kinds_render_valid_png_bytes() {
        assert_eq!(IMAGE_TYPES.len(), 21);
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
}
