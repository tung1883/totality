//! Bounds-checked little-endian readers for on-disk data (corrupt input must not panic).
use crate::{Error, Result};

fn arr<const N: usize>(b: &[u8], off: usize) -> Result<[u8; N]> {
    off.checked_add(N)
        .and_then(|end| b.get(off..end))
        .map(|s| s.try_into().unwrap())
        .ok_or_else(|| Error::apfs(format!("truncated record: need {N} bytes at offset {off}, have {}", b.len())))
}

pub fn u16(b: &[u8], off: usize) -> Result<u16> {
    Ok(u16::from_le_bytes(arr(b, off)?))
}
pub fn u32(b: &[u8], off: usize) -> Result<u32> {
    Ok(u32::from_le_bytes(arr(b, off)?))
}
pub fn u64(b: &[u8], off: usize) -> Result<u64> {
    Ok(u64::from_le_bytes(arr(b, off)?))
}
pub fn i64(b: &[u8], off: usize) -> Result<i64> {
    Ok(i64::from_le_bytes(arr(b, off)?))
}

pub fn put_u16(b: &mut [u8], off: usize, v: u16) {
    b[off..off + 2].copy_from_slice(&v.to_le_bytes());
}
pub fn put_u32(b: &mut [u8], off: usize, v: u32) {
    b[off..off + 4].copy_from_slice(&v.to_le_bytes());
}
pub fn put_u64(b: &mut [u8], off: usize, v: u64) {
    b[off..off + 8].copy_from_slice(&v.to_le_bytes());
}

/// `b[start..len-1]` (a name without its NUL); empty when the key is too short.
pub fn name_slice(key: &[u8], start: usize) -> &[u8] {
    if key.len() > start + 1 {
        &key[start..key.len() - 1]
    } else {
        &[]
    }
}
