//! Fake PDF generation CLI wrapper.
//!
//! All presets, composition parsing, and rendering live in [`ferrimock::services::fake_pdf`].

use crate::commands::ui;
use crate::ops::fake::{self, Pdf};
use ferrimock::fake_data::document::PdfSpec;
use ferrimock::services::fake_pdf::FakePdfRequest;

/// Convert CLI/ops [`Pdf`] options into a [`FakePdfRequest`].
pub fn to_service_request(opts: &Pdf) -> FakePdfRequest {
    FakePdfRequest {
        pages: opts.pages,
        text: opts.text.clone(),
        title: opts.title.clone(),
        preset: opts.preset.clone(),
        repeat: opts.repeat,
        paragraphs: opts.paragraphs,
        tables: opts.tables.clone(),
        images: opts.images.clone(),
        charts: opts.charts.clone(),
        lists: opts.lists.clone(),
        key_values: opts.key_values.clone(),
        callouts: opts.callouts,
        columns: opts.columns.clone(),
        page_size: opts.page_size.clone(),
        orientation: opts.orientation.clone(),
        font: opts.font.clone(),
        accent: opts.accent.clone(),
        margin: opts.margin,
        watermark: opts.watermark.clone(),
        header: opts.header.clone(),
        footer: opts.footer.clone(),
        no_page_numbers: opts.no_page_numbers,
        author: opts.author.clone(),
        subject: opts.subject.clone(),
        keywords: opts.keywords.clone(),
        data: opts.data.clone(),
        locale: opts.locale.clone(),
        scanned: opts.scanned,
        password: opts.password.clone(),
        count: opts.count.max(1),
    }
}

/// Validate and build a [`PdfSpec`] from [`Pdf`] options.
pub fn build_spec(opts: &Pdf) -> anyhow::Result<PdfSpec> {
    let request = to_service_request(opts);
    ferrimock::services::fake_pdf::build_spec(&request).map_err(anyhow::Error::from)
}

/// Where the nth document of a batch goes. `%n` in the path is the index, so a
/// batch does not write every document over the same file.
fn output_path(template: &str, index: usize, count: usize) -> String {
    if template.contains("%n") {
        return template.replace(
            "%n",
            &format!("{:0width$}", index + 1, width = width(count)),
        );
    }
    if count == 1 {
        return template.to_string();
    }
    match template.rsplit_once('.') {
        Some((stem, extension)) => format!(
            "{stem}-{:0width$}.{extension}",
            index + 1,
            width = width(count)
        ),
        None => format!("{template}-{:0width$}", index + 1, width = width(count)),
    }
}

/// Digits needed to number a batch, so the paths sort in order.
fn width(count: usize) -> usize {
    count.to_string().len()
}

pub fn generate_fake_pdf(opts: &Pdf) -> anyhow::Result<()> {
    let count = opts.count.max(1);

    if count > 1 && opts.output.is_none() && !opts.base64 && !opts.data_uri {
        anyhow::bail!(
            "--count {count} needs --output, or every document goes to its own temp file"
        );
    }

    let docs = fake::generate_pdfs(opts)?;

    for (index, doc) in docs.iter().enumerate() {
        // Content that does not fit is dropped rather than drawn off the page,
        // so say so: a fixture that silently loses most of its text is worse
        // than one that fails.
        if let Some(first) = doc.overflowed_pages.first() {
            let pages = doc.overflowed_pages.len();
            crate::say!(
                "{}",
                ui::warning(&format!(
                    "A block was too tall for the page on {pages} page(s), first is page {first}. \
                     Shorten it, or use a larger --page-size."
                ))
            );
        }

        if let Some(path) = &opts.output {
            let path = output_path(path, index, count);
            if let Some(parent) = std::path::Path::new(&path).parent()
                && !parent.as_os_str().is_empty()
            {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::write(&path, &doc.bytes)?;
            crate::say!(
                "{}",
                ui::success(&format!(
                    "Saved {} page(s) to {}",
                    doc.pages,
                    ui::path(&path)
                ))
            );

            if opts.open {
                let _ = open::that(&path);
            }
        } else if opts.data_uri {
            println!("data:application/pdf;base64,{}", doc.base64);
        } else if opts.base64 {
            println!("{}", doc.base64);
        } else {
            let temp_path = std::env::temp_dir().join(format!(
                "fake-document-{}.pdf",
                ferrimock::fake_data::fake_short_hash()
            ));
            std::fs::write(&temp_path, &doc.bytes)?;
            println!(
                "{}",
                ui::success(&format!(
                    "Generated {} page(s): {}",
                    doc.pages,
                    ui::path(&temp_path.to_string_lossy())
                ))
            );

            if opts.open {
                let _ = open::that(&temp_path);
            }
        }
    }

    Ok(())
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use ferrimock::services::fake_pdf::{parse_chart, parse_pair};

    #[test]
    fn pairs_parse_both_separators() {
        assert_eq!(parse_pair("6x3", "table").unwrap(), (6, 3));
        assert_eq!(parse_pair("960X280", "image").unwrap(), (960, 280));
    }

    #[test]
    fn a_pair_without_a_separator_is_rejected() {
        assert!(parse_pair("6", "table").is_err());
        assert!(parse_pair("axb", "table").is_err());
    }

    #[test]
    fn a_chart_takes_a_default_point_count() {
        assert_eq!(
            parse_chart("bar").unwrap().0,
            ferrimock::fake_data::pdf::ChartKind::Bar
        );
        assert_eq!(parse_chart("line:12").unwrap().1, 12);
        assert!(parse_chart("spiral:4").is_err());
    }

    #[test]
    fn a_batch_numbers_its_own_paths() {
        assert_eq!(output_path("out/doc.pdf", 0, 1), "out/doc.pdf");
        assert_eq!(output_path("out/doc.pdf", 4, 12), "out/doc-05.pdf");
        assert_eq!(output_path("out/%n-doc.pdf", 0, 9), "out/1-doc.pdf");
        // The old spelling is not magic, so it lands as a literal.
        assert_eq!(output_path("out/{n}.pdf", 0, 1), "out/{n}.pdf");
        assert_eq!(output_path("doc", 2, 3), "doc-3");
    }

    #[test]
    fn every_preset_name_builds_a_spec() {
        for preset in ferrimock::fake_data::document::PdfPreset::ALL {
            let opts = Pdf {
                preset: preset.name().to_string(),
                ..Pdf::default()
            };
            assert!(build_spec(&opts).is_ok(), "{}", preset.name());
        }
    }

    #[test]
    fn a_bad_flag_names_itself() {
        let cases = [
            Pdf {
                page_size: "a9".into(),
                ..Pdf::default()
            },
            Pdf {
                orientation: Some("sideways".into()),
                ..Pdf::default()
            },
            Pdf {
                font: Some("comic".into()),
                ..Pdf::default()
            },
            Pdf {
                accent: Some("blurple".into()),
                ..Pdf::default()
            },
        ];
        for opts in cases {
            assert!(build_spec(&opts).is_err());
        }
    }
}
