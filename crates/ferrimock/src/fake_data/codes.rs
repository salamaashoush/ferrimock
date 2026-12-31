//! Codes that a scanner reads: QR and Code 128.

use image::Rgba;
use qrcode::{Color, EcLevel, QrCode, Version};
use rand::RngExt;

use super::files::{draw_centred_text, encode_png};
use super::rng::rng;
use crate::FerrimockError;

const DARK: Rgba<u8> = Rgba([12, 12, 12, 255]);
const LIGHT: Rgba<u8> = Rgba([255, 255, 255, 255]);

/// How wide a module is drawn, and where the first one starts. A module is a whole
/// number of pixels wherever there is room for that, or edges would be uneven.
fn placed(size: u32, modules: u32) -> (f64, f64) {
    let whole = size / modules;
    let scale = if whole > 0 {
        f64::from(whole)
    } else {
        f64::from(size) / f64::from(modules)
    };
    let start = scale.mul_add(-f64::from(modules), f64::from(size)) / 2.0;
    (scale, start.floor())
}

/// The module that a pixel is in.
fn module_at(pixel: u32, (scale, start): (f64, f64)) -> Option<usize> {
    let at = (f64::from(pixel) - start) / scale;
    // It is no less than zero, and at most the size of an image.
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    (at >= 0.0).then_some(at as usize)
}

/// A QR code of `text`, or of an example URL.
///
/// It has at least `modules` a side, and as many more as the text takes.
///
/// # Errors
///
/// When the text is longer than a QR code holds.
pub fn fake_image_qr(
    size: Option<u32>,
    modules: Option<u32>,
    text: Option<&str>,
) -> Result<String, FerrimockError> {
    qr_pixels(size, modules, text).map(|img| encode_png(&img))
}

pub(crate) fn qr_pixels(
    size: Option<u32>,
    modules: Option<u32>,
    text: Option<&str>,
) -> Result<image::RgbaImage, FerrimockError> {
    /// What a scanner needs free around the code.
    const QUIET: usize = 4;
    let text = text.map_or_else(super::fake_url, ToOwned::to_owned);
    let wanted = modules.unwrap_or(25).clamp(21, 177);
    let least = i16::try_from((wanted - 17).div_ceil(4)).unwrap_or(40);
    let code = (least..=40)
        .find_map(|version| QrCode::with_version(&text, Version::Normal(version), EcLevel::M).ok())
        .ok_or_else(|| {
            FerrimockError::Template(format!(
                "a QR code does not hold the {} bytes of `text`",
                text.len()
            ))
        })?;
    let (width, cells) = (code.width(), code.to_colors());
    let size = size.unwrap_or(320).max(21);
    let all = u32::try_from(width + 2 * QUIET).unwrap_or(u32::MAX);
    let place = placed(size, all);
    let cell = |pixel| {
        module_at(pixel, place)?
            .checked_sub(QUIET)
            .filter(|&cell| cell < width)
    };
    let img = image::RgbaImage::from_fn(size, size, |x, y| {
        let color = cell(x)
            .zip(cell(y))
            .and_then(|(x, y)| cells.get(y * width + x));
        if color == Some(&Color::Dark) {
            DARK
        } else {
            LIGHT
        }
    });
    Ok(img)
}

/// The bars and gaps of each symbol of Code 128, in modules.
const SYMBOLS: [&str; 107] = [
    "212222", "222122", "222221", "121223", "121322", "131222", "122213", "122312", "132212",
    "221213", "221312", "231212", "112232", "122132", "122231", "113222", "123122", "123221",
    "223211", "221132", "221231", "213212", "223112", "312131", "311222", "321122", "321221",
    "312212", "322112", "322211", "212123", "212321", "232121", "111323", "131123", "131321",
    "112313", "132113", "132311", "211313", "231113", "231311", "112133", "112331", "132131",
    "113123", "113321", "133121", "313121", "211331", "231131", "213113", "213311", "213131",
    "311123", "311321", "331121", "312113", "312311", "332111", "314111", "221411", "431111",
    "111224", "111422", "121124", "121421", "141122", "141221", "112214", "112412", "122114",
    "122411", "142112", "142211", "241211", "221114", "413111", "241112", "134111", "111242",
    "121142", "121241", "114212", "124112", "124211", "411212", "421112", "421211", "212141",
    "214121", "412121", "111143", "111341", "131141", "114113", "114311", "411113", "411311",
    "113141", "114131", "311141", "411131", "211412", "211214", "211232", "2331112",
];

/// The symbols of `text`: two digits in one where it is only that, one for each
/// character otherwise.
fn code_128(text: &str) -> Option<Vec<usize>> {
    const START_B: usize = 104;
    const START_C: usize = 105;
    const STOP: usize = 106;
    let bytes = text.as_bytes();
    let mut symbols = Vec::with_capacity(bytes.len() + 3);
    if bytes.len().is_multiple_of(2) && bytes.iter().all(u8::is_ascii_digit) {
        symbols.push(START_C);
        for pair in bytes.as_chunks::<2>().0 {
            symbols.push(
                pair.iter()
                    .fold(0, |sum, digit| sum * 10 + usize::from(digit - b'0')),
            );
        }
    } else {
        symbols.push(START_B);
        for byte in bytes {
            symbols.push(usize::from(byte.checked_sub(b' ').filter(|_| *byte < 127)?));
        }
    }
    let sum: usize = symbols
        .iter()
        .enumerate()
        .map(|(at, symbol)| at.max(1) * symbol)
        .sum();
    symbols.extend([sum % 103, STOP]);
    Some(symbols)
}

/// A Code 128 label of `text`, or of a number of so many `digits`, with the text below
/// its bars.
///
/// # Errors
///
/// When the text is empty, longer than 80 characters or not printable ASCII.
pub fn fake_image_barcode(
    width: Option<u32>,
    height: Option<u32>,
    digits: Option<u32>,
    text: Option<&str>,
) -> Result<String, FerrimockError> {
    barcode_pixels(width, height, digits, text).map(|img| encode_png(&img))
}

pub(crate) fn barcode_pixels(
    width: Option<u32>,
    height: Option<u32>,
    digits: Option<u32>,
    text: Option<&str>,
) -> Result<image::RgbaImage, FerrimockError> {
    const QUIET: usize = 10;
    let text = text.map_or_else(
        || {
            let mut rng = rng();
            (0..digits.unwrap_or(12).clamp(4, 24))
                .map(|_| char::from(rng.random_range(b'0'..=b'9')))
                .collect()
        },
        ToOwned::to_owned,
    );
    let symbols = code_128(&text)
        .filter(|_| (1..=80).contains(&text.len()))
        .ok_or_else(|| {
            FerrimockError::Template(
                "the `text` of a barcode is 1 to 80 printable ASCII characters".to_owned(),
            )
        })?;
    let mut modules = vec![false; QUIET];
    for symbol in symbols.iter().filter_map(|&symbol| SYMBOLS.get(symbol)) {
        for (at, run) in symbol.bytes().enumerate() {
            let run = usize::from(run - b'0');
            modules.extend(std::iter::repeat_n(at.is_multiple_of(2), run));
        }
    }
    modules.extend([false; QUIET]);

    let width = width.unwrap_or(480).max(40);
    let height = height.unwrap_or(160).max(24);
    let place = placed(width, u32::try_from(modules.len()).unwrap_or(u32::MAX));
    let bottom = f64::from(height) * 0.76;
    let mut img = image::RgbaImage::from_fn(width, height, |x, y| {
        let bar = module_at(x, place).and_then(|at| modules.get(at));
        if f64::from(y) <= bottom && bar == Some(&true) {
            DARK
        } else {
            LIGHT
        }
    });
    #[allow(clippy::cast_possible_truncation)] // A size in pixels.
    let label = (f64::from(height) * 0.16) as f32;
    draw_centred_text(
        &mut img,
        &text,
        f64::from(height).mul_add(0.03, bottom),
        label,
    );
    Ok(img)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use base64::Engine as _;

    fn pixels(png: &str) -> image::GrayImage {
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(png)
            .unwrap();
        image::load_from_memory(&bytes).unwrap().into_luma8()
    }

    fn scanned(png: &str) -> String {
        let img = pixels(png);
        let (width, height) = (img.width() as usize, img.height() as usize);
        let mut read = rqrr::PreparedImage::prepare_from_greyscale(width, height, |x, y| {
            img.get_pixel(x as u32, y as u32).0[0]
        });
        read.detect_grids().first().unwrap().decode().unwrap().1
    }

    #[test]
    fn a_qr_code_is_read_back() {
        let long = "acme ".repeat(200);
        for text in [
            "https://example.com/a?b=c",
            "12345",
            "h\u{e4}user \u{1f3e0}",
            &long,
        ] {
            assert_eq!(
                scanned(&fake_image_qr(Some(900), None, Some(text)).unwrap()),
                text
            );
        }
        for size in [64, 100, 320, 1000] {
            let read = scanned(&fake_image_qr(Some(size), None, None).unwrap());
            assert!(read.starts_with("https://"), "{size}: {read}");
        }
        assert!(fake_image_qr(None, None, Some(&"x".repeat(5000))).is_err());
    }

    /// Read as a scanner does: by the widths of the bars along one line.
    fn read_bars(png: &str) -> String {
        let img = pixels(png);
        let line: Vec<bool> = (0..img.width())
            .map(|x| img.get_pixel(x, 5).0[0] < 128)
            .collect();
        let mut runs: Vec<usize> = line.chunk_by(|a, b| a == b).map(<[bool]>::len).collect();
        // The free space on both sides.
        runs.pop();
        runs.remove(0);
        let unit = *runs.iter().min().unwrap();
        let widths: Vec<u8> = runs
            .iter()
            .map(|run| u8::try_from(run / unit).unwrap() + b'0')
            .collect();
        let (body, stop) = widths.split_last_chunk::<7>().unwrap();
        assert_eq!(stop, SYMBOLS[106].as_bytes());
        let mut read: Vec<usize> = body
            .as_chunks::<6>()
            .0
            .iter()
            .map(|read| {
                SYMBOLS
                    .iter()
                    .position(|one| one.as_bytes() == read)
                    .unwrap()
            })
            .collect();
        let check = read.pop().unwrap();
        let sum: usize = read
            .iter()
            .enumerate()
            .map(|(at, one)| at.max(1) * one)
            .sum();
        assert_eq!(sum % 103, check);
        let in_pairs = read.remove(0) == 105;
        let mut text = String::new();
        for one in read {
            let one = u8::try_from(one).unwrap();
            if in_pairs {
                text.push(char::from(one / 10 + b'0'));
                text.push(char::from(one % 10 + b'0'));
            } else {
                text.push(char::from(one + b' '));
            }
        }
        text
    }

    #[test]
    fn a_barcode_is_read_back() {
        for text in ["0123456789", "12345", "ACME-0042 ~"] {
            assert_eq!(
                read_bars(&fake_image_barcode(None, None, None, Some(text)).unwrap()),
                text
            );
        }
        for digits in [4, 7, 12, 24] {
            let png = fake_image_barcode(Some(900), None, Some(digits), None).unwrap();
            assert_eq!(read_bars(&png).len(), digits as usize);
        }
        for text in ["", "h\u{e4}", &"1".repeat(81)] {
            assert!(fake_image_barcode(None, None, None, Some(text)).is_err());
        }
    }

    /// The example of the standard's own check character: `PJJ123C` in set B.
    #[test]
    fn the_symbols_are_those_of_the_standard() {
        assert_eq!(code_128("PJJ123C").unwrap().get(8), Some(&55));
        for (at, symbol) in SYMBOLS.iter().enumerate() {
            let runs = || symbol.bytes().map(|run| run - b'0');
            assert_eq!(runs().sum::<u8>(), if at == 106 { 13 } else { 11 });
            assert_eq!(runs().step_by(2).sum::<u8>() % 2, 0);
            assert_eq!(SYMBOLS.iter().filter(|one| *one == symbol).count(), 1);
        }
    }
}
