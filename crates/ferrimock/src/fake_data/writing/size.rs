//! Files of a certain size, and files that something is wrong with.
//!
//! An upload form has a limit, and somebody has to test both sides of it with a
//! file that opens. Each format has a place that nobody looks at.

use std::io::Write as _;

/// The file with as much more as makes it `size` bytes, still one of its kind.
pub(super) fn padded(
    format: &str,
    mut bytes: Vec<u8>,
    size: usize,
) -> Result<Vec<u8>, crate::FerrimockError> {
    let more = size.checked_sub(bytes.len()).ok_or_else(|| {
        crate::mp_err!(
            "this {format} has {} bytes already, which is more than {size}",
            bytes.len()
        )
    })?;
    if more == 0 {
        return Ok(bytes);
    }
    let too_close = || {
        crate::mp_err!(
            "a {format} of {size} bytes cannot be made of one with {}: try some more",
            size - more
        )
    };
    let word = |value: usize| u32::try_from(value).map_err(|_| too_close());
    match format {
        "png" => {
            // A piece of text before the last one, which says that it ends.
            let held = more.checked_sub(12 + 4).ok_or_else(too_close)?;
            let mut piece = b"tEXtpad\0".to_vec();
            piece.resize(piece.len() + held, b' ');
            let mut crc = flate2::Crc::new();
            crc.update(&piece);
            let mut out = word(held + 4)?.to_be_bytes().to_vec();
            out.extend(piece);
            out.extend(crc.sum().to_be_bytes());
            let end = bytes.len() - 12;
            bytes.splice(end..end, out);
        }
        "jpeg" => {
            let mut left = more;
            let mut out = Vec::with_capacity(more);
            while left > 0 {
                // A comment has two bytes of its own, two of length, and no more than 65533.
                let take = if left > 65_537 && left < 65_541 {
                    left - 4
                } else {
                    left.min(65_537)
                };
                let held = take.checked_sub(4).ok_or_else(too_close)?;
                out.extend([0xff, 0xfe]);
                out.extend(u16::try_from(held + 2).unwrap_or(2).to_be_bytes());
                out.resize(out.len() + held, b' ');
                left -= take;
            }
            bytes.splice(2..2, out);
        }
        "wav" | "webp" => {
            let held = more.checked_sub(8).ok_or_else(too_close)?;
            bytes.extend(b"JUNK");
            bytes.extend(word(held)?.to_le_bytes());
            bytes.resize(size, 0);
            let whole = word(size - 8)?.to_le_bytes();
            bytes.splice(4..8, whole);
        }
        "mp3" => {
            // The tags in front may have room after them, in which they grow.
            let held: usize = bytes
                .iter()
                .skip(6)
                .take(4)
                .fold(0, |sum, byte| (sum << 7) | usize::from(*byte));
            let tags = word(held + more)?;
            bytes.splice(6..10, [21, 14, 7, 0].map(|by| (tags >> by & 0x7f) as u8));
            bytes.splice(10 + held..10 + held, std::iter::repeat_n(0, more));
        }
        "mp4" | "mov" => {
            word(more.checked_sub(8).ok_or_else(too_close)?)?;
            bytes.extend(word(more)?.to_be_bytes());
            bytes.extend(b"free");
            bytes.resize(size, 0);
        }
        "pdf" => {
            // Comments may stand after the end, and a reader looks for the end
            // in the last kilobyte only: so it is said again.
            let at = bytes.windows(9).rposition(|held| held == b"startxref");
            let tail = bytes
                .get(at.ok_or_else(too_close)?..)
                .unwrap_or_default()
                .to_vec();
            let held = more.checked_sub(tail.len() + 3).ok_or_else(too_close)?;
            bytes.push(b'\n');
            bytes.push(b'%');
            for at in 0..held {
                bytes.push(if at % 80 == 79 { b'\n' } else { b'%' });
            }
            bytes.push(b'\n');
            bytes.extend(tail);
        }
        "docx" | "xlsx" | "pptx" | "odt" | "epub" | "zip" => {
            return zip_padded(bytes, more).ok_or_else(too_close);
        }
        "svg" | "html" | "xml" | "kml" | "gpx" | "json" | "geojson" | "ndjson" | "yaml" | "csv"
        | "tsv" | "sql" | "txt" | "md" | "log" | "env" | "srt" | "vtt" | "ics" | "vcf" | "eml"
        | "rtf" => {
            bytes.resize(size, b'\n');
        }
        // These end where they say that they do, and what follows is not read.
        "gif" | "bmp" | "ico" | "tar" | "bin" => bytes.resize(size, 0),
        "gz" | "tgz" => return gzip_padded(bytes, more).ok_or_else(too_close),
        other => crate::mp_bail!("a {other} cannot be made a certain size"),
    }
    Ok(bytes)
}

/// Room between the entries of a zip and its directory. Only offsets that the
/// directory has are ever followed, and it is found from the end.
fn zip_padded(mut bytes: Vec<u8>, more: usize) -> Option<Vec<u8>> {
    let end = bytes.len().checked_sub(22)?;
    let start = u32::from_le_bytes(bytes.get(end + 16..end + 20)?.try_into().ok()?);
    let moved = start.checked_add(u32::try_from(more).ok()?)?;
    bytes.splice(end + 16..end + 20, moved.to_le_bytes());
    let at = usize::try_from(start).ok()?;
    bytes.splice(at..at, std::iter::repeat_n(0, more));
    Some(bytes)
}

/// Blocks that hold nothing, which deflate has for just this.
fn gzip_padded(mut bytes: Vec<u8>, more: usize) -> Option<Vec<u8>> {
    if more < 20 {
        return None;
    }
    // A second member whose extra field is as long as needed.
    let mut left = more;
    while left > 0 {
        let take = if left > 65_000 && left < 65_100 {
            left - 100
        } else {
            left.min(65_000)
        };
        let held = take.checked_sub(22)?;
        bytes.extend([0x1f, 0x8b, 8, 4, 0, 0, 0, 0, 0, 0xff]);
        bytes.extend(u16::try_from(held).ok()?.to_le_bytes());
        bytes.resize(bytes.len() + held, 0);
        bytes.extend([3, 0]);
        let _ = bytes.write_all(&[0; 8]);
        left -= take;
    }
    Some(bytes)
}

/// The ways in which a file can be bad.
pub const FAULTS: [&str; 3] = ["truncated", "corrupt", "empty"];

pub(super) fn broken(mut bytes: Vec<u8>, fault: &str) -> Result<Vec<u8>, crate::FerrimockError> {
    match fault {
        // What is left of an upload that broke off.
        "truncated" => bytes.truncate(bytes.len() * 3 / 5),
        // It looks right at the start and is not: the usual check passes.
        "corrupt" => {
            let from = (bytes.len() / 4).clamp(16.min(bytes.len()), 512);
            for (at, byte) in bytes.iter_mut().enumerate().skip(from) {
                if at % 7 < 3 {
                    *byte = byte.rotate_left(3) ^ 0x5a;
                }
            }
        }
        "empty" => bytes.clear(),
        other => crate::mp_bail!("no fault {other:?}; there is {}", FAULTS.join(", ")),
    }
    Ok(bytes)
}
