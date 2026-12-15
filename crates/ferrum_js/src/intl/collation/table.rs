//! Indexed UCA collation elements. See tools/collation_tables.py and
//! LICENSE-CLDR.txt. Entries for localized tailoring override the root.
use ferrum_net::unicode::combining_class;

const DATA: &[u8] = include_bytes!("weights.bin");
const fn word(at: usize) -> u32 {
    u32::from_le_bytes([DATA[at], DATA[at + 1], DATA[at + 2], DATA[at + 3]])
}
fn half(at: usize) -> u16 {
    u16::from_le_bytes([DATA[at], DATA[at + 1]])
}
const COUNT: usize = word(4) as usize;
const TABLE: usize = 16 + word(12) as usize;
const ROWS: usize = TABLE + COUNT * 16;
const POOL: usize = ROWS + word(8) as usize;
const EXTRA: u32 = 1 << 31;
pub(super) const P: u32 = 32768;
pub(super) const S: u16 = 128;
pub(super) const T: u16 = 256;

pub(super) fn digit(c: char) -> Option<u32> {
    if c.is_ascii() {
        return c.to_digit(10);
    }
    let zeros = DATA[16..TABLE].as_chunks::<4>().0;
    let i = zeros.partition_point(|z| u32::from_le_bytes(*z) <= c as u32);
    let v = c as u32 - u32::from_le_bytes(*zeros.get(i.checked_sub(1)?)?);
    (v < 10).then_some(v)
}

#[derive(Clone, Copy, Debug)]
pub(super) struct Layer {
    start: usize,
    count: usize,
    pub flags: u32,
}
#[derive(Clone, Copy, Debug)]
pub(super) struct Weight {
    pub primary: u32,
    pub secondary: u16,
    pub tertiary: u16,
    pub variable: bool,
}
impl Weight {
    pub fn simple(p: u32) -> Self {
        Self {
            primary: p,
            secondary: 32 * S,
            tertiary: 2 * T,
            variable: false,
        }
    }
}
#[derive(Clone, Copy)]
pub(super) struct Entry(u32);
impl Entry {
    fn at(self) -> usize {
        POOL + (self.0 & !EXTRA) as usize
    }
    pub fn len(self) -> usize {
        if self.0 & EXTRA == 0 {
            1
        } else {
            DATA[self.at()] as usize
        }
    }
    fn target(self, i: usize) -> u32 {
        word(self.at() + 2 + 4 * (i - 1))
    }
    pub fn weights(self, mut emit: impl FnMut(Weight)) {
        if self.0 & EXTRA == 0 {
            emit(Weight::simple(self.0));
            return;
        }
        let at = self.at();
        let start = at + 2 + 4 * (self.len() - 1);
        for i in 0..DATA[at + 1] as usize {
            let p = start + i * 8;
            let first = word(p);
            emit(Weight {
                primary: first & !EXTRA,
                secondary: half(p + 4),
                tertiary: half(p + 6),
                variable: first & EXTRA != 0,
            });
        }
    }
}
#[derive(Clone, Copy)]
pub(super) struct Match {
    pub entry: Entry,
    taken: [u32; 32],
}
impl Match {
    pub fn consume(self, s: &mut [char]) -> usize {
        let n = self.entry.len();
        // Pull matched non-starters forward. Unmatched marks are processed
        // in original order in the next step, even for discontiguous keys.
        for i in 1..n {
            let pos = self.taken[i] as usize;
            if pos != i {
                s[i..=pos].rotate_right(1)
            }
        }
        n
    }
}

impl Layer {
    fn name(i: usize) -> &'static str {
        let rest = &DATA[POOL + word(TABLE + 16 * i) as usize..];
        let end = rest.iter().position(|b| *b == 0).unwrap();
        std::str::from_utf8(&rest[..end]).unwrap()
    }
    fn at(index: usize) -> Self {
        let at = TABLE + 16 * index;
        Self {
            start: ROWS + word(at + 4) as usize,
            count: word(at + 8) as usize,
            flags: word(at + 12),
        }
    }
    pub fn root() -> Self {
        Self::at(0)
    }
    pub fn find(name: &str) -> Option<Self> {
        let (mut low, mut high) = (0, COUNT);
        while low < high {
            let i = (low + high) / 2;
            match Self::name(i).cmp(name) {
                std::cmp::Ordering::Less => low = i + 1,
                std::cmp::Ordering::Greater => high = i,
                std::cmp::Ordering::Equal => return Some(Self::at(i)),
            }
        }
        None
    }
    /// Match the longest sequence. Block a later combining mark if any
    /// intervening mark has the same or a greater combining class.
    pub fn lookup(self, s: &[char], budget: &mut usize, best: &mut Option<Match>) {
        let c = s[0] as u32;
        let entries = DATA[self.start..self.start + self.count * 8]
            .as_chunks::<8>()
            .0;
        let first = |r: &[u8; 8]| u32::from_le_bytes(r[..4].try_into().unwrap());
        let begin = entries.partition_point(|r| first(r) < c);
        'next: for row in &entries[begin..] {
            if first(row) != c {
                break;
            }
            let entry = Entry(u32::from_le_bytes(row[4..].try_into().unwrap()));
            let len = entry.len();
            if len > s.len() || best.is_some_and(|m| m.entry.len() >= len) {
                continue;
            }
            let mut taken = [0; 32];
            let mut j = 1;
            for (i, slot) in taken.iter_mut().enumerate().take(len).skip(1) {
                let needle = entry.target(i);
                let Some(ch) = s.get(j) else { continue 'next };
                if *ch as u32 != needle {
                    let ccc = combining_class(char::from_u32(needle).unwrap());
                    if ccc == 0 {
                        continue 'next;
                    }
                    loop {
                        if *budget == 0 {
                            continue 'next;
                        }
                        *budget -= 1;
                        let Some(&ch) = s.get(j) else { continue 'next };
                        if ch as u32 == needle {
                            break;
                        }
                        let rank = combining_class(ch);
                        if rank == 0 || rank >= ccc {
                            continue 'next;
                        }
                        j += 1;
                    }
                }
                *slot = j as u32;
                j += 1;
            }
            *best = Some(Match { entry, taken });
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn index_consistent_with_all_layers() {
        assert_eq!(&DATA[..4], b"FUC1");
        assert_eq!(Layer::name(0), "");
        for index in 0..COUNT {
            let layer = Layer::find(Layer::name(index)).unwrap();
            assert_eq!(layer.start, Layer::at(index).start);
            let mut previous = 0;
            for i in 0..layer.count {
                let row = layer.start + i * 8;
                let c = word(row);
                assert!(c >= previous && char::from_u32(c).is_some());
                previous = c;
                let entry = Entry(word(row + 4));
                assert!((1..=32).contains(&entry.len()));
                for k in 1..entry.len() {
                    assert!(char::from_u32(entry.target(k)).is_some())
                }
                entry.weights(|_| {});
            }
        }
    }
}
