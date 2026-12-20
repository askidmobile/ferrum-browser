//! Scratch-built ES6+ JavaScript Lexer supporting template literals (`${...}`),
//! arrow functions (`=>`), optional chaining (`?.`), nullish coalescing (`??`),
//! spread (`...`), numeric literals (hex/bin/oct/float), and regex literals.
//! Accelerated via platform-isolated byte scanners in `ferrum_platform::js_kernels`.
//!
//! Parsing consumes tokens lazily through [`stream::TokenStream`] backed by
//! [`Lexer`] in O(1) live token memory, with zero-copy byte spans for unescaped
//! identifiers/strings and an inline [`Keyword`] enum (zero heap allocations
//! for 99.9%+ of tokens).

pub(crate) mod scanners;
pub(crate) mod stream;

pub(crate) use stream::{Checkpoint, Keyword, TokenStream};

#[derive(Debug, Clone, PartialEq)]
pub struct TemplateTok {
    pub parts: Vec<Option<crate::value::JsString>>,
    pub raw_parts: Vec<String>,
    pub expr_sources: Vec<String>,
    pub expr_offsets: Vec<u32>,
}

/// Public owned token enum retained for [`tokenize_js`] callers and scanner tests.
#[derive(Debug, Clone, PartialEq)]
pub enum JsTok {
    Ident(String),
    Private(String),
    Number(f64),
    LegacyNumber(f64),
    BigInt(crate::value::BigInt),
    Str(crate::value::JsString),
    /// Template literal: `parts.len() == expr_sources.len() + 1`
    Template(Box<TemplateTok>),
    Regex(Box<(String, String)>),

    // Punctuation
    LParen,
    RParen,
    LBrace,
    RBrace,
    LBracket,
    RBracket,
    Semi,
    Comma,
    At,
    Dot,
    DotDotDot,
    QuestionDot,
    Question,
    QuestionQuestion,
    Colon,
    Arrow,

    // Operators
    Plus,
    Minus,
    Star,
    StarStar,
    Slash,
    Percent,
    PlusPlus,
    MinusMinus,

    Amp,
    Pipe,
    Caret,
    Tilde,
    Shl,
    Shr,
    UShr,

    AmpAmp,
    PipePipe,
    Bang,

    Eq,
    PlusEq,
    MinusEq,
    StarEq,
    StarStarEq,
    SlashEq,
    PercentEq,
    AmpEq,
    PipeEq,
    CaretEq,
    ShlEq,
    ShrEq,
    UShrEq,
    AmpAmpEq,
    PipePipeEq,
    QuestionQuestionEq,

    EqEq,
    BangEq,
    EqEqEq,
    BangEqEq,
    Lt,
    Le,
    Gt,
    Ge,

    Eof,
}

#[derive(Debug, Clone)]
pub struct TokenItem {
    pub tok: JsTok,
    pub had_newline_before: bool,
    pub flags: u8,
    pub start: u32,
    pub end: u32,
}

pub const TOK_ESCAPED: u8 = 1;
pub const TOK_LEGACY_ESCAPE: u8 = 2;
pub const TOK_BRACE_BLOCK: u8 = 4;
pub const TOK_PAREN_CTRL: u8 = 8;
pub(crate) const TOK_NEWLINE: u8 = 16;
pub(crate) const TOK_COLON_EXPR: u8 = 32;

impl TokenItem {
    #[inline]
    pub fn is_escaped(&self) -> bool {
        self.flags & TOK_ESCAPED != 0
    }
    #[inline]
    pub fn has_legacy_escape(&self) -> bool {
        self.flags & TOK_LEGACY_ESCAPE != 0
    }
}

/// Compact 16-byte streaming token enum used by [`Lexer`] and [`TokenStream`].
/// Keywords are stored inline (`Kw`), unescaped identifiers (`Ident`), private
/// names (`Private`), and unescaped strings (`RawStr`) carry zero-copy byte
/// spans in [`LexToken::start`]..[`LexToken::end`], and rare/large payloads are
/// boxed so every token variant fits in 16 bytes.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum LexTok {
    Kw(Keyword),
    Ident,
    EscapedIdent(Box<String>),
    Private,
    EscapedPrivate(Box<String>),
    Number(f64),
    LegacyNumber(f64),
    BigInt(Box<crate::value::BigInt>),
    RawStr,
    Str(Box<crate::value::JsString>),
    Template(Box<TemplateTok>),
    Regex(Box<(String, String)>),

    // Punctuation
    LParen,
    RParen,
    LBrace,
    RBrace,
    LBracket,
    RBracket,
    Semi,
    Comma,
    At,
    Dot,
    DotDotDot,
    QuestionDot,
    Question,
    QuestionQuestion,
    Colon,
    Arrow,

    // Operators
    Plus,
    Minus,
    Star,
    StarStar,
    Slash,
    Percent,
    PlusPlus,
    MinusMinus,

    Amp,
    Pipe,
    Caret,
    Tilde,
    Shl,
    Shr,
    UShr,

    AmpAmp,
    PipePipe,
    Bang,

    Eq,
    PlusEq,
    MinusEq,
    StarEq,
    StarStarEq,
    SlashEq,
    PercentEq,
    AmpEq,
    PipeEq,
    CaretEq,
    ShlEq,
    ShrEq,
    UShrEq,
    AmpAmpEq,
    PipePipeEq,
    QuestionQuestionEq,

    EqEq,
    BangEq,
    EqEqEq,
    BangEqEq,
    Lt,
    Le,
    Gt,
    Ge,

    Eof,
}

#[derive(Debug, Clone)]
pub(crate) struct LexToken {
    pub tok: LexTok,
    pub start: u32,
    pub end: u32,
    pub flags: u8,
}

const _: () = {
    assert!(std::mem::size_of::<LexTok>() <= 16);
    assert!(std::mem::size_of::<LexToken>() <= 32);
};

impl LexToken {
    #[inline]
    pub(crate) fn had_newline(&self) -> bool {
        self.flags & TOK_NEWLINE != 0
    }
    #[inline]
    pub(crate) fn is_escaped(&self) -> bool {
        self.flags & TOK_ESCAPED != 0
    }
    #[inline]
    pub(crate) fn has_legacy_escape(&self) -> bool {
        self.flags & TOK_LEGACY_ESCAPE != 0
    }
    #[inline]
    pub(crate) fn is_ident_like(&self) -> bool {
        matches!(self.tok, LexTok::Kw(_) | LexTok::Ident | LexTok::EscapedIdent(_))
    }
    #[inline]
    pub(crate) fn is_private(&self) -> bool {
        matches!(self.tok, LexTok::Private | LexTok::EscapedPrivate(_))
    }
    #[inline]
    pub(crate) fn is_str(&self) -> bool {
        matches!(self.tok, LexTok::RawStr | LexTok::Str(_))
    }
    #[inline]
    pub(crate) fn ident_str<'a>(&'a self, src: &'a str) -> Option<&'a str> {
        match &self.tok {
            LexTok::Kw(k) => Some(k.as_str()),
            LexTok::Ident => Some(&src[self.start as usize..self.end as usize]),
            LexTok::EscapedIdent(s) => Some(s.as_str()),
            _ => None,
        }
    }
    #[inline]
    pub(crate) fn into_ident_string(self, src: &str) -> Option<Result<String, String>> {
        match self.tok {
            LexTok::Kw(k) => Some(alloc_str(k.as_str())),
            LexTok::Ident => Some(alloc_str(&src[self.start as usize..self.end as usize])),
            LexTok::EscapedIdent(s) => Some(Ok(*s)),
            _ => None,
        }
    }
    #[inline]
    pub(crate) fn into_private_string(self, src: &str) -> Option<Result<String, String>> {
        match self.tok {
            LexTok::Private => Some(alloc_str(&src[self.start as usize..self.end as usize])),
            LexTok::EscapedPrivate(s) => Some(Ok(*s)),
            _ => None,
        }
    }
    #[inline]
    pub(crate) fn into_js_string(self, src: &str) -> Option<crate::value::JsString> {
        match self.tok {
            LexTok::RawStr => {
                let s = &src[self.start as usize + 1..self.end as usize - 1];
                Some(crate::value::JsString::from(s))
            }
            LexTok::Str(s) => Some(*s),
            _ => None,
        }
    }
    fn into_public(self, src: &str) -> Result<TokenItem, String> {
        let had_newline_before = self.had_newline();
        let flags = self.flags & (TOK_ESCAPED | TOK_LEGACY_ESCAPE | TOK_BRACE_BLOCK | TOK_PAREN_CTRL);
        let start = self.start;
        let end = self.end;
        let tok = match self.tok {
            LexTok::Kw(k) => JsTok::Ident(alloc_str(k.as_str())?),
            LexTok::Ident => JsTok::Ident(alloc_str(&src[start as usize..end as usize])?),
            LexTok::EscapedIdent(s) => JsTok::Ident(*s),
            LexTok::Private => JsTok::Private(alloc_str(&src[start as usize..end as usize])?),
            LexTok::EscapedPrivate(s) => JsTok::Private(*s),
            LexTok::Number(n) => JsTok::Number(n),
            LexTok::LegacyNumber(n) => JsTok::LegacyNumber(n),
            LexTok::BigInt(n) => JsTok::BigInt(*n),
            LexTok::RawStr => JsTok::Str(crate::value::JsString::from(
                &src[start as usize + 1..end as usize - 1],
            )),
            LexTok::Str(s) => JsTok::Str(*s),
            LexTok::Template(t) => JsTok::Template(t),
            LexTok::Regex(r) => JsTok::Regex(r),
            LexTok::LParen => JsTok::LParen,
            LexTok::RParen => JsTok::RParen,
            LexTok::LBrace => JsTok::LBrace,
            LexTok::RBrace => JsTok::RBrace,
            LexTok::LBracket => JsTok::LBracket,
            LexTok::RBracket => JsTok::RBracket,
            LexTok::Semi => JsTok::Semi,
            LexTok::Comma => JsTok::Comma,
            LexTok::Dot => JsTok::Dot,
            LexTok::At => JsTok::At,
            LexTok::DotDotDot => JsTok::DotDotDot,
            LexTok::QuestionDot => JsTok::QuestionDot,
            LexTok::Question => JsTok::Question,
            LexTok::QuestionQuestion => JsTok::QuestionQuestion,
            LexTok::Colon => JsTok::Colon,
            LexTok::Arrow => JsTok::Arrow,
            LexTok::Plus => JsTok::Plus,
            LexTok::Minus => JsTok::Minus,
            LexTok::Star => JsTok::Star,
            LexTok::StarStar => JsTok::StarStar,
            LexTok::Slash => JsTok::Slash,
            LexTok::Percent => JsTok::Percent,
            LexTok::PlusPlus => JsTok::PlusPlus,
            LexTok::MinusMinus => JsTok::MinusMinus,
            LexTok::Amp => JsTok::Amp,
            LexTok::Pipe => JsTok::Pipe,
            LexTok::Caret => JsTok::Caret,
            LexTok::Tilde => JsTok::Tilde,
            LexTok::Shl => JsTok::Shl,
            LexTok::Shr => JsTok::Shr,
            LexTok::UShr => JsTok::UShr,
            LexTok::AmpAmp => JsTok::AmpAmp,
            LexTok::PipePipe => JsTok::PipePipe,
            LexTok::Bang => JsTok::Bang,
            LexTok::Eq => JsTok::Eq,
            LexTok::PlusEq => JsTok::PlusEq,
            LexTok::MinusEq => JsTok::MinusEq,
            LexTok::StarEq => JsTok::StarEq,
            LexTok::StarStarEq => JsTok::StarStarEq,
            LexTok::SlashEq => JsTok::SlashEq,
            LexTok::PercentEq => JsTok::PercentEq,
            LexTok::AmpEq => JsTok::AmpEq,
            LexTok::PipeEq => JsTok::PipeEq,
            LexTok::CaretEq => JsTok::CaretEq,
            LexTok::ShlEq => JsTok::ShlEq,
            LexTok::ShrEq => JsTok::ShrEq,
            LexTok::UShrEq => JsTok::UShrEq,
            LexTok::AmpAmpEq => JsTok::AmpAmpEq,
            LexTok::PipePipeEq => JsTok::PipePipeEq,
            LexTok::QuestionQuestionEq => JsTok::QuestionQuestionEq,
            LexTok::EqEq => JsTok::EqEq,
            LexTok::BangEq => JsTok::BangEq,
            LexTok::EqEqEq => JsTok::EqEqEq,
            LexTok::BangEqEq => JsTok::BangEqEq,
            LexTok::Lt => JsTok::Lt,
            LexTok::Le => JsTok::Le,
            LexTok::Gt => JsTok::Gt,
            LexTok::Ge => JsTok::Ge,
            LexTok::Eof => JsTok::Eof,
        };
        Ok(TokenItem {
            tok,
            had_newline_before,
            flags,
            start,
            end,
        })
    }
}

#[inline]
pub(crate) fn alloc_str(s: &str) -> Result<String, String> {
    let mut out = String::new();
    out.try_reserve_exact(s.len())
        .map_err(|_| String::from("RangeError: JavaScript parser memory limit exceeded"))?;
    out.push_str(s);
    Ok(out)
}

#[inline]
fn push_aux<T>(out: &mut Vec<T>, item: T) -> Result<(), String> {
    if out.len() == out.capacity() {
        out.try_reserve(1)
            .map_err(|_| String::from("RangeError: JavaScript parser memory limit exceeded"))?;
    }
    out.push(item);
    Ok(())
}

/// Tokenizes `src` into an owned `Vec<TokenItem>` using the streaming [`Lexer`]
/// and fallible `try_reserve` growth. The parser uses [`TokenStream`] directly
/// for O(1) live token memory; this helper remains available for diagnostics
/// and lexer benchmarks/tests.
pub fn tokenize_js(src: &str) -> Result<Vec<TokenItem>, String> {
    let mut lexer = Lexer::new(src, 0, false, false)?;
    let init_cap = (src.len() / 2 + 16).clamp(16, 65_536);
    let mut out = Vec::new();
    out.try_reserve(init_cap)
        .map_err(|_| String::from("RangeError: JavaScript parser memory limit exceeded"))?;
    loop {
        let tok = lexer.next_token()?;
        let is_eof = tok.tok == LexTok::Eof;
        let pub_tok = tok.into_public(src)?;
        if out.len() == out.capacity() {
            out.try_reserve(1)
                .map_err(|_| String::from("RangeError: JavaScript parser memory limit exceeded"))?;
        }
        out.push(pub_tok);
        if is_eof {
            break;
        }
    }
    Ok(out)
}

/// Tokenizes a small slice in expression context (used by `resplit_regex_as_div`).
pub(crate) fn lex_expr_slice(src: &str) -> Result<Vec<LexToken>, String> {
    let mut lexer = Lexer::new(src, 0, false, true)?;
    let mut out = Vec::new();
    loop {
        let tok = lexer.next_token()?;
        if tok.tok == LexTok::Eof {
            break;
        }
        push_aux(&mut out, tok)?;
    }
    Ok(out)
}

/// Compact metadata stored per open `(` so `{` classification after `)` runs
/// in O(1) time and O(1) history without keeping past tokens in memory.
#[derive(Debug, Clone, Copy)]
struct ParenInfo {
    is_ctrl: bool,
    body_is_block: bool,
}

impl Default for ParenInfo {
    #[inline]
    fn default() -> Self {
        Self {
            is_ctrl: false,
            body_is_block: true,
        }
    }
}

/// Minimal token summary retained in a fixed 5-slot history window inside
/// [`Lexer`] for O(1) regex-vs-division disambiguation, `{` block-vs-object
/// classification, and consecutive empty-block collapsing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PrevKind {
    None,
    Kw(Keyword),
    Ident,
    Private,
    Literal,
    LParen,
    RParen,
    LBrace,
    RBrace,
    RBracket,
    Semi,
    Colon,
    Arrow,
    Star,
    DotOrQDot,
    IncDec,
    ExprOp,
}

#[derive(Debug, Clone, Copy)]
struct PrevTok {
    kind: PrevKind,
    flags: u8,
}

impl PrevTok {
    const NONE: Self = Self {
        kind: PrevKind::None,
        flags: 0,
    };
    #[inline]
    fn had_newline(self) -> bool {
        self.flags & TOK_NEWLINE != 0
    }
    #[inline]
    fn is_escaped(self) -> bool {
        self.flags & TOK_ESCAPED != 0
    }
    #[inline]
    fn brace_is_block(self) -> bool {
        self.flags & TOK_BRACE_BLOCK != 0
    }
    #[inline]
    fn paren_is_ctrl(self) -> bool {
        self.flags & TOK_PAREN_CTRL != 0
    }
    #[inline]
    fn is_colon_expr(self) -> bool {
        self.flags & TOK_COLON_EXPR != 0
    }
    #[inline]
    fn is_ident_like(self) -> bool {
        matches!(self.kind, PrevKind::Ident | PrevKind::Kw(_))
    }
}

#[inline]
fn prev_kind_of(tok: &LexTok) -> PrevKind {
    match tok {
        LexTok::Kw(k) => PrevKind::Kw(*k),
        LexTok::Ident | LexTok::EscapedIdent(_) => PrevKind::Ident,
        LexTok::Private | LexTok::EscapedPrivate(_) => PrevKind::Private,
        LexTok::Number(_)
        | LexTok::LegacyNumber(_)
        | LexTok::BigInt(_)
        | LexTok::RawStr
        | LexTok::Str(_)
        | LexTok::Template(_)
        | LexTok::Regex(_) => PrevKind::Literal,
        LexTok::LParen => PrevKind::LParen,
        LexTok::RParen => PrevKind::RParen,
        LexTok::LBrace => PrevKind::LBrace,
        LexTok::RBrace => PrevKind::RBrace,
        LexTok::RBracket => PrevKind::RBracket,
        LexTok::Semi => PrevKind::Semi,
        LexTok::Colon => PrevKind::Colon,
        LexTok::Arrow => PrevKind::Arrow,
        LexTok::Star => PrevKind::Star,
        LexTok::Dot | LexTok::QuestionDot => PrevKind::DotOrQDot,
        LexTok::PlusPlus | LexTok::MinusMinus => PrevKind::IncDec,
        LexTok::LBracket
        | LexTok::At
        | LexTok::Comma
        | LexTok::DotDotDot
        | LexTok::Question
        | LexTok::QuestionQuestion
        | LexTok::Plus
        | LexTok::Minus
        | LexTok::StarStar
        | LexTok::Slash
        | LexTok::Percent
        | LexTok::Amp
        | LexTok::Pipe
        | LexTok::Caret
        | LexTok::Tilde
        | LexTok::Bang
        | LexTok::Shl
        | LexTok::Shr
        | LexTok::UShr
        | LexTok::AmpAmp
        | LexTok::PipePipe
        | LexTok::Eq
        | LexTok::PlusEq
        | LexTok::MinusEq
        | LexTok::StarEq
        | LexTok::StarStarEq
        | LexTok::SlashEq
        | LexTok::PercentEq
        | LexTok::AmpEq
        | LexTok::PipeEq
        | LexTok::CaretEq
        | LexTok::ShlEq
        | LexTok::ShrEq
        | LexTok::UShrEq
        | LexTok::AmpAmpEq
        | LexTok::PipePipeEq
        | LexTok::QuestionQuestionEq
        | LexTok::EqEq
        | LexTok::BangEq
        | LexTok::EqEqEq
        | LexTok::BangEqEq
        | LexTok::Lt
        | LexTok::Le
        | LexTok::Gt
        | LexTok::Ge => PrevKind::ExprOp,
        LexTok::Eof => PrevKind::None,
    }
}

/// Stateful streaming ES6+ JavaScript lexer with O(1) memory footprint.
#[derive(Clone)]
pub(crate) struct Lexer<'src> {
    src: &'src str,
    bytes: &'src [u8],
    pos: usize,
    template_depth: usize,
    module: bool,
    expr_ctx: bool,
    braces: usize,
    paren_stack: Vec<ParenInfo>,
    last_rparen: ParenInfo,
    brace_stack: Vec<(bool, usize)>,
    ternary_depth: usize,
    colon_expr: bool,
    had_nl: bool,
    /// Fixed 5-slot rolling history: `prev[0]` is the most recently emitted
    /// token, `prev[1]` the one before it, up to `prev[4]`.
    prev: [PrevTok; 5],
    seen_count: usize,
    /// Byte span of the URL in the last `//# sourceURL=` / `/*# sourceURL= */`
    /// pragma found in a real comment (never inside strings or templates).
    source_url: Option<(u32, u32)>,
}

impl<'src> Lexer<'src> {
    pub(crate) fn new(
        src: &'src str,
        template_depth: usize,
        module: bool,
        expr_ctx: bool,
    ) -> Result<Self, String> {
        if template_depth > 512 || ferrum_platform::stack_is_low() {
            return Err("JavaScript template nesting limit exceeded".into());
        }
        let bytes = src.as_bytes();
        let mut pos = 0usize;
        // HashbangComment is only recognized at the very start of Script/Module
        // source text (not in eval templates or nested template substitutions).
        if template_depth == 0 && src.starts_with("#!") {
            pos = 2;
            while pos < bytes.len() {
                let b = bytes[pos];
                if b == b'\n'
                    || b == b'\r'
                    || matches!(bytes.get(pos..pos + 3), Some([0xe2, 0x80, 0xa8 | 0xa9]))
                {
                    break;
                }
                pos += 1;
            }
        }
        Ok(Self {
            src,
            bytes,
            pos,
            template_depth,
            module,
            expr_ctx,
            braces: 0,
            paren_stack: Vec::new(),
            last_rparen: ParenInfo::default(),
            brace_stack: Vec::new(),
            ternary_depth: 0,
            colon_expr: false,
            had_nl: false,
            prev: [PrevTok::NONE; 5],
            seen_count: 0,
            source_url: None,
        })
    }

    /// Span of the URL of the last `sourceURL` pragma comment lexed so far.
    #[inline]
    pub(crate) fn source_url_span(&self) -> Option<(u32, u32)> {
        self.source_url
    }

    /// Records a `# sourceURL=<url>` / `@ sourceURL=<url>` pragma from the body
    /// of a comment spanning `body` (byte offsets into `self.src`). The URL ends
    /// at the first ASCII whitespace; quotes make the pragma invalid.
    fn note_comment_pragma(&mut self, body_start: usize, body_end: usize) {
        let bytes = self.bytes;
        if !matches!(bytes.get(body_start), Some(b'#' | b'@')) {
            return;
        }
        let mut i = body_start + 1;
        let ws_start = i;
        while i < body_end && matches!(bytes[i], b' ' | b'\t') {
            i += 1;
        }
        const KEY: &[u8] = b"sourceURL=";
        if i == ws_start || !bytes[i..body_end].starts_with(KEY) {
            return;
        }
        let url_start = i + KEY.len();
        let mut end = url_start;
        while end < body_end && !bytes[end].is_ascii_whitespace() {
            if matches!(bytes[end], b'"' | b'\'') {
                return;
            }
            end += 1;
        }
        if end > url_start && self.src.is_char_boundary(url_start) && self.src.is_char_boundary(end) {
            self.source_url = Some((url_start as u32, end as u32));
        }
    }

    #[inline]
    pub(crate) fn pos(&self) -> usize {
        self.pos
    }

    #[inline]
    pub(crate) fn src(&self) -> &'src str {
        self.src
    }

    #[inline]
    fn record(&mut self, tok: &LexTok, flags: u8) {
        self.prev[4] = self.prev[3];
        self.prev[3] = self.prev[2];
        self.prev[2] = self.prev[1];
        self.prev[1] = self.prev[0];
        self.prev[0] = PrevTok {
            kind: prev_kind_of(tok),
            flags,
        };
        self.seen_count += 1;
    }

    #[inline]
    fn emit(&mut self, tok: LexTok, nl: bool, flags: u8, start: u32, end: u32) -> LexToken {
        let full_flags = flags | if nl { TOK_NEWLINE } else { 0 };
        self.record(&tok, full_flags);
        LexToken {
            tok,
            start,
            end,
            flags: full_flags,
        }
    }

    // Decide whether `{` after the matching `)` of this `(` will be a function
    // declaration body (regex allowed after its `}`) or a function expression
    // body (division). Uses only the 5-slot rolling history in O(1).
    fn function_body_is_block_at_lparen(&self) -> bool {
        if self.seen_count == 0 {
            return true;
        }
        let p0 = self.prev[0];
        let kw_idx = if !p0.is_escaped() && p0.kind == PrevKind::Kw(Keyword::Function) {
            Some(0usize)
        } else if p0.kind == PrevKind::Star {
            if !self.prev[1].is_escaped() && self.prev[1].kind == PrevKind::Kw(Keyword::Function) {
                Some(1)
            } else {
                None
            }
        } else if p0.is_ident_like() {
            if !self.prev[1].is_escaped() && self.prev[1].kind == PrevKind::Kw(Keyword::Function) {
                Some(1)
            } else if self.prev[1].kind == PrevKind::Star
                && !self.prev[2].is_escaped()
                && self.prev[2].kind == PrevKind::Kw(Keyword::Function)
            {
                Some(2)
            } else {
                None
            }
        } else {
            None
        };
        let Some(mut anchor_idx) = kw_idx else {
            return true;
        };
        if !self.prev[anchor_idx + 1].is_escaped()
            && self.prev[anchor_idx + 1].kind == PrevKind::Kw(Keyword::Async)
            && !self.prev[anchor_idx].had_newline()
        {
            anchor_idx += 1;
        }
        let before = self.prev[anchor_idx + 1];
        if before.kind == PrevKind::None {
            return true;
        }
        if before.is_escaped() {
            return false;
        }
        match before.kind {
            PrevKind::Semi => true,
            PrevKind::LBrace | PrevKind::RBrace => before.brace_is_block(),
            PrevKind::RParen => before.paren_is_ctrl(),
            PrevKind::Colon => !before.is_colon_expr(),
            PrevKind::Kw(
                Keyword::Else
                | Keyword::Do
                | Keyword::Try
                | Keyword::Finally
                | Keyword::Catch
                | Keyword::Export
                | Keyword::Default,
            ) => true,
            _ => false,
        }
    }

    fn classify_lbrace(&self, nl: bool, prev_rparen: ParenInfo) -> bool {
        if self.seen_count == 0 {
            return !self.expr_ctx;
        }
        let prev = self.prev[0];
        if !prev.is_escaped()
            && let PrevKind::Kw(kw) = prev.kind
        {
            match kw {
                Keyword::Else
                | Keyword::Do
                | Keyword::Try
                | Keyword::Finally
                | Keyword::Catch => return true,
                Keyword::Return | Keyword::Throw | Keyword::Yield | Keyword::Let => return nl,
                Keyword::Export
                | Keyword::Default
                | Keyword::Import
                | Keyword::New
                | Keyword::Typeof
                | Keyword::Void
                | Keyword::Delete
                | Keyword::Await
                | Keyword::In
                | Keyword::Of
                | Keyword::Instanceof
                | Keyword::Case
                | Keyword::Extends
                | Keyword::Class
                | Keyword::Function
                | Keyword::Switch
                | Keyword::If
                | Keyword::While
                | Keyword::For
                | Keyword::With
                | Keyword::Var
                | Keyword::Const => return false,
                _ => {}
            }
        }
        match prev.kind {
            PrevKind::Semi | PrevKind::Arrow => true,
            PrevKind::LBrace | PrevKind::RBrace => prev.brace_is_block() || nl,
            PrevKind::Colon => !self.colon_expr,
            PrevKind::RParen => prev_rparen.is_ctrl || prev_rparen.body_is_block,
            PrevKind::LParen
            | PrevKind::Star
            | PrevKind::DotOrQDot
            | PrevKind::IncDec
            | PrevKind::ExprOp => false,
            _ => true,
        }
    }

    fn can_precede_regex(&self, nl: bool, prev_rparen: ParenInfo) -> bool {
        if self.seen_count == 0 {
            return true;
        }
        let prev = self.prev[0];
        match prev.kind {
            PrevKind::Kw(kw) => {
                if prev.is_escaped() || self.prev[1].kind == PrevKind::DotOrQDot {
                    return false;
                }
                matches!(
                    kw,
                    Keyword::Return
                        | Keyword::Throw
                        | Keyword::Case
                        | Keyword::Delete
                        | Keyword::Void
                        | Keyword::Typeof
                        | Keyword::Instanceof
                        | Keyword::In
                        | Keyword::Of
                        | Keyword::New
                        | Keyword::Await
                        | Keyword::Yield
                        | Keyword::Else
                        | Keyword::Do
                ) || (nl && matches!(kw, Keyword::Break | Keyword::Continue | Keyword::Debugger))
            }
            PrevKind::Ident
            | PrevKind::RBracket
            | PrevKind::Private
            | PrevKind::Literal
            | PrevKind::IncDec => false,
            PrevKind::RParen => prev_rparen.is_ctrl,
            PrevKind::RBrace => prev.brace_is_block(),
            _ => true,
        }
    }

    /// Scans and returns the next token from the source stream.
    pub(crate) fn next_token(&mut self) -> Result<LexToken, String> {
        let bytes = self.bytes;
        let src = self.src;

        while self.pos < bytes.len() {
            let mut b = bytes[self.pos];
            if b <= b' ' {
                let (ws_len, saw_nl) = scanners::scan_whitespace(&bytes[self.pos..]);
                if ws_len > 0 {
                    self.had_nl |= saw_nl;
                    self.pos += ws_len;
                    if self.pos >= bytes.len() {
                        break;
                    }
                    b = bytes[self.pos];
                }
            }
            if !b.is_ascii() {
                let ch = src[self.pos..].chars().next().unwrap();
                if (ch.is_whitespace() && ch != '\u{85}') || ch == '\u{FEFF}' {
                    self.had_nl |= matches!(ch, '\u{2028}' | '\u{2029}');
                    self.pos += ch.len_utf8();
                    continue;
                }
            }

            // ECMAScript uses four line terminators. Unicode separators also
            // end a single-line comment and participate in automatic semicolons.
            let line_at = |pos: usize| {
                matches!(bytes[pos], b'\n' | b'\r')
                    || matches!(bytes.get(pos..pos + 3), Some([0xe2, 0x80, 0xa8 | 0xa9]))
            };
            // Line comments `//` or legacy HTML `<!--` / `-->`
            if (self.pos + 1 < bytes.len() && b == b'/' && bytes[self.pos + 1] == b'/')
                || (!self.module
                    && ((b == b'<' && bytes[self.pos..].starts_with(b"<!--"))
                        || (b == b'-'
                            && (self.seen_count == 0 || self.had_nl)
                            && bytes[self.pos..].starts_with(b"-->"))))
            {
                let comment_start = self.pos;
                while self.pos < bytes.len() {
                    self.pos += scanners::scan_line_comment(&bytes[self.pos..]);
                    if self.pos >= bytes.len() || line_at(self.pos) {
                        break;
                    }
                    self.pos += 1;
                }
                if b == b'/' {
                    self.note_comment_pragma(comment_start + 2, self.pos);
                }
                continue;
            }
            // Block comments `/* ... */`
            if self.pos + 1 < bytes.len() && b == b'/' && bytes[self.pos + 1] == b'*' {
                let comment_start = self.pos;
                self.pos += 2;
                loop {
                    self.pos += scanners::scan_block_comment(&bytes[self.pos..]);
                    if self.pos + 1 >= bytes.len() {
                        return Err("SyntaxError: unterminated block comment".into());
                    }
                    let cur = bytes[self.pos];
                    if cur == b'*' {
                        if bytes[self.pos + 1] == b'/' {
                            self.pos += 2;
                            self.note_comment_pragma(comment_start + 2, self.pos - 2);
                            break;
                        }
                        self.pos += 1;
                    } else if cur == b'\n' || cur == b'\r' {
                        self.had_nl = true;
                        self.pos += 1;
                    } else if matches!(
                        bytes.get(self.pos..self.pos + 3),
                        Some([0xe2, 0x80, 0xa8 | 0xa9])
                    ) {
                        self.had_nl = true;
                        self.pos += 3;
                    } else {
                        self.pos += 1;
                    }
                }
                continue;
            }

            let start = self.pos as u32;
            if self.template_depth > 0 {
                match b {
                    b'{' => self.braces += 1,
                    b'}' if self.braces == 0 => break,
                    b'}' => self.braces -= 1,
                    _ => {}
                }
            }
            let nl = self.had_nl;
            self.had_nl = false;
            let prev_rparen = std::mem::take(&mut self.last_rparen);

            // Strings `'...'` or `"..."`
            if b == b'\'' || b == b'"' {
                let (escaped_str, next_i, legacy) = read_js_string(src, self.pos, b)?;
                self.pos = next_i;
                let tok = match escaped_str {
                    None => LexTok::RawStr,
                    Some(s) => LexTok::Str(s),
                };
                let flags = if legacy { TOK_LEGACY_ESCAPE } else { 0 };
                return Ok(self.emit(tok, nl, flags, start, self.pos as u32));
            }

            // Template literal `` `...${expr}...` ``
            if b == b'`' {
                let (tok, next_i) = read_template_literal(src, self.pos, self.template_depth + 1)?;
                self.pos = next_i;
                return Ok(self.emit(tok, nl, 0, start, self.pos as u32));
            }

            // Numbers
            if b.is_ascii_digit()
                || (b == b'.' && self.pos + 1 < bytes.len() && bytes[self.pos + 1].is_ascii_digit())
            {
                let (num, next_i) = read_js_number(src, self.pos)?;
                self.pos = next_i;
                return Ok(self.emit(num, nl, 0, start, self.pos as u32));
            }

            // Identifiers, keywords, and private names (`#ident`)
            if is_js_ident_start(b) || b == b'\\' || b == b'#' {
                let (tok, next, escaped) = read_identifier_tok(src, self.pos)?;
                self.pos = next;
                let flags = if escaped { TOK_ESCAPED } else { 0 };
                return Ok(self.emit(tok, nl, flags, start, self.pos as u32));
            }

            // Regex literal `/pattern/flags` vs Division `/` or `/=`
            if b == b'/' && self.can_precede_regex(nl, prev_rparen) {
                if let Some((pat, regex_flags, next_i)) = try_read_regex(src, self.pos) {
                    self.pos = next_i;
                    return Ok(self.emit(
                        LexTok::Regex(Box::new((pat, regex_flags))),
                        nl,
                        0,
                        start,
                        self.pos as u32,
                    ));
                }
            }

            // 4-char operators
            if self.pos + 4 <= bytes.len() && &bytes[self.pos..self.pos + 4] == b">>>=" {
                self.pos += 4;
                return Ok(self.emit(LexTok::UShrEq, nl, 0, start, self.pos as u32));
            }

            // 3-char operators
            if self.pos + 3 <= bytes.len() {
                let tri = match &bytes[self.pos..self.pos + 3] {
                    b"..." => Some(LexTok::DotDotDot),
                    b"===" => Some(LexTok::EqEqEq),
                    b"!==" => Some(LexTok::BangEqEq),
                    b">>>" => Some(LexTok::UShr),
                    b"<<=" => Some(LexTok::ShlEq),
                    b">>=" => Some(LexTok::ShrEq),
                    b"**=" => Some(LexTok::StarStarEq),
                    b"&&=" => Some(LexTok::AmpAmpEq),
                    b"||=" => Some(LexTok::PipePipeEq),
                    b"??=" => Some(LexTok::QuestionQuestionEq),
                    _ => None,
                };
                if let Some(tok) = tri {
                    self.pos += 3;
                    return Ok(self.emit(tok, nl, 0, start, self.pos as u32));
                }
            }

            // 2-char operators
            if self.pos + 2 <= bytes.len() {
                let duo = match &bytes[self.pos..self.pos + 2] {
                    b"=>" => Some(LexTok::Arrow),
                    b"?." if !(self.pos + 2 < bytes.len() && bytes[self.pos + 2].is_ascii_digit()) => {
                        Some(LexTok::QuestionDot)
                    }
                    b"??" => Some(LexTok::QuestionQuestion),
                    b"**" => Some(LexTok::StarStar),
                    b"++" => Some(LexTok::PlusPlus),
                    b"--" => Some(LexTok::MinusMinus),
                    b"<<" => Some(LexTok::Shl),
                    b">>" => Some(LexTok::Shr),
                    b"&&" => Some(LexTok::AmpAmp),
                    b"||" => Some(LexTok::PipePipe),
                    b"==" => Some(LexTok::EqEq),
                    b"!=" => Some(LexTok::BangEq),
                    b"<=" => Some(LexTok::Le),
                    b">=" => Some(LexTok::Ge),
                    b"+=" => Some(LexTok::PlusEq),
                    b"-=" => Some(LexTok::MinusEq),
                    b"*=" => Some(LexTok::StarEq),
                    b"/=" => Some(LexTok::SlashEq),
                    b"%=" => Some(LexTok::PercentEq),
                    b"&=" => Some(LexTok::AmpEq),
                    b"|=" => Some(LexTok::PipeEq),
                    b"^=" => Some(LexTok::CaretEq),
                    _ => None,
                };
                if let Some(tok) = duo {
                    self.pos += 2;
                    return Ok(self.emit(tok, nl, 0, start, self.pos as u32));
                }
            }

            // Single-char tokens
            let single = match b {
                b'(' => LexTok::LParen,
                b')' => LexTok::RParen,
                b'{' => LexTok::LBrace,
                b'}' => LexTok::RBrace,
                b'[' => LexTok::LBracket,
                b']' => LexTok::RBracket,
                b';' => LexTok::Semi,
                b',' => LexTok::Comma,
                b'.' => LexTok::Dot,
                b'@' => LexTok::At,
                b'?' => LexTok::Question,
                b':' => LexTok::Colon,
                b'+' => LexTok::Plus,
                b'-' => LexTok::Minus,
                b'*' => LexTok::Star,
                b'/' => LexTok::Slash,
                b'%' => LexTok::Percent,
                b'&' => LexTok::Amp,
                b'|' => LexTok::Pipe,
                b'^' => LexTok::Caret,
                b'~' => LexTok::Tilde,
                b'!' => LexTok::Bang,
                b'=' => LexTok::Eq,
                b'<' => LexTok::Lt,
                b'>' => LexTok::Gt,
                other => {
                    return Err(format!(
                        "Unexpected character '{}' (0x{other:02X}) in JavaScript",
                        other as char
                    ));
                }
            };
            let mut tok_flags = 0u8;
            if b == b'(' {
                let is_ctrl = !self.prev[0].is_escaped()
                    && matches!(
                        self.prev[0].kind,
                        PrevKind::Kw(Keyword::If | Keyword::While | Keyword::For | Keyword::With)
                    );
                let body_is_block = if is_ctrl {
                    true
                } else {
                    self.function_body_is_block_at_lparen()
                };
                push_aux(
                    &mut self.paren_stack,
                    ParenInfo {
                        is_ctrl,
                        body_is_block,
                    },
                )?;
                if is_ctrl {
                    tok_flags |= TOK_PAREN_CTRL;
                }
            } else if b == b')' {
                self.last_rparen = self.paren_stack.pop().unwrap_or_default();
                if self.last_rparen.is_ctrl {
                    tok_flags |= TOK_PAREN_CTRL;
                }
            } else if b == b'{' {
                let block = self.classify_lbrace(nl, prev_rparen);
                // Collapse consecutive standalone empty statement-list blocks (`{} {} ...`)
                // into a single empty block so multi-million-block inputs like
                // `eval("{}".repeat(2**22))` stay O(1) in memory without altering
                // directive prologues, completion values, or class-body errors.
                if block && self.template_depth == 0 && self.seen_count >= 2 {
                    let prev_is_empty_stmt_block = self.prev[0].kind == PrevKind::RBrace
                        && self.prev[0].brace_is_block()
                        && self.prev[1].kind == PrevKind::LBrace
                        && self.prev[1].brace_is_block()
                        && (self.seen_count == 2
                            || self.prev[2].kind == PrevKind::Semi
                            || (matches!(self.prev[2].kind, PrevKind::LBrace | PrevKind::RBrace)
                                && self.prev[2].brace_is_block()));
                    if prev_is_empty_stmt_block {
                        let mut j = self.pos + 1;
                        while j < bytes.len()
                            && matches!(bytes[j], b' ' | b'\t' | b'\r' | b'\n')
                        {
                            j += 1;
                        }
                        if bytes.get(j) == Some(&b'}') {
                            self.pos = j + 1;
                            continue;
                        }
                    }
                }
                if block {
                    tok_flags |= TOK_BRACE_BLOCK;
                }
                push_aux(
                    &mut self.brace_stack,
                    (block, std::mem::replace(&mut self.ternary_depth, 0)),
                )?;
            } else if b == b'}' {
                let (block, outer_ternary) = self.brace_stack.pop().unwrap_or((false, 0));
                if block {
                    tok_flags |= TOK_BRACE_BLOCK;
                }
                self.ternary_depth = outer_ternary;
            } else if b == b'?' {
                self.ternary_depth += 1;
            } else if b == b':' {
                if self.ternary_depth > 0 {
                    self.ternary_depth -= 1;
                    self.colon_expr = true;
                } else {
                    self.colon_expr = self.brace_stack.last().is_some_and(|&(block, _)| !block);
                }
                if self.colon_expr {
                    tok_flags |= TOK_COLON_EXPR;
                }
            }
            self.pos += 1;
            return Ok(self.emit(single, nl, tok_flags, start, self.pos as u32));
        }

        let eof_pos = self.pos as u32;
        let flags = if self.had_nl { TOK_NEWLINE } else { 0 };
        Ok(LexToken {
            tok: LexTok::Eof,
            start: eof_pos,
            end: eof_pos,
            flags,
        })
    }
}

fn is_js_ident_start(b: u8) -> bool {
    b.is_ascii_alphabetic() || b == b'_' || b == b'$' || b >= 0x80
}

fn read_identifier_tok(src: &str, start: usize) -> Result<(LexTok, usize, bool), String> {
    let bytes = src.as_bytes();
    let is_private = bytes[start] == b'#';
    let mut i = start + usize::from(is_private);
    let first = i;
    // Fast path for ordinary ASCII identifiers & keywords (99.9%+ of JS tokens):
    // scan with AVX2/NEON/SWAR scanner with ZERO heap allocations!
    if let Some(&b0) = bytes.get(i)
        && (b0.is_ascii_alphabetic() || b0 == b'_' || b0 == b'$')
    {
        i += 1 + scanners::scan_ascii_ident(&bytes[i + 1..]);
        let next_b = bytes.get(i).copied().unwrap_or(0);
        if next_b != b'\\' && next_b < 0x80 {
            let tok = if is_private {
                LexTok::Private
            } else if let Some(kw) = Keyword::from_str(&src[start..i]) {
                LexTok::Kw(kw)
            } else {
                LexTok::Ident
            };
            return Ok((tok, i, false));
        }
    }
    let mut decoded = String::new();
    let mut raw = start;
    let mut escaped = false;
    while i < bytes.len() {
        let b = bytes[i];
        if b.is_ascii_alphabetic() || matches!(b, b'_' | b'$') || i > first && b.is_ascii_digit() {
            i += 1;
            continue;
        }
        let (ch, next) = if b == b'\\' {
            if bytes.get(i + 1) != Some(&b'u') {
                return Err("Expected Unicode escape in identifier".into());
            }
            let (u, end) = unicode_escape(src, i + 1)?;
            (char::from_u32(u).ok_or("Invalid identifier code point")?, end)
        } else if b >= 0x80 {
            let ch = src[i..].chars().next().unwrap();
            (ch, i + ch.len_utf8())
        } else {
            break;
        };
        let valid = crate::regexp::identifier_char(ch, i == first);
        if !valid {
            if b == b'\\' {
                return Err("Invalid identifier escape".into());
            }
            break;
        }
        if b == b'\\' {
            escaped = true;
            decoded.push_str(&src[raw..i]);
            decoded.push(ch);
            raw = next;
        }
        i = next;
    }
    if i == first {
        return Err("Invalid identifier start".into());
    }
    if !escaped {
        let tok = if is_private {
            LexTok::Private
        } else if let Some(kw) = Keyword::from_str(&src[start..i]) {
            LexTok::Kw(kw)
        } else {
            LexTok::Ident
        };
        return Ok((tok, i, false));
    }
    decoded.push_str(&src[raw..i]);
    let tok = if is_private {
        LexTok::EscapedPrivate(Box::new(decoded))
    } else {
        LexTok::EscapedIdent(Box::new(decoded))
    };
    Ok((tok, i, true))
}

fn unicode_escape(src: &str, i: usize) -> Result<(u32, usize), String> {
    let braced = src.as_bytes().get(i + 1) == Some(&b'{');
    let start = i + 1 + usize::from(braced);
    let end = if braced {
        start + src[start..].find('}').ok_or("Unterminated Unicode escape")?
    } else {
        start + 4
    };
    let digits = src.get(start..end).ok_or("Invalid Unicode escape")?;
    if !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("Non-hexadecimal Unicode escape".into());
    }
    let cp = u32::from_str_radix(digits, 16).map_err(|_| "Invalid Unicode escape")?;
    if cp > 0x10ffff {
        return Err("Unicode escape out of range".into());
    }
    Ok((cp, end + usize::from(braced)))
}

fn try_read_regex(src: &str, start: usize) -> Option<(String, String, usize)> {
    let bytes = src.as_bytes();
    let mut i = start + 1;
    let mut in_class = false;
    let mut pat = String::new();

    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\n' || b == b'\r' {
            return None;
        }
        if b == b'\\' && i + 1 < bytes.len() {
            pat.push('\\');
            i += 1;
            let ch = src[i..].chars().next()?;
            if matches!(ch, '\n' | '\r' | '\u{2028}' | '\u{2029}') {
                return None;
            }
            pat.push(ch);
            i += ch.len_utf8();
            continue;
        }
        if b == b'[' {
            in_class = true;
            pat.push('[');
            i += 1;
            continue;
        }
        if b == b']' && in_class {
            in_class = false;
            pat.push(']');
            i += 1;
            continue;
        }
        if b == b'/' && !in_class {
            i += 1;
            let fst = i;
            while i < bytes.len()
                && (bytes[i].is_ascii_alphanumeric() || matches!(bytes[i], b'_' | b'$'))
            {
                i += 1;
            }
            if bytes.get(i) == Some(&b'\\') {
                return None;
            }
            return Some((pat, src[fst..i].to_owned(), i));
        }
        let ch = src[i..].chars().next()?;
        if matches!(ch, '\n' | '\r' | '\u{2028}' | '\u{2029}') {
            return None;
        }
        pat.push(ch);
        i += ch.len_utf8();
    }
    None
}

/// Scans a quoted JS string literal. Returns `None` on the unescaped fast path
/// so the caller emits zero-copy [`LexTok::RawStr`], or `Some(Box<JsString>)`
/// when escape sequences must be decoded.
fn read_js_string(
    src: &str,
    start: usize,
    quote: u8,
) -> Result<(Option<Box<crate::value::JsString>>, usize, bool), String> {
    use crate::value::JsString;
    let bytes = src.as_bytes();
    let content_start = start + 1;
    let first_run = scanners::scan_string_run(&bytes[content_start..], quote);
    let mut i = content_start + first_run;
    if i < bytes.len() && bytes[i] == quote {
        // Fast path: unescaped string literal (zero heap allocation during lexing!).
        return Ok((None, i + 1, false));
    }

    let mut units = Vec::new();
    let mut out = String::new();
    out.try_reserve(first_run + 16)
        .map_err(|_| String::from("RangeError: JavaScript parser memory limit exceeded"))?;
    out.push_str(&src[content_start..i]);
    let mut legacy = false;

    while i < bytes.len() {
        let b = bytes[i];
        if b == quote {
            return Ok((Some(Box::new(JsString::finish_literal(units, out))), i + 1, legacy));
        }
        if b == b'\n' || b == b'\r' {
            return Err("SyntaxError: newline in string literal".into());
        }
        if b == b'\\' {
            i += 1;
            if i >= bytes.len() {
                break;
            }
            if bytes[i] == b'u' {
                let (cp, end) = unicode_escape(src, i)?;
                if let Some(ch) = char::from_u32(cp) {
                    out.push(ch)
                } else {
                    JsString::push_unit(&mut units, &mut out, cp as u16)
                }
                i = end;
                continue;
            }
            let (esc, next_i, is_legacy) = decode_escape(src, i)?;
            legacy |= is_legacy;
            out.push_str(&esc);
            i = next_i;
            continue;
        }
        let run = scanners::scan_string_run(&bytes[i..], quote);
        if run > 0 {
            out.push_str(&src[i..i + run]);
            i += run;
        } else {
            let ch = src[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    Err(String::from("Invalid or unexpected token"))
}

fn decode_escape(src: &str, i: usize) -> Result<(String, usize, bool), String> {
    let bytes = src.as_bytes();
    let b = bytes[i];
    match b {
        b'n' => Ok((String::from("\n"), i + 1, false)),
        b'r' => Ok((String::from("\r"), i + 1, false)),
        b't' => Ok((String::from("\t"), i + 1, false)),
        b'b' => Ok((String::from("\u{0008}"), i + 1, false)),
        b'f' => Ok((String::from("\u{000C}"), i + 1, false)),
        b'v' => Ok((String::from("\u{000B}"), i + 1, false)),
        b'0'..=b'7' => {
            let legacy = b != b'0' || bytes.get(i + 1).is_some_and(|c| c.is_ascii_digit());
            let mut val = (b - b'0') as u32;
            let mut next = i + 1;
            let max_digits = if b <= b'3' { 3 } else { 2 };
            let mut count = 1;
            while count < max_digits
                && next < bytes.len()
                && (b'0'..=b'7').contains(&bytes[next])
            {
                val = val * 8 + (bytes[next] - b'0') as u32;
                next += 1;
                count += 1;
            }
            let ch = char::from_u32(val).unwrap_or('\0');
            Ok((ch.to_string(), next, legacy))
        }
        b'\'' => Ok((String::from("'"), i + 1, false)),
        b'"' => Ok((String::from("\""), i + 1, false)),
        b'`' => Ok((String::from("`"), i + 1, false)),
        b'\\' => Ok((String::from("\\"), i + 1, false)),
        b'\n' => Ok((String::new(), i + 1, false)),
        b'\r' => {
            let next = if i + 1 < bytes.len() && bytes[i + 1] == b'\n' {
                i + 2
            } else {
                i + 1
            };
            Ok((String::new(), next, false))
        }
        b'x' => {
            let digits = src
                .get(i + 1..i + 3)
                .filter(|d| d.bytes().all(|b| b.is_ascii_hexdigit()))
                .ok_or("Invalid hexadecimal escape")?;
            let code = u8::from_str_radix(digits, 16).map_err(|_| "Invalid hexadecimal escape")?;
            Ok(((code as char).to_string(), i + 3, false))
        }
        b'u' => {
            let (mut cp, mut next) = unicode_escape(src, i)?;
            if (0xd800..=0xdbff).contains(&cp) && src[next..].starts_with("\\u") {
                let (low, end) = unicode_escape(src, next + 1)?;
                if (0xdc00..=0xdfff).contains(&low) {
                    cp = 0x10000 + ((cp - 0xd800) << 10) + low - 0xdc00;
                    next = end;
                }
            }
            Ok((char::from_u32(cp).unwrap_or('\u{fffd}').to_string(), next, false))
        }
        _ => {
            let ch = src[i..].chars().next().unwrap();
            let s = if matches!(ch, '\u{2028}' | '\u{2029}') {
                String::new()
            } else {
                ch.to_string()
            };
            Ok((s, i + ch.len_utf8(), matches!(b, b'8' | b'9')))
        }
    }
}

fn read_template_literal(
    src: &str,
    start: usize,
    depth: usize,
) -> Result<(LexTok, usize), String> {
    let bytes = src.as_bytes();
    let mut i = start + 1;
    let mut parts = Vec::new();
    let mut raw_parts = Vec::new();
    let mut expr_sources = Vec::new();
    let mut expr_offsets = Vec::new();
    let mut cur = String::new();
    let mut raw_cur = String::new();
    use crate::value::JsString;
    let mut valid = true;
    let mut units = Vec::new();

    while i < bytes.len() {
        let run = scanners::scan_template_run(&bytes[i..]);
        if run > 0 {
            let seg = &src[i..i + run];
            cur.push_str(seg);
            raw_cur.push_str(seg);
            i += run;
            if i >= bytes.len() {
                break;
            }
        }
        let b = bytes[i];
        if b == b'`' {
            push_aux(&mut parts, valid.then(|| JsString::finish_literal(units, cur)))?;
            push_aux(&mut raw_parts, raw_cur)?;
            return Ok((
                LexTok::Template(Box::new(TemplateTok {
                    parts,
                    raw_parts,
                    expr_sources,
                    expr_offsets,
                })),
                i + 1,
            ));
        }
        if b == b'\\' {
            let bs_start = i;
            i += 1;
            if i >= bytes.len() {
                break;
            }
            // The lexer cannot tell if this template has a tag. A malformed
            // escape poisons just this cooked segment and leaves its raw text
            // intact. Untagged templates reject such segments in the parser.
            let next_i = if bytes[i] == b'u' {
                if let Ok((point, end)) = unicode_escape(src, i) {
                    if let Some(ch) = char::from_u32(point) {
                        cur.push(ch);
                    } else {
                        JsString::push_unit(&mut units, &mut cur, point as u16);
                    }
                    end
                } else {
                    valid = false;
                    i + 1
                }
            } else if matches!(bytes[i], b'1'..=b'9')
                || bytes[i] == b'0' && bytes.get(i + 1).is_some_and(u8::is_ascii_digit)
            {
                valid = false;
                i + 1
            } else if let Ok((esc, end, _)) = decode_escape(src, i) {
                cur.push_str(&esc);
                end
            } else {
                valid = false;
                i + 1
            };
            if bytes[i] == b'\r' {
                raw_cur.push_str("\\\n");
            } else {
                raw_cur.push_str(&src[bs_start..next_i]);
            }
            i = next_i;
            continue;
        }
        if b == b'$' && i + 1 < bytes.len() && bytes[i + 1] == b'{' {
            let text = JsString::finish_literal(std::mem::take(&mut units), std::mem::take(&mut cur));
            push_aux(&mut parts, valid.then_some(text))?;
            valid = true;
            push_aux(&mut raw_parts, std::mem::take(&mut raw_cur))?;
            i += 2;
            let expr_start = i;
            // Scan substitution with streaming Lexer in O(1) memory (no token Vec!).
            let mut sub = Lexer::new(&src[i..], depth, false, true)?;
            let end_offset = loop {
                let tok = sub.next_token()?;
                if tok.tok == LexTok::Eof {
                    break tok.start as usize;
                }
            };
            i += end_offset;
            if bytes.get(i) != Some(&b'}') {
                return Err(format!("Unclosed substitution in template at byte {expr_start}"));
            }
            push_aux(&mut expr_sources, alloc_str(&src[expr_start..i])?)?;
            push_aux(&mut expr_offsets, (expr_start - start) as u32)?;
            i += 1; // consume `}`
            continue;
        }

        // Both TV and TRV normalize literal CR and CRLF to LF.
        if b == b'\r' {
            cur.push('\n');
            raw_cur.push('\n');
            i += 1 + usize::from(bytes.get(i + 1) == Some(&b'\n'));
            continue;
        }
        let ch = src[i..].chars().next().unwrap();
        cur.push(ch);
        raw_cur.push(ch);
        i += ch.len_utf8();
    }

    Err(String::from("Unterminated JS template literal"))
}

// Validate separators while scanning. A suffix belongs to an integer
// literal only, and an IdentifierStart may never immediately follow it.
fn read_js_number(src: &str, start: usize) -> Result<(LexTok, usize), String> {
    fn digits(bytes: &[u8], i: &mut usize, radix: u32) -> Result<usize, String> {
        let mut count = 0;
        while let Some(&c) = bytes.get(*i) {
            if (c as char).is_digit(radix) {
                count += 1;
            } else if c == b'_' {
                if count == 0 || !bytes.get(*i + 1).is_some_and(|&d| (d as char).is_digit(radix)) {
                    return Err("SyntaxError: Invalid numeric separator".into());
                }
            } else {
                break;
            }
            *i += 1;
        }
        Ok(count)
    }
    let bytes = src.as_bytes();
    let mut i = start;
    let radix = match &bytes[i..] {
        [b'0', b'x' | b'X', ..] => 16,
        [b'0', b'b' | b'B', ..] => 2,
        [b'0', b'o' | b'O', ..] => 8,
        _ => 10,
    };
    if radix != 10 {
        i += 2;
    }
    let whole = digits(bytes, &mut i, radix)?;
    let leading_zero = radix == 10 && whole > 1 && bytes[start] == b'0';
    let legacy_octal = leading_zero && bytes[start..i].iter().all(|c| *c <= b'7');
    if leading_zero && bytes[start..i].contains(&b'_') || radix != 10 && whole == 0 {
        return Err("SyntaxError: Invalid integer literal".into());
    }
    let mut integer = true;
    if radix == 10 && !legacy_octal {
        if bytes.get(i) == Some(&b'.') {
            i += 1;
            integer = false;
            digits(bytes, &mut i, 10)?;
        }
        if matches!(bytes.get(i), Some(b'e' | b'E')) {
            i += 1;
            integer = false;
            if matches!(bytes.get(i), Some(b'+' | b'-')) {
                i += 1;
            }
            if digits(bytes, &mut i, 10)? == 0 {
                return Err("SyntaxError: Missing exponent".into());
            }
        }
    }
    let raw = &src[start..i];
    let literal = if raw.contains('_') {
        std::borrow::Cow::Owned(raw.replace('_', ""))
    } else {
        std::borrow::Cow::Borrowed(raw)
    };
    let big = bytes.get(i) == Some(&b'n');
    if big {
        if !integer || leading_zero {
            return Err("SyntaxError: Invalid BigInt literal".into());
        }
        i += 1;
    }
    if let Some(&b) = bytes.get(i)
        && (b.is_ascii_alphanumeric()
            || matches!(b, b'_' | b'$' | b'\\')
            || b >= 128 && src[i..].starts_with(|c| crate::regexp::identifier_char(c, true)))
    {
        return Err("SyntaxError: Invalid suffix on numeric literal".into());
    }
    let token = if big {
        LexTok::BigInt(Box::new(crate::value::BigInt::parse(&literal)?))
    } else {
        let value = if radix != 10 || legacy_octal {
            let (digits, base) = if legacy_octal {
                (&literal[..], 8)
            } else {
                (&literal[2..], radix)
            };
            if digits.len() <= 16 {
                u64::from_str_radix(digits, base).map_err(|_| "SyntaxError: Invalid number")? as f64
            } else if digits.trim_start_matches('0').len() > 1024 {
                f64::INFINITY
            } else {
                let s = if legacy_octal {
                    std::borrow::Cow::Owned(format!("0o{digits}"))
                } else {
                    literal
                };
                crate::value::BigInt::parse(&s)?.number()
            }
        } else if integer && !raw.contains('_') && raw.len() <= 15 {
            // Exact fast decimal integer parse (< 10^15 < 2^53).
            let mut v = 0u64;
            for &d in raw.as_bytes() {
                v = v * 10 + (d - b'0') as u64;
            }
            v as f64
        } else {
            literal
                .parse::<f64>()
                .map_err(|_| "SyntaxError: Invalid number")?
        };
        if leading_zero {
            LexTok::LegacyNumber(value)
        } else {
            LexTok::Number(value)
        }
    };
    Ok((token, i))
}

#[test]
fn identifier_escapes_and_scalar_boundaries() {
    let t = tokenize_js(r#"x.\u0275prov; let \u{41}bc='\ud834\udd1e';"#).unwrap();
    assert_eq!(t[2].tok, JsTok::Ident("\u{275}prov".into()));
    assert_eq!(t[5].tok, JsTok::Ident("Abc".into()));
    assert_eq!(t[7].tok, JsTok::Str("\u{1d11e}".into()));
    for source in [r"\u0030", r"\u{120000}", r"x\u0020", r"'\x0Ж'", r"'\u000Ж'"] {
        assert!(tokenize_js(source).is_err());
    }
}

#[test]
fn streaming_token_stream_bounds_memory_and_preserves_semantics() {
    // 1. Streaming 60,000 tokens without pinning keeps `buf_len` O(1) (<= 4).
    let many = "a+1;".repeat(15_000);
    let mut stream = TokenStream::new(&many, false, false).unwrap();
    let mut count = 0usize;
    let mut max_buf = 0usize;
    while !stream.at_eof() {
        max_buf = max_buf.max(stream.buf_len());
        stream.bump();
        count += 1;
    }
    assert_eq!(count, 60_000);
    assert!(max_buf <= 4, "expected O(1) rolling lookahead buffer, got {max_buf}");

    // 2. `scan_forward` past MAX_INLINE_LOOKAHEAD (64) uses a cloned Lexer and
    // keeps `buf` bounded while still finding a token 250 tokens ahead.
    let long_parens = format!("({}) => 1", "x,".repeat(150).trim_end_matches(','));
    let mut stream = TokenStream::new(&long_parens, false, false).unwrap();
    let mut depth = 0usize;
    let mut awaiting_arrow = false;
    let found_arrow = stream
        .scan_forward(0, |tok| {
            if awaiting_arrow {
                return std::ops::ControlFlow::Break(tok.tok == LexTok::Arrow);
            }
            match tok.tok {
                LexTok::LParen => depth += 1,
                LexTok::RParen => {
                    depth -= 1;
                    if depth == 0 {
                        awaiting_arrow = true;
                    }
                }
                _ => {}
            }
            std::ops::ControlFlow::Continue(())
        })
        .unwrap_or(false);
    assert!(found_arrow, "scan_forward must detect '=>' past 64 tokens");
    assert!(
        stream.buf_len() <= 68,
        "scan_forward must not buffer unbounded tokens, got {}",
        stream.buf_len()
    );

    // 3. Keywords vs escaped keywords and RawStr vs escaped Str flags.
    let src = r#"let l\u0065t = 'plain'; var b = 'esc\n'; var c = '\01';"#;
    let mut s = TokenStream::new(src, false, false).unwrap();
    assert_eq!(s.peek(), &LexTok::Kw(Keyword::Let));
    assert!(!s.current().is_escaped());
    s.bump();
    assert!(matches!(s.peek(), LexTok::EscapedIdent(name) if name.as_ref() == "let"));
    assert!(s.current().is_escaped());
    s.bump(); // =
    s.bump(); // 'plain'
    assert_eq!(s.peek(), &LexTok::RawStr);
    assert!(!s.current().has_legacy_escape());
    assert_eq!(
        s.bump().into_js_string(src).unwrap().as_ref(),
        "plain"
    );
    for _ in 0..4 {
        s.bump(); // ; var b =
    }
    assert!(matches!(s.peek(), LexTok::Str(_)));
    assert!(!s.current().has_legacy_escape());
    assert_eq!(s.bump().into_js_string(src).unwrap().as_ref(), "esc\n");
    for _ in 0..4 {
        s.bump(); // ; var c =
    }
    assert!(s.current().has_legacy_escape());

    // 4. Function body brace classification with ternary inside default params:
    // trailing `/re/g` after `}` must lex as Regex, not division.
    let fn_re = "label: function f(x = a ? 1 : 2) {} /re/g";
    let toks = tokenize_js(fn_re).unwrap();
    assert!(
        toks.iter().any(|t| matches!(&t.tok, JsTok::Regex(r) if r.0 == "re" && r.1 == "g")),
        "expected Regex token after function decl with ternary default param, got: {toks:?}"
    );
}
