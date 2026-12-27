use ferrimock::services::fake_image::{FakeImageRequest, generate_images, size_of};
use napi::bindgen_prelude::*;
use napi_derive::napi;

#[napi(object, namespace = "services")]
#[derive(Default)]
pub struct JsFakeImageInput {
    /// Image kind, such as `photo`, `person`, `product`, `logo`, `screenshot`, `chart`,
    /// `map`, `qr` or `placeholder`; `ferrimock fake list --category image` has them all.
    pub image_type: Option<String>,
    /// Shorthand alias for `imageType`.
    #[napi(js_name = "type")]
    pub kind_type: Option<String>,
    /// Pixels; what suits the kind if left out.
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub bg_color: Option<String>,
    pub text_color: Option<String>,
    pub text: Option<String>,
    pub initials: Option<String>,
    pub start_color: Option<String>,
    pub end_color: Option<String>,
    pub direction: Option<String>,
    /// Output format: `"png"` (default), `"jpeg"`, `"webp"`, `"gif"`, `"bmp"`, `"ico"` or `"svg"`.
    pub image_format: Option<String>,
    /// Shorthand alias for `imageFormat`.
    pub format: Option<String>,
    pub quality: Option<u32>,
    pub colored: Option<bool>,
    /// Detail octaves for `plasma`.
    pub octaves: Option<u32>,
    /// Grid or module count for `qr`, `heatmap`, `identicon`, `scan`.
    pub cells: Option<u32>,
    /// Row count for `heatmap`.
    pub rows: Option<u32>,
    /// The same as `style`.
    pub kind: Option<String>,
    /// Data points for `chart`, digits for `barcode`.
    pub points: Option<u32>,
    /// Seed string for `identicon`.
    pub seed: Option<String>,
    /// Dark chrome for `screenshot`.
    pub dark: Option<bool>,
    /// Which one of its kind: `sea` of a photo, `login` of a screenshot, `donut` of a chart.
    pub style: Option<String>,
    /// Heading of a chart, a screen or a card.
    pub title: Option<String>,
    /// Numbers of a chart (`[3, 5]`, `{ May: 3 }`), or what a document is about.
    #[napi(ts_type = "unknown")]
    pub data: Option<serde_json::Value>,
    /// Number of images to generate (clamped to >= 1).
    pub count: Option<u32>,
}

#[napi(object, namespace = "services")]
pub struct JsFakeImageItem {
    pub base64: String,
    pub mime_type: String,
}

#[napi(object, namespace = "services")]
pub struct JsFakeImageResult {
    pub base64: String,
    pub mime_type: String,
    /// All generated items (`length === Math.max(1, count ?? 1)`).
    pub items: Vec<JsFakeImageItem>,
}

fn build_request(input: JsFakeImageInput) -> FakeImageRequest {
    let defaults = FakeImageRequest::default();
    let quality = input
        .quality
        .map_or(defaults.quality, |q| q.min(u32::from(u8::MAX)) as u8);
    let image_type = input
        .image_type
        .or(input.kind_type)
        .unwrap_or(defaults.image_type);
    let (width, height) = size_of(&image_type, input.width, input.height);
    FakeImageRequest {
        image_type,
        width,
        height,
        bg_color: input.bg_color,
        text_color: input.text_color,
        text: input.text,
        initials: input.initials,
        start_color: input.start_color,
        end_color: input.end_color,
        direction: input.direction.unwrap_or(defaults.direction),
        image_format: input
            .image_format
            .or(input.format)
            .unwrap_or(defaults.image_format),
        quality,
        colored: input.colored.unwrap_or(defaults.colored),
        octaves: input.octaves,
        cells: input.cells,
        rows: input.rows,
        kind: input.kind,
        points: input.points,
        seed: input.seed,
        dark: input.dark.unwrap_or(defaults.dark),
        style: input.style,
        title: input.title,
        data: input.data,
        count: input.count.map_or(defaults.count, |c| (c as usize).max(1)),
    }
}

#[napi(namespace = "services")]
pub fn fake_image(input: Option<JsFakeImageInput>) -> Result<JsFakeImageResult> {
    let req = build_request(input.unwrap_or_default());
    let outputs = generate_images(&req).map_err(|e| Error::from_reason(e.to_string()))?;
    let first = outputs
        .first()
        .ok_or_else(|| Error::from_reason("No image generated"))?;
    let base64 = first.base64.clone();
    let mime_type = first.mime_type.clone();
    let items = outputs
        .into_iter()
        .map(|o| JsFakeImageItem {
            base64: o.base64,
            mime_type: o.mime_type,
        })
        .collect();

    Ok(JsFakeImageResult {
        base64,
        mime_type,
        items,
    })
}

#[napi(namespace = "services")]
pub fn fake_images(input: Option<JsFakeImageInput>) -> Result<Vec<JsFakeImageItem>> {
    let req = build_request(input.unwrap_or_default());
    let outputs = generate_images(&req).map_err(|e| Error::from_reason(e.to_string()))?;
    Ok(outputs
        .into_iter()
        .map(|o| JsFakeImageItem {
            base64: o.base64,
            mime_type: o.mime_type,
        })
        .collect())
}
