//! Scratch-built ECMAScript (ES3/ES5+) Regular Expression Parser & Backtracking Matcher.
//!
//! Includes syntax validation (empty classes `[]`, unmatched `)` SyntaxError),
//! capturing/non-capturing groups, positive/negative lookaheads `(?=...)`/`(?!...)`,
//! forward & unmatched backreferences (`\1`..`\99`), NUL (`\0`) & octal escapes,
//! character classes `[a-z\d\s\W]`, anchors `^ $ \b \B`, greedy/lazy quantifiers,
//! and bounded backtracking to prevent ReDoS hangs.

mod machine;
mod properties;

// Use the same Unicode version for source identifiers and named captures.
pub(crate) fn identifier_char(ch: char, first: bool) -> bool {
    use std::sync::LazyLock;
    static START: LazyLock<properties::Property> =
        LazyLock::new(|| properties::Property::parse("ID_Start").unwrap());
    static CONTINUE: LazyLock<properties::Property> =
        LazyLock::new(|| properties::Property::parse("ID_Continue").unwrap());
    matches!(ch, '$' | '_') || if first {
        START.contains(ch)
    } else {
        CONTINUE.contains(ch) || matches!(ch, '\u{200c}' | '\u{200d}')
    }
}
pub(crate) fn soft_dotted(c:char)->bool {
    static SET:std::sync::OnceLock<properties::Property>=std::sync::OnceLock::new();
    SET.get_or_init(||properties::Property::parse("Soft_Dotted").unwrap()).contains(c)
}
mod sets;
use crate::value::JsString;

#[derive(Debug, Clone)]
pub struct RegexMatch<S = String> {
    pub start_byte: usize,
    pub end_byte: usize,
    pub start: usize,
    pub end: usize,
    pub indices: Vec<Option<(usize, usize)>>,
    /// `captures[0]` is the full match; `captures[1..]` are capturing groups `1..=N`.
    pub captures: Vec<Option<S>>,
}

/// Parsed literal metadata is immutable. Every evaluation still creates
/// a distinct RegExp object with its own mutable lastIndex.
#[derive(Debug, Clone)]
pub struct Pattern {
    pub(crate) source: String,
    pub(crate) flags: String,
    pub(crate) code: CompiledRegex,
}
impl Pattern {
    pub(crate) fn new(source: String, flags: String) -> Result<std::sync::Arc<Self>, String> {
        let code = CompiledRegex::compile(&source, &flags)?;
        let flags = "dgimsuvy".chars().filter(|c| flags.contains(*c)).collect();
        Ok(std::sync::Arc::new(Self {
            source,
            flags,
            code,
        }))
    }

    /// Lower-bound heap footprint charged BEFORE compiling a regex literal so
    /// scripts packed with regex literals hit a clean `RangeError` well below
    /// worker memory ceilings instead of aborting on allocator exhaustion.
    pub(crate) fn min_estimated_bytes(source_len: usize, flags_len: usize) -> usize {
        std::mem::size_of::<Self>()
            .saturating_add(32)
            .saturating_add(source_len)
            .saturating_add(flags_len)
            .saturating_add(64)
            .saturating_add(machine::Program::min_op_bytes())
    }

    /// Additional retained heap bytes beyond [`Self::min_estimated_bytes`] for
    /// larger compiled programs and named capture tables.
    pub(crate) fn extra_estimated_bytes(&self) -> usize {
        let prog_extra = self
            .code
            .program
            .estimated_bytes()
            .saturating_sub(machine::Program::min_op_bytes());
        let names_bytes = self
            .code
            .names
            .capacity()
            .saturating_mul(std::mem::size_of::<(String, usize)>() + 24);
        prog_extra.saturating_add(names_bytes)
    }
}

#[derive(Debug, Clone)]
pub struct CompiledRegex {
    program: machine::Program,
    start_filter: Option<machine::StartFilter>,
    sticky: bool,
    unicode: bool,
    num_captures: usize,
    pub(crate) names: Vec<(String, usize)>,
    pub(crate) indices: bool,
}

#[derive(Debug, Clone, Copy)]
struct Mode {
    dot_all: bool,
    ignore_case: bool,
    unicode: bool,
    sets: bool,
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
    Modified {
        mode: Mode,
        inner: Box<Node>,
    },
    Lookahead {
        behind: bool,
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
    Literal(u32),
    CharClass {
        negated: bool,
        items: Vec<ClassItem>,
    },
    Words(Vec<Vec<char>>),
    Named(String),
    BackRef(Box<[usize]>),
}

#[derive(Debug, Clone)]
enum ClassItem {
    Char(u32),
    Range(u32, u32),
    Digit(bool),
    Word(bool),
    Space(bool),
    Singles(Box<[char]>),
    Expression(std::sync::Arc<sets::Expression>),
    Property(properties::Property, bool),
}

impl CompiledRegex {
    pub fn compile(pattern: &str, flags: &str) -> Result<Self, String> {
        if pattern.len() > 262_144 {
            return Err("SyntaxError: Regular expression exceeds the size limit".into());
        }
        for (i, c) in flags.char_indices() {
            if !"dgimsuyv".contains(c)
                || flags[..i].contains(c)
                || flags.contains('u') && flags.contains('v')
            {
                return Err("SyntaxError: Invalid regular expression flags".into());
            }
        }
        // In non-Unicode patterns, two code units form two atoms. Expanding
        // literals to fixed-width escapes preserves quantifier binding.
        let expanded;
        let source = if !flags.contains(['u', 'v']) && pattern.chars().any(|c| c.len_utf16() == 2) {
            use std::fmt::Write;
            let mut out = String::with_capacity(pattern.len());
            let mut escaped = false;
            for c in pattern.chars() {
                if c.len_utf16() == 2 {
                    if escaped {
                        out.pop();
                    }
                    for u in c.encode_utf16(&mut [0; 2]) {
                        let _ = write!(out, "\\u{u:04x}");
                    }
                } else {
                    out.push(c)
                }
                escaped = !escaped && c == '\\';
            }
            expanded = out;
            expanded.as_str()
        } else {
            pattern
        };
        let chars: Vec<char> = source.chars().collect();
        let (total_captures, named) = count_capturing_groups(&chars);
        if total_captures > 1024 {
            return Err("SyntaxError: Too many capture groups".into());
        }
        let unicode = flags.contains(['u', 'v']);
        let sets = flags.contains('v');
        let mode = Mode {
            dot_all: flags.contains('s'),
            multiline: flags.contains('m'),
            ignore_case: flags.contains('i'),
            unicode,
            sets,
        };
        let mut parser = RegexParser {
            mode,
            named,
            names: Vec::new(),
            active_names: Vec::new(),
            unicode,
            sets,
            depth: 0,
            chars: &chars,
            pos: 0,
            next_capture: 1,
            expansion: 1024 * 1024,
            total_captures,
        };
        let root = parser.parse_alt()?;
        if parser.pos < chars.len() {
            return Err(format!(
                "SyntaxError: Unexpected '{}' in regular expression",
                chars[parser.pos]
            ));
        }
        let program = machine::Program::new(&root, parser.next_capture, mode, false, &parser.names)?;
        Ok(Self {
            start_filter: program.start_filter(),
            program,
            sticky: flags.contains('y'),
            unicode,
            num_captures: parser.next_capture - 1,
            names: parser.names,
            indices: flags.contains('d'),
        })
    }

    pub fn exec(&self, text: &str, start_byte: usize) -> Option<RegexMatch> {
        self.search(text, None, start_byte, false, self.sticky, |s| {
            s.to_string()
        })
        .into_iter()
        .next()
    }
    pub fn find_all(&self, text: &str) -> Vec<RegexMatch> {
        self.search(text, None, 0, true, self.sticky, |s| s.to_string())
    }
    pub(crate) fn matches(
        &self,
        text: &JsString,
        start: usize,
        all: bool,
        split: bool,
    ) -> Vec<RegexMatch<JsString>> {
        self.search(text, Some(text), start, all, self.sticky && !split, |s| s)
    }

    fn input<'a>(
        &self,
        text: &'a str,
        js: Option<&JsString>,
        offset: usize,
    ) -> Option<(Input<'a>, usize)> {
        if offset > js.map_or(text.len(), JsString::utf16_len) || text.len() > 16 * 1024 * 1024 {
            return None;
        }
        let chars = Input::new(text, js.and_then(JsString::raw_units), self.unicode);
        let pos = chars.position(offset, js.is_some());
        Some((chars, pos))
    }

    /// RegExp.test must still update the legacy RegExp statics. Without
    /// capture groups, keep only the full match and skip the indices array.
    pub(crate) fn test_match(&self, text: &JsString, start: usize) -> Option<RegexMatch<JsString>> {
        if self.num_captures != 0 {
            return self.matches(text, start, false, false).into_iter().next();
        }
        let (chars, pos) = self.input(text, Some(text), start)?;
        let mut matcher = machine::Matcher::new(&chars);
        let (begin, end) = matcher.find(
            &self.program, self.start_filter.as_ref(), pos, self.sticky,
            &mut machine::State::default(),
        ).ok()??;
        let (start_byte, start) = chars.offsets(begin);
        let (end_byte, finish) = chars.offsets(end);
        Some(RegexMatch {
            start_byte,
            end_byte,
            start,
            end: finish,
            indices: Vec::new(),
            captures: vec![Some(chars.slice(text, text.raw_units(), begin, end))],
        })
    }

    fn search<S>(
        &self,
        text: &str,
        js: Option<&JsString>,
        offset: usize,
        global: bool,
        sticky: bool,
        capture: impl Fn(JsString) -> S,
    ) -> Vec<RegexMatch<S>> {
        let mut results = Vec::new();
        let Some((chars, mut pos)) = self.input(text, js, offset) else {
            return results;
        };
        let raw = js.and_then(JsString::raw_units);
        let mut matcher = machine::Matcher::new(&chars);
        let mut state = machine::State::default();
        let mut size = 0usize;
        while pos <= chars.len() && results.len() < 100_000 {
            match matcher.find(&self.program, self.start_filter.as_ref(), pos, sticky, &mut state) {
                Ok(Some((begin, end))) => {
                    pos = begin;
                    let caps = &mut state.slots;
                    let (start_byte, start) = chars.offsets(pos);
                    let (end_byte, finish) = chars.offsets(end);
                    let mut indices = Vec::new();
                    caps[0] = Some((pos, end));
                    let mut captures = Vec::with_capacity(self.num_captures + 1);
                    for reg in &caps[..=self.num_captures] {
                        let substr = reg.map(|(a, b)| chars.slice(text, raw, a, b));
                        if self.indices {
                            indices
                                .push(reg.map(|(a, b)| (chars.offsets(a).1, chars.offsets(b).1)));
                            size += 24;
                        }
                        size += 32 + substr.as_ref().map_or(0, |s| s.len());
                        if size > 64 * 1024 * 1024 {
                            return results;
                        }
                        captures.push(substr.map(&capture));
                    }
                    results.push(RegexMatch {
                        start_byte,
                        start,
                        end: finish,
                        indices,
                        end_byte,
                        captures,
                    });
                    if !global {
                        break;
                    }
                    pos = end.max(pos + 1);
                }
                _ => break,
            }
        }
        results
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
}

// Most patterns run on ASCII URLs, property names or short identifiers.
// In that case byte, code-point and JS UTF-16 offsets coincide. Borrow the
// original bytes and do not allocate a character vector on every test.
enum Input<'a> {
    Ascii(&'a [u8]),
    Mapped(Vec<(u32, u32, u32)>, usize, usize),
}
impl<'a> Input<'a> {
    fn new(text: &'a str, raw: Option<&[u16]>, unicode: bool) -> Self {
        if text.is_ascii() {
            return Self::Ascii(text.as_bytes());
        }
        let mut u = 0usize;
        let mut chars = Vec::with_capacity(text.chars().count());
        for (b, c) in text.char_indices() {
            if !unicode && c.len_utf16() == 2 {
                for unit in c.encode_utf16(&mut [0; 2]) {
                    chars.push((b as u32, *unit as u32, u as u32));
                    u += 1;
                }
            } else {
                let value = if c == char::REPLACEMENT_CHARACTER {
                    raw.map_or(c as u32, |units| units[u] as u32)
                } else {
                    c as u32
                };
                chars.push((b as u32, value, u as u32));
                u += c.len_utf16()
            }
        }
        Self::Mapped(chars, text.len(), u)
    }
    fn slice(&self, text: &str, raw: Option<&[u16]>, from: usize, to: usize) -> JsString {
        let (a, i) = self.offsets(from);
        let (b, j) = self.offsets(to);
        if let Some(units) = raw {
            return JsString::from_units(&units[i..j]);
        }
        if from < to
            && ((from > 0 && self.offsets(from - 1).0 == a)
                || (to < self.len() && self.offsets(to - 1).0 == b))
        {
            // Only a non-Unicode match can split a valid surrogate pair.
            // These programs read exactly one UTF-16 unit at each step.
            let units = (from..to).map(|k| self.at(k) as u16).collect::<Vec<_>>();
            return JsString::from_units(&units);
        }
        JsString::from(&text[a..b])
    }
    fn len(&self) -> usize {
        match self {
            Self::Ascii(b) => b.len(),
            Self::Mapped(v, ..) => v.len(),
        }
    }
    fn at(&self, i: usize) -> u32 {
        match self {
            Self::Ascii(b) => b[i] as u32,
            Self::Mapped(v, ..) => v[i].1,
        }
    }
    fn offsets(&self, i: usize) -> (usize, usize) {
        match self {
            Self::Ascii(_) => (i, i),
            Self::Mapped(v, b, u) => v.get(i).map_or((*b, *u), |x| (x.0 as usize, x.2 as usize)),
        }
    }
    fn position(&self, index: usize, by_unit: bool) -> usize {
        match self {
            Self::Ascii(_) => index,
            Self::Mapped(v, ..) if by_unit => {
                let pos = v.partition_point(|x| x.2 < index as u32);
                if v.get(pos).is_some_and(|x| x.2 > index as u32)
                    || pos == v.len() && index < self.offsets(pos).1
                {
                    pos.saturating_sub(1)
                } else {
                    pos
                }
            }
            Self::Mapped(v, ..) => v.partition_point(|x| x.0 < index as u32),
        }
    }
}
fn is_line_terminator(c: u32) -> bool {
    matches!(c, 10 | 13 | 0x2028 | 0x2029)
}
fn is_word_char(c: u32, re: &Mode) -> bool {
    (c < 128 && ((c as u8).is_ascii_alphanumeric() || c == 95))
        || (re.unicode && re.ignore_case && matches!(c, 0x17f | 0x212a))
}

pub(crate) fn is_js_whitespace(c: char) -> bool {
    (c != '\u{85}' && c.is_whitespace()) || c == '\u{FEFF}'
}
fn chars_eq(a: u32, b: u32, re: &Mode) -> bool {
    a == b
        || re.ignore_case
            && if a < 128 && b < 128 {
                (a as u8).eq_ignore_ascii_case(&(b as u8))
            } else {
                char::from_u32(a)
                    .is_some_and(|ch| properties::folded(ch, re.unicode, |v| v as u32 == b))
            }
}
fn class_item_matches(item: &ClassItem, ch: u32, re: &Mode) -> bool {
    match *item {
        ClassItem::Char(c) => chars_eq(ch, c, re),
        ClassItem::Range(lo, hi) => {
            if re.ignore_case
                && let Some(c) = char::from_u32(ch)
            {
                properties::folded(c, re.unicode, |v| (lo..=hi).contains(&(v as u32)))
            } else {
                (lo..=hi).contains(&ch)
            }
        }
        ClassItem::Expression(ref set) => set.test(ch, re),
        ClassItem::Singles(ref chars) => {
            char::from_u32(ch).is_some_and(|c| chars.binary_search(&sets::canonical(c, re)).is_ok())
        }
        ClassItem::Property(p, neg) => {
            if re.ignore_case
                && let Some(c) = char::from_u32(ch)
            {
                // /iu complements before canonicalization, /iv after.
                if re.sets {
                    properties::folded(c, true, |v| p.contains(v)) != neg
                } else {
                    properties::folded(c, true, |v| p.contains(v) != neg)
                }
            } else {
                p.contains_point(ch) != neg
            }
        }
        ClassItem::Digit(neg) => (48..=57).contains(&ch) != neg,
        ClassItem::Word(neg) => is_word_char(ch, re) != neg,
        ClassItem::Space(neg) => char::from_u32(ch).is_some_and(is_js_whitespace) != neg,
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

fn count_capturing_groups(chars: &[char]) -> (usize, bool) {
    let mut named = false;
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
                } else if chars.get(i + 2) == Some(&'<')
                    && !matches!(chars.get(i + 3), Some('=' | '!'))
                {
                    count += 1;
                    named = true;
                }
            }
            _ => {}
        }
        i += 1;
    }
    (count, named)
}

struct RegexParser<'a> {
    mode: Mode,
    named: bool,
    names: Vec<(String, usize)>,
    active_names: Vec<usize>,
    unicode: bool,
    sets: bool,
    chars: &'a [char],
    pos: usize,
    next_capture: usize,
    expansion: usize,
    depth: usize,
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
        if self.depth >= 512 || ferrum_platform::stack_is_low() {
            return Err("SyntaxError: Regular expression nesting limit".into());
        }
        self.depth += 1;
        let initial = self.active_names.len();
        let before = self.names.len();
        let mut branches = vec![self.parse_seq()?];
        while self.peek() == Some('|') {
            self.bump();
            self.active_names.truncate(initial);
            branches.push(self.parse_seq()?);
        }
        // A name may appear in distinct disjunction branches, provided
        // they cannot both participate in one match.
        self.active_names.truncate(initial);
        self.active_names.extend(before..self.names.len());
        self.depth -= 1;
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
            '{' if {
                let save = self.pos;
                let is_range = self.try_parse_brace_quant().is_some();
                self.pos = save;
                is_range
            } =>
            {
                Err("SyntaxError: Nothing to repeat".into())
            }
            '*' | '+' | '?' => Err(format!(
                "SyntaxError: Nothing to repeat before '{c}' in regular expression"
            )),
            '(' => self.parse_group(),
            '[' => self.parse_char_class(),
            '\\' => self.parse_escape_atom(),
            ']' | '{' | '}' if self.unicode => {
                Err("SyntaxError: invalid regular expression punctuation".into())
            }
            other => Ok(Node::Literal(other as u32)),
        }
    }

    fn group_name(&mut self) -> Result<String, String> {
        const BAD: &str = "SyntaxError: Invalid capture group name";
        let mut name = String::new();
        loop {
            let c = match self.bump() {
                Some('>') if !name.is_empty() => return Ok(name),
                Some('\\') if self.bump() == Some('u') => {
                    let save = std::mem::replace(&mut self.unicode, true);
                    let value = self
                        .parse_unicode_escape()
                        .and_then(char::from_u32)
                        .ok_or(BAD)?;
                    self.unicode = save;
                    value
                }
                Some(c) => c,
                _ => return Err(BAD.into()),
            };
            if !identifier_char(c, name.is_empty()) {
                return Err(BAD.into());
            }
            name.push(c);
        }
    }
    fn parse_group(&mut self) -> Result<Node, String> {
        let mut name = None;
        let mut capture = true;
        let mut assertion = None;
        let original = self.mode;
        let mut modified = false;
        let cap_start = self.next_capture;
        if self.peek() == Some('?') {
            self.bump();
            capture = false;
            match self.peek() {
                Some(':') => {
                    self.bump();
                }
                Some('=' | '!') => assertion = Some((self.bump() == Some('='), false)),
                Some('<') => {
                    self.bump();
                    if matches!(self.peek(), Some('=' | '!')) {
                        assertion = Some((self.bump() == Some('='), true))
                    } else {
                        name = Some(self.group_name()?);
                        capture = true;
                    }
                }
                Some('i' | 'm' | 's' | '-') => {
                    let mut plus = true;
                    let mut seen = 0u8;

                    loop {
                        let (bit, flag) = match self.bump() {
                            Some('i') => (1, &mut self.mode.ignore_case),
                            Some('m') => (2, &mut self.mode.multiline),
                            Some('s') => (4, &mut self.mode.dot_all),
                            Some('-') if plus => {
                                plus = false;

                                continue;
                            }
                            Some(':') if seen != 0 => break,
                            _ => {
                                return Err(
                                    "SyntaxError: Invalid regular expression modifiers".into()
                                );
                            }
                        };
                        if seen & bit != 0 {
                            return Err("SyntaxError: Duplicate regular expression modifier".into());
                        }

                        seen |= bit;
                        *flag = plus;
                    }
                    modified = true;
                }
                _ => return Err("SyntaxError: Invalid group in regular expression".into()),
            }
        }
        if let Some(name) = name {
            if self.active_names.iter().any(|&i| self.names[i].0 == name) {
                return Err("SyntaxError: Duplicate capture group name".into());
            }
            self.active_names.push(self.names.len());
            self.names.push((name, self.next_capture));
        }
        if capture {
            self.next_capture += 1;
        }
        let inner = Box::new(self.parse_alt()?);
        if self.bump() != Some(')') {
            return Err("SyntaxError: Unterminated group".into());
        }
        let mode = std::mem::replace(&mut self.mode, original);
        Ok(if let Some((positive, behind)) = assertion {
            Node::Lookahead {
                behind,
                positive,
                inner,
                cap_start,
                cap_end: self.next_capture,
            }
        } else if modified {
            Node::Modified { mode, inner }
        } else {
            Node::Group {
                index: capture.then_some(cap_start),
                inner,
            }
        })
    }

    fn parse_char_class(&mut self) -> Result<Node, String> {
        if self.sets {
            return self.set_class();
        }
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
                    if self.unicode {
                        return Err("SyntaxError: invalid character range endpoint".into());
                    }
                    items.push(ClassItem::Char(lo));
                    items.push(ClassItem::Char('-' as u32));
                    items.push(second);
                }
            } else {
                if self.unicode
                    && self.peek() == Some('-')
                    && self.chars.get(self.pos + 1) != Some(&']')
                {
                    return Err("SyntaxError: invalid character range endpoint".into());
                }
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
            return Ok(ClassItem::Char(c as u32));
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
            'b' => Ok(ClassItem::Char('\u{0008}' as u32)),
            'n' => Ok(ClassItem::Char('\n' as u32)),
            'r' => Ok(ClassItem::Char('\r' as u32)),
            't' => Ok(ClassItem::Char('\t' as u32)),
            'f' => Ok(ClassItem::Char('\u{000C}' as u32)),
            'v' => Ok(ClassItem::Char('\u{000B}' as u32)),
            'p' | 'P' if self.unicode => self.property(esc == 'P'),
            other => self.escaped_char(other, true).map(ClassItem::Char),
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
            'n' => Ok(Node::Literal('\n' as u32)),
            'r' => Ok(Node::Literal('\r' as u32)),
            't' => Ok(Node::Literal('\t' as u32)),
            'f' => Ok(Node::Literal('\u{000C}' as u32)),
            'v' => Ok(Node::Literal('\u{000B}' as u32)),
            '1'..='9' => {
                let saved = self.pos;
                let mut num = (esc as u8 - b'0') as usize;
                while let Some(d) = self.peek().filter(|c| c.is_ascii_digit()) {
                    num = num
                        .saturating_mul(10)
                        .saturating_add((d as u8 - b'0') as usize);
                    self.bump();
                }
                if num <= self.total_captures {
                    return Ok(Node::BackRef(Box::new([num])));
                }
                if self.unicode {
                    return Err("SyntaxError: invalid regular expression backreference".into());
                }
                self.pos = saved;
                Ok(Node::Literal(
                    (if esc <= '7' {
                        self.parse_octal_from(esc)
                    } else {
                        esc
                    }) as u32,
                ))
            }
            'k' if self.unicode || self.named => {
                if self.bump() != Some('<') {
                    return Err("SyntaxError: Invalid named reference".into());
                }
                Ok(Node::Named(self.group_name()?))
            }
            'p' | 'P' if self.sets => self.string_property(esc == 'P'),
            'p' | 'P' if self.unicode => Ok(Node::CharClass {
                negated: false,
                items: vec![self.property(esc == 'P')?],
            }),
            other => self.escaped_char(other, false).map(Node::Literal),
        }
    }

    fn escaped_char(&mut self, c: char, in_class: bool) -> Result<u32, String> {
        if c == 'c' {
            let valid = self.peek().is_some_and(|v| {
                v.is_ascii_alphabetic()
                    || !self.unicode && in_class && (v == '_' || v.is_ascii_digit())
            });
            if valid {
                return Ok(((self.bump().unwrap() as u8) % 32) as u32);
            }
            if self.unicode {
                return Err("SyntaxError: invalid regular expression escape".into());
            }
            // Annex B: an invalid \c escape is a literal backslash; the
            // following c is parsed as the next character.
            self.pos -= 1;
            return Ok('\\' as u32);
        }
        let escape = match c {
            '0' if !self.peek().is_some_and(|c| c.is_ascii_digit()) => Some('\0'),
            '0'..='7' if !self.unicode => Some(self.parse_octal_from(c)),
            'x' => self.parse_hex(2),
            'u' => {
                return self
                    .parse_unicode_escape()
                    .or_else(|| (!self.unicode).then_some('u' as u32))
                    .ok_or_else(|| "SyntaxError: invalid Unicode escape".into());
            }
            c if r"^$\.*+?()[]{}|/".contains(c)
                || in_class && (c == '-' || self.sets && "!#%&,:;<=>@~`".contains(c)) =>
            {
                Some(c)
            }
            _ => None,
        };
        match escape {
            Some(value) => Ok(value as u32),
            None if !self.unicode => Ok(c as u32),
            _ => Err("SyntaxError: invalid regular expression escape".into()),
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

    fn parse_unicode_escape(&mut self) -> Option<u32> {
        if self.unicode && self.peek() == Some('{') {
            let saved = self.pos;
            self.bump(); // '{'
            let mut val = 0u32;
            let mut digits = 0usize;
            while let Some(c) = self.peek() {
                if c == '}' {
                    self.bump();
                    if digits > 0 {
                        return (val <= 0x10ffff).then_some(val);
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
        if self.unicode
            && (0xD800..=0xDBFF).contains(&hi)
            && self.chars.get(self.pos) == Some(&'\\')
            && self.chars.get(self.pos + 1) == Some(&'u')
        {
            let saved = self.pos;
            self.pos += 2;
            if let Some(lo) = self.parse_hex_u32(4)
                && (0xDC00..=0xDFFF).contains(&lo)
            {
                let cp = 0x10000 + ((hi - 0xD800) << 10) + (lo - 0xDC00);
                return Some(cp);
            }
            self.pos = saved;
        }
        Some(hi)
    }

    fn property_name(&mut self) -> Result<String, String> {
        const INVALID: &str = "SyntaxError: invalid Unicode property";
        if self.bump() != Some('{') {
            return Err(INVALID.into());
        }
        let start = self.pos;
        while self
            .peek()
            .is_some_and(|v| v.is_ascii_alphanumeric() || matches!(v, '=' | '_'))
        {
            self.bump();
        }
        let end = self.pos;
        if end == start || self.bump() != Some('}') {
            return Err(INVALID.into());
        }
        Ok(self.chars[start..end].iter().collect::<String>())
    }
    fn property(&mut self, neg: bool) -> Result<ClassItem, String> {
        const INVALID: &str = "SyntaxError: invalid Unicode property";
        let raw = self.property_name()?;
        properties::Property::parse(&raw)
            .map(|p| ClassItem::Property(p, neg))
            .ok_or_else(|| INVALID.into())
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
        if matches!(
            atom,
            Node::AnchorStart | Node::AnchorEnd | Node::WordBoundary { .. }
        ) || matches!(atom, Node::Lookahead { behind: true, .. })
            || self.unicode && matches!(atom, Node::Lookahead { .. })
        {
            return Err("SyntaxError: quantified assertion".into());
        }
        if max.is_some_and(|limit| limit < min) {
            return Err("SyntaxError: Invalid quantifier range".into());
        }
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

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn groups_backtrack_over_the_suffix() {
        let re = CompiledRegex::compile(r"^(open|close) \[(.*?)\] (.+?)( optional)?$", "").unwrap();
        let m = re.exec("open [panel] /nested/content optional", 0).unwrap();
        assert_eq!(m.captures[2].as_deref(), Some("panel"));
        assert_eq!(m.captures[3].as_deref(), Some("/nested/content"));
        assert_eq!(m.captures[4].as_deref(), Some(" optional"));
        let re = CompiledRegex::compile(r"^(ab|a)+b$", "").unwrap();
        assert_eq!(
            re.exec("abab", 0).unwrap().captures[1].as_deref(),
            Some("a")
        );
        assert!(
            CompiledRegex::compile(r"^(a*)ab\1$", "")
                .unwrap()
                .exec("aaabaa", 0)
                .is_some()
        );
        assert!(
            CompiledRegex::compile(r"^(?=(a+))a*b\1$", "")
                .unwrap()
                .exec("aaabaa", 0)
                .is_none()
        );
    }
    #[test]
    fn lookbehind_disjoint_names_and_scoped_flags() {
        let re = CompiledRegex::compile(r"(?<=([ab]+)([bc]+))$", "u").unwrap();
        let got = re.exec("abc", 0).unwrap();
        assert_eq!(got.captures[1].as_deref(), Some("a"));
        assert_eq!(got.captures[2].as_deref(), Some("bc"));
        for (pattern, text) in [
            (r"(?<!ba)c", "abc"),
            (r"(?s-:.)", "\n"),
            (r"(?<=(?<слово>\w+)-)\k<слово>", "abc-abc"),
            (r"(?<=\1(\w))x", "aax"),
            (r"(?<=(?=ab)ab)c", "abc"),
            (r"^(?:(?<a>one)|(?<a>two))\k<a>$", "twotwo"),
            (r"^(?i:ya(?-i:nd))ex$", "YAndex"),
            (r"(?s:(?m:^a).b)", "\na\nb"),
        ] {
            assert!(
                CompiledRegex::compile(pattern, "u")
                    .unwrap()
                    .exec(text, 0)
                    .is_some(),
                "{pattern}"
            )
        }
        for (pattern, text) in [
            (r"(?<!ba)c", "bac"),
            (r"(?<=\1(\w))x", "abx"),
            (r"^(?i:ya(?-i:nd))ex$", "YAndEX"),
        ] {
            assert!(
                CompiledRegex::compile(pattern, "u")
                    .unwrap()
                    .exec(text, 0)
                    .is_none(),
                "{pattern}"
            )
        }
        for pattern in [
            r"(?<x>a)(?<x>b)",
            r"(?<1>a)",
            r"(?<x>a)\k<y>",
            r"(?i-i:)",
            r"(?<=y)*",
            r"(?-:)",
        ] {
            assert!(CompiledRegex::compile(pattern, "u").is_err(), "{pattern}")
        }
    }
    #[test]
    fn unicode_property_escapes_and_case_closure() {
        let check =
            |p: &str, f: &str, t: &str| CompiledRegex::compile(p, f).unwrap().exec(t, 0).is_some();
        for (p, f, t) in [
            (r"^\p{Script_Extensions=Cyrillic}+$", "u", "Привет"),
            (r"^[\p{L}\p{M}]+$", "u", "яйα"),
            (r"^\P{Lowercase_Letter}$", "iu", "a"),
            (r"^\p{Number}+$", "v", "٧८½"),
            (r"^\p{Extended_Pictographic}+$", "u", "🦀☀"),
            (r"^[A-Z]+$", "iu", "ſKK"),
            (r"^\b\w+\b$", "ui", "ſK"),
            (r"^([А-ЯЁ]+)-\1$", "i", "ёж-ЁЖ"),
            (r"^\u{1F980}$", "u", "🦀"),
            (r"^\p{Lu}$", "", "p{Lu}"),
            (r"^\s$", "u", "\u{FEFF}"),
        ] {
            assert!(check(p, f, t), "{p}/{f} {t}");
        }
        for (p, f, t) in [
            (r"^\P{Lowercase_Letter}$", "iv", "a"),
            (r"\p{L}", "u", "1"),
            (r"\s", "u", "\u{85}"),
            (r"\w", "i", "K"),
            (r"\p{Script=Cyrillic}", "u", "x"),
            (r"^[A-z]$", "i", "0"),
        ] {
            assert!(!check(p, f, t), "{p}/{f} {t}");
        }
        for p in [
            r"\p",
            r"\p{}",
            r"\p{Foo}",
            r"\P{Script=latin}",
            r"[\p{Ll}-f]",
            r"\p{gc=Lu",
            r"\p{lu}",
            r"\x",
            r"\u{110000}",
            r"\xA",
            r"\8",
            r"\09",
            r"\q",
            r"\-",
        ] {
            assert!(CompiledRegex::compile(p, "u").is_err(), "{p}");
        }
    }

    #[test]
    fn filtered_and_unfiltered_search_have_identical_captures_and_offsets() {
        for (pat, flags) in [
            ("(ab|bc)|(c+)", "idg"),
            (r"(a)?b|", "g"),
            (r"((ab)+)|a(\d)\3", "g"),
            (r"(?:aaa|b+|[A-Z])", "iu"),
            (r"(?<=a)(b)|(?:[^\s]+)", "u"),
            (r"((?i:ab)|cd)|[0-9]+", "g"),
            (r"^a", "m"),
            (r"^a|b", ""),
            (r"[a-z]+?", "y"),
            (r"a*", "g"),
            (r"\uD800|[ka-z]", "iu"),
            // A8/A9/A10 shapes: single-byte, case-fold byte, two-byte, range,
            // folded range, space, word, general mask, non-ASCII class, backrefs.
            (r"needle", "gd"),
            (r"needle", "gid"),
            (r"foo|bar", "gd"),
            (r"[0-9]+", "gd"),
            (r"[a-z]+", "gi"),
            (r"\s+", "g"),
            (r"\w+", "g"),
            (r"[0-9a-fA-F]+", "g"),
            (r"[^z]+", "g"),
            (r"[а-я]+", "g"),
            (r"([a-z]+)-\1", "gi"),
            (r"(?<w>\w+)-\k<w>", "g"),
            (r"!(?<=\1-([a-z]+)!)", "g"),
        ] {
            let re = CompiledRegex::compile(pat, flags).unwrap();
            let mut reference = re.clone();
            reference.start_filter = None;

            let base_inputs = [
                "",
                "a",
                "..AB..cd5",
                "zz\nabc712",
                "🦀Kaſ",
                "a11ba22c",
                "a\nab",
                "abc-ABC!foo-foo!",
            ];
            for input in base_inputs {
                let text = JsString::from(input);
                for start in 0..=text.utf16_len() + 1 {
                    let expected = reference.matches(&text, start, true, false);
                    let got = re.matches(&text, start, true, false);
                    assert_eq!(got.len(), expected.len(), "/{pat}/{flags} {input:?} {start}");
                    let tm_got = re.test_match(&text, start);
                    let tm_exp = reference.test_match(&text, start);
                    assert_eq!(
                        tm_got.as_ref().map(|m| (m.start, m.end, m.captures.clone())),
                        tm_exp.as_ref().map(|m| (m.start, m.end, m.captures.clone())),
                        "test_match /{pat}/{flags} {input:?} {start}"
                    );
                    assert_eq!(
                        tm_got.as_ref().map(|m| m.end),
                        expected.first().map(|m| m.end),
                        "test_match vs matches /{pat}/{flags} {input:?} {start}"
                    );
                    for (a, b) in got.iter().zip(&expected) {
                        assert_eq!((a.start, a.end), (b.start, b.end));
                        assert_eq!(a.indices, b.indices);
                        assert_eq!(a.captures, b.captures);
                    }
                }
            }

            // Block-boundary sweep across 15/16, 31/32, 63/64 and lengths 0..=96+
            // (early match, late match, no match, and Mapped non-ASCII boundaries).
            for prefix_len in [0usize, 1, 14, 15, 16, 17, 30, 31, 32, 33, 62, 63, 64, 65, 95, 96] {
                let late_ascii = format!("{}needle_42 foo-foo! bar", ".".repeat(prefix_len));
                let miss_ascii = ".".repeat(prefix_len);
                let early_ascii = format!("needle{}", ".".repeat(prefix_len));
                let mapped_boundary = format!("{}🦀Kſneedle", ".".repeat(prefix_len));
                for candidate in [&late_ascii, &miss_ascii, &early_ascii, &mapped_boundary] {
                    let text = JsString::from(candidate.as_str());
                    for start in [0usize, 1, 15, 16, 31] {
                        if start <= text.utf16_len() {
                            let expected = reference.matches(&text, start, true, false);
                            let got = re.matches(&text, start, true, false);
                            assert_eq!(
                                got.len(),
                                expected.len(),
                                "boundary /{pat}/{flags} pref={prefix_len} start={start}"
                            );
                            let tm_got = re.test_match(&text, start);
                            let tm_exp = reference.test_match(&text, start);
                            assert_eq!(
                                tm_got.as_ref().map(|m| (m.start, m.end, m.captures.clone())),
                                tm_exp.as_ref().map(|m| (m.start, m.end, m.captures.clone())),
                                "boundary test_match /{pat}/{flags} pref={prefix_len} start={start}"
                            );
                            for (a, b) in got.iter().zip(&expected) {
                                assert_eq!((a.start, a.end), (b.start, b.end));
                                assert_eq!(a.indices, b.indices);
                                assert_eq!(a.captures, b.captures);
                            }
                        }
                    }
                }
            }

            // Lone surrogate UTF-16 input (Input::Mapped via raw_units).
            let mut units = vec![b'.' as u16; 32];
            units.extend_from_slice(&[0xD800, b'k' as u16, 0xDFFF, b'a' as u16, b'b' as u16]);
            let wide = JsString::from_units(&units);
            for start in [0usize, 15, 16, 31, 32, 33] {
                let expected = reference.matches(&wide, start, true, false);
                let got = re.matches(&wide, start, true, false);
                assert_eq!(got.len(), expected.len(), "wide /{pat}/{flags} start={start}");
                for (a, b) in got.iter().zip(&expected) {
                    assert_eq!((a.start, a.end), (b.start, b.end));
                    assert_eq!(a.indices, b.indices);
                    assert_eq!(a.captures, b.captures);
                }
            }
        }
    }

    #[test]
    fn long_simple_runs_keep_one_backtracking_range() {
        let s = "а".repeat(1_100_000);
        let found = CompiledRegex::compile(r"^(\p{L}+)(а{2,4})$", "u")
            .unwrap()
            .exec(&s, 0)
            .unwrap();
        assert_eq!(found.captures[1].as_ref().unwrap().len(), s.len() - 4);
        assert_eq!(found.captures[2].as_deref(), Some("аа"));
        let found = CompiledRegex::compile(r"^(a+)(b|a)\1$", "")
            .unwrap()
            .exec("aaaaa", 0)
            .unwrap();
        assert_eq!(found.captures[1].as_deref(), Some("aa"));
    }

    #[test]
    fn repetitions_use_a_bounded_heap_stack() {
        let input = format!("{}!", "a".repeat(70_000));
        let re = CompiledRegex::compile("^(a+)!$", "").unwrap();
        assert_eq!(
            re.exec(&input, 0).unwrap().captures[1]
                .as_ref()
                .unwrap()
                .len(),
            70_000
        );
        let re = CompiledRegex::compile("a*", "g").unwrap();
        assert_eq!(re.find_all("!б!").len(), 4);
        assert!(CompiledRegex::compile(&"(".repeat(2500), "").is_err());
        assert!(CompiledRegex::compile("x{3,2}", "").is_err());
        assert!(CompiledRegex::compile("a", "gg").is_err());
    }
}
