//! Sound and film that every player plays.
//!
//! There is no encoder here. A WAV is the samples as they are. An MP3 frame may
//! say that it has nothing in it, which is silence. H.264 has macroblocks that
//! are plain samples, and pictures that repeat the last one but for some.

// `mul_add` is a call into libm wherever the target is not built with FMA, and
// hides a sum that is right to a thousandth of a pixel.
#![allow(clippy::suboptimal_flops)]

use image::RgbaImage;

use crate::fake_data::canvas::{Anchor, Canvas, Path};
use crate::fake_data::matter::{Facts, between, pick, word};
use crate::fake_data::pictures;

const RATE: u32 = 22_050;

/// Sixteen bits, one channel. `style` is `melody`, `tone`, `noise` or `silence`.
pub(super) fn wav(seconds: f64, style: &str) -> Vec<u8> {
    let count = (seconds * f64::from(RATE)).round() as u32;
    let mut out = Vec::with_capacity(44 + count as usize * 2);
    out.extend(b"RIFF");
    out.extend((36 + count * 2).to_le_bytes());
    out.extend(b"WAVEfmt ");
    out.extend(16_u32.to_le_bytes());
    out.extend(1_u16.to_le_bytes());
    out.extend(1_u16.to_le_bytes());
    out.extend(RATE.to_le_bytes());
    out.extend((RATE * 2).to_le_bytes());
    out.extend(2_u16.to_le_bytes());
    out.extend(16_u16.to_le_bytes());
    out.extend(b"data");
    out.extend((count * 2).to_le_bytes());

    // Any notes of this scale go together.
    let scale = [261.63, 293.66, 329.63, 392.0, 440.0, 523.25, 587.33, 659.25];
    let beat = RATE / 4;
    let mut note = 440.0;
    let mut last = 0.0;
    for at in 0..count {
        let into = at % beat;
        if style == "melody" && into == 0 {
            note = pick(&scale).unwrap_or(note);
        }
        let time = f64::from(at) / f64::from(RATE);
        let turn = |pitch: f64| (time * pitch * std::f64::consts::TAU).sin();
        let level = match style {
            "silence" => 0.0,
            "noise" => {
                last = 0.94f64.mul_add(last, between(-0.12, 0.12));
                last
            }
            "tone" => turn(note) * 0.4,
            _ => {
                let part = f64::from(into) / f64::from(beat);
                // Struck and dying away, with silence where the next one starts.
                let force = (part * 60.0).min(1.0) * (-3.5 * part).exp() * (1.0 - part);
                0.25f64.mul_add(turn(note * 2.0), turn(note)) * force * 0.5
            }
        };
        // Nothing clicks at the ends.
        let edge = f64::from(at.min(count - at)) / (f64::from(RATE) * 0.01);
        let level = level * edge.min(1.0);
        out.extend(((level * 32_000.0) as i16).to_le_bytes());
    }
    out
}

/// A silent MP3 with the title, artist, album and cover that a player shows.
pub(super) fn mp3(seconds: f64, title: &str, artist: &str, album: &str) -> Vec<u8> {
    let mut tags = Vec::new();
    let mut tag = |name: &[u8], content: &[u8]| {
        tags.extend(name);
        tags.extend(u32::try_from(content.len()).unwrap_or(0).to_be_bytes());
        tags.extend([0, 0]);
        tags.extend(content);
    };
    // UTF-16 with a mark in front, which version 2.3 has for all alphabets.
    let text = |held: &str| {
        let mut out = vec![1, 0xff, 0xfe];
        out.extend(held.encode_utf16().flat_map(u16::to_le_bytes));
        out
    };
    tag(b"TIT2", &text(title));
    tag(b"TPE1", &text(artist));
    tag(b"TALB", &text(album));
    tag(b"TRCK", &text("1"));
    tag(b"TLEN", &text(&format!("{:.0}", seconds * 1000.0)));
    let cover = pictures::Wanted {
        width: 500,
        height: 500,
        title: Some(album.to_string()),
        text: Some(artist.to_string()),
        ..pictures::Wanted::default()
    };
    if let Some(cover) = pictures::draw("cover", &cover) {
        let mut jpeg = std::io::Cursor::new(b"\0image/jpeg\0\x03\0".to_vec());
        jpeg.set_position(14);
        let cover = image::DynamicImage::ImageRgba8(cover.pixels()).to_rgb8();
        if cover.write_to(&mut jpeg, image::ImageFormat::Jpeg).is_ok() {
            tag(b"APIC", &jpeg.into_inner());
        }
    }
    let mut out = b"ID3\x03\0\0".to_vec();
    // Seven bits to a byte, so that the length is never taken for a frame.
    let size = u32::try_from(tags.len()).unwrap_or(0);
    out.extend([21, 14, 7, 0].map(|by| ((size >> by) & 0x7f) as u8));
    out.extend(tags);
    // 128 kbit a second at 44.1 kHz comes to 417 bytes and a rest, for which
    // every so often a frame has one more.
    let frames = (seconds * 44_100.0 / 1152.0).ceil() as u32;
    let mut rest = 0;
    for _ in 0..frames {
        rest += 144 * 128_000 % 44_100;
        let is_padded = rest >= 44_100;
        if is_padded {
            rest -= 44_100;
        }
        let start = out.len();
        out.extend([0xff, 0xfb, if is_padded { 0x92 } else { 0x90 }, 0x64]);
        out.resize(start + 417 + usize::from(is_padded), 0);
    }
    out
}

/// Bits, first one first, as H.264 has them.
#[derive(Default)]
struct Bits {
    out: Vec<u8>,
    held: u8,
    count: u8,
}

impl Bits {
    fn bit(&mut self, bit: bool) {
        self.held = (self.held << 1) | u8::from(bit);
        self.count += 1;
        if self.count == 8 {
            self.out.push(self.held);
            self.held = 0;
            self.count = 0;
        }
    }

    fn number(&mut self, value: u32, bits: u32) {
        for at in (0..bits).rev() {
            self.bit(value >> at & 1 == 1);
        }
    }

    /// As many zeros as the number has bits after its first, and then it.
    fn golomb(&mut self, value: u32) {
        let value = value + 1;
        let long = 32 - value.leading_zeros();
        self.number(0, long - 1);
        self.number(value, long);
    }

    fn align(&mut self) {
        while self.count != 0 {
            self.bit(false);
        }
    }

    fn end(mut self) -> Vec<u8> {
        self.bit(true);
        self.align();
        self.out
    }
}

/// A unit of the stream, with a 3 wherever zeros would look like the next one.
fn unit(head: u8, payload: &[u8]) -> Vec<u8> {
    let mut out = vec![head];
    let mut zeros = 0;
    for byte in payload {
        if zeros >= 2 && *byte <= 3 {
            out.push(3);
            zeros = 0;
        }
        zeros = if *byte == 0 { zeros + 1 } else { 0 };
        out.push(*byte);
    }
    out
}

/// Brightness and the two colors of a picture, in blocks of 16 by 16.
fn blocks(image: &RgbaImage) -> Vec<Vec<u8>> {
    let (across, down) = (image.width().div_ceil(16), image.height().div_ceil(16));
    let at = |x: u32, y: u32| {
        let pixel = image.get_pixel(x.min(image.width() - 1), y.min(image.height() - 1));
        let [red, green, blue, _] = pixel.0.map(i32::from);
        [red, green, blue]
    };
    let mut out = Vec::new();
    for top in 0..down {
        for left in 0..across {
            let mut block = Vec::with_capacity(384);
            for y in 0..16 {
                for x in 0..16 {
                    let [red, green, blue] = at(left * 16 + x, top * 16 + y);
                    let bright = (66 * red + 129 * green + 25 * blue + 128) >> 8;
                    block.push((bright + 16).clamp(1, 254) as u8);
                }
            }
            for (by_red, by_green, by_blue) in [(-38, -74, 112), (112, -94, -18)] {
                for y in 0..8 {
                    for x in 0..8 {
                        let (x, y) = (left * 16 + x * 2, top * 16 + y * 2);
                        let four = [at(x, y), at(x + 1, y), at(x, y + 1), at(x + 1, y + 1)];
                        let sum = |part: usize| {
                            four.iter().filter_map(|pixel| pixel.get(part)).sum::<i32>() / 4
                        };
                        let color =
                            (by_red * sum(0) + by_green * sum(1) + by_blue * sum(2) + 128) >> 8;
                        block.push((color + 128).clamp(1, 254) as u8);
                    }
                }
            }
            out.push(block);
        }
    }
    out
}

/// A picture of the film: whole, or what is not as in the one before.
fn frame(number: u32, held: &[Vec<u8>], before: Option<&[Vec<u8>]>) -> Vec<u8> {
    let mut bits = Bits::default();
    bits.golomb(0);
    bits.golomb(if before.is_some() { 5 } else { 7 });
    bits.golomb(0);
    bits.number(number % 16, 4);
    if before.is_some() {
        // As many references as usual, in their order, none forgotten.
        bits.number(0, 3);
    } else {
        bits.golomb(0);
        bits.number(0, 2);
    }
    bits.golomb(0);
    // No smoothing between blocks, which are exact.
    bits.golomb(1);
    let mut skipped = 0;
    for (at, block) in held.iter().enumerate() {
        if let Some(before) = before {
            if before.get(at) == Some(block) {
                skipped += 1;
                continue;
            }
            bits.golomb(skipped);
            skipped = 0;
        }
        bits.golomb(if before.is_some() { 30 } else { 25 });
        bits.align();
        bits.out.extend(block);
    }
    if skipped > 0 {
        bits.golomb(skipped);
    }
    unit(if before.is_some() { 0x41 } else { 0x65 }, &bits.end())
}

fn part(name: [u8; 4], content: &[&[u8]]) -> Vec<u8> {
    let size = 8 + content.iter().map(|held| held.len()).sum::<usize>();
    let mut out = u32::try_from(size)
        .unwrap_or(u32::MAX)
        .to_be_bytes()
        .to_vec();
    out.extend(name);
    for held in content {
        out.extend(*held);
    }
    out
}

fn numbers(held: &[u32]) -> Vec<u8> {
    held.iter()
        .flat_map(|number| number.to_be_bytes())
        .collect()
}

const PER_SECOND: u32 = 10;

/// A film of a place, with its title, a clock and a bar that fills up.
pub(super) fn mp4(
    seconds: f64,
    size: (u32, u32),
    title: &str,
    facts: &Facts,
    is_quicktime: bool,
) -> Vec<u8> {
    // Colors have half the resolution, so that both sides are even.
    let (width, height) = ((size.0 / 2 * 2).max(32), (size.1 / 2 * 2).max(32));
    let place = pictures::Wanted {
        width,
        height,
        style: Some(word(&["mountains", "sea", "city", "forest", "desert"]).into()),
        ..pictures::Wanted::default()
    };
    let ground = pictures::draw("photo", &place)
        .map_or_else(|| RgbaImage::new(width, height), pictures::Picture::pixels);
    let count = ((seconds * f64::from(PER_SECOND)).round() as u32).max(1);
    let (w, h) = (width as f32, height as f32);
    let place = facts.place.town().city;

    let mut samples: Vec<Vec<u8>> = Vec::new();
    let mut before: Option<Vec<Vec<u8>>> = None;
    for at in 0..count {
        let mut canvas = Canvas::new(width, height);
        let unit = h * 0.07;
        let white = [255, 255, 255];
        canvas.bold(
            title,
            unit,
            h - unit * 2.6,
            unit * 1.1,
            white,
            Anchor::Start,
        );
        canvas.text(
            place,
            unit,
            h - unit * 1.7,
            unit * 0.62,
            white,
            Anchor::Start,
        );
        let tenths = at * 10 / PER_SECOND;
        let clock = format!(
            "{:02}:{:02}.{}",
            tenths / 600,
            tenths / 10 % 60,
            tenths % 10
        );
        canvas.text(
            &clock,
            w - unit,
            h - unit * 1.7,
            unit * 0.62,
            white,
            Anchor::End,
        );
        let long = 2.0f32.mul_add(-unit, w);
        let share = (at + 1) as f32 / count as f32;
        canvas.fill(
            Path::rect(unit, h - unit * 1.1, long, unit * 0.16),
            [120, 124, 132],
        );
        canvas.fill(
            Path::rect(unit, h - unit * 1.1, long * share, unit * 0.16),
            white,
        );
        let mut image = ground.clone();
        canvas.draw_on(&mut image);
        let held = blocks(&image);
        let coded = frame(at, &held, before.as_deref());
        let mut sample = u32::try_from(coded.len())
            .unwrap_or(0)
            .to_be_bytes()
            .to_vec();
        sample.extend(coded);
        samples.push(sample);
        before = Some(held);
    }

    let mut bits = Bits::default();
    for value in [0, 0, 2, 1] {
        bits.golomb(value);
    }
    bits.bit(false);
    bits.golomb(width.div_ceil(16) - 1);
    bits.golomb(height.div_ceil(16) - 1);
    // Whole frames, of which the last blocks may stand over the edge.
    bits.number(0b11, 2);
    let over = (
        width.next_multiple_of(16) - width,
        height.next_multiple_of(16) - height,
    );
    bits.bit(over != (0, 0));
    if over != (0, 0) {
        for side in [0, over.0 / 2, 0, over.1 / 2] {
            bits.golomb(side);
        }
    }
    bits.bit(false);
    let mut sequence = vec![66, 0xc0, 40];
    sequence.extend(bits.end());
    let sequence = unit(0x67, &sequence);
    let mut bits = Bits::default();
    for value in [0, 0] {
        bits.golomb(value);
    }
    bits.number(0, 2);
    for value in [0, 0, 0] {
        bits.golomb(value);
    }
    bits.number(0, 3);
    for value in [0, 0, 0] {
        bits.golomb(value);
    }
    bits.number(0b100, 3);
    let picture = unit(0x68, &bits.end());

    let two = |value: usize| u16::try_from(value).unwrap_or(u16::MAX).to_be_bytes();
    let config = part(
        *b"avcC",
        &[
            &[1, 66, 0xc0, 40, 0xff, 0xe1],
            &two(sequence.len()),
            &sequence,
            &[1],
            &two(picture.len()),
            &picture,
        ],
    );
    let entry = part(
        *b"avc1",
        &[
            &[0, 0, 0, 0, 0, 0, 0, 1],
            &[0; 16],
            &two(width as usize),
            &two(height as usize),
            &numbers(&[0x0048_0000, 0x0048_0000, 0]),
            &[0, 1],
            &[0; 32],
            &[0, 24, 0xff, 0xff],
            &config,
        ],
    );
    let sizes: Vec<u32> = samples
        .iter()
        .map(|sample| u32::try_from(sample.len()).unwrap_or(0))
        .collect();
    let brand: [u8; 4] = if is_quicktime { *b"qt  " } else { *b"isom" };
    let kind = part(*b"ftyp", &[&brand, &[0, 0, 2, 0], &brand, b"mp42avc1"]);
    let one = [0x0001_0000, 0, 0, 0, 0x0001_0000, 0, 0, 0, 0x4000_0000];
    let movie = |start: u32| {
        let table = part(
            *b"stbl",
            &[
                &part(*b"stsd", &[&numbers(&[0, 1]), &entry]),
                &part(*b"stts", &[&numbers(&[0, 1, count, 1])]),
                &part(*b"stss", &[&numbers(&[0, 1, 1])]),
                &part(*b"stsc", &[&numbers(&[0, 1, 1, count, 1])]),
                &part(*b"stsz", &[&numbers(&[0, 0, count]), &numbers(&sizes)]),
                &part(*b"stco", &[&numbers(&[0, 1, start])]),
            ],
        );
        let source = part(
            *b"dref",
            &[&numbers(&[0, 1]), &part(*b"url ", &[&numbers(&[1])])],
        );
        let media = part(
            *b"minf",
            &[
                &part(*b"vmhd", &[&numbers(&[1, 0, 0])]),
                &part(*b"dinf", &[&source]),
                &table,
            ],
        );
        let handler = part(
            *b"hdlr",
            &[&numbers(&[0, 0]), b"vide", &[0; 12], b"Video\0"],
        );
        let media = part(
            *b"mdia",
            &[
                &part(
                    *b"mdhd",
                    &[&numbers(&[0, 0, 0, PER_SECOND, count, 0x55c4_0000])],
                ),
                &handler,
                &media,
            ],
        );
        let track = part(
            *b"tkhd",
            &[
                &numbers(&[3, 0, 0, 1, 0, count, 0, 0, 0, 0]),
                &numbers(&one),
                &numbers(&[width << 16, height << 16]),
            ],
        );
        let head = part(
            *b"mvhd",
            &[
                &numbers(&[0, 0, 0, PER_SECOND, count, 0x0001_0000, 0x0100_0000, 0, 0]),
                &numbers(&one),
                &[0; 24],
                &numbers(&[2]),
            ],
        );
        part(*b"moov", &[&head, &part(*b"trak", &[&track, &media])])
    };
    // Where the pictures start depends on how long what says so is.
    let start = u32::try_from(kind.len() + movie(0).len() + 8).unwrap_or(0);
    let held: Vec<&[u8]> = samples.iter().map(Vec::as_slice).collect();
    [kind, movie(start), part(*b"mdat", &held)].concat()
}
