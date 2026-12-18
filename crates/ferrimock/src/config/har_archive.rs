//! Bounded pure-Rust readers for `.har.gz` and `.har.zip` (Playwright) archives.
//!
//! Supports:
//! - Plain UTF-8 `.har` JSON
//! - Gzip-compressed `.har.gz` / `.gz` (via `flate2::read::GzDecoder`)
//! - PKZIP `.har.zip` / `.zip` archives (Stored method 0 and Deflate method 8 via
//!   `flate2::read::DeflateDecoder`), including Playwright's `recordHar` `_file`
//!   sibling response-body resolution.
//!
//! All decompression is strictly bounded to defend against zip bombs.

use crate::Result;
use base64::Engine as _;
use flate2::read::{DeflateDecoder, GzDecoder};
use rustc_hash::FxHashMap;
use std::io::{Cursor, Read};
use std::path::Path;

/// Maximum decompressed size of a single HAR or sidecar entry (128 MiB).
pub const MAX_HAR_DECOMPRESSED_BYTES: u64 = 128 * 1024 * 1024;

/// Maximum cumulative decompressed bytes read from a single `.har.zip` archive (256 MiB).
const MAX_ZIP_TOTAL_BYTES: u64 = 256 * 1024 * 1024;

const GZIP_MAGIC: [u8; 2] = [0x1f, 0x8b];
const LFH_SIG: [u8; 4] = [0x50, 0x4b, 0x03, 0x04];
const CDFH_SIG: [u8; 4] = [0x50, 0x4b, 0x01, 0x02];
const EOCD_SIG: [u8; 4] = [0x50, 0x4b, 0x05, 0x06];
const ZIP64_LOCATOR_SIG: [u8; 4] = [0x50, 0x4b, 0x06, 0x07];
const ZIP64_EOCD_SIG: [u8; 4] = [0x50, 0x4b, 0x06, 0x06];

const EOCD_MIN_LEN: usize = 22;
const EOCD_MAX_COMMENT: usize = 65_535;
const CDFH_MIN_LEN: usize = 46;
const LFH_MIN_LEN: usize = 30;
const ZIP64_LOCATOR_LEN: usize = 20;
const ZIP64_EOCD_MIN_LEN: usize = 56;

const METHOD_STORED: u16 = 0;
const METHOD_DEFLATE: u16 = 8;

/// Return `true` when `path` names a HAR file or compressed HAR archive
/// (`.har`, `.har.gz`, or `.har.zip`, matched ASCII case-insensitively).
pub fn is_har_path(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|s| s.to_str()) else {
        return false;
    };
    let lower = name.to_ascii_lowercase();
    Path::new(&lower)
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("har"))
        || lower.ends_with(".har.gz")
        || lower.ends_with(".har.zip")
}

/// Extract the HAR JSON text from raw bytes that may be plain JSON, gzip, or a
/// PKZIP archive (such as Playwright's `.har.zip` format with `_file` sidecar bodies).
pub fn extract_har_json_from_bytes(bytes: &[u8], path_hint: Option<&Path>) -> Result<String> {
    let ext = path_hint
        .and_then(Path::extension)
        .and_then(|s| s.to_str())
        .map(str::to_ascii_lowercase);

    let is_zip = bytes.starts_with(&LFH_SIG)
        || bytes.starts_with(&EOCD_SIG)
        || ext.as_deref() == Some("zip");
    if is_zip {
        return extract_har_from_zip(bytes);
    }

    let is_gzip = bytes.starts_with(&GZIP_MAGIC) || ext.as_deref() == Some("gz");
    if is_gzip {
        let decompressed = decompress_gzip_bounded(bytes, MAX_HAR_DECOMPRESSED_BYTES)?;
        return String::from_utf8(decompressed)
            .map_err(|e| crate::mp_err!("Decompressed .har.gz is not valid UTF-8: {e}"));
    }

    std::str::from_utf8(bytes)
        .map(str::to_owned)
        .map_err(|e| crate::mp_err!("HAR file is not valid UTF-8: {e}"))
}

fn decompress_gzip_bounded(bytes: &[u8], max_bytes: u64) -> Result<Vec<u8>> {
    let decoder = GzDecoder::new(Cursor::new(bytes));
    read_bounded(decoder, max_bytes, "gzip HAR")
}

fn read_bounded<R: Read>(reader: R, max_bytes: u64, label: &str) -> Result<Vec<u8>> {
    let limit = max_bytes.saturating_add(1);
    let mut out = Vec::new();
    reader
        .take(limit)
        .read_to_end(&mut out)
        .map_err(|e| crate::mp_err!("Failed to decompress {label}: {e}"))?;
    if out.len() as u64 > max_bytes {
        return Err(crate::mp_err!(
            "Decompressed {label} exceeds maximum allowed size of {max_bytes} bytes"
        ));
    }
    Ok(out)
}

#[derive(Debug, Clone)]
struct ZipEntry {
    name: String,
    compression_method: u16,
    compressed_size: u64,
    uncompressed_size: u64,
    local_header_offset: u64,
}

fn read_u16_le(data: &[u8], offset: usize) -> Option<u16> {
    let end = offset.checked_add(2)?;
    let slice = data.get(offset..end)?;
    let arr: [u8; 2] = slice.try_into().ok()?;
    Some(u16::from_le_bytes(arr))
}

fn read_u32_le(data: &[u8], offset: usize) -> Option<u32> {
    let end = offset.checked_add(4)?;
    let slice = data.get(offset..end)?;
    let arr: [u8; 4] = slice.try_into().ok()?;
    Some(u32::from_le_bytes(arr))
}

fn read_u64_le(data: &[u8], offset: usize) -> Option<u64> {
    let end = offset.checked_add(8)?;
    let slice = data.get(offset..end)?;
    let arr: [u8; 8] = slice.try_into().ok()?;
    Some(u64::from_le_bytes(arr))
}

fn find_eocd(data: &[u8]) -> Result<usize> {
    if data.len() < EOCD_MIN_LEN {
        return Err(crate::mp_err!("Invalid ZIP archive: file too short"));
    }
    let min_pos = data.len().saturating_sub(EOCD_MIN_LEN + EOCD_MAX_COMMENT);
    let max_pos = data.len() - EOCD_MIN_LEN;
    for pos in (min_pos..=max_pos).rev() {
        if data.get(pos..pos + 4) == Some(EOCD_SIG.as_slice())
            && let Some(comment_len) = read_u16_le(data, pos + 20)
            && pos + EOCD_MIN_LEN + usize::from(comment_len) == data.len()
        {
            return Ok(pos);
        }
    }
    Err(crate::mp_err!(
        "Invalid ZIP archive: missing End of Central Directory record"
    ))
}

fn parse_central_directory(data: &[u8]) -> Result<Vec<ZipEntry>> {
    let eocd_pos = find_eocd(data)?;

    let mut total_entries = u64::from(
        read_u16_le(data, eocd_pos + 10)
            .ok_or_else(|| crate::mp_err!("Invalid ZIP EOCD entry count"))?,
    );
    let mut cd_size = u64::from(
        read_u32_le(data, eocd_pos + 12)
            .ok_or_else(|| crate::mp_err!("Invalid ZIP EOCD central directory size"))?,
    );
    let mut cd_offset = u64::from(
        read_u32_le(data, eocd_pos + 16)
            .ok_or_else(|| crate::mp_err!("Invalid ZIP EOCD central directory offset"))?,
    );

    // Resolve ZIP64 EOCD when any 16/32-bit sentinel is maxed out.
    if total_entries == u64::from(u16::MAX)
        || cd_size == u64::from(u32::MAX)
        || cd_offset == u64::from(u32::MAX)
    {
        let locator_pos = eocd_pos
            .checked_sub(ZIP64_LOCATOR_LEN)
            .ok_or_else(|| crate::mp_err!("Invalid ZIP64 archive: missing locator"))?;
        if data.get(locator_pos..locator_pos + 4) != Some(ZIP64_LOCATOR_SIG.as_slice()) {
            return Err(crate::mp_err!(
                "Invalid ZIP64 archive: bad locator signature"
            ));
        }
        let z64_offset = read_u64_le(data, locator_pos + 8)
            .and_then(|v| usize::try_from(v).ok())
            .ok_or_else(|| crate::mp_err!("Invalid ZIP64 EOCD offset"))?;
        if z64_offset.saturating_add(ZIP64_EOCD_MIN_LEN) > data.len()
            || data.get(z64_offset..z64_offset + 4) != Some(ZIP64_EOCD_SIG.as_slice())
        {
            return Err(crate::mp_err!("Invalid ZIP64 EOCD record"));
        }
        total_entries = read_u64_le(data, z64_offset + 32)
            .ok_or_else(|| crate::mp_err!("Invalid ZIP64 entry count"))?;
        cd_size = read_u64_le(data, z64_offset + 40)
            .ok_or_else(|| crate::mp_err!("Invalid ZIP64 central directory size"))?;
        cd_offset = read_u64_le(data, z64_offset + 48)
            .ok_or_else(|| crate::mp_err!("Invalid ZIP64 central directory offset"))?;
    }

    let cd_start =
        usize::try_from(cd_offset).map_err(|_| crate::mp_err!("ZIP central directory overflow"))?;
    let cd_len =
        usize::try_from(cd_size).map_err(|_| crate::mp_err!("ZIP central directory overflow"))?;
    let cd_end = cd_start
        .checked_add(cd_len)
        .ok_or_else(|| crate::mp_err!("ZIP central directory bounds overflow"))?;
    if cd_end > data.len() {
        return Err(crate::mp_err!(
            "Invalid ZIP archive: central directory extends past end of file"
        ));
    }

    let entry_count = usize::try_from(total_entries)
        .map_err(|_| crate::mp_err!("ZIP entry count exceeds addressable memory"))?;
    let mut entries = Vec::with_capacity(entry_count.min(4096));
    let mut cursor = cd_start;

    for _ in 0..entry_count {
        let header_end = cursor
            .checked_add(CDFH_MIN_LEN)
            .ok_or_else(|| crate::mp_err!("ZIP central directory cursor overflow"))?;
        if header_end > cd_end || data.get(cursor..cursor + 4) != Some(CDFH_SIG.as_slice()) {
            return Err(crate::mp_err!(
                "Invalid ZIP archive: malformed central directory header"
            ));
        }

        let compression_method = read_u16_le(data, cursor + 10)
            .ok_or_else(|| crate::mp_err!("Invalid ZIP compression method"))?;
        let mut compressed_size = u64::from(
            read_u32_le(data, cursor + 20)
                .ok_or_else(|| crate::mp_err!("Invalid ZIP compressed size"))?,
        );
        let mut uncompressed_size = u64::from(
            read_u32_le(data, cursor + 24)
                .ok_or_else(|| crate::mp_err!("Invalid ZIP uncompressed size"))?,
        );
        let name_len = usize::from(
            read_u16_le(data, cursor + 28)
                .ok_or_else(|| crate::mp_err!("Invalid ZIP filename length"))?,
        );
        let extra_len = usize::from(
            read_u16_le(data, cursor + 30)
                .ok_or_else(|| crate::mp_err!("Invalid ZIP extra length"))?,
        );
        let comment_len = usize::from(
            read_u16_le(data, cursor + 32)
                .ok_or_else(|| crate::mp_err!("Invalid ZIP comment length"))?,
        );
        let mut local_header_offset = u64::from(
            read_u32_le(data, cursor + 42)
                .ok_or_else(|| crate::mp_err!("Invalid ZIP local header offset"))?,
        );

        let name_start = header_end;
        let name_end = name_start
            .checked_add(name_len)
            .ok_or_else(|| crate::mp_err!("ZIP filename bounds overflow"))?;
        let extra_end = name_end
            .checked_add(extra_len)
            .ok_or_else(|| crate::mp_err!("ZIP extra field bounds overflow"))?;
        let next_cursor = extra_end
            .checked_add(comment_len)
            .ok_or_else(|| crate::mp_err!("ZIP comment bounds overflow"))?;
        if next_cursor > cd_end {
            return Err(crate::mp_err!(
                "Invalid ZIP archive: central directory entry truncated"
            ));
        }

        let name_bytes = data
            .get(name_start..name_end)
            .ok_or_else(|| crate::mp_err!("Invalid ZIP filename slice"))?;
        let name = String::from_utf8_lossy(name_bytes).into_owned();

        // Parse ZIP64 extended information extra field (header ID 0x0001) when needed.
        if (uncompressed_size == u64::from(u32::MAX)
            || compressed_size == u64::from(u32::MAX)
            || local_header_offset == u64::from(u32::MAX))
            && let Some(extra) = data.get(name_end..extra_end)
        {
            apply_zip64_extra(
                extra,
                &mut uncompressed_size,
                &mut compressed_size,
                &mut local_header_offset,
            );
        }

        entries.push(ZipEntry {
            name,
            compression_method,
            compressed_size,
            uncompressed_size,
            local_header_offset,
        });

        cursor = next_cursor;
    }

    Ok(entries)
}

fn apply_zip64_extra(
    extra: &[u8],
    uncompressed_size: &mut u64,
    compressed_size: &mut u64,
    local_header_offset: &mut u64,
) {
    let mut pos: usize = 0;
    while pos.saturating_add(4) <= extra.len() {
        let Some(header_id) = read_u16_le(extra, pos) else {
            break;
        };
        let Some(field_size) = read_u16_le(extra, pos + 2).map(usize::from) else {
            break;
        };
        let field_start = pos + 4;
        let Some(field_end) = field_start.checked_add(field_size) else {
            break;
        };
        if field_end > extra.len() {
            break;
        }
        if header_id == 0x0001 {
            let mut cursor = field_start;
            if *uncompressed_size == u64::from(u32::MAX)
                && let Some(val) = read_u64_le(extra, cursor)
            {
                *uncompressed_size = val;
                cursor += 8;
            }
            if *compressed_size == u64::from(u32::MAX)
                && let Some(val) = read_u64_le(extra, cursor)
            {
                *compressed_size = val;
                cursor += 8;
            }
            if *local_header_offset == u64::from(u32::MAX)
                && let Some(val) = read_u64_le(extra, cursor)
            {
                *local_header_offset = val;
            }
            break;
        }
        pos = field_end;
    }
}

fn read_zip_entry(data: &[u8], entry: &ZipEntry, max_bytes: u64) -> Result<Vec<u8>> {
    if entry.uncompressed_size > max_bytes {
        return Err(crate::mp_err!(
            "ZIP entry '{}' declares uncompressed size {} bytes, exceeding limit of {max_bytes} bytes",
            entry.name,
            entry.uncompressed_size
        ));
    }

    let lfh_pos = usize::try_from(entry.local_header_offset)
        .map_err(|_| crate::mp_err!("ZIP local header offset overflow"))?;
    let lfh_end = lfh_pos
        .checked_add(LFH_MIN_LEN)
        .ok_or_else(|| crate::mp_err!("ZIP local header bounds overflow"))?;
    if lfh_end > data.len() || data.get(lfh_pos..lfh_pos + 4) != Some(LFH_SIG.as_slice()) {
        return Err(crate::mp_err!(
            "Invalid ZIP archive: malformed local file header for '{}'",
            entry.name
        ));
    }

    let name_len = usize::from(
        read_u16_le(data, lfh_pos + 26)
            .ok_or_else(|| crate::mp_err!("Invalid ZIP local filename length"))?,
    );
    let extra_len = usize::from(
        read_u16_le(data, lfh_pos + 28)
            .ok_or_else(|| crate::mp_err!("Invalid ZIP local extra length"))?,
    );
    let payload_start = lfh_end
        .checked_add(name_len)
        .and_then(|v| v.checked_add(extra_len))
        .ok_or_else(|| crate::mp_err!("ZIP payload offset overflow"))?;
    let comp_len = usize::try_from(entry.compressed_size)
        .map_err(|_| crate::mp_err!("ZIP compressed size overflow"))?;
    let payload_end = payload_start
        .checked_add(comp_len)
        .ok_or_else(|| crate::mp_err!("ZIP payload end overflow"))?;
    let payload = data.get(payload_start..payload_end).ok_or_else(|| {
        crate::mp_err!(
            "Invalid ZIP archive: payload for '{}' extends past end of file",
            entry.name
        )
    })?;

    match entry.compression_method {
        METHOD_STORED => {
            if payload.len() as u64 > max_bytes {
                return Err(crate::mp_err!(
                    "ZIP entry '{}' exceeds maximum allowed size of {max_bytes} bytes",
                    entry.name
                ));
            }
            Ok(payload.to_vec())
        }
        METHOD_DEFLATE => read_bounded(
            DeflateDecoder::new(Cursor::new(payload)),
            max_bytes,
            &format!("ZIP entry '{}'", entry.name),
        ),
        other => Err(crate::mp_err!(
            "Unsupported ZIP compression method {other} for entry '{}' (only Stored=0 and Deflate=8 are supported)",
            entry.name
        )),
    }
}

fn normalize_zip_path(name: &str) -> String {
    let normalized = name.replace('\\', "/");
    normalized
        .trim_start_matches("./")
        .trim_start_matches('/')
        .to_string()
}

fn select_har_entry(entries: &[ZipEntry]) -> Option<&ZipEntry> {
    let mut candidates: Vec<&ZipEntry> = entries
        .iter()
        .filter(|entry| {
            let norm = normalize_zip_path(&entry.name);
            !norm.ends_with('/')
                && !norm.starts_with("__MACOSX/")
                && norm.to_ascii_lowercase().ends_with(".har")
        })
        .collect();

    if candidates.is_empty() {
        return None;
    }

    // Prefer `har.har` (Playwright's standard entry name), then shallowest path.
    candidates.sort_by_key(|entry| {
        let norm = normalize_zip_path(&entry.name);
        let is_har_har = usize::from(!norm.eq_ignore_ascii_case("har.har"));
        let depth = norm.matches('/').count();
        (is_har_har, depth, norm)
    });

    candidates.first().copied()
}

fn extract_har_from_zip(data: &[u8]) -> Result<String> {
    let entries = parse_central_directory(data)?;
    let har_entry = select_har_entry(&entries)
        .ok_or_else(|| crate::mp_err!("ZIP archive does not contain a .har file"))?;

    let har_bytes = read_zip_entry(data, har_entry, MAX_HAR_DECOMPRESSED_BYTES)?;
    let har_json = String::from_utf8(har_bytes).map_err(|e| {
        crate::mp_err!(
            "HAR entry '{}' inside ZIP is not valid UTF-8: {e}",
            har_entry.name
        )
    })?;

    // Fast path: if no Playwright `_file` references appear, return directly without
    // re-parsing the HAR JSON through serde_json::Value.
    if !har_json.contains("\"_file\"") {
        return Ok(har_json);
    }

    let har_norm = normalize_zip_path(&har_entry.name);
    let har_dir = har_norm
        .rsplit_once('/')
        .map_or("", |(parent, _)| parent);

    let mut entry_map: FxHashMap<String, &ZipEntry> = FxHashMap::default();
    for entry in &entries {
        let norm = normalize_zip_path(&entry.name);
        if !norm.ends_with('/') {
            entry_map.insert(norm, entry);
        }
    }

    let mut root: serde_json::Value = serde_json::from_str(&har_json)?;
    let mut total_bytes = har_json.len() as u64;
    let mut modified = false;

    if let Some(har_entries) = root
        .get_mut("log")
        .and_then(|log| log.get_mut("entries"))
        .and_then(serde_json::Value::as_array_mut)
    {
        for entry in har_entries {
            if let Some(content) = entry
                .get_mut("response")
                .and_then(|resp| resp.get_mut("content"))
                .and_then(serde_json::Value::as_object_mut)
                && resolve_sidecar_file(data, &entry_map, har_dir, content, &mut total_bytes)?
            {
                modified = true;
            }
            if let Some(post_data) = entry
                .get_mut("request")
                .and_then(|req| req.get_mut("postData"))
                .and_then(serde_json::Value::as_object_mut)
                && resolve_sidecar_file(data, &entry_map, har_dir, post_data, &mut total_bytes)?
            {
                modified = true;
            }
        }
    }

    if modified {
        Ok(serde_json::to_string(&root)?)
    } else {
        Ok(har_json)
    }
}

fn resolve_sidecar_file(
    zip_bytes: &[u8],
    entry_map: &FxHashMap<String, &ZipEntry>,
    har_dir: &str,
    obj: &mut serde_json::Map<String, serde_json::Value>,
    total_bytes: &mut u64,
) -> Result<bool> {
    let has_text = obj
        .get("text")
        .and_then(serde_json::Value::as_str)
        .is_some_and(|s| !s.is_empty());
    if has_text {
        return Ok(false);
    }

    let Some(file_ref) = obj
        .get("_file")
        .and_then(serde_json::Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
    else {
        return Ok(false);
    };

    let normalized_ref = normalize_zip_path(&file_ref);
    let zip_entry = if har_dir.is_empty() {
        entry_map.get(&normalized_ref).copied()
    } else {
        let joined = format!("{har_dir}/{normalized_ref}");
        entry_map
            .get(&joined)
            .or_else(|| entry_map.get(&normalized_ref))
            .copied()
    };

    let Some(zip_entry) = zip_entry else {
        return Ok(false);
    };

    let remaining = MAX_ZIP_TOTAL_BYTES.saturating_sub(*total_bytes);
    let cap = remaining.min(MAX_HAR_DECOMPRESSED_BYTES);
    let body_bytes = read_zip_entry(zip_bytes, zip_entry, cap)?;
    *total_bytes = total_bytes.saturating_add(body_bytes.len() as u64);

    match String::from_utf8(body_bytes) {
        Ok(text) => {
            obj.insert("text".to_string(), serde_json::Value::String(text));
        }
        Err(utf8_err) => {
            let encoded = base64::engine::general_purpose::STANDARD.encode(utf8_err.into_bytes());
            obj.insert("text".to_string(), serde_json::Value::String(encoded));
            obj.insert(
                "encoding".to_string(),
                serde_json::Value::String("base64".to_string()),
            );
        }
    }

    Ok(true)
}
