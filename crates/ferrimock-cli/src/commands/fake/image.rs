//! Fake image generation CLI wrapper.
//!
//! All 21 image kinds and PNG/JPEG encoding live in [`ferrimock::services::fake_image`].

use crate::commands::ui;
use crate::ops::fake::{self, Image};
use ferrimock::services::fake_image::{FakeImageOutput, FakeImageRequest};

/// Convert CLI/ops [`Image`] options into a [`FakeImageRequest`].
pub fn to_service_request(opts: &Image) -> FakeImageRequest {
    FakeImageRequest {
        image_type: opts.image_type.clone(),
        width: opts.width,
        height: opts.height,
        bg_color: opts.bg_color.clone(),
        text_color: opts.text_color.clone(),
        text: opts.text.clone(),
        initials: opts.initials.clone(),
        start_color: opts.start.clone(),
        end_color: opts.end.clone(),
        direction: opts.direction.clone(),
        image_format: opts.format.clone(),
        quality: opts.quality,
        colored: opts.colored,
        octaves: opts.octaves,
        cells: opts.cells,
        rows: opts.rows,
        kind: opts.kind.clone(),
        points: opts.points,
        seed: opts.seed.clone(),
        dark: opts.dark,
        count: opts.count.max(1),
    }
}

/// Where the nth image of a batch goes. `%n` in the path is the index.
fn output_path(template: &str, index: usize, count: usize) -> String {
    let width = count.to_string().len();
    if template.contains("%n") {
        return template.replace("%n", &format!("{:0width$}", index + 1));
    }
    if count == 1 {
        return template.to_string();
    }
    match template.rsplit_once('.') {
        Some((stem, extension)) => format!("{stem}-{:0width$}.{extension}", index + 1),
        None => format!("{template}-{:0width$}", index + 1),
    }
}

/// Render one image of the requested type as base64 PNG.
pub fn render(opts: &Image) -> anyhow::Result<String> {
    let request = to_service_request(opts);
    ferrimock::services::fake_image::render_png_base64(&request).map_err(anyhow::Error::from)
}

/// Generate a fake image, or a batch of them, and write/print/open the outputs.
pub fn generate_fake_image(opts: &Image) -> anyhow::Result<()> {
    let count = opts.count.max(1);
    if count > 1 && opts.output.is_none() && !opts.base64 && !opts.data_uri {
        anyhow::bail!("--count {count} needs --output, or every image goes to its own temp file");
    }

    let images = fake::generate_images(opts)?;
    for (index, img) in images.iter().enumerate() {
        emit_one(opts, img, index, count)?;
    }
    Ok(())
}

fn emit_one(
    opts: &Image,
    img: &FakeImageOutput,
    index: usize,
    count: usize,
) -> anyhow::Result<()> {
    if let Some(path) = opts.output.as_deref() {
        let path = output_path(path, index, count);
        if let Some(parent) = std::path::Path::new(&path).parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(&path, &img.bytes)?;
        crate::say!("{}", ui::success(&format!("Saved to {}", ui::path(&path))));

        if opts.open {
            let _ = open::that(&path);
        }
    } else if opts.data_uri {
        println!("data:{};base64,{}", img.mime_type, img.base64);
    } else if opts.base64 {
        println!("{}", img.base64);
    } else {
        let ext = if img.mime_type == "image/jpeg" {
            "jpg"
        } else {
            "png"
        };
        let temp_path = std::env::temp_dir().join(format!(
            "fake-image-{}.{}",
            ferrimock::fake_data::fake_short_hash(),
            ext
        ));
        std::fs::write(&temp_path, &img.bytes)?;
        println!(
            "{}",
            ui::success(&format!(
                "Generated: {}",
                ui::path(&temp_path.to_string_lossy())
            ))
        );

        if opts.open {
            let _ = open::that(&temp_path);
        }
    }

    Ok(())
}
