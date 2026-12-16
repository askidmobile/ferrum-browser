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
    // A tiny image or font table can legitimately have an exact decoded
    // limit below our preferred initial capacity, including an empty block.
    let initial = input.len().saturating_mul(3).clamp(256, 1024 * 1024);
    let mut out = Vec::with_capacity(initial.min(max_out));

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
    decompress_zlib_limited(input, MAX_DECOMPRESSED_BYTES)
}

/// Limit each independent zlib stream to its enclosing resource's budget.
pub fn decompress_zlib_limited(input: &[u8], limit: usize) -> Result<Vec<u8>, String> {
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
    if cmf >> 4 > 7 || flg & 0x20 != 0 {
        return Err(String::from("Unsupported ZLIB window or preset dictionary"));
    }
    let end = input.len() - 4;
    let out = inflate_raw_limited(&input[2..end], limit.min(MAX_DECOMPRESSED_BYTES))?;
    let (mut a, mut b) = (1u32, 0u32);
    for block in out.chunks(5552) {
        for &c in block {
            a += c as u32;
            b += a;
        }
        a %= 65521;
        b %= 65521;
    }
    if ((b << 16) | a).to_be_bytes() != input[end..] {
        return Err(String::from("Invalid ZLIB checksum"));
    }
    Ok(out)
}

/// Computes IEEE 802.3 CRC-32 (used by RFC 1952 GZIP).
pub fn crc32(init: u32, data: &[u8]) -> u32 {
    let mut crc = !init;
    for &b in data {
        crc ^= b as u32;
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

/// Decompresses an RFC 1952 GZIP stream (supports multi-member GZIP streams, CRC-32 & ISIZE checks).
pub fn decompress_gzip(input: &[u8]) -> Result<Vec<u8>, String> {
    if input.is_empty() {
        return Ok(Vec::new());
    }
    let mut stream = GzipStream::new(MAX_DECOMPRESSED_BYTES);
    let mut out = Vec::new();
    stream.push(input, &mut out)?;
    stream.finish(&mut out)?;
    Ok(out)
}

#[derive(Debug)]
enum StreamErr {
    NeedMore,
    Fatal(String),
}

struct StreamBits {
    buf: Vec<u8>,
    pos: usize,
    bit_buf: u64,
    bit_count: u8,
}

impl StreamBits {
    fn new() -> Self {
        Self {
            buf: Vec::new(),
            pos: 0,
            bit_buf: 0,
            bit_count: 0,
        }
    }

    fn push(&mut self, data: &[u8]) {
        self.buf.extend_from_slice(data);
    }

    fn checkpoint(&self) -> (usize, u64, u8) {
        (self.pos, self.bit_buf, self.bit_count)
    }

    fn restore(&mut self, cp: (usize, u64, u8)) {
        self.pos = cp.0;
        self.bit_buf = cp.1;
        self.bit_count = cp.2;
    }

    fn compact(&mut self) {
        if self.pos >= 4096 {
            self.buf.drain(..self.pos);
            self.pos = 0;
        }
    }

    #[inline]
    fn ensure_bits(&mut self, needed: u8) {
        while self.bit_count < needed && self.pos < self.buf.len() {
            self.bit_buf |= (self.buf[self.pos] as u64) << self.bit_count;
            self.pos += 1;
            self.bit_count += 8;
        }
    }

    #[inline]
    fn read_bits(&mut self, count: u8) -> Result<u32, StreamErr> {
        if count == 0 {
            return Ok(0);
        }
        self.ensure_bits(count);
        if self.bit_count < count {
            return Err(StreamErr::NeedMore);
        }
        let val = (self.bit_buf & ((1u64 << count) - 1)) as u32;
        self.bit_buf >>= count;
        self.bit_count -= count;
        Ok(val)
    }

    #[inline]
    fn decode_huffman(&mut self, table: &HuffmanTable) -> Result<u16, StreamErr> {
        self.ensure_bits(table.max_bits);
        if self.bit_count == 0 {
            return Err(StreamErr::NeedMore);
        }
        let idx = (self.bit_buf & ((1u64 << table.max_bits) - 1)) as usize;
        let entry = table.entries[idx];
        let len = (entry & 0xFF) as u8;
        if len == 0 {
            if self.bit_count < table.max_bits {
                return Err(StreamErr::NeedMore);
            }
            return Err(StreamErr::Fatal(String::from(
                "Invalid Huffman symbol in DEFLATE stream",
            )));
        }
        if self.bit_count < len {
            return Err(StreamErr::NeedMore);
        }
        self.bit_buf >>= len;
        self.bit_count -= len;
        Ok((entry >> 8) as u16)
    }

    fn align_to_byte(&mut self) {
        let discard = self.bit_count & 7;
        self.bit_buf >>= discard;
        self.bit_count -= discard;
    }

    fn read_u16_le(&mut self) -> Result<u16, StreamErr> {
        let lo = self.read_bits(8)? as u16;
        let hi = self.read_bits(8)? as u16;
        Ok(lo | (hi << 8))
    }

    fn read_aligned_bytes(&mut self, max_len: usize, out: &mut Vec<u8>) -> usize {
        let mut copied = 0;
        while copied < max_len && self.bit_count >= 8 {
            out.push((self.bit_buf & 0xFF) as u8);
            self.bit_buf >>= 8;
            self.bit_count -= 8;
            copied += 1;
        }
        if copied < max_len && self.pos < self.buf.len() {
            let take = (max_len - copied).min(self.buf.len() - self.pos);
            out.extend_from_slice(&self.buf[self.pos..self.pos + take]);
            self.pos += take;
            copied += take;
        }
        copied
    }

    fn take_remaining_bytes(&mut self) -> Vec<u8> {
        self.align_to_byte();
        let mut tail = Vec::with_capacity((self.bit_count / 8) as usize + (self.buf.len() - self.pos));
        while self.bit_count >= 8 {
            tail.push((self.bit_buf & 0xFF) as u8);
            self.bit_buf >>= 8;
            self.bit_count -= 8;
        }
        tail.extend_from_slice(&self.buf[self.pos..]);
        self.buf.clear();
        self.pos = 0;
        tail
    }
}

enum DeflatePhase {
    BlockHeader,
    StoredHeader { bfinal: bool },
    StoredData { bfinal: bool, remaining: usize },
    Huffman {
        bfinal: bool,
        lit: HuffmanTable,
        dist: HuffmanTable,
    },
    Done,
}

/// Incremental RFC 1951 raw DEFLATE decoder with a bounded 32 KiB sliding window.
pub struct DeflateStream {
    bits: StreamBits,
    phase: DeflatePhase,
    window: Vec<u8>,
    total_out: usize,
    max_out: usize,
}

impl DeflateStream {
    pub fn new(max_out: usize) -> Self {
        Self {
            bits: StreamBits::new(),
            phase: DeflatePhase::BlockHeader,
            window: Vec::new(),
            total_out: 0,
            max_out: max_out.min(MAX_DECOMPRESSED_BYTES),
        }
    }

    pub fn is_done(&self) -> bool {
        matches!(self.phase, DeflatePhase::Done)
    }

    pub fn total_out(&self) -> usize {
        self.total_out
    }

    pub fn take_trailing(&mut self) -> Vec<u8> {
        self.bits.take_remaining_bytes()
    }

    fn trim_window(&mut self) {
        const WIN_CAP: usize = 65536;
        const WIN_KEEP: usize = 32768;
        if self.window.len() > WIN_CAP {
            let drop_n = self.window.len() - WIN_KEEP;
            self.window.drain(..drop_n);
        }
    }

    fn decode_dynamic_tables(bits: &mut StreamBits) -> Result<(HuffmanTable, HuffmanTable), StreamErr> {
        let hlit = bits.read_bits(5)? as usize + 257;
        let hdist = bits.read_bits(5)? as usize + 1;
        let hclen = bits.read_bits(4)? as usize + 4;

        let mut cl_lengths = [0u8; 19];
        for i in 0..hclen {
            cl_lengths[CL_ORDER[i]] = bits.read_bits(3)? as u8;
        }
        let cl_table = HuffmanTable::from_code_lengths(&cl_lengths).map_err(StreamErr::Fatal)?;

        let total = hlit + hdist;
        let mut lengths = Vec::with_capacity(total);
        while lengths.len() < total {
            let sym = bits.decode_huffman(&cl_table)?;
            match sym {
                0..=15 => lengths.push(sym as u8),
                16 => {
                    let prev = *lengths
                        .last()
                        .ok_or_else(|| StreamErr::Fatal(String::from("Repeat code 16 with no previous length")))?;
                    let repeat = bits.read_bits(2)? as usize + 3;
                    for _ in 0..repeat {
                        lengths.push(prev);
                    }
                }
                17 => {
                    let repeat = bits.read_bits(3)? as usize + 3;
                    lengths.resize(lengths.len() + repeat, 0);
                }
                18 => {
                    let repeat = bits.read_bits(7)? as usize + 11;
                    lengths.resize(lengths.len() + repeat, 0);
                }
                _ => return Err(StreamErr::Fatal(String::from("Invalid code-length symbol"))),
            }
        }
        if lengths.len() < total {
            return Err(StreamErr::Fatal(String::from("Incomplete dynamic Huffman lengths")));
        }
        let lit = HuffmanTable::from_code_lengths(&lengths[..hlit]).map_err(StreamErr::Fatal)?;
        let dist = HuffmanTable::from_code_lengths(&lengths[hlit..total]).map_err(StreamErr::Fatal)?;
        Ok((lit, dist))
    }

    pub fn push(&mut self, input: &[u8], out: &mut Vec<u8>) -> Result<(), String> {
        if !input.is_empty() {
            self.bits.push(input);
        }
        loop {
            match &mut self.phase {
                DeflatePhase::Done => break,
                DeflatePhase::BlockHeader => {
                    let cp = self.bits.checkpoint();
                    let next_phase = (|| -> Result<DeflatePhase, StreamErr> {
                        let bfinal = self.bits.read_bits(1)? != 0;
                        let btype = self.bits.read_bits(2)?;
                        match btype {
                            0 => {
                                self.bits.align_to_byte();
                                Ok(DeflatePhase::StoredHeader { bfinal })
                            }
                            1 => {
                                let (lit, dist) = fixed_tables().map_err(StreamErr::Fatal)?;
                                Ok(DeflatePhase::Huffman { bfinal, lit, dist })
                            }
                            2 => {
                                let (lit, dist) = Self::decode_dynamic_tables(&mut self.bits)?;
                                Ok(DeflatePhase::Huffman { bfinal, lit, dist })
                            }
                            _ => Err(StreamErr::Fatal(String::from("Invalid DEFLATE block type 3"))),
                        }
                    })();
                    match next_phase {
                        Ok(p) => self.phase = p,
                        Err(StreamErr::NeedMore) => {
                            self.bits.restore(cp);
                            break;
                        }
                        Err(StreamErr::Fatal(e)) => return Err(e),
                    }
                }
                DeflatePhase::StoredHeader { bfinal } => {
                    let bfinal = *bfinal;
                    let cp = self.bits.checkpoint();
                    let res = (|| -> Result<usize, StreamErr> {
                        let len = self.bits.read_u16_le()?;
                        let nlen = self.bits.read_u16_le()?;
                        if len != !nlen {
                            return Err(StreamErr::Fatal(String::from(
                                "Stored DEFLATE block LEN/NLEN mismatch",
                            )));
                        }
                        Ok(len as usize)
                    })();
                    match res {
                        Ok(len) => {
                            if self.total_out.saturating_add(len) > self.max_out {
                                return Err(String::from(
                                    "DEFLATE decompression size limit exceeded (zip bomb blocked)",
                                ));
                            }
                            if len == 0 {
                                self.phase = if bfinal {
                                    DeflatePhase::Done
                                } else {
                                    DeflatePhase::BlockHeader
                                };
                            } else {
                                self.phase = DeflatePhase::StoredData {
                                    bfinal,
                                    remaining: len,
                                };
                            }
                        }
                        Err(StreamErr::NeedMore) => {
                            self.bits.restore(cp);
                            break;
                        }
                        Err(StreamErr::Fatal(e)) => return Err(e),
                    }
                }
                DeflatePhase::StoredData { bfinal, remaining } => {
                    let before = out.len();
                    let got = self.bits.read_aligned_bytes(*remaining, out);
                    if got == 0 {
                        break;
                    }
                    self.total_out += got;
                    self.window.extend_from_slice(&out[before..]);
                    *remaining -= got;
                    let done_block = *remaining == 0;
                    let is_final = *bfinal;
                    self.trim_window();
                    if done_block {
                        self.phase = if is_final {
                            DeflatePhase::Done
                        } else {
                            DeflatePhase::BlockHeader
                        };
                    }
                }
                DeflatePhase::Huffman { bfinal, lit, dist } => {
                    let is_final = *bfinal;
                    let mut ended_block = false;
                    let mut need_more = false;
                    loop {
                        let cp = self.bits.checkpoint();
                        let sym = match self.bits.decode_huffman(lit) {
                            Ok(s) => s,
                            Err(StreamErr::NeedMore) => {
                                self.bits.restore(cp);
                                need_more = true;
                                break;
                            }
                            Err(StreamErr::Fatal(e)) => return Err(e),
                        };
                        if sym < 256 {
                            if self.total_out >= self.max_out {
                                return Err(String::from(
                                    "DEFLATE decompression size limit exceeded (zip bomb blocked)",
                                ));
                            }
                            let b = sym as u8;
                            out.push(b);
                            self.window.push(b);
                            self.total_out += 1;
                            if self.window.len() > 65536 {
                                let drop_n = self.window.len() - 32768;
                                self.window.drain(..drop_n);
                            }
                        } else if sym == 256 {
                            ended_block = true;
                            break;
                        } else if sym <= 285 {
                            let len_idx = (sym - 257) as usize;
                            let pair = (|| -> Result<(usize, usize), StreamErr> {
                                let length = LENGTH_BASE[len_idx] as usize
                                    + self.bits.read_bits(LENGTH_EXTRA[len_idx])? as usize;
                                let dist_sym = self.bits.decode_huffman(dist)? as usize;
                                if dist_sym >= 30 {
                                    return Err(StreamErr::Fatal(String::from(
                                        "Invalid distance symbol >= 30",
                                    )));
                                }
                                let distance = DIST_BASE[dist_sym] as usize
                                    + self.bits.read_bits(DIST_EXTRA[dist_sym])? as usize;
                                Ok((length, distance))
                            })();
                            let (length, distance) = match pair {
                                Ok(v) => v,
                                Err(StreamErr::NeedMore) => {
                                    self.bits.restore(cp);
                                    need_more = true;
                                    break;
                                }
                                Err(StreamErr::Fatal(e)) => return Err(e),
                            };
                            if distance == 0 || distance > self.window.len() {
                                return Err(format!(
                                    "Invalid LZ77 back-reference distance {distance} (window len {})",
                                    self.window.len()
                                ));
                            }
                            if self.total_out.saturating_add(length) > self.max_out {
                                return Err(String::from(
                                    "DEFLATE decompression size limit exceeded (zip bomb blocked)",
                                ));
                            }
                            let start = self.window.len() - distance;
                            if distance >= length {
                                self.window.extend_from_within(start..start + length);
                            } else {
                                for i in 0..length {
                                    let b = self.window[start + i];
                                    self.window.push(b);
                                }
                            }
                            let emit_start = self.window.len() - length;
                            out.extend_from_slice(&self.window[emit_start..]);
                            self.total_out += length;
                            if self.window.len() > 65536 {
                                let drop_n = self.window.len() - 32768;
                                self.window.drain(..drop_n);
                            }
                        } else {
                            return Err(format!("Invalid literal/length symbol {sym}"));
                        }
                    }
                    if ended_block {
                        self.phase = if is_final {
                            DeflatePhase::Done
                        } else {
                            DeflatePhase::BlockHeader
                        };
                    }
                    if need_more {
                        break;
                    }
                }
            }
        }
        self.bits.compact();
        Ok(())
    }

    pub fn finish(&mut self, out: &mut Vec<u8>) -> Result<(), String> {
        self.push(&[], out)?;
        if !self.is_done() {
            return Err(String::from("Unexpected EOF in DEFLATE stream"));
        }
        Ok(())
    }
}

enum GzipPhase {
    Header,
    Body {
        deflate: DeflateStream,
        crc: u32,
        isize: u32,
    },
    Trailer {
        crc: u32,
        isize: u32,
    },
    AfterMember,
}

/// Incremental RFC 1952 GZIP decoder supporting multi-member streams, CRC-32 & ISIZE validation.
pub struct GzipStream {
    buf: Vec<u8>,
    phase: GzipPhase,
    total_out: usize,
    max_out: usize,
    started: bool,
}

impl GzipStream {
    pub fn new(max_out: usize) -> Self {
        Self {
            buf: Vec::new(),
            phase: GzipPhase::Header,
            total_out: 0,
            max_out: max_out.min(MAX_DECOMPRESSED_BYTES),
            started: false,
        }
    }

    fn parse_header(buf: &[u8]) -> Result<Option<usize>, String> {
        if buf.len() < 10 {
            return Ok(None);
        }
        if buf[0] != 0x1F || buf[1] != 0x8B {
            return Err(String::from("Invalid GZIP magic header"));
        }
        if buf[2] != 8 {
            return Err(String::from("Unsupported GZIP compression method"));
        }
        let flg = buf[3];
        if (flg & 0xE0) != 0 {
            return Err(String::from("Invalid reserved GZIP header flags"));
        }
        let mut pos = 10usize;
        if (flg & 0x04) != 0 {
            if pos + 2 > buf.len() {
                return Ok(None);
            }
            let xlen = u16::from_le_bytes([buf[pos], buf[pos + 1]]) as usize;
            pos += 2;
            if pos + xlen > buf.len() {
                return Ok(None);
            }
            pos += xlen;
        }
        if (flg & 0x08) != 0 {
            let Some(nul) = buf[pos..].iter().position(|&b| b == 0) else {
                return Ok(None);
            };
            pos += nul + 1;
        }
        if (flg & 0x10) != 0 {
            let Some(nul) = buf[pos..].iter().position(|&b| b == 0) else {
                return Ok(None);
            };
            pos += nul + 1;
        }
        if (flg & 0x02) != 0 {
            if pos + 2 > buf.len() {
                return Ok(None);
            }
            let expected = (crc32(0, &buf[..pos]) & 0xFFFF) as u16;
            let actual = u16::from_le_bytes([buf[pos], buf[pos + 1]]);
            if actual != expected {
                return Err(String::from("Invalid GZIP header CRC16"));
            }
            pos += 2;
        }
        Ok(Some(pos))
    }

    pub fn push(&mut self, input: &[u8], out: &mut Vec<u8>) -> Result<(), String> {
        if !input.is_empty() {
            self.started = true;
            self.buf.extend_from_slice(input);
        }
        loop {
            match &mut self.phase {
                GzipPhase::AfterMember => {
                    if self.buf.is_empty() {
                        break;
                    }
                    self.phase = GzipPhase::Header;
                }
                GzipPhase::Header => {
                    let Some(hdr_len) = Self::parse_header(&self.buf)? else {
                        break;
                    };
                    self.buf.drain(..hdr_len);
                    let remaining = self.max_out.saturating_sub(self.total_out);
                    self.phase = GzipPhase::Body {
                        deflate: DeflateStream::new(remaining),
                        crc: 0,
                        isize: 0,
                    };
                }
                GzipPhase::Body {
                    deflate,
                    crc,
                    isize,
                } => {
                    let pending = std::mem::take(&mut self.buf);
                    let before = out.len();
                    deflate.push(&pending, out)?;
                    let emitted = &out[before..];
                    if !emitted.is_empty() {
                        *crc = crc32(*crc, emitted);
                        *isize = isize.wrapping_add(emitted.len() as u32);
                        self.total_out += emitted.len();
                    }
                    if deflate.is_done() {
                        let tail = deflate.take_trailing();
                        let (c, sz) = (*crc, *isize);
                        self.buf = tail;
                        self.phase = GzipPhase::Trailer { crc: c, isize: sz };
                    } else {
                        break;
                    }
                }
                GzipPhase::Trailer { crc, isize } => {
                    if self.buf.len() < 8 {
                        break;
                    }
                    let want_crc = u32::from_le_bytes([self.buf[0], self.buf[1], self.buf[2], self.buf[3]]);
                    let want_size = u32::from_le_bytes([self.buf[4], self.buf[5], self.buf[6], self.buf[7]]);
                    if *crc != want_crc {
                        return Err(String::from("Invalid GZIP CRC-32 checksum"));
                    }
                    if *isize != want_size {
                        return Err(String::from("Invalid GZIP ISIZE length"));
                    }
                    self.buf.drain(..8);
                    self.phase = GzipPhase::AfterMember;
                }
            }
        }
        Ok(())
    }

    pub fn finish(&mut self, out: &mut Vec<u8>) -> Result<(), String> {
        self.push(&[], out)?;
        if !self.started {
            return Ok(());
        }
        match self.phase {
            GzipPhase::AfterMember if self.buf.is_empty() => Ok(()),
            _ => Err(String::from("Truncated GZIP stream")),
        }
    }
}

enum HttpDeflatePhase {
    Detect,
    ZlibBody {
        deflate: DeflateStream,
        a: u32,
        b: u32,
    },
    ZlibTrailer {
        a: u32,
        b: u32,
    },
    Raw(DeflateStream),
    Done,
}

/// Incremental HTTP `deflate` decoder (handles RFC 1950 ZLIB and raw RFC 1951 DEFLATE).
pub struct HttpDeflateStream {
    buf: Vec<u8>,
    phase: HttpDeflatePhase,
    max_out: usize,
    started: bool,
}

impl HttpDeflateStream {
    pub fn new(max_out: usize) -> Self {
        Self {
            buf: Vec::new(),
            phase: HttpDeflatePhase::Detect,
            max_out: max_out.min(MAX_DECOMPRESSED_BYTES),
            started: false,
        }
    }

    fn update_adler(a: &mut u32, b: &mut u32, data: &[u8]) {
        for block in data.chunks(5552) {
            for &c in block {
                *a += c as u32;
                *b += *a;
            }
            *a %= 65521;
            *b %= 65521;
        }
    }

    pub fn push(&mut self, input: &[u8], out: &mut Vec<u8>) -> Result<(), String> {
        if !input.is_empty() {
            self.started = true;
            self.buf.extend_from_slice(input);
        }
        loop {
            match &mut self.phase {
                HttpDeflatePhase::Done => {
                    if !self.buf.is_empty() {
                        return Err(String::from("Trailing bytes after ZLIB stream"));
                    }
                    break;
                }
                HttpDeflatePhase::Detect => {
                    if self.buf.len() < 2 {
                        break;
                    }
                    let cmf = self.buf[0];
                    let flg = self.buf[1];
                    let is_zlib = (cmf & 0x0F) == 8
                        && (cmf >> 4) <= 7
                        && (flg & 0x20) == 0
                        && (((cmf as u16) << 8 | flg as u16) % 31 == 0);
                    if is_zlib {
                        self.buf.drain(..2);
                        self.phase = HttpDeflatePhase::ZlibBody {
                            deflate: DeflateStream::new(self.max_out),
                            a: 1,
                            b: 0,
                        };
                    } else {
                        self.phase = HttpDeflatePhase::Raw(DeflateStream::new(self.max_out));
                    }
                }
                HttpDeflatePhase::ZlibBody { deflate, a, b } => {
                    let pending = std::mem::take(&mut self.buf);
                    let before = out.len();
                    deflate.push(&pending, out)?;
                    Self::update_adler(a, b, &out[before..]);
                    if deflate.is_done() {
                        let tail = deflate.take_trailing();
                        let (aa, bb) = (*a, *b);
                        self.buf = tail;
                        self.phase = HttpDeflatePhase::ZlibTrailer { a: aa, b: bb };
                    } else {
                        break;
                    }
                }
                HttpDeflatePhase::ZlibTrailer { a, b } => {
                    if self.buf.len() < 4 {
                        break;
                    }
                    let want = ((*b << 16) | *a).to_be_bytes();
                    if self.buf[..4] != want {
                        return Err(String::from("Invalid ZLIB checksum"));
                    }
                    self.buf.drain(..4);
                    self.phase = HttpDeflatePhase::Done;
                }
                HttpDeflatePhase::Raw(deflate) => {
                    let pending = std::mem::take(&mut self.buf);
                    deflate.push(&pending, out)?;
                    break;
                }
            }
        }
        Ok(())
    }

    pub fn finish(&mut self, out: &mut Vec<u8>) -> Result<(), String> {
        self.push(&[], out)?;
        if !self.started {
            return Ok(());
        }
        match &mut self.phase {
            HttpDeflatePhase::Done => {
                if !self.buf.is_empty() {
                    return Err(String::from("Trailing bytes after ZLIB stream"));
                }
                Ok(())
            }
            HttpDeflatePhase::Raw(deflate) => deflate.finish(out),
            HttpDeflatePhase::Detect => {
                // Fewer than 2 bytes total: try raw DEFLATE (fails cleanly on truncation)
                let pending = std::mem::take(&mut self.buf);
                let mut raw = DeflateStream::new(self.max_out);
                raw.push(&pending, out)?;
                raw.finish(out)
            }
            HttpDeflatePhase::ZlibBody { .. } | HttpDeflatePhase::ZlibTrailer { .. } => {
                Err(String::from("Truncated ZLIB stream"))
            }
        }
    }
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
        gz.extend_from_slice(&crc32(0, payload).to_le_bytes());
        gz.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        let out = decompress_gzip(&gz).unwrap();
        assert_eq!(&out, payload);

        // Multi-member GZIP streamed 1 byte at a time
        let mut multi = gz.clone();
        multi.extend_from_slice(&gz);
        let mut s = GzipStream::new(MAX_DECOMPRESSED_BYTES);
        let mut streamed = Vec::new();
        for b in multi.chunks(1) {
            s.push(b, &mut streamed).unwrap();
        }
        s.finish(&mut streamed).unwrap();
        assert_eq!(&streamed, b"FerrumFerrum");

        // Corrupted CRC-32 and truncated trailer must fail
        let mut bad_crc = gz.clone();
        let len = bad_crc.len();
        bad_crc[len - 6] ^= 0xFF;
        assert!(decompress_gzip(&bad_crc).is_err());
        assert!(decompress_gzip(&gz[..len - 2]).is_err());
    }

    #[test]
    fn small_exact_limits_do_not_panic_or_accept_one_extra_byte() {
        for size in [0, 1, 66, 255, 256] {
            let data = vec![b'f'; size];
            let zipped = compress_zlib(&data);
            assert_eq!(decompress_zlib_limited(&zipped, size).unwrap(), data);
            if size > 0 {
                assert!(decompress_zlib_limited(&zipped, size - 1).is_err());
            }
        }
    }
}
