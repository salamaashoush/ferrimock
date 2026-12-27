//! What a document is made of where there is no page to lay it out on.
//!
//! The presets describe a document in [`Block`]s that a PDF draws to the point.
//! A word processor, a browser or a book reader lays out by itself, and knows
//! fewer things: here a block becomes one or some of those.

use base64::Engine as _;

use crate::fake_data::pdf::{Align, Block, Chart, ChartKind, Doc, Rgb};
use crate::fake_data::pictures;

#[derive(Debug, Clone, Copy)]
pub(super) struct Look {
    pub size: f64,
    pub bold: bool,
    pub italic: bool,
    pub color: Rgb,
    pub align: Align,
}

impl Look {
    pub const PLAIN: Self = Self {
        size: 10.5,
        bold: false,
        italic: false,
        color: Rgb::TEXT,
        align: Align::Left,
    };

    pub const NOTE: Self = Self {
        size: 9.0,
        color: Rgb::MUTED,
        ..Self::PLAIN
    };
}

#[derive(Debug, Clone, Default)]
pub(super) struct Grid {
    pub headers: Vec<String>,
    pub rows: Vec<Vec<String>>,
    pub align: Vec<Align>,
    /// What share of the width each column has.
    pub shares: Vec<f64>,
    /// Without lines, such as a list of labels with their values.
    pub is_bare: bool,
    pub has_labels: bool,
}

impl Grid {
    pub fn align_of(&self, column: usize) -> Align {
        self.align.get(column).copied().unwrap_or_default()
    }
}

#[derive(Debug, Clone)]
pub(super) enum Piece {
    Heading {
        text: String,
        level: u8,
    },
    Text {
        text: String,
        look: Look,
    },
    List {
        items: Vec<String>,
        ordered: bool,
    },
    Table(Grid),
    Panel {
        title: Option<String>,
        text: String,
        tint: Rgb,
    },
    Picture {
        png: Vec<u8>,
        /// In points.
        size: (f64, f64),
        align: Align,
        caption: Option<String>,
    },
    Rule,
    Break,
}

fn labelled(rows: Vec<Vec<String>>) -> Grid {
    Grid {
        rows,
        shares: vec![0.32, 0.68],
        is_bare: true,
        has_labels: true,
        ..Grid::default()
    }
}

fn drawn(chart: &Chart, width: f64) -> Option<Piece> {
    let wanted = pictures::Wanted {
        width: 1200,
        height: (1200.0 * (chart.height + 30.0) / width).round() as u32,
        title: chart.title.clone(),
        color: Some(chart.accent.bytes()),
        style: Some(
            match chart.kind {
                ChartKind::Bar => "bar",
                ChartKind::Line => "line",
                ChartKind::Pie => "pie",
                ChartKind::Area => "area",
            }
            .into(),
        ),
        values: chart.values.clone(),
        labels: chart.labels.clone(),
        ..pictures::Wanted::default()
    };
    let picture = pictures::draw("chart", &wanted)?.pixels();
    let mut png = std::io::Cursor::new(Vec::new());
    picture.write_to(&mut png, image::ImageFormat::Png).ok()?;
    Some(Piece::Picture {
        png: png.into_inner(),
        size: (width, chart.height + 30.0),
        align: Align::Left,
        caption: None,
    })
}

pub(super) fn pieces(doc: &Doc) -> Vec<Piece> {
    let width = doc.geometry.body_width();
    let mut out: Vec<Piece> = Vec::new();
    for block in &doc.blocks {
        match block {
            Block::Heading { text, level } => out.push(Piece::Heading {
                text: text.clone(),
                level: (*level).clamp(1, 3),
            }),
            Block::Paragraph(text) | Block::Line(text) | Block::Columns { text, .. } => {
                out.push(Piece::Text {
                    text: text.clone(),
                    look: Look::PLAIN,
                });
            }
            Block::Styled {
                text,
                face,
                size,
                color,
                align,
            } => out.push(Piece::Text {
                text: text.clone(),
                look: Look {
                    size: *size,
                    bold: face.bold,
                    italic: face.italic,
                    color: *color,
                    align: *align,
                },
            }),
            Block::List { items, ordered } => out.push(Piece::List {
                items: items.clone(),
                ordered: *ordered,
            }),
            Block::KeyValues(pairs) => out.push(Piece::Table(labelled(
                pairs
                    .iter()
                    .map(|(label, value)| vec![label.clone(), value.clone()])
                    .collect(),
            ))),
            Block::Table(table) => {
                let columns = table.column_count();
                out.push(Piece::Table(Grid {
                    headers: table.headers.clone(),
                    rows: table.rows.clone(),
                    align: (0..columns).map(|column| table.alignment(column)).collect(),
                    shares: table.column_widths(1.0),
                    is_bare: !table.grid,
                    has_labels: false,
                }));
            }
            Block::Image {
                png_base64,
                width: wide,
                align,
                caption,
            } => {
                let png = base64::engine::general_purpose::STANDARD.decode(png_base64);
                let Ok(png) = png else { continue };
                let Some((across, down)) = pixels(&png) else {
                    continue;
                };
                let wide = wide.min(width);
                out.push(Piece::Picture {
                    size: (wide, wide * f64::from(down) / f64::from(across.max(1))),
                    png,
                    align: *align,
                    caption: caption.clone(),
                });
            }
            Block::Rule => out.push(Piece::Rule),
            Block::Callout { title, body, tint } => out.push(Piece::Panel {
                title: title.clone(),
                text: body.clone(),
                tint: *tint,
            }),
            Block::Signature(names) => {
                for name in names {
                    out.push(Piece::Text {
                        text: String::new(),
                        look: Look::PLAIN,
                    });
                    out.push(Piece::Text {
                        text: "_".repeat(38),
                        look: Look::PLAIN,
                    });
                    out.push(Piece::Text {
                        text: name.clone(),
                        look: Look::NOTE,
                    });
                }
            }
            Block::Field { label, value } => {
                let value = if value.is_empty() {
                    "_".repeat(38)
                } else {
                    value.clone()
                };
                let row = vec![label.clone(), value];
                match out.last_mut() {
                    Some(Piece::Table(grid)) if grid.has_labels => grid.rows.push(row),
                    _ => out.push(Piece::Table(labelled(vec![row]))),
                }
            }
            Block::Check(text) => out.push(Piece::Text {
                text: format!("\u{2610} {text}"),
                look: Look::PLAIN,
            }),
            Block::Chart(chart) => out.extend(drawn(chart, width)),
            Block::Spacer(height) => {
                if *height >= 20.0 {
                    out.push(Piece::Text {
                        text: String::new(),
                        look: Look::PLAIN,
                    });
                }
            }
            Block::PageBreak => out.push(Piece::Break),
        }
    }
    out
}

/// The size of a PNG, which is written at its start.
pub(super) fn pixels(png: &[u8]) -> Option<(u32, u32)> {
    let of = |at: usize| Some(u32::from_be_bytes(png.get(at..at + 4)?.try_into().ok()?));
    Some((of(16)?, of(20)?))
}

/// Text for XML, without the control characters that it has no place for.
pub(super) fn xml(text: &str) -> String {
    let kept: String = text
        .chars()
        .filter(|c| !c.is_control() || matches!(c, '\n' | '\t'))
        .collect();
    crate::fake_data::canvas::escaped(&kept)
}

pub(super) fn hex(color: Rgb) -> String {
    let [red, green, blue] = color.bytes();
    format!("{red:02X}{green:02X}{blue:02X}")
}
