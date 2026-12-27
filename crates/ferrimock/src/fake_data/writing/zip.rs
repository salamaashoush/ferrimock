//! Archives, which half of all file formats are.

use std::io::Write as _;

use flate2::{Compression, Crc, GzBuilder, write::DeflateEncoder};
use jiff::civil::Date;

struct Entry {
    name: String,
    crc: u32,
    packed: u32,
    size: u32,
    offset: u32,
    is_deflated: bool,
}

/// A zip file. The same content makes the same bytes, since every entry has the
/// day that the seed says instead of the time it was written at.
pub(super) struct Zip {
    out: Vec<u8>,
    entries: Vec<Entry>,
    day: u16,
}

impl Zip {
    pub fn new(day: Date) -> Self {
        let years = u16::try_from(day.year() - 1980).unwrap_or(0).min(127);
        let month = u16::try_from(day.month()).unwrap_or(1);
        Self {
            out: Vec::new(),
            entries: Vec::new(),
            day: (years << 9) | (month << 5) | u16::try_from(day.day()).unwrap_or(1),
        }
    }

    pub fn add(&mut self, name: &str, content: impl AsRef<[u8]>) {
        self.write(name, content.as_ref(), true);
    }

    /// As it is. Books want their type like that, and pictures get no smaller.
    pub fn store(&mut self, name: &str, content: impl AsRef<[u8]>) {
        self.write(name, content.as_ref(), false);
    }

    fn write(&mut self, name: &str, content: &[u8], deflate: bool) {
        let packed = if deflate {
            let mut encoder = DeflateEncoder::new(Vec::new(), Compression::default());
            // A vector takes what it is given.
            let _ = encoder.write_all(content);
            encoder.finish().unwrap_or_default()
        } else {
            content.to_vec()
        };
        let mut crc = Crc::new();
        crc.update(content);
        let entry = Entry {
            name: name.to_string(),
            crc: crc.sum(),
            packed: size(&packed),
            size: size(content),
            offset: size(&self.out),
            is_deflated: deflate,
        };
        self.out.extend(b"PK\x03\x04");
        self.header(&entry);
        self.out.extend(entry.name.as_bytes());
        self.out.extend(packed);
        self.entries.push(entry);
    }

    /// What a local entry and one of the directory have in common.
    fn header(&mut self, entry: &Entry) {
        let method: u16 = if entry.is_deflated { 8 } else { 0 };
        // Version 2.0, and names in UTF-8.
        for part in [20, 0x0800, method, 0, self.day] {
            self.out.extend(part.to_le_bytes());
        }
        for part in [entry.crc, entry.packed, entry.size] {
            self.out.extend(part.to_le_bytes());
        }
        let name = u16::try_from(entry.name.len()).unwrap_or(u16::MAX);
        self.out.extend(name.to_le_bytes());
        self.out.extend(0_u16.to_le_bytes());
    }

    pub fn finish(mut self) -> Vec<u8> {
        let start = size(&self.out);
        let entries = std::mem::take(&mut self.entries);
        for entry in &entries {
            self.out.extend(b"PK\x01\x02");
            self.out.extend(20_u16.to_le_bytes());
            self.header(entry);
            // No comment, on the first disk, nothing said of its attributes.
            self.out.extend([0; 10]);
            self.out.extend(entry.offset.to_le_bytes());
            self.out.extend(entry.name.as_bytes());
        }
        let length = size(&self.out) - start;
        let count = u16::try_from(entries.len()).unwrap_or(u16::MAX);
        self.out.extend(b"PK\x05\x06\0\0\0\0");
        self.out.extend(count.to_le_bytes());
        self.out.extend(count.to_le_bytes());
        self.out.extend(length.to_le_bytes());
        self.out.extend(start.to_le_bytes());
        self.out.extend(0_u16.to_le_bytes());
        self.out
    }
}

fn size(bytes: &[u8]) -> u32 {
    u32::try_from(bytes.len()).unwrap_or(u32::MAX)
}

pub(super) fn tar(files: &[(String, Vec<u8>)], moment: i64) -> Vec<u8> {
    let mut out = Vec::new();
    for (name, content) in files {
        let mut header = [0_u8; 512];
        let mut put = |at: usize, text: &str, most: usize| {
            for (place, byte) in header.iter_mut().skip(at).zip(text.bytes().take(most)) {
                *place = byte;
            }
        };
        put(0, name, 100);
        put(100, "0000644", 7);
        put(108, "0001750", 7);
        put(116, "0001750", 7);
        put(124, &format!("{:011o}", content.len()), 11);
        put(136, &format!("{:011o}", moment.max(0)), 11);
        // The sum is taken with blanks where it goes.
        put(148, "        ", 8);
        put(156, "0", 1);
        put(257, "ustar", 5);
        put(263, "00", 2);
        put(265, "user", 4);
        put(297, "user", 4);
        let sum: u32 = header.iter().copied().map(u32::from).sum();
        for (place, byte) in header
            .iter_mut()
            .skip(148)
            .zip(format!("{sum:06o}\0 ").bytes())
        {
            *place = byte;
        }
        out.extend(header);
        out.extend(content);
        out.resize(out.len().next_multiple_of(512), 0);
    }
    out.resize((out.len() + 1024).next_multiple_of(10240), 0);
    out
}

pub(super) fn gzip(name: &str, content: &[u8], moment: i64) -> Vec<u8> {
    let mut encoder = GzBuilder::new()
        .filename(name)
        .mtime(u32::try_from(moment).unwrap_or(0))
        .write(Vec::new(), Compression::default());
    let _ = encoder.write_all(content);
    encoder.finish().unwrap_or_default()
}
