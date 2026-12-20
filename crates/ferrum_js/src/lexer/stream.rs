//! Zero-copy keyword table and streaming LL(k) token buffer (`TokenStream`)
//! backed by [`super::Lexer`].
//!
//! Normal parsing keeps only a tiny fixed lookahead window (~3 tokens) in
//! memory instead of materializing millions of tokens upfront. Short
//! speculative lookaheads (`for`-head, arrow parameters, destructuring LHS)
//! pin the window temporarily and drain consumed tokens immediately on commit
//! or rollback. Unbounded lookaheads (`arrow_after_params`, `let_before_block`,
//! `for` header scan) buffer at most [`MAX_INLINE_LOOKAHEAD`] tokens and then
//! seamlessly continue with a stack-local cloned [`super::Lexer`] in O(1) RAM.

use super::{LexTok, LexToken, Lexer, TOK_NEWLINE};
use std::collections::VecDeque;
use std::ops::ControlFlow;

/// Maximum tokens a lookahead scan may pull into `TokenStream::buf` before
/// switching to a disposable cloned `Lexer` (so huge parenthesized expressions
/// or IIFEs never materialize large token buffers).
const MAX_INLINE_LOOKAHEAD: usize = 64;

/// Unescaped ECMAScript reserved and contextual keywords stored inline in
/// [`LexTok::Kw`] with zero heap allocation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum Keyword {
    // 36 ReservedWord tokens (ECMA-262 §12.7.2 + literals true/false/null)
    Break,
    Case,
    Catch,
    Class,
    Const,
    Continue,
    Debugger,
    Default,
    Delete,
    Do,
    Else,
    Enum,
    Export,
    Extends,
    False,
    Finally,
    For,
    Function,
    If,
    Import,
    In,
    Instanceof,
    New,
    Null,
    Return,
    Super,
    Switch,
    This,
    Throw,
    True,
    Try,
    Typeof,
    Var,
    Void,
    While,
    With,
    // Strict-mode future reserved & contextual keywords
    Implements,
    Interface,
    Let,
    Package,
    Private,
    Protected,
    Public,
    Static,
    Yield,
    Async,
    Await,
    Of,
    Get,
    Set,
    From,
    As,
    Using,
    Accessor,
    Target,
    Source,
    Defer,
}

impl Keyword {
    #[inline]
    pub(crate) fn from_str(s: &str) -> Option<Self> {
        let bytes = s.as_bytes();
        match bytes.len() {
            2 => match bytes {
                b"if" => Some(Self::If),
                b"in" => Some(Self::In),
                b"do" => Some(Self::Do),
                b"of" => Some(Self::Of),
                b"as" => Some(Self::As),
                _ => None,
            },
            3 => match bytes {
                b"var" => Some(Self::Var),
                b"let" => Some(Self::Let),
                b"for" => Some(Self::For),
                b"new" => Some(Self::New),
                b"try" => Some(Self::Try),
                b"get" => Some(Self::Get),
                b"set" => Some(Self::Set),
                _ => None,
            },
            4 => match bytes {
                b"this" => Some(Self::This),
                b"else" => Some(Self::Else),
                b"true" => Some(Self::True),
                b"null" => Some(Self::Null),
                b"case" => Some(Self::Case),
                b"void" => Some(Self::Void),
                b"with" => Some(Self::With),
                b"from" => Some(Self::From),
                b"enum" => Some(Self::Enum),
                _ => None,
            },
            5 => match bytes {
                b"const" => Some(Self::Const),
                b"false" => Some(Self::False),
                b"class" => Some(Self::Class),
                b"super" => Some(Self::Super),
                b"throw" => Some(Self::Throw),
                b"while" => Some(Self::While),
                b"catch" => Some(Self::Catch),
                b"break" => Some(Self::Break),
                b"async" => Some(Self::Async),
                b"await" => Some(Self::Await),
                b"yield" => Some(Self::Yield),
                b"using" => Some(Self::Using),
                b"defer" => Some(Self::Defer),
                _ => None,
            },
            6 => match bytes {
                b"return" => Some(Self::Return),
                b"typeof" => Some(Self::Typeof),
                b"delete" => Some(Self::Delete),
                b"switch" => Some(Self::Switch),
                b"export" => Some(Self::Export),
                b"import" => Some(Self::Import),
                b"static" => Some(Self::Static),
                b"public" => Some(Self::Public),
                b"target" => Some(Self::Target),
                b"source" => Some(Self::Source),
                _ => None,
            },
            7 => match bytes {
                b"default" => Some(Self::Default),
                b"finally" => Some(Self::Finally),
                b"extends" => Some(Self::Extends),
                b"private" => Some(Self::Private),
                b"package" => Some(Self::Package),
                _ => None,
            },
            8 => match bytes {
                b"function" => Some(Self::Function),
                b"continue" => Some(Self::Continue),
                b"debugger" => Some(Self::Debugger),
                b"accessor" => Some(Self::Accessor),
                _ => None,
            },
            9 => match bytes {
                b"interface" => Some(Self::Interface),
                b"protected" => Some(Self::Protected),
                _ => None,
            },
            10 => match bytes {
                b"instanceof" => Some(Self::Instanceof),
                b"implements" => Some(Self::Implements),
                _ => None,
            },
            _ => None,
        }
    }

    #[inline]
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Break => "break",
            Self::Case => "case",
            Self::Catch => "catch",
            Self::Class => "class",
            Self::Const => "const",
            Self::Continue => "continue",
            Self::Debugger => "debugger",
            Self::Default => "default",
            Self::Delete => "delete",
            Self::Do => "do",
            Self::Else => "else",
            Self::Enum => "enum",
            Self::Export => "export",
            Self::Extends => "extends",
            Self::False => "false",
            Self::Finally => "finally",
            Self::For => "for",
            Self::Function => "function",
            Self::If => "if",
            Self::Import => "import",
            Self::In => "in",
            Self::Instanceof => "instanceof",
            Self::New => "new",
            Self::Null => "null",
            Self::Return => "return",
            Self::Super => "super",
            Self::Switch => "switch",
            Self::This => "this",
            Self::Throw => "throw",
            Self::True => "true",
            Self::Try => "try",
            Self::Typeof => "typeof",
            Self::Var => "var",
            Self::Void => "void",
            Self::While => "while",
            Self::With => "with",
            Self::Implements => "implements",
            Self::Interface => "interface",
            Self::Let => "let",
            Self::Package => "package",
            Self::Private => "private",
            Self::Protected => "protected",
            Self::Public => "public",
            Self::Static => "static",
            Self::Yield => "yield",
            Self::Async => "async",
            Self::Await => "await",
            Self::Of => "of",
            Self::Get => "get",
            Self::Set => "set",
            Self::From => "from",
            Self::As => "as",
            Self::Using => "using",
            Self::Accessor => "accessor",
            Self::Target => "target",
            Self::Source => "source",
            Self::Defer => "defer",
        }
    }

    /// `true` for the 36 non-contextual reserved words (cannot be a binding
    /// identifier or start an arrow parameter list).
    #[inline]
    pub(crate) const fn is_reserved(self) -> bool {
        (self as u8) <= (Self::With as u8)
    }
}

/// Snapshot of [`TokenStream`] cursor state for speculative backtracking.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Checkpoint {
    cursor: usize,
    logical_pos: usize,
    prev_start: u32,
    prev_end: u32,
    prev_1_was_comma: bool,
    prev_2_was_comma: bool,
}

static EOF_TOKEN: LexToken = LexToken {
    tok: LexTok::Eof,
    start: 0,
    end: 0,
    flags: TOK_NEWLINE,
};

/// Streaming token buffer with O(1) live memory under normal parsing and
/// bounded speculative checkpoints.
pub(crate) struct TokenStream<'src> {
    lexer: Lexer<'src>,
    buf: VecDeque<LexToken>,
    cursor: usize,
    pinned: usize,
    logical_pos: usize,
    prev_start: u32,
    prev_end: u32,
    prev_1_was_comma: bool,
    prev_2_was_comma: bool,
    lex_err: Option<(usize, String)>,
}

impl<'src> TokenStream<'src> {
    pub(crate) fn new(src: &'src str, module: bool, expr_ctx: bool) -> Result<Self, String> {
        let lexer = Lexer::new(src, 0, module, expr_ctx)?;
        let mut buf = VecDeque::new();
        buf.try_reserve(8)
            .map_err(|_| String::from("RangeError: JavaScript parser memory limit exceeded"))?;
        let mut stream = Self {
            lexer,
            buf,
            cursor: 0,
            pinned: 0,
            logical_pos: 0,
            prev_start: 0,
            prev_end: 0,
            prev_1_was_comma: false,
            prev_2_was_comma: false,
            lex_err: None,
        };
        stream.ensure_ahead(2);
        Ok(stream)
    }

    #[inline]
    fn push_next_from_lexer(&mut self) -> bool {
        if self.buf.back().is_some_and(|t| t.tok == LexTok::Eof) {
            return false;
        }
        let next_logical = self.logical_pos + (self.buf.len() - self.cursor);
        let tok = match self.lexer.next_token() {
            Ok(t) => t,
            Err(e) => {
                if self.lex_err.is_none() {
                    self.lex_err = Some((next_logical, e));
                }
                let end = self.lexer.pos() as u32;
                LexToken {
                    tok: LexTok::Eof,
                    start: end,
                    end,
                    flags: TOK_NEWLINE,
                }
            }
        };
        if self.buf.len() == self.buf.capacity() && self.buf.try_reserve(1).is_err() {
            if self.lex_err.is_none() {
                self.lex_err = Some((
                    next_logical,
                    String::from("RangeError: JavaScript parser memory limit exceeded"),
                ));
            }
            return false;
        }
        let is_eof = tok.tok == LexTok::Eof;
        self.buf.push_back(tok);
        !is_eof
    }

    #[inline]
    fn ensure_ahead(&mut self, offset: usize) {
        let needed = self.cursor + offset + 1;
        while self.buf.len() < needed {
            if !self.push_next_from_lexer() {
                break;
            }
        }
    }

    /// Current token (`offset == 0`). Always populated without mutating `self`.
    #[inline]
    pub(crate) fn current(&self) -> &LexToken {
        self.buf.get(self.cursor).unwrap_or(&EOF_TOKEN)
    }

    /// Token at `offset` (`0..=2` are always prefilled; larger offsets return
    /// buffered tokens if already lexed or `EOF_TOKEN`).
    #[inline]
    pub(crate) fn get_at(&self, offset: usize) -> &LexToken {
        self.buf.get(self.cursor + offset).unwrap_or(&EOF_TOKEN)
    }

    #[cfg(test)]
    pub(crate) fn buf_len(&self) -> usize {
        self.buf.len()
    }

    #[inline]
    pub(crate) fn peek(&self) -> &LexTok {
        &self.current().tok
    }

    #[inline]
    pub(crate) fn peek_at(&self, offset: usize) -> &LexTok {
        &self.get_at(offset).tok
    }

    #[inline]
    pub(crate) fn at_eof(&self) -> bool {
        self.current().tok == LexTok::Eof
    }

    #[inline]
    pub(crate) fn logical_pos(&self) -> usize {
        self.logical_pos
    }

    #[inline]
    pub(crate) fn prev_start(&self) -> u32 {
        self.prev_start
    }

    #[inline]
    pub(crate) fn prev_end(&self) -> u32 {
        self.prev_end
    }

    #[inline]
    pub(crate) fn prev_2_was_comma(&self) -> bool {
        self.logical_pos >= 2 && self.prev_2_was_comma
    }

    #[inline]
    pub(crate) fn take_error(&mut self) -> Option<(usize, String)> {
        self.lex_err.take()
    }

    /// URL of the last `sourceURL` pragma found in a real comment so far.
    #[inline]
    pub(crate) fn source_url_pragma(&self) -> Option<&'src str> {
        let (start, end) = self.lexer.source_url_span()?;
        self.lexer.src().get(start as usize..end as usize)
    }

    #[inline]
    pub(crate) fn peek_error_is_range(&self) -> bool {
        self.lex_err
            .as_ref()
            .is_some_and(|(_, e)| e.starts_with("RangeError:"))
    }

    /// Consumes the current token and returns it. When unpinned (`pinned == 0`),
    /// pops from the front of `buf` in O(1) without cloning any payload.
    #[inline]
    pub(crate) fn bump(&mut self) -> LexToken {
        if self.current().tok == LexTok::Eof {
            return self.current().clone();
        }
        let item = if self.pinned == 0 {
            debug_assert_eq!(self.cursor, 0);
            self.buf.pop_front().unwrap()
        } else {
            let item = self.buf[self.cursor].clone();
            self.cursor += 1;
            item
        };
        self.prev_2_was_comma = self.prev_1_was_comma;
        self.prev_1_was_comma = item.tok == LexTok::Comma;
        self.prev_start = item.start;
        self.prev_end = item.end;
        self.logical_pos += 1;
        self.ensure_ahead(2);
        item
    }

    /// Pins the lookahead buffer for speculative parsing. Must be paired with
    /// either [`Self::commit`] or [`Self::restore`].
    #[inline]
    pub(crate) fn save(&mut self) -> Checkpoint {
        self.pinned += 1;
        Checkpoint {
            cursor: self.cursor,
            logical_pos: self.logical_pos,
            prev_start: self.prev_start,
            prev_end: self.prev_end,
            prev_1_was_comma: self.prev_1_was_comma,
            prev_2_was_comma: self.prev_2_was_comma,
        }
    }

    #[inline]
    pub(crate) fn commit(&mut self) {
        debug_assert!(self.pinned > 0);
        self.pinned -= 1;
        self.maybe_drain();
    }

    #[inline]
    pub(crate) fn restore(&mut self, cp: Checkpoint) {
        debug_assert!(self.pinned > 0);
        self.pinned -= 1;
        self.cursor = cp.cursor;
        self.logical_pos = cp.logical_pos;
        self.prev_start = cp.prev_start;
        self.prev_end = cp.prev_end;
        self.prev_1_was_comma = cp.prev_1_was_comma;
        self.prev_2_was_comma = cp.prev_2_was_comma;
        self.maybe_drain();
        self.ensure_ahead(2);
    }

    #[inline]
    fn maybe_drain(&mut self) {
        if self.pinned == 0 && self.cursor > 0 {
            self.buf.drain(..self.cursor);
            self.cursor = 0;
        }
    }

    /// Replaces the current `Regex` token at `cursor` with `/` or `/=` plus
    /// the remaining tokens re-lexed from the regex slice in O(1) time.
    pub(crate) fn replace_current_regex(
        &mut self,
        first: LexToken,
        rest: Vec<LexToken>,
    ) -> Result<(), String> {
        let extra = rest.len();
        self.buf
            .try_reserve(extra)
            .map_err(|_| String::from("RangeError: JavaScript parser memory limit exceeded"))?;
        if self.cursor == 0 {
            self.buf.pop_front();
            for item in rest.into_iter().rev() {
                self.buf.push_front(item);
            }
            self.buf.push_front(first);
        } else {
            self.buf.remove(self.cursor);
            self.buf.insert(self.cursor, first);
            for (i, item) in rest.into_iter().enumerate() {
                self.buf.insert(self.cursor + 1 + i, item);
            }
        }
        self.ensure_ahead(2);
        Ok(())
    }

    /// Scans forward from `start_offset` ahead of `cursor`, buffering at most
    /// [`MAX_INLINE_LOOKAHEAD`] tokens in `self.buf` and continuing with a
    /// stack-local cloned [`Lexer`] in O(1) memory if the scan goes further.
    pub(crate) fn scan_forward<T>(
        &mut self,
        start_offset: usize,
        mut f: impl FnMut(&LexToken) -> ControlFlow<T>,
    ) -> Option<T> {
        let mut offset = start_offset;
        loop {
            let idx = self.cursor + offset;
            if idx < self.buf.len() {
                let tok = &self.buf[idx];
                let is_eof = tok.tok == LexTok::Eof;
                if let ControlFlow::Break(val) = f(tok) {
                    return Some(val);
                }
                if is_eof {
                    return None;
                }
                offset += 1;
                continue;
            }
            if offset < MAX_INLINE_LOOKAHEAD {
                while self.buf.len() <= idx {
                    if !self.push_next_from_lexer() {
                        break;
                    }
                }
                if idx < self.buf.len() {
                    let tok = &self.buf[idx];
                    let is_eof = tok.tok == LexTok::Eof;
                    if let ControlFlow::Break(val) = f(tok) {
                        return Some(val);
                    }
                    if is_eof {
                        return None;
                    }
                    offset += 1;
                    continue;
                }
                return None;
            }
            if self.buf.back().is_some_and(|t| t.tok == LexTok::Eof) {
                return None;
            }
            return self.scan_forward_cloned(&mut f);
        }
    }

    /// Cold continuation for [`Self::scan_forward`] past [`MAX_INLINE_LOOKAHEAD`]:
    /// kept out-of-line so the cloned [`Lexer`] never bloats parser recursion frames.
    #[cold]
    #[inline(never)]
    fn scan_forward_cloned<T>(
        &self,
        f: &mut impl FnMut(&LexToken) -> ControlFlow<T>,
    ) -> Option<T> {
        let mut probe = self.lexer.clone();
        loop {
            let tok = match probe.next_token() {
                Ok(t) => t,
                Err(_) => return None,
            };
            let is_eof = tok.tok == LexTok::Eof;
            if let ControlFlow::Break(val) = f(&tok) {
                return Some(val);
            }
            if is_eof {
                return None;
            }
        }
    }
}
