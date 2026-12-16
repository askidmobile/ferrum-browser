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
                    self.ops.push(Op::Scan {
                        atom: (**inner).clone(),
                        mode,
                        min: *min,
                        max: max.unwrap_or(usize::MAX),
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

/// A necessary first character for the whole program, including alternatives.
/// Only inspect paths that reach a consuming atom without running assertions,
/// reading registers or taking a possibly empty repeat. Non-ASCII input is
/// always left to the full matcher.
#[derive(Clone, Debug)]
pub(super) enum StartFilter {
    Beginning,
    Ascii { mask: [u64; 2], miss_cost: usize },
}

impl Program {
    pub(super) fn start_filter(&self) -> Option<StartFilter> {
        if matches!(self.ops.first(), Some(Op::Atom(Node::AnchorStart, m)) if !m.multiline) {
            return Some(StartFilter::Beginning);
        }
        let mut mask = [0u64; 2];
        let mut include = |ch: u8| mask[(ch >> 6) as usize] |= 1 << (ch & 63);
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
            let (atom, mode) = match op {
                Op::Open(_) => continue,
                Op::Branch(other) => {
                    branches.push(*other);
                    continue;
                }
                Op::Atom(atom, mode) => (atom, mode),
                Op::Scan { atom, mode, min, max } if *min > 0 && *max > 0 => {
                    work += 1;
                    (atom, mode)
                }
                _ => return None,
            };
            match atom {
                Node::Literal(c) if *c < 128 => {
                    let c = *c as u8;
                    include(c);
                    if mode.ignore_case {
                        include(c.to_ascii_uppercase());
                        include(c.to_ascii_lowercase());
                    }
                }
                Node::CharClass { negated, items } if items.len() <= 32
                    && !items.iter().any(|item| matches!(item, ClassItem::Expression(_) | ClassItem::Property(..))) =>
                {
                    work += items.len();
                    for ch in 0..128u8 {
                        if items.iter().any(|it| class_item_matches(it, ch as u32, mode)) != *negated {
                            include(ch);
                        }
                    }
                }
                _ => return None,
            }
            let Some(next) = branches.pop() else { break };
            pc = next;
        }
        (mask != [u64::MAX; 2]).then_some(StartFilter::Ascii {
            mask,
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
                    && (0..count).all(|j| chars_eq(self.text.at(base + j), self.text.at(a + j), re))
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
                    Some(&StartFilter::Ascii { mask, miss_cost }) => {
                        let limit = n.min(pos + self.remaining / miss_cost + 1);
                        let allowed = |c: u8| mask[(c >> 6) as usize] & (1 << (c & 63)) != 0;
                        let skipped = match self.text {
                            Input::Ascii(bytes) => bytes[pos..limit].iter().position(|&c| allowed(c)),
                            Input::Mapped(chars, ..) => chars[pos..limit].iter()
                                .position(|&(_, c, _)| c >= 128 || allowed(c as u8)),
                        }.unwrap_or(limit - pos);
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
                } => {
                    let start = pos;
                    while pos.abs_diff(start) < max {
                        self.tick(1)?;
                        let Some(next) =
                            self.atom(atom, pos, &state.slots, mode, prog.backwards)?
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

    #[test]
    fn skipping_rejected_starts_preserves_the_work_limit() {
        for pattern in ["(a|b)|[0-9]+", "((x)|[ab]+)|c", "q+", "[^z]"] {
            let re = CompiledRegex::compile(pattern, "i").unwrap();
            assert!(re.start_filter.is_some());
            let text = Input::new("zzzzzzzzzzQxB", None, false);
            for limit in [1, 23, 64, 120, 256] {
                let run = |filter: Option<&StartFilter>| {
                    let mut matcher = Matcher { text: &text, remaining: limit };
                    let result = matcher.find(&re.program, filter, 0, false, &mut State::default());
                    (result, matcher.remaining)
                };
                let (expected, remaining) = run(None);
                let (actual, left) = run(re.start_filter.as_ref());
                assert_eq!(actual, expected, "{pattern} budget={limit}");
                if matches!(actual, Ok(Some(_))) {
                    assert_eq!(left, remaining, "{pattern} budget={limit}");
                }
            }
        }
    }
}
