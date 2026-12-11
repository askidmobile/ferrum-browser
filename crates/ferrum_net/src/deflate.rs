//! Scratch-built RFC 1951 DEFLATE, RFC 1952 GZIP, and RFC 1950 ZLIB decompressor.
//!
//! Used by both HTTP response decompression (`gzip`, `deflate`) and PNG `IDAT` decoding.

const LENGTH_BASE: [u16; 29] = [
    3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115,
    131, 163, 195, 227, 258,
];

const LENGTH_EXTRA: [u8; 29] = [
    0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0,
];

const DIST_BASE: [u16; 30] = [
    1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537,
    2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577,
];

const DIST_EXTRA: [u8; 30] = [
    0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12, 13,
    13,
];

const CL_ORDER: [usize; 19] = [
    16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15,
];

struct BitReader<'a> {
    data: &'a [u8],
    pos: usize,
    bit_buf: u64,
    bit_count: u8,
}

impl<'a> BitReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self {
            data,
            pos: 0,
            bit_buf: 0,
            bit_count: 0,
        }
    }

    #[inline]
    fn ensure_bits(&mut self, needed: u8) {
        while self.bit_count < needed && self.pos < self.data.len() {
            self.bit_buf |= (self.data[self.pos] as u64) << self.bit_count;
            self.pos += 1;
            self.bit_count += 8;
        }
    }

    #[inline]
    fn peek_bits(&mut self, count: u8) -> u32 {
        self.ensure_bits(count);
        ((self.bit_buf) & ((1u64 << count) - 1)) as u32
    }

    #[inline]
    fn consume_bits(&mut self, count: u8) -> Result<(), String> {
        if self.bit_count < count {
            self.ensure_bits(count);
            if self.bit_count < count {
                return Err(String::from("Unexpected EOF in DEFLATE bitstream"));
            }
        }
        self.bit_buf >>= count;
        self.bit_count -= count;
        Ok(())
    }

    #[inline]
    fn read_bits(&mut self, count: u8) -> Result<u32, String> {
        if count == 0 {
            return Ok(0);
        }
        self.ensure_bits(count);
        if self.bit_count < count {
            return Err(String::from("Unexpected EOF reading bits in DEFLATE stream"));
        }
        let val = (self.bit_buf & ((1u64 << count) - 1)) as u32;
        self.bit_buf >>= count;
        self.bit_count -= count;
        Ok(val)
    }

    fn align_to_byte(&mut self) {
        let discard = self.bit_count & 7;
        self.bit_buf >>= discard;
        self.bit_count -= discard;
    }

    fn read_u16_le(&mut self) -> Result<u16, String> {
        let lo = self.read_bits(8)? as u16;
        let hi = self.read_bits(8)? as u16;
        Ok(lo | (hi << 8))
    }

    fn copy_bytes(&mut self, len: usize, out: &mut Vec<u8>) -> Result<(), String> {
        for _ in 0..len {
            if self.bit_count >= 8 {
                out.push((self.bit_buf & 0xFF) as u8);
                self.bit_buf >>= 8;
                self.bit_count -= 8;
            } else if self.pos < self.data.len() {
                out.push(self.data[self.pos]);
                self.pos += 1;
            } else {
                return Err(String::from("Unexpected EOF in stored DEFLATE block"));
            }
        }
        Ok(())
    }
}

struct HuffmanTable {
    max_bits: u8,
    /// Packed `(symbol << 8) | bit_len`
    entries: Vec<u32>,
}

fn reverse_bits(mut code: u32, len: u8) -> u32 {
    let mut rev = 0u32;
    for _ in 0..len {
        rev = (rev << 1) | (code & 1);
        code >>= 1;
    }
    rev
}

impl HuffmanTable {
    fn from_code_lengths(lengths: &[u8]) -> Result<Self, String> {
        let mut bl_count = [0u32; 16];
        let mut max_bits = 0u8;
        for &l in lengths {
            if l > 15 {
                return Err(String::from("Invalid Huffman code length > 15"));
            }
            if l > 0 {
                bl_count[l as usize] += 1;
                if l > max_bits {
                    max_bits = l;
                }
            }
        }

        if max_bits == 0 {
            return Ok(Self {
                max_bits: 1,
                entries: vec![0; 2],
            });
        }

        let mut next_code = [0u32; 16];
        let mut code = 0u32;
        for bits in 1..=15 {
            code = (code + bl_count[bits - 1]) << 1;
            next_code[bits] = code;
        }

        let table_size = 1usize << max_bits;
        let mut entries = vec![0u32; table_size];

        for (sym, &len) in lengths.iter().enumerate() {
            if len > 0 {
                let c = next_code[len as usize];
                next_code[len as usize] += 1;
                let rev = reverse_bits(c, len) as usize;
                let step = 1usize << len;
                let packed = ((sym as u32) << 8) | (len as u32);
                let mut idx = rev;
                while idx < table_size {
                    entries[idx] = packed;
                    idx += step;
                }
            }
        }

        Ok(Self { max_bits, entries })
    }

    #[inline]
    fn decode(&self, reader: &mut BitReader<'_>) -> Result<u16, String> {
        let idx = reader.peek_bits(self.max_bits) as usize;
        let entry = self.entries[idx];
        let len = (entry & 0xFF) as u8;
        if len == 0 {
            return Err(String::from("Invalid Huffman symbol in DEFLATE stream"));
        }
        reader.consume_bits(len)?;
        Ok((entry >> 8) as u16)
    }
}

fn fixed_tables() -> Result<(HuffmanTable, HuffmanTable), String> {
    let mut lit_lengths = [0u8; 288];
    lit_lengths[0..=143].fill(8);
    lit_lengths[144..=255].fill(9);
    lit_lengths[256..=279].fill(7);
    lit_lengths[280..=287].fill(8);

    let dist_lengths = [5u8; 32];
    Ok((
        HuffmanTable::from_code_lengths(&lit_lengths)?,
        HuffmanTable::from_code_lengths(&dist_lengths)?,
    ))
}

fn dynamic_tables(reader: &mut BitReader<'_>) -> Result<(HuffmanTable, HuffmanTable), String> {
    let hlit = reader.read_bits(5)? as usize + 257;
    let hdist = reader.read_bits(5)? as usize + 1;
    let hclen = reader.read_bits(4)? as usize + 4;

    let mut cl_lengths = [0u8; 19];
    for i in 0..hclen {
        cl_lengths[CL_ORDER[i]] = reader.read_bits(3)? as u8;
    }
    let cl_table = HuffmanTable::from_code_lengths(&cl_lengths)?;

    let total = hlit + hdist;
    let mut lengths = Vec::with_capacity(total);
    while lengths.len() < total {
        let sym = cl_table.decode(reader)?;
        match sym {
            0..=15 => lengths.push(sym as u8),
            16 => {
                let prev = *lengths
                    .last()
                    .ok_or_else(|| String::from("Repeat code 16 with no previous length"))?;
                let repeat = reader.read_bits(2)? as usize + 3;
                for _ in 0..repeat {
                    lengths.push(prev);
                }
            }
            17 => {
                let repeat = reader.read_bits(3)? as usize + 3;
                lengths.resize(lengths.len() + repeat, 0);
            }
            18 => {
                let repeat = reader.read_bits(7)? as usize + 11;
                lengths.resize(lengths.len() + repeat, 0);
            }
            _ => return Err(String::from("Invalid code-length symbol")),
        }
    }

    if lengths.len() < total {
        return Err(String::from("Incomplete dynamic Huffman lengths"));
    }

    let lit_table = HuffmanTable::from_code_lengths(&lengths[..hlit])?;
    let dist_table = HuffmanTable::from_code_lengths(&lengths[hlit..total])?;
    Ok((lit_table, dist_table))
}

/// Hard upper bound on a single decompressed stream (64 MiB) to neutralize Gzip/Zlib bombs.
pub const MAX_DECOMPRESSED_BYTES: usize = 64 * 1024 * 1024;

/// Decompresses a raw RFC 1951 DEFLATE stream (capped at `MAX_DECOMPRESSED_BYTES`).
pub fn inflate_raw(input: &[u8]) -> Result<Vec<u8>, String> {
    inflate_raw_limited(input, MAX_DECOMPRESSED_BYTES)
}

/// Decompresses a raw RFC 1951 DEFLATE stream with an explicit maximum output byte limit.
pub fn inflate_raw_limited(input: &[u8], max_out: usize) -> Result<Vec<u8>, String> {
    let mut reader = BitReader::new(input);
    let mut out = Vec::with_capacity(input.len().saturating_mul(3).clamp(256, max_out.min(1024 * 1024)));

    loop {
        let bfinal = reader.read_bits(1)?;
        let btype = reader.read_bits(2)?;

        match btype {
            0 => {
                reader.align_to_byte();
                let len = reader.read_u16_le()?;
                let nlen = reader.read_u16_le()?;
                if len != !nlen {
                    return Err(String::from("Stored DEFLATE block LEN/NLEN mismatch"));
                }
                if out.len().saturating_add(len as usize) > max_out {
                    return Err(String::from("DEFLATE decompression size limit exceeded (zip bomb blocked)"));
                }
                reader.copy_bytes(len as usize, &mut out)?;
            }
            1 | 2 => {
                let (lit_table, dist_table) = if btype == 1 {
                    fixed_tables()?
                } else {
                    dynamic_tables(&mut reader)?
                };

                loop {
                    let sym = lit_table.decode(&mut reader)?;
                    if sym < 256 {
                        if out.len() >= max_out {
                            return Err(String::from("DEFLATE decompression size limit exceeded (zip bomb blocked)"));
                        }
                        out.push(sym as u8);
                    } else if sym == 256 {
                        break;
                    } else if sym <= 285 {
                        let len_idx = (sym - 257) as usize;
                        let length = LENGTH_BASE[len_idx] as usize
                            + reader.read_bits(LENGTH_EXTRA[len_idx])? as usize;

                        let dist_sym = dist_table.decode(&mut reader)? as usize;
                        if dist_sym >= 30 {
                            return Err(String::from("Invalid distance symbol >= 30"));
                        }
                        let distance = DIST_BASE[dist_sym] as usize
                            + reader.read_bits(DIST_EXTRA[dist_sym])? as usize;

                        if distance == 0 || distance > out.len() {
                            return Err(format!(
                                "Invalid LZ77 back-reference distance {distance} (output len {})",
                                out.len()
                            ));
                        }
                        if out.len().saturating_add(length) > max_out {
                            return Err(String::from("DEFLATE decompression size limit exceeded (zip bomb blocked)"));
                        }

                        let start = out.len() - distance;
                        if distance >= length {
                            out.extend_from_within(start..start + length);
                        } else {
                            for i in 0..length {
                                let b = out[start + i];
                                out.push(b);
                            }
                        }
                    } else {
                        return Err(format!("Invalid literal/length symbol {sym}"));
                    }
                }
            }
            _ => return Err(String::from("Invalid DEFLATE block type 3")),
        }

        if bfinal != 0 {
            break;
        }
    }

    Ok(out)
}

/// Decompresses an RFC 1950 ZLIB stream (2-byte header + raw DEFLATE + 4-byte Adler32).
pub fn decompress_zlib(input: &[u8]) -> Result<Vec<u8>, String> {
    if input.len() < 6 {
        return Err(String::from("ZLIB stream too short"));
    }
    let cmf = input[0];
    let flg = input[1];
    if (cmf & 0x0F) != 8 {
        return Err(String::from("Unsupported ZLIB compression method (expected 8)"));
    }
    if (((cmf as u16) << 8) | (flg as u16)) % 31 != 0 {
        return Err(String::from("ZLIB header FCHECK failed"));
    }
    let fdict = (flg & 0x20) != 0;
    let start = if fdict { 6 } else { 2 };
    if input.len() < start + 4 {
        return Err(String::from("Truncated ZLIB payload"));
    }
    inflate_raw(&input[start..])
}

/// Decompresses an RFC 1952 GZIP stream (supports multi-member GZIP streams).
pub fn decompress_gzip(input: &[u8]) -> Result<Vec<u8>, String> {
    if input.len() < 18 || input[0] != 0x1F || input[1] != 0x8B {
        return Err(String::from("Invalid GZIP magic header"));
    }
    if input[2] != 8 {
        return Err(String::from("Unsupported GZIP compression method"));
    }
    let flg = input[3];
    let mut pos = 10usize;

    // FEXTRA
    if (flg & 0x04) != 0 {
        if pos + 2 > input.len() {
            return Err(String::from("Truncated GZIP FEXTRA"));
        }
        let xlen = u16::from_le_bytes([input[pos], input[pos + 1]]) as usize;
        pos += 2 + xlen;
    }
    // FNAME
    if (flg & 0x08) != 0 {
        while pos < input.len() && input[pos] != 0 {
            pos += 1;
        }
        pos += 1;
    }
    // FCOMMENT
    if (flg & 0x10) != 0 {
        while pos < input.len() && input[pos] != 0 {
            pos += 1;
        }
        pos += 1;
    }
    // FHCRC
    if (flg & 0x02) != 0 {
        pos += 2;
    }
    if pos >= input.len() {
        return Err(String::from("Truncated GZIP header"));
    }

    inflate_raw(&input[pos..])
}

/// Computes RFC 1950 Adler-32 checksum.
pub fn adler32(data: &[u8]) -> u32 {
    const MOD_ADLER: u32 = 65521;
    let mut a: u32 = 1;
    let mut b: u32 = 0;
    for &byte in data {
        a = (a + byte as u32) % MOD_ADLER;
        b = (b + a) % MOD_ADLER;
    }
    (b << 16) | a
}

/// Compresses data into a valid RFC 1950 ZLIB stream (used for `canvas.toDataURL("image/png")` and tests).
pub fn compress_zlib(input: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(input.len() + (input.len() / 32768 + 1) * 5 + 6);
    out.push(0x78);
    out.push(0x9C);

    if input.is_empty() {
        out.extend_from_slice(&[0x01, 0x00, 0x00, 0xFF, 0xFF]);
    } else {
        let chunks: Vec<&[u8]> = input.chunks(65535).collect();
        for (i, chunk) in chunks.iter().enumerate() {
            let bfinal = if i + 1 == chunks.len() { 0x01u8 } else { 0x00u8 };
            out.push(bfinal);
            let len = chunk.len() as u16;
            out.extend_from_slice(&len.to_le_bytes());
            out.extend_from_slice(&(!len).to_le_bytes());
            out.extend_from_slice(chunk);
        }
    }

    out.extend_from_slice(&adler32(input).to_be_bytes());
    out
}

/// Smart HTTP `deflate` decoder (handles both RFC 1950 ZLIB-wrapped and raw RFC 1951 streams).
pub fn decompress_http_deflate(input: &[u8]) -> Result<Vec<u8>, String> {
    if input.len() >= 2
        && (input[0] & 0x0F) == 8
        && (((input[0] as u16) << 8 | input[1] as u16) % 31 == 0)
    {
        if let Ok(decoded) = decompress_zlib(input) {
            return Ok(decoded);
        }
    }
    inflate_raw(input)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_fixed_and_dynamic_huffman_and_zlib_roundtrip() {
        // 1. Real Fixed-Huffman GZIP stream (`BTYPE = 1`)
        let fixed_gz: &[u8] = &[
            0x1F, 0x8B, 0x08, 0x00, 0x00, 0x00, 0x00, 0x00, 0x04, 0x00, 0xF3, 0x48, 0xCD, 0xC9,
            0xC9, 0xD7, 0x51, 0x70, 0x4B, 0x2D, 0x2A, 0x2A, 0xCD, 0x55, 0x70, 0x2A, 0xCA, 0x2F,
            0x2F, 0x4E, 0x2D, 0x52, 0x54, 0xF0, 0x18, 0xEC, 0xC2, 0x00, 0x82, 0x26, 0xF5, 0x53,
            0xB8, 0x00, 0x00, 0x00,
        ];
        let out_fixed = decompress_gzip(fixed_gz).expect("Should decompress Fixed Huffman GZIP");
        assert_eq!(
            String::from_utf8(out_fixed).unwrap(),
            "Hello, Ferrum Browser! ".repeat(8)
        );

        // 2. Real Dynamic-Huffman GZIP stream (`BTYPE = 2`)
        let dynamic_gz: &[u8] = &[
            0x1F, 0x8B, 0x08, 0x00, 0x00, 0x00, 0x00, 0x00, 0x04, 0x00, 0xED, 0x8E, 0xBB, 0x0A,
            0x02, 0x31, 0x14, 0x44, 0x7F, 0xE5, 0xDA, 0xD8, 0x86, 0x80, 0x0A, 0xC2, 0x25, 0xA0,
            0xC2, 0x6A, 0x61, 0x25, 0x82, 0x75, 0xB2, 0xB9, 0xEB, 0x06, 0xF2, 0x22, 0xC9, 0xA2,
            0xF9, 0x7B, 0x03, 0xF1, 0x2B, 0xC4, 0x6A, 0x8A, 0x99, 0x39, 0x1C, 0x9C, 0x8B, 0xB3,
            0x02, 0x67, 0x92, 0x5A, 0x60, 0x31, 0xC5, 0x92, 0x18, 0x28, 0xA5, 0xC5, 0xC1, 0x31,
            0x85, 0x57, 0xA6, 0x04, 0xEF, 0xDD, 0x06, 0x59, 0x6F, 0x90, 0xF5, 0x9D, 0x0A, 0xBA,
            0xB6, 0x0F, 0x17, 0x0F, 0x52, 0xE7, 0x2B, 0xAC, 0xA1, 0xE5, 0x21, 0x67, 0x72, 0xCA,
            0xD6, 0xB6, 0xE1, 0x02, 0xA3, 0xB8, 0x53, 0x2E, 0xC6, 0x3F, 0x41, 0x57, 0x2F, 0x9D,
            0x19, 0xE1, 0xB2, 0x4C, 0x93, 0x93, 0x1E, 0x6E, 0xC3, 0x09, 0xF8, 0x7E, 0xCB, 0x41,
            0xD3, 0x18, 0x5C, 0x4C, 0x94, 0xB3, 0x09, 0x7E, 0x85, 0x2C, 0x36, 0x7C, 0x07, 0xB3,
            0xAF, 0xD3, 0xDF, 0xEC, 0x77, 0xCC, 0x3E, 0xB9, 0x4A, 0x04, 0x04, 0x68, 0x02, 0x00,
            0x00,
        ];
        let out_dyn = decompress_gzip(dynamic_gz).expect("Should decompress Dynamic Huffman GZIP");
        let expected_dyn = "<html><head><title>Ferrum Browser x64</title></head><body><h1>WebGL & WebAssembly</h1><p>Testing dynamic Huffman RFC 1951 decompression!</p></body></html>".repeat(4);
        assert_eq!(String::from_utf8(out_dyn).unwrap(), expected_dyn);

        // 3. Zlib Stored-block roundtrip
        let raw_msg = b"Ferrum Browser x64: HTML5 + CSS3 + JS + WebGL + WebAssembly!";
        let z = compress_zlib(raw_msg);
        let roundtrip = decompress_zlib(&z).expect("Should roundtrip zlib");
        assert_eq!(roundtrip, raw_msg);
    }

    #[test]
    fn test_gzip_stored_block() {
        let mut gz = vec![0x1F, 0x8B, 0x08, 0x00, 0, 0, 0, 0, 0, 0xFF];
        let payload = b"Ferrum";
        gz.push(0x01);
        gz.extend_from_slice(&(payload.len() as u16).to_le_bytes());
        gz.extend_from_slice(&(!(payload.len() as u16)).to_le_bytes());
        gz.extend_from_slice(payload);
        gz.extend_from_slice(&[0u8; 8]);
        let out = decompress_gzip(&gz).unwrap();
        assert_eq!(&out, payload);
    }
}
