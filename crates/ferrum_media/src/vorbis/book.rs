//! Vorbis I sections 2 and 3. The bits of a word start with its least
//! significant bit; Huffman paths are traversed in packet order.
use super::{INVALID, LIMIT, Res};

pub(super) struct Bits<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Bits<'a> {
    pub fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    pub fn read(&mut self, n: usize) -> Res<usize> {
        if n > 32 || self.pos + n > self.data.len() * 8 {
            return Err("Truncated Vorbis packet".into());
        }
        let mut value = 0;
        let mut taken = 0;
        while taken < n {
            let bit = self.pos & 7;
            let count = (8 - bit).min(n - taken);
            let next = usize::from(self.data[self.pos >> 3] >> bit) & ((1 << count) - 1);
            value |= next << taken;
            self.pos += count;
            taken += count;
        }
        Ok(value)
    }

    pub fn flag(&mut self) -> Res<bool> {
        Ok(self.read(1)? == 1)
    }

    pub fn index(&mut self, count: usize) -> Res<usize> {
        let id = self.read(8)?;
        if id >= count {
            return Err("Invalid Vorbis table index".into());
        }
        Ok(id)
    }
}

pub(super) fn ilog(n: usize) -> usize {
    (usize::BITS - n.leading_zeros()) as usize
}

fn unpack(n: usize) -> Res<f32> {
    let mantissa = (n & 0x1fffff) as f64;
    let exp = ((n >> 21) & 1023) as i32 - 788;
    let f = (mantissa * 2f64.powi(exp)) as f32;
    if !f.is_finite() {
        return Err(INVALID.into());
    }
    Ok(if n & 0x80000000 != 0 { -f } else { f })
}

fn root(entries: usize, dimensions: usize) -> usize {
    // Find the exact integer root without rounding near powers.
    let mut lo = 1;
    let mut hi = entries + 1;
    while hi - lo > 1 {
        let mid = (lo + hi) / 2;
        if mid
            .checked_pow(dimensions as u32)
            .is_some_and(|x| x <= entries)
        {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    lo
}

const LEAF: u32 = 1 << 31;
#[derive(Debug)]
pub(super) struct Book {
    tree: Vec<[u32; 2]>,
    pub dimensions: usize,
    pub entries: usize,
    values: Vec<f32>,
    lattice: bool,
    cumulative: bool,
}

impl Book {
    fn tree(lengths: &[usize]) -> Res<Vec<[u32; 2]>> {
        // Each length has at most one leftmost free branch. Prefer the
        // deepest applicable one, splitting a shorter prefix only if needed.
        let mut free = [None; 33];
        free[0] = Some(0);
        let mut tree = vec![[0u32; 2]];
        let mut used = 0;
        for (entry, &len) in lengths.iter().enumerate() {
            if len == 0 {
                continue;
            }
            used += 1;
            let depth = (0..=len)
                .rev()
                .find(|&i| free[i].is_some())
                .ok_or(INVALID)?;
            let mut node = free[depth].take().ok_or(INVALID)?;
            if depth != 0 {
                if depth == len {
                    tree[node][1] = LEAF | entry as u32;
                    continue;
                }
                tree[node][1] = tree.len() as u32;
                node = tree.len();
                tree.push([0, 0]);
            }
            for (i, slot) in free.iter_mut().enumerate().take(len + 1).skip(depth + 1) {
                *slot = Some(node);
                if i == len {
                    tree[node][0] = LEAF | entry as u32;
                } else {
                    tree[node][0] = tree.len() as u32;
                    node = tree.len();
                    tree.push([0, 0]);
                }
            }
        }
        if used != 0 && free.iter().any(Option::is_some) && !(used == 1 && tree.len() == 1) {
            return Err("Incomplete Vorbis Huffman tree".into());
        }
        Ok(tree)
    }

    pub fn parse(b: &mut Bits, budget: &mut usize) -> Res<Self> {
        if b.read(24)? != 0x564342 {
            return Err("Invalid Vorbis codebook".into());
        }
        let dimensions = b.read(16)?;
        let entries = b.read(24)?;
        if !(1..=256).contains(&dimensions) || !(1..=65_536).contains(&entries) {
            return Err(LIMIT.into());
        }
        *budget = budget.checked_sub(entries).ok_or(LIMIT)?;
        let mut lengths = vec![0; entries];
        if b.flag()? {
            let mut len = b.read(5)? + 1;
            let mut remaining = lengths.as_mut_slice();
            while !remaining.is_empty() {
                if len > 32 {
                    return Err(INVALID.into());
                }
                let count = b.read(ilog(remaining.len()))?;
                let (chunk, rest) = remaining.split_at_mut_checked(count).ok_or(INVALID)?;
                chunk.fill(len);
                remaining = rest;
                len += 1;
            }
        } else {
            let sparse = b.flag()?;
            for len in &mut lengths {
                if !sparse || b.flag()? {
                    *len = b.read(5)? + 1;
                }
            }
        }
        let tree = Self::tree(&lengths)?;
        let kind = b.read(4)?;
        if kind > 2 {
            return Err(INVALID.into());
        }
        let mut values = Vec::new();
        let mut cumulative = false;
        if kind != 0 {
            let min = unpack(b.read(32)?)?;
            let delta = unpack(b.read(32)?)?;
            let bits = b.read(4)? + 1;
            cumulative = b.flag()?;
            let count = if kind == 1 {
                root(entries, dimensions)
            } else {
                entries * dimensions
            };
            *budget = budget.checked_sub(count).ok_or(LIMIT)?;
            values.reserve(count);
            for _ in 0..count {
                let value = min + delta * b.read(bits)? as f32;
                if !value.is_finite() {
                    return Err(INVALID.into());
                }
                values.push(value);
            }
        }
        Ok(Self {
            tree,
            dimensions,
            entries,
            values,
            lattice: kind == 1,
            cumulative,
        })
    }

    pub fn scalar(&self, b: &mut Bits) -> Res<usize> {
        let mut i = 0;
        loop {
            let next = self.tree[i][b.read(1)?];
            if next & LEAF != 0 {
                return Ok((next ^ LEAF) as usize);
            }
            if next == 0 {
                return Err(INVALID.into());
            }
            i = next as usize;
        }
    }

    pub fn has_vectors(&self) -> bool {
        !self.values.is_empty()
    }

    pub fn vector(&self, b: &mut Bits, mut add: impl FnMut(usize, f32)) -> Res<()> {
        let mut entry = self.scalar(b)?;
        let mut carry = 0.;
        for i in 0..self.dimensions {
            let idx = if self.lattice {
                let k = entry % self.values.len();
                entry /= self.values.len();
                k
            } else {
                entry * self.dimensions + i
            };
            let value = carry + self.values[idx];
            if self.cumulative {
                carry = value;
            }
            add(i, value);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn leftmost_prefix_and_bit_order() {
        let tree = Book::tree(&[2, 4, 4, 4, 4, 2, 3, 3]).unwrap();
        let book = Book {
            tree,
            dimensions: 1,
            entries: 8,
            values: vec![],
            lattice: false,
            cumulative: false,
        };
        for (i, word) in [0, 2, 10, 6, 14, 1, 3, 7].into_iter().enumerate() {
            assert_eq!(book.scalar(&mut Bits::new(&[word])).unwrap(), i);
        }
        assert!(Book::tree(&[1, 1, 1]).is_err());
        assert!(Book::tree(&[3, 3]).is_err());
        assert_eq!(root(27, 3), 3);
        assert_eq!(root(26, 3), 2);
        assert_eq!(root(65_536, 256), 1);
    }
}
