//! RFC 7932 Brotli for HTTP content codings and WOFF2. The dictionary and
//! context data belong to the format (see brotli/NOTICE.txt).
//!
//! Output doubles as the sliding window. Each meta-block is decoded against
//! its own end position so a bad copy can never eat into another block.

mod tables;
use tables::{LUT0, LUT1, LUT2, TRANSFORMS};

type Decoded<T> = Result<T, &'static str>;
const END: &str = "truncated Brotli stream";
const INVALID: &str = "invalid Brotli encoding";
const LIMIT: &str = "Brotli resource limit exceeded";

struct Bits<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Bits<'a> {
    // Missing high bytes in a lookahead are zeros. Only take/advance can
    // consume bits, both checking the real limit even for a padded lookup.
    #[inline]
    fn peek(&self) -> usize {
        let tail = &self.data[self.pos / 8..];
        let mut word = [0; 4];
        let len = tail.len().min(4);
        word[..len].copy_from_slice(&tail[..len]);
        (u32::from_le_bytes(word) >> (self.pos & 7)) as usize
    }

    #[inline]
    fn advance(&mut self, n: usize) -> Decoded<()> {
        if self.pos + n > self.data.len() * 8 {
            return Err(END);
        }
        self.pos += n;
        Ok(())
    }

    #[inline]
    fn take(&mut self, n: usize) -> Decoded<usize> {
        debug_assert!(n <= 24);
        if n == 0 {
            return Ok(0);
        }
        let value = self.peek() & ((1 << n) - 1);
        self.advance(n)?;
        Ok(value)
    }

    fn flag(&mut self) -> Decoded<bool> {
        Ok(self.take(1)? != 0)
    }

    fn count(&mut self) -> Decoded<usize> {
        if !self.flag()? {
            return Ok(1);
        }
        let n = self.take(3)?;
        Ok(1 + (1 << n) + self.take(n)?)
    }

    fn aligned(&mut self, len: usize) -> Decoded<&'a [u8]> {
        if self.take((8 - (self.pos & 7)) & 7)? != 0 {
            return Err(INVALID);
        }
        let offset = self.pos / 8;
        self.advance(len * 8)?;
        Ok(&self.data[offset..offset + len])
    }
}

// The low 8 bits index a table for common short codes. Longer codes use
// the canonical first code and start of the symbol group at each depth.
struct Code {
    fast: [u16; 256],
    first: [u16; 16],
    base: [u16; 17],
    symbols: Vec<u16>,
}

impl Code {
    fn read(input: &mut Bits, alphabet: usize) -> Decoded<Self> {
        let skip = input.take(2)?;
        if skip != 1 {
            return Self::complex(input, alphabet, skip);
        }
        let n = input.take(2)? + 1;
        let width = alphabet.next_power_of_two().trailing_zeros() as usize;
        let mut ids = [0; 4];
        for i in 0..n {
            let symbol = input.take(width)?;
            if symbol >= alphabet || ids[..i].contains(&symbol) {
                return Err(INVALID);
            }
            ids[i] = symbol;
        }
        let sizes = match n {
            1 | 2 => [1, 1, 0, 0],
            3 => [1, 2, 2, 0],
            _ if input.flag()? => [1, 2, 3, 3],
            _ => [2, 2, 2, 2],
        };
        let mut lengths = vec![0; alphabet];
        for i in 0..n {
            lengths[ids[i]] = sizes[i];
        }
        Self::build(&lengths)
    }

    fn complex(input: &mut Bits, alphabet: usize, skip: usize) -> Decoded<Self> {
        const ORDER: [usize; 18] = [1, 2, 3, 4, 0, 5, 17, 6, 16, 7, 8, 9, 10, 11, 12, 13, 14, 15];
        let mut meta = [0; 18];
        let mut space = 32usize;
        for &id in &ORDER[skip..] {
            let n = match input.take(2)? {
                0 => 0,
                1 => 4,
                2 => 3,
                _ if !input.flag()? => 2,
                _ if !input.flag()? => 1,
                _ => 5,
            };
            meta[id] = n;
            if n != 0 {
                space = space.checked_sub(32 >> n).ok_or(INVALID)?;
                if space == 0 {
                    break;
                }
            }
        }
        let code = Self::build(&meta)?;
        let mut lengths = Vec::with_capacity(alphabet);
        let (mut previous, mut last, mut repeated) = (8, 0, 0usize);
        space = 1 << 15;
        while space > 0 && lengths.len() < alphabet {
            let id = code.decode(input)?;
            let (n, count) = if id < 16 {
                if id != 0 {
                    previous = id;
                }
                (id, 1)
            } else {
                let bits = if id == 16 { 2 } else { 3 };
                let before = if last == id { repeated } else { 0 };
                repeated = (before.saturating_sub(2) << bits) + 3 + input.take(bits)?;
                (if id == 16 { previous } else { 0 }, repeated - before)
            };
            last = id;
            let end = lengths.len() + count;
            if end > alphabet {
                return Err(INVALID);
            }
            if n != 0 {
                space = space.checked_sub(count * (32768 >> n)).ok_or(INVALID)?;
            }
            lengths.resize(end, n as u8);
        }
        if space != 0 {
            return Err(INVALID);
        }
        Self::build(&lengths)
    }

    fn build(lengths: &[u8]) -> Decoded<Self> {
        let mut result = Self {
            fast: [u16::MAX; 256],
            first: [0; 16],
            base: [0; 17],
            symbols: Vec::with_capacity(lengths.len()),
        };
        let mut counts = [0u16; 16];
        for &n in lengths {
            if n != 0 {
                counts[n as usize] += 1;
            }
        }
        if counts.iter().sum::<u16>() == 1 {
            let id = lengths.iter().position(|&x| x != 0).ok_or(INVALID)?;
            result.fast.fill(id as u16);
            return Ok(result);
        }
        let mut next = 0usize;
        for (depth, &count) in counts.iter().enumerate().skip(1) {
            next <<= 1;
            if next + count as usize > 1 << depth {
                return Err(INVALID);
            }
            result.first[depth] = next as u16;
            result.base[depth + 1] = result.base[depth] + count;
            next += count as usize;
        }
        if next != 32768 {
            return Err(INVALID);
        }
        let mut ptr = result.base;
        result.symbols.resize(result.base[16] as usize, 0);
        for (symbol, &n) in lengths.iter().enumerate().filter(|(_, n)| **n != 0) {
            let depth = n as usize;
            result.symbols[ptr[depth] as usize] = symbol as u16;
            if n <= 8 {
                let v = result.first[depth] + ptr[depth] - result.base[depth];
                let start = (v.reverse_bits() >> (16 - n)) as usize;
                for i in (start..256).step_by(1 << n) {
                    result.fast[i] = ((n as u16) << 11) | symbol as u16;
                }
            }
            ptr[depth] += 1;
        }
        Ok(result)
    }

    #[inline]
    fn decode(&self, input: &mut Bits) -> Decoded<usize> {
        let word = input.peek();
        let packed = self.fast[word & 255];
        if packed != u16::MAX {
            input.advance((packed >> 11) as usize)?;
            return Ok((packed & 2047) as usize);
        }
        let bits = (word as u16).reverse_bits();
        for n in 9..=15 {
            let index = (bits >> (16 - n)).wrapping_sub(self.first[n]);
            if index < self.base[n + 1] - self.base[n] {
                input.advance(n)?;
                return Ok(self.symbols[(self.base[n] + index) as usize] as usize);
            }
        }
        Err(INVALID)
    }
}

// RFC 7932 sections 5 and 6. Consecutive length codes partition the
// interval into ranges, each with one extra bit count.
const fn ranges<const N: usize>(mut start: usize, widths: [usize; N]) -> [(usize, usize); N] {
    let mut result = [(0, 0); N];
    let mut i = 0;
    while i < N {
        result[i] = (start, widths[i]);
        start += 1 << widths[i];
        i += 1;
    }
    result
}
const RUN: [(usize, usize); 26] = ranges(
    1,
    [
        2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 6, 6, 7, 8, 9, 10, 11, 12, 13, 24,
    ],
);
const INSERT: [(usize, usize); 24] = ranges(
    0,
    [
        0, 0, 0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 7, 8, 9, 10, 12, 14, 24,
    ],
);
const COPY: [(usize, usize); 24] = ranges(
    2,
    [
        0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 7, 8, 9, 10, 24,
    ],
);
const GROUPS: [(usize, usize); 11] = [
    (0, 0),
    (0, 8),
    (0, 0),
    (0, 8),
    (8, 0),
    (8, 8),
    (0, 16),
    (16, 0),
    (8, 16),
    (16, 8),
    (16, 16),
];

struct Blocks {
    types: usize,
    codes: Option<Box<(Code, Code)>>,
    previous: usize,
    current: usize,
    left: usize,
}

impl Blocks {
    fn read(bits: &mut Bits) -> Decoded<Self> {
        let types = bits.count()?;
        let mut group = Self {
            types,
            codes: None,
            previous: 1,
            current: 0,
            left: usize::MAX,
        };
        if types > 1 {
            let ty = Code::read(bits, types + 2)?;
            let runs = Code::read(bits, 26)?;
            let (start, n) = RUN[runs.decode(bits)?];
            group.left = start + bits.take(n)?;
            group.codes = Some(Box::new((ty, runs)));
        }
        Ok(group)
    }

    fn next(&mut self, bits: &mut Bits) -> Decoded<usize> {
        if self.left == 0 {
            let (ty, runs) = self.codes.as_deref().ok_or(INVALID)?;
            let id = match ty.decode(bits)? {
                0 => self.previous,
                1 => (self.current + 1) % self.types,
                id => id - 2,
            };
            self.previous = self.current;
            self.current = id;
            let (start, n) = RUN[runs.decode(bits)?];
            self.left = start + bits.take(n)?;
        }
        self.left -= 1;
        Ok(self.current)
    }
}

struct Context {
    trees: usize,
    map: Vec<u8>,
}

impl Context {
    fn read(bits: &mut Bits, size: usize) -> Decoded<Self> {
        let trees = bits.count()?;
        let mut map = vec![0; size];
        if trees > 1 {
            let rle = if bits.flag()? { bits.take(4)? + 1 } else { 0 };
            let code = Code::read(bits, trees + rle)?;
            let mut index = 0;
            while index < size {
                let id = code.decode(bits)?;
                if id != 0 && id <= rle {
                    index += (1 << id) + bits.take(id)?;
                    if index > size {
                        return Err(INVALID);
                    }
                } else {
                    map[index] = id.saturating_sub(rle) as u8;
                    index += 1;
                }
            }
            if bits.flag()? {
                let mut order = std::array::from_fn::<_, 256, _>(|i| i as u8);
                for entry in &mut map {
                    order[..=*entry as usize].rotate_right(1);
                    *entry = order[0];
                }
            }
            let mut used = [false; 256];
            for id in &map {
                used[*id as usize] = true;
            }
            if used[..trees].contains(&false) {
                return Err(INVALID);
            }
        }
        Ok(Self { trees, map })
    }
}

fn literal_context(out: &[u8], mode: usize) -> usize {
    let last = out.last().copied().unwrap_or(0) as usize;
    let prev = out.get(out.len().wrapping_sub(2)).copied().unwrap_or(0) as usize;
    match mode {
        0 => last & 63,
        1 => last >> 2,
        2 => (LUT0[last] | LUT1[prev]) as usize,
        _ => ((LUT2[last] << 3) | LUT2[prev]) as usize,
    }
}

struct State {
    window: usize,
    recent: [usize; 4],
    output: Vec<u8>,
    work: usize,
}

impl State {
    fn distance(&self, bits: &mut Bits, id: usize, post: usize, direct: usize) -> Decoded<usize> {
        match id {
            0..=3 => Ok(self.recent[id]),
            4..=15 => {
                let base = self.recent[(id - 4) / 6];
                let delta = ((id - 4) % 6) / 2 + 1;
                if id & 1 == 1 {
                    Ok(base + delta)
                } else if base > delta {
                    Ok(base - delta)
                } else {
                    Err(INVALID)
                }
            }
            _ if id < 16 + direct => Ok(id - 15),
            _ => {
                let value = id - 16 - direct;
                let high = value >> post;
                let n = (high >> 1) + 1;
                let start = ((2 + (high & 1)) << n) - 4;
                let low = value & ((1 << post) - 1);
                Ok(((start + bits.take(n)?) << post) + low + direct + 1)
            }
        }
    }

    fn charge(&mut self, cost: usize) -> Decoded<()> {
        self.work = self.work.checked_sub(cost).ok_or(LIMIT)?;
        Ok(())
    }

    fn compressed(&mut self, bits: &mut Bits, end: usize) -> Decoded<()> {
        let mut literals = Blocks::read(bits)?;
        let mut commands = Blocks::read(bits)?;
        let mut distances = Blocks::read(bits)?;
        let post = bits.take(2)?;
        let direct = bits.take(4)? << post;
        let modes = (0..literals.types)
            .map(|_| bits.take(2))
            .collect::<Decoded<Vec<_>>>()?;
        let lit = Context::read(bits, literals.types * 64)?;
        let dist = Context::read(bits, distances.types * 4)?;
        let dist_size = 16 + direct + (48 << post);
        self.charge(lit.trees * 256 + commands.types * 704 + dist.trees * dist_size)?;
        let mut codes = |count, size| {
            (0..count)
                .map(|_| Code::read(bits, size))
                .collect::<Decoded<Vec<_>>>()
        };
        let lit_codes = codes(lit.trees, 256)?;
        let cmd_codes = codes(commands.types, 704)?;
        let dist_codes = codes(dist.trees, dist_size)?;
        while self.output.len() < end {
            // A dictionary transform may yield no bytes. Bound the work even
            // if all three trees have a single symbol and consume zero bits.
            self.charge(1)?;
            let cmd = cmd_codes[commands.next(bits)?].decode(bits)?;
            let (a, b) = GROUPS[cmd >> 6];
            let (base, width) = INSERT[a + ((cmd >> 3) & 7)];
            let insert = base + bits.take(width)?;
            let (base, width) = COPY[b + (cmd & 7)];
            let copy = base + bits.take(width)?;
            if insert > end - self.output.len() {
                return Err(INVALID);
            }
            for _ in 0..insert {
                let kind = literals.next(bits)?;
                let ctx = if lit.trees == 1 {
                    0
                } else {
                    literal_context(&self.output, modes[kind])
                };
                let tree = lit.map[kind * 64 + ctx];
                self.output
                    .push(lit_codes[tree as usize].decode(bits)? as u8);
            }
            if self.output.len() == end {
                break;
            }
            let id = if cmd < 128 {
                0
            } else {
                let kind = distances.next(bits)?;
                let tree = dist.map[kind * 4 + (copy - 2).min(3)];
                dist_codes[tree as usize].decode(bits)?
            };
            let distance = self.distance(bits, id, post, direct)?;
            let max = self.window.min(self.output.len());
            if distance > max {
                let pos = self.output.len();
                dictionary(&mut self.output, end, copy, distance - max - 1)?;
                if pos == self.output.len() {
                    self.charge(256)?;
                }
            } else {
                if copy > end - self.output.len() {
                    return Err(INVALID);
                }
                if id != 0 {
                    self.recent.rotate_right(1);
                    self.recent[0] = distance;
                }
                let start = self.output.len() - distance;
                if distance >= copy {
                    self.output.extend_from_within(start..start + copy);
                } else if distance == 1 {
                    self.output
                        .resize(self.output.len() + copy, self.output[start]);
                } else {
                    for i in start..start + copy {
                        self.output.push(self.output[i]);
                    }
                }
            }
        }
        Ok(())
    }
}

const DICT: &[u8; 122784] = include_bytes!("brotli/dictionary.bin");
const WORD_BITS: [usize; 25] = [
    0, 0, 0, 0, 10, 10, 11, 11, 10, 10, 10, 10, 10, 9, 9, 8, 7, 7, 8, 7, 7, 6, 6, 5, 5,
];
const OFFSET: [usize; 25] = {
    let mut values = [0; 25];
    let mut i = 4;
    while i < 24 {
        values[i + 1] = values[i] + (i << WORD_BITS[i]);
        i += 1;
    }
    values
};

fn dictionary(out: &mut Vec<u8>, end: usize, len: usize, id: usize) -> Decoded<()> {
    if !(4..=24).contains(&len) {
        return Err(INVALID);
    }
    let n = WORD_BITS[len];
    let &(prefix, op, suffix) = TRANSFORMS.get(id >> n).ok_or(INVALID)?;
    let start = OFFSET[len] + (id & ((1 << n) - 1)) * len;
    let word = &DICT[start..start + len];
    let word = match op {
        3..=11 => &word[len.min((op - 2) as usize)..],
        12..=20 => &word[..len.saturating_sub((op - 11) as usize)],
        _ => word,
    };
    if prefix.len() + word.len() + suffix.len() > end - out.len() {
        return Err(INVALID);
    }
    out.extend_from_slice(prefix);
    let mut pos = out.len();
    out.extend_from_slice(word);
    if op == 1 || op == 2 {
        while pos < out.len() {
            match out[pos] {
                0..=191 => {
                    out[pos].make_ascii_uppercase();
                    pos += 1;
                }
                192..=223 => {
                    if let Some(b) = out.get_mut(pos + 1) {
                        *b ^= 32;
                    }
                    pos += 2;
                }
                _ => {
                    if let Some(b) = out.get_mut(pos + 2) {
                        *b ^= 5;
                    }
                    pos += 3;
                }
            }
            if op == 1 {
                break;
            }
        }
    }
    out.extend_from_slice(suffix);
    Ok(())
}

/// Decode one standard Brotli stream without accepting trailing data.
/// The caller's limit may narrow, but never enlarge, the HTTP output cap.
pub fn decompress(input: &[u8], limit: usize) -> Result<Vec<u8>, &'static str> {
    let limit = limit.min(crate::deflate::MAX_DECOMPRESSED_BYTES);
    let mut bits = Bits {
        data: input,
        pos: 0,
    };
    let window_bits = if !bits.flag()? {
        16
    } else {
        match bits.take(3)? {
            0 => match bits.take(3)? {
                0 => 17,
                1 => return Err(INVALID),
                n => 8 + n,
            },
            n => 17 + n,
        }
    };
    let mut state = State {
        window: (1 << window_bits) - 16,
        recent: [4, 11, 15, 16],
        output: Vec::new(),
        work: 4 * 1024 * 1024 + limit * 3,
    };
    loop {
        state.charge(32)?;
        let last = bits.flag()?;
        if last && bits.flag()? {
            break;
        }
        let n = bits.take(2)? + 4;
        if n == 7 {
            if bits.flag()? {
                return Err(INVALID);
            }
            let skip = bits.take(2)?;
            let value = bits.take(skip * 8)?;
            if skip > 1 && value >> ((skip - 1) * 8) == 0 {
                return Err(INVALID);
            }
            bits.aligned(if skip == 0 { 0 } else { value + 1 })?;
        } else {
            let value = bits.take(n * 4)?;
            if n > 4 && value >> ((n - 1) * 4) == 0 {
                return Err(INVALID);
            }
            let len = value + 1;
            let end = state.output.len() + len;
            if end > limit {
                return Err(LIMIT);
            }
            if !last && bits.flag()? {
                state.output.extend_from_slice(bits.aligned(len)?);
            } else {
                state.compressed(&mut bits, end)?;
            }
        }
        if last {
            break;
        }
    }
    bits.aligned(0)?;
    if bits.pos / 8 != input.len() {
        return Err(INVALID);
    }
    Ok(state.output)
}

/// Incremental RFC 7932 Brotli decoder emitting bytes as each meta-block completes.
pub struct BrotliStream {
    buf: Vec<u8>,
    bit_pos: usize,
    state: Option<State>,
    limit: usize,
    emitted: usize,
    done: bool,
    started: bool,
}

impl BrotliStream {
    pub fn new(limit: usize) -> Self {
        Self {
            buf: Vec::new(),
            bit_pos: 0,
            state: None,
            limit: limit.min(crate::deflate::MAX_DECOMPRESSED_BYTES),
            emitted: 0,
            done: false,
            started: false,
        }
    }

    pub fn push(&mut self, chunk: &[u8], out: &mut Vec<u8>) -> Result<(), String> {
        if !chunk.is_empty() {
            if self.done {
                return Err(INVALID.into());
            }
            self.started = true;
            self.buf.extend_from_slice(chunk);
        }
        if self.done || !self.started {
            return Ok(());
        }
        if self.state.is_none() {
            let mut bits = Bits {
                data: &self.buf,
                pos: self.bit_pos,
            };
            let window_bits = match (|| -> Decoded<usize> {
                if !bits.flag()? {
                    Ok(16)
                } else {
                    match bits.take(3)? {
                        0 => match bits.take(3)? {
                            0 => Ok(17),
                            1 => Err(INVALID),
                            n => Ok(8 + n),
                        },
                        n => Ok(17 + n),
                    }
                }
            })() {
                Ok(w) => w,
                Err(END) => return Ok(()),
                Err(e) => return Err(e.into()),
            };
            self.bit_pos = bits.pos;
            self.state = Some(State {
                window: (1 << window_bits) - 16,
                recent: [4, 11, 15, 16],
                output: Vec::new(),
                work: 4 * 1024 * 1024 + self.limit * 3,
            });
        }
        let state = self.state.as_mut().unwrap();
        loop {
            let saved_pos = self.bit_pos;
            let saved_out = state.output.len();
            let saved_recent = state.recent;
            let saved_work = state.work;

            let mut bits = Bits {
                data: &self.buf,
                pos: self.bit_pos,
            };
            let step = (|| -> Decoded<bool> {
                state.charge(32)?;
                let last = bits.flag()?;
                if last && bits.flag()? {
                    return Ok(true);
                }
                let n = bits.take(2)? + 4;
                if n == 7 {
                    if bits.flag()? {
                        return Err(INVALID);
                    }
                    let skip = bits.take(2)?;
                    let value = bits.take(skip * 8)?;
                    if skip > 1 && value >> ((skip - 1) * 8) == 0 {
                        return Err(INVALID);
                    }
                    bits.aligned(if skip == 0 { 0 } else { value + 1 })?;
                } else {
                    let value = bits.take(n * 4)?;
                    if n > 4 && value >> ((n - 1) * 4) == 0 {
                        return Err(INVALID);
                    }
                    let len = value + 1;
                    let end = state.output.len() + len;
                    if end > self.limit {
                        return Err(LIMIT);
                    }
                    if !last && bits.flag()? {
                        state.output.extend_from_slice(bits.aligned(len)?);
                    } else {
                        state.compressed(&mut bits, end)?;
                    }
                }
                Ok(last)
            })();

            match step {
                Ok(last) => {
                    self.bit_pos = bits.pos;
                    if state.output.len() > self.emitted {
                        out.extend_from_slice(&state.output[self.emitted..]);
                        self.emitted = state.output.len();
                    }
                    let whole = self.bit_pos / 8;
                    if whole > 0 {
                        self.buf.drain(..whole);
                        self.bit_pos -= whole * 8;
                    }
                    if last {
                        let mut tail_bits = Bits {
                            data: &self.buf,
                            pos: self.bit_pos,
                        };
                        tail_bits.aligned(0).map_err(str::to_owned)?;
                        self.bit_pos = tail_bits.pos;
                        if self.bit_pos / 8 != self.buf.len() {
                            return Err(INVALID.into());
                        }
                        self.buf.clear();
                        self.bit_pos = 0;
                        self.done = true;
                        break;
                    }
                }
                Err(END) => {
                    self.bit_pos = saved_pos;
                    state.output.truncate(saved_out);
                    state.recent = saved_recent;
                    state.work = saved_work;
                    break;
                }
                Err(e) => return Err(e.into()),
            }
        }
        Ok(())
    }

    pub fn finish(&mut self, out: &mut Vec<u8>) -> Result<(), String> {
        self.push(&[], out)?;
        if !self.started {
            return Ok(());
        }
        if !self.done {
            return Err(END.into());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stored_dictionary_and_overlapping_copies() {
        assert_eq!(decompress(&[51], 0).unwrap(), b"");
        assert_eq!(
            decompress(
                &[
                    13, 5, 128, 104, 101, 108, 108, 111, 32, 119, 111, 114, 108, 100, 3
                ],
                11
            )
            .unwrap(),
            b"hello world"
        );
        for encoded in [
            &[
                23, 159, 5, 0, 36, 64, 114, 144, 69, 28, 203, 101, 242, 60, 93, 237, 20,
            ][..],
            &[
                31, 159, 5, 248, 141, 148, 110, 222, 68, 85, 134, 150, 32, 108, 111, 53, 139, 99,
                181, 64, 6, 84, 219, 41, 0,
            ],
        ] {
            let expected = b"hello world ".repeat(120);
            assert_eq!(decompress(encoded, expected.len()).unwrap(), expected);
            assert_eq!(decompress(encoded, expected.len() - 1), Err(LIMIT));
            for i in 0..encoded.len() {
                assert!(decompress(&encoded[..i], 2048).is_err());
            }
        }
        assert_eq!(
            decompress(
                &[
                    161, 200, 0, 192, 47, 229, 114, 151, 131, 148, 2, 76, 194, 194, 203, 51, 93,
                    191, 41, 0
                ],
                30
            )
            .unwrap(),
            b"www.example.com/index.html"
        );
    }

    #[test]
    fn multiple_blocks_and_invalid_data() {
        let encoded = [
            97, 253, 255, 7, 252, 18, 66, 241, 88, 32, 144, 123, 31, 160, 255, 255, 128, 95, 2, 32,
            14, 139, 0, 116, 239, 3, 244, 255, 31, 240, 75, 0, 196, 97, 1, 128, 238, 125, 64, 60,
            119, 227, 151, 0, 136, 195, 2, 0, 197, 106, 0,
        ];
        assert_eq!(decompress(&encoded, 450000).unwrap(), vec![b'B'; 450000]);
        for &bad in &[&[17][..], &[51, 0], &[243], &[0], &[]] {
            assert!(decompress(bad, 4096).is_err());
        }
        assert!(dictionary(&mut Vec::new(), 3, 4, 0).is_err());
        assert!(dictionary(&mut Vec::new(), 50, 20, usize::MAX).is_err());
        assert!(Code::build(&[2, 2, 2]).is_err());
        assert!(Code::build(&[1, 1, 1]).is_err());
    }
}
