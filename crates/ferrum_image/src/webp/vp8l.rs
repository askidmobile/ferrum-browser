//! Pure-Rust VP8L lossless WebP decoder (RFC 9649 Section 3).
//!
//! Supports all four inverse transforms (Predictor modes 0..=13, Color, SubtractGreen,
//! ColorIndexing with 1/2/4/8-bit pixel bundling), color cache (1..=11 bits),
//! meta-prefix Huffman images, simple & normal canonical prefix trees, and
//! LZ77 backward references with the 120-entry 2D distance map.

use crate::RgbaImage;
use super::{MAX_WEBP_DIM, MAX_WEBP_PIXELS};

const NUM_LITERAL_CODES: usize = 256;
const NUM_LENGTH_CODES: usize = 24;
const NUM_DISTANCE_CODES: usize = 40;
const CODE_LENGTH_CODES: usize = 19;
const MAX_HUFFMAN_BITS: usize = 15;
const PRIMARY_BITS: u32 = 8;
const PRIMARY_SIZE: usize = 1 << PRIMARY_BITS;

const CODE_LENGTH_CODE_ORDER: [usize; CODE_LENGTH_CODES] = [
    17, 18, 0, 1, 2, 3, 4, 5, 16, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15,
];

/// 120-entry 2D scanline distance mapping table (RFC 9649 Section 3.5.2).
/// Each `(xi, yi)` pair maps to pixel distance `max(1, yi * width + xi)`.
const DISTANCE_MAP: [(i8, i8); 120] = [
    (0, 1),  (1, 0),  (1, 1),  (-1, 1), (0, 2),  (2, 0),  (1, 2),  (-1, 2),
    (2, 1),  (-2, 1), (2, 2),  (-2, 2), (0, 3),  (3, 0),  (1, 3),  (-1, 3),
    (3, 1),  (-3, 1), (2, 3),  (-2, 3), (3, 2),  (-3, 2), (0, 4),  (4, 0),
    (1, 4),  (-1, 4), (4, 1),  (-4, 1), (3, 3),  (-3, 3), (2, 4),  (-2, 4),
    (4, 2),  (-4, 2), (0, 5),  (3, 4),  (-3, 4), (4, 3),  (-4, 3), (5, 0),
    (1, 5),  (-1, 5), (5, 1),  (-5, 1), (2, 5),  (-2, 5), (5, 2),  (-5, 2),
    (4, 4),  (-4, 4), (3, 5),  (-3, 5), (5, 3),  (-5, 3), (0, 6),  (6, 0),
    (1, 6),  (-1, 6), (6, 1),  (-6, 1), (2, 6),  (-2, 6), (6, 2),  (-6, 2),
    (4, 5),  (-4, 5), (5, 4),  (-5, 4), (3, 6),  (-3, 6), (6, 3),  (-6, 3),
    (0, 7),  (7, 0),  (1, 7),  (-1, 7), (5, 5),  (-5, 5), (7, 1),  (-7, 1),
    (4, 6),  (-4, 6), (6, 4),  (-6, 4), (2, 7),  (-2, 7), (7, 2),  (-7, 2),
    (3, 7),  (-3, 7), (7, 3),  (-7, 3), (5, 6),  (-5, 6), (6, 5),  (-6, 5),
    (8, 0),  (4, 7),  (-4, 7), (7, 4),  (-7, 4), (8, 1),  (8, 2),  (6, 6),
    (-6, 6), (8, 3),  (5, 7),  (-5, 7), (7, 5),  (-7, 5), (8, 4),  (6, 7),
    (-6, 7), (7, 6),  (-7, 6), (8, 5),  (7, 7),  (-7, 7), (8, 6),  (8, 7),
];

/// LSB-first bitstream reader for VP8L.
struct BitReader<'a> {
    data: &'a [u8],
    pos: usize,
    buf: u64,
    bits: u32,
}

impl<'a> BitReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        let mut r = Self {
            data,
            pos: 0,
            buf: 0,
            bits: 0,
        };
        r.refill();
        r
    }

    #[inline]
    fn refill(&mut self) {
        while self.bits <= 56 && self.pos < self.data.len() {
            self.buf |= (self.data[self.pos] as u64) << self.bits;
            self.pos += 1;
            self.bits += 8;
        }
    }

    #[inline]
    fn read_bits(&mut self, n: u32) -> Result<u32, String> {
        if n == 0 {
            return Ok(0);
        }
        self.refill();
        if self.bits < n {
            return Err(String::from("VP8L: unexpected end of bitstream"));
        }
        let val = (self.buf & ((1u64 << n) - 1)) as u32;
        self.buf >>= n;
        self.bits -= n;
        Ok(val)
    }

    #[inline]
    fn peek_bits(&mut self, n: u32) -> u32 {
        self.refill();
        (self.buf & ((1u64 << n) - 1)) as u32
    }

    #[inline]
    fn consume_bits(&mut self, n: u32) -> Result<(), String> {
        if self.bits < n {
            return Err(String::from("VP8L: unexpected end of bitstream"));
        }
        self.buf >>= n;
        self.bits -= n;
        Ok(())
    }
}

#[derive(Clone, Copy, Default)]
struct PrimaryEntry {
    /// Symbol if `sub_bits == 0`, or starting offset into `secondary` if `sub_bits > 0`.
    val: u32,
    /// Code length (`1..=8`) for direct hits; 0 means invalid.
    bits: u8,
    /// Secondary lookup bit width (`1..=7`), or 0 for direct lookup.
    sub_bits: u8,
}

enum HuffmanTree {
    Empty,
    Single(u16),
    Two(u16, u16),
    Table {
        primary: Box<[PrimaryEntry; PRIMARY_SIZE]>,
        secondary: Vec<(u16, u8)>,
    },
}

impl HuffmanTree {
    fn build(code_lengths: &[u8]) -> Result<Self, String> {
        let mut counts = [0u32; MAX_HUFFMAN_BITS + 1];
        let mut non_zero = 0usize;
        let mut single_sym = 0u16;

        for (sym, &len) in code_lengths.iter().enumerate() {
            if len == 0 {
                continue;
            }
            if len as usize > MAX_HUFFMAN_BITS {
                return Err(String::from("VP8L: Huffman code length exceeds 15"));
            }
            counts[len as usize] += 1;
            non_zero += 1;
            single_sym = sym as u16;
        }

        if non_zero == 0 {
            return Ok(Self::Empty);
        }
        if non_zero == 1 {
            return Ok(Self::Single(single_sym));
        }

        let mut total_weight = 0u32;
        let mut next_code = [0u32; MAX_HUFFMAN_BITS + 1];
        let mut code = 0u32;
        for bits in 1..=MAX_HUFFMAN_BITS {
            total_weight = total_weight.saturating_add(counts[bits] << (MAX_HUFFMAN_BITS - bits));
            code = (code + counts[bits - 1]) << 1;
            next_code[bits] = code;
        }
        if total_weight != (1u32 << MAX_HUFFMAN_BITS) {
            return Err(String::from("VP8L: invalid canonical Huffman tree"));
        }

        // First pass: assign codes and determine secondary subtable widths.
        let mut assigned: Vec<(u16, u8, usize)> = Vec::with_capacity(non_zero);
        let mut sub_bits_for_prefix = [0u8; PRIMARY_SIZE];
        for (sym, &len) in code_lengths.iter().enumerate() {
            if len == 0 {
                continue;
            }
            let l = len as usize;
            let c = next_code[l];
            next_code[l] += 1;
            let rev = reverse_bits(c, len as u32);
            if len as u32 > PRIMARY_BITS {
                let prefix = rev & (PRIMARY_SIZE - 1);
                let extra = len - PRIMARY_BITS as u8;
                if extra > sub_bits_for_prefix[prefix] {
                    sub_bits_for_prefix[prefix] = extra;
                }
            }
            assigned.push((sym as u16, len, rev));
        }

        let mut primary = Box::new([PrimaryEntry::default(); PRIMARY_SIZE]);
        let mut secondary_len = 0usize;
        for prefix in 0..PRIMARY_SIZE {
            let sb = sub_bits_for_prefix[prefix];
            if sb > 0 {
                primary[prefix] = PrimaryEntry {
                    val: secondary_len as u32,
                    bits: PRIMARY_BITS as u8,
                    sub_bits: sb,
                };
                secondary_len += 1usize << sb;
            }
        }
        let mut secondary = vec![(0u16, 0u8); secondary_len];

        // Second pass: populate primary and secondary lookup tables.
        for (sym, len, rev) in assigned {
            if len as u32 <= PRIMARY_BITS {
                let step = 1usize << len;
                let mut idx = rev;
                while idx < PRIMARY_SIZE {
                    primary[idx] = PrimaryEntry {
                        val: sym as u32,
                        bits: len,
                        sub_bits: 0,
                    };
                    idx += step;
                }
            } else {
                let prefix = rev & (PRIMARY_SIZE - 1);
                let sub_len = len - PRIMARY_BITS as u8;
                let sub_rev = rev >> PRIMARY_BITS;
                let entry = primary[prefix];
                let offset = entry.val as usize;
                let sub_size = 1usize << entry.sub_bits;
                let step = 1usize << sub_len;
                let mut idx = sub_rev;
                while idx < sub_size {
                    secondary[offset + idx] = (sym, sub_len);
                    idx += step;
                }
            }
        }

        Ok(Self::Table { primary, secondary })
    }

    #[inline]
    fn decode(&self, reader: &mut BitReader<'_>) -> Result<u16, String> {
        match self {
            Self::Empty => Err(String::from("VP8L: decode from empty Huffman tree")),
            Self::Single(sym) => Ok(*sym),
            Self::Two(s0, s1) => Ok(if reader.read_bits(1)? == 0 { *s0 } else { *s1 }),
            Self::Table { primary, secondary } => {
                let peek = reader.peek_bits(PRIMARY_BITS) as usize;
                let entry = primary[peek];
                if entry.sub_bits == 0 {
                    if entry.bits == 0 {
                        return Err(String::from("VP8L: invalid Huffman symbol"));
                    }
                    reader.consume_bits(entry.bits as u32)?;
                    Ok(entry.val as u16)
                } else {
                    reader.consume_bits(PRIMARY_BITS)?;
                    let sub_peek = reader.peek_bits(entry.sub_bits as u32) as usize;
                    let (sym, sub_len) = secondary[entry.val as usize + sub_peek];
                    if sub_len == 0 {
                        return Err(String::from("VP8L: invalid extended Huffman symbol"));
                    }
                    reader.consume_bits(sub_len as u32)?;
                    Ok(sym)
                }
            }
        }
    }
}

#[inline]
fn reverse_bits(mut code: u32, len: u32) -> usize {
    let mut rev = 0u32;
    for _ in 0..len {
        rev = (rev << 1) | (code & 1);
        code >>= 1;
    }
    rev as usize
}

struct PrefixCodeGroup {
    green: HuffmanTree,
    red: HuffmanTree,
    blue: HuffmanTree,
    alpha: HuffmanTree,
    dist: HuffmanTree,
}

fn read_huffman_tree(
    reader: &mut BitReader<'_>,
    alphabet_size: usize,
) -> Result<HuffmanTree, String> {
    let is_simple = reader.read_bits(1)? != 0;
    if is_simple {
        let num_symbols = reader.read_bits(1)? + 1;
        let is_first_8bits = reader.read_bits(1)? != 0;
        let sym0 = reader.read_bits(if is_first_8bits { 8 } else { 1 })? as u16;
        if sym0 as usize >= alphabet_size {
            return Err(String::from("VP8L: simple Huffman symbol out of range"));
        }
        if num_symbols == 1 {
            return Ok(HuffmanTree::Single(sym0));
        }
        let sym1 = reader.read_bits(8)? as u16;
        if sym1 as usize >= alphabet_size {
            return Err(String::from("VP8L: simple Huffman second symbol out of range"));
        }
        return Ok(HuffmanTree::Two(sym0, sym1));
    }

    // Normal canonical Huffman prefix code.
    let num_code_lengths = (reader.read_bits(4)? + 4) as usize;
    if num_code_lengths > CODE_LENGTH_CODES {
        return Err(String::from("VP8L: invalid code-length alphabet count"));
    }
    let mut cl_lengths = [0u8; CODE_LENGTH_CODES];
    for &idx in &CODE_LENGTH_CODE_ORDER[..num_code_lengths] {
        cl_lengths[idx] = reader.read_bits(3)? as u8;
    }
    let cl_tree = HuffmanTree::build(&cl_lengths)?;

    let use_max_symbol = reader.read_bits(1)? != 0;
    let mut max_symbol = if use_max_symbol {
        let length_nbits = 2 + 2 * reader.read_bits(3)?;
        let m = 2 + reader.read_bits(length_nbits)? as usize;
        if m > alphabet_size {
            return Err(String::from("VP8L: max_symbol exceeds alphabet size"));
        }
        m
    } else {
        alphabet_size
    };

    let mut code_lengths = vec![0u8; alphabet_size];
    let mut symbol = 0usize;
    let mut prev_code_len = 8u8;

    while symbol < alphabet_size {
        if max_symbol == 0 {
            break;
        }
        max_symbol -= 1;
        let code_len = cl_tree.decode(reader)?;
        if code_len < 16 {
            code_lengths[symbol] = code_len as u8;
            symbol += 1;
            if code_len != 0 {
                prev_code_len = code_len as u8;
            }
        } else {
            let (repeat, fill_val) = match code_len {
                16 => (reader.read_bits(2)? as usize + 3, prev_code_len),
                17 => (reader.read_bits(3)? as usize + 3, 0u8),
                18 => (reader.read_bits(7)? as usize + 11, 0u8),
                _ => return Err(String::from("VP8L: invalid code-length symbol")),
            };
            if symbol + repeat > alphabet_size {
                return Err(String::from("VP8L: code-length repeat exceeds alphabet"));
            }
            code_lengths[symbol..symbol + repeat].fill(fill_val);
            symbol += repeat;
        }
    }

    HuffmanTree::build(&code_lengths)
}

#[inline]
fn subsample_size(size: u32, bits: u32) -> u32 {
    let add = (1u32 << bits) - 1;
    size.saturating_add(add) >> bits
}

#[inline]
fn color_cache_hash(argb: u32, bits: u32) -> usize {
    (argb.wrapping_mul(0x1e35_a7bd) >> (32 - bits)) as usize
}

#[inline]
fn decode_lz77_code(prefix_code: u16, reader: &mut BitReader<'_>) -> Result<usize, String> {
    if prefix_code < 4 {
        return Ok(prefix_code as usize + 1);
    }
    let extra_bits = ((prefix_code - 2) >> 1) as u32;
    let offset = (2usize + (prefix_code as usize & 1)) << extra_bits;
    let extra = reader.read_bits(extra_bits)? as usize;
    Ok(offset + extra + 1)
}

#[inline]
fn plane_code_to_distance(xsize: usize, dist_code: usize) -> usize {
    if dist_code > 120 {
        dist_code - 120
    } else if dist_code == 0 {
        1
    } else {
        let (xi, yi) = DISTANCE_MAP[dist_code - 1];
        let dist = (yi as isize)
            .saturating_mul(xsize as isize)
            .saturating_add(xi as isize);
        if dist < 1 { 1 } else { dist as usize }
    }
}

enum Transform {
    Predictor {
        size_bits: u32,
        block_w: usize,
        data: Vec<u32>,
    },
    Color {
        size_bits: u32,
        block_w: usize,
        data: Vec<u32>,
    },
    SubtractGreen,
    ColorIndexing {
        orig_width: usize,
        width_bits: u32,
        palette: Vec<u32>,
    },
}

/// Decodes a standalone VP8L chunk (including its 5-byte VP8L header).
pub(super) fn decode_vp8l(data: &[u8]) -> Result<RgbaImage, String> {
    if data.len() < 5 {
        return Err(String::from("VP8L: data too short for header"));
    }
    if data[0] != 0x2F {
        return Err(format!("VP8L: invalid signature 0x{:02X}", data[0]));
    }
    let mut header = BitReader::new(&data[1..5]);
    let width = header.read_bits(14)? + 1;
    let height = header.read_bits(14)? + 1;
    let _alpha_is_used = header.read_bits(1)? != 0;
    let version = header.read_bits(3)?;
    if version != 0 {
        return Err(format!("VP8L: unsupported version {version}"));
    }
    if width > MAX_WEBP_DIM
        || height > MAX_WEBP_DIM
        || (width as u64).saturating_mul(height as u64) > MAX_WEBP_PIXELS
    {
        return Err(format!("VP8L: dimensions {width}x{height} exceed safe limits"));
    }

    let argb = decode_vp8l_raw_stream(&data[5..], width, height)?;
    let mut rgba = Vec::with_capacity(argb.len() * 4);
    for px in argb {
        rgba.push(((px >> 16) & 0xFF) as u8);
        rgba.push(((px >> 8) & 0xFF) as u8);
        rgba.push((px & 0xFF) as u8);
        rgba.push(((px >> 24) & 0xFF) as u8);
    }
    Ok(RgbaImage {
        width,
        height,
        data: rgba,
    })
}

/// Decodes a raw VP8L image stream (without the 5-byte VP8L header) into ARGB `u32` pixels.
/// Used for both standalone `VP8L` chunks and lossless-compressed `ALPH` chunks.
pub(super) fn decode_vp8l_raw_stream(
    data: &[u8],
    width: u32,
    height: u32,
) -> Result<Vec<u32>, String> {
    if width == 0
        || height == 0
        || width > MAX_WEBP_DIM
        || height > MAX_WEBP_DIM
        || (width as u64).saturating_mul(height as u64) > MAX_WEBP_PIXELS
    {
        return Err(format!("VP8L: invalid dimensions {width}x{height}"));
    }

    let mut reader = BitReader::new(data);
    let mut cur_width = width;
    let mut transforms = Vec::new();
    let mut seen_transforms = 0u8;

    while reader.read_bits(1)? != 0 {
        let kind = reader.read_bits(2)?;
        let bit = 1u8 << kind;
        if (seen_transforms & bit) != 0 {
            return Err(String::from("VP8L: duplicate transform in header"));
        }
        seen_transforms |= bit;

        match kind {
            0 => {
                // Predictor transform
                let size_bits = reader.read_bits(3)? + 2;
                let block_w = subsample_size(cur_width, size_bits);
                let block_h = subsample_size(height, size_bits);
                let block_data = decode_image_data(&mut reader, block_w, block_h, false)?;
                transforms.push(Transform::Predictor {
                    size_bits,
                    block_w: block_w as usize,
                    data: block_data,
                });
            }
            1 => {
                // Color transform
                let size_bits = reader.read_bits(3)? + 2;
                let block_w = subsample_size(cur_width, size_bits);
                let block_h = subsample_size(height, size_bits);
                let block_data = decode_image_data(&mut reader, block_w, block_h, false)?;
                transforms.push(Transform::Color {
                    size_bits,
                    block_w: block_w as usize,
                    data: block_data,
                });
            }
            2 => {
                // Subtract green transform
                transforms.push(Transform::SubtractGreen);
            }
            3 => {
                // Color indexing transform
                let table_size = reader.read_bits(8)? + 1;
                let mut palette = decode_image_data(&mut reader, table_size, 1, false)?;
                for i in 1..palette.len() {
                    palette[i] = add_pixels(palette[i], palette[i - 1]);
                }
                let width_bits = if table_size <= 2 {
                    3
                } else if table_size <= 4 {
                    2
                } else if table_size <= 16 {
                    1
                } else {
                    0
                };
                let orig_width = cur_width as usize;
                cur_width = subsample_size(cur_width, width_bits);
                transforms.push(Transform::ColorIndexing {
                    orig_width,
                    width_bits,
                    palette,
                });
            }
            _ => unreachable!(),
        }
    }

    let mut pixels = decode_image_data(&mut reader, cur_width, height, true)?;
    let mut w = cur_width as usize;
    let h = height as usize;

    for transform in transforms.into_iter().rev() {
        match transform {
            Transform::Predictor {
                size_bits,
                block_w,
                data: pred_data,
            } => {
                apply_inverse_predictor(&mut pixels, w, h, size_bits, block_w, &pred_data)?;
            }
            Transform::Color {
                size_bits,
                block_w,
                data: color_data,
            } => {
                apply_inverse_color(&mut pixels, w, h, size_bits, block_w, &color_data);
            }
            Transform::SubtractGreen => {
                apply_inverse_subtract_green(&mut pixels);
            }
            Transform::ColorIndexing {
                orig_width,
                width_bits,
                palette,
            } => {
                pixels = apply_inverse_color_indexing(&pixels, w, h, orig_width, width_bits, &palette);
                w = orig_width;
            }
        }
    }

    if w != width as usize || pixels.len() != (width as usize) * h {
        return Err(String::from("VP8L: final decoded dimensions mismatch"));
    }
    Ok(pixels)
}

fn decode_image_data(
    reader: &mut BitReader<'_>,
    width: u32,
    height: u32,
    is_top_level: bool,
) -> Result<Vec<u32>, String> {
    let w = width as usize;
    let h = height as usize;
    let total_pixels = w
        .checked_mul(h)
        .filter(|&n| n as u64 <= MAX_WEBP_PIXELS)
        .ok_or_else(|| String::from("VP8L: image pixel count overflow"))?;

    let use_color_cache = reader.read_bits(1)? != 0;
    let (color_cache_bits, mut color_cache) = if use_color_cache {
        let bits = reader.read_bits(4)?;
        if !(1..=11).contains(&bits) {
            return Err(format!("VP8L: invalid color cache bits {bits}"));
        }
        (bits, Some(vec![0u32; 1usize << bits]))
    } else {
        (0u32, None)
    };
    let color_cache_size = color_cache.as_ref().map_or(0, Vec::len);

    // Meta-prefix image (top-level only).
    let mut meta_prefix_bits = 0u32;
    let mut meta_w = 0usize;
    let mut meta_indices: Vec<u16> = Vec::new();
    let num_groups = if is_top_level && reader.read_bits(1)? != 0 {
        meta_prefix_bits = reader.read_bits(3)? + 2;
        let mw = subsample_size(width, meta_prefix_bits);
        let mh = subsample_size(height, meta_prefix_bits);
        meta_w = mw as usize;
        let entropy_img = decode_image_data(reader, mw, mh, false)?;
        let mut max_idx = 0usize;
        meta_indices = Vec::with_capacity(entropy_img.len());
        for px in entropy_img {
            let idx = ((px >> 8) & 0xFFFF) as u16;
            max_idx = max_idx.max(idx as usize);
            meta_indices.push(idx);
        }
        let groups = max_idx + 1;
        if groups > 65536 {
            return Err(String::from("VP8L: too many meta-prefix groups"));
        }
        groups
    } else {
        1usize
    };

    let green_alphabet = NUM_LITERAL_CODES + NUM_LENGTH_CODES + color_cache_size;
    let mut groups = Vec::with_capacity(num_groups);
    for _ in 0..num_groups {
        let green = read_huffman_tree(reader, green_alphabet)?;
        let red = read_huffman_tree(reader, NUM_LITERAL_CODES)?;
        let blue = read_huffman_tree(reader, NUM_LITERAL_CODES)?;
        let alpha = read_huffman_tree(reader, NUM_LITERAL_CODES)?;
        let dist = read_huffman_tree(reader, NUM_DISTANCE_CODES)?;
        groups.push(PrefixCodeGroup {
            green,
            red,
            blue,
            alpha,
            dist,
        });
    }

    let mut pixels = vec![0u32; total_pixels];
    let mut pos = 0usize;
    let use_meta = !meta_indices.is_empty();
    let meta_mask = if use_meta { (1usize << meta_prefix_bits) - 1 } else { 0 };
    let mut x = 0usize;
    let mut y = 0usize;
    let mut group_idx = if use_meta { meta_indices[0] as usize } else { 0 };

    while pos < total_pixels {
        if use_meta && (x & meta_mask) == 0 {
            let mi = (y >> meta_prefix_bits) * meta_w + (x >> meta_prefix_bits);
            group_idx = meta_indices[mi] as usize;
        }
        let group = &groups[group_idx];
        let sym = group.green.decode(reader)?;

        if sym < 256 {
            let g = sym as u32;
            let r = group.red.decode(reader)? as u32;
            let b = group.blue.decode(reader)? as u32;
            let a = group.alpha.decode(reader)? as u32;
            let argb = (a << 24) | (r << 16) | (g << 8) | b;
            pixels[pos] = argb;
            if let Some(cache) = color_cache.as_mut() {
                cache[color_cache_hash(argb, color_cache_bits)] = argb;
            }
            pos += 1;
            x += 1;
            if x == w {
                x = 0;
                y += 1;
            }
        } else if sym < 280 {
            let length = decode_lz77_code(sym - 256, reader)?;
            let dist_prefix = group.dist.decode(reader)?;
            let dist_code = decode_lz77_code(dist_prefix, reader)?;
            let dist = plane_code_to_distance(w, dist_code);
            if dist == 0 || dist > pos || pos + length > total_pixels {
                return Err(String::from("VP8L: invalid LZ77 back-reference"));
            }
            for _ in 0..length {
                let argb = pixels[pos - dist];
                pixels[pos] = argb;
                if let Some(cache) = color_cache.as_mut() {
                    cache[color_cache_hash(argb, color_cache_bits)] = argb;
                }
                pos += 1;
            }
            if use_meta {
                x += length;
                while x >= w {
                    x -= w;
                    y += 1;
                }
                if pos < total_pixels {
                    let mi = (y >> meta_prefix_bits) * meta_w + (x >> meta_prefix_bits);
                    group_idx = meta_indices[mi] as usize;
                }
            }
        } else {
            let Some(cache) = color_cache.as_mut() else {
                return Err(String::from("VP8L: color cache symbol without cache"));
            };
            let idx = (sym - 280) as usize;
            if idx >= cache.len() {
                return Err(String::from("VP8L: color cache index out of bounds"));
            }
            let argb = cache[idx];
            pixels[pos] = argb;
            cache[color_cache_hash(argb, color_cache_bits)] = argb;
            pos += 1;
            x += 1;
            if x == w {
                x = 0;
                y += 1;
            }
        }
    }

    Ok(pixels)
}

#[inline]
fn add_pixels(a: u32, b: u32) -> u32 {
    let alpha = ((a >> 24).wrapping_add(b >> 24)) & 0xFF;
    let red = (((a >> 16) & 0xFF).wrapping_add((b >> 16) & 0xFF)) & 0xFF;
    let green = (((a >> 8) & 0xFF).wrapping_add((b >> 8) & 0xFF)) & 0xFF;
    let blue = ((a & 0xFF).wrapping_add(b & 0xFF)) & 0xFF;
    (alpha << 24) | (red << 16) | (green << 8) | blue
}

#[inline]
fn average2(a: u32, b: u32) -> u32 {
    (((a ^ b) & 0xFEFE_FEFE) >> 1) + (a & b)
}

#[inline]
fn clamp_add_subtract_full(a: u32, b: u32, c: u32) -> u32 {
    let mut out = 0u32;
    for shift in [0u32, 8, 16, 24] {
        let va = ((a >> shift) & 0xFF) as i32;
        let vb = ((b >> shift) & 0xFF) as i32;
        let vc = ((c >> shift) & 0xFF) as i32;
        let v = (va + vb - vc).clamp(0, 255) as u32;
        out |= v << shift;
    }
    out
}

#[inline]
fn clamp_add_subtract_half(a: u32, b: u32) -> u32 {
    let mut out = 0u32;
    for shift in [0u32, 8, 16, 24] {
        let va = ((a >> shift) & 0xFF) as i32;
        let vb = ((b >> shift) & 0xFF) as i32;
        // C-style truncation toward zero per RFC 9649 Section 3.4.1.
        let v = (va + (va - vb) / 2).clamp(0, 255) as u32;
        out |= v << shift;
    }
    out
}

#[inline]
fn select_predictor(left: u32, top: u32, top_left: u32) -> u32 {
    let mut dist_l = 0i32;
    let mut dist_t = 0i32;
    for shift in [0u32, 8, 16, 24] {
        let l = ((left >> shift) & 0xFF) as i32;
        let t = ((top >> shift) & 0xFF) as i32;
        let tl = ((top_left >> shift) & 0xFF) as i32;
        dist_l += (t - tl).abs();
        dist_t += (l - tl).abs();
    }
    if dist_l < dist_t { left } else { top }
}

fn apply_inverse_predictor(
    pixels: &mut [u32],
    w: usize,
    h: usize,
    size_bits: u32,
    block_w: usize,
    pred_data: &[u32],
) -> Result<(), String> {
    if w == 0 || h == 0 {
        return Ok(());
    }
    // Top-left pixel (0, 0) always predicts opaque black 0xFF000000.
    pixels[0] = add_pixels(pixels[0], 0xFF00_0000);
    // Top row (y == 0, x > 0) always predicts Left.
    for x in 1..w {
        pixels[x] = add_pixels(pixels[x], pixels[x - 1]);
    }

    for y in 1..h {
        let row = y * w;
        let prev_row = (y - 1) * w;
        // Leftmost column (x == 0, y > 0) always predicts Top.
        pixels[row] = add_pixels(pixels[row], pixels[prev_row]);
        let by = y >> size_bits;

        for x in 1..w {
            let bx = x >> size_bits;
            let mode = ((pred_data[by * block_w + bx] >> 8) & 0xFF) as u8;
            let left = pixels[row + x - 1];
            let top = pixels[prev_row + x];
            let tl = pixels[prev_row + x - 1];
            // Per RFC 9649 Section 3.4.1, TR for rightmost pixel wraps to row[0] == pixels[prev_row + w].
            let tr = pixels[prev_row + x + 1];

            let pred = match mode {
                0 => 0xFF00_0000,
                1 => left,
                2 => top,
                3 => tr,
                4 => tl,
                5 => average2(average2(left, tr), top),
                6 => average2(left, tl),
                7 => average2(left, top),
                8 => average2(tl, top),
                9 => average2(top, tr),
                10 => average2(average2(left, tl), average2(top, tr)),
                11 => select_predictor(left, top, tl),
                12 => clamp_add_subtract_full(left, top, tl),
                13 => clamp_add_subtract_half(average2(left, top), tl),
                _ => return Err(format!("VP8L: invalid predictor mode {mode}")),
            };
            pixels[row + x] = add_pixels(pixels[row + x], pred);
        }
    }
    Ok(())
}

#[inline]
fn color_transform_delta(multiplier: i8, color: i8) -> u8 {
    (((multiplier as i32) * (color as i32)) >> 5) as u8
}

fn apply_inverse_color(
    pixels: &mut [u32],
    w: usize,
    h: usize,
    size_bits: u32,
    block_w: usize,
    color_data: &[u32],
) {
    for y in 0..h {
        let row = y * w;
        let by = y >> size_bits;
        for x in 0..w {
            let bx = x >> size_bits;
            let cte = color_data[by * block_w + bx];
            let green_to_red = (cte & 0xFF) as u8 as i8;
            let green_to_blue = ((cte >> 8) & 0xFF) as u8 as i8;
            let red_to_blue = ((cte >> 16) & 0xFF) as u8 as i8;

            let px = pixels[row + x];
            let a = px & 0xFF00_0000;
            let r = ((px >> 16) & 0xFF) as u8;
            let g = ((px >> 8) & 0xFF) as u8;
            let b = (px & 0xFF) as u8;

            let new_r = r.wrapping_add(color_transform_delta(green_to_red, g as i8));
            let new_b = b
                .wrapping_add(color_transform_delta(green_to_blue, g as i8))
                .wrapping_add(color_transform_delta(red_to_blue, new_r as i8));

            pixels[row + x] = a | ((new_r as u32) << 16) | ((g as u32) << 8) | (new_b as u32);
        }
    }
}

fn apply_inverse_subtract_green(pixels: &mut [u32]) {
    for px in pixels.iter_mut() {
        let a = *px & 0xFF00_0000;
        let r = ((*px >> 16) & 0xFF) as u8;
        let g = ((*px >> 8) & 0xFF) as u8;
        let b = (*px & 0xFF) as u8;
        let new_r = r.wrapping_add(g);
        let new_b = b.wrapping_add(g);
        *px = a | ((new_r as u32) << 16) | ((g as u32) << 8) | (new_b as u32);
    }
}

fn apply_inverse_color_indexing(
    pixels: &[u32],
    bundled_w: usize,
    h: usize,
    orig_w: usize,
    width_bits: u32,
    palette: &[u32],
) -> Vec<u32> {
    let mut out = vec![0u32; orig_w * h];
    if width_bits == 0 {
        for (dst, &src) in out.iter_mut().zip(pixels.iter()) {
            let idx = ((src >> 8) & 0xFF) as usize;
            *dst = palette.get(idx).copied().unwrap_or(0);
        }
        return out;
    }

    let pixels_per_bundle = 1usize << width_bits;
    let bits_per_pixel = 8u32 >> width_bits;
    let mask = (1u32 << bits_per_pixel) - 1;

    for y in 0..h {
        let src_row = y * bundled_w;
        let dst_row = y * orig_w;
        for x in 0..orig_w {
            let packed = pixels[src_row + (x >> width_bits)];
            let green = (packed >> 8) & 0xFF;
            let shift = (x & (pixels_per_bundle - 1)) as u32 * bits_per_pixel;
            let idx = ((green >> shift) & mask) as usize;
            out[dst_row + x] = palette.get(idx).copied().unwrap_or(0);
        }
    }
    out
}
