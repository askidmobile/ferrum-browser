//! Scratch-built ECMAScript (ES3/ES5+) Regular Expression Parser & Backtracking Matcher.
//!
//! Supports full ECMA-262 syntax validation (empty classes `[]`, unmatched `)` SyntaxError),
//! capturing/non-capturing groups, positive/negative lookaheads `(?=...)`/`(?!...)`,
//! forward & unmatched backreferences (`\1`..`\99`), NUL (`\0`) & octal escapes,
//! character classes `[a-z\d\s\W]`, anchors `^ $ \b \B`, greedy/lazy quantifiers,
//! and bounded backtracking to prevent ReDoS hangs.

#[derive(Debug, Clone)]
pub struct RegexMatch {
    pub start_byte: usize,
    pub end_byte: usize,
    /// `captures[0]` is the full match; `captures[1..]` are capturing groups `1..=N`.
    pub captures: Vec<Option<String>>,
}

#[derive(Debug, Clone)]
pub struct CompiledRegex {
    root: Node,
    num_captures: usize,
    ignore_case: bool,
    multiline: bool,
}

#[derive(Debug, Clone)]
enum Node {
    Alt(Vec<Node>),
    Seq(Vec<Node>),
    Quant {
        inner: Box<Node>,
        min: usize,
        max: Option<usize>,
        lazy: bool,
        cap_start: usize,
        cap_end: usize,
    },
    Group {
        index: Option<usize>, // Some(1..=N) for capturing, None for (?:...)
        inner: Box<Node>,
    },
    Lookahead {
        positive: bool,
        inner: Box<Node>,
        cap_start: usize,
        cap_end: usize,
    },
    AnchorStart,
    AnchorEnd,
    WordBoundary {
        negated: bool,
    },
    Dot,
    Literal(char),
    CharClass {
        negated: bool,
        items: Vec<ClassItem>,
    },
    BackRef(usize),
}

#[derive(Debug, Clone)]
enum ClassItem {
    Char(char),
    Range(char, char),
    Digit(bool),
    Word(bool),
    Space(bool),
}

impl CompiledRegex {
    pub fn compile(pattern: &str, flags: &str) -> Result<Self, String> {
        let chars: Vec<char> = pattern.chars().collect();
        let total_captures = count_capturing_groups(&chars);
        let mut parser = RegexParser {
            chars: &chars,
            pos: 0,
            next_capture: 1,
            total_captures,
        };
        let root = parser.parse_alt()?;
        if parser.pos < chars.len() {
            return Err(format!(
                "SyntaxError: Unexpected '{}' in regular expression",
                chars[parser.pos]
            ));
        }
        Ok(Self {
            root,
            num_captures: parser.next_capture - 1,
            ignore_case: flags.contains('i'),
            multiline: flags.contains('m'),
        })
    }

    pub fn exec(&self, text: &str, start_byte: usize) -> Option<RegexMatch> {
        let chars: Vec<(usize, char)> = text.char_indices().collect();
        let start_char = chars
            .iter()
            .position(|&(b, _)| b >= start_byte)
            .unwrap_or(chars.len());
        let text_chars: Vec<char> = chars.iter().map(|&(_, c)| c).collect();

        for pos in start_char..=text_chars.len() {
            let mut caps: Vec<Option<(usize, usize)>> = vec![None; self.num_captures + 1];
            let mut steps = 0usize;
            if let Some(end_pos) = self.match_node(&self.root, &text_chars, pos, &mut caps, &mut steps) {
                let b_start = char_to_byte(&chars, text.len(), pos);
                let b_end = char_to_byte(&chars, text.len(), end_pos);
                let mut out_caps = Vec::with_capacity(self.num_captures + 1);
                out_caps.push(Some(text[b_start..b_end].to_owned()));
                for c in caps.iter().skip(1) {
                    out_caps.push(c.map(|(cs, ce)| {
                        let bs = char_to_byte(&chars, text.len(), cs);
                        let be = char_to_byte(&chars, text.len(), ce);
                        text[bs..be].to_owned()
                    }));
                }
                return Some(RegexMatch {
                    start_byte: b_start,
                    end_byte: b_end,
                    captures: out_caps,
                });
            }
        }
        None
    }

    pub fn find_all(&self, text: &str) -> Vec<RegexMatch> {
        let mut out = Vec::new();
        let mut offset = 0usize;
        while offset <= text.len() {
            let Some(m) = self.exec(text, offset) else {
                break;
            };
            let next_off = if m.end_byte > m.start_byte {
                m.end_byte
            } else {
                // Zero-width match: advance by one char to avoid infinite loop
                match text[m.end_byte..].chars().next() {
                    Some(ch) => m.end_byte + ch.len_utf8(),
                    None => text.len() + 1,
                }
            };
            out.push(m);
            offset = next_off;
            if out.len() >= 100_000 {
                break;
            }
        }
        out
    }

    pub fn replace(&self, text: &str, rep: &str, global: bool) -> String {
        let matches = if global {
            self.find_all(text)
        } else {
            self.exec(text, 0).into_iter().collect()
        };
        if matches.is_empty() {
            return text.to_owned();
        }
        let mut out = String::with_capacity(text.len());
        let mut last = 0usize;
        for m in matches {
            out.push_str(&text[last..m.start_byte]);
            expand_replacement(rep, text, &m, &mut out);
            last = m.end_byte;
        }
        out.push_str(&text[last..]);
        out
    }

    fn match_node(
        &self,
        node: &Node,
        text: &[char],
        pos: usize,
        caps: &mut Vec<Option<(usize, usize)>>,
        steps: &mut usize,
    ) -> Option<usize> {
        self.match_with_cont(node, &[], text, pos, caps, steps)
    }

    fn match_seq(
        &self,
        nodes: &[Node],
        text: &[char],
        pos: usize,
        caps: &mut Vec<Option<(usize, usize)>>,
        steps: &mut usize,
    ) -> Option<usize> {
        let Some((first, rest)) = nodes.split_first() else {
            return Some(pos);
        };
        self.match_with_cont(first, rest, text, pos, caps, steps)
    }

    fn match_with_cont(
        &self,
        node: &Node,
        cont: &[Node],
        text: &[char],
        pos: usize,
        caps: &mut Vec<Option<(usize, usize)>>,
        steps: &mut usize,
    ) -> Option<usize> {
        *steps += 1;
        if *steps > 200_000 {
            return None;
        }

        match node {
            Node::Alt(branches) => {
                for b in branches {
                    let saved = caps.clone();
                    if let Some(end) = self.match_with_cont(b, cont, text, pos, caps, steps) {
                        return Some(end);
                    }
                    *caps = saved;
                }
                None
            }
            Node::Seq(items) => {
                if items.is_empty() {
                    return self.match_seq(cont, text, pos, caps, steps);
                }
                let mut combined = Vec::with_capacity(items.len() + cont.len());
                combined.extend_from_slice(items);
                combined.extend_from_slice(cont);
                self.match_seq(&combined, text, pos, caps, steps)
            }
            Node::Group { index, inner } => {
                if let Some(cap_idx) = *index {
                    // Try matching inner, recording capture, then continuation.
                    // For simple backtracking inside groups with alternations/quantifiers:
                    self.match_group_capture(inner, cap_idx, cont, text, pos, caps, steps)
                } else {
                    self.match_with_cont(inner, cont, text, pos, caps, steps)
                }
            }
            Node::Quant {
                inner,
                min,
                max,
                lazy,
                cap_start,
                cap_end,
            } => self.match_quant(
                inner, *min, *max, *lazy, *cap_start, *cap_end, 0, cont, text, pos, caps, steps,
            ),
            Node::Lookahead {
                positive,
                inner,
                cap_start,
                cap_end,
            } => {
                let saved = caps.clone();
                let matched = self.match_node(inner, text, pos, caps, steps).is_some();
                if *positive {
                    if matched {
                        self.match_seq(cont, text, pos, caps, steps)
                    } else {
                        *caps = saved;
                        None
                    }
                } else {
                    // Negative lookahead NEVER keeps captures made during speculative test
                    *caps = saved;
                    for c in *cap_start..*cap_end {
                        if c < caps.len() {
                            caps[c] = None;
                        }
                    }
                    if !matched {
                        self.match_seq(cont, text, pos, caps, steps)
                    } else {
                        None
                    }
                }
            }
            Node::AnchorStart => {
                let ok = pos == 0 || (self.multiline && pos > 0 && is_line_terminator(text[pos - 1]));
                if ok {
                    self.match_seq(cont, text, pos, caps, steps)
                } else {
                    None
                }
            }
            Node::AnchorEnd => {
                let ok = pos == text.len()
                    || (self.multiline && pos < text.len() && is_line_terminator(text[pos]));
                if ok {
                    self.match_seq(cont, text, pos, caps, steps)
                } else {
                    None
                }
            }
            Node::WordBoundary { negated } => {
                let left_w = pos > 0 && is_word_char(text[pos - 1]);
                let right_w = pos < text.len() && is_word_char(text[pos]);
                let is_b = left_w != right_w;
                if is_b != *negated {
                    self.match_seq(cont, text, pos, caps, steps)
                } else {
                    None
                }
            }
            Node::Dot => {
                if pos < text.len() && !is_line_terminator(text[pos]) {
                    self.match_seq(cont, text, pos + 1, caps, steps)
                } else {
                    None
                }
            }
            Node::Literal(ch) => {
                if pos < text.len() && chars_eq(text[pos], *ch, self.ignore_case) {
                    self.match_seq(cont, text, pos + 1, caps, steps)
                } else {
                    None
                }
            }
            Node::CharClass { negated, items } => {
                if pos >= text.len() {
                    return None;
                }
                let ch = text[pos];
                let hit = items.iter().any(|it| class_item_matches(it, ch, self.ignore_case));
                if hit != *negated {
                    self.match_seq(cont, text, pos + 1, caps, steps)
                } else {
                    None
                }
            }
            Node::BackRef(idx) => {
                let Some((cs, ce)) = caps.get(*idx).copied().flatten() else {
                    // Per ECMA-262 15.10.2.9, unmatched/forward backref matches empty string
                    return self.match_seq(cont, text, pos, caps, steps);
                };
                let len = ce - cs;
                if pos + len > text.len() {
                    return None;
                }
                for k in 0..len {
                    if !chars_eq(text[pos + k], text[cs + k], self.ignore_case) {
                        return None;
                    }
                }
                self.match_seq(cont, text, pos + len, caps, steps)
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn match_group_capture(
        &self,
        inner: &Node,
        cap_idx: usize,
        cont: &[Node],
        text: &[char],
        pos: usize,
        caps: &mut Vec<Option<(usize, usize)>>,
        steps: &mut usize,
    ) -> Option<usize> {
        match inner {
            Node::Alt(branches) => {
                for b in branches {
                    let saved = caps.clone();
                    if let Some(end) =
                        self.match_group_capture(b, cap_idx, cont, text, pos, caps, steps)
                    {
                        return Some(end);
                    }
                    *caps = saved;
                }
                None
            }
            _ => {
                let saved = caps.clone();
                if let Some(inner_end) = self.match_node(inner, text, pos, caps, steps) {
                    if cap_idx < caps.len() {
                        caps[cap_idx] = Some((pos, inner_end));
                    }
                    if let Some(final_end) = self.match_seq(cont, text, inner_end, caps, steps) {
                        return Some(final_end);
                    }
                }
                *caps = saved;
                None
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn match_quant(
        &self,
        inner: &Node,
        min: usize,
        max: Option<usize>,
        lazy: bool,
        cap_start: usize,
        cap_end: usize,
        count: usize,
        cont: &[Node],
        text: &[char],
        pos: usize,
        caps: &mut Vec<Option<(usize, usize)>>,
        steps: &mut usize,
    ) -> Option<usize> {
        *steps += 1;
        if *steps > 200_000 {
            return None;
        }
        let can_more = max.map(|m| count < m).unwrap_or(true);
        let can_stop = count >= min;

        if lazy && can_stop {
            let saved = caps.clone();
            if let Some(end) = self.match_seq(cont, text, pos, caps, steps) {
                return Some(end);
            }
            *caps = saved;
        }

        if can_more {
            let saved = caps.clone();
            // Reset inner captures on each repetition per ECMA-262 15.10.2.5
            for c in cap_start..cap_end {
                if c < caps.len() {
                    caps[c] = None;
                }
            }
            if let Some(next_pos) = self.match_node(inner, text, pos, caps, steps) {
                // Guard against zero-width repetition infinite loop once past `min`
                if next_pos > pos || count < min {
                    if let Some(end) = self.match_quant(
                        inner,
                        min,
                        max,
                        lazy,
                        cap_start,
                        cap_end,
                        count + 1,
                        cont,
                        text,
                        next_pos,
                        caps,
                        steps,
                    ) {
                        return Some(end);
                    }
                }
            }
            *caps = saved;
        }

        if !lazy && can_stop {
            return self.match_seq(cont, text, pos, caps, steps);
        }

        None
    }
}

fn char_to_byte(chars: &[(usize, char)], total_bytes: usize, char_idx: usize) -> usize {
    chars.get(char_idx).map(|&(b, _)| b).unwrap_or(total_bytes)
}

fn is_line_terminator(c: char) -> bool {
    matches!(c, '\n' | '\r' | '\u{2028}' | '\u{2029}')
}

fn is_word_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

fn is_js_whitespace(c: char) -> bool {
    c.is_whitespace() || matches!(c, '\u{000B}' | '\u{000C}' | '\u{00A0}' | '\u{FEFF}')
}

fn chars_eq(a: char, b: char, ci: bool) -> bool {
    if ci {
        a.to_ascii_lowercase() == b.to_ascii_lowercase()
    } else {
        a == b
    }
}

fn class_item_matches(item: &ClassItem, ch: char, ci: bool) -> bool {
    match *item {
        ClassItem::Char(c) => chars_eq(ch, c, ci),
        ClassItem::Range(lo, hi) => {
            if ci {
                let lc = ch.to_ascii_lowercase();
                let llo = lo.to_ascii_lowercase();
                let lhi = hi.to_ascii_lowercase();
                (lc >= llo && lc <= lhi) || (ch >= lo && ch <= hi)
            } else {
                ch >= lo && ch <= hi
            }
        }
        ClassItem::Digit(neg) => ch.is_ascii_digit() != neg,
        ClassItem::Word(neg) => is_word_char(ch) != neg,
        ClassItem::Space(neg) => is_js_whitespace(ch) != neg,
    }
}

fn expand_replacement(rep: &str, text: &str, m: &RegexMatch, out: &mut String) {
    let bytes = rep.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'$' && i + 1 < bytes.len() {
            match bytes[i + 1] {
                b'$' => {
                    out.push('$');
                    i += 2;
                    continue;
                }
                b'&' => {
                    out.push_str(&text[m.start_byte..m.end_byte]);
                    i += 2;
                    continue;
                }
                b'`' => {
                    out.push_str(&text[..m.start_byte]);
                    i += 2;
                    continue;
                }
                b'\'' => {
                    out.push_str(&text[m.end_byte..]);
                    i += 2;
                    continue;
                }
                b'1'..=b'9' => {
                    let idx = (bytes[i + 1] - b'0') as usize;
                    if let Some(Some(cap)) = m.captures.get(idx) {
                        out.push_str(cap);
                    }
                    i += 2;
                    continue;
                }
                _ => {}
            }
        }
        let ch = rep[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
}

fn count_capturing_groups(chars: &[char]) -> usize {
    let mut count = 0usize;
    let mut in_class = false;
    let mut i = 0usize;
    while i < chars.len() {
        match chars[i] {
            '\\' => {
                i += 2;
                continue;
            }
            '[' if !in_class => in_class = true,
            ']' if in_class => in_class = false,
            '(' if !in_class => {
                if !(i + 1 < chars.len() && chars[i + 1] == '?') {
                    count += 1;
                }
            }
            _ => {}
        }
        i += 1;
    }
    count
}

struct RegexParser<'a> {
    chars: &'a [char],
    pos: usize,
    next_capture: usize,
    total_captures: usize,
}

impl<'a> RegexParser<'a> {
    fn peek(&self) -> Option<char> {
        self.chars.get(self.pos).copied()
    }

    fn bump(&mut self) -> Option<char> {
        let c = self.peek()?;
        self.pos += 1;
        Some(c)
    }

    fn parse_alt(&mut self) -> Result<Node, String> {
        let mut branches = vec![self.parse_seq()?];
        while self.peek() == Some('|') {
            self.bump();
            branches.push(self.parse_seq()?);
        }
        if branches.len() == 1 {
            Ok(branches.pop().unwrap())
        } else {
            Ok(Node::Alt(branches))
        }
    }

    fn parse_seq(&mut self) -> Result<Node, String> {
        let mut items = Vec::new();
        while let Some(c) = self.peek() {
            if c == '|' || c == ')' {
                break;
            }
            let cap_before = self.next_capture;
            let atom = self.parse_atom()?;
            let cap_after = self.next_capture;
            let quantified = self.parse_quantifier(atom, cap_before, cap_after)?;
            items.push(quantified);
        }
        if items.len() == 1 {
            Ok(items.pop().unwrap())
        } else {
            Ok(Node::Seq(items))
        }
    }

    fn parse_atom(&mut self) -> Result<Node, String> {
        let c = self
            .bump()
            .ok_or_else(|| String::from("SyntaxError: Unexpected end of regular expression"))?;
        match c {
            '^' => Ok(Node::AnchorStart),
            '$' => Ok(Node::AnchorEnd),
            '.' => Ok(Node::Dot),
            '*' | '+' | '?' => Err(format!(
                "SyntaxError: Nothing to repeat before '{c}' in regular expression"
            )),
            '(' => {
                if self.peek() == Some('?') {
                    self.bump();
                    match self.bump() {
                        Some(':') => {
                            let inner = self.parse_alt()?;
                            if self.bump() != Some(')') {
                                return Err(String::from("SyntaxError: Unterminated group"));
                            }
                            Ok(Node::Group {
                                index: None,
                                inner: Box::new(inner),
                            })
                        }
                        Some('=') => {
                            let cap_start = self.next_capture;
                            let inner = self.parse_alt()?;
                            let cap_end = self.next_capture;
                            if self.bump() != Some(')') {
                                return Err(String::from("SyntaxError: Unterminated lookahead"));
                            }
                            Ok(Node::Lookahead {
                                positive: true,
                                inner: Box::new(inner),
                                cap_start,
                                cap_end,
                            })
                        }
                        Some('!') => {
                            let cap_start = self.next_capture;
                            let inner = self.parse_alt()?;
                            let cap_end = self.next_capture;
                            if self.bump() != Some(')') {
                                return Err(String::from("SyntaxError: Unterminated lookahead"));
                            }
                            Ok(Node::Lookahead {
                                positive: false,
                                inner: Box::new(inner),
                                cap_start,
                                cap_end,
                            })
                        }
                        _ => Err(String::from("SyntaxError: Invalid group in regular expression")),
                    }
                } else {
                    let idx = self.next_capture;
                    self.next_capture += 1;
                    let inner = self.parse_alt()?;
                    if self.bump() != Some(')') {
                        return Err(String::from("SyntaxError: Unterminated capturing group"));
                    }
                    Ok(Node::Group {
                        index: Some(idx),
                        inner: Box::new(inner),
                    })
                }
            }
            '[' => self.parse_char_class(),
            '\\' => self.parse_escape_atom(),
            other => Ok(Node::Literal(other)),
        }
    }

    fn parse_char_class(&mut self) -> Result<Node, String> {
        let negated = if self.peek() == Some('^') {
            self.bump();
            true
        } else {
            false
        };
        let mut items = Vec::new();
        // Per ECMA-262 15.10.2.13, `[]` is an EMPTY class (first `]` closes immediately!).
        while let Some(c) = self.peek() {
            if c == ']' {
                self.bump();
                return Ok(Node::CharClass { negated, items });
            }
            let first = self.parse_class_atom()?;
            if let ClassItem::Char(lo) = first
                && self.peek() == Some('-')
                && self.chars.get(self.pos + 1).copied() != Some(']')
            {
                self.bump(); // '-'
                let second = self.parse_class_atom()?;
                if let ClassItem::Char(hi) = second {
                    if lo > hi {
                        return Err(String::from(
                            "SyntaxError: Range out of order in character class",
                        ));
                    }
                    items.push(ClassItem::Range(lo, hi));
                } else {
                    items.push(ClassItem::Char(lo));
                    items.push(ClassItem::Char('-'));
                    items.push(second);
                }
            } else {
                items.push(first);
            }
        }
        Err(String::from(
            "SyntaxError: Unterminated character class in regular expression",
        ))
    }

    fn parse_class_atom(&mut self) -> Result<ClassItem, String> {
        let c = self
            .bump()
            .ok_or_else(|| String::from("SyntaxError: Unterminated character class"))?;
        if c != '\\' {
            return Ok(ClassItem::Char(c));
        }
        let esc = self
            .bump()
            .ok_or_else(|| String::from("SyntaxError: Trailing backslash"))?;
        match esc {
            'd' => Ok(ClassItem::Digit(false)),
            'D' => Ok(ClassItem::Digit(true)),
            'w' => Ok(ClassItem::Word(false)),
            'W' => Ok(ClassItem::Word(true)),
            's' => Ok(ClassItem::Space(false)),
            'S' => Ok(ClassItem::Space(true)),
            'b' => Ok(ClassItem::Char('\u{0008}')),
            'n' => Ok(ClassItem::Char('\n')),
            'r' => Ok(ClassItem::Char('\r')),
            't' => Ok(ClassItem::Char('\t')),
            'f' => Ok(ClassItem::Char('\u{000C}')),
            'v' => Ok(ClassItem::Char('\u{000B}')),
            '0' => Ok(ClassItem::Char(self.parse_octal_from('0'))),
            'x' => Ok(ClassItem::Char(self.parse_hex(2).unwrap_or('x'))),
            'u' => Ok(ClassItem::Char(self.parse_unicode_escape().unwrap_or('u'))),
            'p' | 'P' => {
                let neg = esc == 'P';
                if self.peek() == Some('{') {
                    let prop = self.parse_braced_name();
                    Ok(self.unicode_prop_class_item(&prop, neg))
                } else {
                    Ok(ClassItem::Char(esc))
                }
            }
            other => Ok(ClassItem::Char(other)),
        }
    }

    fn parse_escape_atom(&mut self) -> Result<Node, String> {
        let esc = self
            .bump()
            .ok_or_else(|| String::from("SyntaxError: Trailing backslash in regular expression"))?;
        match esc {
            'd' => Ok(Node::CharClass {
                negated: false,
                items: vec![ClassItem::Digit(false)],
            }),
            'D' => Ok(Node::CharClass {
                negated: false,
                items: vec![ClassItem::Digit(true)],
            }),
            'w' => Ok(Node::CharClass {
                negated: false,
                items: vec![ClassItem::Word(false)],
            }),
            'W' => Ok(Node::CharClass {
                negated: false,
                items: vec![ClassItem::Word(true)],
            }),
            's' => Ok(Node::CharClass {
                negated: false,
                items: vec![ClassItem::Space(false)],
            }),
            'S' => Ok(Node::CharClass {
                negated: false,
                items: vec![ClassItem::Space(true)],
            }),
            'b' => Ok(Node::WordBoundary { negated: false }),
            'B' => Ok(Node::WordBoundary { negated: true }),
            'n' => Ok(Node::Literal('\n')),
            'r' => Ok(Node::Literal('\r')),
            't' => Ok(Node::Literal('\t')),
            'f' => Ok(Node::Literal('\u{000C}')),
            'v' => Ok(Node::Literal('\u{000B}')),
            '0' => Ok(Node::Literal(self.parse_octal_from('0'))),
            '1'..='9' => {
                let mut num = (esc as u32 - '0' as u32) as usize;
                while let Some(d) = self.peek().filter(|c| c.is_ascii_digit()) {
                    let cand = num * 10 + (d as u32 - '0' as u32) as usize;
                    if cand <= self.total_captures {
                        num = cand;
                        self.bump();
                    } else {
                        break;
                    }
                }
                if num <= self.total_captures {
                    Ok(Node::BackRef(num))
                } else {
                    Ok(Node::Literal(char::from_u32(num as u32).unwrap_or('\0')))
                }
            }
            'x' => Ok(Node::Literal(self.parse_hex(2).unwrap_or('x'))),
            'u' => Ok(Node::Literal(self.parse_unicode_escape().unwrap_or('u'))),
            'p' | 'P' => {
                let neg = esc == 'P';
                if self.peek() == Some('{') {
                    let prop = self.parse_braced_name();
                    Ok(Node::CharClass {
                        negated: false,
                        items: vec![self.unicode_prop_class_item(&prop, neg)],
                    })
                } else {
                    Ok(Node::Literal(esc))
                }
            }
            other => Ok(Node::Literal(other)),
        }
    }

    fn parse_octal_from(&mut self, first: char) -> char {
        let mut val = (first as u32) - ('0' as u32);
        let mut digits = 1;
        while digits < 3 {
            if let Some(d) = self.peek().filter(|&c| ('0'..='7').contains(&c)) {
                let cand = val * 8 + (d as u32 - '0' as u32);
                if cand <= 255 {
                    val = cand;
                    self.bump();
                    digits += 1;
                    continue;
                }
            }
            break;
        }
        char::from_u32(val).unwrap_or('\0')
    }

    fn parse_hex(&mut self, count: usize) -> Option<char> {
        let val = self.parse_hex_u32(count)?;
        char::from_u32(val)
    }

    fn parse_hex_u32(&mut self, count: usize) -> Option<u32> {
        if self.pos + count > self.chars.len() {
            return None;
        }
        let mut val = 0u32;
        for k in 0..count {
            let d = self.chars[self.pos + k].to_digit(16)?;
            val = (val << 4) | d;
        }
        self.pos += count;
        Some(val)
    }

    fn parse_unicode_escape(&mut self) -> Option<char> {
        if self.peek() == Some('{') {
            let saved = self.pos;
            self.bump(); // '{'
            let mut val = 0u32;
            let mut digits = 0usize;
            while let Some(c) = self.peek() {
                if c == '}' {
                    self.bump();
                    if digits > 0 {
                        return char::from_u32(val).or(Some('\u{FFFD}'));
                    }
                    break;
                }
                if let Some(d) = c.to_digit(16) {
                    val = val.saturating_mul(16).saturating_add(d);
                    digits += 1;
                    self.bump();
                } else {
                    break;
                }
            }
            self.pos = saved;
            return None;
        }
        let hi = self.parse_hex_u32(4)?;
        if (0xD800..=0xDBFF).contains(&hi)
            && self.chars.get(self.pos) == Some(&'\\')
            && self.chars.get(self.pos + 1) == Some(&'u')
        {
            let saved = self.pos;
            self.pos += 2;
            if let Some(lo) = self.parse_hex_u32(4)
                && (0xDC00..=0xDFFF).contains(&lo)
            {
                let cp = 0x10000 + ((hi - 0xD800) << 10) + (lo - 0xDC00);
                if let Some(ch) = char::from_u32(cp) {
                    return Some(ch);
                }
            }
            self.pos = saved;
        }
        if (0xD800..=0xDFFF).contains(&hi) {
            // Unpaired UTF-16 surrogate in JS regex: map to adjacent valid scalar preserving range order
            return Some(if hi <= 0xDBFF { '\u{D7FF}' } else { '\u{E000}' });
        }
        char::from_u32(hi)
    }

    fn parse_braced_name(&mut self) -> String {
        self.bump(); // '{'
        let mut s = String::new();
        while let Some(c) = self.bump() {
            if c == '}' {
                break;
            }
            s.push(c);
        }
        s
    }

    fn unicode_prop_class_item(&self, prop: &str, negated: bool) -> ClassItem {
        match prop {
            "Nd" | "Number" | "N" => ClassItem::Digit(negated),
            "White_Space" | "Space_Separator" | "Zs" | "Z" => ClassItem::Space(negated),
            "Alphabetic" | "Letter" | "L" | "Lu" | "Ll" | "Lt" | "Lm" | "Lo" | "ID_Start"
            | "ID_Continue" => ClassItem::Word(negated),
            _ => ClassItem::Word(negated),
        }
    }

    fn parse_quantifier(
        &mut self,
        atom: Node,
        cap_start: usize,
        cap_end: usize,
    ) -> Result<Node, String> {
        let (min, max) = match self.peek() {
            Some('*') => {
                self.bump();
                (0, None)
            }
            Some('+') => {
                self.bump();
                (1, None)
            }
            Some('?') => {
                self.bump();
                (0, Some(1))
            }
            Some('{') => {
                let save = self.pos;
                self.bump();
                if let Some((mn, mx)) = self.try_parse_brace_quant() {
                    (mn, mx)
                } else {
                    self.pos = save;
                    return Ok(atom);
                }
            }
            _ => return Ok(atom),
        };
        let lazy = if self.peek() == Some('?') {
            self.bump();
            true
        } else {
            false
        };
        Ok(Node::Quant {
            inner: Box::new(atom),
            min,
            max,
            lazy,
            cap_start,
            cap_end,
        })
    }

    fn try_parse_brace_quant(&mut self) -> Option<(usize, Option<usize>)> {
        let mut min_s = String::new();
        while let Some(d) = self.peek().filter(|c| c.is_ascii_digit()) {
            min_s.push(d);
            self.bump();
        }
        if min_s.is_empty() {
            return None;
        }
        let min = min_s.parse::<usize>().ok()?;
        match self.bump() {
            Some('}') => Some((min, Some(min))),
            Some(',') => {
                if self.peek() == Some('}') {
                    self.bump();
                    return Some((min, None));
                }
                let mut max_s = String::new();
                while let Some(d) = self.peek().filter(|c| c.is_ascii_digit()) {
                    max_s.push(d);
                    self.bump();
                }
                if self.bump() != Some('}') || max_s.is_empty() {
                    return None;
                }
                let max = max_s.parse::<usize>().ok()?;
                Some((min, Some(max)))
            }
            _ => None,
        }
    }
}
