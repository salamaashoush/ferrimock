//! Word, OpenDocument and PowerPoint files, which are XML in a zip.

// `mul_add` hides where a line of a slide goes, and is no more right about it.
#![allow(clippy::suboptimal_flops)]

use std::fmt::Write as _;

use jiff::civil::Date;

use super::pieces::{Grid, Look, Piece, hex, pieces, xml};
use super::zip::Zip;
use crate::fake_data::pdf::{Align, Doc, Rgb};

const HEAD: &str = "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n";
const RELATION: &str = "http://schemas.openxmlformats.org/officeDocument/2006/relationships";
/// English metric units, of which a point has as many.
const EMU: f64 = 12_700.0;

fn emu(points: f64) -> i64 {
    (points * EMU).round() as i64
}

/// The files that every Office document has: who wrote it, and where it starts.
pub(super) fn envelope(
    zip: &mut Zip,
    main: (&str, &str),
    types: &str,
    doc: &[(&str, &str)],
    day: Date,
) {
    let (path, media) = main;
    zip.add(
        "[Content_Types].xml",
        format!(
            "{HEAD}<Types xmlns=\"http://schemas.openxmlformats.org/package/2006/content-types\">\
             <Default Extension=\"rels\" ContentType=\"application/vnd.openxmlformats-package.relationships+xml\"/>\
             <Default Extension=\"xml\" ContentType=\"application/xml\"/>\
             <Default Extension=\"png\" ContentType=\"image/png\"/>\
             <Override PartName=\"/{path}\" ContentType=\"{media}\"/>\
             <Override PartName=\"/docProps/core.xml\" ContentType=\"application/vnd.openxmlformats-package.core-properties+xml\"/>\
             {types}</Types>"
        ),
    );
    zip.add(
        "_rels/.rels",
        format!(
            "{HEAD}<Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\">\
             <Relationship Id=\"rId1\" Type=\"{RELATION}/officeDocument\" Target=\"{path}\"/>\
             <Relationship Id=\"rId2\" Type=\"http://schemas.openxmlformats.org/package/2006/relationships/metadata/core-properties\" Target=\"docProps/core.xml\"/>\
             </Relationships>"
        ),
    );
    let mut said = String::new();
    for (name, value) in doc.iter().filter(|(_, value)| !value.is_empty()) {
        let _ = write!(said, "<{name}>{}</{name}>", xml(value));
    }
    zip.add(
        "docProps/core.xml",
        format!(
            "{HEAD}<cp:coreProperties xmlns:cp=\"http://schemas.openxmlformats.org/package/2006/metadata/core-properties\" xmlns:dc=\"http://purl.org/dc/elements/1.1/\" xmlns:dcterms=\"http://purl.org/dc/terms/\" xmlns:xsi=\"http://www.w3.org/2001/XMLSchema-instance\">\
             {said}<dcterms:created xsi:type=\"dcterms:W3CDTF\">{day}T09:00:00Z</dcterms:created><dcterms:modified xsi:type=\"dcterms:W3CDTF\">{day}T09:00:00Z</dcterms:modified></cp:coreProperties>"
        ),
    );
}

pub(super) fn relations(held: &[(String, &str, String)]) -> String {
    let mut out = format!(
        "{HEAD}<Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\">"
    );
    for (id, kind, target) in held {
        let _ = write!(
            out,
            "<Relationship Id=\"{id}\" Type=\"{RELATION}/{kind}\" Target=\"{target}\"/>"
        );
    }
    out.push_str("</Relationships>");
    out
}

fn properties(doc: &Doc) -> [(&'static str, &str); 4] {
    [
        ("dc:title", &doc.meta.title),
        ("dc:creator", &doc.meta.author),
        ("dc:subject", &doc.meta.subject),
        ("cp:keywords", &doc.meta.keywords),
    ]
    .map(|(name, held)| (name, held.as_deref().unwrap_or_default()))
}

// ----- Word -----

const fn word_side(align: Align) -> &'static str {
    match align {
        Align::Left => "left",
        Align::Center => "center",
        Align::Right => "right",
    }
}

fn word_run(text: &str, look: Look) -> String {
    let mut marks = String::new();
    if look.bold {
        marks.push_str("<w:b/>");
    }
    if look.italic {
        marks.push_str("<w:i/>");
    }
    if look.color != Look::PLAIN.color {
        let _ = write!(marks, "<w:color w:val=\"{}\"/>", hex(look.color));
    }
    if (look.size - Look::PLAIN.size).abs() > 0.1 {
        let _ = write!(marks, "<w:sz w:val=\"{:.0}\"/>", look.size * 2.0);
    }
    format!(
        "<w:r><w:rPr>{marks}</w:rPr><w:t xml:space=\"preserve\">{}</w:t></w:r>",
        xml(text)
    )
}

fn word_table(grid: &Grid, width: f64, head: &str) -> String {
    let twips = |points: f64| (points * 20.0).round() as i64;
    let mut out = String::from("<w:tbl><w:tblPr>");
    let _ = write!(out, "<w:tblW w:w=\"{}\" w:type=\"dxa\"/>", twips(width));
    if !grid.is_bare {
        out.push_str("<w:tblBorders>");
        for side in ["top", "left", "bottom", "right", "insideH", "insideV"] {
            let _ = write!(
                out,
                "<w:{side} w:val=\"single\" w:sz=\"4\" w:space=\"0\" w:color=\"BFBFBF\"/>"
            );
        }
        out.push_str("</w:tblBorders>");
    }
    out.push_str("<w:tblLayout w:type=\"fixed\"/><w:tblCellMar><w:top w:w=\"50\" w:type=\"dxa\"/><w:left w:w=\"90\" w:type=\"dxa\"/><w:bottom w:w=\"50\" w:type=\"dxa\"/><w:right w:w=\"90\" w:type=\"dxa\"/></w:tblCellMar></w:tblPr><w:tblGrid>");
    for share in &grid.shares {
        let _ = write!(out, "<w:gridCol w:w=\"{}\"/>", twips(share * width));
    }
    out.push_str("</w:tblGrid>");
    let mut row = |cells: &[String], is_head: bool| {
        out.push_str("<w:tr><w:trPr><w:cantSplit/>");
        if is_head {
            out.push_str("<w:tblHeader/>");
        }
        out.push_str("</w:trPr>");
        for (at, share) in grid.shares.iter().enumerate() {
            let _ = write!(
                out,
                "<w:tc><w:tcPr><w:tcW w:w=\"{}\" w:type=\"dxa\"/>",
                twips(share * width)
            );
            if is_head {
                let _ = write!(
                    out,
                    "<w:shd w:val=\"clear\" w:color=\"auto\" w:fill=\"{head}\"/>"
                );
            }
            let is_label = grid.has_labels && at == 0;
            let look = Look {
                bold: is_head || is_label,
                size: if grid.has_labels { 10.5 } else { 9.5 },
                color: if is_label { Rgb::MUTED } else { Rgb::TEXT },
                ..Look::PLAIN
            };
            let _ = write!(
                out,
                "</w:tcPr><w:p><w:pPr><w:spacing w:after=\"0\"/><w:jc w:val=\"{}\"/></w:pPr>{}</w:p></w:tc>",
                word_side(grid.align_of(at)),
                word_run(cells.get(at).map_or("", String::as_str), look)
            );
        }
        out.push_str("</w:tr>");
    };
    if !grid.headers.is_empty() {
        row(&grid.headers, true);
    }
    for cells in &grid.rows {
        row(cells, false);
    }
    // Two tables with nothing between them would be one.
    out.push_str("</w:tbl><w:p><w:pPr><w:spacing w:after=\"60\"/></w:pPr></w:p>");
    out
}

pub(super) fn docx(doc: &Doc, day: Date) -> Vec<u8> {
    let mut zip = Zip::new(day);
    let accent = hex(doc.accent);
    let head = hex(doc.accent.tint(0.82));
    let width = doc.geometry.body_width();
    let mut links = vec![
        ("rId1".to_string(), "styles", "styles.xml".to_string()),
        ("rId2".to_string(), "numbering", "numbering.xml".to_string()),
        ("rId3".to_string(), "header", "header1.xml".to_string()),
        ("rId4".to_string(), "footer", "footer1.xml".to_string()),
    ];
    let mut body = String::new();
    let mut lists = Vec::new();
    let mut pictures = 0;
    for piece in pieces(doc) {
        match piece {
            Piece::Heading { text, level } => {
                let _ = write!(
                    body,
                    "<w:p><w:pPr><w:pStyle w:val=\"Heading{level}\"/></w:pPr><w:r><w:t xml:space=\"preserve\">{}</w:t></w:r></w:p>",
                    xml(&text)
                );
            }
            Piece::Text { text, look } => {
                let _ = write!(
                    body,
                    "<w:p><w:pPr><w:jc w:val=\"{}\"/></w:pPr>{}</w:p>",
                    word_side(look.align),
                    word_run(&text, look)
                );
            }
            Piece::List { items, ordered } => {
                // Every list counts for itself, so that each starts at one.
                lists.push(ordered);
                for item in items {
                    let _ = write!(
                        body,
                        "<w:p><w:pPr><w:numPr><w:ilvl w:val=\"0\"/><w:numId w:val=\"{}\"/></w:numPr><w:spacing w:after=\"40\"/></w:pPr>{}</w:p>",
                        lists.len(),
                        word_run(&item, Look::PLAIN)
                    );
                }
            }
            Piece::Table(grid) => body.push_str(&word_table(&grid, width, &head)),
            Piece::Panel { title, text, tint } => {
                let mut runs = String::new();
                if let Some(title) = title {
                    let bold = Look {
                        bold: true,
                        ..Look::PLAIN
                    };
                    let _ = write!(runs, "{}<w:r><w:br/></w:r>", word_run(&title, bold));
                }
                runs.push_str(&word_run(&text, Look::PLAIN));
                let _ = write!(
                    body,
                    "<w:p><w:pPr><w:shd w:val=\"clear\" w:color=\"auto\" w:fill=\"{}\"/><w:spacing w:before=\"120\" w:after=\"160\"/><w:ind w:left=\"120\" w:right=\"120\"/></w:pPr>{runs}</w:p>",
                    hex(tint)
                );
            }
            Piece::Picture {
                png,
                size,
                align,
                caption,
            } => {
                pictures += 1;
                zip.store(&format!("word/media/image{pictures}.png"), &png);
                let id = format!("rIdPicture{pictures}");
                links.push((id.clone(), "image", format!("media/image{pictures}.png")));
                let said = xml(caption.as_deref().unwrap_or_default());
                let (wide, high) = (emu(size.0), emu(size.1));
                let _ = write!(
                    body,
                    "<w:p><w:pPr><w:jc w:val=\"{}\"/></w:pPr><w:r><w:drawing><wp:inline distT=\"0\" distB=\"0\" distL=\"0\" distR=\"0\"><wp:extent cx=\"{wide}\" cy=\"{high}\"/><wp:docPr id=\"{pictures}\" name=\"Picture {pictures}\" descr=\"{said}\"/><a:graphic xmlns:a=\"http://schemas.openxmlformats.org/drawingml/2006/main\"><a:graphicData uri=\"http://schemas.openxmlformats.org/drawingml/2006/picture\"><pic:pic xmlns:pic=\"http://schemas.openxmlformats.org/drawingml/2006/picture\"><pic:nvPicPr><pic:cNvPr id=\"{pictures}\" name=\"image{pictures}.png\"/><pic:cNvPicPr/></pic:nvPicPr><pic:blipFill><a:blip r:embed=\"{id}\"/><a:stretch><a:fillRect/></a:stretch></pic:blipFill><pic:spPr><a:xfrm><a:off x=\"0\" y=\"0\"/><a:ext cx=\"{wide}\" cy=\"{high}\"/></a:xfrm><a:prstGeom prst=\"rect\"><a:avLst/></a:prstGeom></pic:spPr></pic:pic></a:graphicData></a:graphic></wp:inline></w:drawing></w:r></w:p>",
                    word_side(align)
                );
                if let Some(caption) = caption {
                    let look = Look {
                        italic: true,
                        align,
                        ..Look::NOTE
                    };
                    let _ = write!(
                        body,
                        "<w:p><w:pPr><w:jc w:val=\"{}\"/></w:pPr>{}</w:p>",
                        word_side(align),
                        word_run(&caption, look)
                    );
                }
            }
            Piece::Rule => body.push_str("<w:p><w:pPr><w:pBdr><w:bottom w:val=\"single\" w:sz=\"4\" w:space=\"1\" w:color=\"BFBFBF\"/></w:pBdr></w:pPr></w:p>"),
            Piece::Break => body.push_str("<w:p><w:r><w:br w:type=\"page\"/></w:r></w:p>"),
        }
    }

    let twips = |points: f64| (points * 20.0).round() as i64;
    let geometry = doc.geometry;
    let spaces = format!(
        "xmlns:w=\"http://schemas.openxmlformats.org/wordprocessingml/2006/main\" xmlns:r=\"{RELATION}\" xmlns:wp=\"http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing\""
    );
    let lying = if geometry.width > geometry.height {
        " w:orient=\"landscape\""
    } else {
        ""
    };
    let kind = "application/vnd.openxmlformats-officedocument.wordprocessingml";
    envelope(
        &mut zip,
        ("word/document.xml", &format!("{kind}.document.main+xml")),
        &["styles", "numbering", "header", "footer"]
            .map(|part| {
                let file = if matches!(part, "header" | "footer") {
                    format!("{part}1")
                } else {
                    part.to_string()
                };
                format!(
                    "<Override PartName=\"/word/{file}.xml\" ContentType=\"{kind}.{part}+xml\"/>"
                )
            })
            .concat(),
        &properties(doc),
        day,
    );
    zip.add(
        "word/document.xml",
        format!(
            "{HEAD}<w:document {spaces}><w:body>{body}<w:sectPr><w:headerReference w:type=\"default\" r:id=\"rId3\"/><w:footerReference w:type=\"default\" r:id=\"rId4\"/><w:pgSz w:w=\"{}\" w:h=\"{}\"{lying}/><w:pgMar w:top=\"{m}\" w:right=\"{m}\" w:bottom=\"{m}\" w:left=\"{m}\" w:header=\"500\" w:footer=\"500\" w:gutter=\"0\"/></w:sectPr></w:body></w:document>",
            twips(geometry.width),
            twips(geometry.height),
            m = twips(geometry.margin)
        ),
    );
    zip.add("word/_rels/document.xml.rels", relations(&links));

    let mut styles = format!(
        "{HEAD}<w:styles {spaces}><w:docDefaults><w:rPrDefault><w:rPr><w:rFonts w:ascii=\"Calibri\" w:hAnsi=\"Calibri\" w:cs=\"Calibri\"/><w:sz w:val=\"21\"/></w:rPr></w:rPrDefault><w:pPrDefault><w:pPr><w:spacing w:after=\"100\" w:line=\"264\" w:lineRule=\"auto\"/></w:pPr></w:pPrDefault></w:docDefaults><w:style w:type=\"paragraph\" w:default=\"1\" w:styleId=\"Normal\"><w:name w:val=\"Normal\"/></w:style>"
    );
    for (level, size) in [(1, 38), (2, 28), (3, 24)] {
        let color = if level < 3 { accent.as_str() } else { "1A1A1A" };
        let _ = write!(
            styles,
            "<w:style w:type=\"paragraph\" w:styleId=\"Heading{level}\"><w:name w:val=\"heading {level}\"/><w:basedOn w:val=\"Normal\"/><w:next w:val=\"Normal\"/><w:qFormat/><w:pPr><w:keepNext/><w:spacing w:before=\"220\" w:after=\"90\"/><w:outlineLvl w:val=\"{}\"/></w:pPr><w:rPr><w:b/><w:color w:val=\"{color}\"/><w:sz w:val=\"{size}\"/></w:rPr></w:style>",
            level - 1
        );
    }
    styles.push_str("</w:styles>");
    zip.add("word/styles.xml", styles);

    let mut numbering = format!("{HEAD}<w:numbering {spaces}>");
    for (id, format, mark) in [(0, "bullet", "\u{2022}"), (1, "decimal", "%1.")] {
        let _ = write!(
            numbering,
            "<w:abstractNum w:abstractNumId=\"{id}\"><w:multiLevelType w:val=\"singleLevel\"/><w:lvl w:ilvl=\"0\"><w:start w:val=\"1\"/><w:numFmt w:val=\"{format}\"/><w:lvlText w:val=\"{mark}\"/><w:lvlJc w:val=\"left\"/><w:pPr><w:ind w:left=\"440\" w:hanging=\"320\"/></w:pPr></w:lvl></w:abstractNum>"
        );
    }
    for (at, ordered) in lists.iter().enumerate() {
        let _ = write!(
            numbering,
            "<w:num w:numId=\"{}\"><w:abstractNumId w:val=\"{}\"/><w:lvlOverride w:ilvl=\"0\"><w:startOverride w:val=\"1\"/></w:lvlOverride></w:num>",
            at + 1,
            u8::from(*ordered)
        );
    }
    numbering.push_str("</w:numbering>");
    zip.add("word/numbering.xml", numbering);

    let header = word_run(doc.header.as_deref().unwrap_or_default(), Look::NOTE);
    zip.add(
        "word/header1.xml",
        format!("{HEAD}<w:hdr {spaces}><w:p>{header}</w:p></w:hdr>"),
    );
    let mut footer = word_run(doc.footer.as_deref().unwrap_or_default(), Look::NOTE);
    if doc.page_numbers {
        footer.push_str("<w:r><w:tab/></w:r>");
        footer.push_str(&word_run("Page ", Look::NOTE));
        let _ = write!(
            footer,
            "<w:fldSimple w:instr=\" PAGE \">{}</w:fldSimple>",
            word_run("1", Look::NOTE)
        );
    }
    zip.add(
        "word/footer1.xml",
        format!(
            "{HEAD}<w:ftr {spaces}><w:p><w:pPr><w:tabs><w:tab w:val=\"right\" w:pos=\"{}\"/></w:tabs></w:pPr>{footer}</w:p></w:ftr>",
            twips(width)
        ),
    );
    zip.finish()
}

// ----- OpenDocument -----

pub(super) fn odt(doc: &Doc, day: Date) -> Vec<u8> {
    let mut zip = Zip::new(day);
    let media = "application/vnd.oasis.opendocument.text";
    zip.store("mimetype", media);
    let (accent, head) = (hex(doc.accent), hex(doc.accent.tint(0.82)));
    let width = doc.geometry.body_width();
    let mut styles = String::new();
    let mut body = String::new();
    let mut manifest = String::new();
    let mut count = 0;
    let mut style = |family: &str, inside: &str| {
        count += 1;
        let _ = write!(
            styles,
            "<style:style style:name=\"S{count}\" style:family=\"{family}\">{inside}</style:style>"
        );
        format!("S{count}")
    };
    let of_look = |look: Look| {
        format!(
            "<style:paragraph-properties fo:text-align=\"{}\" fo:margin-bottom=\"4pt\"/><style:text-properties fo:font-size=\"{}pt\" fo:font-weight=\"{}\" fo:font-style=\"{}\"{}/>",
            match look.align {
                Align::Left => "start",
                Align::Center => "center",
                Align::Right => "end",
            },
            look.size,
            if look.bold { "bold" } else { "normal" },
            if look.italic { "italic" } else { "normal" },
            if look.color == Look::PLAIN.color {
                String::new()
            } else {
                format!(" fo:color=\"#{}\"", hex(look.color))
            }
        )
    };
    let titles: Vec<String> = [(19, accent.as_str()), (14, &accent), (12, "444444")]
        .iter()
        .map(|(size, color)| {
            style("paragraph", &format!("<style:paragraph-properties fo:margin-top=\"10pt\" fo:margin-bottom=\"4pt\" fo:keep-with-next=\"always\"/><style:text-properties fo:font-size=\"{size}pt\" fo:font-weight=\"bold\" fo:color=\"#{color}\"/>"))
        })
        .collect();
    let broken = style(
        "paragraph",
        "<style:paragraph-properties fo:break-before=\"page\"/>",
    );
    let ruled = style(
        "paragraph",
        "<style:paragraph-properties fo:border-bottom=\"0.5pt solid #bfbfbf\"/>",
    );
    let (mut tables, mut pictures) = (0, 0);
    for piece in pieces(doc) {
        match piece {
            Piece::Heading { text, level } => {
                let name = titles
                    .get(usize::from(level) - 1)
                    .map_or("", String::as_str);
                let _ = write!(
                    body,
                    "<text:h text:style-name=\"{name}\" text:outline-level=\"{level}\">{}</text:h>",
                    xml(&text)
                );
            }
            Piece::Text { text, look } => {
                let name = style("paragraph", &of_look(look));
                let _ = write!(
                    body,
                    "<text:p text:style-name=\"{name}\">{}</text:p>",
                    xml(&text)
                );
            }
            Piece::List { items, ordered } => {
                let kind = if ordered { "Numbers" } else { "Bullets" };
                let _ = write!(
                    body,
                    "<text:list text:style-name=\"{kind}\" text:continue-numbering=\"false\">"
                );
                for item in items {
                    let _ = write!(
                        body,
                        "<text:list-item><text:p>{}</text:p></text:list-item>",
                        xml(&item)
                    );
                }
                body.push_str("</text:list>");
            }
            Piece::Table(grid) => {
                tables += 1;
                let line = if grid.is_bare {
                    "none"
                } else {
                    "0.5pt solid #bfbfbf"
                };
                let cell = style(
                    "table-cell",
                    &format!(
                        "<style:table-cell-properties fo:border=\"{line}\" fo:padding=\"3pt\"/>"
                    ),
                );
                let top = style(
                    "table-cell",
                    &format!(
                        "<style:table-cell-properties fo:border=\"{line}\" fo:padding=\"3pt\" fo:background-color=\"#{head}\"/>"
                    ),
                );
                let whole = style(
                    "table",
                    &format!(
                        "<style:table-properties style:width=\"{width:.1}pt\" table:align=\"left\"/>"
                    ),
                );
                let _ = write!(
                    body,
                    "<table:table table:name=\"Table{tables}\" table:style-name=\"{whole}\">"
                );
                for share in &grid.shares {
                    let column = style(
                        "table-column",
                        &format!(
                            "<style:table-column-properties style:column-width=\"{:.1}pt\"/>",
                            share * width
                        ),
                    );
                    let _ = write!(body, "<table:table-column table:style-name=\"{column}\"/>");
                }
                let looks: Vec<[String; 2]> = (0..grid.shares.len())
                    .map(|at| {
                        let is_label = grid.has_labels && at == 0;
                        let look = |bold: bool| Look {
                            bold: bold || is_label,
                            size: 9.5,
                            align: grid.align_of(at),
                            ..Look::PLAIN
                        };
                        [
                            style("paragraph", &of_look(look(false))),
                            style("paragraph", &of_look(look(true))),
                        ]
                    })
                    .collect();
                let mut row = |cells: &[String], is_head: bool| {
                    body.push_str("<table:table-row>");
                    for (at, [plain, bold]) in looks.iter().enumerate() {
                        let (cell, look) = if is_head {
                            (&top, bold)
                        } else {
                            (&cell, plain)
                        };
                        let _ = write!(
                            body,
                            "<table:table-cell table:style-name=\"{cell}\" office:value-type=\"string\"><text:p text:style-name=\"{look}\">{}</text:p></table:table-cell>",
                            xml(cells.get(at).map_or("", String::as_str))
                        );
                    }
                    body.push_str("</table:table-row>");
                };
                if !grid.headers.is_empty() {
                    row(&grid.headers, true);
                }
                for cells in &grid.rows {
                    row(cells, false);
                }
                body.push_str("</table:table><text:p/>");
            }
            Piece::Panel { title, text, tint } => {
                let name = style(
                    "paragraph",
                    &format!(
                        "<style:paragraph-properties fo:background-color=\"#{}\" fo:padding=\"6pt\" fo:margin-top=\"6pt\" fo:margin-bottom=\"8pt\"/>",
                        hex(tint)
                    ),
                );
                let _ = write!(body, "<text:p text:style-name=\"{name}\">");
                if let Some(title) = title {
                    let _ = write!(
                        body,
                        "<text:span text:style-name=\"Strong\">{}</text:span><text:line-break/>",
                        xml(&title)
                    );
                }
                let _ = write!(body, "{}</text:p>", xml(&text));
            }
            Piece::Picture {
                png,
                size,
                align,
                caption,
            } => {
                pictures += 1;
                let file = format!("Pictures/{pictures}.png");
                zip.store(&file, &png);
                let _ = write!(
                    manifest,
                    "<manifest:file-entry manifest:full-path=\"{file}\" manifest:media-type=\"image/png\"/>"
                );
                let name = style(
                    "paragraph",
                    &of_look(Look {
                        align,
                        ..Look::NOTE
                    }),
                );
                let _ = write!(
                    body,
                    "<text:p text:style-name=\"{name}\"><draw:frame draw:name=\"Picture{pictures}\" text:anchor-type=\"as-char\" svg:width=\"{:.1}pt\" svg:height=\"{:.1}pt\"><draw:image xlink:href=\"{file}\" xlink:type=\"simple\" xlink:show=\"embed\" xlink:actuate=\"onLoad\"/></draw:frame></text:p>",
                    size.0, size.1
                );
                if let Some(caption) = caption {
                    let _ = write!(
                        body,
                        "<text:p text:style-name=\"{name}\">{}</text:p>",
                        xml(&caption)
                    );
                }
            }
            Piece::Rule => {
                let _ = write!(body, "<text:p text:style-name=\"{ruled}\"/>");
            }
            Piece::Break => {
                let _ = write!(body, "<text:p text:style-name=\"{broken}\"/>");
            }
        }
    }
    let spaces = "xmlns:office=\"urn:oasis:names:tc:opendocument:xmlns:office:1.0\" xmlns:style=\"urn:oasis:names:tc:opendocument:xmlns:style:1.0\" xmlns:text=\"urn:oasis:names:tc:opendocument:xmlns:text:1.0\" xmlns:table=\"urn:oasis:names:tc:opendocument:xmlns:table:1.0\" xmlns:draw=\"urn:oasis:names:tc:opendocument:xmlns:drawing:1.0\" xmlns:fo=\"urn:oasis:names:tc:opendocument:xmlns:xsl-fo-compatible:1.0\" xmlns:xlink=\"http://www.w3.org/1999/xlink\" xmlns:dc=\"http://purl.org/dc/elements/1.1/\" xmlns:meta=\"urn:oasis:names:tc:opendocument:xmlns:meta:1.0\" xmlns:svg=\"urn:oasis:names:tc:opendocument:xmlns:svg-compatible:1.0\" office:version=\"1.3\"";
    let level =
        "<style:list-level-properties text:space-before=\"6pt\" text:min-label-width=\"14pt\"/>";
    zip.add(
        "content.xml",
        format!(
            "{HEAD}<office:document-content {spaces}><office:automatic-styles>\
             <text:list-style style:name=\"Bullets\"><text:list-level-style-bullet text:level=\"1\" text:bullet-char=\"\u{2022}\">{level}</text:list-level-style-bullet></text:list-style>\
             <text:list-style style:name=\"Numbers\"><text:list-level-style-number text:level=\"1\" style:num-format=\"1\" style:num-suffix=\".\">{level}</text:list-level-style-number></text:list-style>\
             <style:style style:name=\"Strong\" style:family=\"text\"><style:text-properties fo:font-weight=\"bold\"/></style:style>\
             {styles}</office:automatic-styles><office:body><office:text>{body}</office:text></office:body></office:document-content>"
        ),
    );
    let geometry = doc.geometry;
    let line = |text: &Option<String>| xml(text.as_deref().unwrap_or_default());
    zip.add(
        "styles.xml",
        format!(
            "{HEAD}<office:document-styles {spaces}><office:styles><style:default-style style:family=\"paragraph\"><style:text-properties fo:font-size=\"10.5pt\" fo:font-family=\"Helvetica, Arial, sans-serif\"/></style:default-style></office:styles>\
             <office:automatic-styles><style:page-layout style:name=\"Page\"><style:page-layout-properties fo:page-width=\"{:.1}pt\" fo:page-height=\"{:.1}pt\" fo:margin=\"{:.1}pt\"/></style:page-layout></office:automatic-styles>\
             <office:master-styles><style:master-page style:name=\"Standard\" style:page-layout-name=\"Page\"><style:header><text:p>{}</text:p></style:header><style:footer><text:p>{}</text:p></style:footer></style:master-page></office:master-styles></office:document-styles>",
            geometry.width,
            geometry.height,
            geometry.margin,
            line(&doc.header),
            line(&doc.footer),
        ),
    );
    zip.add(
        "meta.xml",
        format!(
            "{HEAD}<office:document-meta {spaces}><office:meta><dc:title>{}</dc:title><meta:initial-creator>{}</meta:initial-creator><dc:date>{day}T09:00:00</dc:date></office:meta></office:document-meta>",
            line(&doc.meta.title),
            line(&doc.meta.author),
        ),
    );
    zip.add(
        "META-INF/manifest.xml",
        format!(
            "{HEAD}<manifest:manifest xmlns:manifest=\"urn:oasis:names:tc:opendocument:xmlns:manifest:1.0\" manifest:version=\"1.3\"><manifest:file-entry manifest:full-path=\"/\" manifest:version=\"1.3\" manifest:media-type=\"{media}\"/>{}{manifest}</manifest:manifest>",
            ["content", "styles", "meta"].map(|part| format!("<manifest:file-entry manifest:full-path=\"{part}.xml\" manifest:media-type=\"text/xml\"/>")).concat()
        ),
    );
    zip.finish()
}

// ----- PowerPoint -----

/// The width and height of a slide in points, which is 16 by 9.
const SLIDE: (f64, f64) = (960.0, 540.0);
const EDGE: f64 = 56.0;

struct Slide {
    shapes: String,
    links: Vec<(String, &'static str, String)>,
    count: u32,
    /// How far down the content has come.
    at: f64,
}

impl Slide {
    fn new() -> Self {
        Self {
            shapes: String::new(),
            links: vec![(
                "rId1".into(),
                "slideLayout",
                "../slideLayouts/slideLayout1.xml".into(),
            )],
            count: 1,
            at: EDGE,
        }
    }

    fn frame(x: f64, y: f64, wide: f64, high: f64) -> String {
        format!(
            "<a:off x=\"{}\" y=\"{}\"/><a:ext cx=\"{}\" cy=\"{}\"/>",
            emu(x),
            emu(y),
            emu(wide),
            emu(high)
        )
    }

    /// A box of text, with paragraphs that are XML already. `title` for the one that names the slide.
    fn text(&mut self, high: f64, paragraphs: &str, fill: Option<&str>, is_title: bool) {
        self.count += 1;
        let place = if is_title {
            "<p:ph type=\"title\"/>"
        } else {
            ""
        };
        let fill = fill.map_or_else(
            || "<a:noFill/>".to_string(),
            |color| format!("<a:solidFill><a:srgbClr val=\"{color}\"/></a:solidFill>"),
        );
        let _ = write!(
            self.shapes,
            "<p:sp><p:nvSpPr><p:cNvPr id=\"{id}\" name=\"Text {id}\"/><p:cNvSpPr/><p:nvPr>{place}</p:nvPr></p:nvSpPr><p:spPr><a:xfrm>{}</a:xfrm><a:prstGeom prst=\"rect\"><a:avLst/></a:prstGeom>{fill}</p:spPr><p:txBody><a:bodyPr wrap=\"square\" anchor=\"t\"><a:normAutofit/></a:bodyPr><a:lstStyle/>{paragraphs}</p:txBody></p:sp>",
            Self::frame(EDGE, self.at, 2.0f64.mul_add(-EDGE, SLIDE.0), high),
            id = self.count
        );
        self.at += high + 8.0;
    }
}

fn slide_run(text: &str, size: f64, bold: bool, color: &str) -> String {
    format!(
        "<a:r><a:rPr lang=\"en-US\" sz=\"{:.0}\" b=\"{}\"><a:solidFill><a:srgbClr val=\"{color}\"/></a:solidFill></a:rPr><a:t>{}</a:t></a:r>",
        size * 100.0,
        u8::from(bold),
        xml(text)
    )
}

const fn slide_side(align: Align) -> &'static str {
    match align {
        Align::Left => "l",
        Align::Center => "ctr",
        Align::Right => "r",
    }
}

/// How many lines a text takes on a slide, near enough to put the next thing under it.
fn lines(text: &str, size: f64) -> f64 {
    let wide = crate::fake_data::canvas::text_width(text, size as f32);
    (f64::from(wide) / (2.0f64.mul_add(-EDGE, SLIDE.0) - 16.0))
        .ceil()
        .max(1.0)
}

pub(super) fn pptx(doc: &Doc, day: Date) -> Vec<u8> {
    let mut zip = Zip::new(day);
    let accent = hex(doc.accent);
    let all = pieces(doc);
    // Pages are slides where there are any; otherwise each part has its own.
    let has_breaks = all.iter().any(|piece| matches!(piece, Piece::Break));
    let mut slides: Vec<Slide> = vec![Slide::new()];
    let mut pictures = 0;
    for piece in all {
        let parts = matches!(piece, Piece::Heading { level: 1 | 2, .. }) && !has_breaks;
        let is_empty = slides.last().is_none_or(|slide| slide.shapes.is_empty());
        let is_full = slides.last().is_some_and(|slide| slide.at > SLIDE.1 - 90.0);
        if (matches!(piece, Piece::Break) || parts || is_full) && !is_empty {
            slides.push(Slide::new());
        }
        let Some(slide) = slides.last_mut() else {
            continue;
        };
        let room = SLIDE.1 - EDGE / 2.0 - slide.at;
        match piece {
            Piece::Break | Piece::Rule => {}
            Piece::Heading { text, level } => {
                let size = if level == 1 { 34.0 } else { 26.0 };
                let is_title = slide.shapes.is_empty();
                let high = lines(&text, size) * size * 1.25 + 10.0;
                let run = slide_run(
                    &text,
                    size,
                    true,
                    if level < 3 { &accent } else { "1A1A1A" },
                );
                slide.text(high, &format!("<a:p>{run}</a:p>"), None, is_title);
            }
            Piece::Text { text, .. } if text.is_empty() => {}
            Piece::Text { text, look } => {
                let size = (look.size * 1.7).clamp(14.0, 40.0);
                let is_title = slide.shapes.is_empty() && look.size > 16.0;
                let high = lines(&text, size) * size * 1.25 + 8.0;
                if is_title && has_breaks && look.align == Align::Center {
                    slide.at = SLIDE.1 * 0.36;
                }
                let run = slide_run(&text, size, look.bold, &hex(look.color));
                let paragraph = format!(
                    "<a:p><a:pPr algn=\"{}\"/>{run}</a:p>",
                    slide_side(look.align)
                );
                slide.text(high, &paragraph, None, is_title);
            }
            Piece::List { items, ordered } => {
                let mark = if ordered {
                    "<a:buFont typeface=\"+mj-lt\"/><a:buAutoNum type=\"arabicPeriod\"/>"
                } else {
                    "<a:buFont typeface=\"Arial\"/><a:buChar char=\"&#8226;\"/>"
                };
                let high: f64 = items
                    .iter()
                    .map(|item| lines(item, 20.0) * 25.0 + 8.0)
                    .sum();
                let mut paragraphs = String::new();
                for item in &items {
                    let _ = write!(
                        paragraphs,
                        "<a:p><a:pPr marL=\"342900\" indent=\"-342900\"><a:spcAft><a:spcPts val=\"800\"/></a:spcAft>{mark}</a:pPr>{}</a:p>",
                        slide_run(item, 20.0, false, "1A1A1A")
                    );
                }
                slide.text((high + 8.0).min(room), &paragraphs, None, false);
            }
            Piece::Panel { title, text, tint } => {
                let mut paragraphs = String::new();
                let mut high = lines(&text, 16.0) * 20.0 + 16.0;
                if let Some(title) = title {
                    let _ = write!(
                        paragraphs,
                        "<a:p>{}</a:p>",
                        slide_run(&title, 16.0, true, "1A1A1A")
                    );
                    high += 20.0;
                }
                let _ = write!(
                    paragraphs,
                    "<a:p>{}</a:p>",
                    slide_run(&text, 16.0, false, "1A1A1A")
                );
                slide.text(high, &paragraphs, Some(&hex(tint)), false);
            }
            Piece::Picture {
                png, size, align, ..
            } => {
                pictures += 1;
                zip.store(&format!("ppt/media/image{pictures}.png"), &png);
                slide.count += 1;
                let id = format!("rId{}", slide.links.len() + 1);
                slide
                    .links
                    .push((id.clone(), "image", format!("../media/image{pictures}.png")));
                let wide = 2.0f64.mul_add(-EDGE, SLIDE.0);
                let scale = (wide / size.0).min(room.max(60.0) / size.1).min(1.7);
                let (across, down) = (size.0 * scale, size.1 * scale);
                let x = match align {
                    Align::Center => (SLIDE.0 - across) / 2.0,
                    Align::Right => SLIDE.0 - EDGE - across,
                    Align::Left => EDGE,
                };
                let _ = write!(
                    slide.shapes,
                    "<p:pic><p:nvPicPr><p:cNvPr id=\"{n}\" name=\"Picture {n}\"/><p:cNvPicPr/><p:nvPr/></p:nvPicPr><p:blipFill><a:blip r:embed=\"{id}\"/><a:stretch><a:fillRect/></a:stretch></p:blipFill><p:spPr><a:xfrm>{}</a:xfrm><a:prstGeom prst=\"rect\"><a:avLst/></a:prstGeom></p:spPr></p:pic>",
                    Slide::frame(x, slide.at, across, down),
                    n = slide.count
                );
                slide.at += down + 8.0;
            }
            Piece::Table(grid) => {
                slide.count += 1;
                let wide = 2.0f64.mul_add(-EDGE, SLIDE.0);
                let high = if grid.has_labels { 24.0 } else { 28.0 };
                let most = ((room / high).floor() as usize).max(2);
                let mut out = String::from("<a:tbl><a:tblPr firstRow=\"1\"/><a:tblGrid>");
                for share in &grid.shares {
                    let _ = write!(out, "<a:gridCol w=\"{}\"/>", emu(share * wide));
                }
                out.push_str("</a:tblGrid>");
                let edge = if grid.is_bare {
                    "<a:noFill/>"
                } else {
                    "<a:solidFill><a:srgbClr val=\"BFBFBF\"/></a:solidFill>"
                };
                let edges = ["lnL", "lnR", "lnT", "lnB"]
                    .map(|side| format!("<a:{side} w=\"6350\">{edge}</a:{side}>"))
                    .concat();
                let head = (!grid.headers.is_empty()).then_some(&grid.headers);
                let mut shown = 0;
                for (row, is_head) in head
                    .into_iter()
                    .map(|row| (row, true))
                    .chain(grid.rows.iter().map(|row| (row, false)))
                    .take(most)
                {
                    shown += 1;
                    let _ = write!(out, "<a:tr h=\"{}\">", emu(high));
                    for at in 0..grid.shares.len() {
                        let fill = if is_head {
                            format!("<a:solidFill><a:srgbClr val=\"{accent}\"/></a:solidFill>")
                        } else {
                            "<a:noFill/>".into()
                        };
                        let is_label = grid.has_labels && at == 0;
                        let color = if is_head { "FFFFFF" } else { "1A1A1A" };
                        let _ = write!(
                            out,
                            "<a:tc><a:txBody><a:bodyPr/><a:lstStyle/><a:p><a:pPr algn=\"{}\"/>{}</a:p></a:txBody><a:tcPr anchor=\"ctr\">{edges}{fill}</a:tcPr></a:tc>",
                            slide_side(grid.align_of(at)),
                            slide_run(
                                row.get(at).map_or("", String::as_str),
                                13.0,
                                is_head || is_label,
                                color
                            )
                        );
                    }
                    out.push_str("</a:tr>");
                }
                out.push_str("</a:tbl>");
                let down = high * f64::from(shown);
                let _ = write!(
                    slide.shapes,
                    "<p:graphicFrame><p:nvGraphicFramePr><p:cNvPr id=\"{n}\" name=\"Table {n}\"/><p:cNvGraphicFramePr/><p:nvPr/></p:nvGraphicFramePr><p:xfrm>{}</p:xfrm><a:graphic><a:graphicData uri=\"http://schemas.openxmlformats.org/drawingml/2006/table\">{out}</a:graphicData></a:graphic></p:graphicFrame>",
                    Slide::frame(EDGE, slide.at, wide, down),
                    n = slide.count
                );
                slide.at += down + 12.0;
            }
        }
    }
    slides.retain(|slide| !slide.shapes.is_empty());
    if slides.is_empty() {
        slides.push(Slide::new());
    }

    let spaces = format!(
        "xmlns:a=\"http://schemas.openxmlformats.org/drawingml/2006/main\" xmlns:r=\"{RELATION}\" xmlns:p=\"http://schemas.openxmlformats.org/presentationml/2006/main\""
    );
    let group = "<p:nvGrpSpPr><p:cNvPr id=\"1\" name=\"\"/><p:cNvGrpSpPr/><p:nvPr/></p:nvGrpSpPr><p:grpSpPr><a:xfrm><a:off x=\"0\" y=\"0\"/><a:ext cx=\"0\" cy=\"0\"/><a:chOff x=\"0\" y=\"0\"/><a:chExt cx=\"0\" cy=\"0\"/></a:xfrm></p:grpSpPr>";
    let kind = "application/vnd.openxmlformats-officedocument.presentationml";
    let mut types = format!(
        "<Override PartName=\"/ppt/slideMasters/slideMaster1.xml\" ContentType=\"{kind}.slideMaster+xml\"/><Override PartName=\"/ppt/slideLayouts/slideLayout1.xml\" ContentType=\"{kind}.slideLayout+xml\"/><Override PartName=\"/ppt/theme/theme1.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.theme+xml\"/>"
    );
    let mut links = vec![(
        "rId1".to_string(),
        "slideMaster",
        "slideMasters/slideMaster1.xml".to_string(),
    )];
    let mut order = String::new();
    for (at, slide) in slides.iter().enumerate() {
        let number = at + 1;
        let _ = write!(
            types,
            "<Override PartName=\"/ppt/slides/slide{number}.xml\" ContentType=\"{kind}.slide+xml\"/>"
        );
        links.push((
            format!("rId{}", number + 1),
            "slide",
            format!("slides/slide{number}.xml"),
        ));
        let _ = write!(
            order,
            "<p:sldId id=\"{}\" r:id=\"rId{}\"/>",
            255 + number,
            number + 1
        );
        zip.add(
            &format!("ppt/slides/slide{number}.xml"),
            format!(
                "{HEAD}<p:sld {spaces}><p:cSld><p:spTree>{group}{}</p:spTree></p:cSld><p:clrMapOvr><a:masterClrMapping/></p:clrMapOvr></p:sld>",
                slide.shapes
            ),
        );
        zip.add(
            &format!("ppt/slides/_rels/slide{number}.xml.rels"),
            relations(&slide.links),
        );
    }
    let title = format!(
        "<p:sp><p:nvSpPr><p:cNvPr id=\"2\" name=\"Title\"/><p:cNvSpPr><a:spLocks noGrp=\"1\"/></p:cNvSpPr><p:nvPr><p:ph type=\"title\"/></p:nvPr></p:nvSpPr><p:spPr><a:xfrm>{}</a:xfrm><a:prstGeom prst=\"rect\"><a:avLst/></a:prstGeom></p:spPr><p:txBody><a:bodyPr/><a:lstStyle/><a:p><a:r><a:rPr lang=\"en-US\"/><a:t>Title</a:t></a:r></a:p></p:txBody></p:sp>",
        Slide::frame(EDGE, EDGE, 2.0f64.mul_add(-EDGE, SLIDE.0), 60.0)
    );
    envelope(
        &mut zip,
        (
            "ppt/presentation.xml",
            &format!("{kind}.presentation.main+xml"),
        ),
        &types,
        &properties(doc),
        day,
    );
    zip.add(
        "ppt/presentation.xml",
        format!(
            "{HEAD}<p:presentation {spaces}><p:sldMasterIdLst><p:sldMasterId id=\"2147483648\" r:id=\"rId1\"/></p:sldMasterIdLst><p:sldIdLst>{order}</p:sldIdLst><p:sldSz cx=\"{}\" cy=\"{}\"/><p:notesSz cx=\"6858000\" cy=\"9144000\"/></p:presentation>",
            emu(SLIDE.0),
            emu(SLIDE.1)
        ),
    );
    zip.add("ppt/_rels/presentation.xml.rels", relations(&links));
    zip.add(
        "ppt/slideMasters/slideMaster1.xml",
        format!(
            "{HEAD}<p:sldMaster {spaces}><p:cSld><p:bg><p:bgPr><a:solidFill><a:srgbClr val=\"FFFFFF\"/></a:solidFill><a:effectLst/></p:bgPr></p:bg><p:spTree>{group}{title}</p:spTree></p:cSld><p:clrMap bg1=\"lt1\" tx1=\"dk1\" bg2=\"lt2\" tx2=\"dk2\" accent1=\"accent1\" accent2=\"accent2\" accent3=\"accent3\" accent4=\"accent4\" accent5=\"accent5\" accent6=\"accent6\" hlink=\"hlink\" folHlink=\"folHlink\"/><p:sldLayoutIdLst><p:sldLayoutId id=\"2147483649\" r:id=\"rId1\"/></p:sldLayoutIdLst><p:txStyles><p:titleStyle/><p:bodyStyle/><p:otherStyle/></p:txStyles></p:sldMaster>"
        ),
    );
    zip.add(
        "ppt/slideMasters/_rels/slideMaster1.xml.rels",
        relations(&[
            (
                "rId1".into(),
                "slideLayout",
                "../slideLayouts/slideLayout1.xml".into(),
            ),
            ("rId2".into(), "theme", "../theme/theme1.xml".into()),
        ]),
    );
    zip.add(
        "ppt/slideLayouts/slideLayout1.xml",
        format!("{HEAD}<p:sldLayout {spaces} type=\"titleOnly\"><p:cSld name=\"Title Only\"><p:spTree>{group}{title}</p:spTree></p:cSld><p:clrMapOvr><a:masterClrMapping/></p:clrMapOvr></p:sldLayout>"),
    );
    zip.add(
        "ppt/slideLayouts/_rels/slideLayout1.xml.rels",
        relations(&[(
            "rId1".into(),
            "slideMaster",
            "../slideMasters/slideMaster1.xml".into(),
        )]),
    );
    zip.add("ppt/theme/theme1.xml", theme(&accent));
    zip.finish()
}

fn theme(accent: &str) -> String {
    let mut colors = String::new();
    for (name, color) in [
        ("dk1", "1A1A1A"),
        ("lt1", "FFFFFF"),
        ("dk2", "44546A"),
        ("lt2", "E7E6E6"),
        ("accent1", accent),
        ("accent2", "ED7D31"),
        ("accent3", "A5A5A5"),
        ("accent4", "FFC000"),
        ("accent5", "5B9BD5"),
        ("accent6", "70AD47"),
        ("hlink", "0563C1"),
        ("folHlink", "954F72"),
    ] {
        let _ = write!(colors, "<a:{name}><a:srgbClr val=\"{color}\"/></a:{name}>");
    }
    let font = "<a:latin typeface=\"Calibri\"/><a:ea typeface=\"\"/><a:cs typeface=\"\"/>";
    let fill = "<a:solidFill><a:schemeClr val=\"phClr\"/></a:solidFill>";
    let line = format!("<a:ln w=\"6350\">{fill}</a:ln>");
    let effect = "<a:effectStyle><a:effectLst/></a:effectStyle>";
    format!(
        "{HEAD}<a:theme xmlns:a=\"http://schemas.openxmlformats.org/drawingml/2006/main\" name=\"Office\"><a:themeElements><a:clrScheme name=\"Office\">{colors}</a:clrScheme><a:fontScheme name=\"Office\"><a:majorFont>{font}</a:majorFont><a:minorFont>{font}</a:minorFont></a:fontScheme><a:fmtScheme name=\"Office\"><a:fillStyleLst>{}</a:fillStyleLst><a:lnStyleLst>{}</a:lnStyleLst><a:effectStyleLst>{}</a:effectStyleLst><a:bgFillStyleLst>{}</a:bgFillStyleLst></a:fmtScheme></a:themeElements></a:theme>",
        fill.repeat(3),
        line.repeat(3),
        effect.repeat(3),
        fill.repeat(3),
    )
}
