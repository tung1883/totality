//! LZNT1, the compression NTFS uses for files marked compressed. A stream is a series of chunks. Each starts with a two-byte
//! header: bits 0-11 are the size of the chunk's data minus one, bits 12-14 are 3, bit 15 says the data is compressed (otherwise
//! it is stored as it is). A chunk decompresses to 4096 bytes (the last one of a stream may be shorter). A header of zero ends the stream.
//! Compressed data is groups of one flag byte and up to eight items, least significant flag bit first: a clear bit is a literal byte,
//! a set bit is a two-byte token that copies earlier output of the same chunk. The token's split between offset and length depends on
//! how much of the chunk has been written: the offset takes as many bits as it needs to reach back to the chunk's start (at least 4).
//! Checked against test vectors made by Windows' own compressor, see `tools/lab/make-lznt1-vectors.py`.

const CHUNK: usize = 4096;

/// Decompresses a whole stream. Stops at the end of the input, at a header of zero, or once `limit` bytes are made. `Err` when the stream
/// is damaged (a chunk runs past the input, a wrong signature, a copy from before the chunk's start): nothing of a damaged stream is trusted.
pub fn decompress(input: &[u8], limit: usize) -> Result<Vec<u8>, &'static str> {
    let mut out: Vec<u8> = Vec::with_capacity(limit.min(1 << 20));
    let mut at = 0usize;
    while at + 2 <= input.len() && out.len() < limit {
        let header = u16::from_le_bytes([input[at], input[at + 1]]);
        if header == 0 {
            break;
        }
        if (header >> 12) & 7 != 3 {
            return Err("a chunk header with a wrong signature");
        }
        let data_len = (header & 0x0FFF) as usize + 1;
        let data = input.get(at + 2..at + 2 + data_len).ok_or("a chunk runs past the end of the data")?;
        at += 2 + data_len;
        if header & 0x8000 == 0 {
            // stored as it is: the chunk is 4096 bytes (or the last, shorter one)
            out.extend_from_slice(data);
        } else {
            decompress_chunk(data, &mut out)?;
        }
    }
    out.truncate(limit);
    Ok(out)
}

fn decompress_chunk(data: &[u8], out: &mut Vec<u8>) -> Result<(), &'static str> {
    let start = out.len();
    let mut i = 0usize;
    while i < data.len() {
        let flags = data[i];
        i += 1;
        for bit in 0..8 {
            if i >= data.len() {
                break;
            }
            if flags >> bit & 1 == 0 {
                out.push(data[i]);
                i += 1;
            } else {
                let token = u16::from_le_bytes([*data.get(i).ok_or("a token cut short")?, *data.get(i + 1).ok_or("a token cut short")?]) as usize;
                i += 2;
                let pos = out.len() - start;
                if pos == 0 {
                    return Err("a copy at the very start of a chunk");
                }
                let mut offset_bits = 4;
                while (1usize << offset_bits) < pos {
                    offset_bits += 1;
                }
                let length_bits = 16 - offset_bits;
                let offset = (token >> length_bits) + 1;
                let length = (token & ((1 << length_bits) - 1)) + 3;
                if offset > pos {
                    return Err("a copy from before the start of its chunk");
                }
                if pos + length > CHUNK {
                    return Err("a copy past the end of its chunk");
                }
                // the copy may overlap what it writes: byte by byte
                for _ in 0..length {
                    let b = out[out.len() - offset];
                    out.push(b);
                }
            }
        }
        if out.len() - start > CHUNK {
            return Err("a chunk that decompresses to more than 4096 bytes");
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    macro_rules! vector {
        ($name:literal) => {
            (include_bytes!(concat!("../tests/data/lznt1/", $name, ".raw")) as &[u8], include_bytes!(concat!("../tests/data/lznt1/", $name, ".lznt1")) as &[u8], $name)
        };
    }

    const VECTORS: &[(&[u8], &[u8], &str)] = &[vector!("text64k"), vector!("zeros64k"), vector!("random8k"), vector!("mixed"), vector!("one-chunk"), vector!("short"), vector!("one-byte"), vector!("repeat-run"), vector!("counter"), vector!("partial-chunk")];

    #[test]
    fn every_stream_windows_made_decompresses_to_the_original() {
        for (raw, comp, name) in VECTORS {
            let got = decompress(comp, raw.len() + 100).unwrap_or_else(|e| panic!("{name}: {e}"));
            assert!(got == *raw, "{name}: {} bytes made, {} expected", got.len(), raw.len());
        }
    }

    #[test]
    fn the_limit_cuts_the_output() {
        let (raw, comp, _) = VECTORS[0];
        assert_eq!(decompress(comp, 5000).unwrap(), &raw[..5000]);
        assert!(decompress(comp, 0).unwrap().is_empty());
    }

    #[test]
    fn a_header_of_zero_ends_the_stream() {
        let (raw, comp, _) = VECTORS[4];
        let mut s = comp.to_vec();
        s.extend_from_slice(&[0, 0, 0x22, 0xB0, 1, 2, 3]); // junk after the terminator is not read
        assert_eq!(decompress(&s, 1 << 20).unwrap(), raw);
    }

    #[test]
    fn damaged_streams_are_refused() {
        let (_, comp, _) = VECTORS[3];
        // cut inside a chunk
        assert!(decompress(&comp[..comp.len() - 10], 1 << 20).is_err());
        // wrong signature bits
        let mut bad = comp.to_vec();
        bad[1] &= 0x8F;
        assert!(decompress(&bad, 1 << 20).is_err());
        // a copy from before the start: a flag byte saying "token" as the first item
        assert!(decompress(&[0x03, 0xB0, 0x01, 0x00, 0x00], 100).is_err());
        // a token reaching back past the chunk start after two literals
        assert!(decompress(&[0x06, 0xB0, 0x04, b'a', b'b', 0xFF, 0xFF], 100).is_err());
    }

    #[test]
    fn random_bytes_never_panic_or_overrun() {
        let mut x = 0x1234_5678u32;
        for round in 0..2000 {
            let n = (round % 300) + 1;
            let v: Vec<u8> = (0..n)
                .map(|_| {
                    x = x.wrapping_mul(1664525).wrapping_add(1013904223);
                    (x >> 24) as u8
                })
                .collect();
            if let Ok(out) = decompress(&v, 1 << 16) {
                assert!(out.len() <= 1 << 16);
            }
            // the same with a plausible header in front, so the chunk code runs
            let mut w = vec![(n.min(4095) as u16 - 1) as u8, 0xB0 | (((n.min(4095) - 1) >> 8) as u8)];
            w.extend(&v);
            let _ = decompress(&w, 1 << 16);
        }
    }
}
