//! Zstandard support for Roblox binary chunks (pure Rust via `ruzstd`, so it builds on every target).
use std::io::Read;

pub const MAGIC: [u8; 4] = [0x28, 0xB5, 0x2F, 0xFD];

/// Chunk payloads are Zstd frames when they start with the Zstd magic number; otherwise they are LZ4 blocks.
pub fn is_zstd(data: &[u8]) -> bool {
    data.starts_with(&MAGIC)
}

pub fn decompress(src: &[u8], out_len: usize) -> Result<Vec<u8>, String> {
    let dec = ruzstd::decoding::StreamingDecoder::new(src).map_err(|e| format!("invalid zstd data: {e}"))?;
    let mut out: Vec<u8> = Vec::with_capacity(out_len.min(1 << 28));
    // never produce more than the declared size (guards against decompression bombs)
    let mut limited = dec.take(out_len as u64 + 1);
    limited.read_to_end(&mut out).map_err(|e| format!("zstd decompression failed: {e}"))?;
    if out.len() != out_len {
        return Err(format!("size mismatch: expected {out_len} bytes, got {}", out.len()));
    }
    Ok(out)
}

pub fn compress(src: &[u8]) -> Vec<u8> {
    ruzstd::encoding::compress_to_vec(src, ruzstd::encoding::CompressionLevel::Fastest)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips() {
        let mut data = Vec::new();
        for i in 0..3000u32 {
            data.extend_from_slice(&(i % 41).to_le_bytes());
            data.extend_from_slice(b"stewdio zstd stewdio zstd");
        }
        let c = compress(&data);
        assert!(is_zstd(&c));
        assert_eq!(decompress(&c, data.len()).unwrap(), data);
        assert!(decompress(&c, data.len() - 1).is_err());
    }
}
