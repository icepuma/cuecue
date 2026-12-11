//! Writing zips as Go's `archive/zip` does with `Writer.Create`: every file deflated at level 5
//! (see [`crate::flate`]) with a data descriptor, no timestamps, so that module zips are
//! byte-identical to Go `cue`'s.

#![allow(clippy::cast_possible_truncation)]

use crate::flate::deflate;

const FILE_HEADER_SIGNATURE: u32 = 0x0403_4b50;
const DIRECTORY_HEADER_SIGNATURE: u32 = 0x0201_4b50;
const DIRECTORY_END_SIGNATURE: u32 = 0x0605_4b50;
const DIRECTORY64_LOC_SIGNATURE: u32 = 0x0706_4b50;
const DIRECTORY64_END_SIGNATURE: u32 = 0x0606_4b50;
const DATA_DESCRIPTOR_SIGNATURE: u32 = 0x0807_4b50;
const DIRECTORY64_END_LEN: u64 = 56;
const ZIP_VERSION20: u16 = 20;
const ZIP_VERSION45: u16 = 45;
const ZIP64_EXTRA_ID: u16 = 0x0001;
const UINT16_MAX: u64 = (1 << 16) - 1;
const UINT32_MAX: u64 = (1 << 32) - 1;
const STORE: u16 = 0;
const DEFLATE: u16 = 8;

/// A zip archive being written, like Go's `zip.Writer` used through `Create`.
#[derive(Debug, Default)]
pub struct ZipWriter {
    out: Vec<u8>,
    dir: Vec<Header>,
}

#[derive(Debug)]
struct Header {
    name: String,
    reader_version: u16,
    flags: u16,
    method: u16,
    crc32: u32,
    compressed: u64,
    uncompressed: u64,
    offset: u64,
}

fn u16le(b: &mut Vec<u8>, v: u16) {
    b.extend_from_slice(&v.to_le_bytes());
}

fn u32le(b: &mut Vec<u8>, v: u32) {
    b.extend_from_slice(&v.to_le_bytes());
}

fn u64le(b: &mut Vec<u8>, v: u64) {
    b.extend_from_slice(&v.to_le_bytes());
}

/// `detectUTF8`'s `require`: whether the name needs the UTF-8 flag (a Rust string is always
/// valid UTF-8).
fn requires_utf8(s: &str) -> bool {
    s.chars()
        .any(|r| (r as u32) < 0x20 || (r as u32) > 0x7d || r == '\\')
}

impl ZipWriter {
    pub fn new() -> Self {
        Self::default()
    }

    /// `Create(name)` and writing `data` to it. A name ending in `/` is a directory, which
    /// holds no data.
    pub fn add(&mut self, name: &str, data: &[u8]) -> Result<(), String> {
        if name.len() > UINT16_MAX as usize {
            return Err("zip: FileHeader.Name too long".to_owned());
        }
        let is_dir = name.ends_with('/');
        if is_dir && !data.is_empty() {
            return Err("zip: write to directory".to_owned());
        }
        let mut flags = 0u16;
        if requires_utf8(name) {
            flags |= 0x800;
        }
        let mut h = Header {
            name: name.to_owned(),
            reader_version: ZIP_VERSION20,
            flags,
            method: if is_dir { STORE } else { DEFLATE },
            crc32: 0,
            compressed: 0,
            uncompressed: 0,
            offset: self.out.len() as u64,
        };
        if !is_dir {
            h.flags |= 0x8;
        }
        // `writeHeader`: sizes and checksum follow in the data descriptor.
        let out = &mut self.out;
        u32le(out, FILE_HEADER_SIGNATURE);
        u16le(out, h.reader_version);
        u16le(out, h.flags);
        u16le(out, h.method);
        u16le(out, 0); // modified time
        u16le(out, 0); // modified date
        u32le(out, 0);
        u32le(out, 0);
        u32le(out, 0);
        u16le(out, name.len() as u16);
        u16le(out, 0);
        out.extend_from_slice(name.as_bytes());
        if !is_dir {
            let compressed = deflate(data);
            out.extend_from_slice(&compressed);
            h.crc32 = crc32fast::hash(data);
            h.compressed = compressed.len() as u64;
            h.uncompressed = data.len() as u64;
            // `fileWriter.close` and `writeDataDescriptor`.
            let zip64 = h.compressed > UINT32_MAX || h.uncompressed > UINT32_MAX;
            u32le(out, DATA_DESCRIPTOR_SIGNATURE);
            u32le(out, h.crc32);
            if zip64 {
                h.reader_version = ZIP_VERSION45;
                u64le(out, h.compressed);
                u64le(out, h.uncompressed);
            } else {
                u32le(out, h.compressed as u32);
                u32le(out, h.uncompressed as u32);
            }
        }
        self.dir.push(h);
        Ok(())
    }

    /// `Close`: the central directory and its end records; returns the archive.
    pub fn finish(mut self) -> Vec<u8> {
        let start = self.out.len() as u64;
        let mut used_zip64 = false;
        let out = &mut self.out;
        for h in &self.dir {
            let mut reader_version = h.reader_version;
            let mut extra = Vec::new();
            if h.compressed >= UINT32_MAX || h.uncompressed >= UINT32_MAX || h.offset >= UINT32_MAX
            {
                used_zip64 = true;
                reader_version = reader_version.max(ZIP_VERSION45);
                let mut body = Vec::new();
                if h.uncompressed >= UINT32_MAX {
                    u64le(&mut body, h.uncompressed);
                }
                if h.compressed >= UINT32_MAX {
                    u64le(&mut body, h.compressed);
                }
                if h.offset >= UINT32_MAX {
                    u64le(&mut body, h.offset);
                }
                u16le(&mut extra, ZIP64_EXTRA_ID);
                u16le(&mut extra, body.len() as u16);
                extra.extend_from_slice(&body);
            }
            u32le(out, DIRECTORY_HEADER_SIGNATURE);
            u16le(out, ZIP_VERSION20); // creator version
            u16le(out, reader_version);
            u16le(out, h.flags);
            u16le(out, h.method);
            u16le(out, 0);
            u16le(out, 0);
            u32le(out, h.crc32);
            u32le(out, h.compressed.min(UINT32_MAX) as u32);
            u32le(out, h.uncompressed.min(UINT32_MAX) as u32);
            u16le(out, h.name.len() as u16);
            u16le(out, extra.len() as u16);
            u16le(out, 0); // comment
            u16le(out, 0); // disk number start
            u16le(out, 0); // internal attributes
            u32le(out, 0); // external attributes
            u32le(out, h.offset.min(UINT32_MAX) as u32);
            out.extend_from_slice(h.name.as_bytes());
            out.extend_from_slice(&extra);
        }
        let end = out.len() as u64;
        let records = self.dir.len() as u64;
        let size = end - start;
        let offset = start;
        if used_zip64 || records >= UINT16_MAX || size >= UINT32_MAX || offset >= UINT32_MAX {
            u32le(out, DIRECTORY64_END_SIGNATURE);
            u64le(out, DIRECTORY64_END_LEN - 12);
            u16le(out, ZIP_VERSION45);
            u16le(out, ZIP_VERSION45);
            u32le(out, 0);
            u32le(out, 0);
            u64le(out, records);
            u64le(out, records);
            u64le(out, size);
            u64le(out, offset);
            u32le(out, DIRECTORY64_LOC_SIGNATURE);
            u32le(out, 0);
            u64le(out, end);
            u32le(out, 1);
        }
        u32le(out, DIRECTORY_END_SIGNATURE);
        u16le(out, 0);
        u16le(out, 0);
        u16le(out, records.min(UINT16_MAX) as u16);
        u16le(out, records.min(UINT16_MAX) as u16);
        u32le(out, size.min(UINT32_MAX) as u32);
        u32le(out, offset.min(UINT32_MAX) as u32);
        u16le(out, 0); // comment
        self.out
    }
}
