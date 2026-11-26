/// YouTube Data API v3 provider.
///
/// Data is encoded into MJPEG AVI video:
/// - 1280×720 frames at 1 fps
/// - Each byte encoded as a 16×16-pixel grayscale block (80×45 = 3600 blocks/frame)
/// - Frame capacity: 3600 bytes
///
/// Auth: OAuth2 refresh_token flow.
/// Upload: resumable upload endpoint.
/// Download: videos.list?part=fileDetails returns downloadUrl (uploader only).
use super::PhotoProvider;
use totality_core::{Error, Result};
use image::{ImageBuffer, Rgb};
use reqwest::blocking::Client;
use serde_json::Value;

const FRAME_W: u32 = 1280;
const FRAME_H: u32 = 720;
const BLOCK_SZ: u32 = 16;
const COLS: u32 = FRAME_W / BLOCK_SZ; // 80
const ROWS: u32 = FRAME_H / BLOCK_SZ; // 45
const BYTES_PER_FRAME: usize = (COLS * ROWS) as usize; // 3600

pub struct YoutubeProvider {
    client_id: String,
    client_secret: String,
    refresh_token: String,
    client: Client,
}

impl YoutubeProvider {
    pub fn new(client_id: &str, client_secret: &str, refresh_token: &str) -> Self {
        Self {
            client_id: client_id.to_string(),
            client_secret: client_secret.to_string(),
            refresh_token: refresh_token.to_string(),
            client: Client::new(),
        }
    }

    fn access_token(&self) -> Result<String> {
        let resp = self
            .client
            .post("https://oauth2.googleapis.com/token")
            .form(&[
                ("client_id", self.client_id.as_str()),
                ("client_secret", self.client_secret.as_str()),
                ("refresh_token", self.refresh_token.as_str()),
                ("grant_type", "refresh_token"),
            ])
            .send()
            .map_err(|e| Error::apfs(format!("youtube token refresh: {e}")))?;

        let json: Value = resp
            .json()
            .map_err(|e| Error::apfs(format!("youtube token json: {e}")))?;

        json["access_token"]
            .as_str()
            .map(|s| s.to_string())
            .ok_or_else(|| {
                let err = json["error_description"].as_str().unwrap_or("unknown");
                Error::apfs(format!("youtube token: {err}"))
            })
    }
}

// ── Video encoding ────────────────────────────────────────────────────────────

fn encode_frame(data: &[u8]) -> Vec<u8> {
    // Build 1280×720 RGB image: each byte = 16×16 grayscale block.
    // Leftover blocks (if data < BYTES_PER_FRAME) filled with 0.
    let mut pixels = vec![0u8; (FRAME_W * FRAME_H * 3) as usize];
    for (i, &byte) in data.iter().enumerate().take(BYTES_PER_FRAME) {
        let col = (i as u32) % COLS;
        let row = (i as u32) / COLS;
        let bx = col * BLOCK_SZ;
        let by = row * BLOCK_SZ;
        for dy in 0..BLOCK_SZ {
            for dx in 0..BLOCK_SZ {
                let px = bx + dx;
                let py = by + dy;
                let off = ((py * FRAME_W + px) * 3) as usize;
                pixels[off] = byte;
                pixels[off + 1] = byte;
                pixels[off + 2] = byte;
            }
        }
    }

    let img: ImageBuffer<Rgb<u8>, Vec<u8>> =
        ImageBuffer::from_raw(FRAME_W, FRAME_H, pixels).expect("image buffer");

    let mut jpg = Vec::new();
    let mut cursor = std::io::Cursor::new(&mut jpg);
    img.write_to(&mut cursor, image::ImageFormat::Jpeg)
        .expect("jpeg encode");
    jpg
}

fn decode_frame_data(jpeg_bytes: &[u8]) -> Result<Vec<u8>> {
    let img = image::load_from_memory_with_format(jpeg_bytes, image::ImageFormat::Jpeg)
        .map_err(|e| Error::apfs(format!("youtube decode jpeg: {e}")))?
        .into_rgb8();

    let mut data = Vec::with_capacity(BYTES_PER_FRAME);
    for row in 0..ROWS {
        for col in 0..COLS {
            // Sample center pixel of each block
            let px = col * BLOCK_SZ + BLOCK_SZ / 2;
            let py = row * BLOCK_SZ + BLOCK_SZ / 2;
            let pixel = img.get_pixel(px, py);
            data.push(pixel.0[0]);
        }
    }
    Ok(data)
}

// ── RIFF/AVI container ───────────────────────────────────────────────────────

fn write_u32_le(buf: &mut Vec<u8>, v: u32) {
    buf.extend_from_slice(&v.to_le_bytes());
}

fn write_fourcc(buf: &mut Vec<u8>, s: &[u8; 4]) {
    buf.extend_from_slice(s);
}

fn encode_avi(jpeg_frames: &[Vec<u8>]) -> Vec<u8> {
    let n_frames = jpeg_frames.len() as u32;
    let max_frame = jpeg_frames.iter().map(|f| f.len()).max().unwrap_or(0) as u32;

    // ── Build movi chunk ────────────────────────────────────────────────────
    let mut movi_data: Vec<u8> = Vec::new();
    // Track each frame's offset (relative to start of movi LIST payload, after 'movi' fourcc)
    // The movi LIST header is: 'LIST'(4) + size(4) + 'movi'(4) = 12 bytes
    // Offsets in idx1 are from the start of the movi LIST chunk ('L' of LIST),
    // so first frame offset = 12 (past the 12-byte LIST header)
    let mut frame_offsets: Vec<u32> = Vec::new();
    let mut frame_sizes: Vec<u32> = Vec::new();

    for frame in jpeg_frames {
        // Offset is from 'L' of LIST, so: 12 (LIST header) + bytes already in movi_data
        let offset = 12u32 + mowi_data_len(&movi_data);
        frame_offsets.push(offset);
        frame_sizes.push(frame.len() as u32);

        write_fourcc(&mut movi_data, b"00dc");
        write_u32_le(&mut movi_data, frame.len() as u32);
        movi_data.extend_from_slice(frame);
        // RIFF chunks must be word-aligned
        if frame.len() % 2 != 0 {
            movi_data.push(0);
        }
    }

    // ── Build idx1 chunk ────────────────────────────────────────────────────
    let mut idx1_data: Vec<u8> = Vec::new();
    for (i, (&off, &sz)) in frame_offsets.iter().zip(frame_sizes.iter()).enumerate() {
        let _ = i;
        write_fourcc(&mut idx1_data, b"00dc");
        write_u32_le(&mut idx1_data, 0x10); // AVIIF_KEYFRAME
        write_u32_le(&mut idx1_data, off);
        write_u32_le(&mut idx1_data, sz);
    }

    // ── Build hdrl: avih ────────────────────────────────────────────────────
    let mut avih: Vec<u8> = Vec::new();
    write_u32_le(&mut avih, 1_000_000); // dwMicroSecPerFrame = 1 fps
    write_u32_le(&mut avih, max_frame); // dwMaxBytesPerSec
    write_u32_le(&mut avih, 0); // dwPaddingGranularity
    write_u32_le(&mut avih, 0x10); // dwFlags = AVIF_HASINDEX
    write_u32_le(&mut avih, n_frames); // dwTotalFrames
    write_u32_le(&mut avih, 0); // dwInitialFrames
    write_u32_le(&mut avih, 1); // dwStreams
    write_u32_le(&mut avih, max_frame); // dwSuggestedBufferSize
    write_u32_le(&mut avih, FRAME_W);
    write_u32_le(&mut avih, FRAME_H);
    for _ in 0..4 {
        write_u32_le(&mut avih, 0); // dwReserved
    }

    // ── Build hdrl: strh ────────────────────────────────────────────────────
    let mut strh: Vec<u8> = Vec::new();
    write_fourcc(&mut strh, b"vids"); // fccType
    write_fourcc(&mut strh, b"MJPG"); // fccHandler
    write_u32_le(&mut strh, 0); // dwFlags
    strh.extend_from_slice(&0u16.to_le_bytes()); // wPriority
    strh.extend_from_slice(&0u16.to_le_bytes()); // wLanguage
    write_u32_le(&mut strh, 0); // dwInitialFrames
    write_u32_le(&mut strh, 1); // dwScale
    write_u32_le(&mut strh, 1); // dwRate (1 fps)
    write_u32_le(&mut strh, 0); // dwStart
    write_u32_le(&mut strh, n_frames); // dwLength
    write_u32_le(&mut strh, max_frame); // dwSuggestedBufferSize
    write_u32_le(&mut strh, 10000); // dwQuality
    write_u32_le(&mut strh, 0); // dwSampleSize
    // rcFrame: left, top, right, bottom (each i16)
    strh.extend_from_slice(&0i16.to_le_bytes());
    strh.extend_from_slice(&0i16.to_le_bytes());
    strh.extend_from_slice(&(FRAME_W as i16).to_le_bytes());
    strh.extend_from_slice(&(FRAME_H as i16).to_le_bytes());

    // ── Build hdrl: strf (BITMAPINFOHEADER) ─────────────────────────────────
    let mut strf: Vec<u8> = Vec::new();
    write_u32_le(&mut strf, 40); // biSize
    write_u32_le(&mut strf, FRAME_W);
    write_u32_le(&mut strf, FRAME_H); // positive = bottom-up (OK for MJPEG)
    strf.extend_from_slice(&1u16.to_le_bytes()); // biPlanes
    strf.extend_from_slice(&24u16.to_le_bytes()); // biBitCount
    write_fourcc(&mut strf, b"MJPG"); // biCompression
    write_u32_le(&mut strf, 0); // biSizeImage
    write_u32_le(&mut strf, 0); // biXPelsPerMeter
    write_u32_le(&mut strf, 0); // biYPelsPerMeter
    write_u32_le(&mut strf, 0); // biClrUsed
    write_u32_le(&mut strf, 0); // biClrImportant

    // ── Assemble strl LIST ───────────────────────────────────────────────────
    // strl = LIST(strh_chunk + strf_chunk)
    let strh_chunk = make_chunk(b"strh", &strh);
    let strf_chunk = make_chunk(b"strf", &strf);
    let strl_payload: Vec<u8> = [strh_chunk, strf_chunk].concat();
    let strl = make_list(b"strl", &strl_payload);

    // ── Assemble hdrl LIST ───────────────────────────────────────────────────
    let avih_chunk = make_chunk(b"avih", &avih);
    let hdrl_payload: Vec<u8> = [avih_chunk, strl].concat();
    let hdrl = make_list(b"hdrl", &hdrl_payload);

    // ── Assemble movi LIST ───────────────────────────────────────────────────
    let movi = make_list(b"movi", &movi_data);

    // ── Assemble idx1 chunk ──────────────────────────────────────────────────
    let idx1 = make_chunk(b"idx1", &idx1_data);

    // ── Assemble AVI RIFF ────────────────────────────────────────────────────
    let avi_payload: Vec<u8> = [hdrl, movi, idx1].concat();
    make_riff(b"AVI ", &avi_payload)
}

fn mowi_data_len(movi_data: &[u8]) -> u32 {
    movi_data.len() as u32
}

fn make_chunk(fourcc: &[u8; 4], data: &[u8]) -> Vec<u8> {
    let mut v = Vec::with_capacity(8 + data.len());
    v.extend_from_slice(fourcc);
    v.extend_from_slice(&(data.len() as u32).to_le_bytes());
    v.extend_from_slice(data);
    if data.len() % 2 != 0 { v.push(0); }
    v
}

fn make_list(list_type: &[u8; 4], data: &[u8]) -> Vec<u8> {
    // LIST chunk: 'LIST' + size(4 + data.len) + list_type(4) + data
    let size = 4u32 + data.len() as u32;
    let mut v = Vec::with_capacity(12 + data.len());
    v.extend_from_slice(b"LIST");
    v.extend_from_slice(&size.to_le_bytes());
    v.extend_from_slice(list_type);
    v.extend_from_slice(data);
    v
}

fn make_riff(form_type: &[u8; 4], data: &[u8]) -> Vec<u8> {
    let size = 4u32 + data.len() as u32;
    let mut v = Vec::with_capacity(12 + data.len());
    v.extend_from_slice(b"RIFF");
    v.extend_from_slice(&size.to_le_bytes());
    v.extend_from_slice(form_type);
    v.extend_from_slice(data);
    v
}

fn data_to_avi(data: &[u8]) -> Vec<u8> {
    let frames: Vec<Vec<u8>> = data
        .chunks(BYTES_PER_FRAME)
        .map(|chunk| encode_frame(chunk))
        .collect();
    encode_avi(&frames)
}

fn avi_to_data(avi_bytes: &[u8]) -> Result<Vec<u8>> {
    // Parse AVI by scanning for '00dc' chunks inside movi
    // Simple linear scan: find 'LIST' + 'movi', then iterate '00dc' chunks
    let pos = find_movi(avi_bytes)
        .ok_or_else(|| Error::apfs("youtube decode: no movi LIST found"))?;

    let movi_size = u32::from_le_bytes(avi_bytes[pos + 4..pos + 8].try_into().unwrap()) as usize;
    let movi_end = pos + 8 + movi_size; // end of movi LIST content
    let mut cursor = pos + 12; // skip 'LIST' + size + 'movi'

    let mut all_data = Vec::new();
    while cursor + 8 <= movi_end && cursor + 8 <= avi_bytes.len() {
        let tag = &avi_bytes[cursor..cursor + 4];
        let chunk_size =
            u32::from_le_bytes(avi_bytes[cursor + 4..cursor + 8].try_into().unwrap()) as usize;
        cursor += 8;

        if tag == b"00dc" {
            if cursor + chunk_size <= avi_bytes.len() {
                let frame_bytes = &avi_bytes[cursor..cursor + chunk_size];
                let decoded = decode_frame_data(frame_bytes)?;
                all_data.extend_from_slice(&decoded);
            }
        }

        cursor += chunk_size;
        if chunk_size % 2 != 0 { cursor += 1; } // alignment
    }

    Ok(all_data)
}

fn find_movi(data: &[u8]) -> Option<usize> {
    // Search for b"LIST" followed (8 bytes later) by b"movi"
    let mut i = 0;
    while i + 12 <= data.len() {
        if &data[i..i + 4] == b"LIST" && &data[i + 8..i + 12] == b"movi" {
            return Some(i);
        }
        i += 1;
    }
    None
}

// ── Provider impl ─────────────────────────────────────────────────────────────

impl PhotoProvider for YoutubeProvider {
    fn name(&self) -> &'static str { "youtube" }

    fn upload(&self, png_bytes: &[u8], photo_name: &str) -> Result<String> {
        let token = self.access_token()?;
        let avi = data_to_avi(png_bytes);

        // ── Step 1: initiate resumable upload ───────────────────────────────
        let init_resp = self
            .client
            .post("https://www.googleapis.com/upload/youtube/v3/videos?uploadType=resumable&part=snippet,status")
            .bearer_auth(&token)
            .header("X-Upload-Content-Type", "video/x-msvideo")
            .header("X-Upload-Content-Length", avi.len().to_string())
            .json(&serde_json::json!({
                "snippet": {
                    "title": photo_name,
                    "description": "totality-pngstore chunk",
                    "categoryId": "22"
                },
                "status": {
                    "privacyStatus": "unlisted"
                }
            }))
            .send()
            .map_err(|e| Error::apfs(format!("youtube upload init: {e}")))?;

        if !init_resp.status().is_success() {
            return Err(Error::apfs(format!(
                "youtube upload init: HTTP {}",
                init_resp.status()
            )));
        }

        let upload_url = init_resp
            .headers()
            .get("Location")
            .and_then(|v| v.to_str().ok())
            .map(|s| s.to_string())
            .ok_or_else(|| Error::apfs("youtube upload init: no Location header"))?;

        // ── Step 2: upload video bytes ───────────────────────────────────────
        let upload_resp = self
            .client
            .put(&upload_url)
            .bearer_auth(&token)
            .header("Content-Type", "video/x-msvideo")
            .body(avi)
            .send()
            .map_err(|e| Error::apfs(format!("youtube upload: {e}")))?;

        if !upload_resp.status().is_success() {
            return Err(Error::apfs(format!(
                "youtube upload: HTTP {}",
                upload_resp.status()
            )));
        }

        let json: Value = upload_resp
            .json()
            .map_err(|e| Error::apfs(format!("youtube upload json: {e}")))?;

        json["id"]
            .as_str()
            .map(|s| s.to_string())
            .ok_or_else(|| Error::apfs("youtube upload: no video id in response"))
    }

    fn download(&self, id: &str) -> Result<Vec<u8>> {
        let token = self.access_token()?;

        // Get the download URL from fileDetails
        let meta_resp = self
            .client
            .get("https://www.googleapis.com/youtube/v3/videos")
            .bearer_auth(&token)
            .query(&[("id", id), ("part", "fileDetails")])
            .send()
            .map_err(|e| Error::apfs(format!("youtube meta: {e}")))?;

        let json: Value = meta_resp
            .json()
            .map_err(|e| Error::apfs(format!("youtube meta json: {e}")))?;

        let download_url = json["items"][0]["fileDetails"]["downloadUrl"]
            .as_str()
            .ok_or_else(|| {
                Error::apfs(
                    "youtube download: no downloadUrl — video may still be processing, \
                     or use yt-dlp as a fallback",
                )
            })?
            .to_string();

        let avi_bytes = self
            .client
            .get(&download_url)
            .bearer_auth(&token)
            .send()
            .map_err(|e| Error::apfs(format!("youtube download: {e}")))?
            .bytes()
            .map_err(|e| Error::apfs(format!("youtube download read: {e}")))?;

        avi_to_data(&avi_bytes)
    }

    fn delete(&self, id: &str) -> Result<()> {
        let token = self.access_token()?;

        let resp = self
            .client
            .delete("https://www.googleapis.com/youtube/v3/videos")
            .bearer_auth(&token)
            .query(&[("id", id)])
            .send()
            .map_err(|e| Error::apfs(format!("youtube delete: {e}")))?;

        if !resp.status().is_success() && resp.status().as_u16() != 204 {
            return Err(Error::apfs(format!("youtube delete: HTTP {}", resp.status())));
        }

        Ok(())
    }
}
