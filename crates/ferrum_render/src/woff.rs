//! Decode WOFF 1.0 and WOFF 2.0 containers carrying TrueType outlines.
//! All sub-streams have separate bounds. Only a complete sfnt buffer is
//! passed on to the normal, platform-independent font reader.

use ferrum_net::{brotli, deflate};
use std::collections::BTreeMap;

const BAD: &str = "Malformed web font";
const LARGE: &str = "Web font exceeds decode budget";
const MAX_FONT: usize = 24 * 1024 * 1024;
type Parsed<T> = Result<T, &'static str>;
type Tag = [u8; 4];
type Tables = BTreeMap<Tag, Vec<u8>>;

struct Input<'a>(&'a [u8]);
impl<'a> Input<'a> {
    fn take(&mut self, n: usize) -> Parsed<&'a [u8]> {
        let (a, b) = self.0.split_at_checked(n).ok_or(BAD)?;
        self.0 = b;
        Ok(a)
    }
    fn byte(&mut self) -> Parsed<u8> {
        Ok(self.take(1)?[0])
    }
    fn word(&mut self) -> Parsed<u16> {
        Ok(u16::from_be_bytes(self.take(2)?.try_into().unwrap()))
    }
    fn tag(&mut self) -> Parsed<Tag> {
        Ok(self.take(4)?.try_into().unwrap())
    }
    fn size(&mut self) -> Parsed<usize> {
        Ok(u32::from_be_bytes(self.tag()?) as usize)
    }
    fn var16(&mut self) -> Parsed<u16> {
        match self.byte()? {
            253 => self.word(),
            254 => Ok(self.byte()? as u16 + 506),
            255 => Ok(self.byte()? as u16 + 253),
            v => Ok(v as u16),
        }
    }
    fn base128(&mut self) -> Parsed<usize> {
        let mut v = 0u32;
        for i in 0..5 {
            let b = self.byte()?;
            if (i == 0 && b == 128) || v > (u32::MAX >> 7) {
                return Err(BAD);
            }
            v = (v << 7) | (b & 127) as u32;
            if b < 128 {
                return Ok(v as usize);
            }
        }
        Err(BAD)
    }
}

fn read16(bytes: &[u8], offset: usize) -> Parsed<usize> {
    Ok(Input(bytes.get(offset..).ok_or(BAD)?).word()? as usize)
}

fn padded(size: usize) -> usize {
    (size + 3) & !3
}

fn checksum(bytes: &[u8]) -> u32 {
    bytes.chunks(4).fold(0u32, |sum, bytes| {
        let mut padded = [0u8; 4];
        padded[..bytes.len()].copy_from_slice(bytes);
        sum.wrapping_add(u32::from_be_bytes(padded))
    })
}

fn assemble(flavor: Tag, mut tables: Tables) -> Parsed<Vec<u8>> {
    let count = tables.len();
    let header = 12 + 16 * count;
    let size = header + tables.values().map(|v| padded(v.len())).sum::<usize>();
    if size > MAX_FONT {
        return Err(LARGE);
    }
    let mut data = vec![0; header];
    data[..4].copy_from_slice(&flavor);
    let power = count.ilog2() as u16;
    let range = 16u16 << power;
    data[4..6].copy_from_slice(&(count as u16).to_be_bytes());
    data[6..8].copy_from_slice(&range.to_be_bytes());
    data[8..10].copy_from_slice(&power.to_be_bytes());
    data[10..12].copy_from_slice(&(count as u16 * 16 - range).to_be_bytes());
    let head = tables.get_mut(b"head").ok_or(BAD)?;
    head.get_mut(8..12).ok_or(BAD)?.fill(0);
    let mut adjustment = 0;
    for (i, (tag, table)) in tables.into_iter().enumerate() {
        let at = 12 + 16 * i;
        let offset = data.len();
        if &tag == b"head" {
            adjustment = offset + 8;
        }
        data[at..at + 4].copy_from_slice(&tag);
        data[at + 4..at + 8].copy_from_slice(&checksum(&table).to_be_bytes());
        data[at + 8..at + 12].copy_from_slice(&(offset as u32).to_be_bytes());
        data[at + 12..at + 16].copy_from_slice(&(table.len() as u32).to_be_bytes());
        data.extend(table);
        data.resize(padded(data.len()), 0);
    }
    let delta = 0xb1b0_afbau32.wrapping_sub(checksum(&data));
    data[adjustment..adjustment + 4].copy_from_slice(&delta.to_be_bytes());
    Ok(data)
}

pub(super) fn unpack(bytes: Vec<u8>) -> Parsed<Vec<u8>> {
    if !bytes.starts_with(b"wOFF") && !bytes.starts_with(b"wOF2") {
        return Ok(bytes);
    }
    let mut input = Input(&bytes);
    let second = input.tag()? == *b"wOF2";
    let flavor = input.tag()?;
    if flavor != [0, 1, 0, 0] && flavor != *b"true" {
        return Err("Unsupported web font outlines");
    }
    if input.size()? != bytes.len() {
        return Err(BAD);
    }
    let n = input.word()? as usize;
    let reserved = input.word()?;
    if n == 0 || n > 256 || (!second && reserved != 0) {
        return Err(BAD);
    }
    let size = input.size()?;
    if size > MAX_FONT || bytes.len() > MAX_FONT {
        return Err(LARGE);
    }
    let tables = if second {
        let compressed = input.size()?;
        input.take(24)?;
        woff2(&mut input, n, compressed)?
    } else {
        input.take(24)?;
        woff1(&mut input, n, size, &bytes)?
    };
    assemble(flavor, tables)
}

fn woff1(input: &mut Input, n: usize, size: usize, data: &[u8]) -> Parsed<Tables> {
    let mut tables = Tables::new();
    let mut total = 12 + 16 * n;
    let mut blocks = Vec::new();
    for _ in 0..n {
        let tag = input.tag()?;
        let start = input.size()?;
        let len = input.size()?;
        let orig = input.size()?;
        let sum = input.size()? as u32;
        total += padded(orig);
        if start < 44 + 20 * n
            || start % 4 != 0
            || len > orig
            || total > size
            || tables.contains_key(&tag)
        {
            return Err(BAD);
        }
        let src = data.get(start..start + len).ok_or(BAD)?;
        blocks.push((start, start + len));
        let mut table = if orig == len {
            src.to_vec()
        } else {
            deflate::decompress_zlib_limited(src, orig).map_err(|_| BAD)?
        };
        if tag == *b"head" {
            table.get_mut(8..12).ok_or(BAD)?.fill(0);
        }
        if table.len() != orig || checksum(&table) != sum {
            return Err(BAD);
        }
        tables.insert(tag, table);
    }
    blocks.sort_unstable();
    if total != size || blocks.windows(2).any(|ab| ab[0].1 > ab[1].0) {
        return Err(BAD);
    }
    Ok(tables)
}

// WOFF2 section 4.1, table tag codes 0..62. Index 63 carries its own tag.
const TAGS: [&Tag; 63] = [
    b"cmap", b"head", b"hhea", b"hmtx", b"maxp", b"name", b"OS/2", b"post", b"cvt ", b"fpgm",
    b"glyf", b"loca", b"prep", b"CFF ", b"VORG", b"EBDT", b"EBLC", b"gasp", b"hdmx", b"kern",
    b"LTSH", b"PCLT", b"VDMX", b"vhea", b"vmtx", b"BASE", b"GDEF", b"GPOS", b"GSUB", b"EBSC",
    b"JSTF", b"MATH", b"CBDT", b"CBLC", b"COLR", b"CPAL", b"SVG ", b"sbix", b"acnt", b"avar",
    b"bdat", b"bloc", b"bsln", b"cvar", b"fdsc", b"feat", b"fmtx", b"fvar", b"gvar", b"hsty",
    b"just", b"lcar", b"mort", b"morx", b"opbd", b"prop", b"trak", b"Zapf", b"Silf", b"Glat",
    b"Gloc", b"Feat", b"Sill",
];

fn woff2(input: &mut Input, n: usize, compressed: usize) -> Parsed<Tables> {
    let mut dir = Vec::with_capacity(n);
    let mut total = 0;
    let mut transforms = BTreeMap::new();
    for _ in 0..n {
        let flags = input.byte()?;
        let tag = match (flags & 63) as usize {
            63 => input.tag()?,
            index => *TAGS[index],
        };
        let transformed = match (&tag, flags >> 6) {
            (b"glyf" | b"loca", v @ (0 | 3)) => v == 0,
            (b"hmtx", 1) => true,
            (_, 0) => false,
            _ => return Err("Unsupported WOFF2 table transform"),
        };
        let orig = input.base128()?;
        let len = if transformed {
            transforms.insert(tag, orig);
            input.base128()?
        } else {
            orig
        };
        total += len;
        if total > MAX_FONT || orig > MAX_FONT {
            return Err(LARGE);
        }
        dir.push((tag, len));
    }
    let payload = brotli::decompress(input.take(compressed)?, total)?;
    if payload.len() != total {
        return Err(BAD);
    }
    let mut source = Input(&payload);
    let mut tables = Tables::new();
    for (tag, len) in dir {
        if tables.insert(tag, source.take(len)?.to_vec()).is_some() {
            return Err(BAD);
        }
    }
    let count = read16(tables.get(b"maxp").ok_or(BAD)?, 4)?;
    let format = read16(tables.get(b"head").ok_or(BAD)?, 50)?;
    if count == 0 || format > 1 {
        return Err(BAD);
    }
    if transforms.contains_key(b"glyf") != transforms.contains_key(b"loca") {
        return Err(BAD);
    }
    if let Some(&expected) = transforms.get(b"loca") {
        if expected != (count + 1) * (2 + 2 * format) || !tables[b"loca"].is_empty() {
            return Err(BAD);
        }
        let (glyf, loca) = outlines(&tables[b"glyf"], count, format)?;
        tables.insert(*b"glyf", glyf);
        tables.insert(*b"loca", loca);
    }
    if let Some(&expected) = transforms.get(b"hmtx") {
        let hmtx = metrics(&tables, count, format)?;
        if hmtx.len() != expected {
            return Err(BAD);
        }
        tables.insert(*b"hmtx", hmtx);
    }
    Ok(tables)
}

fn metrics(tables: &Tables, count: usize, format: usize) -> Parsed<Vec<u8>> {
    let n = read16(tables.get(b"hhea").ok_or(BAD)?, 34)?;
    let mut input = Input(tables.get(b"hmtx").ok_or(BAD)?);
    let flags = input.byte()?;
    if !(1..=3).contains(&flags) || n == 0 || n > count {
        return Err(BAD);
    }
    let mut loca = Input(tables.get(b"loca").ok_or(BAD)?);
    let glyf = tables.get(b"glyf").ok_or(BAD)?;
    let mut offset = || {
        if format == 0 {
            loca.word().map(|v| v as usize * 2)
        } else {
            loca.size()
        }
    };
    let widths = input.take(2 * n)?;
    let mut result = Vec::with_capacity((count + n) * 2);
    let mut start = offset()?;
    for i in 0..count {
        let end = offset()?;
        let item = glyf.get(start..end).ok_or(BAD)?;
        if i < n {
            result.extend_from_slice(&widths[i * 2..i * 2 + 2]);
        }
        if flags & (if i < n { 1 } else { 2 }) == 0 {
            result.extend_from_slice(input.take(2)?);
        } else if item.is_empty() {
            result.extend([0, 0]);
        } else {
            result.extend_from_slice(item.get(2..4).ok_or(BAD)?);
        }
        start = end;
    }
    if !input.0.is_empty() {
        return Err(BAD);
    }
    Ok(result)
}

// WOFF2 section 5.2. The high bit is the inverse of TrueType's on-curve
// flag. Remaining bits encode the axis signs, magnitude ranges and widths.
fn triplet(flag: u8, data: &mut Input) -> Parsed<(i16, i16)> {
    let id = (flag & 127) as i32;
    let signed = |n: i32, flag: i32| if flag & 1 == 0 { -n } else { n };
    let a = data.byte()? as i32;
    let (x, y) = match id {
        0..=9 => (0, signed(a + (id / 2) * 256, id)),
        10..=19 => (signed(a + ((id - 10) / 2) * 256, id), 0),
        20..=83 => {
            let k = (id - 20) / 4;
            (
                signed(1 + 16 * (k / 4) + (a >> 4), id),
                signed(1 + 16 * (k % 4) + (a & 15), id >> 1),
            )
        }
        84..=119 => {
            let k = (id - 84) / 4;
            (
                signed(1 + 256 * (k / 3) + a, id),
                signed(1 + 256 * (k % 3) + data.byte()? as i32, id >> 1),
            )
        }
        120..=123 => {
            let b = data.byte()? as i32;
            (
                signed((a << 4) + (b >> 4), id),
                signed(((b & 15) << 8) + data.byte()? as i32, id >> 1),
            )
        }
        _ => (
            signed((a << 8) + data.byte()? as i32, id),
            signed(data.word()? as i32, id >> 1),
        ),
    };
    Ok((
        i16::try_from(x).map_err(|_| BAD)?,
        i16::try_from(y).map_err(|_| BAD)?,
    ))
}

struct Streams<'a> {
    contours: Input<'a>,
    points: Input<'a>,
    flags: Input<'a>,
    coords: Input<'a>,
    components: Input<'a>,
    boxes: Input<'a>,
    instructions: Input<'a>,
}

impl Streams<'_> {
    fn hints(&mut self, out: &mut Vec<u8>) -> Parsed<()> {
        let n = self.coords.var16()?;
        out.extend(n.to_be_bytes());
        out.extend_from_slice(self.instructions.take(n as usize)?);
        Ok(())
    }

    fn composite(&mut self, out: &mut Vec<u8>, count: usize) -> Parsed<()> {
        let start = self.components.0;
        let mut hints = false;
        let mut components = 0;
        loop {
            components += 1;
            if components > 1024 {
                return Err(LARGE);
            }
            let flag = self.components.word()?;
            if self.components.word()? as usize >= count {
                return Err(BAD);
            }
            let args = if flag & 1 != 0 { 4 } else { 2 };
            let transform = match flag & 0xc8 {
                0 => 0,
                8 => 2,
                64 => 4,
                128 => 8,
                _ => return Err(BAD),
            };
            self.components.take(args + transform)?;
            hints |= flag & 256 != 0;
            if flag & 32 == 0 {
                break;
            }
        }
        out.extend_from_slice(&start[..start.len() - self.components.0.len()]);
        if hints {
            self.hints(out)?;
        }
        Ok(())
    }

    fn simple(&mut self, out: &mut Vec<u8>, n: usize, overlap: bool) -> Parsed<[i16; 4]> {
        let mut count = 0;
        for _ in 0..n {
            let size = self.points.var16()? as usize;
            count += size;
            if size == 0 || count > 65535 {
                return Err(BAD);
            }
            out.extend(((count - 1) as u16).to_be_bytes());
        }
        let raw = self.flags.take(count)?;
        let mut xs = Vec::with_capacity(count);
        let mut ys = Vec::with_capacity(count);
        let mut flags = Vec::with_capacity(count);
        let (mut x, mut y) = (0i16, 0i16);
        let mut bbox = [i16::MAX, i16::MAX, i16::MIN, i16::MIN];
        for (i, &flag) in raw.iter().enumerate() {
            let (dx, dy) = triplet(flag, &mut self.coords)?;
            x = x.checked_add(dx).ok_or(BAD)?;
            y = y.checked_add(dy).ok_or(BAD)?;
            bbox = [
                bbox[0].min(x),
                bbox[1].min(y),
                bbox[2].max(x),
                bbox[3].max(y),
            ];
            let mut bits = u8::from(flag & 128 == 0);
            if overlap && i == 0 {
                bits |= 64;
            }
            bits |= axis(&mut xs, dx) | (axis(&mut ys, dy) << 1);
            flags.push(bits);
        }
        self.hints(out)?;
        let mut i = 0;
        while i < flags.len() {
            let flag = flags[i];
            let mut end = i + 1;
            while end < flags.len() && end - i < 256 && flags[end] == flag {
                end += 1;
            }
            if end == i + 1 {
                out.push(flag);
            } else {
                out.extend([flag | 8, (end - i - 1) as u8]);
            }
            i = end;
        }
        out.extend(xs);
        out.extend(ys);
        Ok(bbox)
    }
}

fn axis(out: &mut Vec<u8>, delta: i16) -> u8 {
    match delta {
        0 => 16,
        -255..=255 => {
            out.push(delta.unsigned_abs() as u8);
            if delta > 0 { 18 } else { 2 }
        }
        _ => {
            out.extend(delta.to_be_bytes());
            0
        }
    }
}

fn bit(map: &[u8], i: usize) -> bool {
    map.get(i / 8).is_some_and(|b| b & (128 >> (i % 8)) != 0)
}

fn outlines(data: &[u8], count: usize, format: usize) -> Parsed<(Vec<u8>, Vec<u8>)> {
    let mut src = Input(data);
    if src.word()? != 0 {
        return Err(BAD);
    }
    let options = src.word()?;
    if options > 1 || src.word()? as usize != count || src.word()? as usize != format {
        return Err(BAD);
    }
    let mut sizes = Input(src.take(28)?);
    let mut stream = || Ok::<_, &'static str>(Input(src.take(sizes.size()?)?));
    let mut parts = Streams {
        contours: stream()?,
        points: stream()?,
        flags: stream()?,
        coords: stream()?,
        components: stream()?,
        boxes: stream()?,
        instructions: stream()?,
    };
    let explicit = parts.boxes.take(count.div_ceil(32) * 4)?;
    let overlap = if options & 1 != 0 {
        src.take(count.div_ceil(8))?
    } else {
        &[]
    };
    if !src.0.is_empty() {
        return Err(BAD);
    }
    let mut glyf = Vec::new();
    let mut loca = Vec::new();
    for i in 0..=count {
        if glyf.len() > MAX_FONT {
            return Err(LARGE);
        }
        if format == 0 {
            let half = u16::try_from(glyf.len() / 2).map_err(|_| BAD)?;
            loca.extend(half.to_be_bytes());
        } else {
            loca.extend((glyf.len() as u32).to_be_bytes());
        }
        if i == count {
            break;
        }
        let n = parts.contours.word()? as i16;
        let stored = bit(explicit, i);
        if n == 0 {
            if stored {
                return Err(BAD);
            }
            continue;
        }
        glyf.extend(n.to_be_bytes());
        let offset = glyf.len();
        glyf.extend([0; 8]);
        let bbox = match n {
            -1 if stored => {
                parts.composite(&mut glyf, count)?;
                [0; 4]
            }
            1.. => parts.simple(&mut glyf, n as usize, bit(overlap, i))?,
            _ => return Err(BAD),
        };
        if stored {
            glyf[offset..offset + 8].copy_from_slice(parts.boxes.take(8)?);
        } else {
            for (dest, value) in glyf[offset..offset + 8].chunks_exact_mut(2).zip(bbox) {
                dest.copy_from_slice(&value.to_be_bytes());
            }
        }
        if glyf.len() & 1 != 0 {
            glyf.push(0);
        }
    }
    for stream in [
        parts.contours,
        parts.points,
        parts.flags,
        parts.coords,
        parts.components,
        parts.boxes,
        parts.instructions,
    ] {
        if !stream.0.is_empty() {
            return Err(BAD);
        }
    }
    Ok((glyf, loca))
}
