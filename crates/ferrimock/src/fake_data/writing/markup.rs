//! Documents as text with marks in it: web pages, Markdown, RTF and books.

use std::fmt::Write as _;

use base64::Engine as _;

use super::pieces::{Grid, Look, Piece, hex, pieces, xml};
use super::zip::Zip;
use crate::fake_data::pdf::{Align, Doc};
use crate::fake_data::{matter, pictures};

const fn side(align: Align) -> &'static str {
    match align {
        Align::Left => "left",
        Align::Center => "center",
        Align::Right => "right",
    }
}

fn html_table(out: &mut String, grid: &Grid) {
    let class = match (grid.has_labels, grid.is_bare) {
        (true, _) => " class=\"labels\"",
        (_, true) => " class=\"bare\"",
        _ => "",
    };
    let _ = writeln!(out, "<table{class}>");
    let row = |out: &mut String, cells: &[String], tag: &str| {
        out.push_str("<tr>");
        for (column, cell) in cells.iter().enumerate() {
            let is_label = grid.has_labels && column == 0;
            let tag = if is_label { "th" } else { tag };
            let align = match grid.align_of(column) {
                Align::Left => String::new(),
                align => format!(" style=\"text-align:{}\"", side(align)),
            };
            let _ = write!(out, "<{tag}{align}>{}</{tag}>", xml(cell));
        }
        out.push_str("</tr>\n");
    };
    if !grid.headers.is_empty() {
        out.push_str("<thead>");
        row(out, &grid.headers, "th");
        out.push_str("</thead>\n");
    }
    out.push_str("<tbody>\n");
    for cells in &grid.rows {
        row(out, cells, "td");
    }
    out.push_str("</tbody>\n</table>\n");
}

/// The body of a page, well-formed as XML too. `picture` says where one is.
fn html_body(all: &[Piece], mut picture: impl FnMut(&[u8]) -> String) -> String {
    let mut out = String::new();
    for piece in all {
        match piece {
            Piece::Heading { text, level } => {
                let _ = writeln!(out, "<h{level}>{}</h{level}>", xml(text));
            }
            Piece::Text { text, .. } if text.is_empty() => {}
            Piece::Text { text, look } => {
                let mut style = String::new();
                if (look.size - Look::PLAIN.size).abs() > 0.1 {
                    let _ = write!(style, "font-size:{:.2}em;", look.size / Look::PLAIN.size);
                }
                if look.bold {
                    style.push_str("font-weight:700;");
                }
                if look.italic {
                    style.push_str("font-style:italic;");
                }
                if look.color != Look::PLAIN.color {
                    let _ = write!(style, "color:#{};", hex(look.color).to_lowercase());
                }
                if look.align != Align::Left {
                    let _ = write!(style, "text-align:{};", side(look.align));
                }
                let style = if style.is_empty() {
                    style
                } else {
                    format!(" style=\"{style}\"")
                };
                let _ = writeln!(out, "<p{style}>{}</p>", xml(text));
            }
            Piece::List { items, ordered } => {
                let tag = if *ordered { "ol" } else { "ul" };
                let _ = writeln!(out, "<{tag}>");
                for item in items {
                    let _ = writeln!(out, "<li>{}</li>", xml(item));
                }
                let _ = writeln!(out, "</{tag}>");
            }
            Piece::Table(grid) => html_table(&mut out, grid),
            Piece::Panel { title, text, tint } => {
                let _ = write!(
                    out,
                    "<div class=\"panel\" style=\"background:#{}\">",
                    hex(*tint).to_lowercase()
                );
                if let Some(title) = title {
                    let _ = write!(out, "<strong>{}</strong><br/>", xml(title));
                }
                let _ = writeln!(out, "{}</div>", xml(text));
            }
            Piece::Picture {
                png,
                size,
                align,
                caption,
            } => {
                let said = caption.as_deref().unwrap_or_default();
                let _ = write!(
                    out,
                    "<figure style=\"text-align:{}\"><img src=\"{}\" alt=\"{}\" style=\"width:{:.0}pt;max-width:100%\"/>",
                    side(*align),
                    picture(png),
                    xml(said),
                    size.0
                );
                if !said.is_empty() {
                    let _ = write!(out, "<figcaption>{}</figcaption>", xml(said));
                }
                out.push_str("</figure>\n");
            }
            Piece::Rule => out.push_str("<hr/>\n"),
            Piece::Break => out.push_str("<div style=\"break-before:page\"></div>\n"),
        }
    }
    out
}

fn style(doc: &Doc) -> String {
    let accent = hex(doc.accent).to_lowercase();
    let head = hex(doc.accent.tint(0.82)).to_lowercase();
    format!(
        "body{{font:16px/1.5 system-ui,sans-serif;color:#1a1a1a;max-width:46rem;margin:3rem auto;padding:0 1.5rem}}\n\
         h1,h2{{color:#{accent};line-height:1.2}}h1{{border-bottom:1px solid #{head};padding-bottom:.3em}}\n\
         table{{border-collapse:collapse;width:100%;margin:1rem 0}}th,td{{border:1px solid #ccc;padding:.4em .6em;text-align:left;vertical-align:top}}\n\
         thead th{{background:#{head}}}table.labels th{{width:32%;color:#666;font-weight:600}}\n\
         table.labels th,table.labels td,table.bare td{{border:0;padding:.15em .6em .15em 0}}\n\
         .panel{{padding:.8em 1em;margin:1rem 0}}figure{{margin:1rem 0}}figcaption{{color:#666;font-size:.85em}}\n"
    )
}

fn title(doc: &Doc) -> String {
    doc.meta.title.clone().unwrap_or_else(|| "Document".into())
}

pub(super) fn html(doc: &Doc) -> String {
    let body = html_body(&pieces(doc), |png| {
        let png = base64::engine::general_purpose::STANDARD.encode(png);
        format!("data:image/png;base64,{png}")
    });
    format!(
        "<!doctype html>\n<html lang=\"en\">\n<head>\n<meta charset=\"utf-8\"/>\n\
         <meta name=\"viewport\" content=\"width=device-width\"/>\n<title>{}</title>\n\
         <meta name=\"author\" content=\"{}\"/>\n<style>\n{}</style>\n</head>\n<body>\n{body}</body>\n</html>\n",
        xml(&title(doc)),
        xml(doc.meta.author.as_deref().unwrap_or_default()),
        style(doc),
    )
}

pub(super) fn markdown(doc: &Doc) -> String {
    let plain = |text: &str| {
        let mut out = String::new();
        for c in text.chars() {
            if matches!(c, '*' | '_' | '|' | '<' | '`' | '[') {
                out.push('\\');
            }
            out.push(c);
        }
        out
    };
    let mut out = String::new();
    for piece in pieces(doc) {
        match piece {
            Piece::Heading { text, level } => {
                let _ = writeln!(out, "{} {text}\n", "#".repeat(usize::from(level)));
            }
            Piece::Text { text, .. } if text.is_empty() => {}
            Piece::Text { text, look } => {
                let mark = match (look.bold, look.italic) {
                    (true, _) => "**",
                    (_, true) => "*",
                    _ => "",
                };
                let _ = writeln!(out, "{mark}{}{mark}\n", plain(&text));
            }
            Piece::List { items, ordered } => {
                for (at, item) in items.iter().enumerate() {
                    let mark = if ordered {
                        format!("{}.", at + 1)
                    } else {
                        "-".into()
                    };
                    let _ = writeln!(out, "{mark} {}", plain(item));
                }
                out.push('\n');
            }
            Piece::Table(grid) if grid.has_labels => {
                for row in &grid.rows {
                    let cell = |at: usize| row.get(at).map_or("", String::as_str);
                    let _ = writeln!(out, "- **{}:** {}", plain(cell(0)), plain(cell(1)));
                }
                out.push('\n');
            }
            Piece::Table(grid) if grid.is_bare && grid.headers.is_empty() => {
                for row in &grid.rows {
                    let cells: Vec<String> = row
                        .iter()
                        .filter(|cell| !cell.is_empty())
                        .map(|cell| plain(cell))
                        .collect();
                    let _ = writeln!(out, "- {}", cells.join(": "));
                }
                out.push('\n');
            }
            Piece::Table(grid) => {
                let columns = grid
                    .headers
                    .len()
                    .max(grid.rows.first().map_or(0, Vec::len));
                let line = |cells: &[String]| {
                    let cells: Vec<String> = (0..columns)
                        .map(|at| cells.get(at).map_or_else(String::new, |cell| plain(cell)))
                        .collect();
                    format!("| {} |", cells.join(" | "))
                };
                let _ = writeln!(out, "{}", line(&grid.headers));
                let marks: Vec<&str> = (0..columns)
                    .map(|at| match grid.align_of(at) {
                        Align::Left => "---",
                        Align::Center => ":-:",
                        Align::Right => "--:",
                    })
                    .collect();
                let _ = writeln!(out, "| {} |", marks.join(" | "));
                for row in &grid.rows {
                    let _ = writeln!(out, "{}", line(row));
                }
                out.push('\n');
            }
            Piece::Panel { title, text, .. } => {
                if let Some(title) = title {
                    let _ = writeln!(out, "> **{}**\\", plain(&title));
                }
                let _ = writeln!(out, "> {}\n", plain(&text));
            }
            Piece::Picture { caption, .. } => {
                if let Some(caption) = caption {
                    let _ = writeln!(out, "*{}*\n", plain(&caption));
                }
            }
            Piece::Rule | Piece::Break => out.push_str("---\n\n"),
        }
    }
    out.truncate(out.trim_end().len());
    out.push('\n');
    out
}

/// Lines of at most `width` characters.
fn folded(text: &str, width: usize) -> Vec<String> {
    let mut lines = vec![String::new()];
    for word in text.split_whitespace() {
        let long = lines.last().map_or(0, |line| line.chars().count());
        if long > 0 && long + 1 + word.chars().count() > width {
            lines.push(String::new());
        }
        if let Some(line) = lines.last_mut() {
            if !line.is_empty() {
                line.push(' ');
            }
            line.push_str(word);
        }
    }
    lines
}

pub(super) fn plain(doc: &Doc) -> String {
    const WIDTH: usize = 78;
    let mut out = String::new();
    for piece in pieces(doc) {
        match piece {
            Piece::Heading { text, level } => {
                let line = if level == 1 { "=" } else { "-" };
                let _ = writeln!(out, "{text}\n{}\n", line.repeat(text.chars().count()));
            }
            Piece::Text { text, look } => {
                for line in folded(&text, WIDTH) {
                    let left = WIDTH.saturating_sub(line.chars().count());
                    let before = match look.align {
                        Align::Left => 0,
                        Align::Center => left / 2,
                        Align::Right => left,
                    };
                    let _ = writeln!(out, "{}{line}", " ".repeat(before));
                }
                out.push('\n');
            }
            Piece::List { items, ordered } => {
                for (at, item) in items.iter().enumerate() {
                    let mark = if ordered {
                        format!("{}.", at + 1)
                    } else {
                        "*".into()
                    };
                    for (row, line) in folded(item, WIDTH - 4).into_iter().enumerate() {
                        let mark = if row == 0 { mark.as_str() } else { "" };
                        let _ = writeln!(out, "{mark:<3} {line}");
                    }
                }
                out.push('\n');
            }
            Piece::Table(grid) => {
                let all = || {
                    (!grid.headers.is_empty())
                        .then_some(&grid.headers)
                        .into_iter()
                        .chain(&grid.rows)
                };
                let columns = all().map(Vec::len).max().unwrap_or(0);
                let wide: Vec<usize> = (0..columns)
                    .map(|at| {
                        let cells = all().filter_map(|row| row.get(at));
                        cells.map(|cell| cell.chars().count()).max().unwrap_or(0)
                    })
                    .collect();
                for (at, row) in all().enumerate() {
                    let mut line = String::new();
                    for (column, (cell, wide)) in row.iter().zip(&wide).enumerate() {
                        let left = " ".repeat(wide - cell.chars().count());
                        if grid.align_of(column) == Align::Right {
                            let _ = write!(line, "{left}{cell}  ");
                        } else {
                            let _ = write!(line, "{cell}{left}  ");
                        }
                    }
                    let _ = writeln!(out, "{}", line.trim_end());
                    if at == 0 && !grid.headers.is_empty() {
                        let total = wide.iter().sum::<usize>() + 2 * columns.saturating_sub(1);
                        let _ = writeln!(out, "{}", "-".repeat(total));
                    }
                }
                out.push('\n');
            }
            Piece::Panel { title, text, .. } => {
                if let Some(title) = title {
                    let _ = writeln!(out, "{}", title.to_uppercase());
                }
                for line in folded(&text, WIDTH) {
                    let _ = writeln!(out, "{line}");
                }
                out.push('\n');
            }
            Piece::Picture { caption, .. } => {
                if let Some(caption) = caption {
                    let _ = writeln!(out, "[{caption}]\n");
                }
            }
            Piece::Rule => {
                let _ = writeln!(out, "{}\n", "-".repeat(WIDTH));
            }
            Piece::Break => out.push_str("\u{c}\n"),
        }
    }
    out.truncate(out.trim_end().len());
    out.push('\n');
    out
}

/// Text in RTF, which is ASCII with everything else by its number.
fn rtf_text(text: &str) -> String {
    let mut out = String::new();
    for c in text.chars() {
        match c {
            '\\' | '{' | '}' => {
                out.push('\\');
                out.push(c);
            }
            ' '..='~' => out.push(c),
            '\n' => out.push_str("\\line "),
            c if c.is_control() => {}
            c => {
                for unit in c.encode_utf16(&mut [0; 2]) {
                    let _ = write!(out, "\\u{}?", unit.cast_signed());
                }
            }
        }
    }
    out
}

pub(super) fn rtf(doc: &Doc) -> String {
    let twips = |points: f64| (points * 20.0).round() as i64;
    let color = |held: crate::fake_data::pdf::Rgb| {
        let [red, green, blue] = held.bytes();
        format!("\\red{red}\\green{green}\\blue{blue};")
    };
    let (geometry, width) = (doc.geometry, doc.geometry.body_width());
    // Every color is in a table at the start, and used by its place there.
    let mut colors = vec![doc.accent, doc.accent.tint(0.82)];
    let mut body = String::new();
    let quad = |align: Align| match align {
        Align::Left => "\\ql",
        Align::Center => "\\qc",
        Align::Right => "\\qr",
    };
    for piece in pieces(doc) {
        match piece {
            Piece::Heading { text, level } => {
                let size = [38, 29, 24]
                    .get(usize::from(level) - 1)
                    .copied()
                    .unwrap_or(24);
                let _ = writeln!(
                    body,
                    "\\pard\\sb200\\sa100\\keepn\\ql{{\\b\\cf1\\fs{size} {}}}\\par",
                    rtf_text(&text)
                );
            }
            Piece::Text { text, look } => {
                // Plain text has the color of the reader, who may have it dark.
                let at = if look.color == Look::PLAIN.color {
                    0
                } else {
                    let known = colors.iter().position(|known| *known == look.color);
                    known.unwrap_or_else(|| {
                        colors.push(look.color);
                        colors.len() - 1
                    }) + 1
                };
                let _ = writeln!(
                    body,
                    "\\pard\\sa80{}{{\\cf{}\\fs{}{}{} {}}}\\par",
                    quad(look.align),
                    at,
                    (look.size * 2.0).round(),
                    if look.bold { "\\b" } else { "" },
                    if look.italic { "\\i" } else { "" },
                    rtf_text(&text)
                );
            }
            Piece::List { items, ordered } => {
                for (at, item) in items.iter().enumerate() {
                    let mark = if ordered {
                        format!("{}.", at + 1)
                    } else {
                        "\\bullet".into()
                    };
                    let _ = writeln!(
                        body,
                        "\\pard\\fi-300\\li400\\sa40\\tx400\\ql {mark}\\tab {}\\par",
                        rtf_text(item)
                    );
                }
            }
            Piece::Table(grid) => {
                let columns = grid.shares.len();
                let mut row = |cells: &[String], is_head: bool| {
                    body.push_str("\\trowd\\trgaph80\\trpaddl80\\trpaddr80");
                    let mut edge = 0.0;
                    for share in &grid.shares {
                        edge += share * width;
                        if !grid.is_bare {
                            for side in ["t", "l", "b", "r"] {
                                let _ = write!(body, "\\clbrdr{side}\\brdrs\\brdrw5");
                            }
                        }
                        if is_head {
                            body.push_str("\\clcbpat2");
                        }
                        let _ = write!(body, "\\cellx{}", twips(edge));
                    }
                    body.push('\n');
                    for at in 0..columns {
                        let cell = cells.get(at).map_or("", String::as_str);
                        let bold = is_head || (grid.has_labels && at == 0);
                        let _ = write!(
                            body,
                            "\\pard\\intbl{}{{{} {}}}\\cell",
                            quad(grid.align_of(at)),
                            if bold { "\\b\\fs18" } else { "\\fs18" },
                            rtf_text(cell)
                        );
                    }
                    body.push_str("\\row\n");
                };
                if !grid.headers.is_empty() {
                    row(&grid.headers, true);
                }
                for cells in &grid.rows {
                    row(cells, false);
                }
                body.push_str("\\pard\\par\n");
            }
            Piece::Panel { title, text, tint } => {
                colors.push(tint);
                let _ = write!(
                    body,
                    "\\pard\\sb80\\sa80\\li100\\ri100\\cbpat{}\\ql ",
                    colors.len()
                );
                if let Some(title) = title {
                    let _ = write!(body, "{{\\b {}}}\\line ", rtf_text(&title));
                }
                let _ = writeln!(body, "{}\\par", rtf_text(&text));
            }
            Piece::Picture {
                png,
                size,
                align,
                caption,
            } => {
                let _ = writeln!(
                    body,
                    "\\pard{}{{\\pict\\pngblip\\picwgoal{}\\pichgoal{}",
                    quad(align),
                    twips(size.0),
                    twips(size.1)
                );
                for line in png.chunks(64) {
                    for byte in line {
                        let _ = write!(body, "{byte:02x}");
                    }
                    body.push('\n');
                }
                body.push_str("}\\par\n");
                if let Some(caption) = caption {
                    let _ = writeln!(
                        body,
                        "\\pard{}{{\\i\\fs18 {}}}\\par",
                        quad(align),
                        rtf_text(&caption)
                    );
                }
            }
            Piece::Rule => body.push_str("\\pard\\brdrb\\brdrs\\brdrw5\\brsp20\\par\n"),
            Piece::Break => body.push_str("\\page\n"),
        }
    }
    let table: String = colors.into_iter().map(color).collect();
    format!(
        "{{\\rtf1\\ansi\\deff0{{\\fonttbl{{\\f0\\fswiss Helvetica;}}}}{{\\colortbl;{table}}}\n\
         {{\\info{{\\title {}}}{{\\author {}}}}}\n\
         \\paperw{}\\paperh{}\\margl{m}\\margr{m}\\margt{m}\\margb{m}\\fs21\n{body}}}\n",
        rtf_text(&title(doc)),
        rtf_text(doc.meta.author.as_deref().unwrap_or_default()),
        twips(geometry.width),
        twips(geometry.height),
        m = twips(geometry.margin),
    )
}

/// A book, with a cover, a chapter to each part and a table of contents.
pub(super) fn epub(doc: &Doc, day: jiff::civil::Date) -> Vec<u8> {
    let (name, author) = (title(doc), doc.meta.author.clone().unwrap_or_default());
    let mut chapters: Vec<(String, Vec<Piece>)> = Vec::new();
    for piece in pieces(doc) {
        match piece {
            Piece::Break => {}
            Piece::Heading { ref text, level } if level <= 2 => {
                chapters.push((text.clone(), vec![piece]));
            }
            piece => match chapters.last_mut() {
                Some((_, held)) => held.push(piece),
                None => chapters.push((name.clone(), vec![piece])),
            },
        }
    }

    let mut zip = Zip::new(day);
    zip.store("mimetype", "application/epub+zip");
    zip.add(
        "META-INF/container.xml",
        "<?xml version=\"1.0\"?>\n<container version=\"1.0\" xmlns=\"urn:oasis:names:tc:opendocument:xmlns:container\"><rootfiles><rootfile full-path=\"OEBPS/book.opf\" media-type=\"application/oebps-package+xml\"/></rootfiles></container>\n",
    );
    zip.add("OEBPS/style.css", style(doc));
    let cover = pictures::Wanted {
        width: 900,
        height: 1350,
        title: Some(name.clone()),
        text: Some(author.clone()),
        color: Some(doc.accent.bytes()),
        ..pictures::Wanted::default()
    };
    if let Some(cover) = pictures::draw("cover", &cover) {
        let mut jpeg = std::io::Cursor::new(Vec::new());
        let cover = image::DynamicImage::ImageRgba8(cover.pixels()).to_rgb8();
        let _ = cover.write_to(&mut jpeg, image::ImageFormat::Jpeg);
        zip.store("OEBPS/cover.jpg", jpeg.into_inner());
    }
    let page = |heading: &str, body: &str| {
        format!(
            "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<!DOCTYPE html>\n<html xmlns=\"http://www.w3.org/1999/xhtml\" xmlns:epub=\"http://www.idpf.org/2007/ops\" lang=\"en\" xml:lang=\"en\">\n<head><title>{}</title><link rel=\"stylesheet\" type=\"text/css\" href=\"style.css\"/></head>\n<body>\n{body}</body>\n</html>\n",
            xml(heading)
        )
    };
    zip.add(
        "OEBPS/cover.xhtml",
        page(
            &name,
            "<img src=\"cover.jpg\" alt=\"Cover\" style=\"width:100%\"/>\n",
        ),
    );

    let (mut items, mut order, mut contents) = (String::new(), String::new(), String::new());
    let mut pictures = 0;
    for (at, (heading, held)) in chapters.iter().enumerate() {
        let body = html_body(held, |png| {
            pictures += 1;
            let file = format!("picture{pictures}.png");
            zip.store(&format!("OEBPS/{file}"), png);
            let _ = writeln!(
                items,
                "<item id=\"p{pictures}\" href=\"{file}\" media-type=\"image/png\"/>"
            );
            file
        });
        let file = format!("chapter{}.xhtml", at + 1);
        zip.add(&format!("OEBPS/{file}"), page(heading, &body));
        let _ = writeln!(
            items,
            "<item id=\"c{at}\" href=\"{file}\" media-type=\"application/xhtml+xml\"/>"
        );
        let _ = write!(order, "<itemref idref=\"c{at}\"/>");
        let _ = writeln!(contents, "<li><a href=\"{file}\">{}</a></li>", xml(heading));
    }
    zip.add(
        "OEBPS/nav.xhtml",
        page(
            "Contents",
            &format!("<nav epub:type=\"toc\"><h1>Contents</h1><ol>\n{contents}</ol></nav>\n"),
        ),
    );
    let number = matter::digits(12);
    zip.add(
        "OEBPS/book.opf",
        format!(
            "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<package xmlns=\"http://www.idpf.org/2007/opf\" version=\"3.0\" unique-identifier=\"id\">\n\
             <metadata xmlns:dc=\"http://purl.org/dc/elements/1.1/\"><dc:identifier id=\"id\">urn:book:{number}</dc:identifier><dc:title>{}</dc:title><dc:creator>{}</dc:creator><dc:language>en</dc:language><meta property=\"dcterms:modified\">{day}T00:00:00Z</meta><meta name=\"cover\" content=\"cover-image\"/></metadata>\n\
             <manifest>\n<item id=\"nav\" href=\"nav.xhtml\" media-type=\"application/xhtml+xml\" properties=\"nav\"/>\n<item id=\"css\" href=\"style.css\" media-type=\"text/css\"/>\n<item id=\"cover\" href=\"cover.xhtml\" media-type=\"application/xhtml+xml\"/>\n<item id=\"cover-image\" href=\"cover.jpg\" media-type=\"image/jpeg\" properties=\"cover-image\"/>\n{items}</manifest>\n\
             <spine><itemref idref=\"cover\"/><itemref idref=\"nav\"/>{order}</spine>\n</package>\n",
            xml(&name),
            xml(&author),
        ),
    );
    zip.finish()
}
