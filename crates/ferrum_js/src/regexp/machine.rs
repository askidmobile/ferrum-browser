//! The backtracking stack is explicit. Group ends, alternatives and repeat
//! decisions are instructions in the same program as their suffix, so failure
//! after a capture can backtrack into the quantifier inside it.
use super::*;

#[derive(Clone, Debug)]
pub(super) struct Program {
    ops: Vec<Op>,
    slots: usize,
    captures: usize,
    backwards: bool,
}
#[derive(Clone, Debug)]
enum Op {
    Atom(Node, Mode),
    Words(Vec<Vec<char>>, Mode),
    // A greedy run of single-code-point atoms has a contiguous set of
    // possible endpoints and cannot change the capture registers.
    Scan {
        atom: Node,
        mode: Mode,
        min: usize,
        max: usize,
        fast: Option<(AsciiSet, usize)>,
    },
    Branch(usize),
    Jump(usize),
    Open(usize),
    Close(usize),
    Reset(usize),
    Repeat {
        slot: usize,
        min: usize,
        max: usize,
        lazy: bool,
        after: usize,
    },
    Begin {
        slot: usize,
        first: usize,
        last: usize,
    },
    End {
        slot: usize,
        min: usize,
        head: usize,
    },
    Assertion {
        inner: Program,
        positive: bool,
        first: usize,
        last: usize,
    },
}
impl Program {
    pub(super) const fn min_op_bytes() -> usize {
        4 * std::mem::size_of::<Op>() + 32
    }

    pub(super) fn estimated_bytes(&self) -> usize {
        let mut total = 0usize;
        let mut stack = vec![self];
        while let Some(prog) = stack.pop() {
            total = total.saturating_add(
                prog.ops
                    .capacity()
                    .saturating_mul(std::mem::size_of::<Op>())
                    .saturating_add(32),
            );
            for op in &prog.ops {
                match op {
                    Op::Assertion { inner, .. } => stack.push(inner),
                    Op::Words(words, _) => {
                        total = total.saturating_add(
                            words.capacity().saturating_mul(std::mem::size_of::<Vec<char>>()),
                        );
                        for w in words {
                            total = total.saturating_add(
                                w.capacity().saturating_mul(std::mem::size_of::<char>()),
                            );
                        }
                    }
                    _ => {}
                }
            }
        }
        total
    }

    pub(super) fn new(
        root: &Node,
        captures: usize,
        mode: Mode,
        backwards: bool,
        names: &[(String, usize)],
    ) -> Result<Self, String> {
        let mut p = Self {
            ops: Vec::new(),
            slots: captures,
            captures,
            backwards,
        };
        p.emit(root, mode, names)?;
        Ok(p)
    }
    fn emit(&mut self, node: &Node, mode: Mode, names: &[(String, usize)]) -> Result<(), String> {
        if ferrum_platform::stack_is_low() {
            return Err("RangeError: Regular expression is too deeply nested".into());
        }
        match node {
            Node::Seq(seq) => {
                if self.backwards {
                    for n in seq.iter().rev() {
                        self.emit(n, mode, names)?
                    }
                } else {
                    for n in seq {
                        self.emit(n, mode, names)?
                    }
                }
            }
            Node::Alt(branches) => {
                let mut exits = Vec::new();
                for (i, n) in branches.iter().enumerate() {
                    if i + 1 == branches.len() {
                        self.emit(n, mode, names)?;
                        break;
                    }
                    let at = self.ops.len();
                    self.ops.push(Op::Branch(0));
                    self.emit(n, mode, names)?;
                    exits.push(self.ops.len());
                    self.ops.push(Op::Jump(0));
                    self.ops[at] = Op::Branch(self.ops.len());
                }
                for pc in exits {
                    self.ops[pc] = Op::Jump(self.ops.len());
                }
            }
            Node::Group { index, inner } => {
                if let Some(i) = index {
                    self.ops.push(Op::Open(*i))
                }
                self.emit(inner, mode, names)?;
                if let Some(i) = index {
                    self.ops.push(Op::Close(*i))
                }
            }
            Node::Quant {
                inner,
                min,
                max,
                lazy,
                cap_start,
                cap_end,
            } => {
                if !lazy
                    && matches!(
                        &**inner,
                        Node::Literal(_) | Node::Dot | Node::CharClass { .. }
                    )
                {
                    let fast = if self.backwards {
                        None
                    } else {
                        ascii_scan_for_atom(inner, &mode)
                    };
                    self.ops.push(Op::Scan {
                        atom: (**inner).clone(),
                        mode,
                        min: *min,
                        max: max.unwrap_or(usize::MAX),
                        fast,
                    });
                    return Ok(());
                }
                let slot = self.slots;
                self.slots += 1;
                self.ops.push(Op::Reset(slot));
                let head = self.ops.len();
                self.ops.push(Op::Jump(0));
                self.ops.push(Op::Begin {
                    slot,
                    first: *cap_start,
                    last: *cap_end,
                });
                self.emit(inner, mode, names)?;
                self.ops.push(Op::End {
                    slot,
                    min: *min,
                    head,
                });
                self.ops[head] = Op::Repeat {
                    slot,
                    min: *min,
                    max: max.unwrap_or(usize::MAX),
                    lazy: *lazy,
                    after: self.ops.len(),
                };
            }
            Node::Modified { inner, mode } => self.emit(inner, *mode, names)?,
            Node::Words(strings) => {
                let mut sorted = strings.clone();
                if self.backwards {
                    for word in &mut sorted {
                        word.reverse()
                    }
                    sorted.sort_unstable();
                }
                self.ops.push(Op::Words(sorted, mode))
            }
            Node::Named(refname) => {
                let ids = names
                    .iter()
                    .filter(|(name, _)| name == refname)
                    .map(|x| x.1)
                    .collect::<Box<[_]>>();
                if ids.is_empty() {
                    return Err("SyntaxError: unknown capture group".into());
                }
                self.ops.push(Op::Atom(Node::BackRef(ids), mode))
            }
            Node::Lookahead {
                behind,
                inner,
                positive,
                cap_start,
                cap_end,
            } => self.ops.push(Op::Assertion {
                inner: Self::new(inner, self.captures, mode, *behind, names)?,
                positive: *positive,
                first: *cap_start,
                last: *cap_end,
            }),
            _ => self.ops.push(Op::Atom(node.clone(), mode)),
        }
        Ok(())
    }
}

type Reg = Option<(usize, usize)>;
type Match = Option<(usize, Vec<Reg>)>;
struct Branch {
    pc: usize,
    pos: usize,
    mark: usize,
    last: usize,
}
#[derive(Default)]
pub(super) struct State {
    pub(super) slots: Vec<Reg>,
    trail: Vec<(usize, Reg)>,
    choices: Vec<Branch>,
}
impl State {
    fn store(&mut self, slot: usize, v: Reg) {
        if self.slots[slot] != v {
            if !self.choices.is_empty() {
                self.trail.push((slot, self.slots[slot]))
            }
            self.slots[slot] = v;
        }
    }
    fn save(&mut self, pc: usize, pos: usize) {
        self.choices.push(Branch {
            pc,
            pos,
            mark: self.trail.len(),
            last: pos,
        });
    }
    fn retry(&mut self) -> Option<(usize, usize)> {
        let choice = self.choices.last_mut()?;
        let (pc, pos, mark) = (choice.pc, choice.pos, choice.mark);
        if pos == choice.last {
            self.choices.pop();
        } else {
            if pos > choice.last {
                choice.pos -= 1
            } else {
                choice.pos += 1
            }
        }
        while self.trail.len() > mark {
            let (i, old) = self.trail.pop().unwrap();
            self.slots[i] = old;
        }
        Some((pc, pos))
    }
}

const ASCII_SPACE_MASK: [u64; 2] = [
    (1u64 << 9) | (1u64 << 10) | (1u64 << 11) | (1u64 << 12) | (1u64 << 13) | (1u64 << 32),
    0,
];
const ASCII_WORD_MASK: [u64; 2] = [
    0x03FF_0000_0000_0000, // '0'..='9'
    0x07FF_FFFE_87FF_FFFE, // 'A'..='Z', '_', 'a'..='z'
];

/// Compact classifier for an ASCII byte set (0..128) with portable
/// block-scanning fast paths shared by `StartFilter` and greedy `Op::Scan`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum AsciiSet {
    Empty,
    Full,
    Byte(u8),
    NotByte(u8),
    ByteFold(u8),
    NotByteFold(u8),
    TwoBytes(u8, u8),
    NotTwoBytes(u8, u8),
    Range { lo: u8, len: u8 },
    NotRange { lo: u8, len: u8 },
    FoldRange { lo: u8, len: u8 },
    NotFoldRange { lo: u8, len: u8 },
    Space,
    NotSpace,
    Word,
    NotWord,
    Mask([u64; 2]),
}

#[inline(always)]
fn mask_has_ascii(mask: [u64; 2], c: u8) -> bool {
    let word = if c < 64 { mask[0] } else { mask[1] };
    (word & (1u64 << (c & 63))) != 0
}

#[inline(always)]
fn is_ascii_space_byte(b: u8) -> bool {
    (b == b' ') | (b.wrapping_sub(9) <= 4)
}

#[inline(always)]
fn is_ascii_word_byte(b: u8) -> bool {
    (b.wrapping_sub(b'0') <= 9) | ((b | 0x20).wrapping_sub(b'a') <= 25) | (b == b'_')
}

#[inline(always)]
fn find_mask16(bytes: &[u8], pred: impl Fn(u8) -> bool) -> Option<usize> {
    let (chunks, tail) = bytes.as_chunks::<16>();
    for (idx, chunk) in chunks.iter().enumerate() {
        let mut mask = 0u16;
        for (j, &b) in chunk.iter().enumerate() {
            mask |= u16::from(pred(b)) << j;
        }
        if mask != 0 {
            return Some(idx * 16 + mask.trailing_zeros() as usize);
        }
    }
    let base = chunks.len() * 16;
    for (j, &b) in tail.iter().enumerate() {
        if pred(b) {
            return Some(base + j);
        }
    }
    None
}

#[inline(never)]
fn find_word_ascii(bytes: &[u8]) -> Option<usize> {
    find_mask16(bytes, is_ascii_word_byte)
}

#[inline(never)]
fn find_not_word_ascii(bytes: &[u8]) -> Option<usize> {
    find_mask16(bytes, |b| !is_ascii_word_byte(b))
}

#[inline(never)]
fn find_mask_ascii(bytes: &[u8], mask: [u64; 2]) -> Option<usize> {
    let [m0, m1] = mask;
    let has = |c: u8| -> bool {
        let word = if c < 64 { m0 } else { m1 };
        (word & (1u64 << (c & 63))) != 0
    };
    let (chunks, tail) = bytes.as_chunks::<4>();
    for (idx, &[a, b, c, d]) in chunks.iter().enumerate() {
        if has(a) | has(b) | has(c) | has(d) {
            let base = idx * 4;
            if has(a) {
                return Some(base);
            }
            if has(b) {
                return Some(base + 1);
            }
            if has(c) {
                return Some(base + 2);
            }
            return Some(base + 3);
        }
    }
    let base = chunks.len() * 4;
    for (j, &b) in tail.iter().enumerate() {
        if has(b) {
            return Some(base + j);
        }
    }
    None
}

impl AsciiSet {
    fn classify_positive(mask: [u64; 2]) -> Option<Self> {
        let bits = (mask[0] as u128) | ((mask[1] as u128) << 64);
        let ones = bits.count_ones();
        if ones == 1 {
            return Some(Self::Byte(bits.trailing_zeros() as u8));
        }
        if ones == 2 {
            let a = bits.trailing_zeros() as u8;
            let b = (bits ^ (1u128 << a)).trailing_zeros() as u8;
            if a ^ b == 0x20 {
                return Some(Self::ByteFold(b));
            }
            return Some(Self::TwoBytes(a, b));
        }
        let lo = bits.trailing_zeros() as u8;
        let shifted = bits >> lo;
        if (shifted & shifted.wrapping_add(1)) == 0 {
            let len = shifted.trailing_ones() as u8 - 1;
            return Some(Self::Range { lo, len });
        }
        if mask[0] == 0 {
            let half = mask[1] as u32;
            if half == (mask[1] >> 32) as u32 && half != 0 {
                let k = half.trailing_zeros() as u8;
                let s = half >> k;
                if (s & s.wrapping_add(1)) == 0 {
                    let len = s.trailing_ones() as u8 - 1;
                    return Some(Self::FoldRange { lo: 96 + k, len });
                }
            }
        }
        if mask == ASCII_SPACE_MASK {
            return Some(Self::Space);
        }
        if mask == ASCII_WORD_MASK {
            return Some(Self::Word);
        }
        None
    }

    pub(super) fn from_mask(mask: [u64; 2]) -> Self {
        if mask == [0, 0] {
            return Self::Empty;
        }
        if mask == [u64::MAX; 2] {
            return Self::Full;
        }
        if let Some(pos) = Self::classify_positive(mask) {
            return pos;
        }
        let inv = [!mask[0], !mask[1]];
        if let Some(pos) = Self::classify_positive(inv) {
            return match pos {
                Self::Byte(b) => Self::NotByte(b),
                Self::ByteFold(b) => Self::NotByteFold(b),
                Self::TwoBytes(a, b) => Self::NotTwoBytes(a, b),
                Self::Range { lo, len } => Self::NotRange { lo, len },
                Self::FoldRange { lo, len } => Self::NotFoldRange { lo, len },
                Self::Space => Self::NotSpace,
                Self::Word => Self::NotWord,
                _ => unreachable!(),
            };
        }
        Self::Mask(mask)
    }

    pub(super) fn to_mask(self) -> [u64; 2] {
        let range_bits = |lo: u8, len: u8| -> u128 {
            let count = (len as u32) + 1;
            let ones = if count == 128 {
                u128::MAX
            } else {
                (1u128 << count) - 1
            };
            ones << (lo as u32)
        };
        let split = |bits: u128| -> [u64; 2] { [bits as u64, (bits >> 64) as u64] };
        let invert = |m: [u64; 2]| -> [u64; 2] { [!m[0], !m[1]] };
        let fold_range = |lo: u8, len: u8| -> [u64; 2] {
            let k = (lo - 96) as u32;
            let count = (len as u32) + 1;
            let half = if count == 32 {
                u32::MAX
            } else {
                ((1u32 << count) - 1) << k
            };
            [0, (half as u64) | ((half as u64) << 32)]
        };
        match self {
            Self::Empty => [0, 0],
            Self::Full => [u64::MAX; 2],
            Self::Byte(b) => split(1u128 << b),
            Self::NotByte(b) => invert(split(1u128 << b)),
            Self::ByteFold(b) => split((1u128 << b) | (1u128 << (b ^ 0x20))),
            Self::NotByteFold(b) => invert(split((1u128 << b) | (1u128 << (b ^ 0x20)))),
            Self::TwoBytes(a, b) => split((1u128 << a) | (1u128 << b)),
            Self::NotTwoBytes(a, b) => invert(split((1u128 << a) | (1u128 << b))),
            Self::Range { lo, len } => split(range_bits(lo, len)),
            Self::NotRange { lo, len } => invert(split(range_bits(lo, len))),
            Self::FoldRange { lo, len } => fold_range(lo, len),
            Self::NotFoldRange { lo, len } => invert(fold_range(lo, len)),
            Self::Space => ASCII_SPACE_MASK,
            Self::NotSpace => invert(ASCII_SPACE_MASK),
            Self::Word => ASCII_WORD_MASK,
            Self::NotWord => invert(ASCII_WORD_MASK),
            Self::Mask(m) => m,
        }
    }

    #[inline(always)]
    pub(super) fn contains(self, c: u8) -> bool {
        match self {
            Self::Empty => false,
            Self::Full => true,
            Self::Byte(b) => c == b,
            Self::NotByte(b) => c != b,
            Self::ByteFold(b) => (c | 0x20) == b,
            Self::NotByteFold(b) => (c | 0x20) != b,
            Self::TwoBytes(a, b) => c == a || c == b,
            Self::NotTwoBytes(a, b) => c != a && c != b,
            Self::Range { lo, len } => c.wrapping_sub(lo) <= len,
            Self::NotRange { lo, len } => c.wrapping_sub(lo) > len,
            Self::FoldRange { lo, len } => (c | 0x20).wrapping_sub(lo) <= len,
            Self::NotFoldRange { lo, len } => (c | 0x20).wrapping_sub(lo) > len,
            Self::Space => is_ascii_space_byte(c),
            Self::NotSpace => !is_ascii_space_byte(c),
            Self::Word => is_ascii_word_byte(c),
            Self::NotWord => !is_ascii_word_byte(c),
            Self::Mask(m) => mask_has_ascii(m, c),
        }
    }

    #[inline]
    pub(super) fn find_first(self, bytes: &[u8]) -> Option<usize> {
        match self {
            Self::Empty => None,
            Self::Full => (!bytes.is_empty()).then_some(0),
            Self::Byte(needle) => find_mask16(bytes, |b| b == needle),
            Self::NotByte(needle) => find_mask16(bytes, |b| b != needle),
            Self::ByteFold(lower) => find_mask16(bytes, |b| (b | 0x20) == lower),
            Self::NotByteFold(lower) => find_mask16(bytes, |b| (b | 0x20) != lower),
            Self::TwoBytes(a, c) => find_mask16(bytes, |b| (b == a) | (b == c)),
            Self::NotTwoBytes(a, c) => find_mask16(bytes, |b| (b != a) & (b != c)),
            Self::Range { lo, len } => find_mask16(bytes, |b| b.wrapping_sub(lo) <= len),
            Self::NotRange { lo, len } => find_mask16(bytes, |b| b.wrapping_sub(lo) > len),
            Self::FoldRange { lo, len } => {
                find_mask16(bytes, |b| (b | 0x20).wrapping_sub(lo) <= len)
            }
            Self::NotFoldRange { lo, len } => {
                find_mask16(bytes, |b| (b | 0x20).wrapping_sub(lo) > len)
            }
            Self::Space => find_mask16(bytes, is_ascii_space_byte),
            Self::NotSpace => find_mask16(bytes, |b| !is_ascii_space_byte(b)),
            Self::Word => find_word_ascii(bytes),
            Self::NotWord => find_not_word_ascii(bytes),
            Self::Mask(mask) => find_mask_ascii(bytes, mask),
        }
    }
}

fn ascii_class_mask(negated: bool, items: &[ClassItem], mode: &Mode) -> Option<[u64; 2]> {
    if items.len() > 32
        || items.iter().any(|item| {
            matches!(
                item,
                ClassItem::Expression(_) | ClassItem::Property(..) | ClassItem::Singles(_)
            )
        })
    {
        return None;
    }
    let mut mask = [0u64; 2];
    for ch in 0..128u8 {
        if items
            .iter()
            .any(|it| class_item_matches(it, ch as u32, mode))
            != negated
        {
            mask[(ch >> 6) as usize] |= 1u64 << (ch & 63);
        }
    }
    Some(mask)
}

fn ascii_scan_for_atom(atom: &Node, mode: &Mode) -> Option<(AsciiSet, usize)> {
    match atom {
        Node::Dot => {
            let stop = if mode.dot_all {
                AsciiSet::Empty
            } else {
                AsciiSet::TwoBytes(b'\n', b'\r')
            };
            Some((stop, 1))
        }
        Node::Literal(c) => {
            if *c < 128 {
                let ch = *c as u8;
                let stop = if mode.ignore_case && ch.is_ascii_alphabetic() {
                    AsciiSet::NotByteFold(ch | 0x20)
                } else {
                    AsciiSet::NotByte(ch)
                };
                Some((stop, 1))
            } else if !mode.ignore_case {
                Some((AsciiSet::Full, 1))
            } else {
                // Non-ASCII literal under /i (e.g. U+017F or U+212A under /iu)
                // can case-fold to ASCII; preserve the scalar path.
                None
            }
        }
        Node::CharClass { negated, items } => {
            let match_mask = ascii_class_mask(*negated, items, mode)?;
            let stop_mask = [!match_mask[0], !match_mask[1]];
            Some((AsciiSet::from_mask(stop_mask), 1 + items.len()))
        }
        _ => None,
    }
}

/// A necessary first character for the whole program, including alternatives.
/// Only inspect paths that reach a consuming atom without running assertions,
/// reading registers or taking a possibly empty repeat. Non-ASCII input is
/// always left to the full matcher.
#[derive(Clone, Debug)]
pub(super) enum StartFilter {
    Beginning,
    Ascii { set: AsciiSet, miss_cost: usize },
}

impl Program {
    pub(super) fn start_filter(&self) -> Option<StartFilter> {
        if matches!(self.ops.first(), Some(Op::Atom(Node::AnchorStart, m)) if !m.multiline) {
            return Some(StartFilter::Beginning);
        }
        let mut mask = [0u64; 2];
        let include = |mask: &mut [u64; 2], ch: u8| mask[(ch >> 6) as usize] |= 1 << (ch & 63);
        let mut pc = 0;
        let mut branches = Vec::new();
        let mut work = 0;
        loop {
            // Bound the work of compiling a filter even on a very large
            // disjunction. Count the exact interpreter cost of each miss.
            if work >= 64 {
                return None;
            }
            let op = self.ops.get(pc)?;
            pc += 1;
            work += 1;
            let (atom, mode, precomputed) = match op {
                Op::Open(_) => continue,
                Op::Branch(other) => {
                    branches.push(*other);
                    continue;
                }
                Op::Atom(atom, mode) => (atom, mode, None),
                Op::Scan {
                    atom,
                    mode,
                    min,
                    max,
                    fast,
                } if *min > 0 && *max > 0 => {
                    work += 1;
                    (atom, mode, *fast)
                }
                _ => return None,
            };
            match atom {
                Node::Literal(c) if *c < 128 => {
                    let c = *c as u8;
                    include(&mut mask, c);
                    if mode.ignore_case {
                        include(&mut mask, c.to_ascii_uppercase());
                        include(&mut mask, c.to_ascii_lowercase());
                    }
                }
                Node::CharClass { negated, items }
                    if items.len() <= 32
                        && !items.iter().any(|item| {
                            matches!(item, ClassItem::Expression(_) | ClassItem::Property(..))
                        }) =>
                {
                    work += items.len();
                    if let Some((stop, _)) = precomputed {
                        let stop_mask = stop.to_mask();
                        mask[0] |= !stop_mask[0];
                        mask[1] |= !stop_mask[1];
                    } else {
                        for ch in 0..128u8 {
                            if items
                                .iter()
                                .any(|it| class_item_matches(it, ch as u32, mode))
                                != *negated
                            {
                                include(&mut mask, ch);
                            }
                        }
                    }
                }
                _ => return None,
            }
            let Some(next) = branches.pop() else { break };
            pc = next;
        }
        (mask != [u64::MAX; 2]).then(|| StartFilter::Ascii {
            set: AsciiSet::from_mask(mask),
            miss_cost: self.slots + work,
        })
    }
}

pub(super) struct Matcher<'a> {
    text: &'a Input<'a>,
    remaining: usize,
}
impl<'a> Matcher<'a> {
    pub(super) fn new(text: &'a Input<'a>) -> Self {
        Self {
            text,
            remaining: (text.len() * 96).clamp(500_000, 16_000_000),
        }
    }
}
impl Matcher<'_> {
    fn tick(&mut self, n: usize) -> Result<(), ()> {
        self.remaining = self.remaining.checked_sub(n).ok_or(())?;
        Ok(())
    }
    fn atom(
        &mut self,
        node: &Node,
        pos: usize,
        slots: &[Reg],
        re: &Mode,
        backwards: bool,
    ) -> Result<Option<usize>, ()> {
        let n = self.text.len();
        let next = (pos < n).then(|| self.text.at(pos));
        let current = if backwards {
            pos.checked_sub(1).map(|p| self.text.at(p))
        } else {
            next
        };
        let mut end = pos;
        let ok = match node {
            Node::AnchorStart => {
                pos == 0 || re.multiline && is_line_terminator(self.text.at(pos - 1))
            }
            Node::AnchorEnd => pos == n || re.multiline && next.is_some_and(is_line_terminator),
            Node::WordBoundary { negated } => {
                let l = pos > 0 && is_word_char(self.text.at(pos - 1), re);
                (l != next.is_some_and(|c| is_word_char(c, re))) != *negated
            }
            Node::Dot => {
                end = if backwards {
                    end.saturating_sub(1)
                } else {
                    end + 1
                };
                current.is_some_and(|c| re.dot_all || !is_line_terminator(c))
            }
            Node::Literal(c) => {
                end = if backwards {
                    end.saturating_sub(1)
                } else {
                    end + 1
                };
                current.is_some_and(|ch| chars_eq(ch, *c, re))
            }
            Node::CharClass { negated, items } => {
                self.tick(items.len())?;
                if let [ClassItem::Expression(set)] = items.as_slice() {
                    self.tick(set.cost())?
                }
                end = if backwards {
                    end.saturating_sub(1)
                } else {
                    end + 1
                };
                current.is_some_and(|ch| {
                    items.iter().any(|it| class_item_matches(it, ch, re)) != *negated
                })
            }
            Node::BackRef(indices) => {
                self.tick(indices.len())?;
                let Some((a, b)) = indices
                    .iter()
                    .find_map(|&i| slots.get(i).copied().flatten())
                else {
                    return Ok(Some(pos));
                };
                let count = b - a;
                self.tick(count)?;
                let base = if backwards {
                    if count > pos {
                        return Ok(None);
                    }
                    end -= count;
                    end
                } else {
                    end += count;
                    pos
                };
                end <= n
                    && match self.text {
                        Input::Ascii(bytes) => {
                            let lhs = &bytes[base..base + count];
                            let rhs = &bytes[a..b];
                            if re.ignore_case {
                                lhs.eq_ignore_ascii_case(rhs)
                            } else {
                                lhs == rhs
                            }
                        }
                        Input::Mapped(chars, ..) => {
                            let lhs = &chars[base..base + count];
                            let rhs = &chars[a..b];
                            if re.ignore_case {
                                lhs.iter()
                                    .zip(rhs)
                                    .all(|(&(_, x, _), &(_, y, _))| chars_eq(x, y, re))
                            } else {
                                lhs.iter().zip(rhs).all(|(&(_, x, _), &(_, y, _))| x == y)
                            }
                        }
                    }
            }
            _ => unreachable!(),
        };
        Ok(ok.then_some(end))
    }
    pub(super) fn find(
        &mut self,
        prog: &Program,
        filter: Option<&StartFilter>,
        mut pos: usize,
        sticky: bool,
        state: &mut State,
    ) -> Result<Option<(usize, usize)>, ()> {
        let n = self.text.len();
        while pos <= n {
            if !sticky {
                match filter {
                    Some(StartFilter::Beginning) if pos != 0 => return Ok(None),
                    Some(&StartFilter::Ascii { set, miss_cost }) => {
                        let rem = n - pos;
                        let limit = if rem.saturating_mul(miss_cost) <= self.remaining {
                            n
                        } else {
                            n.min(pos + self.remaining / miss_cost + 1)
                        };
                        let skipped = match self.text {
                            Input::Ascii(bytes) => set.find_first(&bytes[pos..limit]),
                            Input::Mapped(chars, ..) => chars[pos..limit]
                                .iter()
                                .position(|&(_, c, _)| c >= 128 || set.contains(c as u8)),
                        }
                        .unwrap_or(limit - pos);
                        self.tick(skipped * miss_cost)?;
                        pos += skipped;
                        if pos == n {
                            return Ok(None);
                        }
                    }
                    _ => {}
                }
            }
            if let Some(end) = self.run_into(prog, pos, &[], 0, state)? {
                return Ok(Some((pos, end)));
            }
            if sticky {
                break;
            }
            pos += 1;
        }
        Ok(None)
    }

    fn run(
        &mut self,
        prog: &Program,
        start: usize,
        initial: &[Reg],
        depth: usize,
    ) -> Result<Match, ()> {
        // Lookarounds need private registers while the outer run is live.
        let mut state = State::default();
        let end = self.run_into(prog, start, initial, depth, &mut state)?;
        Ok(end.map(|end| (end, state.slots)))
    }

    fn run_into(
        &mut self,
        prog: &Program,
        start: usize,
        initial: &[Reg],
        depth: usize,
        state: &mut State,
    ) -> Result<Option<usize>, ()> {
        if depth > 48 || ferrum_platform::stack_is_low() {
            return Err(());
        }
        self.tick(prog.slots)?;
        // Reuse backing storage across start positions. Failed branches and
        // the captures of an earlier global match must never remain visible.
        state.slots.clear();
        state.slots.resize(prog.slots, None);
        state.trail.clear();
        state.choices.clear();
        state.slots[..initial.len()].copy_from_slice(initial);
        let (mut pc, mut pos) = (0, start);
        while let Some(op) = prog.ops.get(pc) {
            self.tick(1)?;
            if state.choices.len() > 262_144 || state.trail.len() > 1_048_576 {
                return Err(());
            }
            pc += 1;
            let mut failed = false;
            match *op {
                Op::Words(ref strings, ref mode) => {
                    // All sequences with the same prefix are adjacent.
                    // A narrower prefix search finds longer alternatives
                    // first without a linear scan of the emoji database.
                    let mut candidates = &strings[..];
                    let mut best = None;
                    let mut depth = 0usize;
                    while !candidates.is_empty() {
                        self.tick(1)?;
                        let idx = if prog.backwards {
                            let Some(index) = pos.checked_sub(depth + 1) else {
                                break;
                            };
                            index
                        } else {
                            if pos + depth >= self.text.len() {
                                break;
                            }
                            pos + depth
                        };
                        let Some(ch) = char::from_u32(self.text.at(idx)) else {
                            break;
                        };
                        let c = sets::canonical(ch, mode);
                        let start =
                            candidates.partition_point(|s| s.get(depth).is_none_or(|ch| *ch < c));
                        candidates = &candidates[start..];
                        let n = candidates.partition_point(|s| s[depth] == c);
                        if n == 0 {
                            break;
                        }
                        candidates = &candidates[..n];
                        depth += 1;
                        if candidates[0].len() == depth {
                            let end = if prog.backwards {
                                pos - depth
                            } else {
                                pos + depth
                            };
                            if let Some(old) = best.replace(end) {
                                state.save(pc, old)
                            }
                            candidates = &candidates[1..];
                        }
                    }
                    if let Some(next) = best {
                        pos = next
                    } else {
                        failed = true
                    }
                }
                Op::Atom(ref node, ref mode) => {
                    match self.atom(node, pos, &state.slots, mode, prog.backwards)? {
                        Some(next) => pos = next,
                        None => failed = true,
                    }
                }
                Op::Scan {
                    ref atom,
                    ref mode,
                    min,
                    max,
                    fast,
                } => {
                    let start = pos;
                    if let (Some((stop, step_cost)), Input::Ascii(bytes)) = (fast, self.text) {
                        debug_assert!(!prog.backwards);
                        let avail = bytes.len() - pos;
                        let want = max.min(avail);
                        let affordable = match step_cost {
                            1 => self.remaining,
                            2 => self.remaining >> 1,
                            _ if want.saturating_add(1).saturating_mul(step_cost)
                                <= self.remaining =>
                            {
                                want + 1
                            }
                            _ => self.remaining / step_cost,
                        };
                        let scan_len = want.min(affordable);
                        let matched = stop
                            .find_first(&bytes[pos..pos + scan_len])
                            .unwrap_or(scan_len);
                        if matched < scan_len {
                            self.remaining -= (matched + 1) * step_cost;
                            pos += matched;
                        } else if scan_len == max {
                            self.remaining -= scan_len * step_cost;
                            pos += scan_len;
                        } else if scan_len == avail && avail < affordable {
                            self.remaining -= (avail + 1) * step_cost;
                            pos += avail;
                        } else {
                            self.remaining -= scan_len * step_cost;
                            pos += scan_len;
                            while pos - start < max {
                                self.tick(1)?;
                                let Some(next) =
                                    self.atom(atom, pos, &state.slots, mode, false)?
                                else {
                                    break;
                                };
                                pos = next;
                            }
                        }
                    } else {
                        while pos.abs_diff(start) < max {
                            self.tick(1)?;
                            let Some(next) =
                                self.atom(atom, pos, &state.slots, mode, prog.backwards)?
                            else {
                                break;
                            };
                            pos = next;
                        }
                    }
                    let n = pos.abs_diff(start);
                    if n < min {
                        failed = true
                    } else if n > min && pc < prog.ops.len() {
                        state.choices.push(Branch {
                            pc,
                            pos: if prog.backwards { pos + 1 } else { pos - 1 },
                            last: if prog.backwards {
                                start - min
                            } else {
                                start + min
                            },
                            mark: state.trail.len(),
                        });
                    }
                }
                Op::Jump(to) => pc = to,
                Op::Branch(to) => state.save(to, pos),
                Op::Open(slot) => state.store(slot, Some((pos, pos))),
                Op::Close(slot) => {
                    let begin = state.slots[slot].map_or(pos, |s| s.0);
                    state.store(slot, Some((begin.min(pos), begin.max(pos))));
                }
                Op::Reset(slot) => state.store(slot, None),
                Op::Repeat {
                    slot,
                    min,
                    max,
                    lazy,
                    after,
                } => {
                    let count = state.slots[slot].map_or(0, |s| s.0);
                    if count >= max {
                        pc = after
                    } else if count >= min {
                        if lazy {
                            state.save(pc, pos);
                            pc = after
                        } else {
                            state.save(after, pos)
                        }
                    }
                }
                Op::Begin { slot, first, last } => {
                    self.tick(last - first)?;
                    let count = state.slots[slot].map_or(0, |s| s.0);
                    state.store(slot, Some((count + 1, pos)));
                    for idx in first..last {
                        state.store(idx, None)
                    }
                }
                Op::End { slot, min, head } => {
                    let (count, at) = state.slots[slot].unwrap();
                    if count > min && pos == at {
                        failed = true
                    } else {
                        pc = head
                    }
                }
                Op::Assertion {
                    ref inner,
                    positive,
                    first,
                    last,
                } => {
                    let n = prog.captures;
                    let result = self.run(inner, pos, &state.slots[..n], depth + 1)?;
                    if result.is_some() != positive {
                        failed = true
                    } else {
                        for i in first..last {
                            state.store(i, result.as_ref().and_then(|(_, regs)| regs[i]));
                        }
                    }
                }
            }
            if failed {
                let Some(retry) = state.retry() else {
                    return Ok(None);
                };
                (pc, pos) = retry;
            }
        }
        Ok(Some(pos))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::hint::black_box;
    use std::time::Instant;

    /// Reference pre-A8/A9/A10 matcher implementation kept in tests to prove
    /// exact equivalence of results, captures, budget exhaustion, and remaining
    /// budget against the optimized paths.
    #[derive(Clone, Debug)]
    enum RefStartFilter {
        Beginning,
        Ascii { mask: [u64; 2], miss_cost: usize },
    }

    impl StartFilter {
        fn to_reference(&self) -> RefStartFilter {
            match *self {
                Self::Beginning => RefStartFilter::Beginning,
                Self::Ascii { set, miss_cost } => RefStartFilter::Ascii {
                    mask: set.to_mask(),
                    miss_cost,
                },
            }
        }
    }

    impl Matcher<'_> {
        fn atom_reference(
            &mut self,
            node: &Node,
            pos: usize,
            slots: &[Reg],
            re: &Mode,
            backwards: bool,
        ) -> Result<Option<usize>, ()> {
            let n = self.text.len();
            let next = (pos < n).then(|| self.text.at(pos));
            let current = if backwards {
                pos.checked_sub(1).map(|p| self.text.at(p))
            } else {
                next
            };
            let mut end = pos;
            let ok = match node {
                Node::AnchorStart => {
                    pos == 0 || re.multiline && is_line_terminator(self.text.at(pos - 1))
                }
                Node::AnchorEnd => {
                    pos == n || re.multiline && next.is_some_and(is_line_terminator)
                }
                Node::WordBoundary { negated } => {
                    let l = pos > 0 && is_word_char(self.text.at(pos - 1), re);
                    (l != next.is_some_and(|c| is_word_char(c, re))) != *negated
                }
                Node::Dot => {
                    end = if backwards {
                        end.saturating_sub(1)
                    } else {
                        end + 1
                    };
                    current.is_some_and(|c| re.dot_all || !is_line_terminator(c))
                }
                Node::Literal(c) => {
                    end = if backwards {
                        end.saturating_sub(1)
                    } else {
                        end + 1
                    };
                    current.is_some_and(|ch| chars_eq(ch, *c, re))
                }
                Node::CharClass { negated, items } => {
                    self.tick(items.len())?;
                    if let [ClassItem::Expression(set)] = items.as_slice() {
                        self.tick(set.cost())?
                    }
                    end = if backwards {
                        end.saturating_sub(1)
                    } else {
                        end + 1
                    };
                    current.is_some_and(|ch| {
                        items.iter().any(|it| class_item_matches(it, ch, re)) != *negated
                    })
                }
                Node::BackRef(indices) => {
                    self.tick(indices.len())?;
                    let Some((a, b)) = indices
                        .iter()
                        .find_map(|&i| slots.get(i).copied().flatten())
                    else {
                        return Ok(Some(pos));
                    };
                    let count = b - a;
                    self.tick(count)?;
                    let base = if backwards {
                        if count > pos {
                            return Ok(None);
                        }
                        end -= count;
                        end
                    } else {
                        end += count;
                        pos
                    };
                    end <= n
                        && (0..count)
                            .all(|j| chars_eq(self.text.at(base + j), self.text.at(a + j), re))
                }
                _ => unreachable!(),
            };
            Ok(ok.then_some(end))
        }

        fn find_reference(
            &mut self,
            prog: &Program,
            filter: Option<&RefStartFilter>,
            mut pos: usize,
            sticky: bool,
            state: &mut State,
        ) -> Result<Option<(usize, usize)>, ()> {
            let n = self.text.len();
            while pos <= n {
                if !sticky {
                    match filter {
                        Some(RefStartFilter::Beginning) if pos != 0 => return Ok(None),
                        Some(&RefStartFilter::Ascii { mask, miss_cost }) => {
                            let limit = n.min(pos + self.remaining / miss_cost + 1);
                            let allowed = |c: u8| mask[(c >> 6) as usize] & (1 << (c & 63)) != 0;
                            let skipped = match self.text {
                                Input::Ascii(bytes) => {
                                    bytes[pos..limit].iter().position(|&c| allowed(c))
                                }
                                Input::Mapped(chars, ..) => chars[pos..limit]
                                    .iter()
                                    .position(|&(_, c, _)| c >= 128 || allowed(c as u8)),
                            }
                            .unwrap_or(limit - pos);
                            self.tick(skipped * miss_cost)?;
                            pos += skipped;
                            if pos == n {
                                return Ok(None);
                            }
                        }
                        _ => {}
                    }
                }
                if let Some(end) = self.run_into_reference(prog, pos, &[], 0, state)? {
                    return Ok(Some((pos, end)));
                }
                if sticky {
                    break;
                }
                pos += 1;
            }
            Ok(None)
        }

        fn run_reference(
            &mut self,
            prog: &Program,
            start: usize,
            initial: &[Reg],
            depth: usize,
        ) -> Result<Match, ()> {
            let mut state = State::default();
            let end = self.run_into_reference(prog, start, initial, depth, &mut state)?;
            Ok(end.map(|end| (end, state.slots)))
        }

        fn run_into_reference(
            &mut self,
            prog: &Program,
            start: usize,
            initial: &[Reg],
            depth: usize,
            state: &mut State,
        ) -> Result<Option<usize>, ()> {
            if depth > 48 || ferrum_platform::stack_is_low() {
                return Err(());
            }
            self.tick(prog.slots)?;
            state.slots.clear();
            state.slots.resize(prog.slots, None);
            state.trail.clear();
            state.choices.clear();
            state.slots[..initial.len()].copy_from_slice(initial);
            let (mut pc, mut pos) = (0, start);
            while let Some(op) = prog.ops.get(pc) {
                self.tick(1)?;
                if state.choices.len() > 262_144 || state.trail.len() > 1_048_576 {
                    return Err(());
                }
                pc += 1;
                let mut failed = false;
                match *op {
                    Op::Words(ref strings, ref mode) => {
                        let mut candidates = &strings[..];
                        let mut best = None;
                        let mut depth = 0usize;
                        while !candidates.is_empty() {
                            self.tick(1)?;
                            let idx = if prog.backwards {
                                let Some(index) = pos.checked_sub(depth + 1) else {
                                    break;
                                };
                                index
                            } else {
                                if pos + depth >= self.text.len() {
                                    break;
                                }
                                pos + depth
                            };
                            let Some(ch) = char::from_u32(self.text.at(idx)) else {
                                break;
                            };
                            let c = sets::canonical(ch, mode);
                            let start = candidates
                                .partition_point(|s| s.get(depth).is_none_or(|ch| *ch < c));
                            candidates = &candidates[start..];
                            let n = candidates.partition_point(|s| s[depth] == c);
                            if n == 0 {
                                break;
                            }
                            candidates = &candidates[..n];
                            depth += 1;
                            if candidates[0].len() == depth {
                                let end = if prog.backwards {
                                    pos - depth
                                } else {
                                    pos + depth
                                };
                                if let Some(old) = best.replace(end) {
                                    state.save(pc, old)
                                }
                                candidates = &candidates[1..];
                            }
                        }
                        if let Some(next) = best {
                            pos = next
                        } else {
                            failed = true
                        }
                    }
                    Op::Atom(ref node, ref mode) => {
                        match self.atom_reference(node, pos, &state.slots, mode, prog.backwards)? {
                            Some(next) => pos = next,
                            None => failed = true,
                        }
                    }
                    Op::Scan {
                        ref atom,
                        ref mode,
                        min,
                        max,
                        ..
                    } => {
                        let start = pos;
                        while pos.abs_diff(start) < max {
                            self.tick(1)?;
                            let Some(next) =
                                self.atom_reference(atom, pos, &state.slots, mode, prog.backwards)?
                            else {
                                break;
                            };
                            pos = next;
                        }
                        let n = pos.abs_diff(start);
                        if n < min {
                            failed = true
                        } else if n > min && pc < prog.ops.len() {
                            state.choices.push(Branch {
                                pc,
                                pos: if prog.backwards { pos + 1 } else { pos - 1 },
                                last: if prog.backwards {
                                    start - min
                                } else {
                                    start + min
                                },
                                mark: state.trail.len(),
                            });
                        }
                    }
                    Op::Jump(to) => pc = to,
                    Op::Branch(to) => state.save(to, pos),
                    Op::Open(slot) => state.store(slot, Some((pos, pos))),
                    Op::Close(slot) => {
                        let begin = state.slots[slot].map_or(pos, |s| s.0);
                        state.store(slot, Some((begin.min(pos), begin.max(pos))));
                    }
                    Op::Reset(slot) => state.store(slot, None),
                    Op::Repeat {
                        slot,
                        min,
                        max,
                        lazy,
                        after,
                    } => {
                        let count = state.slots[slot].map_or(0, |s| s.0);
                        if count >= max {
                            pc = after
                        } else if count >= min {
                            if lazy {
                                state.save(pc, pos);
                                pc = after
                            } else {
                                state.save(after, pos)
                            }
                        }
                    }
                    Op::Begin { slot, first, last } => {
                        self.tick(last - first)?;
                        let count = state.slots[slot].map_or(0, |s| s.0);
                        state.store(slot, Some((count + 1, pos)));
                        for idx in first..last {
                            state.store(idx, None)
                        }
                    }
                    Op::End { slot, min, head } => {
                        let (count, at) = state.slots[slot].unwrap();
                        if count > min && pos == at {
                            failed = true
                        } else {
                            pc = head
                        }
                    }
                    Op::Assertion {
                        ref inner,
                        positive,
                        first,
                        last,
                    } => {
                        let n = prog.captures;
                        let result = self.run_reference(inner, pos, &state.slots[..n], depth + 1)?;
                        if result.is_some() != positive {
                            failed = true
                        } else {
                            for i in first..last {
                                state.store(i, result.as_ref().and_then(|(_, regs)| regs[i]));
                            }
                        }
                    }
                }
                if failed {
                    let Some(retry) = state.retry() else {
                        return Ok(None);
                    };
                    (pc, pos) = retry;
                }
            }
            Ok(Some(pos))
        }
    }

    fn assert_new_matches_reference(
        re: &CompiledRegex,
        text: &Input<'_>,
        pos: usize,
        sticky: bool,
        budget: usize,
        use_filter: bool,
        label: &str,
    ) {
        let ref_filter = use_filter
            .then(|| re.start_filter.as_ref().map(StartFilter::to_reference))
            .flatten();
        let new_filter = use_filter.then_some(re.start_filter.as_ref()).flatten();

        let mut ref_state = State::default();
        let mut ref_matcher = Matcher {
            text,
            remaining: budget,
        };
        let expected =
            ref_matcher.find_reference(&re.program, ref_filter.as_ref(), pos, sticky, &mut ref_state);

        let mut new_state = State::default();
        let mut new_matcher = Matcher {
            text,
            remaining: budget,
        };
        let actual = new_matcher.find(&re.program, new_filter, pos, sticky, &mut new_state);

        assert_eq!(
            actual, expected,
            "{label}: result mismatch (pos={pos} sticky={sticky} budget={budget} filter={use_filter})"
        );
        assert_eq!(
            new_matcher.remaining, ref_matcher.remaining,
            "{label}: remaining budget mismatch (pos={pos} sticky={sticky} budget={budget} filter={use_filter} result={actual:?})"
        );
        if matches!(actual, Ok(Some(_))) {
            assert_eq!(
                new_state.slots[..re.program.captures],
                ref_state.slots[..re.program.captures],
                "{label}: captures mismatch (pos={pos} sticky={sticky} budget={budget} filter={use_filter})"
            );
        }
    }

    fn mask_from_bytes(bytes: &[u8]) -> [u64; 2] {
        let mut m = [0u64; 2];
        for &b in bytes {
            assert!(b < 128);
            m[(b >> 6) as usize] |= 1u64 << (b & 63);
        }
        m
    }

    #[test]
    fn ascii_set_classifier_matches_raw_mask_across_all_variants_and_boundaries() {
        let inv = |m: [u64; 2]| [!m[0], !m[1]];
        let single_a = mask_from_bytes(b"a");
        let fold_a = mask_from_bytes(b"aA");
        let two_ab = mask_from_bytes(b"\r\n");
        let range_digits = mask_from_bytes(b"0123456789");
        let fold_hex = mask_from_bytes(b"abcdefABCDEF");
        let fold_alpha = mask_from_bytes(b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ");
        let custom_mask = mask_from_bytes(b"0123456789abcdefABCDEF");
        let boundary_range = mask_from_bytes(&(60..=68).collect::<Vec<_>>());
        let high_range = mask_from_bytes(&(64..=127).collect::<Vec<_>>());
        let low_range = mask_from_bytes(&(0..=63).collect::<Vec<_>>());

        let expected_cases: &[([u64; 2], AsciiSet)] = &[
            ([0, 0], AsciiSet::Empty),
            ([u64::MAX; 2], AsciiSet::Full),
            (single_a, AsciiSet::Byte(b'a')),
            (inv(single_a), AsciiSet::NotByte(b'a')),
            (fold_a, AsciiSet::ByteFold(b'a')),
            (inv(fold_a), AsciiSet::NotByteFold(b'a')),
            (two_ab, AsciiSet::TwoBytes(b'\n', b'\r')),
            (inv(two_ab), AsciiSet::NotTwoBytes(b'\n', b'\r')),
            (range_digits, AsciiSet::Range { lo: b'0', len: 9 }),
            (inv(range_digits), AsciiSet::NotRange { lo: b'0', len: 9 }),
            (fold_hex, AsciiSet::FoldRange { lo: b'a', len: 5 }),
            (inv(fold_hex), AsciiSet::NotFoldRange { lo: b'a', len: 5 }),
            (fold_alpha, AsciiSet::FoldRange { lo: b'a', len: 25 }),
            (inv(fold_alpha), AsciiSet::NotFoldRange { lo: b'a', len: 25 }),
            (ASCII_SPACE_MASK, AsciiSet::Space),
            (inv(ASCII_SPACE_MASK), AsciiSet::NotSpace),
            (ASCII_WORD_MASK, AsciiSet::Word),
            (inv(ASCII_WORD_MASK), AsciiSet::NotWord),
            (custom_mask, AsciiSet::Mask(custom_mask)),
            (inv(custom_mask), AsciiSet::Mask(inv(custom_mask))),
            (boundary_range, AsciiSet::Range { lo: 60, len: 8 }),
            (high_range, AsciiSet::Range { lo: 64, len: 63 }),
            (low_range, AsciiSet::Range { lo: 0, len: 63 }),
        ];

        for &(mask, expected_variant) in expected_cases {
            let set = AsciiSet::from_mask(mask);
            assert_eq!(set, expected_variant, "mask={mask:016x?}");
            assert_eq!(set.to_mask(), mask, "to_mask mismatch for {set:?}");
            for ch in 0..128u8 {
                assert_eq!(
                    set.contains(ch),
                    mask_has_ascii(mask, ch),
                    "contains({ch}) mismatch for {set:?}"
                );
            }

            // Pick a matching byte and a non-matching byte (when available) to
            // sweep lengths 0..=96, match positions across 15/16, 31/32, 63/64,
            // and unaligned slice offsets 0..=31.
            let hit_byte = (0..128u8).find(|&c| mask_has_ascii(mask, c));
            let miss_byte = (0..128u8).find(|&c| !mask_has_ascii(mask, c));
            let fill = miss_byte.unwrap_or(0);
            let mut buf = vec![fill; 140];

            for len in [0usize, 1, 2, 7, 15, 16, 17, 31, 32, 33, 48, 63, 64, 65, 95, 96] {
                for start in [0usize, 1, 3, 7, 15, 16, 17, 31] {
                    buf[start..start + len].fill(fill);
                    let slice = &buf[start..start + len];
                    let expected = slice.iter().position(|&c| mask_has_ascii(mask, c));
                    assert_eq!(
                        set.find_first(slice),
                        expected,
                        "{set:?} no-hit len={len} start={start}"
                    );
                    if let (Some(h), Some(_)) = (hit_byte, miss_byte) {
                        for pos in [0, 1, 7, 14, 15, 16, 17, 30, 31, 32, 33, 62, 63, 64, 65, len.saturating_sub(1)] {
                            if pos < len {
                                buf[start..start + len].fill(fill);
                                buf[start + pos] = h;
                                // Also place a second hit later to ensure first hit is returned.
                                if pos + 5 < len {
                                    buf[start + pos + 5] = h;
                                }
                                let slice = &buf[start..start + len];
                                assert_eq!(
                                    set.find_first(slice),
                                    Some(pos),
                                    "{set:?} hit at {pos} len={len} start={start}"
                                );
                            }
                        }
                    }
                }
            }
        }

        // Seeded deterministic PRNG: verify 1,000 random 128-bit masks on all 128 ASCII values.
        let mut seed = 0x5EED_A8A9_A100_1234u64;
        let mut next_u64 = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        let mut sample = [0u8; 96];
        for i in 0..96 {
            sample[i] = (i as u8) & 127;
        }
        for case in 0..1000 {
            let mask = [next_u64(), next_u64()];
            let set = AsciiSet::from_mask(mask);
            assert_eq!(set.to_mask(), mask, "random mask roundtrip #{case}");
            for ch in 0..128u8 {
                assert_eq!(set.contains(ch), mask_has_ascii(mask, ch), "random #{case} ch={ch}");
            }
            for start in [0usize, 1, 15, 16, 31] {
                let slice = &sample[start..];
                let expected = slice.iter().position(|&c| mask_has_ascii(mask, c));
                assert_eq!(set.find_first(slice), expected, "random #{case} start={start}");
            }
        }
    }

    #[test]
    fn skipping_rejected_starts_preserves_the_work_limit() {
        // Original patterns + all AsciiSet filter shapes across block boundaries.
        for (pattern, flags, filler, tail) in [
            ("(a|b)|[0-9]+", "i", 'z', "QxB"),
            ("((x)|[ab]+)|c", "i", 'z', "QxB"),
            ("q+", "i", 'z', "QxB"),
            ("[^z]", "i", 'z', "QxB"),
            ("foo", "", 'z', "foo"),
            ("foo", "i", 'z', "FOO"),
            ("a|b", "", 'z', "b"),
            ("[0-9]+", "", 'z', "42"),
            ("[a-z]+", "", '!', "hi"),
            ("[a-z]+", "i", '!', "HI"),
            (r"\s+", "", 'z', " \t"),
            (r"\w+", "", '!', "ok"),
            ("[0-9a-f]+", "", 'z', "f0"),
            ("[а-я]+", "", 'z', "zz"),
            ("^foo", "", 'z', "foo"),
        ] {
            let re = CompiledRegex::compile(pattern, flags).unwrap();
            assert!(re.start_filter.is_some(), "/{pattern}/{flags} must have start_filter");
            let is_beginning = matches!(re.start_filter, Some(StartFilter::Beginning));

            for prefix_len in [0usize, 1, 10, 15, 16, 17, 31, 32, 33, 63, 64, 65, 96] {
                let mut s = std::iter::repeat_n(filler, prefix_len).collect::<String>();
                s.push_str(tail);
                let text = Input::new(&s, None, flags.contains('u'));
                let no_match_s = std::iter::repeat_n(filler, prefix_len + 3).collect::<String>();
                let no_match_text = Input::new(&no_match_s, None, flags.contains('u'));

                for limit in [1, 5, 23, 64, 120, 256, 700, 2000] {
                    // 1. Compare new filtered against new unfiltered (budget contract).
                    if !is_beginning {
                        let run = |t: &Input<'_>, filter: Option<&StartFilter>, start: usize| {
                            let mut matcher = Matcher {
                                text: t,
                                remaining: limit,
                            };
                            let result =
                                matcher.find(&re.program, filter, start, false, &mut State::default());
                            (result, matcher.remaining)
                        };
                        let (expected, remaining) = run(&text, None, 0);
                        let (actual, left) = run(&text, re.start_filter.as_ref(), 0);
                        assert_eq!(
                            actual, expected,
                            "/{pattern}/{flags} prefix={prefix_len} budget={limit}"
                        );
                        if matches!(actual, Ok(Some(_))) {
                            assert_eq!(
                                left, remaining,
                                "/{pattern}/{flags} prefix={prefix_len} budget={limit}"
                            );
                        }
                    }

                    // 2. Compare new filtered against old RefStartFilter + old matcher (100% exact).
                    for start in [0usize, 1, 15, 16, 31] {
                        if start <= text.len() {
                            assert_new_matches_reference(
                                &re,
                                &text,
                                start,
                                false,
                                limit,
                                true,
                                &format!("A8 hit /{pattern}/{flags} pref={prefix_len}"),
                            );
                        }
                        if start <= no_match_text.len() {
                            assert_new_matches_reference(
                                &re,
                                &no_match_text,
                                start,
                                false,
                                limit,
                                true,
                                &format!("A8 miss /{pattern}/{flags} pref={prefix_len}"),
                            );
                        }
                    }
                }
            }

            // Input::Mapped: non-ASCII character >= 128 at block boundaries 15/16, 31/32, 63/64.
            for prefix_len in [0usize, 15, 16, 17, 31, 32, 33, 63, 64, 65] {
                for non_ascii in ["ſ", "K", "я", "🦀"] {
                    let mut s = std::iter::repeat_n(filler, prefix_len).collect::<String>();
                    s.push_str(non_ascii);
                    s.push_str(tail);
                    let text = Input::new(&s, None, flags.contains('u'));
                    for limit in [1, 23, 256, 2000] {
                        assert_new_matches_reference(
                            &re,
                            &text,
                            0,
                            false,
                            limit,
                            true,
                            &format!("A8 mapped /{pattern}/{flags} pref={prefix_len} ch={non_ascii}"),
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn greedy_scan_matches_reference_across_classes_budgets_and_backtracking() {
        let cases: &[(&str, &str, &[&str])] = &[
            (r"a+", "", &["", "b", "a", "aaaaaaaaaaaaaaaa", "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa!", "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"]),
            (r"a+", "i", &["", "b", "aAaAaAaAaAaAaAaAaAaAaAaAaAaAaAaAa!", "AaAaAaAaAaAaAaAa"]),
            (r"a{0,0}b", "", &["b", "ab"]),
            (r"a{3,5}", "", &["aa", "aaa", "aaaaa", "aaaaaaaaaa"]),
            (r"a{15,17}b", "", &["aaaaaaaaaaaaaaab", "aaaaaaaaaaaaaaaab", "aaaaaaaaaaaaaaaaab", "aaaaaaaaaaaaaaaaaab"]),
            (r"a{31,33}b", "", &[
                "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaab",
                "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaab",
                "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaab",
                "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaab",
            ]),
            (r".+", "", &["", "\n", "\r", "hello world 1234567890\nnext", "0123456789abcdef0123456789abcdef\r\n"]),
            (r".+", "s", &["", "\n\r", "line1\nline2\rline3_0123456789abcdef"]),
            (r".*z", "", &["z", "0123456789abcdef0123456789abcdefz", "0123456789abcdef\n0123456789abcdefz"]),
            (r".*z", "s", &["z", "0123456789abcdef\n0123456789abcdefz"]),
            (r"\d+", "", &["", "abc", "01234567890123456789012345678901x", "01234567890123456789"]),
            (r"\D+", "", &["0", "abcdefghijklmnopqrstuvwx0", "abcdefghijklmnop"]),
            (r"\w+", "", &["", "!", "alpha_BETA_0123456789_more_chars!", "only_word_chars_12345678901234567890"]),
            (r"\W+", "", &["a", "   ---!!!@@@###$$$%%%a", "   ---!!!@@@###$$$"]),
            (r"\s+", "", &["a", " \t\n\x0b\x0c\r \t\n\x0b\x0c\r \t\n\x0b\x0c\r x", "                "]),
            (r"\S+", "", &[" ", "nonspace_0123456789_abcdef_ghijkl ", "nonspace_0123456789"]),
            (r"[a-z]+", "", &["", "A", "abcdefghijklmnopqrstuvwxyzabcdef!", "abcdefghijklmnopqrstuvwxyz"]),
            (r"[a-z]+", "i", &["", "0", "AbCdEfGhIjKlMnOpQrStUvWxYz0123", "AbCdEfGhIjKlMnOpQrSt"]),
            (r#"[^"]+"#, "", &[r#"""#, r#"hello world 0123456789abcdef0123456789abcdef""#, "no_quote_0123456789abcdef"]),
            (r"[^\r\n]+", "", &["\n", "line without breaks 0123456789abcdef\r\n", "single_line_0123456789"]),
            (r"[0-9a-fA-F]+", "", &["g", "0123456789abcdefABCDEF0123456789g", "deadbeefCAFEBABE01234567"]),
            (r"[a-z0-9._%+-]+", "", &["@", "user.name+tag_0123-456789%foo@example.com"]),
            (r"[^0-9a-f]+", "", &["0", "ghijklmnopqrstuvwxyzGHIJKLMNOP0", "xyzXYZ!@#"]),
            (r"[]+", "", &["", "abc"]),
            (r"[]*", "", &["", "abc"]),
            (r"[^]+", "", &["", "abc0123456789abcdef0123456789"]),
            // Non-ASCII literal / range case folding into ASCII under /iu!
            ("ſ+", "iu", &["", "sssSSS", "sssSSS!", "ſssſ"]),
            ("K+", "iu", &["", "kkkKKK", "kkkKKK!", "KkkK"]),
            ("[\u{0100}-\u{0200}]+", "iu", &["", "sssSSS", "sssSSS!", "a"]),
            ("[\u{0430}-\u{044f}]+", "", &["", "ascii_only_0123456789abcdef", "приветмир"]),
            // Backtracking into Op::Scan + capture trail rollback.
            (r"^([a-z]+)([a-z]{3})z$", "", &["abcdefghijklmnopqrstuvwxyz0123456789", "abcdefghijklmnopqrstuvwxyzabcdefz", "abcz", "abcdz"]),
            (r"^(?:(\w+)_(\w+)|(\w+))!$", "", &["abcdefghij_01234567890123456789!", "abcdefghijklmnopqrstuvwxyz012345!"]),
            (r"^(\w+)\1$", "", &["abab", "abcdefghij0123456789abcdefghij0123456789", "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"]),
            // Complex Unicode /v sets, properties, and lookbehind backward scans.
            (r"[[a-z]--[aeiou]]+", "v", &["bcdfghjklmnpqrstvwxyz", "bcdfga"]),
            (r"\p{L}+", "u", &["abcПривет123", "abcdef0123456789"]),
            (r"(?<=[a-z]+)!", "", &["abcdefghijklmnopqrstuvwxyz!", "!"]),
            (r"(?<=\w+)(?=\d+)", "", &["abc123def456", "___999"]),
            // > 32 items in class (falls back to scalar).
            (r"[a|b|c|d|e|f|g|h|i|j|k|l|m|n|o|p|q|r|s|t|u|v|w|x|y|z|0|1|2|3|4|5|6]+", "", &["abcdefghij0123456789!"]),
        ];

        for &(pattern, flags, inputs) in cases {
            let re = CompiledRegex::compile(pattern, flags).unwrap();
            for &raw in inputs {
                let text = Input::new(raw, None, flags.contains('u') || flags.contains('v'));
                for use_filter in [false, true] {
                    assert_new_matches_reference(
                        &re,
                        &text,
                        0,
                        false,
                        500_000,
                        use_filter,
                        &format!("A9 /{pattern}/{flags} {raw:?}"),
                    );
                }
            }
        }

        // Exhaustive tick-by-tick budget sweep on Op::Scan (every budget 0..=220)
        // covering mismatch, EOF, max-reached (no trailing attempt), step_cost 1, 2, and 5!
        let budget_cases: &[(&str, &str, &str)] = &[
            (r"^a+$", "", "aaaaaaaaaaaaaaaaaaaa"),          // step_cost=1, EOF
            (r"^a+b$", "", "aaaaaaaaaaaaaaaaaaaa!"),        // step_cost=1, mismatch
            (r"^a{0,16}$", "", "aaaaaaaaaaaaaaaaaaaa"),     // step_cost=1, max reached (no trailing tick)
            (r"^a{0,16}b$", "", "aaaaaaaaaaaaaaaab"),       // step_cost=1, max reached then match
            (r"^\d+$", "", "01234567890123456789"),         // step_cost=2, EOF
            (r"^\d+x$", "", "01234567890123456789x"),       // step_cost=2, mismatch
            (r"^\d{0,16}x$", "", "0123456789012345x"),      // step_cost=2, max reached
            (r"^[a-z0-9._-]+$", "", "abc_0123456789-xyz"),  // step_cost=6, EOF
            (r"^[a-z0-9._-]+!$", "", "abc_0123456789-xyz!"),// step_cost=6, mismatch
            (r"^[a-z0-9._-]{0,16}!$", "", "abc_0123456789-x!"), // step_cost=6, max reached
            (r"^[]+$", "", ""),                             // step_cost=1, empty class at EOF
            (r"^[]+$", "", "abc"),                          // step_cost=1, empty class mismatch
            (r"^a{0,0}$", "", ""),                          // max=0 at EOF
            (r"^a*$", "", ""),                              // avail=0, max=MAX
            (r"^.*$", "s", "0123456789abcdef012345"),       // AsciiSet::Empty (dotAll), EOF
            (r"^.{0,17}$", "s", "0123456789abcdef012345"),  // AsciiSet::Empty (dotAll), max reached
            (r"^\w+!$", "", "0123456789abcdef0123456789!"), // Word fast path
            (r"^\s+!$", "", " \t\n\x0b\x0c\r \t\n\x0b\x0c\r \t\n\x0b\x0c\r!"), // Space fast path
        ];

        for &(pattern, flags, s) in budget_cases {
            let re = CompiledRegex::compile(pattern, flags).unwrap();
            let text = Input::new(s, None, false);
            for budget in 0..=220 {
                assert_new_matches_reference(
                    &re,
                    &text,
                    0,
                    false,
                    budget,
                    false,
                    &format!("A9 budget sweep /{pattern}/{flags} {s:?}"),
                );
            }
        }
    }

    #[test]
    fn backref_matches_reference_across_ascii_mapped_lookbehind_and_budgets() {
        let cases: &[(&str, &str, &[&str])] = &[
            (r"^([a-z]+)-\1$", "", &["a-a", "abc-abc", "abc-abd", "abc-ab", "abc-abcd"]),
            (r"^([a-z]+)-\1$", "i", &["abc-ABC", "AbC-aBc", "abc-ABD", "a_b-A_B"]),
            (r"^(?<word>\w+)-\k<word>$", "", &["hello_123-hello_123", "hello_123-hello_124"]),
            (r"^(?<word>\w+)-\k<word>$", "i", &["Hello_123-hELLO_123", "Hello_123-hELLO_124"]),
            // Duplicate disjoint named groups (participating-group selection).
            (r"^(?:(?<a>one)|(?<a>two))-\k<a>$", "", &["one-one", "two-two", "one-two", "two-one"]),
            (r"^(?:(?<a>[a-z]+)|(?<a>[0-9]+))-\k<a>$", "i", &["AbCd-aBcD", "1234-1234", "AbCd-1234"]),
            // Undefined / unmatched captures & empty captures.
            (r"^(a)?\1b$", "", &["b", "aab", "ab"]),
            (r"^\1(a)$", "", &["a", "aa"]),
            (r"^(?:(a)|b)+\1$", "", &["ba", "b", "baa", "aa"]),
            (r"^(a*)\1$", "", &["", "aa", "aaaa", "aaa"]),
            (r"^(a*)\1b$", "", &["b", "aab"]),
            // Lookbehind backreferences (backwards == true) and direction switches.
            (r"(?<=\1(\w+))x", "", &["abcabcx", "abcabdx", "bcabcx", "x", "aa", "aax"]),
            (r"(?<=\1(\w+))x", "i", &["AbCaBcx", "AbCaBdx", "bcabcx"]),
            (r"(?<=\k<w>(\w+))x", "i", &["HelloHELLOх", "HelloHELLOx", "HelloHELLAy"]),
            (r"(?<=\1(a*))x", "", &["x", "aax", "ax"]),
            (r"(?<=(?=(\w+))\1)x", "", &["ax", "abx", "x"]),
            (r"(?=(?<=\1(\w+)))x", "", &["abcabcx", "abx"]),
            // Scoped modifiers on backreference.
            (r"^([a-z]+)-(?i:\1)$", "", &["abc-ABC", "abc-abc", "abc-ABD"]),
            (r"^(?i:([a-z]+))-(?-i:\1)$", "", &["ABC-ABC", "ABC-abc", "abc-abc"]),
            // Sticky flag /y.
            (r"([a-z]+)-\1", "y", &["abc-abc", "xabc-abc"]),
            // Non-ASCII Input::Mapped (triples have distinct byte/UTF-16 offsets!).
            (r"^([а-яёА-ЯЁ]+)-\1$", "", &["привет-привет", "привет-Привет", "ёж-ёж"]),
            (r"^([а-яёА-ЯЁ]+)-\1$", "i", &["ёж-ЁЖ", "Привет-пРИВЕТ", "Привет-привеД"]),
            (r"(?<=\1([а-яё]+))!", "i", &["ёжЁЖ!", "абвАБВ!", "абвАБГ!"]),
            (r"^(.+)-\1$", "u", &["🦀🔥-🦀🔥", "🦀🔥-🦀💧", "αβγ-αβγ"]),
            (r"^(.+)-\1$", "", &["🦀🔥-🦀🔥", "🦀🔥-🦀💧"]),
            // Cross-ASCII/non-ASCII Unicode case folding (ſ/s, K/k).
            (r"^(\w+)-\1$", "iu", &["ſk-SK", "Ks-KS", "ſK-sk", "ſk-sx"]),
            (r"^(\w+)-\1$", "iv", &["ſk-SK", "Ks-KS", "ſk-sx"]),
            (r"^([a-zſK]+)-\1$", "i", &["ſ-s", "ſ-ſ", "K-k", "K-K"]),
            // Out-of-bounds backref (forward & backward).
            (r"^([a-z]{5})\1", "", &["abcdeabcd", "abcde", "abcdeabcde"]),
            (r"(?<=\1([a-z]{5}))x", "", &["abcdabcdex", "abcdex", "abcdeabcdex"]),
        ];

        for &(pattern, flags, inputs) in cases {
            let re = CompiledRegex::compile(pattern, flags).unwrap();
            let sticky = flags.contains('y');
            for &raw in inputs {
                let text = Input::new(raw, None, flags.contains('u') || flags.contains('v'));
                for pos in [0usize, 1] {
                    if pos <= text.len() {
                        for budget in [1, 5, 10, 15, 25, 50, 500_000] {
                            for use_filter in [false, true] {
                                assert_new_matches_reference(
                                    &re,
                                    &text,
                                    pos,
                                    sticky,
                                    budget,
                                    use_filter,
                                    &format!("A10 /{pattern}/{flags} {raw:?}"),
                                );
                            }
                        }
                    }
                }
            }
        }

        // Long matching prefixes failing at the very end (and matching) across block boundaries.
        for len in [15usize, 16, 17, 31, 32, 33, 63, 64, 65, 256, 4096] {
            let lhs: String = (0..len)
                .map(|i| (b'a' + (i % 26) as u8) as char)
                .collect();
            let rhs_same = lhs.clone();
            let rhs_upper: String = lhs
                .bytes()
                .enumerate()
                .map(|(i, b)| if i % 3 == 0 { b.to_ascii_uppercase() } else { b } as char)
                .collect();
            let mut rhs_fail_end = rhs_same.clone();
            rhs_fail_end.pop();
            rhs_fail_end.push('!');
            let mut rhs_upper_fail_end = rhs_upper.clone();
            rhs_upper_fail_end.pop();
            rhs_upper_fail_end.push('!');

            for (flags, second) in [
                ("", rhs_same.as_str()),
                ("", rhs_fail_end.as_str()),
                ("i", rhs_upper.as_str()),
                ("i", rhs_upper_fail_end.as_str()),
            ] {
                let re = CompiledRegex::compile(r"^([a-z]+)-\1$", flags).unwrap();
                let s = format!("{lhs}-{second}");
                let text = Input::new(&s, None, false);
                assert_new_matches_reference(
                    &re,
                    &text,
                    0,
                    false,
                    500_000,
                    true,
                    &format!("A10 long prefix len={len} flags={flags}"),
                );
                // Also test tight budget right around backref tick(count) exhaustion!
                let tight = len * 2 + 20;
                assert_new_matches_reference(
                    &re,
                    &text,
                    0,
                    false,
                    tight,
                    false,
                    &format!("A10 long prefix tight budget len={len} flags={flags}"),
                );
            }
        }

        // Non-ASCII Mapped with lone surrogates via raw UTF-16 units.
        let units = [0xD800u16, b'a' as u16, 0xDFFF, b'-' as u16, 0xD800, b'A' as u16, 0xDFFF];
        let js = JsString::from_units(&units);
        let text = Input::new(&js, js.raw_units(), false);
        for flags in ["", "i"] {
            let re = CompiledRegex::compile(r"^(.+)-\1$", flags).unwrap();
            assert_new_matches_reference(
                &re,
                &text,
                0,
                false,
                500_000,
                true,
                &format!("A10 lone surrogates flags={flags}"),
            );
        }
    }

    fn median_and_iqr(mut samples: Vec<f64>) -> (f64, f64) {
        samples.sort_by(|a, b| a.total_cmp(b));
        let n = samples.len();
        let med = if n % 2 == 1 {
            samples[n / 2]
        } else {
            0.5 * (samples[n / 2 - 1] + samples[n / 2])
        };
        let q1 = samples[n / 4];
        let q3 = samples[(3 * n) / 4];
        (med, q3 - q1)
    }

    fn run_abba_bench(
        name: &str,
        iters: usize,
        pairs: usize,
        mut old_fn: impl FnMut() -> usize,
        mut new_fn: impl FnMut() -> usize,
    ) {
        assert_eq!(old_fn(), new_fn(), "{name}: correctness check failed before timing");
        // Warmup
        for _ in 0..iters.min(32).max(2) {
            black_box(old_fn());
            black_box(new_fn());
        }
        let mut old_ns = Vec::with_capacity(pairs);
        let mut new_ns = Vec::with_capacity(pairs);
        for p in 0..pairs {
            let measure = |f: &mut dyn FnMut() -> usize| -> f64 {
                let t0 = Instant::now();
                let mut acc = 0usize;
                for _ in 0..iters {
                    acc = acc.wrapping_add(black_box(f()));
                }
                black_box(acc);
                t0.elapsed().as_nanos() as f64 / iters as f64
            };
            if p % 2 == 0 {
                let a = measure(&mut old_fn);
                let b = measure(&mut new_fn);
                old_ns.push(a);
                new_ns.push(b);
            } else {
                let b = measure(&mut new_fn);
                let a = measure(&mut old_fn);
                old_ns.push(a);
                new_ns.push(b);
            }
        }
        let (old_med, old_iqr) = median_and_iqr(old_ns);
        let (new_med, new_iqr) = median_and_iqr(new_ns);
        let speedup = old_med / new_med.max(0.001);
        println!(
            "{name:<46} old={old_med:9.1}ns (IQR {old_iqr:6.1}) | new={new_med:9.1}ns (IQR {new_iqr:6.1}) | speedup={speedup:6.2}x"
        );
    }

    #[test]
    #[ignore]
    fn bench_a8_a9_a10_regexp_kernels() {
        const PAIRS: usize = 9;
        println!("=== A8/A9/A10 RegExp Microbenchmarks ({PAIRS} AB/BA pairs, release recommended) ===");

        // --- Compilation cost (isolated from match) ---
        println!("\n--- Compile cost (new CompiledRegex::compile) ---");
        for (label, pat, flags) in [
            ("compile literal", "needle", ""),
            ("compile /i literal", "needle", "i"),
            ("compile \\w+", r"\w+", ""),
            ("compile [a-z0-9._%+-]+", r"[a-z0-9._%+-]+", ""),
            ("compile url-like", r"https?://([a-z0-9.-]+)/([a-z0-9/_-]+)", "i"),
            ("compile backref", r"^(\w+)-\1$", "i"),
        ] {
            let mut times = Vec::with_capacity(PAIRS);
            let iters = 2000;
            for _ in 0..PAIRS {
                let t0 = Instant::now();
                for _ in 0..iters {
                    black_box(CompiledRegex::compile(black_box(pat), black_box(flags)).unwrap());
                }
                times.push(t0.elapsed().as_nanos() as f64 / iters as f64);
            }
            let (med, iqr) = median_and_iqr(times);
            println!("{label:<46} compile={med:9.1}ns (IQR {iqr:6.1})");
        }

        // --- A8: StartFilter ---
        println!("\n--- A8: StartFilter (old [u64;2] filter vs new AsciiSet filter) ---");
        for &(size, iters) in &[(16usize, 40_000), (256, 10_000), (4096, 2_000), (1_048_576, 16)] {
            for (label, pat, flags, filler, needle) in [
                ("A8 Byte late", "needle", "", b'a', "needle"),
                ("A8 Byte miss", "needle", "", b'a', ""),
                ("A8 ByteFold late", "needle", "i", b'a', "NEEDLE"),
                ("A8 TwoBytes late", "foo|bar", "", b'z', "bar"),
                ("A8 Range [0-9]+ late", "[0-9]+", "", b'a', "42"),
                ("A8 Word \\w+ late", r"\w+", "", b'-', "ok"),
                ("A8 Mask hex late", "[0-9a-f]+", "", b'z', "ff"),
                ("A8 NonAscii class miss", "[а-я]+", "", b'a', ""),
            ] {
                let re = CompiledRegex::compile(pat, flags).unwrap();
                let ref_filter = re.start_filter.as_ref().map(StartFilter::to_reference);
                let mut s = String::with_capacity(size + needle.len());
                for _ in 0..size {
                    s.push(filler as char);
                }
                s.push_str(needle);
                let text = Input::new(&s, None, false);
                let mut ref_state = State::default();
                let mut new_state = State::default();
                run_abba_bench(
                    &format!("{label} n={size}"),
                    iters,
                    PAIRS,
                    || {
                        let mut m = Matcher::new(black_box(&text));
                        m.find_reference(&re.program, ref_filter.as_ref(), 0, false, &mut ref_state)
                            .ok()
                            .flatten()
                            .map_or(0, |(a, b)| a ^ b.wrapping_mul(31))
                    },
                    || {
                        let mut m = Matcher::new(black_box(&text));
                        m.find(&re.program, re.start_filter.as_ref(), 0, false, &mut new_state)
                            .ok()
                            .flatten()
                            .map_or(0, |(a, b)| a ^ b.wrapping_mul(31))
                    },
                );
            }
            // Early match check (match at index 3)
            let re = CompiledRegex::compile("needle", "").unwrap();
            let ref_filter = re.start_filter.as_ref().map(StartFilter::to_reference);
            let mut s = String::from("aaaneedle");
            s.extend(std::iter::repeat_n('a', size));
            let text = Input::new(&s, None, false);
            let mut ref_state = State::default();
            let mut new_state = State::default();
            run_abba_bench(
                &format!("A8 Byte early (idx=3) n={size}"),
                iters.max(5_000),
                PAIRS,
                || {
                    let mut m = Matcher::new(black_box(&text));
                    m.find_reference(&re.program, ref_filter.as_ref(), 0, false, &mut ref_state)
                        .ok()
                        .flatten()
                        .map_or(0, |(a, b)| a ^ b)
                },
                || {
                    let mut m = Matcher::new(black_box(&text));
                    m.find(&re.program, re.start_filter.as_ref(), 0, false, &mut new_state)
                        .ok()
                        .flatten()
                        .map_or(0, |(a, b)| a ^ b)
                },
            );
        }

        // --- A9: Greedy Op::Scan ---
        println!("\n--- A9: Greedy Op::Scan (old scalar vs new AsciiSet scan) ---");
        for &(size, iters) in &[(16usize, 40_000), (256, 10_000), (4096, 1_500), (1_048_576, 8)] {
            for (label, pat, flags, fill_byte, end_ch) in [
                ("A9 Dot .*", "^.*!$", "", b'a', '!'),
                ("A9 DotAll .*", "^.*!$", "s", b'a', '!'),
                ("A9 NotByte [^\"]+", r#"^[^"]+"$"#, "", b'a', '"'),
                ("A9 Literal a+", "^a+!$", "", b'a', '!'),
                ("A9 Digits \\d+", r"^\d+!$", "", b'5', '!'),
                ("A9 Alpha [a-z]+", "^[a-z]+!$", "", b'k', '!'),
                ("A9 Alpha/i [a-z]+/i", "^[a-z]+!$", "i", b'K', '!'),
                ("A9 Word \\w+", r"^\w+!$", "", b'w', '!'),
                ("A9 Space \\s+", r"^\s+!$", "", b' ', '!'),
                ("A9 Mask [0-9a-fA-F]+", "^[0-9a-fA-F]+!$", "", b'F', '!'),
                ("A9 Multi [a-z0-9._%+-]+", "^[a-z0-9._%+-]+@$", "", b'x', '@'),
            ] {
                let re = CompiledRegex::compile(pat, flags).unwrap();
                let ref_filter = re.start_filter.as_ref().map(StartFilter::to_reference);
                let mut s = String::with_capacity(size + 1);
                for _ in 0..size {
                    s.push(fill_byte as char);
                }
                s.push(end_ch);
                let text = Input::new(&s, None, false);
                let mut ref_state = State::default();
                let mut new_state = State::default();
                run_abba_bench(
                    &format!("{label} n={size}"),
                    iters,
                    PAIRS,
                    || {
                        let mut m = Matcher::new(black_box(&text));
                        m.find_reference(&re.program, ref_filter.as_ref(), 0, false, &mut ref_state)
                            .ok()
                            .flatten()
                            .map_or(0, |(a, b)| a ^ b)
                    },
                    || {
                        let mut m = Matcher::new(black_box(&text));
                        m.find(&re.program, re.start_filter.as_ref(), 0, false, &mut new_state)
                            .ok()
                            .flatten()
                            .map_or(0, |(a, b)| a ^ b)
                    },
                );
            }
        }

        // --- A10: BackRef ---
        println!("\n--- A10: BackRef (old chars_eq loop vs new slice compare) ---");
        for &(size, iters) in &[(16usize, 40_000), (256, 10_000), (4096, 1_500), (262_144, 16)] {
            let lhs: String = (0..size)
                .map(|i| (b'a' + (i % 26) as u8) as char)
                .collect();
            let rhs_mixed: String = lhs
                .bytes()
                .enumerate()
                .map(|(i, b)| if i % 2 == 0 { b.to_ascii_uppercase() } else { b } as char)
                .collect();
            let mut rhs_fail_end = lhs.clone();
            rhs_fail_end.pop();
            rhs_fail_end.push('!');

            for (label, pat, flags, input_s) in [
                ("A10 exact match", r"^([a-z]+)-\1$", "", format!("{lhs}-{lhs}")),
                ("A10 exact fail-end", r"^([a-z]+)-\1$", "", format!("{lhs}-{rhs_fail_end}")),
                ("A10 /i match", r"^([a-z]+)-\1$", "i", format!("{lhs}-{rhs_mixed}")),
                ("A10 /i fail-end", r"^([a-z]+)-\1$", "i", format!("{lhs}-{rhs_fail_end}")),
                ("A10 lookbehind", r"!(?<=\1-([a-z]+)!)", "", format!("{lhs}-{lhs}!")),
            ] {
                let re = CompiledRegex::compile(pat, flags).unwrap();
                let ref_filter = re.start_filter.as_ref().map(StartFilter::to_reference);
                let text = Input::new(&input_s, None, false);
                let mut ref_state = State::default();
                let mut new_state = State::default();
                run_abba_bench(
                    &format!("{label} half={size}"),
                    iters,
                    PAIRS,
                    || {
                        let mut m = Matcher::new(black_box(&text));
                        m.find_reference(&re.program, ref_filter.as_ref(), 0, false, &mut ref_state)
                            .ok()
                            .flatten()
                            .map_or(0, |(a, b)| a ^ b)
                    },
                    || {
                        let mut m = Matcher::new(black_box(&text));
                        m.find(&re.program, re.start_filter.as_ref(), 0, false, &mut new_state)
                            .ok()
                            .flatten()
                            .map_or(0, |(a, b)| a ^ b)
                    },
                );
            }
            if size <= 4096 {
                let cyr: String = (0..size)
                    .map(|i| char::from_u32('а' as u32 + (i % 32) as u32).unwrap())
                    .collect();
                let mapped_input = format!("{cyr}-{cyr}");
                let re = CompiledRegex::compile(r"^([а-я]+)-\1$", "").unwrap();
                let ref_filter = re.start_filter.as_ref().map(StartFilter::to_reference);
                let text = Input::new(&mapped_input, None, false);
                let mut ref_state = State::default();
                let mut new_state = State::default();
                run_abba_bench(
                    &format!("A10 Mapped exact half={size}"),
                    iters,
                    PAIRS,
                    || {
                        let mut m = Matcher::new(black_box(&text));
                        m.find_reference(&re.program, ref_filter.as_ref(), 0, false, &mut ref_state)
                            .ok()
                            .flatten()
                            .map_or(0, |(a, b)| a ^ b)
                    },
                    || {
                        let mut m = Matcher::new(black_box(&text));
                        m.find(&re.program, re.start_filter.as_ref(), 0, false, &mut new_state)
                            .ok()
                            .flatten()
                            .map_or(0, |(a, b)| a ^ b)
                    },
                );
            }
        }
    }
}
