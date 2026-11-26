//! PNG carrier codec — ported from icloud-s3/src/codec.rs (MIT).
//!
//! Arbitrary bytes are stored as lossless 24-bit RGB pixels starting at row 64.
//! Row 0-63 is a human-readable banner (not decoded here).
//! The preamble at pixel (0,64) encodes: magic(6) + json_len(u32 LE) + crc32(u32 LE) + reserved(u32 LE).
//! Then come json_len bytes of UTF-8 FrameHeader JSON, then the raw payload bytes.

use crc32fast::Hasher as Crc32Hasher;
use image::{ImageBuffer, Rgb};
use serde::{Deserialize, Serialize};
use totality_core::{Error, Result};

pub const FRAME_MAGIC: &[u8; 6] = b"ICS3\x00\x01";
pub const PREAMBLE_BYTES: usize = 18; // magic(6) + json_len(4) + crc32(4) + reserved(4)
pub const HUD_BANNER_HEIGHT: u32 = 64;
pub const MAX_SHARED_ALBUM_DIMENSION: u32 = 2048;
pub const MIN_FRAME_WIDTH: u32 = 560;
/// Maximum payload bytes that fit in a 2048×2048 frame (minus safety margin).
pub const MAX_CHUNK_BYTES: usize = 2048 * (2048 - 64) * 3 - 8192;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FrameHeader {
    pub object_key: String,
    pub chunk_index: u32,
    pub chunk_count: u32,
    pub payload_len: u32,
    /// Total bytes of the original object (sum of all chunk payloads).
    pub object_size: u64,
    /// Mtime of the original local file (seconds since Unix epoch).
    pub object_mtime: i64,
    pub object_sha256: String,
    pub content_type: String,
    pub etag: String,
}

fn pick_width(pixel_count: usize) -> u32 {
    if pixel_count <= (560 * 120) { 560 }
    else if pixel_count <= (1024 * 512) { 1024 }
    else { 2048 }
}

/// Encode `payload` as a PNG carrier image.
pub fn encode_object(
    object_key: &str,
    payload: &[u8],
    chunk_index: u32,
    chunk_count: u32,
    object_size: u64,
    object_mtime: i64,
    object_sha256: &str,
    content_type: &str,
    etag: &str,
) -> Result<Vec<u8>> {
    let header = FrameHeader {
        object_key: object_key.to_owned(),
        chunk_index,
        chunk_count,
        payload_len: payload.len() as u32,
        object_size,
        object_mtime,
        object_sha256: object_sha256.to_owned(),
        content_type: content_type.to_owned(),
        etag: etag.to_owned(),
    };

    let mut header_json = serde_json::to_vec(&header)
        .map_err(|e| Error::apfs(format!("pngstore encode: {e}")))?;
    // Pad to a multiple of 3 bytes so the preamble+header aligns cleanly to a pixel boundary.
    while (PREAMBLE_BYTES + header_json.len()) % 3 != 0 {
        header_json.push(b' ');
    }

    let mut crc = Crc32Hasher::new();
    crc.update(&header_json);
    crc.update(payload);
    let checksum = crc.finalize();

    // Assemble the byte stream: preamble + header JSON + payload.
    let mut stream = Vec::with_capacity(PREAMBLE_BYTES + header_json.len() + payload.len());
    stream.extend_from_slice(FRAME_MAGIC);
    stream.extend_from_slice(&(header_json.len() as u32).to_le_bytes());
    stream.extend_from_slice(&checksum.to_le_bytes());
    stream.extend_from_slice(&0u32.to_le_bytes()); // reserved
    stream.extend_from_slice(&header_json);
    stream.extend_from_slice(payload);

    // Pack bytes into RGB pixels (3 bytes per pixel).
    let pixel_count = stream.len().div_ceil(3);
    let width = pick_width(pixel_count);
    let data_rows = (pixel_count as u32).div_ceil(width).max(96 - HUD_BANNER_HEIGHT);
    let height = HUD_BANNER_HEIGHT + data_rows;

    let mut img: ImageBuffer<Rgb<u8>, Vec<u8>> = ImageBuffer::new(width, height);

    // Fill unused pixels with a deterministic pattern.
    for pixel in img.pixels_mut() {
        *pixel = Rgb([0x1a, 0x1a, 0x2e]);
    }

    // Write stream bytes row by row starting at y = HUD_BANNER_HEIGHT.
    let mut pos = 0usize;
    'outer: for y in HUD_BANNER_HEIGHT..height {
        for x in 0..width {
            if pos >= stream.len() { break 'outer; }
            let r = stream[pos];
            let g = stream.get(pos + 1).copied().unwrap_or(0);
            let b = stream.get(pos + 2).copied().unwrap_or(0);
            img.put_pixel(x, y, Rgb([r, g, b]));
            pos += 3;
        }
    }

    // Encode as PNG.
    let mut buf = std::io::Cursor::new(Vec::new());
    img.write_to(&mut buf, image::ImageFormat::Png)
        .map_err(|e| Error::apfs(format!("pngstore PNG encode: {e}")))?;
    Ok(buf.into_inner())
}

/// Decode a PNG carrier image back to (FrameHeader, payload bytes).
pub fn decode_frame(png_bytes: &[u8]) -> Result<(FrameHeader, Vec<u8>)> {
    let img = image::load_from_memory_with_format(png_bytes, image::ImageFormat::Png)
        .map_err(|e| Error::apfs(format!("pngstore PNG decode: {e}")))?
        .into_rgb8();

    let width = img.width();
    let height = img.height();
    if height <= HUD_BANNER_HEIGHT {
        return Err(Error::apfs("pngstore: image too short"));
    }

    // Extract the byte stream from pixel data starting at row 64.
    let data_rows = height - HUD_BANNER_HEIGHT;
    let total_pixels = (width * data_rows) as usize;
    let mut stream = Vec::with_capacity(total_pixels * 3);
    for y in HUD_BANNER_HEIGHT..height {
        for x in 0..width {
            let Rgb([r, g, b]) = *img.get_pixel(x, y);
            stream.push(r);
            stream.push(g);
            stream.push(b);
        }
    }

    if stream.len() < PREAMBLE_BYTES {
        return Err(Error::apfs("pngstore: stream too short for preamble"));
    }

    // Parse preamble.
    if &stream[..6] != FRAME_MAGIC.as_ref() {
        return Err(Error::apfs("pngstore: bad magic"));
    }
    let json_len = u32::from_le_bytes(stream[6..10].try_into().unwrap()) as usize;
    let stored_crc = u32::from_le_bytes(stream[10..14].try_into().unwrap());
    // bytes 14..18 are reserved

    let header_start = PREAMBLE_BYTES;
    let header_end = header_start + json_len;
    if stream.len() < header_end {
        return Err(Error::apfs("pngstore: stream too short for header"));
    }

    let header: FrameHeader = serde_json::from_slice(&stream[header_start..header_end])
        .map_err(|e| Error::apfs(format!("pngstore: bad header JSON: {e}")))?;

    let payload_start = header_end;
    let payload_end = payload_start + header.payload_len as usize;
    if stream.len() < payload_end {
        return Err(Error::apfs("pngstore: stream too short for payload"));
    }
    let payload = stream[payload_start..payload_end].to_vec();

    // Verify CRC32.
    let mut crc = Crc32Hasher::new();
    crc.update(&stream[header_start..header_end]);
    crc.update(&payload);
    if crc.finalize() != stored_crc {
        return Err(Error::apfs("pngstore: CRC32 mismatch"));
    }

    Ok((header, payload))
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::{Digest, Sha256};

    fn sha256_hex(b: &[u8]) -> String {
        format!("{:x}", Sha256::digest(b))
    }

    fn roundtrip(payload: &[u8]) {
        let sha = sha256_hex(payload);
        let png = encode_object("test/key.bin", payload, 0, 1, payload.len() as u64, 1700000000, &sha, "application/octet-stream", "etag")
            .unwrap();
        let (hdr, decoded) = decode_frame(&png).unwrap();
        assert_eq!(decoded, payload);
        assert_eq!(hdr.object_key, "test/key.bin");
        assert_eq!(hdr.chunk_index, 0);
        assert_eq!(hdr.chunk_count, 1);
        assert_eq!(hdr.object_sha256, sha);
    }

    #[test] fn empty()       { roundtrip(&[]); }
    #[test] fn one_byte()    { roundtrip(&[0x42]); }
    #[test] fn three_bytes() { roundtrip(&[1, 2, 3]); }
    #[test] fn one_kb()      { roundtrip(&vec![0xab; 1024]); }
    #[test] fn one_mb()      { roundtrip(&vec![0x7f; 1024 * 1024]); }
    #[test] fn near_max()    { roundtrip(&vec![0x55; MAX_CHUNK_BYTES - 1]); }
}
